//! A probe target's file, opened once: its offsets are read and its uprobes attached through that one open
//! file, so a process can neither point the agent at a file outside its own root nor swap the file between
//! the two.

use std::{
    collections::VecDeque,
    ffi::OsString,
    fs::{File, OpenOptions},
    io,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
    path::{Component, Path, PathBuf},
};

use super::discovery::FileId;

/// Symlinks followed in one path before giving up, as the kernel's limit.
const MAX_SYMLINKS: usize = 40;

/// A regular file opened for reading. Its `path()` reaches this same file while it stays open.
pub struct Pinned {
    file: File,
    /// The process whose mounts hold the file, for its filesystem type; `None` for the agent's own.
    owner: Option<u32>,
}

impl Pinned {
    /// Open `path`. A `/proc/<pid>/root/...` path is resolved inside that root, symlinks included, so it
    /// cannot lead out of it. Any other path, a host path or `/proc/<pid>/exe`, is opened as it is. Only a
    /// regular file opens: a FIFO or a device would block or misread.
    pub fn open(path: &str) -> io::Result<Self> {
        let owner = path
            .strip_prefix("/proc/")
            .and_then(|rest| rest.split('/').next())
            .and_then(|pid| pid.parse().ok());
        let file = match path
            .strip_prefix("/proc/")
            .and_then(|rest| rest.split_once("/root/"))
        {
            Some((pid, rel)) => {
                open_in_root(Path::new(&format!("/proc/{pid}/root")), Path::new(rel))?
            }
            None => regular(open_flags(Path::new(path), libc::O_NONBLOCK)?)?,
        };
        Ok(Self { file, owner })
    }

    /// The path that reaches this open file, for reading it again and for attaching uprobes to it.
    pub fn path(&self) -> String {
        fd_path(&self.file)
    }

    pub fn file(&self) -> &File {
        &self.file
    }

    /// Identity of the file, keyed without st_dev only on overlayfs (see `FileId`).
    pub fn id(&self) -> Option<FileId> {
        let meta = self.file.metadata().ok()?;
        if self.fs_type().as_deref() == Some("overlay") {
            return Some(FileId::Overlay {
                ino: meta.ino(),
                size: meta.size(),
                mtime: (meta.mtime(), meta.mtime_nsec()),
                ctime: (meta.ctime(), meta.ctime_nsec()),
            });
        }
        Some(FileId::Device {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }

    /// Filesystem type of the mount the open file is on, looked up by its mount id in the owner's mounts.
    fn fs_type(&self) -> Option<String> {
        let fdinfo =
            std::fs::read_to_string(format!("/proc/self/fdinfo/{}", self.file.as_raw_fd())).ok()?;
        let mnt_id: i32 = fdinfo
            .lines()
            .find_map(|l| l.strip_prefix("mnt_id:"))?
            .trim()
            .parse()
            .ok()?;
        let process = match self.owner {
            Some(pid) => procfs::process::Process::new(i32::try_from(pid).ok()?).ok()?,
            None => procfs::process::Process::myself().ok()?,
        };
        process
            .mountinfo()
            .ok()?
            .into_iter()
            .find(|m| m.mnt_id == mnt_id)
            .map(|m| m.fs_type)
    }
}

fn fd_path(file: &File) -> String {
    format!("/proc/self/fd/{}", file.as_raw_fd())
}

fn open_flags(path: &Path, flags: i32) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(flags | libc::O_CLOEXEC)
        .open(path)
}

fn regular(file: File) -> io::Result<File> {
    if file.metadata()?.file_type().is_file() {
        Ok(file)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ))
    }
}

/// Open `path` as a process chrooted at `root` would, one name at a time below directories already open:
/// a symlink is read and resolved against `root` here, never followed by the kernel, so `..` and absolute
/// targets stay inside it, and a name swapped for a symlink while this runs fails to open.
fn open_in_root(root: &Path, path: &Path) -> io::Result<File> {
    let directory = libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW;
    let root = open_flags(root, libc::O_PATH | libc::O_DIRECTORY)?;
    let mut dirs: Vec<File> = Vec::new();
    let mut rest: VecDeque<OsString> = names(path);
    let mut symlinks = 0;
    while let Some(name) = rest.pop_front() {
        if name == ".." {
            dirs.pop();
            continue;
        }
        let at = PathBuf::from(fd_path(dirs.last().unwrap_or(&root))).join(&name);
        if std::fs::symlink_metadata(&at)?.file_type().is_symlink() {
            symlinks += 1;
            if symlinks > MAX_SYMLINKS {
                return Err(io::Error::from_raw_os_error(libc::ELOOP));
            }
            let target = std::fs::read_link(&at)?;
            if target.is_absolute() {
                dirs.clear();
            }
            for part in names(&target).into_iter().rev() {
                rest.push_front(part);
            }
        } else if rest.is_empty() {
            return regular(open_flags(&at, libc::O_NOFOLLOW | libc::O_NONBLOCK)?);
        } else {
            dirs.push(open_flags(&at, directory)?);
        }
    }
    Err(io::Error::new(io::ErrorKind::InvalidInput, "no file named"))
}

