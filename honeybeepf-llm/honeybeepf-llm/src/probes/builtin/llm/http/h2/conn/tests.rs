#![cfg(test)]

use super::super::super::set_detect_by_shape;
use super::super::stream::REQUEST_BODY_CAP;
use super::*;
use crate::probes::builtin::llm::agent_sessions::Totals;
use crate::probes::builtin::llm::http::agent_session::Dropped;
use crate::probes::builtin::llm::processor::MAX_RESPONSE_BUFFER_SIZE;

const JSON: &[u8] =
    b"{\"model\":\"gpt-4o\",\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":4}}";

/// A session event stream body: a model update and two usage reports.
const SESSION_EVENTS: &[u8] =
    b"data: {\"type\":\"session.updated\",\"agent\":{\"model\":\"claude-opus-5-5\"}}\n\n\
    data: {\"type\":\"session.usage\",\"usage\":{\"input_tokens\":100}}\r\n\r\n\
    data: {\"type\":\"session.usage\",\"usage\":{\"input_tokens\":250}}\n\n";

/// A header field as a literal without indexing, new name, not Huffman-coded (names/values < 127 B).
fn lit(name: &[u8], value: &[u8]) -> Vec<u8> {
    let mut out = vec![0x00, name.len() as u8];
    out.extend_from_slice(name);
    out.push(value.len() as u8);
    out.extend_from_slice(value);
    out
}

#[test]
fn preface_needs_the_whole_marker() {
    assert!(starts_preface(PREFACE));
    assert!(!starts_preface(b"P"));
    assert!(!starts_preface(b"POST / HTTP/1.1\r\n"));
}

/// A POST a provider serves is a create; a GET of a background Responses id is a poll; everything else
/// (non-provider host, a stored-object GET) takes no map slot.
#[test]
fn match_request_detects_provider_posts_and_responses_polls() {
    let block = |method: &[u8], authority: &str, path: &str| {
        [
            lit(b":method", method),
            lit(b":authority", authority.as_bytes()),
            lit(b":path", path.as_bytes()),
        ]
        .concat()
    };
    let m = |b: &[u8]| match_request(&mut Decoder::new(), b);
    let openai = block(b"POST", "api.openai.com", "/v1/chat/completions?x=1");
    assert!(matches!(
        m(&openai),
        Some(Matched::Create { path, record_only: None, matched: MatchedBy::Host("openai") }) if path == "/v1/chat/completions"
    ));
    // A Managed Agents session POST is matched as record-only.
    let session = block(b"POST", "api.anthropic.com", "/v1/sessions");
    assert!(matches!(
        m(&session),
        Some(Matched::Create { path, record_only: Some(UnparsedReason::AgentSession), matched: MatchedBy::Host("anthropic-agents") }) if path == "/v1/sessions"
    ));
    assert!(m(&block(b"POST", "noise.internal", "/p")).is_none());
    // A background poll: GET /v1/responses/{id} to a provider host, query stripped.
    assert!(matches!(
        m(&block(b"GET", "api.openai.com", "/v1/responses/resp_1?stream=true")),
        Some(Matched::Poll { id, .. }) if &*id == "resp_1"
    ));
    // Not a poll: no id, a non-provider host, or a GET on another provider path (stored object).
    assert!(m(&block(b"GET", "api.openai.com", "/v1/responses/")).is_none());
    assert!(m(&block(b"GET", "noise.internal", "/v1/responses/resp_1")).is_none());
    assert!(
        m(&block(
            b"GET",
            "api.openai.com",
            "/v1/chat/completions/chatcmpl-1"
        ))
        .is_none()
    );
}

/// Shape detection: a POST to a host no provider lists is matched by its LLM path only when the flag is on.
#[test]
fn shape_detection_matches_an_unlisted_host_by_path() {
    let post = |path: &[u8]| {
        [
            lit(b":method", b"POST"),
            lit(b":authority", b"llm.internal:8443"),
            lit(b":path", path),
        ]
        .concat()
    };
    let m = |b: &[u8]| match_request(&mut Decoder::new(), b);
    let chat = post(b"/openai/v1/chat/completions");

    set_detect_by_shape(false);
    assert!(matches!(
        m(&chat),
        Some(Matched::Unlisted(host, "/chat/completions")) if &*host == "llm.internal:8443"
    ));

    set_detect_by_shape(true);
    assert!(matches!(
        m(&chat),
        Some(Matched::Create { path, record_only: None, matched: MatchedBy::Shape }) if path == "/openai/v1/chat/completions"
    ));
    // A path that is not an LLM pattern stays unmatched even with the flag on.
    assert!(m(&post(b"/api/data")).is_none());

    set_detect_by_shape(false);
}

#[test]
fn a_call_to_an_unlisted_host_is_reported_and_not_tracked() {
    let post = |stream, host: &[u8], path: &[u8]| {
        let block = [
            lit(b":method", b"POST"),
            lit(b":authority", host),
            lit(b":path", path),
        ];
        frame(1, 0x4 | 0x1, stream, &block.concat())
    };
    let mut conn = H2Conn::new();
    let mut seen = Vec::new();
    let mut on = |e| {
        seen.push(match e {
            H2Event::Unlisted(host, pattern) => format!("{host} {pattern}"),
            H2Event::Detected { path } => path,
            _ => "other".into(),
        });
    };
    let writes = [
        PREFACE.as_slice(),
        &post(1, b"gw.example", b"/v1/messages?key=k"),
        &post(3, b"gw.example", b"/api/data"),
        &post(5, b"api.openai.com", b"/v1/chat/completions"),
    ]
    .concat();
    conn.feed(LlmDirection::Write, &writes, H2Gap::None, &mut on);
    assert_eq!(conn.open_streams(), 1);
    assert_eq!(seen, ["gw.example /v1/messages", "/v1/chat/completions"]);
}

/// Gemini's OpenAI-compatible chat is counted under `usage_unsupported`, also with shape detection on.
#[test]
fn gemini_openai_compat_chat_is_matched_as_usage_unsupported() {
    let post = |authority: &[u8], path: &[u8]| {
        [
            lit(b":method", b"POST"),
            lit(b":authority", authority),
            lit(b":path", path),
        ]
        .concat()
    };
    let gemini = post(
        b"generativelanguage.googleapis.com",
        b"/v1beta/openai/chat/completions",
    );
    let vertex = post(
        b"aiplatform.googleapis.com",
        b"/v1/projects/p/locations/global/endpoints/openapi/chat/completions",
    );
    for shape in [false, true] {
        set_detect_by_shape(shape);
        for block in [&gemini, &vertex] {
            assert!(matches!(
                match_request(&mut Decoder::new(), block),
                Some(Matched::Create {
                    record_only: Some(UnparsedReason::UsageUnsupported),
                    matched: MatchedBy::Host("gemini-openai"),
                    ..
                })
            ));
        }
    }
    set_detect_by_shape(false);
}

fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let len = (payload.len() as u32).to_be_bytes();
    [&len[1..], &[kind, flags], &stream.to_be_bytes(), payload].concat()
}

/// A matched provider request (HEADERS with END_HEADERS and END_STREAM).
fn req(stream: u32) -> Vec<u8> {
    let block = [
        lit(b":method", b"POST"),
        lit(b":authority", b"api.openai.com"),
        lit(b":path", b"/v1/chat/completions"),
    ]
    .concat();
    frame(1, 0x4 | 0x1, stream, &block)
}

/// Drives one `H2Conn` (preface first), returning how many streams it recorded and the bytes it holds.
fn run(reads: &[&[u8]]) -> (usize, usize) {
    let mut conn = H2Conn::new();
    let mut recorded = 0;
    {
        let mut on = |event| {
            if matches!(event, H2Event::Recorded { .. }) {
                recorded += 1;
            }
        };
        conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, &mut on);
        conn.feed(LlmDirection::Write, &req(1), H2Gap::None, &mut on);
        for r in reads {
            conn.feed(LlmDirection::Read, r, H2Gap::None, &mut on);
        }
    }
    (recorded, conn.buffered)
}

#[test]
fn a_finished_stream_returns_its_bytes_to_the_connection_budget() {
    let head = frame(1, 0x4, 1, &lit(b":status", b"200"));
    let body = frame(0, 0x1, 1, JSON);
    // Recorded once, and the budget is back to zero so later streams on the connection are not starved.
    assert_eq!(run(&[&head, &body]), (1, 0));
}

#[test]
fn a_recorded_stream_carries_its_response_status() {
    for status in [&b"200"[..], b"529"] {
        let mut conn = H2Conn::new();
        let mut seen = Vec::new();
        let mut on = |event| {
            if let H2Event::Recorded { status, .. } = event {
                seen.push(status);
            }
        };
        conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, &mut on);
        conn.feed(LlmDirection::Write, &req(1), H2Gap::None, &mut on);
        let head = frame(1, 0x4, 1, &lit(b":status", status));
        conn.feed(LlmDirection::Read, &head, H2Gap::None, &mut on);
        conn.feed(
            LlmDirection::Read,
            &frame(0, 0x1, 1, JSON),
            H2Gap::None,
            &mut on,
        );
        let code = std::str::from_utf8(status)
            .ok()
            .and_then(|s| s.parse().ok());
        assert_eq!(seen, [code]);
    }
}

