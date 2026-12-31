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
        let dir = std::env::temp_dir().join(format!("hb-probed-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("sh-{name}"));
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

    fn probed(&self, release: Release) -> Result<ProbedFiles> {
        let path = self.path.to_string_lossy();
        let id = Pinned::open(&path)?.id().context("no identity")?;
        let mut files = ProbedFiles::default();
        files.add(id, &path, Vec::new(), release);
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

/// Whether the one file is released within `checks` checks.
fn released(files: &mut ProbedFiles, pids: &[u32], checks: u8) -> bool {
    (0..checks).any(|_| files.take_unused(pids.iter().copied()).len() == 1)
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
    let gone = || maps::of(child).map_or(true, |mut maps| maps.next().is_none());
    for _ in 0..500 {
        if gone() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(gone(), "the child outlived its stdin");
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
