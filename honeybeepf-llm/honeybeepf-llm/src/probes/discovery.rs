use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::OsString,
    path::{Component, Path, PathBuf},
    process::Command,
};

use anyhow::Result;
use log::{debug, warn};
use object::{Object, ObjectSection, ObjectSymbol, read::ReadCache};
use regex::Regex;

use super::{builtin::llm::is_tls_library, maps};

/// What the kernel appends to the path of a file that is gone, in `/proc/<pid>/exe` and in maps.
pub const DELETED: &str = " (deleted)";

/// The path a `/proc/<pid>/exe` link names, without the deleted mark; `None` for any other path.
pub fn exe_link_target(path: &str) -> Option<String> {
    if !(path.starts_with("/proc/") && path.ends_with("/exe")) {
        return None;
    }
    let target = std::fs::read_link(path).ok()?;
    Some(
        target
            .to_string_lossy()
            .trim_end_matches(DELETED)
            .to_owned(),
    )
}

/// Resolves a path from a process's namespace to the host filesystem.
/// Handles containerized processes by looking through /proc/<PID>/root.
pub fn resolve_host_path(pid: i32, container_path: &std::path::Path) -> PathBuf {
    if container_path.starts_with("/proc") {
        return container_path.to_path_buf();
    }

    // /proc/<PID>/root/<CONTAINER_PATH>
    let mut root_path = PathBuf::from(format!("/proc/{pid}/root"));
    let relative_path = container_path.strip_prefix("/").unwrap_or(container_path);
    root_path.push(relative_path);

    root_path
}

/// Resolve `path` under `root` as a process chrooted there would, symlinks included.
/// Absolute symlinks and `..` would otherwise escape `/proc/<pid>/root` to the agent's own root.
pub fn resolve_in_root(root: &Path, path: &Path) -> Option<PathBuf> {
    const MAX_SYMLINKS: usize = 40;

    let mut rest: VecDeque<OsString> = path.components().filter_map(component_name).collect();
    let mut resolved = PathBuf::new();
    let mut symlinks = 0;
    while let Some(name) = rest.pop_front() {
        if name == ".." {
            resolved.pop();
            continue;
        }
        let next = resolved.join(&name);
        let meta = std::fs::symlink_metadata(root.join(&next)).ok()?;
        if !meta.file_type().is_symlink() {
            resolved = next;
            continue;
        }
        symlinks += 1;
        if symlinks > MAX_SYMLINKS {
            return None;
        }
        let target = std::fs::read_link(root.join(&next)).ok()?;
        if target.is_absolute() {
            resolved.clear();
        }
        for part in target.components().rev().filter_map(component_name) {
            rest.push_front(part);
        }
    }
    Some(root.join(resolved))
}

fn component_name(c: Component<'_>) -> Option<OsString> {
    match c {
        Component::Normal(s) => Some(s.to_os_string()),
        Component::ParentDir => Some(OsString::from("..")),
        _ => None,
    }
}

/// Identity of a library file; per-process and per-container paths to one library share it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileId {
    Device {
        dev: u64,
        ino: u64,
    },
    /// overlayfs gives each container mount its own st_dev but reports the lower file's inode
    /// and times, and uprobes attach to that lower inode; size and times stand in for dev.
    Overlay {
        ino: u64,
        size: u64,
        mtime: (i64, i64),
        ctime: (i64, i64),
    },
}

impl FileId {
    pub fn ino(&self) -> u64 {
        match self {
            FileId::Device { ino, .. } | FileId::Overlay { ino, .. } => *ino,
        }
    }
}

