use super::*;
use crate::api_delegation::TestStaffPeer;

const INSTRUCTION: &str = "Please revise the original review to cover the caller and the implementation together. Only report findings and leave all files unchanged.";

fn waiting(revision: u64) -> Value {
    json!({
        "dispatch_id":"dispatch-owned-1", "state":"TASK_STATE_WORKING",
        "status_revision":revision, "execution_classification":"managed_native_acp",
        "native_session":{"supervised":true,"turn":1,"phase":"awaiting_instruction"},
        "read_projection":{"execution_state":"running","control_state":"available"},
    })
}

// Force even unsupported and malformed calls through the real runtime. An
// untrusted provider can ask for a write, but cannot assert its own authority.
pub(super) fn provider(input: &[Value]) -> Option<Value> {
    let last = input.last()?;
    let user = input.iter().rev().find(|item| item["role"] == "user")?["content"].to_string();
    if user.contains("research-probe") {
        if last["role"] == "user" || last["call_id"] == "first-research" {
            let first = last["role"] == "user";
            let mut args = json!({"request_id":if first {"read-1"} else {"read-2"},
                "harness":"research","task":"Which reader supports this format?",
                "staffing_reason":"explicit_user_request",
                "research":{"decision":"Select a reader","ruled_out":"Old formats","stop_when":"Both specifications agree"}});
            if user.contains("private") {
                args["research"]["decision"] = json!("## Identity private sentinel");
            } else if user.contains("multiline") {
                args["research"]["decision"] = json!(format!("Select a reader\nzc_{}", "a".repeat(64)));
            }
            if user.contains("uppercase") || (!first && !user.contains("repeat")) {
                args.as_object_mut().unwrap().remove("research");
                if !user.contains("uppercase") {
                    args["harness"] = json!("reviewer");
                }
            }
            return Some(
                json!({"output":[{"type":"function_call","name":"tachi_start",
                "call_id":if first {"first-research"} else {"second-research"},"arguments":args.to_string()}]}),
            );
        }
        return Some(json!({"output_text":"No further work."}));
    }
    if last["role"] == "user" && user.contains("known-task-probe") {
        let (name, args) = if user.contains("cancel") {
            (
                "tachi_cancel",
                json!({"request_id":"desktop-review","expected_status_revision":7}),
            )
        } else if user.contains("watch") {
            (
                "tachi_watch",
                json!({"request_id":"desktop-review","max_wait_secs":3}),
            )
        } else {
            ("tachi_status", json!({"request_id":"desktop-review"}))
        };
        return Some(json!({"output":[{"type":"function_call","name":name,
            "call_id":"known-task","arguments":args.to_string()}]}));
    }
    if !user.contains(INSTRUCTION) {
        return None;
    }
    let call = |id: &str, name: &str, args: Value| {
        json!({"output":[{
            "type":"function_call","name":name,"call_id":id,"arguments":args.to_string()
        }]})
    };
    if last["role"] == "user" && !user.contains("Guess revision") {
        return Some(call(
            "original-status",
            "tachi_status",
            json!({"request_id":"desktop-review"}),
        ));
    }
    if last["call_id"] == "repeat-after-denial" {
        return Some(json!({"output_text":"Instruction not confirmed."}));
    }
    if last["call_id"] == "next-instruction" && last["type"] == "function_call_output" {
        let text = last["output"].as_str()?;
        if text.contains("Denied by user.") {
            return Some(call(
                "repeat-after-denial",
                "tachi_start",
                json!({"request_id":"desktop-review","continue_at_revision":7,"task":INSTRUCTION}),
            ));
        }
        let accepted = serde_json::from_str::<Value>(text)
            .ok()
            .is_some_and(|value| value["instruction_accepted"] == true);
        return Some(
            json!({"output_text":if accepted {"Instruction accepted."} else {"Instruction not confirmed."}}),
        );
    }
    let output = last["output"]
        .as_str()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    let rev = output
        .as_ref()
        .and_then(|v| v["next_turn"]["continue_at_revision"].as_u64())
        .unwrap_or(7);
    let mut args =
        json!({"request_id":"desktop-review","continue_at_revision":rev,"task":INSTRUCTION});
    if user.contains("Mixed arguments") {
        args["harness"] = json!("reviewer");
        args["staffing_reason"] = json!("explicit_user_request");
    }
    Some(call("next-instruction", "tachi_start", args))
}

