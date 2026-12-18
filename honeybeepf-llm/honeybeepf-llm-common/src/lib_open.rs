//! Basename match of the kernel's library-open watch, shared so host tests run the kernel's code.

/// Path bytes searched for the basename, counted from the end; library basenames are far shorter.
pub const TAIL_LEN: usize = 32;

/// The last `TAIL_LEN` bytes of a path, zero-padded after a short one, as u32 blocks.
pub type Tail = [u32; TAIL_LEN / 4];

/// "/libssl.so" and "/libgnutls.so" as read from memory: their length, first and last eight bytes.
const LIBSSL_WIN: (usize, u64, u64) = (
    10,
    u64::from_le_bytes(*b"/libssl."),
    u64::from_le_bytes(*b"ibssl.so"),
);
const GNUTLS_WIN: (usize, u64, u64) = (
    13,
    u64::from_le_bytes(*b"/libgnut"),
    u64::from_le_bytes(*b"nutls.so"),
);

/// Any "ibssl.so" or "gnutls.s" in the tail fully covers an aligned 4-byte block, and that block is one of these.
const BLOCKS: [u32; 8] = [
    u32::from_le_bytes(*b"ibss"),
    u32::from_le_bytes(*b"bssl"),
    u32::from_le_bytes(*b"ssl."),
    u32::from_le_bytes(*b"sl.s"),
    u32::from_le_bytes(*b"gnut"),
    u32::from_le_bytes(*b"nutl"),
    u32::from_le_bytes(*b"utls"),
    u32::from_le_bytes(*b"tls."),
];

/// Cheap first pass: false when no block of `tail` can be part of a watched basename.
#[inline(always)]
pub fn tail_candidate(tail: &Tail) -> bool {
    let mut candidate = false;
    let mut b = 0usize;
    while b < tail.len() {
        let w = tail[b];
        candidate |= w == BLOCKS[0]
            || w == BLOCKS[1]
            || w == BLOCKS[2]
            || w == BLOCKS[3]
            || w == BLOCKS[4]
            || w == BLOCKS[5]
            || w == BLOCKS[6]
            || w == BLOCKS[7];
        b += 1;
    }
    candidate
}

/// Whether the path ending in `tail` has a basename starting with "libssl.so" or "libgnutls.so".
#[inline(always)]
pub fn tls_lib_tail(tail: &Tail) -> bool {
    // Opaque to LLVM, so the loops reload the tail: words kept from the pre-check stayed live
    // through them and gave the verifier one state per pre-check branch, past its 1M-insn limit.
    let tail = core::hint::black_box(tail);
    basename_starts(tail, LIBSSL_WIN) || basename_starts(tail, GNUTLS_WIN)
}

#[inline(always)]
fn basename_starts(tail: &Tail, (len, head, end): (usize, u64, u64)) -> bool {
    // Each window is read from memory and only the flag is carried. A rolling window kept in
    // registers made the verifier keep one state per byte history, past its 1M-insn limit with
    // some compilers.
    let bytes = tail.as_ptr().cast::<u8>();
    let mut found = false;
    let mut i = len - 1;
    while i < TAIL_LEN {
        // SAFETY: 8 <= len <= i + 1 and i < TAIL_LEN, the size of `tail` in bytes.
        let (c, h, e) = unsafe {
            (
                *bytes.add(i),
                bytes.add(i + 1 - len).cast::<u64>().read_unaligned(),
                bytes.add(i - 7).cast::<u64>().read_unaligned(),
            )
        };
        // A later '/' means it was a directory name.
        if c == b'/' {
            found = false;
        } else if h == head && e == end {
            found = true;
        }
        i += 1;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds the tail as the kernel side copies it: the last TAIL_LEN bytes, zero-padded.
    fn reported(dir: &str, name: &str) -> bool {
        let mut path = [0u8; 128];
        let len = dir.len() + name.len();
        path[..dir.len()].copy_from_slice(dir.as_bytes());
        path[dir.len()..len].copy_from_slice(name.as_bytes());
        let n = len.min(TAIL_LEN);
        let mut bytes = [0u8; TAIL_LEN];
        bytes[..n].copy_from_slice(&path[len - n..len]);
        let tail: Tail = core::array::from_fn(|i| {
            u32::from_le_bytes([
                bytes[i * 4],
                bytes[i * 4 + 1],
                bytes[i * 4 + 2],
                bytes[i * 4 + 3],
            ])
        });
        tail_candidate(&tail) && tls_lib_tail(&tail)
    }

    #[test]
    fn libssl_and_libgnutls_opens_are_reported_at_every_alignment() {
        let dirs = [
            "/",
            "/a/",
            "/ab/",
            "/abc/",
            "/abcd/",
            "/tmp/hbgnutls-98yzii4c/gtls/",
            "/usr/lib/x86_64-linux-gnu/",
        ];
        for dir in dirs {
            for name in [
                "libgnutls.so.30",
                "libgnutls.so",
                "libgnutls.so.30.41.1",
                "libssl.so.3",
                "libssl.so",
            ] {
                assert!(reported(dir, name), "{dir}{name}");
            }
        }
    }

    #[test]
    fn other_basenames_and_directories_are_not_reported() {
        for (dir, name) in [
            ("/usr/lib/x86_64-linux-gnu/", "libgnutls-dane.so.0"),
            ("/usr/lib/", "libgnutlsxx.so.30"),
            ("/usr/lib/", "xlibgnutls.so.30"),
            ("/opt/libgnutls.so.30/", "libz.so.1"),
            ("/opt/libssl.so.3/", "libcurl.so.4"),
            ("/usr/lib/x86_64-linux-gnu/", "libcrypto.so.3"),
            ("/usr/lib/x86_64-linux-gnu/", "libcurl-gnutls.so.4"),
        ] {
            assert!(!reported(dir, name), "{dir}{name}");
        }
    }
}
