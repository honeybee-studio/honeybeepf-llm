mod aead;
pub(crate) mod agent_sessions;
mod background;
mod conn_filter;
#[cfg(feature = "k8s")]
pub(crate) mod coverage;
pub mod gotls;
pub mod http;
mod log_names;
mod probed;
pub mod processor;
pub(crate) mod unlisted;

use crate::telemetry::MatchedBy;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use aya::{
    Ebpf,
    maps::{HashMap as BpfHashMap, MapData, PerCpuArray},
};
use background::BackgroundCalls;
use conn_filter::ConnFilter;
use honeybeepf_llm_common::{LlmEventHeader, LlmStat};
use honeybeepf_llm_core::types::LlmDirection;
use log::{debug, info, warn};
use probed::{ListPids, ProbeLink, ProbedFiles, Release};
use processor::{CallContext, Outcome, StreamProcessor, UnparsedReason};

use crate::audit;
use crate::telemetry::Transport;
use regex::Regex;

use crate::probes::{
    DynamicProbe, IdentityResolver, Probe, ProcessInfo, TracepointConfig, attach_kprobe,
    attach_tracepoint, attach_uprobe, detach_uprobe,
    discovery::{
        DELETED, FileId, exe_link_target, exported_function_offsets, find_libraries_all,
        find_process_executables, resolve_host_path, static_function_offsets,
    },
    load_uprobe, maps,
    pinned::Pinned,
    spawn_ringbuf_handler_var,
};
// Re-export exec watch types and functions for lib.rs
pub use crate::probes::{
    ExecNotify, ExecPidQueue, LibOpenQueue, setup_exec_watch, setup_lib_open_watch,
};

// Timing constants
const CLEANUP_INTERVAL_SECS: u64 = 30; // How often to run cleanup
const CONNECTION_RETENTION_SECS: u64 = 300; // Keep idle connections for 5 minutes
/// An idle WebSocket or session event stream is kept longer: a voice or agent session waits between turns,
/// and a stream forgotten mid-session cannot be read again (a WebSocket's compression window is gone).
const WEBSOCKET_RETENTION_SECS: u64 = 3600;
/// A call whose answer has not begun is kept longer: nothing is sent while a provider works on a
/// non-streaming call, for up to 60 minutes.
const ANSWER_RETENTION_SECS: u64 = 3900;
/// Most connections kept for that, and the bytes they may hold together; past either the longest idle go.
const WAITING_MAX: usize = 1024;
const WAITING_MAX_BYTES: usize = 64 * 1024 * 1024;
const STATS_LOG_INTERVAL_SECS: u64 = 60; // How often to log event counters (only when changed)

/// Kernel-side event pipeline counters (LLM_STATS map), set once when the probe attaches.
static EVENT_STATS: OnceLock<PerCpuArray<MapData, u64>> = OnceLock::new();

/// Totals of the kernel event counters, summed over CPUs, in `LlmStat::ALL` order.
pub fn event_stats() -> Option<[u64; LlmStat::COUNT]> {
    let map = EVENT_STATS.get()?;
    let mut totals = [0u64; LlmStat::COUNT];
    for (i, total) in totals.iter_mut().enumerate() {
        let values = map.get(&(i as u32), 0).ok()?;
        *total = values.iter().sum();
    }
    Some(totals)
}

/// Log the kernel event counters as one line.
pub fn log_event_stats() {
    if let Some(totals) = event_stats() {
        let line = LlmStat::ALL
            .iter()
            .zip(totals.iter())
            .map(|(stat, v)| format!("{}={v}", stat.name()))
            .collect::<Vec<_>>()
            .join(" ");
        info!("[LLM stats] {line}");
    }
}

/// (entry program, return program, function); each pair only works together.
const REQUIRED_PROBES: [(&str, &str, &str); 2] = [
    ("probe_ssl_rw_enter", "probe_ssl_read_exit", "SSL_read"),
    ("probe_ssl_rw_enter", "probe_ssl_write_exit", "SSL_write"),
];

/// Handshake events are dropped in userspace; _ex variants are not in every OpenSSL build.
const OPTIONAL_PROBES: [(&str, &str, &str); 3] = [
    (
        "probe_ssl_do_handshake_enter",
        "probe_ssl_do_handshake_exit",
        "SSL_do_handshake",
    ),
    (
        "probe_ssl_rw_ex_enter",
        "probe_ssl_write_ex_exit",
        "SSL_write_ex",
    ),
    (
        "probe_ssl_rw_ex_enter",
        "probe_ssl_read_ex_exit",
        "SSL_read_ex",
    ),
];

/// (program, function) that ends a connection's stream; optional like the probes above.
const CLOSE_PROBE: (&str, &str) = ("probe_ssl_free", "SSL_free");

/// Clears an exiting thread's session entries; one per node, not per probed file.
const TASK_EXIT_PROBE: TracepointConfig = TracepointConfig {
    program_name: "probe_ssl_task_exit",
    category: "sched",
    name: "sched_process_exit",
};

/// Go `crypto/tls` programs, loaded at start so that a verifier rejection is logged on every node even
/// before a Go executable is attached.
const GO_TLS_PROGRAMS: [&str; 4] = [
    "probe_go_tls_write",
    "probe_go_tls_read_enter",
    "probe_go_tls_read_return",
    "probe_go_tls_close",
];

/// AEAD programs for a TLS library built into an executable: context init and cleanup, seal entry,
/// open entry and open return.
const AEAD_PROGRAMS: [&str; 5] = [
    "probe_aead_init",
    "probe_aead_cleanup",
    "probe_aead_seal",
    "probe_aead_open_enter",
    "probe_aead_open_exit",
];

/// Kernel functions that tie a sealed or opened record to its TCP socket, with their programs.
const AEAD_SOCKET_PROBES: [(&str, &str); 2] = [
    ("probe_aead_tcp_sendmsg", "tcp_sendmsg"),
    ("probe_aead_tcp_recvmsg", "tcp_recvmsg"),
];

/// Scans of one process: each AES-GCM table is filled at the first TLS handshake that uses its cipher.
const AEAD_SCANS: u32 = 20;
/// Scans at every poll; after them the wait doubles, so the last scan is about half an hour later.
const AEAD_DENSE_SCANS: u32 = 8;
/// Age of a process at its first scan: a loader relocates the table pointers before `main`.
const AEAD_SETTLE: Duration = Duration::from_millis(100);
/// Processes waiting for a scan; a burst of short-lived processes beyond it is not scanned.
const AEAD_PENDING: usize = 64;
/// How often a JVM's mappings are read for a netty-tcnative it loads at its first TLS connection, which may
/// come long after it started.
const JVM_RECHECK: Duration = Duration::from_secs(10);
/// JVMs watched at once; one beyond it is not.
const JVM_WATCH_MAX: usize = 4096;
/// JVMs watched per cgroup (a pod's container), so that no pod takes every slot.
const JVM_WATCH_PER_GROUP: usize = 32;
/// netty-tcnative mappings resolved per JVM check.
const TCNATIVE_MAPS_MAX: usize = 8;
/// Most connections followed at once, and per process once many are followed; the bytes of another one are
/// dropped. A process can forge any number of its own connections (SSL objects), and one process must neither
/// grow the map without end nor keep other processes' new connections out.
const MAX_STREAMS: usize = 65_536;
const BUSY_STREAMS: usize = 8_192;
const MAX_STREAMS_PER_PROCESS: usize = 1_024;
/// How long a process outside the namespace scope waits for its pod to join it before it is dropped.
const SCOPE_WAIT: Duration = Duration::from_secs(30);

/// Whether a process is in the namespace scope, by PID.
pub type InScope = Arc<dyn Fn(u32) -> bool + Send + Sync>;

/// Every function in the probe tables, resolved in one pass over the file's symbols.
const PROBED_FUNCTIONS: [&str; 6] = [
    "SSL_read",
    "SSL_write",
    "SSL_do_handshake",
    "SSL_write_ex",
    "SSL_read_ex",
    "SSL_free",
];

/// GnuTLS functions and the OpenSSL function whose probes each takes: the same arguments (session, buffer,
/// length) and the byte count returned. `gnutls_handshake` returns 0 on success, so it is not probed.
const GNUTLS_FUNCTIONS: [(&str, &str); 3] = [
    ("gnutls_record_recv", "SSL_read"),
    ("gnutls_record_send", "SSL_write"),
    ("gnutls_deinit", "SSL_free"),
];

/// A TLS library a process maps, told apart by its file name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TlsLibrary {
    OpenSsl,
    GnuTls,
    /// The BoringSSL that Netty unpacks and loads (netty-tcnative, also shaded in gRPC): its SSL functions
    /// are only in `.symtab`, and the file is often deleted once loaded.
    Tcnative,
}

/// The TLS library at `path`, by its name; a deleted library reached through `/proc/<pid>/map_files` is
/// named by that link's target.
fn tls_library(path: &str) -> Option<TlsLibrary> {
    let target = path
        .contains("/map_files/")
        .then(|| std::fs::read_link(path).ok())
        .flatten();
    let path = target.as_deref().unwrap_or(std::path::Path::new(path));
    tls_library_named(path.file_name()?.to_str()?)
}

fn tls_library_named(name: &str) -> Option<TlsLibrary> {
    if name.starts_with("libssl.so") {
        Some(TlsLibrary::OpenSsl)
    } else if name.starts_with("libgnutls.so") {
        Some(TlsLibrary::GnuTls)
    } else if name.contains("netty_tcnative") {
        Some(TlsLibrary::Tcnative)
    } else {
        None
    }
}

pub(crate) fn is_tls_library(name: &str) -> bool {
    tls_library_named(name).is_some()
}

fn is_jvm(name: &str) -> bool {
    name.starts_with("libjvm.so")
}

/// Whether the probes use a mapped file of this name: a TLS library, or the JVM's, which may load one later.
pub(crate) fn uses_library(name: &str) -> bool {
    is_tls_library(name) || is_jvm(name)
}

/// Attach the SSL probes to `libssl_path`; `Ok(None)` if it does not export SSL_read and SSL_write.
fn attach_probes_to_path(bpf: &mut Ebpf, libssl_path: &str) -> Result<Option<Vec<ProbeLink>>> {
    let offsets = exported_function_offsets(libssl_path, &PROBED_FUNCTIONS)?;
    attach_ssl_probes(bpf, libssl_path, &offsets)
}

