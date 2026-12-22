//! Claude Managed Agents sessions: the running usage totals a session reports in its create response and
//! its event stream (`GET /v1/sessions/{id}/events/stream`), read without keeping the stream's body.

use serde_json::Value;

use honeybeepf_llm_core::types::MAX_MODEL_LEN;

use super::encoding::SseDecoder;
use super::h1::{self, Framing};
use super::json;
use super::json_ends::BodyWalk;
use super::registry::PROVIDER_REGISTRY;
use crate::probes::builtin::llm::agent_sessions::Totals;

/// Longest session id taken; real ones are about 30 bytes.
const MAX_ID_LEN: usize = 64;
/// Longest event line kept; usage and model events are a few KB, a longer line is skipped unread.
const MAX_LINE: usize = 1024 * 1024;
/// The path that creates a session; every session call shares it, so the configured provider decides the host.
const SESSIONS: &str = "/v1/sessions";

/// What one event-stream line says about its session.
#[derive(Debug, PartialEq)]
pub enum SessionEvent {
    /// `session.usage`: the session's running totals.
    Usage(Totals),
    /// `session.updated` with the agent's model.
    Model(Box<str>),
    /// A line dropped unread; whether it was a report cannot be known.
    Dropped(Dropped),
}

/// Why an event-stream line was dropped unread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dropped {
    /// Bytes were lost in it or just before it.
    Gap,
    /// It passed MAX_LINE.
    LineTooLong,
    /// The rest of the stream is given up (coded past lost bytes, or over the HTTP/2 buffer budget); counted once.
    StreamStopped,
}

impl Dropped {
    /// The `reason` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gap => "gap",
            Self::LineTooLong => "line_too_long",
            Self::StreamStopped => "stream_stopped",
        }
    }
}

/// The session event an SSE line carries, if it is one the totals need.
pub fn stream_event(line: &[u8]) -> Option<SessionEvent> {
    let data = line.strip_prefix(b"data:")?;
    // Most lines are messages and tool calls: skip them before parsing.
    if !(contains(data, b"\"session.usage\"") || contains(data, b"\"session.updated\"")) {
        return None;
    }
    let event = json::parse(data, json::EVENT_LIMIT)?;
    match event.get("type")?.as_str()? {
        "session.usage" => Totals::from_usage(event.get("usage")?).map(SessionEvent::Usage),
        "session.updated" => agent_model(&event).map(SessionEvent::Model),
        _ => None,
    }
}

fn contains(data: &[u8], pattern: &[u8]) -> bool {
    honeybeepf_llm_core::byte_utils::contains_pattern(data, pattern)
}

/// The model of a session or `session.updated` event's agent: an id, or a config naming one.
fn agent_model(session: &Value) -> Option<Box<str>> {
    let model = session.pointer("/agent/model")?;
    let id = model
        .as_str()
        .or_else(|| model.get("id").and_then(Value::as_str))?;
    (!id.is_empty() && id.len() <= MAX_MODEL_LEN).then(|| id.into())
}

fn session_id(id: &str) -> Option<Box<str>> {
    let valid = !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    valid.then(|| id.into())
}

/// Method, path without its query, and Host of a request head.
fn request_line(buffer: &[u8]) -> Option<(String, String, String)> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut req = httparse::Request::new(&mut headers);
    req.parse(buffer).ok()?;
    let path = req.path?;
    let host = req
        .headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case("Host"))
        .map(|h| String::from_utf8_lossy(h.value).into_owned())?;
    let path = path.split_once('?').map_or(path, |(p, _)| p);
    Some((req.method?.to_owned(), path.to_owned(), host))
}

/// Whether the configured Managed Agents provider lists `host`.
fn sessions_host(host: &str) -> bool {
    PROVIDER_REGISTRY
        .find_provider(host, SESSIONS)
        .is_some_and(|p| p.record_only)
}

/// The session whose event stream this request opens, on a host the Managed Agents provider lists.
pub fn stream_request(buffer: &[u8]) -> Option<Box<str>> {
    let (method, path, host) = request_line(buffer)?;
    (method == "GET").then(|| stream_session(&host, &path))?
}

