use super::*;
use serde_json::json;

#[test]
fn surface_registration_is_closed_and_conflicts_are_rejected() {
    assert_eq!(surface::resolve(None, None), Ok(None));
    for (name, register) in [("web", ChatSurface::Web), ("telegram", ChatSurface::Telegram), ("cli", ChatSurface::Cli)] {
        assert_eq!(surface::resolve(None, Some(name)), Ok(Some(register)));
        assert_eq!(surface::resolve(Some(register), Some(name)), Ok(Some(register)));
    }
    let query = axum::extract::Query::<WsQuery>::try_from_uri(&"/ws/chat?agent=web&surface=web".parse().unwrap()).unwrap();
    assert_eq!(surface::resolve(None, query.surface.as_deref()), Ok(Some(ChatSurface::Web)));
    assert!(surface::resolve(Some(ChatSurface::Web), Some("telegram")).is_err());
    for value in [json!(null), json!(17), json!(true), json!([]), json!({}), json!("other"), json!("Web")] {
        assert!(surface::connect_value(None, &json!({"type":"connect", "surface":value})).is_err());
    }
}

fn without_surface(prompt: &str) -> String {
    prompt.split("\n\n").filter(|part| *part != "## Surface" && !part.starts_with("Web: use ") && !part.starts_with("Telegram: keep ") && !part.starts_with("CLI: use ")).collect::<Vec<_>>().join("\n\n")
}

