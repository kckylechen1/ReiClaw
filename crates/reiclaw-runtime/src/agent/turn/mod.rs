//! The agent turn engine, decomposed into single-purpose step modules.

pub(crate) mod approval_gate;
mod broker;
pub(crate) mod call_prep;
pub(crate) mod context;
pub(crate) mod context_recovery;
pub(crate) mod dehydrate;
pub(crate) mod delivery_defaults;
pub(crate) mod events;
pub(crate) mod execution;
pub(crate) mod history_append;
pub(crate) mod history_window;
pub(crate) mod knobs;
pub(crate) mod max_iter;
pub(crate) mod outcome;
pub(crate) mod parse_response;
pub(crate) mod post_exec;
pub(crate) mod protocol_detect;
pub(crate) mod provider_call;
pub(crate) mod redact;
pub(crate) mod repetition;
pub(crate) mod results_collect;
pub(crate) mod steering;
pub(crate) mod stream_consume;
pub(crate) mod stream_guard;
pub(crate) mod tool_logging;
pub(crate) mod tool_specs;
pub(crate) mod vision_route;

pub(crate) use call_prep::{PreparedToolCalls, prepare_tool_calls};
pub(crate) use context::{TurnCtx, TurnMeta};
pub(crate) use context_recovery::{record_llm_failure, try_recover_context_overflow};
#[cfg(all(test, feature = "heavy-tests"))]
pub(crate) use delivery_defaults::maybe_inject_channel_delivery_defaults;
pub use events::{DraftEvent, PROGRESS_MIN_INTERVAL_MS, StreamDelta};
pub use execution::{
    ResolvedAgentExecution, ResolvedIo, ResolvedModelAccess, ResolvedRuntimeKnobs,
};
pub(crate) use history_window::preflight_history_maintenance;
pub use knobs::{LoopKnobs, MaxIterationBehavior};
pub(crate) use max_iter::finish_after_max_iterations;
pub(crate) use outcome::{DispatchedModelRoute, DispatchedModelRouteSink};
pub(crate) use outcome::{SteeringPending, StreamCancelledAfterOutput};
pub use outcome::{ToolLoopCancelled, is_tool_loop_cancelled};
#[cfg(all(test, feature = "heavy-tests"))]
pub(crate) use parse_response::build_native_assistant_history;
pub(crate) use parse_response::{
    interpret_chat_response, resolve_display_text, unforwarded_narration,
};
pub(crate) use post_exec::record_executed_outcomes;
pub(crate) use provider_call::{
    ProviderCallOutcome, announce_llm_request, call_provider_with_affect, enforce_tool_loop_budget,
};
pub use redact::scrub_credentials;
pub(crate) use results_collect::{CollectedResults, collect_tool_results};
pub use steering::drain_steering_messages;
#[cfg(all(test, feature = "heavy-tests"))]
pub(crate) use stream_consume::consume_provider_streaming_response;
pub(crate) use tool_specs::{IterationToolSpecs, build_iteration_tool_specs};
pub(crate) use vision_route::{prepare_messages_for_iteration, resolve_vision_provider};

use crate::agent::system_prompt::{NATIVE_TOOLS_TASK_FRAMING, NO_TOOLS_TASK_FRAMING};
use crate::agent::tool_execution::{
    ToolDispatchContext, execute_tools, should_execute_tools_in_parallel,
};
use crate::util::truncate_with_ellipsis;
use anyhow::{Context as _, Result};
use reiclaw_api::agent::TurnEvent;
use reiclaw_api::channel::Channel;
use reiclaw_api::ingress::IngressContext;
use reiclaw_providers::{ChatMessage, ModelProvider};
use std::collections::HashSet;
use std::io::Write as _;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Why history was trimmed to fit the context token budget.
pub(crate) const CONTEXT_BUDGET_TRIM_REASON: &str = "context token budget exceeded";

/// Tool result recorded for a call the user cancelled before it finished.
const TOOL_INTERRUPTED_BEFORE_RESULT: &str =
    "[interrupted by user before this tool produced a result]";

/// Maximum malformed internal tool-protocol retries before returning a safe fallback.
pub(crate) const MAX_MALFORMED_TOOL_PROTOCOL_RETRIES: usize = 2;

/// Default maximum agentic tool-use iterations per user message to prevent runaway loops.
/// Used as a safe fallback when `max_tool_iterations` is unset or configured as zero.
pub(crate) const DEFAULT_MAX_TOOL_ITERATIONS: usize = 10;

fn try_reserve_shared_iteration(budget: &std::sync::atomic::AtomicUsize) -> bool {
    budget
        .try_update(
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
            |remaining| remaining.checked_sub(1),
        )
        .is_ok()
}

pub struct ToolLoop<'a> {
    /// The resolved per-agent execution context: model binding, gated tool
    /// registry, approval, observability, and resolved runtime knobs. Stable
    /// for every turn to this agent; built once and reused. See
    /// [`ResolvedAgentExecution`]. Everything below is per-message turn state.
    pub exec: ResolvedAgentExecution<'a>,
    pub history: &'a mut Vec<ChatMessage>,
    pub channel_name: &'a str,
    pub channel_reply_target: Option<&'a str>,
    pub cancellation_token: Option<CancellationToken>,
    pub on_delta: Option<tokio::sync::mpsc::Sender<DraftEvent>>,
    pub shared_budget: Option<Arc<std::sync::atomic::AtomicUsize>>,
    pub channel: Option<&'a dyn Channel>,
    pub collected_receipts: Option<&'a std::sync::Mutex<Vec<String>>>,
    pub event_tx: Option<tokio::sync::mpsc::Sender<TurnEvent>>,
    pub steering: Option<&'a mut tokio::sync::mpsc::Receiver<String>>,
    pub new_messages_out: Option<&'a mut Vec<ChatMessage>>,
    pub image_cache: Option<&'a mut reiclaw_providers::multimodal::LocalImageCache>,
    pub ingress: IngressContext,
    /// The per-turn memory half for unified memory-context injection: the
    /// handle, raw recall query, session scopes, and spawn-site suppression.
    /// `None` for nested sub-turn sites and paths without a memory backend;
    /// the injection decision itself is keyed on `ingress.origin`.
    pub memory: Option<crate::agent::memory_inject::TurnMemory<'a>>,
    /// Observer metadata: agent alias and turn id, stamped onto every
    /// turn-level observer event so OTel spans correlate across the loop.
    /// This is the EFFECTIVE agent — the one whose policy/tools/provider this
    /// loop actually runs with. A nested cross-agent SOP step runs its
    /// sub-loop with the step agent here, never the delegating parent's.
    pub agent_alias: Option<&'a str>,
    /// The delegating agent's alias when this loop is a nested cross-agent
    /// execution (a live SOP step naming a different agent). Stamped next to
    /// `agent_alias` on observer records so security/audit consumers see both
    /// the acting authority and its parent. `None` for ordinary turns.
    pub parent_agent_alias: Option<&'a str>,
    pub turn_id: &'a str,
}

impl<'a> ToolLoop<'a> {
    /// Assemble a non-streaming round from its already resolved execution and
    /// ingress. CLI and message entries use these same defaults; callers add
    /// memory or transport handles explicitly before dispatch.
    pub fn for_turn(
        exec: ResolvedAgentExecution<'a>,
        history: &'a mut Vec<ChatMessage>,
        meta: TurnMeta<'a>,
        ingress: IngressContext,
    ) -> Self {
        Self {
            exec,
            history,
            channel_name: meta.channel_name,
            channel_reply_target: None,
            cancellation_token: None,
            on_delta: None,
            shared_budget: None,
            channel: None,
            collected_receipts: None,
            event_tx: None,
            steering: None,
            new_messages_out: None,
            image_cache: None,
            ingress,
            memory: None,
            agent_alias: meta.agent_alias,
            parent_agent_alias: meta.parent_agent_alias,
            turn_id: meta.turn_id,
        }
    }
}

async fn enforce_reported_budget(
    history: &mut Vec<ChatMessage>,
    reported_input_tokens: usize,
    context_token_budget: usize,
    event_tx: Option<&tokio::sync::mpsc::Sender<TurnEvent>>,
    observer: &dyn crate::observability::Observer,
) {
    if context_token_budget == 0 || reported_input_tokens <= context_token_budget {
        return;
    }
    let taken = std::mem::take(history);
    let result = crate::agent::history_trim::trim_to_reported_budget(
        taken,
        context_token_budget,
        reported_input_tokens,
    );
    if result.trimmed {
        let mut trimmed = result.history;
        crate::agent::history_trim::insert_checkpoint_or_breadcrumb_deduped(&mut trimmed, None);
        *history = trimmed;
        if let Some(tx) = event_tx {
            let _ = tx
                .send(TurnEvent::HistoryTrimmed {
                    dropped_messages: result.dropped_messages,
                    kept_turns: result.kept_turns,
                    reason: CONTEXT_BUDGET_TRIM_REASON.to_string(),
                })
                .await;
        }
        observer.record_event(
            &reiclaw_api::observability_traits::ObserverEvent::HistoryTrimmed {
                dropped_messages: result.dropped_messages,
                kept_turns: result.kept_turns,
                reason: CONTEXT_BUDGET_TRIM_REASON.to_string(),
                channel: None,
                agent_alias: None,
                turn_id: None,
            },
        );
    } else {
        *history = result.history;
    }
}

