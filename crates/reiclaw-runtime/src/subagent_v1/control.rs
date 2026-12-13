//! Run-local progress and terminal requests for the confined child loop.

use anyhow::{Error, Result, ensure};
use parking_lot::Mutex;
use reiclaw_api::model_provider::{ChatMessage, ChatRequest, ChatResponse};
use reiclaw_api::subagent_v1::{EvidenceRef, Finding, SubAgentTerminalFact};
use serde::Deserialize;
use tokio::sync::{mpsc, oneshot};

use super::parse_report_core;
use super::pool_budget::SPAWNS_PER_TURN;
use super::scout::{ScoutEnd, ScoutModelProvider};

pub(super) const CHILD_GUIDE: &str = r#"Use ordinary tool calls while there is more evidence to gather. Include your findings in the terminal report. If you also have a partial finding, you may include {"child_event":{"kind":"partial","source":1,"conclusion":"supports"}} alongside a native read call (conclusions: supports, contradicts, inconclusive). Number files in the order listed. For Recall, 1 means dialogue archives and 2 means delegated result archives. Keep progress alongside a read or in your terminal report. If you cannot finish, send {"child_event":{"kind":"need_context"}} for missing context or {"child_event":{"kind":"blocked","reason":"missing_evidence","source":1}} for a blocker. The reason (missing_evidence, source_unavailable, conflicting_evidence) and admitted source index are optional. A blocker ends this run and is returned to the parent. Use kind "ask_to_finish" to request a final report with the evidence already gathered, or "ask_to_cancel" to end without another model call."#;
const MAX_PROGRESS_FINDINGS: usize = 2;
const MAX_PACKET_BYTES: usize = 256;

tokio::task_local! {
    static STEERING_CHECK: mpsc::Sender<oneshot::Sender<bool>>;
}

/// The parent retains the input queue and answers only whether input is pending.
pub(crate) async fn scope_child_steering_check<F: std::future::Future>(
    input: Option<&mpsc::Receiver<String>>,
    batch: F,
) -> F::Output {
    let Some(input) = input else {
        return batch.await;
    };
    let (checks, mut requests) = mpsc::channel::<oneshot::Sender<bool>>(SPAWNS_PER_TURN);
    let batch = STEERING_CHECK.scope(checks, batch);
    tokio::pin!(batch);
    loop {
        tokio::select! {
            biased;
            Some(reply) = requests.recv() => { let _ = reply.send(!input.is_empty()); }
            result = &mut batch => return result,
        }
    }
}

pub(super) async fn parent_steering_pending() -> bool {
    let Ok(checks) = STEERING_CHECK.try_with(Clone::clone) else {
        return false;
    };
    let (reply, decision) = oneshot::channel();
    if checks.send(reply).await.is_err() {
        return true;
    }
    decision.await.unwrap_or(true)
}

