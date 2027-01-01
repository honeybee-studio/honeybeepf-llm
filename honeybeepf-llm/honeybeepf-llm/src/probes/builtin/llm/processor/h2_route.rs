//! HTTP/2 fragment routing: mid-stream join detection, feeding frames to the connection, and the gap
//! bookkeeping a discontinuous capture needs before each direction's bytes are read.

use crate::probes::builtin::llm::{background::PendingCall, unlisted};

use super::agent_route::{session_created, session_event};
use super::background::{count_cut, defer, record_usage, settle_h2_poll};
use super::*;

impl StreamProcessor {
    /// Classify a connection joined after its preface: no preface was seen, but the client bytes form a run
    /// of frame heads (HTTP/1.1, which starts with an uppercase method, never does). On a match it starts an
    /// HTTP/2 connection with both directions unknown and feeds what was buffered, returning its outcome.
    pub(super) fn detect_h2_midjoin(
        &mut self,
        data: &[u8],
        complete: bool,
        end: u32,
        direction: LlmDirection,
        background: &mut BackgroundCalls,
        ctx: &CallContext,
    ) -> Option<Outcome> {
        if starts_ascii_upper(&self.write_buf, data) {
            return None;
        }
        let client = [&self.write_buf[..], data].concat();
        if !http::looks_like_http2(&client) {
            return None;
        }
        debug!("[LLM] Detected HTTP/2 (mid-stream join) (PID: {})", ctx.pid);
        self.write_buf = Vec::new();
        self.state = ProcessorState::Http2(Box::new(http::H2Conn::new_midjoin()));
        self.h2_gap_client = H2Gap::Resync;
        self.h2_gap_server = H2Gap::Resync;
        self.set_h2_next(direction, if complete { 0 } else { end });
        let gap = self.take_h2_gap(direction);
        Some(self.feed_http2(direction, &client, gap, background, ctx))
    }

    /// Feed one fragment to the HTTP/2 connection, recording each stream whose response ended. `gap` tells
    /// the connection how this direction's bytes are discontinuous, so it skips a known gap or re-anchors.
    pub(super) fn feed_http2(
        &mut self,
        direction: LlmDirection,
        data: &[u8],
        gap: H2Gap,
        background: &mut BackgroundCalls,
        ctx: &CallContext,
    ) -> Outcome {
        self.last_activity = Instant::now();
        let ProcessorState::Http2(conn) = &mut self.state else {
            return Outcome::Pending;
        };
        if direction == LlmDirection::Read {
            conn.note_client_gap(self.h2_gap_client);
        }
        let mut outcome = Outcome::Pending;
        conn.feed(direction, data, gap, |event| match event {
            http::H2Event::Detected { path } => {
                #[cfg(feature = "k8s")]
                let pod_str = fmt_pod(ctx.pod_info.as_ref());
                #[cfg(not(feature = "k8s"))]
                let pod_str = "";
                debug!(
                    "[LLM] Detected HTTP/2: {} (PID: {}){}",
                    path, ctx.pid, pod_str
                );
            }
            event @ (http::H2Event::Recorded { .. } | http::H2Event::Unparsed { .. }) => {
                outcome = settle_h2_call(event, self.transport, ctx);
            }
            http::H2Event::Deferred { id, start, matched } => {
                let call = PendingCall::new(
                    start,
                    ctx.pid,
                    #[cfg(feature = "k8s")]
                    ctx.pod_info.clone(),
                    matched,
                );
                outcome = defer(id, call, background);
            }
            http::H2Event::Poll {
                id,
                usage,
                background: state,
            } => {
                outcome = settle_h2_poll(id, usage.map(|u| *u), state, background, self.transport);
            }
            http::H2Event::Session { session, event } => {
                if let Outcome::Recorded =
                    session_event(&session, event, background, self.transport, ctx)
                {
                    outcome = Outcome::Recorded;
                }
            }
            http::H2Event::SessionCreated(created) => {
                session_created(*created, background, self.transport, ctx);
            }
            http::H2Event::Unlisted(host, pattern) => unlisted::report(&host, pattern, ctx),
            http::H2Event::Resynced => crate::telemetry::record_h2_resynced(
                #[cfg(feature = "k8s")]
                ctx.pod_info.as_ref(),
            ),
        });
        outcome
    }

    /// The gap this HTTP/2 fragment must act on before its bytes are read. A dropped middle fragment and a
    /// truncated tail both have an exact size, so they are skipped within the current frame when they fit; a
    /// new call over this direction's unfinished one loses a tail of unknown size, so it re-anchors.
    pub(super) fn h2_loss(
        &mut self,
        direction: LlmDirection,
        offset: u32,
        len: u32,
        data_len: usize,
        truncated: bool,
    ) -> H2Gap {
        let next = match direction {
            LlmDirection::Write => self.h2_next_client,
            LlmDirection::Read => self.h2_next_server,
            _ => 0,
        };
        if offset == 0 && next != 0 {
            self.set_h2_gap(direction, H2Gap::Resync);
        }
        // A dropped middle fragment: exactly `offset - next` bytes are missing, here and now.
        let now = if offset != 0 && offset > next {
            H2Gap::Skip((offset - next) as usize)
        } else {
            self.take_h2_gap(direction)
        };
        let limit = match self.transport {
            Transport::Tls => capture_limit(direction),
            Transport::Plain => plain_capture_limit(direction),
        };
        // A truncated call loses only what follows its last captured fragment.
        if truncated && offset as usize + data_len >= (len as usize).min(limit) {
            let lost = (len as usize).saturating_sub(offset as usize + data_len);
            if lost > 0 {
                self.set_h2_gap(direction, H2Gap::Skip(lost));
            }
        }
        now
    }

    fn set_h2_gap(&mut self, direction: LlmDirection, gap: H2Gap) {
        match direction {
            LlmDirection::Write => self.h2_gap_client = gap,
            LlmDirection::Read => self.h2_gap_server = gap,
            _ => {}
        }
    }

    pub(super) fn set_h2_next(&mut self, direction: LlmDirection, next: u32) {
        match direction {
            LlmDirection::Write => self.h2_next_client = next,
            LlmDirection::Read => self.h2_next_server = next,
            _ => {}
        }
    }

    fn take_h2_gap(&mut self, direction: LlmDirection) -> H2Gap {
        match direction {
            LlmDirection::Write => std::mem::replace(&mut self.h2_gap_client, H2Gap::None),
            LlmDirection::Read => std::mem::replace(&mut self.h2_gap_server, H2Gap::None),
            _ => H2Gap::None,
        }
    }
}

/// Record or count an HTTP/2 call whose stream is over; other events settle no call here.
pub(super) fn settle_h2_call(
    event: http::H2Event,
    transport: Transport,
    ctx: &CallContext,
) -> Outcome {
    match event {
        http::H2Event::Recorded {
            usage,
            start,
            status,
            midjoin,
            matched,
        } => {
            record_usage(&usage, start, status, transport, &ctx.with_match(matched));
            if midjoin {
                crate::telemetry::record_h2_midjoin(
                    #[cfg(feature = "k8s")]
                    ctx.pod_info.as_ref(),
                );
            }
            Outcome::Recorded
        }
        http::H2Event::Unparsed {
            reason,
            matched,
            so_far,
        } => count_cut(
            reason,
            so_far.as_deref(),
            transport,
            &ctx.with_match(matched),
        ),
        _ => Outcome::Pending,
    }
}