/// Per-invocation turn state: owns the provider-visible transcript and
/// the canonical current-turn buffer during one `run_tool_call_loop` call.
///
/// - `history`: the provider-visible transcript.
/// - `canonical`: append-only persistence delta (messages that must be
///   replayed into durable history after the loop).
/// - `synced`: cursor — messages before this index in `canonical` have
///   already been synced into `history`.
struct TurnState<'a> {
    history: &'a mut Vec<ChatMessage>,
    canonical: Option<&'a mut Vec<ChatMessage>>,
    synced: usize,
}

impl<'a> TurnState<'a> {
    fn new(history: &'a mut Vec<ChatMessage>, canonical: Option<&'a mut Vec<ChatMessage>>) -> Self {
        Self {
            history,
            canonical,
            synced: 0,
        }
    }

    /// Clone-and-append: sync pending canonical messages into history.
    fn sync_pending(&mut self) {
        if let Some(ref canonical) = self.canonical {
            if self.synced > canonical.len() {
                self.synced = 0;
            }
            for msg in &canonical[self.synced..] {
                self.history.push(msg.clone());
            }
            self.synced = canonical.len();
        }
    }

    /// Push a message to both buffers and advance the cursor.
    fn push_dual(&mut self, msg: ChatMessage) {
        if let Some(ref mut canonical) = self.canonical {
            canonical.push(msg.clone());
        }
        self.history.push(msg);
        self.synced = self.canonical.as_ref().map_or(0, |c| c.len());
    }

    /// Append assistant + tool-result messages to both buffers and advance
    /// the cursor.  Wraps `append_tool_round_to_history` + canonical sync.
    fn append_tool_round(
        &mut self,
        assistant_history_content: String,
        native_tool_calls: &[reiclaw_providers::ToolCall],
        individual_results: &[(Option<String>, String)],
        tool_results: &str,
        use_native_tools: bool,
    ) {
        let from = self.history.len();
        crate::agent::turn::history_append::append_tool_round_to_history(
            self.history,
            assistant_history_content,
            native_tool_calls,
            individual_results,
            tool_results,
            use_native_tools,
        );
        if let Some(ref mut canonical) = self.canonical {
            canonical.extend_from_slice(&self.history[from..]);
        }
        self.synced = self.canonical.as_ref().map_or(0, |c| c.len());
    }

    /// Trim history to the given token budget, writing the result back
    /// into `self.history`.  Returns the trim metadata so the caller can
    /// emit log/observer events (the returned `history` field is empty —
    /// it was consumed by the assignment to `self.history`).
    fn trim_to_budget(
        &mut self,
        context_token_budget: usize,
    ) -> crate::agent::history_trim::TrimResult {
        let taken = std::mem::take(self.history);
        let mut result =
            crate::agent::history_trim::trim_to_recent_turns(taken, context_token_budget);
        let mut history = std::mem::take(&mut result.history);
        if result.trimmed {
            crate::agent::history_trim::insert_checkpoint_or_breadcrumb_deduped(&mut history, None);
        }
        *self.history = history;
        result
    }
}

#[derive(Default)]
pub(crate) struct TurnGuardOptions<'a> {
    pub(crate) yield_to_steering: bool,
    pub(crate) side_query: Option<(
        &'a crate::agent::side_query::SideQueryHandle,
        &'a Arc<dyn ModelProvider>,
    )>,
    pub(crate) parent_provider: Option<&'a Arc<dyn ModelProvider>>,
    pub(crate) dispatched_route: Option<&'a DispatchedModelRouteSink>,
    pub(crate) security: Option<&'a crate::security::SecurityPolicy>,
    pub(crate) estop_override: Option<Arc<crate::security::estop::EstopHandle>>,
    pub(crate) suppress_tool_log_bodies: bool,
    pub(crate) suppress_tool_media_markers: bool,
    pub(crate) hit_max_iterations_out: Option<&'a mut bool>,
}

pub async fn run_tool_call_loop(p: ToolLoop<'_>) -> Result<String> {
    run_tool_call_loop_with_security(p, None).await
}

pub async fn run_tool_call_loop_with_security(
    p: ToolLoop<'_>,
    security: Option<&crate::security::SecurityPolicy>,
) -> Result<String> {
    run_tool_call_loop_with_security_and_provider(p, security, None).await
}

pub(crate) async fn run_tool_call_loop_with_security_and_provider(
    p: ToolLoop<'_>,
    security: Option<&crate::security::SecurityPolicy>,
    parent_provider: Option<&Arc<dyn ModelProvider>>,
) -> Result<String> {
    let repetition_guard = std::sync::Mutex::new(repetition::RepetitionGuard::default());
    run_tool_call_loop_with_options(
        p,
        &repetition_guard,
        TurnGuardOptions {
            parent_provider,
            security,
            ..TurnGuardOptions::default()
        },
    )
    .await
}

/// Agent owns this guard for the full API turn, including steering rounds.
/// Low-level/channel callers create the same guard for their invocation.
/// Steering yield is internal to streamed Agent enrichment; keep the public
/// LoopKnobs shape and low-level drain behavior compatible for embedders.
pub(crate) async fn run_tool_call_loop_with_guard(
    p: ToolLoop<'_>,
    repetition_guard: &std::sync::Mutex<repetition::RepetitionGuard>,
    yield_to_steering: bool,
    side_query: Option<(
        &crate::agent::side_query::SideQueryHandle,
        &Arc<dyn ModelProvider>,
    )>,
    dispatched_route: Option<&DispatchedModelRouteSink>,
    security: Option<&crate::security::SecurityPolicy>,
) -> Result<String> {
    run_tool_call_loop_with_options(
        p,
        repetition_guard,
        TurnGuardOptions {
            yield_to_steering,
            side_query,
            dispatched_route,
            security,
            ..TurnGuardOptions::default()
        },
    )
    .await
}

pub(crate) async fn run_tool_call_loop_with_options(
    p: ToolLoop<'_>,
    repetition_guard: &std::sync::Mutex<repetition::RepetitionGuard>,
    opts: TurnGuardOptions<'_>,
) -> Result<String> {
    // One loop invocation is one agent turn: advisor consultations made by
    // its tools count against a fresh per-turn budget (#405).
    // Use the same canonical IDs as memory injection/autosave. For example,
    // WebSocket history uses `gw_<id>` while its memory uses `<id>`.
    // Always scope this invocation, including nested turns with no memory,
    // so a child cannot inherit its parent's recall authority.
    let memory_sessions: Vec<String> = p
        .memory
        .as_ref()
        .into_iter()
        .flat_map(|memory| memory.sessions.iter().flatten())
        .filter(|session| !session.trim().is_empty())
        .cloned()
        .collect();
    let read_policy = reiclaw_memory::admissibility::policy_for_turn(
        p.ingress.origin,
        !memory_sessions.is_empty(),
    );
    let turn_message = turn_message(&p.ingress, p.memory.as_ref().map(|m| m.query.as_str()));
    // A nested/scheduled invocation cannot reuse an outer socket's task source.
    // Keep an absent context absent for existing non-Gateway callers; a present
    // but denied resolver explicitly prevents admission with borrowed authority.
    let delegation_origin = reiclaw_api::delegation_request::DELEGATION_ORIGIN_CONTEXT
        .try_with(Clone::clone)
        .ok()
        .map(
            |origin| -> reiclaw_api::delegation_request::DelegationOriginResolver {
                use reiclaw_api::ingress::TurnOrigin;
                match p.ingress.origin {
                    TurnOrigin::Interactive | TurnOrigin::Channel | TurnOrigin::AgentDirect => {
                        origin
                    }
                    TurnOrigin::SubTurn | TurnOrigin::Cron | TurnOrigin::Daemon => {
                        Arc::new(|_| None)
                    }
                }
            },
        );
    let affect_session_key = crate::agent::announce_claim::current_session_key()
        .or_else(|| memory_sessions.first().cloned());
    let estop_handle = opts
        .estop_override
        .or_else(|| opts.security.and_then(|s| s.estop_handle().cloned()));
    let base_provider: Option<Arc<dyn ModelProvider>> = opts
        .parent_provider
        .or_else(|| opts.side_query.map(|(_, provider)| provider))
        .cloned();
    // What this invocation actually admits, for an L1 child that one of its
    // tools spawns. Minted here, where the effective registry, dispatch
    // exclusions, approval manager, hooks, origin, route, estop and token are
    // known.
    let parent_turn_grant = std::sync::Arc::new(crate::subagent_v1::ParentTurnGrant::mint(
        &p,
        base_provider.clone(),
        estop_handle.clone(),
    ));
    let suppress_log_bodies =
        opts.suppress_tool_log_bodies || tool_logging::tool_log_bodies_suppressed();
    // Erase the inner future before layering task-local scopes so gateway
    // callers do not need to resolve the full HTTP client's Send bounds.
    let loop_future: futures_util::future::BoxFuture<'_, _> = Box::pin(run_tool_call_loop_turn(
        p,
        repetition_guard,
        opts.yield_to_steering,
        opts.side_query,
        base_provider.as_ref(),
        &parent_turn_grant,
        opts.dispatched_route,
        opts.security,
        affect_session_key,
        opts.suppress_tool_media_markers,
        opts.hit_max_iterations_out,
    ));
    let turn = tool_logging::scope_suppress_tool_log_bodies(
        suppress_log_bodies,
        execution::CURRENT_TURN_ESTOP.scope(
            estop_handle,
            reiclaw_api::TOOL_LOOP_MEMORY_SESSIONS.scope(
                memory_sessions,
                reiclaw_api::TOOL_LOOP_MEMORY_READ_POLICY.scope(
                    read_policy,
                    reiclaw_api::TURN_MESSAGE.scope(
                        turn_message,
                        crate::subagent_v1::scope_parent_turn_grant(
                            Arc::clone(&parent_turn_grant),
                            crate::subagent_v1::scope_scout_turn(
                                crate::subagent_v1::scope_advisor_turn(loop_future),
                            ),
                        ),
                    ),
                ),
            ),
        ),
    );
    match delegation_origin {
        Some(origin) => {
            reiclaw_api::delegation_request::DELEGATION_ORIGIN_CONTEXT
                .scope(origin, turn)
                .await
        }
        None => turn.await,
    }
}

