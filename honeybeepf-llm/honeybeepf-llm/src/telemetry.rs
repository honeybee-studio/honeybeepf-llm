//! OpenTelemetry metrics export module
//!
//! Exports eBPF metrics collected by honeybeepf-llm to OpenTelemetry Collector.
//!
//! ## Metrics Categories
//! - **LLM**: requests, tokens, latency and cost per pod, workload and model
//!
//! The endpoint is `OTEL_EXPORTER_OTLP_ENDPOINT` (the chart sets it from `output.otlp.endpoint`); unset, nothing
//! is exported.

use anyhow::{Context, Result};
use arc_swap::ArcSwapOption;
use honeybeepf_llm_core::pricing::PriceTable;
use honeybeepf_llm_core::types::{ModalityTokens, Operation, UsageInfo};
use log::{info, warn};
use opentelemetry::metrics::{Counter, Histogram, Meter, MeterProvider};
use opentelemetry::{Key, KeyValue, global};
use opentelemetry_otlp::{WithExportConfig, WithTonicConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};
use tonic::transport::{Certificate, ClientTlsConfig};

#[cfg(feature = "k8s")]
use crate::k8s::{PodInfo, UNATTRIBUTED};
use crate::probes::builtin::llm::agent_sessions::{Growth, Total};
#[cfg(feature = "k8s")]
use crate::probes::builtin::llm::coverage::Coverage;

mod call_event;
mod list_cost;
mod prices;
mod rotate;
pub use call_event::{TARGET as CALL_EVENT_TARGET, enable as enable_call_events};
pub use list_cost::ListCost;
use prices::{PriceFile, PriceInputs, inline_prices, load_prices_over, start_price_reload};

/// Metric export interval in seconds
const METRIC_EXPORT_INTERVAL_SECS: u64 = 30;
/// Prometheus scrape interval in seconds: the bundled one's, and Prometheus's default.
const SCRAPE_INTERVAL_SECS: u64 = 60;
/// Longest hold of a new series at 0. Under `rotate::ACTIVE_WINDOW_SECS`, so a held series is always carried over.
const MAX_FIRST_VALUE_HOLD: Duration = Duration::from_secs(600);
/// Set by `init_metrics`; unset is no hold.
static FIRST_VALUE_HOLD: OnceLock<Duration> = OnceLock::new();

/// `honeybeepf_llm_latency_seconds` bucket bounds; the SDK default is millisecond-scale (0, 5, 10, … 10000).
const LLM_LATENCY_BOUNDARIES_SECS: [f64; 18] = [
    0.1, 0.25, 0.5, 1.0, 2.0, 3.0, 5.0, 7.5, 10.0, 15.0, 20.0, 30.0, 45.0, 60.0, 90.0, 120.0,
    180.0, 300.0,
];

/// The metrics of the current provider; replaced when the provider is rebuilt (see `rotate`).
static METRICS: ArcSwapOption<HoneyBeeMetrics> = ArcSwapOption::const_empty();

/// The price table behind the cost metrics and each call's log line; loaded with or without an OTLP endpoint.
static PRICES: LazyLock<Arc<ArcSwapOption<Prices>>> = LazyLock::new(Default::default);

/// The current MeterProvider, for the rebuild and for graceful shutdown.
static METER_PROVIDER: Mutex<Option<SdkMeterProvider>> = Mutex::new(None);

/// Global active probes count (for ObservableGauge callback)
static ACTIVE_PROBES: OnceLock<RwLock<HashMap<String, u64>>> = OnceLock::new();

fn active_probes_map() -> &'static RwLock<HashMap<String, u64>> {
    ACTIVE_PROBES.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Pods per workload and TLS state, from the LLM probe's coverage scan (`honeybeepf_llm_tls_coverage_pods`).
#[cfg(feature = "k8s")]
static TLS_COVERAGE: OnceLock<std::sync::Mutex<Coverage>> = OnceLock::new();

#[cfg(feature = "k8s")]
pub(crate) fn tls_coverage() -> &'static std::sync::Mutex<Coverage> {
    TLS_COVERAGE.get_or_init(Default::default)
}

#[cfg(feature = "k8s")]
fn register_tls_coverage(meter: &Meter) {
    let _gauge = meter
        .u64_observable_gauge("honeybeepf_llm_tls_coverage_pods")
        .with_description(
            "Pods on the node by whether the TLS probes can read their calls (tls: hooked, \
             openssl_not_hooked, go, java, other)",
        )
        // No unit: the Prometheus exporter would append it to the name.
        .with_callback(|observer| {
            let Ok(coverage) = tls_coverage().lock() else {
                return;
            };
            for ((namespace, kind, name, tls), pods) in coverage.iter() {
                observer.observe(
                    *pods,
                    &[
                        KeyValue::new("target.namespace", namespace.clone()),
                        KeyValue::new("target.workload.kind", kind.clone()),
                        KeyValue::new("target.workload.name", name.clone()),
                        KeyValue::new("tls", tls.as_str()),
                    ],
                );
            }
        })
        .build();
}

/// Labels of `honeybeepf_llm_provider_config_info`, set once when the LLM probe starts.
static PROVIDER_CONFIG: OnceLock<Vec<KeyValue>> = OnceLock::new();

/// honeybeepf-llm metrics collection
pub struct HoneyBeeMetrics {
    pub llm_requests_total: Counter<u64>,
    pub llm_tokens_total: Counter<u64>,
    pub llm_cache_read_tokens_total: Counter<u64>,
    pub llm_cache_write_tokens_total: Counter<u64>,
    pub llm_reasoning_tokens_total: Counter<u64>,
    pub llm_latency_seconds: Histogram<f64>,
    pub llm_responses_unparsed_total: Counter<u64>,
    pub llm_h2_resynced_total: Counter<u64>,
    pub llm_h2_midjoin_recorded_total: Counter<u64>,
    pub llm_usage_over_cap_total: Counter<u64>,
    pub llm_cost_usd_total: Counter<f64>,
    pub llm_cache_savings_ceiling_usd_total: Counter<f64>,
    pub llm_unpriced_tokens_total: Counter<u64>,
    pub llm_agent_session_active_seconds_total: Counter<f64>,
    pub llm_agent_session_tool_requests_total: Counter<u64>,
    pub llm_agent_session_baselines_total: Counter<u64>,
    pub llm_agent_session_reports_dropped_total: Counter<u64>,
    /// Swapped whole when the user price file changes, so a call never waits on a reload. Shared by
    /// every provider generation, so a reload reaches the current one.
    prices: Arc<ArcSwapOption<Prices>>,
    budget: rotate::SeriesBudget,
}

