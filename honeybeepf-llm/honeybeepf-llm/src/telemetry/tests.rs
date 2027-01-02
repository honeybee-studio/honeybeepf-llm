use super::prices::{PriceInputs, base_table, load_prices, load_prices_over, reload_prices};
use super::*;
use opentelemetry::metrics::MeterProvider;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData, ResourceMetrics};
use opentelemetry_sdk::metrics::reader::MetricReader;
use opentelemetry_sdk::metrics::{InstrumentKind, ManualReader, Pipeline, Temporality};
use serial_test::serial;

const HOLD: Duration = Duration::from_secs(90);

#[cfg(feature = "k8s")]
#[test]
fn test_pod_attrs_never_leave_workload_empty() {
    let un = Some(UNATTRIBUTED);
    for (kind, name, want) in [
        (Some("CronJob"), Some("r"), [Some("CronJob"), Some("r")]),
        (None, None, [un, un]),
        (Some(""), Some(""), [un, un]),
    ] {
        let pod = Arc::new(PodInfo {
            pod_name: "p-1".to_string(),
            namespace: "team-a".to_string(),
            workload_kind: kind.map(str::to_string),
            workload_name: name.map(str::to_string),
            pod_labels: vec![("target.pod.label.variant".into(), "b".into())],
        });
        let mut attrs = Vec::new();
        push_pod_attrs(&mut attrs, Some(&pod));
        let labels: Vec<_> = attrs.iter().map(|kv| kv.value.to_string()).collect();
        assert_eq!(labels[..2], ["team-a", "p-1"]);
        assert_eq!(
            labels[2..4]
                .iter()
                .map(|v| Some(v.as_str()))
                .collect::<Vec<_>>(),
            want
        );
        let variant = attrs.last().map(|kv| format!("{}={}", kv.key, kv.value));
        assert_eq!(variant.as_deref(), Some("target.pod.label.variant=b"));
    }

    let mut attrs = Vec::new();
    push_pod_attrs(&mut attrs, None);
    assert!(attrs.is_empty());
}

#[test]
#[serial]
fn test_get_otlp_endpoint_not_set() {
    // Returns None if environment variable is not set
    // SAFETY: #[serial] keeps the tests that read or write this variable from running at the same time.
    unsafe { std::env::remove_var("OTEL_EXPORTER_OTLP_ENDPOINT") };
    assert!(get_otlp_endpoint().is_none());
}

#[test]
#[serial]
fn test_get_otlp_endpoint_empty() {
    // Returns None if environment variable is empty
    // SAFETY: #[serial] keeps the tests that read or write this variable from running at the same time.
    unsafe {
        std::env::set_var("OTEL_EXPORTER_OTLP_ENDPOINT", "");
        assert!(get_otlp_endpoint().is_none());
        std::env::remove_var("OTEL_EXPORTER_OTLP_ENDPOINT");
    }
}

#[test]
#[serial]
fn otlp_tls_only_for_https_and_needs_a_readable_ca() {
    // SAFETY: #[serial] keeps the tests that read or write this variable from running at the same time.
    unsafe { std::env::remove_var("OTEL_EXPORTER_OTLP_CERTIFICATE") };
    assert!(
        otlp_tls("http://collector:4317")
            .expect("plaintext")
            .is_none()
    );
    assert!(
        otlp_tls("https://collector:4317")
            .expect("system roots")
            .is_some()
    );
    // A configured CA that cannot be read stops startup rather than silently trusting the system roots only.
    // SAFETY: as above.
    unsafe { std::env::set_var("OTEL_EXPORTER_OTLP_CERTIFICATE", "/nonexistent/ca.crt") };
    assert!(otlp_tls("https://collector:4317").is_err());
    // SAFETY: as above.
    unsafe { std::env::remove_var("OTEL_EXPORTER_OTLP_CERTIFICATE") };
}

#[test]
#[serial]
fn test_get_otlp_endpoint_from_env() {
    // SAFETY: #[serial] keeps the tests that read or write this variable from running at the same time.
    unsafe { std::env::set_var("OTEL_EXPORTER_OTLP_ENDPOINT", "http://custom:4317") };
    let endpoint = get_otlp_endpoint();
    assert_eq!(endpoint, Some("http://custom:4317".to_string()));
    // SAFETY: #[serial] keeps the tests that read or write this variable from running at the same time.
    unsafe { std::env::remove_var("OTEL_EXPORTER_OTLP_ENDPOINT") };
}

#[test]
#[serial]
fn test_get_otlp_endpoint_adds_http_prefix() {
    // SAFETY: #[serial] keeps the tests that read or write this variable from running at the same time.
    unsafe { std::env::set_var("OTEL_EXPORTER_OTLP_ENDPOINT", "collector:4317") };
    let endpoint = get_otlp_endpoint();
    assert_eq!(endpoint, Some("http://collector:4317".to_string()));
    // SAFETY: #[serial] keeps the tests that read or write this variable from running at the same time.
    unsafe { std::env::remove_var("OTEL_EXPORTER_OTLP_ENDPOINT") };
}

/// Lets the test keep a handle to the reader the provider owns.
#[derive(Debug, Clone)]
struct SharedReader(std::sync::Arc<ManualReader>);

impl MetricReader for SharedReader {
    fn register_pipeline(&self, pipeline: std::sync::Weak<Pipeline>) {
        self.0.register_pipeline(pipeline);
    }
    fn collect(&self, rm: &mut ResourceMetrics) -> OTelSdkResult {
        self.0.collect(rm)
    }
    fn force_flush(&self) -> OTelSdkResult {
        self.0.force_flush()
    }
    fn shutdown_with_timeout(&self, timeout: std::time::Duration) -> OTelSdkResult {
        self.0.shutdown_with_timeout(timeout)
    }
    fn temporality(&self, kind: InstrumentKind) -> Temporality {
        self.0.temporality(kind)
    }
}

/// One series of a collected metric.
#[derive(Debug)]
struct Point<T> {
    attributes: Vec<KeyValue>,
    value: T,
}

#[derive(Debug)]
struct HistPoint {
    attributes: Vec<KeyValue>,
    bounds: Vec<f64>,
    bucket_counts: Vec<u64>,
}

#[derive(Debug)]
struct Series<P> {
    data_points: Vec<P>,
}

/// The metrics a reader collected, copied out of the SDK's types by name.
#[derive(Default)]
struct Collected {
    sums_u64: HashMap<String, Series<Point<u64>>>,
    sums_f64: HashMap<String, Series<Point<f64>>>,
    gauges_u64: HashMap<String, Series<Point<u64>>>,
    histograms_f64: HashMap<String, Series<HistPoint>>,
}

impl Collected {
    fn sum_u64(&self, name: &str) -> Option<&Series<Point<u64>>> {
        self.sums_u64.get(name)
    }
    fn sum_f64(&self, name: &str) -> Option<&Series<Point<f64>>> {
        self.sums_f64.get(name)
    }
    fn gauge_u64(&self, name: &str) -> Option<&Series<Point<u64>>> {
        self.gauges_u64.get(name)
    }
    fn histogram_f64(&self, name: &str) -> Option<&Series<HistPoint>> {
        self.histograms_f64.get(name)
    }
}

fn collect(reader: &SharedReader) -> Result<Collected> {
    let mut rm = ResourceMetrics::default();
    reader.collect(&mut rm)?;
    let mut out = Collected::default();
    for m in rm.scope_metrics().flat_map(|s| s.metrics()) {
        let name = m.name().to_string();
        match m.data() {
            AggregatedMetrics::U64(MetricData::Sum(sum)) => {
                let data_points = sum
                    .data_points()
                    .map(|p| Point {
                        attributes: p.attributes().cloned().collect(),
                        value: p.value(),
                    })
                    .collect();
                out.sums_u64.insert(name, Series { data_points });
            }
            AggregatedMetrics::F64(MetricData::Sum(sum)) => {
                let data_points = sum
                    .data_points()
                    .map(|p| Point {
                        attributes: p.attributes().cloned().collect(),
                        value: p.value(),
                    })
                    .collect();
                out.sums_f64.insert(name, Series { data_points });
            }
            AggregatedMetrics::U64(MetricData::Gauge(gauge)) => {
                let data_points = gauge
                    .data_points()
                    .map(|p| Point {
                        attributes: p.attributes().cloned().collect(),
                        value: p.value(),
                    })
                    .collect();
                out.gauges_u64.insert(name, Series { data_points });
            }
            AggregatedMetrics::F64(MetricData::Histogram(hist)) => {
                let data_points = hist
                    .data_points()
                    .map(|p| HistPoint {
                        attributes: p.attributes().cloned().collect(),
                        bounds: p.bounds().collect(),
                        bucket_counts: p.bucket_counts().collect(),
                    })
                    .collect();
                out.histograms_f64.insert(name, Series { data_points });
            }
            _ => {}
        }
    }
    Ok(out)
}

#[test]
fn provider_config_info_is_one_series_with_the_config_labels() -> Result<()> {
    static LABELS: OnceLock<Vec<KeyValue>> = OnceLock::new();
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    register_provider_config_info(&provider.meter("test"), &LABELS);
    let collect = || -> Result<Vec<(u64, Vec<String>)>> {
        let rm = collect(&reader)?;
        Ok(rm
            .gauge_u64("honeybeepf_llm_provider_config_info")
            .into_iter()
            .flat_map(|g| &g.data_points)
            .map(|p| {
                let mut labels: Vec<String> = p
                    .attributes
                    .iter()
                    .map(|kv| format!("{}={}", kv.key, kv.value))
                    .collect();
                labels.sort();
                (p.value, labels)
            })
            .collect())
    };

    // Nothing until the LLM probe has reported its providers.
    assert!(collect()?.is_empty());

    let _ = LABELS.set(provider_config_labels("00ff", "openai,anthropic", 2, ""));
    assert_eq!(
        collect()?,
        [(
            1,
            vec![
                "config_hash=00ff".to_string(),
                "provider_count=2".to_string(),
                "providers=openai,anthropic".to_string(),
                "replaced_builtins=none".to_string(),
            ]
        )]
    );
    Ok(())
}

#[test]
#[serial]
fn node_series_carry_the_resource_node_name() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    // SAFETY: #[serial] keeps the tests that read or write this variable from running at the same time.
    unsafe { std::env::set_var("OTEL_RESOURCE_ATTRIBUTES", "k8s.node.name=node-1") };
    install(provider, Arc::new(ArcSwapOption::empty()));
    // SAFETY: as above.
    unsafe { std::env::remove_var("OTEL_RESOURCE_ATTRIBUTES") };
    record_active_probe("node-attr-test", 1);

    let rm = collect(&reader)?;
    let probe = KeyValue::new("probe", "node-attr-test");
    let point = rm
        .gauges_u64
        .values()
        .flat_map(|g| &g.data_points)
        .find(|p| p.attributes.contains(&probe))
        .context("the probe's series")?;
    let node = KeyValue::new("k8s.node.name", "node-1");
    assert!(point.attributes.contains(&node), "{:?}", point.attributes);
    shutdown_metrics();
    METRICS.store(None);
    Ok(())
}

