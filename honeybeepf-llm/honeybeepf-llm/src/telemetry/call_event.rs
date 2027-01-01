//! One `llm_call` log event per recorded call and per billed attempt, with the metrics' label values as fields.
//! The fields and their FOCUS columns are in `docs/en/guides/call-events.md`.

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

/// The log target of every call event.
pub const TARGET: &str = "llm_call";

pub(super) static ENABLED: AtomicBool = AtomicBool::new(false);

/// Log call events from now on.
pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

/// How a call ended.
#[derive(Clone, Copy)]
pub(super) enum End {
    Answered { latency_secs: f64, is_error: bool },
    Interrupted,
}

/// Log a call, then each billed attempt its top-level usage leaves out, as the metrics record them.
pub(super) fn log_call(
    usage: &UsageInfo,
    end: End,
    transport: Transport,
    matched: MatchedBy,
    attrs_for: impl Fn(&str, &str, Attempt) -> Vec<KeyValue>,
) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let prices = PRICES.load();
    let log = |usage: &UsageInfo, attempt, is_error, latency_secs| {
        let model = usage.model.as_deref().unwrap_or("unknown");
        let status = if is_error { "error" } else { "success" };
        let attrs = attrs_for(model, status, attempt);
        let prices = prices
            .as_deref()
            .filter(|_| !is_error && !usage.cost_suppressed);
        log_attempt(usage, &attrs, prices, latency_secs, transport, matched);
    };
    match end {
        End::Answered {
            latency_secs,
            is_error,
        } => log(usage, Attempt::Served, is_error, Some(latency_secs)),
        End::Interrupted => log(usage, Attempt::Interrupted, false, None),
    }
    for attempt in usage.iterations.iter().filter(|a| has_tokens(a)) {
        log(attempt, Attempt::of(attempt), false, None);
    }
}

/// `prices` is None for an attempt that is not billed.
fn log_attempt(
    usage: &UsageInfo,
    attrs: &[KeyValue],
    prices: Option<&Prices>,
    latency_seconds: Option<f64>,
    transport: Transport,
    matched: MatchedBy,
) {
    let label = |key: &str| {
        let attr = attrs.iter().find(|kv| kv.key.as_str() == key)?;
        Some(attr.value.as_str())
    };
    let provider = match matched {
        MatchedBy::Host(name) | MatchedBy::Gateway(name) => Some(name),
        MatchedBy::Unknown | MatchedBy::Shape => None,
    };
    let priced = prices.map(|p| p.table.cost(usage));
    let cost = priced.and_then(Result::ok);
    tracing::info!(
        target: TARGET,
        event = "llm_call",
        provider,
        model = label("model").as_deref(),
        status = label("status").as_deref(),
        attempt = label("attempt").as_deref(),
        hop = label("hop").as_deref(),
        "match" = label("match").as_deref(),
        operation = usage.operation.as_str(),
        transport = transport.as_str(),
        target_namespace = label("target.namespace").as_deref(),
        target_pod_name = label("target.pod.name").as_deref(),
        target_workload_kind = label("target.workload.kind").as_deref(),
        target_workload_name = label("target.workload.name").as_deref(),
        latency_seconds,
        prompt_tokens = usage.prompt_tokens,
        cache_read_tokens = usage.cache_read_tokens,
        cache_write_tokens = usage.cache_write_tokens,
        completion_tokens = usage.completion_tokens,
        reasoning_tokens = usage.thoughts_tokens,
        cost_usd_input = cost.map(|c| c.input),
        cost_usd_cache_read = cost.map(|c| c.cache_read),
        cost_usd_cache_write = cost.map(|c| c.cache_write),
        cost_usd_output = cost.map(|c| c.output),
        unpriced_reason = priced.and_then(Result::err).map(|why| why.as_str()),
        price_table_version = prices.map(|p| p.version.value.as_str()).as_deref(),
        "call recorded"
    );
}