/// A price table and its `price_table_version` label.
struct Prices {
    table: PriceTable,
    version: KeyValue,
}

impl Prices {
    fn new(table: PriceTable) -> Self {
        let version = KeyValue::new("price_table_version", Arc::<str>::from(table.version()));
        Self { table, version }
    }

    /// The cost of a call without metrics to record it in: that of the attempts they would record.
    fn list_cost(&self, usage: &UsageInfo) -> ListCost {
        std::iter::once(usage)
            .chain(usage.iterations.iter().filter(|a| has_tokens(a)))
            .filter(|attempt| !attempt.cost_suppressed)
            .map(|attempt| self.table.cost(attempt).into())
            .fold(ListCost::default(), ListCost::plus)
    }
}

fn has_tokens(usage: &UsageInfo) -> bool {
    usage.prompt_tokens > 0 || usage.completion_tokens > 0
}

fn total(a: Option<ListCost>, b: Option<ListCost>) -> Option<ListCost> {
    a.into_iter().chain(b).reduce(ListCost::plus)
}

/// Which inference of a call a metric row is; a closed `attempt` label so a declined fallback
/// attempt's, an advisor's, a compaction's or an interrupted answer's tokens and cost are not read as a served call to
/// that model.
#[derive(Clone, Copy)]
enum Attempt {
    Served,
    Declined,
    Advisor,
    Compaction,
    Interrupted,
}

impl Attempt {
    /// Which one an entry of `UsageInfo::iterations` is.
    fn of(iteration: &UsageInfo) -> Self {
        if iteration.advisor {
            Self::Advisor
        } else if iteration.compaction {
            Self::Compaction
        } else {
            Self::Declined
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Attempt::Served => "served",
            Attempt::Declined => "declined",
            Attempt::Advisor => "advisor",
            Attempt::Compaction => "compaction",
            Attempt::Interrupted => "interrupted",
        }
    }
}

/// How a call was captured: `tls` from the OpenSSL uprobes, `plain` from the socket-level plaintext
/// path. A label on request, token and latency metrics.
#[derive(Clone, Copy)]
pub enum Transport {
    Tls,
    Plain,
}

impl Transport {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Transport::Tls => "tls",
            Transport::Plain => "plain",
        }
    }
}

