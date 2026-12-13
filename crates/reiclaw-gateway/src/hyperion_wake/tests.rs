use super::*;
use crate::{GatewayRateLimiter, api::test_state};
use axum::{Router, body::Body, routing::post};
use reiclaw_config::schema::{Config, HyperionWakeConfig};
use std::sync::Arc;
use tower::ServiceExt;

// Synthetic Go Router.Push vectors. Keep the original bytes and both
// digests independent of the Rust implementation under test.
const SECRET: &str = "synthetic-test-only";

const PUSH: &str = r#"{"event_type":"tickerboard_signal","signals":[{"id":1,"signal":{"Source":"test-feed","Priority":"","Symbol":"FIXTURE","Name":"","Condition":"demo","Severity":"warning","Message":"synthetic \u003cOPEN\u003e \u0026 \"Critical\"","Context":null,"event_id":"event-1","as_of":"2026-09-01T00:00:00Z"},"wake_event":{"event_id":"event-1","scope":"symbol","kind":"agent_signal","prior_state":{},"new_state":{"condition":"demo","message":"synthetic \u003cOPEN\u003e \u0026 \"Critical\"","severity":"warning"},"evidence_refs":[],"dedupe_key":"test-feed:event-1","materiality":"warning","as_of":"2026-09-01T00:00:00Z","cursor":"w1:11111111111111111111111111111111:9007199254740993","subject":"FIXTURE","action":"push","reason":"within_budget","suppressed":false,"signal_id":1,"holdings_relevant":true,"trusted_critical":false,"bypass_quiet":false,"bypass_mute":false,"budget_day":"2026-09-01","budget_limit":1}}],"source":"hapi-edge"}"#;
const PUSH_TAG: &str = "c9272894170f96762956cbc753e89e3ae117d39c339ef492559cc98c40d04d30";
const PUSH_KEY: &str =
    "hapi-tickerboard-423e6bc5f827bb35ef712461c70e37e1e2449f4efc6ed3edc6b878b872dbc0f1";
const LEGACY: &str = r#"{"event_type":"tickerboard_signal","signals":[{"id":42,"signal":{"Source":"test-feed","Priority":"","Symbol":"FIXTURE","Name":"","Condition":"demo","Severity":"warning","Message":"synthetic \u003cOPEN\u003e \u0026 \"Critical\"","Context":null,"event_id":"event-1","as_of":"2026-09-01T00:00:00Z"}}],"source":"hapi-edge"}"#;
const LEGACY_TAG: &str = "4d97f2b5956abd9800fedeb5be27826bc99a9d7739c078c5cb3190e8655558e7";
const LEGACY_KEY: &str =
    "hapi-tickerboard-b7797433539b7d6501043e2102e1866ab808206c28a45515cf576342d4939819";

fn headers(tag: &str, key: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("content-type", "application/json".parse().unwrap());
    headers.insert("x-hapi-event", "tickerboard_signal".parse().unwrap());
    headers.insert("x-webhook-signature", tag.parse().unwrap());
    headers.insert(
        "x-hub-signature-256",
        format!("sha256={tag}").parse().unwrap(),
    );
    headers.insert("idempotency-key", key.parse().unwrap());
    headers.insert("x-hapi-idempotency-key", key.parse().unwrap());
    headers
}

#[test]
fn signed_go_bytes_verify_and_legacy_delivery_is_a_noop() {
    let h = headers(PUSH_TAG, PUSH_KEY);
    assert_eq!(verify(&h, PUSH.as_bytes(), SECRET), Ok(true));
    assert_eq!(
        verify(&headers(LEGACY_TAG, LEGACY_KEY), LEGACY.as_bytes(), SECRET),
        Ok(false)
    );
    assert_eq!(
        verify(&h, PUSH.as_bytes(), "wrong"),
        Err(StatusCode::UNAUTHORIZED)
    );
    assert_eq!(
        verify(&h, format!("{PUSH} ").as_bytes(), SECRET),
        Err(StatusCode::UNAUTHORIZED)
    );
    assert_eq!(
        verify(&headers(LEGACY_TAG, PUSH_KEY), PUSH.as_bytes(), SECRET),
        Err(StatusCode::UNAUTHORIZED)
    );
    assert_eq!(
        verify(&headers(PUSH_TAG, LEGACY_KEY), PUSH.as_bytes(), SECRET),
        Err(StatusCode::BAD_REQUEST)
    );
}

