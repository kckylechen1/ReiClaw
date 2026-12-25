//! Per-agent session affect configuration (`ADR-028`).
//!
//! Configured on `[agents.<alias>]` via `affect_mode` (`"disabled"`, `"companion"`,
//! or `"intimate"`) and `affect_explicit_desire` (`bool`, permitted only when
//! `affect_mode = "intimate"`).

use reiclaw_api::affect::AffectMode;
use serde::{Deserialize, Serialize};

use crate::schema::Config;

/// Built-in tools excluded when an agent runs in [`AffectMode::Intimate`] (`ADR-028` §8.2).
///
/// Intimate-mode agents act as conversational companions rather than external
/// workflow executors: shell, outbound HTTP, filesystem writes, external Tachi
/// delegation, outbound messaging, scheduling, and Soul/UserModel mutation
/// tools are stripped uniformly in `ScopedToolRegistry::assemble`.
pub const INTIMATE_DENIED_TOOLS: &[&str] = &[
    "shell",
    "http_request",
    "web_fetch",
    "web_search_tool",
    "screenshot",
    "file_write",
    "file_edit",
    "reasoning_subagent",
    "tachi_start",
    "tachi_status",
    "tachi_result",
    "tachi_cancel",
    "tachi_watch",
    "send_message_to_peer",
    "sessions_send",
    "notify",
    "escalate_to_human",
    "task_list",
    "cron_add",
    "cron_list",
    "cron_remove",
    "cron_update",
    "cron_run",
    "cron_runs",
    "schedule",
    "memory_store",
    "memory_forget",
    "propose_soul_change",
    "note_owner_correction",
    "tool_search",
    "mcp_resources",
    "mcp_prompts",
];

/// Schema-compatible config representation of [`AffectMode`].
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    reiclaw_macros::ConfigEnum,
)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AffectModeConfig {
    /// Default controller behavior: affect engine inactive.
    #[default]
    Disabled,
    /// Bounded conversational mood continuity without romantic/desire mechanics.
    Companion,
    /// Adult-companion mode with desire/restraint mechanics and 4-way isolation.
    Intimate,
}

impl AffectModeConfig {
    #[must_use]
    pub const fn to_api(self) -> AffectMode {
        match self {
            Self::Disabled => AffectMode::Disabled,
            Self::Companion => AffectMode::Companion,
            Self::Intimate => AffectMode::Intimate,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.to_api().as_str()
    }
}

impl From<AffectModeConfig> for AffectMode {
    fn from(value: AffectModeConfig) -> Self {
        value.to_api()
    }
}

impl From<AffectMode> for AffectModeConfig {
    fn from(value: AffectMode) -> Self {
        match value {
            AffectMode::Disabled => Self::Disabled,
            AffectMode::Companion => Self::Companion,
            AffectMode::Intimate => Self::Intimate,
        }
    }
}

impl Config {
    /// Effective [`AffectMode`] for `agent_alias` (`Disabled` when unconfigured).
    #[must_use]
    pub fn affect_mode_for_agent(&self, agent_alias: &str) -> AffectMode {
        let alias = agent_alias.trim();
        if alias.is_empty() {
            return AffectMode::Disabled;
        }
        self.agents
            .get(alias)
            .map(|agent| agent.affect_mode.to_api())
            .unwrap_or(AffectMode::Disabled)
    }

    /// Whether explicit-desire phrasing is opted in for `agent_alias`
    /// (true only when `affect_mode == Intimate` and `affect_explicit_desire == true`).
    #[must_use]
    pub fn affect_explicit_desire_for_agent(&self, agent_alias: &str) -> bool {
        let alias = agent_alias.trim();
        if alias.is_empty() {
            return false;
        }
        self.agents.get(alias).is_some_and(|agent| {
            agent.affect_mode.to_api() == AffectMode::Intimate && agent.affect_explicit_desire
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge_access::GatewayDeviceBridgeConfig;
    use crate::schema::{
        AliasedAgentConfig, GatewayBridgeConfig, ModelProviderConfig, OpenAIModelProviderConfig,
    };

    fn base_valid_config() -> Config {
        let mut cfg = Config::default();
        cfg.gateway.require_pairing = true;
        cfg.providers.models.openai.insert(
            "default".into(),
            OpenAIModelProviderConfig {
                base: ModelProviderConfig {
                    model: Some("gpt-test".into()),
                    ..Default::default()
                },
            },
        );
        cfg.risk_profiles.insert(
            "default".into(),
            crate::schema::RiskProfileConfig::default(),
        );
        cfg.runtime_profiles.insert(
            "default".into(),
            crate::schema::RuntimeProfileConfig::default(),
        );
        cfg
    }

    #[test]
    fn default_agent_affect_mode_is_disabled() {
        let cfg = base_valid_config();
        assert_eq!(cfg.affect_mode_for_agent("missing"), AffectMode::Disabled);
        assert!(!cfg.affect_explicit_desire_for_agent("missing"));
    }

    #[test]
    fn explicit_desire_rejected_outside_intimate_mode() {
        let mut cfg = base_valid_config();
        cfg.agents.insert(
            "companion_a".into(),
            AliasedAgentConfig {
                model_provider: "openai.default".into(),
                affect_mode: AffectModeConfig::Companion,
                affect_explicit_desire: true,
                ..Default::default()
            },
        );
        let err = cfg
            .validate()
            .expect_err("explicit desire outside intimate must fail");
        assert!(
            err.to_string()
                .contains("agents.companion_a.affect_explicit_desire"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn explicit_desire_accepted_in_intimate_mode() {
        let mut cfg = base_valid_config();
        cfg.agents.insert(
            "intimate_a".into(),
            AliasedAgentConfig {
                model_provider: "openai.default".into(),
                risk_profile: "default".into(),
                runtime_profile: "default".into(),
                affect_mode: AffectModeConfig::Intimate,
                affect_explicit_desire: true,
                ..Default::default()
            },
        );
        cfg.validate()
            .expect("intimate mode with explicit desire should validate");
        assert_eq!(
            cfg.affect_mode_for_agent("intimate_a"),
            AffectMode::Intimate
        );
        assert!(cfg.affect_explicit_desire_for_agent("intimate_a"));
    }

    #[test]
    fn device_bridge_cannot_target_intimate_agent() {
        let mut cfg = base_valid_config();
        cfg.risk_profiles
            .insert("public".into(), crate::schema::RiskProfileConfig::default());
        cfg.agents.insert(
            "intimate_a".into(),
            AliasedAgentConfig {
                model_provider: "openai.default".into(),
                affect_mode: AffectModeConfig::Intimate,
                ..Default::default()
            },
        );
        cfg.gateway.bridges.insert(
            "speaker".into(),
            GatewayBridgeConfig {
                token_hash: "a".repeat(64),
                session_prefix: Some("speaker_".into()),
                sessions: Vec::new(),
                owner: None,
                device: Some(GatewayDeviceBridgeConfig {
                    agent: "intimate_a".into(),
                    operations: vec!["chat".into()],
                    risk_profile: Some("public".into()),
                    persona: None,
                }),
            },
        );
        let err = cfg
            .validate()
            .expect_err("device bridge targeting intimate agent must fail");
        assert!(
            err.to_string()
                .contains("gateway.bridges.speaker.device.agent"),
            "unexpected error: {err}"
        );
    }
}
