//! HTTP parsing for LLM API traffic
//!
//! This module handles HTTP/1.1 and HTTP/2 parsing to extract
//! LLM request/response data.

pub(crate) mod agent_session;
mod body;
#[cfg(test)]
mod chunk_cases;
mod encoding;
mod eventstream;
mod h1;
mod h2;
mod json;
mod json_ends;
pub(crate) mod output_cap;
mod provider_report;
mod registry;
pub(crate) mod request_model;
mod sse;
mod sse_stream;
pub(crate) mod websocket;

// Re-export main types
pub use body::BackgroundState;
pub(crate) use h1::MAX_HEADS_LEN;
pub use h1::{Http11Parser, ResponseProgress};
pub use h2::Http2Parser;
pub(crate) use h2::{H2Conn, H2Event, looks_like_http2, starts_preface};
pub use json_ends::JsonEnds;
pub use provider_report::report_provider_config;
pub(crate) use registry::set_detect_by_shape;
pub use sse_stream::SseStream;

use honeybeepf_llm_core::{providers::ProviderConfig, types::UsageInfo};

use crate::probes::builtin::llm::processor::UnparsedReason;
pub(crate) use crate::telemetry::MatchedBy;

/// A matched LLM request: the logged path, the reason it is counted under if its provider is
/// record-only (detected but never parsed for usage), and how it was matched.
pub struct Detected {
    pub path: String,
    pub record_only: Option<UnparsedReason>,
    pub matched: MatchedBy,
}

/// What a response had reported when it stopped before its framing ended.
#[derive(Debug)]
pub struct CutUsage {
    pub usage: UsageInfo,
    /// Its last event was read, so the usage is final.
    pub ended: bool,
}

/// The reason a provider's calls are counted under instead of having their usage read, if any.
fn record_only(p: &ProviderConfig) -> Option<UnparsedReason> {
    if p.record_only {
        Some(UnparsedReason::AgentSession)
    } else if p.usage_unsupported {
        Some(UnparsedReason::UsageUnsupported)
    } else {
        None
    }
}

/// How a request matched: by a listed host (a gateway's or not), else by its path alone.
fn matched_by(by_host: Option<&'static ProviderConfig>) -> MatchedBy {
    match by_host {
        Some(p) if p.gateway => MatchedBy::Gateway(&p.name),
        Some(p) => MatchedBy::Host(&p.name),
        None => MatchedBy::Shape,
    }
}

/// Whether an HTTP status says the call failed.
pub(crate) fn is_error_status(status: u16) -> bool {
    status >= 400
}

/// Protocol-specific parser interface
pub trait ProtocolParser: Send + Sync {
    /// Detect if this buffer is an LLM request. Returns the matched path/info if yes.
    /// Uses the global PROVIDER_REGISTRY for host/path matching.
    fn detect_request(&self, buffer: &[u8]) -> Option<Detected>;

    /// Parse response buffer. Returns UsageInfo if complete.
    fn parse_response(&self, buffer: &[u8]) -> Option<UsageInfo>;

    /// Parse a response buffer that only grew since the last call with the same progress.
    fn parse_response_from(
        &self,
        buffer: &[u8],
        _progress: &mut ResponseProgress,
    ) -> Option<UsageInfo> {
        self.parse_response(buffer)
    }

