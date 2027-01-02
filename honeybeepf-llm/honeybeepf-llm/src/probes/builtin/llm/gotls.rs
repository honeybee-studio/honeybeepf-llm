//! File offsets to probe Go's `crypto/tls` at: `(*Conn).Write`, `Read`, `Close`, and every `RET` in `Read`.
//! Returns get uprobes, not uretprobes: the Go runtime moves goroutine stacks, which breaks a uretprobe.
//! Functions come from the runtime's own tables (moduledata and pclntab), which stripping keeps, read in chunks.

use std::{collections::BTreeMap, fs::File, os::unix::fs::FileExt};

use anyhow::{Context, Result, anyhow, bail};
use log::debug;
use object::{
    Endianness, elf,
    read::{
        ReadCache,
        elf::{FileHeader, SectionHeader},
    },
};

use crate::probes::elf_budget::Budget;

const WRITE: &str = "crypto/tls.(*Conn).Write";
const READ: &str = "crypto/tls.(*Conn).Read";
const CLOSE: &str = "crypto/tls.(*Conn).Close";
const BUILDINFO_MAGIC: &[u8] = b"\xff Go buildinf:";
/// Build info with the version string inline after the 32-byte header (Go 1.18+); older ones point to it.
const BUILDINFO_INLINE: u8 = 0x2;
/// Enough of `.go.buildinfo` for the header and the version string.
const BUILDINFO_READ: u64 = 512;
/// pclntab header magic of Go 1.20 and later; earlier layouts differ.
const PCLNTAB_GO120: u32 = 0xffff_fff1;
/// Oldest Go whose tables this parser reads; it is also past the register ABI on amd64 and arm64.
const MIN_GO: (u32, u32) = (1, 20);
const ARM64_RET: u32 = 0xd65f_03c0;
/// Bytes read for a function's stack check; the longest one Go writes is 28 bytes.
const CHECK_READ: u64 = 64;
/// Offset in the goroutine of the stack limit that Go code checks (`stackguard0`).
const STACK_GUARD: u64 = 16;
/// The arm64 check: load the limit into R16, compare SP or R17 with it, then branch if lower or same.
const ARM64_LOAD_GUARD: u32 = 0xf940_0b90;
const ARM64_CMP_GUARD: [u32; 2] = [0xeb30_63ff, 0xeb10_023f];
const ARM64_BRANCH_MASK: u32 = 0xff00_001f;
const ARM64_BLS: u32 = 0x5400_0009;
const ARM64_BLO: u32 = 0x5400_0003;
/// Sections the linker puts the runtime's moduledata in: Go 1.26+, then older.
const MODULEDATA_SECTIONS: [&[u8]; 2] = [b".go.module", b".noptrdata"];
/// Word indexes in moduledata: the pclntab header, then the slices (pointer, length, capacity) and
/// addresses this parser reads.
const MD_FUNCNAMETAB: usize = 1;
const MD_PCLNTABLE: usize = 13;
const MD_FTAB: usize = 16;
const MD_MINPC: usize = 20;
const MD_MAXPC: usize = 21;
const MD_TEXT: usize = 22;
const MD_SIZE: u64 = 23 * 8;
/// Size of a dynamic relocation entry, and the RELATIVE types whose addend is what a PIE loader writes.
const DYN_RELOC_ENTRY: u64 = 24;
const RELATIVE: [u32; 2] = [elf::R_X86_64_RELATIVE, elf::R_AARCH64_RELATIVE];
/// Most relocations kept of the moduledata sections; real position-independent builds have up to about 2,300 (dockerd).
const MAX_RELOCATED: usize = 65_536;
/// Bytes of a table read at a time, so a large binary never sits in memory whole.
const CHUNK: usize = 64 * 1024;
/// Most sections of an executable that is read further, as each address lookup walks them; Go builds have 16 to 55.
const MAX_SECTIONS: usize = 256;
/// Largest `(*Conn).Read` read for its returns (a few KB in real builds), and most returns probed in it.
const MAX_READ_FUNC: u64 = 1 << 20;
const MAX_READ_RETURNS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoArch {
    Amd64,
    Arm64,
}