async fn fresh() -> (DeviceFixture, TestStaffPeer) {
    let fixture = DeviceFixture::new(&[]).await;
    let staff = TestStaffPeer::new().await;
    configure_delegation(&fixture, &staff);
    fixture.state.config.write().gateway.bridges.clear();
    let mut desktop = fixture.socket(OWNER_TOKEN).await;
    fixture
        .send_turn(&mut desktop, "start", "delegate-recovery-probe")
        .await;
    assert_eq!(staff.count("start"), 1);
    staff.set_native_status(waiting(7));
    (fixture, staff)
}

async fn socket(fixture: &DeviceFixture, token: &str, session: &str) -> DeviceWire {
    let (status, mut client) = DeviceWire::upgrade(
        fixture.address,
        &format!("agent=device-agent&session_id={session}"),
        token,
    )
    .await;
    assert_eq!(status, 101);
    client.until("session_start").await;
    client.send(json!({"type":"connect"})).await;
    client.until("connected").await;
    client
}

async fn ask(client: &mut DeviceWire, instruction: &str) {
    client
        .send(json!({"type":"message","id":"correct-original","content":instruction}))
        .await;
    assert_eq!(client.until("ack").await["status"], "accepted");
}

fn decision(prompt: &Value, answer: &str) -> Value {
    json!({"type":"approval_response","request_id":prompt["request_id"],"decision":answer})
}

async fn approval(client: &mut DeviceWire) -> Value {
    ask(client, INSTRUCTION).await;
    for _ in 0..32 {
        let frame = client.next().await.unwrap();
        match frame["type"].as_str() {
            Some("approval_request") => {
                assert_eq!(frame["tool"], "tachi_start");
                assert_eq!(frame["one_shot"], true);
                let args: Value =
                    serde_json::from_str(frame["arguments_summary"].as_str().unwrap()).unwrap();
                assert_eq!(
                    args,
                    json!({"request_id":"desktop-review","continue_at_revision":7,"task":INSTRUCTION})
                );
                return frame;
            }
            Some("done" | "error") => panic!("turn ended before approval: {frame}"),
            Some("tool_result") => {
                assert!(frame["output"].to_string().contains("next_turn"), "{frame}")
            }
            _ => {}
        }
    }
    panic!("no approval");
}

pub(super) async fn correct_before_shutdown(fixture: &DeviceFixture, staff: &TestStaffPeer) {
    staff.set_native_status(waiting(7));
    let mut owner = socket(fixture, OWNER_TOKEN, "correction").await;
    let prompt = approval(&mut owner).await;
    owner.send(decision(&prompt, "approve")).await;
    assert_eq!(
        owner.until("done").await["full_response"],
        "Instruction accepted."
    );
    staff.assert_only_instruction(INSTRUCTION);
}

async fn paired_devices(
    root: Arc<tempfile::TempDir>,
    staff: &TestStaffPeer,
) -> (DeviceFixture, Vec<String>) {
    let fixture =
        DeviceFixture::with_devices(&[], true, "127.0.0.1:0".parse().unwrap(), root, true).await;
    configure_delegation(&fixture, staff);
    {
        let mut config = fixture.state.config.write();
        config.gateway.bridges.clear();
        let profile = config.risk_profiles.get_mut("test").unwrap();
        profile
            .allowed_tools
            .as_mut()
            .unwrap()
            .push("tachi_cancel".into());
        profile.auto_approve.push("tachi_cancel".into());
    }
    let registry = fixture.state.device_registry.as_ref().unwrap();
    registry
        .reconcile_from_token_hashes(&fixture.state.pairing.tokens())
        .unwrap();
    let mut ids = registry
        .list()
        .unwrap()
        .into_iter()
        .map(|device| device.id)
        .collect::<Vec<_>>();
    ids.sort();
    assert_eq!(ids.len(), 2);
    (fixture, ids)
}