/// The session whose event stream a GET of `path` (query stripped) on `host` opens.
pub fn stream_session(host: &str, path: &str) -> Option<Box<str>> {
    let id = path
        .strip_prefix("/v1/sessions/")?
        .strip_suffix("/events/stream")?;
    sessions_host(host).then(|| session_id(id))?
}

/// A session this node saw created: its id, its agent's model and the totals it started with.
pub struct Created {
    pub id: Box<str>,
    pub model: Option<Box<str>>,
    pub totals: Totals,
}

/// The session a whole `POST /v1/sessions` exchange created, from its 2xx response body.
pub fn created(request: &[u8], response: &[u8]) -> Option<Created> {
    let (method, path, _) = request_line(request)?;
    if method != "POST" || !creates_session(&path) {
        return None;
    }
    let (status, body) = h1::whole_body(response)?;
    if !(200..300).contains(&status) {
        return None;
    }
    created_body(&body)
}

/// Whether a request path creates a session.
pub fn creates_session(path: &str) -> bool {
    path == SESSIONS
}

/// The session a create call's 2xx response body names.
pub fn created_body(body: &[u8]) -> Option<Created> {
    let session = json::parse(body, json::BODY_LIMIT)?;
    if session.get("type").and_then(Value::as_str) != Some("session") {
        return None;
    }
    Some(Created {
        id: session_id(session.get("id")?.as_str()?)?,
        model: agent_model(&session),
        totals: session
            .get("usage")
            .and_then(Totals::from_usage)
            .unwrap_or_default(),
    })
}

/// How the start of an event-stream response reads.
pub enum Start {
    /// The response head has not all arrived.
    Waiting,
    /// Nothing more to read: not an event stream (an error answer), or its body already ended.
    Done,
    Events(EventStream),
}

/// A session's event stream, read line by line as it passes; the body is not kept.
pub struct EventStream {
    /// The body framing while every byte was seen; None once a capture gap left only raw lines.
    walk: Option<BodyWalk>,
    decoder: Option<SseDecoder>,
    /// Bytes of a line not ended yet.
    line: Vec<u8>,
    /// The line in progress passed MAX_LINE, so it is dropped up to its end.
    skipping: bool,
}

impl EventStream {
    /// Takes over the buffered start of a response, reading the events in it.
    pub fn start(buffer: &[u8], on_event: &mut impl FnMut(SessionEvent)) -> Start {
        let (framing, body, decoder) = if let Some((framing, body)) = h1::plain_sse_body(buffer) {
            (framing, body, None)
        } else if let Some((framing, body, coding)) = h1::encoded_sse_body(buffer) {
            let Some(decoder) = SseDecoder::new_for(&coding) else {
                return Start::Done;
            };
            (framing, body, Some(decoder))
        } else if h1::Http11Parser::response_status(buffer).is_some() {
            return Start::Done;
        } else {
            return Start::Waiting;
        };
        let length = match framing {
            Framing::Length(len) => Some(len),
            Framing::Chunked => None,
            Framing::UntilClose => Some(usize::MAX),
        };
        let mut stream = Self {
            walk: Some(BodyWalk::new(length)),
            decoder,
            line: Vec::new(),
            skipping: false,
        };
        if stream.feed(body, on_event) {
            Start::Events(stream)
        } else {
            Start::Done
        }
    }

    /// An HTTP/2 response body, which the DATA frames carry unframed; None for a coding it cannot undo.
    pub fn h2_body(coding: &[u8]) -> Option<Self> {
        let decoder = match coding {
            [] => None,
            coding => Some(SseDecoder::new_for(coding)?),
        };
        Some(Self {
            walk: Some(BodyWalk::new(Some(usize::MAX))),
            decoder,
            line: Vec::new(),
            skipping: false,
        })
    }

    /// Bytes held for a line not ended yet.
    pub fn partial_len(&self) -> usize {
        self.line.len()
    }

    /// Reads the next body bytes; false when the body has ended or cannot be read on.
    pub fn feed(&mut self, data: &[u8], on_event: &mut impl FnMut(SessionEvent)) -> bool {
        let Self {
            walk,
            decoder,
            line,
            skipping,
        } = self;
        let mut lines = |bytes: &[u8]| split_lines(line, skipping, bytes, on_event);
        let Some(walk) = walk else {
            lines(data);
            return true;
        };
        let followed = walk.feed(data, &mut |body| match decoder {
            Some(dec) => dec.push(body, &mut |decoded| {
                lines(decoded);
                true
            }),
            None => lines(body),
        });
        followed && !walk.ended() && decoder.as_ref().is_none_or(SseDecoder::healthy)
    }

