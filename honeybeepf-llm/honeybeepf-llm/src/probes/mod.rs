use std::{
    collections::VecDeque,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use aya::{
    Btf, Ebpf,
    maps::{HashMap as AyaHashMap, MapData, RingBuf},
    programs::{FEntry, KProbe, TracePoint, UProbe, uprobe::UProbeLinkId},
};
use honeybeepf_llm_common::{ExecEvent, LibOpenEvent, LlmEventHeader, MAX_SSL_BUF_SIZE};
use std::os::unix::io::AsRawFd;

use log::{info, warn};
use tokio::sync::Notify;

#[cfg(feature = "k8s")]
use crate::k8s::{PodInfo, PodResolver};

static SHUTDOWN: once_cell::sync::Lazy<Arc<AtomicBool>> =
    once_cell::sync::Lazy::new(|| Arc::new(AtomicBool::new(false)));

pub fn shutdown_flag() -> Arc<AtomicBool> {
    SHUTDOWN.clone()
}

pub fn request_shutdown() {
    SHUTDOWN.store(true, Ordering::Relaxed);
}

pub mod builtin;
pub mod custom;
pub mod discovery;
pub mod elf_budget;
pub mod maps;
pub mod pinned;

/// Process identity resolver. Wraps optional K8s PodResolver.
///
/// When the `k8s` feature is enabled and a resolver is provided,
/// resolves PIDs to Kubernetes pod metadata. Otherwise, returns None.
#[derive(Clone)]
pub struct IdentityResolver {
    #[cfg(feature = "k8s")]
    inner: Option<Arc<PodResolver>>,
}

impl IdentityResolver {
    /// Create a resolver with no K8s integration.
    pub fn none() -> Self {
        Self {
            #[cfg(feature = "k8s")]
            inner: None,
        }
    }

    /// Create a resolver backed by a K8s PodResolver.
    #[cfg(feature = "k8s")]
    pub fn with_pod_resolver(resolver: Arc<PodResolver>) -> Self {
        Self {
            inner: Some(resolver),
        }
    }

    /// Resolve a PID + cgroup_id to pod metadata.
    ///
    /// Returns None if K8s feature is disabled, no resolver is configured,
    /// or the PID doesn't belong to a known pod.
    #[cfg(feature = "k8s")]
    pub fn resolve_pod(&self, pid: u32, cgroup_id: u64) -> Option<Arc<PodInfo>> {
        self.inner.as_ref()?.resolve(pid, cgroup_id)
    }

    #[cfg(not(feature = "k8s"))]
    pub fn resolve_pod(&self, _pid: u32, _cgroup_id: u64) -> Option<()> {
        None
    }

    /// The pod of a process found by scanning `/proc`, where no cgroup_id comes with it.
    #[cfg(feature = "k8s")]
    pub fn pod_of_pid(&self, pid: u32) -> Option<Arc<PodInfo>> {
        self.inner.as_ref()?.resolve_pid(pid)
    }
}

pub trait Probe {
    fn attach(&self, bpf: &mut Ebpf, resolver: IdentityResolver) -> Result<()>;
}

/// Shared information about a process to avoid redundant I/O in discovery.
pub struct ProcessInfo {
    pub pid: u32,
    pub libs: std::collections::HashSet<String>,
    /// Host path of the main executable; only exec events carry it.
    pub exe: Option<String>,
}

impl ProcessInfo {
    /// What discovery reads of `pid`; `None` if it has ended or is a kernel thread.
    pub fn of(pid: u32) -> Option<Self> {
        let libs = discovery::get_process_libraries(pid, builtin::llm::uses_library);
        let exe = discovery::get_process_exe(pid);
        // A program with its TLS library built in maps none, but its executable is a target itself.
        (!libs.is_empty() || exe.is_some()).then_some(Self { pid, libs, exe })
    }
}

/// A probe that needs to react to new process execution events (e.g. uprobes on lazy-loaded libs).
pub trait DynamicProbe: Probe {
    /// Called when a new process is executed, providing shared process info.
    fn on_exec(&self, bpf: &mut Ebpf, process_info: &ProcessInfo) -> Result<()>;

    /// Called every `DYNAMIC_POLL_MS`, for work on a process that cannot be done at its exec.
    fn poll(&self, _bpf: &mut Ebpf) {}
}

pub const DYNAMIC_POLL_MS: u64 = 500;

pub struct TracepointConfig<'a> {
    pub program_name: &'a str,
    pub category: &'a str,
    pub name: &'a str,
}

