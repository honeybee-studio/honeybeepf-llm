//! JSON responses past the response buffer limit: followed to their framed end, only both ends kept.

use honeybeepf_llm_core::chunked::{ChunkRules, ChunkState, ChunkWalk};
use honeybeepf_llm_core::types::UsageInfo;
use serde_json::{Map, Value};

use super::body::parse_response_json_value;
use super::h1::{self, Framing};
use super::json;

/// Body bytes kept from the start, where chat, messages and Responses bodies put `model`.
const HEAD_KEEP: usize = 64 * 1024;
/// Body bytes kept from the end, where every built-in provider puts usage.
const TAIL_KEEP: usize = 64 * 1024;
/// Longest chunk-size or trailer line followed; real ones are a few bytes.
const MAX_LINE: usize = 4096;

/// A JSON response too large to buffer, with its first and last body bytes and where its body ends.
pub struct JsonEnds {
    walk: BodyWalk,
    ends: Ends,
    /// Read once when the body ends; boxed so `PastLimit::Json` stays small (clippy large_enum_variant).
    pub usage: Option<Box<UsageInfo>>,
}

impl JsonEnds {
    /// Takes over a buffered HTTP/1.1 response whose body is a JSON object or array with a framed end.
    pub fn start(buffer: &[u8]) -> Option<Self> {
        let (framing, body) = h1::plain_body(buffer)?;
        let length = match framing {
            Framing::Length(len) => Some(len),
            Framing::Chunked => None,
            Framing::UntilClose => return None,
        };
        let mut ends = Self {
            walk: BodyWalk::new(length),
            ends: Ends::new(),
            usage: None,
        };
        // Only ever started past the 16 MB buffer, so the body never ends in this first feed; the
        // dechunked head then tells a JSON array (Gemini streamed without alt=sse) from an object.
        let followed = ends.feed(body);
        (followed && ends.ends.read_kind()).then_some(ends)
    }

    /// Follows more body bytes; false once the framing broke or the body ended without usage at its ends.
    pub fn feed(&mut self, data: &[u8]) -> bool {
        let Self { walk, ends, .. } = self;
        let followed = walk.feed(data, &mut |data| ends.keep(data));
        if self.walk.ended() && self.usage.is_none() {
            self.usage = self.ends.usage().map(Box::new);
            return self.usage.is_some();
        }
        followed
    }
}

/// The first and last bytes of a JSON body too large to buffer, enough to read its usage at the end.
pub(super) struct Ends {
    head: Vec<u8>,
    tail: Vec<u8>,
    /// The body is a JSON array (Gemini streamed without alt=sse): usage is in its last element, read
    /// from the tail alone, not from root members at both ends.
    array: bool,
}

impl Ends {
    pub(super) fn new() -> Self {
        Self {
            head: Vec::with_capacity(HEAD_KEEP),
            tail: Vec::with_capacity(2 * TAIL_KEEP),
            array: false,
        }
    }

    /// Keeps the next body bytes: the first `HEAD_KEEP` and the last `TAIL_KEEP` of all fed so far.
    pub(super) fn keep(&mut self, data: &[u8]) {
        let room = HEAD_KEEP.saturating_sub(self.head.len());
        self.head.extend_from_slice(&data[..room.min(data.len())]);
        // Old bytes go whenever new ones are cut, so the tail stays one piece of the body.
        let cut = data.len().saturating_sub(TAIL_KEEP);
        if cut > 0 {
            self.tail.clear();
        } else if self.tail.len() + data.len() > 2 * TAIL_KEEP {
            self.tail.drain(..self.tail.len() - TAIL_KEEP);
        }
        self.tail.extend_from_slice(&data[cut..]);
    }

    /// Reads from the kept head whether the body is a JSON object or array; false for anything else.
    pub(super) fn read_kind(&mut self) -> bool {
        self.array = match self.head.trim_ascii_start().first() {
            Some(b'[') => true,
            Some(b'{') => false,
            _ => return false,
        };
        true
    }