#[test]
fn a_trailers_block_does_not_discard_the_body() {
    let head = frame(1, 0x4, 1, &lit(b":status", b"200"));
    let body = frame(0, 0, 1, JSON);
    let trailers = frame(1, 0x4 | 0x1, 1, &lit(b"x-trailer", b"1"));
    assert_eq!(run(&[&head, &body, &trailers]), (1, 0));
}

/// Go's client announces SETTINGS_MAX_FRAME_SIZE 1 MiB, so a server may answer in one DATA frame far past
/// 16 KB; the server reader must take it as the client allowed, read in TLS-record-sized pieces.
#[test]
fn a_data_frame_past_16_kb_is_read_when_the_client_allowed_it() {
    let usage = br#""usage":{"prompt_tokens":11,"completion_tokens":5001}}"#;
    let pad = vec![b'x'; 600_000];
    let body = [&br#"{"model":"gpt-4o","pad":""#[..], &pad, b"\",", usage].concat();
    let response = [
        frame(4, 0, 0, b""),
        frame(1, 0x4, 1, &lit(b":status", b"200")),
        frame(0, 0x1, 1, &body),
    ]
    .concat();
    assert!(body.len() > honeybeepf_llm_core::h2::frame::DEFAULT_MAX_FRAME_SIZE as usize);
    let go_settings = frame(4, 0, 0, &[0, 5, 0, 0x10, 0, 0]);
    // (host-matched recordings, completion tokens, other events + streams left open) after `settings`.
    let read = |settings: &[u8]| {
        let mut conn = H2Conn::new();
        let (mut rec, mut tokens, mut other) = (0, 0, 0);
        let mut on = |event| match event {
            H2Event::Recorded {
                usage,
                midjoin: false,
                matched: MatchedBy::Host(_),
                ..
            } => {
                rec += 1;
                tokens = usage.completion_tokens;
            }
            H2Event::Detected { .. } => {}
            _ => other += 1,
        };
        for w in [PREFACE, settings, &req(1)] {
            conn.feed(LlmDirection::Write, w, H2Gap::None, &mut on);
        }
        for r in response.chunks(16_384) {
            conn.feed(LlmDirection::Read, r, H2Gap::None, &mut on);
        }
        let open = conn.open_streams();
        (rec, tokens, other + open)
    };
    assert_eq!(read(&go_settings), (1, 5001, 0));
    // Without the announcement the same frame is too large: nothing recorded, the stream left open.
    assert_eq!(read(b""), (0, 0, 1));
}

fn fixture(name: &str, dir: &str) -> Vec<u8> {
    let path = format!(
        "{}/../honeybeepf-llm-core/tests/testdata/h2/{name}.{dir}.bin",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// (detections, recordings) from feeding a recording's two directions in `step`-byte chunks.
fn counts(c2s: &[u8], s2c: &[u8], step: usize) -> (usize, usize) {
    let mut conn = H2Conn::new();
    let (mut detected, mut recorded) = (0, 0);
    {
        let mut on = |event| match event {
            H2Event::Detected { .. } => detected += 1,
            H2Event::Recorded { .. } => recorded += 1,
            H2Event::Deferred { .. }
            | H2Event::Poll { .. }
            | H2Event::Unparsed { .. }
            | H2Event::Session { .. }
            | H2Event::SessionCreated(_)
            | H2Event::Unlisted(..)
            | H2Event::Resynced => {}
        };
        for chunk in c2s.chunks(step) {
            conn.feed(LlmDirection::Write, chunk, H2Gap::None, &mut on);
        }
        for chunk in s2c.chunks(step) {
            conn.feed(LlmDirection::Read, chunk, H2Gap::None, &mut on);
        }
    }
    (detected, recorded)
}

#[test]
fn recorded_streams_are_one_per_request_at_any_split() {
    // JSON, SSE and gzip responses all record their usage now.
    for (name, want) in [
        ("curl-json", (1, 1)),
        ("curl-sse", (1, 1)),
        ("curl-gzip", (1, 1)),
        ("curl-large", (1, 1)),
        ("httpx-reuse", (2, 2)),
        ("node26-openai-sse", (1, 1)),
        ("node26-anthropic-json", (1, 1)),
    ] {
        let (c2s, s2c) = (fixture(name, "c2s"), fixture(name, "s2c"));
        // Byte by byte and whole bracket every split a reassembled frame reader can see.
        for step in [1, usize::MAX] {
            assert_eq!(counts(&c2s, &s2c, step), want, "{name} step {step}");
        }
    }
}

/// Drives a connection (preface + a provider request on stream 1), then the given reads, returning
/// (recorded, closed, too_large) counts.
fn drive(reads: &[(LlmDirection, Vec<u8>)]) -> (usize, usize, usize) {
    let mut conn = H2Conn::new();
    let (mut rec, mut closed, mut big) = (0, 0, 0);
    {
        let mut on = |event| match event {
            H2Event::Recorded { .. } => rec += 1,
            H2Event::Unparsed {
                reason: UnparsedReason::ResponseTooLarge,
                ..
            } => big += 1,
            H2Event::Unparsed { .. } => closed += 1,
            H2Event::Detected { .. }
            | H2Event::Deferred { .. }
            | H2Event::Poll { .. }
            | H2Event::Session { .. }
            | H2Event::SessionCreated(_)
            | H2Event::Unlisted(..)
            | H2Event::Resynced => {}
        };
        conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, &mut on);
        conn.feed(LlmDirection::Write, &req(1), H2Gap::None, &mut on);
        for (dir, bytes) in reads {
            conn.feed(*dir, bytes, H2Gap::None, &mut on);
        }
    }
    (rec, closed, big)
}

#[test]
fn a_reset_stream_is_counted_closed_not_recorded() {
    let rst = frame(3, 0, 1, b"\0\0\0\x08");
    assert_eq!(drive(&[(LlmDirection::Read, rst)]), (0, 1, 0));
}

#[test]
fn goaway_closes_streams_above_the_last_and_spares_those_at_or_below() {
    let goaway = || frame(7, 0, 0, b"\0\0\0\x01\0\0\0\0");
    // Stream 3 is above last_stream=1, so it is closed; stream 1 is spared.
    assert_eq!(
        drive(&[
            (LlmDirection::Write, req(3)),
            (LlmDirection::Read, goaway()),
        ]),
        (0, 1, 0)
    );
    // The spared stream 1 can still finish and record after the GOAWAY.
    let head = frame(1, 0x4, 1, &lit(b":status", b"200"));
    let body = frame(0, 0x1, 1, JSON);
    assert_eq!(
        drive(&[
            (LlmDirection::Write, req(3)),
            (LlmDirection::Read, goaway()),
            (LlmDirection::Read, head),
            (LlmDirection::Read, body),
        ]),
        (1, 1, 0)
    );
}

#[test]
fn a_response_over_the_cap_is_counted_too_large_at_its_end() {
    let head = frame(1, 0x4, 1, &lit(b":status", b"200"));
    let chunk = frame(0, 0, 1, &[b'a'; 16 * 1024]);
    let n = MAX_RESPONSE_BUFFER_SIZE / (16 * 1024) + 1;
    let mut reads = vec![(LlmDirection::Read, head)];
    reads.extend(std::iter::repeat_n((LlmDirection::Read, chunk), n));
    reads.push((LlmDirection::Read, frame(0, 0x1, 1, b"")));
    assert_eq!(drive(&reads), (0, 0, 1));
}

#[test]
fn a_managed_agents_session_stream_is_counted_agent_session_not_recorded() {
    let session_req = |stream, path: &[u8]| {
        let block = [
            lit(b":method", b"POST"),
            lit(b":authority", b"api.anthropic.com"),
            lit(b":path", path),
        ]
        .concat();
        frame(1, 0x4 | 0x1, stream, &block)
    };
    let head = |stream| frame(1, 0x4, stream, &lit(b":status", b"200"));
    // Stream 1's body carries a cumulative session total; it must not be recorded as a message.
    let session_body = frame(
        0,
        0x1,
        1,
        b"{\"usage\":{\"input_tokens\":5000,\"output_tokens\":3200,\"list_cost\":{\"amount\":\"187\"}}}",
    );
    // Stream 3's events send is acked with no usage; it is still counted, completion being the signal.
    let ack_body = frame(0, 0x1, 3, b"{\"data\":[{\"id\":\"evt_1\"}]}");

    let mut conn = H2Conn::new();
    let (mut recorded, mut agent) = (0, 0);
    {
        let mut on = |event| match event {
            H2Event::Recorded { .. } => recorded += 1,
            H2Event::Unparsed {
                reason: UnparsedReason::AgentSession,
                ..
            } => agent += 1,
            _ => {}
        };
        conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, &mut on);
        conn.feed(
            LlmDirection::Write,
            &session_req(1, b"/v1/sessions"),
            H2Gap::None,
            &mut on,
        );
        conn.feed(
            LlmDirection::Write,
            &session_req(3, b"/v1/sessions/sess_1/events"),
            H2Gap::None,
            &mut on,
        );
        conn.feed(LlmDirection::Read, &head(1), H2Gap::None, &mut on);
        conn.feed(LlmDirection::Read, &session_body, H2Gap::None, &mut on);
        conn.feed(LlmDirection::Read, &head(3), H2Gap::None, &mut on);
        conn.feed(LlmDirection::Read, &ack_body, H2Gap::None, &mut on);
    }
    assert_eq!((recorded, agent), (0, 2));
}

/// The session a create's 2xx answer names, its coding undone, and how many `agent_session` counts it made.
fn session_created(path: &[u8], status: &[u8], coding: &[u8], body: &[u8]) -> (Vec<String>, usize) {
    let block = [
        lit(b":method", b"POST"),
        lit(b":authority", b"api.anthropic.com"),
        lit(b":path", path),
    ];
    let coding = (!coding.is_empty()).then(|| lit(b"content-encoding", coding));
    let head = [lit(b":status", status), coding.unwrap_or_default()].concat();
    let mut conn = H2Conn::new();
    let (mut created, mut agent) = (Vec::new(), 0);
    let mut on = |e| match e {
        H2Event::SessionCreated(c) => {
            created.push(format!("{} {:?} {:?}", c.id, c.model, c.totals))
        }
        H2Event::Unparsed {
            reason: UnparsedReason::AgentSession,
            ..
        } => agent += 1,
        _ => {}
    };
    let request = [&PREFACE[..], &frame(1, 0x4 | 0x1, 1, &block.concat())].concat();
    conn.feed(LlmDirection::Write, &request, H2Gap::None, &mut on);
    // The body in 7-byte DATA frames, the last one ending the stream, read 13 bytes at a time.
    let mut server = frame(1, 0x4, 1, &head);
    let pieces = body.chunks(7).count();
    for (i, piece) in body.chunks(7).enumerate() {
        server.extend(frame(0, u8::from(i + 1 == pieces), 1, piece));
    }
    for read in server.chunks(13) {
        conn.feed(LlmDirection::Read, read, H2Gap::None, &mut on);
    }
    (created, agent)
}

/// A create's 2xx answer starts its session's totals across split frames and reads, gzip-coded too; an
/// error answer, or a session-shaped answer on another session path, starts nothing. Each is still counted
/// once under `agent_session`.
#[test]
fn a_session_create_answer_names_the_session_it_starts() {
    let session = br#"{"id":"sesn_h2","type":"session","agent":{"model":{"id":"claude-opus-5-5"}},"usage":{"input_tokens":7}}"#;
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut gz, session).expect("gzip");
    let gzipped = gz.finish().expect("gzip");
    let totals = Totals::from_usage(&serde_json::json!({"input_tokens": 7})).expect("usage");
    let want = vec![format!("sesn_h2 Some(\"claude-opus-5-5\") {totals:?}")];
    let plain = session_created(b"/v1/sessions", b"200", b"", session);
    assert_eq!(plain, (want.clone(), 1));
    let coded = session_created(b"/v1/sessions?beta=true", b"201", b"gzip", &gzipped);
    assert_eq!(coded, (want, 1));
    for (path, status) in [
        (&b"/v1/sessions"[..], &b"400"[..]),
        (b"/v1/sessions/sesn_h2/events", b"200"),
    ] {
        assert_eq!(
            session_created(path, status, b"", session),
            (vec![], 1),
            "{path:?}"
        );
    }
}

