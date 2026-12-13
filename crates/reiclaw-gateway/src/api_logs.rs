//! `GET /api/logs` — paginated query over the persisted JSONL log.

use std::collections::{BTreeMap, HashMap};

use axum::{
    Json,
    extract::{FromRequestParts, Query},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use reiclaw_log::{
    ATTRIBUTION_FIELDS, COMPOSITE_PREFIXES, LogFilter, LogPage, is_attribution_field,
};
use serde::Serialize;

use crate::{
    AppState,
    auth::PairedAuth,
    operator_auth::{OperatorAuth, OperatorCredential},
};

const TOP_LEVEL_PARAMS: &[&str] = &[
    "since_ts",
    "until_ts",
    "until_id",
    "until_line_offset",
    "action",
    "category",
    "outcome",
    "severity_min",
    "trace_id",
    "q",
    "hide_internal",
    "limit",
];

#[derive(Debug, Serialize)]
pub struct LogsResponse {
    pub events: Vec<serde_json::Value>,
    #[deprecated(
        since = "0.8.0",
        note = "tie-breaks by lexicographic id and can silently drop events; \
                use `next_cursor_line_offset` / `until_line_offset` instead. \
                Removal tracked in zeroclaw-labs/zeroclaw#8012."
    )]
    pub next_cursor: Option<(String, String)>,
    /// Byte offset past the last event on this page. Pass back as
    /// `?until_line_offset=` on the next request to resume without
    /// re-scanning already-read bytes.
    pub next_cursor_line_offset: Option<u64>,
    /// True when the file was fully scanned for this filter.
    pub at_end: bool,
    /// Daemon start time so callers can implement "since daemon start"
    /// without an extra `/api/status` round-trip.
    pub daemon_started_at: String,
    /// Canonical attribution-field names — `ATTRIBUTION_FIELDS` plus, for
    /// each entry in `COMPOSITE_PREFIXES`, the bare prefix and its
    /// `<prefix>_type` / `<prefix>_alias` decomposed keys. The dashboard
    /// reads this instead of enumerating schema fields client-side.
    pub attribution_keys: Vec<String>,
}

fn attribution_keys_for_response() -> Vec<String> {
    let mut keys: Vec<String> = ATTRIBUTION_FIELDS
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    for prefix in COMPOSITE_PREFIXES {
        keys.push((*prefix).to_string());
        keys.push(format!("{prefix}_type"));
        keys.push(format!("{prefix}_alias"));
    }
    keys
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceiptQuery {
    node_turn: String,
    agent: String,
    session_sha256: String,
}

enum Scope {
    Ordinary(HashMap<String, String>),
    Node(ReceiptQuery),
}

/// Use exactly one existing authentication gate, selected by query mode.
/// A paired request (including legacy operator migration) cannot opt into
/// privileged evidence via ordinary log filters.
pub struct LogsQuery(Scope);

impl FromRequestParts<AppState> for LogsQuery {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        let params = Query::<HashMap<String, String>>::try_from_uri(&parts.uri);
        if !params.as_ref().is_ok_and(|p| p.contains_key("node_turn")) {
            PairedAuth::from_request_parts(parts, state).await?;
            return Ok(Self(Scope::Ordinary(
                params.map_err(IntoResponse::into_response)?.0,
            )));
        }

        let auth = OperatorAuth::from_request_parts(parts, state).await?;
        let credential = auth
            .current_credential(&state.config.read().gateway.operator, &state.pairing)
            .map_err(IntoResponse::into_response)?;
        if credential != OperatorCredential::Configured {
            return Err(StatusCode::FORBIDDEN.into_response());
        }
        let Query(q) = Query::<ReceiptQuery>::try_from_uri(&parts.uri)
            .map_err(|_| StatusCode::BAD_REQUEST.into_response())?;
        if uuid::Uuid::parse_str(&q.node_turn).is_err()
            || q.agent.trim().is_empty()
            || q.session_sha256.len() != 64
            || !q
                .session_sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(StatusCode::BAD_REQUEST.into_response());
        }
        Ok(Self(Scope::Node(q)))
    }
}

