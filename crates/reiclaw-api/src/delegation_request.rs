//! Local ingress request references for Tachi-controlled delegation.
//!
//! These types describe only whether the body has claimed a request and which
//! canonical dispatch it references. Tachi remains the owner of run state.

use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Host-admitted provenance of the session that originated a delegated task.
/// This is never a model/tool argument. It is immutable once the request is claimed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegationOrigin {
    /// Exact persisted transcript key, not an inferred agent-wide search scope.
    pub session_key: String,
    pub scope: DelegationOriginScope,
}

/// Provenance alone does not authorize reading the owner's facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DelegationOriginScope {
    /// An admitted source (for example a device) with no automatic fact access.
    SourceOnly,
    /// Version-one grant for this session only, subject to live revalidation.
    SessionFacts {
        /// Hash of the paired operator credential, never the bearer token.
        operator_subject: String,
        /// Stable identity pinned by the originating conversation.
        agent_id: String,
        /// Canonical memory ID. History transport keys are not memory IDs.
        memory_session_id: Option<String>,
    },
}

/// Resolve provenance from the authenticated host turn, not from generated text.
/// A present resolver returning `None` means the admitted source is no longer valid.
pub type DelegationOriginResolver = Arc<dyn Fn(&str) -> Option<DelegationOrigin> + Send + Sync>;

/// Recheck whether a previously admitted session still belongs to the paired
/// namespace. This filter never grants access without the active turn's origin.
pub type DelegationSourceFilter = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Other paired subjects explicitly allowed to resume tasks with this socket.
/// Resolve afresh at each use. Never persist these grants in a claim, use them
/// for transcript/memory access, or substitute them for the approval subject.
pub type DelegationTaskPeers = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// A next turn or a research brief needs a private one-shot decision. Field
/// presence selects the stricter policy, including for malformed values.
pub fn is_operator_instruction(name: &str, args: &serde_json::Value) -> bool {
    name == "tachi_start"
        && (args.get("continue_at_revision").is_some() || args.get("research").is_some())
}

tokio::task_local! {
    pub static DELEGATION_ORIGIN_CONTEXT: DelegationOriginResolver;
    pub static DELEGATION_SOURCE_FILTER: DelegationSourceFilter;
    pub static DELEGATION_TASK_PEERS: DelegationTaskPeers;
    /// Installed by the foreground host only. Bind a redeemed one-shot
    /// decision to the exact arguments. This callback never runs a tool.
    pub static CONFIRM_OPERATOR_INSTRUCTION: fn(&serde_json::Value) -> bool;
    static FIRST_START_IS_RESEARCH: std::cell::OnceCell<bool>;
}

/// Bind start admission and one-shot decisions to the same foreground turn.
/// This scope carries no client, route or authority to start a worker.
pub async fn scope_operator_instructions<F: std::future::Future>(
    confirm: fn(&serde_json::Value) -> bool,
    future: F,
) -> F::Output {
    FIRST_START_IS_RESEARCH
        .scope(
            std::cell::OnceCell::new(),
            CONFIRM_OPERATOR_INSTRUCTION.scope(confirm, future),
        )
        .await
}

/// Reserve the kind of start before prompting. A denied brief cannot be retried
/// as an ordinary task. Outside this scope ordinary work keeps its own policy.
pub fn admit_start(args: &serde_json::Value) -> bool {
    let research = args.get("research").is_some();
    FIRST_START_IS_RESEARCH
        .try_with(|first| first.set(research).is_ok() || (!research && first.get() == Some(&false)))
        .unwrap_or(!research)
}

/// A rejected switch to ordinary work can repeat the private question.
pub fn research_turn() -> bool {
    FIRST_START_IS_RESEARCH
        .try_with(|first| first.get() == Some(&true))
        .unwrap_or(false)
}

/// True only while a message sent with a live paired credential runs in chat,
/// whether it holds text or only attachments. Bridges, voice, wake and
/// scheduled turns never resolve to `SessionFacts`.
pub fn owner_is_chatting(agent: &str) -> bool {
    DELEGATION_ORIGIN_CONTEXT
        .try_with(|resolve| resolve(agent))
        .ok()
        .flatten()
        .is_some_and(|origin| matches!(origin.scope, DelegationOriginScope::SessionFacts { .. }))
}

/// The outcome of atomically claiming an agent-scoped delegation request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DelegationRequestClaim {
    /// The durable claim was created. Only this outcome permits submission.
    Created,
    /// This exact request was already claimed. `None` means the external
    /// outcome is unresolved; it must be reconciled rather than resubmitted.
    Existing { dispatch_id: Option<String> },
    /// The request ID was already used for a different payload, route or source.
    Conflict,
}

/// A durable local request's reference to canonical Tachi dispatch truth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegationRequestBinding {
    /// Digest of the admitted task/profile/arguments, separate from route provenance.
    pub request_digest: String,
    /// Immutable route fingerprint created with the claim. Legacy scoped rows
    /// derive it from their persisted key; an unscoped legacy row has no proof.
    pub route_digest: Option<String>,
    /// A known canonical dispatch ID, or an unresolved external outcome.
    pub dispatch_id: Option<String>,
    /// Original source only; legacy claims are never upgraded by a replay.
    pub origin: Option<DelegationOrigin>,
}