/// Opens stream 1 and feeds it `response` reads, returning the live `H2Conn` for an idle-sweep check.
fn conn_with_open_stream(response: &[&[u8]]) -> H2Conn {
    let mut conn = H2Conn::new();
    let mut on = |_| {};
    conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, &mut on);
    conn.feed(LlmDirection::Write, &req(1), H2Gap::None, &mut on);
    for r in response {
        conn.feed(LlmDirection::Read, r, H2Gap::None, &mut on);
    }
    conn
}

#[test]
fn a_stalled_response_is_swept_and_counted_closed() {
    // A response that began (DATA seen) then stopped is abandoned; sweeping it frees its buffered bytes.
    let head = frame(1, 0x4, 1, &lit(b":status", b"200"));
    let part = frame(0, 0, 1, b"{\"partial\":");
    let mut conn = conn_with_open_stream(&[&head, &part]);
    assert!(!conn.awaits_answer());
    let mut closed = 0;
    {
        let mut on = |e| {
            if matches!(e, H2Event::Unparsed { .. }) {
                closed += 1;
            }
        };
        assert_eq!(conn.open_streams(), 1);
        // A test cannot wait out the idle window, so sweep with a clock past it directly.
        let future = Instant::now() + STREAM_IDLE + Duration::from_secs(1);
        sweep_idle(
            &mut conn.streams,
            &mut conn.buffered,
            future,
            &mut Decoded::default(),
            &mut on,
        );
    }
    assert_eq!((conn.open_streams(), closed, conn.buffered), (0, 1, 0));
}

#[test]
fn a_stream_awaiting_its_first_byte_is_not_swept() {
    // A slow time-to-first-byte must not be mistaken for an abandoned stream, or its response is lost.
    let mut conn = conn_with_open_stream(&[]);
    assert!(conn.awaits_answer());
    let mut closed = 0;
    {
        let mut on = |e| {
            if matches!(e, H2Event::Unparsed { .. }) {
                closed += 1;
            }
        };
        let future = Instant::now() + STREAM_IDLE + Duration::from_secs(1);
        sweep_idle(
            &mut conn.streams,
            &mut conn.buffered,
            future,
            &mut Decoded::default(),
            &mut on,
        );
    }
    assert_eq!((conn.open_streams(), closed), (1, 0));
}

/// `json` across three DATA frames on `stream`, END_STREAM on the last: a run that re-anchors a reader.
fn data_run(stream: u32, json: &[u8]) -> Vec<u8> {
    let third = json.len() / 3;
    [
        frame(0, 0, stream, &json[..third]),
        frame(0, 0, stream, &json[third..2 * third]),
        frame(0, 0x1, stream, &json[2 * third..]),
    ]
    .concat()
}

/// Preface + a provider request on each of `streams`, then one server feed marked as following a gap,
/// returning (recorded, resynced).
fn after_gap(streams: &[u32], server: &[u8]) -> (usize, usize) {
    let mut conn = H2Conn::new();
    let (mut rec, mut resynced) = (0, 0);
    {
        let mut on = |e| match e {
            H2Event::Recorded { .. } => rec += 1,
            H2Event::Resynced => resynced += 1,
            _ => {}
        };
        conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, &mut on);
        for &s in streams {
            conn.feed(LlmDirection::Write, &req(s), H2Gap::None, &mut on);
        }
        conn.feed(LlmDirection::Read, server, H2Gap::Resync, &mut on);
    }
    (rec, resynced)
}

#[test]
fn a_gap_resyncs_the_server_and_records_from_the_run_after_it() {
    // Bytes are lost mid-response; the reader skips the stray leading bytes, re-anchors on the next run
    // of three DATA frames, and still records the usage (the request was matched before the gap).
    let server = [&[0xff; 5][..], &data_run(1, JSON)].concat();
    assert_eq!(after_gap(&[1], &server), (1, 1));
}

#[test]
fn a_gap_that_resyncs_onto_non_usage_bytes_records_nothing() {
    // A re-anchored run whose DATA is not a usage JSON fabricates no number; only the resync is counted.
    let junk = b"{\"choices\":[]}{\"choices\":[]}{\"choices\":[]}";
    let server = [&[0xff; 5][..], &data_run(1, junk)].concat();
    assert_eq!(after_gap(&[1], &server), (0, 1));
}

#[test]
fn a_gap_resyncs_and_records_one_of_several_multiplexed_streams() {
    // Two requests are open; after a gap the server's run is on stream 3, which records while 1 stays open.
    let server = [&[0xff; 5][..], &data_run(3, JSON)].concat();
    assert_eq!(after_gap(&[1, 3], &server), (1, 1));
}

/// Server capture ends `cut` bytes into a DATA head, then a truncated read resyncs and a later call
/// arrives whole; returns (recorded, resynced).
fn after_cut_head(cut: usize) -> (usize, usize) {
    let status = |s| frame(1, 0x4, s, &lit(b":status", b"200"));
    let mut conn = H2Conn::new();
    let (mut rec, mut resynced) = (0, 0);
    {
        let mut on = |e| match e {
            H2Event::Recorded { .. } => rec += 1,
            H2Event::Resynced => resynced += 1,
            _ => {}
        };
        let (w, r) = (LlmDirection::Write, LlmDirection::Read);
        conn.feed(w, PREFACE, H2Gap::None, &mut on);
        conn.feed(w, &[req(1), req(3)].concat(), H2Gap::None, &mut on);
        let before = [status(1), frame(0, 0, 1, b"{")[..cut].to_vec()].concat();
        conn.feed(r, &before, H2Gap::None, &mut on);
        let truncated = [&[0xff; 5][..], &data_run(1, JSON)].concat();
        conn.feed(r, &truncated, H2Gap::Skip(100), &mut on);
        let later = [status(3), frame(0, 0x1, 3, JSON)].concat();
        conn.feed(r, &later, H2Gap::None, &mut on);
    }
    (rec, resynced)
}

