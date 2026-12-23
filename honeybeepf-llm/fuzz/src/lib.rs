//! Input shaping shared by the targets.

/// Longest input `grow` builds. Real responses reach megabytes, while the fuzzer's own inputs stay at a few KB.
const MAX_LEN: usize = 8 << 20;

/// The input with one part of it repeated; its first three bytes choose the part and how often (`000` is once).
pub fn grow(data: &[u8]) -> Vec<u8> {
    let Some((&[start, len, times], input)) = data.split_first_chunk() else {
        return Vec::new();
    };
    let start = usize::from(start).min(input.len());
    let end = (start + usize::from(len)).min(input.len());
    let part = &input[start..end];
    let room = MAX_LEN.saturating_sub(input.len()) / part.len().max(1);
    let times = (1 << (times % 24)).min(room.max(1));
    [&input[..start], &part.repeat(times), &input[end..]].concat()
}
