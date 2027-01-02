//! One HTTP/2 stream matched to a provider: its response body read for usage, by content type.

use crate::telemetry::MatchedBy;
use std::borrow::Cow;
use std::time::Instant;

use honeybeepf_llm_core::byte_utils::contains_pattern;
use honeybeepf_llm_core::types::UsageInfo;

use super::super::agent_session::{
    Created, Dropped, EventStream, SessionEvent, created_body, creates_session,
};
use super::super::body::{BackgroundState, parse_response_json};
use super::super::eventstream::{EventStreamCursor, parse_event_stream_body};
use super::super::h1::Framing as H1Framing;
use super::super::json_ends::{Ends, array_tail_usage};
use super::super::sse::{SseCursor, parse_sse_body};
use super::super::sse_stream::SseStream;
use super::super::{CutUsage, encoding, request_model};
use crate::probes::builtin::llm::processor::{MAX_RESPONSE_BUFFER_SIZE, UnparsedReason};

/// Keys every provider's response body carries (OpenAI, Anthropic, Gemini, Bedrock), usage or not. A speculative
/// stream without one is some other JSON API (the Kubernetes API on a joined connection), not a missed LLM call.
const LLM_KEYS: [&[u8]; 6] = [
    b"\"model\"",
    b"\"modelVersion\"",
    b"\"choices\"",
    b"\"candidates\"",
    b"\"stop_reason\"",
    b"\"stopReason\"",
];
/// Bytes of the previous DATA kept so a key split across frames is still found.
const KEY_TAIL: usize = 15;
/// The most of a request body kept to read the model it names; of a longer one only this start is read.
pub(super) const REQUEST_BODY_CAP: usize = 4096;

/// How a stream's response body is read, chosen from its content type and coding.
enum Body {
    /// Unencoded SSE, read event by event so a long stream is not kept (reuses the HTTP/1.1 cursor).
    Streaming(SseCursor),
    /// Unencoded AWS event stream (Bedrock's streaming APIs), read message by message the same way.
    Events(EventStreamCursor),
    /// Everything else: gathered to the response's end, then parsed. `coding` empty means no content
    /// coding; `framing` says how the decoded bytes are parsed.
    Buffered {
        coding: Vec<u8>,
        framing: Framing,
        buf: Vec<u8>,
        too_large: bool,
    },
    /// Unencoded JSON past the buffer limit: only its first and last bytes kept, usage read at the end.
    Ends(Ends),
    /// A Managed Agents session event stream, read line by line; it has no usage of its own.
    Session(Box<EventStream>),
}

/// How a buffered body's bytes are parsed once decoded.
#[derive(Clone, Copy, PartialEq)]
enum Framing {
    Json,
    Sse,
    Events,
}

impl Body {
    fn plain_json() -> Self {
        Body::Buffered {
            coding: Vec::new(),
            framing: Framing::Json,
            buf: Vec::new(),
            too_large: false,
        }
    }

    /// A body given up for passing a memory cap; it holds nothing and records nothing.
    fn dropped() -> Self {
        Body::Buffered {
            coding: Vec::new(),
            framing: Framing::Json,
            buf: Vec::new(),
            too_large: true,
        }
    }
}

pub(super) struct H2Stream {
    /// The request head's time, so latency is measured to the response's END_STREAM.
    start: Instant,
    /// The last frame this stream saw, so the connection can drop one left idle.
    last: Instant,
    body: Body,
    /// Response DATA has begun, so a later HEADERS block is trailers and must not reset the body.
    got_data: bool,
    /// Tracked without a matched request (mid-join or lost request headers), so its host is unknown.
    speculative: bool,
    /// A speculative stream's body showed an LLM key, so ending without usage counts as unparsed.
    llm_keys: bool,
    /// The last `KEY_TAIL` bytes of a speculative stream's DATA, until `llm_keys` is set.
    key_tail: Vec<u8>,
    /// The response `:status`, read from the first HEADERS block; a 2xx with no usage is usage_absent.
    status: Option<u16>,
    /// A record-only provider: counted under this reason at its end, its usage never read.
    record_only: Option<UnparsedReason>,
    /// Matched by its request path alone (shape detection, host unlisted).
    matched: MatchedBy,
    /// The background Responses id this stream polls (`GET <responses path>/{id}`), if it is a poll.
    poll: Option<Box<str>>,
    /// The model the request's path (Bedrock) or body names, for a response that names none.
    request_model: Option<String>,
    /// The request body so far, while the model may have to come from it; None once it ended or was given up.
    request_body: Option<Vec<u8>>,
    /// The Managed Agents session whose event stream this is.
    session: Option<Box<str>>,
    /// Session events read from the last DATA, for the connection to hand on.
    session_events: Vec<SessionEvent>,
    /// A Managed Agents session create, whose answer starts the session's totals.
    creates_session: bool,
}

