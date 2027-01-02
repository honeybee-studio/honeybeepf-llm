//! HTTP/1.1 request detection and response parsing: framing, decoding, SSE or JSON usage.

use honeybeepf_llm_core::byte_utils;
use honeybeepf_llm_core::chunked::{ChunkRules, ChunkState, ChunkWalk};
use honeybeepf_llm_core::types::UsageInfo;

use super::body::{BackgroundState, is_response_id, parse_response_json};
use super::encoding;
use super::eventstream::{EventStreamCursor, parse_event_stream_body};
use super::registry::{PROVIDER_REGISTRY, detect_by_shape, is_llm_path, unlisted_llm_path};
use super::sse::{SseCursor, parse_sse_body};
use super::sse_stream::SseStream;
use super::{CutUsage, Detected, ProtocolParser};
use crate::probes::builtin::llm::processor::MAX_RESPONSE_BUFFER_SIZE;

/// Bytes the response heads, interim ones included, may take together, since each read parses them again;
/// Node.js takes as much by default.
pub(crate) const MAX_HEADS_LEN: usize = 16 * 1024;
/// Interim (1xx) responses read before the final one; a server may repeat `102 Processing` while it works.
const MAX_INTERIM: usize = 100;

/// Bytes one response may spend on reading its whole body again, a coded one at its decoded size, before its
/// framing says it ended: a body whose end is unknown is re-read on each read that may complete it.
const RESCAN_BUDGET: usize = 4 * MAX_RESPONSE_BUFFER_SIZE;

/// What earlier reads of one response already decoded, so each read costs only its new bytes.
#[derive(Default)]
pub struct ResponseProgress {
    chunks: Dechunker,
    end: ChunkedEnd,
    sse: SseCursor,
    events: EventStreamCursor,
    background: Option<BackgroundState>,
    /// Bytes spent re-reading the whole body, against `RESCAN_BUDGET`.
    rescanned: usize,
    /// The body was read at its framed end; reads after it are budgeted like any other.
    framed_read: bool,
}

/// Whether a whole-body pass over `len` bytes may run: always at the framed end, else within the budget.
fn may_rescan(rescanned: &mut usize, len: usize, framed_end: bool) -> bool {
    if framed_end {
        return true;
    }
    if *rescanned > RESCAN_BUDGET {
        return false;
    }
    *rescanned += len;
    true
}

impl ResponseProgress {
    /// Where the background call this response belongs to stands, once parsing has seen it.
    pub fn take_background(&mut self) -> Option<BackgroundState> {
        self.background.take()
    }

    /// Allow one more whole-body read of a response whose budget ran out; false if it did not.
    pub fn renew_budget(&mut self) -> bool {
        let spent = self.rescanned > RESCAN_BUDGET;
        if spent {
            self.rescanned = 0;
        }
        spent
    }

    /// The response's SSE stream ended on a provider error event, so a call left unrecorded is a
    /// stream error rather than a generic no-usage end.
    pub fn stream_errored(&self) -> bool {
        self.sse.errored()
    }

    /// What the stream in `buffer` had reported when it was cut.
    pub fn cut_usage(&self, buffer: &[u8]) -> Option<CutUsage> {
        self.sse
            .cut_usage()
            .or_else(|| self.events.cut_usage())
            .or_else(|| {
                let (framing, body, coding) = encoded_sse_body(buffer)?;
                SseStream::cut_usage_of(framing, &coding, body, &mut 0)
            })
    }

    /// Whether `buffer` is a whole 2xx SSE response read event by event to its end marker or `[DONE]`,
    /// its framing followed without a gap, so a stream with no usage is the provider omitting it.
    pub fn sse_ended_cleanly(&self, buffer: &[u8]) -> bool {
        final_head(buffer).is_some_and(|head| {
            let framed_end = match head.framing {
                Framing::Length(len) => head.body.len() >= len,
                Framing::Chunked => {
                    !self.chunks.raw && self.chunks.walk.state() == ChunkState::Ended
                }
                Framing::UntilClose => false,
            };
            (200..300).contains(&head.status)
                && head.is_sse
                && !encoding::is_encoded(head.headers())
                && framed_end
                && self.sse.ended()
                && !self.sse.errored()
        })
    }
}

#[cfg(test)]
impl ResponseProgress {
    pub fn use_up_budget(&mut self) {
        self.rescanned = RESCAN_BUDGET + 1;
    }

    /// Bytes of an unfinished SSE line held for the next read.
    pub fn held_line_len(&self) -> usize {
        self.sse.partial_len()
    }
}

