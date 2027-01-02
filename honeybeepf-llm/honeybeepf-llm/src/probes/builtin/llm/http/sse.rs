//! Server-sent event bodies: end of stream and usage merged across events.

use std::cell::Cell;

use serde::Deserialize;
use serde_json::Value;

use honeybeepf_llm_core::types::{SseChunkDelta, UsageInfo};

use super::body::{is_responses_event, parse_response_json_value};
use super::{CutUsage, json};

/// End-of-stream markers: OpenAI `finish_reason`, Anthropic `message_stop`, Gemini `finishReason`
/// or prompt `blockReason`, OpenAI Responses, image and transcription terminal event types, Gemini
/// Interactions completion.
const SSE_END_MARKERS: [&str; 11] = [
    "\"finish_reason\"",
    "\"message_stop\"",
    "\"finishReason\"",
    "\"blockReason\"",
    "\"response.completed\"",
    "\"response.failed\"",
    "\"response.incomplete\"",
    "\"image_generation.completed\"",
    "\"image_edit.completed\"",
    "\"transcript.text.done\"",
    "\"interaction.completed\"",
];

/// Whether an event may hold usage (`usageMetadata` too), a failed status or a fallback block. OpenAI-shaped
/// chunks carry `"usage":null` until the last one; a `message` names the model even then. `\u00` may spell any of them.
fn may_be_used(data: &str) -> bool {
    let marks = ["\"failed\"", "\"fallback\"", "\\u00"];
    let mut usage = data.split("\"usage").skip(1).peekable();
    let has_usage = usage.peek().is_some();
    // Outside `any`: this search covers the whole event, so it runs once, not once per `usage`.
    usage.any(|rest| !rest.starts_with("\":null"))
        || has_usage && data.contains("\"message\"")
        || marks.iter().any(|m| data.contains(m))
}

/// Cap on captured fallback blocks per stream; a real fallback chain has a handful, so this only
/// bounds a hostile stream that sends one per event.
const MAX_FALLBACK_BLOCKS: usize = 64;

pub(super) fn parse_sse_body(body: &[u8]) -> Option<UsageInfo> {
    let mut cursor = SseCursor::default();
    cursor.feed(body);
    cursor.usage()
}

/// Whether `line` holds end marker `marker`. OpenAI-shaped chunks carry `"finish_reason":null` until the
/// last one, so a finish reason ends the stream only with a value other than null.
fn ends_stream(line: &str, marker: &str) -> bool {
    if marker != "\"finish_reason\"" && marker != "\"finishReason\"" {
        return line.contains(marker);
    }
    line.match_indices(marker).any(|(at, _)| {
        let value = line[at + marker.len()..].trim_start();
        let value = value.strip_prefix(':').unwrap_or(value).trim_start();
        !value.starts_with("null")
    })
}

/// The value of SSE field `name` on `line`: the space after the colon is optional (`data:{…}` and `data: {…}`).
fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let value = line.strip_prefix(name)?.strip_prefix(':')?;
    Some(value.strip_prefix(' ').unwrap_or(value))
}

