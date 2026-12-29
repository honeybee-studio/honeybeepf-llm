//! An HTTP/1.1 response arriving over several reads: as the input gives it, or the input as a gzip body.
#![no_main]

use std::io::Write;

use flate2::{Compression, write::GzEncoder};
use honeybeepf_llm::probes::builtin::llm::http::{Http11Parser, ProtocolParser, ResponseProgress};
use honeybeepf_llm_fuzz::grow;
use libfuzzer_sys::fuzz_target;

fn gzip_response(kind: &str, body: &[u8]) -> Vec<u8> {
    let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Encoding: gzip\r\n\r\n");
    let mut gzip = GzEncoder::new(head.into_bytes(), Compression::fast());
    gzip.write_all(body).expect("write to memory");
    gzip.finish().expect("write to memory")
}

fuzz_target!(|data: &[u8]| {
    let Some((&[form, reads], input)) = data.split_first_chunk() else {
        return;
    };
    let input = grow(input);
    let response = match form % 4 {
        0 | 1 => input,
        2 => gzip_response("application/json", &input),
        _ => gzip_response("text/event-stream", &input),
    };
    let step = response.len().div_ceil(usize::from(reads) + 1).max(1);
    let mut progress = ResponseProgress::default();
    // As the stream processor reads a response, up to the point where it stops looking at it.
    for end in (step..response.len()).step_by(step).chain([response.len()]) {
        let seen = &response[..end];
        if Http11Parser::heads_past_limits(seen)
            || Http11Parser
                .parse_response_from(seen, &mut progress)
                .is_some()
            || Http11Parser::is_complete_success_response(seen)
            || progress.sse_ended_cleanly(seen)
        {
            return;
        }
    }
    if progress.renew_budget() {
        let _ = Http11Parser.parse_response_from(&response, &mut progress);
    }
});
