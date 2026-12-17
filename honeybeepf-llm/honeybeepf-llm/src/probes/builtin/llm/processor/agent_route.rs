//! Managed Agents sessions over HTTP/1.1: the running totals a session starts with in its create response,
//! recorded as what they grew by.

use crate::probes::builtin::llm::agent_sessions::{Growth, Total};
use crate::probes::builtin::llm::http::agent_session;

use super::*;

impl StreamProcessor {
    /// The session a whole create exchange made: its first totals count in full from here on.
    pub(super) fn note_created_session(&self, background: &mut BackgroundCalls, ctx: &CallContext) {
        let Some(created) = agent_session::created(self.request(), &self.read_buf) else {
            return;
        };
        if let Some((growth, model)) =
            background
                .sessions
                .created(created.id, created.model, created.totals)
        {
            record_session(&growth, model.as_deref(), self.transport, ctx);
        }
    }
}

fn record_session(growth: &Growth, model: Option<&str>, transport: Transport, ctx: &CallContext) {
    #[cfg(feature = "k8s")]
    let pod_str = fmt_pod(ctx.pod_info.as_ref());
    #[cfg(not(feature = "k8s"))]
    let pod_str = "";
    let usage = growth.usage(model.unwrap_or("unknown"));
    info!(
        "LLM AGENT SESSION | PID: {} | Model: {} | Tokens: {}+{} | Active: {}s | Web: {}+{} | List cost: ${:.2}{}",
        ctx.pid,
        model.unwrap_or("unknown"),
        usage.prompt_tokens,
        usage.completion_tokens,
        growth.active_seconds(),
        growth[Total::WebSearches],
        growth[Total::WebFetches],
        growth.list_cost_usd(),
        pod_str
    );
    crate::telemetry::record_agent_session(
        growth,
        model,
        transport,
        #[cfg(feature = "k8s")]
        ctx.pod_info.as_ref(),
    );
}