    /// Bytes were lost: the framing cannot be followed past the gap, so later bytes are read as raw lines,
    /// where a chunk-size line is skipped like any line that is not an event. A coded body stops here.
    pub fn lost_bytes(&mut self, on_event: &mut impl FnMut(SessionEvent)) -> bool {
        // A line already being skipped was counted when the skip began.
        if self.decoder.is_some() {
            on_event(SessionEvent::Dropped(Dropped::StreamStopped));
        } else if !self.skipping {
            on_event(SessionEvent::Dropped(Dropped::Gap));
        }
        self.walk = None;
        self.line.clear();
        self.skipping = true;
        self.decoder.is_none()
    }
}

/// Hand each line `bytes` completes to `on_event`, keeping the unfinished rest in `line`.
fn split_lines(
    line: &mut Vec<u8>,
    skipping: &mut bool,
    mut bytes: &[u8],
    on_event: &mut impl FnMut(SessionEvent),
) {
    while let Some(end) = bytes.iter().position(|&b| b == b'\n') {
        if !*skipping {
            if line.len() + end <= MAX_LINE {
                line.extend_from_slice(&bytes[..end]);
                if let Some(event) = stream_event(line.trim_ascii()) {
                    on_event(event);
                }
            } else {
                on_event(SessionEvent::Dropped(Dropped::LineTooLong));
            }
        }
        line.clear();
        *skipping = false;
        bytes = &bytes[end + 1..];
    }
    if *skipping {
        return;
    }
    if line.len() + bytes.len() > MAX_LINE {
        line.clear();
        *skipping = true;
        on_event(SessionEvent::Dropped(Dropped::LineTooLong));
    } else {
        line.extend_from_slice(bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUEST: &[u8] = b"POST /v1/sessions HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n{}";

    fn chunked(body: &str, size: usize) -> String {
        let mut framed = String::new();
        for c in body.as_bytes().chunks(size) {
            let c = std::str::from_utf8(c).expect("ascii");
            framed.push_str(&format!("{:x}\r\n{c}\r\n", c.len()));
        }
        framed + "0\r\n\r\n"
    }

    #[test]
    fn a_create_response_names_the_session_its_model_and_totals() {
        let body = r#"{"id":"sesn_9","type":"session","status":"idle","agent":{"model":{"id":"claude-opus-5-5"}},"usage":{"input_tokens":0,"list_cost":{"amount":"0","currency":"USD"}}}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{}",
            chunked(body, 50)
        );
        let created = created(REQUEST, response.as_bytes()).expect("created");
        assert_eq!(&*created.id, "sesn_9");
        assert_eq!(created.model.as_deref(), Some("claude-opus-5-5"));
        assert_ne!(created.totals, Totals::default());

        // A model given as a bare id.
        let bare = body.replace(r#"{"id":"claude-opus-5-5"}"#, r#""claude-haiku-5-5""#);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{bare}",
            bare.len()
        );
        let created = super::created(REQUEST, response.as_bytes()).expect("created");
        assert_eq!(created.model.as_deref(), Some("claude-haiku-5-5"));
    }

    #[test]
    fn only_a_whole_2xx_answer_to_the_create_path_is_a_created_session() {
        let body = r#"{"id":"sesn_9","type":"session"}"#;
        let ok = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        assert!(created(REQUEST, ok.as_bytes()).is_some());
        let events =
            b"POST /v1/sessions/sesn_9/events HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n{}";
        assert!(created(events, ok.as_bytes()).is_none());
        let denied = ok.replacen("200 OK", "403 Forbidden", 1);
        assert!(created(REQUEST, denied.as_bytes()).is_none());
        assert!(created(REQUEST, &ok.as_bytes()[..ok.len() - 3]).is_none());
        let other = ok.replace("\"session\"", "\"thread_\"");
        assert!(created(REQUEST, other.as_bytes()).is_none());
        let bad_id = ok.replace("sesn_9", "sesn/9");
        assert!(created(REQUEST, bad_id.as_bytes()).is_none());
    }
}

#[cfg(test)]
mod stream_tests;