/// File offsets to attach the Go TLS probes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoTlsTargets {
    pub version: String,
    pub arch: GoArch,
    /// Just after the stack check, as `read` is: when the stack grows or the goroutine is preempted there,
    /// Go starts the function again, and a probe at its entry would run twice for one call.
    pub write: u64,
    pub read: u64,
    /// Every return instruction in `Read`, where its result and buffer are read.
    pub read_returns: Vec<u64>,
    pub close: Option<u64>,
}

/// A function's address range in the executable's address space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Func {
    addr: u64,
    size: u64,
}

/// An allocated section that has bytes in the file.
struct Section {
    name: Vec<u8>,
    addr: u64,
    offset: u64,
    size: u64,
    exec: bool,
}

/// A 64-bit little-endian ELF executable: its section table, and the file to read data from.
struct Elf {
    file: File,
    arch: GoArch,
    sections: Vec<Section>,
    budget: Budget,
}

/// The parts of the runtime's moduledata this parser reads: where the code starts, and the tables.
struct Moduledata {
    text: u64,
    maxpc: u64,
    funcnametab: (u64, u64),
    pclntable: (u64, u64),
    ftab: (u64, u64),
}

/// Probe targets in the Go executable at `path`; `Ok(None)` if it is not a Go binary this agent can probe
/// (not Go, Go before 1.20, another architecture, or `crypto/tls` not linked in).
pub fn inspect(path: &str) -> Result<Option<GoTlsTargets>> {
    let Some(elf) = Elf::open(path)? else {
        return Ok(None);
    };
    let Some(version) = go_version(&elf)? else {
        return Ok(None);
    };
    if parse_version(&version).is_none_or(|v| v < MIN_GO) {
        return Ok(None);
    }
    let md = moduledata(&elf)?.context("no Go moduledata")?;
    let funcs = find_funcs(&elf, &md, &[WRITE, READ, CLOSE])?;
    let (Some(write), Some(read)) = (funcs[0], funcs[1]) else {
        return Ok(None);
    };
    if read.size > MAX_READ_FUNC {
        bail!("{READ} claims {} bytes of code", read.size);
    }
    let read_returns = return_offsets(&elf, read)?;
    if read_returns.is_empty() {
        bail!("{READ} has no return instruction");
    }
    if read_returns.len() > MAX_READ_RETURNS {
        bail!("{READ} has {} return instructions", read_returns.len());
    }
    Ok(Some(GoTlsTargets {
        version,
        arch: elf.arch,
        write: body_offset(&elf, write, WRITE, path)?,
        read: body_offset(&elf, read, READ, path)?,
        read_returns,
        close: funcs[2].map(|f| elf.code_offset(f)).transpose()?,
    }))
}

impl Elf {
    /// `Ok(None)` if `path` is not a 64-bit little-endian x86-64 or arm64 ELF file, or has too many sections.
    fn open(path: &str) -> Result<Option<Self>> {
        let file = File::open(path)?;
        let mut ident = [0u8; 6];
        if file.read_exact_at(&mut ident, 0).is_err()
            || ident[..4] != elf::ELFMAG
            || ident[4] != elf::ELFCLASS64
            || ident[5] != elf::ELFDATA2LSB
        {
            return Ok(None);
        }
        let cache = ReadCache::new(file);
        let budget = Budget::default();
        let (arch, sections) = {
            let capped = budget.over(&cache);
            let header = elf::FileHeader64::<Endianness>::parse(capped)?;
            let endian = header.endian()?;
            let arch = match header.e_machine(endian) {
                elf::EM_X86_64 => GoArch::Amd64,
                elf::EM_AARCH64 => GoArch::Arm64,
                _ => return Ok(None),
            };
            let table = header.sections(endian, capped)?;
            if table.len() > MAX_SECTIONS {
                return Ok(None);
            }
            let mut sections = Vec::new();
            for s in table.iter() {
                let flags = s.sh_flags(endian);
                if flags & u64::from(elf::SHF_ALLOC) == 0 {
                    continue;
                }
                let Some((offset, size)) = s.file_range(endian) else {
                    continue;
                };
                let addr = s.sh_addr(endian);
                // Sums of an address or offset within a kept section cannot overflow.
                if addr.checked_add(size).is_none() || offset.checked_add(size).is_none() {
                    continue;
                }
                sections.push(Section {
                    name: table.section_name(endian, s)?.to_vec(),
                    addr,
                    offset,
                    size,
                    exec: flags & u64::from(elf::SHF_EXECINSTR) != 0,
                });
            }
            (arch, sections)
        };
        Ok(Some(Self {
            file: cache.into_inner(),
            arch,
            sections,
            budget,
        }))
    }