#[test]
#[serial]
fn the_resource_has_the_node_as_instance_id_unless_one_is_set() {
    let id = |attributes: &str| {
        // SAFETY: #[serial] keeps the tests that read or write these variables from running at the same time.
        unsafe {
            std::env::set_var("OTEL_RESOURCE_ATTRIBUTES", attributes);
            std::env::set_var("K8S_NODE_NAME", "node-1");
        }
        let resource = resource();
        // SAFETY: as above.
        unsafe {
            std::env::remove_var("OTEL_RESOURCE_ATTRIBUTES");
            std::env::remove_var("K8S_NODE_NAME");
        }
        let get = |k: &'static str| {
            resource
                .get(&Key::from_static_str(k))
                .map(|v| v.to_string())
        };
        assert_eq!(get("service.name").as_deref(), Some("honeybeepf-llm"));
        (get("service.instance.id"), get("k8s.pod.name"))
    };
    let of = |id: &str, pod: &str| (Some(id.to_string()), Some(pod.to_string()));
    // A restarted agent is a new pod on the same node.
    assert_eq!(id("k8s.pod.name=agent-a"), of("node-1", "agent-a"));
    assert_eq!(id("k8s.pod.name=agent-b"), of("node-1", "agent-b"));
    let set = "service.instance.id=mine,k8s.pod.name=agent-a";
    assert_eq!(id(set), of("mine", "agent-a"));
    let empty = "service.instance.id=,k8s.pod.name=agent-a";
    assert_eq!(id(empty), of("node-1", "agent-a"));
}

#[test]
fn llm_latency_uses_second_scale_buckets() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(None));
    for secs in [0.3, 1.2, 3.0, 45.0] {
        metrics.llm_latency_seconds.record(secs, &[]);
    }

    let rm = collect(&reader)?;
    let hist = rm
        .histogram_f64("honeybeepf_llm_latency_seconds")
        .context("llm_latency_seconds histogram not collected")?;
    let point = &hist.data_points[0];

    assert_eq!(
        point.bounds,
        [
            0.1, 0.25, 0.5, 1.0, 2.0, 3.0, 5.0, 7.5, 10.0, 15.0, 20.0, 30.0, 45.0, 60.0, 90.0,
            120.0, 180.0, 300.0
        ]
    );
    // Typical 0.3-45 s calls must spread over buckets, not pile into one.
    let filled: Vec<u64> = point
        .bucket_counts
        .iter()
        .copied()
        .filter(|&c| c > 0)
        .collect();
    assert_eq!(filled, [1, 1, 1, 1]);
    Ok(())
}

#[test]
#[serial]
fn every_metric_is_named_as_prometheus_stores_it() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    install(provider, Arc::new(ArcSwapOption::empty()));
    record_active_probe("name-test", 1);
    record_provider_config("00ff", "openai", 1, "");
    let m = metrics().context("metrics installed")?;
    for counter in [
        &m.llm_requests_total,
        &m.llm_tokens_total,
        &m.llm_cache_read_tokens_total,
        &m.llm_cache_write_tokens_total,
        &m.llm_reasoning_tokens_total,
        &m.llm_responses_unparsed_total,
        &m.llm_h2_resynced_total,
        &m.llm_h2_midjoin_recorded_total,
        &m.llm_usage_over_cap_total,
        &m.llm_unpriced_tokens_total,
        &m.llm_agent_session_tool_requests_total,
        &m.llm_agent_session_baselines_total,
        &m.llm_agent_session_reports_dropped_total,
    ] {
        counter.add(1, &[]);
    }
    for counter in [
        &m.llm_cost_usd_total,
        &m.llm_cache_savings_ceiling_usd_total,
        &m.llm_agent_session_active_seconds_total,
    ] {
        counter.add(1.0, &[]);
    }
    m.llm_latency_seconds.record(1.0, &[]);

    let rm = collect(&reader)?;
    let mut names: std::collections::BTreeSet<&str> = rm
        .sums_u64
        .keys()
        .chain(rm.sums_f64.keys())
        .chain(rm.gauges_u64.keys())
        .chain(rm.histograms_f64.keys())
        .map(String::as_str)
        .collect();
    // Reported only when another test has filled the process-wide coverage map.
    names.remove("honeybeepf_llm_tls_coverage_pods");
    // A Collector's default prometheus exporter stores these as they are; the rules and dashboards query them.
    let expected = std::collections::BTreeSet::from([
        "honeybeepf_active_probes",
        "honeybeepf_llm_agent_session_active_seconds_total",
        "honeybeepf_llm_agent_session_baselines_total",
        "honeybeepf_llm_agent_session_reports_dropped_total",
        "honeybeepf_llm_agent_session_tool_requests_total",
        "honeybeepf_llm_cache_read_tokens_total",
        "honeybeepf_llm_cache_savings_ceiling_usd_total",
        "honeybeepf_llm_cache_write_tokens_total",
        "honeybeepf_llm_cost_usd_total",
        "honeybeepf_llm_h2_midjoin_recorded_total",
        "honeybeepf_llm_h2_resynced_total",
        "honeybeepf_llm_latency_seconds",
        "honeybeepf_llm_provider_config_info",
        "honeybeepf_llm_reasoning_tokens_total",
        "honeybeepf_llm_requests_total",
        "honeybeepf_llm_responses_unparsed_total",
        "honeybeepf_llm_tokens_total",
        "honeybeepf_llm_unpriced_tokens_total",
        "honeybeepf_llm_usage_over_cap_total",
    ]);
    assert_eq!(names, expected);
    shutdown_metrics();
    METRICS.store(None);
    Ok(())
}

#[test]
fn llm_reasoning_tokens_are_a_subset_and_skip_errors() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(None));
    let usage = UsageInfo {
        prompt_tokens: 5,
        completion_tokens: 4,
        thoughts_tokens: Some(4),
        ..UsageInfo::default()
    };
    metrics.record_llm(&usage, 1.0, false, Transport::Tls, vec![]);
    metrics.record_llm(&usage, 1.0, true, Transport::Tls, vec![]);

    let rm = collect(&reader)?;
    let total = |name: &str| -> Result<u64> {
        let sum = rm
            .sum_u64(name)
            .with_context(|| format!("{name} counter not collected"))?;
        Ok(sum.data_points.iter().map(|p| p.value).sum())
    };

    assert_eq!(total("honeybeepf_llm_reasoning_tokens_total")?, 4);
    assert_eq!(total("honeybeepf_llm_tokens_total")?, 9);
    Ok(())
}

#[test]
fn llm_tokens_split_by_modality_with_text_as_the_remainder() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(None));
    let usage = UsageInfo {
        prompt_tokens: 1000,
        completion_tokens: 500,
        input_modalities: ModalityTokens {
            audio: 200,
            image: 100,
            video: 100,
        },
        // All output is image, so the output text remainder is exactly 0.
        output_modalities: ModalityTokens {
            image: 500,
            ..Default::default()
        },
        ..UsageInfo::default()
    };
    metrics.record_llm(&usage, 1.0, false, Transport::Tls, vec![]);

    let rm = collect(&reader)?;
    let attr = |a: &[KeyValue], k: &str| {
        a.iter()
            .find(|kv| kv.key.as_str() == k)
            .map(|kv| kv.value.to_string())
    };
    let by = |token_type: &str, modality: &str| -> u64 {
        rm.sum_u64("honeybeepf_llm_tokens_total").map_or(0, |sum| {
            sum.data_points
                .iter()
                .filter(|p| attr(&p.attributes, "token_type").as_deref() == Some(token_type))
                .filter(|p| attr(&p.attributes, "modality").as_deref() == Some(modality))
                .map(|p| p.value)
                .sum()
        })
    };
    // text is the remainder, and the modality series sum back to each total.
    let prompt = (
        by("prompt", "text"),
        by("prompt", "audio"),
        by("prompt", "image"),
        by("prompt", "video"),
    );
    assert_eq!(prompt, (600, 200, 100, 100));
    // An all-image output still emits text=0, and the series sum to the completion total.
    assert_eq!(
        (by("completion", "text"), by("completion", "image")),
        (0, 500)
    );
    // A modality with no tokens in a direction gets no series.
    assert_eq!(
        (by("completion", "audio"), by("completion", "video")),
        (0, 0)
    );
    Ok(())
}

