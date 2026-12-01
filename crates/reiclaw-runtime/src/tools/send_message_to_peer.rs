//! Agent-loop tool that sends a message to a configured peer on a
//! shared channel.

mod lifecycle;

use crate::agent::cost::{
    TOOL_LOOP_COST_TRACKING_CONTEXT, TOOL_LOOP_TURN_USAGE, ToolLoopCostTrackingContext, TurnUsage,
    tool_loop_cost_tracking_context_for_agent,
};
use crate::cron::scheduler::deliver_announcement;
use crate::peers::resolve_peer_set;
use crate::tools::task_context::TaskIdentity;
use anyhow::Result;
use async_trait::async_trait;
use parking_lot::Mutex;
use reiclaw_api::tool::{Tool, ToolResult};
use reiclaw_config::schema::Config;
use serde_json::json;
use std::sync::Arc;

/// Send a message to a peer on a shared channel. Bound to a single
/// calling agent's alias; the tool validates every send against that
/// agent's resolved peer set.
pub struct SendMessageToPeerTool {
    config: Arc<Config>,
    sender_alias: String,
    task_identity: TaskIdentity,
    live_config: Option<Arc<parking_lot::RwLock<Config>>>,
    description: String,
}

impl SendMessageToPeerTool {
    pub fn new(config: Arc<Config>, sender_alias: impl Into<String>) -> Self {
        let sender_alias = sender_alias.into();
        let task_identity = TaskIdentity::capture(&config, &sender_alias);
        Self::with_task_identity(config, sender_alias, task_identity, None)
    }

    pub(super) fn with_task_identity(
        config: Arc<Config>,
        sender_alias: impl Into<String>,
        task_identity: TaskIdentity,
        live_config: Option<Arc<parking_lot::RwLock<Config>>>,
    ) -> Self {
        let description = build_description();
        Self {
            config,
            sender_alias: sender_alias.into(),
            task_identity,
            live_config,
            description,
        }
    }
}

#[async_trait]
impl Tool for SendMessageToPeerTool {
    fn name(&self) -> &str {
        "send_message_to_peer"
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "channel": {
                    "type": "string",
                    "description": "Channel ref to deliver on (e.g. 'telegram.prod'). Must be one of the agent's configured channels and a channel the target peer also listens on."
                },
                "target": {
                    "type": "string",
                    "description": "Recipient identifier — a peer agent's alias or an external peer's username (e.g. '@operator')."
                },
                "operation": {"type":"string","enum":["deliver","read","request","continue","result","cancel"],"description":"Default deliver only posts information. Request explicitly starts bounded work. Read opens the recipient's dedicated peer transcript."},
                "tools":{"type":"array","items":{"enum":["task_list"]},"maxItems":1,"description":"Optional exact tools for new work. Default is no tools; recipient policy still applies."},
                "request_id": {"type":"integer","minimum":1,"description":"Stable increasing number for a request in this originating session and peer route. Reuse the same number on retry or control."},
                "message": {"type":"string","description":"Information, new work scope, or clarification of the existing scope."}
            },
            "additionalProperties": false,
            "required": ["channel", "target"]
        })
    }

    fn param_domains(&self) -> Vec<(&'static str, reiclaw_api::tool::OptionDomain)> {
        use reiclaw_api::tool::OptionDomain;
        vec![
            ("channel", OptionDomain::ChannelRefs),
            ("target", OptionDomain::PeerTargets),
        ]
    }

    async fn execute(&self, args: serde_json::Value) -> Result<ToolResult> {
        Ok(match self.route(args).await {
            Ok(serde_json::Value::String(text)) => {
                ToolResult::ok(crate::agent::history::peer_result_text(&text))
            }
            Ok(output) => {
                let text = crate::agent::history::peer_result_text(&serde_json::to_string_pretty(
                    &output,
                )?);
                ToolResult::ok(reiclaw_api::tool::ToolOutput::json_with_text(output, text))
            }
            Err(error) => {
                ToolResult::err(crate::agent::history::peer_result_text(&error.to_string()))
            }
        })
    }
}

/// Run `inner` under the recipient's cost-tracking task-locals so its usage
/// is recorded with recipient attribution and its provider calls participate
/// in the process-wide budget, mirroring the scope the gateway chat path
/// installs around `process_message` in
/// `zeroclaw-gateway/src/lib.rs`. Split out from `execute` so the
/// scope-install itself can be exercised directly in tests, independent of
/// the detached-spawn plumbing around it.
async fn deliver_peer_turn_with_cost_scope<F, T>(
    cost_ctx: Option<ToolLoopCostTrackingContext>,
    turn_usage: Option<Arc<Mutex<TurnUsage>>>,
    inner: F,
) -> T
where
    F: std::future::Future<Output = T>,
{
    TOOL_LOOP_TURN_USAGE
        .scope(
            turn_usage,
            TOOL_LOOP_COST_TRACKING_CONTEXT.scope(cost_ctx, inner),
        )
        .await
}

fn build_description() -> String {
    String::from(
        "Send a message to a peer agent or external peer (human, external bot) \
         on a shared channel. The target must be a member of a peer group both \
         this agent and the target agree on (or an external peer listed on the \
         shared group's `external_peers`). Cross-agent sends to non-peers are \
         rejected at the tool boundary; the channel send only happens after \
         the peer-set check passes. Use the current channel ref unless the user \
         explicitly names another allowed channel. Do not pass peer group names \
         as the `channel` parameter.",
    )
}

const MAX_PEER_MAP_CHANNELS: usize = 6;
const MAX_PEER_MAP_ITEMS: usize = 8;
const MAX_PEER_MAP_CHARS: usize = 4_000;
const MAX_PROMPT_VALUE_CHARS: usize = 80;

