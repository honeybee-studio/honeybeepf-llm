//! One HTTP/2 connection: frames demultiplexed into streams, each direction's HPACK table its own.

use crate::telemetry::MatchedBy;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use honeybeepf_llm_core::h2::frame::{Frame, FrameReader, PREFACE};
use honeybeepf_llm_core::h2::hpack::{Decoder, Text};
use honeybeepf_llm_core::types::{LlmDirection, UsageInfo};

use super::super::agent_session::{Created, SessionEvent, stream_session};
use super::super::body::{BackgroundState, is_response_id};
use super::super::registry::{PROVIDER_REGISTRY, detect_by_shape, unlisted_llm_path};
use super::super::{CutUsage, is_error_status};
use super::stream::{Decoded, H2Stream};
use crate::probes::builtin::llm::processor::{H2Gap, UnparsedReason};

/// Streams tracked at once; a connection rarely runs many in parallel (SETTINGS_MAX_CONCURRENT_STREAMS ~100).
const MAX_STREAMS: usize = 128;
/// Body bytes buffered across a connection's streams; past it, further DATA is dropped so that
/// many large responses on one connection cannot each reach the per-stream cap.
const CONN_BUFFER_CAP: usize = 32 * 1024 * 1024;
/// A stream whose response began but then saw no frame for this long on a still-live connection is dropped
/// and counted, so a stalled response frees its buffered bytes instead of being held forever. A stream still
/// awaiting its first response byte is left alone (a slow time-to-first-byte is not an abandoned stream).
const STREAM_IDLE: Duration = Duration::from_mins(5);
/// A mid-join connection's streams are guesses (no request matched them), so its total buffering is held far
/// below `CONN_BUFFER_CAP`; a non-LLM join (internal gRPC, …) must not be able to pile up per connection.
const MIDJOIN_CONN_CAP: usize = 1024 * 1024;
/// Speculative mid-join bytes buffered across every connection on the node, so many non-LLM joins at once
/// (e.g. right after the agent restarts) cannot add up to gigabytes.
const MIDJOIN_NODE_CAP: usize = 64 * 1024 * 1024;
/// Bytes currently buffered by mid-join connections node-wide; each connection reconciles its share per feed.
static MIDJOIN_NODE_BYTES: AtomicUsize = AtomicUsize::new(0);

/// What feeding a connection produced, for the processor to log and record.
pub(crate) enum H2Event {
    Detected {
        path: String,
    },
    Recorded {
        usage: Box<UsageInfo>,
        start: Instant,
        /// The response's `:status`, if its headers were read.
        status: Option<u16>,
        /// The connection was joined mid-stream, so this call's host is unknown and it is lower-confidence.
        midjoin: bool,
        /// Matched by its request path alone (shape detection, host unlisted).
        matched: MatchedBy,
    },
    /// A Responses create made with `"background": true` returned queued; its usage arrives in a later poll,
    /// so the call is kept under `id` until then.
    Deferred {
        id: Box<str>,
        start: Instant,
        matched: MatchedBy,
    },
    /// A poll (`GET <responses path>/{id}`) of a background call ended; its result settles the kept call.
    Poll {
        id: Box<str>,
        usage: Option<Box<UsageInfo>>,
        background: Option<BackgroundState>,
    },
    /// A tracked stream ended without usage (reset, connection going away, idle, or over a cap).
    Unparsed {
        reason: UnparsedReason,
        matched: MatchedBy,
        /// The usage the response had reported before it was cut.
        so_far: Option<Box<UsageInfo>>,
    },
    /// A Managed Agents session event stream reported the session's totals or its agent's model.
    Session {
        session: Box<str>,
        event: SessionEvent,
    },
    /// A Managed Agents session create answered: the session's totals start from what it names.
    SessionCreated(Box<Created>),
    /// A call to this host looks like an LLM call by this path pattern, but no provider lists the host.
    Unlisted(Box<str>, &'static str),
    /// A direction re-anchored its frame reader after a capture gap.
    Resynced,
}

/// A frame reader and the HPACK table of one direction's encoder.
struct Dir {
    reader: FrameReader,
    decoder: Decoder,
}

/// The per-connection HTTP/2 state hung on a `(pid, SSL*)` processor, dropped with it on SSL_free.
pub(crate) struct H2Conn {
    client: Dir,
    server: Dir,
    streams: BTreeMap<u32, H2Stream>,
    /// Body bytes buffered across all streams, capped at `CONN_BUFFER_CAP`.
    buffered: usize,
    /// Joined mid-stream or a request head was lost: the client's HPACK table is unknown, so requests cannot
    /// be matched; any response stream is tracked and its usage read from DATA, with the host unknown.
    midjoin: bool,
    /// The newest request's stream id.
    last_request: u32,
    /// Whole client frames were lost since the newest request, perhaps another request's head among them.
    frames_lost: bool,
}

impl H2Conn {
    pub(crate) fn new() -> Self {
        Self {
            client: Dir {
                reader: FrameReader::client(),
                decoder: Decoder::new(),
            },
            server: Dir {
                reader: FrameReader::server(),
                decoder: Decoder::new(),
            },
            streams: BTreeMap::new(),
            buffered: 0,
            midjoin: false,
            last_request: 0,
            frames_lost: false,
        }
    }