/// Chunk decoding resumed across reads; passes on the bytes `byte_utils::decode_chunked_body` would return.
#[derive(Default)]
struct Dechunker {
    /// Body offset of the next byte the walk has not used.
    pos: usize,
    walk: ChunkWalk,
    /// Not chunked, or stopped before any data, which decode_chunked_body returns unchanged.
    raw: bool,
    decoded_any: bool,
}

impl Dechunker {
    fn advance(&mut self, body: &[u8], chunked: bool, mut sink: impl FnMut(&[u8])) {
        self.raw |= !chunked;
        if !self.stopped() {
            let decoded_any = &mut self.decoded_any;
            let rest = body.get(self.pos..).unwrap_or_default();
            self.pos += self.walk.walk(rest, |data| {
                *decoded_any = true;
                sink(data);
            });
            if self.stopped() && !self.decoded_any {
                self.raw = true;
                self.pos = 0;
            }
        }
        if self.raw {
            sink(body.get(self.pos..).unwrap_or_default());
            self.pos = body.len();
        }
    }

    /// Whether no further size line will be read, so only the full walk can tell if the body ended.
    fn stopped(&self) -> bool {
        self.raw
            || matches!(
                self.walk.state(),
                ChunkState::Trailer | ChunkState::Ended | ChunkState::Broken
            )
    }
}

/// Finds the end of a chunked body across reads: its last chunk and trailer section, by following the chunk sizes.
struct ChunkedEnd {
    /// Body offset of the next byte the walk has not used.
    pos: usize,
    walk: ChunkWalk,
}

impl Default for ChunkedEnd {
    fn default() -> Self {
        Self {
            pos: 0,
            walk: ChunkWalk::new(ENDED_RULES),
        }
    }
}

impl ChunkedEnd {
    /// Whether `body`, which starts with what earlier calls were given, has ended.
    fn reached(&mut self, body: &[u8]) -> bool {
        let rest = body.get(self.pos..).unwrap_or_default();
        self.pos += self.walk.walk(rest, |_| {});
        match self.walk.state() {
            ChunkState::Ended => true,
            // Bytes lost in capture break the framing; then only the terminator bytes are left to go by.
            ChunkState::Broken => body.ends_with(b"0\r\n\r\n"),
            _ => false,
        }
    }
}

#[derive(Clone)]
pub struct Http11Parser;

impl Http11Parser {
    /// Whether the buffer starts with a complete HTTP/1.1 request head.
    /// Whether `buffer` cannot start an HTTP/1.x request: its first bytes break the request line.
    pub fn is_not_request(buffer: &[u8]) -> bool {
        let mut headers = [httparse::EMPTY_HEADER; 64];
        httparse::Request::new(&mut headers)
            .parse(buffer)
            .is_err_and(|e| e != httparse::Error::TooManyHeaders)
    }

    pub fn is_request_head(buffer: &[u8]) -> bool {
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut req = httparse::Request::new(&mut headers);
        matches!(req.parse(buffer), Ok(httparse::Status::Complete(_)))
    }

