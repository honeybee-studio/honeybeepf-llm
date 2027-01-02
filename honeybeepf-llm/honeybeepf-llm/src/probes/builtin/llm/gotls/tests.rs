use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

use object::{Object, ObjectSection, ObjectSymbol};

use super::*;
use crate::probes::elf_budget::MAX_TOTAL;

/// A program that links crypto/tls's Conn.Write, Read and Close.
const FIXTURE: &str = r#"package main

import "crypto/tls"

func main() {
	c, err := tls.Dial("tcp", "127.0.0.1:1", nil)
	if err != nil {
		return
	}
	c.Write([]byte("x"))
	c.Read(make([]byte, 1))
	c.Close()
}
"#;

/// Fixtures as (name, GOARCH, extra `go build` flags). The `-ext` ones are linked by the C linker, which puts
/// its own code before Go's in `.text`, as cgo and many distribution builds do.
const VARIANTS: &[(&str, &str, &[&str])] = &[
    ("fx-amd64", "amd64", &[]),
    ("fx-amd64-stripped", "amd64", &["-ldflags", "-s -w"]),
    ("fx-arm64", "arm64", &[]),
    ("fx-arm64-stripped", "arm64", &["-ldflags", "-s -w"]),
    (
        "fx-amd64-ext",
        "amd64",
        &["-buildmode=pie", "-ldflags", "-linkmode=external"],
    ),
    (
        "fx-amd64-ext-stripped",
        "amd64",
        &["-buildmode=pie", "-ldflags", "-linkmode=external -s -w"],
    ),
];

/// The Go toolchain from $GO or PATH. Without it the build tests are skipped, except in CI, where
/// the workflow installs Go and a missing toolchain must fail.
fn go_tool() -> Option<PathBuf> {
    let go = std::env::var_os("GO")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("go"));
    if Command::new(&go)
        .arg("version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return Some(go);
    }
    assert!(
        std::env::var_os("CI").is_none(),
        "Go toolchain not found in CI"
    );
    eprintln!("skipping: no Go toolchain (set GO or put go on PATH)");
    None
}

/// Whether the external-link fixtures can be built: on an x86-64 host with a C compiler.
fn c_linker() -> bool {
    cfg!(target_arch = "x86_64")
        && Command::new("cc")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
}

/// Builds the fixture variants once per test run.
fn fixtures() -> Option<&'static (PathBuf, PathBuf)> {
    static BUILT: OnceLock<Option<(PathBuf, PathBuf)>> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            let go = go_tool()?;
            let dir = std::env::temp_dir().join(format!("hb-gotls-{}", std::process::id()));
            std::fs::create_dir_all(&dir).ok()?;
            std::fs::write(dir.join("main.go"), FIXTURE).ok()?;
            std::fs::write(dir.join("go.mod"), "module fixture\n").ok()?;
            let external = c_linker();
            assert!(
                external || !cfg!(target_arch = "x86_64") || std::env::var_os("CI").is_none(),
                "C compiler not found in CI"
            );
            for (name, arch, flags) in VARIANTS {
                let cgo = name.contains("-ext");
                if cgo && !external {
                    continue;
                }
                let status = Command::new(&go)
                    .args(["build", "-trimpath"])
                    .args(*flags)
                    .arg("-o")
                    .arg(dir.join(name))
                    .arg(".")
                    .current_dir(&dir)
                    .env("GOOS", "linux")
                    .env("GOARCH", arch)
                    .env("CGO_ENABLED", if cgo { "1" } else { "0" })
                    .status()
                    .ok()?;
                assert!(status.success(), "go build {name} failed");
            }
            Some((go, dir))
        })
        .as_ref()
}

fn fixture(dir: &Path, name: &str) -> String {
    dir.join(name).to_string_lossy().into_owned()
}