    /// A connection joined after its preface: neither direction expects a preface, and the first feed of
    /// each (marked lost by the processor) re-anchors it and forgets its HPACK table.
    pub(crate) fn new_midjoin() -> Self {
        let mut conn = Self::new();
        conn.client.reader = FrameReader::server();
        conn.midjoin = true;
        conn
    }

    /// Take note of a client gap the next client write will act on, since an answer may come before it.
    pub(crate) fn note_client_gap(&mut self, gap: H2Gap) {
        self.frames_lost |= matches!(gap, H2Gap::Skip(n) if !self.client.reader.holds_gap(n));
    }

    /// Read one direction's bytes, emitting an event as each matched stream is detected and finished.
    pub(crate) fn feed(
        &mut self,
        direction: LlmDirection,
        data: &[u8],
        gap: H2Gap,
        mut on: impl FnMut(H2Event),
    ) {
        let Self {
            client,
            server,
            streams,
            buffered,
            midjoin,
            last_request,
            frames_lost,
        } = self;
        let request = direction == LlmDirection::Write;
        // Disjoint borrows: the reader walks frames while the callback holds the decoder, the stream map and
        // the other direction's reader.
        let (Dir { reader, decoder }, other) = if request {
            (client, server)
        } else {
            (server, client)
        };
        // A gap whose exact size fits inside the current DATA frame is skipped, keeping framing and the HPACK
        // table; so is the rest of a client write that lost whole frames, since the next write starts a frame
        // (Node sends a prompt's DATA frames in one write). Anything else re-anchors and forgets the table.
        let resync = match gap {
            H2Gap::None => false,
            H2Gap::Skip(n) if reader.skip_gap(n) => false,
            H2Gap::Skip(_) if request && reader.skip_to_head(data, *last_request + 2) => {
                *frames_lost = true;
                false
            }
            H2Gap::Skip(_) | H2Gap::Resync => true,
        };
        if resync {
            reader.resync();
            decoder.forget();
            on(H2Event::Resynced);
            // A forgotten client table can no longer match requests, so from here the connection tracks
            // responses speculatively (host unknown), as a mid-stream join does.
            if request && !*midjoin {
                *midjoin = true;
                // Bytes already held join the node-wide count, since ending their streams subtracts them.
                MIDJOIN_NODE_BYTES.fetch_add(*buffered, Ordering::Relaxed);
            }
        }
        let joined = *midjoin;
        // A normal connection buffers up to the full budget; a mid-join one is held to a small per-connection
        // cap and the node-wide speculative budget, so unmatched (possibly non-LLM) joins cannot pile up.
        let before = *buffered;
        let cap = if joined {
            let node_room =
                MIDJOIN_NODE_CAP.saturating_sub(MIDJOIN_NODE_BYTES.load(Ordering::Relaxed));
            MIDJOIN_CONN_CAP.min(before.saturating_add(node_room))
        } else {
            CONN_BUFFER_CAP
        };
        // The stream a client gap cut is not known, and a body with a hole could name a wrong model, so every
        // body ends before the gap.
        if request && gap != H2Gap::None {
            for s in streams.values_mut() {
                *buffered = buffered.saturating_add_signed(s.end_request());
            }
        }
        // The stream a server gap cut is not known, so every session stream drops its unfinished line rather
        // than join the bytes around the gap into a wrong report.
        if !request && gap != H2Gap::None {
            for s in streams.values_mut() {
                *buffered = buffered.saturating_add_signed(s.lost_bytes());
                let events = s.take_session_events();
                if let Some(session) = s.session() {
                    for event in events {
                        let session = session.into();
                        on(H2Event::Session { session, event });
                    }
                }
            }
        }
        let mut decoded = Decoded::default();
        reader.read(data, |frame| {
            // A client that takes larger frames (Go sends 1 MiB) gets server DATA frames past 16 KB.
            if let Frame::MaxFrameSize { size } = frame {
                other.reader.set_max_frame_size(size);
                return;
            }
            // The lost head may have changed the client's table, so its later indexes cannot be trusted.
            if shows_lost_head(&frame, request, last_request, frames_lost) {
                let table = if request {
                    &mut *decoder
                } else {
                    &mut other.decoder
                };
                table.forget();
                *midjoin = true;
            }
            on_frame(
                frame,
                request,
                *midjoin,
                cap,
                decoder,
                streams,
                buffered,
                &mut decoded,
                &mut on,
            );
        });
        // A live connection's traffic is the only clock here, so drop idle streams as it flows.
        if !streams.is_empty() {
            sweep_idle(streams, buffered, Instant::now(), &mut decoded, &mut on);
        }
        if *midjoin {
            // A connection that became mid-join in this read had no share in the node-wide count.
            reconcile_node_bytes(if joined { before } else { 0 }, *buffered);
        }
    }

