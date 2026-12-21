use super::*;

const HEAD: &str =
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";

/// A turn's events as the stream sends them: a message, a span, the usage report, then idle.
fn turn(input: u64, active: f64, cents: u64) -> String {
    format!(
        concat!(
            "event: message\r\n",
            "data: {{\"type\":\"agent.message\",\"id\":\"sevt_1\",\"content\":[{{\"type\":\"text\",\"text\":\"\\\"session.usage\\\" data: x\"}}]}}\r\n\r\n",
            "data: {{\"type\":\"span.model_request_end\",\"id\":\"sevt_2\",\"model_usage\":{{\"input_tokens\":7,\"output_tokens\":3}}}}\r\n\r\n",
            "data: {{\"type\":\"session.usage\",\"id\":\"sevt_3\",\"usage\":{{\"input_tokens\":{input},\"output_tokens\":40,",
            "\"cache_read_input_tokens\":900,\"cache_creation\":{{\"ephemeral_5m_input_tokens\":50,\"ephemeral_1h_input_tokens\":0}},",
            "\"active_seconds\":{active},\"server_tool_use\":{{\"web_search_requests\":2,\"web_fetch_requests\":1}},",
            "\"list_cost\":{{\"amount\":\"{cents}\",\"currency\":\"USD\"}}}}}}\r\n\r\n",
            "data: {{\"type\":\"session.status_idle\",\"id\":\"sevt_4\",\"stop_reason\":{{\"type\":\"end_turn\"}}}}\r\n\r\n",
        ),
        input = input,
        active = active,
        cents = cents,
    )
}

fn usage(input: u64, active: f64, cents: u64) -> SessionEvent {
    let usage = serde_json::json!({
        "input_tokens": input, "output_tokens": 40, "cache_read_input_tokens": 900,
        "cache_creation": {"ephemeral_5m_input_tokens": 50, "ephemeral_1h_input_tokens": 0},
        "active_seconds": active, "server_tool_use": {"web_search_requests": 2, "web_fetch_requests": 1},
        "list_cost": {"amount": cents.to_string(), "currency": "USD"},
    });
    SessionEvent::Usage(Totals::from_usage(&usage).expect("usage"))
}

fn chunked(body: &[u8], size: usize) -> Vec<u8> {
    let mut framed = Vec::new();
    for c in body.chunks(size) {
        framed.extend_from_slice(format!("{:x}\r\n", c.len()).as_bytes());
        framed.extend_from_slice(c);
        framed.extend_from_slice(b"\r\n");
    }
    framed
}

fn read_all(reads: &[&[u8]]) -> (Vec<SessionEvent>, bool) {
    let mut events = Vec::new();
    let mut buffered = Vec::new();
    let mut stream = None;
    let mut more = true;
    for read in reads {
        match &mut stream {
            Some(s) => more = EventStream::feed(s, read, &mut |e| events.push(e)),
            None => {
                buffered.extend_from_slice(read);
                match EventStream::start(&buffered, &mut |e| events.push(e)) {
                    Start::Waiting => {}
                    Start::Done => more = false,
                    Start::Events(s) => stream = Some(s),
                }
            }
        }
    }
    (events, more)
}

#[test]
fn usage_reports_are_read_at_every_split_of_a_chunked_stream() {
    let body = chunked(
        format!("{}{}", turn(100, 12.5, 3), turn(250, 30.0, 7)).as_bytes(),
        61,
    );
    let response = [HEAD.as_bytes(), &body].concat();
    let want = vec![usage(100, 12.5, 3), usage(250, 30.0, 7)];
    for split in 1..response.len() {
        let (first, rest) = response.split_at(split);
        let (events, more) = read_all(&[first, rest]);
        assert_eq!(events, want, "{split}");
        assert!(more, "{split}");
    }
    // The terminating chunk ends the stream.
    let (_, more) = read_all(&[&response, b"0\r\n\r\n"]);
    assert!(!more);
}

#[test]
fn an_error_answer_is_not_read() {
    let error =
        "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
    let (events, more) = read_all(&[error.as_bytes()]);
    assert!(events.is_empty() && !more);
    // A head still arriving waits.
    assert!(matches!(
        EventStream::start(b"HTTP/1.1 200 OK\r\nContent-Ty", &mut |_| {}),
        Start::Waiting
    ));
}

