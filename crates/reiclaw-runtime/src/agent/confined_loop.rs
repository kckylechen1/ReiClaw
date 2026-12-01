//! Shared loop for Scout and sleep compaction. The caller supplies the entire
//! registry and any approval gate. Security policy supplies emergency stop.

use std::sync::Arc;

use reiclaw_api::ingress::IngressContext;
use reiclaw_providers::{ChatMessage, ModelProvider};
use tokio_util::sync::CancellationToken;

use super::loop_::{
    LoopKnobs, ResolvedAgentExecution, ResolvedIo, ResolvedModelAccess, ResolvedRuntimeKnobs,
    ToolLoop,
};
use super::turn::{TurnGuardOptions, repetition::RepetitionGuard, run_tool_call_loop_with_options};
use crate::approval::ApprovalManager;
use crate::observability::Observer;
use crate::security::SecurityPolicy;
use crate::security::estop::EstopHandle;
use crate::tools::Tool;

/// Inputs of one confined loop invocation.
pub(crate) struct ConfinedLoopSpec<'a> {
    pub provider: &'a dyn ModelProvider,
    pub provider_name: &'a str,
    pub model: &'a str,
    pub temperature: Option<f64>,
    pub agent_alias: Option<&'a str>,
    pub parent_agent_alias: Option<&'a str>,
    /// The complete registry: nothing outside it can dispatch.
    pub tools: &'a [Box<dyn Tool>],
    pub system_prompt: &'a str,
    pub user_prompt: &'a str,
    /// Tool-round ceiling; the shared loop's own default applies when `0`.
    pub max_iterations: usize,
    pub channel_label: &'a str,
    pub turn_id: String,
    pub cancellation_token: Option<CancellationToken>,
    /// Approval policy. `None` is no gate at all: a caller whose registry may
    /// hold an approval-gated tool MUST pass a manager.
    pub approval: Option<&'a ApprovalManager>,
    pub security: Option<&'a SecurityPolicy>,
    /// Emergency stop inherited from the parent turn when applicable.
    pub estop_override: Option<Arc<EstopHandle>>,
    /// Keep only metadata in tool-call and turn logs (ADR-027 §2.5).
    pub suppress_tool_log_bodies: bool,
    /// Skip bare image promotion and quote media markers in tool results.
    pub suppress_tool_media_markers: bool,
    pub observer: &'a dyn Observer,
}

pub(crate) struct ConfinedLoopOutput {
    pub text: String,
    pub history: Vec<ChatMessage>,
    pub hit_max_iterations: bool,
}

/// Run the shared tool loop over exactly `spec.tools`.
pub(crate) async fn run_confined_loop(
    spec: ConfinedLoopSpec<'_>,
) -> anyhow::Result<ConfinedLoopOutput> {
    let ConfinedLoopSpec {
        provider,
        provider_name,
        model,
        temperature,
        agent_alias,
        parent_agent_alias,
        tools,
        system_prompt,
        user_prompt,
        max_iterations,
        channel_label,
        turn_id,
        cancellation_token,
        approval,
        security,
        estop_override,
        suppress_tool_log_bodies,
        suppress_tool_media_markers,
        observer,
    } = spec;
    let pacing = reiclaw_config::schema::PacingConfig::default();
    let multimodal = reiclaw_config::schema::MultimodalConfig::default();
    let knobs = LoopKnobs::default();
    let mut history = vec![
        ChatMessage::system(system_prompt),
        ChatMessage::user(user_prompt),
    ];
    let repetition_guard = std::sync::Mutex::new(RepetitionGuard::default());
    let mut hit_max_iterations = false;
    let text = run_tool_call_loop_with_options(
        ToolLoop {
            exec: ResolvedAgentExecution::resolve(
                ResolvedModelAccess {
                    model_provider: provider,
                    provider_name,
                    model,
                    temperature,
                },
                ResolvedIo {
                    tools_registry: tools,
                    observer,
                    silent: true,
                    approval,
                    multimodal_config: &multimodal,
                    config: None,
                    hooks: None,
                    activated_tools: None,
                    receipt_generator: None,
                },
                ResolvedRuntimeKnobs {
                    max_tool_iterations: max_iterations,
                    excluded_tools: &[],
                    dedup_exempt_tools: &[],
                    pacing: &pacing,
                    strict_tool_parsing: false,
                    parallel_tools: false,
                    max_tool_result_chars: 16_000,
                    keep_tool_context_turns: usize::MAX,
                    context_token_budget: 0,
                    knobs: &knobs,
                },
            ),
            history: &mut history,
            channel_name: channel_label,
            channel_reply_target: None,
            cancellation_token,
            on_delta: None,
            shared_budget: None,
            channel: None,
            collected_receipts: None,
            event_tx: None,
            steering: None,
            new_messages_out: None,
            image_cache: None,
            memory: None,
            ingress: IngressContext::sub_turn(),
            agent_alias,
            parent_agent_alias,
            turn_id: &turn_id,
        },
        &repetition_guard,
        TurnGuardOptions {
            security,
            estop_override,
            suppress_tool_log_bodies,
            suppress_tool_media_markers,
            hit_max_iterations_out: Some(&mut hit_max_iterations),
            ..TurnGuardOptions::default()
        },
    )
    .await?;
    Ok(ConfinedLoopOutput {
        text,
        history,
        hit_max_iterations,
    })
}