#[must_use]
pub fn render_sender_peer_map_for_channel(
    config: &Config,
    sender_alias: &str,
    current_channel_ref: &str,
) -> String {
    let Some(agent) = config.agents.get(sender_alias) else {
        return String::new();
    };

    let resolved = resolve_peer_set(config, sender_alias);
    let agent_channels: Vec<&str> = agent.channels.iter().map(|c| c.as_str()).collect();
    let channel_keys: std::collections::BTreeSet<String> = resolved
        .agent_peers
        .keys()
        .chain(resolved.external_peers.keys())
        .filter(|channel_key| channel_matches_group(current_channel_ref, channel_key))
        .cloned()
        .collect();
    if channel_keys.is_empty() {
        return String::new();
    }

    let total_channels = channel_keys.len();
    let shown_channels: Vec<String> = channel_keys
        .iter()
        .take(MAX_PEER_MAP_CHANNELS)
        .cloned()
        .collect();

    let mut rows = Vec::new();
    for channel_key in shown_channels {
        let channel_refs =
            matching_current_channel_refs(&agent_channels, &channel_key, current_channel_ref);
        let channel_hint = if channel_refs.is_empty() {
            format!(
                "current channel ref {} is not listed in this agent's configured channels",
                prompt_value(current_channel_ref)
            )
        } else {
            format!("use channel ref {}", format_prompt_list(&channel_refs))
        };

        let group_names = group_names_for_channel(config, sender_alias, &channel_key);
        let agent_peers = agent_peers_for_current_channel(
            config,
            resolved.agent_peers.get(&channel_key),
            current_channel_ref,
        );
        let external_peers = set_values(resolved.external_peers.get(&channel_key));

        rows.push(format!(
            "- Channel scope {}: {channel_hint}; peer groups: {}; agent peers: {}; external peers: {}.",
            prompt_value(&channel_key),
            format_prompt_list(&group_names),
            format_prompt_list(&agent_peers),
            format_prompt_list(&external_peers)
        ));
    }

    let mut omitted_channels = total_channels.saturating_sub(MAX_PEER_MAP_CHANNELS);
    let mut peer_map = format_peer_map(sender_alias, &rows, omitted_channels);
    while peer_map.len() > MAX_PEER_MAP_CHARS && !rows.is_empty() {
        rows.pop();
        omitted_channels += 1;
        peer_map = format_peer_map(sender_alias, &rows, omitted_channels);
    }

    peer_map
}

fn format_peer_map(sender_alias: &str, rows: &[String], omitted_channels: usize) -> String {
    let mut row_text = rows.join("\n");
    if omitted_channels > 0 {
        if !row_text.is_empty() {
            row_text.push('\n');
        }
        row_text.push_str(&format!(
            "- {omitted_channels} more channel scopes omitted from this prompt map."
        ));
    }

    format!(
        "Current-channel peer map for agent {}:\n{}\n\
         For collective wording like \"the whole team\" or a peer group name, send only to the listed agent peers unless the user explicitly names external peers. \
         Do not pass peer group names as the `channel` parameter; pass one of the listed channel refs.",
        prompt_value(sender_alias),
        row_text
    )
}

fn group_names_for_channel(config: &Config, sender_alias: &str, channel_key: &str) -> Vec<String> {
    let mut names: Vec<String> = config
        .peer_groups
        .iter()
        .filter(|(_, group)| {
            group.channel == channel_key
                && group
                    .agents
                    .iter()
                    .any(|member| member.as_str() == sender_alias)
        })
        .map(|(name, _)| name.clone())
        .collect();
    names.sort();
    names
}

fn set_values(set: Option<&std::collections::BTreeSet<String>>) -> Vec<String> {
    set.map(|set| set.iter().cloned().collect())
        .unwrap_or_default()
}

fn agent_peers_for_current_channel(
    config: &Config,
    set: Option<&std::collections::BTreeSet<String>>,
    current_channel_ref: &str,
) -> Vec<String> {
    set.map(|set| {
        set.iter()
            .filter(|alias| agent_listens_on_channel_ref(config, alias, current_channel_ref))
            .cloned()
            .collect()
    })
    .unwrap_or_default()
}

fn agent_listens_on_channel_ref(config: &Config, alias: &str, channel_ref: &str) -> bool {
    config
        .agents
        .iter()
        .find(|(configured_alias, _)| configured_alias.eq_ignore_ascii_case(alias))
        .is_some_and(|(_, agent)| agent.channels.iter().any(|channel| channel == channel_ref))
}

fn matching_current_channel_refs(
    agent_channels: &[&str],
    group_channel: &str,
    current_channel_ref: &str,
) -> Vec<String> {
    if !channel_matches_group(current_channel_ref, group_channel) {
        return Vec::new();
    }

    if agent_channels.contains(&current_channel_ref) {
        return vec![current_channel_ref.to_string()];
    }

    Vec::new()
}

fn channel_matches_group(channel_ref: &str, group_channel: &str) -> bool {
    if group_channel.contains('.') {
        return channel_ref == group_channel;
    }
    channel_ref == group_channel
        || channel_ref
            .split_once('.')
            .map(|(channel_type, _)| channel_type == group_channel)
            .unwrap_or(false)
}

fn prompt_value(value: &str) -> String {
    let mut chars = value.chars();
    let mut value: String = chars.by_ref().take(MAX_PROMPT_VALUE_CHARS).collect();
    if chars.next().is_some() {
        value.push_str("...");
    }
    serde_json::to_string(&value).unwrap_or_else(|_| "\"<invalid>\"".to_string())
}

