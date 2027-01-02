use std::{
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Child, Command, Stdio},
};

use anyhow::{Context, Result};

use super::*;
use crate::probes::pinned::Pinned;

/// A shell of its own file, so that no other process maps it.
struct Shell {
    dir: PathBuf,
    path: PathBuf,
}

impl Shell {
    fn new(name: &str) -> Result<Self> {
        Self::with_file_name(name, &format!("sh-{name}"))
    }

    fn with_file_name(name: &str, file: &str) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("hb-probed-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(file);
        // Copied by another process: this one would hold the file open for writing across a fork.
        let copied = Command::new("cp").arg("/bin/sh").arg(&path).status()?;
        anyhow::ensure!(copied.success(), "cp failed");
        Ok(Self { dir, path })
    }

    /// Run `script`, which prints a line once it is up; it ends at the latest when its stdin closes.
    fn run(&self, script: &str) -> Result<(Child, String)> {
        let mut child = Command::new(&self.path)
            .args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut line = String::new();
        BufReader::new(child.stdout.take().context("stdout")?).read_line(&mut line)?;
        Ok((child, line.trim().to_owned()))
    }

    fn id(&self) -> Result<FileId> {
        let file = Pinned::open(&self.path.to_string_lossy())?;
        file.id().context("no identity")
    }

    fn probed(&self, release: Release) -> Result<ProbedFiles> {
        self.probed_as(self.id()?, release)
    }