#[test]
fn llm_fallback_bills_each_attempt_under_its_model_without_a_second_request() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(None));
    let usage = UsageInfo {
        prompt_tokens: 412,
        completion_tokens: 264,
        model: Some("claude-opus-4-8".to_string()),
        iterations: vec![UsageInfo {
            prompt_tokens: 535,
            completion_tokens: 0,
            model: Some("claude-fable-5".to_string()),
            ..UsageInfo::default()
        }],
        ..UsageInfo::default()
    };
    metrics.record_llm_call(
        &usage,
        "claude-opus-4-8",
        1.0,
        false,
        Transport::Tls,
        |model, status, attempt| {
            vec![
                KeyValue::new("model", model.to_string()),
                KeyValue::new("status", status.to_string()),
                KeyValue::new("attempt", attempt.as_str()),
            ]
        },
    );

    let rm = collect(&reader)?;
    let points = |name: &str| -> Vec<(Vec<(String, String)>, u64)> {
        rm.sum_u64(name)
            .map(|sum| {
                sum.data_points
                    .iter()
                    .map(|p| {
                        let attrs = p
                            .attributes
                            .iter()
                            .map(|kv| (kv.key.to_string(), kv.value.to_string()))
                            .collect();
                        (attrs, p.value)
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let total = |name: &str| -> u64 { points(name).iter().map(|(_, v)| v).sum() };
    let tokens_for = |model: &str| -> u64 {
        points("honeybeepf_llm_tokens_total")
            .iter()
            .filter(|(a, _)| a.iter().any(|(k, v)| k == "model" && v == model))
            .map(|(_, v)| v)
            .sum()
    };

    // The served call owns the one request and the latency observation.
    assert_eq!(total("honeybeepf_llm_requests_total"), 1);
    assert_eq!(tokens_for("claude-opus-4-8"), 676);
    assert_eq!(tokens_for("claude-fable-5"), 535);
    Ok(())
}

#[test]
fn llm_fallback_attempt_label_separates_declined_tokens_from_served() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(None));
    // Same model is declined once and serves once; only attempt tells the two rows apart.
    let usage = UsageInfo {
        prompt_tokens: 100,
        completion_tokens: 40,
        model: Some("claude-opus-4-8".to_string()),
        iterations: vec![UsageInfo {
            prompt_tokens: 70,
            completion_tokens: 0,
            model: Some("claude-opus-4-8".to_string()),
            ..UsageInfo::default()
        }],
        ..UsageInfo::default()
    };
    metrics.record_llm_call(
        &usage,
        "claude-opus-4-8",
        1.0,
        false,
        Transport::Tls,
        |model, status, attempt| {
            llm_attrs(
                model,
                status,
                attempt,
                MatchedBy::Unknown,
                #[cfg(feature = "k8s")]
                None,
            )
        },
    );

    let rm = collect(&reader)?;
    let get = |key: &str, attrs: &[KeyValue]| {
        attrs
            .iter()
            .find(|kv| kv.key.as_str() == key)
            .map(|kv| kv.value.to_string())
    };
    // Prompt tokens by attempt: served carries the served call, declined the fallback attempt.
    let prompt_by_attempt = |want: &str| -> u64 {
        rm.sum_u64("honeybeepf_llm_tokens_total").map_or(0, |sum| {
            sum.data_points
                .iter()
                .filter(|p| get("token_type", &p.attributes).as_deref() == Some("prompt"))
                .filter(|p| get("attempt", &p.attributes).as_deref() == Some(want))
                .map(|p| p.value)
                .sum()
        })
    };
    // Distinct series, so a dashboard can read a declined attempt's tokens on their own
    // rather than summed into the served call to the same model.
    assert_eq!(prompt_by_attempt("served"), 100);
    assert_eq!(prompt_by_attempt("declined"), 70);
    // The declined attempt's cost lands on its own attempt="declined" row, not inside
    // the served model's cost.
    let cost_attempts: std::collections::BTreeSet<String> = rm
        .sum_f64("honeybeepf_llm_cost_usd_total")
        .map(|sum| {
            sum.data_points
                .iter()
                .filter(|p| p.value > 0.0)
                .filter_map(|p| get("attempt", &p.attributes))
                .collect()
        })
        .unwrap_or_default();
    assert!(cost_attempts.contains("served"));
    assert!(cost_attempts.contains("declined"));
    Ok(())
}

#[test]
fn llm_suppressed_fallback_attempt_records_tokens_but_no_cost() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    // A custom table prices both models, so a missing cost proves suppression, not a missing price.
    let json = r#"{"version": "t", "providers": [{"name": "p", "source": "s",
        "checked": "2026-10-01", "models": {"served-m": {"input": 2}, "declined-m": {"input": 3}}}]}"#;
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(Some(json)));
    let usage = UsageInfo {
        prompt_tokens: 1_000_000,
        model: Some("served-m".to_string()),
        iterations: vec![UsageInfo {
            prompt_tokens: 1_000_000,
            model: Some("declined-m".to_string()),
            cost_suppressed: true,
            ..UsageInfo::default()
        }],
        ..UsageInfo::default()
    };
    metrics.record_llm_call(
        &usage,
        "served-m",
        1.0,
        false,
        Transport::Tls,
        |model, status, attempt| {
            vec![
                KeyValue::new("model", model.to_string()),
                KeyValue::new("status", status.to_string()),
                KeyValue::new("attempt", attempt.as_str()),
            ]
        },
    );

    let rm = collect(&reader)?;
    let models = |name: &str| -> Vec<String> {
        rm.sum_f64(name)
            .map(|sum| {
                sum.data_points
                    .iter()
                    .filter(|p| p.value > 0.0)
                    .filter_map(|p| {
                        p.attributes
                            .iter()
                            .find(|kv| kv.key.as_str() == "model")
                            .map(|kv| kv.value.to_string())
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    // Both attempts' tokens are recorded, but only the served model is billed.
    let cost_models = models("honeybeepf_llm_cost_usd_total");
    assert!(cost_models.iter().any(|m| m == "served-m"));
    assert!(!cost_models.iter().any(|m| m == "declined-m"));
    Ok(())
}

#[test]
fn llm_advisor_call_is_billed_at_its_own_model_on_an_advisor_row() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let json = r#"{"version": "t", "providers": [{"name": "p", "source": "s", "checked": "2026-12-16",
        "models": {"claude-sonnet-5-5": {"input": 2, "output": 10, "cache_read": 0.1},
                   "claude-opus-5-5": {"input": 4, "output": 20, "cache_read": 0.2}}}]}"#;
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(Some(json)));
    // The advisor tool docs' usage example, executor Sonnet 5.5 and advisor Opus 5.5.
    let usage = UsageInfo {
        prompt_tokens: 2172,
        completion_tokens: 531,
        cache_read_tokens: Some(412),
        model: Some("claude-sonnet-5-5".to_string()),
        iterations: vec![UsageInfo {
            prompt_tokens: 823,
            completion_tokens: 1612,
            model: Some("claude-opus-5-5".to_string()),
            advisor: true,
            ..UsageInfo::default()
        }],
        ..UsageInfo::default()
    };
    metrics.record_llm_call(
        &usage,
        "claude-sonnet-5-5",
        1.0,
        false,
        Transport::Tls,
        |model, status, attempt| {
            vec![
                KeyValue::new("model", model.to_string()),
                KeyValue::new("status", status.to_string()),
                KeyValue::new("attempt", attempt.as_str()),
            ]
        },
    );

    let rm = collect(&reader)?;
    let attr = |attrs: &[KeyValue], key: &str| {
        attrs
            .iter()
            .find(|kv| kv.key.as_str() == key)
            .map(|kv| kv.value.to_string())
    };
    let cost = |attempt: &str, model: &str| -> f64 {
        rm.sum_f64("honeybeepf_llm_cost_usd_total")
            .map_or(0.0, |sum| {
                sum.data_points
                    .iter()
                    .filter(|p| attr(&p.attributes, "attempt").as_deref() == Some(attempt))
                    .filter(|p| attr(&p.attributes, "model").as_deref() == Some(model))
                    .map(|p| p.value)
                    .sum()
            })
    };
    let requests: u64 = rm
        .sum_u64("honeybeepf_llm_requests_total")
        .map_or(0, |sum| sum.data_points.iter().map(|p| p.value).sum());
    assert_eq!(requests, 1);
    // Executor: 1760 x $2 + 412 x $0.10 + 531 x $10; advisor: 823 x $4 + 1612 x $20 (per 1M).
    assert!((cost("served", "claude-sonnet-5-5") - 0.008_871_2).abs() < 1e-9);
    assert!((cost("advisor", "claude-opus-5-5") - 0.035_532).abs() < 1e-9);
    assert!(cost("served", "claude-opus-5-5").abs() < 1e-12);
    Ok(())
}

#[test]
fn llm_on_demand_compaction_is_one_successful_call_on_a_compaction_row() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(None));
    let model = Some("claude-opus-5-6".to_string());
    let usage = UsageInfo {
        model: model.clone(),
        iterations: vec![UsageInfo {
            prompt_tokens: 144,
            completion_tokens: 276,
            model,
            compaction: true,
            ..UsageInfo::default()
        }],
        ..UsageInfo::default()
    };
    metrics.record_llm_call(
        &usage,
        "claude-opus-5-6",
        1.0,
        usage.is_empty(),
        Transport::Tls,
        |_, status, attempt| {
            vec![
                KeyValue::new("status", status.to_string()),
                KeyValue::new("attempt", attempt.as_str()),
            ]
        },
    );

    let rm = collect(&reader)?;
    let has = |attrs: &[KeyValue], key: &str, want: &str| {
        attrs
            .iter()
            .any(|kv| kv.key.as_str() == key && kv.value.as_str() == want)
    };
    let requests = rm
        .sum_u64("honeybeepf_llm_requests_total")
        .context("requests")?;
    assert_eq!(requests.data_points.len(), 1);
    assert_eq!(requests.data_points[0].value, 1);
    assert!(has(
        &requests.data_points[0].attributes,
        "status",
        "success"
    ));
    let tokens = rm
        .sum_u64("honeybeepf_llm_tokens_total")
        .context("tokens")?;
    let cost = rm
        .sum_f64("honeybeepf_llm_cost_usd_total")
        .context("cost")?;
    let compacted: u64 = tokens
        .data_points
        .iter()
        .filter(|p| has(&p.attributes, "attempt", "compaction"))
        .map(|p| p.value)
        .sum();
    assert_eq!(compacted, 420);
    assert_eq!(tokens.data_points.iter().map(|p| p.value).sum::<u64>(), 420);
    let on_row = |p: &&Point<f64>| has(&p.attributes, "attempt", "compaction");
    let usd: f64 = cost
        .data_points
        .iter()
        .filter(on_row)
        .map(|p| p.value)
        .sum();
    assert!((usd - 0.006_096).abs() < 1e-9);
    Ok(())
}

#[test]
fn llm_unparsed_calls_are_counted_by_reason() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(None));
    let pod = || vec![KeyValue::new("target.namespace", "team-a")];
    metrics.record_unparsed("response_too_large", pod());
    metrics.record_unparsed("next_request", pod());
    metrics.record_unparsed("next_request", pod());

    let rm = collect(&reader)?;
    let sum = rm
        .sum_u64("honeybeepf_llm_responses_unparsed_total")
        .context("llm_responses_unparsed_total counter not collected")?;
    let mut points: Vec<(Vec<String>, u64)> = sum
        .data_points
        .iter()
        .map(|p| {
            let mut kv: Vec<String> = p
                .attributes
                .iter()
                .map(|kv| format!("{}={}", kv.key, kv.value))
                .collect();
            kv.sort();
            (kv, p.value)
        })
        .collect();
    points.sort();
    let labels = |reason: &str| {
        vec![
            format!("reason={reason}"),
            "target.namespace=team-a".to_string(),
        ]
    };
    assert_eq!(
        points,
        [
            (labels("next_request"), 2),
            (labels("response_too_large"), 1)
        ]
    );
    Ok(())
}

