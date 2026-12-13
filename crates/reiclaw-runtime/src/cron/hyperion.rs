//! Signed requests only schedule a read. The owner binds a single, existing
//! declarative job to one Go ledger. No POST field is a prompt or a decision.
pub mod delivery;
mod reader;

use super::{CronJob, JobType, SessionTarget, get_job, scheduler, store::hyperion as checkpoint};
use crate::agent::tool_filter::{eager_mcp_tool_allowed, mcp_tool_access_policy};
use crate::tools::task_context::TaskIdentity;
use anyhow::{Context, Result, ensure};
use reiclaw_config::autonomy::{AutonomyLevel, McpDiscoveredToolPolicy};
use reiclaw_config::schema::{Config, CronScheduleDecl};
use reiclaw_policy::{PerSenderTracker, SecurityPolicy};

/// The policy is revalidated for every read. Keep the action window for
/// the lifetime of this scheduler's single configured ledger.
#[derive(Default)]
pub(super) struct WakePoll {
    started: bool,
    budget: PerSenderTracker,
}

fn binding(config: &Config) -> Result<(CronJob, SecurityPolicy)> {
    let server = reader::server(config)?;
    let wake = config
        .gateway
        .hyperion_wake
        .as_ref()
        .context("Hyperion wake is off")?;
    let id = &wake.job_id;
    let decl = config.cron.get(id).context("Missing Hyperion job")?;
    let delivery = decl
        .delivery
        .as_ref()
        .map(super::store::convert_delivery_decl)
        .unwrap_or_default();
    delivery::validate(config, &delivery)?;
    ensure!(
        config.scheduler.enabled
            && decl.enabled
            && decl.job_type == "agent"
            && decl.prompt.as_ref().is_some_and(|v| !v.trim().is_empty())
            && !decl.uses_memory
            && !matches!(decl.schedule, CronScheduleDecl::At { .. })
            && decl.session_target.as_deref().unwrap_or("isolated") == "isolated",
        "Hyperion requires a recurring isolated stateless agent job"
    );
    let alias = config
        .agent_for_cron_job(id)
        .context("Missing Hyperion job owner")?;
    ensure!(
        config
            .agents
            .values()
            .filter(|a| a.enabled && a.cron_jobs.contains(id))
            .count()
            == 1
            && config.agent_is_dispatchable(alias)
            && config.resolved_risk_profile_alias(alias) == Some("hyperion_trading")
            && config
                .model_provider_for_agent(alias)
                .is_some_and(|provider| {
                    decl.model
                        .as_deref()
                        .or(provider.model.as_deref())
                        .is_some_and(|model| !model.trim().is_empty())
                })
            && config.runtime_profile_for_agent(alias).is_some()
            && config.affect_mode_for_agent(alias) != reiclaw_api::affect::AffectMode::Intimate,
        "Invalid Hyperion job owner"
    );
    let security = SecurityPolicy::for_agent(config, alias)?;
    let risk = format!("{}__hapi_risk", server.name);
    let market = format!("{}__hapi_market", server.name);
    let scanner = format!("{}__hapi_scanner", server.name);
    let allowed = |name: &String| {
        name == &risk || name == &market || name == &scanner || name == "tool_search"
    };
    let policy = mcp_tool_access_policy(&security, decl.allowed_tools.as_deref());
    ensure!(
        security.autonomy == AutonomyLevel::Supervised
            && security.auto_approve.is_empty()
            && !security
                .always_ask
                .iter()
                .any(|name| name == "*" || name == &risk)
            && security.mcp_discovered_tool_policy == McpDiscoveredToolPolicy::ExplicitOnly
            && security
                .allowed_tools
                .as_ref()
                .is_some_and(|v| v.contains(&risk) && v.iter().all(allowed))
            && decl
                .allowed_tools
                .as_ref()
                .is_some_and(|v| v.contains(&risk) && v.iter().all(allowed))
            && eager_mcp_tool_allowed(&risk, policy.as_ref())
            && matches!(config.mcp_servers_for_agent(alias).as_slice(), [peer] if peer.name == server.name),
        "Hyperion needs the supervised, explicit read profile and exact MCP grant"
    );
    security
        .enforce_estop_not_killed()
        .map_err(anyhow::Error::msg)?;

    // A job edited through the ordinary cron API may be paused or rewritten.
    // Never let the mutable row select a different prompt, model or tools.
    let job = get_job(config, id)?;
    ensure!(
        job.source == "declarative"
            && job.agent_alias == alias
            && job.enabled
            && !job.uses_memory
            && !job.delete_after_run
            && job.job_type == JobType::Agent
            && job.session_target == SessionTarget::Isolated
            && job.prompt == decl.prompt
            && job.name == decl.name
            && job.model == decl.model
            && job.allowed_tools == decl.allowed_tools
            && job.delivery == delivery,
        "Hyperion job is paused or no longer matches its declaration"
    );
    Ok((job, security))
}