pub const POLL_INTERVAL_MS: u64 = 10;
/// How long (ms) a ring-buffer reader blocks in poll() before re-checking the shutdown flag.
const POLL_WAIT_MS: libc::c_int = 1000;
/// Most records a reader takes in one pass, so a ring that never empties under load still beats the heartbeat.
const DRAIN_BATCH: usize = 1024;
const MAX_EXEC_QUEUE_SIZE: usize = 1024;

/// Shared queue of PIDs from exec events.
pub type ExecPidQueue = Arc<Mutex<VecDeque<u32>>>;

/// Notifier to wake up the main loop immediately when new exec events arrive.
pub type ExecNotify = Arc<Notify>;

pub(crate) fn tracepoint_exists(category: &str, name: &str) -> bool {
    const TRACEFS_MOUNT_POINTS: [&str; 2] = ["/sys/kernel/tracing", "/sys/kernel/debug/tracing"];

    TRACEFS_MOUNT_POINTS.iter().any(|base| {
        Path::new(base)
            .join("events")
            .join(category)
            .join(name)
            .exists()
    })
}

pub fn attach_tracepoint(bpf: &mut Ebpf, config: TracepointConfig) -> Result<bool> {
    if !tracepoint_exists(config.category, config.name) {
        warn!(
            "Tracepoint {}:{} not available; skipping {}",
            config.category, config.name, config.program_name
        );
        return Ok(false);
    }

    info!("Loading program {}", config.program_name);
    let program: &mut TracePoint = bpf
        .program_mut(config.program_name)
        .with_context(|| format!("Failed to find {} program", config.program_name))?
        .try_into()?;
    program.load()?;
    program
        .attach(config.category, config.name)
        .with_context(|| format!("Failed to attach {}", config.name))?;
    Ok(true)
}

pub fn spawn_ringbuf_handler<T, F>(bpf: &mut Ebpf, map_name: &str, mut handler: F) -> Result<()>
where
    T: aya::Pod,
    F: FnMut(&T) + Send + 'static,
{
    let ring_buf = RingBuf::try_from(bpf.take_map(map_name).context("Failed to get map")?)?;
    spawn_ring_loop(map_name, ring_buf, move |rb| drain_ring(rb, &mut handler));
    Ok(())
}

/// Like `spawn_ringbuf_handler`, for the variable-length SSL ring: each record is a fixed
/// `LlmEventHeader` then the payload bytes it holds, handed to `handler` borrowed in place.
pub fn spawn_ringbuf_handler_var<F>(bpf: &mut Ebpf, map_name: &str, mut handler: F) -> Result<()>
where
    F: FnMut(&LlmEventHeader, &[u8]) + Send + 'static,
{
    let ring_buf = RingBuf::try_from(bpf.take_map(map_name).context("Failed to get map")?)?;
    spawn_ring_loop(map_name, ring_buf, move |rb| drain_var(rb, &mut handler));
    Ok(())
}