/// How a call's request was matched, which sets its `match` or `hop` label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatchedBy {
    /// The request was not seen, so neither was its host: no label.
    #[default]
    Unknown,
    /// A provider's host, with the entry's name: no label.
    Host(&'static str),
    /// A host marked as a gateway, with the entry's name: `hop="gateway"`.
    Gateway(&'static str),
    /// The path alone, the host unlisted (shape detection): `match="shape"`.
    Shape,
}

impl HoneyBeeMetrics {
    #[cfg(test)]
    fn new(meter: &Meter, prices: Option<Prices>) -> Self {
        Self::with_prices(meter, Arc::new(ArcSwapOption::from_pointee(prices)))
    }

    fn with_prices(meter: &Meter, prices: Arc<ArcSwapOption<Prices>>) -> Self {
        let (llm_cost_usd_total, llm_cache_savings_ceiling_usd_total, llm_unpriced_tokens_total) =
            Self::cost_counters(meter);
        Self {
            // === LLM ===
            llm_requests_total: meter
                .u64_counter("honeybeepf_llm_requests_total")
                .with_description("Total number of LLM requests, by transport (tls|plain)")
                .with_unit("requests")
                .build(),
            llm_tokens_total: meter
                .u64_counter("honeybeepf_llm_tokens_total")
                .with_description("Total number of LLM tokens processed, by transport (tls|plain)")
                .with_unit("tokens")
                .build(),
            // Separate counters, not token_type values: these are subsets of the prompt count,
            // so summing honeybeepf_llm_tokens_total stays the true total (OTel cache_read/cache_write counters).
            llm_cache_read_tokens_total: meter
                .u64_counter("honeybeepf_llm_cache_read_tokens_total")
                .with_description(
                    "Prompt tokens served from the provider cache, already in honeybeepf_llm_tokens_total",
                )
                .with_unit("tokens")
                .build(),
            llm_cache_write_tokens_total: meter
                .u64_counter("honeybeepf_llm_cache_write_tokens_total")
                .with_description(
                    "Prompt tokens written to the provider cache, already in honeybeepf_llm_tokens_total",
                )
                .with_unit("tokens")
                .build(),
            // Subset of the completion count, for the same reason.
            llm_reasoning_tokens_total: meter
                .u64_counter("honeybeepf_llm_reasoning_tokens_total")
                .with_description(
                    "Completion tokens spent on reasoning, already in honeybeepf_llm_tokens_total",
                )
                .with_unit("tokens")
                .build(),
            llm_latency_seconds: meter
                .f64_histogram("honeybeepf_llm_latency_seconds")
                .with_description("Latency of LLM requests, by transport (tls|plain)")
                .with_unit("s")
                .with_boundaries(LLM_LATENCY_BOUNDARIES_SECS.to_vec())
                .build(),
            llm_responses_unparsed_total: meter
                .u64_counter("honeybeepf_llm_responses_unparsed_total")
                .with_description(
                    "LLM calls not recorded because no usage could be read, by reason",
                )
                .with_unit("responses")
                .build(),
            // No unit on these three: the Prometheus exporter appends a unit the name lacks, which would store
            // `honeybeepf_llm_usage_over_cap_responses_total` instead of the name the alert and docs use.
            llm_h2_resynced_total: meter
                .u64_counter("honeybeepf_llm_h2_resynced_total")
                .with_description("HTTP/2 directions re-anchored after a capture gap")
                .build(),
            llm_h2_midjoin_recorded_total: meter
                .u64_counter("honeybeepf_llm_h2_midjoin_recorded_total")
                .with_description(
                    "LLM calls recorded on an HTTP/2 connection joined mid-stream (host unknown)",
                )
                .build(),
            llm_usage_over_cap_total: meter
                .u64_counter("honeybeepf_llm_usage_over_cap_total")
                .with_description(
                    "LLM calls whose response reports more output tokens than the request allowed",
                )
                .build(),
            llm_cost_usd_total,
            llm_cache_savings_ceiling_usd_total,
            llm_unpriced_tokens_total,
            // No unit: the Prometheus exporter would append it to a name that already ends in seconds.
            llm_agent_session_active_seconds_total: meter
                .f64_counter("honeybeepf_llm_agent_session_active_seconds_total")
                .with_description(
                    "Seconds Claude Managed Agents sessions had a thread running, the runtime they are billed on",
                )
                .build(),
            llm_agent_session_tool_requests_total: meter
                .u64_counter("honeybeepf_llm_agent_session_tool_requests_total")
                .with_description(
                    "Server-run tool requests of Claude Managed Agents sessions, by tool (web_search|web_fetch)",
                )
                .with_unit("requests")
                .build(),
            llm_agent_session_baselines_total: meter
                .u64_counter("honeybeepf_llm_agent_session_baselines_total")
                .with_description(
                    "Claude Managed Agents sessions whose first report seen was kept as a baseline, not counted",
                )
                .build(),
            llm_agent_session_reports_dropped_total: meter
                .u64_counter("honeybeepf_llm_agent_session_reports_dropped_total")
                .with_description(
                    "Lines of Claude Managed Agents session event streams dropped unread, by reason",
                )
                .build(),
            prices,
            budget: rotate::SeriesBudget::new(FIRST_VALUE_HOLD.get().copied().unwrap_or_default()),
        }
    }

    /// Record `n` on counter `name`. `increase()` never counts a series' first sample, so a new one starts at 0.
    fn count(&self, name: &'static str, n: impl Into<rotate::Total>, attrs: &[KeyValue]) {
        self.add(name, self.budget.note(name, attrs, n.into()), attrs);
    }

    fn add(&self, name: &str, total: rotate::Total, attrs: &[KeyValue]) {
        let counted = match total {
            rotate::Total::U64(n) => self.counter_u64(name).map(|c| c.add(n, attrs)),
            rotate::Total::F64(v) => self.counter_f64(name).map(|c| c.add(v, attrs)),
            rotate::Total::Hist => None,
        };
        debug_assert!(counted.is_some(), "no counter {name}");
    }

    /// Export the first values whose hold ends by `now`.
    fn release(&self, now: Instant) {
        self.budget
            .release(now, |name, total, attrs| self.add(name, total, attrs));
    }

    fn counter_u64(&self, name: &str) -> Option<&Counter<u64>> {
        Some(match name {
            "llm_requests_total" => &self.llm_requests_total,
            "llm_tokens_total" => &self.llm_tokens_total,
            "llm_cache_read_tokens_total" => &self.llm_cache_read_tokens_total,
            "llm_cache_write_tokens_total" => &self.llm_cache_write_tokens_total,
            "llm_reasoning_tokens_total" => &self.llm_reasoning_tokens_total,
            "llm_responses_unparsed_total" => &self.llm_responses_unparsed_total,
            "llm_h2_resynced_total" => &self.llm_h2_resynced_total,
            "llm_h2_midjoin_recorded_total" => &self.llm_h2_midjoin_recorded_total,
            "llm_usage_over_cap_total" => &self.llm_usage_over_cap_total,
            "llm_unpriced_tokens_total" => &self.llm_unpriced_tokens_total,
            "llm_agent_session_tool_requests_total" => &self.llm_agent_session_tool_requests_total,
            "llm_agent_session_baselines_total" => &self.llm_agent_session_baselines_total,
            "llm_agent_session_reports_dropped_total" => {
                &self.llm_agent_session_reports_dropped_total
            }
            _ => return None,
        })
    }

    fn counter_f64(&self, name: &str) -> Option<&Counter<f64>> {
        Some(match name {
            "llm_cost_usd_total" => &self.llm_cost_usd_total,
            "llm_cache_savings_ceiling_usd_total" => &self.llm_cache_savings_ceiling_usd_total,
            "llm_agent_session_active_seconds_total" => {
                &self.llm_agent_session_active_seconds_total
            }
            _ => return None,
        })
    }

    /// The cost-related LLM counters: realized cost, the cache-savings ceiling, unpriced tokens.
    fn cost_counters(meter: &Meter) -> (Counter<f64>, Counter<f64>, Counter<u64>) {
        // No unit on the USD counters: the Prometheus exporter would append it to the name.
        let cost = meter
            .f64_counter("honeybeepf_llm_cost_usd_total")
            .with_description("Cost of LLM calls in USD from the price table, by cost_type")
            .build();
        let savings = meter
            .f64_counter("honeybeepf_llm_cache_savings_ceiling_usd_total")
            .with_description(
                "Upper bound on USD caching could save: uncached input rebilled at the \
                 model's cache-read price; cache_price=assumed_free when the model has none",
            )
            .build();
        let unpriced = meter
            .u64_counter("honeybeepf_llm_unpriced_tokens_total")
            .with_description(
                "Tokens of LLM calls the price table could not price, by reason; never counted as $0",
            )
            .with_unit("tokens")
            .build();
        (cost, savings, unpriced)
    }

    /// Record a call's cost by category, or its tokens as unpriced with the reason; returns it for the log.
    fn record_cost(&self, usage: &UsageInfo, labels: &mut Vec<KeyValue>) -> Option<ListCost> {
        let prices = self.prices.load();
        let Prices { table, version } = prices.as_deref()?;
        let base = labels.len();
        labels.push(version.clone());
        let cost = table.cost(usage);
        match cost {
            Ok(cost) => {
                let parts = [
                    ("input", cost.input),
                    ("cache_read", cost.cache_read),
                    ("cache_write", cost.cache_write),
                    ("output", cost.output),
                ];
                for (cost_type, usd) in parts {
                    if usd > 0.0 {
                        labels.push(KeyValue::new("cost_type", cost_type));
                        self.count("llm_cost_usd_total", usd, labels);
                        labels.pop();
                    }
                }
                // Savings ceiling: most the uncached input could save if that prefix were cached.
                // Only priced calls contribute; embeddings have no prompt cache, so they are left out.
                if usage.operation != Operation::Embeddings
                    && let Ok((usd, exact)) = table.cache_savings_ceiling(usage)
                    && usd > 0.0
                {
                    labels.push(KeyValue::new(
                        "cache_price",
                        if exact { "known" } else { "assumed_free" },
                    ));
                    self.count("llm_cache_savings_ceiling_usd_total", usd, labels);
                    labels.pop();
                }
            }
            Err(why) => {
                labels.push(KeyValue::new("reason", why.as_str()));
                let tokens = usage.prompt_tokens.saturating_add(usage.completion_tokens);
                self.count("llm_unpriced_tokens_total", tokens, labels);
            }
        }
        labels.truncate(base);
        Some(cost.into())
    }

    /// Record a served call, then the billed tokens and cost of each declined fallback attempt,
    /// advisor call and compaction under its own model. The served call owns the one request count and its latency;
    /// `attrs_for(model, status, attempt)` builds the label set, pod labels included. Returns the cost recorded.
    fn record_llm_call(
        &self,
        usage: &UsageInfo,
        model: &str,
        latency_secs: f64,
        is_error: bool,
        transport: Transport,
        attrs_for: impl Fn(&str, &str, Attempt) -> Vec<KeyValue>,
    ) -> Option<ListCost> {
        let status = if is_error { "error" } else { "success" };
        let served = self.record_llm(
            usage,
            latency_secs,
            is_error,
            transport,
            attrs_for(model, status, Attempt::Served),
        );
        total(served, self.record_iterations(usage, transport, attrs_for))
    }

    /// Record the tokens and cost an answer had reported when it was cut before its end. It is no request and
    /// has no latency: the call is counted as unparsed. Returns the cost recorded.
    fn record_interrupted(
        &self,
        usage: &UsageInfo,
        model: &str,
        transport: Transport,
        attrs_for: impl Fn(&str, &str, Attempt) -> Vec<KeyValue>,
    ) -> Option<ListCost> {
        let attrs = attrs_for(model, "success", Attempt::Interrupted);
        let reported = self.record_tokens(usage, transport, attrs);
        total(
            reported,
            self.record_iterations(usage, transport, attrs_for),
        )
    }

    fn record_iterations(
        &self,
        usage: &UsageInfo,
        transport: Transport,
        attrs_for: impl Fn(&str, &str, Attempt) -> Vec<KeyValue>,
    ) -> Option<ListCost> {
        let mut sum = None;
        for attempt in &usage.iterations {
            if !has_tokens(attempt) {
                continue;
            }
            let model = attempt.model.as_deref().unwrap_or("unknown");
            let attrs = attrs_for(model, "success", Attempt::of(attempt));
            let cost = self.record_tokens(attempt, transport, attrs);
            sum = total(sum, cost);
        }
        sum
    }

    fn record_llm(
        &self,
        usage: &UsageInfo,
        latency_secs: f64,
        is_error: bool,
        transport: Transport,
        attrs: Vec<KeyValue>,
    ) -> Option<ListCost> {
        // Requests and latency carry `operation` and `transport`; cost and cache rows do not.
        let mut call_attrs = attrs.clone();
        call_attrs.push(KeyValue::new("operation", usage.operation.as_str()));
        call_attrs.push(KeyValue::new("transport", transport.as_str()));
        self.count("llm_requests_total", 1u64, &call_attrs);
        self.budget
            .note("llm_latency_seconds", &call_attrs, rotate::Total::Hist);
        self.llm_latency_seconds.record(latency_secs, &call_attrs);
        if is_error {
            return None;
        }
        self.record_tokens(usage, transport, attrs)
    }

    /// The tokens, cache, reasoning and cost of one billed attempt; only the token counts carry the
    /// transport label.
    fn record_tokens(
        &self,
        usage: &UsageInfo,
        transport: Transport,
        mut attrs: Vec<KeyValue>,
    ) -> Option<ListCost> {
        if let Some(n) = usage.cache_read_tokens {
            self.count("llm_cache_read_tokens_total", n, &attrs);
        }
        if let Some(n) = usage.cache_write_tokens {
            self.count("llm_cache_write_tokens_total", n, &attrs);
        }
        if let Some(n) = usage.thoughts_tokens {
            self.count("llm_reasoning_tokens_total", n, &attrs);
        }
        // A fallback attempt declined before output in a non-billed category records tokens but no cost.
        let cost = if usage.cost_suppressed {
            None
        } else {
            self.record_cost(usage, &mut attrs)
        };
        attrs.push(KeyValue::new("transport", transport.as_str()));
        attrs.push(KeyValue::new("operation", usage.operation.as_str()));
        self.record_token_modalities(
            usage.prompt_tokens,
            usage.input_modalities,
            "prompt",
            &mut attrs,
        );
        self.record_token_modalities(
            usage.completion_tokens,
            usage.output_modalities,
            "completion",
            &mut attrs,
        );
        cost
    }

    /// Split one direction's tokens across `honeybeepf_llm_tokens_total` by modality; text is the remainder, so
    /// the modality series still sum to the total. Only the non-text modalities present are emitted.
    fn record_token_modalities(
        &self,
        total: u64,
        modalities: ModalityTokens,
        token_type: &'static str,
        attrs: &mut Vec<KeyValue>,
    ) {
        attrs.push(KeyValue::new("token_type", token_type));
        self.add_modality(attrs, "text", total.saturating_sub(modalities.non_text()));
        if modalities.audio > 0 {
            self.add_modality(attrs, "audio", modalities.audio);
        }
        if modalities.image > 0 {
            self.add_modality(attrs, "image", modalities.image);
        }
        if modalities.video > 0 {
            self.add_modality(attrs, "video", modalities.video);
        }
        attrs.pop();
    }

    /// Add one `modality` label, record, and restore `attrs`, so the label vector is reused, not cloned.
    fn add_modality(&self, attrs: &mut Vec<KeyValue>, modality: &'static str, n: u64) {
        attrs.push(KeyValue::new("modality", modality));
        self.count("llm_tokens_total", n, attrs);
        attrs.pop();
    }

    /// What a Managed Agents session's totals grew by: its tokens, its list cost (model tokens, runtime and
    /// server tools at list rates) as `cost_type="agent_session"`, its runtime and its server tool requests.
    fn record_agent_session(
        &self,
        growth: &Growth,
        model: &str,
        transport: Transport,
        mut attrs: Vec<KeyValue>,
        mut base: Vec<KeyValue>,
    ) {
        let usage = growth.usage(model);
        if usage.prompt_tokens > 0 || usage.completion_tokens > 0 {
            self.record_tokens(&usage, transport, attrs.clone());
        }
        let usd = growth.list_cost_usd();
        if usd > 0.0 {
            attrs.push(KeyValue::new("cost_type", "agent_session"));
            self.count("llm_cost_usd_total", usd, &attrs);
        }
        let secs = growth.active_seconds();
        if secs > 0.0 {
            self.count("llm_agent_session_active_seconds_total", secs, &base);
        }
        for (tool, n) in [
            ("web_search", growth[Total::WebSearches]),
            ("web_fetch", growth[Total::WebFetches]),
        ] {
            if n > 0 {
                base.push(KeyValue::new("tool", tool));
                self.count("llm_agent_session_tool_requests_total", n, &base);
                base.pop();
            }
        }
    }

    fn record_agent_session_baseline(&self, attrs: &[KeyValue]) {
        self.count("llm_agent_session_baselines_total", 1u64, attrs);
    }

    fn record_agent_session_dropped(&self, reason: &'static str, mut attrs: Vec<KeyValue>) {
        attrs.push(KeyValue::new("reason", reason));
        self.count("llm_agent_session_reports_dropped_total", 1u64, &attrs);
    }

    fn record_unparsed(&self, reason: &'static str, mut attrs: Vec<KeyValue>) {
        attrs.push(KeyValue::new("reason", reason));
        self.count("llm_responses_unparsed_total", 1u64, &attrs);
    }

    fn record_resynced(&self, attrs: Vec<KeyValue>) {
        self.count("llm_h2_resynced_total", 1u64, &attrs);
    }

    fn record_midjoin(&self, attrs: Vec<KeyValue>) {
        self.count("llm_h2_midjoin_recorded_total", 1u64, &attrs);
    }

    fn record_over_cap(&self, attrs: Vec<KeyValue>) {
        self.count("llm_usage_over_cap_total", 1u64, &attrs);
    }
}

/// `OTEL_EXPORTER_OTLP_ENDPOINT`, or None when it is unset or empty: then no metrics are exported.
fn get_otlp_endpoint() -> Option<String> {
    let endpoint = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").ok()?;
    if endpoint.is_empty() {
        return None;
    }

    if !endpoint.starts_with("http://") && !endpoint.starts_with("https://") {
        Some(format!("http://{endpoint}"))
    } else {
        Some(endpoint)
    }
}

/// TLS for an `https://` endpoint, verified against the CA in `OTEL_EXPORTER_OTLP_CERTIFICATE` when set (a private
/// collector CA, as the OpenTelemetry spec defines that variable), else against the system roots. Auth headers come
/// from `OTEL_EXPORTER_OTLP_HEADERS`, which the exporter reads itself.
fn otlp_tls(endpoint: &str) -> Result<Option<ClientTlsConfig>> {
    if !endpoint.starts_with("https://") {
        return Ok(None);
    }
    let Some(path) = std::env::var_os("OTEL_EXPORTER_OTLP_CERTIFICATE") else {
        return Ok(Some(ClientTlsConfig::new().with_native_roots()));
    };
    let pem = std::fs::read(&path)
        .with_context(|| format!("Failed to read OTLP CA {}", path.to_string_lossy()))?;
    Ok(Some(
        ClientTlsConfig::new().ca_certificate(Certificate::from_pem(pem)),
    ))
}

/// Load the price table and follow the user's and the synced price file.
fn init_prices() {
    let file = |var| std::env::var(var).ok().map(PriceFile::new);
    let mut files = PriceInputs {
        synced: file("LLM_PRICES_SYNCED_FILE"),
        custom: file("LLM_PRICES_CONFIG_FILE"),
    };
    let synced = files
        .synced
        .as_mut()
        .and_then(PriceFile::changed)
        .map(str::to_owned);
    let custom = files
        .custom
        .as_mut()
        .and_then(PriceFile::changed)
        .map(str::to_owned)
        .or_else(inline_prices);
    PRICES.store(load_prices_over(synced.as_deref(), custom.as_deref()).map(Arc::new));
    if (files.synced.is_some() || files.custom.is_some()) && PRICES.load().is_some() {
        start_price_reload(PRICES.clone(), files);
    }
}

/// Load the prices, then initialize the OpenTelemetry metrics provider
///
/// Configures metrics export to OTLP Collector via gRPC.
/// Exports no metrics if OTEL_EXPORTER_OTLP_ENDPOINT is not set.
pub fn init_metrics() -> Result<()> {
    init_prices();
    let Some(endpoint) = get_otlp_endpoint() else {
        info!("OTEL_EXPORTER_OTLP_ENDPOINT not set. Metrics export disabled.");
        return Ok(());
    };

    info!("Initializing OpenTelemetry metrics exporter");
    info!("OTLP endpoint: {endpoint}");
    let provider = build_provider(&endpoint)?;

    let export = std::env::var("OTEL_METRIC_EXPORT_INTERVAL").ok();
    let scrape = std::env::var("METRICS_SCRAPE_INTERVAL").ok();
    let hold = first_value_hold(export.as_deref(), scrape.as_deref());
    info!("New counter series are exported at 0 for {hold:?}");
    let _ = FIRST_VALUE_HOLD.set(hold);
    install(provider, PRICES.clone());
    rotate::spawn(move || Ok(install(build_provider(&endpoint)?, PRICES.clone())));

    info!("OpenTelemetry metrics initialized successfully");
    Ok(())
}

/// An OTLP gRPC exporter to `endpoint` behind a periodic reader.
fn build_provider(endpoint: &str) -> Result<SdkMeterProvider> {
    let mut builder = opentelemetry_otlp::MetricExporter::builder()
        .with_tonic()
        .with_endpoint(endpoint)
        .with_timeout(Duration::from_secs(10));
    if let Some(tls) = otlp_tls(endpoint)? {
        builder = builder.with_tls_config(tls);
    }
    let exporter = builder
        .build()
        .context("Failed to create OTLP metric exporter")?;

    let interval = std::env::var("OTEL_METRIC_EXPORT_INTERVAL").ok();
    let reader = PeriodicReader::builder(exporter)
        .with_interval(export_interval(interval.as_deref()))
        .build();

    Ok(SdkMeterProvider::builder()
        .with_reader(reader)
        .with_resource(resource())
        .build())
}

/// The default detectors keep the SDK attributes and OTEL_RESOURCE_ATTRIBUTES (node and pod names).
fn resource() -> Resource {
    let detected = Resource::builder()
        .with_service_name("honeybeepf-llm")
        .with_attribute(KeyValue::new("telemetry.sdk.language", "rust"))
        .build();
    let instance = instance_attr(&detected, crate::local_node_name());
    let detected = detected
        .iter()
        .map(|(k, v)| KeyValue::new(k.clone(), v.clone()));
    Resource::builder_empty()
        .with_attributes(detected.chain(instance))
        .build()
}

/// `service.instance.id`, the node or host name unless OTEL_RESOURCE_ATTRIBUTES sets it. By default a
/// collector's Prometheus exporter tells agents apart by it alone: without it, nodes overwrite each other's series.
fn instance_attr(resource: &Resource, node: Option<String>) -> Option<KeyValue> {
    let key = Key::from_static_str("service.instance.id");
    let set = resource.get(&key).is_some_and(|v| !v.as_str().is_empty());
    node.filter(|_| !set).map(|node| KeyValue::new(key, node))
}

/// The resource's `k8s.node.name`, for the node's own series: a Prometheus exporter that drops resource
/// attributes still labels them by node, and one that converts them overwrites it with the same key and value.
fn node_attr(resource: &Resource) -> Option<KeyValue> {
    let key = Key::from_static_str("k8s.node.name");
    resource
        .get(&key)
        .filter(|value| !value.as_str().is_empty())
        .map(|value| KeyValue::new(key, value))
}

/// Record to `provider` from now on: its gauges, fresh instruments over the shared `prices`. Returns the
/// provider and metrics it replaces: the caller carries their active totals over, then shuts it down.
fn install(
    provider: SdkMeterProvider,
    prices: Arc<ArcSwapOption<Prices>>,
) -> Option<(SdkMeterProvider, Arc<HoneyBeeMetrics>)> {
    global::set_meter_provider(provider.clone());
    let meter = provider.meter("honeybeepf-llm");

    // On the agent's own series, which the node alerts group by node.
    let node = node_attr(&resource());
    let probe_node = node.clone();
    let _active_probes_gauge = meter
        .u64_observable_gauge("honeybeepf_active_probes")
        .with_description("Number of currently active eBPF probes")
        .with_unit("probes")
        .with_callback(move |observer| {
            if let Ok(probes) = active_probes_map().read() {
                for (probe_name, count) in probes.iter() {
                    let mut attrs = vec![KeyValue::new("probe", probe_name.clone())];
                    attrs.extend(probe_node.clone());
                    observer.observe(*count, &attrs);
                }
            }
        })
        .build();

    // Kernel LLM event pipeline counters (cumulative, read from the LLM_STATS map)
    let _llm_events_counter = meter
        .u64_observable_counter("honeybeepf_llm_events_total")
        .with_description("SSL events seen by the LLM eBPF probes, by pipeline stage")
        .with_unit("events")
        .with_callback(move |observer| {
            if let Some(totals) = crate::probes::builtin::llm::event_stats() {
                for (stat, v) in honeybeepf_llm_common::LlmStat::ALL.iter().zip(totals) {
                    let mut attrs = vec![KeyValue::new("stage", stat.name())];
                    attrs.extend(node.clone());
                    observer.observe(v, &attrs);
                }
            }
        })
        .build();

    register_provider_config_info(&meter, &PROVIDER_CONFIG);
    #[cfg(feature = "k8s")]
    register_tls_coverage(&meter);

    let old = METRICS.swap(Some(Arc::new(HoneyBeeMetrics::with_prices(&meter, prices))));
    let old_provider = METER_PROVIDER.lock().ok()?.replace(provider);
    old_provider.zip(old)
}

/// A constant 1 whose labels name the provider set, so a config change shows as a new series.
fn register_provider_config_info(meter: &Meter, labels: &'static OnceLock<Vec<KeyValue>>) {
    let _gauge = meter
        .u64_observable_gauge("honeybeepf_llm_provider_config_info")
        .with_description("LLM provider set the agent matches calls with; always 1, see the labels")
        .with_callback(move |observer| {
            if let Some(labels) = labels.get() {
                observer.observe(1, labels);
            }
        })
        .build();
}

/// Record the provider set the LLM probe runs with, for `honeybeepf_llm_provider_config_info`.
pub fn record_provider_config(config_hash: &str, providers: &str, count: usize, replaced: &str) {
    let _ = PROVIDER_CONFIG.set(provider_config_labels(
        config_hash,
        providers,
        count,
        replaced,
    ));
}

fn provider_config_labels(
    config_hash: &str,
    providers: &str,
    count: usize,
    replaced: &str,
) -> Vec<KeyValue> {
    // Prometheus drops an empty label, which would read as "label missing" rather than "nothing replaced".
    let replaced = if replaced.is_empty() {
        "none"
    } else {
        replaced
    };
    vec![
        KeyValue::new("config_hash", config_hash.to_string()),
        KeyValue::new("providers", providers.to_string()),
        KeyValue::new("provider_count", count.to_string()),
        KeyValue::new("replaced_builtins", replaced.to_string()),
    ]
}

/// Time between metric exports: `OTEL_METRIC_EXPORT_INTERVAL` in milliseconds, else METRIC_EXPORT_INTERVAL_SECS.
fn export_interval(value: Option<&str>) -> Duration {
    interval(
        "OTEL_METRIC_EXPORT_INTERVAL",
        value,
        METRIC_EXPORT_INTERVAL_SECS,
    )
}

/// A scrape plus an export interval, so that a scrape always falls between a series' first 0 and its first value.
fn first_value_hold(export: Option<&str>, scrape: Option<&str>) -> Duration {
    let scrape = interval("METRICS_SCRAPE_INTERVAL", scrape, SCRAPE_INTERVAL_SECS);
    (scrape + export_interval(export)).min(MAX_FIRST_VALUE_HOLD)
}

/// `value` in milliseconds, else `default_secs`.
fn interval(name: &str, value: Option<&str>, default_secs: u64) -> Duration {
    let default = Duration::from_secs(default_secs);
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return default;
    };
    match value.parse::<u64>() {
        Ok(ms) if ms > 0 => Duration::from_millis(ms),
        _ => {
            warn!("{name}={value:?} is not a number of milliseconds; using {default_secs}s");
            default
        }
    }
}

