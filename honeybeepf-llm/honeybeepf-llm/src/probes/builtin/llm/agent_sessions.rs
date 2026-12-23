//! Managed Agents session totals seen on the node: a session reports running totals, so each report adds
//! only what they grew by since the last one, and a report seen twice adds nothing.

use std::collections::HashMap;
use std::ops::Index;
use std::time::Instant;

use honeybeepf_llm_core::types::{Operation, UsageInfo};
use serde_json::Value;

/// Sessions kept at most; the one reported least recently goes first, and starts from a baseline if seen again.
const MAX_SESSIONS: usize = 4096;

/// One of a session's running totals.
#[derive(Clone, Copy, Debug)]
pub enum Total {
    /// Input tokens outside the prompt cache.
    Input,
    Output,
    CacheRead,
    CacheWrite5m,
    CacheWrite1h,
    /// Milliseconds with at least one thread running, the duration runtime is billed on.
    ActiveMs,
    WebSearches,
    WebFetches,
    /// List cost in US cents: model tokens, runtime and server tools at public list rates.
    ListCostCents,
}

const TOTALS: usize = 9;

/// Where a session `usage` object puts the totals read as they are.
const COUNTS: [(Total, &str); 7] = [
    (Total::Input, "/input_tokens"),
    (Total::Output, "/output_tokens"),
    (Total::CacheRead, "/cache_read_input_tokens"),
    (
        Total::CacheWrite5m,
        "/cache_creation/ephemeral_5m_input_tokens",
    ),
    (
        Total::CacheWrite1h,
        "/cache_creation/ephemeral_1h_input_tokens",
    ),
    (Total::WebSearches, "/server_tool_use/web_search_requests"),
    (Total::WebFetches, "/server_tool_use/web_fetch_requests"),
];

/// A session's running totals as one report gives them; each is None until the session tracks it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals([Option<u64>; TOTALS]);

impl Totals {
    /// Read a session `usage` object.
    pub fn from_usage(usage: &Value) -> Option<Self> {
        let mut totals = Self::default();
        for (total, path) in COUNTS {
            totals.0[total as usize] = usage.pointer(path).and_then(Value::as_u64);
        }
        totals.0[Total::ActiveMs as usize] = usage
            .get("active_seconds")
            .and_then(Value::as_f64)
            .filter(|s| s.is_finite() && *s >= 0.0)
            .map(|s| (s * 1000.0).round() as u64);
        totals.0[Total::ListCostCents as usize] = usage.get("list_cost").and_then(usd_cents);
        usage.is_object().then_some(totals)
    }
}

/// Every key `Totals::from_usage` looks up.
pub fn usage_keys() -> impl Iterator<Item = &'static str> {
    COUNTS
        .into_iter()
        .flat_map(|(_, path)| path.split('/').skip(1))
        .chain(["active_seconds", "list_cost", "currency", "amount"])
}

/// A monetary amount in US cents: an integer string of minor units ("2500" is $25.00).
fn usd_cents(amount: &Value) -> Option<u64> {
    (amount.get("currency")?.as_str()? == "USD")
        .then(|| amount.get("amount")?.as_str()?.parse().ok())
        .flatten()
}

/// What a session's totals grew by since the last report this node saw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Growth([u64; TOTALS]);

impl Index<Total> for Growth {
    type Output = u64;

    fn index(&self, total: Total) -> &u64 {
        &self.0[total as usize]
    }
}

impl Growth {
    /// The tokens as one billed call under `model`; their cost is the session's list cost, not priced here.
    pub fn usage(&self, model: &str) -> UsageInfo {
        let (read, long) = (self[Total::CacheRead], self[Total::CacheWrite1h]);
        let write = self[Total::CacheWrite5m] + long;
        UsageInfo {
            prompt_tokens: self[Total::Input] + read + write,
            completion_tokens: self[Total::Output],
            cache_read_tokens: (read > 0).then_some(read),
            cache_write_tokens: (write > 0).then_some(write),
            cache_write_long_ttl_tokens: (long > 0).then_some(long),
            model: Some(model.to_owned()),
            operation: Operation::AgentSession,
            cost_suppressed: true,
            ..UsageInfo::default()
        }
    }

    pub fn active_seconds(&self) -> f64 {
        self[Total::ActiveMs] as f64 / 1000.0
    }

    pub fn list_cost_usd(&self) -> f64 {
        self[Total::ListCostCents] as f64 / 100.0
    }
}

struct Session {
    last: Totals,
    /// Created on this node, so a total's first value is all growth; otherwise it is only a baseline.
    from_zero: bool,
    model: Option<Box<str>>,
    seen: Instant,
}

