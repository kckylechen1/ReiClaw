//! Shared evidence and receipts of owner-governed companion reflection.

pub use reiclaw_character::review::*;

/// Canonical input captured at trusted ingress before hooks, media annotations,
/// link previews or model context modify it. Stored atomically with the history
/// row; history content is a derived view and is never reflection evidence.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserMessageIngress {
    pub source: UserMessageSource,
    pub text: String,
}

/// Current trusted ingress for one front-stage correction. The resolver is
/// scoped to the turn, so operator revocation can be checked at tool use.
#[derive(Debug, Clone)]
pub struct OwnerCorrectionContext {
    pub agent_alias: String,
    pub session_key: String,
    pub ingress: UserMessageIngress,
}

pub type OwnerCorrectionResolver =
    std::sync::Arc<dyn Fn() -> Option<OwnerCorrectionContext> + Send + Sync>;

tokio::task_local! {
    /// Set only by owner-facing ingress; never inherited by spawned workers.
    pub static OWNER_CORRECTION_CONTEXT: OwnerCorrectionResolver;
}