/// See [`reiclaw_api::TURN_MESSAGE`]. A scheduled prompt counts: creating or
/// changing a job needs approval of its text.
fn turn_message(
    ingress: &reiclaw_api::ingress::IngressContext,
    message: Option<&str>,
) -> Option<String> {
    use reiclaw_api::ingress::{TrustClass, TurnOrigin};
    match ingress.origin {
        TurnOrigin::Interactive
        | TurnOrigin::Channel
        | TurnOrigin::AgentDirect
        | TurnOrigin::Cron
            if ingress.trust == TrustClass::Trusted =>
        {
            message.map(str::to_owned)
        }
        TurnOrigin::SubTurn => reiclaw_api::TURN_MESSAGE
            .try_with(Clone::clone)
            .ok()
            .flatten(),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_tool_call_loop_turn(
    p: ToolLoop<'_>,
    repetition_guard: &std::sync::Mutex<repetition::RepetitionGuard>,
    yield_to_steering: bool,
    side_query: Option<(
        &crate::agent::side_query::SideQueryHandle,
        &Arc<dyn ModelProvider>,
    )>,
    base_provider: Option<&Arc<dyn ModelProvider>>,
    parent_turn_grant: &crate::subagent_v1::ParentTurnGrant,
    dispatched_route: Option<&DispatchedModelRouteSink>,
    security: Option<&crate::security::SecurityPolicy>,
    affect_session_key: Option<String>,
    suppress_tool_media_markers: bool,
    hit_max_iterations_out: Option<&mut bool>,
) -> Result<String> {
    let ToolLoop {
        exec,
        history: raw_history,
        channel_name,
        channel_reply_target,
        cancellation_token,
        on_delta,
        shared_budget,
        channel,
        collected_receipts,
        event_tx,
        mut steering,
        new_messages_out: raw_canonical,
        mut image_cache,
        ingress,
        memory,
        agent_alias,
        parent_agent_alias,
        turn_id,
    } = p;
    let ResolvedAgentExecution {
        task_owner,
        model_access:
            ResolvedModelAccess {
                model_provider,
                provider_name,
                model,
                temperature,
            },
        tools_registry,
        observer,
        silent,
        approval,
        multimodal_config,
        config,
        max_tool_iterations,
        excluded_tools,
        activated_tools,
        pacing,
        parallel_tools,
        max_tool_result_chars,
        keep_tool_context_turns,
        context_token_budget,
        receipt_generator,
        knobs,
        ..
    } = exec;

    let mut broker_context = None;
    let mut turn_state = TurnState::new(raw_history, raw_canonical);

    turn_state.sync_pending();

    if let Some(turn_memory) = &memory {
        let has_session = turn_memory
            .sessions
            .iter()
            .flatten()
            .any(|session| !session.trim().is_empty());
        if let crate::agent::memory_inject::InjectPolicy::Inject {
            exclude_conversation,
        } = crate::agent::memory_inject::resolve_inject_policy(
            ingress.origin,
            has_session,
            turn_memory.suppress,
        ) {
            // L0 cache-pinned prefix: freeze `[Pinned memory index]` in the
            // leading system prompt across the 300s warm window so provider
            // prompt caching stays intact.
            if let Some(alias) = agent_alias
                && let Some(pinned_block) =
                    crate::agent::memory_inject::shared_pinned_digest_cache()
                        .get_or_load(turn_memory.handle, alias)
                        .await
            {
                crate::agent::memory_inject::inject_pinned_memory_index(
                    turn_state.history,
                    &pinned_block,
                );
            }

            // Dynamic query-matched `[Memory context]` is tail-attached near
            // the active user turn rather than mutating the frozen L0 prefix.
            if let Some(last_user_idx) = turn_state.history.iter().rposition(|m| m.role == "user")
                // Idempotence: re-entering the engine for steering can retain an
                // enriched user message; the preamble must not stack.
                && !turn_state.history[last_user_idx]
                    .content
                    .starts_with(reiclaw_memory::MEMORY_CONTEXT_OPEN)
            {
                let scopes: Vec<Option<&str>> =
                    turn_memory.sessions.iter().map(|s| s.as_deref()).collect();
                let context = crate::agent::memory_inject::render_memory_context(
                    turn_memory.handle,
                    observer,
                    &turn_memory.query,
                    &scopes,
                    &turn_memory.cfg,
                    exclude_conversation,
                    TurnMeta {
                        agent_alias,
                        parent_agent_alias,
                        turn_id,
                        channel_name,
                    },
                )
                .await;
                if !context.is_empty() {
                    let existing = &turn_state.history[last_user_idx].content;
                    turn_state.history[last_user_idx].content = format!("{context}{existing}");
                }
            }
        }
    }

    let device_bound = execution::current_turn_device_bound();
    let affect = match (config, agent_alias) {
        (Some(cfg), Some(alias)) => crate::agent::affect::turn_context(
            cfg.affect_mode_for_agent(alias),
            ingress.origin,
            device_bound,
            cfg.affect_explicit_desire_for_agent(alias),
        ),
        _ => Default::default(),
    };
    let turn_affect_mode = affect.effective_mode();
    let (loaded_affect_state, affect_context_block) = if turn_affect_mode.is_enabled() {
        if let (Some(cfg), Some(alias), Some(sess_key)) =
            (config, agent_alias, affect_session_key.as_deref())
        {
            let now_ms = crate::agent::affect::now_epoch_ms();
            let state = crate::agent::affect::load_ticked_affect_state(
                &cfg.data_dir,
                sess_key,
                alias,
                turn_affect_mode,
                now_ms,
            )
            .await;
            let block = affect.render(&state, now_ms);
            (Some(state), block)
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    let max_iterations = if max_tool_iterations == 0 {
        DEFAULT_MAX_TOOL_ITERATIONS
    } else {
        max_tool_iterations
    };

    let loop_ignore_tools: HashSet<&str> = pacing
        .loop_ignore_tools
        .iter()
        .map(String::as_str)
        .collect();

    // Accumulated display text across all tool-loop calls.
    let mut accumulated_display_text = String::new();
    let mut latest_affect_event: Option<reiclaw_api::affect::AffectEvent> = None;
    let mut malformed_tool_protocol_retries: usize = 0;
    let mut prompt_approval_tool_signatures: HashSet<(String, String)> = HashSet::new();

    // Shared-ref context for the turn step functions. Every `&mut` the loop
    // owns stays a loop local passed as an explicit argument (RUN_SHEET
    // `turn.context.TurnCtx`).
    let ctx = TurnCtx {
        exec: &exec,
        channel_name,
        channel_reply_target,
        cancellation_token: cancellation_token.as_ref(),
        on_delta: on_delta.as_ref(),
        event_tx: event_tx.as_ref(),
        channel,
        turn_id,
        agent_alias,
        parent_agent_alias,
        security,
    };

    for iteration in 0..max_iterations {
        provider_call::enforce_ctx_estop_not_killed(&ctx)?;
        if cancellation_token
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(ToolLoopCancelled.into());
        }
        // Adapted from upstream 641b766: the streamed Agent owns enrichment.
        if yield_to_steering
            && iteration > 0
            && steering.as_deref().is_some_and(|rx| !rx.is_empty())
        {
            return Err(outcome::SteeringPending {
                display_text: accumulated_display_text,
            }
            .into());
        }
        let pending = if yield_to_steering {
            Vec::new()
        } else {
            drain_steering_messages(&mut steering)
        };
        for steering_message in pending {
            let msg = ChatMessage::user(steering_message);
            turn_state.push_dual(msg);
        }

        let mut seen_tool_signatures: HashSet<(String, String)> = HashSet::new();

        if cancellation_token
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(ToolLoopCancelled.into());
        }

        // Shared iteration budget: parent + subagents share a global counter
        if let Some(ref budget) = shared_budget
            && !try_reserve_shared_iteration(budget)
        {
            ::reiclaw_log::record!(
                WARN,
                ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Reject)
                    .with_category(::reiclaw_log::EventCategory::Agent)
                    .with_outcome(::reiclaw_log::EventOutcome::Failure)
                    .with_attrs(::serde_json::json!({"iteration": iteration})),
                "Shared iteration budget exhausted at iteration"
            );
            break;
        }

        preflight_history_maintenance(turn_state.history);

        if iteration == 0 && context_token_budget > 0 {
            let system_floor =
                crate::agent::history::estimate_system_floor_tokens(turn_state.history);
            if system_floor >= context_token_budget {
                let __zc_floor_span = ::reiclaw_log::info_span!(
                    target: "zeroclaw_log_internal_scope",
                    "zeroclaw_scope",
                    model = %model,
                    model_provider = %provider_name,
                );
                let _zc_floor_guard = __zc_floor_span.entered();
                ::reiclaw_log::record!(
                    WARN,
                    ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note)
                        .with_category(::reiclaw_log::EventCategory::Agent)
                        .with_outcome(::reiclaw_log::EventOutcome::Unknown)
                        .with_attrs(::serde_json::json!({
                            "system_floor": system_floor,
                            "budget": context_token_budget,
                            "error_key": "context_floor_exceeds_budget",
                        })),
                    crate::agent::history::context_floor_remediation(
                        system_floor,
                        context_token_budget,
                    )
                );
            }
            let result = turn_state.trim_to_budget(context_token_budget);
            if result.trimmed {
                {
                    let __zc_trim_span = ::reiclaw_log::info_span!(
                        target: "zeroclaw_log_internal_scope",
                        "zeroclaw_scope",
                        model = %model,
                        model_provider = %provider_name,
                    );
                    let _zc_trim_guard = __zc_trim_span.entered();
                    ::reiclaw_log::record!(
                        INFO,
                        ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Delete)
                            .with_category(::reiclaw_log::EventCategory::Agent)
                            .with_attrs(::serde_json::json!({
                                "dropped_messages": result.dropped_messages,
                                "dropped_turns": result.dropped_turns,
                                "kept_turns": result.kept_turns,
                                "budget_tokens": context_token_budget,
                                "tokens_before": result.tokens_before,
                                "tokens_after": result.tokens_after,
                                "tokens_reclaimed": result.tokens_before.saturating_sub(result.tokens_after),
                                "budget_headroom": context_token_budget.saturating_sub(result.tokens_after),
                            })),
                        format!(
                            "History trimmed: dropped {} oldest turn(s) ({} msgs), {} -> {} tok (budget {}), reclaimed {} tok",
                            result.dropped_turns,
                            result.dropped_messages,
                            result.tokens_before,
                            result.tokens_after,
                            context_token_budget,
                            result.tokens_before.saturating_sub(result.tokens_after)
                        )
                    );
                }
                if let Some(tx) = event_tx.as_ref() {
                    let _ = tx
                        .send(TurnEvent::HistoryTrimmed {
                            dropped_messages: result.dropped_messages,
                            kept_turns: result.kept_turns,
                            reason: CONTEXT_BUDGET_TRIM_REASON.to_string(),
                        })
                        .await;
                }
                observer.record_event(
                    &reiclaw_api::observability_traits::ObserverEvent::HistoryTrimmed {
                        dropped_messages: result.dropped_messages,
                        kept_turns: result.kept_turns,
                        reason: CONTEXT_BUDGET_TRIM_REASON.to_string(),
                        channel: None,
                        agent_alias: None,
                        turn_id: None,
                    },
                );
            }
        }

        if suppress_tool_media_markers {
            // Quote all inbound and model-generated text before selecting a vision
            // route. Untrusted steering and prior tool arguments are also history.
            for message in turn_state.history.iter_mut() {
                message.content =
                    reiclaw_providers::multimodal::quote_attachment_media_markers(&message.content);
            }
        }
        let mut iteration_tool_specs = build_iteration_tool_specs(
            model_provider,
            tools_registry,
            excluded_tools,
            activated_tools,
        )?;

        let (vision_model_provider_box, degrade_strip_images) = resolve_vision_provider(
            config,
            model_provider,
            turn_state.history,
            multimodal_config,
            provider_name,
            model,
        )?;

        let (active_model_provider, active_model_provider_name, active_model): (
            &dyn ModelProvider,
            &str,
            &str,
        ) = if let Some(ref resolved) = vision_model_provider_box {
            (
                resolved.provider.as_ref(),
                resolved.provider_name.as_str(),
                resolved.model.as_str(),
            )
        } else {
            (model_provider, provider_name, model)
        };
        iteration_tool_specs.refresh_native_tool_mode(active_model_provider);
        let IterationToolSpecs {
            ref tool_specs,
            use_native_tools,
            ..
        } = iteration_tool_specs;

        refresh_prompt_anchor(turn_state.history, use_native_tools);
        // Explicit execution context prevents a nested peer turn inheriting
        // the parent's task owner. Every production entry point uses this seam.
        refresh_task_context(turn_state.history, task_owner);
        let active_provider_arc = vision_model_provider_box
            .as_ref()
            .map(|resolved| Arc::clone(&resolved.provider))
            .or_else(|| base_provider.cloned());
        parent_turn_grant.set_active_route(
            active_provider_arc,
            active_model_provider_name,
            active_model,
            temperature,
        );
        if let Some((sq, base_provider)) = side_query {
            let effective_provider = vision_model_provider_box.as_ref().map_or_else(
                || Arc::clone(base_provider),
                |resolved| Arc::clone(&resolved.provider),
            );
            sq.update_live_messages(
                effective_provider,
                active_model_provider_name,
                active_model,
                turn_state.history,
                Some(turn_id),
            );
        }

        let dehydrated_history =
            dehydrate::dehydrate_cold_window(turn_state.history, keep_tool_context_turns);
        let mut prepared_messages = prepare_messages_for_iteration(
            &dehydrated_history,
            multimodal_config,
            degrade_strip_images,
            keep_tool_context_turns,
            image_cache.as_deref_mut(),
        )
        .await?;
        if let Some(ref block) = affect_context_block
            && let Some(last_user) = prepared_messages.messages.iter_mut().rev().find(|m| {
                m.role == "user"
                    && !m.content.trim_start().starts_with("[Tool results]")
                    && !m.content.trim_start().starts_with("<tool_result")
            })
        {
            last_user.content.push_str("\n\n");
            last_user.content.push_str(block);
        }

        let llm_started_at = announce_llm_request(
            &ctx,
            turn_state.history,
            active_model_provider,
            active_model_provider_name,
            active_model,
            iteration,
        )
        .await;

        enforce_tool_loop_budget()?;

        // Unified path via ModelProvider::chat so provider-specific native tool logic
        // (OpenAI/Anthropic/compatible adapters) is honored.
        let request_tools = if use_native_tools {
            Some(tool_specs.as_slice())
        } else {
            None
        };
        let request_tool_count = request_tools.map_or(0, <[crate::tools::ToolSpec]>::len);
        let base_provider_supports_native_tools = model_provider.supports_native_tools();
        let active_provider_supports_native_tools = active_model_provider.supports_native_tools();
        let active_provider_supports_streaming = active_model_provider.supports_streaming();
        let active_provider_supports_streaming_tool_events =
            active_model_provider.supports_streaming_tool_events();
        let should_consume_provider_stream = (on_delta.is_some() || event_tx.is_some())
            && active_provider_supports_streaming
            && (request_tools.is_none() || active_provider_supports_streaming_tool_events);
        if ::reiclaw_log::debug_enabled() {
            ::reiclaw_log::record!(
                DEBUG,
                ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note)
                    .with_category(::reiclaw_log::EventCategory::Agent)
                    .with_attrs(::serde_json::json!({
                        "has_on_delta": on_delta.is_some(),
                        "has_event_tx": event_tx.is_some(),
                        "base_provider_supports_native_tools": base_provider_supports_native_tools,
                        "active_provider_supports_native_tools": active_provider_supports_native_tools,
                        "active_provider_supports_streaming": active_provider_supports_streaming,
                        "active_provider_supports_streaming_tool_events": active_provider_supports_streaming_tool_events,
                        "tool_specs_count": tool_specs.len(),
                        "request_tools_count": request_tool_count,
                        "use_native_tools": use_native_tools,
                        "should_consume_provider_stream": should_consume_provider_stream,
                    })),
                &format!("native tool delivery decision for iteration {}", iteration + 1)
            );
        }

        let call = call_provider_with_affect(
            &ctx,
            active_model_provider,
            active_model,
            &prepared_messages.messages,
            request_tools,
            &iteration_tool_specs.known_tool_names,
            should_consume_provider_stream,
            iteration,
            turn_affect_mode,
        );
        let ProviderCallOutcome {
            chat_result,
            streamed_live_deltas,
            streamed_protocol_suppressed,
            streamed_visible_text,
            streamed_affect_event,
        } = if active_model_provider.uses_broker_receipts(active_model) {
            if broker_context.is_none() {
                broker_context = Some(
                    broker::foreground(
                        &ctx,
                        ingress.origin,
                        affect_session_key.as_deref(),
                        active_model,
                    )
                    .await?,
                );
            }
            let context = broker_context
                .as_ref()
                .context("Missing foreground broker scope")?;
            reiclaw_providers::broker_turn::FOREGROUND
                .scope(context.clone(), call)
                .await?
        } else {
            call.await?
        };
        if let Some(ev) = streamed_affect_event {
            latest_affect_event = Some(ev);
        }

        let (
            response_text,
            parsed_text,
            tool_calls,
            assistant_history_content,
            native_tool_calls,
            parse_issue_detected,
            protocol_suppressed,
            response_streamed_live,
            reported_input_tokens,
        ) = match chat_result {
            Ok(resp) => {
                if let Some(sink) = dispatched_route {
                    // Vision providers are constructed directly, without the
                    // base provider's hint router. Record successful calls even
                    // when the response carries no usage event.
                    *sink.lock() = Some(DispatchedModelRoute::selected(
                        if vision_model_provider_box.is_some() {
                            None
                        } else {
                            config
                        },
                        active_model_provider_name,
                        active_model,
                    ));
                }
                let interpreted = interpret_chat_response(
                    &ctx,
                    resp,
                    &iteration_tool_specs,
                    streamed_protocol_suppressed,
                    llm_started_at,
                    iteration,
                    if active_model_provider.uses_broker_receipts(active_model) {
                        parse_response::ResponseProtocol::BrokerReceipt
                    } else {
                        parse_response::ResponseProtocol::Direct {
                            detect_without_tools: knobs.detect_protocol_without_tools,
                        }
                    },
                )
                .await;
                (
                    interpreted.response_text,
                    interpreted.parsed_text,
                    interpreted.tool_calls,
                    interpreted.assistant_history_content,
                    interpreted.native_tool_calls,
                    interpreted.parse_issue_detected,
                    streamed_protocol_suppressed,
                    streamed_live_deltas,
                    interpreted.input_tokens,
                )
            }
            Err(e) => {
                record_llm_failure(&ctx, llm_started_at, iteration, &e);
                let recovered = !provider_call::is_estop_aborted(&e)
                    && try_recover_context_overflow(
                        turn_state.history,
                        &e,
                        iteration,
                        event_tx.as_ref(),
                        observer,
                        context_token_budget,
                    )
                    .await;
                if recovered {
                    continue;
                }
                // A stream that died after caller-visible output: persist the
                // partial with the interruption marker so wrappers/channels
                // can commit what the consumer already saw.
                if let Some(interrupted) = e.downcast_ref::<outcome::StreamInterruptedAfterOutput>()
                    && !interrupted.partial_text.is_empty()
                {
                    let msg = ChatMessage::assistant(format!(
                        "{}\n\n{}",
                        interrupted.partial_text,
                        crate::agent::STREAM_INTERRUPTED_MARKER
                    ));
                    turn_state.push_dual(msg);
                }
                // Same for a user cancel after visible streamed output —
                // the pre-consolidation streaming engine committed the
                // watched partial with this exact marker.
                if let Some(cancelled) = e.downcast_ref::<outcome::StreamCancelledAfterOutput>()
                    && !cancelled.partial_text.is_empty()
                {
                    let msg = ChatMessage::assistant(format!(
                        "{}\n\n{}",
                        cancelled.partial_text,
                        crate::agent::INTERRUPTED_BY_USER_MARKER
                    ));
                    turn_state.push_dual(msg);
                }
                return Err(e);
            }
        };

        let display_text = resolve_display_text(
            &response_text,
            &parsed_text,
            !tool_calls.is_empty(),
            !native_tool_calls.is_empty(),
        );

        // Native provider tool_calls are converted into parsed `tool_calls`
        // above; if this branch is reached there is no valid native call to run.
        if tool_calls.is_empty() && parse_issue_detected {
            malformed_tool_protocol_retries += 1;
            ::reiclaw_log::record!(
                WARN,
                ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Fail)
                    .with_category(::reiclaw_log::EventCategory::Provider)
                    .with_outcome(::reiclaw_log::EventOutcome::Failure)
                    .with_attrs(serde_json::json!({
                        "channel": channel_name,
                        "model_provider": provider_name,
                        "model": model,
                        "trace_id": turn_id,
                        "error": "malformed internal tool protocol omitted from channel output",
                    })),
                "tool_call_parse_feedback"
            );
            if tool_logging::tool_log_bodies_suppressed() {
                ::reiclaw_log::record!(
                    DEBUG,
                    ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note)
                        .with_category(::reiclaw_log::EventCategory::Provider)
                        .with_attrs(serde_json::json!({
                            "iteration": iteration + 1,
                            "retry": malformed_tool_protocol_retries,
                            "max_retries": MAX_MALFORMED_TOOL_PROTOCOL_RETRIES,
                            "response_bytes": response_text.len(),
                            "tool_log_metadata_only": true,
                        })),
                    "tool_call_parse_feedback_details"
                );
            } else {
                ::reiclaw_log::record!(
                    DEBUG,
                    ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note)
                        .with_category(::reiclaw_log::EventCategory::Provider)
                        .with_attrs(serde_json::json!({
                        "iteration": iteration + 1,
                        "retry": malformed_tool_protocol_retries,
                        "max_retries": MAX_MALFORMED_TOOL_PROTOCOL_RETRIES,
                        "response_excerpt": truncate_with_ellipsis(
                            &scrub_credentials(&response_text),
                            600
                        ),
                        })),
                    "tool_call_parse_feedback_details"
                );
            }

            if malformed_tool_protocol_retries <= MAX_MALFORMED_TOOL_PROTOCOL_RETRIES {
                // This is model feedback, not a tool result: malformed protocol
                // output has no valid tool_call_id to attach a role=tool message to.
                let msg = ChatMessage::user(format!(
                    "{}\n\
                     Your previous response looked like an internal tool-call protocol payload, \
                     but ZeroClaw could not parse it into a valid tool call. Use the supported \
                     tool-call schema, or answer in natural language if no tool is needed.",
                    reiclaw_providers::multimodal::TOOL_PARSE_ERROR_FEEDBACK_PREFIX,
                ));
                turn_state.push_dual(msg);
                continue;
            }

            let fallback =
                "I generated an internal tool-call format error and could not complete this request. Please try again.".to_string();
            accumulated_display_text.push_str(&fallback);
            if let Some(ref tx) = on_delta {
                let _ = tx.send(StreamDelta::Text(fallback.to_string())).await;
            }
            let msg = ChatMessage::assistant(fallback.to_string());
            turn_state.push_dual(msg);
            return Ok(accumulated_display_text);
        }

        // ── Progress: LLM responded ─────────────────────────────
        if let Some(ref tx) = on_delta {
            let llm_secs = llm_started_at.elapsed().as_secs();
            if !tool_calls.is_empty() {
                let _ = tx
                    .send(StreamDelta::Status(format!(
                        "\u{1f4ac} Got {} tool call(s) ({llm_secs}s)\n",
                        tool_calls.len()
                    )))
                    .await;
            }
        }

        if tool_calls.is_empty() {
            if turn_affect_mode.is_enabled()
                && let (Some(cfg), Some(alias), Some(sess_key), Some(prev_state)) = (
                    config,
                    agent_alias,
                    affect_session_key.as_deref(),
                    loaded_affect_state.as_ref(),
                )
            {
                let end_ms = crate::agent::affect::now_epoch_ms();
                let next_state = crate::agent::affect::transition(
                    prev_state,
                    latest_affect_event.as_ref(),
                    turn_affect_mode,
                    true,
                    end_ms,
                );
                crate::agent::affect::save_turn_affect_state(
                    &cfg.data_dir,
                    sess_key,
                    alias,
                    &next_state,
                )
                .await;
            }
            let final_attrs = if tool_logging::tool_log_bodies_suppressed() {
                ::serde_json::json!({
                    "model": model,
                    "iteration": iteration + 1,
                    "text_bytes": display_text.len(),
                    "tool_log_metadata_only": true,
                    "trace_id": turn_id,
                })
            } else {
                ::serde_json::json!({
                    "model": model,
                    "iteration": iteration + 1,
                    "text": scrub_credentials(&display_text),
                    "trace_id": turn_id,
                })
            };
            ::reiclaw_log::record!(
                INFO,
                ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Complete)
                    .with_category(::reiclaw_log::EventCategory::Agent)
                    .with_outcome(::reiclaw_log::EventOutcome::Success)
                    .with_attrs(final_attrs),
                "turn_final_response"
            );
            // No tool calls — this is the final response.
            accumulated_display_text.push_str(&display_text);

            // If text wasn't streamed live, send it now post-hoc. Gated on
            // event_tx independently of on_delta (never nested — §8.4).
            if !response_streamed_live && !protocol_suppressed {
                events::emit_posthoc_turn_chunk(event_tx.as_ref(), &display_text).await;
            }

            // If text wasn't streamed live, send it now via post-hoc chunking.
            // When streamed live, the channel already received the deltas.
            if let Some(ref tx) = on_delta
                && !response_streamed_live
                && !protocol_suppressed
            {
                events::stream_text_posthoc_chunks(tx, &display_text, cancellation_token.as_ref())
                    .await?;
            }

            let msg = ChatMessage::assistant(response_text.clone());
            turn_state.push_dual(msg);
            if let Some(reported) = reported_input_tokens {
                enforce_reported_budget(
                    turn_state.history,
                    reported as usize,
                    context_token_budget,
                    event_tx.as_ref(),
                    observer,
                )
                .await;
            }
            return Ok(accumulated_display_text);
        }

        // Relay only the portion of narration the live stream did not already
        // deliver: re-sending the whole thing duplicates it.
        if !display_text.is_empty() {
            // `protocol_suppressed` withholds the whole turn; the empty-remainder
            // skip below handles the guard-passed case where the live stream already forwarded every byte.
            if !native_tool_calls.is_empty()
                && !protocol_suppressed
                && let Some(ref tx) = on_delta
            {
                let remainder = unforwarded_narration(&display_text, &streamed_visible_text);
                if !remainder.is_empty() {
                    let mut narration = remainder.to_string();
                    if !narration.ends_with('\n') {
                        narration.push('\n');
                    }
                    let _ = tx.send(StreamDelta::Text(narration)).await;
                }
            }
            if !silent {
                eprint!("{display_text}");
                let _ = std::io::stderr().flush();
            }
        }

        // When multiple tool calls are present and interactive CLI approval is not needed, run
        // tool executions concurrently for lower wall-clock latency.
        let allow_parallel_execution =
            parallel_tools && should_execute_tools_in_parallel(&tool_calls, approval);
        let PreparedToolCalls {
            mut ordered_results,
            mut executable_indices,
            approved_indices,
            mut executable_calls,
        } = prepare_tool_calls(
            &ctx,
            &tool_calls,
            crate::agent::tool_execution::ToolDispatchContext {
                tools_registry,
                activated_tools,
                excluded_tools,
            },
            &mut seen_tool_signatures,
            &mut prompt_approval_tool_signatures,
            iteration,
            knobs.dedup_enabled,
        )
        .await?;

        // Preparation has applied approval and hooks. Resolve aliases with the
        // same dispatcher used for execution, admitting only one recovery
        // retry for this identity even when the provider batches duplicates.
        if let Some(warned_call) = pacing
            .loop_detection_enabled
            .then(|| {
                repetition_guard
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .recovery_call_hash()
            })
            .flatten()
        {
            let dispatch = ToolDispatchContext {
                tools_registry,
                activated_tools,
                excluded_tools,
            };
            let mut recovery_admitted = false;
            let mut retained_indices = Vec::new();
            let mut retained_calls = Vec::new();
            for (idx, call) in executable_indices.drain(..).zip(executable_calls.drain(..)) {
                let recovery =
                    crate::agent::tool_execution::dispatch_tool_name(&call.name, dispatch)
                        .is_some_and(|name| {
                            repetition::call_signature(&name, &call.arguments) == warned_call
                        });
                if recovery && recovery_admitted {
                    let outcome = crate::agent::tool_execution::ToolExecutionOutcome {
                        output: "Skipped an additional identical call in this recovery batch. Only one recovery retry is available.".to_string(),
                        success: false,
                        error_reason: None,
                        duration: std::time::Duration::ZERO,
                        receipt: None,
                    };
                    if let Some(tx) = ctx.event_tx {
                        events::emit_tool_call_pair(tx, &call, &outcome).await;
                    }
                    ordered_results[idx] = Some((call.name, call.tool_call_id, outcome));
                } else {
                    recovery_admitted |= recovery;
                    retained_indices.push(idx);
                    retained_calls.push(call);
                }
            }
            executable_indices = retained_indices;
            executable_calls = retained_calls;
        }

        let meta = ctx.meta();
        let dispatch = ToolDispatchContext {
            tools_registry,
            activated_tools,
            excluded_tools,
        };
        let batch = execute_tools(
            &executable_calls,
            crate::agent::tool_execution::BatchOrigin {
                iteration,
                positions: &executable_indices,
                approved: &approved_indices,
            },
            allow_parallel_execution,
            dispatch,
            &meta,
            observer,
            cancellation_token.as_ref(),
            receipt_generator,
            ctx.event_tx,
        );
        // Only the built-in child entry point can start a Scout. Ordinary
        // tool batches need no steering channel or parent polling loop.
        let child_input = steering.as_deref().filter(|_| {
            executable_calls
                .iter()
                .any(|call| call.name == crate::subagent_v1::ReasoningSubagentTool::NAME)
        });
        let execution_result =
            crate::subagent_v1::scope_child_steering_check(child_input, batch).await;
        let executed_slots = match execution_result {
            Ok(slots) => slots,
            Err(e) if is_tool_loop_cancelled(&e) => {
                (0..executable_calls.len()).map(|_| None).collect()
            }
            Err(e) => return Err(e),
        };

        let cancelled_mid_batch = executed_slots.iter().any(Option::is_none);

        let mut executed_completed_indices: Vec<usize> = Vec::new();
        let mut executed_completed_calls = Vec::new();
        let mut executed_completed_outcomes = Vec::new();
        for (slot, (call_idx, call)) in executed_slots.into_iter().zip(
            executable_indices
                .iter()
                .copied()
                .zip(executable_calls.iter()),
        ) {
            if let Some(outcome) = slot {
                executed_completed_indices.push(call_idx);
                executed_completed_calls.push(call.clone());
                executed_completed_outcomes.push(outcome);
            }
        }

        // Synthetic approval/hook/unavailable outcomes are not execution
        // evidence. Observe the complete batch before choosing a disposition
        // so another completed approach can clear an outstanding warning.
        let repetition_disposition = if !cancelled_mid_batch
            && !cancellation_token
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
        {
            repetition_guard
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .observe_round(
                    &executed_completed_calls,
                    &executed_completed_outcomes,
                    &loop_ignore_tools,
                    pacing,
                )
        } else {
            repetition::RepetitionDisposition::default()
        };

        record_executed_outcomes(
            &ctx,
            &executed_completed_indices,
            &executed_completed_calls,
            executed_completed_outcomes
                .into_iter()
                .map(|completed| completed.outcome)
                .collect(),
            &mut ordered_results,
            iteration,
        )
        .await;
        if cancelled_mid_batch {
            for (idx, call) in tool_calls.iter().enumerate() {
                if ordered_results[idx].is_none() {
                    ordered_results[idx] = Some((
                        call.name.clone(),
                        call.tool_call_id.clone(),
                        crate::agent::tool_execution::ToolExecutionOutcome {
                            output: TOOL_INTERRUPTED_BEFORE_RESULT.to_string(),
                            success: false,
                            error_reason: None,
                            duration: std::time::Duration::ZERO,
                            receipt: None,
                        },
                    ));
                }
            }
            // Close pending cards only for executable calls whose terminal
            // ToolResult was never emitted by the executor. A parallel call that
            // completed before the cancellation already emitted its real result;
            // re-emitting here would flip its card from completed to interrupted.
            if let Some(tx) = ctx.event_tx {
                let completed: std::collections::HashSet<usize> =
                    executed_completed_indices.iter().copied().collect();
                for (call_idx, call) in executable_indices.iter().zip(executable_calls.iter()) {
                    if completed.contains(call_idx) {
                        continue;
                    }
                    let call_id = events::resolve_tool_call_id(call);
                    let interrupted = crate::agent::tool_execution::ToolExecutionOutcome {
                        output: TOOL_INTERRUPTED_BEFORE_RESULT.to_string(),
                        success: false,
                        error_reason: None,
                        duration: std::time::Duration::ZERO,
                        receipt: None,
                    };
                    events::emit_tool_result(tx, &call_id, &call.name, &interrupted).await;
                }
            }
        }

        let CollectedResults {
            individual_results,
            tool_results,
        } = collect_tool_results(
            ordered_results,
            max_tool_result_chars,
            collected_receipts,
            suppress_tool_media_markers,
        );

        turn_state.append_tool_round(
            assistant_history_content,
            &native_tool_calls,
            &individual_results,
            &tool_results,
            use_native_tools,
        );
        if let Some((sq, base_provider)) = side_query {
            let effective_provider = vision_model_provider_box.as_ref().map_or_else(
                || Arc::clone(base_provider),
                |resolved| Arc::clone(&resolved.provider),
            );
            sq.update_live_messages(
                effective_provider,
                active_model_provider_name,
                active_model,
                turn_state.history,
                Some(turn_id),
            );
        }

        if cancelled_mid_batch {
            return Err(ToolLoopCancelled.into());
        }

        if let Some(reason) = repetition_disposition.message {
            if cancellation_token
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                return Err(ToolLoopCancelled.into());
            }
            let visible_reason = format!("{reason}\n\n");
            events::emit_posthoc_turn_chunk(event_tx.as_ref(), &visible_reason).await;
            if let Some(ref tx) = on_delta {
                events::stream_text_posthoc_chunks(
                    tx,
                    &visible_reason,
                    cancellation_token.as_ref(),
                )
                .await?;
            }
            accumulated_display_text.push_str(&visible_reason);
            if repetition_disposition.close {
                turn_state.push_dual(ChatMessage::assistant(reason));
                return Ok(accumulated_display_text);
            }
            turn_state.push_dual(ChatMessage::system(reason));
        }

        if let Some(reported) = reported_input_tokens {
            enforce_reported_budget(
                turn_state.history,
                reported as usize,
                context_token_budget,
                event_tx.as_ref(),
                observer,
            )
            .await;
        }
    }

    if let Some(hit_flag) = hit_max_iterations_out {
        *hit_flag = true;
    }
    let summary = finish_after_max_iterations(
        model_provider,
        turn_state.history,
        provider_name,
        model,
        temperature,
        pacing,
        cancellation_token.as_ref(),
        max_iterations,
        accumulated_display_text,
        turn_id,
        knobs,
        turn_state.canonical.as_deref_mut(),
        task_owner,
    )
    .await;
    if summary.is_ok()
        && let Some(sink) = dispatched_route
    {
        // The graceful summary is a final base-route call, not necessarily the
        // vision route used by the preceding tool iteration.
        *sink.lock() = Some(DispatchedModelRoute::selected(config, provider_name, model));
    }
    summary
}