#[test]
fn a_gap_after_a_cut_frame_head_still_records_the_calls_after_it() {
    let wrong: Vec<_> = (0..9)
        .map(|cut| (cut, after_cut_head(cut)))
        .filter(|&(_, got)| got != (2, 1))
        .collect();
    assert!(wrong.is_empty(), "(cut, (recorded, resynced)): {wrong:?}");
}

/// Feeds a mid-join connection its server bytes (lost, as a mid-stream join makes them), returning
/// (recorded, recordings flagged mid-join).
fn midjoin_server(server: &[u8]) -> (usize, usize) {
    let mut conn = H2Conn::new_midjoin();
    let (mut rec, mut flagged) = (0, 0);
    {
        let mut on = |e| {
            if let H2Event::Recorded { midjoin, .. } = e {
                rec += 1;
                flagged += usize::from(midjoin);
            }
        };
        conn.feed(LlmDirection::Read, server, H2Gap::Resync, &mut on);
    }
    (rec, flagged)
}

#[test]
fn a_midjoin_connection_records_a_response_from_its_data_alone() {
    // No request was seen; a run of three server DATA frames carrying a usage JSON is tracked on its
    // DATA and recorded, flagged mid-join (host unknown).
    assert_eq!(midjoin_server(&data_run(1, JSON)), (1, 1));
}

#[test]
fn a_midjoin_connection_records_nothing_from_non_usage_data() {
    // Speculatively tracked DATA that is not a usage JSON records nothing, so it fabricates no number.
    let junk = b"{\"choices\":[]}{\"choices\":[]}{\"choices\":[]}";
    assert_eq!(midjoin_server(&data_run(1, junk)), (0, 0));
}

#[test]
fn non_llm_midjoin_connections_stay_within_a_small_buffer() {
    // gRPC-like framed DATA (a binary length prefix) never looks recordable: across many mid-join
    // connections no stream is tracked and nothing is buffered.
    let grpc = data_run(1, &[0u8; 300]);
    for _ in 0..50 {
        let mut conn = H2Conn::new_midjoin();
        conn.feed(LlmDirection::Read, &grpc, H2Gap::Resync, &mut |_| {});
        assert_eq!((conn.open_streams(), conn.buffered), (0, 0));
    }
    // A JSON-looking (non-usage) body well over the per-connection mid-join cap is held to it, not to the
    // 32 MiB connection budget: the over-cap stream keeps only its ends, so little stays buffered.
    let chunk = vec![b' '; 16_000];
    let mut body = {
        let mut head = vec![b'{'];
        head.extend(std::iter::repeat_n(b' ', 15_999));
        frame(0, 0, 1, &head)
    };
    for _ in 0..100 {
        body.extend(frame(0, 0, 1, &chunk));
    }
    let mut conn = H2Conn::new_midjoin();
    conn.feed(LlmDirection::Read, &body, H2Gap::Resync, &mut |_| {});
    assert!(
        conn.buffered < MIDJOIN_CONN_CAP,
        "buffered {}",
        conn.buffered
    );
}

#[test]
fn bytes_held_before_a_client_resync_are_counted_node_wide_until_released() {
    // Far more than the other tests hold in this shared counter, so running beside them does not matter.
    const HELD: usize = 4 * 1024 * 1024;
    let node = || MIDJOIN_NODE_BYTES.load(Ordering::Relaxed);
    let head = frame(1, 0x4, 1, &lit(b":status", b"200"));
    let part = [&b"{"[..], &[b' '; 16_383]].concat();
    let window_update = frame(8, 0, 0, &[0, 0, 1, 0]);
    for ends in [true, false] {
        let mut conn = conn_with_open_stream(&[&head]);
        for _ in 0..HELD / part.len() {
            let data = frame(0, 0, 1, &part);
            conn.feed(LlmDirection::Read, &data, H2Gap::None, |_| {});
        }
        assert_eq!(conn.buffered, HELD);
        for _ in 0..2 {
            conn.feed(LlmDirection::Write, &window_update, H2Gap::Resync, |_| {});
            assert!((HELD..2 * HELD).contains(&node()), "held: {}", node());
        }
        if ends {
            let last = frame(0, 0x1, 1, b"}");
            conn.feed(LlmDirection::Read, &last, H2Gap::None, |_| {});
        }
        drop(conn);
        assert!(node() < HELD, "released, ends={ends}: {}", node());
    }
}

/// Unparsed events a mid-join connection counts from `server`, then how many of its streams stay open.
fn midjoin_unparsed(server: &[u8]) -> (usize, usize) {
    let mut conn = H2Conn::new_midjoin();
    let mut unparsed = 0;
    conn.feed(LlmDirection::Read, server, H2Gap::Resync, &mut |e| {
        if matches!(e, H2Event::Unparsed { .. }) {
            unparsed += 1;
        }
    });
    (unparsed, conn.open_streams())
}

/// `body` as DATA frames on stream 1 cut at `cuts` (a resync needs a run of three frame heads), the last
/// frame ending the stream when `end`.
fn data_cut(body: &[u8], cuts: &[usize], end: bool) -> Vec<u8> {
    let mut bounds = vec![0];
    bounds.extend_from_slice(cuts);
    bounds.push(body.len());
    let last = bounds.len() - 2;
    (0..=last)
        .flat_map(|i| {
            let flags = if end && i == last { 0x1 } else { 0 };
            frame(0, flags, 1, &body[bounds[i]..bounds[i + 1]])
        })
        .collect()
}

#[test]
fn a_midjoin_json_response_that_is_not_an_llm_call_counts_nothing() {
    // Kubernetes API JSON on a joined connection (kubelet, metrics-server): no usage and no LLM keys, so
    // it is not a missed LLM call, whether it ends, is reset or is still open when the connection closes.
    let list = b"{\"kind\":\"PodList\",\"apiVersion\":\"v1\",\"metadata\":{},\"items\":[]}";
    assert_eq!(midjoin_unparsed(&data_cut(list, &[16, 32], true)), (0, 0));
    let reset = [
        data_cut(list, &[16, 32], false),
        frame(3, 0, 1, b"\0\0\0\x08"),
    ]
    .concat();
    assert_eq!(midjoin_unparsed(&reset), (0, 0));
    assert_eq!(midjoin_unparsed(&data_cut(list, &[16, 32], false)), (0, 0));
}

#[test]
fn a_midjoin_llm_response_without_usage_still_counts() {
    // An LLM response whose usage was not read, cut so `"model"` straddles two frames.
    let body = b"{\"id\":\"chatcmpl-1\",\"model\":\"gpt-5\",\"choices\":[]}";
    let model = body.windows(7).position(|w| w == b"\"model\"").unwrap_or(0);
    let cuts = [model + 3, model + 20];
    assert_eq!(midjoin_unparsed(&data_cut(body, &cuts, true)), (1, 0));
    let reset = [data_cut(body, &cuts, false), frame(3, 0, 1, b"\0\0\0\x08")].concat();
    assert_eq!(midjoin_unparsed(&reset), (1, 0));
    // Still open: `open_streams` counts it when the connection closes.
    assert_eq!(midjoin_unparsed(&data_cut(body, &cuts, false)), (0, 1));
}

#[test]
fn a_normal_connection_does_not_speculatively_track_server_data() {
    // Without the mid-join flag, server DATA on a stream no request matched is ignored.
    let mut conn = H2Conn::new();
    let mut rec = 0;
    {
        let mut on = |e| {
            if matches!(e, H2Event::Recorded { .. }) {
                rec += 1;
            }
        };
        conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, &mut on);
        conn.feed(LlmDirection::Read, &data_run(1, JSON), H2Gap::None, &mut on);
    }
    assert_eq!(rec, 0);
}

#[test]
fn a_forgotten_client_tracks_later_responses_and_counts_the_unrecordable() {
    // A client-direction gap forgets the request table, so later responses cannot be matched. They are
    // tracked speculatively: one carrying usage records host-unknown, one without counts headers_lost.
    let mut conn = H2Conn::new();
    let (mut rec, mut headers_lost) = (0, 0);
    {
        let mut on = |e| match e {
            H2Event::Recorded { .. } => rec += 1,
            H2Event::Unparsed {
                reason: UnparsedReason::HeadersLost,
                ..
            } => headers_lost += 1,
            _ => {}
        };
        conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, &mut on);
        // A gap on the request direction forgets the client HPACK table.
        conn.feed(LlmDirection::Write, &req(1), H2Gap::Resync, &mut on);
        conn.feed(LlmDirection::Read, &data_run(5, JSON), H2Gap::None, &mut on);
        let junk = b"{\"choices\":[]}{\"choices\":[]}{\"choices\":[]}";
        conn.feed(LlmDirection::Read, &data_run(7, junk), H2Gap::None, &mut on);
    }
    assert_eq!((rec, headers_lost), (1, 1));
}