// #79: operation is on requests, tokens and latency only; cache, reasoning and cost stay off it.
#[test]
fn llm_operation_label_is_on_requests_tokens_latency_only() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(None));

    // gpt-5 has no `cache_write_long` price, so this chat call is unpriced (the unpriced-tokens row)
    // while still emitting cache and reasoning rows; the embedding call is priced and emits a cost row.
    let chat = UsageInfo {
        prompt_tokens: 1200,
        completion_tokens: 800,
        cache_read_tokens: Some(1000),
        cache_write_tokens: Some(200),
        cache_write_long_ttl_tokens: Some(200),
        thoughts_tokens: Some(50),
        model: Some("gpt-5".to_string()),
        ..UsageInfo::default()
    };
    let embeddings = UsageInfo {
        prompt_tokens: 410_000,
        completion_tokens: 0,
        model: Some("text-embedding-3-small".to_string()),
        operation: honeybeepf_llm_core::types::Operation::Embeddings,
        ..UsageInfo::default()
    };
    metrics.record_llm(&chat, 1.0, false, Transport::Tls, vec![]);
    metrics.record_llm(&embeddings, 1.0, false, Transport::Tls, vec![]);

    let rm = collect(&reader)?;
    let label = |attrs: &[KeyValue], key: &str| {
        attrs
            .iter()
            .find(|kv| kv.key.as_str() == key)
            .map(|kv| kv.value.to_string())
    };
    let u64_ops = |name: &str| -> std::collections::BTreeSet<Option<String>> {
        rm.sum_u64(name)
            .map(|sum| {
                sum.data_points
                    .iter()
                    .map(|p| label(&p.attributes, "operation"))
                    .collect()
            })
            .unwrap_or_default()
    };

    // Requests and tokens carry operation, both values present.
    let want: std::collections::BTreeSet<Option<String>> =
        [Some("chat".to_string()), Some("embeddings".to_string())].into();
    assert_eq!(u64_ops("honeybeepf_llm_requests_total"), want);
    assert_eq!(u64_ops("honeybeepf_llm_tokens_total"), want);

    // Latency is a histogram and also carries operation.
    let latency_ops: std::collections::BTreeSet<Option<String>> = rm
        .histogram_f64("honeybeepf_llm_latency_seconds")
        .map(|h| {
            h.data_points
                .iter()
                .map(|p| label(&p.attributes, "operation"))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(latency_ops, want);

    // Cache, reasoning and unpriced rows (u64 sums) must not carry operation (kept off to limit
    // their cardinality). A metric with rows but no operation attribute has the value set {None}.
    let only_none: std::collections::BTreeSet<Option<String>> = [None].into();
    for name in [
        "honeybeepf_llm_cache_read_tokens_total",
        "honeybeepf_llm_cache_write_tokens_total",
        "honeybeepf_llm_reasoning_tokens_total",
        "honeybeepf_llm_unpriced_tokens_total",
    ] {
        assert_eq!(u64_ops(name), only_none, "{name} must not carry operation");
    }
    // Cost (f64 sum) must not carry operation either.
    let cost_has_op = rm
        .sum_f64("honeybeepf_llm_cost_usd_total")
        .is_some_and(|sum| {
            sum.data_points
                .iter()
                .any(|p| label(&p.attributes, "operation").is_some())
        });
    assert!(!cost_has_op, "cost must not carry operation");
    Ok(())
}

#[test]
fn llm_cost_is_priced_per_call_and_unknown_models_stay_unpriced() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(None));
    let priced = UsageInfo {
        prompt_tokens: 1200,
        completion_tokens: 800,
        cache_read_tokens: Some(1000),
        thoughts_tokens: Some(600),
        model: Some("gpt-5".to_string()),
        ..UsageInfo::default()
    };
    let unknown = UsageInfo {
        prompt_tokens: 30,
        completion_tokens: 12,
        model: Some("my-vllm-llama".to_string()),
        ..UsageInfo::default()
    };
    metrics.record_llm(&priced, 1.0, false, Transport::Tls, vec![]);
    metrics.record_llm(&priced, 1.0, true, Transport::Tls, vec![]);
    metrics.record_llm(&unknown, 1.0, false, Transport::Tls, vec![]);

    let rm = collect(&reader)?;
    let label = |attrs: &[KeyValue], key: &str| {
        attrs
            .iter()
            .find(|kv| kv.key.as_str() == key)
            .map(|kv| kv.value.to_string())
    };
    let cost = rm
        .sum_f64("honeybeepf_llm_cost_usd_total")
        .context("llm_cost_usd_total not collected")?;
    // gpt-5, error call not billed: 200×$1.25 + 1000×$0.125 + 800×$10 per million.
    let mut parts: Vec<(Option<String>, f64)> = cost
        .data_points
        .iter()
        .map(|p| (label(&p.attributes, "cost_type"), (p.value * 1e9).round()))
        .collect();
    parts.sort_by(|a, b| a.0.cmp(&b.0));
    let kind = |s: &str| Some(s.to_string());
    assert_eq!(
        parts,
        [
            (kind("cache_read"), 125_000.0),
            (kind("input"), 250_000.0),
            (kind("output"), 8_000_000.0)
        ]
    );
    assert!(cost.data_points.iter().all(|p| {
        label(&p.attributes, "price_table_version").as_deref()
            == Some(PriceTable::builtin().expect("built-in table").version())
    }));
    let unpriced = rm
        .sum_u64("honeybeepf_llm_unpriced_tokens_total")
        .context("llm_unpriced_tokens_total not collected")?;
    let points: Vec<_> = unpriced
        .data_points
        .iter()
        .map(|p| (label(&p.attributes, "reason"), p.value))
        .collect();
    assert_eq!(points, [(kind("unknown_model"), 42)]);
    Ok(())
}

#[test]
fn llm_cache_savings_ceiling_is_emitted_with_the_cache_price_basis() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(None));
    // claude-opus-4-8: input $5, cache read $0.5 per million → 1000 uncached could save $0.0045.
    let usage = UsageInfo {
        prompt_tokens: 1000,
        model: Some("claude-opus-4-8".to_string()),
        ..UsageInfo::default()
    };
    metrics.record_llm(&usage, 1.0, false, Transport::Tls, vec![]);

    let rm = collect(&reader)?;
    let ceiling = rm
        .sum_f64("honeybeepf_llm_cache_savings_ceiling_usd_total")
        .context("ceiling counter not collected")?;
    let point = ceiling.data_points.first().context("one ceiling point")?;
    assert_eq!((point.value * 1e6).round(), 4500.0);
    let basis = point
        .attributes
        .iter()
        .find(|kv| kv.key.as_str() == "cache_price")
        .map(|kv| kv.value.to_string());
    assert_eq!(basis.as_deref(), Some("known"));
    Ok(())
}

#[test]
fn llm_cache_savings_ceiling_skips_unpriced_calls_and_flags_assumed_free() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(None));
    // gpt-5.5-pro: input $30, no cache-read price → 1000 uncached bounds at the full input cost.
    let priced = UsageInfo {
        prompt_tokens: 1000,
        model: Some("gpt-5.5-pro".to_string()),
        ..UsageInfo::default()
    };
    metrics.record_llm(&priced, 1.0, false, Transport::Tls, vec![]);
    // Same model reporting a cache read has no cache-read price, so cost() cannot price it;
    // the ceiling must not be emitted for a call that never reaches the cost panels.
    let unpriced = UsageInfo {
        prompt_tokens: 1000,
        cache_read_tokens: Some(300),
        model: Some("gpt-5.5-pro".to_string()),
        ..UsageInfo::default()
    };
    metrics.record_llm(&unpriced, 1.0, false, Transport::Tls, vec![]);

    let rm = collect(&reader)?;
    let ceiling = rm
        .sum_f64("honeybeepf_llm_cache_savings_ceiling_usd_total")
        .context("ceiling counter not collected")?;
    assert_eq!(
        ceiling.data_points.len(),
        1,
        "only the priced call contributes"
    );
    let point = &ceiling.data_points[0];
    assert_eq!((point.value * 1e6).round(), 30000.0);
    let attr = |key| {
        point
            .attributes
            .iter()
            .find(|kv| kv.key.as_str() == key)
            .map(|kv| kv.value.to_string())
    };
    assert_eq!(attr("cache_price").as_deref(), Some("assumed_free"));
    assert_eq!(
        attr("reason"),
        None,
        "the unpriced reason label never leaks here"
    );
    Ok(())
}

// Embeddings are priced but offer no prompt cache, so they must not inflate the savings ceiling.
// record_llm adds no model label, so each call is checked on its own reader by point count.
#[test]
fn llm_cache_savings_ceiling_excludes_priced_embeddings() -> Result<()> {
    let ceiling_points = |usage: &UsageInfo| -> Result<(usize, usize)> {
        let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
        let provider = SdkMeterProvider::builder()
            .with_reader(reader.clone())
            .build();
        let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(None));
        metrics.record_llm(usage, 1.0, false, Transport::Tls, vec![]);
        let rm = collect(&reader)?;
        let points = |name: &str| rm.sum_f64(name).map_or(0, |s| s.data_points.len());
        Ok((
            points("honeybeepf_llm_cost_usd_total"),
            points("honeybeepf_llm_cache_savings_ceiling_usd_total"),
        ))
    };
    // Priced embedding call: input cost is recorded, but no savings-ceiling point.
    let embeddings = UsageInfo {
        prompt_tokens: 1000,
        model: Some("text-embedding-3-small".to_string()),
        operation: Operation::Embeddings,
        ..UsageInfo::default()
    };
    let (cost, ceiling) = ceiling_points(&embeddings)?;
    assert!(cost > 0, "the embedding call is still priced");
    assert_eq!(ceiling, 0, "embeddings raise no savings ceiling");
    // Control: the same shape as a chat call does raise one, so the guard is not suppressing all.
    let chat = UsageInfo {
        prompt_tokens: 1000,
        model: Some("gpt-5.5-pro".to_string()),
        ..UsageInfo::default()
    };
    assert_eq!(ceiling_points(&chat)?.1, 1, "chat still raises a ceiling");
    Ok(())
}

#[test]
fn custom_prices_merge_over_the_builtin_table_or_are_ignored() {
    let json = r#"{"version": "acme", "providers": [{"name": "vllm", "source": "s",
        "checked": "2026-10-01", "models": {"my-vllm-llama": {"input": 1}}}]}"#;
    let version = |custom| load_prices(custom).map(|p| p.version.value.to_string());
    let builtin = version(None).expect("built-in table loads");
    assert_eq!(version(Some("{")), Some(builtin.clone()));
    assert!(version(Some(json)).is_some_and(|v| v.starts_with(&format!("{builtin}+custom-"))));
}

/// A ConfigMap volume: `prices.json -> ..data/prices.json`, `..data -> ..<n>`.
struct ConfigMapDir {
    root: std::path::PathBuf,
    n: u32,
}

impl ConfigMapDir {
    fn new(name: &str) -> Result<Self> {
        let dir = format!("hb-prices-{name}-{}", std::process::id());
        let root = std::env::temp_dir().join(dir);
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root)?;
        std::os::unix::fs::symlink("..data/prices.json", root.join("prices.json"))?;
        Ok(Self { root, n: 0 })
    }

    fn path(&self) -> String {
        self.root.join("prices.json").to_string_lossy().into_owned()
    }

    /// Publish new contents the way kubelet does: a new directory, then a rename over `..data`.
    fn publish(&mut self, contents: impl AsRef<[u8]>) -> Result<()> {
        self.n += 1;
        let dir = format!("..{}", self.n);
        std::fs::create_dir(self.root.join(&dir))?;
        std::fs::write(self.root.join(&dir).join("prices.json"), contents)?;
        std::os::unix::fs::symlink(&dir, self.root.join("..data_tmp"))?;
        std::fs::rename(self.root.join("..data_tmp"), self.root.join("..data"))?;
        let old = self.root.join(format!("..{}", self.n - 1));
        let _ = std::fs::remove_dir_all(old);
        Ok(())
    }
}

impl Drop for ConfigMapDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn vllm_prices(input: &str) -> String {
    format!(
        r#"{{"version": "acme", "providers": [{{"name": "vllm", "source": "s",
        "checked": "2026-10-01", "models": {{"my-vllm-llama": {{"input": {input}}}}}}}]}}"#
    )
}

fn vllm_call() -> UsageInfo {
    UsageInfo {
        prompt_tokens: 1_000_000,
        model: Some("my-vllm-llama".to_string()),
        ..UsageInfo::default()
    }
}

#[test]
fn price_file_swaps_the_table_only_for_new_contents_that_pass_the_checks() -> Result<()> {
    let mut dir = ConfigMapDir::new("swap")?;
    let mut file = PriceFile::new(dir.path());
    assert_eq!(file.changed(), None, "no file yet");
    dir.publish(vllm_prices("1"))?;
    let prices = ArcSwapOption::from_pointee(load_prices(file.changed()));
    let mut files = PriceInputs {
        custom: Some(file),
        ..PriceInputs::default()
    };
    let input_usd = |p: &ArcSwapOption<Prices>| {
        let cost = p.load().as_deref().map(|p| p.table.cost(&vllm_call()));
        cost.and_then(Result::ok).map(|c| c.input)
    };
    assert_eq!(input_usd(&prices), Some(1.0));
    let loaded = prices.load_full().context("prices loaded")?;
    let kept = |p: &ArcSwapOption<Prices>| p.load_full().is_some_and(|t| Arc::ptr_eq(&t, &loaded));

    for (contents, why) in [
        (vllm_prices("1"), "same contents rewritten"),
        ("{".to_string(), "not JSON"),
        (vllm_prices("-1"), "fails the table checks"),
        (vllm_prices("1"), "back to the loaded contents"),
    ] {
        dir.publish(contents)?;
        reload_prices(&prices, &mut files);
        assert!(kept(&prices), "{why}");
    }
    dir.publish(b"{\"version\": \"\xff\"}")?;
    reload_prices(&prices, &mut files);
    assert!(kept(&prices), "not UTF-8");
    std::fs::remove_file(dir.root.join("..data"))?;
    reload_prices(&prices, &mut files);
    assert!(kept(&prices), "file removed");

    dir.publish(vllm_prices("2"))?;
    reload_prices(&prices, &mut files);
    assert_eq!(input_usd(&prices), Some(2.0));
    let version =
        |p: &ArcSwapOption<Prices>| p.load().as_deref().map(|p| p.table.version().to_string());
    assert!(version(&prices).is_some_and(|v| v != loaded.table.version()));
    Ok(())
}

