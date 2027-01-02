use super::*;
use tempfile::TempDir;

const BASE: &str = r#"schema_version = 3
[security]
[security_ops]
# Keep this note
[pacing]
step_timeout_secs = 30
"#;

fn fixture(source: &str) -> (TempDir, ConfigManageTool) {
    let dir = TempDir::new().unwrap();
    let mut root = parse_current(source).unwrap();
    root.config_path = dir.path().join("config.toml");
    root.data_dir = dir.path().join("data");
    fs::write(&root.config_path, source).unwrap();
    let tool = ConfigManageTool::for_install(
        Arc::new(root),
        None,
        Arc::new(SecurityPolicy::default()),
        "main",
    )
    .unwrap();
    (dir, tool)
}

fn edit(action: &str, path: &str, value: &str) -> Value {
    json!({"action":action,"changes":[{"path":path,"value":value}]})
}

async fn run(tool: &ConfigManageTool, args: Value) -> Value {
    let result = tool.execute(args).await.unwrap();
    assert!(result.success, "{:?}", result.error);
    result.output.data().unwrap().clone()
}

#[tokio::test]
async fn preview_apply_and_rollback() {
    let (_dir, tool) = fixture(BASE);
    let path = "pacing.step_timeout_secs";
    let preview = run(&tool, edit("preview", "pacing.step-timeout-secs", "60")).await;
    assert_eq!(preview["changes"][0]["path"], path);
    assert_eq!(preview["changes"][0]["previous"], "30");
    assert_eq!(preview["changes"][0]["proposed"], "60");
    assert_eq!(preview["changes"][0]["activation"], RESTART);
    assert_eq!(fs::read_to_string(&tool.root.config_path).unwrap(), BASE);
    assert!(!tool.root.data_dir.exists());
    let receipt = run(&tool, edit("apply", path, "60")).await;
    assert_eq!(receipt["activation"], RESTART);
    assert_eq!(receipt["applied"], json!([path]));
    let after = fs::read_to_string(&tool.root.config_path).unwrap();
    assert!(after.contains("# Keep this note"));
    assert_eq!(
        parse_current(&after).unwrap().pacing.step_timeout_secs,
        Some(60)
    );
    let listing = run(&tool, json!({"action":"snapshots"})).await;
    assert_eq!(
        listing["snapshots"][0]["snapshot_id"],
        receipt["snapshot_id"]
    );
    let dir = tool.root.data_dir.join("state/config-backups");
    let backup = dir.join(format!("{}.toml", receipt["snapshot_id"].as_str().unwrap()));
    assert_eq!(fs::read_to_string(&backup).unwrap(), BASE);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| p.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&backup), 0o600);
        assert_eq!(mode(&tool.root.config_path), 0o600);
    }
    let rolled = run(&tool, json!({"action":"rollback"})).await;
    assert_eq!(fs::read_to_string(&tool.root.config_path).unwrap(), BASE);
    assert_eq!(
        fs::read_to_string(dir.join(format!("{}.toml", rolled["snapshot_id"].as_str().unwrap())))
            .unwrap(),
        after
    );
}

async fn refused(tool: &ConfigManageTool, args: Value, code: &str) {
    let result = tool.execute(args).await.unwrap();
    assert!(!result.success);
    assert_eq!(result.output.data().unwrap()["code"], code);
    assert_eq!(result.output.data().unwrap()["valid"], false);
}