/// The fixtures that were built.
fn built(dir: &Path) -> impl Iterator<Item = &'static str> {
    VARIANTS
        .iter()
        .map(|(name, ..)| *name)
        .filter(|name| dir.join(name).exists())
}

/// File offset of `addr` in `.text`.
fn text_offset(text: &object::Section<'_, '_>, addr: u64) -> u64 {
    let (file_start, _) = text.file_range().expect(".text in the file");
    file_start + (addr - text.address())
}

/// (file offset, objdump's line) of each instruction `go tool objdump` lists in Conn's `method`.
fn objdump(go: &Path, path: &str, method: &str) -> Vec<(u64, String)> {
    let out = Command::new(go)
        .args(["tool", "objdump", "-s"])
        .arg(format!(r"^crypto/tls\.\(\*Conn\)\.{method}$"))
        .arg(path)
        .output()
        .expect("go tool objdump");
    let text = String::from_utf8_lossy(&out.stdout);
    let data = std::fs::read(path).expect("read fixture");
    let obj = object::File::parse(&*data).expect("parse fixture");
    let section = obj.section_by_name(".text").expect(".text");
    text.lines()
        .filter_map(|l| {
            let addr = l.split_whitespace().nth(1)?.strip_prefix("0x")?;
            let addr = u64::from_str_radix(addr, 16).ok()?;
            Some((text_offset(&section, addr), l.to_owned()))
        })
        .collect()
}

/// Whether objdump's `line` is the instruction `mnemonic`.
fn is_ins(line: &str, mnemonic: &str) -> bool {
    line.split_whitespace().any(|w| w == mnemonic)
}

#[test]
fn stripped_binaries_resolve_like_unstripped_ones() -> Result<()> {
    let Some((_, dir)) = fixtures() else {
        return Ok(());
    };
    for name in built(dir).filter(|n| !n.ends_with("-stripped")) {
        let full = inspect(&fixture(dir, name))?.context("probe targets")?;
        let stripped = inspect(&fixture(dir, &format!("{name}-stripped")))?
            .context("probe targets without symbols")?;
        assert_eq!(full, stripped, "{name}: stripping changed the targets");
        assert!(full.version.starts_with("go1."), "{}", full.version);
        assert!(full.close.is_some());
        let expected = if name.contains("amd64") {
            GoArch::Amd64
        } else {
            GoArch::Arm64
        };
        assert_eq!(full.arch, expected);
    }
    Ok(())
}

#[test]
fn read_returns_are_the_ret_instructions_objdump_lists() -> Result<()> {
    let Some((go, dir)) = fixtures() else {
        return Ok(());
    };
    for name in built(dir) {
        let path = fixture(dir, name);
        let targets = inspect(&path)?.context("probe targets")?;
        let ours: BTreeSet<u64> = targets.read_returns.iter().copied().collect();
        // objdump needs symbols, so the stripped binary is checked against its unstripped twin.
        let listed = objdump(
            go,
            &fixture(dir, name.trim_end_matches("-stripped")),
            "Read",
        );
        let reference: BTreeSet<u64> = listed
            .iter()
            .filter(|(_, line)| is_ins(line, "RET"))
            .map(|(offset, _)| *offset)
            .collect();
        assert!(!reference.is_empty(), "{name}: objdump listed no RET");
        assert_eq!(ours, reference, "{name}");
    }
    Ok(())
}

#[test]
fn write_and_read_are_probed_after_their_stack_check() -> Result<()> {
    let Some((go, dir)) = fixtures() else {
        return Ok(());
    };
    for name in built(dir).filter(|n| !n.ends_with("-stripped")) {
        let path = fixture(dir, name);
        let targets = inspect(&path)?.context("probe targets")?;
        for (method, offset) in [("Write", targets.write), ("Read", targets.read)] {
            let listed = objdump(go, &path, method);
            // The check ends with the first branch to the call that grows the stack.
            let branch = listed
                .iter()
                .position(|(_, line)| is_ins(line, "JBE") || is_ins(line, "BLS"))
                .context("no stack check listed")?;
            assert!(branch < 6, "{name} {method}: {}", listed[branch].1);
            assert_eq!(offset, listed[branch + 1].0, "{name} {method}");
        }
    }
    Ok(())
}