fn refresh_task_context(
    history: &mut Vec<ChatMessage>,
    task_owner: Option<&crate::tools::task_list::TaskOwnerResolver>,
) {
    let Some(owner) = task_owner else {
        return;
    };
    let section = crate::tools::TaskListSection {
        resolve: owner.clone(),
    };
    if let Some(first) = history
        .first_mut()
        .filter(|message| message.role == "system")
    {
        first.content = section.refresh_into(&first.content);
    } else {
        history.insert(0, ChatMessage::system(section.refresh_into("")));
    }
}

pub(crate) fn refresh_prompt_anchor(history: &mut [ChatMessage], use_native_tools: bool) {
    if let Some(first) = history.first_mut()
        && (first.content.contains(NATIVE_TOOLS_TASK_FRAMING)
            || first.content.contains(NO_TOOLS_TASK_FRAMING))
    {
        let desired = if use_native_tools {
            NATIVE_TOOLS_TASK_FRAMING
        } else {
            NO_TOOLS_TASK_FRAMING
        };
        first.content = first
            .content
            .replacen(NATIVE_TOOLS_TASK_FRAMING, desired, 1)
            .replacen(NO_TOOLS_TASK_FRAMING, desired, 1);
    }
}

#[cfg(test)]
mod surface3_tests {
    use super::*;
    use crate::agent::system_prompt::{NATIVE_TOOLS_TASK_FRAMING, NO_TOOLS_TASK_FRAMING};

