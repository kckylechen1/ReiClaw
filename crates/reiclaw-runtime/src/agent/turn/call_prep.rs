//! The per-call preparation loop: `before_tool_call` hook, delivery defaults,
//! the approval gate, the duplicate-call gate, and start logging — producing
//! the executable subset of this round's tool calls.

use super::approval_gate::{ApprovalGateOutcome, gate_tool_approval};
use super::context::TurnCtx;
use super::delivery_defaults::maybe_inject_channel_delivery_defaults;
use super::events::{StreamDelta, emit_tool_call_pair};
use super::redact::scrub_credentials;
use super::tool_logging::tool_log_attributes;
use crate::agent::tool_execution::{
    ToolDispatchContext, ToolExecutionOutcome, approval_target, dispatch_tool_name,
    undispatchable_tool_outcome,
};
use crate::approval::ApprovalRequirement;
use crate::util::truncate_with_ellipsis;
use anyhow::Result;
use reiclaw_tool_call_parser::{ParsedToolCall, canonicalize_json_for_tool_signature};
use std::collections::HashSet;
use std::time::Duration;

#[cfg(test)]
#[path = "call_preflight_tests.rs"]
mod preflight_tests;

pub(crate) struct PreparedToolCalls {
    pub(crate) ordered_results: Vec<Option<(String, Option<String>, ToolExecutionOutcome)>>,
    pub(crate) executable_indices: Vec<usize>,
    /// Original positions of the calls the owner approved. A position that is
    /// missing here runs unapproved.
    pub(crate) approved_indices: HashSet<usize>,
    pub(crate) executable_calls: Vec<ParsedToolCall>,
}

fn tool_call_signature(tool_name: &str, tool_args: &serde_json::Value) -> (String, String) {
    let canonical_args = canonicalize_json_for_tool_signature(tool_args);
    let args_json = serde_json::to_string(&canonical_args).unwrap_or_else(|_| "{}".to_string());
    (tool_name.trim().to_ascii_lowercase(), args_json)
}

async fn record_duplicate_tool_call(
    ctx: &TurnCtx<'_>,
    tool_name: &str,
    tool_args: &serde_json::Value,
    iteration: usize,
) -> ToolExecutionOutcome {
    let duplicate =
        format!("Skipped duplicate tool call '{tool_name}' with identical arguments in this turn.");
    ::reiclaw_log::record!(
        INFO,
        ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Skip)
            .with_category(::reiclaw_log::EventCategory::Tool)
            .with_outcome(::reiclaw_log::EventOutcome::Failure)
            .with_attrs(tool_log_attributes(
                tool_name,
                ::serde_json::json!({
                    "model": ctx.exec.model_access.model,
                    "iteration": iteration + 1,
                    "tool": tool_name,
                    "arguments": tool_args.to_string(),
                    "result": duplicate,
                    "deduplicated": true,
                    "trace_id": ctx.turn_id,
                })
            )),
        "tool_call_result"
    );
    if let Some(tx) = ctx.on_delta {
        let _ = tx
            .send(StreamDelta::Status(format!(
                "\u{274c} {}: {}\n",
                tool_name, duplicate
            )))
            .await;
    }
    ToolExecutionOutcome {
        output: duplicate.clone(),
        success: false,
        error_reason: Some(duplicate),
        duration: Duration::ZERO,
        receipt: None,
    }
}

