use serde_json::json;

use super::super::test_support::{GEMINI_ZERO_USAGE, RESPONSES_CREATED, tokens};
use super::super::{Http2Parser, Http11Parser, ProtocolParser, ResponseProgress};
use super::*;

const ANTHROPIC_SSE: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"model\":\"claude-test\",\"usage\":{\"input_tokens\":25,\"output_tokens\":1}}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":15}}\n\n",
);

// Gemini Interactions streaming: usage rides inside `interaction`, cumulative, last event wins.
const INTERACTIONS_SSE: &str = concat!(
    "event: interaction.created\n",
    "data: {\"event_id\":\"e1\",\"event_type\":\"interaction.created\",\"interaction\":{\"id\":\"int_1\",",
    "\"model\":\"gemini-3.6-flash\",\"status\":\"in_progress\",",
    "\"usage\":{\"total_input_tokens\":7,\"total_output_tokens\":0,\"total_thought_tokens\":0,\"total_cached_tokens\":0,\"total_tokens\":7}}}\n\n",
    "event: interaction.completed\n",
    "data: {\"event_id\":\"e2\",\"event_type\":\"interaction.completed\",\"interaction\":{\"id\":\"int_1\",",
    "\"model\":\"gemini-3.6-flash\",\"status\":\"completed\",",
    "\"usage\":{\"total_input_tokens\":7,\"total_output_tokens\":23,\"total_thought_tokens\":49,\"total_cached_tokens\":0,\"total_tokens\":79}}}\n\n",
);

const DONE_IN_TEXT: &str = "The stream ends with data: [DONE]";

const ANTHROPIC_SSE_CACHE_START: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"type\":\"message\",\"model\":\"claude-test\",",
    "\"usage\":{\"input_tokens\":50,\"cache_creation_input_tokens\":2000,\"cache_read_input_tokens\":100000,\"output_tokens\":1}}}\n\n",
);

fn http11_sse(body: &str) -> Vec<u8> {
    format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n{body}").into_bytes()
}

fn cache(info: &UsageInfo) -> (Option<u64>, Option<u64>) {
    (info.cache_read_tokens, info.cache_write_tokens)
}

// Groq without `stream_options.include_usage`: usage only under `x_groq` in the final chunk.
const GROQ_SSE: &str = concat!(
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"model\":\"llama-3.3-70b-versatile\",",
    "\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}],\"x_groq\":{\"id\":\"req_1\"}}\n\n",
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"model\":\"llama-3.3-70b-versatile\",",
    "\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n",
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"model\":\"llama-3.3-70b-versatile\",",
    "\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],",
    "\"x_groq\":{\"id\":\"req_1\",\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":4,\"total_tokens\":15,",
    "\"prompt_tokens_details\":{\"cached_tokens\":2}}}}\n\n",
    "data: [DONE]\n\n",
);

#[test]
fn anthropic_sse_merges_message_start_and_delta_usage() {
    let body =
        format!("{ANTHROPIC_SSE}event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n");
    let info = Http11Parser
        .parse_response(&http11_sse(&body))
        .expect("usage");
    assert_eq!((info.prompt_tokens, info.completion_tokens), (25, 15));
    assert_eq!(info.model.as_deref(), Some("claude-test"));
}