#[test]
fn close_is_probed_at_its_entry() -> Result<()> {
    let Some((_, dir)) = fixtures() else {
        return Ok(());
    };
    for name in built(dir).filter(|n| !n.ends_with("-stripped")) {
        let path = fixture(dir, name);
        let data = std::fs::read(&path)?;
        let obj = object::File::parse(&*data)?;
        let text = obj.section_by_name(".text").context(".text")?;
        let close = obj
            .symbols()
            .find(|s| s.name() == Ok(CLOSE))
            .context(CLOSE)?;
        let targets = inspect(&path)?.context("probe targets")?;
        assert_eq!(
            targets.close,
            Some(text_offset(&text, close.address())),
            "{name}"
        );
    }
    Ok(())
}

/// The stack check `arch` code starts with, as `body_offset` reads it.
fn stack_check(arch: GoArch, code: &[u8]) -> Option<usize> {
    match arch {
        GoArch::Amd64 => x86_stack_check(code),
        GoArch::Arm64 => arm64_stack_check(code),
    }
}

#[test]
fn stack_checks_of_real_binaries_end_where_the_body_starts() {
    /// (what, arch, stack check, the instruction after it); the frame sizes are of functions built with go1.27.3.
    #[rustfmt::skip]
    const CHECKS: &[(&str, GoArch, &[u8], &[u8])] = &[
        ("Read, go1.22.2", GoArch::Amd64, b"\x49\x3b\x66\x10\x0f\x86\x9a\x03\x00\x00", b"\x55"),
        ("Write, go1.22.2", GoArch::Amd64, b"\x4c\x8d\x64\x24\xb0\x4d\x3b\x66\x10\x0f\x86\xae\x07\x00\x00", b"\x55"),
        ("Write, go1.24.11", GoArch::Amd64, b"\x4c\x8d\x64\x24\xb8\x4d\x3b\x66\x10\x0f\x86\x8e\x07\x00\x00", b"\x55"),
        ("Write, go1.25.5", GoArch::Amd64, b"\x4c\x8d\x64\x24\xb8\x4d\x3b\x66\x10\x0f\x86\x93\x07\x00\x00", b"\x55"),
        ("Write, go1.27.4", GoArch::Amd64, b"\x4c\x8d\x64\x24\xb8\x4d\x3b\x66\x10\x0f\x86\xb3\x07\x00\x00", b"\x55"),
        ("short branch", GoArch::Amd64, b"\x49\x3b\x66\x10\x76\x2e", b"\x55"),
        ("1,000-byte frame", GoArch::Amd64, b"\x4c\x8d\xa4\x24\x78\xfc\xff\xff\x4d\x3b\x66\x10\x0f\x86\xcf\x00\x00\x00", b"\x55"),
        ("5,000-byte frame", GoArch::Amd64, b"\x49\x89\xe4\x49\x81\xec\x30\x13\x00\x00\x0f\x82\xb6\x00\x00\x00\x4d\x3b\x66\x10\x0f\x86\xac\x00\x00\x00", b"\x55"),
        ("Read, go1.27.3", GoArch::Arm64, b"\x90\x0b\x40\xf9\xff\x63\x30\xeb\x49\x18\x00\x54", b"\xfe\x0f\x19\xf8"),
        ("Write, go1.27.3", GoArch::Arm64, b"\x90\x0b\x40\xf9\xf1\x43\x01\xd1\x3f\x02\x10\xeb\x29\x34\x00\x54", b"\xfe\x0f\x13\xf8"),
        ("4,096-byte frame", GoArch::Arm64, b"\x90\x0b\x40\xf9\xf1\x43\x3e\xf1\x23\x02\x00\x54\x3f\x02\x10\xeb\xe9\x01\x00\x54", b"\x1b\x02\x82\xd2"),
        ("5,000-byte frame", GoArch::Arm64, b"\x90\x0b\x40\xf9\x1b\x66\x82\xd2\xf1\x63\x3b\xeb\xa3\x06\x00\x54\x3f\x02\x10\xeb\x69\x06\x00\x54", b"\x1b\x76\x82\xd2"),
        ("100,000-byte frame", GoArch::Arm64, b"\x90\x0b\x40\xf9\x1b\xca\x90\xd2\x3b\x00\xa0\xf2\xf1\x63\x3b\xeb\x03\x08\x00\x54\x3f\x02\x10\xeb\xc9\x07\x00\x54", b"\xf4\x43\x1b\xd1"),
    ];
    for (what, arch, check, body) in CHECKS {
        let code = [*check, *body].concat();
        assert_eq!(stack_check(*arch, &code), Some(check.len()), "{what}");
        for cut in 0..check.len() {
            assert_eq!(
                stack_check(*arch, &code[..cut]),
                None,
                "{what} cut at {cut}"
            );
        }
    }
}