pub fn metrics() -> Option<Arc<HoneyBeeMetrics>> {
    METRICS.load_full()
}

/// Record active probe count
/// Updates the global active probes map for ObservableGauge callback
pub fn record_active_probe(probe_name: &str, count: u64) {
    // Update the global map (ObservableGauge callback reads from this)
    if let Ok(mut probes) = active_probes_map().write() {
        probes.insert(probe_name.to_string(), count);
        info!("Active probe registered: {probe_name} = {count}");
    }
}

/// Record LLM request metrics; returns the cost for the log line of a call that did not fail.
pub fn record_llm_request(
    usage: &UsageInfo,
    model: &str,
    latency_secs: f64,
    is_error: bool,
    transport: Transport,
    matched: MatchedBy,
    #[cfg(feature = "k8s")] pod_info: Option<&std::sync::Arc<PodInfo>>,
) -> Option<ListCost> {
    let attrs_for = |model: &str, status: &str, attempt| {
        llm_attrs(
            model,
            status,
            attempt,
            matched,
            #[cfg(feature = "k8s")]
            pod_info,
        )
    };
    let end = call_event::End::Answered {
        latency_secs,
        is_error,
    };
    call_event::log_call(usage, end, transport, matched, attrs_for);
    if let Some(m) = metrics() {
        m.record_llm_call(usage, model, latency_secs, is_error, transport, attrs_for)
    } else if is_error {
        None
    } else {
        PRICES.load().as_deref().map(|p| p.list_cost(usage))
    }
}