impl H2Stream {
    /// A stream matched to a provider by its request headers.
    pub(super) fn open(start: Instant, record_only: Option<UnparsedReason>) -> Self {
        Self {
            start,
            last: start,
            body: Body::plain_json(),
            got_data: false,
            speculative: false,
            llm_keys: false,
            key_tail: Vec::new(),
            status: None,
            record_only,
            matched: MatchedBy::Unknown,
            poll: None,
            request_model: None,
            request_body: None,
            session: None,
            session_events: Vec::new(),
            creates_session: false,
        }
    }

    /// A stream tracked on its response alone, its request headers never matched; the host is unknown.
    pub(super) fn open_speculative(start: Instant) -> Self {
        Self {
            speculative: true,
            ..Self::open(start, None)
        }
    }

    /// A matched stream whose request path may name the model; if it does not, the body is read for one.
    pub(super) fn open_for(
        start: Instant,
        record_only: Option<UnparsedReason>,
        matched: MatchedBy,
        path: &str,
    ) -> Self {
        let request_model = request_model::from_path(path);
        Self {
            request_body: (request_model.is_none() && record_only.is_none()).then(Vec::new),
            request_model,
            matched,
            creates_session: record_only == Some(UnparsedReason::AgentSession)
                && creates_session(path),
            ..Self::open(start, record_only)
        }
    }

    /// Takes request DATA until the body is over or reaches `REQUEST_BODY_CAP`, then reads the model it names.
    /// Without `room` on the connection nothing is kept. Returns the change in held bytes.
    pub(super) fn request_data(&mut self, bytes: &[u8], room: usize) -> isize {
        let Some(body) = &mut self.request_body else {
            return 0;
        };
        let before = body.capacity();
        if before == 0 && room < REQUEST_BODY_CAP {
            self.request_body = None;
            return 0;
        }
        let left = REQUEST_BODY_CAP - body.len();
        // Allocated once at its full size, so growing never takes more than is counted.
        body.reserve_exact(left);
        body.extend_from_slice(&bytes[..bytes.len().min(left)]);
        let grown = body.capacity() as isize - before as isize;
        if bytes.len() < left {
            return grown;
        }
        grown + self.end_request()
    }

    /// No more of the request body is kept: reads the model named so far and frees it. Returns the change in
    /// held bytes.
    pub(super) fn end_request(&mut self) -> isize {
        let Some(body) = self.request_body.take() else {
            return 0;
        };
        self.request_model = request_model::from_body(&body);
        -(body.capacity() as isize)
    }

    /// Whether the stream was matched by its request path alone.
    pub(super) fn matched(&self) -> MatchedBy {
        self.matched
    }

    /// The response's `:status`, if its headers were read.
    pub(super) fn status(&self) -> Option<u16> {
        self.status
    }

    /// The reason the stream's end is counted under without reading usage, if its provider is record-only.
    pub(super) fn record_only(&self) -> Option<UnparsedReason> {
        self.record_only
    }

    /// A GET poll of a background Responses call; its result settles the call kept under `id`.
    pub(super) fn open_poll(start: Instant, id: Box<str>) -> Self {
        Self {
            poll: Some(id),
            ..Self::open(start, None)
        }
    }