#[test]
fn anthropic_sse_delta_with_both_counts() {
    let body = concat!(
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":25,\"output_tokens\":15}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    let info = Http11Parser.parse_response(&http11_sse(body));
    assert_eq!(tokens(info), Some((25, 15)));
}

#[test]
fn anthropic_mid_output_fallback_sse_reads_served_model_from_the_iteration() {
    // Mid-output decline: message_start named the REQUESTED (declined) model, so the served
    // model must come from the fallback_message entry, not from the root.
    let body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"model\":\"claude-fable-5\",",
        "\"usage\":{\"input_tokens\":412,\"output_tokens\":0}}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"part\"}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":412,\"output_tokens\":264,",
        "\"iterations\":[{\"type\":\"message\",\"model\":\"claude-fable-5\",\"input_tokens\":535,\"output_tokens\":40},",
        "{\"type\":\"fallback_message\",\"model\":\"claude-opus-4-8\",\"input_tokens\":412,\"output_tokens\":264}]}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );
    let info = Http11Parser
        .parse_response(&http11_sse(body))
        .expect("usage");
    assert_eq!(info.model.as_deref(), Some("claude-opus-4-8"));
    assert_eq!((info.prompt_tokens, info.completion_tokens), (412, 264));
    assert_eq!(info.iterations.len(), 1);
    assert_eq!(info.iterations[0].model.as_deref(), Some("claude-fable-5"));
}

#[test]
fn anthropic_advisor_sse_counts_the_advisor_once_from_the_last_iterations() {
    // A message_delta follows each advisor result with the iterations so far; the final one lists
    // them all. The last array wins, so the advisor call is one iteration, not two.
    let body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"model\":\"claude-sonnet-5-5\",",
        "\"usage\":{\"input_tokens\":412,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"advisor_tool_result\",",
        "\"tool_use_id\":\"srvtoolu_1\",\"content\":{\"type\":\"advisor_result\",\"text\":\"data: [DONE]\"}}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":412,\"output_tokens\":89,\"iterations\":[",
        "{\"type\":\"message\",\"input_tokens\":412,\"output_tokens\":89},",
        "{\"type\":\"advisor_message\",\"model\":\"claude-opus-5-5\",\"input_tokens\":823,\"output_tokens\":1612}]}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":1760,",
        "\"cache_read_input_tokens\":412,\"output_tokens\":531,\"iterations\":[",
        "{\"type\":\"message\",\"input_tokens\":412,\"output_tokens\":89},",
        "{\"type\":\"advisor_message\",\"model\":\"claude-opus-5-5\",\"input_tokens\":823,\"output_tokens\":1612},",
        "{\"type\":\"message\",\"input_tokens\":1348,\"cache_read_input_tokens\":412,\"output_tokens\":442}]}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );
    let response = http11_sse(body);
    let head = response.len() - body.len();
    // Read as it streams, split at every byte: the mid-stream message_delta never settles the call.
    let mut progress = ResponseProgress::default();
    let mut last = None;
    for end in head..=response.len() {
        let read = Http11Parser.parse_response_from(&response[..end], &mut progress);
        if let Some(info) = &read {
            assert_eq!(info.completion_tokens, 531, "settled early at {end}");
        }
        last = read;
    }
    let info = last.expect("usage");
    assert_eq!(info.model.as_deref(), Some("claude-sonnet-5-5"));
    assert_eq!((info.prompt_tokens, info.completion_tokens), (2172, 531));
    assert_eq!(info.iterations.len(), 1);
    let advisor = &info.iterations[0];
    assert!(advisor.advisor);
    assert_eq!(advisor.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(
        (advisor.prompt_tokens, advisor.completion_tokens),
        (823, 1612)
    );
}

#[test]
fn anthropic_compaction_sse_is_read_from_either_event_that_can_carry_iterations() {
    // The API reference allows `iterations` in message_start and in message_delta; the block of a
    // compaction on demand arrives whole in content_block_start.
    let entries =
        ",\"iterations\":[{\"type\":\"compaction\",\"input_tokens\":144,\"output_tokens\":276}]";
    for (start, delta) in [("", entries), (entries, ""), (entries, entries)] {
        let body = format!(
            concat!(
                "event: message_start\n",
                "data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"m1\",\"model\":\"claude-opus-5-6\",",
                "\"usage\":{{\"input_tokens\":0,\"output_tokens\":0{start}}}}}}}\n\n",
                "event: content_block_start\n",
                "data: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"compaction\",",
                "\"content\":\"\\\"usage\\\":{{\\\"input_tokens\\\":7}} data: [DONE]\",\"signature\":\"EuYB\"}}}}\n\n",
                "event: message_delta\n",
                "data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"compaction\"}},",
                "\"usage\":{{\"input_tokens\":0,\"output_tokens\":0{delta}}}}}\n\n",
                "event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n",
            ),
            start = start,
            delta = delta
        );
        let info = Http11Parser
            .parse_response(&http11_sse(&body))
            .expect("usage");
        assert_eq!((info.prompt_tokens, info.completion_tokens), (0, 0));
        assert!(!info.is_empty());
        assert_eq!(info.iterations.len(), 1);
        let compaction = &info.iterations[0];
        assert!(compaction.compaction);
        assert_eq!(compaction.model.as_deref(), Some("claude-opus-5-6"));
        assert_eq!(
            (compaction.prompt_tokens, compaction.completion_tokens),
            (144, 276)
        );
    }
}

#[test]
fn anthropic_fallback_sse_reads_category_from_content_block_start() {
    // Declined before output: the refusal category rides a content_block_start fallback block,
    // which the cursor must capture so a billed category (here `bio`) keeps its cost.
    let body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"model\":\"claude-fable-5\",\"content\":[],",
        "\"usage\":{\"input_tokens\":412,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"fallback\",",
        "\"from\":{\"model\":\"claude-fable-5\"},\"to\":{\"model\":\"claude-opus-4-8\"},",
        "\"trigger\":{\"type\":\"refusal\",\"category\":\"bio\"}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":412,\"output_tokens\":264,",
        "\"iterations\":[{\"type\":\"message\",\"model\":\"claude-fable-5\",\"input_tokens\":535,\"output_tokens\":0},",
        "{\"type\":\"fallback_message\",\"model\":\"claude-opus-4-8\",\"input_tokens\":412,\"output_tokens\":264}]}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );
    let info = Http11Parser
        .parse_response(&http11_sse(body))
        .expect("usage");
    assert_eq!(info.model.as_deref(), Some("claude-opus-4-8"));
    assert_eq!(info.iterations.len(), 1);
    let declined = &info.iterations[0];
    assert_eq!(declined.model.as_deref(), Some("claude-fable-5"));
    assert_eq!(declined.completion_tokens, 0);
    assert!(!declined.cost_suppressed);
}

#[test]
fn anthropic_fallback_sse_suppresses_a_non_billed_before_output_decline() {
    // Same streaming shape, but `cyber` is not billed: the before-output decline keeps its
    // tokens with cost suppressed, proving the category reaches the rule through the stream.
    let body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"model\":\"claude-fable-5\",\"content\":[],",
        "\"usage\":{\"input_tokens\":412,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"fallback\",",
        "\"from\":{\"model\":\"claude-fable-5\"},\"to\":{\"model\":\"claude-opus-4-8\"},",
        "\"trigger\":{\"type\":\"refusal\",\"category\":\"cyber\"}}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":412,\"output_tokens\":264,",
        "\"iterations\":[{\"type\":\"message\",\"model\":\"claude-fable-5\",\"input_tokens\":535,\"output_tokens\":0},",
        "{\"type\":\"fallback_message\",\"model\":\"claude-opus-4-8\",\"input_tokens\":412,\"output_tokens\":264}]}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );
    let info = Http11Parser
        .parse_response(&http11_sse(body))
        .expect("usage");
    assert_eq!(info.iterations.len(), 1);
    assert!(info.iterations[0].cost_suppressed);
}

#[test]
fn gemini_interactions_sse_ends_on_completed_and_sums_output_and_thoughts() {
    let info = Http11Parser
        .parse_response(&http11_sse(INTERACTIONS_SSE))
        .expect("usage");
    // Output excludes thoughts (7 + 23 + 49 = 79 = total), so completion is 23 + 49.
    assert_eq!((info.prompt_tokens, info.completion_tokens), (7, 72));
    assert_eq!(info.thoughts_tokens, Some(49));
    assert_eq!(info.model.as_deref(), Some("gemini-3.6-flash"));
}

#[test]
fn gemini_interactions_sse_created_usage_alone_does_not_end_the_stream() {
    // Only the `interaction.created` event (cumulative usage, in_progress): no terminal marker yet.
    let created = INTERACTIONS_SSE
        .split("event: interaction.completed")
        .next()
        .expect("split yields a first element");
    assert_eq!(
        tokens(Http11Parser.parse_response(&http11_sse(created))),
        None
    );
}

#[test]
fn gemini_interactions_sse_null_usage_event_does_not_erase_earlier_usage() {
    // A status_update carrying `usage: null` must not be treated as a usage event: otherwise its
    // null would overwrite the accumulated usage, and a later completed event would still have to
    // win cleanly.
    let body = concat!(
        "event: interaction.created\n",
        "data: {\"event_id\":\"e1\",\"event_type\":\"interaction.created\",\"interaction\":{\"id\":\"int_1\",",
        "\"model\":\"gemini-3.6-flash\",\"status\":\"in_progress\",",
        "\"usage\":{\"total_input_tokens\":7,\"total_output_tokens\":0,\"total_thought_tokens\":0,\"total_cached_tokens\":0,\"total_tokens\":7}}}\n\n",
        "event: interaction.status_update\n",
        "data: {\"event_id\":\"e2\",\"event_type\":\"interaction.status_update\",\"interaction\":{\"id\":\"int_1\",\"status\":\"in_progress\",\"usage\":null}}\n\n",
        "event: interaction.completed\n",
        "data: {\"event_id\":\"e3\",\"event_type\":\"interaction.completed\",\"interaction\":{\"id\":\"int_1\",\"status\":\"completed\",",
        "\"usage\":{\"total_input_tokens\":7,\"total_output_tokens\":23,\"total_thought_tokens\":49,\"total_cached_tokens\":0,\"total_tokens\":79}}}\n\n",
    );
    let info = Http11Parser
        .parse_response(&http11_sse(body))
        .expect("usage");
    assert_eq!((info.prompt_tokens, info.completion_tokens), (7, 72));
}

#[test]
fn gemini_interactions_sse_model_text_naming_the_marker_does_not_end_early() {
    // A step event whose model text mentions interaction.completed unquoted must not end the
    // stream; only the quoted event_type token does.
    let body = concat!(
        "event: interaction.status_update\n",
        "data: {\"event_id\":\"e1\",\"event_type\":\"interaction.status_update\",\"interaction\":{\"id\":\"int_1\",",
        "\"status\":\"in_progress\",\"step\":{\"text\":\"I will send interaction.completed to finish\"}}}\n\n",
        "event: interaction.completed\n",
        "data: {\"event_id\":\"e2\",\"event_type\":\"interaction.completed\",\"interaction\":{\"id\":\"int_1\",",
        "\"model\":\"gemini-3.6-flash\",\"status\":\"completed\",",
        "\"usage\":{\"total_input_tokens\":7,\"total_output_tokens\":23,\"total_thought_tokens\":49,\"total_cached_tokens\":0,\"total_tokens\":79}}}\n\n",
    );
    let info = Http11Parser
        .parse_response(&http11_sse(body))
        .expect("usage");
    assert_eq!((info.prompt_tokens, info.completion_tokens), (7, 72));
}

#[test]
fn gemini_interactions_sse_error_event_leaves_the_call_unrecorded() {
    // The ErrorEvent (`event: error`, verbatim from the docs) aborts the call with no usage.
    let body = concat!(
        "event: error\n",
        "data: {\"error\":{\"message\":\"Deadline expired before operation could complete.\",",
        "\"code\":\"gateway_timeout\"},\"event_type\":\"error\"}\n\n",
    );
    assert_eq!(tokens(Http11Parser.parse_response(&http11_sse(body))), None);
}

#[test]
fn gemini_interactions_sse_error_event_poisons_a_later_completed() {
    // Partial usage arrived, then an error aborted the stream; a later completed event must not
    // resurrect the call, since once the stream errored its usage is no longer trusted.
    let body = concat!(
        "event: interaction.created\n",
        "data: {\"event_type\":\"interaction.created\",\"interaction\":{\"id\":\"int_1\",\"model\":\"gemini-3.6-flash\",",
        "\"status\":\"in_progress\",\"usage\":{\"total_input_tokens\":7,\"total_output_tokens\":0,\"total_tokens\":7}}}\n\n",
        "event: error\n",
        "data: {\"error\":{\"message\":\"boom\",\"code\":\"internal\"},\"event_type\":\"error\"}\n\n",
        "event: interaction.completed\n",
        "data: {\"event_type\":\"interaction.completed\",\"interaction\":{\"id\":\"int_1\",\"model\":\"gemini-3.6-flash\",",
        "\"status\":\"completed\",\"usage\":{\"total_input_tokens\":7,\"total_output_tokens\":23,\"total_thought_tokens\":49,\"total_tokens\":79}}}\n\n",
    );
    assert_eq!(tokens(Http11Parser.parse_response(&http11_sse(body))), None);
}

#[test]
fn gemini_interactions_sse_failed_completion_without_usage_records_zero() {
    // A failed interaction ends on interaction.completed with no usage object; the call is still
    // finished, recorded as zero tokens — the same as a failed Responses stream.
    let body = concat!(
        "event: interaction.completed\n",
        "data: {\"event_type\":\"interaction.completed\",\"interaction\":{\"id\":\"int_1\",",
        "\"model\":\"gemini-3.6-flash\",\"status\":\"failed\"}}\n\n",
    );
    assert_eq!(
        tokens(Http11Parser.parse_response(&http11_sse(body))),
        Some((0, 0))
    );
}

#[test]
fn gemini_interactions_sse_cancelled_or_incomplete_follows_its_usage() {
    // A cancelled or incomplete interaction is recorded from the usage it carries (a mid-stream
    // cancel keeps the tokens so far) and left unrecorded only when it has none at all, as
    // Responses treats its own incomplete and cancel rather than fabricating a zero-token call.
    for status in ["cancelled", "incomplete"] {
        let with_usage = format!(
            "event: interaction.completed\n\
             data: {{\"event_type\":\"interaction.completed\",\"interaction\":{{\"id\":\"int_1\",\
             \"model\":\"gemini-3.6-flash\",\"status\":\"{status}\",\
             \"usage\":{{\"total_input_tokens\":7,\"total_output_tokens\":5,\"total_tokens\":12}}}}}}\n\n"
        );
        assert_eq!(
            tokens(Http11Parser.parse_response(&http11_sse(&with_usage))),
            Some((7, 5)),
            "{status} with usage"
        );

        let no_usage = format!(
            "event: interaction.completed\n\
             data: {{\"event_type\":\"interaction.completed\",\"interaction\":{{\"id\":\"int_1\",\
             \"model\":\"gemini-3.6-flash\",\"status\":\"{status}\"}}}}\n\n"
        );
        assert_eq!(
            tokens(Http11Parser.parse_response(&http11_sse(&no_usage))),
            None,
            "{status} without usage"
        );
    }
}

#[test]
fn anthropic_sse_text_quoting_done_waits_for_message_stop() {
    let start = format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"m1\",\"model\":\"claude-test\",\"usage\":{{\"input_tokens\":25,\"output_tokens\":1}}}}}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"{DONE_IN_TEXT}\"}}}}\n\n"
    );
    let info = Http11Parser.parse_response(&http11_sse(&start));
    assert_eq!(tokens(info), None);

    let full = format!(
        "{start}event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"output_tokens\":15}}}}\n\n\
         event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
    );
    let info = Http11Parser.parse_response(&http11_sse(&full));
    assert_eq!(tokens(info), Some((25, 15)));
}

#[test]
fn gemini_sse_text_quoting_done_is_incomplete() {
    let body = format!(
        "data: {{\"candidates\":[{{\"content\":{{\"parts\":[{{\"text\":\"{DONE_IN_TEXT}\"}}]}}}}],\
         \"usageMetadata\":{{\"promptTokenCount\":7,\"candidatesTokenCount\":2}},\"modelVersion\":\"gemini-test\"}}\r\n\r\n"
    );
    let info = Http11Parser.parse_response(&http11_sse(&body));
    assert_eq!(tokens(info), None);
}

#[test]
fn anthropic_sse_without_message_stop_is_incomplete() {
    let info = Http11Parser.parse_response(&http11_sse(ANTHROPIC_SSE));
    assert_eq!(tokens(info), None);
}

#[test]
fn anthropic_sse_input_total_includes_cache() {
    let body = format!(
        "{ANTHROPIC_SSE_CACHE_START}event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"output_tokens\":300}}}}\n\n\
         event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
    );
    let info = Http11Parser.parse_response(&http11_sse(&body));
    assert_eq!(tokens(info), Some((102_050, 300)));
}

#[test]
fn anthropic_sse_cumulative_delta_overrides_message_start_cache() {
    let body = format!(
        "{ANTHROPIC_SSE_CACHE_START}event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"input_tokens\":60,\
         \"cache_creation_input_tokens\":2000,\"cache_read_input_tokens\":100500,\"output_tokens\":300}}}}\n\n\
         event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
    );
    let info = Http11Parser
        .parse_response(&http11_sse(&body))
        .expect("usage");
    assert_eq!((info.prompt_tokens, info.completion_tokens), (102_560, 300));
    assert_eq!(cache(&info), (Some(100_500), Some(2000)));
}

#[test]
fn anthropic_sse_null_delta_counts_keep_message_start_cache() {
    let body = format!(
        "{ANTHROPIC_SSE_CACHE_START}event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"input_tokens\":null,\
         \"cache_creation_input_tokens\":null,\"cache_read_input_tokens\":null,\"output_tokens\":300}}}}\n\n\
         event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
    );
    let info = Http11Parser
        .parse_response(&http11_sse(&body))
        .expect("usage");
    assert_eq!((info.prompt_tokens, info.completion_tokens), (102_050, 300));
    assert_eq!(cache(&info), (Some(100_000), Some(2000)));
}

#[test]
fn anthropic_sse_keeps_message_start_speed_geo_and_1h_writes() {
    // message_delta usage has no speed, inference_geo or cache_creation; null must not erase them.
    let body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":50,",
        "\"cache_creation_input_tokens\":2000,\"cache_read_input_tokens\":0,\"cache_creation\":{\"ephemeral_5m_input_tokens\":500,",
        "\"ephemeral_1h_input_tokens\":1500},\"output_tokens\":1,\"speed\":\"fast\",\"inference_geo\":\"us\"}}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":50,",
        "\"cache_creation_input_tokens\":2000,\"cache_read_input_tokens\":0,\"output_tokens\":300,\"speed\":null}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );
    let info = Http11Parser
        .parse_response(&http11_sse(body))
        .expect("usage");
    assert_eq!((info.prompt_tokens, info.completion_tokens), (2050, 300));
    assert_eq!(info.cache_write_long_ttl_tokens, Some(1500));
    assert_eq!(
        (info.speed.as_deref(), info.inference_geo.as_deref()),
        (Some("fast"), Some("us"))
    );
}

#[test]
fn responses_sse_reads_served_tier_and_cache_writes_from_response_completed() {
    let body = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"model\":\"gpt-6.1-sol\",\"service_tier\":\"auto\",",
        "\"status\":\"in_progress\",\"error\":null,\"usage\":null}}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"model\":\"gpt-6.1-sol\",\"service_tier\":\"default\",",
        "\"status\":\"completed\",\"error\":null,\"usage\":{\"input_tokens\":12000,\"output_tokens\":500,",
        "\"input_tokens_details\":{\"cached_tokens\":4000,\"cache_write_tokens\":7000,",
        "\"cache_write_tokens_details\":{\"ttl_30m_tokens\":3000,\"ttl_12h_tokens\":4000}}}}}\n\n",
    );
    let info = Http11Parser
        .parse_response(&http11_sse(body))
        .expect("usage");
    assert_eq!(cache(&info), (Some(4000), Some(7000)));
    assert_eq!(info.cache_write_long_ttl_tokens, Some(4000));
    assert_eq!(info.service_tier.as_deref(), Some("default"));
}