/// Drive a ring reader on its own blocking thread, not a tokio worker: up to `DRAIN_BATCH` records a pass,
/// a 10 ms pause after a partial batch, and poll() on the ring fd when idle. Every pass beats the liveness
/// heartbeat, so a reader stuck in its handler stops it while one that is merely busy does not.
fn spawn_ring_loop(
    name: &str,
    mut ring_buf: RingBuf<MapData>,
    mut drain: impl FnMut(&mut RingBuf<MapData>) -> usize + Send + 'static,
) {
    let shutdown = shutdown_flag();
    let fd = ring_buf.as_raw_fd();
    let beat = crate::health::register(name);
    tokio::task::spawn_blocking(move || {
        while !shutdown.load(Ordering::Relaxed) {
            beat.beat();
            match next_pass(drain(&mut ring_buf)) {
                Pass::Again => {}
                Pass::Pause => std::thread::sleep(Duration::from_millis(POLL_INTERVAL_MS)),
                Pass::Wait => {
                    let mut pfd = libc::pollfd {
                        fd,
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: one valid pollfd for the duration of the call; poll reads fd/events, writes revents.
                    // The timeout bounds how long an idle reader waits before re-checking the shutdown flag.
                    unsafe {
                        libc::poll(&mut pfd, 1, POLL_WAIT_MS);
                    }
                }
            }
        }
    });
}

/// What a ring reader does after a pass that took `drained` records.
#[derive(Debug, PartialEq)]
enum Pass {
    /// The batch was full, so more is waiting: take it now.
    Again,
    /// Some records: wait a moment so the next pass takes a batch, not one record.
    Pause,
    /// The ring was empty: block on its fd until something arrives.
    Wait,
}

fn next_pass(drained: usize) -> Pass {
    match drained {
        0 => Pass::Wait,
        n if n >= DRAIN_BATCH => Pass::Again,
        _ => Pass::Pause,
    }
}

/// Read up to `DRAIN_BATCH` fixed-size records waiting in the ring in place, handing each to `handler`
/// without copying it out; returns how many were drained (0 means the ring was empty).
fn drain_ring<T: aya::Pod>(ring_buf: &mut RingBuf<MapData>, handler: &mut impl FnMut(&T)) -> usize {
    let mut drained = 0;
    while drained < DRAIN_BATCH
        && let Some(item) = ring_buf.next()
    {
        drained += 1;
        if item.len() >= std::mem::size_of::<T>() {
            // SAFETY: BPF ring-buffer records are 8-byte aligned and `T: aya::Pod` (repr(C), every byte
            // pattern valid); the length is checked, so the record is reborrowed in place.
            let event: &T = unsafe { &*(item.as_ptr() as *const T) };
            handler(event);
        }
    }
    drained
}

/// Drain up to `DRAIN_BATCH` SSL records, handing each as (header, payload) borrowed in place; returns how
/// many were drained. A record too short for its header, or shorter than the payload it claims, is dropped.
fn drain_var(
    ring_buf: &mut RingBuf<MapData>,
    handler: &mut impl FnMut(&LlmEventHeader, &[u8]),
) -> usize {
    let mut drained = 0;
    while drained < DRAIN_BATCH
        && let Some(item) = ring_buf.next()
    {
        drained += 1;
        if let Some((header, payload)) = parse_llm_record(&item) {
            handler(header, payload);
        }
    }
    drained
}

/// Split one SSL ring record into its header and payload slice, checking the record is long enough
/// for both; `None` drops a malformed record.
fn parse_llm_record(item: &[u8]) -> Option<(&LlmEventHeader, &[u8])> {
    const H: usize = std::mem::size_of::<LlmEventHeader>();
    if item.len() < H {
        return None;
    }
    #[allow(clippy::cast_ptr_alignment)] // record alignment (8) covers the header; see SAFETY
    // SAFETY: BPF ring-buffer records are 8-byte aligned, which meets `align_of::<LlmEventHeader>()`
    // (its widest field is u64); `LlmEventHeader: aya::Pod` (repr(C), every byte pattern valid) and the
    // length is checked, so the header is reborrowed in place.
    let header: &LlmEventHeader = unsafe { &*(item.as_ptr() as *const LlmEventHeader) };
    // One SSL buffer bounds the payload, or the record itself when larger (plaintext receives up to
    // 64 KB), so a record shorter than its claimed payload is still dropped.
    let end = H + header.payload_len((item.len() - H).max(MAX_SSL_BUF_SIZE));
    item.get(H..end).map(|payload| (header, payload))
}

/// Say once that the agent is out of file descriptors: a file it cannot open is skipped without a line of its own.
pub fn note_out_of_files(error: &(dyn std::error::Error + 'static)) {
    static SAID: std::sync::Once = std::sync::Once::new();
    if out_of_files(error) {
        SAID.call_once(|| {
            warn!(
                "Open-file limit reached: further libraries and programs are not probed and their calls are missed. Raise the hard limit (LimitNOFILE in systemd, ulimit -Hn) and restart the agent"
            );
        });
    }
}

fn out_of_files(error: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(error), |e| e.source())
        .filter_map(|e| e.downcast_ref::<std::io::Error>())
        .any(|e| e.raw_os_error() == Some(libc::EMFILE))
}

/// Loads the uprobe program `prog_name` unless it is loaded already.
pub fn load_uprobe<'b>(bpf: &'b mut Ebpf, prog_name: &str) -> Result<&'b mut UProbe> {
    let program: &mut UProbe = bpf
        .program_mut(prog_name)
        .with_context(|| format!("Failed to find program {prog_name}"))?
        .try_into()?;
    if program.fd().is_err() {
        program.load()?;
    }
    Ok(program)
}