#[test]
fn other_function_starts_are_not_taken_for_a_stack_check() {
    #[rustfmt::skip]
    let cases: &[(&str, GoArch, &[u8])] = &[
        ("a leaf without a check", GoArch::Amd64, b"\x48\x89\x5c\x24\x10\x48\x03\x08\x48\x89\xc8\xc3"),
        ("a system stack check (stackguard1)", GoArch::Amd64, b"\x49\x3b\x66\x18\x0f\x86\x88\x00\x00\x00\x55"),
        ("another base register", GoArch::Amd64, b"\x49\x3b\x65\x10\x76\x2e\x55"),
        ("an argument changed before the compare", GoArch::Amd64, b"\x48\x89\xe0\x49\x3b\x66\x10\x76\x2e\x55"),
        ("a compare with no branch", GoArch::Amd64, b"\x49\x3b\x66\x10\x55\x76\x2e"),
        ("a branch with no compare", GoArch::Amd64, b"\x76\x2e\x55"),
        ("not an instruction", GoArch::Amd64, b"\x06\x49\x3b\x66\x10\x76\x2e\x55"),
        ("a leaf without a check", GoArch::Arm64, b"\xe1\x0b\x00\xf9\x01\x00\x40\xf9\x20\x00\x02\x8b\xc0\x03\x5f\xd6"),
        ("a system stack check (stackguard1)", GoArch::Arm64, b"\x90\x0f\x40\xf9\xff\x63\x30\xeb\x09\x06\x00\x54\xfe\x0f\x1e\xf8"),
        ("an argument changed before the compare", GoArch::Arm64, b"\x90\x0b\x40\xf9\xe0\x43\x01\xd1\x3f\x02\x10\xeb\x29\x34\x00\x54"),
        ("a compare with no branch", GoArch::Arm64, b"\x90\x0b\x40\xf9\xff\x63\x30\xeb\xfe\x0f\x19\xf8\x49\x18\x00\x54"),
    ];
    for (what, arch, code) in cases {
        assert_eq!(stack_check(*arch, code), None, "{arch:?}: {what}");
    }
}

#[test]
fn a_function_without_a_known_check_is_probed_at_its_entry() -> Result<()> {
    let Some((_, dir)) = fixtures() else {
        return Ok(());
    };
    for name in ["fx-amd64", "fx-arm64"] {
        let elf = Elf::open(&fixture(dir, name))?.context("an ELF file")?;
        let md = moduledata(&elf)?.context("moduledata")?;
        let write = find_funcs(&elf, &md, &[WRITE])?[0].context("Write")?;
        let probed_at = |func| body_offset(&elf, func, WRITE, name);
        let check = probed_at(write)? - elf.code_offset(write)?;
        assert!(check > 0, "{name}");
        let body = Func {
            addr: write.addr + check,
            size: write.size - check,
        };
        assert_eq!(probed_at(body)?, elf.code_offset(body)?);
        // A function that ends with its check has no body to probe.
        let only_check = Func {
            addr: write.addr,
            size: check,
        };
        assert_eq!(probed_at(only_check)?, elf.code_offset(write)?);
    }
    Ok(())
}