#[test]
fn every_producer_header_is_required_unique_and_bound_to_the_body() {
    let original = headers(PUSH_TAG, PUSH_KEY);
    for (name, value) in &original {
        let mut h = original.clone();
        h.remove(name);
        assert!(
            verify(&h, PUSH.as_bytes(), SECRET).is_err(),
            "missing {name}"
        );
        h.insert(name, "different".parse().unwrap());
        assert!(verify(&h, PUSH.as_bytes(), SECRET).is_err(), "wrong {name}");
        h.insert(name, value.clone());
        h.append(name, value.clone());
        assert!(
            verify(&h, PUSH.as_bytes(), SECRET).is_err(),
            "duplicate {name}"
        );
    }
}

#[test]
fn malformed_or_inconsistent_hints_reject_the_entire_delivery() {
    for (from, to) in [
        ("hapi-edge", "other"),
        ("tickerboard_signal", "other"),
        (r#""id":1"#, r#""id":1,"id":1"#),
        (r#""signal_id":1"#, r#""signal_id":2"#),
        ("event-1", "other"),
        ("push", "suppress"),
        (r#""suppressed":false"#, r#""suppressed":true"#),
        (r#""wake_event":"#, r#""wake_event":null,"other":"#),
        (
            r#"],"source""#,
            r#",{"id":2,"signal":{"Source":"test-feed"},"wake_event":null}],"source""#,
        ),
    ] {
        let body = PUSH.replacen(from, to, 1);
        assert_eq!(
            has_wake(body.as_bytes()),
            Err(StatusCode::BAD_REQUEST),
            "{from}"
        );
    }
}

async fn post_fixture(state: &AppState, h: HeaderMap, body: impl Into<Body>) -> StatusCode {
    let mut request = axum::http::Request::post("/webhooks/tickerboard_signal")
        .extension(ConnectInfo("192.0.2.1:443".parse::<SocketAddr>().unwrap()))
        .body(body.into())
        .unwrap();
    *request.headers_mut() = h;
    Router::new()
        .route("/webhooks/tickerboard_signal", post(handle))
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn post_uses_live_binding_gateway_size_and_webhook_rate_limits() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = test_state(Config {
        data_dir: dir.path().to_path_buf(),
        config_path: dir.path().join("config.toml"),
        ..Config::default()
    });
    state.rate_limiter = Arc::new(GatewayRateLimiter::new(1, 4, 100));
    let h = headers(PUSH_TAG, PUSH_KEY);
    assert_eq!(
        post_fixture(&state, h.clone(), PUSH).await,
        StatusCode::NOT_FOUND
    );
    state.config.write().gateway.hyperion_wake = Some(HyperionWakeConfig {
        hmac_secret: SECRET.into(),
        job_id: uuid::Uuid::new_v4().to_string(),
        mcp_server: "fixture".into(),
        initial_cursor: String::new(),
    });
    assert_eq!(
        post_fixture(&state, h.clone(), vec![0; MAX_BODY_SIZE + 1]).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        post_fixture(&state, h.clone(), LEGACY).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post_fixture(&state, headers(LEGACY_TAG, LEGACY_KEY), LEGACY).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        // A verified push cannot claim success without the bound cron job and MCP server.
        post_fixture(&state, h.clone(), PUSH).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        post_fixture(&state, h, PUSH).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}