/// Run per-call preparation over this round's parsed tool calls (upstream
/// loop body, per-call prep loop).
pub(crate) async fn prepare_tool_calls(
    ctx: &TurnCtx<'_>,
    tool_calls: &[ParsedToolCall],
    dispatch: ToolDispatchContext<'_>,
    seen_tool_signatures: &mut HashSet<(String, String)>,
    prompt_approval_tool_signatures: &mut HashSet<(String, String)>,
    iteration: usize,
    dedup_enabled: bool,
) -> Result<PreparedToolCalls> {
    let mut ordered_results: Vec<Option<(String, Option<String>, ToolExecutionOutcome)>> =
        (0..tool_calls.len()).map(|_| None).collect();
    let mut executable_indices: Vec<usize> = Vec::new();
    let mut approved_indices: HashSet<usize> = HashSet::new();
    let mut executable_calls: Vec<ParsedToolCall> = Vec::new();
    let mut prompt_approval_tool_signatures_this_round: HashSet<(String, String)> = HashSet::new();

    for (idx, call) in tool_calls.iter().enumerate() {
        super::provider_call::enforce_ctx_estop_not_killed(ctx)?;
        // ── Hook: before_tool_call (modifying) ──────────
        let mut tool_name = call.name.clone();
        let mut tool_args = call.arguments.clone();
        if let Some(hooks) = ctx.exec.hooks {
            let hook_call_id = format!(
                "{}:iter{}:idx{}:{}",
                ctx.turn_id,
                iteration,
                idx,
                call.tool_call_id.as_deref().unwrap_or("")
            );
            match crate::hooks::CURRENT_HOOK_CALL_ID
                .scope(
                    hook_call_id,
                    hooks.run_before_tool_call(tool_name.clone(), tool_args.clone()),
                )
                .await
            {
                crate::hooks::HookResult::Cancel(reason) => {
                    let log_tool_name = dispatch_tool_name(&call.name, dispatch)
                        .unwrap_or_else(|| call.name.clone());
                    ::reiclaw_log::record!(
                        INFO,
                        ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Cancel)
                            .with_category(::reiclaw_log::EventCategory::Tool)
                            .with_attrs(tool_log_attributes(
                                &log_tool_name,
                                ::serde_json::json!({
                                    "tool": call.name,
                                    "reason": reason,
                                })
                            )),
                        "tool call cancelled by hook"
                    );
                    let cancelled = format!("Cancelled by hook: {reason}");
                    ::reiclaw_log::record!(
                        WARN,
                        ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Cancel)
                            .with_category(::reiclaw_log::EventCategory::Tool)
                            .with_outcome(::reiclaw_log::EventOutcome::Failure)
                            .with_attrs(tool_log_attributes(
                                &log_tool_name,
                                ::serde_json::json!({
                                    "model": ctx.exec.model_access.model,
                                    "iteration": iteration + 1,
                                    "tool": call.name,
                                    "arguments": tool_args.to_string(),
                                    "result": cancelled,
                                    "trace_id": ctx.turn_id,
                                })
                            )),
                        "tool_call_result"
                    );
                    if let Some(tx) = ctx.on_delta {
                        let _ = tx
                            .send(StreamDelta::Status(format!(
                                "\u{274c} {}: {}\n",
                                call.name,
                                truncate_with_ellipsis(&scrub_credentials(&cancelled), 200)
                            )))
                            .await;
                    }
                    let outcome = ToolExecutionOutcome {
                        output: cancelled,
                        success: false,
                        error_reason: Some(reason),
                        duration: Duration::ZERO,
                        receipt: None,
                    };
                    // Streaming consumers still see the call and its
                    // hook-cancel outcome as a ToolCall/ToolResult pair,
                    // as the direct execution path always emitted.
                    if let Some(tx) = ctx.event_tx {
                        emit_tool_call_pair(tx, call, &outcome).await;
                    }
                    ordered_results[idx] =
                        Some((call.name.clone(), call.tool_call_id.clone(), outcome));
                    continue;
                }
                crate::hooks::HookResult::Continue((name, args)) => {
                    tool_name = name;
                    tool_args = args;
                }
            }
        }

        // Resolve existing aliases after hook rewrites, before approval. This
        // lookup is read-only: an exact deferred name is already canonical and
        // must not activate until the approved execution boundary. Approval and
        // execution must agree on the actual tool identity (including always_ask).
        if let Some(canonical_name) = dispatch_tool_name(&tool_name, dispatch) {
            tool_name = canonical_name;
        }

        if let Some(security) = ctx.security {
            super::provider_call::enforce_ctx_estop_not_killed(ctx)?;
            let frozen_reason = security.enforce_estop_tool(&tool_name).err().or_else(|| {
                (call.name != tool_name)
                    .then(|| security.enforce_estop_tool(&call.name).err())
                    .flatten()
            });
            if let Some(reason) = frozen_reason {
                super::provider_call::enforce_ctx_estop_not_killed(ctx)?;
                let full_args = super::redact::scrub_credentials_json(&tool_args);
                let tool_call_id_owned = call.tool_call_id.clone();
                let meta = ctx.meta();
                ctx.exec.observer.record_event(
                    &crate::observability::ObserverEvent::ToolCallStart {
                        tool: tool_name.clone(),
                        tool_call_id: tool_call_id_owned.clone(),
                        arguments: Some(full_args.clone()),
                        channel: Some(meta.channel_name.to_string()),
                        agent_alias: meta.agent_alias.map(str::to_string),
                        parent_agent_alias: meta.parent_agent_alias.map(str::to_string),
                        turn_id: Some(meta.turn_id.to_string()),
                    },
                );
                ctx.exec
                    .observer
                    .record_event(&crate::observability::ObserverEvent::ToolCall {
                        tool: tool_name.clone(),
                        tool_call_id: tool_call_id_owned.clone(),
                        duration: Duration::ZERO,
                        success: false,
                        arguments: Some(full_args),
                        result: Some(scrub_credentials(&reason)),
                        channel: Some(meta.channel_name.to_string()),
                        agent_alias: meta.agent_alias.map(str::to_string),
                        parent_agent_alias: meta.parent_agent_alias.map(str::to_string),
                        turn_id: Some(meta.turn_id.to_string()),
                    });
                if let Some(tx) = ctx.on_delta {
                    let _ = tx
                        .send(StreamDelta::Status(format!(
                            "\u{274c} {}: {}\n",
                            tool_name,
                            truncate_with_ellipsis(&scrub_credentials(&reason), 200)
                        )))
                        .await;
                }
                let outcome = ToolExecutionOutcome {
                    output: reason.clone(),
                    success: false,
                    error_reason: Some(reason),
                    duration: Duration::ZERO,
                    receipt: None,
                };
                if let Some(tx) = ctx.event_tx {
                    let prepared_call = ParsedToolCall {
                        name: tool_name.clone(),
                        arguments: tool_args.clone(),
                        tool_call_id: tool_call_id_owned,
                    };
                    emit_tool_call_pair(tx, &prepared_call, &outcome).await;
                }
                ordered_results[idx] =
                    Some((tool_name.clone(), call.tool_call_id.clone(), outcome));
                continue;
            }
        }

        maybe_inject_channel_delivery_defaults(
            &tool_name,
            &mut tool_args,
            ctx.channel_name,
            ctx.channel_reply_target,
        );

        // Judge the call itself, not only the tool: a link the agent composed, or
        // a search that carries a credential, can disclose what it knows.
        let (target_name, mut effective_args, mut call_asks) =
            approval_target(dispatch, &tool_name, &tool_args);
        call_asks |= target_name == "web_search_tool"
            && super::redact::scrub_credentials_value(effective_args.clone()) != effective_args;
        let asks_owner = ctx
            .exec
            .approval
            .is_some_and(|mgr| mgr.asks_owner(&target_name, call_asks));
        // These tools never read `approved` from their arguments. Drop a claim
        // the model made, so the owner is not shown it and it cannot make two
        // identical calls look different.
        let uses_owner_approval = crate::agent::uses_owner_approval(&target_name);
        if uses_owner_approval {
            for args in [&mut tool_args, &mut effective_args] {
                if let Some(args) = args.as_object_mut() {
                    args.remove("approved");
                }
            }
        }

        let requires_prompt = ctx.exec.approval.is_some_and(|mgr| {
            mgr.call_requirement(&tool_name, asks_owner) == ApprovalRequirement::Prompt
        });
        // The approval decision and the eventual WS pair must share one ID,
        // including when the provider omitted it.
        let call_id = super::events::resolve_tool_call_id(call);
        if requires_prompt {
            let may_activate_in_batch = executable_calls
                .iter()
                .any(|prepared| prepared.name == "tool_search");
            if let Some(outcome) = undispatchable_tool_outcome(
                &tool_name,
                &tool_args,
                Some(&call_id),
                dispatch,
                may_activate_in_batch,
                &ctx.meta(),
                ctx.exec.observer,
            ) {
                ::reiclaw_log::record!(
                    INFO,
                    ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Reject)
                        .with_category(::reiclaw_log::EventCategory::Tool)
                        .with_outcome(::reiclaw_log::EventOutcome::Failure)
                        .with_attrs(tool_log_attributes(
                            &tool_name,
                            ::serde_json::json!({
                                "model": ctx.exec.model_access.model,
                                "iteration": iteration + 1,
                                "tool": tool_name,
                                "result": outcome.output,
                                "trace_id": ctx.turn_id,
                            })
                        )),
                    "tool_call_result"
                );
                if let Some(tx) = ctx.on_delta {
                    let _ = tx
                        .send(StreamDelta::Status(format!(
                            "\u{274c} {}: {}\n",
                            tool_name,
                            truncate_with_ellipsis(&scrub_credentials(&outcome.output), 200)
                        )))
                        .await;
                }
                if let Some(tx) = ctx.event_tx {
                    let prepared_call = ParsedToolCall {
                        name: tool_name.clone(),
                        arguments: tool_args.clone(),
                        tool_call_id: Some(call_id),
                    };
                    emit_tool_call_pair(tx, &prepared_call, &outcome).await;
                }
                ordered_results[idx] =
                    Some((tool_name.clone(), call.tool_call_id.clone(), outcome));
                continue;
            }
        }
        let reentrant_agent_tool =
            crate::tools::REENTRANT_AGENT_TOOLS.contains(&tool_name.as_str());
        if requires_prompt && tool_name == "shell" && !reentrant_agent_tool {
            let prompt_signature = tool_call_signature(&tool_name, &tool_args);
            if !prompt_approval_tool_signatures_this_round.insert(prompt_signature.clone()) {
                let duplicate =
                    record_duplicate_tool_call(ctx, &tool_name, &tool_args, iteration).await;
                ordered_results[idx] =
                    Some((tool_name.clone(), call.tool_call_id.clone(), duplicate));
                continue;
            }
            if !prompt_approval_tool_signatures.insert(prompt_signature) {
                let repeated = format!(
                    "Agent loop aborted: repeated prompt-required tool call '{tool_name}' with identical arguments before approval."
                );
                ::reiclaw_log::record!(
                    WARN,
                    ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Fail)
                        .with_outcome(::reiclaw_log::EventOutcome::Failure)
                        .with_attrs(tool_log_attributes(
                            &tool_name,
                            ::serde_json::json!({
                                "model": ctx.exec.model_access.model,
                                "iteration": iteration + 1,
                                "tool": tool_name.clone(),
                                "arguments": tool_args.to_string(),
                                "result": repeated,
                                "trace_id": ctx.turn_id,
                            })
                        )),
                    "tool_call_result"
                );
                if let Some(tx) = ctx.on_delta {
                    let _ = tx
                        .send(StreamDelta::Status(format!(
                            "\u{274c} {}: {}\n",
                            tool_name, repeated
                        )))
                        .await;
                }
                anyhow::bail!("{repeated}");
            }
        }

        // ── Approval hook ────────────────────────────────
        let gate = crate::agent::node_receipt::scope_call(
            ctx.turn_id,
            iteration,
            idx,
            &tool_name,
            &call_id,
            // The owner decides on, and the grant is bound to, what will run.
            gate_tool_approval(ctx, &tool_name, &effective_args, iteration, asks_owner),
        )
        .await;
        let approved = match gate {
            ApprovalGateOutcome::Proceed { approved } => approved,
            ApprovalGateOutcome::Deny(outcome) | ApprovalGateOutcome::Replace(outcome) => {
                // Streaming consumers see the denied/replaced call and its
                // synthesized result (e.g. a DenyWithEdit replacement) as a
                // ToolCall/ToolResult pair, as the direct path always did.
                if let Some(tx) = ctx.event_tx {
                    super::events::emit_tool_call_pending(tx, &call_id, call).await;
                    super::events::emit_tool_result(tx, &call_id, &call.name, &outcome).await;
                }
                ordered_results[idx] =
                    Some((tool_name.clone(), call.tool_call_id.clone(), outcome));
                continue;
            }
        };
        // `web_fetch` takes this only as an answer about this link. An approval of
        // the tool in general leaves the link to its own check.
        let approved = approved && uses_owner_approval && (call_asks || target_name != "web_fetch");

        let signature = tool_call_signature(&tool_name, &tool_args);
        let dedup_exempt =
            ctx.exec.dedup_exempt_tools.iter().any(|e| e == &tool_name) || reentrant_agent_tool;
        if dedup_enabled && !dedup_exempt && !seen_tool_signatures.insert(signature) {
            let duplicate =
                record_duplicate_tool_call(ctx, &tool_name, &tool_args, iteration).await;
            ordered_results[idx] = Some((tool_name.clone(), call.tool_call_id.clone(), duplicate));
            continue;
        }

        ::reiclaw_log::record!(
            INFO,
            ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Start)
                .with_category(::reiclaw_log::EventCategory::Tool)
                .with_attrs(tool_log_attributes(
                    &tool_name,
                    ::serde_json::json!({
                        "model": ctx.exec.model_access.model,
                        "iteration": iteration + 1,
                        "tool": tool_name.clone(),
                        "arguments": tool_args.to_string(),
                        "trace_id": ctx.turn_id,
                    })
                )),
            "tool_call_start"
        );

        // ── Progress: tool start ────────────────────────────
        if let Some(tx) = ctx.on_delta {
            let hint = {
                let raw = match tool_name.as_str() {
                    "shell" => tool_args.get("command").and_then(|v| v.as_str()),
                    "file_read" | "file_write" => tool_args.get("path").and_then(|v| v.as_str()),
                    _ => tool_args
                        .get("action")
                        .and_then(|v| v.as_str())
                        .or_else(|| tool_args.get("query").and_then(|v| v.as_str())),
                };
                match raw {
                    Some(s) => truncate_with_ellipsis(s, 60),
                    None => String::new(),
                }
            };
            let progress = if hint.is_empty() {
                format!("\u{23f3} {}\n", tool_name)
            } else {
                format!("\u{23f3} {}: {hint}\n", tool_name)
            };
            ::reiclaw_log::record!(
                DEBUG,
                ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note)
                    .with_category(::reiclaw_log::EventCategory::Tool)
                    .with_attrs(::serde_json::json!({"tool": tool_name})),
                "Sending progress start to draft"
            );
            let _ = tx.send(StreamDelta::Status(progress)).await;
        }

        executable_indices.push(idx);
        if approved {
            approved_indices.insert(idx);
        }
        // Pin the resolved id onto the executable call so the pending ToolCall
        // and the terminal ToolResult (both emitted by the executor at dispatch
        // and completion) share one correlation id, even for id-less
        // text-protocol calls.
        executable_calls.push(ParsedToolCall {
            name: tool_name,
            arguments: tool_args,
            tool_call_id: Some(call_id),
        });
    }

    Ok(PreparedToolCalls {
        ordered_results,
        executable_indices,
        approved_indices,
        executable_calls,
    })
}
