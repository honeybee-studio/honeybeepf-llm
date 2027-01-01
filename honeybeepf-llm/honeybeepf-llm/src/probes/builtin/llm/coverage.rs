//! Which pods the TLS probes can see. A pod is `hooked` when one of its processes maps a library or runs an
//! executable the probes are attached to; otherwise its best process tells why not, so a dashboard can
//! tell "no LLM calls" from "calls the agent cannot read".

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use log::info;
use object::{Object, read::ReadCache};
use regex::Regex;

use crate::k8s::{PodInfo, UNATTRIBUTED};
use crate::probes::IdentityResolver;
use crate::probes::discovery::{DELETED, FileId, get_process_exe, resolve_host_path};
use crate::probes::maps;
use crate::probes::pinned::Pinned;

mod unseen;

/// How often every process on the node is classified again.
const SCAN_INTERVAL_SECS: u64 = 60;

/// What the probes can do with one process's TLS, best first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Tls {
    /// Maps a libssl, libgnutls or netty-tcnative, or runs an executable, the probes are attached to.
    Hooked,
    /// Maps a libssl, libgnutls or netty-tcnative the probes are not attached to (attach failed, or not seen yet).
    OpensslNotHooked,
    /// A Go executable the probes are not attached to (Go before 1.20, or no crypto/tls).
    Go,
    /// A JVM: JSSE is not hooked.
    Java,
    /// No OpenSSL, Go or JVM found (rustls, a static TLS library, or no TLS at all).
    Other,
}

impl Tls {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Tls::Hooked => "hooked",
            Tls::OpensslNotHooked => "openssl_not_hooked",
            Tls::Go => "go",
            Tls::Java => "java",
            Tls::Other => "other",
        }
    }
}

/// (namespace, workload kind, workload name)
type Workload = (String, String, String);

/// Pods per workload and TLS state: (namespace, workload kind, workload name, state) → pods.
pub(crate) type Coverage = HashMap<(String, String, String, Tls), u64>;

/// Classify every process now and then, keeping the result in `out` for the coverage gauge and logging the
/// workloads that cannot be read.
pub(super) fn spawn(
    attached: Arc<Mutex<HashSet<FileId>>>,
    resolver: IdentityResolver,
    out: &'static Mutex<Coverage>,
) {
    let shutdown = crate::probes::shutdown_flag();
    std::thread::spawn(move || {
        let mut go_exes = HashMap::new();
        let mut own = None;
        let mut unseen = unseen::Unseen::default();
        while !shutdown.load(Ordering::Relaxed) {
            let attached = attached.lock().map(|a| a.clone()).unwrap_or_default();
            let now = scan(&attached, &resolver, &mut go_exes, &mut own);
            for line in unseen.lines(&now, own.as_ref()) {
                info!("{line}");
            }
            if let Ok(mut out) = out.lock() {
                merge(&mut out, now);
            }
            std::thread::sleep(Duration::from_secs(SCAN_INTERVAL_SECS));
        }
    });
}

/// Replace the counts with `now`. A key that just went away reads 0 for one scan, so a gone workload's last
/// value is 0, not its old count; a key already at 0 is dropped, so finished Jobs and bare pods add no lasting series.
fn merge(out: &mut Coverage, now: Coverage) {
    out.retain(|_, count| *count > 0);
    for count in out.values_mut() {
        *count = 0;
    }
    out.extend(now);
}

/// Pods per workload and state for every pod process on the node right now; sets `own` to the agent's workload.
fn scan(
    attached: &HashSet<FileId>,
    resolver: &IdentityResolver,
    go_exes: &mut HashMap<FileId, bool>,
    own: &mut Option<Workload>,
) -> Coverage {
    let ssl = Regex::new(r"^lib(ssl|gnutls)\.so|netty_tcnative").expect("static regex");
    let mut pods: HashMap<String, (Arc<PodInfo>, Tls)> = HashMap::new();
    let Ok(procs) = procfs::process::all_processes() else {
        return Coverage::new();
    };
    for process in procs.flatten() {
        let pid = process.pid as u32;
        let Some(pod) = resolver.pod_of_pid(pid) else {
            continue;
        };
        if pid == std::process::id() {
            *own = Some(workload(&pod));
        }
        let key = format!("{}/{}", pod.namespace, pod.pod_name);
        if pods.get(&key).is_some_and(|(_, t)| *t == Tls::Hooked) {
            continue;
        }
        let tls = classify(pid, attached, &ssl, go_exes);
        pods.entry(key)
            .and_modify(|(_, best)| *best = (*best).min(tls))
            .or_insert((pod, tls));
    }
    let mut out = Coverage::new();
    for (pod, tls) in pods.into_values() {
        let (namespace, kind, name) = workload(&pod);
        *out.entry((namespace, kind, name, tls)).or_default() += 1;
    }
    out
}