#[test]
fn non_go_executables_have_no_targets() -> Result<()> {
    let me = std::env::current_exe()?;
    assert_eq!(inspect(&me.to_string_lossy())?, None);
    Ok(())
}

#[test]
fn versions_parse_with_suffixes() {
    assert_eq!(parse_version("go1.27.3"), Some((1, 27)));
    assert_eq!(parse_version("go1.24rc1"), Some((1, 24)));
    assert_eq!(parse_version("go1.20"), Some((1, 20)));
    assert_eq!(parse_version("devel go1.28-abc"), None);
    assert!(parse_version("go1.19.13").is_some_and(|v| v < MIN_GO));
}

#[test]
fn uvarint_matches_go_encoding() {
    assert_eq!(uvarint(&[0x08]), Some((8, 1)));
    assert_eq!(uvarint(&[0xac, 0x02]), Some((300, 2)));
    assert_eq!(uvarint(&[0x80]), None);
}

/// A copy of `path` whose moduledata words set by RELATIVE dynamic relocations hold stale bytes, as the
/// arm64 GNU linker leaves them: the loaded values are then only in the relocations.
fn with_stale_moduledata(path: &str) -> Result<PathBuf> {
    let mut data = std::fs::read(path)?;
    let stale: Vec<usize> = {
        let obj = object::File::parse(&*data)?;
        let ranges: Vec<(u64, u64, u64)> = [".go.module", ".noptrdata"]
            .iter()
            .filter_map(|name| obj.section_by_name(name))
            .filter_map(|s| Some((s.address(), s.size(), s.file_range()?.0)))
            .collect();
        let relocs = obj
            .section_by_name(".rela.dyn")
            .context("no dynamic relocations")?;
        relocs
            .data()?
            .as_chunks::<24>()
            .0
            .iter()
            .filter(|e| {
                u32::from_le_bytes(e[8..12].try_into().unwrap_or_default())
                    == elf::R_X86_64_RELATIVE
            })
            .map(|e| u64::from_le_bytes(e[..8].try_into().unwrap_or_default()))
            .filter_map(|at| {
                ranges
                    .iter()
                    .find(|&&(addr, size, _)| (addr..addr + size).contains(&at))
                    .map(|&(addr, _, file)| {
                        usize::try_from(file + (at - addr)).unwrap_or(usize::MAX)
                    })
            })
            .collect()
    };
    assert!(!stale.is_empty(), "no relocated moduledata words in {path}");
    for at in stale {
        data[at..at + 8].copy_from_slice(&[0xaa; 8]);
    }
    let out = PathBuf::from(format!("{path}-stale"));
    std::fs::write(&out, data)?;
    Ok(out)
}

#[test]
fn moduledata_set_only_by_relocations_is_found() -> Result<()> {
    let Some((_, dir)) = fixtures() else {
        return Ok(());
    };
    // Built only with a C compiler on an x86-64 host.
    let path = fixture(dir, "fx-amd64-ext-stripped");
    if !Path::new(&path).exists() {
        return Ok(());
    }
    let stale = with_stale_moduledata(&path)?;
    let want = inspect(&path)?.context("probe targets")?;
    assert_eq!(inspect(&stale.to_string_lossy())?, Some(want));
    Ok(())
}

