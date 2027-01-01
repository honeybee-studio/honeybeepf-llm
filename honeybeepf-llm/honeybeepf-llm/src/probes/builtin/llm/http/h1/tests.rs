use super::super::chunk_cases;
use super::super::test_support::tokens;
use super::*;
use crate::probes::builtin::llm::processor::UnparsedReason;
use crate::telemetry::MatchedBy;

#[test]
fn chunked_sse_usage_event_split_across_chunks() {
    let ev1 = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
    let ev2a = "data: {\"model\":\"gpt-4o\",\"choices\":[],\"usa";
    let ev2b = "ge\":{\"prompt_tokens\":11,\"completion_tokens\":4}}\n\ndata: [DONE]\n\n";
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n\
         {:x}\r\n{ev1}\r\n{:x}\r\n{ev2a}\r\n{:x}\r\n{ev2b}\r\n0\r\n\r\n",
        ev1.len(),
        ev2a.len(),
        ev2b.len(),
    );
    let info = Http11Parser.parse_response(resp.as_bytes());
    assert_eq!(tokens(info), Some((11, 4)));
}

#[test]
fn chunked_sse_with_lost_bytes_falls_back_to_raw_lines() {
    let ev1 = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
    let ev2 = "data: {\"model\":\"gpt-4o\",\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":4}}\n\ndata: [DONE]\n\n";
    // The first chunk claims 40 bytes more than arrived, as after a truncated SSL_read.
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n\
         {:x}\r\n{ev1}\r\n{:x}\r\n{ev2}\r\n0\r\n\r\n",
        ev1.len() + 40,
        ev2.len(),
    );
    let info = Http11Parser.parse_response(resp.as_bytes());
    assert_eq!(tokens(info), Some((11, 4)));
}

#[test]
fn responses_create_is_detected_but_retrieval_is_not() {
    let post = b"POST /v1/responses HTTP/1.1\r\nHost: api.openai.com\r\n\r\n{\"input\":\"hi\"}";
    assert_eq!(
        Http11Parser.detect_request(post).map(|d| d.path).as_deref(),
        Some("/v1/responses")
    );
    let get = b"GET /v1/responses/r1 HTTP/1.1\r\nHost: api.openai.com\r\n\r\n";
    assert!(Http11Parser.detect_request(get).is_none());
}

#[test]
fn retrieval_gets_give_their_response_id() {
    for (req, id) in [
        (&b"GET /v1/responses/resp_1 HTTP/1.1\r\nHost: api.openai.com\r\n\r\n"[..], Some("resp_1")),
        (b"GET /v1/responses/resp_1?stream=true&starting_after=2 HTTP/1.1\r\nHost: api.openai.com\r\n\r\n", Some("resp_1")),
        (b"GET /openai/responses/resp_1?api-version=2025-04-01-preview HTTP/1.1\r\nHost: r.openai.azure.com\r\n\r\n", Some("resp_1")),
        (b"GET /v1/responses/resp_1/input_items HTTP/1.1\r\nHost: api.openai.com\r\n\r\n", None),
        (b"GET /v1/responses/resp_1 HTTP/1.1\r\nHost: noise.internal\r\n\r\n", None),
        (b"POST /v1/responses/resp_1 HTTP/1.1\r\nHost: api.openai.com\r\n\r\n", None),
        (b"GET /v1/responses/ HTTP/1.1\r\nHost: api.openai.com\r\n\r\n", None),
        (b"GET /v1/responses/resp%201 HTTP/1.1\r\nHost: api.openai.com\r\n\r\n", None),
        (b"GET /v1/responses/resp_1 HTTP/1.1\r\n\r\n", None),
    ] {
        assert_eq!(Http11Parser::retrieved_response_id(req), id, "{req:?}");
    }
}

#[test]
fn responses_compact_is_detected_but_input_tokens_is_not() {
    let compact = b"POST /v1/responses/compact HTTP/1.1\r\nHost: api.openai.com\r\n\r\n{\"model\":\"gpt-6\",\"input\":\"hi\"}";
    assert_eq!(
        Http11Parser
            .detect_request(compact)
            .map(|d| d.path)
            .as_deref(),
        Some("/v1/responses/compact")
    );
    let count = b"POST /v1/responses/input_tokens HTTP/1.1\r\nHost: api.openai.com\r\n\r\n{\"model\":\"gpt-6\",\"input\":\"hi\"}";
    assert!(Http11Parser.detect_request(count).is_none());
}

