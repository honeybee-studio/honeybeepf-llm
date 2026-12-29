//! Response JSON read for its usage: a whole body, or the events of a stream.
#![no_main]

use honeybeepf_llm::probes::builtin::llm::http::{Http11Parser, ProtocolParser};
use honeybeepf_llm_fuzz::grow;
use libfuzzer_sys::fuzz_target;

const KINDS: [&str; 2] = ["application/json", "text/event-stream"];

fuzz_target!(|data: &[u8]| {
    let Some((&kind, body)) = data.split_first() else {
        return;
    };
    let kind = KINDS[usize::from(kind) % KINDS.len()];
    let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n\r\n");
    let _ = Http11Parser.parse_response(&[head.as_bytes(), &grow(body)].concat());
});