impl Session {
    /// Take `now` as the latest totals, returning what they grew by.
    fn advance(&mut self, now: Totals) -> Growth {
        let mut growth = Growth::default();
        for (grew, (last, now)) in growth.0.iter_mut().zip(self.last.0.iter_mut().zip(now.0)) {
            *grew = match (*last, now) {
                (Some(last), Some(now)) => now.saturating_sub(last),
                (None, Some(now)) if self.from_zero => now,
                _ => 0,
            };
            // A total missing from this report keeps its last value.
            *last = now.or(*last);
        }
        self.seen = Instant::now();
        growth
    }
}

/// What one report of a session's running totals adds.
#[derive(Debug, PartialEq)]
pub enum Report {
    /// The first report of a session not seen created here: kept as its baseline, nothing counted.
    Baseline(Option<Box<str>>),
    /// What the totals grew by, and the agent's model if seen.
    Grew(Growth, Option<Box<str>>),
    Unchanged,
}

/// Session totals by session id, for every connection and process on the node.
#[derive(Default)]
pub struct AgentSessions {
    sessions: HashMap<Box<str>, Session>,
}

impl AgentSessions {
    /// A session created on this node: what its first totals hold (normally nothing) counts in full.
    pub fn created(
        &mut self,
        id: Box<str>,
        model: Option<Box<str>>,
        totals: Totals,
    ) -> Option<(Growth, Option<Box<str>>)> {
        let session = self.entry(id);
        session.from_zero = true;
        if model.is_some() {
            session.model = model;
        }
        Self::grown(session, totals)
    }

    /// A report of a session's running totals; the first one for a session not seen created here is
    /// only a baseline, so usage from before the node saw the session is never counted.
    pub fn report(&mut self, id: &str, totals: Totals) -> Report {
        let new = !self.sessions.contains_key(id);
        let session = self.entry(id.into());
        if new {
            session.advance(totals);
            return Report::Baseline(session.model.clone());
        }
        match Self::grown(session, totals) {
            Some((growth, model)) => Report::Grew(growth, model),
            None => Report::Unchanged,
        }
    }

    /// The agent's model, from a `session.updated` event.
    pub fn set_model(&mut self, id: &str, model: Box<str>) {
        if let Some(session) = self.sessions.get_mut(id) {
            session.model = Some(model);
        }
    }

    /// The agent's model of a session, if seen.
    pub fn model(&self, id: &str) -> Option<&str> {
        self.sessions.get(id)?.model.as_deref()
    }

    fn grown(session: &mut Session, totals: Totals) -> Option<(Growth, Option<Box<str>>)> {
        let growth = session.advance(totals);
        (growth != Growth::default()).then(|| (growth, session.model.clone()))
    }

