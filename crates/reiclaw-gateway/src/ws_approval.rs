//! WebSocket-backed [`Channel`] implementation that surfaces tool approval
//! prompts to the gateway client and waits for the operator's decision.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use reiclaw_api::agent::TurnEvent;
use reiclaw_api::channel::{
    ApprovalSource, AttributedApprovalResponse, Channel, ChannelApprovalRequest,
    ChannelApprovalResponse, ChannelMessage, SendMessage,
};
use reiclaw_tools::tachi_delegation::correction;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

/// Shared map keyed by `request_id`. Consumed by the receive loop to resolve
/// the oneshot when an `approval_response` frame arrives.
pub type PendingApprovals = Arc<Mutex<HashMap<String, PendingApproval>>>;

/// One live request, never a durable authorization. Reconnection only projects
/// this request; it cannot replace its sender or extend its original deadline.
pub struct PendingApproval {
    sender: oneshot::Sender<ChannelApprovalResponse>,
    pub(crate) tool_name: String,
    pub(crate) arguments_summary: String,
    /// Complete scrubbed arguments for clients on the owner's computer.
    pub(crate) arguments: Option<serde_json::Value>,
    // Only a one-shot continuation binds to its original operator. Never put
    // the paired subject on the wire or in the broadcast ring.
    pub(crate) correction_subject: Option<String>,
    deadline: tokio::time::Instant,
}

/// Larger arguments are left out. The client then has only the shortened summary.
const MAX_ARGUMENT_BYTES: usize = 32 * 1024;

impl PendingApproval {
    pub(crate) fn new(
        sender: oneshot::Sender<ChannelApprovalResponse>,
        request: &ChannelApprovalRequest,
        timeout: Duration,
    ) -> Self {
        Self {
            sender,
            tool_name: request.tool_name.clone(),
            arguments_summary: request.arguments_summary.clone(),
            arguments: request
                .raw_arguments
                .clone()
                .filter(|raw| raw.to_string().len() <= MAX_ARGUMENT_BYTES),
            correction_subject: None,
            deadline: tokio::time::Instant::now() + timeout,
        }
    }

    /// Inspect original string values too. JSON escaping (e.g. a newline)
    /// can change word boundaries used by credential detectors.
    pub(crate) fn unredacted(&self, policy: &reiclaw_config::schema::LeakDetectionConfig) -> bool {
        use super::ws::{redact_frame_text, redact_frame_value};
        self.arguments.as_ref().is_some_and(|raw| {
            serde_json::to_string(raw).is_ok_and(|json| json == self.arguments_summary)
                && redact_frame_text(&self.arguments_summary, policy) == self.arguments_summary
                && redact_frame_value(raw.clone(), policy) == *raw
        })
    }

    pub(crate) fn remaining_secs(&self) -> Option<u64> {
        let remaining = self
            .deadline
            .checked_duration_since(tokio::time::Instant::now())?;
        if remaining.is_zero() || self.sender.is_closed() {
            return None;
        }
        Some(remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0))
    }

    pub(crate) fn resolve(self, decision: ChannelApprovalResponse) -> bool {
        self.remaining_secs().is_some() && self.sender.send(decision).is_ok()
    }
}

struct PendingRegistration {
    pending: PendingApprovals,
    request_id: String,
}

impl Drop for PendingRegistration {
    fn drop(&mut self) {
        self.pending.lock().remove(&self.request_id);
    }
}

/// Construct an empty pending-approvals registry for a fresh conversation.
pub fn new_pending_approvals() -> PendingApprovals {
    Arc::new(Mutex::new(HashMap::new()))
}

/// `Channel` implementation that emits approval frames over a conversation's
/// existing `event_tx` and parks on a oneshot until the matching response
/// arrives or `timeout` elapses.
pub struct WsApprovalChannel {
    event_tx: mpsc::Sender<TurnEvent>,
    pending: PendingApprovals,
    timeout: Duration,
    questions: Option<super::ws_question::QuestionPort>,
}

impl WsApprovalChannel {
    pub fn new(
        event_tx: mpsc::Sender<TurnEvent>,
        pending: PendingApprovals,
        timeout: Duration,
    ) -> Self {
        Self {
            event_tx,
            pending,
            timeout,
            questions: None,
        }
    }
    pub(crate) fn with_questions(mut self, port: super::ws_question::QuestionPort) -> Self {
        self.questions = Some(port);
        self
    }
}

impl ::reiclaw_api::attribution::Attributable for WsApprovalChannel {
    fn role(&self) -> ::reiclaw_api::attribution::Role {
        ::reiclaw_api::attribution::Role::Channel(::reiclaw_api::attribution::ChannelKind::Webhook)
    }
    fn alias(&self) -> &str {
        "ws_approval"
    }
}

#[async_trait]
impl Channel for WsApprovalChannel {
    fn name(&self) -> &str {
        "ws"
    }