    fn section(&self, name: &[u8]) -> Option<&Section> {
        self.sections.iter().find(|s| s.name == name)
    }

    /// The section holding the `len` bytes at `addr`.
    fn section_at(&self, addr: u64, len: u64) -> Option<&Section> {
        self.sections.iter().find(|s| {
            addr >= s.addr
                && addr
                    .checked_add(len)
                    .is_some_and(|end| end <= s.addr + s.size)
        })
    }

    fn file_offset(&self, addr: u64, len: u64) -> Option<u64> {
        self.section_at(addr, len)
            .map(|s| s.offset + (addr - s.addr))
    }

    /// File offset of `func`, which must lie in executable code.
    fn code_offset(&self, func: Func) -> Result<u64> {
        let s = self
            .section_at(func.addr, func.size)
            .filter(|s| s.exec)
            .context("function outside the executable code")?;
        Ok(s.offset + (func.addr - s.addr))
    }

    /// Take a read from the budget, a short one as a whole chunk, so that it also limits how many there are.
    fn spend(&self, len: usize) -> Result<()> {
        self.budget
            .spend(len.max(CHUNK) as u64)
            .map_err(|()| anyhow!("Go tables are past the read limit of one file"))
    }

    fn read(&self, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.spend(len)?;
        let mut buf = vec![0; len];
        self.file.read_exact_at(&mut buf, offset)?;
        Ok(buf)
    }

    fn read_addr(&self, addr: u64, len: usize) -> Result<Vec<u8>> {
        let offset = self
            .file_offset(addr, len as u64)
            .context("address outside the file")?;
        self.read(offset, len)
    }
}

/// A table of `len` bytes in the file, read one chunk at a time.
struct Chunked<'e> {
    elf: &'e Elf,
    base: u64,
    len: u64,
    start: u64,
    buf: Vec<u8>,
}

impl<'e> Chunked<'e> {
    fn at_addr(elf: &'e Elf, (addr, len): (u64, u64)) -> Result<Self> {
        let base = elf
            .file_offset(addr, len)
            .context("Go table outside the file")?;
        Ok(Self::at_offset(elf, base, len))
    }

    fn at_offset(elf: &'e Elf, base: u64, len: u64) -> Self {
        Self {
            elf,
            base,
            len,
            start: 0,
            buf: Vec::new(),
        }
    }

    /// The `n` bytes at `off` into the table.
    fn get(&mut self, off: u64, n: usize) -> Result<&[u8]> {
        let end = off
            .checked_add(n as u64)
            .filter(|&end| end <= self.len)
            .context("read past the end of a Go table")?;
        if off < self.start || end > self.start + self.buf.len() as u64 {
            let take = usize::try_from(self.len - off)?.min(CHUNK.max(n));
            self.elf.spend(take)?;
            self.buf.resize(take, 0);
            self.elf
                .file
                .read_exact_at(&mut self.buf, self.base + off)?;
            self.start = off;
        }
        let i = usize::try_from(off - self.start)?;
        Ok(&self.buf[i..i + n])
    }

    fn u32_at(&mut self, off: u64) -> Result<u32> {
        Ok(u32::from_le_bytes(self.get(off, 4)?.try_into()?))
    }
}

/// The Go version from `.go.buildinfo`, e.g. `go1.27.3`; `None` if not Go or built before Go 1.18.
fn go_version(elf: &Elf) -> Result<Option<String>> {
    let Some(s) = elf.section(b".go.buildinfo") else {
        return Ok(None);
    };
    let data = elf.read(s.offset, usize::try_from(s.size.min(BUILDINFO_READ))?)?;
    let Some(header) = data.get(..32) else {
        return Ok(None);
    };
    if !header.starts_with(BUILDINFO_MAGIC) || header[15] & BUILDINFO_INLINE == 0 {
        return Ok(None);
    }
    let rest = &data[32..];
    let (len, n) = uvarint(rest).context("bad build info length")?;
    let end = usize::try_from(len).ok().and_then(|len| n.checked_add(len));
    let version = end
        .and_then(|end| rest.get(n..end))
        .context("truncated build info")?;
    Ok(Some(String::from_utf8_lossy(version).into_owned()))
}