    fn entry(&mut self, id: Box<str>) -> &mut Session {
        if self.sessions.len() >= MAX_SESSIONS && !self.sessions.contains_key(&id) {
            let oldest = self
                .sessions
                .iter()
                .min_by_key(|(_, s)| s.seen)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                self.sessions.remove(&k);
            }
        }
        self.sessions.entry(id).or_insert_with(|| Session {
            last: Totals::default(),
            from_zero: false,
            model: None,
            seen: Instant::now(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    impl Report {
        pub(crate) fn grew(self) -> (Growth, Option<Box<str>>) {
            match self {
                Report::Grew(growth, model) => (growth, model),
                other => panic!("expected growth, got {other:?}"),
            }
        }
    }

    fn totals(input: u64, active_seconds: f64, cents: u64) -> Totals {
        Totals::from_usage(&json!({
            "input_tokens": input,
            "active_seconds": active_seconds,
            "server_tool_use": {"web_search_requests": input / 100},
            "list_cost": {"amount": cents.to_string(), "currency": "USD"},
        }))
        .expect("usage")
    }

    #[test]
    fn a_usage_object_is_read_with_runtime_in_ms_and_cost_in_cents() {
        let usage = json!({
            "input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 100,
            "cache_creation": {"ephemeral_5m_input_tokens": 20, "ephemeral_1h_input_tokens": 30},
            "active_seconds": 95.25,
            "server_tool_use": {"web_search_requests": 3, "web_fetch_requests": 1},
            "list_cost": {"amount": "187", "currency": "USD"},
        });
        let all = [10, 5, 100, 20, 30, 95_250, 3, 1, 187].map(Some);
        assert_eq!(Totals::from_usage(&usage), Some(Totals(all)));
        // Another currency is not a cost in dollars; a missing total stays unknown.
        let eur = json!({"input_tokens": 1, "list_cost": {"amount": "5", "currency": "EUR"}});
        let t = Totals::from_usage(&eur).expect("usage");
        assert_eq!(t.0[Total::ListCostCents as usize], None);
        assert_eq!(t.0[Total::Output as usize], None);
        assert_eq!(Totals::from_usage(&json!([])), None);
    }

    #[test]
    fn cumulative_reports_add_only_their_growth() {
        let mut sessions = AgentSessions::default();
        let model = Some("claude-opus-5-5".into());
        assert_eq!(
            sessions.created("sesn_1".into(), model, Totals::default()),
            None
        );
        let mut active = 0.0;
        for (input, seconds, cents) in [(1000, 120.0, 10), (3000, 300.0, 25), (3000, 420.0, 31)] {
            let (growth, model) = sessions
                .report("sesn_1", totals(input, seconds, cents))
                .grew();
            assert_eq!(model.as_deref(), Some("claude-opus-5-5"));
            active += growth.active_seconds();
        }
        assert_eq!(active, 420.0);
        // The same report again, from a second stream of the session: nothing more.
        assert_eq!(
            sessions.report("sesn_1", totals(3000, 420.0, 31)),
            Report::Unchanged
        );
    }

    #[test]
    fn a_session_first_seen_midway_starts_from_a_baseline() {
        let mut sessions = AgentSessions::default();
        assert_eq!(
            sessions.report("sesn_2", totals(5000, 600.0, 90)),
            Report::Baseline(None)
        );
        let (growth, model) = sessions.report("sesn_2", totals(5200, 660.0, 95)).grew();
        assert_eq!(model, None);
        assert_eq!(
            (
                growth[Total::Input],
                growth.active_seconds(),
                growth[Total::WebSearches]
            ),
            (200, 60.0, 2)
        );
        assert_eq!(growth.list_cost_usd(), 0.05);
    }

    #[test]
    fn a_total_tracked_later_counts_whole_only_for_a_session_created_here() {
        let mut untracked = totals(100, 1.0, 0);
        untracked.0[Total::ListCostCents as usize] = None;
        let mut sessions = AgentSessions::default();
        sessions.created("sesn_3".into(), None, Totals::default());
        sessions.report("sesn_3", untracked);
        let (growth, _) = sessions.report("sesn_3", totals(100, 1.0, 40)).grew();
        assert_eq!(growth.list_cost_usd(), 0.4);

        sessions.report("sesn_4", untracked);
        assert_eq!(
            sessions.report("sesn_4", totals(100, 1.0, 40)),
            Report::Unchanged
        );
        let (growth, _) = sessions.report("sesn_4", totals(100, 1.0, 45)).grew();
        assert_eq!(growth.list_cost_usd(), 0.05);
    }

    #[test]
    fn a_baseline_is_reported_once_per_session_start_not_seen_created() {
        let mut sessions = AgentSessions::default();
        let mut baselines = 0;
        let mut report = |sessions: &mut AgentSessions, id: &str, input: u64| {
            if let Report::Baseline(_) = sessions.report(id, totals(input, 1.0, 1)) {
                baselines += 1;
            }
        };
        sessions.created("sesn_made".into(), None, Totals::default());
        report(&mut sessions, "sesn_made", 100);
        report(&mut sessions, "sesn_seen", 100);
        report(&mut sessions, "sesn_seen", 200);
        report(&mut sessions, "sesn_seen", 200);
        // Pushed out by newer sessions, the next report starts it from a baseline again.
        for i in 0..MAX_SESSIONS {
            sessions.created(format!("sesn_{i}").into(), None, Totals::default());
        }
        report(&mut sessions, "sesn_seen", 300);
        assert_eq!(baselines, 2);
    }

    #[test]
    fn the_least_recent_session_is_dropped_at_the_cap() {
        let mut sessions = AgentSessions::default();
        for i in 0..=MAX_SESSIONS {
            sessions.created(format!("sesn_{i}").into(), None, Totals::default());
        }
        assert_eq!(sessions.sessions.len(), MAX_SESSIONS);
        assert!(!sessions.sessions.contains_key("sesn_0"));
    }

    #[test]
    fn growth_is_one_call_whose_cost_is_left_to_the_list_cost() {
        let usage = Growth([10, 5, 100, 20, 30, 0, 0, 0, 0]).usage("claude-sonnet-5-5");
        assert_eq!((usage.prompt_tokens, usage.completion_tokens), (160, 5));
        assert_eq!(usage.cache_read_tokens, Some(100));
        assert_eq!(usage.cache_write_tokens, Some(50));
        assert_eq!(usage.cache_write_long_ttl_tokens, Some(30));
        assert_eq!(usage.operation, Operation::AgentSession);
        assert!(usage.cost_suppressed);
    }
}