    /// A session's event stream; each usage report on it is handed on as it arrives. Nothing is kept
    /// until its response headers pick the reader, so DATA whose headers were lost is not buffered.
    pub(super) fn open_session(start: Instant, id: Box<str>) -> Self {
        Self {
            session: Some(id),
            body: Body::dropped(),
            ..Self::open(start, None)
        }
    }

    /// The session whose event stream this is, if it is one.
    pub(super) fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// Whether this is a session event stream still being read, which waits between turns.
    pub(super) fn reads_session(&self) -> bool {
        matches!(self.body, Body::Session(_))
    }

    /// Bytes of the response were lost: a session stream drops the line they may have cut (a coded one
    /// cannot go on). Returns the change in held bytes.
    pub(super) fn lost_bytes(&mut self) -> isize {
        let Body::Session(events) = &mut self.body else {
            return 0;
        };
        let before = events.partial_len() as isize;
        if !events.lost_bytes(&mut |e| self.session_events.push(e)) {
            self.body = Body::dropped();
        }
        -before
    }

    /// Session events the last DATA completed.
    pub(super) fn take_session_events(&mut self) -> Vec<SessionEvent> {
        std::mem::take(&mut self.session_events)
    }

    pub(super) fn start(&self) -> Instant {
        self.start
    }

    /// Whether ending without usage is an unparsed LLM call: always for a matched stream, and for a
    /// speculative one only once its body showed an LLM key. A session event stream is not a call.
    pub(super) fn counts_unparsed(&self) -> bool {
        self.session.is_none() && (!self.speculative || self.llm_keys)
    }

    /// Look for an LLM key in a speculative stream's DATA, across the frame boundary too.
    fn note_keys(&mut self, bytes: &[u8]) {
        let head = &bytes[..bytes.len().min(KEY_TAIL)];
        let seam = [self.key_tail.as_slice(), head].concat();
        self.llm_keys = LLM_KEYS
            .iter()
            .any(|k| contains_pattern(&seam, k) || contains_pattern(bytes, k));
        let keep = bytes.len().min(KEY_TAIL);
        self.key_tail = [self.key_tail.as_slice(), &bytes[bytes.len() - keep..]].concat();
        let excess = self.key_tail.len().saturating_sub(KEY_TAIL);
        self.key_tail.drain(..excess);
        if self.llm_keys {
            self.key_tail = Vec::new();
        }
    }

    /// Whether this stream was tracked speculatively (no matched request), so its host is unknown.
    pub(super) fn speculative(&self) -> bool {
        self.speculative
    }

    /// The background Responses id this stream polls, if it is a poll of one.
    pub(super) fn poll(&self) -> Option<&str> {
        self.poll.as_deref()
    }

    pub(super) fn last(&self) -> Instant {
        self.last
    }

    /// Whether any response DATA has arrived, so an idle sweep can tell a stalled response from a slow start.
    pub(super) fn started(&self) -> bool {
        self.got_data
    }

    /// Whether the response status is 2xx, so a stream that ended with no usage is the provider
    /// omitting it rather than an error; an unseen status (None) is not counted as success.
    pub(super) fn is_success(&self) -> bool {
        matches!(self.status, Some(s) if (200..300).contains(&s))
    }

    /// Whether the response SSE stream ended on a provider error event, so its end counts as a stream
    /// error rather than a usage-absent 2xx. Only the unencoded streaming cursor sees it live; an
    /// encoded SSE body is parsed whole at the end, where its usage is read instead.
    pub(super) fn errored(&self) -> bool {
        matches!(&self.body, Body::Streaming(cursor) if cursor.errored())
    }

    /// Whether the body passed a memory cap, so an end with no usage counts as a too-large response.
    pub(super) fn over_limit(&self) -> bool {
        matches!(
            &self.body,
            Body::Buffered {
                too_large: true,
                ..
            } | Body::Ends(_)
        )
    }

    /// Request and response body bytes this stream holds, returned to the connection budget when it ends.
    pub(super) fn held(&self) -> usize {
        self.response_held() + self.request_body.as_ref().map_or(0, Vec::capacity)
    }