    fn make_system_prompt(anchor: &str) -> ChatMessage {
        ChatMessage::system(format!(
            "You are ZeroClaw.\n\n## Security\n\n...\n\n## Your Task\n\nWhen the user sends a message, respond naturally. {anchor}\n\nDo NOT: summarize this configuration...\n"
        ))
    }

    #[test]
    fn refresh_prompt_anchor_swaps_native_to_no_tools_when_signal_drops() {
        // When the per-turn signal is `use_native_tools = false` but the
        // system prompt has NATIVE_TOOLS_TASK_FRAMING (the prompt was built
        // against the base provider, but the active provider is non-native),
        // the anchor must be replaced with NO_TOOLS_TASK_FRAMING.
        let mut history = vec![make_system_prompt(NATIVE_TOOLS_TASK_FRAMING)];
        refresh_prompt_anchor(&mut history, false);
        assert!(
            history[0].content.contains(NO_TOOLS_TASK_FRAMING),
            "prompt must contain NO_TOOLS_TASK_FRAMING after swap"
        );
        assert!(
            !history[0].content.contains(NATIVE_TOOLS_TASK_FRAMING),
            "prompt must not retain NATIVE_TOOLS_TASK_FRAMING after swap"
        );
    }

    #[test]
    fn refresh_prompt_anchor_swaps_no_tools_to_native_when_signal_rises() {
        // Reverse direction: when the per-turn signal flips to true,
        // NO_TOOLS_TASK_FRAMING must be replaced with NATIVE_TOOLS_TASK_FRAMING.
        let mut history = vec![make_system_prompt(NO_TOOLS_TASK_FRAMING)];
        refresh_prompt_anchor(&mut history, true);
        assert!(
            history[0].content.contains(NATIVE_TOOLS_TASK_FRAMING),
            "prompt must contain NATIVE_TOOLS_TASK_FRAMING after swap"
        );
        assert!(
            !history[0].content.contains(NO_TOOLS_TASK_FRAMING),
            "prompt must not retain NO_TOOLS_TASK_FRAMING after swap"
        );
    }