#[test]
fn images_and_transcriptions_are_detected_by_post() {
    for path in [
        "/v1/images/generations",
        "/v1/images/edits",
        "/v1/audio/transcriptions",
        "/v1/audio/translations",
    ] {
        let req = format!("POST {path} HTTP/1.1\r\nHost: api.openai.com\r\n\r\n{{}}");
        assert_eq!(
            Http11Parser
                .detect_request(req.as_bytes())
                .map(|d| d.path)
                .as_deref(),
            Some(path),
            "{path}"
        );
    }
    // Speech (TTS) is not a recorded path yet, and a GET is not a generation call.
    let tts = b"POST /v1/audio/speech HTTP/1.1\r\nHost: api.openai.com\r\n\r\n{}";
    assert!(Http11Parser.detect_request(tts).is_none());
    let get = b"GET /v1/images/generations HTTP/1.1\r\nHost: api.openai.com\r\n\r\n";
    assert!(Http11Parser.detect_request(get).is_none());
}

#[test]
fn only_post_to_a_generation_path_is_detected() {
    let post = b"POST /v1/chat/completions HTTP/1.1\r\nHost: api.openai.com\r\n\r\n{}";
    assert!(Http11Parser.detect_request(post).is_some());
    for req in [
        &b"GET /v1/chat/completions?limit=20 HTTP/1.1\r\nHost: api.openai.com\r\n\r\n"[..],
        b"GET /v1/chat/completions/chatcmpl-1 HTTP/1.1\r\nHost: api.openai.com\r\n\r\n",
        b"DELETE /v1/chat/completions/chatcmpl-1 HTTP/1.1\r\nHost: api.openai.com\r\n\r\n",
        b"POST /v1/chat/completions/chatcmpl-1 HTTP/1.1\r\nHost: api.openai.com\r\n\r\n{\"metadata\":{}}",
        b"POST /v1/messages/count_tokens HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n{}",
        b"GET /v1/messages/batches/msgbatch_01 HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n",
        b"GET /v1/messages/threads/thread_01/messages HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n",
        b"POST /v1/messages/threads/thread_01 HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n{}",
    ] {
        let line = String::from_utf8_lossy(req);
        assert!(Http11Parser.detect_request(req).is_none(), "{line}");
    }
}

#[test]
fn detected_path_leaves_out_the_query() {
    let req = b"POST /v1beta/models/m:generateContent?key=AIzaFAKE HTTP/1.1\r\nHost: generativelanguage.googleapis.com\r\n\r\n{}";
    assert_eq!(
        Http11Parser.detect_request(req).map(|d| d.path).as_deref(),
        Some("/v1beta/models/m:generateContent")
    );
}

#[test]
fn managed_agents_session_posts_are_detected_as_record_only() {
    for path in ["/v1/sessions", "/v1/sessions/sess_01/events"] {
        let req = format!("POST {path} HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n{{}}");
        let detected = Http11Parser
            .detect_request(req.as_bytes())
            .unwrap_or_else(|| panic!("{path} not detected"));
        assert_eq!(detected.path, path);
        assert_eq!(
            detected.record_only,
            Some(UnparsedReason::AgentSession),
            "{path}"
        );
    }
    // The event stream is a GET, and the Messages path stays a normal recorded call.
    let stream =
        b"GET /v1/sessions/sess_01/events/stream HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n";
    assert!(Http11Parser.detect_request(stream).is_none());
    let messages = b"POST /v1/messages HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n{}";
    let msg = Http11Parser.detect_request(messages).expect("messages");
    assert_eq!(msg.record_only, None);
}