/// Record the usage a call had reported when its answer was cut before the end, as `attempt="interrupted"`;
/// returns its cost for the log line.
pub fn record_llm_interrupted(
    usage: &UsageInfo,
    model: &str,
    transport: Transport,
    matched: MatchedBy,
    #[cfg(feature = "k8s")] pod_info: Option<&std::sync::Arc<PodInfo>>,
) -> Option<ListCost> {
    let attrs_for = |model: &str, status: &str, attempt| {
        llm_attrs(
            model,
            status,
            attempt,
            matched,
            #[cfg(feature = "k8s")]
            pod_info,
        )
    };
    call_event::log_call(
        usage,
        call_event::End::Interrupted,
        transport,
        matched,
        attrs_for,
    );
    if let Some(m) = metrics() {
        m.record_interrupted(usage, model, transport, attrs_for)
    } else {
        PRICES.load().as_deref().map(|p| p.list_cost(usage))
    }
}

/// The model, status and attempt labels of an LLM call, `match="shape"` for a call matched by its
/// path alone and `hop="gateway"` for a call to a gateway (absent otherwise, so host-matched series keep
/// their labels), and the pod target labels when k8s is on.
fn llm_attrs(
    model: &str,
    status: &str,
    attempt: Attempt,
    matched: MatchedBy,
    #[cfg(feature = "k8s")] pod_info: Option<&std::sync::Arc<PodInfo>>,
) -> Vec<KeyValue> {
    #[allow(unused_mut)]
    let mut attrs = vec![
        KeyValue::new("model", model.to_string()),
        KeyValue::new("status", status.to_string()),
        KeyValue::new("attempt", attempt.as_str()),
    ];
    match matched {
        MatchedBy::Unknown | MatchedBy::Host(_) => {}
        MatchedBy::Gateway(_) => attrs.push(KeyValue::new("hop", "gateway")),
        MatchedBy::Shape => attrs.push(KeyValue::new("match", "shape")),
    }
    #[cfg(feature = "k8s")]
    push_pod_attrs(&mut attrs, pod_info);
    attrs
}

