use super::*;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path, query_param},
};

async fn connect(fixture: &DeviceFixture, token: &str, headers: &str, granted: bool) -> DeviceWire {
    let (status, mut socket) = DeviceWire::upgrade_with_headers(
        fixture.address,
        &format!("/ws/chat?agent=device-agent&session_id={SESSION}"),
        token,
        headers,
    )
    .await;
    assert_eq!(status, 101);
    socket.until("session_start").await;
    socket.send(json!({"type":"connect"})).await;
    let frame = socket.until("connected").await;
    assert_eq!(
        frame.get("harness_activity"),
        granted.then_some(&Value::Bool(true))
    );
    socket
}

#[tokio::test]
async fn activity_is_private_to_the_granted_socket_and_rechecks_device_authority() {
    let server = MockServer::start().await;
    let id = uuid::Uuid::new_v4();
    let metadata = json!({
        "contract":"tachi.harness_activity.v1","observed_at":"2026-12-29T10:00:00Z",
        "active_window_secs":300,"enabled_harnesses":["codex"], "more":false,
        "harnesses":{"codex":{"enabled":true,"state":"ok","sessions":1,"unavailable_sessions":0,"truncated":false}},
        "items":[{"harness":"codex","session_id":id.to_string(),"open_ref":format!("codex://session/{id}"),
            "observed_state":"active_recently","title":"Audit parser","project":"example",
            "last_activity_at":"2026-12-29T09:59:59Z","workspace":"/private/path","prompt":"private body"}]
    });
    Mock::given(method("GET"))
        .and(path("/harness-activity"))
        .and(query_param("harness", "codex"))
        .respond_with(ResponseTemplate::new(200).set_body_json(metadata))
        .expect(1)
        .mount(&server)
        .await;
    let mut fixture = DeviceFixture::with_devices(
        &[],
        true,
        "127.0.0.1:0".parse().unwrap(),
        Arc::new(tempfile::tempdir().unwrap()),
        true,
    )
    .await;
    let registry = fixture.state.device_registry.as_ref().unwrap();
    registry
        .reconcile_from_token_hashes(&[reiclaw_config::tokens::hash_token(OWNER_TOKEN)])
        .unwrap();
    let device_id = registry.list().unwrap()[0].id.clone();
    registry
        .reconcile_from_token_hashes(&fixture.state.pairing.tokens())
        .unwrap();
    let endpoint = format!("{}/mcp", server.uri());
    {
        let mut config = fixture.state.config.write();
        config.gateway.bridges.clear();
        config.gateway.require_pairing = true;
        config.gateway.session_persistence = true;
        config.tachi.enabled = true;
        config.tachi.endpoint.clone_from(&endpoint);
    }
    let query = json!({"type":"message","id":"activity-1","content":"/activity codex","appearance":"green coat","attachments":[]});
    let mut disabled = fixture.socket(OWNER_TOKEN).await;
    disabled.send(query.clone()).await;
    assert_eq!(disabled.until("btw_error").await["id"], "activity-1");
    let app = axum::Router::new()
        .route("/ws/chat", axum::routing::get(handle_ws_chat))
        .layer(axum::Extension(activity::Access::fixture(
            device_id.clone(),
            endpoint,
        )))
        .with_state(fixture.state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    fixture.address = listener.local_addr().unwrap();
    fixture.tasks.push(::reiclaw_log::spawn!(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    }));
    let key = format!("X-ReiClaw-Activity-Key: {}\r\n", "a".repeat(64));
    for headers in [
        String::new(),
        format!("X-ReiClaw-Activity-Key: {}\r\n", "b".repeat(64)),
        key.repeat(2),
        format!("{key}Forwarded: for=example\r\n"),
    ] {
        let mut forwarded = connect(&fixture, OWNER_TOKEN, &headers, false).await;
        forwarded.send(query.clone()).await;
        assert_eq!(forwarded.until("btw_error").await["id"], "activity-1");
    }
    let mut owner = connect(&fixture, OWNER_TOKEN, &key, true).await;
    let mut other = connect(&fixture, DEVICE_TOKEN, &key, false).await;
    let mut forged = query.clone();
    forged["source"] = json!("owner");
    owner.send(forged).await;
    assert_eq!(owner.until("error").await["code"], "INVALID_ACTIVITY_QUERY");
    owner.send(query.clone()).await;
    assert_eq!(owner.until("ack").await["turn"], "btw");
    let answer = owner.until("btw_response").await;
    assert_eq!(answer["id"], "activity-1");
    let text = answer["full_response"].as_str().unwrap();
    assert!(
        text.contains("Audit parser") && text.contains(&id.to_string()),
        "{text}"
    );
    assert!(!text.contains("private"));
    other.send(query.clone()).await;
    assert_eq!(other.next().await.unwrap()["type"], "ack");
    assert_eq!(other.next().await.unwrap()["type"], "btw_error");
    let registry = Arc::clone(registry);
    Mock::given(method("GET"))
        .and(query_param("harness", "claude"))
        .and(query_param("require_metadata_only", "true"))
        .respond_with(move |_: &wiremock::Request| {
            registry.revoke(&device_id).unwrap();
            ResponseTemplate::new(200).set_body_json(json!({
                "contract":"tachi.harness_activity.v1","observed_at":"2026-12-29T10:00:00Z",
                "active_window_secs":300,"enabled_harnesses":[],"more":false,"items":[],
                "harnesses":{"claude":{"enabled":false,"state":"disabled"}}
            }))
        })
        .expect(1)
        .mount(&server)
        .await;
    owner
        .send(json!({"type":"message","id":"during","content":"/activity claude"}))
        .await;
    assert_eq!(owner.until("btw_error").await["id"], "during");
    owner.send(query).await;
    assert_eq!(owner.until("btw_error").await["id"], "activity-1");
    assert!(fixture.seen.lock().is_empty());
}
