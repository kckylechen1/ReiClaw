//! Owner-only controls over the existing bridge outbox; never source execution.
use crate::AppState;
use crate::operator_auth::{OperatorAuth, OperatorCredential};
use axum::{
    Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use reiclaw_infra::bridge_outbox::{BridgeOutbox, OwnerActionRequest};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/attention/{bridge}", get(list))
        .route("/api/attention/{bridge}/{id}", get(inspect).post(act))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Action {
    recipient: String,
    source_kind: String,
    source_id: String,
    action: String,
    until: Option<i64>,
    request_id: Option<String>,
    #[serde(default)]
    replay_only: bool,
}

fn failure(status: StatusCode, code: &str) -> Response {
    (status, axum::Json(serde_json::json!({"code": code}))).into_response()
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    #[serde(default)]
    after_seq: i64,
}

async fn list(
    State(state): State<AppState>,
    Path(bridge): Path<String>,
    _auth: OperatorAuth,
    Query(query): Query<ListQuery>,
) -> Response {
    let data_dir = state.config.read().data_dir.clone();
    let result = tokio::task::spawn_blocking(move || {
        BridgeOutbox::shared(&data_dir).and_then(|outbox| {
            Ok((
                outbox.list(&bridge, query.after_seq, 100)?,
                outbox.mutes(&bridge)?,
            ))
        })
    })
    .await;
    match result {
        Ok(Ok((items, mutes))) => {
            axum::Json(serde_json::json!({"items":items,"mutes":mutes})).into_response()
        }
        Ok(Err(_)) | Err(_) => failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "attention_store_unavailable",
        ),
    }
}

async fn inspect(
    State(state): State<AppState>,
    Path((bridge, id)): Path<(String, String)>,
    _auth: OperatorAuth,
) -> Response {
    let data_dir = state.config.read().data_dir.clone();
    let result = tokio::task::spawn_blocking(move || {
        BridgeOutbox::shared(&data_dir).and_then(|outbox| outbox.inspect(&bridge, &id))
    })
    .await;
    match result {
        Ok(Ok(Some(item))) => axum::Json(item).into_response(),
        Ok(Ok(None)) => failure(StatusCode::NOT_FOUND, "attention_candidate_not_found"),
        Ok(Err(_)) | Err(_) => failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "attention_store_unavailable",
        ),
    }
}

fn action_credential(
    state: &AppState,
    auth: &OperatorAuth,
    outbox: &BridgeOutbox,
) -> Result<OperatorCredential, (StatusCode, &'static str)> {
    let unavailable = (
        StatusCode::SERVICE_UNAVAILABLE,
        "attention_store_unavailable",
    );
    // Notification writers can hold config while entering this outbox. Never
    // wait for config while holding the outbox writer in the opposite order.
    let config = state.config.try_read().ok_or(unavailable)?;
    let credential = auth.current_credential(&config.gateway.operator, &state.pairing)?;
    if !outbox.is_for_data_dir(&config.data_dir) {
        return Err(unavailable);
    }
    Ok(credential)
}

async fn act(
    State(state): State<AppState>,
    Path((bridge, id)): Path<(String, String)>,
    auth: OperatorAuth,
    body: Bytes,
) -> Response {
    let Ok(action) = serde_json::from_slice::<Action>(&body) else {
        return failure(StatusCode::BAD_REQUEST, "attention_invalid_action");
    };
    match tokio::task::spawn_blocking(move || apply_action(state, bridge, id, auth, action)).await {
        Ok(response) => response,
        Err(_) => failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "attention_store_unavailable",
        ),
    }
}