#[derive(Debug, thiserror::Error)]
#[error("the child stopped for pending user steering")]
pub(super) struct ChildStoppedForSteering;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Update {
    NeedContext {},
    Blocked {
        reason: Option<BlockerReason>,
        source: Option<usize>,
    },
    AskToFinish {},
    AskToCancel {},
    Partial {
        source: usize,
        conclusion: Conclusion,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum BlockerReason {
    MissingEvidence,
    SourceUnavailable,
    ConflictingEvidence,
}

impl BlockerReason {
    fn description(self) -> &'static str {
        match self {
            Self::MissingEvidence => "there is insufficient evidence",
            Self::SourceUnavailable => "the source is unavailable",
            Self::ConflictingEvidence => "the evidence conflicts",
        }
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Conclusion {
    Supports,
    Contradicts,
    Inconclusive,
}

impl Conclusion {
    fn description(self) -> &'static str {
        match self {
            Self::Supports => "supports the assignment",
            Self::Contradicts => "contradicts the assignment",
            Self::Inconclusive => "is inconclusive",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Packet {
    child_event: Update,
}

pub(super) struct RunControl {
    terminal: mpsc::Sender<ScoutEnd>,
    progress: Mutex<Vec<(usize, Conclusion)>>,
    source_count: usize,
}

impl RunControl {
    pub(super) fn new(source_count: usize) -> (Self, mpsc::Receiver<ScoutEnd>) {
        let (terminal, receiver) = mpsc::channel(1);
        (
            Self {
                terminal,
                progress: Mutex::new(Vec::new()),
                source_count,
            },
            receiver,
        )
    }

    pub(super) fn findings(&self) -> Vec<Finding> {
        self.progress
            .lock()
            .iter()
            .enumerate()
            .map(|(index, (source, conclusion))| {
                let observation = conclusion.description();
                Finding {
                    finding_id: format!("child-progress-{}", index + 1),
                    statement: format!(
                        "Child observation: admitted source {source} {observation}."
                    ),
                    evidence_refs: vec![EvidenceRef(format!("source:{source}"))],
                }
            })
            .collect()
    }

    pub(super) async fn run_model_round(
        &self,
        provider: &ScoutModelProvider,
        request: ChatRequest<'_>,
        model: &str,
        temperature: Option<f64>,
    ) -> Result<ChatResponse> {
        use SubAgentTerminalFact::{Aborted, Failed, Stopped};

        if parent_steering_pending().await {
            return Err(ChildStoppedForSteering.into());
        }
        let response = provider.chat_once(request, model, temperature).await?;
        let text = response.text_or_empty().trim();
        let packet = (text.len() <= MAX_PACKET_BYTES)
            .then(|| serde_json::from_str::<Packet>(text).ok())
            .flatten();
        let Some(Packet { child_event }) = packet else {
            // A mixed response cannot bypass its control validation by adding
            // an unknown field or making the control packet too large.
            if response.has_tool_calls()
                && text.starts_with('{')
                && serde_json::from_str::<serde_json::Value>(text)
                    .is_ok_and(|value| value.get("child_event").is_some())
            {
                provider.record_intermediate_usage(&response, model);
                anyhow::bail!("invalid child control packet with a tool call");
            }
            return Ok(response);
        };

        let source = match &child_event {
            Update::Partial { source, .. } => Some(*source),
            Update::Blocked { source, .. } => *source,
            _ => None,
        };
        let admitted = source.is_none_or(|source| (1..=self.source_count).contains(&source));
        // Only a valid observation can accompany an ordinary native read.
        // Terminal requests must arrive before, and instead of, a tool call.
        if response.has_tool_calls()
            && !(admitted
                && matches!(&child_event, Update::Partial { .. })
                && request.tools.is_some_and(|tools| {
                    response
                        .tool_calls
                        .iter()
                        .all(|call| tools.iter().any(|tool| tool.name == call.name))
                }))
        {
            provider.record_intermediate_usage(&response, model);
            anyhow::bail!("only admitted partial findings may accompany a child tool call");
        }
        if let Update::Partial { source, conclusion } = &child_event
            && admitted
        {
            let mut progress = self.progress.lock();
            if progress.len() < MAX_PROGRESS_FINDINGS && !progress.contains(&(*source, *conclusion))
            {
                progress.push((*source, *conclusion));
            }
        }
        if response.has_tool_calls() {
            return Ok(response);
        }

        provider.record_intermediate_usage(&response, model);
        ensure!(
            request.tools.is_some_and(|tools| !tools.is_empty()),
            "no control exchange on the closing call"
        );
        ensure!(admitted, "source outside the admitted run");
        let end = match child_event {
            Update::NeedContext {} => (
                Failed,
                "the child needs more context to complete the assignment".into(),
                None,
            ),
            Update::Blocked { reason, source } => {
                let mut summary = "the child could not complete the assignment".to_string();
                if let Some(source) = source {
                    summary.push_str(&format!(" at admitted source {source}"));
                }
                if let Some(reason) = reason {
                    summary.push_str(&format!(": {}", reason.description()));
                }
                (Failed, summary, None)
            }
            Update::Partial { source, conclusion } => (
                Failed,
                format!(
                    "the child reported partial evidence from admitted source {source} without completing the assignment: the source {}",
                    conclusion.description()
                ),
                None,
            ),
            Update::AskToCancel {} => (Aborted, "the child requested cancellation".into(), None),
            Update::AskToFinish {} => {
                if parent_steering_pending().await {
                    return Err(ChildStoppedForSteering.into());
                }
                let mut messages = request.messages.to_vec();
                messages.push(ChatMessage::assistant(text));
                messages.push(ChatMessage::user(
                    "Finish now with your terminal report using only the evidence already gathered.",
                ));
                let closing = provider
                    .chat_once(
                        ChatRequest {
                            messages: &messages,
                            tools: None,
                            thinking: request.thinking,
                        },
                        model,
                        temperature,
                    )
                    .await?;
                provider.record_intermediate_usage(&closing, model);
                ensure!(
                    closing.tool_calls.is_empty(),
                    "invalid closing report after graceful stop"
                );
                let report = parse_report_core(closing.text_or_empty())
                    .map_err(|_| Error::msg("invalid closing report after graceful stop"))?;
                (
                    Stopped,
                    "the child requested a graceful stop: ".into(),
                    Some(report),
                )
            }
        };
        self.finish(end).await
    }

    async fn finish(&self, end: ScoutEnd) -> Result<ChatResponse> {
        self.terminal
            .try_send(end)
            .map_err(|_| Error::msg("parent ended the child run"))?;
        // The parent owns this future and drops it after receiving the terminal
        // report. Keep its contents outside the tool parser, even if the report
        // quotes tool-like text.
        std::future::pending().await
    }
}