    fn probed_as(&self, id: FileId, release: Release) -> Result<ProbedFiles> {
        let mut files = ProbedFiles::default();
        files.add(id, &self.path.to_string_lossy(), Vec::new(), release);
        Ok(files)
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn stop(mut child: Child) -> io::Result<()> {
    child.kill()?;
    child.wait().map(drop)
}

fn in_time() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

/// Whether the one file is released within `checks` checks.
fn released(files: &mut ProbedFiles, pids: &[u32], checks: u8) -> bool {
    (0..checks).any(|_| files.take_unused(&|| Ok(pids.to_vec()), in_time()).len() == 1)
}

fn wait_until(what: &str, done: impl Fn() -> bool) -> Result<()> {
    for _ in 0..500 {
        if done() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    anyhow::bail!("not in 5 s: {what}")
}

fn maps_nothing(pid: u32) -> bool {
    maps::of(pid).map_or(true, |mut maps| maps.next().is_none())
}

/// One of two processes of a deleted file ends: the probes stay for the other, and come off after it.
#[test]
fn a_deleted_file_is_released_after_its_last_process() -> Result<()> {
    let shell = Shell::new("shared")?;
    let ((first, _), (second, _)) = (shell.run("echo; read x")?, shell.run("echo; read x")?);
    let mut files = shell.probed(Release::Deleted)?;
    std::fs::remove_file(&shell.path)?;
    let pids = [first.id(), second.id()];
    assert!(!released(&mut files, &pids, 3));
    stop(first)?;
    assert!(!released(&mut files, &pids, 3), "the second still runs");
    stop(second)?;
    assert!(!released(&mut files, &pids, 1), "one check is not enough");
    assert!(released(&mut files, &pids, 1));
    Ok(())
}

/// A child that was only forked, never exec'd, keeps the probes after its parent, the last known user, ends.
#[test]
fn a_forked_child_keeps_the_probes() -> Result<()> {
    let shell = Shell::new("forked")?;
    let (mut parent, child) = shell.run("exec 3<&0; (read x <&3) & echo $!; wait")?;
    let child: u32 = child.parse()?;
    let stdin = parent.stdin.take();
    let mut files = shell.probed(Release::Deleted)?;
    std::fs::remove_file(&shell.path)?;
    assert!(!released(&mut files, &[parent.id()], 1));
    stop(parent)?;
    assert!(!released(&mut files, &[child], 3), "the child maps it");
    drop(stdin);
    wait_until("the child ends with its stdin", || maps_nothing(child))?;
    assert!(released(&mut files, &[child], 2));
    Ok(())
}

/// A file that still has a name keeps its probes for the next process, except a netty-tcnative copy.
#[test]
fn a_named_file_keeps_its_probes_until_it_is_deleted() -> Result<()> {
    let shell = Shell::new("named")?;
    let link = shell.dir.join("second-name");
    std::fs::hard_link(&shell.path, &link)?;
    let mut library = shell.probed(Release::Deleted)?;
    let mut tcnative = shell.probed(Release::Unused)?;
    assert!(!released(&mut library, &[], 5));
    assert!(released(&mut tcnative, &[], 2));
    std::fs::remove_file(&shell.path)?;
    assert!(!released(&mut library, &[], 5), "one name is left");
    std::fs::remove_file(&link)?;
    assert!(released(&mut library, &[], 2));
    Ok(())
}

/// A process whose maps cannot be read may use any file, so nothing is released.
#[test]
fn a_process_that_cannot_be_read_holds_every_file() -> Result<()> {
    let shell = Shell::new("unreadable")?;
    let mut files = shell.probed(Release::Unused)?;
    // Root can read every process.
    if File::open("/proc/1/maps").is_err() {
        assert!(!released(&mut files, &[1], 5));
    }
    assert!(released(&mut files, &[], 2));
    Ok(())
}

/// A process of another file with the same name holds the probes only while the two cannot be told apart: its link
/// needs a capability, its path does not.
#[test]
fn another_file_of_the_same_name_is_told_apart_by_its_path() -> Result<()> {
    let old = Shell::with_file_name("same-old", "sh-same")?;
    let new = Shell::with_file_name("same-new", "sh-same")?;
    let (running, _) = new.run("echo; read x")?;
    let pids = [running.id()];
    let mut files = old.probed(Release::Deleted)?;
    let mut again = old.probed(Release::Deleted)?;
    std::fs::remove_file(&old.path)?;
    assert!(released(&mut files, &pids, 2));

    let map = maps::of(running.id())?.find(|m| m.file_name() == Some("sh-same"));
    let link = map.context("not mapped")?.link(running.id());
    std::fs::remove_file(&new.path)?;
    std::fs::write(new.dir.join("sh-same (deleted)"), "not the mapped file")?;
    let opens = std::fs::metadata(link).is_ok();
    assert_eq!(released(&mut again, &pids, 5), opens, "deleted too");
    stop(running)?;
    Ok(())
}

/// On overlayfs a file written to in one container gets a new inode number there, while the containers that share
/// the image still show the one it had when probed.
#[test]
fn a_mapping_with_the_inode_number_at_the_attach_keeps_the_probes() -> Result<()> {
    let (lower, upper) = (Shell::new("lower")?, Shell::new("upper")?);
    let (other_container, _) = lower.run("echo; read x")?;
    let mut files = upper.probed_as(lower.id()?, Release::Deleted)?;
    std::fs::remove_file(&upper.path)?;
    let pids = [other_container.id()];
    assert!(!released(&mut files, &pids, 5));
    stop(other_container)?;
    assert!(released(&mut files, &pids, 2));
    Ok(())
}

/// The maps of a process whose main thread ended read as empty while its other threads run on.
#[test]
fn a_process_without_its_main_thread_holds_every_file() -> Result<()> {
    const SCRIPT: &str = "import ctypes, sys, threading
threading.Thread(target=sys.stdin.read).start()
ctypes.CDLL(None).pthread_exit(None)";
    let shell = Shell::new("threads")?;
    let mut files = shell.probed(Release::Unused)?;
    let child = Command::new("python3")
        .args(["-c", SCRIPT])
        .stdin(Stdio::piped())
        .spawn()
        .context("python3")?;
    let pids = [child.id()];
    let stat = format!("/proc/{}/stat", child.id());
    wait_until("the main thread ends", || {
        std::fs::read_to_string(&stat).is_ok_and(|s| s.contains(") Z "))
    })?;
    assert!(maps_nothing(child.id()));
    assert!(!released(&mut files, &pids, 5));
    stop(child)?;
    assert!(released(&mut files, &pids, 2));
    Ok(())
}

/// With `/proc` unreadable no process is seen, which is not the same as none running.
#[test]
fn nothing_is_released_while_the_processes_cannot_be_listed() -> Result<()> {
    let shell = Shell::new("unlisted")?;
    let mut files = shell.probed(Release::Unused)?;
    for _ in 0..5 {
        let failed = || Err(io::Error::from_raw_os_error(libc::EMFILE));
        assert!(files.take_unused(&failed, in_time()).is_empty());
    }
    assert!(released(&mut files, &[], 2));
    assert!(all_pids()?.contains(&std::process::id()));
    Ok(())
}

/// Discovery waits for a check, so one that runs out of time stops, and a file it did not rule out stays.
#[test]
fn nothing_is_released_by_a_check_out_of_time() -> Result<()> {
    let shell = Shell::new("late")?;
    let mut files = shell.probed(Release::Unused)?;
    let pids = || Ok(vec![std::process::id()]);
    for _ in 0..3 {
        assert!(files.take_unused(&pids, Instant::now()).is_empty());
    }
    assert!(released(&mut files, &[std::process::id()], 2));
    Ok(())
}