#[test]
fn openai_chat_sse_reads_service_tier_from_the_usage_chunk() {
    let body = concat!(
        "data: {\"model\":\"gpt-6.1-sol\",\"service_tier\":\"flex\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":null}\n\n",
        "data: {\"model\":\"gpt-6.1-sol\",\"service_tier\":\"flex\",\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2}}\n\n",
        "data: [DONE]\n\n",
    );
    let info = Http11Parser
        .parse_response(&http11_sse(body))
        .expect("usage");
    assert_eq!(info.service_tier.as_deref(), Some("flex"));
}

#[test]
fn openai_chat_sse_cached_tokens_stay_inside_prompt() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"model\":\"gpt-4o\",\"choices\":[],\"usage\":{\"prompt_tokens\":2000,\"completion_tokens\":40,",
        "\"prompt_tokens_details\":{\"cached_tokens\":1536}}}\n\n",
        "data: [DONE]\n\n",
    );
    let info = Http11Parser
        .parse_response(&http11_sse(body))
        .expect("usage");
    assert_eq!((info.prompt_tokens, info.completion_tokens), (2000, 40));
    assert_eq!(cache(&info), (Some(1536), None));
}

#[test]
fn gemini_sse_reads_cached_content_tokens() {
    let body = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"i\"}]},\"finishReason\":\"STOP\"}],",
        "\"usageMetadata\":{\"promptTokenCount\":5000,\"candidatesTokenCount\":20,\"cachedContentTokenCount\":4096},",
        "\"modelVersion\":\"gemini-test\"}\r\n\r\n",
    );
    let info = Http11Parser
        .parse_response(&http11_sse(body))
        .expect("usage");
    assert_eq!((info.prompt_tokens, info.completion_tokens), (5000, 20));
    assert_eq!(cache(&info), (Some(4096), None));
}