// Shape detection: the flag gates admission (has_foreign_host) and detection (detect_request)
// of a call to a host no provider lists; recording still needs the usage shape.
#[test]
fn shape_detection_gates_unknown_host_by_path_then_usage() {
    // Unlisted host, OpenAI-compatible path (a Groq-style /openai/v1 base).
    let head = b"POST /openai/v1/chat/completions HTTP/1.1\r\nHost: api.unlisted.example\r\n\r\n{}";
    let with_usage = {
        let body = r#"{"model":"m","usage":{"prompt_tokens":5,"completion_tokens":7}}"#;
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    let no_usage = {
        let body = r#"{"model":"m"}"#;
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };

    // Off (default): the unlisted-host connection is foreign (skipped) and the request is not detected.
    super::super::set_detect_by_shape(false);
    assert!(Http11Parser::has_foreign_host(head));
    assert!(Http11Parser.detect_request(head).is_none());

    // On: the connection is kept and the request is detected by path alone.
    super::super::set_detect_by_shape(true);
    assert!(!Http11Parser::has_foreign_host(head));
    let detected = Http11Parser.detect_request(head).expect("detected by path");
    assert_eq!(detected.path, "/openai/v1/chat/completions");
    assert_eq!(detected.matched, MatchedBy::Shape);
    // A listed host is matched by its host even with the flag on.
    let listed = b"POST /v1/chat/completions HTTP/1.1\r\nHost: api.openai.com\r\n\r\n{}";
    assert_eq!(
        Http11Parser.detect_request(listed).expect("listed").matched,
        MatchedBy::Host("openai")
    );
    // Recording still needs the usage fields: present -> read, absent -> nothing, even with the flag on.
    assert_eq!(
        tokens(Http11Parser.parse_response(with_usage.as_bytes())),
        Some((5, 7))
    );
    assert!(Http11Parser.parse_response(no_usage.as_bytes()).is_none());

    super::super::set_detect_by_shape(false);
}

#[test]
fn an_unlisted_call_is_a_whole_post_head_to_an_llm_path() {
    let head = b"POST /v1/chat/completions?key=k HTTP/1.1\r\nhost: gw.example:8443\r\nAuthorization: Bearer k\r\n\r\n{}";
    assert_eq!(
        Http11Parser::unlisted_call(head),
        Some(("gw.example:8443", "/chat/completions"))
    );
    for other in [
        &b"GET /v1/chat/completions HTTP/1.1\r\nHost: gw.example\r\n\r\n"[..],
        b"POST /api/data HTTP/1.1\r\nHost: gw.example\r\n\r\n",
        b"POST /v1/chat/completions HTTP/1.1\r\nHost: api.openai.com\r\n\r\n",
        b"POST /v1/chat/completions HTTP/1.1\r\nHost: gw.exam",
        b"POST /v1/chat/completions HTTP/1.1\r\n\r\n",
        b"POST /v1/chat/completions HTTP/1.1\r\nHost: \xff\xfe\r\n\r\n",
        b"{\"path\":\"POST /v1/chat/completions\"}",
    ] {
        assert_eq!(Http11Parser::unlisted_call(other), None, "{other:?}");
    }
}

#[test]
fn request_head_needs_a_complete_http11_head() {
    assert!(Http11Parser::is_request_head(
        b"POST /v1/embeddings HTTP/1.1\r\nHost: api.openai.com\r\n\r\n{}"
    ));
    assert!(!Http11Parser::is_request_head(
        b"POST /v1/embeddings HTTP/1.1\r\nHost: api.op"
    ));
    assert!(!Http11Parser::is_request_head(
        b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"
    ));
}

fn is_complete(buffer: &[u8]) -> bool {
    Http11Parser::is_complete_response(buffer, &mut ResponseProgress::default())
}

#[test]
fn complete_response_follows_framing_after_interim_responses() {
    let complete: [&[u8]; 3] = [
        b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 2\r\n\r\nok",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n",
        b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
    ];
    for buf in complete {
        assert!(is_complete(buf), "{buf:?}");
    }
    let incomplete: [&[u8]; 4] = [
        b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\nok",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {}\n\n",
        b"HTTP/1.1 100 Continue\r\n\r\n",
    ];
    for buf in incomplete {
        assert!(!is_complete(buf), "{buf:?}");
    }
}

#[test]
fn final_response_after_interim_responses_is_parsed() {
    let json =
        r#"{"model":"gpt-4o","choices":[],"usage":{"prompt_tokens":11,"completion_tokens":4}}"#;
    let event = format!("data: {json}\n\ndata: [DONE]\n\n");
    let finals = [
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n\
             {:x}\r\n{json}\r\n0\r\n\r\n",
            json.len()
        ),
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n\
             {:x}\r\n{event}\r\n0\r\n\r\n",
            event.len()
        ),
        format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n{event}"),
    ];
    for interim in [
        "HTTP/1.1 100 Continue\r\n\r\n",
        "HTTP/1.1 103 Early Hints\r\nLink: </s.css>; rel=preload\r\n\r\nHTTP/1.1 100 Continue\r\n\r\n",
    ] {
        for last in &finals {
            let resp = format!("{interim}{last}");
            let info = Http11Parser.parse_response(resp.as_bytes());
            assert_eq!(tokens(info), Some((11, 4)), "{resp:?}");
        }
    }
}