/// Attach the SSL probes to the GnuTLS functions of `path`; `Ok(None)` if it does not export them.
fn attach_gnutls(bpf: &mut Ebpf, path: &str) -> Result<Option<Vec<ProbeLink>>> {
    let names = GNUTLS_FUNCTIONS.map(|(gnutls, _)| gnutls);
    let found = exported_function_offsets(path, &names)?;
    let offsets = GNUTLS_FUNCTIONS
        .iter()
        .filter_map(|(gnutls, ssl)| Some((*ssl, *found.get(gnutls)?)))
        .collect();
    attach_ssl_probes(bpf, path, &offsets)
}

/// Attach the SSL probes to netty-tcnative, by its exported functions or else its `.symtab`.
fn attach_tcnative(bpf: &mut Ebpf, path: &str) -> Result<Option<Vec<ProbeLink>>> {
    let exported = exported_function_offsets(path, &PROBED_FUNCTIONS)?;
    if let Some(links) = attach_ssl_probes(bpf, path, &exported)? {
        return Ok(Some(links));
    }
    let listed = static_function_offsets(path, &PROBED_FUNCTIONS)?;
    attach_ssl_probes(bpf, path, &listed)
}

/// Attach the SSL probes to an executable with OpenSSL linked in but not exported, found by its `.symtab`
/// (Python builds of python-build-standalone, as uv installs); `Ok(None)` if it lists no SSL_read and SSL_write.
fn attach_static_openssl(bpf: &mut Ebpf, path: &str) -> Result<Option<Vec<ProbeLink>>> {
    let offsets = static_function_offsets(path, &PROBED_FUNCTIONS)?;
    attach_ssl_probes(bpf, path, &offsets)
}

/// Attach the SSL probes at `offsets` in `libssl_path`: the links, or `None` without SSL_read and SSL_write.
fn attach_ssl_probes(
    bpf: &mut Ebpf,
    libssl_path: &str,
    offsets: &HashMap<&str, u64>,
) -> Result<Option<Vec<ProbeLink>>> {
    let Some(required) = REQUIRED_PROBES
        .iter()
        .map(|&(enter, exit, func)| offsets.get(func).map(|&off| (enter, exit, func, off)))
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(None);
    };

    // Roll back on failure so a retry on the same file doesn't stack duplicate probes.
    let mut attached = Vec::with_capacity(REQUIRED_PROBES.len() * 2);
    for (enter, exit, func, offset) in required {
        for prog in [enter, exit] {
            match attach_uprobe(bpf, prog, func, libssl_path, offset) {
                Ok(link) => attached.push((prog, link)),
                Err(e) => {
                    for (prog, link) in attached {
                        if let Err(de) = detach_uprobe(bpf, prog, link) {
                            warn!("Failed to roll back {prog} on {libssl_path}: {de}");
                        }
                    }
                    return Err(e);
                }
            }
        }
    }

    for (enter, exit, func) in OPTIONAL_PROBES {
        let Some(&offset) = offsets.get(func) else {
            continue;
        };
        let Ok(link) = attach_uprobe(bpf, enter, func, libssl_path, offset) else {
            continue;
        };
        match attach_uprobe(bpf, exit, func, libssl_path, offset) {
            Ok(exit_link) => attached.extend([(enter, link), (exit, exit_link)]),
            Err(_) => {
                let _ = detach_uprobe(bpf, enter, link);
            }
        }
    }

    // Without it a connection's stream is only dropped after CONNECTION_RETENTION_SECS idle.
    let (prog, func) = CLOSE_PROBE;
    match offsets
        .get(func)
        .context("not exported")
        .and_then(|&offset| attach_uprobe(bpf, prog, func, libssl_path, offset))
    {
        Ok(link) => attached.push((prog, link)),
        Err(e) => warn!("{func} not probed in {libssl_path}: {e}"),
    }

    Ok(Some(attached))
}

/// Attach the Go `crypto/tls` probes to the Go executable at `path`: `Ok(None)` if it has no
/// `crypto/tls` this agent can probe, else the links, the Go version and the number of returns probed in `Read`.
fn attach_go_tls(bpf: &mut Ebpf, path: &str) -> Result<Option<(Vec<ProbeLink>, String, usize)>> {
    // An executable whose Go tables cannot be read is left unprobed, not failed: nothing was attached.
    let targets = match gotls::inspect(path) {
        Ok(Some(targets)) => targets,
        Ok(None) => return Ok(None),
        Err(e) => {
            info!("Go executable not probed, its function tables could not be read: {path}: {e:#}");
            return Ok(None);
        }
    };
    let [write, read_enter, read_return, close] = GO_TLS_PROGRAMS;
    let mut sites = vec![
        (write, "crypto/tls.(*Conn).Write", targets.write),
        (read_enter, "crypto/tls.(*Conn).Read", targets.read),
    ];
    sites.extend(
        targets
            .read_returns
            .iter()
            .map(|&off| (read_return, "crypto/tls.(*Conn).Read return", off)),
    );
    // Roll back on failure, as for libssl, so a retry does not stack duplicate probes.
    let mut attached = Vec::with_capacity(sites.len());
    for (prog, func, offset) in sites {
        match attach_uprobe(bpf, prog, func, path, offset) {
            Ok(link) => attached.push((prog, link)),
            Err(e) => {
                for (prog, link) in attached {
                    if let Err(de) = detach_uprobe(bpf, prog, link) {
                        warn!("Failed to roll back {prog} on {path}: {de}");
                    }
                }
                return Err(e);
            }
        }
    }
    // Without it a connection's stream is only dropped after CONNECTION_RETENTION_SECS idle.
    match targets.close {
        Some(offset) => match attach_uprobe(bpf, close, "crypto/tls.(*Conn).Close", path, offset) {
            Ok(link) => attached.push((close, link)),
            Err(e) => warn!("crypto/tls.(*Conn).Close not probed in {path}: {e}"),
        },
        None => warn!("crypto/tls.(*Conn).Close not found in {path}"),
    }
    Ok(Some((
        attached,
        targets.version,
        targets.read_returns.len(),
    )))
}

/// One opened file per distinct file not in `known`, preferring host paths over `/proc/<pid>/root`; a
/// path that does not open, as when its process is gone, gives way to the next path to the same file.
fn unique_new_files<'a>(
    paths: impl IntoIterator<Item = &'a String>,
    known: &HashSet<FileId>,
) -> Vec<(&'a str, Pinned, FileId)> {
    let mut paths: Vec<&String> = paths.into_iter().collect();
    paths.sort_by_key(|p| p.starts_with("/proc/"));
    let mut out: Vec<(&str, Pinned, FileId)> = Vec::new();
    for path in paths {
        let opened = Pinned::open(path).inspect_err(|e| crate::probes::note_out_of_files(e));
        let Ok(file) = opened else {
            continue;
        };
        let Some(id) = file.id() else {
            continue;
        };
        if !known.contains(&id) && !out.iter().any(|(_, _, seen)| *seen == id) {
            out.push((path, file, id));
        }
    }
    out
}

pub struct LlmProbe {
    /// Files already tried (attached, failed or exporting no SSL functions), so each is attempted once.
    known_targets: Arc<Mutex<HashSet<FileId>>>,
    /// Files the SSL probes are attached to, for the per-pod TLS coverage.
    attached: Arc<Mutex<HashSet<FileId>>>,
    /// Also probe main executables with OpenSSL built in (official Node.js builds) or Go crypto/tls; the AEAD
    /// scan runs only on these.
    executables: bool,
    /// Set when executables are also scanned for the AEAD tables of a built-in BoringSSL or aws-lc.
    aead: Option<Mutex<AeadScans>>,
    /// JVMs by PID, with when their mappings are next read for a netty-tcnative.
    jvms: Mutex<HashMap<u32, Instant>>,
    /// The cgroup of each watched JVM, for the per-pod limit.
    jvm_groups: Mutex<HashMap<u32, String>>,
    /// The probes on each file, which come off once it is no longer used.
    probed: Mutex<ProbedFiles>,
}

/// A process whose executable no SSL or Go probe fits, scanned until its AEAD tables show.
struct AeadPending {
    pid: u32,
    path: String,
    id: FileId,
    queued: Instant,
    scans: u32,
    /// Polls to skip before the next scan.
    wait: u32,
}

/// Whether the processes of an executable file have their memory scanned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileScan {
    /// No BoringSSL or aws-lc in the file, or no table at its first scan.
    Skip,
    Scan,
    /// A table filled at run time was found, so every table of the file is known.
    Done,
}

#[derive(Default)]
struct AeadScans {
    /// Executable names to scan; empty scans every executable with the library built in.
    names: Vec<String>,
    /// With a namespace scope, whether a process is in it: only those have their memory read.
    in_scope: Option<InScope>,
    pending: Vec<AeadPending>,
    files: HashMap<FileId, FileScan>,
    /// Tables found in each file; its other processes share them.
    found: HashSet<(FileId, aead::Table)>,
    /// (file, program, offset) of each attached probe, since tables share functions.
    attached: HashSet<(FileId, &'static str, u64)>,
    /// Whether the socket probes attached; `None` until the first table is found.
    socket_probes: Option<bool>,
}

/// Folders a version-named executable sits in under its program's folder (`claude/versions/2.1.328`).
const VERSION_DIRS: [&str; 4] = ["versions", "version", "releases", "bin"];

/// Whether the executable at `path` is one of `names`, with or without its extension (`claude.exe`). A
/// file named only by its version (`~/.local/share/claude/versions/2.1.328`) is named by its program's folder.
fn named(names: &[String], path: &str) -> bool {
    // A removed executable is reached through /proc/<pid>/exe: its name is that link's target.
    let target = exe_link_target(path);
    let path = target.as_deref().unwrap_or(path);
    let mut parts = path.rsplit('/').filter(|p| !p.is_empty());
    let file = parts.next().unwrap_or(path);
    let stem = file.split('.').next().unwrap_or(file);
    let program = (!file.contains(|c: char| c.is_ascii_alphabetic()))
        .then(|| parts.find(|dir| !VERSION_DIRS.contains(dir)))
        .flatten();
    names.is_empty()
        || names
            .iter()
            .any(|n| n == file || n == stem || program == Some(n.as_str()))
}

impl LlmProbe {
    /// `aead`: scan executables for AEAD tables, only those named when the list is not empty.
    pub fn new(
        executables: bool,
        detect_by_shape: bool,
        aead: Option<Vec<String>>,
        in_scope: Option<InScope>,
    ) -> Self {
        // Shape detection is read by the host-blind parser globals, so push it once here.
        http::set_detect_by_shape(detect_by_shape);
        if detect_by_shape {
            warn!(
                "LLM detection by request shape is on (experimental): unlisted hosts are recorded by path and usage shape"
            );
        }
        Self {
            known_targets: Arc::new(Mutex::new(HashSet::new())),
            attached: Arc::new(Mutex::new(HashSet::new())),
            executables,
            aead: aead.map(|names| {
                Mutex::new(AeadScans {
                    names,
                    in_scope,
                    ..AeadScans::default()
                })
            }),
            jvms: Mutex::new(HashMap::new()),
            jvm_groups: Mutex::new(HashMap::new()),
            probed: Mutex::default(),
        }
    }