fn apply_action(
    state: AppState,
    bridge: String,
    id: String,
    auth: OperatorAuth,
    action: Action,
) -> Response {
    let owner = reiclaw_runtime::security::pairing::PairingGuard::token_hash(auth.token());
    let data_dir = state.config.read().data_dir.clone();
    let outbox = match BridgeOutbox::shared(&data_dir) {
        Ok(outbox) => outbox,
        Err(_) => {
            return failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "attention_store_unavailable",
            );
        }
    };
    let admit = || {
        let credential = action_credential(&state, &auth, &outbox)?;
        Ok(OwnerActionRequest {
            bridge: &bridge,
            recipient: &action.recipient,
            source_kind: &action.source_kind,
            source_id: &action.source_id,
            candidate_id: &id,
            action: &action.action,
            until: action.until,
            owner: &owner,
            request_id: action.request_id.as_deref(),
            verified_operator: credential == OperatorCredential::Configured,
        })
    };
    let result = if action.replay_only {
        outbox.confirm_owner_action_with_admission(admit)
    } else {
        outbox.owner_action_with_admission(admit)
    };
    match result {
        Ok(Ok(true)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(false)) => failure(StatusCode::NOT_FOUND, "attention_candidate_not_found"),
        Ok(Err((StatusCode::SERVICE_UNAVAILABLE, code))) => {
            failure(StatusCode::SERVICE_UNAVAILABLE, code)
        }
        Ok(Err(denial)) => denial.into_response(),
        Err(error) if error.downcast_ref::<rusqlite::Error>().is_some() => failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "attention_store_unavailable",
        ),
        Err(_) => failure(StatusCode::CONFLICT, "attention_action_not_applied"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reiclaw_runtime::security::pairing::PairingGuard;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn request(
        addr: SocketAddr,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: &str,
    ) -> (u16, String) {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let auth = token
            .map(|token| format!("Authorization: Bearer {token}\r\n"))
            .unwrap_or_default();
        let wire = format!(
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(wire.as_bytes()).await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            stream.read_to_string(&mut response),
        )
        .await
        .unwrap()
        .unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        (
            head.split_whitespace().nth(1).unwrap().parse().unwrap(),
            body.into(),
        )
    }

    #[test]
    fn attention_request_identity_is_optional_and_not_an_authority_claim() {
        let mut body = serde_json::json!({
            "recipient": "42",
            "source_kind": "cron",
            "source_id": "job",
            "action": "dismiss"
        });
        let legacy: Action = serde_json::from_value(body.clone()).unwrap();
        assert!(legacy.request_id.is_none());

        body["request_id"] = serde_json::json!("123:example");
        let identified: Action = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(identified.request_id.as_deref(), Some("123:example"));

        // The operator credential and verification posture are host-owned.
        body["verified_operator"] = serde_json::json!(true);
        assert!(serde_json::from_value::<Action>(body).is_err());
    }

    #[tokio::test]
    async fn action_admission_refuses_a_busy_or_replaced_configuration() {
        use axum::extract::{ConnectInfo, FromRequestParts};
        use axum::http::Request;
        use std::sync::mpsc;

        let tmp = tempfile::tempdir().unwrap();
        let state = crate::tests::admin_paircode_state(&tmp, false, false);
        state.config.write().gateway.operator.token_hashes =
            vec![PairingGuard::token_hash("owner-test")];
        let outbox = BridgeOutbox::shared(&state.config.read().data_dir).unwrap();
        let (mut parts, ()) = Request::get("/")
            .header("authorization", "Bearer owner-test")
            .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12345))))
            .body(())
            .unwrap()
            .into_parts();
        let auth = OperatorAuth::from_request_parts(&mut parts, &state)
            .await
            .unwrap();
        let unavailable = Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "attention_store_unavailable",
        ));

        let config = state.config.clone();
        std::thread::scope(|scope| {
            let (ready, held) = mpsc::channel();
            let (release, done) = mpsc::channel();
            scope.spawn(move || {
                let _write = config.write();
                ready.send(()).unwrap();
                // A blocking read regression must fail the assertion, never hang the suite.
                let _ = done.recv_timeout(std::time::Duration::from_secs(3));
            });
            held.recv().unwrap();
            assert_eq!(action_credential(&state, &auth, &outbox), unavailable);
            release.send(()).unwrap();
        });
        assert_eq!(
            action_credential(&state, &auth, &outbox),
            Ok(OperatorCredential::Configured)
        );
        state.config.write().data_dir = tmp.path().join("replacement");
        assert_eq!(action_credential(&state, &auth, &outbox), unavailable);
    }

    #[tokio::test]
    async fn identified_action_records_the_current_operator_credential() {
        use axum::{body::Body, extract::ConnectInfo, http::Request};
        use rusqlite::OptionalExtension;
        use tower::ServiceExt;

        for (configured, rotate_during_body, status, expected_verified) in [
            (true, false, StatusCode::NO_CONTENT, Some(true)),
            (false, false, StatusCode::NO_CONTENT, Some(false)),
            (true, true, StatusCode::UNAUTHORIZED, None),
            (false, true, StatusCode::FORBIDDEN, None),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let mut state = crate::tests::admin_paircode_state(&tmp, false, false);
            state.pairing = Arc::new(PairingGuard::new(
                true,
                &[PairingGuard::token_hash("paired-test")],
            ));
            let token = if configured {
                "operator-test"
            } else {
                "paired-test"
            };
            let actor = PairingGuard::token_hash(token);
            if configured {
                state.config.write().gateway.operator.token_hashes = vec![actor.clone()];
            }
            let data_dir = state.config.read().data_dir.clone();
            let outbox = BridgeOutbox::shared(&data_dir).unwrap();
            let id = outbox
                .enqueue_source("tg", "42", None, "notice", "cron", "job", "run")
                .unwrap();
            let request_id = format!(
                "{}:{}",
                reiclaw_api::time::epoch_second(jiff::Timestamp::now()),
                uuid::Uuid::new_v4()
            );
            let body = serde_json::json!({
                "recipient": "42", "source_kind": "cron", "source_id": "job",
                "action": "dismiss", "request_id": request_id,
            })
            .to_string();
            let config = state.config.clone();
            // Axum completes the parts extractors before it polls the body.
            let body = Body::from_stream(futures_util::stream::once(async move {
                if rotate_during_body {
                    config.write().gateway.operator.token_hashes =
                        vec![PairingGuard::token_hash("replacement-test")];
                }
                Ok::<_, std::convert::Infallible>(Bytes::from(body))
            }));
            let request = Request::post(format!("/api/attention/tg/{id}"))
                .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12345))))
                .header("authorization", format!("Bearer {token}"))
                .body(body)
                .unwrap();
            let response = routes().with_state(state).oneshot(request).await.unwrap();
            assert_eq!(response.status(), status);

            let db =
                rusqlite::Connection::open(data_dir.join("sessions/bridge_outbox.db")).unwrap();
            let evidence: Option<(String, bool)> = db.query_row(
                "SELECT actor, verified_operator FROM bridge_attention_action_evidence WHERE request_id=?1",
                [&request_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional().unwrap();
            assert_eq!(
                evidence,
                expected_verified.map(|verified| (actor, verified))
            );
            let receipt = outbox.inspect("tg", &id).unwrap().unwrap();
            assert_eq!(
                receipt["delivery_state"],
                if expected_verified.is_some() {
                    "dismissed"
                } else {
                    "accepted"
                }
            );
        }
    }

    #[tokio::test]
    async fn http_attention_lists_exact_candidates_and_requires_owner_actions_without_pairing() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = crate::tests::admin_paircode_state(&tmp, false, false);
        state.pairing = Arc::new(PairingGuard::new(
            false,
            &[PairingGuard::token_hash("owner-token")],
        ));
        state.config.write().gateway.bridges.insert(
            "tg".into(),
            reiclaw_config::schema::GatewayBridgeConfig {
                token_hash: PairingGuard::token_hash("bridge-token"),
                ..Default::default()
            },
        );
        let store = BridgeOutbox::shared(&state.config.read().data_dir).unwrap();
        let id = store
            .enqueue_source("tg", "42", None, "private notice", "cron", "job", "run")
            .unwrap();
        // Same live-server harness and connect-info path as the gateway's WS
        // tests, with the production route builder and HTTP body-limit layer.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let db_path = state
            .config
            .read()
            .data_dir
            .join("sessions/bridge_outbox.db");
        let app = routes()
            .with_state(state)
            .layer(tower_http::limit::RequestBodyLimitLayer::new(
                crate::MAX_BODY_SIZE,
            ));
        let server = reiclaw_log::spawn!(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let path = format!("/api/attention/tg/{id}");
        let action = serde_json::json!({"recipient":"42","source_kind":"cron","source_id":"job","action":"dismiss"}).to_string();
        for token in [None, Some("bridge-token")] {
            assert_eq!(
                request(addr, "GET", "/api/attention/tg", token, "").await.0,
                401
            );
            assert_eq!(request(addr, "GET", &path, token, "").await.0, 401);
            assert_eq!(request(addr, "POST", &path, token, &action).await.0, 401);
        }
        let owner = Some("owner-token");
        let (status, body) = request(addr, "GET", "/api/attention/tg?after_seq=0", owner, "").await;
        assert_eq!(status, 200);
        let listed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(listed["items"][0]["id"], id);
        assert_eq!(listed["items"][0]["delivery_state"], "accepted");
        assert!(listed["items"][0].get("content").is_none());
        let (status, body) = request(addr, "GET", &path, owner, "").await;
        assert_eq!(status, 200);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap()["source_id"],
            "job"
        );
        let wrong = serde_json::json!({"recipient":"42","source_kind":"cron","source_id":"another-job","action":"dismiss"}).to_string();
        assert_eq!(request(addr, "POST", &path, owner, &wrong).await.0, 404);
        assert_eq!(
            store.inspect("tg", &id).unwrap().unwrap()["delivery_state"],
            "accepted"
        );
        let db = rusqlite::Connection::open(db_path).unwrap();
        db.execute_batch("CREATE TRIGGER reject_attention_update BEFORE UPDATE ON bridge_outbox BEGIN SELECT RAISE(ABORT, 'test storage failure'); END;").unwrap();
        assert_eq!(request(addr, "POST", &path, owner, &action).await.0, 503);
        assert_eq!(
            store.inspect("tg", &id).unwrap().unwrap()["delivery_state"],
            "accepted"
        );
        db.execute_batch("DROP TRIGGER reject_attention_update")
            .unwrap();
        assert_eq!(request(addr, "POST", &path, owner, &action).await.0, 204);
        assert_eq!(request(addr, "POST", &path, owner, &action).await.0, 409);
        assert_eq!(
            store.inspect("tg", &id).unwrap().unwrap()["delivery_state"],
            "dismissed"
        );
        let identified = |action: &str| {
            let now = reiclaw_api::time::epoch_second(jiff::Timestamp::now());
            serde_json::json!({
                "recipient": "42", "source_kind": "cron", "source_id": "job",
                "action": action, "request_id": format!("{now}:{}", uuid::Uuid::new_v4()),
            })
            .to_string()
        };
        // A client can lose the response even when the source was already unmuted.
        let old_unmute = identified("unmute");
        assert_eq!(
            request(addr, "POST", &path, owner, &old_unmute).await.0,
            204
        );
        assert_eq!(
            request(addr, "POST", &path, owner, &identified("mute"))
                .await
                .0,
            204
        );
        assert_eq!(
            request(addr, "POST", &path, owner, &old_unmute).await.0,
            204
        );
        assert_eq!(store.inspect("tg", &id).unwrap().unwrap()["muted"], true);

        // A disconnected client cannot tell a lost response from a lost request.
        // Confirm only an exact receipt, even for an unchanged unmute.
        let replay = |body: &str| {
            let mut action: serde_json::Value = serde_json::from_str(body).unwrap();
            action["replay_only"] = true.into();
            action.to_string()
        };
        let confirmed = replay(&old_unmute);
        assert_eq!(request(addr, "POST", &path, owner, &confirmed).await.0, 204);
        assert_eq!(request(addr, "POST", &path, None, &confirmed).await.0, 401);
        for unrecorded in [identified("unmute"), identified("mute"), action] {
            assert_eq!(
                request(addr, "POST", &path, owner, &replay(&unrecorded))
                    .await
                    .0,
                409
            );
        }
        let mut wrong: serde_json::Value = serde_json::from_str(&confirmed).unwrap();
        wrong["recipient"] = "different".into();
        assert_eq!(
            request(addr, "POST", &path, owner, &wrong.to_string())
                .await
                .0,
            409
        );
        assert_eq!(store.inspect("tg", &id).unwrap().unwrap()["muted"], true);
        server.abort();
    }
}
