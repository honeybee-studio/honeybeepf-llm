//! Log lines for calls that look like LLM calls but go to a host no provider lists, so they are not recorded.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex, PoisonError};

use log::info;

use super::log_names::{Workload, clean, stem};
use super::processor::CallContext;

/// Lines per minute; the rest of the minute is counted in one more.
const MAX_LINES: usize = 10;
/// Host and workload pairs remembered as logged, and as waiting; past it new ones are only counted.
const MAX_PAIRS: usize = 1024;
const DOCS: &str = "https://honeybee-studio.github.io/honeybeepf-llm/guides/custom-providers/#find-the-hosts-to-add";

/// Locked only for a call to report and once a minute, never for other traffic.
static UNLISTED: LazyLock<Mutex<Unlisted>> = LazyLock::new(Mutex::default);

#[derive(Default)]
struct Unlisted {
    /// The only namespaces to log, empty for all: plaintext capture is not limited to them.
    namespaces: Vec<String>,
    /// Each host with the workload calling it, without the workload's generated suffix.
    said: HashSet<String>,
    lines_this_minute: usize,
    /// Not logged this minute; each is logged when it calls again in a later one.
    waiting: HashSet<String>,
}

/// Log the line `next` gives, after the lock is released.
fn log(next: impl FnOnce(&mut Unlisted) -> Option<String>) {
    let line = next(&mut UNLISTED.lock().unwrap_or_else(PoisonError::into_inner));
    if let Some(line) = line {
        info!("{line}");
    }
}

/// Log only the workloads in `only`.
#[cfg(feature = "k8s")]
pub(crate) fn set_namespaces(only: Vec<String>) {
    let mut unlisted = UNLISTED.lock().unwrap_or_else(PoisonError::into_inner);
    unlisted.namespaces = only;
}

/// Log a call to unlisted `host` whose path matches the built-in `pattern`, once per host and workload.
pub(super) fn report(host: &str, pattern: &str, ctx: &CallContext) {
    #[cfg(feature = "k8s")]
    let pod = ctx.pod_info.as_deref().map(super::coverage::workload);
    #[cfg(not(feature = "k8s"))]
    let pod = None;
    log(|unlisted| unlisted.note(host, pattern, ctx.pid, pod));
}

/// Start the next minute's lines, logging how many pairs the last one left out.
pub(super) fn next_minute() {
    log(Unlisted::next_minute);
}

impl Unlisted {
    fn note(&mut self, host: &str, path: &str, pid: u32, pod: Option<Workload>) -> Option<String> {
        let (namespace, kind, name) = pod.unwrap_or_default();
        if !self.namespaces.is_empty() && !self.namespaces.contains(&namespace) {
            return None;
        }
        // An authority may carry `user:password@`.
        let host = clean(host.rsplit('@').next().unwrap_or(host));
        let place = format!("{}/{}", clean(&namespace), clean(&kind));
        let pair = format!("{host} {place}/{}", clean(stem(&kind, &name)));
        if self.said.contains(&pair) {
            return None;
        }
        if self.lines_this_minute >= MAX_LINES || self.said.len() >= MAX_PAIRS {
            if self.waiting.len() < MAX_PAIRS {
                self.waiting.insert(pair);
            }
            return None;
        }
        self.lines_this_minute += 1;
        self.said.insert(pair);
        let workload = if namespace.is_empty() {
            format!("pid {pid} (no pod known)")
        } else {
            format!("{place}/{}", clean(&name))
        };
        Some(format!(
            "LLM UNLISTED HOST | Host: {host} | Workload: {workload} | Path: {path} | looks like an LLM call, not recorded: no provider lists this host | Add it as a provider or turn on detectByShape, see {DOCS}"
        ))
    }

