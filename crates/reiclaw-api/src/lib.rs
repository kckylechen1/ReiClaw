//! ZeroClaw API layer — trait definitions and shared types.

pub mod affect;
pub mod agent;
pub mod attribution;
pub mod bridge_intake;
pub mod channel;
pub mod companion;
pub mod config_metadata;
pub mod cost;
pub mod delegation_control;
pub mod delegation_request;
pub mod ingress;
pub mod memory_traits;
pub mod model_provider;
pub mod node;
pub mod node_capability;
pub mod observability_traits;
pub mod plan;
pub mod platform;
pub mod principal;
pub mod review;
pub mod runtime_traits;
pub mod schema;
pub mod session_keys;
pub mod sleep_records;
pub mod subagent_v1;
pub mod tachi_staff;
pub mod time;
pub mod tool;

tokio::task_local! {
    /// Current thread/sender ID for per-sender rate limiting.
    /// Set by the agent loop, read by SecurityPolicy.
    pub static TOOL_LOOP_THREAD_ID: Option<String>;

    /// Override for tool choice mode, set by the agent loop.
    /// Read by model_providers that support native tool calling.
    pub static TOOL_CHOICE_OVERRIDE: Option<String>;

    /// Session key for the currently active session.
    /// Scoped by gateway and channel turns, read by SessionsCurrentTool.
    pub static TOOL_LOOP_SESSION_KEY: Option<String>;

    /// Canonical memory sessions from the active ToolLoop memory input.
    /// Derived for this turn only; transport/history keys are not memory IDs.
    /// Index zero is the canonical Conversation write scope. Channel groups
    /// put the group conversation first and the sender read scope second;
    /// ordered recall deduplication therefore prefers group-local entries.
    /// An empty scope admits only unscoped non-Conversation recall results.
    pub static TOOL_LOOP_MEMORY_SESSIONS: Vec<String>;

    /// Host-origin read policy, replaced on every nested ToolLoop invocation.
    /// Missing policy conservatively excludes Conversation; sessions remain
    /// independently constrained by TOOL_LOOP_MEMORY_SESSIONS.
    pub static TOOL_LOOP_MEMORY_READ_POLICY: crate::memory_traits::MemoryReadPolicy;

    /// The message that started this turn, in words the agent did not write.
    /// A nested turn keeps its parent's; a heartbeat or peer turn has none.
    pub static TURN_MESSAGE: Option<String>;

    /// Native extended thinking parameters, set by the outer orchestration
    /// functions and read by `run_tool_call_loop` when building `ChatRequest`.
    pub static NATIVE_THINKING_OVERRIDE: Option<crate::model_provider::NativeThinkingParams>;

    /// Live emergency-stop network/kill guard checked before every model-provider
    /// attempt (including retries and fallback providers inside `ReliableModelProvider`).
    pub static TOOL_LOOP_ESTOP_HOST_GUARD: Option<EstopHostGuard>;
}

/// Shared callback checking whether outbound model-provider traffic to `host`
/// is permitted under the active emergency-stop policy.
pub type EstopHostGuard = std::sync::Arc<dyn Fn(Option<&str>) -> Result<(), String> + Send + Sync>;

/// Marker substring present in emergency-stop block errors returned across
/// provider streams and `EstopBlockedError`.
pub const ESTOP_ERROR_MARKER: &str = "blocked by security policy: emergency stop";

/// Typed non-retryable error returned when an emergency-stop guard blocks a
/// provider dispatch attempt.
#[derive(Debug, Clone)]
pub struct EstopBlockedError(pub String);

impl std::fmt::Display for EstopBlockedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EstopBlockedError {}

/// Run the task-local emergency-stop host guard (if installed) for `host`.
pub fn check_tool_loop_estop_host(host: Option<&str>) -> Result<(), String> {
    if let Ok(Some(guard)) = TOOL_LOOP_ESTOP_HOST_GUARD.try_with(Clone::clone) {
        guard(host)?;
    }
    Ok(())
}

pub mod policy;

pub mod node_tools;

pub use sleep_records::{
    ActionCandidateStatus, DailyDigest, EpisodeRecord, EpisodeSourceKind, PINNED_DIGEST_MAX_BYTES,
    PinnedDigest, validate_agent_id, validate_non_soul_key, validate_non_soul_namespace,
};