#[test]
fn content_length_zero_is_whole_without_usage() {
    let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
    assert!(is_complete(resp));
    assert_eq!(tokens(Http11Parser.parse_response(resp)), None);
}

#[test]
fn transfer_encoding_overrides_content_length() {
    let json =
        r#"{"model":"gpt-4o","choices":[],"usage":{"prompt_tokens":11,"completion_tokens":4}}"#;
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\
         Transfer-Encoding: chunked\r\n\r\n{:x}\r\n{json}\r\n0\r\n\r\n",
        json.len()
    );
    let before_last_chunk = &resp.as_bytes()[..resp.len() - "0\r\n\r\n".len()];
    assert!(!is_complete(before_last_chunk));
    assert!(is_complete(resp.as_bytes()));
    let info = Http11Parser.parse_response(resp.as_bytes());
    assert_eq!(tokens(info), Some((11, 4)));
}

#[test]
fn chunked_on_a_later_transfer_encoding_line_frames_the_body() {
    let resp = "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\nTransfer-Encoding: chunked\r\n\r\n\
                2\r\nok\r\n0\r\n\r\n";
    assert!(!is_complete(
        &resp.as_bytes()[..resp.len() - "0\r\n\r\n".len()]
    ));
    assert!(is_complete(resp.as_bytes()));
}

#[test]
fn content_encoding_as_the_last_header_is_applied() {
    let json =
        r#"{"model":"gpt-4o","choices":[],"usage":{"prompt_tokens":11,"completion_tokens":4}}"#;
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Content-Encoding: compress\r\n\r\n{json}",
        json.len()
    );
    // An unknown coding is refused, so usage here means the last header was cut off.
    assert_eq!(tokens(Http11Parser.parse_response(resp.as_bytes())), None);
}

#[test]
fn interim_only_or_partial_head_is_neither_whole_nor_parsed() {
    for buf in [
        "HTTP/1.1 100 Continue\r\n\r\n",
        "HTTP/1.1 103 Early Hints\r\nLink: </s.css>; rel=preload\r\n\r\nHTTP/1.1 100 Continue\r\n\r\n",
        "HTTP/1.1 100 Cont",
        "HTTP/1.1 200 OK\r\nContent-Le",
        "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n",
    ] {
        assert!(!is_complete(buf.as_bytes()), "{buf:?}");
        assert_eq!(
            tokens(Http11Parser.parse_response(buf.as_bytes())),
            None,
            "{buf:?}"
        );
    }
}

#[test]
fn chunked_end_follows_chunk_sizes() {
    // The first chunk's data ends in `0\r\n`, so the bytes after it look like a last chunk.
    let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
    for last in [
        "0\r\n\r\n",
        "0;ext=1\r\n\r\n",
        "0\r\nX-Request-Id: r1\r\n\r\n",
    ] {
        let resp = format!("{head}5\r\nab0\r\n\r\n3;n=v\r\n{{}}\n\r\n{last}");
        assert!(is_complete(resp.as_bytes()), "{resp:?}");
        for cut in head.len()..resp.len() {
            let part = &resp.as_bytes()[..cut];
            assert!(!is_complete(part), "{:?}", &resp[..cut]);
        }
    }
}

#[test]
fn cloud_hosts_are_detected_on_http11() {
    let detect = |url: &str| {
        let (host, path) = url.split_at(url.find('/').unwrap_or(url.len()));
        let req = format!("POST {path} HTTP/1.1\r\nHost: {host}\r\n\r\n{{}}");
        Http11Parser.detect_request(req.as_bytes()).is_some()
    };
    assert!(detect(
        "aws-external-anthropic.us-west-2.api.aws/v1/messages"
    ));
    assert!(detect(
        "bedrock-mantle.us-east-2.api.aws:443/openai/v1/responses"
    ));
    assert!(detect(
        "bedrock-runtime.us-east-1.amazonaws.com/model/m/converse"
    ));
    assert!(detect(
        "bedrock-runtime.us-east-1.amazonaws.com/anthropic/v1/messages"
    ));
    assert!(detect(
        "claude.googleapis.com/v1/projects/p/locations/global/workspaces/w/invoke/v1/messages"
    ));
    assert!(detect("myres.services.ai.azure.com/anthropic/v1/messages"));
    assert!(detect(
        "myres.openai.azure.com/openai/responses?api-version=2025-04-01-preview"
    ));
    assert!(detect(
        "myres.openai.azure.com/openai/deployments/d1/completions?api-version=2024-10-21"
    ));
    assert!(!detect("ec2.us-west-2.api.aws/v1/messages"));
}

