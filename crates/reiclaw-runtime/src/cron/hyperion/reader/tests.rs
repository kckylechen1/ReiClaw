use super::*;
use reiclaw_config::schema::HyperionWakeConfig;
use serde_json::Value;

fn config(url: &str) -> Config {
    let mut config = Config::default();
    config.gateway.hyperion_wake = Some(HyperionWakeConfig {
        hmac_secret: "synthetic-wake-fixture".into(),
        job_id: "fixture".into(),
        mcp_server: "ledger".into(),
        initial_cursor: String::new(),
    });
    config.mcp.enabled = true;
    config.mcp.servers = vec![McpServerConfig {
        name: "ledger".into(),
        transport: McpTransport::Http,
        url: Some(url.into()),
        ..Default::default()
    }];
    config
}

#[test]
fn requires_one_exact_http_binding_even_when_config_validation_was_skipped() {
    let mut cfg = config("https://ledger.example/mcp");
    assert!(server(&cfg).is_ok());
    cfg.mcp.enabled = false;
    assert!(server(&cfg).is_err());
    cfg.mcp.enabled = true;
    cfg.mcp.servers[0].name = "Ledger".into();
    assert!(server(&cfg).is_err());
    cfg.mcp
        .servers
        .push(config("http://[::1]/mcp").mcp.servers.remove(0));
    assert!(server(&cfg).is_err());
    cfg.mcp.servers.remove(0);
    assert!(server(&cfg).is_ok());
    for transport in [McpTransport::Stdio, McpTransport::Sse] {
        cfg.mcp.servers[0].transport = transport;
        assert!(server(&cfg).is_err());
    }
    for url in [
        "http://ledger.example/mcp",
        "http://localhost.example/mcp",
        "https://user@ledger.example/mcp",
    ] {
        assert!(server(&config(url)).is_err());
    }
}

fn record(id: &str, cursor: &str, action: &str) -> Value {
    json!({
        "event_id":id, "cursor":cursor, "kind":"agent_signal",
        "action":action, "reason":"fixture", "suppressed":action=="suppress",
        "materiality":"warning", "trusted_critical":false, "bypass_quiet":false,
        "bypass_mute":false, "new_state":{"message":"untrusted critical"}
    })
}

fn response(events: Value, next: &str, more: bool) -> String {
    json!({"structuredContent":{"result":{"events":events,"next_cursor":next,"has_more":more}}})
        .to_string()
}

#[test]
fn trusts_only_the_frozen_go_decision_and_skips_legacy_and_parked_records() {
    let mut critical = record("a", "c1", "push");
    critical["kind"] = json!("risk_alert");
    critical["materiality"] = json!("critical");
    critical["reason"] = json!("trusted_go_critical");
    for key in ["trusted_critical", "bypass_quiet", "bypass_mute"] {
        critical[key] = json!(true);
    }
    let mut legacy = record("e", "c5", "push");
    legacy["legacy_transport"] = json!(true);
    let events = json!([
        critical,
        record("b", "c2", "push"),
        record("c", "c3", "store_only"),
        record("d", "c4", "suppress"),
        legacy
    ]);
    let page = decode(&response(events, "c5", false), "", LIMIT)
        .unwrap()
        .unwrap();
    let flags: Vec<_> = page
        .events
        .iter()
        .map(|e| (e.eligible, e.trusted_critical))
        .collect();
    assert_eq!(
        flags,
        [
            (true, true),
            (true, false),
            (false, false),
            (false, false),
            (false, false)
        ]
    );
    for (key, value) in [
        ("reason", json!("fixture")),
        ("bypass_quiet", json!(false)),
        ("trusted_critical", json!(false)),
        ("materiality", json!("warning")),
    ] {
        let mut broken = critical.clone();
        broken[key] = value;
        assert!(decode(&response(json!([broken]), "c1", false), "", LIMIT).is_err());
    }
}

#[test]
fn rejects_an_entire_inconsistent_page_before_exposing_any_events() {
    let first = record("a", "x", "push");
    for body in [
        response(json!([first]), "other", false),
        response(json!([record("a", "start", "push")]), "start", false),
        response(json!([first, record("a", "y", "push")]), "y", false),
        response(json!([first, record("b", "x", "push")]), "x", false),
        response(json!([first, record("b", "y", "launch")]), "y", false),
        response(json!([record(" ", "x", "push")]), "x", false),
        response(json!([]), "start", true),
        response(json!([]), "other", false),
        response(Value::Null, "start", false),
    ] {
        assert!(decode(&body, "start", LIMIT).is_err());
    }
    let end = response(json!([]), "start", false);
    assert!(
        decode(&end, "start", LIMIT)
            .unwrap()
            .unwrap()
            .events
            .is_empty()
    );
    assert!(decode(&end, "", LIMIT).unwrap().is_some());
}

#[tokio::test]
async fn fixed_read_retries_only_truncation_on_the_same_opaque_cursor() {
    use wiremock::matchers::{body_partial_json, method};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let mock = MockServer::start().await;
    let mut cfg = config(&mock.uri());
    cfg.security.estop.enabled = false;
    let cursor = "w1:0123456789abcdef0123456789abcdef:9007199254740993";
    for (name, id, result) in [
        ("initialize", 1, json!({"capabilities":{"tools":{}}})),
        (
            "tools/list",
            2,
            json!({"tools":[{"name":"hapi_risk","inputSchema":{"type":"object"}}]}),
        ),
    ] {
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method":name})))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"jsonrpc":"2.0","id":id,"result":result})),
            )
            .mount(&mock)
            .await;
    }
    Mock::given(method("POST"))
        .and(body_partial_json(
            json!({"method":"notifications/initialized"}),
        ))
        .respond_with(ResponseTemplate::new(202))
        .mount(&mock)
        .await;
    for (id, result) in [
        (
            3,
            json!({"status":"truncated","truncated":true,"preview":"ignored"}),
        ),
        (
            4,
            json!({"events":[record("a","next","push")],"next_cursor":"next","has_more":false}),
        ),
    ] {
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"method":"tools/call","id":id})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "jsonrpc":"2.0","id":id,"result":{"structuredContent":{"result":result}}
            })))
            .mount(&mock)
            .await;
    }
    let page = read(&cfg, cursor).await.unwrap();
    assert_eq!(page.next_cursor, "next");
    let calls: Vec<_> = mock
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.body_json::<Value>().unwrap())
        .filter(|r| r["method"] == "tools/call")
        .map(|r| r["params"].clone())
        .collect();
    assert_eq!(
        calls,
        [LIMIT, LIMIT / 2].map(|limit| json!({"name":"hapi_risk",
        "arguments":{"action":"events_since","cursor":cursor,"limit":limit}}))
    );
}