    /// Watch `pid` for a netty-tcnative if it runs a JVM.
    fn watch_jvm(&self, pid: u32, libs: &HashSet<String>) {
        let jvm = libs.iter().any(|p| {
            std::path::Path::new(p)
                .file_name()
                .and_then(|f| f.to_str())
                .is_some_and(is_jvm)
        });
        if jvm {
            self.admit_jvm(pid, Instant::now());
        }
    }

    /// Watch `pid` unless all slots, or its cgroup's share of them, are taken.
    fn admit_jvm(&self, pid: u32, now: Instant) {
        let mut jvms = self
            .jvms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if jvms.contains_key(&pid) || jvms.len() >= JVM_WATCH_MAX {
            return;
        }
        let group = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap_or_default();
        let mut groups = self
            .jvm_groups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if groups.values().filter(|g| **g == group).count() < JVM_WATCH_PER_GROUP {
            groups.insert(pid, group);
            jvms.insert(pid, now);
        }
    }

    /// Watch the JVMs already running, whose netty-tcnative may be loaded or deleted by now.
    fn watch_running_jvms(&self) {
        let Ok(procs) = procfs::process::all_processes() else {
            return;
        };
        let now = Instant::now();
        for process in procs.flatten() {
            let jvm = maps::of(process.pid as u32)
                .is_ok_and(|mut maps| maps.any(|m| m.file_name().is_some_and(is_jvm)));
            if jvm {
                self.admit_jvm(process.pid as u32, now);
            }
        }
    }

    /// Read the mappings of the JVMs due for it and attach to a netty-tcnative they loaded. A JVM stays
    /// watched until it exits, as gRPC and Netty can each load their own copy.
    fn check_jvms(&self, bpf: &mut Ebpf) {
        let now = Instant::now();
        let due: Vec<u32> = {
            let mut jvms = self
                .jvms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            jvms.retain(|pid, _| std::path::Path::new(&format!("/proc/{pid}")).exists());
            self.jvm_groups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retain(|pid, _| jvms.contains_key(pid));
            jvms.iter()
                .filter(|&(_, &next)| next <= now)
                .map(|(&pid, _)| pid)
                .collect()
        };
        for pid in due {
            let tcnative = tcnative_mappings(pid);
            if !tcnative.is_empty() {
                let paths: Vec<&String> = tcnative.iter().collect();
                self.attach_tcnative_of(bpf, pid, &paths);
            }
            self.jvms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(pid, now + JVM_RECHECK);
        }
    }

    /// Attach to the netty-tcnative files `pid` maps.
    fn attach_tcnative_of(&self, bpf: &mut Ebpf, pid: u32, paths: &[&String]) {
        let results = attach_new_files(&self.known_targets, paths.iter().copied(), |path, id| {
            let links = attach_tcnative(bpf, path)?;
            Ok(self.keep(id, path, links, Release::Unused))
        });
        log_libraries(results, pid);
    }

    /// Note the probes put on the file open at `path`; whether there are any.
    fn keep(
        &self,
        id: FileId,
        path: &str,
        links: Option<Vec<ProbeLink>>,
        release: Release,
    ) -> bool {
        let Some(links) = links else { return false };
        self.probed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .add(id, path, links, release);
        self.attached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id);
        true
    }

    /// Take the probes off files no longer used, so the kernel can free them. Returns whether one was forgotten: a
    /// process that began to use it while its probes came off was taken for probed.
    fn release_unused(&self, bpf: &mut Ebpf, now: Instant, pids: ListPids) -> bool {
        let released = self
            .probed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .poll(bpf, now, pids);
        let forget = |(id, _open): (FileId, std::fs::File)| self.forget(id);
        released.into_iter().map(forget).count() > 0
    }

    /// Treat the file as never seen, so that it, or a new file with its inode number, is probed when it is used.
    fn forget(&self, id: FileId) {
        for set in [&self.known_targets, &self.attached] {
            set.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&id);
        }
        if let Some(scans) = &self.aead {
            scans
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .forget(id);
        }
    }

    /// Queue the process for an AEAD scan unless a probe is attached to its executable already, or
    /// `limit` processes wait.
    fn queue_aead_scan(&self, bpf: &mut Ebpf, pid: u32, path: &str, limit: usize) {
        let Some(scans) = &self.aead else { return };
        let Some(id) = Pinned::open(path).ok().and_then(|file| file.id()) else {
            return;
        };
        let probed = self
            .attached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&id);
        let mut scans = scans
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if probed || scans.socket_probes == Some(false) {
            return;
        }
        if scans.files.get(&id) == Some(&FileScan::Done) {
            // Its probes are live in every process of the file; only the sockets are left to learn.
            track_receives(bpf, pid);
        } else if scans.pending.len() < limit
            && scans.pending.iter().all(|p| p.pid != pid)
            && scans.should_scan(id, path)
        {
            let mut process = AeadPending {
                pid,
                path: path.to_owned(),
                id,
                queued: Instant::now(),
                scans: 0,
                wait: 0,
            };
            scans.skip_known_tables(bpf, &mut process);
            scans.pending.push(process);
        }
    }

    fn attach_new<'a, I>(&self, bpf: &mut Ebpf, paths: I) -> Vec<(&'a str, FileId, Result<bool>)>
    where
        I: IntoIterator<Item = &'a String> + Clone,
    {
        // Told apart by name: the file the attach reads is opened under another path.
        let of = |kind| {
            paths
                .clone()
                .into_iter()
                .filter(move |p| tls_library(p).unwrap_or(TlsLibrary::OpenSsl) == kind)
                .collect::<Vec<_>>()
        };
        // netty-tcnative is left to the JVM watch.
        let (openssl, gnutls) = (of(TlsLibrary::OpenSsl), of(TlsLibrary::GnuTls));
        let mut results = attach_new_files(&self.known_targets, openssl, |path, id| {
            let links = attach_probes_to_path(bpf, path)?;
            Ok(self.keep(id, path, links, Release::Deleted))
        });
        results.extend(attach_new_files(&self.known_targets, gnutls, |path, id| {
            let links = attach_gnutls(bpf, path)?;
            Ok(self.keep(id, path, links, Release::Deleted))
        }));
        results
    }
}

/// The TLS code probed in a main executable.
enum ExeTls {
    OpenSsl,
    /// Go version and the number of returns probed in `(*Conn).Read`.
    Go(String, usize),
}

impl LlmProbe {
    /// Like `attach_new` for main executables: exported OpenSSL first, then Go `crypto/tls`, then OpenSSL
    /// listed only in `.symtab`.
    fn attach_new_exes<'a, I>(
        &self,
        bpf: &mut Ebpf,
        paths: I,
    ) -> Vec<(&'a str, FileId, Result<Option<ExeTls>>)>
    where
        I: IntoIterator<Item = &'a String> + Clone,
    {
        let mut go = HashMap::new();
        let results = attach_new_files(&self.known_targets, paths, |path, id| {
            let mut links = attach_probes_to_path(bpf, path)?;
            if links.is_none()
                && let Some((found, version, returns)) = attach_go_tls(bpf, path)?
            {
                go.insert(id, (version, returns));
                links = Some(found);
            }
            if links.is_none() {
                links = attach_static_openssl(bpf, path)?;
            }
            Ok(self.keep(id, path, links, Release::Deleted))
        });
        results
            .into_iter()
            .map(|(path, id, result)| {
                let result = result.map(|ok| {
                    ok.then(|| {
                        go.remove(&id)
                            .map_or(ExeTls::OpenSsl, |(v, n)| ExeTls::Go(v, n))
                    })
                });
                (path, id, result)
            })
            .collect()
    }
}

/// Try each file not tried before, holding the lock only to pick candidates and record them. `attach` gets
/// the path of the file as opened here, so the file it reads is the file its probes go on.
fn attach_new_files<'a, I>(
    known: &Mutex<HashSet<FileId>>,
    paths: I,
    mut attach: impl FnMut(&str, FileId) -> Result<bool>,
) -> Vec<(&'a str, FileId, Result<bool>)>
where
    I: IntoIterator<Item = &'a String> + Clone,
{
    let candidates = {
        let known = known
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        unique_new_files(paths, &known)
    };
    let mut out = Vec::new();
    for (path, file, id) in candidates {
        let result = attach(&file.path(), id);
        known
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id);
        out.push((path, id, result));
    }
    out
}