#[test]
fn gemini_sse_reads_usage_metadata() {
    let body = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"h\"}]}}],\"usageMetadata\":{\"promptTokenCount\":7},\"modelVersion\":\"gemini-test\"}\r\n\r\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"i\"}]},\"finishReason\":\"STOP\"}],",
        "\"usageMetadata\":{\"promptTokenCount\":7,\"candidatesTokenCount\":3},\"modelVersion\":\"gemini-test\"}\r\n\r\n",
    );
    let info = Http11Parser
        .parse_response(&http11_sse(body))
        .expect("usage");
    assert_eq!((info.prompt_tokens, info.completion_tokens), (7, 3));
    assert_eq!(info.model.as_deref(), Some("gemini-test"));
}

#[test]
fn gemini_sse_zero_output_is_recorded() {
    for finish in ["MAX_TOKENS", "STOP"] {
        let body = format!(
            "data: {{\"candidates\":[{{\"content\":{{\"role\":\"model\"}},\"finishReason\":\"{finish}\",\"index\":0}}],\
             {GEMINI_ZERO_USAGE},\"modelVersion\":\"gemini-test\"}}\r\n\r\n"
        );
        let info = Http11Parser.parse_response(&http11_sse(&body));
        assert_eq!(tokens(info), Some((1, 0)), "{finish}");
    }
}