#[test]
fn price_file_rejected_at_startup_is_loaded_once_fixed() -> Result<()> {
    let mut dir = ConfigMapDir::new("fixed")?;
    dir.publish(vllm_prices("-1"))?;
    let mut file = PriceFile::new(dir.path());
    let prices = ArcSwapOption::from_pointee(load_prices(file.changed()));
    let mut files = PriceInputs {
        custom: Some(file),
        ..PriceInputs::default()
    };
    let builtin = load_prices(None).context("built-in table loads")?;
    let builtin = builtin.table.version();
    let version =
        |p: &ArcSwapOption<Prices>| p.load().as_deref().map(|p| p.table.version().to_string());
    assert_eq!(version(&prices).as_deref(), Some(builtin));
    reload_prices(&prices, &mut files);
    assert_eq!(
        version(&prices).as_deref(),
        Some(builtin),
        "same rejected file"
    );

    dir.publish(vllm_prices("1"))?;
    reload_prices(&prices, &mut files);
    let custom = format!("{builtin}+custom-");
    assert!(version(&prices).is_some_and(|v| v.starts_with(&custom)));
    Ok(())
}

#[test]
fn llm_cost_after_a_reload_has_the_new_price_and_version() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let mut dir = ConfigMapDir::new("label")?;
    dir.publish(vllm_prices("1"))?;
    let mut file = PriceFile::new(dir.path());
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(file.changed()));
    let mut files = PriceInputs {
        custom: Some(file),
        ..PriceInputs::default()
    };
    metrics.record_llm(&vllm_call(), 1.0, false, Transport::Tls, vec![]);
    dir.publish(vllm_prices("3"))?;
    reload_prices(&metrics.prices, &mut files);
    metrics.record_llm(&vllm_call(), 1.0, false, Transport::Tls, vec![]);

    let rm = collect(&reader)?;
    let cost = rm
        .sum_f64("honeybeepf_llm_cost_usd_total")
        .context("llm_cost_usd_total counter not collected")?;
    let mut points: Vec<(f64, String)> = cost
        .data_points
        .iter()
        .filter_map(|p| {
            let version = p
                .attributes
                .iter()
                .find(|kv| kv.key.as_str() == "price_table_version");
            version.map(|kv| (p.value, kv.value.to_string()))
        })
        .collect();
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    let usd: Vec<f64> = points.iter().map(|p| p.0).collect();
    assert_eq!(usd, [1.0, 3.0]);
    assert!(points[0].1.contains("+custom-") && points[0].1 != points[1].1);
    Ok(())
}

#[test]
fn series_budget_is_spent_by_distinct_sets_only() {
    let budget = rotate::SeriesBudget::default();
    let attrs = |i: usize| [KeyValue::new("target.pod.name", format!("job-{i}"))];
    for i in 0..rotate::ROTATE_AT - 1 {
        budget.note("llm_requests_total", &attrs(i), 1u64.into());
        budget.note("llm_requests_total", &attrs(i), 1u64.into());
        budget.note("llm_tokens_total", &attrs(i), 1u64.into());
    }
    assert!(!budget.due(), "repeats and other instruments do not count");
    budget.note("llm_requests_total", &attrs(rotate::ROTATE_AT), 1u64.into());
    assert!(budget.due());
}

/// A series past the SDK's limit goes to its overflow series at once, and nothing is kept of it.
#[test]
fn series_past_the_sdk_limit_are_not_kept() {
    let hold = Duration::from_secs(90);
    let budget = rotate::SeriesBudget::new(hold);
    let note = |i: usize| {
        let attrs = [KeyValue::new("target.pod.name", format!("job-{i}"))];
        budget.note("llm_requests_total", &attrs, 1u64.into())
    };
    for i in 0..2_000 {
        assert_eq!(note(i), 0u64.into(), "held at 0");
    }
    assert_eq!(note(2_000), 1u64.into());
    assert_eq!(note(0), 0u64.into(), "a kept one goes on");
    let kept = std::cell::Cell::new(0);
    budget.release(Instant::now() + hold, |_, _, _| kept.set(kept.get() + 1));
    assert_eq!(kept.get(), 2_000);
}

fn manual_provider() -> (SdkMeterProvider, SharedReader) {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    (provider, reader)
}

/// `llm_responses_unparsed_total` by pod name in the `batch` namespace, and the count in the overflow series.
#[cfg(feature = "k8s")]
fn unparsed_by_pod(reader: &SharedReader) -> Result<(HashMap<String, u64>, u64)> {
    let rm = collect(reader)?;
    let sum = rm
        .sum_u64("honeybeepf_llm_responses_unparsed_total")
        .context("llm_responses_unparsed_total not collected")?;
    // Other tests record into the global metrics at the same time; count only this test's namespace.
    let attr = |p: &Point<u64>, key: &str| {
        p.attributes
            .iter()
            .find(|kv| kv.key.as_str() == key)
            .map(|kv| kv.value.to_string())
    };
    let (mut pods, mut overflow) = (HashMap::new(), 0);
    for p in &sum.data_points {
        if attr(p, "otel.metric.overflow").is_some() {
            overflow += p.value;
        } else if attr(p, "target.namespace").as_deref() == Some("batch")
            && let Some(pod) = attr(p, "target.pod.name")
        {
            *pods.entry(pod).or_default() += p.value;
        }
    }
    Ok((pods, overflow))
}

#[cfg(feature = "k8s")]
fn job_pod(i: usize) -> Option<Arc<PodInfo>> {
    Some(Arc::new(PodInfo {
        pod_name: format!("job-{i}"),
        namespace: "batch".to_string(),
        workload_kind: Some("CronJob".to_string()),
        workload_name: Some("nightly".to_string()),
        pod_labels: vec![],
    }))
}

#[cfg(feature = "k8s")]
#[test]
#[serial]
fn a_rebuild_drops_stale_pods_so_new_ones_stay_out_of_the_overflow_series() -> Result<()> {
    let prices = Arc::new(ArcSwapOption::empty());
    let (first, first_reader) = manual_provider();
    install(first, prices.clone());
    // A node that ran 2,100 short-lived pods: past the SDK's 2,000 series per instrument.
    for i in 0..rotate::ROTATE_AT {
        record_llm_unparsed("capture_lost", job_pod(i).as_ref());
    }
    assert!(metrics().is_some_and(|m| m.budget.due()));

    let (second, second_reader) = manual_provider();
    let (old, old_metrics) =
        install(second, prices).context("the first provider is handed back")?;
    // Every pod so far is long gone: nothing is active.
    let new = metrics().context("metrics installed")?;
    assert_eq!(old_metrics.budget.carry_over(&new, Duration::ZERO), 0);
    for i in rotate::ROTATE_AT..2100 {
        record_llm_unparsed("capture_lost", job_pod(i).as_ref());
    }

    let (first_pods, first_overflow) = unparsed_by_pod(&first_reader)?;
    let (second_pods, second_overflow) = unparsed_by_pod(&second_reader)?;
    assert_eq!((first_pods.len(), first_overflow), (rotate::ROTATE_AT, 0));
    assert_eq!(
        (second_pods.len(), second_overflow),
        (2100 - rotate::ROTATE_AT, 0)
    );
    old.shutdown()?;
    shutdown_metrics();
    METRICS.store(None);
    Ok(())
}

#[cfg(feature = "k8s")]
#[test]
#[serial]
fn a_rebuild_carries_active_totals_so_no_series_goes_backwards() -> Result<()> {
    let prices = Arc::new(ArcSwapOption::empty());
    let (first, first_reader) = manual_provider();
    install(first, prices.clone());
    for (pod, calls) in [(0, 3), (1, 2)] {
        for _ in 0..calls {
            record_llm_unparsed("capture_lost", job_pod(pod).as_ref());
        }
    }
    let (second, second_reader) = manual_provider();
    let (old, old_metrics) =
        install(second, prices).context("the first provider is handed back")?;
    // Recorded during the drain, on the new provider.
    record_llm_unparsed("capture_lost", job_pod(0).as_ref());
    let new = metrics().context("metrics installed")?;
    let window = Duration::from_secs(rotate::ACTIVE_WINDOW_SECS);
    // Tests running at the same time record into the global metrics too, and their series carry over with
    // this test's two; the per-pod totals below check that this test's series carried.
    assert!(old_metrics.budget.carry_over(&new, window) >= 2);

    let (first_pods, _) = unparsed_by_pod(&first_reader)?;
    let (second_pods, _) = unparsed_by_pod(&second_reader)?;
    assert_eq!(
        first_pods,
        HashMap::from([("job-0".into(), 3), ("job-1".into(), 2)])
    );
    assert_eq!(
        second_pods,
        HashMap::from([("job-0".into(), 4), ("job-1".into(), 2)])
    );
    old.shutdown()?;
    shutdown_metrics();
    METRICS.store(None);
    Ok(())
}

/// Metrics that hold a new series at 0 for `HOLD`.
fn holding() -> (HoneyBeeMetrics, SharedReader, SdkMeterProvider) {
    let (provider, reader) = manual_provider();
    let mut metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(None));
    metrics.budget = rotate::SeriesBudget::new(HOLD);
    (metrics, reader, provider)
}

#[test]
fn a_new_series_is_exported_at_0_first_and_each_call_is_counted_once() -> Result<()> {
    // a, b, c: a call of that pod · `.` half a hold passes · `!` a whole one does
    // `|` the provider is replaced · `>` its totals are carried over
    for (steps, exported) in [
        ("aa.a", "a=0"),
        ("aa.a!", "a=3"),
        ("aa!!", "a=2"),
        ("aa!ab", "a=3 b=0"),
        ("a|>!", "a=1"),
        ("a|a!>", "a=2"),
        ("aa!b|abc>", "a=3 b=0 c=0"),
        ("aa!b|abc>|abc>", "a=4 b=0 c=0"),
        ("aa!b|abc>|abc>!", "a=4 b=3 c=2"),
    ] {
        let (mut now, mut old) = (holding(), holding());
        for step in steps.chars() {
            match step {
                '.' => now.0.release(Instant::now() + HOLD / 2),
                '!' => now.0.release(Instant::now() + HOLD),
                '|' => old = std::mem::replace(&mut now, holding()),
                '>' => _ = old.0.budget.carry_over(&now.0, HOLD),
                pod => now
                    .0
                    .record_over_cap(vec![KeyValue::new("pod", pod.to_string())]),
            }
        }
        let rm = collect(&now.1)?;
        let sum = rm.sum_u64("honeybeepf_llm_usage_over_cap_total");
        let point = |p: &Point<u64>| format!("{}={}", p.attributes[0].value, p.value);
        let mut got: Vec<_> = sum.context(steps)?.data_points.iter().map(point).collect();
        got.sort();
        assert_eq!(got.join(" "), exported, "{steps}");
    }
    Ok(())
}