    fn response_held(&self) -> usize {
        match &self.body {
            Body::Buffered { buf, .. } => buf.len(),
            Body::Ends(ends) => ends.held(),
            Body::Streaming(cursor) => cursor.held(),
            Body::Events(cursor) => cursor.held(),
            Body::Session(events) => events.partial_len(),
        }
    }

    /// Pick how to read the body from the response's content type and coding. A HEADERS block after DATA
    /// is trailers (the frame reader cannot tell it apart), so it is ignored rather than resetting the body.
    pub(super) fn response_headers(
        &mut self,
        status: Option<u16>,
        content_type: Option<&[u8]>,
        coding: &[u8],
    ) {
        self.last = Instant::now();
        if self.got_data {
            return;
        }
        self.status = status;
        let is = |pattern: &[u8]| content_type.is_some_and(|c| contains_pattern(c, pattern));
        if self.session.is_some() {
            // An error answer has no events, and a coding the decoder lacks cannot be read.
            let events = (self.is_success() && is(b"text/event-stream"))
                .then(|| EventStream::h2_body(coding))
                .flatten();
            self.body = events.map_or_else(Body::dropped, |e| Body::Session(Box::new(e)));
            return;
        }
        let framing = if is(b"text/event-stream") {
            Framing::Sse
        } else if is(b"application/vnd.amazon.eventstream") {
            Framing::Events
        } else {
            Framing::Json
        };
        self.body = match framing {
            _ if !coding.is_empty() => Body::Buffered {
                coding: coding.to_vec(),
                framing,
                buf: Vec::new(),
                too_large: false,
            },
            Framing::Sse => Body::Streaming(SseCursor::default()),
            Framing::Events => Body::Events(EventStreamCursor::default()),
            Framing::Json => Body::plain_json(),
        };
    }

    /// Takes response DATA. `room` is the connection's remaining buffered-byte budget; the returned change
    /// in held bytes keeps that budget. SSE is read as it streams, so only an unfinished line and the usage
    /// read so far count against it; plain JSON past the budget or the buffer limit keeps only its ends.
    pub(super) fn data(&mut self, bytes: &[u8], room: usize) -> isize {
        self.last = Instant::now();
        self.got_data = true;
        if self.speculative && !self.llm_keys {
            self.note_keys(bytes);
        }
        match &mut self.body {
            Body::Streaming(cursor) => {
                let before = cursor.held();
                cursor.feed(bytes);
                self.held_after_feed(before, room)
            }
            Body::Events(cursor) => {
                let before = cursor.held();
                cursor.feed(bytes);
                self.held_after_feed(before, room)
            }
            Body::Session(events) => {
                let before = events.partial_len();
                if !events.feed(bytes, &mut |e| self.session_events.push(e)) {
                    self.body = Body::dropped();
                    return -(before as isize);
                }
                self.held_after_feed(before, room)
            }
            Body::Ends(ends) => {
                let before = ends.held();
                ends.keep(bytes);
                if ends.held().saturating_sub(before) <= room {
                    return ends.held() as isize - before as isize;
                }
                self.body = Body::dropped();
                -(before as isize)
            }
            Body::Buffered {
                coding,
                framing,
                buf,
                too_large,
            } => {
                if *too_large {
                    return 0;
                }
                if bytes.len() > room || buf.len() + bytes.len() > MAX_RESPONSE_BUFFER_SIZE {
                    let freed = buf.len() as isize;
                    if coding.is_empty() && *framing == Framing::Json {
                        let mut ends = Ends::new();
                        ends.keep(buf);
                        ends.keep(bytes);
                        if ends.read_kind() && ends.held() <= room.saturating_add(buf.len()) {
                            let held = ends.held() as isize;
                            self.body = Body::Ends(ends);
                            return held - freed;
                        }
                    }
                    (*too_large, *buf) = (true, Vec::new());
                    return -freed;
                }
                buf.extend_from_slice(bytes);
                bytes.len() as isize
            }
        }
    }