/// Reads of a file's tables share one budget, however short each is; this test binary stands in for a Go one.
#[test]
fn table_reads_stop_at_the_budget_of_the_file() -> Result<()> {
    let elf = Elf::open("/proc/self/exe")?.context("an ELF file")?;
    let most = MAX_TOTAL / CHUNK as u64;
    let reads = (0..=most)
        .take_while(|_| Chunked::at_offset(&elf, 0, 8).get(0, 8).is_ok())
        .count() as u64;
    assert!((1..=most).contains(&reads), "{reads} of {most} reads");
    Ok(())
}

#[test]
fn relocations_kept_of_a_file_are_limited() -> Result<()> {
    let path = std::env::temp_dir().join(format!("hb-gotls-relocs-{}", std::process::id()));
    let base = 0x1000;
    let entries = (0..=MAX_RELOCATED as u64)
        .flat_map(|i| [base + 8 * i, u64::from(elf::R_X86_64_RELATIVE), i])
        .flat_map(u64::to_le_bytes)
        .collect::<Vec<_>>();
    std::fs::write(&path, &entries)?;
    let kept = |relocs: usize| {
        let section = |name: &[u8], addr, size| Section {
            name: name.to_vec(),
            addr,
            offset: 0,
            size,
            exec: false,
        };
        let elf = Elf {
            file: File::open(&path)?,
            arch: GoArch::Amd64,
            sections: vec![
                section(b".noptrdata", base, 8 * (MAX_RELOCATED as u64 + 1)),
                section(b".rela.dyn", 0, relocs as u64 * DYN_RELOC_ENTRY),
            ],
            budget: Budget::default(),
        };
        relative_relocations(&elf).map(|found| found.len())
    };
    assert_eq!(kept(MAX_RELOCATED)?, MAX_RELOCATED);
    assert!(kept(MAX_RELOCATED + 1).is_err());
    std::fs::remove_file(&path)?;
    Ok(())
}

#[test]
fn a_file_with_more_sections_than_the_limit_is_not_read() -> Result<()> {
    let path = std::env::temp_dir().join(format!("hb-gotls-sections-{}", std::process::id()));
    let mut opened = Vec::new();
    for sections in [256u16, 257] {
        let mut file = vec![0u8; 64 + 64 * usize::from(sections)];
        file[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        file[18] = 62; // e_machine: x86-64
        file[20] = 1; // e_version
        file[40] = 64; // e_shoff
        file[58] = 64; // e_shentsize
        file[60..62].copy_from_slice(&sections.to_le_bytes());
        file[62] = 1; // e_shstrndx
        std::fs::write(&path, &file)?;
        opened.push(Elf::open(&path.to_string_lossy())?.is_some());
    }
    std::fs::remove_file(&path)?;
    assert_eq!(opened, [true, false]);
    Ok(())
}

#[test]
fn a_section_whose_addresses_do_not_fit_is_skipped() -> Result<()> {
    let path = std::env::temp_dir().join(format!("hb-gotls-sums-{}", std::process::id()));
    let mut kept = Vec::new();
    for addr in [0x1000, u64::MAX] {
        let mut file = vec![0u8; 64 + 64 * 2];
        file[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        file[18] = 62; // e_machine: x86-64
        file[20] = 1; // e_version
        file[40] = 64; // e_shoff
        file[58] = 64; // e_shentsize
        file[60] = 2; // e_shnum
        file[62] = 1; // e_shstrndx
        file[128 + 8] = 2; // sh_flags: allocated
        file[128 + 16..128 + 24].copy_from_slice(&addr.to_le_bytes());
        file[128 + 24] = 8; // sh_offset, where the empty name is
        file[128 + 32] = 8; // sh_size
        std::fs::write(&path, &file)?;
        let elf = Elf::open(&path.to_string_lossy())?.context("an ELF file")?;
        kept.push(elf.sections.len());
    }
    std::fs::remove_file(&path)?;
    assert_eq!(kept, [1, 0]);
    Ok(())
}