#[tokio::test]
async fn inspect_masks_secrets_and_reports_disk_drift() {
    let input = format!(
        r#"{BASE}
[providers.models.openai.main]
api_key = "model-credential"
model = "enc2:ciphertext"
[channels.telegram.main]
bot_token = "bot-credential"
[tachi.harnesses]
runner = "vault:hidden"
"#
    );
    let (_dir, tool) = fixture(&input);
    fs::write(&tool.root.config_path, input.replace("= 30", "= 45")).unwrap();
    let list = run(&tool, json!({"action":"list"})).await;
    assert_eq!(list["exists"], true);
    assert_eq!(list["drift"], true);
    for raw in ["model-credential", "bot-credential", "enc2:", "vault:"] {
        assert!(!list.to_string().contains(raw));
    }
    for path in [
        "providers.models.openai.main.api_key",
        "providers.models.openai.main.model",
        "channels.telegram.main.bot_token",
        "tachi.harnesses.runner",
    ] {
        let field = list["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == path)
            .unwrap();
        assert_eq!(field["value"], MASKED_SECRET);
        assert_eq!(field["on_disk"], MASKED_SECRET);
    }
    let pacing = run(
        &tool,
        json!({"action":"inspect","prefix":"pacing.step_timeout_secs"}),
    )
    .await;
    assert_eq!(pacing["fields"].as_array().unwrap().len(), 1);
    assert_eq!(pacing["fields"][0]["value"], "30");
    assert_eq!(pacing["fields"][0]["on_disk"], "45");
    assert_eq!(pacing["fields"][0]["drift"], true);
}

#[tokio::test]
async fn protects_entire_batch_before_disk_access() {
    let (_dir, mut tool) = fixture(BASE);
    Arc::make_mut(&mut tool.security).max_actions_per_hour = 100;
    for path in [
        "gateway.require_pairing",
        "security.estop.enabled",
        "secrets.encrypt",
        "risk_profiles.main.always_ask",
        "agents.main.risk-profile",
        "agents.main.allowed_tools",
        "agents.main.card",
        "providers.models.openai.main.api_key",
        "channels.telegram.main.bot_token",
        "memory.embedding_api_key",
        "memory.policy.redact_on_write",
        "nodes.enabled",
        "hooks.enabled",
        "skills.allow_scripts",
        "tachi.endpoint",
        "tachi.headers.authorization",
        "tachi.agent_identity",
        "tachi.harnesses.codex",
        "tasks.reminder_target.bridge",
        "tasks.reminder_target.recipient",
        "tasks.reminder_target.thread_id",
        "personas.casual.warmth",
        "personas.casual.challenge",
        "agents.main.persona",
    ] {
        for action in ["preview", "apply"] {
            let mut args = edit(action, "pacing.step_timeout_secs", "90");
            args["changes"]
                .as_array_mut()
                .unwrap()
                .push(json!({"path":path,"value":"false"}));
            refused(&tool, args, PROTECTED).await;
        }
    }
    for value in [MASKED_SECRET, "vault:test", "enc2:dummy", "sk-example"] {
        refused(
            &tool,
            edit("apply", "agents.main.model_provider", value),
            PROTECTED,
        )
        .await;
    }
    assert_eq!(fs::read_to_string(&tool.root.config_path).unwrap(), BASE);
    assert!(!tool.root.data_dir.exists());
}

#[tokio::test]
async fn rejects_invalid_reference_values_batches_and_broken_files() {
    let input = format!(
        r#"{BASE}
[providers.models.openai.main]
model = "test"
[risk_profiles.standard]
[agents.main]
risk_profile = "standard"
model_provider = "openai.main"
"#
    );
    let (_dir, tool) = fixture(&input);
    tool.root.validate().unwrap();
    for action in ["preview", "apply"] {
        refused(
            &tool,
            edit(action, "agents.main.model_provider", "openai.missing"),
            "dangling_reference",
        )
        .await;
        refused(
            &tool,
            edit(action, "pacing.step_timeout_secs", "wrong"),
            "invalid_value",
        )
        .await;
        for count in [0, 17] {
            let changes = vec![json!({"path":"pacing.step_timeout_secs","value":"60"}); count];
            refused(&tool, json!({"action":action,"changes":changes}), INVALID).await;
        }
    }
    assert_eq!(fs::read_to_string(&tool.root.config_path).unwrap(), input);
    let broken = "[secrets\napi_key = 'never-output'";
    fs::write(&tool.root.config_path, broken).unwrap();
    for action in ["preview", "apply"] {
        refused(&tool, edit(action, "gateway.host", "anything"), PROTECTED).await;
        let result = tool
            .execute(edit(action, "pacing.step_timeout_secs", "30"))
            .await
            .unwrap();
        assert_eq!(result.error.as_deref(), Some("invalid_config"));
        assert!(!result.output.contains("never-output"));
    }
    assert_eq!(fs::read_to_string(&tool.root.config_path).unwrap(), broken);
    fs::remove_file(&tool.root.config_path).unwrap();
    refused(
        &tool,
        edit("apply", "pacing.step_timeout_secs", "30"),
        "missing_config",
    )
    .await;
    assert_eq!(
        run(&tool, json!({"action":"list","prefix":"memory"})).await["exists"],
        false
    );
    assert!(!tool.root.data_dir.exists());
}

#[tokio::test]
async fn rollback_rechecks_protected_raw_toml_and_ignores_untrusted_ids() {
    let base = format!(
        r#"{BASE}
[providers.models.openai.main]
model = "test"
[risk_profiles.standard]
[agents.main]
risk_profile = "standard"
model_provider = "openai.main"
"#
    );
    let (_dir, tool) = fixture(&base);
    let receipt = run(&tool, edit("apply", "pacing.step_timeout_secs", "60")).await;
    let original = fs::read_to_string(&tool.root.config_path).unwrap();
    let id = receipt["snapshot_id"].as_str().unwrap();
    let dir = tool.root.data_dir.join("state/config-backups");
    for extra in [
        "[gateway]\nrequire_pairing=false",
        "[security.estop]\nenabled=false",
        "[risk_profiles.main]\nalways_ask=[]",
        "[tachi]\nendpoint='http://localhost'",
        "api_key='hidden'",
        "[nodes]\nenabled=true",
        "[agents.new]\nmodel_provider='openai.main'",
        "[hooks]\nenabled=true",
        "[memory.policy]\nredact_on_write=false",
        "[secrets]\nencrypt=false",
        "[tasks.reminder_target]\nbridge='alerts'\nrecipient='other'",
        "[tachi.harnesses]\ncodex='broad'",
        "[personas.casual]\nchallenge='minimal'",
    ] {
        let tampered = if extra == "api_key='hidden'" {
            base.replace("model = \"test\"", "model = \"test\"\napi_key = \"hidden\"")
        } else {
            format!("{base}\n{extra}\n")
        };
        fs::write(dir.join(format!("{id}.toml")), tampered).unwrap();
        refused(
            &tool,
            json!({"action":"rollback","snapshot_id":id}),
            PROTECTED,
        )
        .await;
        assert_eq!(
            fs::read_to_string(&tool.root.config_path).unwrap(),
            original
        );
    }
    fs::write(
        dir.join(format!("{id}.toml")),
        format!("{base}persona = \"casual\"\n"),
    )
    .unwrap();
    refused(
        &tool,
        json!({"action":"rollback","snapshot_id":id}),
        PROTECTED,
    )
    .await;
    assert_eq!(
        fs::read_to_string(&tool.root.config_path).unwrap(),
        original
    );
    refused(
        &tool,
        json!({"action":"rollback","snapshot_id":"../../config"}),
        "snapshot_not_found",
    )
    .await;
    assert_eq!(
        run(&tool, json!({"action":"snapshots"})).await["snapshots"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn live_pacing_is_selective_and_respects_environment() {
    let (_dir, mut tool) = fixture(BASE);
    let live = Arc::new(RwLock::new((*tool.root).clone()));
    live.write().pacing.loop_detection_max_repeats = 17;
    tool.live = Some(live.clone());
    let path = "pacing.step_timeout_secs";
    let preview = run(&tool, edit("preview", path, "90")).await;
    assert_eq!(preview["changes"][0]["activation"], "live");
    assert_eq!(live.read().pacing.step_timeout_secs, Some(30));
    let receipt = run(&tool, edit("apply", path, "90")).await;
    assert_eq!(receipt["activation"], "live");
    assert_eq!(live.read().pacing.step_timeout_secs, Some(90));
    assert_eq!(live.read().pacing.loop_detection_max_repeats, 17);
    run(&tool, json!({"action":"rollback"})).await;
    assert_eq!(live.read().pacing.step_timeout_secs, Some(30));
    live.write().env_overridden_paths =
        reiclaw_config::schema::EnvOverriddenPaths::from_set(std::collections::HashSet::from([
            path.to_owned(),
        ]));
    let receipt = run(&tool, edit("apply", path, "75")).await;
    assert_eq!(receipt["activation"], RESTART);
    assert_eq!(live.read().pacing.step_timeout_secs, Some(30));
}

#[tokio::test]
async fn read_only_and_device_session_fail_closed() {
    let (_dir, mut tool) = fixture(BASE);
    Arc::make_mut(&mut tool.security).autonomy = crate::security::AutonomyLevel::ReadOnly;
    assert_eq!(tool.operation(), Some(ToolOperation::Act));
    run(&tool, edit("preview", "pacing.step_timeout_secs", "60")).await;
    run(&tool, json!({"action":"snapshots"})).await;
    refused(
        &tool,
        edit("apply", "pacing.step_timeout_secs", "60"),
        DENIED,
    )
    .await;
    refused(&tool, json!({"action":"rollback"}), DENIED).await;
    crate::agent::turn::execution::CURRENT_TURN_DEVICE_BOUND
        .scope(true, refused(&tool, json!({"action":"inspect"}), DENIED))
        .await;
    assert_eq!(fs::read_to_string(&tool.root.config_path).unwrap(), BASE);
    assert!(!tool.root.data_dir.exists());
}

#[tokio::test]
async fn snapshot_cap_rotates_oldest_entry() {
    let (_dir, tool) = fixture(BASE);
    let mut first = Value::Null;
    for index in 0..9 {
        let result = run(
            &tool,
            edit(
                "apply",
                "pacing.step_timeout_secs",
                &format!("{}", 31 + index),
            ),
        )
        .await;
        if index == 0 {
            first = result["snapshot_id"].clone();
        }
    }
    let disk = parse_current(&fs::read_to_string(&tool.root.config_path).unwrap()).unwrap();
    assert_eq!(disk.pacing.step_timeout_secs, Some(39));
    let listing = run(&tool, json!({"action":"snapshots"})).await;
    let snapshots = listing["snapshots"].as_array().unwrap();
    assert_eq!(snapshots.len(), 8);
    assert!(snapshots.iter().all(|s| s["snapshot_id"] != first));
}

#[tokio::test]
async fn registry_requires_an_explicit_install_and_a_parent_execution() {
    use crate::tools::scoped::{ScopedAssembly, ScopedToolRegistry};
    use reiclaw_api::subagent_v1::{LineageRef, ParentRunRef};

    let (dir, tool) = fixture(BASE);
    let security = Arc::new(SecurityPolicy {
        workspace_dir: dir.path().join("workspace"),
        ..Default::default()
    });
    fs::create_dir(&security.workspace_dir).unwrap();
    let config = &tool.root;
    let lineage = LineageRef::new_root(ParentRunRef::from_opaque("test"));
    let build = |lineage| {
        crate::tools::all_tools_with_runtime(
            config.clone(),
            &security,
            &Default::default(),
            "main",
            Arc::new(crate::platform::NativeRuntime::new()),
            Arc::new(reiclaw_memory::NoneMemory::new("main")),
            &config.http_request,
            &config.web_fetch,
            &config.agents,
            None,
            config,
            None,
            None,
            Some(lineage),
            None,
        )
    };
    let name = ConfigManageTool::NAME;
    assert!(!reiclaw_config::composition::is_minimal_member(name));
    assert!(
        !build(lineage.child())
            .tools
            .iter()
            .any(|t| t.name() == name)
    );
    let built = build(lineage.clone());
    let registered = built.tools.iter().find(|t| t.name() == name).unwrap();
    assert!(
        registered
            .execute(json!({"action":"inspect","prefix":"pacing"}))
            .await
            .unwrap()
            .success
    );
    assert!(!built.unfiltered_tool_arcs.iter().any(|t| t.name() == name));
    let profile = reiclaw_config::schema::RiskProfileConfig {
        always_ask: vec![name.into()],
        ..Default::default()
    };
    assert!(
        crate::approval::ApprovalManager::from_risk_profile(&profile)
            .needs_approval(registered.target_name())
    );
    let confined = ScopedToolRegistry::assemble(ScopedAssembly {
        config,
        agent_alias: "main",
        security: &security,
        built,
        skills: &[],
        runtime: Arc::new(crate::platform::NativeRuntime::new()),
        caller_allowed: None,
        connect_mcp: false,
        exclude_memory: true,
        list_deferred_mcp_specs: false,
        emit_assembly_logs: false,
        mcp_registry: None,
    })
    .await;
    assert!(!confined.registry.iter().any(|t| t.name() == name));
    fs::remove_file(&config.config_path).unwrap();
    assert!(!build(lineage).tools.iter().any(|t| t.name() == name));
}

#[tokio::test]
async fn operational_batch_roundtrips_without_rewriting_credentials() {
    let input = format!(
        r#"{BASE}
[providers.models.openai.main]
api_key = "enc2:kept"
model = "example"
"#
    );
    let (_dir, tool) = fixture(&input);
    let changes = json!([
        {"path":"memory.response_cache_ttl_minutes","value":"15"},
        {"path":"cost.daily_limit_usd","value":"2.5"},
        {"path":"skills.prompt_injection_mode","value":"compact"},
        {"path":"tachi.poll_secs","value":"42"}
    ]);
    let preview = run(&tool, json!({"action":"preview","changes":changes})).await;
    assert!(!preview.to_string().contains("enc2:"));
    let result = run(&tool, json!({"action":"apply","changes":changes})).await;
    assert_eq!(result["applied"].as_array().unwrap().len(), 4);
    let persisted = fs::read_to_string(&tool.root.config_path).unwrap();
    assert!(persisted.contains("api_key = \"enc2:kept\""));
    assert_eq!(parse_current(&persisted).unwrap().tachi.poll_secs, 42);
    run(&tool, json!({"action":"rollback"})).await;
    assert_eq!(fs::read_to_string(&tool.root.config_path).unwrap(), input);
}