pub fn attach_uprobe(
    bpf: &mut Ebpf,
    prog_name: &str,
    func_name: &str,
    path: &str,
    offset: u64,
) -> Result<UProbeLinkId> {
    let program = load_uprobe(bpf, prog_name)?;

    // With a name, aya would read the whole file again for every program.
    program
        .attach(None, offset, path, None)
        .inspect_err(|e| note_out_of_files(e))
        .with_context(|| format!("Failed to attach {prog_name} to {func_name}"))
}

/// Load (if needed) and attach a kprobe program to a kernel function.
pub fn attach_kprobe(bpf: &mut Ebpf, prog_name: &str, func_name: &str) -> Result<()> {
    let program: &mut KProbe = bpf
        .program_mut(prog_name)
        .with_context(|| format!("Failed to find program {prog_name}"))?
        .try_into()?;
    if program.fd().is_err() {
        program.load()?;
    }
    program
        .attach(func_name, 0)
        .with_context(|| format!("Failed to attach {prog_name} to {func_name}"))?;
    Ok(())
}

/// Detach a kprobe program and unload it; nothing to do if it was never loaded.
fn unload_kprobe(bpf: &mut Ebpf, prog_name: &str) -> Result<()> {
    let program: &mut KProbe = bpf
        .program_mut(prog_name)
        .with_context(|| format!("Failed to find program {prog_name}"))?
        .try_into()?;
    if program.fd().is_ok() {
        program.unload()?;
    }
    Ok(())
}

/// Load and attach an fentry program; needs kernel BTF (and 6.0+ on arm64).
pub fn attach_fentry(bpf: &mut Ebpf, prog_name: &str, func_name: &str) -> Result<()> {
    let btf = Btf::from_sys_fs().context("kernel BTF not available")?;
    let program: &mut FEntry = bpf
        .program_mut(prog_name)
        .with_context(|| format!("Failed to find program {prog_name}"))?
        .try_into()?;
    program.load(func_name, &btf)?;
    program
        .attach()
        .with_context(|| format!("Failed to attach {prog_name} to {func_name}"))?;
    Ok(())
}

/// Detach a uprobe link returned by [`attach_uprobe`].
pub fn detach_uprobe(bpf: &mut Ebpf, prog_name: &str, link_id: UProbeLinkId) -> Result<()> {
    let program: &mut UProbe = bpf
        .program_mut(prog_name)
        .with_context(|| format!("Failed to find program {prog_name}"))?
        .try_into()?;
    program
        .detach(link_id)
        .with_context(|| format!("Failed to detach {prog_name}"))
}

/// Set up the `sched_process_exec` tracepoint and return a queue that collects
/// PIDs of newly exec'd processes. The caller drains this queue to do targeted scans.
/// Also returns a Notify that gets triggered on each new exec event.
pub fn setup_exec_watch(bpf: &mut Ebpf) -> Result<(ExecPidQueue, ExecNotify)> {
    let program: &mut TracePoint = bpf
        .program_mut("probe_exec")
        .context("Failed to find probe_exec program")?
        .try_into()?;
    if program.fd().is_err() {
        program.load()?;
    }
    program.attach("sched", "sched_process_exec")?;

    let queue: ExecPidQueue = Arc::new(Mutex::new(VecDeque::new()));
    let notify: ExecNotify = Arc::new(Notify::new());
    let handler_queue = queue.clone();
    let handler_notify = notify.clone();

    spawn_ringbuf_handler(bpf, "EXEC_EVENTS", move |event: &ExecEvent| {
        let mut q = handler_queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Cap queue to avoid unbounded growth under extreme exec rates
        if q.len() < MAX_EXEC_QUEUE_SIZE {
            q.push_back(event.pid);
        }
        // Notify the main loop immediately
        handler_notify.notify_one();
    })?;

    info!("Exec watch active: will trigger targeted re-discovery on new processes");
    Ok((queue, notify))
}