/// Identity of the file behind `path`, keyed without st_dev only on overlayfs.
pub fn file_identity(path: &str) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;

    let meta = std::fs::metadata(path).ok()?;
    if fs_type(path).as_deref() == Some("overlay") {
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

/// Filesystem type of the innermost mount holding `path`, from the owning process's mountinfo.
fn fs_type(path: &str) -> Option<String> {
    let (process, inner) = match path
        .strip_prefix("/proc/")
        .and_then(|rest| rest.split_once("/root/"))
    {
        Some((pid, rel)) => (
            procfs::process::Process::new(pid.parse().ok()?).ok()?,
            PathBuf::from("/").join(rel),
        ),
        None => (
            procfs::process::Process::myself().ok()?,
            PathBuf::from(path),
        ),
    };
    // Mount points are relative to that process's root; on ties the later (top) mount wins.
    process
        .mountinfo()
        .ok()?
        .into_iter()
        .filter(|m| inner.starts_with(&m.mount_point))
        .max_by_key(|m| m.mount_point.components().count())
        .map(|m| m.fs_type)
}

/// Find libraries matching a regex pattern across all running processes.
/// Also includes system libraries found via ldconfig.
pub fn find_libraries_all(
    pattern: &Regex,
    ldconfig_substring: Option<&str>,
) -> Result<HashSet<String>> {
    let mut paths = HashSet::new();

    // Include system libraries via ldconfig if a substring is provided
    if let Some(substring) = ldconfig_substring {
        debug!("Finding system libraries via ldconfig for '{substring}'...");
        if let Ok(system_libs) = find_system_libraries(substring) {
            for path in system_libs {
                paths.insert(path);
            }
        }
    }

    // Scan running processes
    debug!("Scanning processes for libraries matching pattern...");
    if let Ok(procs) = procfs::process::all_processes() {
        for p in procs {
            let Ok(process) = p else {
                continue;
            };

            let Ok(maps) = maps::of(process.pid as u32) else {
                continue;
            };

            let wanted = maps.filter(|m| m.file_name().is_some_and(|name| pattern.is_match(name)));
            paths.extend(mapped_paths(process.pid as u32, wanted));
        }
    }

    Ok(paths)
}

/// Find system libraries via ldconfig matching a substring.
pub fn find_system_libraries(substring: &str) -> Result<Vec<String>> {
    let mut paths = Vec::new();

    match Command::new("ldconfig").arg("-p").output() {
        Ok(output) => {
            if !output.status.success() {
                warn!("ldconfig exited with status: {}", output.status);
            }
            let stdout = String::from_utf8_lossy(&output.stdout);
            for line in stdout.lines() {
                if line.contains(substring) {
                    let parts: Vec<&str> = line.split("=>").collect();
                    if parts.len() > 1 {
                        let path = parts[1].trim().to_string();
                        if !paths.contains(&path) {
                            debug!("Found system library via ldconfig: {path}");
                            paths.push(path);
                        }
                    }
                }
            }
        }
        Err(e) => {
            warn!("Failed to execute ldconfig: {e}");
        }
    }

    Ok(paths)
}

/// File offsets of the functions in `names` that the ELF file at `path` exports in `.dynsym`.
pub fn exported_function_offsets<'n>(
    path: &str,
    names: &[&'n str],
) -> Result<HashMap<&'n str, u64>> {
    // ReadCache reads only headers and the dynamic tables, not the whole (120 MB for node) file.
    let cache = ReadCache::new(std::fs::File::open(path)?);
    let budget = super::elf_budget::Budget::default();
    let obj = object::File::parse(budget.over(&cache))?;
    Ok(function_offsets(&obj, obj.dynamic_symbols(), names))
}

/// Longest `.symtab` or `.strtab` read; a larger table, as in a crafted file, is not read.
const MAX_SYMBOL_TABLE: u64 = 64 << 20;