    /// The id in a `GET <provider path>/{id}` request head: how a background call's result is fetched.
    pub fn retrieved_response_id(buffer: &[u8]) -> Option<&str> {
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut req = httparse::Request::new(&mut headers);
        req.parse(buffer).ok()?;
        if req.method != Some("GET") {
            return None;
        }
        let path = req.path?;
        let (base, id) = path
            .split_once('?')
            .map_or(path, |(p, _)| p)
            .rsplit_once('/')?;
        let host = req
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case("Host"))
            .and_then(|h| std::str::from_utf8(h.value).ok())?;
        (is_response_id(id) && PROVIDER_REGISTRY.find_provider(host, base).is_some()).then_some(id)
    }

    /// Whether the buffer starts with a complete request head whose Host no provider serves.
    pub fn has_foreign_host(buffer: &[u8]) -> bool {
        Self::request_target(buffer).is_some_and(|(host, path)| {
            // Shape detection: keep an unknown-host connection whose request path is an LLM pattern.
            !(detect_by_shape() && is_llm_path(path)) && !PROVIDER_REGISTRY.may_serve_host(host)
        })
    }

    /// The Host and matched path pattern of a whole request head that looks like an LLM call no provider lists.
    pub(crate) fn unlisted_call(buffer: &[u8]) -> Option<(&str, &'static str)> {
        let post = buffer.starts_with(b"POST ");
        let (host, path) = post.then(|| Self::request_target(buffer))??;
        Some((host, unlisted_llm_path(host, path)?))
    }

    /// The Host and path of a complete request head at the start of the buffer.
    fn request_target(buffer: &[u8]) -> Option<(&str, &str)> {
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut req = httparse::Request::new(&mut headers);
        if !matches!(req.parse(buffer), Ok(httparse::Status::Complete(_))) {
            return None;
        }
        let host = req
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case("Host"))?;
        Some((std::str::from_utf8(host.value).ok()?, req.path?))
    }

    /// Whether the buffer holds a whole HTTP/1.1 response by its framing, after any 1xx interim responses.
    pub fn is_complete_response(buffer: &[u8], progress: &mut ResponseProgress) -> bool {
        final_head(buffer).is_some_and(|head| head.framing.ended(head.body, &mut progress.end))
    }

    /// Whether the response's body has yet to begin, after any 1xx interim responses.
    pub fn awaits_body(buffer: &[u8]) -> bool {
        final_head(buffer)
            .is_none_or(|head| head.body.is_empty() && head.framing != Framing::Length(0))
    }

    /// Whether a complete 2xx response framed by Content-Length is buffered. Only Content-Length is
    /// counted: a chunked body can reach its terminator with broken framing (capture loss), which is not
    /// a clean "provider returned no usage". SSE and event streams are read as they stream, not here.
    pub fn is_complete_success_response(buffer: &[u8]) -> bool {
        final_head(buffer).is_some_and(|head| {
            (200..300).contains(&head.status)
                && !head.is_sse
                && !head.is_eventstream
                && matches!(head.framing, Framing::Length(len) if head.body.len() >= len)
        })
    }

    /// The status of the final response head at the start of the buffer, past any 1xx.
    pub fn response_status(buffer: &[u8]) -> Option<u16> {
        final_head(buffer)
            .map(|head| head.status)
            .filter(|&s| s != 0)
    }

    /// Whether the response's heads passed their limits before a final one ended, so none will be read.
    pub fn heads_past_limits(buffer: &[u8]) -> bool {
        // Below the byte limit only interim heads (`HTTP/1.1 1xx`) can pass one.
        (buffer.len() > MAX_HEADS_LEN || buffer.get(9) == Some(&b'1'))
            && matches!(parse_final_head(buffer), Err(NoHead::PastLimits))
    }

    /// Whether the buffer starts with a final response head that has headers; body text that merely starts with
    /// `HTTP/1.` parses with none, since SSE and JSON bodies have raw newlines only between events.
    pub fn starts_with_response_head(buffer: &[u8]) -> bool {
        final_head(buffer).is_some_and(|head| head.header_count > 0)
    }
}

/// How the end of a response body is found.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Framing {
    Length(usize),
    Chunked,
    UntilClose,
}

impl Framing {
    /// Whether the body holds all the framing announces.
    fn ended(self, body: &[u8], end: &mut ChunkedEnd) -> bool {
        match self {
            Framing::Length(len) => body.len() >= len,
            Framing::Chunked => end.reached(body),
            Framing::UntilClose => false,
        }
    }
}

/// The final response head with its framing and stream flags.
struct Head<'b> {
    header_slots: [httparse::Header<'b>; 64],
    header_count: usize,
    body: &'b [u8],
    framing: Framing,
    is_sse: bool,
    /// AWS binary event stream (Bedrock `*-stream` routes).
    is_eventstream: bool,
    status: u16,
}

impl<'b> Head<'b> {
    fn headers(&self) -> &[httparse::Header<'b>] {
        &self.header_slots[..self.header_count]
    }
}

/// Why a buffer holds no final response head.
enum NoHead {
    NotYet,
    PastLimits,
}

/// The final response head, past any complete 1xx interim responses; None past the head limits.
fn final_head(buffer: &[u8]) -> Option<Head<'_>> {
    parse_final_head(buffer).ok()
}

fn parse_final_head(buffer: &[u8]) -> Result<Head<'_>, NoHead> {
    let mut rest = buffer;
    for _ in 0..=MAX_INTERIM {
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut resp = httparse::Response::new(&mut headers);
        let room = MAX_HEADS_LEN.saturating_sub(buffer.len() - rest.len());
        let Ok(httparse::Status::Complete(n)) = resp.parse(&rest[..rest.len().min(room)]) else {
            return Err(if buffer.len() > MAX_HEADS_LEN {
                NoHead::PastLimits
            } else {
                NoHead::NotYet
            });
        };
        // `100 Continue` (large uploads) and `103 Early Hints` carry none of the final response's framing.
        if resp.code.is_some_and(|c| (100..200).contains(&c)) {
            rest = &rest[n..];
            continue;
        }
        // Transfer-Encoding overrides Content-Length (RFC 9112 §6.3).
        let framing = if header_contains(resp.headers, "Transfer-Encoding", b"chunked") {
            Framing::Chunked
        } else {
            content_length(resp.headers).map_or(Framing::UntilClose, Framing::Length)
        };
        let is_sse = header_contains(resp.headers, "Content-Type", b"text/event-stream");
        let is_eventstream = header_contains(
            resp.headers,
            "Content-Type",
            b"application/vnd.amazon.eventstream",
        );
        // httparse fills the array from the front and shrinks `resp.headers` to the parsed ones.
        let header_count = resp.headers.len();
        let status = resp.code.unwrap_or(0);
        return Ok(Head {
            header_slots: headers,
            header_count,
            body: &rest[n..],
            framing,
            is_sse,
            is_eventstream,
            status,
        });
    }
    Err(NoHead::PastLimits)
}