fn read_lines(cursor: &mut SseCursor, bytes: &[u8]) {
    let text = String::from_utf8_lossy(bytes);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // `[DONE]` counts only as its own line: generated text can quote it unescaped inside a JSON string.
        if field(line, "data") == Some("[DONE]") {
            cursor.ended = true;
            cursor.done = true;
        } else if field(line, "event") == Some("error") {
            // Gemini Interactions, Anthropic Messages and OpenAI Responses all end a failed stream with
            // an `event: error` frame on an otherwise 200 response; later events are no longer trusted,
            // so nothing is recorded and the call is counted as a stream error.
            cursor.aborted = true;
        } else if !cursor.ended && SSE_END_MARKERS.iter().any(|m| ends_stream(line, m)) {
            cursor.ended = true;
        }
        if cursor.done || cursor.aborted {
            continue;
        }
        let Some(data) = field(line, "data") else {
            continue;
        };

        if !may_be_used(data) {
            continue;
        }
        let Some(val) = json::parse(data.as_bytes(), json::EVENT_LIMIT) else {
            continue;
        };

        // A server-side fallback names each declined attempt's refusal category in a
        // content_block_start fallback block.
        if cursor.fallbacks.len() < MAX_FALLBACK_BLOCKS
            && val.get("type").and_then(Value::as_str) == Some("content_block_start")
            && let Some(block) = val
                .get("content_block")
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("fallback"))
                .filter(|b| json::weight(b) <= json::EVENT_LIMIT / MAX_FALLBACK_BLOCKS)
        {
            cursor.fallbacks_weight += json::weight(block);
            cursor.fallbacks.push(block.clone());
            cursor.no_usage.set(false);
        }

        // A failed Responses or Interactions stream may end without usage; its status still has to
        // finish the call.
        let is_usage_event = SseChunkDelta::deserialize(&val).is_ok_and(|chunk| {
            chunk.has_usage()
                || groq_usage(&val)
                || chunk
                    .response
                    .as_ref()
                    .is_some_and(|r| r.get("status").and_then(Value::as_str) == Some("failed"))
                || chunk.interaction.as_ref().is_some_and(interaction_failed)
        });
        if !is_usage_event {
            continue;
        }
        merge_usage_event(&mut cursor.acc, val);
        cursor.no_usage.set(false);
    }
}

/// Groq streams usage under `x_groq` in the final chunk, and at the top level only with
/// `stream_options.include_usage`.
fn groq_usage(event: &Value) -> bool {
    event.pointer("/x_groq/usage").is_some_and(|u| !u.is_null())
}

/// A failed interaction ends the call with no usage, as a failed Responses stream does; its status
/// still has to finish the call. Cancelled or incomplete ones record from the usage they carry.
fn interaction_failed(interaction: &Value) -> bool {
    interaction.get("status").and_then(Value::as_str) == Some("failed")
}

/// Usage-bearing events merged in order.
#[derive(Default)]
pub(super) struct MergedUsage {
    pub(super) body: Option<Value>,
    /// `json::weight` of `body`, kept in step so that merging an event does not walk the whole body.
    pub(super) weight: usize,
}

/// Merge a usage-bearing event into `acc`, unwrapping Anthropic `message_start`, a Responses event,
/// a Gemini Interactions event or Groq's `x_groq` so the merged body carries usage and model at its
/// top level. Past the event limit the merged body stays null, so part of the usage is not taken for all of it.
pub(super) fn merge_usage_event(acc: &mut MergedUsage, mut val: Value) {
    if val.get("usage").is_none_or(Value::is_null)
        && let Some(usage) = val
            .pointer_mut("/x_groq/usage")
            .map(Value::take)
            .filter(|u| !u.is_null())
    {
        val["usage"] = usage;
    } else if val.get("message").is_some_and(|m| m.get("usage").is_some()) {
        val = val["message"].take();
    } else if is_responses_event(&val) {
        val = val["response"].take();
    } else if val
        .get("interaction")
        .is_some_and(|i| i.get("usage").is_some() || interaction_failed(i))
    {
        val = val["interaction"].take();
    }
    match &mut acc.body {
        Some(prev) => merge_sse_event(prev, val, &mut acc.weight),
        None => {
            acc.weight = json::weight(&val);
            acc.body = Some(val);
        }
    }
    if acc.weight > json::EVENT_LIMIT {
        acc.weight = 0;
        acc.body = Some(Value::Null);
    }
}

/// The complete lines of one SSE body read so far, so each read parses only the lines it completes.
#[derive(Default)]
pub(super) struct SseCursor {
    /// Bytes after the last newline.
    partial: Vec<u8>,
    /// An end marker or `[DONE]` was read, so the merged usage is final.
    ended: bool,
    /// `[DONE]` was read; nothing after it is merged.
    done: bool,
    /// An error event aborted the stream; the call is not recorded whatever follows.
    aborted: bool,
    /// What was merged holds no usage, so it is not read again until an event adds to it.
    no_usage: Cell<bool>,
    /// Usage-bearing events merged in order: Anthropic sends input tokens in
    /// message_start and only output tokens in message_delta.
    acc: MergedUsage,
    /// `fallback` content blocks from content_block_start, attached to the merged body so a
    /// server-side fallback's declined attempts can be matched to their refusal category.
    fallbacks: Vec<Value>,
    /// `json::weight` of `fallbacks` together.
    fallbacks_weight: usize,
}

