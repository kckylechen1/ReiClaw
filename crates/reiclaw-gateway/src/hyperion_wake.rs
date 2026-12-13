//! Signed Hyperion deliveries are wake-up hints only. The configured cron job
//! pulls authoritative events over MCP, including after a replay or a missed POST.

use crate::{AppState, MAX_BODY_SIZE, client_key_from_request};
use axum::{
    body::to_bytes,
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, StatusCode},
};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::net::SocketAddr;

const EVENT: &str = "tickerboard_signal";

pub(super) async fn handle(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
) -> StatusCode {
    if state.config.read().gateway.hyperion_wake.is_none() {
        return StatusCode::NOT_FOUND;
    }
    let (parts, body) = request.into_parts();
    let key = client_key_from_request(Some(peer), &parts.headers, state.trust_forwarded_headers);
    if !state.rate_limiter.allow_webhook(&key) {
        return StatusCode::TOO_MANY_REQUESTS;
    }
    let Ok(body) = to_bytes(body, MAX_BODY_SIZE).await else {
        return StatusCode::PAYLOAD_TOO_LARGE;
    };

    // Re-read after the upload. Never carry a stale secret across a slow POST.
    let config = {
        let config = state.config.read();
        let Some(wake) = &config.gateway.hyperion_wake else {
            return StatusCode::NOT_FOUND;
        };
        if wake.validate().is_err() {
            return StatusCode::SERVICE_UNAVAILABLE;
        }
        match verify(&parts.headers, &body, &wake.hmac_secret) {
            Err(status) => return status,
            Ok(false) => return StatusCode::NO_CONTENT,
            Ok(true) => config.clone(),
        }
    };

    match tokio::task::spawn_blocking(move || {
        reiclaw_runtime::cron::hyperion::request_catch_up(&config)
    })
    .await
    {
        Ok(Ok(())) => StatusCode::ACCEPTED,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn verify(headers: &HeaderMap, body: &[u8], secret: &str) -> Result<bool, StatusCode> {
    // Match both signature aliases emitted by Router.Push, over the exact Go
    // json.Marshal bytes (including HTML escapes and field order).
    let signature = single(headers, "x-webhook-signature").ok_or(StatusCode::UNAUTHORIZED)?;
    if signature.len() != 64
        || single(headers, "x-hub-signature-256").and_then(|s| s.strip_prefix("sha256="))
            != Some(signature)
        || signature.bytes().any(|b| b.is_ascii_uppercase())
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let tag = hex::decode(signature).map_err(|_| StatusCode::UNAUTHORIZED)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    mac.update(body);
    mac.verify_slice(&tag)
        .map_err(|_| StatusCode::UNAUTHORIZED)?;

    let key = format!("hapi-tickerboard-{:x}", Sha256::digest(body));
    if single(headers, "content-type") != Some("application/json")
        || single(headers, "x-hapi-event") != Some(EVENT)
        || single(headers, "idempotency-key") != Some(key.as_str())
        || single(headers, "x-hapi-idempotency-key") != Some(key.as_str())
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    has_wake(body)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delivery {
    event_type: String,
    source: String,
    signals: Vec<PersistedSignal>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedSignal {
    id: i64,
    signal: Signal,
    // Go omits this field for legacy signals. An explicit null is malformed.
    #[serde(default, deserialize_with = "present_wake")]
    wake_event: Option<WakeHint>,
}

fn present_wake<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<WakeHint>, D::Error> {
    WakeHint::deserialize(d).map(Some)
}

#[derive(Deserialize)]
struct Signal {
    #[serde(rename = "Source")]
    _source: String,
    #[serde(default)]
    event_id: String,
}

#[derive(Deserialize)]
struct WakeHint {
    signal_id: i64,
    event_id: String,
    action: String,
    suppressed: bool,
    cursor: String,
}

fn has_wake(body: &[u8]) -> Result<bool, StatusCode> {
    // Serde also accepts positional arrays for structs. Go sends an object.
    if !body.trim_ascii_start().starts_with(b"{") {
        return Err(StatusCode::BAD_REQUEST);
    }
    let delivery: Delivery = serde_json::from_slice(body).map_err(|_| StatusCode::BAD_REQUEST)?;
    if delivery.event_type != EVENT || delivery.source != "hapi-edge" || delivery.signals.is_empty()
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut wake = false;
    for item in delivery.signals {
        if item.id <= 0 {
            return Err(StatusCode::BAD_REQUEST);
        }
        let Some(hint) = item.wake_event else {
            continue;
        };
        if hint.signal_id != item.id
            || hint.event_id.trim().is_empty()
            || (!item.signal.event_id.is_empty() && hint.event_id != item.signal.event_id)
            || hint.action != "push"
            || hint.suppressed
            || hint.cursor.trim().is_empty()
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        wake = true;
    }
    Ok(wake)
}

#[cfg(test)]
mod tests;
