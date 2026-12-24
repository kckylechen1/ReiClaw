//! What `run` and `process_message` settle about an agent before a turn.
//!
//! Both build one turn from config. They resolve the agent, its limits and the
//! log scope here, so the two cannot drift apart.

use anyhow::{Context, Result};
use reiclaw_config::multi_agent::MemoryBackendKind;
use reiclaw_config::schema::{AliasedAgentConfig, Config, RiskProfileConfig};
use reiclaw_memory::Memory;
use reiclaw_providers::ChatMessage;

use super::resolved_agent_for_turn;
use crate::agent::memory_inject::{DEFAULT_RECALL_LIMIT, MemoryInjectConfig, TurnMemory};
use crate::agent::thinking::{self, ThinkingParams};
use crate::tools::task_context::TaskIdentity;

pub(super) struct TurnEntry {
    /// Runtime-profile values are baked into `resolved`.
    pub agent: AliasedAgentConfig,
    pub risk_profile: RiskProfileConfig,
    attribution: ::reiclaw_log::Span,
    scope: ::reiclaw_log::Span,
}

impl TurnEntry {
    pub fn resolve(config: &Config, agent_alias: &str) -> Result<Self> {
        let agent = resolved_agent_for_turn(config, agent_alias)?;
        thinking::validate_thinking_config(&agent.resolved.thinking);
        let risk_profile = config
            .risk_profile_for_agent(agent_alias)
            .with_context(|| {
                format!(
                    "agents.{agent_alias}.risk_profile does not name a configured risk_profiles entry"
                )
            })?
            .clone();
        let attribution =
            ::reiclaw_log::attribution_span!(&crate::agent::AgentAttribution(agent_alias));
        let scope = ::reiclaw_log::info_span!(
            target: "zeroclaw_log_internal_scope",
            "zeroclaw_scope",
            risk_profile = %agent.risk_profile,
            runtime_profile = %agent.runtime_profile,
            memory_namespace = %memory_namespace(config, &agent, agent_alias),
        );
        Ok(Self {
            agent,
            risk_profile,
            attribution,
            scope,
        })
    }

    /// The spans every log line of the turn carries, outermost first.
    pub fn spans(&self) -> (::reiclaw_log::Span, ::reiclaw_log::Span) {
        (self.attribution.clone(), self.scope.clone())
    }

    pub fn bootstrap_max_chars(&self) -> Option<usize> {
        self.agent
            .resolved
            .compact_context
            .then_some(crate::agent::system_prompt::COMPACT_BOOTSTRAP_MAX_CHARS)
    }

    /// The agent's default thinking level, and the temperature it leads to.
    pub fn thinking(&self, temperature: Option<f64>) -> (ThinkingParams, Option<f64>) {
        let config = &self.agent.resolved.thinking;
        let params = thinking::apply_thinking_level_with_config(config.default_level, config);
        let temperature =
            temperature.map(|t| thinking::clamp_temperature(t + params.temperature_adjustment));
        (params, temperature)
    }
}

fn memory_namespace(config: &Config, agent: &AliasedAgentConfig, agent_alias: &str) -> String {
    match agent.memory.backend {
        MemoryBackendKind::Markdown => format!("markdown.{agent_alias}"),
        MemoryBackendKind::None => "none".to_string(),
        _ => {
            let raw = config.memory.backend.trim();
            if raw.is_empty() || raw.eq_ignore_ascii_case("none") {
                "none".to_string()
            } else {
                let (kind, alias) = raw.split_once('.').unwrap_or((raw, "default"));
                format!("{kind}.{alias}")
            }
        }
    }
}

/// The identity a caller captured earlier, or the current one.
pub(super) fn task_identity(
    captured: Option<TaskIdentity>,
    runtime: &dyn crate::platform::RuntimeAdapter,
    config: &Config,
    agent_alias: &str,
) -> Option<TaskIdentity> {
    captured.or_else(|| {
        runtime
            .has_filesystem_access()
            .then(|| TaskIdentity::capture(config, agent_alias))
    })
}

/// A fresh transcript: the system prompt and the time-stamped message.
pub(super) fn opening_history(system_prompt: &str, message: &str) -> Vec<ChatMessage> {
    let now = jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H:%M:%S %:z");
    vec![
        ChatMessage::system(system_prompt),
        ChatMessage::user(format!("[{now}] {message}")),
    ]
}

/// Memory for the engine's single recall, scoped to one session.
pub(super) fn turn_memory<'a>(
    memory: &'a dyn Memory,
    config: &Config,
    message: &str,
    session: Option<String>,
    suppress: bool,
) -> TurnMemory<'a> {
    TurnMemory {
        handle: memory,
        query: message.to_string(),
        sessions: vec![session],
        suppress,
        cfg: MemoryInjectConfig::from_memory_config(&config.memory, DEFAULT_RECALL_LIMIT),
    }
}
