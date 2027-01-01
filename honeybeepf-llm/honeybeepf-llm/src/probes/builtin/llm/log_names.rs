//! Names an app or a cluster user chose, made safe for a log line.

/// The longest name Kubernetes allows, and the longest host name.
pub(super) const MAX_NAME: usize = 253;

/// Namespace, workload kind and workload name.
pub(super) type Workload = (String, String, String);

/// `name` without its generated parts, so a pod or Job that comes back is the same; the kinds listed have none.
pub(super) fn stem<'a>(kind: &str, mut name: &'a str) -> &'a str {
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

/// `name` cut to the longest valid name, with anything a Kubernetes name or a `host:port` cannot hold as `?`.
pub(super) fn clean(name: &str) -> String {
    name.chars()
        .take(MAX_NAME)
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '.' | '_' | ':' => c,
            _ => '?',
        })
        .collect()
}
