//! A bounded reader of `/proc/<pid>/maps`. The process chooses its mappings and their paths, so a line that does
//! not read as a mapping is skipped and the work per process has a limit.

use std::{
    ffi::OsStr,
    fs::File,
    io::{self, BufRead, BufReader, Read, Take},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

/// Lines read of one process: the highest `vm.max_map_count` distributions set. Libraries are near the end.
const MAX_LINES: usize = 1 << 20;
/// Longest line read, a 4 KB path and the fields before it; a longer one is skipped.
const MAX_LINE: usize = 4096 + 256;
/// Bytes read of one process, skipped lines included: `MAX_LINES` of the usual length.
const MAX_BYTES: u64 = 128 << 20;

/// One line of a process's maps.
#[derive(Debug, PartialEq, Eq)]
pub struct Mapping {
    pub start: u64,
    pub end: u64,
    /// As the kernel writes them, e.g. `r-xp`.
    pub perms: [u8; 4],
    pub offset: u64,
    pub inode: u64,
    /// A file's path, a name like `[heap]`, or empty for anonymous memory.
    pub name: PathBuf,
}

impl Mapping {
    /// Reads `start-end perms offset dev inode   name`.
    fn parse(line: &[u8]) -> Option<Self> {
        let hex = |b: &[u8]| u64::from_str_radix(std::str::from_utf8(b).ok()?, 16).ok();
        let mut fields = line.splitn(6, |&b| b == b' ');
        let mut range = fields.next()?.splitn(2, |&b| b == b'-');
        let (start, end) = (hex(range.next()?)?, hex(range.next()?)?);
        let perms = fields.next()?.try_into().ok()?;
        let offset = hex(fields.next()?)?;
        let inode = std::str::from_utf8(fields.nth(1)?).ok()?.parse().ok()?;
        let name = fields.next().unwrap_or_default().trim_ascii_start();
        Some(Self {
            start,
            end,
            perms,
            offset,
            inode,
            name: OsStr::from_bytes(name).into(),
        })
    }

    /// The mapped file's path, with the deleted mark if it has one.
    pub fn file(&self) -> Option<&Path> {
        self.name.is_absolute().then_some(&self.name)
    }

    pub fn file_name(&self) -> Option<&str> {
        self.file()?.file_name()?.to_str()
    }

    /// The link that opens the mapped file even after it was deleted.
    pub fn link(&self, pid: u32) -> String {
        format!("/proc/{pid}/map_files/{:x}-{:x}", self.start, self.end)
    }
}

/// The mappings in a process's maps, up to the limits.
pub struct Maps<R> {
    reader: Take<R>,
    lines_left: usize,
    line: Vec<u8>,
}

/// The mappings of `pid`, read as the iterator goes.
pub fn of(pid: u32) -> io::Result<Maps<BufReader<File>>> {
    let file = File::open(format!("/proc/{pid}/maps"))?;
    Ok(Maps::new(BufReader::new(file)))
}

/// The mappings in `text`, for the `maps` fuzz target.
#[cfg(fuzzing)]
pub fn fuzz_read(text: &[u8]) -> Maps<&[u8]> {
    Maps::new(text)
}

impl<R: BufRead> Maps<R> {
    pub(crate) fn new(reader: R) -> Self {
        Self {
            reader: reader.take(MAX_BYTES),
            lines_left: MAX_LINES,
            line: Vec::new(),
        }
    }
}

impl<R: BufRead> Iterator for Maps<R> {
    type Item = Mapping;

    fn next(&mut self) -> Option<Mapping> {
        while self.lines_left > 0 {
            self.lines_left -= 1;
            self.line.clear();
            let mut line = self.reader.by_ref().take(MAX_LINE as u64);
            if line.read_until(b'\n', &mut self.line).ok()? == 0 {
                return None;
            }
            let Some(line) = self.line.strip_suffix(b"\n") else {
                self.reader.skip_until(b'\n').ok()?;
                continue;
            };
            if let Some(mapping) = Mapping::parse(line) {
                return Some(mapping);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIBSSL: &[u8] =
        b"7f10-7f20 r-xp 00001000 08:01 42                 /usr/lib/libssl.so.3\n";

    #[test]
    fn a_line_reads_as_its_fields() {
        let text = [LIBSSL, b"7f20-7f30 rw-p 00000000 00:00 0 \n"].concat();
        let maps: Vec<Mapping> = Maps::new(&text[..]).collect();
        let libssl = Mapping {
            start: 0x7f10,
            end: 0x7f20,
            perms: *b"r-xp",
            offset: 0x1000,
            inode: 42,
            name: "/usr/lib/libssl.so.3".into(),
        };
        assert_eq!(maps[0], libssl);
        assert_eq!(libssl.link(7), "/proc/7/map_files/7f10-7f20");
        assert_eq!((maps[1].file(), maps[1].name.as_os_str().len()), (None, 0));
        assert_eq!(maps.len(), 2);
    }

    #[test]
    fn a_line_that_is_not_a_mapping_is_skipped() {
        let long = [b"1-2 r--p 0 08:01 1 /", &[b'a'; MAX_LINE][..], b"\n"].concat();
        for odd in [&b"\n"[..], b"1-2\n", b"x-y r--p 0 08:01 1 /a\n", &long] {
            let text = [odd, LIBSSL].concat();
            let names: Vec<_> = Maps::new(&text[..]).map(|m| m.name).collect();
            assert_eq!(names, [Path::new("/usr/lib/libssl.so.3")]);
        }
    }

    #[test]
    fn reading_stops_at_the_line_limit() {
        let text = LIBSSL.repeat(5);
        let mut maps = Maps::new(&text[..]);
        maps.lines_left = 3;
        assert_eq!(maps.count(), 3);
    }
}