fn chunked(head: &str, chunks: &[&str]) -> Vec<u8> {
    let mut resp = head.as_bytes().to_vec();
    for c in chunks {
        resp.extend_from_slice(format!("{:x}\r\n{c}\r\n", c.len()).as_bytes());
    }
    resp.extend_from_slice(b"0\r\n\r\n");
    resp
}

/// Responses whose resumed parse has to match a fresh one: framings, desyncs, protocol-looking text, non-UTF-8.
fn resumable_responses() -> Vec<Vec<u8>> {
    let sse =
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
    let finish = "data: {\"choices\":[{\"delta\":{\"content\":\"quote data: [DONE] and \\\"finishReason\\\"\"},\"finish_reason\":null}]}\n\n";
    let usage = "data: {\"model\":\"gpt-4o\",\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":4}}\n\ndata: [DONE]\n\n";
    let tail = format!("\r\n{finish}\r\n{:x}\r\n{usage}\r\n0\r\n\r\n", usage.len());
    // The first size line claims 40 bytes that never arrived, as after a truncated SSL_read.
    let lost = format!("{sse}{:x}{tail}", finish.len() + 40);
    let ext = format!("{sse}{:x};x=1{tail}", finish.len());
    let mut gemini = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n".to_vec();
    gemini.extend_from_slice("data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"h\u{e9} \u{1f41d}\"}]}}],\"usageMetadata\":{\"promptTokenCount\":7}}\r\n\r\n".as_bytes());
    gemini.extend_from_slice(b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"\xff\xfe\"}]},\"finishReason\":\"STOP\"}],");
    gemini.extend_from_slice(
        b"\"usageMetadata\":{\"promptTokenCount\":7,\"candidatesTokenCount\":3}}\r\n\r\n",
    );
    let anthropic = concat!(
        "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-test\",\"usage\":{\"input_tokens\":25,\"output_tokens\":1}}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":15}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );
    let json =
        r#"{"model":"gpt-4o","choices":[],"usage":{"prompt_tokens":11,"completion_tokens":4}}"#;
    let json_head =
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n";
    vec![
        chunked(sse, &[finish, &usage[..30], &usage[30..]]),
        lost.into_bytes(),
        ext.into_bytes(),
        gemini,
        anthropic.as_bytes().to_vec(),
        chunked(json_head, &[&json[..20], &json[20..]]),
    ]
}

#[test]
fn resumed_parse_matches_a_fresh_parse_at_every_read_boundary() {
    for resp in resumable_responses() {
        let fresh = |end: usize| Http11Parser.parse_response(&resp[..end]);
        let text = String::from_utf8_lossy(&resp);
        assert!(fresh(resp.len()).is_some(), "{text}");
        let mut byte_reads = ResponseProgress::default();
        for end in 1..=resp.len() {
            let resumed = Http11Parser.parse_response_from(&resp[..end], &mut byte_reads);
            assert_eq!(resumed, fresh(end), "byte reads, at {end}: {text}");
            let mut two_reads = ResponseProgress::default();
            Http11Parser.parse_response_from(&resp[..end], &mut two_reads);
            let whole = Http11Parser.parse_response_from(&resp, &mut two_reads);
            assert_eq!(whole, fresh(resp.len()), "split at {end}: {text}");
        }
    }
}