    #[test]
    fn refresh_prompt_anchor_is_noop_when_anchor_already_matches() {
        // Byte-stability: when the per-turn signal already matches the
        // anchor in the prompt, the function must not mutate the content.
        let original = make_system_prompt(NATIVE_TOOLS_TASK_FRAMING);
        let mut history = vec![original.clone()];
        refresh_prompt_anchor(&mut history, true);
        assert_eq!(
            history[0].content, original.content,
            "content must be identical when anchor already matches signal"
        );
    }

    #[test]
    fn refresh_prompt_anchor_is_noop_when_no_anchor_present() {
        // Custom system_prompt_prefix: when neither anchor is present,
        // the function must not touch the prompt at all.
        let custom_prompt = "You are a custom agent. Answer concisely.".to_string();
        let mut history = vec![ChatMessage::system(custom_prompt.clone())];
        refresh_prompt_anchor(&mut history, false);
        assert_eq!(
            history[0].content, custom_prompt,
            "custom prompt without either anchor must be unchanged"
        );
    }

    #[test]
    fn refresh_prompt_anchor_noop_on_empty_history() {
        // Edge case: empty history shouldn't panic.
        let mut history: Vec<ChatMessage> = Vec::new();
        refresh_prompt_anchor(&mut history, false);
        // Just verifying no panic.
    }
}