/// A request head that adds `:authority` to the HPACK table when `host` is given and names the newest entry if not.
fn indexed_req(stream: u32, host: Option<&[u8]>) -> Vec<u8> {
    let mut block = [
        lit(b":method", b"POST"),
        lit(b":path", b"/v1/chat/completions"),
    ]
    .concat();
    match host {
        Some(host) => {
            let mut authority = lit(b":authority", host);
            authority[0] = 0x40;
            block.extend(authority);
        }
        None => block.push(0x80 | 62),
    }
    frame(1, 0x4, stream, &block)
}

/// A prompt of `size` bytes as DATA frames, all in one write as Node sends them.
fn prompt(stream: u32, size: usize) -> Vec<u8> {
    let body = vec![b'p'; size];
    let last = size.div_ceil(16_384) - 1;
    body.chunks(16_384)
        .enumerate()
        .flat_map(|(i, part)| frame(0, u8::from(i == last), stream, part))
        .collect()
}

/// Feeds client writes captured to 4,096 bytes, each answered on `answer`'s stream, if it has one, with a
/// body of `content_type`; returns the mid-join flag of each recorded call, then the resyncs.
fn after_cut_writes(
    writes: &[(Vec<u8>, Option<u32>)],
    content_type: &[u8],
    body: &[u8],
) -> (Vec<bool>, usize) {
    let (mut recorded, mut resynced) = (Vec::new(), 0);
    let mut on = |e| match e {
        H2Event::Recorded { midjoin, .. } => recorded.push(midjoin),
        H2Event::Resynced => resynced += 1,
        _ => {}
    };
    let mut conn = H2Conn::new();
    conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, &mut on);
    let mut gap = H2Gap::None;
    for (write, answer) in writes {
        let kept = write.len().min(4096);
        conn.feed(LlmDirection::Write, &write[..kept], gap, &mut on);
        gap = match write.len() - kept {
            0 => H2Gap::None,
            lost => H2Gap::Skip(lost),
        };
        if let Some(stream) = *answer {
            let head = [lit(b":status", b"200"), lit(b"content-type", content_type)].concat();
            let answer = [frame(1, 0x4, stream, &head), frame(0, 0x1, stream, body)].concat();
            conn.note_client_gap(gap);
            conn.feed(LlmDirection::Read, &answer, H2Gap::None, &mut on);
        }
    }
    (recorded, resynced)
}

#[test]
fn calls_after_a_prompt_of_several_frames_in_one_write_are_still_matched() {
    let sse = [b"data: ", JSON, b"\n\ndata: [DONE]\n\n"].concat();
    let window_update = frame(8, 0, 0, &[0, 0, 1, 0]);
    for size in [10_000, 16_384, 16_385, 20_000, 100_000] {
        let mut writes = Vec::new();
        for stream in [1, 3, 5] {
            let host = (stream == 1).then_some(&b"api.openai.com"[..]);
            writes.push((indexed_req(stream, host), None));
            writes.push((prompt(stream, size), Some(stream)));
            writes.push((window_update.clone(), None));
        }
        for (content_type, body) in [
            (&b"text/event-stream"[..], &sse[..]),
            (b"application/json", JSON),
        ] {
            let got = after_cut_writes(&writes, content_type, body);
            assert_eq!(got, (vec![false; 3], 0), "{size}");
        }
        // The same calls to a host no provider lists stay unrecorded.
        writes[0].0 = indexed_req(1, Some(b"gw.internal"));
        let got = after_cut_writes(&writes, b"application/json", JSON);
        assert_eq!(got, (vec![], 0), "{size}");
    }
}

#[test]
fn a_request_head_lost_with_a_prompt_forgets_the_request_table() {
    // Stream 3's head changes what index 62 names, so stream 5 must not be matched by the old entry.
    let lost = indexed_req(3, Some(b"gw.internal"));
    let first = [
        indexed_req(1, Some(b"api.openai.com")),
        prompt(1, 20_000),
        lost,
    ]
    .concat();
    let window_update = frame(8, 0, 0, &[0, 0, 1, 0]);
    // The loss shows in the next request, in the lost request's body or in its answer, whichever comes first.
    for (next, answer) in [
        (window_update.clone(), None),
        (prompt(3, 10), Some(3)),
        (window_update, Some(3)),
    ] {
        let writes = [
            (first.clone(), Some(1)),
            (next, answer),
            (indexed_req(5, None), None),
            (prompt(5, 10), Some(5)),
        ];
        let mut want = vec![false, true];
        want.extend(answer.map(|_| true));
        let got = after_cut_writes(&writes, b"application/json", JSON);
        assert_eq!(got, (want, 0));
    }
}

#[test]
fn calls_after_a_write_that_starts_inside_a_frame_head_are_still_recorded() {
    // A client that cuts its writes at a fixed size, so the lost bytes end `cut` bytes into the next head.
    for body in [&b"{pp"[..], b"{qq"] {
        for cut in 0..9 {
            let last = frame(0, 0x1, 1, body);
            let first = [&frame(0, 0, 1, &[b'p'; 6_000])[..], &last[..cut]].concat();
            let mut writes = vec![
                (indexed_req(1, Some(b"api.openai.com")), None),
                (first, None),
                (last[cut..].to_vec(), Some(1)),
            ];
            for stream in [3, 5, 7] {
                writes.push((indexed_req(stream, None), None));
                writes.push((prompt(stream, 10), Some(stream)));
            }
            let (recorded, _) = after_cut_writes(&writes, b"application/json", JSON);
            assert_eq!(recorded.len(), 4, "cut {cut}: {recorded:?}");
        }
    }
}

#[test]
fn a_completed_success_stream_without_usage_counts_usage_absent() {
    let head = frame(1, 0x4, 1, &lit(b":status", b"200"));
    let body = frame(0, 0x1, 1, b"{\"embedding\":{\"values\":[0.1]}}");
    let (mut rec, mut usage_absent) = (0, 0);
    let mut conn = H2Conn::new();
    {
        let mut on = |e| match e {
            H2Event::Recorded { .. } => rec += 1,
            H2Event::Unparsed {
                reason: UnparsedReason::UsageAbsent,
                ..
            } => usage_absent += 1,
            _ => {}
        };
        conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, &mut on);
        conn.feed(LlmDirection::Write, &req(1), H2Gap::None, &mut on);
        conn.feed(LlmDirection::Read, &head, H2Gap::None, &mut on);
        conn.feed(LlmDirection::Read, &body, H2Gap::None, &mut on);
    }
    assert_eq!((rec, usage_absent), (0, 1));
}

#[test]
fn an_error_status_without_an_error_key_is_one_failed_call() {
    let head = frame(1, 0x4, 1, &lit(b":status", b"503"));
    let body = frame(0, 0x1, 1, b"{\"message\":\"unavailable\"}");
    let (mut failed, mut unparsed) = (0, 0);
    let mut conn = H2Conn::new();
    {
        let mut on = |e| match e {
            H2Event::Recorded { usage, status, .. } => {
                assert_eq!((usage.prompt_tokens, status), (0, Some(503)));
                failed += 1;
            }
            H2Event::Unparsed { .. } => unparsed += 1,
            _ => {}
        };
        conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, &mut on);
        conn.feed(LlmDirection::Write, &req(1), H2Gap::None, &mut on);
        conn.feed(LlmDirection::Read, &head, H2Gap::None, &mut on);
        conn.feed(LlmDirection::Read, &body, H2Gap::None, &mut on);
    }
    assert_eq!((failed, unparsed), (1, 0));
}

/// A 200 text/event-stream response that aborts with `event: error` instead of its final usage: counted
/// once as stream_error, never recorded, and apart from the usage_absent 2xx end.
#[test]
fn an_sse_stream_ending_on_error_counts_stream_error() {
    let sse_head = [
        lit(b":status", b"200"),
        lit(b"content-type", b"text/event-stream"),
    ]
    .concat();
    let head = frame(1, 0x4, 1, &sse_head);
    let body = frame(
        0,
        0x1,
        1,
        b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
          event: error\ndata: {\"error\":{\"type\":\"overloaded_error\"}}\n\n",
    );
    let (mut rec, mut stream_error, mut usage_absent) = (0, 0, 0);
    let mut conn = H2Conn::new();
    {
        let mut on = |e| match e {
            H2Event::Recorded { .. } => rec += 1,
            H2Event::Unparsed {
                reason: UnparsedReason::StreamError,
                ..
            } => stream_error += 1,
            H2Event::Unparsed {
                reason: UnparsedReason::UsageAbsent,
                ..
            } => usage_absent += 1,
            _ => {}
        };
        conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, &mut on);
        conn.feed(LlmDirection::Write, &req(1), H2Gap::None, &mut on);
        conn.feed(LlmDirection::Read, &head, H2Gap::None, &mut on);
        conn.feed(LlmDirection::Read, &body, H2Gap::None, &mut on);
    }
    assert_eq!((rec, stream_error, usage_absent), (0, 1, 0));
}