/// (major, minor) of a version like `go1.27.3` or `go1.24rc1`.
fn parse_version(v: &str) -> Option<(u32, u32)> {
    let mut parts = v.strip_prefix("go")?.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?;
    let digits = minor
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(minor.len());
    Some((major, minor[..digits].parse().ok()?))
}

/// Unsigned LEB128 varint, as Go's encoding/binary writes it: (value, bytes read).
fn uvarint(data: &[u8]) -> Option<(u64, usize)> {
    let mut value = 0u64;
    for (i, &b) in data.iter().take(10).enumerate() {
        value |= u64::from(b & 0x7f) << (7 * i);
        if b < 0x80 {
            return Some((value, i + 1));
        }
    }
    None
}

/// The runtime's moduledata: its first word points at the pclntab header, whose function count must
/// match. Only its own pointers are used (a C linker can move the tables the header's offsets name), and
/// entries are relative to its `text`, which a C linker's code before Go's moves off the `.text` start.
fn moduledata(elf: &Elf) -> Result<Option<Moduledata>> {
    let none = BTreeMap::new();
    for s in moduledata_sections(elf) {
        let Some(last) = s.size.checked_sub(MD_SIZE) else {
            continue;
        };
        let mut data = Chunked::at_offset(elf, s.offset, s.size);
        for off in (0..=last).step_by(8) {
            if let Some(md) = moduledata_at(elf, s, &mut data, off, &none)? {
                return Ok(Some(md));
            }
        }
    }
    // A PIE's words can be stale in the file, with the loaded values only in its relocations. The first word
    // is a pointer, so it has one too, and only those places are looked at.
    let relocated = relative_relocations(elf)?;
    for s in moduledata_sections(elf) {
        let Some(last) = s.size.checked_sub(MD_SIZE) else {
            continue;
        };
        let mut data = Chunked::at_offset(elf, s.offset, s.size);
        for (&addr, _) in relocated.range(s.addr..=s.addr + last) {
            if let Some(md) = moduledata_at(elf, s, &mut data, addr - s.addr, &relocated)? {
                return Ok(Some(md));
            }
        }
    }
    Ok(None)
}

fn moduledata_sections(elf: &Elf) -> impl Iterator<Item = &Section> {
    MODULEDATA_SECTIONS
        .iter()
        .filter_map(|name| elf.section(name))
}

/// The moduledata at `off` in section `s`, if one is there; each word is taken from `relocated` when a
/// relocation sets it, else from the file.
fn moduledata_at(
    elf: &Elf,
    s: &Section,
    data: &mut Chunked,
    off: u64,
    relocated: &BTreeMap<u64, u64>,
) -> Result<Option<Moduledata>> {
    let bytes = data.get(off, MD_SIZE as usize)?.as_chunks::<8>().0;
    let w = |i: usize| {
        let addr = s.addr + off + 8 * i as u64;
        relocated
            .get(&addr)
            .copied()
            .unwrap_or(u64::from_le_bytes(bytes[i]))
    };
    let header = w(0);
    if header == 0
        || w(MD_FTAB) != w(MD_PCLNTABLE)
        || w(MD_FTAB + 1) == 0
        || w(MD_MINPC) != w(MD_TEXT)
    {
        return Ok(None);
    }
    let funcs = w(MD_FTAB + 1);
    let md = Moduledata {
        text: w(MD_TEXT),
        maxpc: w(MD_MAXPC),
        funcnametab: (w(MD_FUNCNAMETAB), w(MD_FUNCNAMETAB + 1)),
        pclntable: (w(MD_PCLNTABLE), w(MD_PCLNTABLE + 1)),
        ftab: (w(MD_FTAB), funcs.saturating_mul(8)),
    };
    let in_file = |(addr, len): (u64, u64)| elf.file_offset(addr, len).is_some();
    if !(in_file(md.funcnametab) && in_file(md.pclntable) && in_file(md.ftab)) {
        return Ok(None);
    }
    let Ok(header) = elf.read_addr(header, 16) else {
        return Ok(None);
    };
    // The header's first word after the magic is the function count.
    let nfunc = u64::from_le_bytes(header[8..16].try_into()?);
    let matches = u32::from_le_bytes(header[..4].try_into()?) == PCLNTAB_GO120
        && header[7] == 8
        && nfunc.wrapping_add(1) == funcs;
    Ok(matches.then_some(md))
}