    fn next_minute(&mut self) -> Option<String> {
        self.lines_this_minute = 0;
        let more = std::mem::take(&mut self.waiting).len();
        (more > 0).then(|| format!("LLM UNLISTED HOST | {more} more not named in the last minute"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(unlisted: &mut Unlisted, host: &str, kind: &str, name: &str) -> Option<String> {
        let workload = ("team-a".into(), kind.into(), name.into());
        unlisted.note(host, "/chat/completions", 7, Some(workload))
    }

    #[test]
    fn a_host_is_named_once_per_workload() {
        let mut unlisted = Unlisted::default();
        assert_eq!(
            note(&mut unlisted, "llm.corp.example:8443", "Deployment", "chat"),
            Some(format!(
                "LLM UNLISTED HOST | Host: llm.corp.example:8443 | Workload: team-a/Deployment/chat | \
                 Path: /chat/completions | looks like an LLM call, not recorded: no provider lists this host | \
                 Add it as a provider or turn on detectByShape, see {DOCS}"
            ))
        );
        for (host, kind, name, named) in [
            ("llm.corp.example:8443", "Deployment", "chat", false),
            ("llm.corp.example:8443", "Deployment", "api", true),
            ("other.example", "Deployment", "chat", true),
            ("other.example", "Job", "report-29345678", true),
            ("other.example", "Job", "report-29345679", false),
        ] {
            let line = note(&mut unlisted, host, kind, name);
            assert_eq!(line.is_some(), named, "{host} {kind}/{name}");
        }
    }

    #[test]
    fn a_process_without_a_pod_is_named_by_its_pid_once_per_host() {
        let mut unlisted = Unlisted::default();
        let line = unlisted.note("a.example", "/v1/messages", 7, None);
        assert!(line.is_some_and(|l| l.contains("| Workload: pid 7 (no pod known) |")));
        assert_eq!(unlisted.note("a.example", "/v1/messages", 8, None), None);
    }

    #[test]
    fn only_the_scope_s_namespaces_are_named() {
        let mut unlisted = Unlisted {
            namespaces: vec!["team-b".into()],
            ..Unlisted::default()
        };
        assert_eq!(note(&mut unlisted, "a.example", "Deployment", "chat"), None);
        assert_eq!(unlisted.note("a.example", "/v1/messages", 7, None), None);
        unlisted.namespaces = vec!["team-a".into()];
        assert!(note(&mut unlisted, "a.example", "Deployment", "chat").is_some());
    }

    #[test]
    fn lines_per_minute_are_bounded_and_the_rest_is_counted() {
        let mut unlisted = Unlisted::default();
        let call = |unlisted: &mut Unlisted| {
            (0..MAX_LINES + 3)
                .filter_map(|i| note(unlisted, &format!("h{i}.example"), "Deployment", "chat"))
                .count()
        };
        assert_eq!(call(&mut unlisted), MAX_LINES);
        assert_eq!(call(&mut unlisted), 0);
        let rest = unlisted.next_minute();
        assert!(rest.is_some_and(|l| l.contains("| 3 more not named")));
        assert_eq!(call(&mut unlisted), 3, "named when they call again");
        assert_eq!(unlisted.next_minute(), None);
    }

    #[test]
    fn memory_is_bounded_when_an_app_makes_up_hosts() {
        let mut unlisted = Unlisted::default();
        let mut lines = 0;
        for i in 0..MAX_PAIRS * 3 {
            lines +=
                usize::from(note(&mut unlisted, &format!("h{i}.example"), "Pod", "x").is_some());
            if i < MAX_PAIRS {
                unlisted.next_minute();
            }
        }
        assert_eq!((lines, unlisted.said.len()), (MAX_PAIRS, MAX_PAIRS));
        assert_eq!(unlisted.waiting.len(), MAX_PAIRS);
    }

    #[test]
    fn a_host_cannot_break_the_line_or_leak_a_password() {
        let mut unlisted = Unlisted::default();
        let line = note(
            &mut unlisted,
            "user:HBTEST@a.example\nLLM SUCCESS | x\u{1b}[31m",
            "Deployment",
            "chat",
        );
        assert!(line.is_some_and(|l| {
            l.starts_with("LLM UNLISTED HOST | Host: a.example?LLM?SUCCESS???x??31m | Workload")
        }));
        let line = note(&mut unlisted, &"a".repeat(5000), "Deployment", "chat");
        assert!(line.is_some_and(|l| l.len() < 700));
    }
}
