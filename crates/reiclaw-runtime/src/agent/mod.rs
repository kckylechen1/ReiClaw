pub mod affect;
#[allow(clippy::module_inception)]
pub mod agent;
pub mod announce_claim;
pub(crate) mod approval_bridge;
pub mod classifier;
pub(crate) mod confined_loop;
pub mod cost;
pub mod dispatcher;
pub mod eval;
pub mod history;
pub mod history_pruner;
pub mod history_trim;
pub mod loop_;
pub mod memory_inject;
pub mod memory_strategy;
pub mod node_receipt;
pub mod persona_projection;
pub mod personality;
pub mod personality_templates;
pub mod pricing_catalog;
pub mod prompt;
pub mod prompt_helpers;
mod routed_approval;
mod session_model_provider;
pub mod side_query;
pub mod sleep_compactor;
pub mod soul_check;
pub mod soul_reflection;
pub mod system_prompt;
pub mod text_tool_prompt;
pub mod thinking;
pub mod tool_execution;
pub mod tool_filter;
pub mod tool_receipts;
pub(crate) mod turn;
pub mod turn_context;

pub use turn::context::TurnMeta;

/// Committed in place of, or after, a reply the user interrupted.
pub const INTERRUPTED_BY_USER_MARKER: &str = "[interrupted by user]";

/// Committed when the provider stream broke off before the reply finished.
pub const STREAM_INTERRUPTED_MARKER: &str = "[stream interrupted]";

pub(crate) fn is_runtime_approved_arg_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "shell" | "schedule" | "cron_add" | "cron_update" | "cron_run" | "web_fetch"
    )
}

pub(crate) fn set_runtime_approved_arg(
    tool_name: &str,
    args: &mut serde_json::Value,
    approved: bool,
) {
    if is_runtime_approved_arg_tool(tool_name)
        && let Some(args) = args.as_object_mut()
    {
        args.insert("approved".to_string(), serde_json::Value::Bool(approved));
    }
}

/// Borrow-only Attributable holding an agent alias.
/// Used by entry points (loop_::run, process_message, cron dispatch)
/// that don't construct a full `Agent` but still need to open an
/// `attribution_span!` carrying the agent's role + alias.
pub struct AgentAttribution<'a>(pub &'a str);

impl ::reiclaw_api::attribution::Attributable for AgentAttribution<'_> {
    fn role(&self) -> ::reiclaw_api::attribution::Role {
        ::reiclaw_api::attribution::Role::Agent
    }
    fn alias(&self) -> &str {
        self.0
    }
}

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use agent::{Agent, AgentBuilder, TurnEvent};
pub use loop_::{process_message, process_message_with_hooks, run};
pub use side_query::{SideQueryHandle, SideQueryResponse, SideQuerySnapshot};
