//! One log line per workload whose TLS calls cannot be read, for an agent that runs without a metrics stack.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::{Coverage, Tls, Workload};

/// Workloads named per scan; the rest are counted and named by the next scans.
const MAX_LINES: usize = 10;
/// Workloads remembered as named, several times the pods a node runs; past it the longest unseen are forgotten.
const MAX_SAID: usize = 1024;
/// The longest name Kubernetes allows.
const MAX_NAME: usize = 253;
const DOCS: &str =
    "https://honeybee-studio.github.io/honeybeepf-llm/guides/coverage/#what-to-do-about-each";
/// Kinds whose names a person chose; any other kind may get a new generated name on each run.
const NAMED_KINDS: [&str; 5] = [
    "Deployment",
    "Rollout",
    "StatefulSet",
    "DaemonSet",
    "CronJob",
];

/// State, namespace, kind and name without its generated suffix, in the order workloads are named.
type Id = (Tls, String, String, String);

/// What was already said, so each workload and reason is logged once.
#[derive(Default)]
pub(super) struct Unseen {
    /// The scan that last saw each named workload.
    said: HashMap<Id, u64>,
    /// Not readable in the previous scan: a program that just started may not have loaded its TLS library yet.
    before: HashSet<Id>,
    scan: u64,
}

impl Unseen {
    /// The lines to log for the scan result `now`; `own` is the agent's workload, which is never named.
    pub(super) fn lines(&mut self, now: &Coverage, own: Option<&Workload>) -> Vec<String> {
        self.scan += 1;
        let hooked: HashSet<_> = now
            .keys()
            .filter(|(.., tls)| *tls == Tls::Hooked)
            .map(|(namespace, kind, name, _)| (namespace, kind, name))
            .chain(own.map(|(namespace, kind, name)| (namespace, kind, name)))
            .collect();
        let mut unseen: BTreeMap<Id, (String, u64)> = BTreeMap::new();
        for ((namespace, kind, name, tls), pods) in now {
            // Also skips a workload with one readable pod: its other pods run the same program.
            if hooked.contains(&(namespace, kind, name)) {
                continue;
            }
            let id = (*tls, clean(namespace), clean(kind), clean(stem(kind, name)));
            unseen.entry(id).or_insert_with(|| (clean(name), 0)).1 += pods;
        }

        let mut new = Vec::new();
        for (id, (name, pods)) in &unseen {
            if let Some(last) = self.said.get_mut(id) {
                *last = self.scan;
            } else if self.before.contains(id) {
                new.push((id, name, pods));
            }
        }
        let rest = new.len().saturating_sub(MAX_LINES);
        let mut lines = Vec::new();
        for (id, name, pods) in new.into_iter().take(MAX_LINES) {
            let (tls, namespace, kind, _) = id;
            lines.push(format!(
                "LLM COVERAGE | Workload: {namespace}/{kind}/{name} | Pods: {pods} | TLS: {} | {} | See {DOCS}",
                tls.as_str(),
                why(*tls)
            ));
            self.said.insert(id.clone(), self.scan);
        }
        if rest > 0 {
            lines.push(format!(
                "LLM COVERAGE | {rest} more workloads not readable, named by the next scans"
            ));
        }
        self.forget_oldest();
        self.before = unseen.into_keys().collect();
        lines
    }

    fn forget_oldest(&mut self) {
        let Some(extra) = self.said.len().checked_sub(MAX_SAID + 1) else {
            return;
        };
        let mut last: Vec<u64> = self.said.values().copied().collect();
        let (_, &mut cutoff, _) = last.select_nth_unstable(extra);
        self.said.retain(|_, scan| *scan > cutoff);
    }
}

fn why(tls: Tls) -> &'static str {
    match tls {
        Tls::Hooked => "TLS calls are readable",
        Tls::OpensslNotHooked => {
            "TLS calls not readable: no probe on its TLS library, look for attach_failed in this log"
        }
        Tls::Go => "TLS calls not readable: a Go program before Go 1.20, or without crypto/tls",
        Tls::Java => "TLS calls not readable: no probe for Java's own TLS (JSSE)",
        Tls::Other => {
            "No TLS library with a probe found: rustls, one built into the program, or no TLS at all"
        }
    }
}

/// `name` without the parts a controller generates, so a pod or Job that comes back under a new name is the same.
fn stem<'a>(kind: &str, name: &'a str) -> &'a str {
    let mut stem = name;
    if NAMED_KINDS.contains(&kind) {
        return stem;
    }
    while let Some((head, last)) = stem.rsplit_once('-')
        && !head.is_empty()
        && is_generated(last)
    {
        stem = head;
    }
    stem
}

/// A part with a digit (a hash, time or index), or five letters Kubernetes picks from, which has no vowels.
fn is_generated(part: &str) -> bool {
    part.bytes().any(|b| b.is_ascii_digit())
        || (part.len() == 5 && part.bytes().all(|b| b"bcdfghjklmnpqrstvwxz".contains(&b)))
}

