//! Enclosing tool loop grants for Scouts and direct archive reads.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::RwLock;
use reiclaw_api::ingress::TurnOrigin;
use reiclaw_api::model_provider::ModelProvider;
use tokio_util::sync::CancellationToken;

use crate::agent::loop_::ToolLoop;
use crate::approval::ApprovalRequirement;
use crate::security::estop::EstopHandle;
use crate::tools::Tool;

pub(crate) struct ParentTurnGrant {
    /// First match wins, including an owned entry with no shareable handle.
    tools: HashMap<String, Option<Arc<dyn Tool>>>,
    excluded: Vec<String>,
    approval: Option<HashMap<String, ApprovalRequirement>>,
    hooks_configured: bool,
    origin: TurnOrigin,
    pub(super) agent_alias: Option<String>,
    model_route: RwLock<ModelRoute>,
    cancellation: Option<CancellationToken>,
    estop: Option<Arc<EstopHandle>>,
    max_tool_result_chars: usize,
}

#[derive(Clone)]
pub(crate) struct ModelRoute {
    pub provider: Option<Arc<dyn ModelProvider>>,
    pub provider_name: String,
    pub model: String,
    pub temperature: Option<f64>,
}

impl ParentTurnGrant {
    pub(crate) fn mint(
        p: &ToolLoop<'_>,
        base_provider: Option<Arc<dyn ModelProvider>>,
        estop: Option<Arc<EstopHandle>>,
    ) -> Self {
        let exec = &p.exec;
        let mut tools = HashMap::new();
        for tool in exec.tools_registry {
            tools
                .entry(tool.name().to_string())
                .or_insert_with(|| tool.shared_handle());
        }
        let approval = exec.approval.map(|manager| {
            tools
                .keys()
                .map(|name| (name.clone(), manager.approval_requirement(name)))
                .collect()
        });
        Self {
            tools,
            excluded: exec.excluded_tools.to_vec(),
            approval,
            hooks_configured: exec.hooks.is_some(),
            origin: p.ingress.origin,
            agent_alias: p.agent_alias.map(str::to_owned),
            model_route: RwLock::new(ModelRoute {
                provider: base_provider,
                provider_name: exec.model_access.provider_name.to_string(),
                model: exec.model_access.model.to_string(),
                temperature: exec.model_access.temperature,
            }),
            cancellation: p.cancellation_token.clone(),
            estop,
            max_tool_result_chars: exec.max_tool_result_chars,
        }
    }

    /// Called after provider routing for the current iteration.
    pub(crate) fn set_active_route(
        &self,
        provider: Option<Arc<dyn ModelProvider>>,
        provider_name: &str,
        model: &str,
        temperature: Option<f64>,
    ) {
        *self.model_route.write() = ModelRoute {
            provider,
            provider_name: provider_name.to_string(),
            model: model.to_string(),
            temperature,
        };
    }

    pub(crate) fn tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        if crate::agent::tool_execution::is_excluded_tool(name, &self.excluded) {
            return None;
        }
        self.tools.get(name)?.clone()
    }

    /// The parent's own approval requirement for `name` this turn. `None`
    /// when the parent runs without an approval manager: nothing is then
    /// explicitly authorized.
    pub(crate) fn approval_requirement(&self, name: &str) -> Option<ApprovalRequirement> {
        self.approval.as_ref()?.get(name).copied()
    }

    pub(crate) fn hooks_configured(&self) -> bool {
        self.hooks_configured
    }

    pub(crate) fn origin(&self) -> TurnOrigin {
        self.origin
    }

    pub(crate) fn model_route(&self) -> ModelRoute {
        self.model_route.read().clone()
    }

    pub(crate) fn estop(&self) -> Option<Arc<EstopHandle>> {
        self.estop.clone()
    }

    /// The parent loop's tool-result character truncation limit (`0` = none).
    pub(crate) fn max_tool_result_chars(&self) -> usize {
        self.max_tool_result_chars
    }

    pub(crate) fn child_token(&self) -> Option<CancellationToken> {
        self.cancellation
            .as_ref()
            .map(CancellationToken::child_token)
    }
}

tokio::task_local! {
    static PARENT_TURN_GRANT: Arc<ParentTurnGrant>;
}

/// Nested loops scope their own grants.
pub(crate) async fn scope_parent_turn_grant<F: std::future::Future>(
    grant: Arc<ParentTurnGrant>,
    future: F,
) -> F::Output {
    PARENT_TURN_GRANT.scope(grant, future).await
}

/// The grant of the enclosing loop invocation, when there is one.
pub(crate) fn parent_turn_grant() -> Option<Arc<ParentTurnGrant>> {
    PARENT_TURN_GRANT.try_with(Arc::clone).ok()
}

/// Keep the original admission intersection even though the parent now reads
/// timestamps directly. A shared name or a lookalike tool is insufficient.
#[async_trait::async_trait]
impl reiclaw_tools::episode_read::recall::ArchiveTimes for super::ReasoningSubagentTool {
    async fn read(
        &self,
        reader: &reiclaw_tools::episode_read::EpisodeReadTool,
        window: serde_json::Value,
    ) -> reiclaw_api::tool::ToolResult {
        use reiclaw_api::tool::ToolResult;
        use reiclaw_tools::episode_read::recall::RecallScope;
        let refused = || ToolResult::err("The scoped archive projection is unavailable.");
        let Ok(grant) = self.foreground_grant() else {
            return refused();
        };
        let Some(parent) = grant.tool(Self::NAME) else {
            return refused();
        };
        let Ok(admitted) = super::scout::admit_read(&grant, &self.security, reader.name()) else {
            return refused();
        };
        let route = grant.model_route();
        if !std::ptr::addr_eq(parent.as_ref(), self)
            || !std::ptr::addr_eq(admitted.as_ref(), reader)
            || grant.approval_requirement(Self::NAME) != Some(ApprovalRequirement::Approved)
            || !self.security.is_tool_allowed(Self::NAME)
            || grant.agent_alias.as_deref() != Some(&self.parent_alias)
            || crate::agent::turn::execution::current_turn_device_bound()
            || route.provider.is_none()
            || route.model.trim().is_empty()
        {
            return refused();
        }
        let Some(scope) = RecallScope::from_parent(&self.parent_alias) else {
            return refused();
        };
        let token = grant.child_token().unwrap_or_default();
        let parent_stop = grant.estop();
        let stopped = || {
            token.is_cancelled()
                || [parent_stop.as_ref(), self.security.estop_handle()]
                    .into_iter()
                    .flatten()
                    .any(|stop| {
                        stop.enforce_not_killed().is_err()
                            || stop.enforce_tool(Self::NAME).is_err()
                            || stop.enforce_tool(reader.name()).is_err()
                    })
        };
        if stopped() || self.admit_parent().is_err() {
            return refused();
        }
        let Some(meter) = super::pool_budget::ChildMeter::admit(super::scout::SCOUT_BUDGET) else {
            return refused();
        };
        if !meter.try_record_action() {
            return refused();
        }
        tokio::select! {
            biased;
            () = token.cancelled() => refused(),
            () = tokio::time::sleep(meter.remaining_time()) => refused(),
            result = scope.read(reader, window) => match result {
                Ok(result) if !stopped() && !meter.time_exhausted() => result,
                _ => refused(),
            }
        }
    }
}