/// Called by the gateway after authentication and by the scheduler at boot.
/// Accept only work the configured job is eligible to process.
pub fn request_catch_up(config: &Config) -> Result<()> {
    binding(config)?;
    let wake = config
        .gateway
        .hyperion_wake
        .as_ref()
        .context("Hyperion wake is off")?;
    checkpoint::request(config, &wake.initial_cursor)
}

pub(super) async fn tick(
    config: &Config,
    identities: &TaskIdentity,
    poll: &mut WakePoll,
) -> Result<()> {
    if !poll.started {
        request_catch_up(config)?;
        poll.started = true;
    }
    // A previously admitted event must reach the outbox even if the
    // scheduler has exhausted its turn budget or there are no more pages.
    delivery::flush_pending(config)?;
    let Some(pending) = checkpoint::pending(config)? else {
        return Ok(());
    };
    let (mut job, mut security) = binding(config)?;
    security.tracker = poll.budget.clone();
    // Only this sequential worker consumes the tracker. run_agent_job
    // charges once. Leave the request and cursor intact while exhausted.
    if security.is_rate_limited() {
        return Ok(());
    }
    let page = reader::read(config, &pending.cursor).await?;
    // Advance past non-push decisions, and admit at most one eligible turn
    // on this poll. Remaining history stays in Go, including across restarts.
    let Some(event) = page.events.iter().find(|event| event.eligible) else {
        checkpoint::advance(config, &pending, &page.next_cursor, page.has_more, None)?;
        return Ok(());
    };
    let more = page.has_more || event.cursor != page.next_cursor;
    let reference = format!("Hyperion event {}", event.event_id);
    security
        .enforce_estop_not_killed()
        .map_err(anyhow::Error::msg)?;
    let notice = delivery::notice(config, &job, event)?;
    let Some(claim) = checkpoint::advance(
        config,
        &pending,
        &event.cursor,
        more,
        Some((&job, &reference, notice.as_ref())),
    )?
    else {
        return Ok(());
    };
    // Enqueue the reference independently of model completion. A full
    // outbox leaves the durable handoff for the next poll, never a retry
    // of the model turn.
    let queued = delivery::flush_pending(config);
    // Only the host read above can call MCP. The ordinary agent job runs
    // once, with no tools, no session memory and no transport-supplied text.
    let mut run_config = config.clone();
    run_config.mcp.enabled = false;
    job.allowed_tools = Some(Vec::new());
    job.prompt = Some(format!(
        "{}\nHyperion ledger classification: kind={}, materiality={}, Go critical={}. \
         State any missing evidence. Do not claim to have inspected a position or taken action.",
        job.prompt.as_deref().unwrap_or_default(),
        event.kind,
        event.materiality,
        event.trusted_critical,
    ));
    let (succeeded, _) = Box::pin(scheduler::run_agent_job(
        &run_config,
        &security,
        &job.agent_alias,
        &job,
        Some(identities.for_alias(&job.agent_alias)),
    ))
    .await;
    checkpoint::complete(config, &job, claim, &reference, succeeded)?;
    queued
}

#[cfg(test)]
mod tests;