/// Framing and body of a final response sent as is: not a stream and not content-encoded.
pub(super) fn plain_body(buffer: &[u8]) -> Option<(Framing, &[u8])> {
    let head = final_head(buffer)?;
    (!head.is_sse && !head.is_eventstream && !encoding::is_encoded(head.headers()))
        .then_some((head.framing, head.body))
}

/// Framing and body of a final SSE response sent without a content coding.
pub(super) fn plain_sse_body(buffer: &[u8]) -> Option<(Framing, &[u8])> {
    let head = final_head(buffer)?;
    (head.is_sse && !encoding::is_encoded(head.headers())).then_some((head.framing, head.body))
}

/// Status and decoded body of a whole response; None until its framing ended, or if it cannot be decoded.
pub(super) fn whole_body(buffer: &[u8]) -> Option<(u16, std::borrow::Cow<'_, [u8]>)> {
    let head = final_head(buffer)?;
    if !head.framing.ended(head.body, &mut ChunkedEnd::default()) {
        return None;
    }
    let body = if head.framing == Framing::Chunked {
        byte_utils::decode_chunked_body(head.body)
    } else {
        std::borrow::Cow::Borrowed(head.body)
    };
    Some((head.status, encoding::decode(body, head.headers())?))
}

/// Framing, body and the single content coding of an SSE response sent under one content coding.
type EncodedSse<'a> = (Framing, &'a [u8], Box<[u8]>);

/// Framing, body and the one content coding of a final SSE response under a single content coding.
pub(super) fn encoded_sse_body(buffer: &[u8]) -> Option<EncodedSse<'_>> {
    let head = final_head(buffer)?;
    let coding = head
        .is_sse
        .then(|| encoding::single_coding(head.headers()))
        .flatten()?;
    Some((head.framing, head.body, coding))
}

fn header_contains(headers: &[httparse::Header], name: &str, pattern: &[u8]) -> bool {
    headers.iter().any(|h| {
        h.name.eq_ignore_ascii_case(name) && byte_utils::contains_pattern(h.value, pattern)
    })
}

impl ProtocolParser for Http11Parser {
    fn detect_request(&self, buffer: &[u8]) -> Option<Detected> {
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut req = httparse::Request::new(&mut headers);

        // Generation calls are POST; GET/DELETE on the same paths read or delete stored objects.
        if req.parse(buffer).is_ok()
            && req.method == Some("POST")
            && let Some(path) = req.path
        {
            let host_header = req
                .headers
                .iter()
                .find(|h| h.name.eq_ignore_ascii_case("Host"))
                .map(|h| String::from_utf8_lossy(h.value).to_string())
                .unwrap_or_default();

            // Host+path matches a configured provider; with shape detection on, fall back to a
            // path-only match so an LLM call to a host no entry lists is still tracked.
            let by_host = PROVIDER_REGISTRY.find_provider(&host_header, path);
            let matched = super::matched_by(by_host);
            let provider = by_host.or_else(|| {
                detect_by_shape()
                    .then(|| PROVIDER_REGISTRY.find_provider_by_path(path))
                    .flatten()
            });
            if let Some(provider) = provider {
                // The path is logged and the query can carry a credential (Gemini `?key=`).
                return Some(Detected {
                    path: path.split_once('?').map_or(path, |(p, _)| p).to_string(),
                    record_only: super::record_only(provider),
                    matched,
                });
            }
        }
        None
    }

    fn parse_response(&self, buffer: &[u8]) -> Option<UsageInfo> {
        self.parse_response_from(buffer, &mut ResponseProgress::default())
    }