    #[cfg(test)]
    fn open_streams(&self) -> usize {
        self.open_calls().count()
    }

    /// The event of each detected call whose stream is still open when the connection closes.
    pub(crate) fn open_calls(&self) -> impl Iterator<Item = H2Event> {
        let mut decoded = Decoded::default();
        self.streams
            .values()
            .filter(|s| s.counts_unparsed())
            .map(move |s| cut_short(s, UnparsedReason::ConnectionClosed, &mut decoded))
    }

    /// Whether a detected call still waits for the first byte of its answer's body.
    pub(crate) fn awaits_answer(&self) -> bool {
        let waits = |s: &H2Stream| !s.started() && s.counts_unparsed();
        self.streams.values().any(waits)
    }

    /// Body bytes held across all streams.
    pub(crate) fn held(&self) -> usize {
        self.buffered
    }

    /// Whether a session event stream is open, which waits between turns like a WebSocket.
    pub(crate) fn has_session_stream(&self) -> bool {
        self.streams.values().any(H2Stream::reads_session)
    }
}

impl Drop for H2Conn {
    fn drop(&mut self) {
        // Return this mid-join connection's share of the node-wide speculative budget.
        if self.midjoin && self.buffered > 0 {
            MIDJOIN_NODE_BYTES.fetch_sub(self.buffered, Ordering::Relaxed);
        }
    }
}

/// Whether `frame` shows that a request head was among lost client frames: its stream was opened unseen.
fn shows_lost_head(
    frame: &Frame<'_>,
    request: bool,
    last_request: &mut u32,
    frames_lost: &mut bool,
) -> bool {
    let (stream, opens) = match *frame {
        Frame::Headers { stream, .. } => (stream, request && stream > *last_request),
        Frame::Data { stream, .. } => (stream, false),
        _ => return false,
    };
    // Clients number their requests 1, 3, 5, …, so a new one is expected at the next odd id.
    let expected = if opens {
        *last_request + 2
    } else {
        *last_request
    };
    let lost = *frames_lost && stream > expected;
    if opens {
        *last_request = stream;
    }
    *frames_lost &= !(opens || lost);
    lost
}

/// Apply a mid-join connection's net buffering change over one feed to the node-wide total.
fn reconcile_node_bytes(before: usize, after: usize) {
    if after > before {
        MIDJOIN_NODE_BYTES.fetch_add(after - before, Ordering::Relaxed);
    } else if before > after {
        MIDJOIN_NODE_BYTES.fetch_sub(before - after, Ordering::Relaxed);
    }
}

/// Whether a first DATA chunk could begin a usage JSON object or an SSE body, so a mid-join stream is worth
/// tracking. Length-prefixed binary (gRPC), gzip and anything else is abandoned without buffering.
fn looks_recordable(data: &[u8]) -> bool {
    let start = data
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map_or(&[][..], |i| &data[i..]);
    start.first() == Some(&b'{') || start.starts_with(b"data:") || start.starts_with(b"event:")
}

#[allow(clippy::too_many_arguments)]
fn on_frame(
    frame: Frame<'_>,
    request: bool,
    midjoin: bool,
    cap: usize,
    decoder: &mut Decoder,
    streams: &mut BTreeMap<u32, H2Stream>,
    buffered: &mut usize,
    decoded: &mut Decoded,
    on: &mut impl FnMut(H2Event),
) {
    match frame {
        // Decode the request block (to keep the client table in sync) and track it only when it matched a
        // provider, so non-LLM streams never take a map slot.
        Frame::Headers { stream, block } if request => {
            if let Some(matched) = match_request(decoder, block)
                && !streams.contains_key(&stream)
                && streams.len() < MAX_STREAMS
            {
                let (path, s) = match matched {
                    Matched::Create {
                        path,
                        record_only,
                        matched,
                    } => {
                        let s = H2Stream::open_for(Instant::now(), record_only, matched, &path);
                        (path, s)
                    }
                    Matched::Unlisted(host, llm) => return on(H2Event::Unlisted(host, llm)),
                    Matched::Poll { path, id } => (path, H2Stream::open_poll(Instant::now(), id)),
                    Matched::Session { path, id } => {
                        (path, H2Stream::open_session(Instant::now(), id))
                    }
                };
                streams.insert(stream, s);
                on(H2Event::Detected { path });
            }
        }
        // A response block of a tracked stream picks how its body is read; others are only decoded, to keep
        // the table in sync. A block after DATA is trailers and `response_headers` leaves the body as is.
        Frame::Headers { stream, block } => {
            if streams.contains_key(&stream) {
                let (status, content_type, coding) = collect_response(decoder, block);
                if let Some(s) = streams.get_mut(&stream) {
                    s.response_headers(status, content_type.as_deref(), &coding);
                }
            } else {
                let _ = decoder.decode(block, |_| {});
            }
        }
        // The block's table updates were not decoded, so later indexes in this direction would be wrong.
        Frame::HeadersTooLarge { stream } => {
            decoder.forget();
            if let Some(s) = streams.get(&stream) {
                *buffered = buffered.saturating_sub(s.held());
            }
            streams.remove(&stream);
        }
        // Feed every stream; `cap` bounds buffered bodies. On a mid-stream join the request HEADERS were
        // missed, so a response is tracked on its first DATA (host unknown) only when that DATA could be a
        // usage JSON or SSE body — framed binary (gRPC, gzip) is abandoned at once (`looks_recordable`).
        Frame::Data { stream, data } if !request => {
            if midjoin
                && !streams.contains_key(&stream)
                && streams.len() < MAX_STREAMS
                && looks_recordable(data)
            {
                streams.insert(stream, H2Stream::open_speculative(Instant::now()));
            }
            if let Some(s) = streams.get_mut(&stream) {
                let room = cap.saturating_sub(*buffered);
                *buffered = buffered.saturating_add_signed(s.data(data, room));
                let events = s.take_session_events();
                if let Some(session) = s.session() {
                    for event in events {
                        let session = session.into();
                        on(H2Event::Session { session, event });
                    }
                }
            }
        }
        Frame::StreamEnd { stream } if !request => {
            if let Some(s) = streams.remove(&stream) {
                *buffered = buffered.saturating_sub(s.held());
                end_stream(s, decoded, on);
            }
        }
        // A server RST_STREAM rejects the request, so the stream ended with no usage. A client RST on its
        // own stream is often routine cleanup after the response (undici does this), so it is left alone;
        // a real client abort is then caught by the idle sweep or at close. No sweep ends a session stream.
        Frame::Reset { stream }
            if !request || streams.get(&stream).is_some_and(|s| s.session().is_some()) =>
        {
            drop_stream(stream, streams, buffered, decoded, on);
        }
        // Only the server's GOAWAY bounds our client-initiated streams (a client GOAWAY's last-stream-id
        // names server-pushed streams, which we never track). Streams above it are abandoned; the rest may
        // still finish.
        Frame::Goaway { last_stream } if !request => {
            let gone: Vec<u32> = streams
                .range(last_stream + 1..)
                .map(|(id, _)| *id)
                .collect();
            for stream in gone {
                drop_stream(stream, streams, buffered, decoded, on);
            }
        }
        // The client's own DATA, END_STREAM and RST_STREAM only feed, end or cut the body that may name the model.
        Frame::Data { stream, data } => {
            if let Some(s) = streams.get_mut(&stream) {
                let room = cap.saturating_sub(*buffered);
                *buffered = buffered.saturating_add_signed(s.request_data(data, room));
            }
        }
        Frame::StreamEnd { stream } | Frame::Reset { stream } => {
            if let Some(s) = streams.get_mut(&stream) {
                *buffered = buffered.saturating_add_signed(s.end_request());
            }
        }
        // `Frame` is non-exhaustive.
        _ => {}
    }
}

/// Turn a finished stream into the event the processor records. A speculative stream (host unknown) keeps
/// its old handling; a matched stream routes a background create's `queued` result to `Deferred` and a poll
/// to `Poll`, so its usage settles against the node-wide background-calls map. A session create also names
/// the session it starts, before being counted as record-only.
fn end_stream(s: H2Stream, decoded: &mut Decoded, on: &mut impl FnMut(H2Event)) {
    // A session event stream reported its totals as they came; its end is not a call.
    if s.session().is_some() {
        return;
    }
    if let Some(reason) = s.record_only() {
        if let Some(created) = s.created_session(decoded) {
            on(H2Event::SessionCreated(Box::new(created)));
        }
        // Counted at its end; the usage is never read (a running session total, or misleading fields).
        on(cut_short(&s, reason, decoded));
        return;
    }
    let (over, speculative, start, matched, status) = (
        s.over_limit(),
        s.speculative(),
        s.start(),
        s.matched(),
        s.status(),
    );
    let (success, errored) = (s.is_success(), s.errored());
    let poll = s.poll().map(Box::<str>::from);
    let counts = s.counts_unparsed();
    let (mut usage, background) = s.finish_named(decoded);
    // An error with no `error` key (Bedrock, a proxy's page) is a failed call like one with it.
    if usage.is_none()
        && !speculative
        && poll.is_none()
        && matched != MatchedBy::Shape
        && status.is_some_and(is_error_status)
    {
        usage = Some(s.failed_usage());
    }
    if speculative {
        if let Some(usage) = usage {
            on(H2Event::Recorded {
                usage: Box::new(usage),
                start,
                status,
                midjoin: true,
                matched: MatchedBy::Unknown,
            });
        } else if !counts {
            // No LLM key in the body: another JSON API on the joined connection, not a missed call.
        } else if over {
            on(cut_short(&s, UnparsedReason::ResponseTooLarge, decoded));
        } else {
            // A response tracked without its request (lost headers or a mid-join) that carried no usage
            // but an LLM key: count it, since it was an LLM call we could not identify.
            on(cut_short(&s, UnparsedReason::HeadersLost, decoded));
        }
        return;
    }
    if let Some(id) = poll {
        on(H2Event::Poll {
            id,
            usage: usage.map(Box::new),
            background,
        });
    } else if let Some(usage) = usage {
        on(H2Event::Recorded {
            usage: Box::new(usage),
            start,
            status,
            midjoin: false,
            matched,
        });
    } else if over {
        on(cut_short(&s, UnparsedReason::ResponseTooLarge, decoded));
    } else if let Some(BackgroundState::Running(id)) = background {
        on(H2Event::Deferred { id, start, matched });
    } else if errored {
        // The stream ended on a provider `event: error` frame (a 200 whose SSE aborted), told apart
        // from a usage-absent completion and from capture loss.
        on(cut_short(&s, UnparsedReason::StreamError, decoded));
    } else if success {
        // A matched 2xx call whose completed stream carried no usage (an embedding with none, or a chunk
        // missed), apart from the capture-loss and too-large reasons.
        on(cut_short(&s, UnparsedReason::UsageAbsent, decoded));
    }
}

/// The event for a stream that ended before its usage was recorded: a call like any other once its last event
/// was read, else counted under `reason` with what its response had reported by then.
fn cut_short(s: &H2Stream, reason: UnparsedReason, decoded: &mut Decoded) -> H2Event {
    match reason.is_cut().then(|| s.cut_usage(decoded)).flatten() {
        Some(CutUsage { usage, ended: true }) => H2Event::Recorded {
            usage: Box::new(usage),
            // The answer ended with its last frame; the cut may come minutes later.
            start: s.start() + s.last().elapsed(),
            status: s.status(),
            midjoin: s.speculative(),
            matched: s.matched(),
        },
        cut => H2Event::Unparsed {
            reason,
            matched: s.matched(),
            so_far: cut.map(|c| Box::new(c.usage)),
        },
    }
}

/// Drop every stream whose response began but then stalled since before `now - STREAM_IDLE`, counting each
/// as closed. A stream still awaiting its first response byte is kept, so a slow call is not lost, and so is a
/// session event stream being read, silent between turns; the connection's own idle sweep bounds it.
fn sweep_idle(
    streams: &mut BTreeMap<u32, H2Stream>,
    buffered: &mut usize,
    now: Instant,
    decoded: &mut Decoded,
    on: &mut impl FnMut(H2Event),
) {
    streams.retain(|_, s| {
        let keep = !s.started() || s.reads_session() || now.duration_since(s.last()) < STREAM_IDLE;
        if !keep {
            *buffered = buffered.saturating_sub(s.held());
            if s.counts_unparsed() {
                on(cut_short(s, UnparsedReason::ConnectionClosed, decoded));
            }
        }
        keep
    });
}

/// Drop a tracked stream that ended before its usage was read, returning its bytes to the budget and
/// counting the call as closed. An untracked stream (never a provider POST) is ignored.
fn drop_stream(
    stream: u32,
    streams: &mut BTreeMap<u32, H2Stream>,
    buffered: &mut usize,
    decoded: &mut Decoded,
    on: &mut impl FnMut(H2Event),
) {
    if let Some(s) = streams.remove(&stream) {
        *buffered = buffered.saturating_sub(s.held());
        if s.counts_unparsed() {
            on(cut_short(&s, UnparsedReason::ConnectionClosed, decoded));
        }
    }
}

/// What a request HEADERS block is, for the stream map.
enum Matched {
    /// A POST a provider serves: a generation call, or a Responses create. `record_only` names the reason
    /// a call is counted under at its end without reading its usage.
    Create {
        path: String,
        record_only: Option<UnparsedReason>,
        matched: MatchedBy,
    },
    /// A `GET <responses path>/{id}` poll of a background Responses call.
    Poll { path: String, id: Box<str> },
    /// A `GET /v1/sessions/{id}/events/stream` of a Managed Agents session.
    Session { path: String, id: Box<str> },
    /// A POST to an LLM path on a host no provider lists: reported, not tracked.
    Unlisted(Box<str>, &'static str),
}

/// Decode a request header block (keeping the HPACK table in sync) and classify it: a provider POST, a GET
/// poll of a background Responses id, or a GET of a session event stream. A block that failed to decode
/// stays unmatched: its fields are unreliable (hpack.rs).
fn match_request(decoder: &mut Decoder, block: &[u8]) -> Option<Matched> {
    let mut method: Option<Vec<u8>> = None;
    let mut authority: Option<Vec<u8>> = None;
    let mut path: Option<Vec<u8>> = None;
    let decoded = decoder.decode(block, |field| {
        let (Text::Known(name), Text::Known(value)) = (field.name, field.value) else {
            return;
        };
        // The first of each is kept: a block repeating one indexed field must not copy it each time.
        let slot = match name {
            b":method" => &mut method,
            b":authority" => &mut authority,
            b":path" => &mut path,
            _ => return,
        };
        if slot.is_none() {
            *slot = Some(value.to_vec());
        }
    });
    if decoded.is_err() {
        return None;
    }
    let authority = std::str::from_utf8(authority.as_deref()?).ok()?;
    let path = std::str::from_utf8(path.as_deref()?).ok()?;
    let base = path.split_once('?').map_or(path, |(p, _)| p);
    match method.as_deref() {
        // With shape detection on, a POST to a host no entry lists is still matched by its path alone.
        Some(b"POST") => {
            let by_host = PROVIDER_REGISTRY.find_provider(authority, path);
            let matched = super::super::matched_by(by_host);
            by_host
                .or_else(|| {
                    detect_by_shape()
                        .then(|| PROVIDER_REGISTRY.find_provider_by_path(path))
                        .flatten()
                })
                .map(|p| Matched::Create {
                    path: base.to_string(),
                    record_only: super::super::record_only(p),
                    matched,
                })
                .or_else(|| {
                    let pattern = unlisted_llm_path(authority, path)?;
                    Some(Matched::Unlisted(authority.into(), pattern))
                })
        }
        Some(b"GET") => {
            let path = || base.to_string();
            if let Some(id) = responses_poll_id(authority, base) {
                Some(Matched::Poll { path: path(), id })
            } else {
                stream_session(authority, base).map(|id| Matched::Session { path: path(), id })
            }
        }
        _ => None,
    }
}

/// The background Responses id in `GET <provider responses path>/{id}` (query already stripped), or None.
/// Restricted to a `/responses` parent so a stored-completion or message retrieval is not taken for a poll.
fn responses_poll_id(authority: &str, base: &str) -> Option<Box<str>> {
    let (parent, id) = base.rsplit_once('/')?;
    (parent.ends_with("/responses")
        && is_response_id(id)
        && PROVIDER_REGISTRY.find_provider(authority, parent).is_some())
    .then(|| id.into())
}

/// Decode a response header block (keeping the table in sync) and return its content type and the content
/// codings joined with commas, which pick how the body is read.
fn collect_response(
    decoder: &mut Decoder,
    block: &[u8],
) -> (Option<u16>, Option<Vec<u8>>, Vec<u8>) {
    // A real content coding is a short token list; `encoding::decode` takes at most four codings anyway.
    const MAX_CODING: usize = 256;
    let mut status = None;
    let mut content_type = None;
    let mut coding = Vec::new();
    let decoded = decoder.decode(block, |field| {
        let (Text::Known(name), Text::Known(value)) = (field.name, field.value) else {
            return;
        };
        if name == b":status" {
            status = std::str::from_utf8(value).ok().and_then(|s| s.parse().ok());
        } else if name == b"content-type" && content_type.is_none() {
            content_type = Some(value.to_vec());
        } else if name == b"content-encoding" && coding.len() < MAX_CODING {
            if !coding.is_empty() {
                coding.push(b',');
            }
            coding.extend_from_slice(value);
        }
    });
    // A block that failed to decode left unreliable fields (hpack.rs); the table is already forgotten.
    if decoded.is_err() {
        return (None, None, Vec::new());
    }
    (status, content_type, coding)
}

/// Whether the bytes begin the client connection preface, so the connection is HTTP/2. The whole preface
/// is required, so a one-byte `P` write cannot be mistaken for it (it could start `POST`).
pub(crate) fn starts_preface(data: &[u8]) -> bool {
    data.starts_with(&PREFACE[..])
}

#[cfg(test)]
mod tests;
