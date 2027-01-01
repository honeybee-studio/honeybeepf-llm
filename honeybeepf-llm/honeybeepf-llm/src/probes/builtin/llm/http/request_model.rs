//! The model a request names, for responses that carry none (Gemini Decisions, Bedrock Converse).

use std::fmt;

use honeybeepf_llm_common::MAX_SSL_BUF_SIZE;
use honeybeepf_llm_core::types::model_name;
use serde::de::{Deserializer as _, IgnoredAny, MapAccess, Visitor};

/// Bedrock runtime operations whose path names the model: `/model/{modelId}/{operation}`.
const BEDROCK_OPERATIONS: [&str; 4] = [
    "converse",
    "converse-stream",
    "invoke",
    "invoke-with-response-stream",
];

/// Takes the first top-level `model` of a JSON object and stops there, so what follows may be cut off.
struct FirstModel<'a>(&'a mut Option<String>);

impl<'de> Visitor<'de> for FirstModel<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            if key == "model" {
                *self.0 = Some(map.next_value()?);
                break;
            }
            map.next_value::<IgnoredAny>()?;
        }
        Ok(())
    }
}

/// The model an HTTP/1.1 request names in its path or, failing that, in its JSON body. Of a body not captured
/// whole only the start is read: each write is captured up to `MAX_SSL_BUF_SIZE`, so no earlier byte is missing.
pub(crate) fn from_h1(request: &[u8]) -> Option<String> {
    let (path, body, whole) = h1_parts(request)?;
    path.and_then(from_path).or_else(|| {
        if whole {
            return from_body(body);
        }
        let start = request.get(..MAX_SSL_BUF_SIZE).unwrap_or(request);
        from_body(h1_parts(start)?.1)
    })
}

/// The path of an HTTP/1.1 request, its body as captured, and whether that is all of its `Content-Length`.
pub(crate) fn h1_parts(request: &[u8]) -> Option<(Option<&str>, &[u8], bool)> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut req = httparse::Request::new(&mut headers);
    let httparse::Status::Complete(head) = req.parse(request).ok()? else {
        return None;
    };
    let body = &request[head..];
    let len = req
        .headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case("Content-Length"))
        .and_then(|h| {
            std::str::from_utf8(h.value)
                .ok()?
                .trim()
                .parse::<usize>()
                .ok()
        });
    Some(match len {
        Some(len) => match body.get(..len) {
            Some(body) => (req.path, body, true),
            None => (req.path, body, false),
        },
        None => (req.path, body, true),
    })
}

/// The model in a Bedrock runtime path, percent-decoded. None for other paths and for ARNs, which name an
/// account's inference profile, not a model.
pub(crate) fn from_path(path: &str) -> Option<String> {
    let path = path.split_once('?').map_or(path, |(p, _)| p);
    let (id, operation) = path.strip_prefix("/model/")?.rsplit_once('/')?;
    if !BEDROCK_OPERATIONS.contains(&operation) {
        return None;
    }
    let id = percent_decode(id)?;
    if id.starts_with("arn:") {
        return None;
    }
    model_name(id)
}

/// The top-level `model` string of a JSON request body, or of its start without a hole.
pub(crate) fn from_body(body: &[u8]) -> Option<String> {
    let mut model = None;
    // An error only says that the object was not read to its end.
    let _ = serde_json::Deserializer::from_slice(body).deserialize_map(FirstModel(&mut model));
    model.and_then(model_name)
}