    async fn send(&self, _message: &SendMessage) -> anyhow::Result<()> {
        // The gateway WS path streams agent output via TurnEvent::Chunk /
        // ::Thinking / ::ToolCall / ::ToolResult; it does not deliver
        // free-form `send()` messages. Returning Ok here keeps any caller
        // that probes for a generic delivery target from erroring out.
        Ok(())
    }

    /// `send` above is a deliberate no-op (see comment). Surfaces that must
    /// genuinely deliver — `poll`'s formatted-text fallback and
    /// `escalate_to_human` — check this so they fail honestly instead of
    /// claiming success for a message that was never rendered.
    fn supports_outbound_send(&self) -> bool {
        false
    }

    async fn listen(&self, _tx: mpsc::Sender<ChannelMessage>) -> anyhow::Result<()> {
        // The gateway WS path does not act as a message source for the
        // channel orchestrator; turns are driven directly by the WS
        // handler loop. Listen is a no-op for this transport.
        Ok(())
    }

    fn supports_correlated_questions(&self) -> bool {
        self.questions.is_some()
    }

    async fn request_question(
        &self,
        question: &str,
        choices: &[String],
        timeout: Duration,
    ) -> anyhow::Result<Option<String>> {
        match &self.questions {
            Some(port) => port.ask(question, choices, timeout).await,
            None => Ok(None),
        }
    }

    fn supports_free_form_ask(&self) -> bool {
        false
    }

    /// Delegates to [`Self::request_approval_attributed`] and drops the
    /// provenance, so the prompt/timeout logic lives in exactly one place.
    async fn request_approval(
        &self,
        recipient: &str,
        request: &ChannelApprovalRequest,
    ) -> anyhow::Result<Option<ChannelApprovalResponse>> {
        Ok(self
            .request_approval_attributed(recipient, request)
            .await?
            .map(|attributed| attributed.response))
    }