/// Paths to the netty-tcnative files `pid` maps, at most `TCNATIVE_MAPS_MAX`: only the mappings of that name are
/// resolved, so a process with many mappings costs one read of its maps. A deleted file is reached through
/// `/proc/<pid>/map_files`.
fn tcnative_mappings(pid: u32) -> Vec<String> {
    let Ok(maps) = maps::of(pid) else {
        return Vec::new();
    };
    let is_tcnative = |name: &str| tls_library_named(name) == Some(TlsLibrary::Tcnative);
    let mut paths: Vec<String> = Vec::new();
    // Counted before any path is resolved, so a process naming many mappings costs no more.
    for map in maps
        .filter(|m| m.file_name().is_some_and(is_tcnative))
        .take(TCNATIVE_MAPS_MAX)
    {
        let path = if map.name.to_string_lossy().ends_with(DELETED) {
            map.link(pid)
        } else {
            resolve_host_path(pid as i32, &map.name)
                .to_string_lossy()
                .into_owned()
        };
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

/// Log each library a process loaded after start, attached or not.
fn log_libraries(results: Vec<(&str, FileId, Result<bool>)>, pid: u32) {
    for (path, id, result) in results {
        match result {
            Ok(true) => audit::attach(
                library_kind(path),
                path,
                id.ino(),
                &format!("loaded later, PID {pid}"),
            ),
            Ok(false) => audit::attach_failed(path, &"SSL_read/SSL_write not exported"),
            Err(e) => audit::attach_failed(path, &e),
        }
    }
}

/// Most executables have no TLS code to probe, so only an attach or an error gets a log line.
fn log_executable(path: &str, id: FileId, result: Result<Option<ExeTls>>) {
    match result {
        Ok(Some(ExeTls::OpenSsl)) => {
            audit::attach("exe_openssl", path, id.ino(), "built-in OpenSSL")
        }
        Ok(Some(ExeTls::Go(version, returns))) => audit::attach(
            "exe_go",
            path,
            id.ino(),
            &format!("{version}, crypto/tls, {returns} Read returns"),
        ),
        Ok(None) => {}
        Err(e) => audit::attach_failed(path, &e),
    }
}

/// Track the TCP receives of `pid`, so a cipher context it keys is bound to the socket just read.
fn track_receives(bpf: &mut Ebpf, pid: u32) {
    let tracked = bpf
        .map_mut("AEAD_TGIDS")
        .context("AEAD_TGIDS map not found")
        .and_then(|map| Ok(BpfHashMap::<_, u32, u8>::try_from(map)?))
        .and_then(|mut map| Ok(map.insert(pid, 1, 0)?));
    if let Err(e) = tracked {
        debug!("TCP receives of PID {pid} not tracked: {e:#}");
    }
}

impl AeadScans {
    /// Whether processes of the file are scanned: it is named (when names are set), has a BoringSSL or
    /// aws-lc built in, and not all of its tables are known. The file is read once, no process memory.
    fn should_scan(&mut self, id: FileId, path: &str) -> bool {
        named(&self.names, path)
            && *self.files.entry(id).or_insert_with(|| {
                if aead::has_library(path) {
                    FileScan::Scan
                } else {
                    FileScan::Skip
                }
            }) == FileScan::Scan
    }

    /// The constant tables of a file are known from its first scan: only the tables this process fills
    /// are left to find.
    fn skip_known_tables(&self, bpf: &mut Ebpf, p: &mut AeadPending) {
        if p.scans == 0 && self.found.iter().any(|(file, _)| *file == p.id) {
            track_receives(bpf, p.pid);
            p.scans = 1;
        }
    }

    /// The pending processes whose memory may be read. One outside the namespace scope is kept back unread:
    /// a new pod's process waits up to `SCOPE_WAIT` for the pod watcher to add its pod.
    fn readable_pending(&mut self) -> Vec<AeadPending> {
        let pending = std::mem::take(&mut self.pending);
        let Some(in_scope) = self.in_scope.clone() else {
            return pending;
        };
        let (readable, outside): (Vec<_>, Vec<_>) =
            pending.into_iter().partition(|p| in_scope(p.pid));
        self.pending.extend(outside.into_iter().filter(|p| {
            p.queued.elapsed() < SCOPE_WAIT
                && std::path::Path::new(&format!("/proc/{}", p.pid)).exists()
        }));
        readable
    }

    fn forget(&mut self, id: FileId) {
        self.files.remove(&id);
        self.found.retain(|(file, _)| *file != id);
        self.attached.retain(|(file, ..)| *file != id);
    }

    /// Scan each process that is due and probe the tables found.
    fn scan_pending(&mut self, bpf: &mut Ebpf, probed: &Mutex<ProbedFiles>) {
        for mut p in self.readable_pending() {
            if self.files.get(&p.id) != Some(&FileScan::Scan) {
                continue;
            }
            self.skip_known_tables(bpf, &mut p);
            if p.wait > 0 || (p.scans == 0 && p.queued.elapsed() < AEAD_SETTLE) {
                p.wait = p.wait.saturating_sub(1);
                if std::path::Path::new(&format!("/proc/{}", p.pid)).exists() {
                    self.pending.push(p);
                }
                continue;
            }
            // The first scan covers all data of the file, where a library keeps its constant tables;
            // later ones only what the process wrote.
            let started = Instant::now();
            let tables = match aead::scan(p.pid, p.id.ino(), p.scans > 0) {
                Ok(tables) => tables,
                Err(e) => {
                    info!("AEAD scan of PID {} ({}) not done: {e:#}", p.pid, p.path);
                    continue;
                }
            };
            debug!(
                "AEAD scan {} of PID {} ({}) took {:?}, {} tables",
                p.scans,
                p.pid,
                p.path,
                started.elapsed(),
                tables.len()
            );
            p.scans += 1;
            if p.scans == 1 {
                if tables.is_empty() {
                    self.files.insert(p.id, FileScan::Skip);
                    continue;
                }
                track_receives(bpf, p.pid);
            }
            for &table in &tables {
                if !self.found.insert((p.id, table)) {
                    continue;
                }
                match self.attach(bpf, &p, &table, probed) {
                    Ok(0) => {}
                    Ok(_) => audit::attach(
                        "exe_aead",
                        &p.path,
                        p.id.ino(),
                        &format!(
                            "built-in {}, seal {:#x}, open {:#x}, PID {}",
                            table.library.name(),
                            table.seal,
                            table.open,
                            p.pid
                        ),
                    ),
                    Err(e) => audit::attach_failed(&p.path, &e),
                }
            }
            if tables.iter().any(|t| t.filled_at_run_time) {
                self.files.insert(p.id, FileScan::Done);
                continue;
            }
            if p.scans < AEAD_SCANS && self.socket_probes != Some(false) {
                p.wait = (1 << p.scans.saturating_sub(AEAD_DENSE_SCANS)) - 1;
                self.pending.push(p);
            }
        }
    }
}

impl AeadScans {
    /// Attach the programs to the table's functions not probed yet; returns how many were attached.
    fn attach(
        &mut self,
        bpf: &mut Ebpf,
        p: &AeadPending,
        table: &aead::Table,
        probed: &Mutex<ProbedFiles>,
    ) -> Result<usize> {
        if self.socket_probes.is_none() {
            let attached = AEAD_SOCKET_PROBES
                .iter()
                .try_for_each(|(prog, func)| attach_kprobe(bpf, prog, func));
            self.socket_probes = Some(attached.is_ok());
            attached.context("AEAD probes need tcp_sendmsg and tcp_recvmsg")?;
        }
        if self.socket_probes != Some(true) {
            return Ok(0);
        }
        // Checked and attached through one open file: the process cannot swap its executable in between.
        let exe = Pinned::open(&format!("/proc/{}/exe", p.pid))?;
        if exe.id() != Some(p.id) || !table.starts_functions(exe.file()) {
            bail!("PID {}'s executable changed since its scan", p.pid);
        }
        let [init, cleanup, seal, open_enter, open_exit] = AEAD_PROGRAMS;
        // Seal and open come first: they work without the other two.
        let sites = [
            (seal, "AEAD seal", table.seal),
            (open_enter, "AEAD open", table.open),
            (open_exit, "AEAD open", table.open),
            (init, "AEAD init", table.init[0]),
            (init, "AEAD init", table.init[1]),
            (cleanup, "AEAD cleanup", table.cleanup),
        ];
        let mut attached = 0;
        for (prog, func, offset) in sites {
            if offset != 0 && self.attached.insert((p.id, prog, offset)) {
                let link = attach_uprobe(bpf, prog, func, &exe.path(), offset)?;
                probed
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .add(p.id, &exe.path(), vec![(prog, link)], Release::Deleted);
                attached += 1;
            }
        }
        Ok(attached)
    }
}

impl DynamicProbe for LlmProbe {
    fn poll(&self, bpf: &mut Ebpf) -> bool {
        self.check_jvms(bpf);
        if let Some(scans) = &self.aead {
            scans
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .scan_pending(bpf, &self.probed);
        }
        self.release_unused(bpf, Instant::now(), &probed::all_pids)
    }

    fn on_exec(&self, bpf: &mut Ebpf, process_info: &ProcessInfo) -> Result<()> {
        let ssl_libs = process_info
            .libs
            .iter()
            .filter(|path| tls_library(path).is_some());
        log_libraries(self.attach_new(bpf, ssl_libs), process_info.pid);
        self.watch_jvm(process_info.pid, &process_info.libs);

        let exe = process_info.exe.iter().filter(|_| self.executables);
        for (path, id, result) in self.attach_new_exes(bpf, exe) {
            log_executable(path, id, result);
        }
        if let Some(path) = process_info.exe.as_ref().filter(|_| self.executables) {
            self.queue_aead_scan(bpf, process_info.pid, path, AEAD_PENDING);
        }
        Ok(())
    }
}

/// (pid, SSL*): one stream per TLS connection, whichever threads read and write it.
type StreamKey = (u32, u64);
type StreamMap = Arc<Mutex<HashMap<StreamKey, StreamProcessor>>>;
/// Locked after the StreamMap whenever both are held.
type BackgroundMap = Arc<Mutex<BackgroundCalls>>;

/// Whether a new connection of `pid` is past the limits. Counting a process's connections walks the map, so it
/// is done only once many are followed.
fn over_stream_limit(streams: &HashMap<StreamKey, StreamProcessor>, pid: u32) -> bool {
    streams.len() >= MAX_STREAMS
        || streams.len() >= BUSY_STREAMS
            && streams.keys().filter(|(p, _)| *p == pid).count() >= MAX_STREAMS_PER_PROCESS
}

/// Run parser code for one connection; None if it panicked. A parser bug must not stop the reader for the whole
/// node: the caller drops this one connection instead.
fn guarded(parse: impl FnOnce() -> Outcome) -> Option<Outcome> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(parse)).ok()
}

