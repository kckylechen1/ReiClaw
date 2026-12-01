//! End-to-end tests for the multi-agent runtime.

use tempfile::TempDir;

#[tokio::test]
async fn two_agents_on_one_install_have_isolated_memory() {
    use reiclaw_config::schema::{AliasedAgentConfig, Config, RiskProfileConfig};

    let tmp = TempDir::new().unwrap();
    let install_root = tmp.path();
    let mut cfg = Config {
        data_dir: install_root.join("data"),
        config_path: install_root.join("config.toml"),
        ..Config::default()
    };
    std::fs::create_dir_all(&cfg.data_dir).unwrap();
    cfg.risk_profiles
        .insert("default".into(), RiskProfileConfig::default());
    cfg.providers.models.openai.insert(
        "default".to_string(),
        reiclaw_config::schema::OpenAIModelProviderConfig::default(),
    );
    for alias in ["alpha", "beta"] {
        cfg.agents.insert(
            alias.to_string(),
            AliasedAgentConfig {
                model_provider: "openai.default".into(),
                risk_profile: "default".into(),
                ..AliasedAgentConfig::default()
            },
        );
    }

    let alpha_mem = reiclaw_memory::create_memory_for_agent(&cfg, "alpha", None)
        .await
        .expect("per-agent memory for alpha");
    let beta_mem = reiclaw_memory::create_memory_for_agent(&cfg, "beta", None)
        .await
        .expect("per-agent memory for beta");

    alpha_mem
        .store(
            "alpha-key",
            "alpha owns this row",
            reiclaw_memory::MemoryCategory::Core,
            None,
        )
        .await
        .expect("alpha store");
    beta_mem
        .store(
            "beta-key",
            "beta owns this row",
            reiclaw_memory::MemoryCategory::Core,
            None,
        )
        .await
        .expect("beta store");

    // Alpha cannot see beta's row through the wrapper's allowlist
    // filter (read_memory_from is empty by default).
    let alpha_recall = alpha_mem
        .recall("beta-key", 10, None, None, None)
        .await
        .expect("alpha recall");
    assert!(
        !alpha_recall.iter().any(|e| e.key == "beta-key"),
        "alpha must not see beta-attributed rows when read_memory_from is empty"
    );

    // Symmetric: beta cannot see alpha's row.
    let beta_recall = beta_mem
        .recall("alpha-key", 10, None, None, None)
        .await
        .expect("beta recall");
    assert!(
        !beta_recall.iter().any(|e| e.key == "alpha-key"),
        "beta must not see alpha-attributed rows when read_memory_from is empty"
    );

    // Each can recall its own row.
    let alpha_self = alpha_mem
        .recall("alpha-key", 10, None, None, None)
        .await
        .expect("alpha self-recall");
    assert!(
        alpha_self.iter().any(|e| e.key == "alpha-key"),
        "agent must always recall its own rows"
    );
}

async fn deliver_from_alpha(
    tool: &reiclaw_runtime::tools::SendMessageToPeerTool,
    args: serde_json::Value,
) -> reiclaw_api::tool::ToolResult {
    use reiclaw_api::delegation_request::{
        DELEGATION_ORIGIN_CONTEXT, DelegationOrigin, DelegationOriginScope,
    };
    use reiclaw_api::tool::Tool;

    DELEGATION_ORIGIN_CONTEXT
        .scope(
            std::sync::Arc::new(|alias| {
                (alias == "alpha").then(|| DelegationOrigin {
                    session_key: "gw_alpha_source".into(),
                    scope: DelegationOriginScope::SourceOnly,
                })
            }),
            tool.execute(args),
        )
        .await
        .expect("execute returns Ok with a structured result")
}