#[test]
fn gemini_prompt_block_is_recorded_on_every_path() {
    let blocked = "{\"promptFeedback\":{\"blockReason\":\"SAFETY\"},\
        \"usageMetadata\":{\"promptTokenCount\":8,\"totalTokenCount\":8},\"modelVersion\":\"gemini-test\"}";
    let json = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{blocked}");
    let sse = http11_sse(&format!("data: {blocked}\r\n\r\n"));
    let h2 = format!("data: {blocked}\r\n\r\n");

    assert_eq!(
        tokens(Http11Parser.parse_response(json.as_bytes())),
        Some((8, 0))
    );
    assert_eq!(tokens(Http11Parser.parse_response(&sse)), Some((8, 0)));
    assert_eq!(
        tokens(Http2Parser.parse_response(h2.as_bytes())),
        Some((8, 0))
    );
}

#[test]
fn gemini_tool_use_prompt_tokens_are_recorded_on_every_path() {
    let first = "{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"\\\"toolUsePromptTokenCount\\\":1\"}]}}],\
        \"usageMetadata\":{\"promptTokenCount\":27},\"modelVersion\":\"gemini-test\"}";
    let last = "{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"i\"}]},\"finishReason\":\"STOP\"}],\
        \"usageMetadata\":{\"promptTokenCount\":27,\"candidatesTokenCount\":120,\
        \"toolUsePromptTokenCount\":10309,\"totalTokenCount\":10456},\"modelVersion\":\"gemini-test\"}";
    let json = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{last}");
    let sse = http11_sse(&format!("data: {first}\r\n\r\ndata: {last}\r\n\r\n"));
    let h2 = format!("data: {first}\r\n\r\ndata: {last}\r\n\r\n");

    let want = Some((10_336, 120));
    assert_eq!(tokens(Http11Parser.parse_response(json.as_bytes())), want);
    assert_eq!(tokens(Http11Parser.parse_response(&sse)), want);
    assert_eq!(tokens(Http2Parser.parse_response(h2.as_bytes())), want);
}

#[test]
fn gemini_sse_partial_last_event_is_incomplete() {
    let body = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"h\"}]}}],\"usageMetadata\":{\"promptTokenCount\":7,\"candidatesTokenCount\":2}}\r\n\r\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"i\"}]},\"finishReason\":\"STOP\"}],\"usageMet",
    );
    let info = Http11Parser.parse_response(&http11_sse(body));
    assert_eq!(tokens(info), None);
}