/// `name` cut to the longest valid name, with anything Kubernetes names cannot hold as `?`.
fn clean(name: &str) -> String {
    name.chars()
        .take(MAX_NAME)
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '.' | '_' => c,
            _ => '?',
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(workloads: &[(&str, &str, Tls)]) -> Coverage {
        let key = |&(kind, name, tls): &(&str, &str, Tls)| {
            (("team-a".into(), kind.into(), name.into(), tls), 1)
        };
        workloads.iter().map(key).collect()
    }

    /// The lines of the second of two equal scans.
    fn second(unseen: &mut Unseen, now: &Coverage) -> Vec<String> {
        unseen.lines(now, None);
        unseen.lines(now, None)
    }

    #[test]
    fn a_workload_is_named_once_with_its_reason() {
        let now = Coverage::from([(
            (
                "team-a".into(),
                "Deployment".into(),
                "chat".into(),
                Tls::Java,
            ),
            3,
        )]);
        let mut unseen = Unseen::default();
        assert_eq!(unseen.lines(&now, None), [""; 0], "not on the first scan");
        assert_eq!(
            unseen.lines(&now, None),
            [format!(
                "LLM COVERAGE | Workload: team-a/Deployment/chat | Pods: 3 | TLS: java | \
                 TLS calls not readable: no probe for Java's own TLS (JSSE) | See {DOCS}"
            )]
        );
        assert_eq!(second(&mut unseen, &now), [""; 0]);
        // Gone for a while and back: nothing changed.
        unseen.lines(&Coverage::new(), None);
        assert_eq!(second(&mut unseen, &now), [""; 0]);
        // Another reason is news.
        let go = scan(&[("Deployment", "chat", Tls::Go)]);
        assert_eq!(second(&mut unseen, &go).len(), 1);
    }

    #[test]
    fn a_state_seen_in_one_scan_only_is_not_logged() {
        let mut unseen = Unseen::default();
        let starting = scan(&[("Deployment", "api", Tls::Other)]);
        let hooked = scan(&[("Deployment", "api", Tls::Hooked)]);
        for _ in 0..3 {
            assert_eq!(unseen.lines(&starting, None), [""; 0]);
            assert_eq!(unseen.lines(&hooked, None), [""; 0]);
        }
    }

    #[test]
    fn a_workload_with_a_readable_pod_and_the_agent_are_not_named() {
        let now = scan(&[
            ("Deployment", "api", Tls::Hooked),
            ("Deployment", "api", Tls::Other),
            ("DaemonSet", "agent", Tls::Other),
        ]);
        let own = ("team-a".into(), "DaemonSet".into(), "agent".into());
        let mut unseen = Unseen::default();
        unseen.lines(&now, Some(&own));
        assert_eq!(unseen.lines(&now, Some(&own)), [""; 0]);
    }

    #[test]
    fn a_new_generated_name_is_the_same_workload() {
        let mut unseen = Unseen::default();
        for (kind, name, lines) in [
            ("Pod", "etl-7f9c4d-x7k2p", 1),
            ("Pod", "etl-5b6d8f-qwrtz", 0),
            ("Pod", "etl", 0),
            ("Pod", "etl-java", 1),
            ("Job", "report-29345678", 1),
            ("Job", "report-29345679", 0),
            ("StatefulSet", "llama-3", 1),
            ("StatefulSet", "llama-4", 1),
        ] {
            let now = scan(&[(kind, name, Tls::Java)]);
            assert_eq!(second(&mut unseen, &now).len(), lines, "{kind}/{name}");
        }
        assert_eq!(stem("Pod", "-1"), "-1");
    }

    #[test]
    fn many_workloads_are_named_a_few_per_scan() {
        let names: Vec<String> = (0..MAX_LINES * 2 + 1).map(|i| format!("w{i}")).collect();
        let now: Coverage = names
            .iter()
            .flat_map(|n| scan(&[("Deployment", n, Tls::Other)]))
            .chain(scan(&[("Deployment", "z", Tls::Java)]))
            .collect();
        let mut unseen = Unseen::default();
        let first = second(&mut unseen, &now);
        assert_eq!(first.len(), MAX_LINES + 1);
        assert!(first[0].contains("/z |"), "known reasons come first");
        assert!(first[MAX_LINES].contains("| 12 more workloads"));
        assert_eq!(unseen.lines(&now, None).len(), MAX_LINES + 1);
        assert_eq!(unseen.lines(&now, None).len(), 2);
        assert_eq!(unseen.lines(&now, None), [""; 0]);
    }

    #[test]
    fn what_was_said_is_bounded_and_keeps_running_workloads() {
        let mut unseen = Unseen::default();
        let running = ("Deployment", "runs", Tls::Java);
        for i in 0..MAX_SAID + 50 {
            let now = scan(&[running, ("Deployment", &format!("w{i}"), Tls::Java)]);
            second(&mut unseen, &now);
            assert!(unseen.said.len() <= MAX_SAID);
        }
        assert_eq!(unseen.said.len(), MAX_SAID);
        assert_eq!(second(&mut unseen, &scan(&[running])), [""; 0]);
    }

    #[test]
    fn names_cannot_break_the_line() {
        let long = "a".repeat(MAX_NAME + 1);
        let now = Coverage::from([(
            (
                "a\nLLM SUCCESS | x".into(),
                "K\u{1b}[31m".into(),
                long,
                Tls::Java,
            ),
            1,
        )]);
        let lines = second(&mut Unseen::default(), &now);
        assert!(lines[0].starts_with(&format!(
            "LLM COVERAGE | Workload: a?LLM?SUCCESS???x/K??31m/{} | Pods",
            "a".repeat(MAX_NAME)
        )));
    }
}