impl SseCursor {
    /// Read the lines these bytes complete.
    pub(super) fn feed(&mut self, bytes: &[u8]) {
        // Only complete lines count: a partial last event can show its end marker before its usage.
        let Some(last) = bytes.iter().rposition(|&b| b == b'\n') else {
            self.partial.extend_from_slice(bytes);
            return;
        };
        let (complete, rest) = bytes.split_at(last + 1);
        if self.partial.is_empty() {
            read_lines(self, complete);
        } else {
            let mut joined = std::mem::take(&mut self.partial);
            joined.extend_from_slice(complete);
            read_lines(self, &joined);
            joined.clear();
            self.partial = joined;
        }
        self.partial.extend_from_slice(rest);
    }

    /// Bytes held of a line that has not ended yet.
    pub(super) fn partial_len(&self) -> usize {
        self.partial.len()
    }

    /// All the memory this cursor holds: the unended line, the merged usage and the fallback blocks.
    pub(super) fn held(&self) -> usize {
        self.partial.len() + self.acc.weight + self.fallbacks_weight
    }

    /// The stream ended on a provider `event: error` frame, so the call is counted as a stream error
    /// rather than a generic no-usage end.
    /// An end marker or `[DONE]` was read.
    pub(super) fn ended(&self) -> bool {
        self.ended
    }

    pub(super) fn errored(&self) -> bool {
        self.aborted
    }

    /// The merged usage once an end marker or `[DONE]` has been read.
    pub(super) fn usage(&self) -> Option<UsageInfo> {
        if !self.ended || self.no_usage.get() {
            return None;
        }
        let usage = self.usage_so_far();
        self.no_usage.set(usage.is_none());
        usage
    }

    /// What a stream that stopped here had reported.
    pub(super) fn cut_usage(&self) -> Option<CutUsage> {
        let ended = self.ended;
        self.usage_so_far().map(|usage| CutUsage { usage, ended })
    }

    /// The usage reported so far, final or not; none once an error event failed the call.
    fn usage_so_far(&self) -> Option<UsageInfo> {
        if self.aborted {
            return None;
        }
        if self.fallbacks.is_empty() {
            return self.acc.body.as_ref().and_then(parse_response_json_value);
        }
        // The stream carried fallback blocks; add them to `content` so the parser reads their
        // categories. Cloned only here, once the stream has ended, never per event.
        let mut acc = self.acc.body.clone()?;
        match acc.get_mut("content").and_then(Value::as_array_mut) {
            Some(content) => content.extend(self.fallbacks.iter().cloned()),
            None => {
                acc.as_object_mut()?
                    .insert("content".to_string(), Value::Array(self.fallbacks.clone()));
            }
        }
        parse_response_json_value(&acc)
    }
}

/// Overlay a later SSE event onto the accumulated one of weight `weight`, merging nested objects one level deep.
fn merge_sse_event(acc: &mut Value, update: Value, weight: &mut usize) {
    let (Some(acc), Value::Object(update)) = (acc.as_object_mut(), update) else {
        return;
    };
    for (key, value) in update {
        match (acc.get_mut(&key), value) {
            // A null count in a later event (e.g. Anthropic message_delta) must not erase an earlier one.
            (Some(Value::Object(prev)), Value::Object(next)) => {
                for (key, value) in next.into_iter().filter(|(_, v)| !v.is_null()) {
                    json::insert(prev, key, value, weight);
                }
            }
            (_, value) => json::insert(acc, key, value, weight),
        }
    }
}

#[cfg(test)]
mod tests;
