//! Log lines for the workloads whose TLS calls cannot be read, for an agent that runs without a metrics stack.

use std::collections::{BTreeMap, HashSet};

use super::{Coverage, Tls, Workload};

/// Workloads with a known reason logged per scan (the next scans log the rest), and names in the line for `other`.
const MAX_NAMED: usize = 10;
/// Workloads remembered as logged, several times the pods a node runs; past it only running ones are kept.
const MAX_SAID: usize = 1024;
/// The longest name Kubernetes allows.
const MAX_NAME: usize = 253;
const DOCS: &str =
    "https://honeybee-studio.github.io/honeybeepf-llm/guides/coverage/#what-to-do-about-each";

/// State, namespace, kind and name without its generated suffix, in the order workloads are named.
type Id = (Tls, String, String, String);

/// What was already said, so each workload and reason is logged once.
#[derive(Default)]
pub(super) struct Unseen {
    said: HashSet<Id>,
    /// Not readable in the previous scan: a program that just started may not have loaded its TLS library yet.
    before: HashSet<Id>,
}

impl Unseen {
    /// The lines to log for the scan result `now`; `own` is the agent's workload, which is never named.
    pub(super) fn lines(&mut self, now: &Coverage, own: Option<&Workload>) -> Vec<String> {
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

        let (mut lines, mut other, mut waiting) = (Vec::new(), Vec::new(), 0);
        for (id, (name, pods)) in &unseen {
            if self.said.contains(id) || !self.before.contains(id) {
                continue;
            }
            let (tls, namespace, kind, _) = id;
            let workload = format!("{namespace}/{kind}/{name}");
            if *tls == Tls::Other {
                other.push(workload);
            } else if lines.len() < MAX_NAMED {
                let (state, why) = (tls.as_str(), why(*tls));
                lines.push(format!(
                    "LLM COVERAGE | Workload: {workload} | Pods: {pods} | TLS: {state} | {why} | See {DOCS}"
                ));
            } else {
                waiting += 1;
                continue;
            }
            self.said.insert(id.clone());
        }
        if waiting > 0 {
            lines.push(format!(
                "LLM COVERAGE | {waiting} more workloads not readable, named by the next scans"
            ));
        }
        if !other.is_empty() {
            lines.push(other_line(other));
        }
        if self.said.len() > MAX_SAID {
            self.said.retain(|id| unseen.contains_key(id));
        }
        self.before = unseen.into_keys().collect();
        lines
    }
}

/// One line for all of them: most such pods make no TLS calls.
fn other_line(mut names: Vec<String>) -> String {
    let (count, why) = (names.len(), why(Tls::Other));
    let s = if count == 1 { "" } else { "s" };
    if count > MAX_NAMED {
        names.truncate(MAX_NAMED);
        names.push(format!("and {} more", count - MAX_NAMED));
    }
    let names = names.join(", ");
    format!(
        "LLM COVERAGE | TLS: other | {count} workload{s} with no TLS library the agent can read: {names} | {why} | See {DOCS}"
    )
}

fn why(tls: Tls) -> &'static str {
    match tls {
        Tls::Hooked => "TLS calls are readable",
        Tls::OpensslNotHooked => {
            "TLS calls not readable: no probe on its TLS library, look for attach_failed in this log"
        }
        Tls::Go => "TLS calls not readable: a Go program before Go 1.20, or without crypto/tls",
        Tls::Java => "TLS calls not readable: no probe for Java's own TLS (JSSE)",
        Tls::Other => "rustls, one built into the program, or no TLS at all",
    }
}

/// `name` without its generated parts, so a pod or Job that comes back is the same; the kinds listed have none.
fn stem<'a>(kind: &str, mut name: &'a str) -> &'a str {
    if matches!(
        kind,
        "Deployment" | "Rollout" | "StatefulSet" | "DaemonSet" | "CronJob"
    ) {
        return name;
    }
    while let Some((head, last)) = name.rsplit_once('-')
        && !head.is_empty()
        && is_generated(last)
    {
        name = head;
    }
    name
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

    /// Deployments `w10`, `w11`, … in one state.
    fn many(count: usize, tls: Tls) -> Coverage {
        (10..10 + count)
            .flat_map(|i| scan(&[("Deployment", &format!("w{i}"), tls)]))
            .collect()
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
    fn many_workloads_with_a_known_reason_are_named_a_few_per_scan() {
        let now = many(MAX_NAMED * 2 + 1, Tls::Go);
        let mut unseen = Unseen::default();
        let first = second(&mut unseen, &now);
        assert_eq!(first.len(), MAX_NAMED + 1);
        assert!(first[MAX_NAMED].contains("| 11 more workloads"));
        assert_eq!(unseen.lines(&now, None).len(), MAX_NAMED + 1);
        assert_eq!(unseen.lines(&now, None).len(), 1);
        assert_eq!(unseen.lines(&now, None), [""; 0]);
    }

    #[test]
    fn workloads_without_a_tls_library_share_one_line() {
        let line = |workloads: &str| {
            format!(
                "LLM COVERAGE | TLS: other | {workloads} | \
                 rustls, one built into the program, or no TLS at all | See {DOCS}"
            )
        };
        let mut now = many(12, Tls::Other);
        let mut unseen = Unseen::default();
        let ten: Vec<_> = (10..20)
            .map(|i| format!("team-a/Deployment/w{i}"))
            .collect();
        assert_eq!(
            second(&mut unseen, &now),
            [line(&format!(
                "12 workloads with no TLS library the agent can read: {}, and 2 more",
                ten.join(", ")
            ))]
        );
        assert_eq!(
            unseen.lines(&now, None),
            [""; 0],
            "the 2 more count as said"
        );
        now.extend(scan(&[
            ("Deployment", "new", Tls::Other),
            ("Deployment", "jvm", Tls::Java),
        ]));
        let lines = second(&mut unseen, &now);
        assert!(lines[0].contains("/jvm | Pods: 1 | TLS: java"));
        assert_eq!(
            lines[1..],
            [line(
                "1 workload with no TLS library the agent can read: team-a/Deployment/new"
            )]
        );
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