/// A streamed response that completes normally still records once and is never a stream error.
#[test]
fn an_sse_stream_completing_normally_is_recorded_not_a_stream_error() {
    let sse_head = [
        lit(b":status", b"200"),
        lit(b"content-type", b"text/event-stream"),
    ]
    .concat();
    let head = frame(1, 0x4, 1, &sse_head);
    let body = frame(
        0,
        0x1,
        1,
        b"data: {\"model\":\"gpt-4o\",\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":4}}\n\n\
          data: [DONE]\n\n",
    );
    let (mut rec, mut stream_error) = (0, 0);
    let mut conn = H2Conn::new();
    {
        let mut on = |e| match e {
            H2Event::Recorded { .. } => rec += 1,
            H2Event::Unparsed {
                reason: UnparsedReason::StreamError,
                ..
            } => stream_error += 1,
            _ => {}
        };
        conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, &mut on);
        conn.feed(LlmDirection::Write, &req(1), H2Gap::None, &mut on);
        conn.feed(LlmDirection::Read, &head, H2Gap::None, &mut on);
        conn.feed(LlmDirection::Read, &body, H2Gap::None, &mut on);
    }
    assert_eq!((rec, stream_error), (1, 0));
}

/// A provider request with END_STREAM for `method path` on `stream` (no request body).
fn req_full(method: &[u8], path: &[u8], stream: u32) -> Vec<u8> {
    let block = [
        lit(b":method", method),
        lit(b":authority", b"api.openai.com"),
        lit(b":path", path),
    ]
    .concat();
    frame(1, 0x4 | 0x1, stream, &block)
}

#[test]
fn a_queued_background_create_emits_deferred() {
    // A POST /v1/responses whose response is a queued background object: its id is deferred, not recorded.
    let head = frame(1, 0x4, 1, &lit(b":status", b"200"));
    let queued = br#"{"id":"resp_bg1","object":"response","status":"queued","background":true}"#;
    let mut conn = H2Conn::new();
    let (mut deferred, mut recorded) = (None, 0);
    {
        let mut on = |e| match e {
            H2Event::Deferred { id, matched, .. } => {
                assert_eq!(matched, MatchedBy::Host("openai"));
                deferred = Some(id);
            }
            H2Event::Recorded { .. } => recorded += 1,
            _ => {}
        };
        conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, &mut on);
        conn.feed(
            LlmDirection::Write,
            &req_full(b"POST", b"/v1/responses", 1),
            H2Gap::None,
            &mut on,
        );
        conn.feed(LlmDirection::Read, &head, H2Gap::None, &mut on);
        conn.feed(
            LlmDirection::Read,
            &frame(0, 0x1, 1, queued),
            H2Gap::None,
            &mut on,
        );
    }
    assert_eq!((deferred.as_deref(), recorded), (Some("resp_bg1"), 0));
}

#[test]
fn a_responses_poll_emits_its_result_against_the_id() {
    // A GET /v1/responses/{id} is a poll: its completed body is surfaced as the result, not recorded here.
    let head = frame(1, 0x4, 1, &lit(b":status", b"200"));
    let done = br#"{"id":"resp_bg1","object":"response","status":"completed","background":true,"usage":{"input_tokens":40,"output_tokens":120,"total_tokens":160,"input_tokens_details":{"cached_tokens":0}}}"#;
    let mut conn = H2Conn::new();
    let mut poll = None;
    {
        let mut on = |e| {
            if let H2Event::Poll { id, usage, .. } = e {
                poll = Some((id, usage.map(|u| (u.prompt_tokens, u.completion_tokens))));
            }
        };
        conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, &mut on);
        conn.feed(
            LlmDirection::Write,
            &req_full(b"GET", b"/v1/responses/resp_bg1", 1),
            H2Gap::None,
            &mut on,
        );
        conn.feed(LlmDirection::Read, &head, H2Gap::None, &mut on);
        conn.feed(
            LlmDirection::Read,
            &frame(0, 0x1, 1, done),
            H2Gap::None,
            &mut on,
        );
    }
    assert_eq!(poll, Some(("resp_bg1".into(), Some((40, 120)))));
}

fn usage(input: u64) -> SessionEvent {
    let usage = serde_json::json!({ "input_tokens": input });
    SessionEvent::Usage(Totals::from_usage(&usage).expect("usage"))
}

type SessionRun = (Vec<SessionEvent>, usize, H2Conn);

/// Session events, other events and the connection after a stream GET, its answer and `body` in `split`.
fn session_run(status: &[u8], extra: &[u8], body: &[u8], split: (usize, usize)) -> SessionRun {
    use LlmDirection::{Read, Write};
    let mut get = lit(b":method", b"GET");
    get.extend(lit(b":authority", b"api.anthropic.com"));
    get.extend(lit(b":path", b"/v1/sessions/sesn_1/events/stream"));
    let mut head = lit(b":status", status);
    head.extend([&lit(b"content-type", b"text/event-stream"), extra].concat());
    let mut server = frame(1, 0x4, 1, &head);
    server.extend(body.chunks(split.0).flat_map(|p| frame(0, 0, 1, p)));
    let (mut conn, mut events, mut other) = (H2Conn::new(), Vec::new(), 0);
    let mut on = |e| match e {
        H2Event::Session { session, event } if &*session == "sesn_1" => events.push(event),
        H2Event::Detected { .. } => {}
        _ => other += 1,
    };
    conn.feed(Write, PREFACE, H2Gap::None, &mut on);
    conn.feed(Write, &frame(1, 0x5, 1, &get), H2Gap::None, &mut on);
    for read in server.chunks(split.1) {
        conn.feed(Read, read, H2Gap::None, &mut on);
        // Only an unended line is ever held.
        assert!(conn.buffered < 128, "{}", conn.buffered);
    }
    (events, other, conn)
}

/// Reports are read at any split; an error, a coding the agent cannot undo or lost headers are not read.
#[test]
fn a_session_event_stream_hands_on_each_report_at_any_split() {
    let model = SessionEvent::Model("claude-opus-5-5".into());
    let cases: [(&[u8], _, _); 3] = [
        (b"200", vec![], vec![model, usage(100), usage(250)]),
        (b"404", vec![], vec![]),
        (b"200", lit(b"content-encoding", b"gzip, br"), vec![]),
    ];
    for (status, extra, want) in cases {
        for split in [(1, 1), (7, 13), (usize::MAX, 1), (usize::MAX, usize::MAX)] {
            let (events, other, conn) = session_run(status, &extra, SESSION_EVENTS, split);
            let got = (&events, other, conn.buffered);
            assert_eq!(got, (&want, 0, 0), "{status:?} {split:?}");
        }
    }
    let mut lost = H2Stream::open_session(Instant::now(), "sesn_1".into());
    let held = lost.data(SESSION_EVENTS, usize::MAX);
    assert_eq!((held, lost.reads_session()), (0, false));
    // An unended line past the connection's budget gives the stream up, counted once.
    let mut full = H2Stream::open_session(Instant::now(), "sesn_1".into());
    full.response_headers(Some(200), Some(b"text/event-stream"), b"");
    full.data(b"data: {", 0);
    full.data(b"\"type\"", 0);
    let stopped = SessionEvent::Dropped(Dropped::StreamStopped);
    assert_eq!(full.take_session_events(), [stopped]);
    assert!(!full.reads_session());
}

/// A gap drops the line it may have cut; idle is never swept; an end or either reset removes it uncounted.
#[test]
fn a_session_stream_survives_gaps_and_idle_and_is_never_a_call() {
    use LlmDirection::{Read, Write};
    const NEXT: &[u8] =
        b"data: {\"type\":\"session.usage\",\"usage\":{\"input_tokens\":300}}\n\ndata: {";
    let (data, next) = (frame(0, 0, 1, SESSION_EVENTS), frame(0, 0, 1, NEXT));
    let (end, reset) = (frame(0, 0x1, 1, b""), frame(3, 0, 1, &[0, 0, 0, 8]));
    // Losing the `0` of the last report would read its 250 as 25.
    let cut = data.len() - 5;
    for (dir, end) in [(Read, &end), (Read, &reset), (Write, &reset)] {
        let (mut events, mut other, mut conn) = session_run(b"200", b"", b"", (1, 1));
        let mut on = |e| match e {
            H2Event::Session { event, .. } => events.push(event),
            _ => other += 1,
        };
        conn.feed(Read, &data[..cut], H2Gap::None, &mut on);
        conn.feed(Read, &data[cut + 1..], H2Gap::Skip(1), &mut on);
        conn.feed(Read, &next, H2Gap::None, &mut on);
        let later = Instant::now() + STREAM_IDLE + Duration::from_secs(1);
        sweep_idle(
            &mut conn.streams,
            &mut conn.buffered,
            later,
            &mut Decoded::default(),
            &mut on,
        );
        assert!(conn.has_session_stream() && conn.open_streams() == 0);
        conn.feed(dir, end, H2Gap::None, &mut on);
        let model = SessionEvent::Model("claude-opus-5-5".into());
        let gap = SessionEvent::Dropped(Dropped::Gap);
        assert_eq!(events, [model, usage(100), gap, usage(300)], "{dir:?}");
        assert_eq!((conn.streams.len(), conn.buffered, other), (0, 0, 0));
    }
}