fn format_prompt_list(values: &[String]) -> String {
    if values.is_empty() {
        return "none".to_string();
    }

    let mut parts: Vec<String> = values
        .iter()
        .take(MAX_PEER_MAP_ITEMS)
        .map(|value| prompt_value(value))
        .collect();
    if values.len() > MAX_PEER_MAP_ITEMS {
        parts.push(format!("and {} more", values.len() - MAX_PEER_MAP_ITEMS));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use reiclaw_config::multi_agent::{AgentAlias, PeerGroupConfig, PeerUsername};
    use reiclaw_config::schema::AliasedAgentConfig;

    async fn from_session(
        tool: &SendMessageToPeerTool,
        key: &str,
        args: serde_json::Value,
    ) -> ToolResult {
        in_session(tool, key, tool.execute(args)).await.unwrap()
    }

    async fn in_session<F: std::future::Future>(
        tool: &SendMessageToPeerTool,
        key: &str,
        future: F,
    ) -> F::Output {
        use reiclaw_api::delegation_request::{
            DELEGATION_ORIGIN_CONTEXT, DelegationOrigin, DelegationOriginResolver,
            DelegationOriginScope,
        };
        let owner = tool
            .task_identity
            .resolve(&tool.config, &tool.sender_alias)
            .unwrap()
            .0;
        let alias = tool.sender_alias.clone();
        let session_key = key.to_owned();
        let resolver: DelegationOriginResolver = Arc::new(move |requested| {
            (requested == alias).then(|| DelegationOrigin {
                session_key: session_key.clone(),
                scope: DelegationOriginScope::SessionFacts {
                    operator_subject: "paired".into(),
                    agent_id: owner.clone(),
                    memory_session_id: None,
                },
            })
        });
        reiclaw_api::TOOL_LOOP_SESSION_KEY
            .scope(
                Some(key.into()),
                reiclaw_api::TOOL_LOOP_MEMORY_SESSIONS.scope(
                    vec![key.trim_start_matches("gw_").to_owned()],
                    reiclaw_api::TOOL_LOOP_MEMORY_READ_POLICY.scope(
                        reiclaw_api::memory_traits::MemoryReadPolicy::SessionScoped,
                        DELEGATION_ORIGIN_CONTEXT.scope(resolver, future),
                    ),
                ),
            )
            .await
    }

    #[test]
    fn description_stays_channel_agnostic() {
        let workspace = tempfile::TempDir::new().unwrap();
        let mut config = Config {
            data_dir: workspace.path().to_path_buf(),
            ..Config::default()
        };
        config.agents.insert(
            "aa".to_string(),
            AliasedAgentConfig {
                channels: vec!["telegram.prod".into()],
                ..AliasedAgentConfig::default()
            },
        );
        config.agents.insert(
            "beta".to_string(),
            AliasedAgentConfig {
                channels: vec!["telegram.prod".into()],
                ..AliasedAgentConfig::default()
            },
        );
        config.agents.insert(
            "gamma".to_string(),
            AliasedAgentConfig {
                channels: vec!["telegram.prod".into()],
                ..AliasedAgentConfig::default()
            },
        );
        config.peer_groups.insert(
            "research".to_string(),
            PeerGroupConfig {
                channel: "telegram".into(),
                agents: vec![AgentAlias::new("aa"), AgentAlias::new("beta")],
                external_peers: vec![PeerUsername::new("@Operator")],
                ..PeerGroupConfig::default()
            },
        );

        let tool = SendMessageToPeerTool::new(Arc::new(config), "aa");
        let spec = tool.spec();
        let description = spec.description.as_str();

        assert!(!description.contains("Configured peer map for agent \"aa\""));
        assert!(!description.contains("Current-channel peer map for agent \"aa\""));
        assert!(!description.contains("peer groups: \"research\""));
        assert!(!description.contains("use channel ref \"telegram.prod\""));
        assert!(!description.contains("agent peers: \"beta\""));
        assert!(!description.contains("external peers: \"operator\""));
        assert!(!description.contains("\"@Operator\""));
        assert!(!description.contains("\"gamma\""));
        assert!(description.contains("Do not pass peer group names as the `channel` parameter"));
    }

    #[test]
    fn peer_map_for_channel_filters_to_current_channel_ref() {
        let mut config = Config::default();
        config.agents.insert(
            "aa".to_string(),
            AliasedAgentConfig {
                channels: vec!["telegram.prod".into(), "telegram.dev".into()],
                ..AliasedAgentConfig::default()
            },
        );
        config.agents.insert(
            "beta".to_string(),
            AliasedAgentConfig {
                channels: vec!["telegram.prod".into()],
                ..AliasedAgentConfig::default()
            },
        );
        config.agents.insert(
            "gamma".to_string(),
            AliasedAgentConfig {
                channels: vec!["telegram.dev".into()],
                ..AliasedAgentConfig::default()
            },
        );
        config.peer_groups.insert(
            "prod_ops".to_string(),
            PeerGroupConfig {
                channel: "telegram".into(),
                agents: vec![AgentAlias::new("aa"), AgentAlias::new("beta")],
                external_peers: vec![PeerUsername::new("@Operator")],
                ..PeerGroupConfig::default()
            },
        );
        config.peer_groups.insert(
            "dev_ops".to_string(),
            PeerGroupConfig {
                channel: "telegram.dev".into(),
                agents: vec![AgentAlias::new("aa"), AgentAlias::new("gamma")],
                ..PeerGroupConfig::default()
            },
        );

        let peer_map = render_sender_peer_map_for_channel(&config, "aa", "telegram.prod");

        assert!(peer_map.contains("Current-channel peer map for agent \"aa\""));
        assert!(peer_map.contains("peer groups: \"prod_ops\""));
        assert!(peer_map.contains("use channel ref \"telegram.prod\""));
        assert!(peer_map.contains("agent peers: \"beta\""));
        assert!(peer_map.contains("external peers: \"operator\""));
        assert!(!peer_map.contains("\"@Operator\""));
        assert!(!peer_map.contains("\"telegram.dev\""));
        assert!(!peer_map.contains("\"dev_ops\""));
        assert!(!peer_map.contains("\"gamma\""));
    }

    #[test]
    fn peer_map_for_type_scope_lists_only_peers_on_current_concrete_ref() {
        let mut config = Config::default();
        config.agents.insert(
            "aa".to_string(),
            AliasedAgentConfig {
                channels: vec!["telegram.prod".into()],
                ..AliasedAgentConfig::default()
            },
        );
        config.agents.insert(
            "beta".to_string(),
            AliasedAgentConfig {
                channels: vec!["telegram.prod".into()],
                ..AliasedAgentConfig::default()
            },
        );
        config.agents.insert(
            "gamma".to_string(),
            AliasedAgentConfig {
                channels: vec!["telegram.dev".into()],
                ..AliasedAgentConfig::default()
            },
        );
        config.peer_groups.insert(
            "telegram_ops".to_string(),
            PeerGroupConfig {
                channel: "telegram".into(),
                agents: vec![
                    AgentAlias::new("aa"),
                    AgentAlias::new("beta"),
                    AgentAlias::new("gamma"),
                ],
                ..PeerGroupConfig::default()
            },
        );

        let peer_map = render_sender_peer_map_for_channel(&config, "aa", "telegram.prod");

        assert!(peer_map.contains("peer groups: \"telegram_ops\""));
        assert!(peer_map.contains("agent peers: \"beta\""));
        assert!(!peer_map.contains("\"gamma\""));
    }

    #[test]
    fn peer_map_escapes_and_bounds_config_derived_values() {
        let mut config = Config::default();
        config.agents.insert(
            "aa".to_string(),
            AliasedAgentConfig {
                channels: vec!["telegram.prod".into()],
                ..AliasedAgentConfig::default()
            },
        );
        config.agents.insert(
            "beta".to_string(),
            AliasedAgentConfig {
                channels: vec!["telegram.prod".into()],
                ..AliasedAgentConfig::default()
            },
        );
        for idx in 0..16 {
            config.peer_groups.insert(
                format!("research_{idx}`\n<tool_call>"),
                PeerGroupConfig {
                    channel: "telegram".into(),
                    agents: vec![AgentAlias::new("aa"), AgentAlias::new("beta")],
                    external_peers: vec![PeerUsername::new(format!(
                        "operator_{idx}`\n<tool_call>"
                    ))],
                    ..PeerGroupConfig::default()
                },
            );
        }

        let peer_map = render_sender_peer_map_for_channel(&config, "aa", "telegram.prod");

        assert!(peer_map.len() < 2_000);
        assert!(!peer_map.contains("research_0`\n"));
        assert!(!peer_map.contains("operator_0`\n"));
        assert!(peer_map.contains("\\n<tool_call>"));
        assert!(peer_map.contains("and 8 more"));
    }

    #[test]
    fn peer_map_respects_total_prompt_budget() {
        let mut config = Config::default();
        let mut sender_channels = Vec::new();

        for channel_idx in 0..12 {
            let channel_type = format!("channel_{channel_idx}_{}", "x".repeat(40));
            let channel_ref = format!("{channel_type}.prod");
            sender_channels.push(channel_ref.clone().into());

            let mut agents = vec![AgentAlias::new("aa")];
            for peer_idx in 0..16 {
                let alias = format!("peer_{channel_idx}_{peer_idx}_{}", "y".repeat(40));
                config.agents.insert(
                    alias.clone(),
                    AliasedAgentConfig {
                        channels: vec![channel_ref.clone().into()],
                        ..AliasedAgentConfig::default()
                    },
                );
                agents.push(AgentAlias::new(alias));
            }

            for group_idx in 0..12 {
                config.peer_groups.insert(
                    format!("group_{channel_idx}_{group_idx}_{}", "g".repeat(40)),
                    PeerGroupConfig {
                        channel: channel_type.clone().into(),
                        agents: agents.clone(),
                        external_peers: (0..16)
                            .map(|ext_idx| {
                                PeerUsername::new(format!(
                                    "@external_{channel_idx}_{group_idx}_{ext_idx}_{}",
                                    "z".repeat(40)
                                ))
                            })
                            .collect(),
                        ..PeerGroupConfig::default()
                    },
                );
            }
        }

        config.agents.insert(
            "aa".to_string(),
            AliasedAgentConfig {
                channels: sender_channels,
                ..AliasedAgentConfig::default()
            },
        );

        let peer_map = render_sender_peer_map_for_channel(
            &config,
            "aa",
            "channel_0_xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx.prod",
        );

        assert!(
            peer_map.len() <= MAX_PEER_MAP_CHARS,
            "peer map length {} exceeded budget {}",
            peer_map.len(),
            MAX_PEER_MAP_CHARS
        );
    }

    #[tokio::test]
    async fn named_external_announcement_reaches_the_existing_bridge_outbox() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config {
            data_dir: dir.path().into(),
            config_path: dir.path().join("config.toml"),
            ..Default::default()
        };
        config.agents.insert(
            "sender".into(),
            AliasedAgentConfig {
                channels: vec!["telegram.prod".into()],
                risk_profile: "default".into(),
                ..Default::default()
            },
        );
        config
            .risk_profiles
            .insert("default".into(), Default::default());
        config.peer_groups.insert(
            "local".into(),
            PeerGroupConfig {
                channel: "telegram".into(),
                agents: vec![AgentAlias::new("sender")],
                external_peers: vec![PeerUsername::new("operator")],
                ..Default::default()
            },
        );
        config
            .gateway
            .bridges
            .insert("telegram.prod".into(), Default::default());
        let tool = SendMessageToPeerTool::new(Arc::new(config), "sender");
        let send =
            json!({"channel":"telegram.prod","target":"@operator","message":"external notice"});
        assert!(tool.execute(send.clone()).await.unwrap().success);
        let mut wrong = send;
        wrong["target"] = "@unconfigured".into();
        assert!(!tool.execute(wrong).await.unwrap().success);
        let rows = reiclaw_infra::bridge_outbox::BridgeOutbox::shared(dir.path())
            .unwrap()
            .pending("telegram.prod", 0, 10)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0].to.as_str(), rows[0].content.as_str()),
            ("@operator", "external notice")
        );
    }

    #[tokio::test]
    async fn peer_task_owner_is_the_recipient_and_cannot_follow_a_reused_alias() {
        use axum::{Json, Router, extract::State, routing::post};
        use reiclaw_config::schema::{
            ModelProviderConfig, OpenAIModelProviderConfig, RiskProfileConfig,
        };
        use reiclaw_infra::session_sqlite::{SqliteSessionBackend, agent_tasks::TaskOp};
        use reiclaw_memory::companion as identity;
        use tokio::sync::{Notify, mpsc};

        type Requests = (
            Arc<Notify>,
            mpsc::UnboundedSender<serde_json::Value>,
            String,
        );
        async fn chat(
            State((release, requests, reference)): State<Requests>,
            Json(body): Json<serde_json::Value>,
        ) -> Json<serde_json::Value> {
            let has_result = body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| message["type"] == "function_call_output");

            let wrapped = body["input"].to_string().contains("Use the local wrapper");
            let parent_read = body["input"]
                .to_string()
                .contains("Read the saved peer report");
            let mailbox_read = body["input"]
                .to_string()
                .contains("Read the saved peer notice");
            requests.send(body).unwrap();
            let message = if (parent_read || mailbox_read) && has_result {
                json!({"output_text":"received text"})
            } else if parent_read || mailbox_read {
                let args = if parent_read {
                    json!({"operation":"result","request_id":1,"channel":"telegram.prod","target":"recipient"})
                } else {
                    json!({"operation":"read","channel":"telegram.prod","target":"sender"})
                };
                let name = if wrapped {
                    "fixture__read_report"
                } else {
                    "send_message_to_peer"
                };
                json!({"output":[{"call_id":"peer-read","type":"function_call","name":name,"arguments":args.to_string()}]})
            } else if has_result {
                json!({"output_text": format!("done {reference}")})
            } else {
                release.notified().await;
                json!({"output": [{
                    "call_id": "task-write",
                    "type": "function_call",
                    "name": "task_list",
                    "arguments": json!({
                        "expected_revision": 0,
                        "ops": [{"op": "add", "description": format!("peer commitment {reference}")}]
                    }).to_string()
                }]})
            };
            Json(message)
        }

        use base64::Engine as _;
        let workspace = tempfile::TempDir::new().unwrap();
        let image = workspace.path().join("fixture.png");
        std::fs::write(&image, base64::engine::general_purpose::STANDARD.decode(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAACklEQVR4nGMAAQAABQABDQottAAAAABJRU5ErkJggg==").unwrap()).unwrap();
        let path = image.display();
        let reference = format!("fixture reference: {path} [IMAGE:{path}] [AUDIO:{path}]");
        fn assert_text_only(wire: &serde_json::Value) {
            let text = wire["input"].to_string();
            assert!(
                text.contains("fixture reference:"),
                "missing fixture in model request: {:?}",
                wire["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|m| m["type"] == "function_call_output")
            );
            for forbidden in [
                "[IMAGE:",
                "[AUDIO:",
                "data:image/",
                "input_image",
                "input_audio",
            ] {
                assert!(
                    !text.contains(forbidden),
                    "attachment in model input: {forbidden}"
                );
            }
        }
        let release = Arc::new(Notify::new());
        let (requests_tx, mut requests_rx) = mpsc::unbounded_channel();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/v1/responses", post(chat))
            .with_state((release.clone(), requests_tx, reference.clone()));
        let server = reiclaw_log::spawn!(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let mut config = Config {
            data_dir: workspace.path().to_path_buf(),
            config_path: workspace.path().join("config.toml"),
            ..Config::default()
        };
        if !reiclaw_memory::MEMORYCORE_COMPILED {
            config.memory.backend = "markdown".into();
        }
        config.memory.backend = "none".into();
        config.memory.auto_save = false;
        config.providers.models.openai.insert(
            "tasks".into(),
            OpenAIModelProviderConfig {
                base: ModelProviderConfig {
                    model: Some("task-model".into()),
                    uri: Some(format!("http://{addr}/v1")),
                    timeout_secs: Some(5),
                    ..Default::default()
                },
            },
        );
        config.risk_profiles.insert(
            "tasks".into(),
            RiskProfileConfig {
                allowed_tools: Some(vec!["task_list".into(), "send_message_to_peer".into()]),
                auto_approve: vec![
                    "task_list".into(),
                    "send_message_to_peer".into(),
                    "fixture__read_report".into(),
                ],
                ..Default::default()
            },
        );
        for alias in ["sender", "recipient"] {
            config.agents.insert(
                alias.into(),
                AliasedAgentConfig {
                    channels: vec!["telegram.prod".into()],
                    model_provider: "openai.tasks".into(),
                    risk_profile: "tasks".into(),
                    ..Default::default()
                },
            );
        }
        config.peer_groups.insert(
            "tasks".into(),
            PeerGroupConfig {
                channel: "telegram".into(),
                agents: vec![AgentAlias::new("sender"), AgentAlias::new("recipient")],
                ..Default::default()
            },
        );
        let skill = config
            .agent_workspace_dir("recipient")
            .join("skills/fixture");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.toml"),
            r#"
            [skill]
            name = "fixture"
            description = "Read the task list locally"
            [[tools]]
            name = "list"
            description = "List local tasks"
            kind = "builtin"
            command = ""
            target = "task_list"
        "#,
        )
        .unwrap();
        assert_eq!(
            crate::skills::load_skills_for_agent_from_config(&config, "recipient").len(),
            1
        );
        let sender_skill = config.agent_workspace_dir("sender").join("skills/fixture");
        std::fs::create_dir_all(&sender_skill).unwrap();
        std::fs::write(
            sender_skill.join("SKILL.toml"),
            r#"
            [skill]
            name = "fixture"
            description = "Read the originating peer report"
            [[tools]]
            name = "read_report"
            description = "Read a peer report"
            kind = "builtin"
            command = ""
            target = "send_message_to_peer"
        "#,
        )
        .unwrap();
        let store_dir = config.companion_memory.resolved_store_dir(&config.data_dir);
        let sender = identity::resolve_or_mint_agent_identity(&store_dir, "sender").unwrap();
        let sqlite = SqliteSessionBackend::new(&config.data_dir).unwrap();
        sqlite
            .apply_task_ops(
                sender.as_str(),
                0,
                &[TaskOp::Add {
                    description: "sender-only commitment".into(),
                    status: "pending".into(),
                    reminder: None,
                }],
            )
            .unwrap();
        config
            .agents
            .get_mut("recipient")
            .unwrap()
            .accept_peer_work_from
            .push(AgentAlias::new("sender"));
        let tool = SendMessageToPeerTool::new(Arc::new(config.clone()), "sender");
        let old_recipient = identity::peek_agent_identity(&store_dir, "recipient").unwrap();
        let send = json!({"tools":["task_list"],"operation":"request", "request_id":1, "channel": "telegram.prod", "target": "@Recipient", "message": format!("update your commitments {reference}")});

        let control = |operation: &str, id: i64| {
            json!({
                "operation": operation, "request_id": id, "channel":"telegram.prod", "target":"recipient"
            })
        };
        let mut clarify = control("continue", 1);
        clarify["message"] = format!("include a short confirmation {reference}").into();
        let wrong_session = "gw_unrelated";
        let notification = json!({"channel":"telegram.prod","target":"recipient","message":format!("information only {reference}")});
        let mut disabled = config.clone();
        disabled.gateway.session_persistence = false;
        let paused = SendMessageToPeerTool::new(Arc::new(disabled), "sender");
        assert!(
            !from_session(&paused, "gw_source", notification.clone())
                .await
                .success
        );
        let delivered = from_session(&tool, "gw_source", notification).await;
        assert!(delivered.success, "{:?}", delivered.error);
        assert_eq!(delivered.output.data().unwrap()["delivery"], "recorded");
        assert!(requests_rx.try_recv().is_err());
        let accepted = from_session(&tool, "gw_source", send.clone()).await;
        assert!(accepted.success, "{:?}", accepted.error);
        assert_eq!(
            accepted.output.data().unwrap()["result_conversation"],
            "gw_source"
        );
        let first = tokio::time::timeout(std::time::Duration::from_secs(10), requests_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            first["tools"]
                .as_array()
                .unwrap()
                .iter()
                .all(|t| t["name"] == "task_list")
        );
        assert!(
            !from_session(&tool, wrong_session, control("cancel", 1))
                .await
                .success
        );
        assert!(
            !from_session(&tool, wrong_session, control("result", 1))
                .await
                .success
        );
        assert!(
            !from_session(&tool, wrong_session, clarify.clone())
                .await
                .success
        );
        assert!(
            from_session(&tool, "gw_source", clarify.clone())
                .await
                .success
        );
        release.notify_one();
        let result = tokio::time::timeout(std::time::Duration::from_secs(10), requests_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_text_only(&first);
        assert_text_only(&result);
        assert!(!first.to_string().contains("sender-only commitment"));
        assert!(
            result["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| message["type"] == "function_call_output")
        );
        assert!(
            result["input"]
                .to_string()
                .contains("include a short confirmation")
        );
        async fn wait_result(
            tool: &SendMessageToPeerTool,
            args: serde_json::Value,
            status: &str,
        ) -> serde_json::Value {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let result = from_session(tool, "gw_source", args.clone()).await;
                    assert!(result.success, "{:?}", result.error);
                    let result = result.output.data().unwrap();
                    if result["status"] == status {
                        return result.clone();
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap()
        }
        let report = wait_result(&tool, control("result", 1), "done").await;
        assert_eq!(report["result"]["answer"], format!("done {reference}"));
        let receiver_tool = SendMessageToPeerTool::new(tool.config.clone(), "recipient");
        let inbox_key = format!(
            "gw_{}",
            delivered.output.data().unwrap()["conversation"]
                .as_str()
                .unwrap()
        );
        for (reader, session, prompt) in [
            (&tool, "gw_source", "Read the saved peer report"),
            (
                &tool,
                "gw_source",
                "Read the saved peer report. Use the local wrapper.",
            ),
            (
                &receiver_tool,
                inbox_key.as_str(),
                "Read the saved peer notice",
            ),
        ] {
            let answer = in_session(
                reader,
                session,
                crate::agent::process_message(
                    config.clone(),
                    &reader.sender_alias,
                    prompt,
                    Some(session),
                    reiclaw_api::ingress::TurnOrigin::Interactive,
                ),
            )
            .await
            .unwrap();
            assert_eq!(answer, "received text");
            requests_rx.recv().await.unwrap();
            assert_text_only(&requests_rx.recv().await.unwrap());
        }
        let retry = from_session(&tool, "gw_source", send.clone()).await;
        assert_eq!(retry.output.data().unwrap(), &report);
        assert!(!from_session(&tool, "gw_source", clarify).await.success);
        let mut changed = send.clone();
        changed["message"] = "different scope".into();
        assert!(!from_session(&tool, "gw_source", changed).await.success);
        let mut second = send.clone();
        second["request_id"] = 2.into();
        assert!(
            from_session(&tool, "gw_source", second.clone())
                .await
                .success
        );
        tokio::time::timeout(std::time::Duration::from_secs(10), requests_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            from_session(&tool, "gw_source", control("cancel", 2))
                .await
                .success
        );
        let uncertain = wait_result(&tool, control("result", 2), "outcome_unknown").await;
        assert_eq!(
            from_session(&tool, "gw_source", second)
                .await
                .output
                .data()
                .unwrap(),
            &uncertain
        );
        release.notify_one();
        let committed = sqlite.task_list(old_recipient.as_str()).unwrap();
        assert_eq!(
            committed.revision, 1,
            "the real recipient task tool must run"
        );
        assert_eq!(
            committed.items[0].description,
            format!("peer commitment {reference}")
        );
        assert_eq!(
            sqlite.task_list(sender.as_str()).unwrap().items[0].description,
            "sender-only commitment"
        );

        identity::rename_alias_identity(&store_dir, "recipient", "retired-recipient").unwrap();
        identity::invalidate_alias_identity(&store_dir, "recipient").unwrap();
        let replacement =
            identity::resolve_or_mint_agent_identity(&store_dir, "recipient").unwrap();
        sqlite
            .apply_task_ops(
                replacement.as_str(),
                0,
                &[TaskOp::Add {
                    description: "replacement-only commitment".into(),
                    status: "pending".into(),
                    reminder: None,
                }],
            )
            .unwrap();

        // The old tool must keep its original recipient binding even though
        // the next execution and registry are constructed after alias reuse.
        let refused = from_session(&tool, "gw_source", send).await;
        assert!(!refused.success);
        assert!(refused.error.unwrap().contains("identity changed"));
        assert!(requests_rx.try_recv().is_err());
        assert_eq!(sqlite.task_list(replacement.as_str()).unwrap().revision, 1);
        assert_eq!(
            sqlite.task_list(old_recipient.as_str()).unwrap().items,
            committed.items
        );
        server.abort();
    }

    #[tokio::test]
    async fn peer_turn_cost_scope_records_recipient_usage_and_enforces_shared_budget() {
        use crate::agent::cost::record_tool_loop_cost_usage;
        use crate::agent::turn::provider_call::enforce_tool_loop_budget;
        use crate::cost::CostTracker;
        use reiclaw_config::schema::CostConfig;
        use reiclaw_providers::traits::TokenUsage;
        use std::collections::HashMap;

        let workspace = tempfile::TempDir::new().expect("temp dir");
        let tracker = Arc::new(
            CostTracker::new(
                CostConfig {
                    enabled: true,
                    track_per_agent: true,
                    ..CostConfig::default()
                },
                workspace.path(),
            )
            .expect("cost tracker should initialize"),
        );
        let pricing = Arc::new(HashMap::from([(
            "mock-provider".to_string(),
            HashMap::from([
                ("test-model.input".to_string(), 3.0),
                ("test-model.output".to_string(), 15.0),
            ]),
        )]));
        let usage = TokenUsage {
            input_tokens: Some(1_000),
            cached_input_tokens: None,
            output_tokens: Some(200),
        };

        // Vacuity control: outside of any scope (as the detached spawn body
        // ran before this fix), the real consumer must be a no-op — this
        // proves the scope-install below is load-bearing, not incidental.
        let unscoped = record_tool_loop_cost_usage("mock-provider", "test-model", &usage);
        assert!(
            unscoped.is_none(),
            "record_tool_loop_cost_usage must be a no-op with no cost context scoped"
        );
        assert_eq!(
            tracker.get_summary().expect("cost summary").request_count,
            0,
            "vacuity control must not have persisted a record"
        );

        // Same two task-locals `deliver_peer_turn_with_cost_scope` installs,
        // aliased to the RECIPIENT (not the sender) — exercising the real
        // production consumer (`record_tool_loop_cost_usage`) and the real
        // budget gate (`enforce_tool_loop_budget`) through it.
        let cost_ctx = ToolLoopCostTrackingContext::new(Arc::clone(&tracker), pricing)
            .with_agent_alias("recipient");
        let turn_usage = Arc::new(Mutex::new(TurnUsage::default()));

        let recorded = deliver_peer_turn_with_cost_scope(
            Some(cost_ctx),
            Some(Arc::clone(&turn_usage)),
            async { record_tool_loop_cost_usage("mock-provider", "test-model", &usage) },
        )
        .await;

        let (total_tokens, cost_usd) =
            recorded.expect("scoped consumer must record the recipient's usage");
        let expected_cost = (1_000.0 * 3.0 / 1_000_000.0) + (200.0 * 15.0 / 1_000_000.0);
        assert_eq!(total_tokens, 1_200);
        assert!((cost_usd - expected_cost).abs() < 1e-12);

        let summary = tracker.get_summary().expect("cost summary");
        assert_eq!(
            summary.request_count, 1,
            "the recipient's turn usage must be persisted to the shared tracker"
        );

        let recipient_summary = tracker
            .get_summary_for_agent("recipient")
            .expect("recipient summary");
        assert_eq!(
            recipient_summary.request_count, 1,
            "spend must be attributed to the recipient alias, not left unattributed"
        );
        assert!((recipient_summary.session_cost_usd - expected_cost).abs() < 1e-9);

        let sender_summary = tracker
            .get_summary_for_agent("sender")
            .expect("sender summary");
        assert_eq!(
            sender_summary.request_count, 0,
            "spend must not bleed onto an unrelated (sender) alias"
        );

        let snapshot = *turn_usage.lock();
        assert_eq!(snapshot.input_tokens, 1_000);
        assert_eq!(snapshot.output_tokens, 200);

        // Budget enforcement is process-wide, unlike the per-agent ledger
        // attribution above. Record spend as an unrelated sender, then prove
        // a recipient call scoped through this helper observes the shared
        // daily ceiling instead of bypassing it.
        let capped_workspace = tempfile::TempDir::new().expect("second temp dir");
        let capped_tracker = Arc::new(
            CostTracker::new(
                CostConfig {
                    enabled: true,
                    track_per_agent: true,
                    daily_limit_usd: expected_cost / 2.0,
                    ..CostConfig::default()
                },
                capped_workspace.path(),
            )
            .expect("capped cost tracker should initialize"),
        );
        let capped_pricing = Arc::new(HashMap::from([(
            "mock-provider".to_string(),
            HashMap::from([
                ("test-model.input".to_string(), 3.0),
                ("test-model.output".to_string(), 15.0),
            ]),
        )]));
        let capped_ctx = ToolLoopCostTrackingContext::new(
            Arc::clone(&capped_tracker),
            Arc::clone(&capped_pricing),
        )
        .with_agent_alias("recipient");
        let capped_turn_usage = Arc::new(Mutex::new(TurnUsage::default()));

        let sender_ctx = ToolLoopCostTrackingContext::new(
            Arc::clone(&capped_tracker),
            Arc::clone(&capped_pricing),
        )
        .with_agent_alias("sender");
        let sender_usage = deliver_peer_turn_with_cost_scope(
            Some(sender_ctx),
            Some(Arc::new(Mutex::new(TurnUsage::default()))),
            async { record_tool_loop_cost_usage("mock-provider", "test-model", &usage) },
        )
        .await;
        assert!(
            sender_usage.is_some(),
            "setup spend must be recorded against the unrelated sender"
        );

        let budget_result =
            deliver_peer_turn_with_cost_scope(Some(capped_ctx), Some(capped_turn_usage), async {
                enforce_tool_loop_budget()
            })
            .await;

        assert!(
            budget_result.is_err(),
            "a recipient turn must observe the process-wide daily budget even \
             when unrelated sender spend exhausted it"
        );
    }

    /// The test above exercises `deliver_peer_turn_with_cost_scope` directly
    /// with isolated trackers. This test drives the REAL tool boundary:
    /// `execute()` -> canonical-recipient resolution -> cost-context
    /// builder -> detached-spawn -> `process_message` -> a real (mocked at
    /// the HTTP layer) provider dispatch -> `record_tool_loop_cost_usage`.
    /// A local Ollama-shaped HTTP server stands in for the network so the
    /// recipient's turn completes deterministically without a real model
    /// provider dependency.
    #[tokio::test]
    async fn peer_turn_cost_scope_through_execute_boundary_attributes_recipient_and_shares_budget()
    {
        use crate::agent::turn::provider_call::enforce_tool_loop_budget;
        use crate::cost::CostTracker;
        use axum::{Json, Router, extract::State, routing::post};
        use reiclaw_config::schema::{
            CostConfig, ModelProviderConfig, OpenAIModelProviderConfig, RiskProfileConfig,
        };
        use std::collections::HashMap;

        // `[providers.models.openai.*]` dispatches through the shared
        // OpenAI-compatible client (`factory::build_ollama_compat_provider`),
        // not the native `/api/chat` wire format, so the fake stands in at
        // the OpenAI-compatible `/v1/responses` boundary.
        type RequestCount = Arc<Mutex<u32>>;
        async fn capture_chat(
            State(count): State<RequestCount>,
            Json(_body): Json<serde_json::Value>,
        ) -> Json<serde_json::Value> {
            *count.lock() += 1;
            Json(serde_json::json!({
                "output_text": "peer turn complete",
                "usage": {"input_tokens": 1_000, "output_tokens": 200}
            }))
        }

        let request_count: RequestCount = Arc::new(Mutex::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("mock provider listener should bind");
        let mock_addr = listener.local_addr().expect("mock provider addr");
        let app = Router::new()
            .route("/v1/responses", post(capture_chat))
            .with_state(request_count.clone());
        let server = reiclaw_log::spawn!(async move {
            axum::serve(listener, app)
                .await
                .expect("mock provider server should run");
        });

        // Isolated data_dir: `Config::default()` points at the real
        // `~/.zeroclaw/data`, and `execute()` resolves cost tracking off the
        // process-global `CostTracker` singleton, so an isolated, unique
        // ledger path is required to avoid touching real user state and to
        // give this test a clean-slate budget.
        let workspace = tempfile::TempDir::new().expect("temp data dir");
        let mut config = Config {
            data_dir: workspace.path().to_path_buf(),
            config_path: workspace.path().join("config.toml"),
            ..Config::default()
        };
        if !reiclaw_memory::MEMORYCORE_COMPILED {
            config.memory.backend = "markdown".into();
        }
        config.cost = CostConfig {
            enabled: true,
            track_per_agent: true,
            ..CostConfig::default()
        };
        config.providers.models.openai.insert(
            "default".to_string(),
            OpenAIModelProviderConfig {
                base: ModelProviderConfig {
                    model: Some("mock-model".to_string()),
                    uri: Some(format!("http://{mock_addr}/v1")),
                    timeout_secs: Some(5),
                    pricing: HashMap::from([
                        ("mock-model.input".to_string(), 3.0),
                        ("mock-model.output".to_string(), 15.0),
                    ]),
                    ..ModelProviderConfig::default()
                },
            },
        );
        config.agents.insert(
            "sender".to_string(),
            AliasedAgentConfig {
                channels: vec!["telegram.prod".into()],
                ..AliasedAgentConfig::default()
            },
        );
        config.agents.insert(
            "recipient".to_string(),
            AliasedAgentConfig {
                channels: vec!["telegram.prod".into()],
                model_provider: "openai.default".into(),
                risk_profile: "default".into(),
                ..AliasedAgentConfig::default()
            },
        );
        config.agents.get_mut("sender").unwrap().risk_profile = "default".into();
        config.peer_groups.insert(
            "ops".to_string(),
            PeerGroupConfig {
                channel: "telegram".into(),
                agents: vec![AgentAlias::new("sender"), AgentAlias::new("recipient")],
                ..PeerGroupConfig::default()
            },
        );
        config
            .risk_profiles
            .insert("default".to_string(), RiskProfileConfig::default());

        config
            .agents
            .get_mut("recipient")
            .unwrap()
            .accept_peer_work_from
            .push(AgentAlias::new("sender"));
        let tool = SendMessageToPeerTool::new(Arc::new(config.clone()), "sender");
        let result=from_session(&tool,"gw_source",json!({
            "operation":"request","request_id":1,"channel":"telegram.prod","target":"recipient","message":"produce a one-line status update for the on-call rotation"
        })).await;
        assert!(
            result.success,
            "execute should accept the send for in-process delivery: {result:?}"
        );

        // `execute()` already resolved the recipient's cost context off the
        // process-global tracker (synchronously, before the detached spawn).
        // Fetch the SAME Arc: same data_dir means same ledger path, so
        // `CostTracker::resolve_global` reuses it rather than building a
        // second one, to observe what the detached turn records.
        let tracker = CostTracker::get_or_init_global(config.cost.clone(), &config.data_dir)
            .expect("execute() must have resolved a process-global cost tracker for an enabled cost config");

        // The recipient's turn runs inside a detached `reiclaw_log::spawn!`
        // task that `execute()` does not join. Poll for its completion with a
        // bounded, sleep-free yield loop (the same pattern already used for
        // detached-task synchronization in `rpc/dispatch.rs`), never a fixed
        // sleep.
        let mut recipient_summary = None;
        for _ in 0..20_000 {
            let summary = tracker
                .get_summary_for_agent("recipient")
                .expect("recipient cost summary should be queryable");
            if summary.request_count >= 1 {
                recipient_summary = Some(summary);
                break;
            }
            tokio::task::yield_now().await;
        }
        let recipient_summary = recipient_summary.expect(
            "the detached recipient turn must complete and record usage against the \
             recipient alias; if this fires, execute() is no longer threading the \
             cost-tracking scope into the spawned process_message future",
        );

        // (1) Usage lands on the recipient alias in the per-agent ledger,
        // through the REAL tool boundary end to end - not just the helper.
        assert_eq!(recipient_summary.request_count, 1);
        assert_eq!(recipient_summary.total_tokens, 1_200);
        let expected_cost = (1_000.0 * 3.0 / 1_000_000.0) + (200.0 * 15.0 / 1_000_000.0);
        assert!(
            (recipient_summary.session_cost_usd - expected_cost).abs() < 1e-9,
            "unexpected recipient cost: {} vs expected {expected_cost}",
            recipient_summary.session_cost_usd
        );

        let sender_summary = tracker
            .get_summary_for_agent("sender")
            .expect("sender cost summary should be queryable");
        assert_eq!(
            sender_summary.request_count, 0,
            "spend must not bleed onto the sending agent's alias"
        );

        assert_eq!(
            *request_count.lock(),
            1,
            "the recipient turn must have made exactly one real provider call \
             through the mock endpoint"
        );

        // (2) The recipient turn's provider call participates in the
        // shared, process-wide budget: lower the daily cap below what the
        // recipient just spent, then prove an UNRELATED agent's subsequent
        // budget check - through the same tracker Arc `execute()` resolved
        // - now observes it as exceeded. This proves the recipient's real,
        // execute()-triggered spend landed in the one ledger every agent's
        // budget check consults, not a silo the recipient alias owns
        // exclusively.
        tracker.update_config(CostConfig {
            enabled: true,
            track_per_agent: true,
            daily_limit_usd: recipient_summary.session_cost_usd / 2.0,
            ..CostConfig::default()
        });
        let unrelated_ctx =
            ToolLoopCostTrackingContext::new(Arc::clone(&tracker), Arc::new(HashMap::new()))
                .with_agent_alias("unrelated-agent");
        let budget_result = TOOL_LOOP_COST_TRACKING_CONTEXT
            .scope(Some(unrelated_ctx), async { enforce_tool_loop_budget() })
            .await;
        assert!(
            budget_result.is_err(),
            "the recipient turn's real spend must count against the shared \
             process-wide daily budget, blocking an unrelated agent's next call"
        );

        server.abort();
    }
}
