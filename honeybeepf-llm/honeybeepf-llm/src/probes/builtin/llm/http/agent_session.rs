//! Claude Managed Agents sessions: the session a create call made, with the running usage totals it starts with.

use serde_json::Value;

use honeybeepf_llm_core::types::MAX_MODEL_LEN;

use super::h1;
use crate::probes::builtin::llm::agent_sessions::Totals;

/// Longest session id taken; real ones are about 30 bytes.
const MAX_ID_LEN: usize = 64;
/// The path that creates a session.
const SESSIONS: &str = "/v1/sessions";

/// The model of a session's agent: an id, or a config naming one.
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

/// Method and path without its query of a request head.
fn request_line(buffer: &[u8]) -> Option<(String, String)> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut req = httparse::Request::new(&mut headers);
    req.parse(buffer).ok()?;
    let path = req.path?;
    let path = path.split_once('?').map_or(path, |(p, _)| p);
    Some((req.method?.to_owned(), path.to_owned()))
}

/// A session this node saw created: its id, its agent's model and the totals it started with.
pub struct Created {
    pub id: Box<str>,
    pub model: Option<Box<str>>,
    pub totals: Totals,
}

/// The session a whole `POST /v1/sessions` exchange created, from its 2xx response body.
pub fn created(request: &[u8], response: &[u8]) -> Option<Created> {
    let (method, path) = request_line(request)?;
    if method != "POST" || path != SESSIONS {
        return None;
    }
    let (status, body) = h1::whole_body(response)?;
    if !(200..300).contains(&status) {
        return None;
    }
    let session: Value = serde_json::from_slice(&body).ok()?;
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