/// A `libssl.so*` or `libgnutls.so*` open reported by the kernel.
pub struct LibOpen {
    pub pid: u32,
    /// As the process passed it to open(), relative to its own root.
    pub path: String,
    /// Written back to `LIB_OPEN_SEEN` once handled, so the kernel stops reporting it.
    pub seen_key: [u64; 2],
    pub ts: u64,
}

pub type LibOpenQueue = Arc<Mutex<VecDeque<LibOpen>>>;
pub type LibOpenSeen = AyaHashMap<MapData, [u64; 2], u64>;

const LIB_OPEN_KPROBE: &str = "probe_lib_open";

/// Attach the do_sys_openat2 kprobe that reports TLS library opens before their first call. It attaches at once;
/// [`prefer_lib_open_fentry`] takes its result and replaces it later.
pub fn attach_lib_open_kprobe(bpf: &mut Ebpf) -> Result<()> {
    attach_kprobe(bpf, LIB_OPEN_KPROBE, "do_sys_openat2")
}

/// Replace the kprobe by an fentry, which runs on every open without the kprobe trap. It parses the kernel's BTF, which
/// can take seconds; kernels without BTF keep the kprobe. With neither, exec re-discovery still runs.
pub fn prefer_lib_open_fentry(bpf: &mut Ebpf, kprobe: Result<()>) {
    match (
        attach_fentry(bpf, "probe_lib_open_fentry", "do_sys_openat2"),
        kprobe,
    ) {
        (Ok(()), _) => {
            info!("libssl open watch: fentry on do_sys_openat2");
            if let Err(e) = unload_kprobe(bpf, LIB_OPEN_KPROBE) {
                warn!("libssl open watch: {LIB_OPEN_KPROBE} not removed: {e:#}");
            }
        }
        (Err(fentry_err), Ok(())) => info!("libssl open watch: kprobe (fentry: {fentry_err:#})"),
        (Err(fentry_err), Err(e)) => {
            warn!("libssl open watch not attached: {e:#} (fentry: {fentry_err:#})");
        }
    }
}

/// Queue the TLS library opens that the hook on do_sys_openat2 reports.
pub fn setup_lib_open_watch(bpf: &mut Ebpf) -> Result<(LibOpenQueue, ExecNotify, LibOpenSeen)> {
    let seen = AyaHashMap::try_from(
        bpf.take_map("LIB_OPEN_SEEN")
            .context("Failed to get LIB_OPEN_SEEN map")?,
    )?;

    let queue: LibOpenQueue = Arc::new(Mutex::new(VecDeque::new()));
    let notify: ExecNotify = Arc::new(Notify::new());
    let handler_queue = queue.clone();
    let handler_notify = notify.clone();
    let own_pid = std::process::id();

    spawn_ringbuf_handler(bpf, "LIB_OPEN_EVENTS", move |event: &LibOpenEvent| {
        // aya opens the library file itself while attaching.
        if event.pid == own_pid {
            return;
        }
        let len = (event.len as usize).min(event.path.len());
        let open = LibOpen {
            pid: event.pid,
            path: String::from_utf8_lossy(&event.path[..len]).into_owned(),
            seen_key: event.seen_key,
            ts: event.ts,
        };
        let mut q = handler_queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if q.len() < MAX_EXEC_QUEUE_SIZE {
            q.push_back(open);
        } else {
            warn!(
                "TLS library open queue full, dropping {} (PID: {})",
                open.path, open.pid
            );
        }
        handler_notify.notify_one();
    })?;

    Ok((queue, notify, seen))
}

#[cfg(test)]
mod tests {
    use super::*;
    use honeybeepf_llm_common::LlmEvent;

    const H: usize = std::mem::size_of::<LlmEventHeader>();