/// A stream cut by the server's reset, the idle sweep or the connection's close gives what it had reported; a
/// client reset alone changes nothing, since clients also send one after a whole answer.
#[test]
fn a_cut_stream_carries_the_usage_it_had_reported() {
    use std::io::Write;
    const START: &[u8] = b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-test\",\"usage\":{\"input_tokens\":125,\"output_tokens\":1}}}\n\n";
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(START).expect("gzip");
    gz.flush().expect("gzip");
    let tokens = |u: &UsageInfo| (u.prompt_tokens, u.completion_tokens);
    let reset = frame(3, 0, 1, &[0, 0, 0, 8]);
    for (coding, body) in [(&b""[..], START), (b"gzip", gz.get_ref())] {
        let mut head = [
            lit(b":status", b"200"),
            lit(b"content-type", b"text/event-stream"),
        ]
        .concat();
        if !coding.is_empty() {
            head.extend(lit(b"content-encoding", coding));
        }
        let reads = [frame(1, 0x4, 1, &head), frame(0, 0, 1, body)];
        let open = || conn_with_open_stream(&[&reads[0], &reads[1]]);
        let mut cut = Vec::new();
        let mut on = |e| match e {
            H2Event::Unparsed { reason, so_far, .. } => {
                cut.push((reason, so_far.as_deref().map(tokens)));
            }
            _ => panic!("only a cut stream"),
        };

        let mut conn = open();
        conn.feed(LlmDirection::Write, &reset, H2Gap::None, &mut on);
        conn.open_calls().for_each(&mut on);

        open().feed(LlmDirection::Read, &reset, H2Gap::None, &mut on);
        let mut idle = open();
        let later = Instant::now() + STREAM_IDLE + Duration::from_secs(1);
        sweep_idle(
            &mut idle.streams,
            &mut idle.buffered,
            later,
            &mut Decoded::default(),
            &mut on,
        );
        let closed = (UnparsedReason::ConnectionClosed, Some((125, 1)));
        assert_eq!(cut, [closed, closed, closed]);
    }
}

/// Streams that end together are decoded up to one whole body's limit between them: here two of 9 MB each.
#[test]
fn streams_ending_together_share_one_decode_limit() {
    use std::io::Write;
    const ENDS: [&[u8]; 2] = [
        b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-test\",\"usage\":{\"input_tokens\":125,\"output_tokens\":1}}}\n\n",
        b"data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":15}}\n\ndata: {\"type\":\"message_stop\"}\n\n",
    ];
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    for part in [ENDS[0], &b": ping\n".repeat(9 * 1024 * 1024 / 7), ENDS[1]] {
        gz.write_all(part).expect("gzip");
    }
    let body = gz.finish().expect("gzip");
    let head = [
        lit(b":status", b"200"),
        lit(b"content-type", b"text/event-stream"),
        lit(b"content-encoding", b"gzip"),
    ]
    .concat();
    let ids = [1, 3, 5];
    let open = || {
        let mut conn = H2Conn::new();
        conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, |_| {});
        for id in ids {
            conn.feed(LlmDirection::Write, &req(id), H2Gap::None, |_| {});
            let mut answer = frame(1, 0x4, id, &head);
            answer.extend(body.chunks(16384).flat_map(|c| frame(0, 0, id, c)));
            conn.feed(LlmDirection::Read, &answer, H2Gap::None, |_| {});
        }
        conn
    };
    let each = |payload: &[u8], kind, flags| ids.map(|id| frame(kind, flags, id, payload)).concat();
    let goaway = frame(7, 0, 0, &[0; 8]);
    let reset = each(&[0, 0, 0, 8], 3, 0);
    for how in [Some(each(b"", 0, 1)), Some(reset), Some(goaway), None] {
        let mut read = Vec::new();
        let mut on = |e| match e {
            H2Event::Recorded { usage, .. } => read.push(Some(usage.completion_tokens)),
            H2Event::Unparsed { so_far: None, .. } => read.push(None),
            _ => panic!("only whole calls and unread ones"),
        };
        let mut conn = open();
        match how {
            Some(end) => conn.feed(LlmDirection::Read, &end, H2Gap::None, &mut on),
            None => conn.open_calls().for_each(&mut on),
        }
        assert_eq!(read, [Some(15), Some(15), None]);
    }
}

/// The label of a gateway or shape-matched call must reach the usage recorded when its connection closes.
#[test]
fn an_open_call_keeps_how_it_matched() {
    let block = [
        lit(b":method", b"POST"),
        lit(b":authority", b"llm.internal"),
        lit(b":path", b"/v1/chat/completions"),
    ]
    .concat();
    let request = frame(1, 0x4 | 0x1, 1, &block);
    let mut conn = H2Conn::new();
    set_detect_by_shape(true);
    conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, &mut |_| {});
    conn.feed(LlmDirection::Write, &request, H2Gap::None, &mut |_| {});
    set_detect_by_shape(false);
    let matched: Vec<_> = conn
        .open_calls()
        .map(|call| match call {
            H2Event::Unparsed { matched, .. } => matched,
            _ => panic!("an unanswered call"),
        })
        .collect();
    assert_eq!(matched, [MatchedBy::Shape]);
}

/// Clients stop reading at the last event, so its stream may never see END_STREAM: the call is still a whole
/// one, timed to that event and not to the cut.
#[test]
fn a_stream_cut_after_its_last_event_is_recorded() {
    use super::super::super::test_support::es_event;
    use std::io::Write;
    const SSE: &[u8] = b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-test\",\"usage\":{\"input_tokens\":125,\"output_tokens\":1}}}\n\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":15}}\n\ndata: {\"type\":\"message_stop\"}\n\n";
    const PAUSE: Duration = Duration::from_millis(200);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(SSE).expect("gzip");
    gz.flush().expect("gzip");
    let converse = es_event(
        "metadata",
        r#"{"usage":{"inputTokens":125,"outputTokens":15,"totalTokens":140}}"#,
    );
    let sse = &b"text/event-stream"[..];
    let reset = frame(3, 0, 1, &[0, 0, 0, 8]);
    for (content_type, coding, body) in [
        (sse, &b""[..], SSE),
        (sse, b"gzip", gz.get_ref()),
        (b"application/vnd.amazon.eventstream", b"", &converse),
    ] {
        let mut head = [lit(b":status", b"200"), lit(b"content-type", content_type)].concat();
        if !coding.is_empty() {
            head.extend(lit(b"content-encoding", coding));
        }
        let reads = [frame(1, 0x4, 1, &head), frame(0, 0, 1, body)];
        let mut conns = [(); 3].map(|()| conn_with_open_stream(&[&reads[0], &reads[1]]));
        std::thread::sleep(PAUSE);
        let mut calls = Vec::new();
        let mut on = |e| match e {
            H2Event::Recorded {
                usage,
                start,
                status,
                ..
            } => {
                assert!(start.elapsed() < PAUSE);
                calls.push((usage.prompt_tokens, usage.completion_tokens, status));
            }
            _ => panic!("only a whole call"),
        };
        let [reset_conn, idle, closed] = &mut conns;
        reset_conn.feed(LlmDirection::Read, &reset, H2Gap::None, &mut on);
        assert_eq!((reset_conn.open_streams(), reset_conn.buffered), (0, 0));
        let later = Instant::now() + STREAM_IDLE + Duration::from_secs(1);
        sweep_idle(
            &mut idle.streams,
            &mut idle.buffered,
            later,
            &mut Decoded::default(),
            &mut on,
        );
        closed.feed(LlmDirection::Write, &reset, H2Gap::None, &mut on);
        closed.open_calls().for_each(&mut on);
        assert_eq!(calls, [(125, 15, Some(200)); 3]);
    }
}

/// A Gemini Decisions request head without END_STREAM; its path names no model.
fn decisions_head(stream: u32) -> Vec<u8> {
    let block = [
        lit(b":method", b"POST"),
        lit(b":authority", b"generativelanguage.googleapis.com"),
        lit(b":path", b"/v1beta/decisions"),
    ]
    .concat();
    frame(1, 0x4, stream, &block)
}

/// A Decisions answer on `stream`, naming `model` if given.
fn decisions_answer(stream: u32, model: Option<&str>) -> Vec<u8> {
    let model = model.map_or(String::new(), |m| format!("\"model\":\"{m}\","));
    let body = format!(
        "{{{model}\"usage\":{{\"total_input_tokens\":412,\"total_output_tokens\":0,\"total_tokens\":412}}}}"
    );
    [
        frame(1, 0x4, stream, &lit(b":status", b"200")),
        frame(0, 0x1, stream, body.as_bytes()),
    ]
    .concat()
}