#[test]
fn responses_sse_reads_usage_from_response_completed() {
    let body = format!(
        "{RESPONSES_CREATED}event: response.completed\n\
         data: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"r1\",\"model\":\"gpt-6\",\"status\":\"completed\",\"error\":null,\
         \"usage\":{{\"input_tokens\":30,\"input_tokens_details\":{{\"cached_tokens\":5}},\"output_tokens\":9,\
         \"output_tokens_details\":{{\"reasoning_tokens\":2}},\"total_tokens\":39}}}}}}\n\n"
    );
    let info = Http11Parser
        .parse_response(&http11_sse(&body))
        .expect("usage");
    assert_eq!((info.prompt_tokens, info.completion_tokens), (30, 9));
    assert_eq!(
        (info.thoughts_tokens, info.cache_read_tokens),
        (Some(2), Some(5))
    );
    assert_eq!(info.model.as_deref(), Some("gpt-6"));
}

#[test]
fn responses_sse_incomplete_keeps_usage() {
    let body = format!(
        "{RESPONSES_CREATED}event: response.incomplete\n\
         data: {{\"type\":\"response.incomplete\",\"response\":{{\"model\":\"gpt-6\",\"status\":\"incomplete\",\"error\":null,\
         \"incomplete_details\":{{\"reason\":\"max_output_tokens\"}},\"usage\":{{\"input_tokens\":30,\"output_tokens\":16}}}}}}\n\n"
    );
    let info = Http11Parser.parse_response(&http11_sse(&body));
    assert_eq!(tokens(info), Some((30, 16)));
}

#[test]
fn responses_sse_failed_without_usage_is_error() {
    let body = format!(
        "{RESPONSES_CREATED}event: response.failed\n\
         data: {{\"type\":\"response.failed\",\"response\":{{\"model\":\"gpt-6\",\"status\":\"failed\",\
         \"error\":{{\"code\":\"server_error\",\"message\":\"boom\"}},\"usage\":null}}}}\n\n"
    );
    let info = Http11Parser.parse_response(&http11_sse(&body));
    assert_eq!(tokens(info), Some((0, 0)));
}

#[test]
fn responses_sse_without_terminal_event_is_incomplete() {
    let info = Http11Parser.parse_response(&http11_sse(RESPONSES_CREATED));
    assert_eq!(tokens(info), None);
}

#[test]
fn sse_string_response_field_keeps_top_level_usage() {
    let body = concat!(
        "data: {\"response\":\"\",\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":3}}\n\n",
        "data: [DONE]\n\n",
    );
    let info = Http11Parser.parse_response(&http11_sse(body));
    assert_eq!(tokens(info), Some((5, 3)));
}

#[test]
fn groq_sse_reads_usage_from_x_groq() {
    let info = Http11Parser
        .parse_response(&http11_sse(GROQ_SSE))
        .expect("usage");
    assert_eq!((info.prompt_tokens, info.completion_tokens), (11, 4));
    assert_eq!(info.cache_read_tokens, Some(2));
    assert_eq!(info.model.as_deref(), Some("llama-3.3-70b-versatile"));
}

#[test]
fn groq_sse_with_include_usage_keeps_the_top_level_usage() {
    let body = GROQ_SSE.replace(
        "data: [DONE]",
        concat!(
            "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"model\":\"llama-3.3-70b-versatile\",",
            "\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":4,\"total_tokens\":15}}\n\n",
            "data: [DONE]"
        ),
    );
    let info = Http11Parser
        .parse_response(&http11_sse(&body))
        .expect("usage");
    assert_eq!((info.prompt_tokens, info.completion_tokens), (11, 4));
}

#[test]
fn groq_sse_without_x_groq_usage_stays_unparsed() {
    let body = GROQ_SSE.replace("\"usage\":{", "\"usage_absent\":{");
    assert_eq!(
        tokens(Http11Parser.parse_response(&http11_sse(&body))),
        None
    );
}

// vLLM or SGLang with `stream_options.continuous_usage_stats`: cumulative usage on every chunk, and
// `"finish_reason":null` until the last one.
const CONTINUOUS_USAGE_SSE: &str = concat!(
    "data: {\"model\":\"qwen3\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"},\"finish_reason\":null}],",
    "\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":0,\"total_tokens\":12}}\n\n",
    "data: {\"model\":\"qwen3\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\": null}],",
    "\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":5,\"total_tokens\":17}}\n\n",
    "data: {\"model\":\"qwen3\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],",
    "\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":9,\"total_tokens\":21}}\n\n",
    "data: [DONE]\n\n",
);

#[test]
fn a_null_finish_reason_does_not_end_a_stream_with_usage_on_every_chunk() {
    let response = http11_sse(CONTINUOUS_USAGE_SSE);
    let head = response.len() - CONTINUOUS_USAGE_SSE.len();
    // Read as it streams: no usage until the chunk that really finishes, then its final counts.
    let mut progress = ResponseProgress::default();
    let mut seen = Vec::new();
    for end in (head..=response.len()).step_by(7).chain([response.len()]) {
        seen.push(tokens(
            Http11Parser.parse_response_from(&response[..end], &mut progress),
        ));
    }
    assert!(
        seen.iter().all(|t| t.is_none() || *t == Some((12, 9))),
        "{seen:?}"
    );
    assert_eq!(seen.last(), Some(&Some((12, 9))));
}