/// Feed one ringbuf event to its connection's stream, or end the stream on SSL_free. A stream left unread is
/// forgotten, and with `filter` the kernel drops its connection's later calls.
fn route_event(
    streams: &mut HashMap<StreamKey, StreamProcessor>,
    background: &mut BackgroundCalls,
    header: &LlmEventHeader,
    data: &[u8],
    transport: Transport,
    filter: Option<&mut ConnFilter>,
    // Called only for events that use it: a pod lookup miss reads /proc.
    #[cfg(feature = "k8s")] pod_info: impl FnOnce() -> Option<Arc<crate::k8s::PodInfo>>,
) -> Outcome {
    let key = (header.metadata.pid, header.ssl_ptr);
    // On cgroup v1 a pod is looked up through the process, which may have exited since its last event.
    #[cfg(feature = "k8s")]
    let pod_info = |stream: &StreamProcessor| pod_info().or_else(|| stream.pod());
    if header.closed != 0 {
        return match streams.remove(&key) {
            Some(mut stream) if stream.is_llm() => {
                let ctx = CallContext {
                    pid: header.metadata.pid,
                    #[cfg(feature = "k8s")]
                    pod_info: pod_info(&stream),
                    matched: MatchedBy::Unknown,
                };
                guarded(|| stream.close(&ctx)).unwrap_or_else(|| {
                    StreamProcessor::count_unparsed(UnparsedReason::ParserFailed, &ctx)
                })
            }
            _ => Outcome::Pending,
        };
    }
    if data.is_empty() || (!streams.contains_key(&key) && over_stream_limit(streams, key.0)) {
        return Outcome::Pending;
    }
    let stream = streams.entry(key).or_default();
    stream.set_transport(transport);
    let ctx = CallContext {
        pid: header.metadata.pid,
        #[cfg(feature = "k8s")]
        pod_info: pod_info(stream),
        matched: MatchedBy::Unknown,
    };
    let outcome = guarded(|| {
        stream.handle_fragment(
            LlmDirection::from(header.rw),
            data,
            header.offset,
            header.len,
            header.truncated != 0,
            background,
            &ctx,
        )
    });
    let Some(outcome) = outcome else {
        streams.remove(&key);
        if let Some(filter) = filter {
            filter.skip_connection(header);
        }
        return StreamProcessor::count_unparsed(UnparsedReason::ParserFailed, &ctx);
    };
    if stream.take_skip() {
        streams.remove(&key);
        if let Some(filter) = filter {
            filter.skip_connection(header);
        }
    }
    outcome
}

/// Parse plaintext (non-TLS) capture records with the same stream machinery as the SSL path. The
/// records already belong to watched providers, so no connection filter runs; a `closed` record
/// (sent on TCP close) ends the stream, and idle streams are swept like the SSL ones.
#[cfg(feature = "k8s")]
pub(crate) fn spawn_plaintext_parser(bpf: &mut Ebpf, resolver: IdentityResolver) -> Result<()> {
    let state: StreamMap = Arc::new(Mutex::new(HashMap::new()));
    let background: BackgroundMap = Arc::default();
    let handler_state = state.clone();
    let handler_background = background.clone();
    spawn_ringbuf_handler_var(
        bpf,
        "PLAIN_EVENTS",
        move |header: &LlmEventHeader, data: &[u8]| {
            debug!(
                target: "honeybeepf_llm::plaintext",
                "plain record: pid={} stream={:#x} rw={} len={} closed={}",
                header.metadata.pid, header.ssl_ptr, header.rw, data.len(), header.closed
            );
            let mut map = handler_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut calls = handler_background
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            route_event(
                &mut map,
                &mut calls,
                header,
                data,
                Transport::Plain,
                None,
                || resolver.resolve_pod(header.metadata.pid, header.metadata.cgroup_id),
            );
        },
    )?;
    start_cleanup_task(state, background);
    Ok(())
}

impl Probe for LlmProbe {
    fn attach(&self, bpf: &mut Ebpf, _resolver: IdentityResolver) -> Result<()> {
        http::report_provider_config();
        let targets = find_all_targets()?;

        // Keep going: libssl opened later is attached by re-discovery and needs the reader below.
        if targets.is_empty() {
            warn!("No libssl loaded yet; waiting for processes that load it.");
        }

        let stats = PerCpuArray::try_from(
            bpf.take_map("LLM_STATS")
                .context("Failed to get LLM_STATS map")?,
        )?;
        let _ = EVENT_STATS.set(stats);

        // Without it, every thread killed inside an SSL call keeps its session map entries until restart.
        if let Err(e) = attach_tracepoint(bpf, TASK_EXIT_PROBE) {
            warn!("{e:#}; session entries of killed threads are not cleared");
        }
        for prog in GO_TLS_PROGRAMS {
            if let Err(e) = load_uprobe(bpf, prog) {
                warn!("Go TLS probe {prog} failed to load: {e:#}");
            }
        }
        if let Some(scans) = &self.aead {
            let names = &scans
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .names;
            warn!(
                "AEAD probes for built-in BoringSSL and aws-lc are on (experimental); executables: {}",
                if names.is_empty() {
                    "any with the library".to_owned()
                } else {
                    names.join(", ")
                }
            );
            for prog in AEAD_PROGRAMS {
                if let Err(e) = load_uprobe(bpf, prog) {
                    warn!("AEAD probe {prog} failed to load: {e:#}");
                }
            }
        }

        // Skip libcrypto for SSL_* probes as they usually don't contain them
        let ssl_libs = targets.iter().filter(|path| !path.contains("libcrypto"));
        for (path, id, result) in self.attach_new(bpf, ssl_libs) {
            match result {
                Ok(true) => audit::attach(library_kind(path), path, id.ino(), ""),
                Ok(false) => audit::attach_failed(path, &"SSL_read/SSL_write not exported"),
                Err(e) => audit::attach_failed(path, &e),
            }
        }

        self.watch_running_jvms();
        if self.executables {
            let processes = find_process_executables();
            let exes: HashSet<&String> = processes.iter().map(|(_, path)| path).collect();
            for (path, id, result) in self.attach_new_exes(bpf, exes) {
                log_executable(path, id, result);
            }
            // Every running process is queued: the first scan of a file drops the others of it.
            for (pid, path) in &processes {
                if *pid != std::process::id() {
                    self.queue_aead_scan(bpf, *pid, path, usize::MAX);
                }
            }
        }

        #[cfg(feature = "k8s")]
        coverage::spawn(
            self.attached.clone(),
            _resolver.clone(),
            crate::telemetry::tls_coverage(),
        );
        let state: StreamMap = Arc::new(Mutex::new(HashMap::new()));
        let background: BackgroundMap = Arc::default();
        let handler_state = state.clone();
        let handler_background = background.clone();
        let mut conn_filter = ConnFilter::new(bpf)?;

        spawn_ringbuf_handler_var(
            bpf,
            "SSL_EVENTS",
            move |header: &LlmEventHeader, data: &[u8]| {
                if header.is_handshake == 1
                    || conn_filter.skip_if_foreign(header, data, &handler_state)
                {
                    return;
                }

                let mut map = handler_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut calls = handler_background
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                route_event(
                    &mut map,
                    &mut calls,
                    header,
                    data,
                    Transport::Tls,
                    Some(&mut conn_filter),
                    #[cfg(feature = "k8s")]
                    || _resolver.resolve_pod(header.metadata.pid, header.metadata.cgroup_id),
                );
            },
        )?;

        start_stats_log_task(state.clone());
        start_cleanup_task(state, background);

        Ok(())
    }
}

fn start_cleanup_task(state: StreamMap, background: BackgroundMap) {
    let shutdown = crate::probes::shutdown_flag();
    std::thread::spawn(move || {
        while !shutdown.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(CLEANUP_INTERVAL_SECS));
            let now = std::time::Instant::now();
            let idle = take_idle(
                &mut state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                now,
            );
            // Counted after both locks are released: the ringbuf handler waits on them.
            for ((pid, _), mut stream) in idle {
                guarded(|| stream.close_idle(pid));
            }
            let expired: Vec<_> = background
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .expire(now)
                .collect();
            for call in expired {
                processor::give_up(call);
            }
        }
    });
}

/// The streams idle past their retention at `now`, taken out of the map.
fn take_idle(
    streams: &mut HashMap<StreamKey, StreamProcessor>,
    now: std::time::Instant,
) -> Vec<(StreamKey, StreamProcessor)> {
    let idle = |v: &StreamProcessor| now.duration_since(v.last_activity()).as_secs();
    let waiting = waiting_calls(streams, idle);
    streams
        .extract_if(|k, v| {
            let keep = if v.is_long_lived() {
                WEBSOCKET_RETENTION_SECS
            } else if waiting.contains(k) {
                ANSWER_RETENTION_SECS
            } else {
                CONNECTION_RETENTION_SECS
            };
            idle(v) >= keep
        })
        .collect()
}

/// The connections past `CONNECTION_RETENTION_SECS` that still wait for an answer to begin, the least idle
/// first up to `WAITING_MAX` and `WAITING_MAX_BYTES`.
fn waiting_calls(
    streams: &HashMap<StreamKey, StreamProcessor>,
    idle: impl Fn(&StreamProcessor) -> u64,
) -> HashSet<StreamKey> {
    let mut waiting: Vec<_> = streams
        .iter()
        .map(|(k, v)| (idle(v), k, v))
        .filter(|(secs, _, v)| *secs >= CONNECTION_RETENTION_SECS && v.awaits_answer())
        .collect();
    waiting.sort_unstable_by_key(|(secs, ..)| *secs);
    let mut held = 0;
    waiting
        .into_iter()
        .take(WAITING_MAX)
        .take_while(|(_, _, v)| {
            held += v.held();
            held <= WAITING_MAX_BYTES
        })
        .map(|(_, k, _)| *k)
        .collect()
}

/// Log the kernel event counters and the open stream count every STATS_LOG_INTERVAL_SECS when they changed.
fn start_stats_log_task(state: StreamMap) {
    let shutdown = crate::probes::shutdown_flag();
    std::thread::spawn(move || {
        let (mut last, mut last_streams) = (None, 0);
        while !shutdown.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(STATS_LOG_INTERVAL_SECS));
            unlisted::next_minute();
            let current = event_stats();
            if current != last {
                log_event_stats();
                last = current;
            }
            let streams = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len();
            if streams != last_streams {
                info!("[LLM streams] {streams} open");
                last_streams = streams;
            }
        }
    });
}