/// Values the loader writes into the moduledata sections, by address: the addends of the RELATIVE
/// dynamic relocations that land there.
fn relative_relocations(elf: &Elf) -> Result<BTreeMap<u64, u64>> {
    let mut out = BTreeMap::new();
    let Some(relocs) = elf.section(b".rela.dyn") else {
        return Ok(out);
    };
    let targets: Vec<(u64, u64)> = moduledata_sections(elf)
        .map(|s| (s.addr, s.addr + s.size))
        .collect();
    let mut table = Chunked::at_offset(elf, relocs.offset, relocs.size);
    for i in 0..relocs.size / DYN_RELOC_ENTRY {
        let (entry, _) = table
            .get(i * DYN_RELOC_ENTRY, DYN_RELOC_ENTRY as usize)?
            .as_chunks::<8>();
        let [at, info, addend] = [0, 1, 2].map(|j| u64::from_le_bytes(entry[j]));
        // The type is the low 32 bits of r_info; a RELATIVE entry's value is its addend.
        if RELATIVE.contains(&(info as u32))
            && targets.iter().any(|&(lo, hi)| (lo..hi).contains(&at))
        {
            out.insert(at, addend);
            if out.len() > MAX_RELOCATED {
                bail!("over {MAX_RELOCATED} relocations in the Go moduledata section");
            }
        }
    }
    Ok(out)
}

/// Each name's function, looked up in the pclntab tables the moduledata points to. Both tables list
/// functions in the same order, standard library first, so the lookup stops once every name is found.
fn find_funcs(elf: &Elf, md: &Moduledata, names: &[&str]) -> Result<Vec<Option<Func>>> {
    let wanted = name_offsets(elf, md, names)?;
    let mut ftab = Chunked::at_addr(elf, md.ftab)?;
    let mut pcln = Chunked::at_addr(elf, md.pclntable)?;
    // The table ends with one more entry, the end of the last function.
    let nfunc = md.ftab.1 / 8 - 1;
    let mut found = vec![None; names.len()];
    let mut left = wanted.iter().flatten().count();
    for i in 0..nfunc {
        if left == 0 {
            break;
        }
        let func = u64::from(ftab.u32_at(i * 8 + 4)?);
        let name = pcln.u32_at(func + 4)?;
        let Some(slot) = wanted.iter().position(|off| *off == Some(name)) else {
            continue;
        };
        let entry = ftab.u32_at(i * 8)?;
        let next = ftab.u32_at((i + 1) * 8)?;
        let addr = md.text.checked_add(u64::from(entry));
        found[slot] = Some(Func {
            addr: addr.context("function outside the executable code")?,
            size: u64::from(next.saturating_sub(entry)),
        });
        left -= 1;
    }
    let end = u64::from(ftab.u32_at(nfunc * 8)?);
    if md.text.checked_add(end) != Some(md.maxpc) {
        bail!("Go moduledata and pclntab disagree on the end of the code");
    }
    Ok(found)
}

/// Offset in the function name table of each of `names`, which the linker writes once per function.
fn name_offsets(elf: &Elf, md: &Moduledata, names: &[&str]) -> Result<Vec<Option<u32>>> {
    let mut tab = Chunked::at_addr(elf, md.funcnametab)?;
    let len = md.funcnametab.1;
    let mut found = vec![None; names.len()];
    let mut off = 0;
    while off < len && found.iter().any(Option::is_none) {
        let n = usize::try_from((len - off).min(CHUNK as u64))?;
        let chunk = tab.get(off, n)?;
        // Names are NUL-terminated; one cut by the chunk's end is read again with the next chunk.
        let Some(last) = chunk.iter().rposition(|&b| b == 0) else {
            off += n as u64;
            continue;
        };
        let mut start = 0;
        for name in chunk[..last].split(|&b| b == 0) {
            if let Some(slot) = names.iter().position(|n| n.as_bytes() == name) {
                found[slot].get_or_insert(u32::try_from(off + start as u64)?);
            }
            start += name.len() + 1;
        }
        off += last as u64 + 1;
    }
    Ok(found)
}

