//! Response JSON read into a `Value` that keeps only the members some lookup names, within a memory limit.

use std::cell::Cell;
use std::collections::HashSet;
use std::fmt;

use once_cell::sync::Lazy;
use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

use honeybeepf_llm_core::providers::ProviderRegistry;

use super::registry::PROVIDER_REGISTRY;
use crate::probes::builtin::llm::agent_sessions;

/// Memory one whole response body's kept members may take while it is read.
pub(super) const BODY_LIMIT: usize = 64 * 1024 * 1024;
/// Memory for the kept members of one streamed event, and of a stream's events merged.
pub(super) const EVENT_LIMIT: usize = 1024 * 1024;

/// Memory of an object's first member, which allocates a map node for up to 11.
const FIRST_MEMBER: usize = 640;
/// Memory of each further member, its key included, with the nodes about half full.
const NEXT_MEMBER: usize = 128;
/// Memory of an array item: even a one-item array allocates four slots.
const ITEM: usize = 4 * size_of::<Value>();

/// Keys the parsers here look up by name, besides those of the provider list and the session totals.
#[rustfmt::skip]
const PARSER_KEYS: [&str; 15] = [
    "agent", "background", "content_block", "error", "id", "interaction", "message", "response",
    "serverContent", "status", "turnComplete", "usage", "usageMetadata", "x_groq",
    super::eventstream::INVOCATION_METRICS,
];

static KEYS: Lazy<HashSet<&'static str>> = Lazy::new(|| keys(&PROVIDER_REGISTRY));

/// Every key a lookup can name; members under any other key are skipped at every depth.
fn keys(registry: &ProviderRegistry) -> HashSet<&str> {
    let mut keys = HashSet::from(PARSER_KEYS);
    // Inserted one by one: `extend` would tie the set to these keys' `'static` lifetime.
    for key in agent_sessions::usage_keys() {
        keys.insert(key);
    }
    keys.extend(registry.providers.iter().flat_map(|p| p.response.keys()));
    keys
}

/// The JSON value in `json` without the members no lookup names; None if it is malformed or over `limit`.
pub(super) fn parse(json: &[u8], limit: usize) -> Option<Value> {
    let left = Cell::new(limit);
    let mut de = serde_json::Deserializer::from_slice(json);
    let value = Kept { left: &left }.deserialize(&mut de).ok()?;
    de.end().ok().map(|()| value)
}

/// About how much memory `value` holds, counted as `parse` does.
pub(super) fn weight(value: &Value) -> usize {
    match value {
        Value::String(s) => s.len(),
        Value::Array(items) => items.iter().map(|v| ITEM + weight(v)).sum(),
        Value::Object(members) => members
            .values()
            .enumerate()
            .map(|(i, v)| member(i) + weight(v))
            .sum(),
        _ => 0,
    }
}

/// Sets a member of `members`, changing `total`, the weight of the value that holds them, by the difference.
pub(super) fn insert(
    members: &mut Map<String, Value>,
    key: String,
    value: Value,
    total: &mut usize,
) {
    let index = members.len();
    *total += weight(&value);
    match members.insert(key, value) {
        Some(old) => *total -= weight(&old),
        None => *total += member(index),
    }
}

/// Memory of an object's member at position `index`.
fn member(index: usize) -> usize {
    [FIRST_MEMBER, NEXT_MEMBER][index.min(1)]
}

#[derive(Clone, Copy)]
struct Kept<'a> {
    left: &'a Cell<usize>,
}

impl Kept<'_> {
    fn spend<E: de::Error>(self, bytes: usize) -> Result<(), E> {
        let left = self.left.get().checked_sub(bytes);
        self.left
            .set(left.ok_or_else(|| E::custom("over the memory limit"))?);
        Ok(())
    }
}

impl<'de> DeserializeSeed<'de> for Kept<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Kept<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }

    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }

    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }

    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(v.into())
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Value, E> {
        self.spend(v.len())?;
        Ok(v.into())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(self)? {
            self.spend(ITEM)?;
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut members = Map::new();
        while let Some(key) = map.next_key_seed(Key)? {
            let Some(key) = key else {
                map.next_value::<IgnoredAny>()?;
                continue;
            };
            self.spend(member(members.len()))?;
            members.insert(key.to_owned(), map.next_value_seed(self)?);
        }
        Ok(Value::Object(members))
    }
}

/// Reads an object key as the known key it equals, without allocating for the others.
struct Key;

impl<'de> DeserializeSeed<'de> for Key {
    type Value = Option<&'static str>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_str(self)
    }
}

impl Visitor<'_> for Key {
    type Value = Option<&'static str>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an object key")
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
        Ok(KEYS.get(v).copied())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn members_no_lookup_names_are_skipped_at_every_depth() {
        let body = json!({
            "model": "m", "error": null, "choices": [{"index": 0}], "service_tier": "default",
            "usage": {"prompt_tokens": 7, "other": {"id": 1}, "prompt_tokens_details": {"cached_tokens": 3}},
            "content": [{"type": "text", "text": "hi"}, 1.5, -2, true],
        });
        let kept = json!({
            "model": "m", "error": null, "service_tier": "default",
            "usage": {"prompt_tokens": 7, "prompt_tokens_details": {"cached_tokens": 3}},
            "content": [{"type": "text"}, 1.5, -2, true],
        });
        assert_eq!(parse(body.to_string().as_bytes(), BODY_LIMIT), Some(kept));
        for malformed in ["", "{", r#"{"x":}"#, r#"{"model":"m"} x"#] {
            assert_eq!(parse(malformed.as_bytes(), BODY_LIMIT), None, "{malformed}");
        }
    }

    #[test]
    fn kept_members_stay_within_the_limit() {
        let body = json!({"model": "abc", "usage": {"iterations": [{"type": "message", "model": "m"}, 1]}});
        let json = body.to_string();
        let size = weight(&body);
        assert_eq!(parse(json.as_bytes(), size), Some(body));
        assert_eq!(parse(json.as_bytes(), size - 1), None);
        // A skipped member costs nothing.
        let skipped = json.replacen('{', r#"{"choices":[{"id":1},{"id":2}],"#, 1);
        assert!(parse(skipped.as_bytes(), size).is_some());
    }

    #[test]
    fn a_configured_provider_adds_the_keys_of_its_paths() {
        let registry = ProviderRegistry::from_json(
            r#"{"providers":[{"name":"p","response":{"usage_path":"meta.counts","prompt_tokens":"in.all",
                "model_path":"served.model","required_root_field":"kind"}}]}"#,
        )
        .expect("providers parse");
        let keys = keys(&registry);
        for key in "meta counts in all served model kind completion_tokens".split(' ') {
            assert!(keys.contains(key), "{key}");
        }
    }
}