async fn report(fixture: &DeviceFixture, token: &str, session: &str) -> Value {
    let mut phone = socket(fixture, token, session).await;
    phone
        .send(json!({"type":"message","id":"report","content":"recover-report-probe"}))
        .await;
    assert_eq!(phone.until("ack").await["status"], "accepted");
    phone.until("done").await["full_response"].clone()
}

#[tokio::test]
async fn shared_task_devices_recover_after_restart_without_transferring_cancellation() {
    let staff = TestStaffPeer::new().await;
    let root = Arc::new(tempfile::tempdir().unwrap());
    let (fixture, ids) = paired_devices(root.clone(), &staff).await;
    let mut desktop = fixture.socket(OWNER_TOKEN).await;
    fixture
        .send_turn(&mut desktop, "initial", "delegate-recovery-probe")
        .await;
    drop(desktop);
    drop(fixture);
    staff.complete_while_offline();
    let (fixture, reopened) = paired_devices(root, &staff).await;
    assert_eq!(ids, reopened);
    assert_eq!(
        report(&fixture, DEVICE_TOKEN, "default").await,
        "No visible task."
    );
    fixture.state.config.write().gateway.shared_task_devices = ids.clone();
    let pairing = &fixture.state.pairing;
    let code = pairing.generate_new_pairing_code().unwrap();
    let outsider = pairing.try_pair(&code, "separate").await.unwrap().unwrap();
    fixture
        .state
        .device_registry
        .as_ref()
        .unwrap()
        .reconcile_from_token_hashes(&pairing.tokens())
        .unwrap();
    assert_eq!(
        report(&fixture, &outsider, "unlisted").await,
        "No visible task."
    );
    let mut third = socket(&fixture, &outsider, "exact-id").await;
    fixture
        .send_turn(&mut third, "known", "known-task-probe")
        .await;
    assert_eq!(staff.count("status"), 0);
    let mut phone = socket(&fixture, DEVICE_TOKEN, "mobile").await;
    fixture
        .send_turn(&mut phone, "cancel", "cancel known-task-probe")
        .await;
    assert_eq!(staff.count("cancel"), 0);
    assert_eq!(
        report(&fixture, DEVICE_TOKEN, "handoff").await,
        "Unverified report — Synthetic untrusted report"
    );
    staff.assert_recovery_calls(false, false);
    fixture
        .state
        .config
        .write()
        .gateway
        .shared_task_devices
        .pop();
    fixture
        .send_turn(&mut phone, "after-removal", "known-task-probe")
        .await;
    assert_eq!(staff.count("status"), 1);
    fixture.state.config.write().gateway.shared_task_devices = ids;
    assert!(pairing.revoke_token(OWNER_TOKEN));
    assert_eq!(
        report(&fixture, DEVICE_TOKEN, "retired-source").await,
        "No visible task."
    );
}