#[test]
fn after_lost_bytes_later_reports_are_still_read_as_raw_lines() {
    let first = [
        HEAD.as_bytes(),
        &chunked(turn(100, 1.0, 1).as_bytes(), 4096),
    ]
    .concat();
    let mut events = Vec::new();
    let Start::Events(mut stream) = EventStream::start(&first, &mut |e| events.push(e)) else {
        panic!("stream");
    };
    // A read cut short: the rest of its chunk never arrives, then whole chunks follow.
    let cut = chunked(turn(200, 2.0, 2).as_bytes(), 4096);
    assert!(stream.feed(&cut[..40], &mut |e| events.push(e)));
    assert!(stream.lost_bytes(&mut |e| events.push(e)));
    // A second gap inside the line already skipped drops no new line.
    assert!(stream.lost_bytes(&mut |e| events.push(e)));
    assert!(
        stream.feed(&chunked(turn(300, 3.0, 3).as_bytes(), 4096), &mut |e| {
            events.push(e)
        })
    );
    let gap = SessionEvent::Dropped(Dropped::Gap);
    assert_eq!(events, [usage(100, 1.0, 1), gap, usage(300, 3.0, 3)]);
}

#[test]
fn a_line_past_the_limit_is_skipped() {
    let long = format!("data: {}\n", "x".repeat(MAX_LINE + 1));
    let body = [long.as_bytes(), turn(5, 1.0, 1).as_bytes()].concat();
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
    // Counted once whether the limit passes mid-read or in the read that ends the line.
    for split in [MAX_LINE / 2, MAX_LINE + 4] {
        let (events, more) = read_all(&[head.as_bytes(), &body[..split], &body[split..]]);
        let dropped = SessionEvent::Dropped(Dropped::LineTooLong);
        assert_eq!(events, [dropped, usage(5, 1.0, 1)], "{split}");
        assert!(more);
    }
}

#[test]
fn a_coded_stream_is_decoded_but_cannot_survive_lost_bytes() {
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(turn(9, 1.0, 1).as_bytes()).expect("gzip");
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Encoding: gzip\r\nTransfer-Encoding: chunked\r\n\r\n";
    let response = [head.as_bytes(), &chunked(&gz.finish().expect("gzip"), 100)].concat();
    let mut events = Vec::new();
    let Start::Events(mut stream) = EventStream::start(&response, &mut |e| events.push(e)) else {
        panic!("stream");
    };
    assert_eq!(events, [usage(9, 1.0, 1)]);
    assert!(!stream.lost_bytes(&mut |e| events.push(e)));
    let stopped = SessionEvent::Dropped(Dropped::StreamStopped);
    assert_eq!(events, [usage(9, 1.0, 1), stopped]);
}

#[test]
fn only_session_usage_and_model_updates_are_events() {
    let model = br#"data: {"type":"session.updated","id":"sevt_5","agent":{"model":{"id":"claude-sonnet-5-5","speed":"standard"}}}"#;
    assert_eq!(
        stream_event(model),
        Some(SessionEvent::Model("claude-sonnet-5-5".into()))
    );
    let bare = br#"data:{"type":"session.updated","agent":{"model":"claude-haiku-5-5"}}"#;
    assert_eq!(
        stream_event(bare),
        Some(SessionEvent::Model("claude-haiku-5-5".into()))
    );
    // A message quoting an event type, a line that is not data.
    let quoted = br#"data: {"type":"agent.message","content":"\"session.usage\""}"#;
    assert_eq!(stream_event(quoted), None);
    assert_eq!(stream_event(b"event: session.usage"), None);
}

#[test]
fn a_stream_request_names_its_session_on_a_listed_host() {
    let get = |path: &str, host: &str| {
        stream_request(
            format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nAccept: text/event-stream\r\n\r\n")
                .as_bytes(),
        )
    };
    assert_eq!(
        get("/v1/sessions/sesn_011CZ/events/stream", "api.anthropic.com").as_deref(),
        Some("sesn_011CZ")
    );
    assert_eq!(
        get(
            "/v1/sessions/sesn_1/events/stream?beta=true",
            "api.anthropic.com"
        )
        .as_deref(),
        Some("sesn_1")
    );
    for (path, host) in [
        ("/v1/sessions/sesn_1/events/stream", "api.example.com"),
        ("/v1/sessions/sesn_1/events", "api.anthropic.com"),
        ("/v1/sessions/a/b/events/stream", "api.anthropic.com"),
        ("/v1/sessions//events/stream", "api.anthropic.com"),
    ] {
        assert_eq!(get(path, host), None, "{path} {host}");
    }
    let post =
        b"POST /v1/sessions/sesn_1/events/stream HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n";
    assert_eq!(stream_request(post), None);
}
