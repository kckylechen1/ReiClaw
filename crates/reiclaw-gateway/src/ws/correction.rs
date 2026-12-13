//! Live checks for the operator's supervised turn. The normal start tool
//! debits its action budget once. Rechecks at the HTTP writer must not debit it.
use super::AppState;
use reiclaw_policy::SecurityPolicy;
use reiclaw_runtime::approval::ApprovalManager;
use reiclaw_tools::tachi_delegation::{correction, route_fingerprint};

pub(super) async fn scope<F: std::future::Future>(state: &AppState, future: F) -> F::Output {
    let config = state.config.clone();
    correction::scope(
        move |alias, route| {
            let current = config.read();
            let Some(profile) = current.risk_profile_for_agent(alias) else {
                return false;
            };
            if !current.tachi.enabled
                || profile.approval_route.is_some()
                || ApprovalManager::from_risk_profile(profile).needs_approval("tachi_status")
                || route_fingerprint(&current.tachi, alias) != route
            {
                return false;
            }
            let Ok(policy) = SecurityPolicy::for_agent(&current, alias) else {
                return false;
            };
            let Ok(endpoint) = current.tachi.endpoint.trim().parse::<axum::http::Uri>() else {
                return false;
            };
            policy.can_act()
                && ["tachi_start", "tachi_status"].into_iter().all(|name| {
                    policy.is_tool_allowed(name) && policy.enforce_estop_tool(name).is_ok()
                })
                && policy.enforce_estop_tool("tachi_staff").is_ok()
                && policy.enforce_estop_network(endpoint.host()).is_ok()
        },
        future,
    )
    .await
}
