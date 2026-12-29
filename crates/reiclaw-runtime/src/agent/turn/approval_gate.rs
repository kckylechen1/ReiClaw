//! The per-tool-call approval gate: CLI prompt, channel inline approval, or
//! auto-deny, plus decision recording.

use super::context::TurnCtx;
use super::events::StreamDelta;
use super::tool_logging::tool_log_attributes;
use crate::agent::tool_execution::ToolExecutionOutcome;
use crate::approval::store::AuditDecision;
use crate::approval::{ApprovalRequest, ApprovalRequirement, ApprovalResponse};
use reiclaw_api::delegation_request::{
    CONFIRM_OPERATOR_INSTRUCTION, is_operator_instruction, owner_is_chatting,
};
use std::time::Duration;

pub(crate) enum ApprovalGateOutcome {
    Proceed { approved: bool },
    Deny(ToolExecutionOutcome),
    Replace(ToolExecutionOutcome),
}

fn correction_denied() -> ApprovalGateOutcome {
    let reason = "Instruction denied. Check the task status before a correction. Obtain fresh approval in the originating operator's paired chat. Do not start another task.".to_string();
    ApprovalGateOutcome::Deny(ToolExecutionOutcome {
        output: reason.clone(),
        success: false,
        error_reason: Some(reason),
        duration: Duration::ZERO,
        receipt: None,
    })
}