#[tokio::test]
async fn the_owner_stops_a_task_without_a_prompt_but_a_chat_bridge_cannot() {
    const STOP: &str = "cancel known-task-probe";
    let fixture = DeviceFixture::new(&["chat"]).await;
    let staff = TestStaffPeer::new().await;
    configure_delegation(&fixture, &staff);
    let mut owner = socket(&fixture, OWNER_TOKEN, "desktop").await;
    fixture
        .send_turn(&mut owner, "start", "delegate-recovery-probe")
        .await;
    assert_eq!(staff.count("start"), 1);
    {
        let mut config = fixture.state.config.write();
        let profile = config.risk_profiles.get_mut("test").unwrap();
        profile.level = reiclaw_config::autonomy::AutonomyLevel::Supervised;
        profile
            .allowed_tools
            .as_mut()
            .unwrap()
            .push("tachi_cancel".into());
        // Every metered action is refused from here on.
        config.runtime_profiles.insert(
            "spent".into(),
            reiclaw_config::schema::RuntimeProfileConfig {
                max_actions_per_hour: 0,
                ..Default::default()
            },
        );
        config
            .agents
            .get_mut("device-agent")
            .unwrap()
            .runtime_profile = "spent".into();
    }
    super::owner_bridge(&fixture, &["chat", "approval_response"]);
    let prompted = async |client: &mut DeviceWire, answer: &str| {
        ask(client, STOP).await;
        let prompt = client.until("approval_request").await;
        assert_eq!(prompt["tool"], "tachi_cancel");
        client.send(decision(&prompt, answer)).await;
        client.until("done").await;
    };
    let mut bridge = fixture.socket(DEVICE_TOKEN).await;
    prompted(&mut bridge, "approve").await;
    assert_eq!(staff.count("cancel"), 0, "a bridge keeps the spent budget");

    let mut owner = socket(&fixture, OWNER_TOKEN, "other-window").await;
    fixture.send_turn(&mut owner, "stop", STOP).await;
    assert_eq!(staff.count("cancel"), 1);

    fixture
        .state
        .config
        .write()
        .risk_profiles
        .get_mut("test")
        .unwrap()
        .always_ask = vec!["tachi_cancel".into()];
    let mut owner = socket(&fixture, OWNER_TOKEN, "asks-first").await;
    prompted(&mut owner, "deny").await;
    assert_eq!(staff.count("cancel"), 1);
}

#[tokio::test]
async fn shared_task_devices_stop_polling_after_source_revocation() {
    let staff = TestStaffPeer::new().await;
    let (fixture, ids) = paired_devices(Arc::new(tempfile::tempdir().unwrap()), &staff).await;
    {
        let mut config = fixture.state.config.write();
        config.tachi.poll_secs = 1;
        config.gateway.shared_task_devices = ids;
        let profile = config.risk_profiles.get_mut("test").unwrap();
        profile
            .allowed_tools
            .as_mut()
            .unwrap()
            .push("tachi_watch".into());
        profile.auto_approve.push("tachi_watch".into());
    }
    let mut desktop = fixture.socket(OWNER_TOKEN).await;
    fixture
        .send_turn(&mut desktop, "initial", "delegate-recovery-probe")
        .await;
    let mut phone = socket(&fixture, DEVICE_TOKEN, "phone-watch").await;
    phone
        .send(json!({"type":"message","id":"watch","content":"watch known-task-probe"}))
        .await;
    assert_eq!(phone.until("ack").await["status"], "accepted");
    tokio::time::timeout(LIMIT, staff.wait_for_status())
        .await
        .unwrap();
    assert!(fixture.state.pairing.revoke_token(OWNER_TOKEN));
    staff.complete_while_offline();
    phone.until("done").await;
    assert_eq!(
        staff.count("status"),
        1,
        "recheck the grant before each Staff request"
    );
}

#[tokio::test]
async fn shared_task_devices_need_a_fresh_private_decision_and_live_grant() {
    for revoke in [false, true] {
        let staff = TestStaffPeer::new().await;
        let (fixture, ids) = paired_devices(Arc::new(tempfile::tempdir().unwrap()), &staff).await;
        let mut desktop = fixture.socket(OWNER_TOKEN).await;
        fixture
            .send_turn(&mut desktop, "initial", "delegate-recovery-probe")
            .await;
        fixture.state.config.write().gateway.shared_task_devices = ids;
        staff.set_native_status(waiting(7));
        let mut phone = socket(&fixture, DEVICE_TOKEN, "phone").await;
        let mut other = socket(&fixture, OWNER_TOKEN, "phone").await;
        let prompt = approval(&mut phone).await;
        other.send(decision(&prompt, "approve")).await;
        drop(phone);
        let mut phone = socket(&fixture, DEVICE_TOKEN, "phone").await;
        assert_eq!(
            phone.until("approval_request").await["request_id"],
            prompt["request_id"]
        );
        if revoke {
            fixture
                .state
                .config
                .write()
                .gateway
                .shared_task_devices
                .clear();
        }
        phone.send(decision(&prompt, "approve")).await;
        let done = phone.until("done").await;
        if revoke {
            assert_eq!(done["full_response"], "Instruction not confirmed.");
            assert_eq!(staff.count("continue"), 0);
        } else {
            assert_eq!(done["full_response"], "Instruction accepted.");
            staff.assert_only_instruction(INSTRUCTION);
        }
        loop {
            let frame = other.next().await.unwrap();
            assert_ne!(frame["type"], "approval_request");
            if frame["type"] == "done" {
                break;
            }
        }
    }
}