fn names(path: &Path) -> VecDeque<OsString> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_os_string()),
            Component::ParentDir => Some(OsString::from("..")),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn root(name: &str) -> io::Result<PathBuf> {
        let root = std::env::temp_dir().join(format!("hb-pinned-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("usr/lib"))?;
        std::fs::write(root.join("usr/lib/libssl.so.3"), b"inside")?;
        Ok(root)
    }

    fn read(file: &File) -> io::Result<String> {
        std::fs::read_to_string(fd_path(file))
    }

    /// Absolute and `..` symlinks resolve inside the root, as the process sees them.
    #[test]
    fn symlinks_resolve_inside_the_root() -> io::Result<()> {
        let root = root("inside")?;
        symlink("/usr/lib/libssl.so.3", root.join("abs"))?;
        symlink("../../../../usr/lib/libssl.so.3", root.join("usr/lib/up"))?;
        symlink("/usr", root.join("lib"))?;
        for path in [
            "usr/lib/libssl.so.3",
            "abs",
            "usr/lib/up",
            "lib/lib/libssl.so.3",
        ] {
            assert_eq!(
                read(&open_in_root(&root, Path::new(path))?)?,
                "inside",
                "{path}"
            );
        }
        std::fs::remove_dir_all(&root)
    }

    /// A symlink naming a file outside the root reaches the file of that name inside it, or nothing.
    #[test]
    fn a_symlink_out_of_the_root_stays_in_it() -> io::Result<()> {
        let root = root("escape")?;
        let outside =
            std::env::temp_dir().join(format!("hb-pinned-outside-{}", std::process::id()));
        std::fs::write(&outside, b"outside")?;
        symlink(&outside, root.join("abs-out"))?;
        symlink(
            "../../../..".to_owned() + &outside.to_string_lossy(),
            root.join("usr/lib/up-out"),
        )?;
        for path in ["abs-out", "usr/lib/up-out"] {
            assert!(open_in_root(&root, Path::new(path)).is_err(), "{path}");
        }
        std::fs::remove_file(&outside)?;
        std::fs::remove_dir_all(&root)
    }

    /// A FIFO or a directory is refused at once instead of blocking the agent or being read as an ELF.
    #[test]
    fn only_a_regular_file_opens() -> io::Result<()> {
        let root = root("fifo")?;
        let fifo = root.join("usr/lib/libssl.so.9");
        let status = std::process::Command::new("mkfifo").arg(&fifo).status()?;
        assert!(status.success());
        assert!(open_in_root(&root, Path::new("usr/lib/libssl.so.9")).is_err());
        assert!(open_in_root(&root, Path::new("usr/lib")).is_err());
        assert!(Pinned::open(&fifo.to_string_lossy()).is_err());
        std::fs::remove_dir_all(&root)
    }

    /// The pinned path keeps reaching the opened file after its name points elsewhere.
    #[test]
    fn the_pinned_path_outlives_a_swap() -> io::Result<()> {
        let root = root("swap")?;
        let pinned = Pinned::open(&root.join("usr/lib/libssl.so.3").to_string_lossy())?;
        std::fs::remove_file(root.join("usr/lib/libssl.so.3"))?;
        std::fs::write(root.join("usr/lib/libssl.so.3"), b"swapped")?;
        assert_eq!(std::fs::read_to_string(pinned.path())?, "inside");
        assert!(pinned.id().is_some());
        std::fs::remove_dir_all(&root)
    }

    /// A `/proc/<pid>/root` path is resolved inside that process's root.
    #[test]
    fn a_proc_root_path_opens_inside_its_root() -> io::Result<()> {
        let me = std::process::id();
        let pinned = Pinned::open(&format!("/proc/{me}/root/proc/self/status"));
        // procfs files are not regular files to this check's eye only if they are not: status is one.
        assert!(pinned.is_ok());
        let exe = Pinned::open(&format!("/proc/{me}/exe"))?;
        assert_eq!(exe.id(), Pinned::open("/proc/self/exe")?.id());
        Ok(())
    }
}