    /// The change in held bytes after a streaming cursor read a DATA frame; one that outgrows the buffer limit
    /// or the connection's budget drops the body.
    fn held_after_feed(&mut self, before: usize, room: usize) -> isize {
        let after = self.response_held();
        if after <= MAX_RESPONSE_BUFFER_SIZE && after.saturating_sub(before) <= room {
            return after as isize - before as isize;
        }
        if matches!(self.body, Body::Session(_)) {
            self.session_events
                .push(SessionEvent::Dropped(Dropped::StreamStopped));
        }
        self.body = Body::dropped();
        -(before as isize)
    }

    /// The usage once the response has ended, with where a background Responses call stands (a create's
    /// `queued`, or `Ended` once a result arrives). A JSON array carries usage in its last element; any other
    /// body that is not a JSON object (bad coding, a body given up for a cap) records nothing.
    /// The usage with the request's model when the response named none.
    pub(super) fn finish_named(
        &self,
        decoded: &mut Decoded,
    ) -> (Option<UsageInfo>, Option<BackgroundState>) {
        let (mut usage, background) = self.finish(decoded);
        if let Some(u) = usage.as_mut()
            && u.model.is_none()
        {
            u.model.clone_from(&self.request_model);
        }
        (usage, background)
    }

    /// What the response had reported when its stream was cut. A poll's usage belongs to another call, and
    /// a record-only call's is never read.
    pub(super) fn cut_usage(&self, decoded: &mut Decoded) -> Option<CutUsage> {
        if self.poll.is_some() || self.record_only.is_some() {
            return None;
        }
        let mut cut = match &self.body {
            Body::Streaming(cursor) => cursor.cut_usage(),
            Body::Events(cursor) => cursor.cut_usage(),
            Body::Buffered {
                coding,
                framing: Framing::Sse,
                buf,
                ..
            } => decoded.within_limit(|spent| {
                SseStream::cut_usage_of(H1Framing::UntilClose, coding, buf, spent)
            }),
            _ => None,
        }?;
        if cut.usage.model.is_none() {
            cut.usage.model.clone_from(&self.request_model);
        }
        Some(cut)
    }

    /// A failed call's empty usage, with the request's model.
    pub(super) fn failed_usage(&self) -> UsageInfo {
        UsageInfo {
            model: self.request_model.clone(),
            ..UsageInfo::default()
        }
    }

    pub(super) fn finish(
        &self,
        decoded: &mut Decoded,
    ) -> (Option<UsageInfo>, Option<BackgroundState>) {
        match &self.body {
            Body::Streaming(cursor) => sse_result(cursor.usage()),
            Body::Events(cursor) => (cursor.usage(), None),
            Body::Ends(ends) => (ends.usage(), None),
            Body::Session(_) => (None, None),
            Body::Buffered {
                coding,
                framing,
                buf,
                too_large,
            } => {
                if *too_large {
                    return (None, None);
                }
                let Some(body) = decoded.body(coding, buf) else {
                    return (None, None);
                };
                match framing {
                    Framing::Sse => return sse_result(parse_sse_body(&body)),
                    Framing::Events => return (parse_event_stream_body(&body), None),
                    Framing::Json => {}
                }
                let text = String::from_utf8_lossy(&body);
                let json = text.trim_start();
                if json.starts_with('[') {
                    return (array_tail_usage(json.as_bytes()), None);
                }
                if !json.starts_with('{') {
                    return (None, None);
                }
                let mut background = None;
                let usage = parse_response_json(json, &mut background);
                (usage, background)
            }
        }
    }

    /// The session a create call's whole 2xx JSON answer names.
    pub(super) fn created_session(&self, decoded: &mut Decoded) -> Option<Created> {
        if !(self.creates_session && self.is_success()) {
            return None;
        }
        let Body::Buffered {
            coding,
            framing: Framing::Json,
            buf,
            too_large: false,
        } = &self.body
        else {
            return None;
        };
        created_body(&decoded.body(coding, buf)?)
    }
}

/// Bytes decoded for the streams that ended in one read, or with their connection. Once they come to the limit of
/// one whole body no further one is decoded, so that many streams ending together do not hold up the reader.
#[derive(Default)]
pub(super) struct Decoded(usize);

