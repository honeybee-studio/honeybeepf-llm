//! The files the probes sit on. A uprobe holds its file, so a deleted one keeps its disk space until its probes
//! come off, which is done once no process maps it any more.

use std::{
    collections::HashMap,
    fs::File,
    io,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use aya::{Ebpf, programs::uprobe::UProbeLinkId};
use log::{debug, warn};

use crate::probes::{
    discovery::{DELETED, FileId},
    maps, take_uprobe,
};

/// How often the files are checked for one nobody uses.
const CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// Checks in a row that must find no user: a process forked while one of them read `/proc` can be missed.
const UNUSED_CHECKS: u8 = 2;

/// A program and the uprobe link it holds on a file.
pub type ProbeLink = (&'static str, UProbeLinkId);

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
    /// Closes the links of released files, each of which waits for the kernel.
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
    pub fn poll(
        &mut self,
        bpf: &mut Ebpf,
        now: Instant,
        pids: impl IntoIterator<Item = u32>,
    ) -> Vec<(FileId, File)> {
        if let Some(detaching) = self.detaching.take_if(|job| job.is_finished()) {
            return detaching.join().unwrap_or_default();
        }
        if self.detaching.is_some() || self.next_check.is_some_and(|at| now < at) {
            return Vec::new();
        }
        self.next_check = Some(now + CHECK_INTERVAL);
        let mut released = Vec::new();
        for (id, probed) in self.take_unused(pids) {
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
        if !released.is_empty() {
            let detach = |(id, file, links): (FileId, File, Vec<_>)| {
                drop(links);
                debug!(
                    "Probes taken off a file no longer used (inode {})",
                    id.ino()
                );
                (id, file)
            };
            self.detaching = Some(std::thread::spawn(move || {
                released.into_iter().map(detach).collect()
            }));
        }
        Vec::new()
    }

    /// Take out the files due for release that none of `pids` maps, at this check and the ones before.
    fn take_unused(&mut self, pids: impl IntoIterator<Item = u32>) -> Vec<(FileId, Probed)> {
        let mut unseen = Vec::new();
        for probed in self.files.values_mut() {
            let due = |links| probed.release == Release::Unused || links == 0;
            match probed.file.metadata() {
                Ok(meta) if due(meta.nlink()) => {
                    unseen.push((Target::new(&probed.file, meta.ino()), probed));
                }
                _ => probed.unused_checks = 0,
            }
        }
        let last_users: Vec<u32> = unseen.iter().filter_map(|(_, p)| p.user).collect();
        for pid in last_users.into_iter().chain(pids) {
            if unseen.is_empty() {
                break;
            }
            // A process that cannot be read may map any of them.
            if let Err(e) = take_used(pid, &mut unseen) {
                debug!("Probed files not checked: maps of PID {pid}: {e}");
                return Vec::new();
            }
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
    ino: u64,
    name: Option<String>,
}

impl Target {
    fn new(file: &File, ino: u64) -> Self {
        let path = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok();
        let name = path.as_ref().and_then(|p| p.file_name()?.to_str());
        Self {
            ino,
            name: name.map(|n| n.trim_end_matches(DELETED).to_owned()),
        }
    }
}

/// Take the files `pid` maps out of `unseen`. The device is not compared: each container's overlayfs has its own.
fn take_used(pid: u32, unseen: &mut Vec<(Target, &mut Probed)>) -> io::Result<()> {
    let maps = match maps::of(pid) {
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => return Ok(()),
        maps => maps?,
    };
    for map in maps.filter(|m| m.inode != 0) {
        let name = map.file_name().map(|n| n.trim_end_matches(DELETED));
        // On overlayfs maps can show another inode number than stat does, so a file of the same name is asked.
        let named = |t: &Target| name.is_some() && t.name.as_deref() == name;
        let stat_ino = unseen
            .iter()
            .any(|(t, _)| named(t))
            .then(|| std::fs::metadata(map.link(pid)).ok().map(|m| m.ino()))
            .flatten();
        unseen.retain_mut(|(target, probed)| {
            let used = map.inode == target.ino
                || named(target) && stat_ino.is_none_or(|ino| ino == target.ino);
            if used {
                (probed.user, probed.unused_checks) = (Some(pid), 0);
            }
            !used
        });
        if unseen.is_empty() {
            break;
        }
    }
    Ok(())
}

/// Every process, `/proc` being read only once the first is asked for.
pub fn all_pids() -> impl Iterator<Item = u32> {
    std::iter::once_with(|| std::fs::read_dir("/proc"))
        .flatten()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
}

#[cfg(test)]
mod tests;