#[test]
fn dechunker_passes_on_what_decode_chunked_body_returns() {
    let bodies: [&[u8]; 6] = [
        b"5\r\nhello\r\n3\r\n, w\r\n0\r\n\r\n",
        b"9\r\nhello\r\n3\r\n, w\r\n0\r\n\r\n",
        b"5;x=1\r\nhello\r\n0\r\n\r\n",
        b"5\r\nhello\r\n3;x=1\r\n, w\r\n0\r\n\r\n",
        b"zz\r\ndata: {}\n\n",
        b"ffffffffffffffff\r\n{}\r\n0\r\n\r\n",
    ];
    for body in bodies {
        for end in 1..=body.len() {
            let prefix = &body[..end];
            let mut got = Vec::new();
            let mut dechunker = Dechunker::default();
            for read in 1..=end {
                dechunker.advance(&prefix[..read], true, |d| got.extend_from_slice(d));
            }
            match byte_utils::decode_chunked_body(prefix) {
                std::borrow::Cow::Owned(want) => assert_eq!(got, want, "{prefix:?}"),
                // Unchanged: no CRLF yet, nothing decoded yet, or read as is.
                std::borrow::Cow::Borrowed(_) => {
                    assert!(got.is_empty() || got == prefix, "{prefix:?}: {got:?}");
                }
            }
        }
    }
}

#[test]
fn chunk_walkers_in_h1_keep_their_answers() {
    for case in chunk_cases::chunk_cases() {
        let text = String::from_utf8_lossy(case.body);
        let decoded = byte_utils::decode_chunked_body(case.body);
        assert_eq!(&*decoded, case.or_body(case.decoded), "decode {text:?}");
        assert_eq!(
            ChunkedEnd::default().reached(case.body),
            case.ended,
            "ended {text:?}"
        );
        let (want, stopped) = case.dechunked;
        for split in 0..=case.body.len() {
            let (mut dechunker, mut got) = (Dechunker::default(), Vec::new());
            dechunker.advance(&case.body[..split], true, |d| got.extend_from_slice(d));
            dechunker.advance(case.body, true, |d| got.extend_from_slice(d));
            let mut end = ChunkedEnd::default();
            end.reached(&case.body[..split]);
            assert_eq!(end.reached(case.body), case.ended, "end {split} {text:?}");
            let at = format!("dechunk split {split} {text:?}");
            assert_eq!(
                (&got[..], dechunker.stopped()),
                (case.or_body(want), stopped),
                "{at}"
            );
        }
    }
}

#[test]
fn json_array_stream_is_not_parsed_from_first_element() {
    let resp = concat!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n",
        "[{\"candidates\":[],\"usageMetadata\":{\"promptTokenCount\":9,\"candidatesTokenCount\":1}}",
    );
    let info = Http11Parser.parse_response(resp.as_bytes());
    assert_eq!(tokens(info), None);
}

#[test]
fn json_array_uses_the_last_elements_usage() {
    // Gemini streamGenerateContent without alt=sse: a closed array whose last element is the final usage.
    let body = concat!(
        "[{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"a\"}]}}],",
        "\"usageMetadata\":{\"promptTokenCount\":1,\"candidatesTokenCount\":1}},",
        "{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"b\"}]},\"finishReason\":\"STOP\"}],",
        "\"usageMetadata\":{\"promptTokenCount\":11,\"candidatesTokenCount\":4}}]",
    );
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    assert_eq!(
        tokens(Http11Parser.parse_response(resp.as_bytes())),
        Some((11, 4))
    );
}

#[test]
fn response_status_is_the_final_head_past_any_1xx() {
    let head = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 529 Overloaded\r\nContent-Length: 0\r\n\r\n";
    assert_eq!(Http11Parser::response_status(head), Some(529));
    assert_eq!(
        Http11Parser::response_status(b"HTTP/1.1 200 OK\r\n\r\n"),
        Some(200)
    );
    assert_eq!(Http11Parser::response_status(b"HTTP/1.1 4"), None);
    assert_eq!(Http11Parser::response_status(b"data: {}\n\n"), None);
}

#[test]
fn the_final_head_is_read_within_the_head_limits() {
    let last = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
    let status = |interim: usize, pad: usize| {
        let head = format!(
            "HTTP/1.1 103 Early Hints\r\nLink: {}\r\n\r\n",
            "x".repeat(pad)
        );
        let response = format!("{}{last}", head.repeat(interim));
        (
            Http11Parser::response_status(response.as_bytes()),
            response.len(),
        )
    };
    assert_eq!(status(MAX_INTERIM, 1).0, Some(200));
    assert_eq!(status(MAX_INTERIM + 1, 1).0, None);
    // The heads share one byte limit, however few they are.
    let fixed = status(1, 0).1;
    assert_eq!(status(1, MAX_HEADS_LEN - fixed), (Some(200), MAX_HEADS_LEN));
    assert_eq!(status(1, MAX_HEADS_LEN - fixed + 1).0, None);
}