#[test]
fn events_are_merged_within_the_event_limit() {
    let event = |&(key, blocks, completion): &(&str, usize, u64)| {
        let content = vec![r#"{"type":"text"}"#; blocks].join(",");
        format!(
            "data: {{\"model\":\"m\",\"{key}\":[{content}],\"usage\":{{\"prompt_tokens\":11,\"completion_tokens\":{completion}}}}}\n\n"
        )
    };
    // Each block takes at least 640 bytes of the 1 MiB one event may keep.
    let half = 1024 * 1024 / 640 / 2;
    let first = ("content", half, 4);
    for (last, want) in [
        (("content", half, 5), Some((11, 5))), // replaces the first event's member
        (("content", 2 * half, 5), Some((11, 4))),
        (("agent", half, 5), None), // the merged body is over: no part of it is recorded
    ] {
        let body = format!("{}{}data: [DONE]\n\n", event(&first), event(&last));
        let usage = Http11Parser.parse_response(&http11_sse(&body));
        assert_eq!(tokens(usage), want, "{last:?}");
    }
    let escaped = event(&first).replace("\"usage", "\"\\u0075sage") + "data: [DONE]\n\n";
    let usage = Http11Parser.parse_response(&http11_sse(&escaped));
    assert_eq!(tokens(usage), Some((11, 4)));
}

#[test]
fn may_be_used_takes_a_null_usage_only_beside_a_message() {
    for (data, used) in [
        (r#"{"choices":[]}"#, false),
        (r#"{"message":{"model":"m"}}"#, false),
        (r#"{"choices":[],"usage":null}"#, false),
        (r#"{"a":{"usage":null},"usage":null}"#, false),
        (r#"{"usage":null,"message":{"model":"m"}}"#, true),
        (r#"{"message":{"model":"m","usage":null}}"#, true),
        (r#"{"a":{"usage":null},"usage":{"input_tokens":1}}"#, true),
        (r#"{"usage":{"input_tokens":1},"a":{"usage":null}}"#, true),
        (r#"{"usageMetadata":{"promptTokenCount":1}}"#, true),
        (r#"{"response":{"status":"failed","usage":null}}"#, true),
        (r#"{"content_block":{"type":"fallback"}}"#, true),
        (r#"{"\u0075sage":{"input_tokens":1}}"#, true),
    ] {
        assert_eq!(may_be_used(data), used, "{data}");
    }
}

#[test]
fn ends_stream_takes_a_finish_reason_only_with_a_value() {
    for (line, ends) in [
        (r#"data: {"choices":[{"finish_reason":null}]}"#, false),
        (r#"data: {"choices":[{"finish_reason" :  null}]}"#, false),
        (r#"data: {"choices":[{"finish_reason":"stop"}]}"#, true),
        (r#"data: {"candidates":[{"finishReason":"STOP"}]}"#, true),
        (
            r#"data: {"a":{"finish_reason":null},"b":{"finish_reason":"length"}}"#,
            true,
        ),
    ] {
        let marker = if line.contains("finishReason") {
            "\"finishReason\""
        } else {
            "\"finish_reason\""
        };
        assert_eq!(ends_stream(line, marker), ends, "{line}");
    }
}

#[test]
fn sse_fields_without_a_space_after_the_colon_are_read() {
    // The space after `data:` and `event:` is optional in SSE; some servers (Spring, in-house gateways) omit it.
    let openai = "data:{\"model\":\"gpt-4o\",\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":4}}\n\ndata:[DONE]\n\n";
    let info = Http11Parser
        .parse_response(&http11_sse(openai))
        .expect("usage");
    assert_eq!((info.prompt_tokens, info.completion_tokens), (11, 4));
    let anthropic =
        format!("{ANTHROPIC_SSE}event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n")
            .replace("data: ", "data:")
            .replace("event: ", "event:");
    let info = Http11Parser
        .parse_response(&http11_sse(&anthropic))
        .expect("usage");
    assert_eq!((info.prompt_tokens, info.completion_tokens), (25, 15));
    let mut cursor = SseCursor::default();
    read_lines(&mut cursor, b"event:error\ndata:{\"type\":\"error\"}\n\n");
    assert!(cursor.aborted);
}

#[test]
fn the_merged_weight_stays_that_of_the_whole_body() {
    let half = "x".repeat(json::EVENT_LIMIT / 2);
    let events = [
        json!({"message": {"model": "m", "usage": {"input_tokens": 25}}}),
        json!({"usage": {"output_tokens": 1, "speed": "fast"}}),
        json!({"usage": {"input_tokens": null, "speed": "standard"}}),
        json!({"usage": {"iterations": [{"type": "message"}, 1]}, "id": "a"}),
        json!({"usage": {"iterations": []}, "id": {"id": "b"}}),
        json!({"usage": "none", "id": null}),
        json!({"usage": {}}),
        json!({"x_groq": {"usage": {"prompt_tokens": 3}}}),
        json!({"response": {"status": "failed"}}),
        json!([1, 2]),
        json!({"usage": 1, "id": half}),
        json!({"usage": 1, "id": half}),
        // Over the limit from here on.
        json!({"usage": 1, "model": half}),
        json!({"usage": {"input_tokens": 1}}),
    ];
    let within = events.len() - 2;
    let mut acc = MergedUsage::default();
    for (i, event) in events.into_iter().enumerate() {
        merge_usage_event(&mut acc, event);
        let body = acc.body.as_ref().expect("merged");
        assert_eq!(acc.weight, json::weight(body), "event {i}");
        assert_eq!(body.is_null(), i >= within, "event {i}");
    }
}

/// `sse` gzip-coded as far as a client that hung up had read it: flushed, with no end of the gzip stream.
fn cut_gzip_sse(sse: &str) -> Vec<u8> {
    use std::io::Write;
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(sse.as_bytes()).expect("gzip");
    gz.flush().expect("gzip");
    let head =
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Encoding: gzip\r\n\r\n";
    [&head[..], gz.get_ref()].concat()
}

#[test]
fn a_cut_stream_gives_the_usage_each_provider_had_reported() {
    const GEMINI: &str = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"a\"}]}}],\"usageMetadata\":{\"promptTokenCount\":11,\"candidatesTokenCount\":2},\"modelVersion\":\"gemini-test\"}\n\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"b\"}]}}],\"usageMetadata\":{\"promptTokenCount\":11,\"candidatesTokenCount\":5},\"modelVersion\":\"gemini-test\"}\n\n",
    );
    const OPENAI: &str = "data: {\"model\":\"gpt-4o\",\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}],\"usage\":null}\n\n";
    let created = &INTERACTIONS_SSE[..INTERACTIONS_SSE
        .find("event: interaction.completed")
        .expect("completed event")];
    let failed = format!(
        "{ANTHROPIC_SSE_CACHE_START}event: error\ndata: {{\"type\":\"error\",\"error\":{{\"type\":\"overloaded_error\"}}}}\n\n"
    );
    for (sse, want) in [
        (ANTHROPIC_SSE_CACHE_START, Some((102_050, 1))),
        (GEMINI, Some((11, 5))),
        (created, Some((7, 0))),
        (OPENAI, None),
        (failed.as_str(), None),
    ] {
        for response in [http11_sse(sse), cut_gzip_sse(sse)] {
            let mut progress = ResponseProgress::default();
            let ended = Http11Parser.parse_response_from(&response, &mut progress);
            assert_eq!(tokens(ended), None, "{sse}");
            let cut = progress.cut_usage(&response);
            assert!(cut.as_ref().is_none_or(|c| !c.ended), "{sse}");
            assert_eq!(tokens(cut.map(|c| c.usage)), want, "{sse}");
        }
    }
    assert!(SseCursor::default().cut_usage().is_none());
}

/// A server-side fallback names its declined attempt only in the `message_delta` near the end, so a stream cut
/// after that keeps the attempt and one cut before it has the first event's counts alone.
#[test]
fn a_cut_fallback_stream_keeps_the_declined_attempt_once_reported() {
    const START: &str = concat!(
        "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-fable-5\",\"content\":[],\"usage\":{\"input_tokens\":412,\"output_tokens\":1}}}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"fallback\",\"from\":{\"model\":\"claude-fable-5\"},\"to\":{\"model\":\"claude-opus-4-8\"},\"trigger\":{\"type\":\"refusal\",\"category\":\"cyber\"}}}\n\n",
    );
    const DELTA: &str = "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":412,\"output_tokens\":264,\"iterations\":[{\"type\":\"message\",\"model\":\"claude-fable-5\",\"input_tokens\":535,\"output_tokens\":0},{\"type\":\"fallback_message\",\"model\":\"claude-opus-4-8\",\"input_tokens\":412,\"output_tokens\":264}]}}\n\n";
    let mut cursor = SseCursor::default();
    cursor.feed(START.as_bytes());
    let cut = cursor.cut_usage().expect("usage");
    assert!(!cut.ended && cut.usage.iterations.is_empty());
    assert_eq!(cut.usage.model.as_deref(), Some("claude-fable-5"));
    assert_eq!(tokens(Some(cut.usage)), Some((412, 1)));

    cursor.feed(DELTA.as_bytes());
    let cut = cursor.cut_usage().expect("usage");
    assert!(!cut.ended);
    assert_eq!(cut.usage.model.as_deref(), Some("claude-opus-4-8"));
    let [declined] = &cut.usage.iterations[..] else {
        panic!("one declined attempt: {:?}", cut.usage.iterations);
    };
    assert_eq!(declined.model.as_deref(), Some("claude-fable-5"));
    assert!(declined.cost_suppressed, "`cyber` is not billed");
    assert_eq!(tokens(Some(cut.usage)), Some((412, 264)));
}

#[test]
fn the_completed_event_of_an_image_or_transcription_stream_ends_it() {
    // An image event is megabytes of base64 with its usage after it.
    let image = "A".repeat(json::EVENT_LIMIT + 1);
    let usage = r#""usage":{"total_tokens":150,"input_tokens":50,"output_tokens":100,"input_tokens_details":{"text_tokens":10,"image_tokens":40}}"#;
    for kind in ["image_generation", "image_edit"] {
        let partial = format!(
            "event: {kind}.partial_image\ndata: {{\"type\":\"{kind}.partial_image\",\"b64_json\":\"{image}\",\"partial_image_index\":0}}\n\n"
        );
        let completed = format!(
            "event: {kind}.completed\ndata: {{\"type\":\"{kind}.completed\",\"b64_json\":\"{image}\",{usage}}}\n\n"
        );
        assert_eq!(tokens(parse_sse_body(partial.as_bytes())), None);
        let whole = partial + &completed;
        let got = tokens(parse_sse_body(whole.as_bytes()));
        assert_eq!(got, Some((50, 100)), "{kind}");
    }

    let delta =
        "data: {\"type\":\"transcript.text.delta\",\"delta\":\"\\\"transcript.text.done\\\"\"}\n\n";
    let done = "data: {\"type\":\"transcript.text.done\",\"text\":\"hi\",\"usage\":{\"type\":\"tokens\",\"input_tokens\":14,\"input_token_details\":{\"text_tokens\":0,\"audio_tokens\":14},\"output_tokens\":45,\"total_tokens\":59}}\n\n";
    let mut cursor = SseCursor::default();
    cursor.feed(delta.as_bytes());
    assert!(!cursor.ended());
    cursor.feed(done.as_bytes());
    assert_eq!(tokens(cursor.usage()), Some((14, 45)));
}

/// A stream read to its end marker without usage is not read again on each later read, until an event adds to it.
#[test]
fn usage_after_the_end_marker_is_still_read() {
    let mut cursor = SseCursor::default();
    cursor.feed(b"data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"fallback\",\"from\":{\"model\":\"m\"}}}\n\n");
    cursor.feed(b"data: {\"model\":\"m\",\"choices\":[{\"finish_reason\":\"stop\"}]}\n\n");
    assert_eq!((cursor.ended(), tokens(cursor.usage())), (true, None));
    cursor.feed(b"\n");
    assert!(cursor.no_usage.get() && cursor.usage().is_none());
    cursor.feed(b"data: {\"model\":\"m\",\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":4}}\n\n");
    assert_eq!(tokens(cursor.usage()), Some((11, 4)));
}