/// Record what a Claude Managed Agents session's running totals grew by; `model` is its agent's, if seen.
pub fn record_agent_session(
    growth: &Growth,
    model: Option<&str>,
    transport: Transport,
    #[cfg(feature = "k8s")] pod_info: Option<&std::sync::Arc<PodInfo>>,
) {
    let Some(m) = metrics() else {
        return;
    };
    let model = model.unwrap_or("unknown");
    let attrs = llm_attrs(
        model,
        "success",
        Attempt::Served,
        MatchedBy::Unknown,
        #[cfg(feature = "k8s")]
        pod_info,
    );
    let base = session_attrs(
        model,
        #[cfg(feature = "k8s")]
        pod_info,
    );
    m.record_agent_session(growth, model, transport, attrs, base);
}

/// Count a Claude Managed Agents session whose first report seen here was kept only as a baseline.
pub fn record_agent_session_baseline(
    model: Option<&str>,
    #[cfg(feature = "k8s")] pod_info: Option<&std::sync::Arc<PodInfo>>,
) {
    let Some(m) = metrics() else {
        return;
    };
    let attrs = session_attrs(
        model.unwrap_or("unknown"),
        #[cfg(feature = "k8s")]
        pod_info,
    );
    m.record_agent_session_baseline(&attrs);
}