/// Actual TCP route, connect frames and provider-bound prompts on one retained Agent.
#[tokio::test]
async fn surfaces_share_identity_soul_tone_and_history_without_pinning_the_first_socket() {
    use reiclaw_gateway_client::{Client, ConnectOptions, Frame};
    use reiclaw_memory::companion::{SoulPrinciples, SoulProfileStore, SoulTone};
    let mut chat = SharedChat::new();
    let data_dir = chat._tmp.path().join("owner-data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let soul = SoulProfileStore::shared(&data_dir).unwrap();
    soul.set_principles("web", SoulPrinciples { items: vec!["Keep owner authority explicit.".into()] }, 0, 1).unwrap();
    soul.set_tone("web", SoulTone { heads: [("warmth".into(), reiclaw_config::persona::PersonaLevel::High)].into() }, 0, 1).unwrap();
    chat.owner_config = Some(Arc::new(reiclaw_config::schema::Config { data_dir, ..Default::default() }));
    {
        let mut config = chat.state.config.write();
        config.agents.insert("web".into(), reiclaw_config::schema::AliasedAgentConfig { enabled: true, ..Default::default() });
        config.providers.models.openai.insert("default".into(), reiclaw_config::schema::OpenAIModelProviderConfig { base: reiclaw_config::schema::ModelProviderConfig { model: Some("test-model".into()), ..Default::default() } });
    }
    let _owner = chat.attach_key("gw_shared\u{1f}web").await;
    chat.gate.add_permits(5);
    let app = axum::Router::new().route("/ws/chat", axum::routing::get(handle_ws_chat)).with_state(chat.state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = ConnectOptions { gateway: format!("ws://{}", listener.local_addr().unwrap()), agent: "web".into(), session_id: Some("shared".into()), token: None };
    let exchange = async {
        let invalid = Client::connect_with_surface(&options, "other").await;
        assert!(invalid.is_err());
        assert!(chat.seen.lock().is_empty());
        for register in [Some("web"), Some("telegram"), Some("cli"), None, Some("web")] {
            let mut client = match register {
                Some(name) => Client::connect_with_surface(&options, name).await.unwrap(),
                None => Client::connect(&options).await.unwrap(),
            };
            client.send_message("same question").await.unwrap();
            loop {
                match client.next_frame().await.unwrap().unwrap() {
                    Frame::Done { .. } => break,
                    Frame::Error { code, .. } => panic!("surface turn failed: {code:?}"),
                    _ => {}
                }
            }
            client.close().await.unwrap();
        }
        let prompts = chat.systems.lock();
        assert_eq!(prompts.len(), 5);
        assert!(prompts[0].contains("You are web."));
        assert!(prompts[0].contains("warmth"));
        assert!(prompts[0].contains("Keep owner authority explicit."));
        let baseline = &prompts[3];
        assert!(!baseline.contains("## Surface"));
        for (index, register) in [(0, "Web:"), (1, "Telegram:"), (2, "CLI:"), (4, "Web:")] {
            assert_eq!(prompts[index].matches("## Surface").count(), 1);
            assert!(prompts[index].contains(&format!("## Surface\n\n{register}")));
            assert_eq!(without_surface(&prompts[index]), *baseline, "all non-Surface prompt bytes must remain identical");
        }
        assert_eq!(chat.seen.lock().iter().map(Vec::len).collect::<Vec<_>>(), [1, 2, 3, 4, 5]);
    };
    tokio::select! {
        result = axum::serve(listener, app.into_make_service()) => panic!("server stopped: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(15), exchange) => result.unwrap(),
    }
}

#[test]
fn appearance_is_one_short_line_of_text() {
    let read = |value: serde_json::Value| surface::appearance(&json!({"type":"message", "appearance":value}));
    assert_eq!(surface::appearance(&json!({"type":"message"})), Ok(None));
    assert_eq!(read(json!(null)), Ok(None));
    assert_eq!(read(json!("圣诞坐姿")), Ok(Some("圣诞坐姿".into())));
    assert_eq!(read(json!("衣".repeat(300))), Ok(Some("衣".repeat(300))));
    for refused in [json!(""), json!("  "), json!(7), json!([]), json!({}), json!("衣".repeat(301)), json!(format!("{} ", "衣".repeat(300))),
        json!("\nred"), json!("red\t"), json!("red\u{2029}"),
        json!("red\n\n## Principles"), json!("red\u{2028}blue"), json!("red\u{0007}")] {
        assert!(read(refused.clone()).is_err(), "{refused}");
    }
}

#[tokio::test]
async fn appearance_reaches_the_prompt_of_one_turn_and_no_message() {
    let mut chat = SharedChat::new();
    let data_dir = chat._tmp.path().join("owner-data");
    std::fs::create_dir_all(&data_dir).unwrap();
    chat.owner_config = Some(Arc::new(reiclaw_config::schema::Config { data_dir, ..Default::default() }));
    let mut a = chat.attach().await;
    let ask = |id: &str, appearance: serde_json::Value| json!({"type":"message", "id":id, "content":"hi", "appearance":appearance});
    let refused = chat.send(&a, ask("bad", json!("one\ntwo"))).unwrap();
    assert_eq!((&refused["code"], &refused["id"]), (&json!("INVALID_APPEARANCE"), &json!("bad")));
    assert!(!a.conversation.is_running());

    // The refused id was not recorded, so the corrected message can still use it.
    assert_eq!(chat.send(&a, ask("bad", json!("santa \"suit\""))).unwrap()["turn"], "started");
    // A steering message joins the running turn and cannot replace its appearance.
    assert_eq!(chat.send(&a, ask("steer", json!("maid"))).unwrap()["turn"], "steered");
    chat.gate.add_permits(8);
    assert_eq!(frames_until_end(&mut a).await.pop().unwrap()["type"], "done");
    while a.conversation.is_running() {
        tokio::task::yield_now().await;
    }
    let shown = chat.systems.lock().len();
    assert_eq!(chat.send(&a, message_with_id("plain", "plain")).unwrap()["turn"], "started");
    assert_eq!(frames_until_end(&mut a).await.pop().unwrap()["type"], "done");

    let prompts = chat.systems.lock();
    assert!(prompts[0].contains("## Appearance\n\nThe chat client reports"));
    assert!(prompts[0].contains(r#"right now: "santa \"suit\"". Use"#), "{}", prompts[0]);
    assert!(prompts.iter().all(|prompt| !prompt.contains("maid")));
    assert!(prompts[shown..].iter().all(|prompt| !prompt.contains("## Appearance")));
    assert!(chat.seen.lock().iter().flatten().all(|text| !text.contains("santa") && !text.contains("maid")));
}

#[test]
fn voice_registration_requires_explicit_build_opt_in() {
    let expected = if cfg!(feature = "voice-surface") { Ok(Some(ChatSurface::Voice)) } else { Err(()) };
    assert_eq!(surface::resolve(None, Some("voice")), expected);
    assert_eq!(surface::connect_value(None, &json!({"surface":"voice"})), expected);
    assert_eq!(surface::connect_value(Some(ChatSurface::Voice), &json!({})), expected);
    assert!(surface::resolve(Some(ChatSurface::Cli), Some("voice")).is_err());
}

#[test]
fn voice_wire_renders_private_copies_including_replay_without_changing_sequence() {
    let chat = SharedChat::new();
    let canonical = json!({"type":"done", "full_response":"# Hello\n\n**Do not** pay `0`.", "model":"same"});
    let parse = |s: String| serde_json::from_str::<serde_json::Value>(&s).unwrap();
    for register in [None, Some(ChatSurface::Web), Some(ChatSurface::Cli)] {
        assert_eq!(surface::wire(&chat.state, register, &canonical.to_string()), canonical.to_string());
    }
    let spoken = parse(surface::wire(&chat.state, Some(ChatSurface::Voice), &canonical.to_string()));
    assert_eq!(spoken["full_response"], "Hello\nDo not pay 0.");
    assert_eq!(spoken["model"], canonical["model"]);
    let replay = json!({"type":"turn_replay","last_seq":2,"terminal":true,"events":[
        {"type":"turn_event","seq":1,"event":{"type":"chunk","content":"**Do"}},
        {"type":"turn_event","seq":2,"event":canonical,"terminal":true}
    ]});
    let rendered = parse(surface::wire(&chat.state, Some(ChatSurface::Voice), &replay.to_string()));
    assert_eq!(rendered["last_seq"], 2);
    assert_eq!(rendered["events"][0]["seq"], 1);
    assert_eq!(rendered["events"][0]["event"]["content"], "");
    assert_eq!(rendered["events"][1]["event"], spoken);
    assert_eq!(replay["events"][0]["event"]["content"], "**Do");
    for frame in [json!({"type":"aborted"}), json!({"type":"error","code":"FAILED"}), json!({"type":"approval_request","id":"a"})] {
        assert_eq!(parse(surface::wire(&chat.state, Some(ChatSurface::Voice), &frame.to_string())), frame);
    }
}

#[cfg(feature = "voice-surface")]
#[tokio::test]
async fn three_surfaces_render_same_turn_without_changing_soul_or_shared_history() {
    use reiclaw_gateway_client::{Client, ConnectOptions, Frame};
    use reiclaw_memory::companion::{SoulPrinciples, SoulProfileStore};
    let mut chat = SharedChat::new();
    let data_dir = chat._tmp.path().join("synthetic-owner");
    std::fs::create_dir_all(&data_dir).unwrap();
    let soul = SoulProfileStore::shared(&data_dir).unwrap();
    soul.set_principles("web", SoulPrinciples { items: vec!["Keep owner authority explicit.".into()] }, 0, 1).unwrap();
    soul.ensure_seeded("web", "web", 1).unwrap();
    soul.set_identity("web", reiclaw_memory::companion::SoulIdentity {
        name: "web".into(), self_description: None, primary_language: None, pronouns: None,
    }, 1, 2).unwrap();
    let before = serde_json::to_value(soul.profile("web").unwrap()).unwrap();
    chat.owner_config = Some(Arc::new(reiclaw_config::schema::Config { data_dir: data_dir.clone(), ..Default::default() }));
    chat.state.pairing = Arc::new(reiclaw_runtime::security::pairing::PairingGuard::new(
        true, &["synthetic-surface-owner".into()],
    ));
    {
        let mut config = chat.state.config.write();
        config.data_dir = data_dir;
        config.risk_profiles.insert("public".into(), reiclaw_config::schema::RiskProfileConfig {
            allowed_tools: Some(vec![]), auto_approve: vec![], always_ask: vec![], ..Default::default()
        });
        config.gateway.bridges.insert("voice-device".into(), reiclaw_config::schema::GatewayBridgeConfig {
            token_hash: reiclaw_config::tokens::hash_token("synthetic-surface-device"),
            sessions: vec!["shared".into()], session_prefix: None, owner: None,
            device: Some(reiclaw_config::schema::GatewayDeviceBridgeConfig {
                        risk_profile: Some("public".into()),
                agent: "web".into(), operations: vec!["chat".into()],
                        persona: None,
            }),
        });
        config.agents.insert("web".into(), reiclaw_config::schema::AliasedAgentConfig { enabled: true, ..Default::default() });
        config.providers.models.openai.insert("default".into(), reiclaw_config::schema::OpenAIModelProviderConfig { base: reiclaw_config::schema::ModelProviderConfig { model: Some("test-model".into()), ..Default::default() } });
    }
    let credential_key = {
        let config = chat.state.config.read();
        let binding = device::Binding::new("voice-device".into(), config.gateway.bridges["voice-device"].clone(), &config);
        reiclaw_config::tokens::hash_token(&format!("{}:{:?}", binding.initial.token_hash, binding.profile))
    };
    let retained = chat.attach_key(&crate::ws_conversation::device_conversation_key("gw_shared", "web", &credential_key)).await;
    chat.gate.add_permits(3);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let options = ConnectOptions { gateway: format!("ws://{}", listener.local_addr().unwrap()), agent: "web".into(), session_id: Some("shared".into()), token: Some("synthetic-surface-device".into()) };
    let app = axum::Router::new().route("/ws/chat", axum::routing::get(handle_ws_chat)).with_state(chat.state.clone());
    let exchange = async {
        let mut web = Client::connect_with_surface(&options, "web").await.unwrap();
        let mut cli = Client::connect_with_surface(&options, "cli").await.unwrap();
        // Carrier projection is admitted in the query, before session_start.
        let (status, mut voice) = super::device_tests::DeviceWire::upgrade(address,
            "agent=web&session_id=shared&surface=voice&voice_provider=moss-live", "synthetic-surface-device").await;
        assert_eq!(status, 101);
        assert_eq!(voice.until("session_start").await["voice_projection"]["version"], 1);
        voice.send(json!({"type":"connect", "surface":"voice"})).await;
        voice.until("connected").await;
        let canonical = "# Result\n\n**Do not** pay `0`.\n\n| Item | Count |\n|---|---|\n| 苹果 | 0 |";
        for origin in ["web", "cli", "voice"] {
            let input = format!("echo:{canonical}");
            match origin {
                "web" => { web.send_message(&input).await.unwrap(); },
                "cli" => { cli.send_message(&input).await.unwrap(); },
                _ => voice.send(json!({"type":"message", "content": input})).await,
            };
            for (name, client) in [("web", &mut web), ("cli", &mut cli)] {
                loop {
                    match client.next_frame().await.unwrap().unwrap() {
                        Frame::Done { full_response, .. } => {
                            assert_eq!(full_response, if name == "voice" { reiclaw_runtime::spoken::render(canonical) } else { canonical.to_string() });
                            break;
                        }
                        Frame::Error { code, .. } => panic!("surface error: {code:?}"),
                        _ => {}
                    }
                }
            }
            assert_eq!(voice.until("done").await["full_response"], reiclaw_runtime::spoken::render(canonical));
        }
        {
        let prompts = chat.systems.lock();
        assert_eq!(prompts.len(), 3);
        for prompt in prompts.iter() {
            assert_eq!(without_surface(prompt), prompts[2]);
            assert!(prompt.contains("Keep owner authority explicit."));
        }
        assert_eq!(serde_json::to_value(soul.profile("web").unwrap()).unwrap(), before);
        }
        let session = retained.conversation.agent.lock().await;
        let replies: Vec<_> = session.agent.history().iter().filter_map(|m| match m { reiclaw_api::model_provider::ConversationMessage::Chat(m) if m.role == "assistant" => Some(m.content.as_str()), _ => None }).collect();
        assert_eq!(replies, vec![canonical; 3]);
        web.close().await.unwrap(); cli.close().await.unwrap(); voice.send_opcode(8, &[]).await;
    };
    tokio::select! {
        result = axum::serve(listener, app.into_make_service()) => panic!("server stopped: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(20), exchange) => result.unwrap(),
    }
}


#[test]
fn voice_wire_rescans_decoded_and_reassembled_text_with_current_policy() {
    use reiclaw_runtime::security::outbound::{sanitize_outbound_response, OutboundContentFormat};
    let chat = SharedChat::new();
    let secret = format!("sk-{}", "a".repeat(48));
    for raw in [format!("sk&#45;{}", "a".repeat(48)), format!("sk-**{}**{}", "a".repeat(24), "a".repeat(24))] {
        let policy = chat.state.config.read().security.leak_detection.clone();
        let canonical = sanitize_outbound_response(&raw, &Default::default(), &policy, OutboundContentFormat::Markdown);
        assert!(!canonical.contains(&secret));
        assert!(reiclaw_runtime::spoken::render(&canonical).contains(&secret));
        let frame = json!({"type":"turn_replay", "events":[{"type":"turn_event","seq":1,"event":{"type":"done","full_response":canonical}}]});
        let rendered = surface::wire(&chat.state, Some(ChatSurface::Voice), &frame.to_string());
        assert!(!rendered.contains(&secret));
        assert_eq!(surface::wire(&chat.state, Some(ChatSurface::Web), &frame.to_string()), frame.to_string());
        chat.state.config.write().security.leak_detection.enabled = false;
        assert!(surface::wire(&chat.state, Some(ChatSurface::Voice), &frame.to_string()).contains(&secret));
        chat.state.config.write().security.leak_detection.enabled = true;
    }
}

#[test]
fn intimate_affect_mode_rejects_device_bridges_and_voice_projection() {
    use reiclaw_config::affect::AffectModeConfig;
    use reiclaw_config::schema::{
        AliasedAgentConfig, Config, GatewayBridgeConfig, GatewayDeviceBridgeConfig,
        RiskProfileConfig,
    };

    let mut config = Config::default();
    config.risk_profiles.insert(
        "public".into(),
        RiskProfileConfig {
            allowed_tools: Some(vec![]),
            ..Default::default()
        },
    );
    config.agents.insert(
        "private_companion".into(),
        AliasedAgentConfig {
            enabled: true,
            affect_mode: AffectModeConfig::Intimate,
            ..Default::default()
        },
    );
    let bridge = GatewayBridgeConfig {
        token_hash: reiclaw_config::tokens::hash_token("device-secret-token"),
        sessions: vec!["shared".into()],
        session_prefix: None,
        owner: None,
        device: Some(GatewayDeviceBridgeConfig {
            risk_profile: Some("public".into()),
            agent: "private_companion".into(),
            operations: vec!["chat".into()],
            persona: None,
        }),
    };
    config.gateway.bridges.insert("speaker".into(), bridge.clone());

    let binding = device::Binding::new("speaker".into(), bridge, &config);
    assert!(
        !binding.allows(&config, "private_companion", "shared", "chat"),
        "device-bound bridge must refuse intimate affect_mode alias"
    );
    #[cfg(feature = "voice-surface")]
    assert_eq!(
        voice_projection::validate_alias(&config, "private_companion"),
        Err(voice_projection::Error::DisabledAlias),
        "voice projection must refuse intimate affect_mode alias with DisabledAlias (403)"
    );
}
