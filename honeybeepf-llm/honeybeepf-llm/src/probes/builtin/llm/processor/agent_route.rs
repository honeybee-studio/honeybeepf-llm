//! Managed Agents sessions: the totals a session starts with in its create response, and each report on
//! its event stream, which stays open between turns (both read over HTTP/1.1 here and over HTTP/2 from
//! h2_route), recorded as what the totals grew by.

use crate::probes::builtin::llm::agent_sessions::{Growth, Report, Total};
use crate::probes::builtin::llm::http::agent_session::{
    self, Created, EventStream, SessionEvent, Start,
};

use super::*;

/// Most response head bytes kept before the event stream's body starts.
const MAX_HEAD: usize = 64 * 1024;

/// An open session event stream.
pub(super) struct AgentStream {
    session: Box<str>,
    /// None until the response head has arrived; it is gathered in `head` meanwhile.
    events: Option<EventStream>,
    head: Vec<u8>,
}

impl AgentStream {
    pub(super) fn new(session: Box<str>) -> Self {
        Self {
            session,
            events: None,
            head: Vec::new(),
        }
    }

    /// Read a response fragment, `lost_before` or `lost_after` it a capture gap; false once nothing more can be read.
    fn feed(
        &mut self,
        data: &[u8],
        lost_before: bool,
        lost_after: bool,
        on_event: &mut impl FnMut(SessionEvent),
    ) -> bool {
        if let Some(events) = &mut self.events {
            return (!lost_before || events.lost_bytes(on_event))
                && events.feed(data, on_event)
                && (!lost_after || events.lost_bytes(on_event));
        }
        if lost_before {
            return false;
        }
        self.head.extend_from_slice(data);
        match EventStream::start(&self.head, on_event) {
            Start::Waiting => self.head.len() <= MAX_HEAD && !lost_after,
            Start::Done => false,
            Start::Events(mut events) => {
                self.head = Vec::new();
                let more = !lost_after || events.lost_bytes(on_event);
                self.events = Some(events);
                more
            }
        }
    }

    /// Whether the response has begun; client writes before it are the rest of the request.
    fn answered(&self) -> bool {
        self.events.is_some() || !self.head.is_empty()
    }
}

impl StreamProcessor {
    pub(super) fn is_agent_stream(&self) -> bool {
        matches!(self.state, ProcessorState::AgentStream(_))
    }

    /// Feed one fragment of a session event stream. A client write once the response has begun starts a
    /// new request, so None hands it back to request detection.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn feed_agent_stream(
        &mut self,
        direction: LlmDirection,
        data: &[u8],
        offset: u32,
        len: u32,
        truncated: bool,
        background: &mut BackgroundCalls,
        ctx: &CallContext,
    ) -> Option<Outcome> {
        let ProcessorState::AgentStream(stream) = &mut self.state else {
            return None;
        };
        if direction != LlmDirection::Read {
            if stream.answered() {
                self.reset();
                return None;
            }
            return Some(Outcome::Pending);
        }
        self.last_activity = Instant::now();
        let end = offset.saturating_add(data.len() as u32);
        let limit = match self.transport {
            Transport::Tls => capture_limit(direction),
            Transport::Plain => plain_capture_limit(direction),
        };
        let lost_before = offset != self.frag_next;
        let last = end as usize >= (len as usize).min(limit);
        self.frag_next = if last { 0 } else { end };
        self.frag_dir = direction;

        // A truncated call loses only what follows its last captured fragment.
        let lost_after = truncated && last;
        let mut events = Vec::new();
        let more = stream.feed(data, lost_before, lost_after, &mut |e| events.push(e));
        let session = stream.session.clone();
        if !more {
            self.state = ProcessorState::Finished;
        }
        let mut outcome = Outcome::Pending;
        for event in events {
            if let Outcome::Recorded =
                session_event(&session, event, background, self.transport, ctx)
            {
                outcome = Outcome::Recorded;
            }
        }
        Some(outcome)
    }

    /// The session a whole create exchange made: its first totals count in full from here on.
    pub(super) fn note_created_session(&self, background: &mut BackgroundCalls, ctx: &CallContext) {
        if let Some(created) = agent_session::created(self.request(), &self.read_buf) {
            session_created(created, background, self.transport, ctx);
        }
    }
}

/// Hand one event-stream report to the node's session totals, recording what they grew by or a baseline.
pub(super) fn session_event(
    session: &str,
    event: SessionEvent,
    background: &mut BackgroundCalls,
    transport: Transport,
    ctx: &CallContext,
) -> Outcome {
    match event {
        SessionEvent::Model(model) => background.sessions.set_model(session, model),
        SessionEvent::Usage(totals) => match background.sessions.report(session, totals) {
            Report::Grew(growth, model) => {
                record_session(&growth, model.as_deref(), transport, ctx);
                return Outcome::Recorded;
            }
            Report::Baseline(model) => crate::telemetry::record_agent_session_baseline(
                model.as_deref(),
                #[cfg(feature = "k8s")]
                ctx.pod_info.as_ref(),
            ),
            Report::Unchanged => {}
        },
        SessionEvent::Dropped(reason) => crate::telemetry::record_agent_session_dropped(
            background.sessions.model(session),
            reason.as_str(),
            #[cfg(feature = "k8s")]
            ctx.pod_info.as_ref(),
        ),
    }
    Outcome::Pending
}

/// A session created on this node: what its first totals hold counts in full.
pub(super) fn session_created(
    created: Created,
    background: &mut BackgroundCalls,
    transport: Transport,
    ctx: &CallContext,
) {
    if let Some((growth, model)) =
        background
            .sessions
            .created(created.id, created.model, created.totals)
    {
        record_session(&growth, model.as_deref(), transport, ctx);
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