#[test]
fn every_counter_starts_its_series_at_0() -> Result<()> {
    use crate::probes::builtin::llm::agent_sessions::{AgentSessions, Totals};
    let (m, reader, _provider) = holding();
    for model in ["gpt-5", "no-such-model"] {
        let usage = UsageInfo {
            prompt_tokens: 100,
            completion_tokens: 50,
            cache_read_tokens: Some(10),
            cache_write_tokens: Some(0),
            thoughts_tokens: Some(5),
            model: Some(model.into()),
            ..UsageInfo::default()
        };
        m.record_llm(&usage, 1.0, false, Transport::Tls, vec![]);
    }
    let session = serde_json::json!({"input_tokens": 10, "active_seconds": 420,
        "server_tool_use": {"web_search_requests": 3}, "list_cost": {"amount": "31", "currency": "USD"}});
    let t = Totals::from_usage(&session).context("usage")?;
    let (growth, _) = (AgentSessions::default().created("s".into(), None, t)).context("grew")?;
    m.record_agent_session(&growth, "m", Transport::Tls, vec![], vec![]);
    m.record_agent_session_baseline(&[]);
    m.record_agent_session_dropped("gap", vec![]);
    m.record_unparsed("capture_lost", vec![]);
    m.record_resynced(vec![]);
    m.record_midjoin(vec![]);
    m.record_over_cap(vec![]);

    let rm = collect(&reader)?;
    assert_eq!((rm.sums_u64.len(), rm.sums_f64.len()), (13, 3));
    let zero_u64 = |s: &Series<Point<u64>>| s.data_points.iter().all(|p| p.value == 0);
    let zero_f64 = |s: &Series<Point<f64>>| s.data_points.iter().all(|p| p.value == 0.0);
    assert!(rm.sums_u64.values().all(zero_u64) && rm.sums_f64.values().all(zero_f64));
    Ok(())
}

#[test]
#[serial]
fn shutdown_exports_first_values_still_held() -> Result<()> {
    // Held by the current metrics, or by those a rebuild has just replaced.
    for in_drain in [false, true] {
        let ((metrics, reader, _provider), (old, _, old_provider)) = (holding(), holding());
        let holder = if in_drain { &old } else { &metrics };
        holder.record_midjoin(vec![]);
        let metrics = Arc::new(metrics);
        METRICS.store(Some(metrics.clone()));
        *rotate::REPLACED.lock().expect("lock") =
            in_drain.then(|| (old_provider.clone(), Arc::new(old)));
        shutdown_metrics();
        // Recorded between the release and the last export.
        metrics.record_resynced(vec![]);
        METRICS.store(None);
        assert_eq!(old_provider.shutdown().is_err(), in_drain, "closed once");
        let rm = collect(&reader)?;
        for name in ["midjoin_recorded", "resynced"] {
            let sum = rm.sum_u64(&format!("honeybeepf_llm_h2_{name}_total"));
            let points = &sum.context(name)?.data_points;
            assert!(points.iter().any(|p| p.value >= 1), "{name}: {points:?}");
        }
    }
    Ok(())
}

#[test]
fn shape_matched_calls_carry_match_shape_and_host_matched_calls_no_match_label() {
    let has_match = |matched| {
        llm_attrs(
            "m",
            "success",
            Attempt::Served,
            matched,
            #[cfg(feature = "k8s")]
            None,
        )
        .iter()
        .find(|kv| kv.key.as_str() == "match")
        .map(|kv| kv.value.as_str().into_owned())
    };
    assert_eq!(has_match(MatchedBy::Shape).as_deref(), Some("shape"));
    assert_eq!(has_match(MatchedBy::Host("openai")), None);
    assert_eq!(has_match(MatchedBy::Gateway("litellm")), None);
}

#[test]
fn gateway_calls_carry_hop_gateway_and_other_calls_no_hop_label() {
    let hop = |matched| {
        llm_attrs(
            "m",
            "success",
            Attempt::Served,
            matched,
            #[cfg(feature = "k8s")]
            None,
        )
        .iter()
        .find(|kv| kv.key.as_str() == "hop")
        .map(|kv| kv.value.as_str().into_owned())
    };
    assert_eq!(
        hop(MatchedBy::Gateway("litellm")).as_deref(),
        Some("gateway")
    );
    assert_eq!(hop(MatchedBy::Host("openai")), None);
    assert_eq!(hop(MatchedBy::Shape), None);
}

#[test]
fn every_unit_is_already_a_word_of_its_metric_name() -> Result<()> {
    // The Prometheus exporter appends a unit the name lacks, renaming the series alerts and docs read.
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let m = HoneyBeeMetrics::new(&provider.meter("test"), None);
    for counter in [
        &m.llm_requests_total,
        &m.llm_tokens_total,
        &m.llm_cache_read_tokens_total,
        &m.llm_cache_write_tokens_total,
        &m.llm_reasoning_tokens_total,
        &m.llm_responses_unparsed_total,
        &m.llm_h2_resynced_total,
        &m.llm_h2_midjoin_recorded_total,
        &m.llm_usage_over_cap_total,
        &m.llm_unpriced_tokens_total,
        &m.llm_agent_session_tool_requests_total,
        &m.llm_agent_session_baselines_total,
        &m.llm_agent_session_reports_dropped_total,
    ] {
        counter.add(1, &[]);
    }
    m.llm_cost_usd_total.add(1.0, &[]);
    m.llm_agent_session_active_seconds_total.add(1.0, &[]);
    m.llm_cache_savings_ceiling_usd_total.add(1.0, &[]);
    m.llm_latency_seconds.record(1.0, &[]);

    let mut rm = ResourceMetrics::default();
    reader.collect(&mut rm)?;
    let metrics: Vec<_> = rm.scope_metrics().flat_map(|s| s.metrics()).collect();
    assert_eq!(metrics.len(), 17);
    for metric in metrics {
        let unit = match metric.unit() {
            "s" => "seconds",
            unit => unit,
        };
        assert!(
            unit.is_empty() || metric.name().split('_').any(|word| word == unit),
            "{} has unit {unit}",
            metric.name()
        );
    }
    Ok(())
}

#[test]
fn export_interval_is_the_variable_in_milliseconds_or_30_seconds() {
    assert_eq!(export_interval(None), Duration::from_secs(30));
    assert_eq!(export_interval(Some("")), Duration::from_secs(30));
    assert_eq!(export_interval(Some(" 15000 ")), Duration::from_secs(15));
    for bad in ["0", "15s", "-5"] {
        assert_eq!(export_interval(Some(bad)), Duration::from_secs(30), "{bad}");
    }
}

#[test]
fn first_value_hold_is_a_scrape_and_an_export_interval() {
    for (export, scrape, secs) in [
        (None, None, 90),
        (Some("15000"), Some("30000"), 45),
        (None, Some("86400000"), 600),
    ] {
        assert_eq!(first_value_hold(export, scrape).as_secs(), secs);
    }
    assert!(MAX_FIRST_VALUE_HOLD.as_secs() < rotate::ACTIVE_WINDOW_SECS);
}

#[test]
fn llm_agent_session_growth_records_tokens_list_cost_runtime_and_tools() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    // The built-in table prices the model; the session's cost must still be its list cost alone.
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(None));
    use crate::probes::builtin::llm::agent_sessions::{AgentSessions, Totals};
    let usage = serde_json::json!({
        "input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 100,
        "cache_creation": {"ephemeral_5m_input_tokens": 50}, "active_seconds": 420,
        "server_tool_use": {"web_search_requests": 3}, "list_cost": {"amount": "31", "currency": "USD"},
    });
    let totals = Totals::from_usage(&usage).expect("usage");
    let (growth, _) = AgentSessions::default()
        .created("sesn_t".into(), None, totals)
        .expect("grew");
    let attrs = vec![KeyValue::new("model", "claude-opus-5-5")];
    metrics.record_agent_session(
        &growth,
        "claude-opus-5-5",
        Transport::Tls,
        attrs.clone(),
        attrs,
    );

    let rm = collect(&reader)?;
    let label = |p: &[KeyValue], key: &str| {
        p.iter()
            .find(|kv| kv.key.as_str() == key)
            .map(|kv| kv.value.to_string())
    };
    let tokens = rm.sum_u64("honeybeepf_llm_tokens_total").expect("tokens");
    let total: u64 = tokens.data_points.iter().map(|p| p.value).sum();
    assert_eq!(total, 165);
    assert!(
        tokens
            .data_points
            .iter()
            .all(|p| { label(&p.attributes, "operation").as_deref() == Some("agent_session") })
    );
    let cost = rm.sum_f64("honeybeepf_llm_cost_usd_total").expect("cost");
    assert_eq!(cost.data_points.len(), 1, "{:?}", cost.data_points);
    assert_eq!(cost.data_points[0].value, 0.31);
    assert_eq!(
        label(&cost.data_points[0].attributes, "cost_type").as_deref(),
        Some("agent_session")
    );
    assert!(rm.sum_u64("honeybeepf_llm_unpriced_tokens_total").is_none());
    let active = rm
        .sum_f64("honeybeepf_llm_agent_session_active_seconds_total")
        .expect("active");
    assert_eq!(active.data_points[0].value, 420.0);
    let tools = rm
        .sum_u64("honeybeepf_llm_agent_session_tool_requests_total")
        .expect("tools");
    assert_eq!(tools.data_points.len(), 1);
    assert_eq!(tools.data_points[0].value, 3);
    assert_eq!(
        label(&tools.data_points[0].attributes, "tool").as_deref(),
        Some("web_search")
    );
    Ok(())
}

#[test]
fn llm_agent_session_baseline_counts_one_under_the_session_labels() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), None);
    let attrs = session_attrs(
        "unknown",
        #[cfg(feature = "k8s")]
        None,
    );
    metrics.record_agent_session_baseline(&attrs);

    let rm = collect(&reader)?;
    let baselines = rm
        .sum_u64("honeybeepf_llm_agent_session_baselines_total")
        .expect("baselines");
    assert_eq!(baselines.data_points.len(), 1);
    assert_eq!(baselines.data_points[0].value, 1);
    let point = &baselines.data_points[0].attributes;
    assert_eq!(point.len(), attrs.len());
    assert!(attrs.iter().all(|kv| point.contains(kv)), "{point:?}");
    Ok(())
}

#[test]
fn llm_agent_session_dropped_line_counts_one_under_its_reason() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), None);
    let attrs = session_attrs(
        "claude-opus-5-5",
        #[cfg(feature = "k8s")]
        None,
    );
    metrics.record_agent_session_dropped("gap", attrs.clone());

    let rm = collect(&reader)?;
    let dropped = rm
        .sum_u64("honeybeepf_llm_agent_session_reports_dropped_total")
        .expect("dropped");
    assert_eq!(dropped.data_points.len(), 1);
    assert_eq!(dropped.data_points[0].value, 1);
    let point = &dropped.data_points[0].attributes;
    assert!(point.contains(&KeyValue::new("reason", "gap")), "{point:?}");
    assert!(attrs.iter().all(|kv| point.contains(kv)), "{point:?}");
    Ok(())
}

/// The built-in table with each provider checked on `day`, as a later or earlier published table would be.
fn table_checked_on(day: &str) -> Result<String> {
    let mut json = include_str!("../../../honeybeepf-llm-core/src/prices.json").to_string();
    for s in PriceTable::builtin()?.sources() {
        json = json.replace(
            &format!("\"checked\": \"{}\"", s.checked),
            &format!("\"checked\": \"{day}\""),
        );
    }
    Ok(json)
}