/// A model named by a URL query value (`?model=`, Azure `?deployment=`).
pub(crate) fn from_query(value: &str) -> Option<String> {
    percent_decode(value).and_then(model_name)
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bedrock_paths_name_the_model() {
        let id = "anthropic.claude-sonnet-4-5-20250929-v1:0";
        for op in BEDROCK_OPERATIONS {
            assert_eq!(
                from_path(&format!("/model/{id}/{op}")).as_deref(),
                Some(id),
                "{op}"
            );
        }
        assert_eq!(
            from_path("/model/us.anthropic.claude-sonnet-4-5-20250929-v1%3A0/converse").as_deref(),
            Some("us.anthropic.claude-sonnet-4-5-20250929-v1:0")
        );
    }

    #[test]
    fn other_paths_and_arns_name_none() {
        for path in [
            "/v1/chat/completions",
            "/model/m/count-tokens",
            "/model//converse/extra",
            "/model/arn%3Aaws%3Abedrock%3Aus-east-1%3A123456789012%3Aapplication-inference-profile%2Fabc/converse",
            "/model/bad%zz/converse",
        ] {
            assert_eq!(from_path(path), None, "{path}");
        }
    }

    #[test]
    fn body_model_is_read_from_the_top_level_only() {
        let decisions = br#"{"model":"gemini-decision-1","input":"Is this a refund request?","questions":{"q":{"type":"noul","instructions":"?"}}}"#;
        assert_eq!(from_body(decisions).as_deref(), Some("gemini-decision-1"));
        assert_eq!(from_body(br#"{"input":{"model":"nested"}}"#), None);
        assert_eq!(from_body(br#"{"model":{"id":"x"}}"#), None);
        assert_eq!(from_body(b"not json"), None);
    }

    #[test]
    fn a_body_cut_after_its_model_names_it() {
        let body = br#"{"input":[{"model":"nested"},"\"model\":\"text\""],"model":"gemini-decision-1","questions":{}}"#;
        let named = body
            .windows(3)
            .position(|w| w == b"-1\"")
            .map_or(0, |at| at + 3);
        for end in 0..=body.len() {
            let want = (end >= named).then_some("gemini-decision-1");
            assert_eq!(from_body(&body[..end]).as_deref(), want, "{end}");
        }
    }

    #[test]
    fn a_long_h1_body_is_read_up_to_the_first_possible_hole() {
        let head = "POST /v1beta/decisions HTTP/1.1\r\nHost: g\r\nContent-Length: 90000\r\n\r\n";
        let named = r#"{"model":"gemini-decision-1","input":""#;
        let long = format!("{head}{named}{}", "a".repeat(MAX_SSL_BUF_SIZE));
        assert_eq!(
            from_h1(long.as_bytes()).as_deref(),
            Some("gemini-decision-1")
        );
        // Past the first write's capture the bytes may be another write's, joined over a hole.
        let input = "a".repeat(MAX_SSL_BUF_SIZE);
        let late = format!(r#"{head}{{"input":"{input}","model":"gemini-decision-1","#);
        assert_eq!(from_h1(late.as_bytes()), None);
    }

    #[test]
    fn odd_model_values_are_dropped() {
        let long = format!(
            r#"{{"model":"{}"}}"#,
            "m".repeat(honeybeepf_llm_core::types::MAX_MODEL_LEN + 1)
        );
        for body in [
            long.as_str(),
            r#"{"model":""}"#,
            r#"{"model":"a b"}"#,
            r#"{"model":"a\nb"}"#,
        ] {
            assert_eq!(from_body(body.as_bytes()), None, "{body}");
        }
    }

    #[test]
    fn h1_request_uses_the_path_then_the_body() {
        let body = r#"{"model":"gemini-decision-1","input":"hi"}"#;
        let decisions = format!(
            "POST /v1beta/decisions HTTP/1.1\r\nHost: generativelanguage.googleapis.com\r\nContent-Length: {}\r\n\r\n{body}POST /next HTTP/1.1\r\n",
            body.len()
        );
        assert_eq!(
            from_h1(decisions.as_bytes()).as_deref(),
            Some("gemini-decision-1")
        );

        let no_length = format!("POST /v1beta/decisions HTTP/1.1\r\nHost: g\r\n\r\n{body}");
        assert_eq!(
            from_h1(no_length.as_bytes()).as_deref(),
            Some("gemini-decision-1")
        );

        let converse = "POST /model/amazon.nova-pro-v1%3A0/converse HTTP/1.1\r\nHost: bedrock-runtime.us-east-1.amazonaws.com\r\nContent-Length: 2\r\n\r\n{}";
        assert_eq!(
            from_h1(converse.as_bytes()).as_deref(),
            Some("amazon.nova-pro-v1:0")
        );

        let partial = "POST /v1beta/decisions HTTP/1.1\r\nContent-Length: 500\r\n\r\n{\"model\":\"gemini-decision-1\"";
        assert_eq!(
            from_h1(partial.as_bytes()).as_deref(),
            Some("gemini-decision-1")
        );
    }
}