#[tokio::test]
async fn peer_group_routes_messages_only_within_resolved_peer_set() {
    use reiclaw_config::multi_agent::{AgentAlias, PeerGroupConfig, PeerUsername};
    use reiclaw_config::providers::ChannelRef;
    use reiclaw_config::schema::{AliasedAgentConfig, Config, RiskProfileConfig};
    use reiclaw_runtime::peers::resolve_peer_set;
    use reiclaw_runtime::tools::SendMessageToPeerTool;
    use serde_json::json;
    use std::sync::Arc;

    let tmp = TempDir::new().unwrap();
    let mut cfg = Config {
        data_dir: tmp.path().to_path_buf(),
        config_path: tmp.path().join("config.toml"),
        ..Default::default()
    };
    cfg.risk_profiles
        .insert("research-floor".into(), RiskProfileConfig::default());
    for alias in ["alpha", "beta", "gamma"] {
        let mut agent = AliasedAgentConfig {
            risk_profile: "research-floor".into(),
            ..AliasedAgentConfig::default()
        };
        agent.channels.push(ChannelRef::from("telegram.prod"));
        cfg.agents.insert(alias.to_string(), agent);
    }
    cfg.peer_groups.insert(
        "research".into(),
        PeerGroupConfig {
            // Legacy channel type-wide binding remains accepted.
            channel: "telegram".into(),
            agents: vec![AgentAlias::from("alpha"), AgentAlias::from("beta")],
            external_peers: vec![PeerUsername::from("operator")],
            ignore: vec![],
            ..Default::default()
        },
    );

    let alpha_peers = resolve_peer_set(&cfg, "alpha");
    assert!(
        alpha_peers.is_known_peer("telegram", "beta"),
        "alpha must recognize peer beta for outbound dispatch on type `telegram`"
    );
    assert!(
        alpha_peers.is_known_peer("telegram", "@Operator"),
        "alpha must recognize external peer (case + @ normalized) for outbound on type `telegram`"
    );
    assert!(
        !alpha_peers.is_known_peer("telegram", "gamma"),
        "alpha must NOT recognize gamma for outbound — gamma is not on the peer group"
    );

    let gamma_peers = resolve_peer_set(&cfg, "gamma");
    assert_eq!(
        gamma_peers,
        reiclaw_runtime::peers::ResolvedPeers::default(),
        "gamma is on no peer group; resolved set is empty"
    );

    let cfg = Arc::new(cfg);
    let tool = SendMessageToPeerTool::new(cfg.clone(), "alpha");

    let to_gamma = deliver_from_alpha(
        &tool,
        json!({
            "channel": "telegram.prod",
            "target": "gamma",
            "message": "hi"
        }),
    )
    .await;
    assert!(!to_gamma.success, "send to non-peer must be rejected");
    assert!(
        to_gamma
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("resolved peer set"),
        "rejection must name the peer-set check (not a delivery failure), got: {:?}",
        to_gamma.error
    );

    let to_beta = deliver_from_alpha(
        &tool,
        json!({
            "channel": "telegram.prod",
            "target": "beta",
            "message": "hi"
        }),
    )
    .await;
    assert!(
        to_beta.success,
        "in-process peer delivery must return success without blocking the sender, got: {to_beta:?}"
    );
    assert!(
        to_beta.output.contains("in-process"),
        "in-process delivery output must name its routing path so the agent can reason about delivery semantics, got: {:?}",
        to_beta.output
    );
}

#[tokio::test]
async fn peer_group_dotted_channel_refs_remain_alias_scoped_for_dispatch() {
    use reiclaw_config::multi_agent::{AgentAlias, PeerGroupConfig};
    use reiclaw_config::providers::ChannelRef;
    use reiclaw_config::schema::{AliasedAgentConfig, Config, RiskProfileConfig};
    use reiclaw_runtime::peers::resolve_peer_set;
    use reiclaw_runtime::tools::SendMessageToPeerTool;
    use serde_json::json;
    use std::sync::Arc;

    let tmp = TempDir::new().unwrap();
    let mut cfg = Config {
        data_dir: tmp.path().to_path_buf(),
        config_path: tmp.path().join("config.toml"),
        ..Default::default()
    };
    cfg.risk_profiles
        .insert("research-floor".into(), RiskProfileConfig::default());
    for alias in ["alpha", "beta"] {
        let mut agent = AliasedAgentConfig {
            risk_profile: "research-floor".into(),
            ..AliasedAgentConfig::default()
        };
        agent.channels.push(ChannelRef::from("telegram.prod"));
        agent.channels.push(ChannelRef::from("telegram.dev"));
        cfg.agents.insert(alias.to_string(), agent);
    }
    cfg.peer_groups.insert(
        "research-prod".into(),
        PeerGroupConfig {
            channel: "telegram.prod".into(),
            agents: vec![AgentAlias::from("alpha"), AgentAlias::from("beta")],
            external_peers: vec![],
            ignore: vec![],
            ..Default::default()
        },
    );

    let alpha_peers = resolve_peer_set(&cfg, "alpha");
    assert!(alpha_peers.is_known_peer("telegram.prod", "beta"));
    assert!(
        !alpha_peers.is_known_peer("telegram.dev", "beta"),
        "alias-scoped peer groups must not broaden to sibling channel aliases"
    );

    let cfg = Arc::new(cfg);
    let tool = SendMessageToPeerTool::new(cfg, "alpha");
    let prod = deliver_from_alpha(
        &tool,
        json!({
            "channel": "telegram.prod",
            "target": "beta",
            "message": "hi"
        }),
    )
    .await;
    assert!(
        prod.success,
        "exact alias dispatch should succeed: {prod:?}"
    );

    let dev = deliver_from_alpha(
        &tool,
        json!({
            "channel": "telegram.dev",
            "target": "beta",
            "message": "hi"
        }),
    )
    .await;
    assert!(
        !dev.success,
        "sibling alias dispatch must not inherit telegram.prod peers"
    );
}