impl Decoded {
    fn within_limit<T>(&mut self, decode: impl FnOnce(&mut usize) -> Option<T>) -> Option<T> {
        (self.0 < MAX_RESPONSE_BUFFER_SIZE)
            .then(|| decode(&mut self.0))
            .flatten()
    }

    /// A buffered body with its content coding undone; None if it cannot be.
    fn body<'a>(&mut self, coding: &[u8], buf: &'a [u8]) -> Option<Cow<'a, [u8]>> {
        if coding.is_empty() {
            return Some(Cow::Borrowed(buf));
        }
        let headers = [httparse::Header {
            name: "content-encoding",
            value: coding,
        }];
        self.within_limit(|spent| encoding::decode_counted(Cow::Borrowed(buf), &headers, spent))
    }
}

/// A streamed Responses poll carries its result only in the terminal event, so a stream that produced
/// usage has ended (mirrors h1 `stream_end`).
fn sse_result(usage: Option<UsageInfo>) -> (Option<UsageInfo>, Option<BackgroundState>) {
    let background = usage.as_ref().map(|_| BackgroundState::Ended);
    (usage, background)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::super::super::test_support::gemini_array;
    use super::*;

    const SSE: &[u8] = b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
        data: {\"model\":\"gpt-4o\",\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":4}}\n\n\
        data: [DONE]\n\n";
    const JSON: &[u8] =
        b"{\"model\":\"gpt-4o\",\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":4}}";
    /// Most bytes a body past the buffer limit keeps: 64 KB of head and up to twice 64 KB of tail.
    const ENDS_MAX: usize = 3 * 64 * 1024;

    fn usage(content_type: Option<&[u8]>, coding: &[u8], body: &[u8]) -> Option<(u64, u64)> {
        let mut s = H2Stream::open(Instant::now(), None);
        s.response_headers(Some(200), content_type, coding);
        s.data(body, usize::MAX);
        s.finish(&mut Decoded::default())
            .0
            .map(|u| (u.prompt_tokens, u.completion_tokens))
    }

    /// Bedrock's ConverseStream over HTTP/2: AWS event stream messages split across DATA frames at any byte,
    /// usage in the last `metadata` event. Read as it streams, and also when the body is gzip-encoded.
    #[test]
    fn an_aws_event_stream_is_read_over_http2() {
        use super::super::super::test_support::es_event;
        let body = [
            es_event("messageStart", r#"{"p":"abc","role":"assistant"}"#),
            es_event("contentBlockDelta", r#"{"contentBlockIndex":0,"delta":{"text":"hi"},"p":"abcd"}"#),
            es_event("messageStop", r#"{"p":"ab","stopReason":"end_turn"}"#),
            es_event("metadata", r#"{"metrics":{"latencyMs":42},"usage":{"inputTokens":30,"outputTokens":9,"totalTokens":39}}"#),
        ]
        .concat();
        let content_type = Some(&b"application/vnd.amazon.eventstream"[..]);
        let mut s = H2Stream::open(Instant::now(), None);
        s.response_headers(Some(200), content_type, b"");
        for frame in body.chunks(7) {
            s.data(frame, usize::MAX);
        }
        assert!((1..4096).contains(&s.held()), "only the usage is held");
        assert_eq!(
            s.finish(&mut Decoded::default())
                .0
                .map(|u| (u.prompt_tokens, u.completion_tokens)),
            Some((30, 9))
        );

        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&body).expect("gzip");
        let gzipped = gz.finish().expect("gzip");
        assert_eq!(usage(content_type, b"gzip", &gzipped), Some((30, 9)));
    }

    /// An SSE line not yet ended is held, so it counts against the connection's budget; one outgrowing it
    /// gives up the stream and frees what it held, instead of every stream holding up to the buffer limit.
    #[test]
    fn an_unended_sse_line_counts_against_the_connection_budget() {
        let mut s = H2Stream::open(Instant::now(), None);
        s.response_headers(Some(200), Some(b"text/event-stream"), b"");
        let line = vec![b'x'; 1000];
        assert_eq!(s.data(&line, 4096), 1000);
        assert_eq!(s.held(), 1000);
        assert_eq!(
            s.data(&line, 500),
            -1000,
            "past the room, the stream is given up"
        );
        assert_eq!((s.held(), s.data(SSE, usize::MAX)), (0, 0));
        assert_eq!(s.finish(&mut Decoded::default()).0, None);

        // A line that ends frees what it held.
        let mut s = H2Stream::open(Instant::now(), None);
        s.response_headers(Some(200), Some(b"text/event-stream"), b"");
        assert_eq!(s.data(b"data: {\"a\":", 4096), 11);
        assert_eq!(s.data(b"1}\n\n", 4096), -11);
    }

    /// The usage a stream reported is kept until its end, so it counts against the connection's budget as well.
    #[test]
    fn the_usage_read_so_far_counts_against_the_connection_budget() {
        const START: &[u8] = b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-test\",\"usage\":{\"input_tokens\":25,\"output_tokens\":1}}}\n\n";
        let fed = |room: usize| {
            let mut s = H2Stream::open(Instant::now(), None);
            s.response_headers(Some(200), Some(b"text/event-stream"), b"");
            let change = s.data(START, room);
            assert_eq!(change, s.held() as isize);
            let usage = s.cut_usage(&mut Decoded::default());
            (s.held(), usage.map(|cut| cut.usage.prompt_tokens))
        };
        let (held, usage) = fed(usize::MAX);
        assert!((1..4096).contains(&held), "{held}");
        assert_eq!(usage, Some(25));
        assert_eq!(fed(held), (held, Some(25)));
        assert_eq!(fed(held - 1), (0, None));
    }

    #[test]
    fn bedrock_path_names_the_model_of_a_converse_response() {
        let converse = br#"{"output":{"message":{"role":"assistant","content":[{"text":"hi"}]}},"stopReason":"end_turn","usage":{"inputTokens":12,"outputTokens":3,"totalTokens":15}}"#;
        let mut s = H2Stream::open_for(
            Instant::now(),
            None,
            MatchedBy::Host("bedrock"),
            "/model/amazon.nova-pro-v1%3A0/converse",
        );
        s.response_headers(Some(200), Some(b"application/json"), b"");
        s.data(converse, usize::MAX);
        let usage = s.finish_named(&mut Decoded::default()).0.expect("usage");
        assert_eq!(usage.model.as_deref(), Some("amazon.nova-pro-v1:0"));
        assert_eq!((usage.prompt_tokens, usage.completion_tokens), (12, 3));
    }

    /// A plain JSON object of about `size` bytes: `model` first, a long text, then usage last.
    fn big_json(size: usize) -> Vec<u8> {
        format!(
            r#"{{"model":"gpt-4o","output":"{}","usage":{{"prompt_tokens":11,"completion_tokens":4}}}}"#,
            "x".repeat(size)
        )
        .into_bytes()
    }

    /// Feeds `body` in 16 KB DATA frames under a connection budget of `cap`, as the connection does.
    /// Returns the usage, whether the body passed a cap, and the bytes held once the body ended.
    fn follow(coding: &[u8], body: &[u8], cap: usize) -> (Option<(u64, u64)>, bool, usize) {
        let mut s = H2Stream::open(Instant::now(), None);
        s.response_headers(Some(200), Some(b"application/json"), coding);
        let mut buffered = 0usize;
        for frame in body.chunks(16 * 1024) {
            buffered = buffered.saturating_add_signed(s.data(frame, cap - buffered));
            assert!(buffered <= cap);
            assert_eq!(buffered, s.held());
        }
        let usage = s
            .finish(&mut Decoded::default())
            .0
            .map(|u| (u.prompt_tokens, u.completion_tokens));
        (usage, s.over_limit(), s.held())
    }

    #[test]
    fn plain_sse_is_read_as_events() {
        assert_eq!(usage(Some(b"text/event-stream"), b"", SSE), Some((11, 4)));
    }

    #[test]
    fn gzip_body_is_decoded_then_parsed() {
        let gz = |data: &[u8]| {
            let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            enc.write_all(data).expect("gzip");
            enc.finish().expect("gzip")
        };
        assert_eq!(
            usage(Some(b"application/json"), b"gzip", &gz(JSON)),
            Some((11, 4))
        );
        // Same coding, SSE content type: the decoded bytes go to the SSE parser.
        assert_eq!(
            usage(Some(b"text/event-stream"), b"gzip", &gz(SSE)),
            Some((11, 4))
        );
    }

    #[test]
    fn plain_json_records_but_a_bad_coding_or_sse_bytes_as_json_do_not() {
        assert_eq!(usage(Some(b"application/json"), b"", JSON), Some((11, 4)));
        // An SSE body seen without the event-stream content type is not a JSON object.
        assert_eq!(usage(Some(b"application/json"), b"", SSE), None);
        // An unknown content coding cannot be decoded.
        assert_eq!(usage(Some(b"application/json"), b"br", JSON), None);
    }

    #[test]
    fn a_later_headers_block_does_not_reset_the_body() {
        // Trailers (HEADERS after DATA): the body kind and buffer must survive so usage is still read.
        let mut s = H2Stream::open(Instant::now(), None);
        s.response_headers(Some(200), Some(b"application/json"), b"");
        s.data(JSON, usize::MAX);
        s.response_headers(None, None, b"");
        assert_eq!(
            s.finish(&mut Decoded::default())
                .0
                .map(|u| (u.prompt_tokens, u.completion_tokens)),
            Some((11, 4))
        );
    }

    #[test]
    fn an_sse_line_without_a_newline_is_bounded() {
        let mut s = H2Stream::open(Instant::now(), None);
        s.response_headers(Some(200), Some(b"text/event-stream"), b"");
        let chunk = vec![b'a'; 16 * 1024];
        for _ in 0..(MAX_RESPONSE_BUFFER_SIZE / chunk.len() + 2) {
            s.data(&chunk, usize::MAX);
        }
        // The cursor was dropped once its unfinished line passed the cap, so it holds nothing.
        assert_eq!(s.held(), 0);
        assert_eq!(s.finish(&mut Decoded::default()).0, None);
    }

    #[test]
    fn a_queued_background_create_reports_running_with_no_usage() {
        let body = br#"{"id":"resp_bg1","status":"queued","background":true}"#;
        let mut s = H2Stream::open(Instant::now(), None);
        s.response_headers(Some(200), Some(b"application/json"), b"");
        s.data(body, usize::MAX);
        let (usage, bg) = s.finish(&mut Decoded::default());
        assert!(usage.is_none());
        assert!(matches!(bg, Some(BackgroundState::Running(id)) if &*id == "resp_bg1"));
    }

    #[test]
    fn plain_json_past_the_buffer_limit_keeps_only_its_ends() {
        let cap = 32 << 20;
        for body in [big_json(20 << 20), gemini_array(20 << 20).into_bytes()] {
            let (usage, over, held) = follow(b"", &body, cap);
            assert_eq!(usage, Some((11, 4)));
            assert!(over);
            assert!(held <= ENDS_MAX, "{held}");
        }
    }

    #[test]
    fn a_json_array_under_the_limit_records_its_last_element() {
        let (usage, over, _) = follow(b"", gemini_array(64 * 1024).as_bytes(), 32 << 20);
        assert_eq!((usage, over), (Some((11, 4)), false));
    }

    #[test]
    fn ends_stay_within_the_connection_budget() {
        // A mid-join connection's 1 MB budget has room for the ends, so a 2 MB body is still read.
        assert_eq!(follow(b"", &big_json(2 << 20), 1 << 20).0, Some((11, 4)));
        // A budget too small for the ends gives the body up, as before.
        assert_eq!(follow(b"", &big_json(2 << 20), 100 * 1024), (None, true, 0));
    }

    #[test]
    fn an_encoded_body_past_the_limit_is_still_given_up() {
        // A coded body is decoded only whole, so its ends alone cannot be read.
        let body = vec![b'a'; MAX_RESPONSE_BUFFER_SIZE + 1];
        assert_eq!(follow(b"gzip", &body, 32 << 20), (None, true, 0));
    }
}