#[test]
fn a_coded_body_with_no_framed_end_is_budgeted_at_its_decoded_size() {
    use std::io::Write;
    let text = "x".repeat(100_000);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(text.as_bytes()).expect("gzip");
    let body = gz.finish().expect("gzip");
    let head = "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\n";
    let spent = |body: &[u8]| {
        let response = [head.as_bytes(), b"\r\n", body].concat();
        let mut progress = ResponseProgress::default();
        let _ = Http11Parser.parse_response_from(&response, &mut progress);
        progress.rescanned
    };
    assert_eq!(spent(&body), body.len() + text.len());
    // A body cut before its coding ends costs what was decoded of it.
    assert!(spent(&body[..body.len() - 4]) > text.len());
    // The framed end is read once outside the budget, and within it from then on.
    let framed = format!("{head}Content-Length: {}\r\n\r\n", body.len());
    let response = [framed.as_bytes(), &body].concat();
    let mut progress = ResponseProgress::default();
    for want in [0, body.len() + text.len()] {
        let _ = Http11Parser.parse_response_from(&response, &mut progress);
        assert_eq!(progress.rescanned, want);
    }
}

#[test]
fn a_json_array_is_budgeted_like_an_object() {
    let object = r#"{"model":"m","choices":[],"usage":{"prompt_tokens":11,"completion_tokens":4}}"#;
    for body in [object.to_string(), format!("[{object}]")] {
        let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{body}");
        let mut progress = ResponseProgress::default();
        let info = Http11Parser.parse_response_from(response.as_bytes(), &mut progress);
        assert_eq!(tokens(info), Some((11, 4)), "{body}");
        assert_eq!(progress.rescanned, body.len(), "{body}");
    }
}

/// A chunked SSE body whose framing broke is read again whole on each read ending in the terminator; a
/// response spends at most its budget on that, while a body whose framing ends is still read.
#[test]
fn rescans_of_a_body_with_no_framed_end_are_budgeted() {
    let head =
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
    let mut buf = format!("{head}5\r\ndata:\r\nzz\r\n").into_bytes();
    let mut progress = ResponseProgress::default();
    let piece = format!("data: {}\n0\r\n\r\n", "x".repeat(64 * 1024));
    let mut reads = 0;
    while buf.len() < 4 * MAX_RESPONSE_BUFFER_SIZE / 16 {
        buf.extend_from_slice(piece.as_bytes());
        let _ = Http11Parser.parse_response_from(&buf, &mut progress);
        reads += 1;
    }
    assert!(reads > 50, "{reads}");
    let body = buf.len() - head.len();
    // Without the budget this is about reads * body / 2; with it, the budget plus one body.
    assert!(
        progress.rescanned <= RESCAN_BUDGET + 2 * body,
        "{}",
        progress.rescanned
    );

    // Past the budget, a body whose framing ended is still parsed.
    for body in [
        "Content-Length: 64\r\n\r\n{\"model\":\"m\",\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":4}}",
        "Transfer-Encoding: chunked\r\n\r\n40\r\n{\"model\":\"m\",\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":4}}\r\n0\r\n\r\n",
    ] {
        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{body}");
        let mut progress = ResponseProgress {
            rescanned: RESCAN_BUDGET + 1,
            ..ResponseProgress::default()
        };
        let info = Http11Parser.parse_response_from(resp.as_bytes(), &mut progress);
        assert_eq!(tokens(info), Some((11, 4)), "{body}");
    }
}

/// Blanks around a body with no framed end are read again on each read, so they count against the budget.
#[test]
fn blanks_around_a_body_are_budgeted() {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n";
    let blanks = " ".repeat(1000);
    for (body, want) in [(blanks.clone(), 1000), (format!("{blanks}{{ "), 1001)] {
        let response = format!("{head}{body}");
        let mut progress = ResponseProgress::default();
        for read in 1..=3 {
            let _ = Http11Parser.parse_response_from(response.as_bytes(), &mut progress);
            assert_eq!(progress.rescanned, read * want, "{body:?}");
        }
        progress.use_up_budget();
        let _ = Http11Parser.parse_response_from(response.as_bytes(), &mut progress);
        assert_eq!(progress.rescanned, RESCAN_BUDGET + 1, "{body:?}");
    }
}