#[tokio::test]
async fn correction_requires_the_original_operator_and_one_shot_even_under_full_autonomy() {
    let (fixture, staff) = fresh().await;
    let mut owner = socket(&fixture, OWNER_TOKEN, "phone").await;
    let mut other = socket(&fixture, DEVICE_TOKEN, "phone").await;
    let prompt = approval(&mut owner).await;
    assert_eq!(staff.count("status"), 1);
    assert_eq!(staff.count("continue"), 0);
    other.send(decision(&prompt, "approve")).await;
    owner.send(decision(&prompt, "always")).await;
    // Connection loss is not a decision. Only the original paired subject
    // can retrieve the original prompt with its original request ID.
    drop(owner);
    let mut reopened = socket(&fixture, OWNER_TOKEN, "phone").await;
    let replay = reopened.until("approval_request").await;
    assert_eq!(replay["request_id"], prompt["request_id"]);
    assert_eq!(replay["arguments_summary"], prompt["arguments_summary"]);
    reopened.send(decision(&replay, "approve")).await;
    assert_eq!(
        reopened.until("done").await["full_response"],
        "Instruction accepted."
    );
    // Consume through the terminal frame so a delayed private prompt would fail.
    loop {
        let event = other.next().await.unwrap();
        assert_ne!(event["type"], "approval_request");
        assert!(!event.to_string().contains(INSTRUCTION), "{event}");
        if event["type"] == "done" {
            break;
        }
    }
    assert_eq!(staff.count("status"), 2);
    staff.assert_only_instruction(INSTRUCTION);
}

#[tokio::test]
async fn correction_fresh_page_recovers_the_active_s2_turn_only_for_its_operator() {
    async fn ready(client: &mut DeviceWire) -> Value {
        client
            .send(json!({"type":"turn_control","version":1,"op":"negotiate"}))
            .await;
        client.until("turn_ready").await
    }

    let (fixture, staff) = fresh().await;
    let mut original = socket(&fixture, OWNER_TOKEN, "phone").await;
    let initial = ready(&mut original).await;
    assert!(initial.get("request_id").is_none());
    let request = uuid::Uuid::new_v4().to_string();
    original
        .send(json!({"type":"turn_control","version":1,"op":"message",
            "epoch":initial["epoch"],"request_id":request,"content":INSTRUCTION}))
        .await;
    let accepted = original.until("turn_ack").await;
    assert_eq!(accepted["status"], "accepted");
    let prompt = original.until("approval_request").await;
    drop(original);

    for (token, session) in [(DEVICE_TOKEN, "phone"), (OWNER_TOKEN, "other")] {
        let mut other = socket(&fixture, token, session).await;
        let snapshot = ready(&mut other).await;
        assert!(snapshot.get("request_id").is_none());
        assert!(snapshot.get("turn_id").is_none());
    }

    let mut page = socket(&fixture, OWNER_TOKEN, "phone").await;
    let pending = page.until("approval_request").await;
    assert_eq!(pending["request_id"], prompt["request_id"]);
    let snapshot = ready(&mut page).await;
    assert_eq!(snapshot["epoch"], initial["epoch"]);
    assert_eq!(snapshot["request_id"], request);
    assert_eq!(snapshot["turn_id"], accepted["turn_id"]);
    assert!(!snapshot.to_string().contains(INSTRUCTION));
    page.send(json!({"type":"turn_control","version":1,"op":"resume",
        "epoch":snapshot["epoch"],"request_id":snapshot["request_id"],"after_seq":0}))
        .await;
    let replay = page.until("turn_replay").await;
    assert_eq!(replay["turn_id"], accepted["turn_id"]);
    assert_eq!(replay["terminal"], false);
    assert!(replay["last_seq"].as_u64().unwrap() > 0);
    assert_eq!(staff.count("continue"), 0);
    page.send(decision(&pending, "approve")).await;
    let mut answers = Vec::new();
    loop {
        let frame = page.until("turn_event").await;
        assert_eq!(frame["request_id"], request);
        assert_eq!(frame["turn_id"], accepted["turn_id"]);
        match frame["event"]["type"].as_str() {
            Some("done") => answers.push(frame["event"]["full_response"].clone()),
            Some("turn_terminal") => break,
            _ => {}
        }
    }
    assert_eq!(answers, [json!("Instruction accepted.")]);
    assert!(ready(&mut page).await.get("request_id").is_none());
    assert_eq!(staff.count("start"), 1);
    staff.assert_only_instruction(INSTRUCTION);
}

