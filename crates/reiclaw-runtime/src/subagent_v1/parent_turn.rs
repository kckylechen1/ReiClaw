//! Capabilities granted by the enclosing tool loop to a Scout.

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
    pub(super) turn_id: String,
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
            turn_id: p.turn_id.to_owned(),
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