/// File offsets of the functions in `names` listed in the `.symtab` of the ELF file at `path`, which a
/// program that links a library statically but is not stripped keeps without exporting them.
pub fn static_function_offsets<'n>(path: &str, names: &[&'n str]) -> Result<HashMap<&'n str, u64>> {
    use object::{
        LittleEndian as LE, SectionIndex,
        elf::{SHN_LORESERVE, SHN_UNDEF, STT_FUNC, STT_GNU_IFUNC, Sym64},
    };

    let cache = ReadCache::new(std::fs::File::open(path)?);
    let budget = super::elf_budget::Budget::default();
    let obj = object::File::parse(budget.over(&cache))?;
    let (Some(symtab), Some(strtab)) = (
        obj.section_by_name(".symtab"),
        obj.section_by_name(".strtab"),
    ) else {
        return Ok(HashMap::new());
    };
    if !obj.is_64()
        || !obj.is_little_endian()
        || symtab.size().max(strtab.size()) > MAX_SYMBOL_TABLE
    {
        return Ok(HashMap::new());
    }
    // Each table in one read: going through the object crate reads every name on its own.
    let strings = strtab.data()?;
    // Most files that keep a `.symtab` list none of these, which one pass over the names shows.
    if !strings
        .split(|&b| b == 0)
        .any(|name| names.iter().any(|n| n.as_bytes() == name))
    {
        return Ok(HashMap::new());
    }
    let symbols: &[Sym64<LE>] = object::pod::slice_from_all_bytes(symtab.data()?)
        .map_err(|()| anyhow::anyhow!("{path}: .symtab is not a whole number of entries"))?;
    let mut offsets = HashMap::new();
    for sym in symbols {
        let (kind, index) = (sym.st_info & 0xf, sym.st_shndx.get(LE));
        if !matches!(kind, STT_FUNC | STT_GNU_IFUNC) || index == SHN_UNDEF || index >= SHN_LORESERVE
        {
            continue;
        }
        let Some(name) = names
            .iter()
            .find(|n| name_is(strings, sym.st_name.get(LE) as usize, n))
        else {
            continue;
        };
        let Ok(section) = obj.section_by_index(SectionIndex(index.into())) else {
            continue;
        };
        if let (Some((file_offset, _)), Some(rel)) = (
            section.file_range(),
            sym.st_value.get(LE).checked_sub(section.address()),
        ) {
            offsets.entry(*name).or_insert(file_offset + rel);
        }
    }
    Ok(offsets)
}

/// Whether the string at `at` in a string table is `name`: only its bytes and the NUL after them are read, so a
/// table without NULs costs no more per symbol.
fn name_is(strings: &[u8], at: usize, name: &str) -> bool {
    let name = name.as_bytes();
    strings
        .get(at..)
        .is_some_and(|s| s.starts_with(name) && s.get(name.len()) == Some(&0))
}