/// Run the approval flow for one tool call (upstream loop body, approval
/// section): resolve the tool's approval requirement, prompt interactively on
/// CLI or via the channel's inline approval on non-interactive channels
/// (falling back to auto-deny), and record the decision.
pub(crate) async fn gate_tool_approval(
    ctx: &TurnCtx<'_>,
    tool_name: &str,
    tool_args: &serde_json::Value,
    iteration: usize,
    asks_owner: bool,
) -> ApprovalGateOutcome {
    let mut approval_requirement = ctx
        .exec
        .approval
        .map(|mgr| mgr.call_requirement(tool_name, asks_owner))
        .unwrap_or(ApprovalRequirement::NotRequired);

    // Asking the owner to confirm their own request to stop a task adds nothing.
    if tool_name == "tachi_cancel"
        && ctx
            .exec
            .approval
            .is_some_and(|mgr| !mgr.always_asks(tool_name) && !mgr.denies_prompts())
        && ctx.agent_alias.is_some_and(owner_is_chatting)
    {
        approval_requirement = ApprovalRequirement::NotRequired;
    }

    if tool_name == "tachi_start"
        && !reiclaw_tools::tachi_delegation::correction::admit_start(tool_args)
    {
        return correction_denied();
    }
    let next_turn = is_operator_instruction(tool_name, tool_args);
    if next_turn {
        let Some(mgr) = ctx.exec.approval else {
            return correction_denied();
        };
        if ctx.channel_name != "wss"
            || !mgr.is_non_interactive()
            || CONFIRM_OPERATOR_INSTRUCTION.try_with(|_| ()).is_err()
            || super::redact::scrub_credentials_value(tool_args.clone()) != *tool_args
        {
            mgr.record_audit(
                ctx.turn_id,
                ctx.agent_alias,
                tool_name,
                tool_args,
                AuditDecision::Blocked,
                None,
                Some(ctx.channel_name),
            );
            return correction_denied();
        }
        // Neither Full nor a previous session-wide grant can stand in for
        // approval of this dispatch, revision and exact instruction.
        approval_requirement = ApprovalRequirement::Prompt;
    }

    // Outcomes that never reach a human still belong on the durable trail:
    // "nobody was asked, at 03:00" is the row an investigation needs most.
    if let Some(mgr) = ctx.exec.approval
        && approval_requirement != ApprovalRequirement::Prompt
    {
        let decision = match approval_requirement {
            ApprovalRequirement::Approved => AuditDecision::AutoApproved,
            _ => AuditDecision::NotRequired,
        };
        mgr.record_audit(
            ctx.turn_id,
            ctx.agent_alias,
            tool_name,
            tool_args,
            decision,
            None,
            Some(ctx.channel_name),
        );
    }

    if let Some(mgr) = ctx.exec.approval
        && approval_requirement == ApprovalRequirement::Prompt
    {
        // A one-shot approval cannot authorize the archive projection. Reject
        // before asking the operator or minting a grant for an unusable call.
        if tool_name == "episode_read"
            && tool_args.get("mode").and_then(serde_json::Value::as_str) == Some("archive_times")
        {
            mgr.record_audit(
                ctx.turn_id,
                ctx.agent_alias,
                tool_name,
                tool_args,
                AuditDecision::Blocked,
                None,
                Some(ctx.channel_name),
            );
            let reason = "The scoped archive projection is unavailable.".to_string();
            return ApprovalGateOutcome::Deny(ToolExecutionOutcome {
                output: reason.clone(),
                success: false,
                error_reason: Some(reason),
                duration: Duration::ZERO,
                receipt: None,
            });
        }
        let request = ApprovalRequest {
            tool_name: tool_name.to_string(),
            arguments: tool_args.clone(),
        };

        // Interactive CLI: prompt the operator.
        // Non-interactive (channels): try the channel's inline
        // approval (e.g. Telegram inline keyboard) before falling
        // back to auto-deny.
        let (decision, decided_by, unanswerable) = if mgr.denies_prompts() {
            (ApprovalResponse::No, None, true)
        } else if mgr.is_non_interactive() {
            let attributed = if let Some(ch) = ctx.channel {
                let ch_request = reiclaw_api::channel::ChannelApprovalRequest {
                    tool_name: request.tool_name.clone(),
                    arguments_summary: if next_turn {
                        request.arguments.to_string()
                    } else {
                        crate::approval::summarize_args(&request.arguments)
                    },
                    // Raw structure for approver context, secrets redacted at
                    // the rendering boundary — credential material must not
                    // transit to chat/plugin approval surfaces verbatim.
                    raw_arguments: Some(crate::agent::turn::redact::scrub_credentials_value(
                        request.arguments.clone(),
                    )),
                };
                let recipient = ctx.channel_reply_target.unwrap_or_default();
                match ch.request_approval_attributed(recipient, &ch_request).await {
                    Ok(Some(a)) => Some(a),
                    Ok(None) => None,
                    Err(e) => {
                        ::reiclaw_log::record!(
                            WARN,
                            ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Fail)
                                .with_category(::reiclaw_log::EventCategory::Tool)
                                .with_outcome(::reiclaw_log::EventOutcome::Failure)
                                .with_attrs(tool_log_attributes(
                                    tool_name,
                                    ::serde_json::json!({
                                        "tool": tool_name,
                                        "error": e.to_string(),
                                    })
                                )),
                            "Channel approval request failed"
                        );
                        None
                    }
                }
            } else {
                None
            };
            // The deciding back-channel (when a fan-out bridge answered) rides
            // back on the response itself, so attribution can't be cross-wired
            // by a concurrent approval on the same channel instance.
            let decided_by = attributed.as_ref().and_then(|a| a.decided_by.clone());
            // Whether an operator actually decided, taken from the response's own
            // provenance rather than inferred.
            //
            // `attributed.is_none()` is NOT sufficient: a fail-closed approval route
            // returns `Some(Deny)` with no decider when the approver is missing,
            // unreachable, silent, or timed out, and a direct channel timeout does the
            // same. Those are runtime denials wearing an operator's clothes. Nor does
            // `decided_by.is_none()` work, since a single non-fan-out channel leaves
            // that `None` for a real human answer.
            let unanswerable = attributed
                .as_ref()
                .map(|a| a.source.is_runtime_fail_closed())
                .unwrap_or(true);
            let decision = match attributed.map(|a| a.response) {
                Some(reiclaw_api::channel::ChannelApprovalResponse::Approve) => {
                    ApprovalResponse::Yes
                }
                Some(reiclaw_api::channel::ChannelApprovalResponse::AlwaysApprove) => {
                    ApprovalResponse::Always
                }
                Some(reiclaw_api::channel::ChannelApprovalResponse::Deny) => ApprovalResponse::No,
                Some(reiclaw_api::channel::ChannelApprovalResponse::DenyWithEdit {
                    replacement,
                }) => ApprovalResponse::ReplaceWith(replacement),
                // Channel doesn't support approval — auto-deny.
                None => ApprovalResponse::No,
            };
            (decision, decided_by, unanswerable)
        } else {
            (mgr.prompt_cli(&request), None, false)
        };

        let decision_channel = decided_by.unwrap_or_else(|| ctx.channel_name.to_string());
        let decision = if next_turn
            && (decision_channel != "wss" || unanswerable || decision != ApprovalResponse::Yes)
        {
            ApprovalResponse::No
        } else {
            decision
        };
        mgr.record_decision(tool_name, tool_args, &decision, &decision_channel);

        // The durable counterpart of `record_decision`, which only writes to
        // an in-memory Vec. A denial is evidence too, so it lands here before
        // the early return below.
        // A runtime fail-closed denial (timeout, unreachable, no approver) is
        // not a human decision: record it as timed out with no approver.
        let audited = match &decision {
            ApprovalResponse::Yes | ApprovalResponse::Always => AuditDecision::Granted,
            ApprovalResponse::No if unanswerable => AuditDecision::TimedOut,
            ApprovalResponse::No => AuditDecision::Denied,
            ApprovalResponse::ReplaceWith(_) => AuditDecision::Denied,
        };
        mgr.record_audit(
            ctx.turn_id,
            ctx.agent_alias,
            tool_name,
            tool_args,
            audited,
            (!unanswerable).then_some(decision_channel.as_str()),
            Some(ctx.channel_name),
        );

        crate::agent::node_receipt::record_decision(audited);

        if decision == ApprovalResponse::No {
            // This string is fed back to the MODEL, so it states the outcome and
            // stops there. It deliberately does not name the settings that would
            // permit the call: `auto_approve` bypasses operator approval for that
            // tool and `level = "full"` removes approval gates for every tool and
            // drops workspace-only confinement. Putting that remedy in front of the
            // model invites it to argue for expanding its own privileges, which is a
            // disproportionate response to an approval channel being unavailable.
            // Operators get the actionable advice through the WARN record below and
            // the UI, where changing policy is actually their decision to make.
            let denied = if unanswerable {
                format!(
                    "Tool call not executed: '{tool_name}' requires approval and no operator \
                     decision was available, so the runtime denied it by policy. This was not \
                     a user's decision."
                )
            } else {
                "Denied by user.".to_string()
            };
            ::reiclaw_log::record!(
                WARN,
                ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Reject)
                    .with_category(::reiclaw_log::EventCategory::Tool)
                    .with_outcome(::reiclaw_log::EventOutcome::Failure)
                    .with_attrs(tool_log_attributes(tool_name, ::serde_json::json!({
                        "model": ctx.exec.model_access.model,
                        "iteration": iteration + 1,
                        "tool": tool_name,
                        "arguments": tool_args.to_string(),
                        "result": denied,
                        "trace_id": ctx.turn_id,
                        // Operator-facing only. The remedy lives here rather than
                        // in `result`, which is shown to the model: deciding to
                        // relax an approval policy is the operator's call, and
                        // putting the option in front of the model would invite it
                        // to lobby for its own privilege expansion.
                        "denied_by_runtime": unanswerable,
                        "operator_hint": if unanswerable {
                            Some("No operator could be asked. Check that an approval-capable \
                                  channel is connected and that the agent's approval route names \
                                  a registered, reachable approver. If this tool should run \
                                  unattended, review the agent's risk profile deliberately.")
                        } else {
                            None
                        },
                    }))),
                "tool_call_result"
            );
            if let Some(tx) = ctx.on_delta {
                let _ = tx
                    .send(StreamDelta::Status(format!(
                        "\u{274c} {}: {}\n",
                        tool_name, denied
                    )))
                    .await;
            }
            return ApprovalGateOutcome::Deny(ToolExecutionOutcome {
                output: denied.clone(),
                success: false,
                error_reason: Some(denied),
                duration: Duration::ZERO,
                receipt: None,
            });
        }

        if let ApprovalResponse::ReplaceWith(replacement) = &decision {
            if let Some(tx) = ctx.on_delta {
                let _ = tx
                    .send(StreamDelta::Status(format!(
                        "\u{270f} {}: replaced by user\n",
                        tool_name
                    )))
                    .await;
            }
            ::reiclaw_log::record!(
                INFO,
                ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Approve)
                    .with_category(::reiclaw_log::EventCategory::Tool)
                    .with_outcome(::reiclaw_log::EventOutcome::Success)
                    .with_attrs(tool_log_attributes(
                        tool_name,
                        ::serde_json::json!({
                            "model": ctx.exec.model_access.model,
                            "iteration": iteration + 1,
                            "tool": tool_name,
                            "arguments": tool_args.to_string(),
                            "replaced": true,
                            "output": replacement,
                            "trace_id": ctx.turn_id,
                        })
                    )),
                "tool_call_result"
            );
            return ApprovalGateOutcome::Replace(ToolExecutionOutcome {
                output: crate::approval::sanitize_tool_replacement(replacement),
                success: true,
                error_reason: None,
                duration: Duration::ZERO,
                receipt: None,
            });
        }

        if matches!(decision, ApprovalResponse::Yes | ApprovalResponse::Always) {
            // Mint a grant bound to this run, this tool, and this exact
            // argument set, then consume it right here. The round trip is the
            // check: it proves the call about to execute is the call that was
            // shown to the approver. Without it, "approved" is a boolean that
            // has already forgotten what it was approving. A grant write
            // failure must refuse before redeem: a leftover unconsumed row
            // for the same tuple is not this approval.
            if let Err(failure) = mgr.grant_and_claim_one_shot(
                ctx.turn_id,
                tool_name,
                tool_args,
                &decision_channel,
                ctx.channel_name,
            ) {
                let reason = format!(
                    "Approval could not be redeemed for this call ({failure:?}); refusing to \
                     execute on an approval that does not match it."
                );
                ::reiclaw_log::record!(
                    WARN,
                    ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Reject)
                        .with_category(::reiclaw_log::EventCategory::Tool)
                        .with_outcome(::reiclaw_log::EventOutcome::Failure)
                        .with_attrs(::serde_json::json!({
                            "model": ctx.exec.model_access.model,
                            "iteration": iteration + 1,
                            "tool": tool_name,
                            "failure": format!("{failure:?}"),
                            "trace_id": ctx.turn_id,
                        })),
                    "approval_grant_not_redeemable"
                );
                mgr.record_audit(
                    ctx.turn_id,
                    ctx.agent_alias,
                    tool_name,
                    tool_args,
                    AuditDecision::Blocked,
                    Some(&decision_channel),
                    Some(ctx.channel_name),
                );
                return ApprovalGateOutcome::Deny(ToolExecutionOutcome {
                    output: reason.clone(),
                    success: false,
                    error_reason: Some(reason),
                    duration: Duration::ZERO,
                    receipt: None,
                });
            }

            if next_turn
                && !CONFIRM_OPERATOR_INSTRUCTION
                    .try_with(|confirm| confirm(tool_args))
                    .unwrap_or(false)
            {
                mgr.record_audit(
                    ctx.turn_id,
                    ctx.agent_alias,
                    tool_name,
                    tool_args,
                    AuditDecision::Blocked,
                    None,
                    Some(ctx.channel_name),
                );
                return correction_denied();
            }
            approval_requirement = ApprovalRequirement::Approved;
        }
    }

    ApprovalGateOutcome::Proceed {
        approved: approval_requirement == ApprovalRequirement::Approved,
    }
}