#[tokio::test]
async fn correction_refuses_guesses_changed_text_mixed_arguments_and_nonwaiting_runs() {
    let (fixture, staff) = fresh().await;
    for (i, prefix) in [
        "Guess revision",
        "Changed instruction",
        "Mixed arguments",
        "",
        "",
        "",
        "",
        "",
        "",
    ]
    .iter()
    .enumerate()
    {
        let mut status = waiting(7);
        match i {
            3 => status["native_session"]["phase"] = json!("working"),
            4 => status["read_projection"]["control_state"] = json!("unavailable"),
            5 => status["read_projection"]["auth_required"] = json!(true),
            6 => status["state"] = json!("TASK_STATE_INPUT_REQUIRED"),
            7 => status["status_revision"] = Value::Null,
            8 => status["cancellation"] = json!({}),
            _ => {}
        }
        staff.set_native_status(status);
        let mut socket = socket(&fixture, OWNER_TOKEN, &format!("bad-{i}")).await;
        ask(&mut socket, format!("{prefix} {INSTRUCTION}").trim()).await;
        loop {
            let event = socket.next().await.unwrap();
            assert_ne!(event["type"], "approval_request", "{i}: {event}");
            if event["type"] == "done" {
                assert_eq!(event["full_response"], "Instruction not confirmed.");
                break;
            }
        }
    }
    assert_eq!(staff.count("start"), 1);
    assert_eq!(staff.count("continue"), 0);
}