    async fn request_approval_attributed(
        &self,
        _recipient: &str,
        request: &ChannelApprovalRequest,
    ) -> anyhow::Result<Option<AttributedApprovalResponse>> {
        let request_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        let mut entry = PendingApproval::new(tx, request, self.timeout);
        if let Some(raw) = request.raw_arguments.as_ref()
            && correction::is_correction(&request.tool_name, raw)
        {
            // The production WS port holds the live outbound policy. A
            // shortened or redacted prompt cannot authorize different bytes.
            let subject = correction::approval_subject(raw).filter(|subject| {
                !subject.is_empty()
                    && self.questions.as_ref().is_some_and(|port| {
                        entry.unredacted(&port.config.read().security.leak_detection)
                    })
            });
            if subject.is_none() {
                return Ok(Some(AttributedApprovalResponse::from_runtime(
                    ChannelApprovalResponse::Deny,
                    ApprovalSource::Unreachable,
                )));
            }
            entry.correction_subject = subject;
        }
        let deadline = entry.deadline;
        self.pending.lock().insert(request_id.clone(), entry);
        // Cancellation/aborting the waiter must also revoke the prompt, even
        // when the forwarding task is blocked or the timeout is not polled yet.
        let _registration = PendingRegistration {
            pending: Arc::clone(&self.pending),
            request_id: request_id.clone(),
        };

        let event = TurnEvent::ApprovalRequest {
            request_id: request_id.clone(),
            tool_name: request.tool_name.clone(),
            arguments_summary: request.arguments_summary.clone(),
            timeout_secs: self.timeout.as_secs(),
        };
        if self.event_tx.send(event).await.is_err() {
            // Forward task has gone away; the WS is closing. Clean up the
            // pending entry and let the agent's caller treat this the same
            // as any other channel that returns None: fall through to
            // auto-deny per ApprovalManager policy.
            self.pending.lock().remove(&request_id);
            return Ok(None);
        }

        reiclaw_runtime::agent::node_receipt::record_prompt(&request.tool_name, &request_id);
        match tokio::time::timeout_at(deadline, rx).await {
            Ok(Ok(decision)) => Ok(Some(AttributedApprovalResponse::operator(decision))),
            Ok(Err(_)) => {
                // Sender revoked without responding (cancellation or reset). Treat as deny rather than None so the agent
                // does not silently fall back to "no channel handled this" —
                // but mark it Unreachable, because nobody answered.
                self.pending.lock().remove(&request_id);
                Ok(Some(AttributedApprovalResponse::from_runtime(
                    ChannelApprovalResponse::Deny,
                    ApprovalSource::Unreachable,
                )))
            }
            Err(_) => {
                // Timeout: pop and deny. Mirrors Telegram / Slack behaviour
                // when the operator does not tap a button in time. This deny is
                // the runtime's, not the operator's.
                self.pending.lock().remove(&request_id);
                Ok(Some(AttributedApprovalResponse::from_runtime(
                    ChannelApprovalResponse::Deny,
                    ApprovalSource::TimedOut,
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn ws_approval_channel_declines_free_form_ask() {
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let pending = new_pending_approvals();
        let channel = WsApprovalChannel::new(tx, pending, Duration::from_secs(30));
        assert!(
            !channel.supports_free_form_ask(),
            "WsApprovalChannel must refuse free-form ask_user; \
             its send() is a no-op and listen() drops immediately"
        );
    }

    fn approval_request() -> ChannelApprovalRequest {
        ChannelApprovalRequest {
            tool_name: "file_write".to_string(),
            arguments_summary: "path=a.txt".to_string(),
            raw_arguments: None,
        }
    }

    #[tokio::test]
    async fn correction_without_operator_context_never_reaches_the_relay() {
        let (tx, mut events) = mpsc::channel(1);
        let pending = new_pending_approvals();
        let channel = WsApprovalChannel::new(tx, pending.clone(), Duration::from_secs(1));
        let raw =
            serde_json::json!({"continue_at_revision": 3, "request_id": "task-1", "task": "text"});
        let request = ChannelApprovalRequest {
            tool_name: "tachi_start".into(),
            arguments_summary: raw.to_string(),
            raw_arguments: Some(raw),
        };
        let result = channel
            .request_approval_attributed("operator", &request)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.response, ChannelApprovalResponse::Deny);
        assert_eq!(result.source, ApprovalSource::Unreachable);
        assert!(pending.lock().is_empty());
        assert!(events.try_recv().is_err());
    }

    /// The operator never taps anything and the prompt times out. The channel
    /// still synthesizes `Some(Deny)` so the agent does not fall through to
    /// "no channel handled this" — but that deny is the RUNTIME's, and the
    /// provenance has to say so. Before this, the identical `Some(Deny)` was
    /// reported to the model as "Denied by user." on a run where no human was
    /// ever asked.
    #[tokio::test]
    async fn timed_out_prompt_denies_with_runtime_provenance() {
        // Keep the receiver alive so the send succeeds and we reach the timeout
        // rather than the "forward task gone" early return.
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let pending = new_pending_approvals();
        let channel = WsApprovalChannel::new(tx, pending, Duration::from_millis(50));

        let attributed = channel
            .request_approval_attributed("operator", &approval_request())
            .await
            .expect("timeout is not an error")
            .expect("a timeout still yields a deny, not None");

        assert_eq!(attributed.response, ChannelApprovalResponse::Deny);
        assert_eq!(
            attributed.source,
            ApprovalSource::TimedOut,
            "a prompt nobody answered is not an operator decision"
        );
        assert!(attributed.source.is_runtime_fail_closed());
    }

    /// The conversation revokes a prompt: the pending sender is dropped. Same
    /// contract as the timeout — a deny, but not the operator's.
    #[tokio::test]
    async fn dropped_responder_denies_with_runtime_provenance() {
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let pending = new_pending_approvals();
        let channel = WsApprovalChannel::new(tx, Arc::clone(&pending), Duration::from_secs(30));

        let call = async {
            channel
                .request_approval_attributed("operator", &approval_request())
                .await
        };
        // Drop the registered oneshot sender out from under the waiter, which is
        // what a reset or explicit cancellation does.
        let dropper = async {
            for _ in 0..100 {
                {
                    let mut guard = pending.lock();
                    if let Some(key) = guard.keys().next().cloned() {
                        guard.remove(&key);
                        return;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let (result, ()) = tokio::join!(call, dropper);

        let attributed = result
            .expect("a dropped responder is not an error")
            .expect("a dropped responder still yields a deny, not None");
        assert_eq!(attributed.response, ChannelApprovalResponse::Deny);
        assert_eq!(
            attributed.source,
            ApprovalSource::Unreachable,
            "a responder that went away is not an operator decision"
        );
    }

    /// The legacy entry point must keep its existing shape: provenance is an
    /// addition, not a change to what `request_approval` returns.
    #[tokio::test]
    async fn legacy_request_approval_still_returns_a_bare_deny_on_timeout() {
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let pending = new_pending_approvals();
        let channel = WsApprovalChannel::new(tx, pending, Duration::from_millis(50));

        let response = channel
            .request_approval("operator", &approval_request())
            .await
            .expect("timeout is not an error");
        assert_eq!(response, Some(ChannelApprovalResponse::Deny));
    }
    #[tokio::test]
    async fn expired_prompt_cannot_be_approved_even_before_timeout_is_polled() {
        let (tx, rx) = oneshot::channel();
        let mut entry = PendingApproval::new(tx, &approval_request(), Duration::from_secs(30));
        entry.deadline = tokio::time::Instant::now() - Duration::from_millis(1);
        assert!(entry.remaining_secs().is_none());
        assert!(!entry.resolve(ChannelApprovalResponse::Approve));
        assert!(rx.await.is_err());
    }

    #[tokio::test]
    async fn aborted_waiter_revokes_its_pending_prompt() {
        let (tx, mut events) = mpsc::channel(8);
        let pending = new_pending_approvals();
        let channel = WsApprovalChannel::new(tx, pending.clone(), Duration::from_secs(30));
        let task = reiclaw_log::spawn!(async move {
            channel
                .request_approval_attributed("operator", &approval_request())
                .await
        });
        events.recv().await.unwrap();
        assert_eq!(pending.lock().len(), 1);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(pending.lock().is_empty());
    }
}