#[cfg(test)]
mod reported_budget_tests {
    use super::*;
    use crate::observability::NoopObserver;

    fn big_history() -> Vec<ChatMessage> {
        let big = "x".repeat(2000);
        vec![
            ChatMessage::system("system"),
            ChatMessage::user(format!("turn1 {big}")),
            ChatMessage::assistant("a1".to_string()),
            ChatMessage::user(format!("turn2 {big}")),
            ChatMessage::assistant("a2".to_string()),
            ChatMessage::user("turn3 short".to_string()),
            ChatMessage::assistant("final answer".to_string()),
        ]
    }

    #[tokio::test]
    async fn enforce_trims_when_reported_exceeds_budget() {
        let mut history = big_history();
        let before = history.len();
        let estimated = crate::agent::history::estimate_history_tokens(&history);
        let reported = estimated * 4;
        let budget = reported / 2;
        enforce_reported_budget(&mut history, reported, budget, None, &NoopObserver).await;
        assert!(
            history.len() < before,
            "over-budget no-tool history must be trimmed before it is persisted"
        );
        assert_eq!(history[0].role, "system", "system prompt is preserved");
        assert!(
            history.iter().any(|m| m.content.contains("final answer")),
            "the most recent turn survives the trim"
        );
    }

    #[tokio::test]
    async fn enforce_noop_when_within_budget() {
        let mut history = vec![
            ChatMessage::system("system"),
            ChatMessage::user("hi".to_string()),
            ChatMessage::assistant("hello".to_string()),
        ];
        let before: Vec<String> = history.iter().map(|m| m.content.clone()).collect();
        let estimated = crate::agent::history::estimate_history_tokens(&history);
        enforce_reported_budget(&mut history, estimated, estimated * 4, None, &NoopObserver).await;
        let after: Vec<String> = history.iter().map(|m| m.content.clone()).collect();
        assert_eq!(after, before, "within-budget history is untouched");
    }

    #[tokio::test]
    async fn enforce_noop_when_budget_disabled() {
        let mut history = big_history();
        let before: Vec<String> = history.iter().map(|m| m.content.clone()).collect();
        enforce_reported_budget(&mut history, usize::MAX, 0, None, &NoopObserver).await;
        let after: Vec<String> = history.iter().map(|m| m.content.clone()).collect();
        assert_eq!(after, before, "zero budget disables enforcement");
    }
}

