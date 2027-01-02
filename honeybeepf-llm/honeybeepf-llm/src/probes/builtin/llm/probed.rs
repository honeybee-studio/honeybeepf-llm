//! The files the probes sit on. A uprobe holds its file, so a deleted one keeps its disk space until its probes
//! come off, which is done once no process maps it any more.

use std::{
    collections::{HashMap, HashSet},
    ffi::CString,
    fs::File,
    io,
    os::fd::{AsRawFd, RawFd},
    os::unix::ffi::OsStrExt,
    path::Path,
    sync::mpsc,
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::Result;
use aya::{
    Ebpf,
    programs::uprobe::{UProbeLink, UProbeLinkId},
};
use log::{debug, warn};

use crate::probes::{
    discovery::{DELETED, FileId, resolve_in_root},
    maps::{self, Mapping},
    take_uprobe,
};

/// How often the files are checked for one nobody uses.
const CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// Checks in a row that must find no user: a process forked while one of them read `/proc` can be missed.
const UNUSED_CHECKS: u8 = 2;
/// Longest a check may take, since discovery waits for it. One not done by then finds no file unused.
const CHECK_LIMIT: Duration = Duration::from_secs(2);
/// Files of a probed file's name looked up per process at a check; one that maps more counts as a user.
const MAX_ASKED: usize = 64;

/// A program and the uprobe link it holds on a file.
pub type ProbeLink = (&'static str, UProbeLinkId);
/// Lists the processes, asked only when a file may be unused.
pub type ListPids<'a> = &'a dyn Fn() -> io::Result<Vec<u32>>;
/// A file no longer used and its links, still to be closed.
type Released = (FileId, File, Vec<Result<UProbeLink>>);

/// When the probes of a file no process maps come off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    /// Once its last name is gone too: a named file may be started again, and its first call would be missed.
    Deleted,
    /// Named or not: Netty unpacks a copy for each JVM and can leave it behind.
    Unused,
}

struct Probed {
    /// Held until the file is forgotten, so that no new file gets its inode number before.
    file: File,
    links: Vec<ProbeLink>,
    release: Release,
    /// The process last seen to map the file, looked at first.
    user: Option<u32>,
    unused_checks: u8,
}

#[derive(Default)]
pub struct ProbedFiles {
    files: HashMap<FileId, Probed>,
    next_check: Option<Instant>,
    /// Closes the links of released files.
    detaching: Option<JoinHandle<Vec<(FileId, File)>>>,
}

impl ProbedFiles {
    /// Note the probes just put on the file that `path` opens.
    pub fn add(&mut self, id: FileId, path: &str, links: Vec<ProbeLink>, release: Release) {
        if let Some(probed) = self.files.get_mut(&id) {
            probed.links.extend(links);
            return;
        }
        match File::open(path) {
            Ok(file) => {
                let probed = Probed {
                    file,
                    links,
                    release,
                    user: None,
                    unused_checks: 0,
                };
                self.files.insert(id, probed);
            }
            Err(e) => warn!(
                "Probes on inode {} stay until the agent stops: {e}",
                id.ino()
            ),
        }
    }

    /// Start taking the probes off files none of `pids` uses when a check is due. Returns the files whose probes
    /// are off by now, to be forgotten and only then closed.
    pub fn poll(&mut self, bpf: &mut Ebpf, now: Instant, pids: ListPids) -> Vec<(FileId, File)> {
        if let Some(detaching) = self.detaching.take_if(|job| job.is_finished()) {
            return detaching.join().unwrap_or_default();
        }
        if self.detaching.is_some() || self.next_check.is_some_and(|at| now < at) {
            return Vec::new();
        }
        self.next_check = Some(now + CHECK_INTERVAL);
        let mut released = Vec::new();
        for (id, probed) in self.take_unused(pids, Instant::now() + CHECK_LIMIT) {
            let (links, failed): (Vec<_>, Vec<_>) = probed
                .links
                .into_iter()
                .map(|(prog, link)| take_uprobe(bpf, prog, link))
                .partition(Result::is_ok);
            // A file whose probes did not all come off is never returned, so it is not probed twice.
            if let Some(Err(e)) = failed.first() {
                warn!("Probes on inode {} not taken off: {e:#}", id.ino());
            } else {
                released.push((id, probed.file, links));
            }
        }
        if released.is_empty() {
            return Vec::new();
        }
        // Sent once the thread runs: without one the files are still here.
        let (send, receive) = mpsc::channel();
        let job = move || receive.recv().map(detach).unwrap_or_default();
        match std::thread::Builder::new().spawn(job) {
            Ok(job) => {
                self.detaching = Some(job);
                send.send(released)
                    .map_or_else(|e| detach(e.0), |()| vec![])
            }
            Err(e) => {
                warn!("No thread to take probes off, discovery waits for it: {e}");
                detach(released)
            }
        }
    }

    /// Take out the files due for release that none of `pids` maps, at this check and the ones before. Past
    /// `deadline` no process is read and none is taken.
    fn take_unused(&mut self, pids: ListPids, deadline: Instant) -> Vec<(FileId, Probed)> {
        let mut unseen = Vec::new();
        for (id, probed) in &mut self.files {
            let due = |links| probed.release == Release::Unused || links == 0;
            match stat(probed.file.as_raw_fd(), b"") {
                Some((links, ino)) if due(links) => {
                    unseen.push((Target::new(*id, &probed.file, ino), probed));
                }
                _ => probed.unused_checks = 0,
            }
        }
        let last_users: Vec<u32> = unseen.iter().filter_map(|(_, p)| p.user).collect();
        let mut take = |pids: Vec<u32>| -> io::Result<bool> {
            let mut pids = pids.into_iter();
            pids.try_for_each(|pid| {
                if Instant::now() > deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                take_used(pid, &mut unseen)
            })?;
            Ok(unseen.is_empty())
        };
        let checked = take(last_users).and_then(|all| if all { Ok(all) } else { take(pids()?) });
        // A process that cannot be read, or was not in time, may map any of them.
        if let Err(e) = checked {
            debug!("Probed files not checked: {e}");
            return Vec::new();
        }
        for (_, probed) in unseen {
            probed.unused_checks += 1;
        }
        self.files
            .extract_if(|_, probed| probed.unused_checks >= UNUSED_CHECKS)
            .collect()
    }
}

/// What tells a mapping of a probed file.
struct Target {
    /// When probed and now: on overlayfs a file written to in one container leaves the number others still show.
    inos: [u64; 2],
    name: Option<String>,
}

impl Target {
    fn new(id: FileId, file: &File, ino: u64) -> Self {
        let path = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok();
        let name = path.as_ref().and_then(|p| p.file_name()?.to_str());
        Self {
            inos: [id.ino(), ino],
            name: name.map(|n| n.trim_end_matches(DELETED).to_owned()),
        }
    }
}

/// Take the files `pid` maps out of `unseen`. The device is not compared: each container's overlayfs has its own.
fn take_used(pid: u32, unseen: &mut Vec<(Target, &mut Probed)>) -> io::Result<()> {
    if unseen.is_empty() {
        return Ok(());
    }
    let maps = match maps::of(pid) {
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => return Ok(()),
        maps => maps?,
    };
    let (mut empty, mut asked) = (true, HashSet::new());
    for map in maps {
        empty = false;
        let name = map.file_name().map(|n| n.trim_end_matches(DELETED));
        let differs = |t: &Target| {
            name.is_some() && t.name.as_deref() == name && !t.inos.contains(&map.inode)
        };
        // On overlayfs maps can show another inode number than stat does, so a file of the same name is asked.
        let ask =
            unseen.iter().any(|(t, _)| differs(t)) && asked.insert((map.name.clone(), map.inode));
        // One that cannot be asked may be any of them.
        let ino = ask.then(|| mapped_ino(pid, &map).filter(|_| asked.len() <= MAX_ASKED));
        unseen.retain_mut(|(target, probed)| {
            let used = map.inode != 0 && target.inos.contains(&map.inode)
                || differs(target)
                    && ino.is_some_and(|ino| ino.is_none_or(|ino| target.inos.contains(&ino)));
            if used {
                (probed.user, probed.unused_checks) = (Some(pid), 0);
            }
            !used
        });
        if unseen.is_empty() {
            break;
        }
    }
    // The maps of a process are those of its main thread, which can end before the others.
    if empty && std::fs::read_dir(format!("/proc/{pid}/task")).is_ok_and(|t| t.count() > 1) {
        return Err(io::Error::other("its main thread has ended"));
    }
    Ok(())
}

/// The inode number stat gives the mapped file. Its link opens for a process of another user only with
/// `CAP_DAC_READ_SEARCH`, so without it a file that was not deleted is looked up by its path.
fn mapped_ino(pid: u32, map: &Mapping) -> Option<u64> {
    let by_path = || {
        let deleted = map
            .name
            .as_os_str()
            .as_bytes()
            .ends_with(DELETED.as_bytes());
        let file = map.file().filter(|_| !deleted)?;
        let path = resolve_in_root(Path::new(&format!("/proc/{pid}/root")), file)?;
        stat(libc::AT_FDCWD, path.as_os_str().as_bytes())
    };
    let found = stat(libc::AT_FDCWD, map.link(pid).as_bytes()).or_else(by_path);
    found.map(|(_, ino)| ino)
}

/// The link count and inode number of `path`, or of `fd` if it is empty. What the kernel has cached will do: a file
/// server that does not answer must not stop discovery.
fn stat(fd: RawFd, path: &[u8]) -> Option<(u32, u64)> {
    let path = CString::new(path).ok()?;
    let flags = libc::AT_EMPTY_PATH | libc::AT_NO_AUTOMOUNT | libc::AT_STATX_DONT_SYNC;
    let mask = libc::STATX_NLINK | libc::STATX_INO;
    // SAFETY: `path` ends in NUL, `buf` has room for one statx, and all zeroes is a valid one.
    unsafe {
        let mut buf: libc::statx = std::mem::zeroed();
        let ret = libc::statx(fd, path.as_ptr(), flags, mask, &raw mut buf);
        (ret == 0).then_some((buf.stx_nlink, buf.stx_ino))
    }
}

/// Every process. An error is one, not an empty list: with no free descriptor every file would look unused.
pub fn all_pids() -> io::Result<Vec<u32>> {
    std::fs::read_dir("/proc")?
        .filter_map(|e| e.map(|e| e.file_name().to_str()?.parse().ok()).transpose())
        .collect()
}

/// Close the links, each of which waits for the kernel, and return the files.
fn detach(released: Vec<Released>) -> Vec<(FileId, File)> {
    let detach = |(id, file, links): Released| {
        drop(links);
        debug!(
            "Probes taken off a file no longer used (inode {})",
            id.ino()
        );
        (id, file)
    };
    released.into_iter().map(detach).collect()
}

#[cfg(test)]
mod tests;