    /// Whether the client writes while a response is still arriving (HTTP/2 flow control, pings).
    fn writes_during_response(&self) -> bool {
        false
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub(super) fn tokens(info: Option<UsageInfo>) -> Option<(u64, u64)> {
        info.map(|u| (u.prompt_tokens, u.completion_tokens))
    }

    /// One AWS event stream message with string headers, framed with both CRCs.
    pub(crate) fn es_message(headers: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
        let crc = |bytes: &[u8]| {
            let mut crc = flate2::Crc::new();
            crc.update(bytes);
            crc.sum().to_be_bytes()
        };
        let mut packed = Vec::new();
        for (name, value) in headers {
            packed.push(name.len() as u8);
            packed.extend_from_slice(name.as_bytes());
            packed.push(7);
            packed.extend_from_slice(&(value.len() as u16).to_be_bytes());
            packed.extend_from_slice(value.as_bytes());
        }
        let total = 12 + packed.len() + payload.len() + 4;
        let mut msg = (total as u32).to_be_bytes().to_vec();
        msg.extend_from_slice(&(packed.len() as u32).to_be_bytes());
        msg.extend_from_slice(&crc(&msg));
        msg.extend_from_slice(&packed);
        msg.extend_from_slice(payload);
        msg.extend_from_slice(&crc(&msg));
        msg
    }

    /// A Bedrock event message with a JSON payload.
    pub(crate) fn es_event(event_type: &str, payload: &str) -> Vec<u8> {
        let headers = [
            (":event-type", event_type),
            (":content-type", "application/json"),
            (":message-type", "event"),
        ];
        es_message(&headers, payload.as_bytes())
    }

    /// An invoke stream `chunk` wrapping one model-native event, with the padding Bedrock adds.
    pub(crate) fn es_chunk(model_event: &str) -> Vec<u8> {
        let bytes = base64(model_event.as_bytes());
        es_event(
            "chunk",
            &format!("{{\"bytes\":\"{bytes}\",\"p\":\"abcdefghij\"}}"),
        )
    }

    pub(crate) fn base64(bytes: &[u8]) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for group in bytes.chunks(3) {
            let n = group
                .iter()
                .enumerate()
                .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
            for i in 0..4 {
                let sextet = (n >> (18 - 6 * i)) & 63;
                out.push(if i <= group.len() {
                    char::from(ALPHABET[sextet as usize])
                } else {
                    '='
                });
            }
        }
        out
    }

    /// A Gemini streamGenerateContent array (no alt=sse) of about `size` bytes: filler elements with
    /// no usage, then a last element carrying the final usageMetadata (prompt 11, candidates 4).
    pub(super) fn gemini_array(size: usize) -> String {
        let filler = format!(
            r#"{{"candidates":[{{"content":{{"parts":[{{"text":"{}"}}]}}}}]}}"#,
            "x".repeat(2048)
        );
        let last = r#"{"candidates":[{"content":{"parts":[{"text":"done"}],"role":"model"},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":4,"thoughtsTokenCount":0},"modelVersion":"gemini-test"}"#;
        let mut body = String::from("[");
        while body.len() + last.len() + 2 < size {
            body.push_str(&filler);
            body.push(',');
        }
        body.push_str(last);
        body.push(']');
        body
    }

    /// Usage Gemini sends when nothing was generated: no `candidatesTokenCount`.
    pub(super) const GEMINI_ZERO_USAGE: &str = "\"usageMetadata\":{\"promptTokenCount\":1,\"totalTokenCount\":1,\
        \"promptTokensDetails\":[{\"modality\":\"TEXT\",\"tokenCount\":1}],\"serviceTier\":\"standard\"}";

    pub(super) const RESPONSES_CREATED: &str = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\",\"model\":\"gpt-6\",\"status\":\"in_progress\",\"error\":null,\"usage\":null}}\n\n",
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n",
    );
}

#[cfg(test)]
mod tests {
    use honeybeepf_llm_core::providers::ProviderRegistry;

    use super::*;

    #[test]
    fn test_calls_to_a_gateway_entry_are_marked_and_other_calls_are_not() {
        let registry = Box::leak(Box::new(ProviderRegistry::from_json(
            r#"{"providers": [
                {"name": "litellm", "hosts": ["litellm.ai.svc"], "paths": ["/chat/completions"], "gateway": true},
                {"name": "ollama", "hosts": ["ollama.internal"], "paths": ["/api/chat"]}
            ]}"#,
        )
        .expect("providers parse")));
        let gateway = registry.find_provider("litellm.ai.svc", "/v1/chat/completions");
        assert_eq!(matched_by(gateway), MatchedBy::Gateway("litellm"));
        let direct = registry.find_provider("ollama.internal", "/api/chat");
        assert_eq!(matched_by(direct), MatchedBy::Host("ollama"));
        assert_eq!(matched_by(None), MatchedBy::Shape);
    }
}