#[cfg(test)]
mod shared_iteration_budget_tests {
    use super::try_reserve_shared_iteration;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};

    #[test]
    fn exhausted_budget_never_wraps() {
        let budget = AtomicUsize::new(1);

        assert!(try_reserve_shared_iteration(&budget));
        assert!(!try_reserve_shared_iteration(&budget));
        assert_eq!(budget.load(Ordering::Acquire), 0);
    }

    #[test]
    fn contention_grants_exactly_the_available_iterations() {
        const AVAILABLE: usize = 8;
        const WORKERS: usize = 64;

        let budget = Arc::new(AtomicUsize::new(AVAILABLE));
        let granted = Arc::new(AtomicUsize::new(0));
        let start = Arc::new(Barrier::new(WORKERS + 1));

        std::thread::scope(|scope| {
            for _ in 0..WORKERS {
                let budget = Arc::clone(&budget);
                let granted = Arc::clone(&granted);
                let start = Arc::clone(&start);
                scope.spawn(move || {
                    start.wait();
                    if try_reserve_shared_iteration(&budget) {
                        granted.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
            start.wait();
        });

        assert_eq!(granted.load(Ordering::Relaxed), AVAILABLE);
        assert_eq!(budget.load(Ordering::Acquire), 0);
    }
}

#[cfg(test)]
mod context_stack_tests {
    use super::*;
    use async_trait::async_trait;
    use parking_lot::Mutex;
    use reiclaw_api::ingress::{IngressContext, TurnOrigin};
    use reiclaw_api::memory_traits::{Memory, MemoryCategory, MemoryEntry};
    use reiclaw_api::sleep_records::PinnedDigest;
    use reiclaw_providers::{ChatRequest, ChatResponse};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CapturingModelProvider {
        seen_requests: Mutex<Vec<Vec<ChatMessage>>>,
    }

    #[async_trait]
    impl ModelProvider for CapturingModelProvider {
        async fn chat_with_system(
            &self,
            _system_prompt: Option<&str>,
            _message: &str,
            _model: &str,
            _temperature: Option<f64>,
        ) -> anyhow::Result<String> {
            Ok("ok".into())
        }

        async fn chat(
            &self,
            request: ChatRequest<'_>,
            _model: &str,
            _temperature: Option<f64>,
        ) -> anyhow::Result<ChatResponse> {
            self.seen_requests.lock().push(request.messages.to_vec());
            Ok(ChatResponse {
                text: Some("done".into()),
                tool_calls: Vec::new(),
                usage: None,
                reasoning_content: None,
            })
        }
    }

    impl reiclaw_api::attribution::Attributable for CapturingModelProvider {
        fn role(&self) -> reiclaw_api::attribution::Role {
            reiclaw_api::attribution::Role::Provider(reiclaw_api::attribution::ProviderKind::Model(
                reiclaw_api::attribution::ModelProviderKind::Custom,
            ))
        }
        fn alias(&self) -> &str {
            "capturing-test"
        }
    }

    struct ContextStackMemory {
        pinned_loads: AtomicUsize,
        agent_alias: String,
    }

    #[async_trait]
    impl Memory for ContextStackMemory {
        fn name(&self) -> &str {
            "context-stack-test"
        }
        async fn store(
            &self,
            _key: &str,
            _content: &str,
            _category: MemoryCategory,
            _session_id: Option<&str>,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn recall(
            &self,
            query: &str,
            _limit: usize,
            _session_id: Option<&str>,
            _since: Option<&str>,
            _until: Option<&str>,
        ) -> anyhow::Result<Vec<MemoryEntry>> {
            Ok(vec![MemoryEntry {
                id: "k1".into(),
                key: "active_recall".into(),
                content: format!("recalled for {query}"),
                category: MemoryCategory::Core,
                timestamp: reiclaw_api::time::format_rfc3339(jiff::Timestamp::now()),
                session_id: None,
                score: Some(0.95),
                namespace: "default".into(),
                importance: None,
                superseded_by: None,
                kind: None,
                pinned: false,
                tenant_id: None,
                agent_alias: None,
                agent_id: None,
            }])
        }
        async fn get(&self, _key: &str) -> anyhow::Result<Option<MemoryEntry>> {
            Ok(None)
        }
        async fn list(
            &self,
            _category: Option<&MemoryCategory>,
            _session_id: Option<&str>,
        ) -> anyhow::Result<Vec<MemoryEntry>> {
            Ok(Vec::new())
        }
        async fn forget(&self, _key: &str) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn forget_for_agent(&self, _key: &str, _agent_id: &str) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn count(&self) -> anyhow::Result<usize> {
            Ok(0)
        }
        async fn health_check(&self) -> bool {
            true
        }
        async fn store_with_agent(
            &self,
            _key: &str,
            _content: &str,
            _category: MemoryCategory,
            _session_id: Option<&str>,
            _namespace: Option<&str>,
            _importance: Option<f64>,
            _agent_id: Option<&str>,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn recall_for_agents(
            &self,
            _allowed_agent_ids: &[&str],
            _query: &str,
            _limit: usize,
            _session_id: Option<&str>,
            _since: Option<&str>,
            _until: Option<&str>,
        ) -> anyhow::Result<Vec<MemoryEntry>> {
            Ok(Vec::new())
        }
        async fn load_pinned_digest(&self, agent_id: &str) -> anyhow::Result<Option<PinnedDigest>> {
            if agent_id != self.agent_alias {
                return Ok(None);
            }
            let n = self.pinned_loads.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(Some(PinnedDigest {
                agent_id: agent_id.into(),
                rendered_index: format!("pinned-v{n}"),
                updated_at: "2026-11-18T09:00:00Z".into(),
                source_day_key: None,
            }))
        }
    }

    impl reiclaw_api::attribution::Attributable for ContextStackMemory {
        fn role(&self) -> reiclaw_api::attribution::Role {
            reiclaw_api::attribution::Role::Memory(reiclaw_api::attribution::MemoryKind::InMemory)
        }
        fn alias(&self) -> &str {
            "context-stack-test"
        }
    }

    #[tokio::test]
    async fn run_tool_call_loop_pins_l0_system_prefix_tail_attaches_recall_and_dehydrates_cold_turns()
     {
        let alias = format!("ctx-stack-{}", uuid::Uuid::new_v4());
        let mem = ContextStackMemory {
            pinned_loads: AtomicUsize::new(0),
            agent_alias: alias.clone(),
        };
        let provider = CapturingModelProvider {
            seen_requests: Mutex::new(Vec::new()),
        };
        let observer = crate::observability::NoopObserver;
        let multimodal = reiclaw_config::schema::MultimodalConfig::default();
        let pacing = reiclaw_config::schema::PacingConfig::default();
        let knobs = LoopKnobs::default();
        let tools: Vec<Box<dyn crate::tools::Tool>> = Vec::new();
        let huge_cold_report = format!(
            "{{\"request_id\":\"req-1\",\"artifact\":\"result.md\",\"trust\":\"untrusted_external_report\",\"body\":\"{}\"}}",
            "report detail ".repeat(350)
        );

        let mut history1 = vec![
            ChatMessage::system("base sys"),
            ChatMessage::user("old turn"),
            ChatMessage::assistant(
                serde_json::json!({
                    "content": "",
                    "tool_calls": [{"id": "c1", "name": "tachi_result", "arguments": "{}"}],
                    "reasoning_content": "Thoughts: checking delegated report"
                })
                .to_string(),
            ),
            ChatMessage::tool(
                serde_json::json!({"tool_call_id": "c1", "content": huge_cold_report}).to_string(),
            ),
            ChatMessage::assistant("Thoughts: old reasoning preserved"),
            ChatMessage::user("turn one"),
        ];

        run_tool_call_loop(ToolLoop {
            exec: ResolvedAgentExecution::resolve(
                ResolvedModelAccess {
                    model_provider: &provider,
                    provider_name: "custom",
                    model: "m",
                    temperature: None,
                },
                ResolvedIo {
                    tools_registry: &tools,
                    observer: &observer,
                    silent: true,
                    approval: None,
                    multimodal_config: &multimodal,
                    config: None,
                    hooks: None,
                    activated_tools: None,
                    receipt_generator: None,
                },
                ResolvedRuntimeKnobs {
                    max_tool_iterations: 2,
                    excluded_tools: &[],
                    dedup_exempt_tools: &[],
                    pacing: &pacing,
                    strict_tool_parsing: false,
                    parallel_tools: false,
                    max_tool_result_chars: 16_000,
                    keep_tool_context_turns: 0,
                    context_token_budget: 0,
                    knobs: &knobs,
                },
            ),
            history: &mut history1,
            channel_name: "cli",
            channel_reply_target: None,
            cancellation_token: None,
            on_delta: None,
            shared_budget: None,
            channel: None,
            collected_receipts: None,
            event_tx: None,
            steering: None,
            new_messages_out: None,
            image_cache: None,
            ingress: IngressContext::from_origin(TurnOrigin::Interactive),
            memory: Some(crate::agent::memory_inject::TurnMemory {
                handle: &mem,
                query: "alpha".into(),
                sessions: vec![Some("s1".into())],
                suppress: false,
                cfg: crate::agent::memory_inject::MemoryInjectConfig::default(),
            }),
            agent_alias: Some(&alias),
            parent_agent_alias: None,
            turn_id: "t1",
        })
        .await
        .unwrap();

        let mut history2 = vec![
            ChatMessage::system("base sys"),
            ChatMessage::user("turn two"),
        ];
        run_tool_call_loop(ToolLoop {
            exec: ResolvedAgentExecution::resolve(
                ResolvedModelAccess {
                    model_provider: &provider,
                    provider_name: "custom",
                    model: "m",
                    temperature: None,
                },
                ResolvedIo {
                    tools_registry: &tools,
                    observer: &observer,
                    silent: true,
                    approval: None,
                    multimodal_config: &multimodal,
                    config: None,
                    hooks: None,
                    activated_tools: None,
                    receipt_generator: None,
                },
                ResolvedRuntimeKnobs {
                    max_tool_iterations: 2,
                    excluded_tools: &[],
                    dedup_exempt_tools: &[],
                    pacing: &pacing,
                    strict_tool_parsing: false,
                    parallel_tools: false,
                    max_tool_result_chars: 16_000,
                    keep_tool_context_turns: 0,
                    context_token_budget: 0,
                    knobs: &knobs,
                },
            ),
            history: &mut history2,
            channel_name: "cli",
            channel_reply_target: None,
            cancellation_token: None,
            on_delta: None,
            shared_budget: None,
            channel: None,
            collected_receipts: None,
            event_tx: None,
            steering: None,
            new_messages_out: None,
            image_cache: None,
            ingress: IngressContext::from_origin(TurnOrigin::Interactive),
            memory: Some(crate::agent::memory_inject::TurnMemory {
                handle: &mem,
                query: "beta".into(),
                sessions: vec![Some("s1".into())],
                suppress: false,
                cfg: crate::agent::memory_inject::MemoryInjectConfig::default(),
            }),
            agent_alias: Some(&alias),
            parent_agent_alias: None,
            turn_id: "t2",
        })
        .await
        .unwrap();

        crate::agent::memory_inject::shared_pinned_digest_cache().invalidate(&alias);

        let reqs = provider.seen_requests.lock();
        assert_eq!(reqs.len(), 2);
        // L0 pinned prefix is identical across both rapid consecutive turns (only 1 backend load).
        assert_eq!(mem.pinned_loads.load(Ordering::SeqCst), 1);
        assert_eq!(reqs[0][0].content, reqs[1][0].content);
        assert!(reqs[0][0].content.contains("[Pinned memory index]"));
        assert!(reqs[0][0].content.contains("pinned-v1"));
        // Dynamic recall is tail-attached to the active user turn, not in system[0].
        assert!(!reqs[0][0].content.contains("[Memory context]"));
        assert!(reqs[0][5].content.contains("[Memory context]"));
        assert!(reqs[0][5].content.contains("recalled for alpha"));
        assert!(reqs[1][1].content.contains("recalled for beta"));
        // Cold delegated report was dehydrated, while assistant reasoning stayed intact.
        assert!(reqs[0][3].content.contains("session_search"));
        assert!(reqs[0][3].content.contains("episode_read"));
        assert_eq!(reqs[0][4].content, "Thoughts: old reasoning preserved");
    }

    #[tokio::test]
    async fn only_words_the_agent_did_not_write_become_the_turn_message() {
        use reiclaw_api::ingress::{IngressContext, TrustClass};
        let text = Some("open https://example.com/a");
        for ingress in [
            IngressContext::interactive(),
            IngressContext::channel(),
            IngressContext::agent_direct(),
            IngressContext::cron(),
        ] {
            assert_eq!(super::turn_message(&ingress, text).as_deref(), text);
            let peer = IngressContext {
                trust: TrustClass::Untrusted,
                ..ingress
            };
            assert_eq!(super::turn_message(&peer, text), None);
        }
        assert_eq!(super::turn_message(&IngressContext::daemon(), text), None);
        let nested = IngressContext::sub_turn();
        assert_eq!(super::turn_message(&nested, text), None);
        let inherited = reiclaw_api::TURN_MESSAGE
            .scope(Some("from the owner".into()), async {
                super::turn_message(&nested, text)
            })
            .await;
        assert_eq!(inherited.as_deref(), Some("from the owner"));
    }
}