/// A connection fed the preface, a Decisions head on stream 1 and then `writes`.
fn decisions_conn(writes: &[(&[u8], H2Gap)]) -> H2Conn {
    let mut conn = H2Conn::new();
    let start = [PREFACE.to_vec(), decisions_head(1)].concat();
    conn.feed(LlmDirection::Write, &start, H2Gap::None, |_| {});
    for (bytes, gap) in writes {
        conn.feed(LlmDirection::Write, bytes, *gap, |_| {});
    }
    conn
}

/// The model of the one call recorded once `answer` arrives; the connection must then hold nothing.
fn answered_model(mut conn: H2Conn, answer: &[u8]) -> Option<String> {
    let mut models = Vec::new();
    conn.feed(LlmDirection::Read, answer, H2Gap::None, |e| {
        if let H2Event::Recorded { usage, .. } = e {
            models.push(usage.model);
        }
    });
    assert_eq!((models.len(), conn.buffered), (1, 0));
    models.pop().flatten()
}

const DECISION: &[u8] = b"{\"model\":\"gemini-decision-1\",\"input\":\"hi\"}";

/// `DECISION` padded inside its `input` to `size` bytes.
fn decision_of(size: usize) -> Vec<u8> {
    let pad = "x".repeat(size - DECISION.len());
    format!("{{\"model\":\"gemini-decision-1\",\"input\":\"hi{pad}\"}}").into_bytes()
}

#[test]
fn a_response_without_a_model_takes_it_from_the_request_body() {
    let named = |body: &[u8]| {
        let conn = decisions_conn(&[(body, H2Gap::None)]);
        assert_eq!(conn.buffered, 0, "freed at the request's end");
        answered_model(conn, &decisions_answer(1, None))
    };
    let want = Some("gemini-decision-1".to_string());
    assert_eq!(named(&frame(0, 0x1, 1, DECISION)), want);

    // Padding that looks like JSON is not part of the body.
    let padded = [&[5][..], DECISION, b"}}}}}"].concat();
    assert_eq!(named(&frame(0, 0x8 | 0x1, 1, &padded)), want);

    // The body in one-byte frames, ended by an empty DATA frame or by trailers.
    let bytes: Vec<u8> = DECISION
        .iter()
        .flat_map(|b| frame(0, 0, 1, &[*b]))
        .collect();
    let trailers = frame(1, 0x4 | 0x1, 1, &lit(b"x-trailer", b"1"));
    for end in [frame(0, 0x1, 1, b""), trailers] {
        assert_eq!(named(&[bytes.clone(), end].concat()), want);
    }

    // One frame read a byte at a time.
    let whole = frame(0, 0x1, 1, DECISION);
    let split: Vec<_> = whole.chunks(1).map(|b| (b, H2Gap::None)).collect();
    let conn = decisions_conn(&split);
    assert_eq!(answered_model(conn, &decisions_answer(1, None)), want);

    // The response's own model wins, and a body that is not a JSON object with a model names none.
    let conn = decisions_conn(&[(&whole, H2Gap::None)]);
    let answer = decisions_answer(1, Some("gemini-decision-2"));
    assert_eq!(
        answered_model(conn, &answer).as_deref(),
        Some("gemini-decision-2")
    );
    for body in [&b"\xff\xfe"[..], b"{\"input\":{\"model\":\"m\"}}", b""] {
        assert_eq!(named(&frame(0, 0x1, 1, body)), None);
    }
}

#[test]
fn a_long_request_body_names_a_model_in_its_first_bytes() {
    let late = {
        let pad = "x".repeat(REQUEST_BODY_CAP);
        format!("{{\"input\":\"{pad}\",\"model\":\"gemini-decision-1\"}}").into_bytes()
    };
    let want = Some("gemini-decision-1");
    for (body, want) in [
        (decision_of(REQUEST_BODY_CAP - 1), want),
        (decision_of(REQUEST_BODY_CAP), want),
        (decision_of(REQUEST_BODY_CAP + 1), want),
        (decision_of(3 * REQUEST_BODY_CAP), want),
        (late, None),
    ] {
        let size = body.len();
        for step in [1000, size] {
            let frames: Vec<u8> = body
                .chunks(step)
                .flat_map(|part| frame(0, 0, 1, part))
                .collect();
            let mut conn = decisions_conn(&[(&frames, H2Gap::None)]);
            // At the cap the model is read and the bytes are freed, before the request ends.
            let held = if size < REQUEST_BODY_CAP {
                REQUEST_BODY_CAP
            } else {
                0
            };
            assert_eq!(conn.buffered, held, "{size} in {step}");
            let end = frame(0, 0x1, 1, b"");
            conn.feed(LlmDirection::Write, &end, H2Gap::None, |_| {});
            let model = answered_model(conn, &decisions_answer(1, None));
            assert_eq!(model.as_deref(), want, "{size} in {step}");
        }
    }
}

#[test]
fn an_unfinished_request_body_is_freed_when_its_stream_ends() {
    let part = frame(0, 0, 1, &DECISION[..20]);
    let rest = frame(0, 0x1, 1, &DECISION[20..]);
    let rst = frame(3, 0, 1, b"\0\0\0\x08");
    let held = || {
        let conn = decisions_conn(&[(&part, H2Gap::None)]);
        assert_eq!(
            (conn.buffered, conn.held()),
            (REQUEST_BODY_CAP, REQUEST_BODY_CAP)
        );
        conn
    };
    // The client's reset stops the body but keeps the call; the server's ends both.
    for (dir, open) in [(LlmDirection::Write, 1), (LlmDirection::Read, 0)] {
        let mut conn = held();
        conn.feed(dir, &rst, H2Gap::None, |_| {});
        assert_eq!((conn.buffered, conn.open_streams()), (0, open));
    }
    // An answer before the request's end frees it, and what the client still sends is not kept.
    let mut conn = held();
    conn.feed(
        LlmDirection::Read,
        &decisions_answer(1, None),
        H2Gap::None,
        |_| {},
    );
    conn.feed(LlmDirection::Write, &rest, H2Gap::None, |_| {});
    assert_eq!((conn.buffered, conn.open_streams()), (0, 0));
}

#[test]
fn a_request_body_is_read_up_to_its_capture_gap() {
    let named = |body: &[u8], kept: usize, lost: usize| {
        let whole = frame(0, 0x1, 1, body);
        let cut = whole.len() - body.len() + kept;
        let conn = decisions_conn(&[
            (&whole[..cut], H2Gap::None),
            (&whole[cut + lost..], H2Gap::Skip(lost)),
        ]);
        assert_eq!(conn.buffered, 0);
        answered_model(conn, &decisions_answer(1, None))
    };
    // The bytes around this hole join into valid JSON that would name the wrong model.
    let body = b"{\"model\":\"gemini-decision-1\",\"input\":\"hi\"}";
    let inside = b"{\"model\":\"gemini".len();
    assert_eq!(named(body, inside, b"-decision-1".len()), None);
    // A write over 4 KB is cut after the model.
    let long = decision_of(3 * REQUEST_BODY_CAP);
    assert_eq!(
        named(&long, REQUEST_BODY_CAP - 9, 2 * REQUEST_BODY_CAP).as_deref(),
        Some("gemini-decision-1")
    );
}

#[test]
fn request_bodies_stay_within_the_stream_count_and_the_connection_budget() {
    let part = &DECISION[..20];
    let mut conn = H2Conn::new();
    conn.feed(LlmDirection::Write, PREFACE, H2Gap::None, |_| {});
    // Twice as many unfinished requests as streams are tracked.
    for i in 0..2 * MAX_STREAMS as u32 {
        let stream = 2 * i + 1;
        let request = [decisions_head(stream), frame(0, 0, stream, part)].concat();
        conn.feed(LlmDirection::Write, &request, H2Gap::None, |_| {});
    }
    assert_eq!(conn.buffered, MAX_STREAMS * REQUEST_BODY_CAP);

    // A connection whose budget is taken by a response keeps no request body, and the call is still recorded.
    let mut s = H2Stream::open_for(
        Instant::now(),
        None,
        MatchedBy::Host("gemini"),
        "/v1beta/decisions",
    );
    assert_eq!(s.request_data(part, REQUEST_BODY_CAP - 1), 0);
    assert_eq!((s.request_data(part, usize::MAX), s.held()), (0, 0));
    // One that fits exactly is counted once, however many frames it takes.
    let mut s = H2Stream::open_for(
        Instant::now(),
        None,
        MatchedBy::Host("gemini"),
        "/v1beta/decisions",
    );
    let cap = REQUEST_BODY_CAP as isize;
    assert_eq!(s.request_data(part, REQUEST_BODY_CAP), cap);
    assert_eq!((s.request_data(part, 0), s.held()), (0, REQUEST_BODY_CAP));

    // A path that names the model needs no body.
    let path = "/model/amazon.nova-pro-v1%3A0/converse";
    let mut s = H2Stream::open_for(Instant::now(), None, MatchedBy::Host("gemini"), path);
    assert_eq!(
        (s.request_data(DECISION, usize::MAX), s.end_request()),
        (0, 0)
    );
    assert_eq!(
        s.failed_usage().model.as_deref(),
        Some("amazon.nova-pro-v1:0")
    );
}