/// Count a line a Claude Managed Agents session event stream dropped unread, by `reason`.
pub fn record_agent_session_dropped(
    model: Option<&str>,
    reason: &'static str,
    #[cfg(feature = "k8s")] pod_info: Option<&std::sync::Arc<PodInfo>>,
) {
    let Some(m) = metrics() else {
        return;
    };
    let attrs = session_attrs(
        model.unwrap_or("unknown"),
        #[cfg(feature = "k8s")]
        pod_info,
    );
    m.record_agent_session_dropped(reason, attrs);
}

/// The labels of the per-session metrics: the agent's model and the pod.
fn session_attrs(
    model: &str,
    #[cfg(feature = "k8s")] pod_info: Option<&std::sync::Arc<PodInfo>>,
) -> Vec<KeyValue> {
    #[allow(unused_mut)]
    let mut attrs = vec![KeyValue::new("model", model.to_string())];
    #[cfg(feature = "k8s")]
    push_pod_attrs(&mut attrs, pod_info);
    attrs
}

/// Count an LLM call that has no usage to record, by `reason`.
pub fn record_llm_unparsed(
    reason: &'static str,
    #[cfg(feature = "k8s")] pod_info: Option<&std::sync::Arc<PodInfo>>,
) {
    if let Some(m) = metrics() {
        #[allow(unused_mut)]
        let mut attrs = Vec::new();

        #[cfg(feature = "k8s")]
        push_pod_attrs(&mut attrs, pod_info);

        m.record_unparsed(reason, attrs);
    }
}

