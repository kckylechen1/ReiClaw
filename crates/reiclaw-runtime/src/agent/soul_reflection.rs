//! Daemon wiring for the governed companion reflection.

use reiclaw_config::schema::Config;
use reiclaw_infra::session_backend::SessionBackend;
pub use reiclaw_memory::companion::reflection::*;
use reiclaw_memory::companion::{SoulProfileStore, SoulReflectionReceipt, UserModelStore};

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Build the agent's own model provider and model name for the reflection
/// call, resolved exactly as for a normal turn.
fn reflection_provider(config: &Config, agent_alias: &str) -> anyhow::Result<ReflectionModel> {
    let Some((provider_name, provider_alias, entry)) =
        config.resolved_model_provider_for_agent(agent_alias)
    else {
        anyhow::bail!("agents.{agent_alias}.model_provider does not resolve");
    };
    let Some(model) = entry
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    else {
        anyhow::bail!("agents.{agent_alias}.model_provider has no model");
    };
    build_model_provider(config, provider_name, provider_alias, entry, model)
}

/// Build a configured model provider entry (`providers.models.<type>.<alias>`)
/// for a tool-less call with `model`, wired like a normal turn: same runtime
/// options, reliability and routing. Shared by Soul reflection and the Soul check.
pub(crate) fn build_model_provider(
    config: &Config,
    provider_name: &str,
    provider_alias: &str,
    entry: &reiclaw_config::schema::ModelProviderConfig,
    model: &str,
) -> anyhow::Result<ReflectionModel> {
    let options = reiclaw_providers::provider_runtime_options_for_alias(
        config,
        provider_name,
        provider_alias,
    );
    let provider = reiclaw_providers::create_routed_model_provider_with_options(
        config,
        &format!("{provider_name}.{provider_alias}"),
        entry.api_key.as_deref(),
        entry.uri.as_deref(),
        &config.reliability,
        &config.model_routes,
        model,
        &options,
    )?;
    Ok((provider, model.to_string()))
}

/// The agent's configured Tone dials, the base every stored head layers over.
fn configured_tone(
    config: &Config,
    agent_alias: &str,
) -> Option<reiclaw_config::persona::PersonaKnobs> {
    Some(
        config
            .persona_for_agent(agent_alias)
            .copied()
            .unwrap_or_default(),
    )
}

/// One cadence check for one agent: start the clock, skip, or reflect.
pub(crate) async fn tick_agent(
    config: &Config,
    store: &SoulProfileStore,
    backend: &dyn SessionBackend,
    agent_alias: &str,
    now_unix: u64,
) -> anyhow::Result<()> {
    if config.affect_mode_for_agent(agent_alias) == reiclaw_api::affect::AffectMode::Intimate {
        return Ok(());
    }
    let since_unix = match reflection_due(store.last_reflection(agent_alias)?.as_ref(), now_unix) {
        ReflectionDue::NotYet => return Ok(()),
        ReflectionDue::StartClock => {
            // Drift is advisory: a failure to compute it (for example one
            // corrupt revision body) starts the clock without drift instead
            // of blocking the cadence until the store is repaired.
            let drift = current_drift(
                store,
                agent_alias,
                &|| configured_tone(config, agent_alias),
                now_unix,
            )
            .unwrap_or_else(|error| {
                ::reiclaw_log::record!(
                    WARN,
                    ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note)
                        .with_category(::reiclaw_log::EventCategory::Agent)
                        .with_outcome(::reiclaw_log::EventOutcome::Failure)
                        .with_attrs(::serde_json::json!({
                            "agent": agent_alias,
                            "error": error.to_string()
                        })),
                    "Soul drift computation failed; clock starts without drift"
                );
                None
            });
            store.record_reflection(
                agent_alias,
                &SoulReflectionReceipt {
                    period_from_unix: now_unix,
                    messages_read: 0,
                    proposals_created: 0,
                    user_model_candidates_created: 0,
                    outcome: OUTCOME_CLOCK_STARTED.to_string(),
                    ran_at_unix: now_unix,
                    drift,
                },
            )?;
            return Ok(());
        }
        ReflectionDue::Due { since_unix } => since_unix,
    };
    let messages = collect_owner_messages(
        backend,
        agent_alias,
        config.agents.len() == 1,
        &config.companion_memory.owner.gate(),
        since_unix,
        now_unix,
    );
    let user_model = UserModelStore::shared(&config.data_dir)?;
    let receipt = reflect(
        store,
        agent_alias,
        &user_model,
        || configured_tone(config, agent_alias),
        &messages,
        || reflection_provider(config, agent_alias),
        since_unix,
        now_unix,
    )
    .await?;
    ::reiclaw_log::record!(
        INFO,
        ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note)
            .with_category(::reiclaw_log::EventCategory::Agent)
            .with_attrs(::serde_json::json!({
                "agent": agent_alias,
                "messages_read": receipt.messages_read,
                "proposals_created": receipt.proposals_created,
                "outcome": receipt.outcome,
            })),
        "Soul reflection ran"
    );
    Ok(())
}

/// Daemon worker: check every [`REFLECTION_CHECK_INTERVAL`] whether any
/// configured agent is due a reflection. Returns when `cancel` fires.
pub async fn run_worker(
    config: Config,
    cancel: tokio_util::sync::CancellationToken,
) -> anyhow::Result<()> {
    let mut interval = tokio::time::interval(REFLECTION_CHECK_INTERVAL);
    loop {
        tokio::select! {
            () = cancel.cancelled() => return Ok(()),
            _ = interval.tick() => {}
        }
        if config.agents.is_empty() || !config.data_dir.is_dir() {
            continue;
        }
        let store = SoulProfileStore::shared(&config.data_dir)?;
        let backend = reiclaw_infra::make_session_backend(&config.data_dir)?;
        let mut aliases: Vec<&String> = config.agents.keys().collect();
        aliases.sort();
        for alias in aliases {
            if let Err(err) = tick_agent(&config, &store, backend.as_ref(), alias, now_unix()).await
            {
                ::reiclaw_log::record!(
                    WARN,
                    ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note)
                        .with_outcome(::reiclaw_log::EventOutcome::Failure)
                        .with_attrs(::serde_json::json!({
                            "agent": alias,
                            "error": err.to_string(),
                        })),
                    "Soul reflection check failed"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reiclaw_config::affect::AffectModeConfig;
    use reiclaw_config::schema::AliasedAgentConfig;

    #[tokio::test]
    async fn intimate_mode_skips_soul_reflection_without_starting_clock() {
        let dir = tempfile::tempdir().unwrap();
        let store = SoulProfileStore::shared(dir.path()).unwrap();
        let backend = reiclaw_infra::session_sqlite::SqliteSessionBackend::new(dir.path()).unwrap();

        let mut cfg = Config {
            data_dir: dir.path().to_path_buf(),
            ..Config::default()
        };
        cfg.agents.insert(
            "intimate_companion".into(),
            AliasedAgentConfig {
                enabled: true,
                affect_mode: AffectModeConfig::Intimate,
                ..AliasedAgentConfig::default()
            },
        );

        tick_agent(&cfg, &store, &backend, "intimate_companion", 1_700_000_000)
            .await
            .unwrap();
        assert!(
            store
                .last_reflection("intimate_companion")
                .unwrap()
                .is_none(),
            "intimate mode must not start reflection clock or record reflection receipts"
        );
    }
}