fn function_offsets<'d, 'n, O, S>(
    obj: &O,
    symbols: impl Iterator<Item = S>,
    names: &[&'n str],
) -> HashMap<&'n str, u64>
where
    O: Object<'d>,
    S: ObjectSymbol<'d>,
{
    let mut offsets = HashMap::new();
    for sym in symbols {
        if !sym.is_definition() || sym.kind() != object::SymbolKind::Text {
            continue;
        }
        let Some(name) = sym
            .name()
            .ok()
            .and_then(|n| names.iter().find(|w| **w == n))
        else {
            continue;
        };
        let Some(section) = sym
            .section_index()
            .and_then(|i| obj.section_by_index(i).ok())
        else {
            continue;
        };
        // uprobes take a file offset; in a non-PIE executable the address is far above it.
        if let (Some((file_offset, _)), Some(rel)) = (
            section.file_range(),
            sym.address().checked_sub(section.address()),
        ) {
            offsets.entry(*name).or_insert(file_offset + rel);
        }
    }
    offsets
}

/// Host path of a process's main executable. One removed or replaced since the process started (an
/// auto-update) has no path left, so it is `/proc/<pid>/exe`, which still opens it for reads and uprobes.
pub fn get_process_exe(pid: u32) -> Option<String> {
    let exe = procfs::process::Process::new(pid as i32).ok()?.exe().ok()?;
    if exe.to_string_lossy().ends_with(DELETED) {
        let link = format!("/proc/{pid}/exe");
        return Path::new(&link).exists().then_some(link);
    }
    let host_path = resolve_host_path(pid as i32, &exe);
    host_path
        .exists()
        .then(|| host_path.to_string_lossy().into_owned())
}

/// Each running process with the host path of its main executable.
pub fn find_process_executables() -> Vec<(u32, String)> {
    let Ok(procs) = procfs::process::all_processes() else {
        return Vec::new();
    };
    procs
        .filter_map(std::result::Result::ok)
        .filter_map(|p| {
            let pid = p.pid as u32;
            Some((pid, get_process_exe(pid)?))
        })
        .collect()
}

/// The files a process maps whose name is `wanted`; no other file is looked at.
pub fn get_process_libraries(pid: u32, wanted: impl Fn(&str) -> bool) -> HashSet<String> {
    match maps::of(pid) {
        Ok(maps) => mapped_paths(pid, maps.filter(|m| m.file_name().is_some_and(&wanted))),
        Err(e) => {
            debug!("Failed to read maps for process {pid}: {e}");
            HashSet::new()
        }
    }
}

/// Host paths of the files behind `maps` of `pid`. A TLS library deleted since it was loaded (a package upgrade,
/// or Netty removing the one it unpacked) has no path left, so it is one of its `/proc/<pid>/map_files` links.
fn mapped_paths(pid: u32, maps: impl Iterator<Item = maps::Mapping>) -> HashSet<String> {
    let mut paths = HashSet::new();
    let mut deleted = HashSet::new();
    for map in maps {
        // Also right for a file whose own name ends in the mark: its link opens it too.
        if map
            .file_name()
            .is_some_and(|name| name.ends_with(DELETED) && is_tls_library(name))
        {
            let link = map.link(pid);
            // A library has several mappings, and each link would be opened to identify its file.
            if deleted.insert((map.name, map.inode)) {
                paths.insert(link);
            }
            continue;
        }
        let host_path = resolve_host_path(pid as i32, &map.name);
        if host_path.exists() {
            paths.insert(host_path.to_string_lossy().into_owned());
        }
    }
    paths
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A sparse ELF file whose `.dynsym` claims 200 MB: it takes no disk, and parsing it must fail instead of
    /// allocating the table. `name` keeps parallel tests apart.
    fn sparse_elf(name: &str) -> std::path::PathBuf {
        const DYNSYM_SIZE: u64 = 24 * 8_738_134;
        let mut elf = vec![0u8; 0x1000];
        elf[..8].copy_from_slice(b"\x7fELF\x02\x01\x01\0");
        let header: [(usize, &[u8]); 8] = [
            (16, &3u16.to_le_bytes()),  // e_type: shared object
            (18, &62u16.to_le_bytes()), // e_machine: x86-64
            (20, &1u32.to_le_bytes()),  // e_version
            (40, &64u64.to_le_bytes()), // e_shoff
            (52, &64u16.to_le_bytes()), // e_ehsize
            (58, &64u16.to_le_bytes()), // e_shentsize
            (60, &3u16.to_le_bytes()),  // e_shnum
            (62, &2u16.to_le_bytes()),  // e_shstrndx
        ];
        // (name, type, flags, offset, size, link, entsize) of sections 1 and 2; section 0 stays null.
        let sections: [(u32, u32, u64, u64, u64, u32, u64); 2] = [
            (1, 11, 2, 0x1000, DYNSYM_SIZE, 2, 24), // .dynsym
            (9, 3, 0, 0x200, 19, 0, 0),             // .shstrtab
        ];
        for (at, bytes) in header {
            elf[at..at + bytes.len()].copy_from_slice(bytes);
        }
        for (i, (name, kind, flags, offset, size, link, entsize)) in
            sections.into_iter().enumerate()
        {
            let at = 64 + 64 * (i + 1);
            elf[at..at + 4].copy_from_slice(&name.to_le_bytes());
            elf[at + 4..at + 8].copy_from_slice(&kind.to_le_bytes());
            elf[at + 8..at + 16].copy_from_slice(&flags.to_le_bytes());
            elf[at + 24..at + 32].copy_from_slice(&offset.to_le_bytes());
            elf[at + 32..at + 40].copy_from_slice(&size.to_le_bytes());
            elf[at + 40..at + 44].copy_from_slice(&link.to_le_bytes());
            elf[at + 56..at + 64].copy_from_slice(&entsize.to_le_bytes());
        }
        elf[0x200..0x213].copy_from_slice(b"\0.dynsym\0.shstrtab\0");
        let path = std::env::temp_dir().join(format!("hb-sparse-{}-{name}.so", std::process::id()));
        std::fs::write(&path, &elf).expect("write the ELF head");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .and_then(|f| f.set_len(0x1000 + DYNSYM_SIZE))
            .expect("extend the file sparsely");
        path
    }

    #[test]
    fn a_sparse_elf_naming_a_huge_table_is_refused() {
        let path = sparse_elf("discovery");
        let got = exported_function_offsets(path.to_str().expect("utf-8"), &["SSL_read"]);
        let _ = std::fs::remove_file(&path);
        assert!(got.is_err(), "{got:?}");
    }

    /// A `/proc/<pid>/root` path resolves against that process's mounts, innermost first.
    #[test]
    fn test_fs_type_uses_innermost_mount() {
        let via_root = format!("/proc/{}/root/proc/cpuinfo", std::process::id());
        assert_eq!(fs_type(&via_root).as_deref(), Some("proc"));
        assert_eq!(fs_type("/proc/cpuinfo").as_deref(), Some("proc"));
    }

    /// A process whose maps are not all UTF-8, by the directory its program is in, has its libraries found.
    #[test]
    fn libraries_are_found_next_to_a_path_that_is_not_utf8() -> Result<()> {
        use std::os::unix::ffi::OsStringExt;

        let mut dir = std::env::temp_dir().into_os_string().into_vec();
        dir.extend(format!("/hb-maps-{}-", std::process::id()).bytes());
        dir.push(0xff);
        let dir = PathBuf::from(OsString::from_vec(dir));
        std::fs::create_dir_all(&dir)?;
        let exe = dir.join("sleep");
        // Copied by another process: this one would hold the file open for writing across a fork.
        let copied = Command::new("cp").arg("/bin/sleep").arg(&exe).status()?;
        assert!(copied.success());
        // `libc.so.6`, or `libc-2.31.so` before glibc 2.34.
        let libc = Regex::new(r"^libc[.-]")?;
        let mut child = Command::new(&exe).arg("30").spawn()?;
        let root = format!("/proc/{}/root/", child.id());
        // The loader maps libc only after exec.
        let found = (0..200).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            find_libraries_all(&libc, None)
                .is_ok_and(|paths| paths.iter().any(|p| p.starts_with(&root)))
        });
        child.kill()?;
        child.wait()?;
        std::fs::remove_dir_all(&dir)?;
        assert!(found, "no libc found for the process");
        Ok(())
    }

    /// Each deleted TLS library gives one link however many mappings it has; other deleted files give none.
    #[test]
    fn a_deleted_tls_library_gives_one_link() {
        let text = b"1000-2000 r--p 0 08:01 7 /usr/lib/libssl.so.3 (deleted)\n\
            2000-3000 r-xp 1000 08:01 7 /usr/lib/libssl.so.3 (deleted)\n\
            4000-5000 r-xp 0 08:01 8 /usr/lib/libssl.so.3 (deleted)\n\
            5000-6000 r-xp 0 08:01 9 /usr/lib/libgnutls.so.30 (deleted)\n\
            6000-7000 r-xp 0 08:01 10 /usr/lib/libcrypto.so.3 (deleted)\n\
            7000-8000 r-xp 0 00:01 11 /memfd:libssl.so.3 (deleted)\n";
        let links = ["1000-2000", "4000-5000", "5000-6000"];
        assert_eq!(
            mapped_paths(7, maps::Maps::new(&text[..])),
            links.map(|l| format!("/proc/7/map_files/{l}")).into()
        );
    }

    /// The offset of libc's `malloc` is where this process has that function mapped from the file.
    #[test]
    fn test_exported_function_offsets_match_mapping() -> Result<()> {
        let addr = libc::malloc as *const () as usize as u64;
        let maps = procfs::process::Process::myself()?.maps()?;
        let map = maps
            .iter()
            .find(|m| m.address.0 <= addr && addr < m.address.1)
            .ok_or_else(|| anyhow::anyhow!("malloc at {addr:#x} not mapped"))?;
        let procfs::process::MMapPath::Path(path) = &map.pathname else {
            anyhow::bail!("malloc not in a file mapping: {:?}", map.pathname);
        };

        let offsets =
            exported_function_offsets(&path.to_string_lossy(), &["malloc", "hb_no_such_fn"])?;
        assert_eq!(
            offsets.get("malloc"),
            Some(&(addr - map.address.0 + map.offset))
        );
        assert!(!offsets.contains_key("hb_no_such_fn"));
        Ok(())
    }

    /// A running copy of `sleep` whose file was then removed, as after an auto-update; killed on drop.
    pub(crate) struct RemovedExe(pub std::process::Child, std::path::PathBuf);

    impl RemovedExe {
        /// Errors, naming what it saw, unless the child runs the copy and its `/proc/<pid>/exe` shows it removed.
        pub(crate) fn spawn(name: &str) -> std::io::Result<Self> {
            use std::time::{Duration, Instant};
            // Named `sleep` in a directory of its own: uutils coreutils (Ubuntu 26.04) is one binary that picks
            // the program by its file name, and exits 1 under any other.
            let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir)?;
            let file = dir.join("sleep");
            std::fs::copy("/bin/sleep", &file)?;
            // Another test thread forking while the copy was open for writing holds that descriptor until its
            // child execs; exec of the copy fails with ETXTBSY until then.
            let mut tries = 0;
            let child = loop {
                match std::process::Command::new(&file).arg("30").spawn() {
                    Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && tries < 50 => {
                        tries += 1;
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    spawned => break spawned?,
                }
            };
            let mut removed = Self(child, dir);
            let link = format!("/proc/{}/exe", removed.0.id());
            let deleted = format!("{} (deleted)", file.display());
            // spawn() can return before the child's /proc/<pid>/exe names the copy; a loaded runner can take seconds.
            let ran_copy =
                |want: &str| std::fs::read_link(&link).is_ok_and(|t| t.as_os_str() == want);
            let wait = |done: &dyn Fn() -> bool| {
                let deadline = Instant::now() + Duration::from_secs(10);
                while !done() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                done()
            };
            let started = wait(&|| ran_copy(&file.to_string_lossy()));
            std::fs::remove_file(&file)?;
            if started && wait(&|| ran_copy(&deleted)) && removed.0.try_wait()?.is_none() {
                return Ok(removed);
            }
            Err(std::io::Error::other(format!(
                "the child of {} did not run it until it was removed: exe {:?}, exit {:?}",
                file.display(),
                std::fs::read_link(&link),
                removed.0.try_wait()
            )))
        }
    }

    impl Drop for RemovedExe {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            let _ = std::fs::remove_dir(&self.1);
        }
    }

    /// An executable removed after its process started is still found, through /proc/<pid>/exe.
    #[test]
    fn test_removed_executable_is_reached_through_proc_exe() -> Result<()> {
        let removed = RemovedExe::spawn("hb-removed-exe")?;
        let pid = removed.0.id();
        let exe =
            get_process_exe(pid).ok_or_else(|| anyhow::anyhow!("no exe for a removed file"))?;
        assert_eq!(exe, format!("/proc/{pid}/exe"));
        assert!(file_identity(&exe).is_some());
        let target = exe_link_target(&exe).ok_or_else(|| anyhow::anyhow!("no link target"))?;
        assert!(
            target.ends_with(&format!("hb-removed-exe-{}/sleep", std::process::id())),
            "{target}"
        );
        assert_eq!(exe_link_target("/usr/bin/sleep"), None);
        Ok(())
    }

    /// A binary that only imports a symbol does not define it.
    #[test]
    fn test_exported_function_offsets_skips_imports() -> Result<()> {
        let exe = get_process_exe(std::process::id())
            .ok_or_else(|| anyhow::anyhow!("no exe for this process"))?;
        let offsets = exported_function_offsets(&exe, &["malloc", "SSL_read"])?;
        assert!(offsets.is_empty(), "{offsets:?}");
        assert_eq!(file_identity(&exe), file_identity("/proc/self/exe"));
        Ok(())
    }

    /// `_start` of the test executable is in its `.symtab` but not exported, like OpenSSL in a Python that uv
    /// installs; it is found there at the offset the entry point (AT_ENTRY) is mapped from.
    #[test]
    fn test_static_function_offsets_find_unexported_functions() -> Result<()> {
        const AT_ENTRY: u64 = 9;
        let auxv = std::fs::read("/proc/self/auxv")?;
        let (pairs, _) = auxv.as_chunks::<16>();
        let entry = pairs
            .iter()
            .map(|kv| {
                let word = |b: &[u8]| u64::from_ne_bytes(b.try_into().expect("8 bytes"));
                (word(&kv[..8]), word(&kv[8..]))
            })
            .find_map(|(k, v)| (k == AT_ENTRY).then_some(v))
            .ok_or_else(|| anyhow::anyhow!("no AT_ENTRY in /proc/self/auxv"))?;
        let maps = procfs::process::Process::myself()?.maps()?;
        let map = maps
            .iter()
            .find(|m| m.address.0 <= entry && entry < m.address.1)
            .ok_or_else(|| anyhow::anyhow!("entry point {entry:#x} not mapped"))?;
        let procfs::process::MMapPath::Path(path) = &map.pathname else {
            anyhow::bail!("entry point not in a file mapping: {:?}", map.pathname);
        };
        let path = path.to_string_lossy();

        assert!(exported_function_offsets(&path, &["_start"])?.is_empty());
        let offsets = static_function_offsets(&path, &["_start", "hb_no_such_fn"])?;
        assert_eq!(
            offsets.get("_start"),
            Some(&(entry - map.address.0 + map.offset))
        );
        assert!(!offsets.contains_key("hb_no_such_fn"));
        Ok(())
    }

    /// A name is read up to its own length: a table with no NUL costs a short compare per symbol, not a scan.
    #[test]
    fn a_string_table_name_is_read_up_to_its_length() {
        let table = b"\0SSL_read\0SSL_write_ex\0";
        assert!(name_is(table, 1, "SSL_read"));
        assert!(
            !name_is(table, 10, "SSL_write"),
            "SSL_write_ex is not SSL_write"
        );
        assert!(name_is(table, 10, "SSL_write_ex"));
        assert!(!name_is(table, 100, "SSL_read"), "past the end");
        let no_nul = vec![b'A'; 64 << 20];
        let started = std::time::Instant::now();
        for _ in 0..100_000 {
            assert!(!name_is(&no_nul, 0, "SSL_read"));
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
    }

    /// Absolute symlinks and `..` stay inside the root, like the container's loader saw them.
    #[test]
    fn test_resolve_in_root_keeps_symlinks_inside_root() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("hb-resolve-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("opt/ssl/lib"))?;
        std::fs::create_dir_all(root.join("usr/lib"))?;
        std::fs::write(root.join("opt/ssl/lib/libssl.so.3"), b"lib")?;
        std::os::unix::fs::symlink("/opt/ssl/lib/libssl.so.3", root.join("usr/lib/libssl.so.3"))?;
        std::os::unix::fs::symlink("usr/lib", root.join("lib"))?;

        let want = root.join("opt/ssl/lib/libssl.so.3");
        let cases = [
            "/usr/lib/libssl.so.3",
            "/lib/libssl.so.3",
            "/usr/local/../lib/../lib/libssl.so.3",
            "/../../../usr/lib/libssl.so.3",
        ];
        for case in cases {
            let got = resolve_in_root(&root, Path::new(case));
            if case.contains("local") {
                assert_eq!(got, None, "{case}: missing directory must not resolve");
            } else {
                assert_eq!(got.as_deref(), Some(want.as_path()), "{case}");
            }
        }

        std::fs::remove_dir_all(&root)
    }
}
