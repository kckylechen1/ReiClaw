//! One gate for changes that decide what the agent may do and who may connect.
//!
//! Without a configured operator list every request passes to its handler, as
//! before. With one, an ordinary paired login keeps chat and reads, and these
//! changes need the owner's key.

use axum::{
    Json,
    extract::{ConnectInfo, MatchedPath, Request, State},
    http::{Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::net::SocketAddr;

use crate::{AppState, operator_auth};

/// Clients ask the owner for the key when they see this code.
pub(crate) const OWNER_KEY_REQUIRED: &str = "owner_key_required";

tokio::task_local! {
    /// Set while a handler runs for a request this gate let through.
    static ADMITTED: ();
}

/// The current request passed the owner check, so its handler need not ask for
/// an ordinary login as well.
pub(crate) fn admitted() -> bool {
    ADMITTED.try_with(|()| ()).is_ok()
}

/// `route` is the matched template, so encoded or odd paths cannot dodge it.
fn changes_settings(method: &Method, route: &str) -> bool {
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return false;
    }
    // A configured path prefix comes before the last `/api/`.
    let Some(start) = route.rfind("/api/") else {
        return false;
    };
    let route = &route[start + "/api/".len()..];
    route == "config"
        || route == "channels/bind"
        || route == "cron/settings"
        || route == "pairing/initiate"
        || route == "devices/{id}"
        || route.starts_with("config/")
        || route.starts_with("devices/{id}/")
        || route.starts_with("personality/")
        || route.starts_with("skills/")
}

pub(crate) async fn require_owner(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let settings = request
        .extensions()
        .get::<MatchedPath>()
        .is_some_and(|route| changes_settings(request.method(), route.as_str()));
    if !settings || !state.config.read().gateway.operator.is_configured() {
        return next.run(request).await;
    }
    let Some(ConnectInfo(peer)) = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .copied()
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    // With pairing off, a client that sends no credential is an ordinary one.
    let anonymous = !state.pairing.require_pairing()
        && crate::auth::bearer_token(request.headers()).is_none_or(str::is_empty);
    match operator_auth::require_operator(&state, request.headers()) {
        // A valid ordinary login is not a guess. Counting it would lock the
        // owner out of the very change they are about to unlock.
        Err((status, _)) if status == StatusCode::FORBIDDEN || anonymous => (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "code": OWNER_KEY_REQUIRED,
                "message": "Changing settings needs the owner key.",
            })),
        )
            .into_response(),
        result => {
            let key = crate::client_key_from_request(
                Some(peer),
                request.headers(),
                state.trust_forwarded_headers,
            );
            // Saving many settings in a row must not hit the pairing ceiling,
            // so only wrong keys count here.
            if let Err(limit) = state.auth_limiter.check_rate_limit_strict(&key) {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({
                        "error": format!("Too many auth attempts. Try again in {}s.", limit.retry_after_secs),
                        "retry_after": limit.retry_after_secs,
                    })),
                )
                    .into_response();
            }
            if let Err(error) = result {
                state.auth_limiter.record_attempt_strict(&key);
                return error.into_response();
            }
            ADMITTED.scope((), next.run(request)).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body, routing};
    use reiclaw_runtime::security::pairing::PairingGuard;
    use std::sync::Arc;
    use tower::ServiceExt;

    const OWNER: &str = "owner-fixture";
    const LOGIN: &str = "login-fixture";

    #[test]
    fn settings_changes_are_told_apart_from_everyday_use() {
        for (method, route) in [
            (Method::PUT, "/api/config/prop"),
            (Method::PATCH, "/api/config"),
            (Method::POST, "/api/config/sections/{section}/items/{key}"),
            (Method::POST, "/api/channels/bind"),
            (Method::PUT, "/api/personality/{filename}"),
            (Method::DELETE, "/api/skills/bundles/{alias}/skills/{name}"),
            (Method::PATCH, "/api/cron/settings"),
            (Method::POST, "/api/pairing/initiate"),
            (Method::DELETE, "/api/devices/{id}"),
            (Method::POST, "/api/devices/{id}/token/rotate"),
            (Method::PUT, "/api/base/api/config/prop"),
        ] {
            assert!(changes_settings(&method, route), "{method} {route}");
        }
        for (method, route) in [
            (Method::GET, "/api/config/list"),
            (Method::OPTIONS, "/api/config/prop"),
            (Method::POST, "/api/cron"),
            (Method::PATCH, "/api/cron/{id}"),
            (Method::POST, "/api/memory"),
            (Method::DELETE, "/api/sessions/{id}"),
            (Method::POST, "/api/devices/me/capabilities"),
            (Method::POST, "/api/pair"),
        ] {
            assert!(!changes_settings(&method, route), "{method} {route}");
        }
    }

    async fn call(state: &AppState, method: Method, token: Option<&str>) -> (StatusCode, String) {
        // The real handler authentication runs behind the gate.
        async fn handler(_auth: crate::auth::PairedAuth) -> &'static str {
            "handled"
        }
        let inner = Router::new()
            .route(
                "/api/config/prop",
                routing::get(handler).put(handler).delete(handler),
            )
            .route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                require_owner,
            ))
            .with_state(state.clone());
        let mut request = axum::http::Request::builder()
            .method(method)
            .uri("/base/api/config/prop");
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let mut request = request.body(Body::empty()).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 7], 4000))));
        let response = Router::new()
            .nest("/base", inner)
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    fn state(owner: bool) -> AppState {
        let mut config = reiclaw_config::schema::Config::default();
        if owner {
            config.gateway.operator.token_hashes = vec![PairingGuard::token_hash(OWNER)];
        }
        let mut state = crate::api::test_state(config);
        state.pairing = Arc::new(PairingGuard::new(true, &[PairingGuard::token_hash(LOGIN)]));
        state
    }

    #[tokio::test]
    async fn an_ordinary_login_reads_settings_and_only_the_owner_changes_them() {
        let state = state(true);
        assert_eq!(
            call(&state, Method::GET, Some(LOGIN)).await.0,
            StatusCode::OK
        );
        // More tries than the lockout allows: a valid login is never a guess.
        for _ in 0..=crate::auth_rate_limit::MAX_ATTEMPTS {
            let (status, body) = call(&state, Method::PUT, Some(LOGIN)).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert!(body.contains(OWNER_KEY_REQUIRED), "{body}");
        }
        for _ in 0..30 {
            assert_eq!(
                call(&state, Method::PUT, Some(OWNER)).await.0,
                StatusCode::OK
            );
        }
        // Only a settings change checks guesses, so only it takes the key.
        assert_eq!(
            call(&state, Method::GET, Some(OWNER)).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(&state, Method::PUT, None).await.0,
            StatusCode::UNAUTHORIZED
        );
        for _ in 0..crate::auth_rate_limit::MAX_ATTEMPTS {
            call(&state, Method::PUT, Some("guess")).await;
        }
        assert_eq!(
            call(&state, Method::PUT, Some(OWNER)).await.0,
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[tokio::test]
    async fn with_pairing_off_a_client_is_asked_for_the_key_and_a_wrong_key_still_counts() {
        let mut state = state(true);
        state.pairing = Arc::new(PairingGuard::new(false, &[]));
        let (status, body) = call(&state, Method::PUT, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(body.contains(OWNER_KEY_REQUIRED), "{body}");
        for _ in 0..crate::auth_rate_limit::MAX_ATTEMPTS {
            let status = call(&state, Method::PUT, Some("guess")).await.0;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        assert_eq!(
            call(&state, Method::PUT, Some("guess")).await.0,
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[tokio::test]
    async fn without_an_owner_key_an_ordinary_login_still_changes_settings() {
        let state = state(false);
        assert_eq!(
            call(&state, Method::PUT, Some(LOGIN)).await.0,
            StatusCode::OK
        );
        assert_eq!(
            call(&state, Method::PUT, Some(OWNER)).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
}