fn workload(pod: &PodInfo) -> Workload {
    let or_unattributed = |v: &Option<String>| {
        v.as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(UNATTRIBUTED)
            .to_string()
    };
    (
        pod.namespace.clone(),
        or_unattributed(&pod.workload_kind),
        or_unattributed(&pod.workload_name),
    )
}

fn classify(
    pid: u32,
    attached: &HashSet<FileId>,
    ssl: &Regex,
    go_exes: &mut HashMap<FileId, bool>,
) -> Tls {
    // The host path through /proc/<pid>/root, as the probes attached it, so the identities compare.
    let exe_path = get_process_exe(pid);
    let exe = exe_path.as_deref().and_then(identity);
    if exe.as_ref().is_some_and(|id| attached.contains(id)) {
        return Tls::Hooked;
    }
    let mut best = Tls::Other;
    for map in maps::of(pid).into_iter().flatten() {
        let Some(name) = map.file_name() else {
            continue;
        };
        if ssl.is_match(name) {
            // A deleted library (netty-tcnative) still opens through its mapping.
            let host = if name.ends_with(DELETED) {
                map.link(pid).into()
            } else {
                resolve_host_path(pid as i32, &map.name)
            };
            if identity(&host.to_string_lossy()).is_some_and(|id| attached.contains(&id)) {
                return Tls::Hooked;
            }
            best = best.min(Tls::OpensslNotHooked);
        } else if name.starts_with("libjvm.so") {
            best = best.min(Tls::Java);
        }
    }
    if best == Tls::Other
        && let Some(id) = exe
        && *go_exes
            .entry(id)
            .or_insert_with(|| exe_path.as_deref().is_some_and(is_go))
    {
        return Tls::Go;
    }
    best
}

/// The identity of the file at `path`, opened as the probes open it.
fn identity(path: &str) -> Option<FileId> {
    Pinned::open(path).ok()?.id()
}

/// Whether the executable at `path` is a Go binary (it has the `.go.buildinfo` section).
fn is_go(path: &str) -> bool {
    let Ok(file) = Pinned::open(path) else {
        return false;
    };
    let cache = ReadCache::new(file.file());
    let budget = crate::probes::elf_budget::Budget::default();
    object::File::parse(budget.over(&cache))
        .is_ok_and(|f| f.section_by_name(".go.buildinfo").is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str, tls: Tls) -> (String, String, String, Tls) {
        ("ns".into(), "Deployment".into(), name.into(), tls)
    }

    #[test]
    fn a_pod_counts_under_its_best_process() {
        let mut order = [
            Tls::Other,
            Tls::Go,
            Tls::Hooked,
            Tls::Java,
            Tls::OpensslNotHooked,
        ];
        order.sort();
        assert_eq!(
            order,
            [
                Tls::Hooked,
                Tls::OpensslNotHooked,
                Tls::Go,
                Tls::Java,
                Tls::Other
            ]
        );
    }

    #[test]
    fn a_gone_workload_reads_zero() {
        let mut out = Coverage::from([(key("old", Tls::Go), 2), (key("api", Tls::Hooked), 1)]);
        merge(&mut out, Coverage::from([(key("api", Tls::Hooked), 3)]));
        assert_eq!(
            out,
            Coverage::from([(key("old", Tls::Go), 0), (key("api", Tls::Hooked), 3)])
        );
    }

    #[test]
    fn a_zero_count_is_dropped_on_the_next_scan() {
        let mut out = Coverage::from([(key("old", Tls::Go), 0), (key("api", Tls::Hooked), 3)]);
        merge(&mut out, Coverage::from([(key("api", Tls::Hooked), 3)]));
        assert_eq!(out, Coverage::from([(key("api", Tls::Hooked), 3)]));
    }

    #[test]
    fn this_test_binary_is_not_go() {
        assert!(!is_go("/proc/self/exe"));
        assert!(!is_go("/nonexistent"));
    }
}