/// Find all SSL libraries across running processes and system defaults.
pub fn find_all_targets() -> Result<HashSet<String>> {
    let ssl_pattern = Regex::new(r"libssl\.so\..*|libcrypto\.so\..*|libgnutls\.so\..*")?;
    find_libraries_all(&ssl_pattern, Some("libssl.so"))
}

/// The audit kind of a probed TLS library.
fn library_kind(path: &str) -> &'static str {
    match tls_library(path) {
        Some(TlsLibrary::GnuTls) => "libgnutls",
        Some(TlsLibrary::Tcnative) => "tcnative",
        Some(TlsLibrary::OpenSsl) | None => "libssl",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Once many connections are followed, a process at its share is refused while another is not.
    #[test]
    fn one_process_cannot_take_every_stream() {
        let mut streams: HashMap<StreamKey, StreamProcessor> = HashMap::new();
        for ptr in 0..MAX_STREAMS_PER_PROCESS as u64 {
            streams.insert((1, ptr), StreamProcessor::default());
        }
        assert!(
            !over_stream_limit(&streams, 1),
            "few streams in all: no per-process limit yet"
        );
        for i in 0..BUSY_STREAMS as u64 {
            streams.insert((1000 + (i % 64) as u32, i), StreamProcessor::default());
        }
        assert!(over_stream_limit(&streams, 1), "process 1 is at its share");
        assert!(
            !over_stream_limit(&streams, 2),
            "another process still gets a stream"
        );
    }

    /// A libgnutls takes the probes that recording needs, by its file name only.
    #[test]
    fn gnutls_functions_take_the_required_probes() {
        for (_, _, func) in REQUIRED_PROBES {
            assert!(
                GNUTLS_FUNCTIONS.iter().any(|(_, ssl)| *ssl == func),
                "{func}"
            );
        }
        assert!(
            GNUTLS_FUNCTIONS
                .iter()
                .any(|(_, ssl)| *ssl == CLOSE_PROBE.1)
        );
        let kind = |p| tls_library(p);
        assert_eq!(
            kind("/usr/lib/x86_64-linux-gnu/libgnutls.so.30"),
            Some(TlsLibrary::GnuTls)
        );
        assert_eq!(
            kind("/usr/lib/x86_64-linux-gnu/libssl.so.3"),
            Some(TlsLibrary::OpenSsl)
        );
        assert_eq!(
            kind("/opt/libgnutls-dane.so.0/libssl.so.3"),
            Some(TlsLibrary::OpenSsl)
        );
        assert_eq!(
            kind("/tmp/libnetty_tcnative_linux_x86_641234.so"),
            Some(TlsLibrary::Tcnative)
        );
        assert_eq!(kind("/usr/lib/jvm/lib/server/libjvm.so"), None);
        assert_eq!(library_kind("/lib/libgnutls.so.30"), "libgnutls");
        assert_eq!(library_kind("/lib/libssl.so.3"), "libssl");
    }

    /// A process that still maps a library a package upgrade replaced is found by the scan at start and by the
    /// one after an exec, as that kind of library; a replaced libcrypto is no target.
    #[test]
    fn a_replaced_library_is_reached_through_its_mapping() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("hb-llm-replaced-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        // Any library that loads will do: only its name is looked at.
        let libc = maps::of(std::process::id())?
            .find(|m| {
                m.file_name()
                    .is_some_and(|n| n.starts_with("libc.so") || n.starts_with("libc-"))
            })
            .context("no libc mapped")?
            .name;
        for (name, kind) in [
            ("libssl.so.3", Some(TlsLibrary::OpenSsl)),
            ("libgnutls.so.30", Some(TlsLibrary::GnuTls)),
            ("libcrypto.so.3", None),
        ] {
            let (lib, new) = (dir.join(name), dir.join("new"));
            std::fs::copy(&libc, &lib)?;
            std::fs::copy(&libc, &new)?;
            let mut child = std::process::Command::new("sleep")
                .arg("30")
                .env("LD_PRELOAD", &lib)
                .spawn()?;
            let pid = child.id();
            // The loader is still at work after spawn(), and moves the bounds of a mapping as it goes.
            let wait = |done: &dyn Fn() -> bool| {
                (0..500).any(|_| {
                    std::thread::sleep(Duration::from_millis(10));
                    done()
                })
            };
            let mapped = wait(&|| maps::of(pid).is_ok_and(|mut maps| maps.any(|m| m.name == lib)));
            std::fs::rename(&new, &lib)?;
            let kinds = |paths: &HashSet<String>| -> Vec<_> {
                let links = format!("/proc/{pid}/map_files/");
                paths
                    .iter()
                    .filter(|p| p.starts_with(&links))
                    .map(|p| tls_library(p))
                    .collect()
            };
            let want: Vec<_> = kind.into_iter().map(Some).collect();
            let found = wait(&|| {
                ProcessInfo::of(pid).is_some_and(|p| kinds(&p.libs) == want)
                    && find_all_targets().is_ok_and(|paths| kinds(&paths) == want)
            });
            child.kill()?;
            child.wait()?;
            assert!(mapped && found, "{name}: mapped {mapped}, found {found}");
        }
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    use conn_filter::opens_foreign_request;
    use honeybeepf_llm_common::{EventMetadata, LlmEvent, MAX_SSL_BUF_SIZE};

    const OPENAI_REQUEST: &[u8] = b"POST /v1/chat/completions HTTP/1.1\r\nHost: api.openai.com\r\nContent-Type: application/json\r\n\r\n{\"model\":\"gpt-4o\",\"stream\":true,\"messages\":[]}";
    const ANTHROPIC_REQUEST: &[u8] = b"POST /v1/messages HTTP/1.1\r\nHost: api.anthropic.com\r\nContent-Type: application/json\r\n\r\n{\"model\":\"claude-test\",\"stream\":true,\"messages\":[]}";
    const SSE_HEAD: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n";
    const OPENAI_DELTA: &[u8] = b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
    const OPENAI_END: &[u8] = b"data: {\"model\":\"gpt-4o\",\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":4}}\n\ndata: [DONE]\n\n";
    const ANTHROPIC_START: &[u8] = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"model\":\"claude-test\",\"usage\":{\"input_tokens\":125,\"output_tokens\":1}}}\n\n";
    const ANTHROPIC_END: &[u8] = b"event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":15}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

    const OPENAI: u64 = 0x5555_0000_1000;
    const ANTHROPIC: u64 = 0x5555_0000_2000;

    /// One SSL call of `tid` on connection `ssl`, sent as a single event.
    fn call(tid: u32, ssl: u64, rw: LlmDirection, data: &[u8]) -> LlmEvent {
        let mut buf = [0u8; MAX_SSL_BUF_SIZE];
        buf[..data.len()].copy_from_slice(data);
        LlmEvent {
            header: LlmEventHeader {
                metadata: EventMetadata {
                    pid: 7,
                    _pad: tid,
                    ..Default::default()
                },
                rw: rw as u8,
                len: data.len() as u32,
                buf_filled: 1,
                ssl_ptr: ssl,
                ..Default::default()
            },
            buf,
        }
    }

    fn free(tid: u32, ssl: u64) -> LlmEvent {
        let mut e = call(tid, ssl, LlmDirection::Unknown, b"");
        e.header.closed = 1;
        e
    }

    fn route_all(events: &[LlmEvent]) -> Vec<Outcome> {
        let mut streams = HashMap::new();
        let mut background = BackgroundCalls::default();
        events
            .iter()
            .map(|e| {
                route_event(
                    &mut streams,
                    &mut background,
                    &e.header,
                    e.payload(),
                    Transport::Tls,
                    None,
                    #[cfg(feature = "k8s")]
                    || None,
                )
            })
            .collect()
    }

    #[cfg(feature = "k8s")]
    #[test]
    fn test_a_call_keeps_its_pod_when_the_process_exits_before_the_answer_is_read() {
        let create = b"POST /v1/responses HTTP/1.1\r\nHost: api.openai.com\r\nContent-Type: application/json\r\n\r\n{\"model\":\"o3-pro\",\"background\":true,\"input\":\"hi\"}";
        let body = r#"{"id":"resp_1","object":"response","model":"o3-pro","status":"queued","background":true,"error":null,"usage":null}"#;
        let queued = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let pod = |name: &str| {
            Some(Arc::new(crate::k8s::PodInfo {
                pod_name: name.to_string(),
                namespace: "batch".to_string(),
                workload_kind: None,
                workload_name: None,
                pod_labels: vec![],
            }))
        };
        // The pod found for the answer: none once the process is gone; a newer one wins over the kept one.
        for (found, want) in [(None, "job-1"), (pod("job-2"), "job-2")] {
            let mut streams = HashMap::new();
            let mut background = BackgroundCalls::default();
            for (e, found) in [
                (call(1, OPENAI, LlmDirection::Write, create), pod("job-1")),
                (
                    call(1, OPENAI, LlmDirection::Read, queued.as_bytes()),
                    found,
                ),
            ] {
                route_event(
                    &mut streams,
                    &mut background,
                    &e.header,
                    e.payload(),
                    Transport::Tls,
                    None,
                    || found,
                );
            }
            // A background call is kept with the pod its answer was attributed to.
            let kept = background.take("resp_1").expect("the call is pending");
            assert_eq!(kept.pod_info.map(|p| p.pod_name.clone()), Some(want.into()));
        }
    }

    #[test]
    fn test_a_stream_swept_as_idle_counts_its_unfinished_call() {
        let mut streams = HashMap::new();
        let mut background = BackgroundCalls::default();
        let begun = [SSE_HEAD, OPENAI_DELTA].concat();
        let health = b"GET /healthz HTTP/1.1\r\nHost: internal\r\n\r\n";
        for e in [
            call(1, OPENAI, LlmDirection::Write, OPENAI_REQUEST),
            call(1, OPENAI, LlmDirection::Read, &begun),
            call(1, ANTHROPIC, LlmDirection::Write, health),
        ] {
            route_event(
                &mut streams,
                &mut background,
                &e.header,
                e.payload(),
                Transport::Tls,
                None,
                #[cfg(feature = "k8s")]
                || None,
            );
        }
        assert!(take_idle(&mut streams, std::time::Instant::now()).is_empty());
        let later = std::time::Instant::now() + Duration::from_secs(CONNECTION_RETENTION_SECS);
        let closed: Vec<_> = take_idle(&mut streams, later)
            .into_iter()
            .map(|((pid, _), mut stream)| stream.close_idle(pid))
            .filter(|o| *o != Outcome::Pending)
            .collect();
        // The streaming call never got its usage; the health check was no LLM call.
        assert_eq!(
            closed,
            [Outcome::Unparsed(UnparsedReason::ConnectionClosed)]
        );
        assert!(streams.is_empty());
    }

    /// Connections that have each sent `request` and read `response`.
    fn connections(n: u64, request: &[u8], response: &[u8]) -> HashMap<StreamKey, StreamProcessor> {
        let mut streams = HashMap::new();
        for ssl in 0..n {
            for (rw, data) in [
                (LlmDirection::Write, request),
                (LlmDirection::Read, response),
            ] {
                if data.is_empty() {
                    continue;
                }
                let e = call(1, ssl, rw, data);
                route_event(
                    &mut streams,
                    &mut BackgroundCalls::default(),
                    &e.header,
                    e.payload(),
                    Transport::Tls,
                    None,
                    #[cfg(feature = "k8s")]
                    || None,
                );
            }
        }
        streams
    }

    #[test]
    fn test_a_call_with_no_answer_yet_outlives_an_idle_connection() {
        let after = |secs| std::time::Instant::now() + Duration::from_secs(secs);
        let interim = b"HTTP/1.1 100 Continue\r\n\r\n";
        for no_answer in [&b""[..], interim, SSE_HEAD] {
            let mut streams = connections(1, OPENAI_REQUEST, no_answer);
            assert!(take_idle(&mut streams, after(CONNECTION_RETENTION_SECS)).is_empty());
            assert_eq!(
                take_idle(&mut streams, after(ANSWER_RETENTION_SECS)).len(),
                1
            );
        }
        let begun = [SSE_HEAD, OPENAI_DELTA].concat();
        let refused = b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n";
        for answer in [&begun[..], refused] {
            let mut streams = connections(1, OPENAI_REQUEST, answer);
            assert_eq!(
                take_idle(&mut streams, after(CONNECTION_RETENTION_SECS)).len(),
                1
            );
        }
    }

    #[test]
    fn test_calls_waiting_for_an_answer_are_limited() {
        let mut streams = connections(WAITING_MAX as u64 + 5, OPENAI_REQUEST, b"");
        let later = std::time::Instant::now() + Duration::from_secs(CONNECTION_RETENTION_SECS);
        assert_eq!(take_idle(&mut streams, later).len(), 5);
        assert_eq!(streams.len(), WAITING_MAX);
    }

    fn recorded(out: &[Outcome]) -> usize {
        out.iter().filter(|o| **o == Outcome::Recorded).count()
    }

    /// Node's event loop or asyncio: two streaming calls on one thread, their reads interleaved.
    #[test]
    fn test_aead_names_match_the_executable_with_or_without_its_extension() {
        let names = vec!["claude".to_string(), "codex".to_string()];
        let path = "/proc/7/root/usr/lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe";
        assert!(named(&names, path));
        assert!(named(&names, "/usr/local/bin/codex"));
        assert!(!named(&names, "/usr/sbin/sshd"));
        assert!(!named(&names, "/opt/claude-tools/bin/helper"));
        assert!(named(&[], "/usr/sbin/sshd"));
    }

    #[test]
    fn test_aead_names_match_a_version_named_executable_by_its_program_folder() {
        let names = vec!["claude".to_string()];
        assert!(named(
            &names,
            "/proc/9/root/home/u/.local/share/claude/versions/2.1.328"
        ));
        assert!(named(&names, "/opt/claude/2.1.328"));
        // Only a file named by its version takes its folder's name: not every file under a `claude` folder.
        assert!(!named(&names, "/home/claude/bin/python3"));
        assert!(!named(
            &names,
            "/home/u/.local/share/codex/versions/0.170.0"
        ));
    }

    #[test]
    fn test_aead_names_match_a_removed_executable_by_its_original_name() -> std::io::Result<()> {
        let removed = crate::probes::discovery::tests::RemovedExe::spawn("hb-named-exe")?;
        let path = format!("/proc/{}/exe", removed.0.id());
        assert!(named(&["sleep".to_string()], &path));
        assert!(!named(&["exe".to_string()], &path));
        Ok(())
    }

    #[test]
    fn test_aead_scan_reads_only_processes_in_the_namespace_scope() -> anyhow::Result<()> {
        let me = std::process::id();
        let id = Pinned::open("/proc/self/exe")?
            .id()
            .context("no identity for this test binary")?;
        let pending = |pid, waited: u64| AeadPending {
            pid,
            path: String::new(),
            id,
            queued: Instant::now()
                .checked_sub(Duration::from_secs(waited))
                .unwrap_or_else(Instant::now),
            scans: 0,
            wait: 0,
        };
        let mut scans = AeadScans {
            in_scope: Some(Arc::new(move |pid| pid == me)),
            pending: vec![pending(me, 0), pending(1, 0), pending(1, 31)],
            ..AeadScans::default()
        };
        let readable: Vec<u32> = scans.readable_pending().iter().map(|p| p.pid).collect();
        assert_eq!(readable, [me]);
        // PID 1 is outside: kept back while its pod may still join, dropped once it waited 30 s.
        let waiting: Vec<u32> = scans.pending.iter().map(|p| p.pid).collect();
        assert_eq!(waiting, [1]);
        // Without a scope every process is readable.
        scans.in_scope = None;
        assert_eq!(scans.readable_pending().len(), 1);
        Ok(())
    }

    #[test]
    fn test_aead_scan_skips_an_executable_without_the_library_and_reads_it_once() {
        let mut scans = AeadScans::default();
        // Not this test binary: it holds the library names as constants.
        let path = "/bin/sh";
        let id = Pinned::open(path)
            .ok()
            .and_then(|file| file.id())
            .expect("file identity");
        assert!(!scans.should_scan(id, path));
        assert_eq!(scans.files.get(&id), Some(&FileScan::Skip));
        scans.files.insert(id, FileScan::Scan);
        assert!(
            scans.should_scan(id, path),
            "the cached state is used, not the file"
        );
    }

    #[test]
    fn test_two_connections_on_one_thread_are_both_recorded() {
        use LlmDirection::{Read, Write};
        let out = route_all(&[
            call(1, OPENAI, Write, OPENAI_REQUEST),
            call(1, ANTHROPIC, Write, ANTHROPIC_REQUEST),
            call(1, OPENAI, Read, SSE_HEAD),
            call(1, ANTHROPIC, Read, SSE_HEAD),
            call(1, ANTHROPIC, Read, ANTHROPIC_START),
            call(1, OPENAI, Read, OPENAI_DELTA),
            call(1, ANTHROPIC, Read, ANTHROPIC_END),
            call(1, OPENAI, Read, OPENAI_END),
        ]);
        assert_eq!(recorded(&out), 2, "{out:?}");
    }

    /// One connection, request written by one thread and response read by another.
    #[test]
    fn test_connection_shared_by_two_threads_is_recorded() {
        use LlmDirection::{Read, Write};
        let out = route_all(&[
            call(1, OPENAI, Write, OPENAI_REQUEST),
            call(2, OPENAI, Read, SSE_HEAD),
            call(2, OPENAI, Read, OPENAI_DELTA),
            call(2, OPENAI, Read, OPENAI_END),
        ]);
        assert_eq!(out.last(), Some(&Outcome::Recorded), "{out:?}");
    }

    /// SSL_free ends an aborted stream (unparsed), so a reused SSL* starts a new one.
    #[test]
    fn test_freed_connection_does_not_leak_into_reused_address() {
        use LlmDirection::{Read, Write};
        let out = route_all(&[
            call(1, OPENAI, Write, OPENAI_REQUEST),
            call(1, OPENAI, Read, SSE_HEAD),
            call(1, OPENAI, Read, OPENAI_DELTA),
            free(1, OPENAI),
            call(1, OPENAI, Write, ANTHROPIC_REQUEST),
            call(1, OPENAI, Read, SSE_HEAD),
            call(1, OPENAI, Read, ANTHROPIC_START),
            call(1, OPENAI, Read, ANTHROPIC_END),
        ]);
        assert_eq!(
            out[3],
            Outcome::Unparsed(UnparsedReason::ConnectionClosed),
            "{out:?}"
        );
        assert_eq!(out.last(), Some(&Outcome::Recorded), "{out:?}");
    }

    #[test]
    fn test_free_removes_the_stream() {
        let mut streams = HashMap::new();
        for e in [
            call(
                1,
                OPENAI,
                LlmDirection::Write,
                b"GET /healthz HTTP/1.1\r\n\r\n",
            ),
            free(1, OPENAI),
        ] {
            route_event(
                &mut streams,
                &mut BackgroundCalls::default(),
                &e.header,
                e.payload(),
                Transport::Tls,
                None,
                #[cfg(feature = "k8s")]
                || None,
            );
        }
        assert!(streams.is_empty());
    }

    #[test]
    fn test_only_a_request_head_to_a_non_provider_host_skips_the_connection() {
        use LlmDirection::{Read, Write};
        let noise =
            b"POST /api/data HTTP/1.1\r\nHost: noise.internal\r\nContent-Length: 2\r\n\r\nxx";
        let opener = call(1, OPENAI, Write, noise);
        assert!(opens_foreign_request(&opener.header, opener.payload()));
        let mut continued = call(1, OPENAI, Write, noise);
        continued.header.offset = MAX_SSL_BUF_SIZE as u32;
        for e in [
            continued,
            call(1, OPENAI, Write, OPENAI_REQUEST),
            call(
                1,
                OPENAI,
                Write,
                b"GET /v1/models HTTP/1.1\r\nHost: api.openai.com\r\n\r\n",
            ),
            call(
                1,
                OPENAI,
                Write,
                b"POST /api/data HTTP/1.1\r\nHost: noise.int",
            ),
            call(1, OPENAI, Write, b"POST /api/data HTTP/1.1\r\n\r\n"),
            call(1, OPENAI, Write, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"),
            call(
                1,
                OPENAI,
                Read,
                b"HTTP/1.1 200 OK\r\nHost: noise.internal\r\n\r\n",
            ),
        ] {
            assert!(
                !opens_foreign_request(&e.header, e.payload()),
                "{:?}",
                e.payload()
            );
        }
    }

    /// Two paths to one file (like two processes' `/proc/<pid>/root/...`) attach once.
    #[test]
    fn test_unique_new_files_dedupes_same_inode() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("hb-llm-dedupe-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let lib = dir.join("libssl.so.3");
        let link = dir.join("libssl.so.3.hardlink");
        let other = dir.join("libssl.so.1.1");
        std::fs::write(&lib, b"lib")?;
        let _ = std::fs::remove_file(&link);
        std::fs::hard_link(&lib, &link)?;
        std::fs::write(&other, b"other")?;

        let paths: Vec<String> = [&lib, &link, &other]
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();

        let new = unique_new_files(&paths, &HashSet::new());
        let chosen: Vec<&str> = new.iter().map(|(path, ..)| *path).collect();
        assert_eq!(
            chosen,
            [paths[0].as_str(), paths[2].as_str()],
            "same inode attached twice"
        );

        // Re-discovery for a new process skips files already attached.
        let known: HashSet<FileId> = new.iter().map(|(.., id)| *id).collect();
        assert!(unique_new_files(&paths, &known).is_empty());

        std::fs::remove_dir_all(&dir)
    }

    /// A byte-identical copy is a separate inode with its own uprobes, so it must not merge.
    #[test]
    fn test_unique_new_files_keeps_identical_copy() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("hb-llm-copy-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let lib = dir.join("libssl.so.3");
        let copy = dir.join("libssl.so.3.copy");
        std::fs::write(&lib, b"lib")?;
        std::fs::copy(&lib, &copy)?;

        let paths: Vec<String> = [&lib, &copy]
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        assert_eq!(unique_new_files(&paths, &HashSet::new()).len(), 2);

        std::fs::remove_dir_all(&dir)
    }

    /// The inode number of a deleted file stays taken until its probes are off and it is forgotten, so the next
    /// file to get it is probed as a new one.
    #[test]
    fn a_released_file_is_forgotten_before_its_inode_is_reused() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("hb-llm-released-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let create = |name: &str| -> Result<(String, FileId)> {
            let path = dir.join(name).to_string_lossy().into_owned();
            std::fs::write(&path, b"elf")?;
            let id = Pinned::open(&path)?.id().context("no identity")?;
            Ok((path, id))
        };
        let probe = LlmProbe::new(true, false, Some(Vec::new()), None);
        let mut bpf = Ebpf::load(&crate::tests::empty_bpf_object())?;
        let (old, id) = create("old")?;
        attach_new_files(&probe.known_targets, [&old], |path, id| {
            Ok(probe.keep(id, path, Some(Vec::new()), Release::Deleted))
        });
        let scans = probe.aead.as_ref().context("AEAD on")?;
        let scan = || scans.lock().map(|s| s.files.get(&id).copied());
        let known = |set: &Mutex<HashSet<FileId>>| set.lock().is_ok_and(|s| s.contains(&id));
        scans.lock().expect("lock").files.insert(id, FileScan::Skip);
        std::fs::remove_file(&old)?;

        let start = Instant::now();
        for polls in 0..200 {
            let (_, new) = create(&format!("while-held-{polls}"))?;
            assert_ne!(
                new, id,
                "the inode number is given out while the file is known"
            );
            let now = start + polls * JVM_RECHECK;
            let rescan = probe.release_unused(&mut bpf, now, &|| Ok(Vec::new()));
            assert_eq!(rescan, !known(&probe.known_targets));
            if rescan {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!known(&probe.known_targets) && !known(&probe.attached));
        assert_eq!(scan().expect("lock"), None);
        let (reused, _) = create("reused")?;
        let known = probe.known_targets.lock().expect("lock").clone();
        assert_eq!(unique_new_files([&reused], &known).len(), 1);
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    /// The attach gets the file as it was opened: a path swapped to another file meanwhile does not matter.
    /// A path that does not open gives way to another path to the same file.
    #[test]
    fn test_attach_new_files_attaches_the_file_it_opened() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("hb-llm-pinned-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let gone = dir.join("a-gone");
        let first = dir.join("b-node");
        let second = dir.join("c-node");
        std::fs::write(&first, b"elf")?;
        let _ = std::fs::remove_file(&second);
        std::fs::hard_link(&first, &second)?;
        let paths: Vec<String> = [&gone, &first, &second]
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();

        let known = Mutex::new(HashSet::new());
        let mut read = Vec::new();
        let out = attach_new_files(&known, &paths, |path, _| {
            std::fs::remove_file(&first)?;
            std::fs::write(&first, b"swapped")?;
            read.push(std::fs::read(path)?);
            Ok(true)
        });

        assert_eq!(read, [b"elf".to_vec()]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, paths[1]);
        assert!(matches!(out[0].2, Ok(true)));
        assert_eq!(known.lock().map_or(0, |k| k.len()), 1);

        // A failed attach is recorded, so the file is not retried.
        let known = Mutex::new(HashSet::new());
        let out = attach_new_files(&known, &paths[2..], |_, _| anyhow::bail!("verifier"));
        assert_eq!(out.len(), 1);
        assert_eq!(known.lock().map_or(0, |k| k.len()), 1);

        std::fs::remove_dir_all(&dir)
    }

    /// Each uprobe program in the eBPF object is tabled, and its function is in PROBED_FUNCTIONS.
    #[test]
    fn test_probe_tables_cover_every_uprobe_program() -> Result<()> {
        use object::{Object, ObjectSection, ObjectSymbol, SymbolKind};

        let mut tabled: HashMap<&str, &str> = HashMap::from([CLOSE_PROBE]);
        for &(enter, exit, func) in REQUIRED_PROBES.iter().chain(&OPTIONAL_PROBES) {
            tabled.insert(enter, func);
            tabled.insert(exit, func);
        }
        for func in tabled.values() {
            assert!(PROBED_FUNCTIONS.contains(func), "{func} is never resolved");
        }

        let data = aya::include_bytes_aligned!(concat!(env!("OUT_DIR"), "/honeybeepf-llm"));
        let obj = object::File::parse(data)?;
        let mut programs = HashSet::new();
        for sym in obj.symbols().filter(|s| s.kind() == SymbolKind::Text) {
            let Some(index) = sym.section_index() else {
                continue;
            };
            let section = obj.section_by_index(index)?.name()?;
            if section.starts_with("uprobe") || section.starts_with("uretprobe") {
                programs.insert(sym.name()?);
            }
        }
        let tabled: HashSet<&str> = tabled
            .into_keys()
            .chain(GO_TLS_PROGRAMS)
            .chain(AEAD_PROGRAMS)
            .collect();
        assert_eq!(programs, tabled, "uprobe programs vs probe tables");
        Ok(())
    }

    /// Each uprobe program tail-calls into NO_PRIV_STACK, so a 6.13+ verifier gives it no per-CPU private stack.
    #[test]
    fn test_every_uprobe_program_has_a_tail_call() -> Result<()> {
        use object::{Object, ObjectSection, ObjectSymbol, RelocationTarget, SymbolKind};
        const BPF_CALL: u8 = 0x85;
        const BPF_FUNC_TAIL_CALL: i32 = 12;

        let data = aya::include_bytes_aligned!(concat!(env!("OUT_DIR"), "/honeybeepf-llm"));
        let obj = object::File::parse(data)?;
        let (mut checked, mut without) = (0, Vec::new());
        for sym in obj.symbols().filter(|s| s.kind() == SymbolKind::Text) {
            let Some(index) = sym.section_index() else {
                continue;
            };
            let section = obj.section_by_index(index)?;
            let name = section.name()?;
            if !name.starts_with("uprobe") && !name.starts_with("uretprobe") {
                continue;
            }
            let start = usize::try_from(sym.address())?;
            let end = start + usize::try_from(sym.size())?;
            let code = section.data()?.get(start..end).unwrap_or_default();
            // A helper call has src_reg 0; a bpf-to-bpf call has src_reg 1.
            let (insns, _) = code.as_chunks::<8>();
            let tail_call = insns.iter().any(|insn| {
                insn[0] == BPF_CALL
                    && insn[1] >> 4 == 0
                    && i32::from_le_bytes([insn[4], insn[5], insn[6], insn[7]])
                        == BPF_FUNC_TAIL_CALL
            });
            let uses_map = section.relocations().any(|(at, rel)| {
                (start as u64..end as u64).contains(&at)
                    && matches!(rel.target(), RelocationTarget::Symbol(i)
                        if obj.symbol_by_index(i).and_then(|s| s.name()).is_ok_and(|n| n == "NO_PRIV_STACK"))
            });
            checked += 1;
            if !tail_call || !uses_map {
                without.push(sym.name()?);
            }
        }
        assert!(checked > 0, "no uprobe program found in the eBPF object");
        // The loader sets this global by name and does not fail when it is missing.
        assert!(
            obj.symbols().any(|s| s.name() == Ok("TAIL_CALL_OK")),
            "TAIL_CALL_OK not in the eBPF object"
        );
        assert!(
            without.is_empty(),
            "uprobe programs without a tail call into NO_PRIV_STACK: {without:?}"
        );
        Ok(())
    }

    /// The task exit program is in the eBPF object as a tracepoint program.
    #[test]
    fn test_task_exit_probe_is_a_tracepoint_program() -> Result<()> {
        use object::{Object, ObjectSection, ObjectSymbol};

        let data = aya::include_bytes_aligned!(concat!(env!("OUT_DIR"), "/honeybeepf-llm"));
        let obj = object::File::parse(data)?;
        let sym = obj
            .symbols()
            .find(|s| s.name() == Ok(TASK_EXIT_PROBE.program_name))
            .context("task exit program not in the eBPF object")?;
        let index = sym.section_index().context("symbol without a section")?;
        let section = obj.section_by_index(index)?.name()?;
        assert!(section.starts_with("tracepoint"), "section {section}");
        Ok(())
    }

    #[test]
    fn test_unique_new_files_skips_missing_path() {
        let paths = vec!["/nonexistent/libssl.so.3".to_string()];
        assert!(unique_new_files(&paths, &HashSet::new()).is_empty());
    }
}
