//! A small Go executable with the input XORed over it, read for its `crypto/tls` probe targets.
#![no_main]

use std::{
    fs::File,
    os::{fd::AsRawFd, unix::fs::FileExt},
    sync::LazyLock,
};

use honeybeepf_llm::probes::builtin::llm::gotls::inspect;
use libfuzzer_sys::fuzz_target;

const HEADER: usize = 64;
/// The null section and the six that `executable` adds.
const SECTIONS: usize = 7;
const ALLOC: u64 = 2;
const EXEC: u64 = 4;
const FUNCS: [&str; 3] = [
    "crypto/tls.(*Conn).Write",
    "crypto/tls.(*Conn).Read",
    "crypto/tls.(*Conn).Close",
];
/// Bytes of code in each function: no-ops and a return.
const FUNC_LEN: usize = 16;

/// A file without a name, which `inspect` opens through its descriptor.
static FILE: LazyLock<File> = LazyLock::new(|| {
    let path = std::env::temp_dir().join(format!("fuzz-gotls-{}", std::process::id()));
    let file = File::create_new(&path).expect("temporary file");
    std::fs::remove_file(&path).expect("temporary file");
    file
});
static EXECUTABLE: LazyLock<Vec<u8>> = LazyLock::new(executable);

/// An ELF file whose sections are loaded at their file offsets.
struct Image {
    bytes: Vec<u8>,
    names: Vec<u8>,
    sections: usize,
}

impl Image {
    /// Appends a section and its header, and returns its address.
    fn add(&mut self, name: &str, flags: u64, data: &[u8]) -> u64 {
        let at = self.bytes.len() as u64;
        self.bytes.extend_from_slice(data);
        self.bytes.resize(self.bytes.len().next_multiple_of(8), 0);
        self.sections += 1;
        // Name and type, flags, address, offset, size; the other fields are not read.
        let header = [
            1 << 32 | self.names.len() as u64,
            flags,
            at,
            at,
            data.len() as u64,
        ];
        let slot = HEADER * (self.sections + 1);
        self.bytes[slot..slot + 40].copy_from_slice(&le(&header));
        self.names.extend_from_slice(name.as_bytes());
        self.names.push(0);
        at
    }
}

fn le(words: &[u64]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn executable() -> Vec<u8> {
    let mut image = Image {
        bytes: vec![0; HEADER * (SECTIONS + 1)],
        names: vec![0],
        sections: 0,
    };
    let mut func = [0x90; FUNC_LEN];
    func[FUNC_LEN - 1] = 0xc3;
    let text = image.add(".text", ALLOC | EXEC, &func.repeat(FUNCS.len()));

    // The function table (entry and offset of each function, then the end), and each function's entry and name.
    let count = FUNCS.len();
    let mut names = vec![0];
    let mut table = Vec::new();
    let mut funcs = Vec::new();
    for (i, name) in FUNCS.iter().enumerate() {
        let entry = (i * FUNC_LEN) as u64;
        table.push(((count + 1 + i) * 8) as u64 * (1 << 32) | entry);
        funcs.push((names.len() as u64) << 32 | entry);
        names.extend_from_slice(name.as_bytes());
        names.push(0);
    }
    table.push((count * FUNC_LEN) as u64);
    table.extend(funcs);
    names.resize(names.len().next_multiple_of(8), 0);
    // Magic of Go 1.20, instruction size and pointer size, then the function count.
    let head = le(&[0x0801_0000_ffff_fff1, count as u64]);
    let pclntab = image.add(
        ".gopclntab",
        ALLOC,
        &[&head[..], &names, &le(&table)].concat(),
    );

    let names_at = pclntab + head.len() as u64;
    let table_at = names_at + names.len() as u64;
    let mut moduledata = [0; 23];
    moduledata[0] = pclntab;
    moduledata[1..3].copy_from_slice(&[names_at, names.len() as u64]);
    moduledata[13..15].copy_from_slice(&[table_at, 8 * table.len() as u64]);
    moduledata[16..18].copy_from_slice(&[table_at, count as u64 + 1]);
    moduledata[20..23].copy_from_slice(&[text, text + (count * FUNC_LEN) as u64, text]);
    let data = image.add(".noptrdata", ALLOC, &le(&moduledata));
    // One relative relocation, which sets the first word to what it already is.
    image.add(".rela.dyn", ALLOC, &le(&[data, 8, pclntab]));
    let version = b"\xff Go buildinf:\x08\x02\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x08go1.27.3";
    image.add(".go.buildinfo", ALLOC, version);
    let mut names = image.names.clone();
    names.extend_from_slice(b".shstrtab\0");
    image.add(".shstrtab", 0, &names);

    let mut file = image.bytes;
    file[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    file[16..24].copy_from_slice(&[2, 0, 62, 0, 1, 0, 0, 0]);
    file[40] = HEADER as u8;
    file[58] = 64;
    file[60] = SECTIONS as u8;
    file[62] = SECTIONS as u8 - 1;
    file
}

fuzz_target!(|data: &[u8]| {
    let (&len, input) = data.split_first().unwrap_or((&0, &[]));
    let mut file = EXECUTABLE.clone();
    file.resize(file.len().max(input.len()), 0);
    for (byte, change) in file.iter_mut().zip(input) {
        *byte ^= change;
    }
    // The file length varies too.
    let len = (1 << (len % 40)).max(file.len() as u64);
    FILE.set_len(0).expect("temporary file");
    FILE.write_all_at(&file, 0).expect("temporary file");
    FILE.set_len(len).expect("temporary file");
    let found = inspect(&format!("/proc/self/fd/{}", FILE.as_raw_fd()));
    // With no input the file is a whole Go program, or this target would test nothing past its first check.
    if input.is_empty() {
        assert!(matches!(found, Ok(Some(_))), "{found:?}");
    }
});