#[test]
fn a_synced_table_replaces_the_built_in_one_only_when_valid_and_not_older() -> Result<()> {
    let builtin = PriceTable::builtin()?;
    let version = |synced: Option<&str>| base_table(synced).map(|t| t.version().to_string());
    assert!(version(Some(&table_checked_on("2099-01-01")?))?.starts_with("2099-01-01."));
    assert_eq!(
        version(Some(&table_checked_on("2000-01-01")?))?,
        builtin.version()
    );
    assert_eq!(version(Some("{"))?, builtin.version());
    assert_eq!(version(None)?, builtin.version());
    Ok(())
}

#[test]
fn a_synced_table_change_reloads_with_the_users_prices_over_it() -> Result<()> {
    let mut synced_dir = ConfigMapDir::new("synced")?;
    let mut custom_dir = ConfigMapDir::new("over-synced")?;
    custom_dir.publish(vllm_prices("1"))?;
    let mut files = PriceInputs {
        synced: Some(PriceFile::new(synced_dir.path())),
        custom: Some(PriceFile::new(custom_dir.path())),
    };
    let custom = files
        .custom
        .as_mut()
        .and_then(PriceFile::changed)
        .map(str::to_owned);
    let prices = ArcSwapOption::from_pointee(load_prices_over(None, custom.as_deref()));
    let version =
        |p: &ArcSwapOption<Prices>| p.load().as_deref().map(|p| p.table.version().to_string());
    let builtin = PriceTable::builtin()?.version().to_string();
    assert!(version(&prices).is_some_and(|v| v.starts_with(&format!("{builtin}+custom-"))));

    synced_dir.publish(table_checked_on("2099-01-01")?)?;
    reload_prices(&prices, &mut files);
    assert!(
        version(&prices).is_some_and(|v| v.starts_with("2099-01-01.") && v.contains("+custom-"))
    );
    let input = prices.load().as_deref().map(|p| p.table.cost(&vllm_call()));
    assert_eq!(
        input.and_then(Result::ok).map(|c| c.input),
        Some(1.0),
        "the user's price still applies"
    );
    Ok(())
}

/// Model `m` at $2 in, $0.20 cache read, $2.50 cache write and $10 out per million tokens, and a free `free`.
fn list_prices() -> Option<Prices> {
    load_prices(Some(
        r#"{"version": "t", "providers": [{"name": "p", "source": "s", "checked": "2026-10-01", "models": {
            "m": {"input": 2, "cache_read": 0.2, "cache_write": 2.5, "output": 10},
            "free": {"input": 0, "output": 0}}}]}"#,
    ))
}

fn call_of(model: &str, prompt_tokens: u64, completion_tokens: u64) -> UsageInfo {
    UsageInfo {
        prompt_tokens,
        completion_tokens,
        model: Some(model.to_string()),
        ..UsageInfo::default()
    }
}

#[test]
fn list_cost_shows_small_and_unknown_costs_for_what_they_are() -> Result<()> {
    let prices = list_prices().context("prices")?;
    let cached = UsageInfo {
        cache_read_tokens: Some(8_000),
        cache_write_tokens: Some(1_000),
        ..call_of("m", 10_000, 100)
    };
    let with = |attempt: UsageInfo| UsageInfo {
        iterations: vec![attempt],
        ..call_of("m", 1_000, 900)
    };
    let suppressed = UsageInfo {
        cost_suppressed: true,
        ..call_of("m", 1_000_000, 0)
    };
    for (usage, shown) in [
        (call_of("m", 1_000, 900), "$0.0110"),
        (call_of("m", 1_000_000, 1_000_000), "$12.0000"),
        (cached, "$0.0071"),
        (call_of("m", 25, 0), "$0.0001"),
        (call_of("m", 24, 0), "<$0.0001"),
        (call_of("m", 1, 0), "<$0.0001"),
        (call_of("free", 1_000, 900), "$0.0000"),
        (call_of("x", 1_000, 900), "no price known (unknown_model)"),
        (with(call_of("m", 1_000, 0)), "$0.0130"),
        (with(suppressed), "$0.0110"),
        (
            with(call_of("x", 1_000, 0)),
            "$0.0110 + no price known (unknown_model)",
        ),
    ] {
        assert_eq!(prices.list_cost(&usage).to_string(), shown, "{usage:?}");
    }
    Ok(())
}

#[test]
fn the_logged_cost_is_the_recorded_one_and_the_same_without_metrics() -> Result<()> {
    let (provider, reader) = manual_provider();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), list_prices());
    let usage = UsageInfo {
        cache_read_tokens: Some(500),
        iterations: vec![call_of("m", 700, 30), call_of("x", 5, 5)],
        ..call_of("m", 1_000, 900)
    };
    let record = |is_error| {
        metrics.record_llm_call(&usage, "m", 1.0, is_error, Transport::Tls, |_, _, _| vec![])
    };
    let logged = record(false).context("no cost for the log")?;
    let recorded: f64 = collect(&reader)?
        .sum_f64("honeybeepf_llm_cost_usd_total")
        .context("cost")?
        .data_points
        .iter()
        .map(|p| p.value)
        .sum();
    assert!((logged.usd - recorded).abs() < 1e-12);
    assert_eq!(
        Some(logged),
        list_prices().map(|prices| prices.list_cost(&usage))
    );
    Ok(())
}

#[test]
#[serial]
fn a_call_has_a_cost_for_its_log_line_without_an_otlp_endpoint() {
    METRICS.store(None);
    PRICES.store(list_prices().map(Arc::new));
    let cost = |is_error| {
        record_llm_request(
            &call_of("m", 1_000, 900),
            "m",
            1.0,
            is_error,
            Transport::Tls,
            MatchedBy::Unknown,
            #[cfg(feature = "k8s")]
            None,
        )
        .map(|cost| cost.to_string())
    };
    assert_eq!(cost(false).as_deref(), Some("$0.0110"));
    assert_eq!(cost(true), None);
    PRICES.store(None);
    assert_eq!(cost(false), None);
}

#[test]
#[serial]
fn the_logged_cost_of_an_interrupted_call_is_the_recorded_one_with_or_without_metrics() -> Result<()>
{
    let (provider, reader) = manual_provider();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), list_prices());
    let usage = UsageInfo {
        cache_read_tokens: Some(500),
        iterations: vec![call_of("m", 700, 30)],
        ..call_of("m", 1_000, 1)
    };
    let logged = metrics
        .record_interrupted(&usage, "m", Transport::Tls, |_, _, _| vec![])
        .context("no cost for the log")?;
    let recorded: f64 = collect(&reader)?
        .sum_f64("honeybeepf_llm_cost_usd_total")
        .context("cost")?
        .data_points
        .iter()
        .map(|p| p.value)
        .sum();
    assert!((logged.usd - recorded).abs() < 1e-12);
    // 500 x $2 + 500 x $0.20 + 1 x $10, then 700 x $2 + 30 x $10 (per 1M).
    assert_eq!(logged.to_string(), "$0.0028");

    METRICS.store(None);
    PRICES.store(list_prices().map(Arc::new));
    let without_metrics = record_llm_interrupted(
        &usage,
        "m",
        Transport::Tls,
        MatchedBy::Unknown,
        #[cfg(feature = "k8s")]
        None,
    );
    PRICES.store(None);
    assert_eq!(without_metrics, Some(logged));
    Ok(())
}

/// The `fields` of each call event `record` logs as JSON, with the events turned on.
fn call_events(record: impl FnOnce()) -> Result<Vec<serde_json::Value>> {
    use std::sync::atomic::Ordering::Relaxed;
    call_event::enable();
    let out = crate::audit::tests::capture(true, record);
    call_event::ENABLED.store(false, Relaxed);
    out.lines()
        .map(|line| {
            let mut line: serde_json::Value = serde_json::from_str(line)?;
            assert_eq!(line["target"], "llm_call");
            Ok(line["fields"].take())
        })
        .collect()
}

#[test]
#[serial]
fn each_billed_attempt_of_a_call_is_one_event_with_these_fields_only() -> Result<()> {
    let usage = UsageInfo {
        cache_read_tokens: Some(8_000),
        cache_write_tokens: Some(1_000),
        thoughts_tokens: Some(40),
        iterations: vec![
            call_of("x", 5, 6),
            UsageInfo {
                cost_suppressed: true,
                ..call_of("m", 7, 0)
            },
            UsageInfo {
                compaction: true,
                ..call_of("m", 1_000, 100)
            },
            call_of("m", 0, 0),
        ],
        ..call_of("m", 10_000, 100)
    };
    let record = |is_error| {
        record_llm_request(
            &usage,
            "m",
            1.5,
            is_error,
            Transport::Tls,
            MatchedBy::Gateway("litellm"),
            #[cfg(feature = "k8s")]
            Some(&Arc::new(PodInfo {
                pod_name: "p-1".into(),
                namespace: "team-a".into(),
                workload_kind: Some("Deployment".into()),
                workload_name: None,
                pod_labels: vec![],
            })),
        );
    };
    METRICS.store(None);
    PRICES.store(list_prices().map(Arc::new));
    assert_eq!(crate::audit::tests::capture(true, || record(false)), "");
    let events = call_events(|| record(false));
    PRICES.store(None);

    let version = list_prices().map(|prices| prices.version.value.to_string());
    let event = |own: serde_json::Value| {
        let mut all = serde_json::json!({
            "message": "call recorded", "event": "llm_call", "provider": "litellm", "hop": "gateway",
            "status": "success", "operation": "chat", "transport": "tls",
        });
        #[cfg(feature = "k8s")]
        merge(
            &mut all,
            serde_json::json!({
                "target_namespace": "team-a", "target_pod_name": "p-1",
                "target_workload_kind": "Deployment", "target_workload_name": "unattributed",
            }),
        );
        merge(&mut all, own);
        all
    };
    assert_eq!(
        events?,
        [
            event(serde_json::json!({
                "attempt": "served", "model": "m", "latency_seconds": 1.5,
                "prompt_tokens": 10_000, "cache_read_tokens": 8_000, "cache_write_tokens": 1_000,
                "completion_tokens": 100, "reasoning_tokens": 40,
                "cost_usd_input": 0.002, "cost_usd_cache_read": 0.0016,
                "cost_usd_cache_write": 0.0025, "cost_usd_output": 0.001, "price_table_version": version,
            })),
            event(serde_json::json!({
                "attempt": "declined", "model": "x", "prompt_tokens": 5, "completion_tokens": 6,
                "unpriced_reason": "unknown_model", "price_table_version": version,
            })),
            event(serde_json::json!({
                "attempt": "declined", "model": "m", "prompt_tokens": 7, "completion_tokens": 0,
            })),
            event(serde_json::json!({
                "attempt": "compaction", "model": "m", "prompt_tokens": 1_000, "completion_tokens": 100,
                "cost_usd_input": 0.002, "cost_usd_cache_read": 0.0, "cost_usd_cache_write": 0.0,
                "cost_usd_output": 0.001, "price_table_version": version,
            })),
        ]
    );
    Ok(())
}

fn merge(into: &mut serde_json::Value, from: serde_json::Value) {
    if let (Some(into), serde_json::Value::Object(from)) = (into.as_object_mut(), from) {
        into.extend(from);
    }
}