    fn parse_response_from(
        &self,
        buffer: &[u8],
        progress: &mut ResponseProgress,
    ) -> Option<UsageInfo> {
        let head = final_head(buffer)?;
        let body = head.body;
        let is_chunked = head.framing == Framing::Chunked;
        let is_encoded = encoding::is_encoded(head.headers());

        // SSE events can straddle chunk boundaries, so they are read only after dechunking.
        let ResponseProgress {
            chunks,
            end,
            sse,
            events,
            background,
            rescanned,
            framed_read,
        } = progress;
        let feed_sse = head.is_sse && !is_encoded;
        let feed_events = head.is_eventstream && !is_encoded;
        chunks.advance(body, is_chunked, |data| {
            if feed_sse {
                sse.feed(data);
            } else if feed_events {
                events.feed(data);
            }
        });
        // CRC-checked messages cannot be found again in raw bytes once the chunk framing broke.
        if feed_events {
            return events.usage();
        }

        // Where the incremental walk saw the body end, no whole-body pass is needed to know it.
        let framed_end = match head.framing {
            Framing::Length(len) => body.len() >= len,
            Framing::Chunked => !chunks.raw && chunks.walk.state() == ChunkState::Ended,
            Framing::UntilClose => false,
        };
        let framed_end = framed_end && !std::mem::replace(framed_read, true);
        // A close-delimited body has no end to wait for, so it is decoded as it stands.
        let mut ended = || head.framing == Framing::UntilClose || head.framing.ended(body, end);

        if feed_sse {
            // A truncated read desyncs the chunk framing; once the stream has ended, fall back to raw lines.
            let usage = sse.usage().or_else(|| {
                if is_chunked && ended() && may_rescan(rescanned, body.len(), framed_end) {
                    parse_sse_body(body)
                } else {
                    None
                }
            });
            return stream_end(usage, background);
        }

        // Decoding is not incremental, so wait for the framed end.
        if is_encoded && !ended() {
            return None;
        }
        // Dechunking and decoding read the whole body again; a plain body is only parsed once it may be whole.
        let whole_pass = is_chunked || is_encoded;
        let may_read = if whole_pass {
            may_rescan(rescanned, body.len(), framed_end)
        } else {
            framed_end || *rescanned <= RESCAN_BUDGET
        };
        if !may_read {
            return None;
        }

        let dechunked = if is_chunked {
            byte_utils::decode_chunked_body(body)
        } else {
            std::borrow::Cow::Borrowed(body)
        };
        let mut decoded = 0;
        let decompressed = encoding::decode_counted(dechunked, head.headers(), &mut decoded);
        if !framed_end {
            *rescanned += decoded;
        }
        let decompressed = decompressed?;

        if head.is_sse {
            return stream_end(parse_sse_body(&decompressed), background);
        }
        if head.is_eventstream {
            return parse_event_stream_body(&decompressed);
        }

        let trimmed = byte_utils::trim_trailing_whitespace(&decompressed);
        let blank = trimmed.iter().take_while(|b| b.is_ascii_whitespace());
        let blank = blank.count();
        // The next read goes through the same blanks again.
        *rescanned += blank + decompressed.len() - trimmed.len();

        // Streamed JSON arrays (Gemini streamGenerateContent without alt=sse): usage is in the last
        // element, read the same way as past the buffer limit.
        let is_json_array = trimmed.get(blank) == Some(&b'[');
        let close = if is_json_array { b']' } else { b'}' };
        if trimmed.last() != Some(&close)
            || !whole_pass && !may_rescan(rescanned, body.len(), framed_end)
        {
            return None;
        }
        if is_json_array {
            return super::json_ends::array_tail_usage(trimmed);
        }

        let s = String::from_utf8_lossy(trimmed);
        let start = s.find('{')?;
        let json_body = &s[start..];

        parse_response_json(json_body, background)
    }
}

/// Responses streams carry usage only in their terminal event, so a stream with usage has ended.
fn stream_end(
    usage: Option<UsageInfo>,
    background: &mut Option<BackgroundState>,
) -> Option<UsageInfo> {
    if usage.is_some() {
        *background = Some(BackgroundState::Ended);
    }
    usage
}

/// Chunk rules for `ChunkedEnd`: RFC 9112 extensions and trailers, CRLF after data checked.
const ENDED_RULES: ChunkRules = ChunkRules {
    extensions: true,
    utf8_line: false,
    data_crlf: true,
    // A chunk the response buffer can never hold is a garbled size line, not one still arriving.
    max_size: MAX_RESPONSE_BUFFER_SIZE,
    bare_lf_breaks: false,
    max_line: ChunkRules::LONG_LINE,
};

fn content_length(headers: &[httparse::Header]) -> Option<usize> {
    headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case("Content-Length"))
        .and_then(|h| std::str::from_utf8(h.value).ok())
        .and_then(|v| v.trim().parse::<usize>().ok())
}

#[cfg(test)]
mod tests;