    /// This test binary stands in for a program with its TLS library built in.
    #[test]
    fn a_process_that_maps_no_tls_library_is_offered_by_its_executable() {
        let info = ProcessInfo::of(std::process::id()).expect("a running process");
        assert!(info.libs.is_empty(), "{:?}", info.libs);
        assert!(info.exe.is_some());
        assert!(ProcessInfo::of(1 << 23).is_none(), "above any pid_max");
    }

    #[test]
    fn a_full_batch_is_read_again_at_once_so_a_busy_reader_keeps_beating() {
        assert_eq!(next_pass(0), Pass::Wait);
        assert_eq!(next_pass(1), Pass::Pause);
        assert_eq!(next_pass(DRAIN_BATCH - 1), Pass::Pause);
        assert_eq!(next_pass(DRAIN_BATCH), Pass::Again);
    }

    /// The kernel's error is found inside the one aya returns for a probe that does not attach.
    #[test]
    fn running_out_of_files_is_told_from_other_errors() {
        let kernel = std::io::Error::from_raw_os_error;
        let attach = |errno| {
            aya::programs::ProgramError::from(aya::sys::SyscallError {
                call: "perf_event_open",
                io_error: kernel(errno),
            })
        };
        assert!(out_of_files(&kernel(libc::EMFILE)));
        assert!(out_of_files(&attach(libc::EMFILE)));
        assert!(!out_of_files(&attach(libc::EACCES)));
    }

    fn event(data: &[u8], offset: u32, len: u32) -> LlmEvent {
        let mut ev = LlmEvent::default();
        ev.header.len = len;
        ev.header.offset = offset;
        ev.header.buf_filled = u32::from(!data.is_empty());
        ev.buf[..data.len()].copy_from_slice(data);
        ev
    }

    /// One ring record is the event's bytes truncated to its real size; the value is 8-byte aligned.
    fn record(ev: &LlmEvent, bytes: usize) -> &[u8] {
        // SAFETY: LlmEvent is repr(C) + aya::Pod (every byte valid); bytes <= its size.
        unsafe { std::slice::from_raw_parts(ev as *const LlmEvent as *const u8, bytes) }
    }

    #[test]
    fn a_short_record_yields_only_its_payload() {
        let data = b"POST /v1/messages";
        let ev = event(data, 0, data.len() as u32);
        let (header, payload) =
            parse_llm_record(record(&ev, H + data.len())).expect("record parses");
        assert_eq!(payload, data);
        assert_eq!(header.len, data.len() as u32);
    }

    #[test]
    fn a_full_fragment_yields_the_whole_buffer() {
        let data = [0xabu8; MAX_SSL_BUF_SIZE];
        let ev = event(&data, 0, MAX_SSL_BUF_SIZE as u32);
        let (_, payload) =
            parse_llm_record(record(&ev, H + MAX_SSL_BUF_SIZE)).expect("record parses");
        assert_eq!(payload.len(), MAX_SSL_BUF_SIZE);
    }

    /// A call over the capture limit still fills one fragment: payload is clamped to the buffer.
    #[test]
    fn a_truncated_call_clamps_the_payload_to_the_buffer() {
        let data = [7u8; MAX_SSL_BUF_SIZE];
        let ev = event(&data, 0, 10 * MAX_SSL_BUF_SIZE as u32);
        let (_, payload) =
            parse_llm_record(record(&ev, H + MAX_SSL_BUF_SIZE)).expect("record parses");
        assert_eq!(payload.len(), MAX_SSL_BUF_SIZE);
    }

    #[test]
    fn a_payloadless_record_is_just_the_header() {
        let ev = event(b"", 0, 0);
        let (_, payload) = parse_llm_record(record(&ev, H)).expect("record parses");
        assert!(payload.is_empty());
    }

    #[test]
    fn a_record_shorter_than_its_header_is_dropped() {
        let ev = event(b"x", 0, 1);
        assert!(parse_llm_record(record(&ev, H - 1)).is_none());
    }

    #[test]
    fn a_record_shorter_than_its_claimed_payload_is_dropped() {
        let data = b"twenty-byte-payload!";
        let ev = event(data, 0, data.len() as u32);
        assert!(parse_llm_record(record(&ev, H + data.len() - 1)).is_none());
    }
}