#[test]
#[serial]
fn failed_and_interrupted_calls_are_events_without_what_they_lack() -> Result<()> {
    METRICS.store(None);
    PRICES.store(list_prices().map(Arc::new));
    let events = call_events(|| {
        record_llm_request(
            &UsageInfo::default(),
            "unknown",
            1.0,
            true,
            Transport::Plain,
            MatchedBy::Shape,
            #[cfg(feature = "k8s")]
            None,
        );
        record_llm_interrupted(
            &call_of("m", 1_000, 1),
            "m",
            Transport::Tls,
            MatchedBy::Unknown,
            #[cfg(feature = "k8s")]
            None,
        );
    });
    PRICES.store(None);
    let version = list_prices().map(|prices| prices.version.value.to_string());
    assert_eq!(
        events?,
        [
            serde_json::json!({
                "message": "call recorded", "event": "llm_call", "model": "unknown", "status": "error",
                "attempt": "served", "match": "shape", "operation": "chat", "transport": "plain",
                "latency_seconds": 1.0, "prompt_tokens": 0, "completion_tokens": 0,
            }),
            serde_json::json!({
                "message": "call recorded", "event": "llm_call", "model": "m", "status": "success",
                "attempt": "interrupted", "operation": "chat", "transport": "tls",
                "prompt_tokens": 1_000, "completion_tokens": 1, "cost_usd_input": 0.002,
                "cost_usd_cache_read": 0.0, "cost_usd_cache_write": 0.0, "cost_usd_output": 0.00001,
                "price_table_version": version,
            }),
        ]
    );
    Ok(())
}

/// A call and a background call with its poll, through the parser: the entry's name is in the event, and no
/// key, prompt, answer or host is.
#[test]
#[serial]
fn a_call_event_names_the_provider_and_holds_no_body_header_or_host() -> Result<()> {
    use crate::probes::builtin::llm::processor::{CallContext, StreamProcessor};
    use honeybeepf_llm_core::types::LlmDirection::{Read, Write};
    const HEADERS: &str =
        "Host: api.openai.com\r\nAuthorization: Bearer sk-HBTEST\r\nx-hb: HBTEST\r\n";
    const USAGE: &str = r#"{"input_tokens":40,"input_tokens_details":{"cached_tokens":0},"output_tokens":2,"output_tokens_details":{"reasoning_tokens":0},"total_tokens":42}"#;
    let request =
        |line: &str, body: &str| format!("{line}?key=HBTEST HTTP/1.1\r\n{HEADERS}\r\n{body}");
    let answer = |body: String| {
        format!(
            "HTTP/1.1 200 OK\r\nx-hb: HBTEST\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    let response = |status: &str, usage: &str| {
        answer(format!(
            r#"{{"id":"resp_HBTEST","object":"response","model":"m","status":"{status}","background":true,"error":null,"output":"HBTEST","usage":{usage}}}"#
        ))
    };
    let exchanges = [
        (
            request(
                "POST /v1/chat/completions",
                r#"{"messages":[{"role":"user","content":"HBTEST"}]}"#,
            ),
            answer(
                r#"{"model":"m","choices":[{"message":{"content":"HBTEST"}}],"usage":{"prompt_tokens":11,"completion_tokens":2}}"#
                    .to_string(),
            ),
        ),
        (
            request("POST /v1/responses", r#"{"background":true,"input":"HBTEST"}"#),
            response("queued", "null"),
        ),
        (
            request("GET /v1/responses/resp_HBTEST", ""),
            response("completed", USAGE),
        ),
    ];
    let ctx = CallContext {
        pid: 1,
        #[cfg(feature = "k8s")]
        pod_info: None,
        matched: MatchedBy::Unknown,
    };
    let events = call_events(|| {
        let mut background = Default::default();
        for (request, answer) in &exchanges {
            let mut p = StreamProcessor::new();
            for (direction, data) in [(Write, request), (Read, answer)] {
                let len = data.len() as u32;
                p.handle_fragment(
                    direction,
                    data.as_bytes(),
                    0,
                    len,
                    false,
                    &mut background,
                    &ctx,
                );
            }
        }
    })?;
    let seen: Vec<_> = events
        .iter()
        .map(|e| (e["provider"].as_str(), e["prompt_tokens"].as_u64()))
        .collect();
    assert_eq!(
        seen,
        [(Some("openai"), Some(11)), (Some("openai"), Some(40))]
    );
    for event in events.iter().map(ToString::to_string) {
        assert!(!event.contains("HBTEST"), "{event}");
        assert!(!event.contains("api.openai.com"), "{event}");
    }
    Ok(())
}

#[test]
fn an_interrupted_call_adds_tokens_and_cost_but_no_request_or_latency() -> Result<()> {
    let reader = SharedReader(std::sync::Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let json = r#"{"version": "t", "providers": [{"name": "p", "source": "s", "checked": "2026-12-31",
        "models": {"claude-test": {"input": 2, "output": 10, "cache_read": 0.1}}}]}"#;
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(Some(json)));
    let usage = UsageInfo {
        prompt_tokens: 1050,
        completion_tokens: 1,
        model: Some("claude-test".to_string()),
        cache_read_tokens: Some(1000),
        ..UsageInfo::default()
    };
    metrics.record_interrupted(
        &usage,
        "claude-test",
        Transport::Tls,
        |model, _, attempt| {
            vec![
                KeyValue::new("model", model.to_string()),
                KeyValue::new("attempt", attempt.as_str()),
            ]
        },
    );

    let rm = collect(&reader)?;
    let interrupted = |attrs: &[KeyValue]| {
        attrs
            .iter()
            .any(|kv| kv.key.as_str() == "attempt" && kv.value.as_str() == "interrupted")
    };
    let tokens = rm
        .sum_u64("honeybeepf_llm_tokens_total")
        .context("tokens")?;
    assert!(
        tokens
            .data_points
            .iter()
            .all(|p| interrupted(&p.attributes))
    );
    assert_eq!(
        tokens.data_points.iter().map(|p| p.value).sum::<u64>(),
        1051
    );
    let cost = rm
        .sum_f64("honeybeepf_llm_cost_usd_total")
        .context("cost")?;
    assert!(cost.data_points.iter().all(|p| interrupted(&p.attributes)));
    // 50 x $2 + 1000 x $0.10 + 1 x $10 (per 1M).
    let usd: f64 = cost.data_points.iter().map(|p| p.value).sum();
    assert!((usd - 0.000_21).abs() < 1e-9, "{usd}");
    let requests = rm.sum_u64("honeybeepf_llm_requests_total");
    assert!(requests.is_none_or(|s| s.data_points.is_empty()));
    let latency = rm.histogram_f64("honeybeepf_llm_latency_seconds");
    assert!(latency.is_none_or(|h| h.data_points.is_empty()));
    Ok(())
}

/// Usage shows that a call matched by its path alone was an LLM call, so its cut is counted; without usage it
/// may be any API.
#[cfg(feature = "k8s")]
#[test]
#[serial]
fn a_shape_matched_call_that_was_cut_is_counted_once_it_reported_usage() -> Result<()> {
    use crate::probes::builtin::llm::{http, processor};
    use honeybeepf_llm_core::types::LlmDirection::{Read, Write};
    const NAMESPACE: &str = "cut-by-shape";
    const REQUEST: &[u8] = b"POST /v1/chat/completions HTTP/1.1\r\nHost: llm.internal\r\nContent-Type: application/json\r\n\r\n{\"messages\":[]}";
    let ctx = processor::CallContext {
        pid: 1,
        pod_info: Some(Arc::new(PodInfo {
            pod_name: "p-1".into(),
            namespace: NAMESPACE.into(),
            workload_kind: None,
            workload_name: None,
            pod_labels: vec![],
        })),
        matched: MatchedBy::Unknown,
    };
    let reader = SharedReader(Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(None));
    METRICS.store(Some(Arc::new(metrics)));
    http::set_detect_by_shape(true);
    for usage in [r#"{"prompt_tokens":11,"completion_tokens":2}"#, "null"] {
        let answer = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {{\"model\":\"m\",\"choices\":[{{\"delta\":{{\"content\":\"hi\"}},\"finish_reason\":null}}],\"usage\":{usage}}}\n\n"
        );
        let mut p = processor::StreamProcessor::new();
        for (direction, data) in [(Write, REQUEST), (Read, answer.as_bytes())] {
            let len = data.len() as u32;
            let background = &mut Default::default();
            p.handle_fragment(direction, data, 0, len, false, background, &ctx);
        }
        p.close(&ctx);
    }
    http::set_detect_by_shape(false);
    let rm = collect(&reader);
    METRICS.store(None);
    let rm = rm?;

    let label = |p: &Point<u64>, key: &str| {
        let kv = p.attributes.iter().find(|kv| kv.key.as_str() == key);
        kv.map(|kv| kv.value.to_string())
    };
    // Other tests record into the same metrics at the same time.
    let ours = |name: &str| -> Result<Vec<Point<u64>>> {
        let sum = rm.sums_u64.get(name).context("no such metric")?;
        let points = sum.data_points.iter();
        Ok(points
            .filter(|p| label(p, "target.namespace").as_deref() == Some(NAMESPACE))
            .map(|p| Point {
                attributes: p.attributes.clone(),
                value: p.value,
            })
            .collect())
    };
    let unparsed = ours("honeybeepf_llm_responses_unparsed_total")?;
    let counts: Vec<_> = unparsed
        .iter()
        .map(|p| (label(p, "reason"), p.value))
        .collect();
    assert_eq!(counts, [(Some("connection_closed".to_string()), 1)]);
    let tokens = ours("honeybeepf_llm_tokens_total")?;
    assert_eq!(tokens.iter().map(|p| p.value).sum::<u64>(), 13);
    for p in &tokens {
        assert_eq!(label(p, "match").as_deref(), Some("shape"));
        assert_eq!(label(p, "attempt").as_deref(), Some("interrupted"));
    }
    Ok(())
}

/// An attempt reported before the cut keeps its own label, so `attempt!="interrupted"` does not leave it out.
#[test]
fn a_declined_attempt_of_an_interrupted_call_stays_declined() -> Result<()> {
    let reader = SharedReader(Arc::new(ManualReader::builder().build()));
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.clone())
        .build();
    let metrics = HoneyBeeMetrics::new(&provider.meter("test"), load_prices(None));
    let attempt = |prompt_tokens| UsageInfo {
        prompt_tokens,
        completion_tokens: 0,
        ..UsageInfo::default()
    };
    let usage = UsageInfo {
        iterations: vec![attempt(70)],
        ..attempt(100)
    };
    metrics.record_interrupted(&usage, "m", Transport::Tls, |_, _, attempt| {
        vec![KeyValue::new("attempt", attempt.as_str())]
    });
    let rm = collect(&reader)?;
    let sum = rm.sum_u64("honeybeepf_llm_tokens_total");
    let of = |want: &str| -> u64 {
        let points = sum.iter().flat_map(|s| &s.data_points);
        points
            .filter(|p| {
                let mut attrs = p.attributes.iter();
                attrs.any(|kv| kv.key.as_str() == "attempt" && kv.value.as_str() == want)
            })
            .map(|p| p.value)
            .sum()
    };
    assert_eq!((of("interrupted"), of("declined")), (100, 70));
    Ok(())
}