/// File offset of `func`'s first instruction after its stack check, or of its entry if it starts with none.
fn body_offset(elf: &Elf, func: Func, name: &str, path: &str) -> Result<u64> {
    let base = elf.code_offset(func)?;
    let code = elf.read(base, usize::try_from(func.size.min(CHECK_READ))?)?;
    let check = match elf.arch {
        GoArch::Amd64 => x86_stack_check(&code),
        GoArch::Arm64 => arm64_stack_check(&code),
    };
    let Some(len) = check.filter(|&len| len < code.len()) else {
        debug!("{name} probed at its entry, no known stack check there: {path}");
        return Ok(base);
    };
    Ok(base + len as u64)
}

/// Length of the stack check x86-64 `code` starts with (Go's `stacksplit`). It writes only R12 and the
/// flags, so the arguments and the goroutine are still in their registers after it.
fn x86_stack_check(code: &[u8]) -> Option<usize> {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic, Register};
    let mut compared = false;
    for ins in &mut Decoder::new(64, code, DecoderOptions::NONE) {
        let to = ins.op0_register();
        match ins.mnemonic() {
            Mnemonic::Jbe if compared => return usize::try_from(ins.next_ip()).ok(),
            _ if compared => return None,
            Mnemonic::Cmp => {
                compared = matches!(to, Register::RSP | Register::R12)
                    && ins.memory_base() == Register::R14
                    && ins.memory_displacement64() == STACK_GUARD;
                if !compared {
                    return None;
                }
            }
            // A large frame: SP less the frame goes to R12 first, with a branch if that wraps.
            Mnemonic::Lea | Mnemonic::Mov | Mnemonic::Sub if to == Register::R12 => {}
            Mnemonic::Jb => {}
            _ => return None,
        }
    }
    None
}

/// Length of the stack check arm64 `code` starts with, which writes only R16, R17, R27 and the flags.
fn arm64_stack_check(code: &[u8]) -> Option<usize> {
    let mut words = code.as_chunks::<4>().0.iter().enumerate();
    let mut next = || words.next().map(|(i, w)| (i, u32::from_le_bytes(*w)));
    if next()?.1 != ARM64_LOAD_GUARD {
        return None;
    }
    loop {
        let (_, word) = next()?;
        if ARM64_CMP_GUARD.contains(&word) {
            let (i, branch) = next()?;
            return (branch & ARM64_BRANCH_MASK == ARM64_BLS).then_some(4 * (i + 1));
        }
        // A large frame: SP less the frame goes to R17, its size through R27, with a branch if that wraps.
        if !matches!(word & 0x1f, 17 | 27) && word & ARM64_BRANCH_MASK != ARM64_BLO {
            return None;
        }
    }
}

/// File offsets of the return instructions in `func`.
fn return_offsets(elf: &Elf, func: Func) -> Result<Vec<u64>> {
    let base = elf.code_offset(func)?;
    let code = elf.read(base, usize::try_from(func.size)?)?;
    Ok(match elf.arch {
        GoArch::Amd64 => x86_returns(&code, func.addr)
            .into_iter()
            .map(|addr| base + (addr - func.addr))
            .collect(),
        GoArch::Arm64 => code
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, w)| u32::from_le_bytes(**w) == ARM64_RET)
            .map(|(i, _)| base + 4 * i as u64)
            .collect(),
    })
}

/// Addresses of `RET` instructions in x86-64 code that starts at `addr`.
fn x86_returns(code: &[u8], addr: u64) -> Vec<u64> {
    use iced_x86::{Code, Decoder, DecoderOptions};
    let mut decoder = Decoder::with_ip(64, code, addr, DecoderOptions::NONE);
    let mut out = Vec::new();
    for ins in &mut decoder {
        // Near returns, with and without a stack adjustment; Go emits the plain C3 form.
        if matches!(ins.code(), Code::Retnq | Code::Retnq_imm16) {
            out.push(ins.ip());
        }
    }
    out
}

#[cfg(test)]
mod tests;
