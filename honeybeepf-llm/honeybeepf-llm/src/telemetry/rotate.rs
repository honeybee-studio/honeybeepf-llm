//! Rebuilding the meter provider before an instrument reaches the SDK's 2,000-series limit, past which
//! new series fold into `otel.metric.overflow`. Active counter series carry their totals into the new
//! provider, so a backend sees them keep rising; series of pods that are gone are dropped.

use log::{info, warn};
use opentelemetry::KeyValue;
use opentelemetry_sdk::metrics::SdkMeterProvider;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::HoneyBeeMetrics;

/// Series an instrument may reach before the provider is rebuilt; the SDK folds everything past 2,000.
pub(super) const ROTATE_AT: usize = 1_500;
/// Series kept per instrument: the SDK's limit, so one past it is in `otel.metric.overflow` anyway.
const SERIES_LIMIT: usize = 2_000;
/// How often the rotation task ends due holds and checks whether a rebuild is due.
const CHECK_INTERVAL_SECS: u64 = 10;
/// Fewest seconds between rebuilds, so a flood of new label values cannot keep the agent rebuilding.
const MIN_INTERVAL_SECS: u64 = 600;
/// How long the old provider keeps taking records after the swap, before its totals are carried over.
/// Well under the export interval, so the new provider has the totals before its first export.
const DRAIN_SECS: u64 = 2;
/// A series written this recently carries its total into the new provider. Longer than the bundled
/// collector's 5 minute expiry, so a series it still exports never goes backwards.
pub(super) const ACTIVE_WINDOW_SECS: u64 = 900;
/// The provider and metrics a rebuild replaced, until `finish_drain`.
pub(super) static REPLACED: Mutex<Option<(SdkMeterProvider, Arc<HoneyBeeMetrics>)>> =
    Mutex::new(None);

/// What one record adds to its series.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Total {
    U64(u64),
    F64(f64),
    /// A histogram sample: counted toward the budget, never carried over.
    Hist,
}

impl From<u64> for Total {
    fn from(n: u64) -> Self {
        Total::U64(n)
    }
}

impl From<f64> for Total {
    fn from(v: f64) -> Self {
        Total::F64(v)
    }
}

struct Series {
    attrs: Vec<KeyValue>,
    total: Total,
    last: Instant,
    /// Until then the counter stays at 0 and `total` is kept back.
    held_until: Option<Instant>,
}

/// The series each instrument of one provider has written, with the running total of each counter.
#[derive(Default)]
pub(super) struct SeriesBudget {
    seen: Mutex<HashMap<&'static str, HashMap<u64, Series>>>,
    due: AtomicBool,
    hold: Duration,
    closed: AtomicBool,
}

impl SeriesBudget {
    pub(super) fn new(hold: Duration) -> Self {
        Self {
            hold,
            ..Self::default()
        }
    }

    /// Note one record of `instrument`; a new series that brings it to `ROTATE_AT` marks a rebuild due.
    /// Returns what to add to the counter now: 0 while the series is held.
    pub(super) fn note(&self, instrument: &'static str, attrs: &[KeyValue], add: Total) -> Total {
        self.merge(instrument, attrs, add, None)
    }

    /// `note` for one record, or for the total of `old`, the same series on the replaced provider.
    fn merge(
        &self,
        instrument: &'static str,
        attrs: &[KeyValue],
        add: Total,
        old: Option<&Series>,
    ) -> Total {
        let mut h = DefaultHasher::new();
        for kv in attrs {
            kv.key.as_str().hash(&mut h);
            kv.value.as_str().hash(&mut h);
        }
        let Ok(mut seen) = self.seen.lock() else {
            return add;
        };
        let zero = match add {
            Total::U64(_) => Total::U64(0),
            Total::F64(_) => Total::F64(0.0),
            Total::Hist => Total::Hist,
        };
        let series = seen.entry(instrument).or_default();
        let (len, key) = (series.len(), h.finish());
        if len >= SERIES_LIMIT && !series.contains_key(&key) {
            return add;
        }
        let s = series.entry(key).or_insert_with(|| Series {
            attrs: attrs.to_vec(),
            total: zero,
            last: Instant::now(),
            held_until: (!self.hold.is_zero()
                && add != Total::Hist
                && !self.closed.load(Ordering::Relaxed))
            .then(|| Instant::now() + self.hold),
        });
        s.last = Instant::now();
        s.total = match (s.total, add) {
            (Total::U64(a), Total::U64(b)) => Total::U64(a.saturating_add(b)),
            (Total::F64(a), Total::F64(b)) => Total::F64(a + b),
            (t, _) => t,
        };
        let now = match (s.held_until, old) {
            (None, _) => add,
            (Some(_), None) => zero,
            (Some(_), Some(old)) => {
                // Not back to 0 past the old hold: Prometheus would read a reset and count the total again.
                s.held_until = old.held_until;
                old.held_until.map_or(s.total, |_| zero)
            }
        };
        if series.len() > len && series.len() >= ROTATE_AT {
            self.due.store(true, Ordering::Relaxed);
        }
        now
    }