#[tokio::test]
async fn correction_rechecks_status_and_the_original_source_after_approval() {
    for case in ["stale", "revoked", "denied", "readonly"] {
        let (fixture, staff) = fresh().await;
        let mut phone = socket(&fixture, OWNER_TOKEN, "phone").await;
        let prompt = approval(&mut phone).await;
        match case {
            "stale" => staff.set_native_status(waiting(8)),
            "revoked" => {
                use reiclaw_infra::session_backend::SessionBackend;
                let sessions = reiclaw_infra::session_sqlite::SqliteSessionBackend::open_existing(
                    fixture._tmp.path(),
                )
                .unwrap();
                assert!(sessions.delete_session(&format!("gw_{SESSION}")).unwrap());
            }
            "readonly" => {
                fixture
                    .state
                    .config
                    .write()
                    .risk_profiles
                    .get_mut("test")
                    .unwrap()
                    .level = reiclaw_config::autonomy::AutonomyLevel::ReadOnly
            }
            _ => {}
        }
        phone
            .send(decision(
                &prompt,
                if case == "denied" { "deny" } else { "approve" },
            ))
            .await;
        loop {
            let event = phone.next().await.unwrap();
            assert_ne!(event["type"], "approval_request", "{case}: {event}");
            if event["type"] == "done" {
                assert_eq!(event["full_response"], "Instruction not confirmed.");
                break;
            }
        }
        if case == "denied" {
            assert!(fixture.seen.lock().iter().any(|req| {
                req["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["call_id"] == "repeat-after-denial")
            }));
        }
        assert_eq!(staff.count("start"), 1);
        assert_eq!(staff.count("continue"), 0);
    }
}

#[tokio::test]
async fn correction_never_replays_a_lost_receipt_even_on_a_later_revision() {
    let (fixture, staff) = fresh().await;
    staff.lose_continue_receipt();
    let mut phone = socket(&fixture, OWNER_TOKEN, "phone").await;
    let prompt = approval(&mut phone).await;
    phone.send(decision(&prompt, "approve")).await;
    assert_eq!(
        phone.until("done").await["full_response"],
        "Instruction not confirmed."
    );
    staff.assert_only_instruction(INSTRUCTION);
    drop(phone);
    let root = fixture._tmp.clone();
    drop(fixture);
    staff.set_native_status(waiting(9));
    let fixture = DeviceFixture::with_root(&[], true, "127.0.0.1:0".parse().unwrap(), root).await;
    configure_delegation(&fixture, &staff);
    fixture.state.config.write().gateway.bridges.clear();
    let mut retry = socket(&fixture, OWNER_TOKEN, "later").await;
    ask(&mut retry, INSTRUCTION).await;
    let mut warned = false;
    loop {
        let frame = retry.next().await.unwrap();
        assert_ne!(frame["type"], "approval_request", "{frame}");
        if frame["type"] == "tool_result"
            && frame["output"].to_string().contains("instruction_outcome")
        {
            let output: Value = serde_json::from_str(frame["output"].as_str().unwrap()).unwrap();
            assert_eq!(output["instruction_outcome"], "unresolved");
            assert!(output.get("next_turn").is_none());
            warned = true;
        }
        if frame["type"] == "done" {
            assert_eq!(frame["full_response"], "Instruction not confirmed.");
            break;
        }
    }
    assert!(warned, "status must expose the unresolved instruction");
    assert_eq!(staff.count("status"), 3);
    staff.assert_only_instruction(INSTRUCTION);
}

#[tokio::test]
async fn research_is_private_single_use_and_rechecks_the_live_profile() {
    for (case, prompts, starts) in [
        ("uppercase", 0, 0),
        ("multiline", 0, 0),
        ("private", 0, 0),
        ("deny", 1, 0),
        ("remap", 1, 0),
        ("approve", 1, 1),
        ("repeat", 1, 1),
    ] {
    let fixture = DeviceFixture::new(&[]).await;
    let staff = TestStaffPeer::new().await;
    configure_delegation(&fixture, &staff);
    {
        let mut config = fixture.state.config.write();
        config.gateway.bridges.clear();
        config.tachi.project = Some("research-project".into());
    }
        fixture
            .state
            .config
            .write()
            .tachi
            .harnesses
            .insert("research".into(), "CODEX_SOL_RESEARCH".into());
        let mut chat = socket(&fixture, OWNER_TOKEN, case).await;
        ask(
            &mut chat,
            &format!("research-probe {case} conversation sentinel"),
        )
        .await;
        let mut seen = 0;
        loop {
            let frame = chat.next().await.unwrap();
            match frame["type"].as_str() {
                Some("approval_request") => {
                    seen += 1;
                    assert_eq!(seen, 1, "never prompt twice per turn");
                    assert_eq!(frame["one_shot"], true);
                    assert_eq!(
                        frame["arguments"]["research"]["decision"],
                        "Select a reader"
                    );
                    assert_eq!(frame["arguments"]["request_id"], "read-1");
                    assert_eq!(frame["arguments_summary"], frame["arguments"].to_string());
                    if case == "remap" {
                        fixture
                            .state
                            .config
                            .write()
                            .tachi
                            .harnesses
                            .insert("research".into(), "different-profile".into());
                    }
                    chat.send(decision(
                        &frame,
                        if case == "deny" { "deny" } else { "approve" },
                    ))
                    .await;
                }
                Some("tool_call") if case != "uppercase" => assert_eq!(frame["args"], json!({})),
                Some("done") => break,
                Some("error") => panic!("{frame}"),
                _ => {}
            }
        }
        assert_eq!(seen, prompts, "{case}");
        assert_eq!(staff.count("preflight"), starts, "{case}");
        assert_eq!(staff.count("start"), starts, "{case}");
    }
}