/// Count an HTTP/2 direction re-anchoring its frame reader after a capture gap.
pub fn record_h2_resynced(#[cfg(feature = "k8s")] pod_info: Option<&std::sync::Arc<PodInfo>>) {
    if let Some(m) = metrics() {
        #[allow(unused_mut)]
        let mut attrs = Vec::new();

        #[cfg(feature = "k8s")]
        push_pod_attrs(&mut attrs, pod_info);

        m.record_resynced(attrs);
    }
}

/// Count an LLM call recorded on an HTTP/2 connection joined mid-stream, where the host is unknown.
pub fn record_h2_midjoin(#[cfg(feature = "k8s")] pod_info: Option<&std::sync::Arc<PodInfo>>) {
    if let Some(m) = metrics() {
        #[allow(unused_mut)]
        let mut attrs = Vec::new();

        #[cfg(feature = "k8s")]
        push_pod_attrs(&mut attrs, pod_info);

        m.record_midjoin(attrs);
    }
}

/// Count an LLM call whose response reports more output tokens than its request allowed, by model.
pub fn record_usage_over_cap(
    model: &str,
    matched: MatchedBy,
    #[cfg(feature = "k8s")] pod_info: Option<&std::sync::Arc<PodInfo>>,
) {
    if let Some(m) = metrics() {
        let mut attrs = vec![KeyValue::new("model", model.to_string())];
        match matched {
            MatchedBy::Unknown | MatchedBy::Host(_) => {}
            MatchedBy::Gateway(_) => attrs.push(KeyValue::new("hop", "gateway")),
            MatchedBy::Shape => attrs.push(KeyValue::new("match", "shape")),
        }
        #[cfg(feature = "k8s")]
        push_pod_attrs(&mut attrs, pod_info);

        m.record_over_cap(attrs);
    }
}

/// Target labels of an LLM call; the workload is a function of the pod, so it adds no series.
#[cfg(feature = "k8s")]
fn push_pod_attrs(attrs: &mut Vec<KeyValue>, pod_info: Option<&std::sync::Arc<PodInfo>>) {
    let Some(pod) = pod_info else { return };
    let or_unattributed = |v: &Option<String>| {
        let v = v.as_deref().filter(|s| !s.is_empty());
        v.unwrap_or(UNATTRIBUTED).to_string()
    };
    attrs.push(KeyValue::new("target.namespace", pod.namespace.clone()));
    attrs.push(KeyValue::new("target.pod.name", pod.pod_name.clone()));
    attrs.push(KeyValue::new(
        "target.workload.kind",
        or_unattributed(&pod.workload_kind),
    ));
    attrs.push(KeyValue::new(
        "target.workload.name",
        or_unattributed(&pod.workload_name),
    ));
    // Only allowlisted labels: each one multiplies the series by its distinct values.
    for (attr, value) in &pod.pod_labels {
        attrs.push(KeyValue::new(attr.clone(), value.clone()));
    }
}

/// Shutdown OpenTelemetry (graceful shutdown)
/// Flushes pending metrics and shuts down the MeterProvider
pub fn shutdown_metrics() {
    info!("Shutting down OpenTelemetry metrics...");
    rotate::finish_drain();
    if let Some(m) = metrics() {
        m.budget.close();
        m.release(Instant::now() + MAX_FIRST_VALUE_HOLD);
    }
    if let Some(provider) = METER_PROVIDER.lock().ok().and_then(|mut p| p.take()) {
        if let Err(e) = provider.shutdown() {
            log::warn!("Failed to shutdown MeterProvider: {e}");
        } else {
            info!("OpenTelemetry metrics shutdown complete");
        }
    }
}

#[cfg(test)]
mod tests;