async fn node_receipts(q: ReceiptQuery) -> Response {
    use reiclaw_log::node_receipt::{Page, load};
    let path = reiclaw_log::tool_io_policy()
        .filter(|policy| policy.storage.is_enabled())
        .map(|policy| policy.path);
    let enabled = path.is_some();
    let page = if let Some(path) = path {
        match tokio::task::spawn_blocking(move || {
            load(&path, &q.node_turn, &q.agent, &q.session_sha256)
        })
        .await
        {
            Ok(Ok(page)) => page,
            _ => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    } else {
        Page {
            events: Vec::new(),
            truncated: false,
        }
    };
    Json(serde_json::json!({
        "scope": "current_log_file",
        "persistence_enabled": enabled,
        "events": page.events,
        "truncated": page.truncated,
    }))
    .into_response()
}

#[allow(deprecated)] // we still forward the legacy cursor for backwards compat
pub async fn handle_api_logs(LogsQuery(scope): LogsQuery) -> Response {
    let params = match scope {
        Scope::Ordinary(params) => params,
        Scope::Node(q) => return node_receipts(q).await,
    };
    let Some(path) = reiclaw_log::current_log_path() else {
        return Json(LogsResponse {
            events: Vec::new(),
            next_cursor: None,
            next_cursor_line_offset: None,
            at_end: true,
            daemon_started_at: reiclaw_runtime::health::daemon_started_at(),
            attribution_keys: attribution_keys_for_response(),
        })
        .into_response();
    };

    let take = |key: &str| -> Option<String> {
        params.get(key).map(String::from).filter(|s| !s.is_empty())
    };

    let severity_min = params
        .get("severity_min")
        .and_then(|raw| raw.parse::<u8>().ok());
    let hide_internal = params
        .get("hide_internal")
        .map(|raw| matches!(raw.as_str(), "true" | "1" | "yes"))
        .unwrap_or(false);
    let limit = params
        .get("limit")
        .and_then(|raw| raw.parse::<usize>().ok())
        .unwrap_or(200);
    let until_line_offset = params
        .get("until_line_offset")
        .and_then(|raw| raw.parse::<u64>().ok());

    let mut field_eq: BTreeMap<String, String> = BTreeMap::new();
    for (key, value) in &params {
        if TOP_LEVEL_PARAMS.contains(&key.as_str()) {
            continue;
        }
        if !is_attribution_field(key) {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!("unknown query parameter: {key}"),
                })),
            )
                .into_response();
        }
        if value.is_empty() {
            continue;
        }
        field_eq.insert(key.clone(), value.clone());
    }

    let filter = LogFilter {
        since_ts: take("since_ts"),
        until_ts: take("until_ts"),
        until_id: take("until_id"),
        until_line_offset,
        action: take("action"),
        category: take("category"),
        outcome: take("outcome"),
        severity_min,
        trace_id: take("trace_id"),
        q: take("q"),
        hide_internal,
        field_eq,
    };

    let LogPage {
        events,
        next_cursor,
        next_cursor_line_offset,
        at_end,
    } = match reiclaw_log::load_page(&path, &filter, limit) {
        Ok(page) => page,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("log read failed: {err:#}"),
                })),
            )
                .into_response();
        }
    };

    let events_json: Vec<serde_json::Value> = events
        .into_iter()
        .filter_map(|event| serde_json::to_value(event).ok())
        .collect();

    Json(LogsResponse {
        events: events_json,
        next_cursor,
        next_cursor_line_offset,
        at_end,
        daemon_started_at: reiclaw_runtime::health::daemon_started_at(),
        attribution_keys: attribution_keys_for_response(),
    })
    .into_response()
}