    /// Bytes kept, at most `HEAD_KEEP + 2 * TAIL_KEEP` however long the body.
    pub(super) fn held(&self) -> usize {
        self.head.len() + self.tail.len()
    }

    /// Usage from the root members whole in the kept ends; the end wins a key both have. A JSON array
    /// instead carries usage in its last element, read from the tail alone.
    pub(super) fn usage(&self) -> Option<UsageInfo> {
        let tail = &self.tail[self.tail.len().saturating_sub(TAIL_KEEP)..];
        if self.array {
            return array_tail_usage(tail);
        }
        let mut root = trailing_members(tail).unwrap_or_default();
        for (key, value) in leading_members(&self.head).unwrap_or_default() {
            root.entry(key).or_insert(value);
        }
        parse_response_json_value(&Value::Object(root))
    }
}

/// Usage from the last complete object of a JSON array body (Gemini streamed without alt=sse): the
/// final element carries the authoritative usage. `bytes` must end at the array's close.
pub(super) fn array_tail_usage(bytes: &[u8]) -> Option<UsageInfo> {
    let object = last_array_object(bytes)?;
    parse_response_json_value(&Value::Object(object))
}

/// The last `{...}` element of a JSON array, read back from its close brace to its matching open; None
/// if the array is not closed (truncated) or that open is not within `bytes` (the last element
/// outgrew the kept tail). Only a closed array's last element is the final, authoritative usage.
fn last_array_object(bytes: &[u8]) -> Option<Map<String, Value>> {
    let close = bytes.iter().rposition(|b| !b.is_ascii_whitespace())?;
    if bytes[close] != b']' {
        return None;
    }
    let end = bytes[..close].iter().rposition(|&b| b == b'}')?;
    let (mut depth, mut in_str, mut start) = (0usize, false, None);
    for i in (0..=end).rev() {
        match bytes[i] {
            b'"' => {
                // Read back from a known end, a quote is escaped iff an odd run of backslashes precedes it.
                let slashes = bytes[..i].iter().rev().take_while(|&&c| c == b'\\').count();
                if slashes == i {
                    return None; // the run may go on before the kept bytes
                }
                in_str ^= slashes % 2 == 0;
            }
            _ if in_str => {}
            b'}' | b']' => depth += 1,
            b'{' | b'[' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    start = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    // Unlike the kept ends, the element can be as long as the whole buffered body.
    let object = String::from_utf8_lossy(&bytes[start?..=end]);
    match json::parse(object.as_bytes(), json::BODY_LIMIT)? {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

/// Chunk rules for a body followed past the buffer: strict, so any framing doubt breaks the walk.
const WALK_RULES: ChunkRules = ChunkRules {
    extensions: true,
    utf8_line: true,
    data_crlf: true,
    max_size: usize::MAX,
    bare_lf_breaks: true,
    max_line: MAX_LINE,
};

/// Follows the body framing as the bytes stream past, so the end is known without keeping the body.
pub(super) struct BodyWalk {
    /// Content-Length bytes still due, or `None` for a chunked body.
    length: Option<usize>,
    chunks: ChunkWalk,
    /// A line cut by a read, kept until it ends.
    line: Vec<u8>,
}

impl BodyWalk {
    pub(super) fn new(length: Option<usize>) -> Self {
        Self {
            length,
            chunks: ChunkWalk::new(WALK_RULES),
            line: Vec::new(),
        }
    }

    pub(super) fn ended(&self) -> bool {
        self.length == Some(0) || self.chunks.state() == ChunkState::Ended
    }

    pub(super) fn feed(&mut self, mut data: &[u8], keep: &mut impl FnMut(&[u8])) -> bool {
        let Self {
            length,
            chunks,
            line,
        } = self;
        if let Some(left) = length {
            let n = (*left).min(data.len());
            if n > 0 {
                keep(&data[..n]);
            }
            *left -= n;
            return true;
        }
        let done = |c: &ChunkWalk| matches!(c.state(), ChunkState::Ended | ChunkState::Broken);
        // A line cut by the last read takes this one's bytes up to the next LF until it ends.
        while !line.is_empty() && !data.is_empty() && !done(chunks) {
            let n = data
                .iter()
                .position(|&b| b == b'\n')
                .map_or(data.len(), |i| i + 1);
            line.extend_from_slice(&data[..n]);
            data = &data[n..];
            let used = chunks.walk(line, &mut *keep);
            line.drain(..used);
        }
        if line.is_empty() && !done(chunks) {
            let used = chunks.walk(data, &mut *keep);
            if !done(chunks) {
                line.extend_from_slice(&data[used..]);
            }
        }
        chunks.state() != ChunkState::Broken
    }
}

/// The root object's first members that are whole in `head`, as an object.
fn leading_members(head: &[u8]) -> Option<Map<String, Value>> {
    let start = head.iter().position(|b| !b.is_ascii_whitespace())?;
    let (mut depth, mut in_str, mut escaped, mut cut) = (0usize, false, false, None);
    for (i, &b) in head.iter().enumerate().skip(start + 1) {
        match b {
            _ if escaped => escaped = false,
            b'\\' if in_str => escaped = true,
            b'"' => in_str = !in_str,
            _ if in_str => {}
            b'{' | b'[' => depth += 1,
            b'}' | b']' if depth > 0 => depth -= 1,
            b',' if depth == 0 => cut = Some(i),
            b'}' | b']' => {
                cut = Some(i);
                break;
            }
            _ => {}
        }
    }
    let mut members = head[start..cut?].to_vec();
    members.push(b'}');
    object_lossy(&members)
}

/// Like the whole-body parse, invalid UTF-8 in a string does not lose the object.
fn object_lossy(json: &[u8]) -> Option<Map<String, Value>> {
    serde_json::from_str(&String::from_utf8_lossy(json)).ok()
}

/// The root object's last members that are whole in `tail`, as an object.
fn trailing_members(tail: &[u8]) -> Option<Map<String, Value>> {
    let end = tail.iter().rposition(|b| !b.is_ascii_whitespace())?;
    let (mut depth, mut in_str, mut cut) = (0usize, false, None);
    for i in (0..end).rev() {
        match tail[i] {
            b'"' => {
                // Read back from the known end, a quote is escaped iff an odd run of backslashes precedes it.
                let slashes = tail[..i].iter().rev().take_while(|&&c| c == b'\\').count();
                if slashes == i {
                    break; // the run may go on before the kept bytes
                }
                in_str ^= slashes % 2 == 0;
            }
            _ if in_str => {}
            b'}' | b']' => depth += 1,
            b'{' | b'[' if depth > 0 => depth -= 1,
            b',' if depth == 0 => cut = Some(i),
            b'{' | b'[' => {
                cut = Some(i);
                break;
            }
            _ => {}
        }
    }
    let mut members = vec![b'{'];
    members.extend_from_slice(&tail[cut? + 1..=end]);
    object_lossy(&members)
}

#[cfg(test)]
mod tests {
    use super::super::body::parse_response_json;
    use super::super::chunk_cases::{Walked, chunk_cases};
    use super::super::test_support::gemini_array;
    use super::*;

    #[test]
    fn chunk_walk_keeps_its_answers_at_every_split() {
        for case in chunk_cases() {
            let text = String::from_utf8_lossy(case.body);
            for split in 0..=case.body.len() {
                let (mut walk, mut kept) = (BodyWalk::new(None), Vec::new());
                walk.feed(&case.body[..split], &mut |d| kept.extend_from_slice(d));
                let followed = walk.feed(&case.body[split..], &mut |d| kept.extend_from_slice(d));
                let walked = match (walk.ended(), followed) {
                    (true, _) => Walked::Ended,
                    (_, false) => Walked::Broken,
                    _ => Walked::Pending,
                };
                assert_eq!((&kept[..], walked), case.walked, "split {split} {text:?}");
            }
        }
    }

    /// Escaped quotes and backslashes, and text that looks like JSON members or usage.
    const TRICKY: &str =
        r#"\"a\"b\\\",c} {\"usage\":{\"prompt_tokens\":99,\"completion_tokens\":99}} \\ ,"#;

    /// Built-in provider bodies in the order the APIs send them; `PAD` goes into the generated text.
    const BODIES: [&str; 5] = [
        r#"{"id":"c1","object":"chat.completion","created":1,"model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"PAD"},"finish_reason":"stop"}],"usage":{"prompt_tokens":11,"completion_tokens":4,"total_tokens":15},"service_tier":"default","system_fingerprint":"fp"}"#,
        r#"{"id":"r1","object":"response","created_at":1,"status":"completed","error":null,"model":"gpt-6","output":[{"type":"message","content":[{"type":"output_text","text":"PAD"}]}],"usage":{"input_tokens":30,"input_tokens_details":{"cached_tokens":0},"output_tokens":9,"output_tokens_details":{"reasoning_tokens":2},"total_tokens":39},"user":null,"metadata":{}}"#,
        r#"{"id":"m1","type":"message","role":"assistant","model":"claude-test","content":[{"type":"text","text":"PAD"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":14,"cache_read_input_tokens":100,"output_tokens":36}}"#,
        r#"{"candidates":[{"content":{"parts":[{"text":"PAD"}],"role":"model"},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":3,"thoughtsTokenCount":2},"modelVersion":"gemini-test","responseId":"x"}"#,
        r#"{"output":{"message":{"role":"assistant","content":[{"text":"PAD"}]}},"stopReason":"end_turn","usage":{"inputTokens":30,"outputTokens":628,"totalTokens":658},"metrics":{"latencyMs":1}}"#,
    ];

    /// Usage and kept capacity after following `body` padded to `pad` bytes, in 16 KB reads.
    fn follow(body: &str, pad: usize) -> (Option<UsageInfo>, usize) {
        let body = body.replace("PAD", &TRICKY.repeat(pad / TRICKY.len()));
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let (first, rest) = resp.as_bytes().split_at(resp.len() / 10);
        let mut ends = JsonEnds::start(first).expect("JSON object");
        let reads = rest.chunks(16384).collect::<Vec<_>>();
        let (last, most) = reads.split_last().expect("reads");
        assert!(most.iter().all(|read| ends.feed(read)));
        assert_eq!(ends.feed(last), ends.usage.is_some());
        assert_eq!(
            ends.usage.as_deref(),
            parse_response_json(&body, &mut None).as_ref()
        );
        (
            ends.usage.map(|u| *u),
            ends.ends.head.capacity() + ends.ends.tail.capacity(),
        )
    }

    #[test]
    fn usage_from_both_ends_matches_the_whole_body() {
        for body in BODIES {
            assert!(
                follow(body, 3 * (HEAD_KEEP + TAIL_KEEP)).0.is_some(),
                "{body}"
            );
        }
    }

    #[test]
    fn kept_bytes_do_not_grow_with_the_body() {
        let kept = [20 << 20, 40 << 20].map(|size| follow(BODIES[0], size).1);
        assert_eq!(kept, [HEAD_KEEP + 2 * TAIL_KEEP; 2]);
    }

    #[test]
    fn tail_stays_one_piece_after_a_short_read() {
        let mut body = BODIES[0]
            .replace("PAD", &"é".repeat(TAIL_KEEP))
            .into_bytes();
        body.insert(body.len() - 3, 0xff);
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
        for short in 1..4 {
            let first = [head.as_bytes(), &body[..short]].concat();
            let mut ends = JsonEnds::start(&first).expect("JSON object");
            assert!(ends.feed(&body[short..]), "{short}");
            assert!(body.ends_with(&ends.ends.tail), "{short}");
        }
    }

    #[test]
    fn members_at_every_cut_are_members_of_the_body() {
        let body = format!(
            r#"{{"model":"m","x":"{TRICKY}","usage":{{"prompt_tokens":1}},"y":"{TRICKY}"}}"#
        );
        let whole: Map<String, Value> = serde_json::from_str(&body).expect("JSON");
        let usage_at = body.find(r#","usage""#).expect("usage");
        for cut in 0..=body.len() {
            let head = leading_members(&body.as_bytes()[..cut]).unwrap_or_default();
            let tail = trailing_members(&body.as_bytes()[cut..]).unwrap_or_default();
            assert!(
                head.iter()
                    .chain(&tail)
                    .all(|(k, v)| whole.get(k) == Some(v)),
                "{cut}"
            );
            assert_eq!(head.contains_key("x"), cut > usage_at, "{cut}");
            assert_eq!(tail.contains_key("usage"), cut <= usage_at, "{cut}");
        }
    }

    #[test]
    fn chunk_walk_ends_only_at_the_last_chunk() {
        let stream = b"5\r\n0\r\n\r\n\r\n3;e=1\r\n0\r\n\r\n0\r\nT: 1\r\n\r\n";
        for split in 0..stream.len() {
            let (mut walk, mut kept) = (BodyWalk::new(None), Vec::new());
            assert!(walk.feed(&stream[..split], &mut |d| kept.extend_from_slice(d)));
            assert!(!walk.ended(), "{split}");
            assert!(walk.feed(&stream[split..], &mut |d| kept.extend_from_slice(d)));
            assert!(walk.ended(), "{split}");
            assert_eq!(kept, b"0\r\n\r\n0\r\n");
        }
        let broken: [&[u8]; 4] = [b"zz\r\n", b"2\r\nabcd\r\n", b"2\nab\r\n", &[b'1'; 5000]];
        for bytes in broken {
            assert!(!BodyWalk::new(None).feed(bytes, &mut |_| {}), "{bytes:?}");
        }
    }

    #[test]
    fn a_json_array_past_the_limit_records_its_last_element() {
        for size in [20 << 20, 40 << 20] {
            let body = gemini_array(size);
            assert!(body.len() > 16 << 20, "{}", body.len());
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let (first, rest) = resp.as_bytes().split_at(resp.len() / 10);
            let mut ends = JsonEnds::start(first).expect("JSON array");
            let reads = rest.chunks(16384).collect::<Vec<_>>();
            let (last, most) = reads.split_last().expect("reads");
            assert!(most.iter().all(|read| ends.feed(read)));
            assert_eq!(ends.feed(last), ends.usage.is_some());
            // The last element's usage (not any filler's: they carry none).
            assert_eq!(
                ends.usage
                    .as_deref()
                    .map(|u| (u.prompt_tokens, u.completion_tokens)),
                Some((11, 4))
            );
            // Only the two ends are kept, whatever the body size.
            assert_eq!(
                ends.ends.head.capacity() + ends.ends.tail.capacity(),
                HEAD_KEEP + 2 * TAIL_KEEP
            );
        }
    }

    #[test]
    fn last_array_object_needs_a_closed_array() {
        // A truncated array (no closing `]`) is never parsed: its last-seen element may not be final.
        assert!(last_array_object(br#"[{"usageMetadata":{"promptTokenCount":9}}"#).is_none());
        // A closed array yields its last element's object.
        let obj = last_array_object(br#"[{"a":1},{"usageMetadata":{"promptTokenCount":9}}]"#);
        assert!(obj.is_some_and(|o| o.contains_key("usageMetadata")));
    }
}