    /// End the holds due by `now` and `add` the totals they kept back. Under the lock, so that a release at
    /// shutdown returns only after one already running has added everything.
    pub(super) fn release(&self, now: Instant, add: impl Fn(&str, Total, &[KeyValue])) {
        let Ok(mut seen) = self.seen.lock() else {
            return;
        };
        for (name, series) in seen.iter_mut() {
            for s in series.values_mut() {
                if s.held_until.take_if(|until| *until <= now).is_some() {
                    add(name, s.total, &s.attrs);
                }
            }
        }
    }

    /// Hold no new series from now on: at shutdown one export is left, with no later one for the value.
    pub(super) fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
    }

    pub(super) fn due(&self) -> bool {
        self.due.load(Ordering::Relaxed)
    }

    /// Add the totals of counter series written within `window` to `into`; returns how many were carried.
    pub(super) fn carry_over(&self, into: &HoneyBeeMetrics, window: Duration) -> usize {
        let Ok(seen) = self.seen.lock() else {
            return 0;
        };
        let mut carried = 0;
        for (name, series) in seen.iter() {
            for s in series.values().filter(|s| s.last.elapsed() <= window) {
                if s.total != Total::Hist {
                    let now = into.budget.merge(name, &s.attrs, s.total, Some(s));
                    into.add(name, now, &s.attrs);
                    carried += 1;
                }
            }
        }
        carried
    }
}

/// Carry the active totals of the replaced metrics into the current ones, then shut the old provider down.
/// Under the lock, so that a shutdown of the agent waits and the old values are never exported last.
pub(super) fn finish_drain() {
    let Ok(mut replaced) = REPLACED.lock() else {
        return;
    };
    let Some((old_provider, old_metrics)) = replaced.take() else {
        return;
    };
    let carried = super::metrics().map_or(0, |new| {
        old_metrics
            .budget
            .carry_over(&new, Duration::from_secs(ACTIVE_WINDOW_SECS))
    });
    info!(
        "Metrics provider rebuilt: an instrument reached {ROTATE_AT} series; {carried} active \
         counter series carried over, the rest dropped"
    );
    if super::metrics().is_some_and(|m| m.budget.due()) {
        warn!(
            "More than {ROTATE_AT} series of one instrument were active in the last \
             {ACTIVE_WINDOW_SECS} s; series past the SDK limit of 2000 go to otel.metric.overflow"
        );
    }
    if let Err(e) = old_provider.shutdown() {
        warn!("Failed to shut down the replaced MeterProvider: {e}");
    }
}

/// Check every few seconds and, once a budget is spent, rebuild the provider through `rebuild`, which
/// returns the provider and metrics it replaced; `finish_drain` retires them after a short drain.
pub(super) fn spawn(
    rebuild: impl Fn() -> anyhow::Result<Option<(SdkMeterProvider, Arc<HoneyBeeMetrics>)>>
    + Send
    + 'static,
) {
    let shutdown = crate::probes::shutdown_flag();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(CHECK_INTERVAL_SECS));
        let mut last = Instant::now();
        while !shutdown.load(Ordering::Relaxed) {
            tick.tick().await;
            if let Some(m) = super::metrics() {
                m.release(Instant::now());
            }
            if !super::metrics().is_some_and(|m| m.budget.due())
                || last.elapsed() < Duration::from_secs(MIN_INTERVAL_SECS)
            {
                continue;
            }
            last = Instant::now();
            if let Ok(mut replaced) = REPLACED.lock() {
                match rebuild() {
                    Ok(old) => *replaced = old,
                    Err(e) => {
                        warn!("Metrics provider rebuild failed, keeping the current one: {e:#}");
                        continue;
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(DRAIN_SECS)).await;
            // Shutdown blocks until the last export ends, so keep it off the runtime's workers.
            let _ = tokio::task::spawn_blocking(finish_drain).await;
        }
    });
}
