//! Private side query. Never publish a response on the shared conversation.
use super::{AppState, ChatSurface, WsTurnScope, operator_source_allowed, redact_frame_text};
use reiclaw_config::{
    schema::Config,
    security::SecretStore,
    tokens::{constant_time_eq, hash_token},
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

#[derive(Clone, Default)]
pub struct Access(Option<Arc<Grant>>);

struct Grant {
    device_id: String,
    client_key_hash: String,
    endpoint: String,
    delegation_enabled: bool,
    resolve: Box<dyn Fn() -> Option<String> + Send + Sync>,
}

// Delegation stays closed. A closed section cannot supply an unvalidated address.
fn endpoint(config: &Config) -> Option<&str> {
    use reiclaw_config::tachi::DEFAULT_TACHI_ENDPOINT;
    if config.tachi.enabled {
        config.tachi.validate().ok()?;
        Some(&config.tachi.endpoint)
    } else {
        (config.tachi.endpoint == DEFAULT_TACHI_ENDPOINT).then_some(DEFAULT_TACHI_ENDPOINT)
    }
}

fn valid_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl Access {
    pub(super) fn proves_key(&self, headers: &axum::http::HeaderMap) -> bool {
        let mut keys = headers.get_all("x-reiclaw-activity-key").iter();
        let Some(key) = keys.next().and_then(|v| v.to_str().ok()) else {
            return false;
        };
        keys.next().is_none()
            && valid_hex(key)
            && self
                .0
                .as_ref()
                .is_some_and(|grant| constant_time_eq(&grant.client_key_hash, &hash_token(key)))
    }

    pub(super) fn allows(
        &self,
        state: &AppState,
        agent: &str,
        subject: Option<&str>,
        session: &str,
        surface: Option<ChatSurface>,
    ) -> bool {
        let (Some(grant), Some(subject)) = (&self.0, subject) else {
            return false;
        };
        let config = state.config.read();
        let paired = state.pairing.tokens();
        let reused =
            |hash: &str| constant_time_eq(&grant.client_key_hash, &hash.to_ascii_lowercase());
        matches!(surface, None | Some(ChatSurface::Web | ChatSurface::Cli))
            && config.gateway.require_pairing
            && state.pairing.require_pairing()
            && paired.iter().any(|token| token == subject)
            && !paired.iter().any(|hash| reused(hash))
            && !config
                .gateway
                .operator
                .token_hashes
                .iter()
                .any(|hash| reused(hash))
            && !config
                .gateway
                .bridges
                .values()
                .any(|bridge| reused(&bridge.token_hash))
            && state
                .device_registry
                .as_ref()
                .is_some_and(|r| r.matches_device(subject, &grant.device_id))
            && operator_source_allowed(&config, session, subject)
            && config.agents.get(agent).is_some_and(|a| a.enabled)
            && config.affect_mode_for_agent(agent) != reiclaw_api::affect::AffectMode::Intimate
            && config.tachi.enabled == grant.delegation_enabled
            && endpoint(&config) == Some(grant.endpoint.as_str())
            && crate::api_review::tachi_estop_allows(&config, "harness_activity")
    }

    pub(crate) fn from_env(config: &Config) -> Self {
        let grant = || {
            let device_id = std::env::var("REICLAW_TACHI_ACTIVITY_DEVICE_ID").ok()?;
            let client_key_hash = std::env::var("REICLAW_TACHI_ACTIVITY_CLIENT_KEY_SHA256")
                .ok()?
                .to_ascii_lowercase();
            if !valid_hex(&client_key_hash) {
                return None;
            }
            let reference = std::env::var("REICLAW_TACHI_ACTIVITY_TOKEN_REF").ok()?;
            if !SecretStore::is_external_secret_ref(&reference)
                || uuid::Uuid::parse_str(&device_id).ok()?.to_string() != device_id
            {
                return None;
            }
            let store = SecretStore::new(config.config_path.parent()?, true);
            Some(Arc::new(Grant {
                device_id,
                client_key_hash,
                endpoint: endpoint(config)?.to_owned(),
                delegation_enabled: config.tachi.enabled,
                resolve: Box::new(move || store.decrypt_existing(&reference).ok()),
            }))
        };
        Self(grant())
    }

    pub(super) async fn answer(
        &self,
        state: &AppState,
        scope: &WsTurnScope,
        agent: &str,
        query: Query,
    ) -> Value {
        let denied = || query.error("This device cannot read local activity.");
        let Some(grant) = &self.0 else {
            return denied();
        };
        let allowed = || {
            scope.bridge.is_none()
                && self.allows(
                    state,
                    agent,
                    scope.auth_subject.as_deref(),
                    &scope.session_key,
                    scope.surface,
                )
        };
        if !allowed() {
            return denied();
        }
        let read = async {
            let resolver = Arc::clone(grant);
            let token = tokio::task::spawn_blocking(move || (resolver.resolve)())
                .await
                .ok()??;
            if !allowed() {
                return None;
            }
            reiclaw_tools::tachi_activity::read(&grant.endpoint, query.harness, &token).await
        };
        let result = tokio::time::timeout(Duration::from_secs(10), read)
            .await
            .ok()
            .flatten();
        if !allowed() {
            return denied();
        }
        let Some(text) = result else {
            return query
                .error("Activity unavailable. Check Tachi and the enrolled activity credential.");
        };
        let safe = redact_frame_text(&text, &state.config.read().security.leak_detection);
        json!({"type":"btw_response","id":query.id,"full_response":safe,"content":safe})
    }
}

pub(super) struct Query {
    id: String,
    harness: &'static str,
}

impl Query {
    pub(super) fn ack(&self) -> Value {
        json!({"type":"ack","id":self.id,"status":"accepted","turn":"btw","durable":false})
    }

    pub(super) fn error(&self, message: &str) -> Value {
        json!({"type":"btw_error","code":"ACTIVITY_UNAVAILABLE","id":self.id,"message":message})
    }
}

pub(super) fn parse(frame: &Value) -> Option<Result<Query, Value>> {
    if frame["type"] != "message" {
        return None;
    }
    let mut words = frame["content"].as_str()?.split_whitespace();
    if words.next()? != "/activity" {
        return None;
    }
    let id = frame["id"].as_str().filter(|id| {
        !id.is_empty() && id.len() <= super::MAX_REQUEST_ID_LEN && !id.chars().any(char::is_control)
    });
    let invalid = || {
        let mut error = json!({"type":"error","code":"INVALID_ACTIVITY_QUERY","message":"Use /activity codex or /activity claude with a message ID and no attachments."});
        super::stamp_request_id(&mut error, id);
        Some(Err(error))
    };
    let Some(id) = id else { return invalid() };
    if frame.as_object()?.keys().any(|key| {
        !matches!(
            key.as_str(),
            "type" | "id" | "content" | "appearance" | "attachments"
        )
    }) || super::surface::appearance(frame).is_err()
        || !(frame["attachments"].is_null()
            || frame["attachments"].as_array().is_some_and(Vec::is_empty))
    {
        return invalid();
    }
    let harness = match (words.next(), words.next()) {
        (Some("codex"), None) => "codex",
        (Some("claude"), None) => "claude",
        _ => return invalid(),
    };
    Some(Ok(Query {
        id: id.to_owned(),
        harness,
    }))
}

#[cfg(test)]
impl Access {
    pub(super) fn fixture(device_id: String, endpoint: String) -> Self {
        Self(Some(Arc::new(Grant {
            device_id,
            endpoint,
            client_key_hash: hash_token(&"a".repeat(64)),
            delegation_enabled: true,
            resolve: Box::new(|| Some(format!("tha_{}", "a".repeat(64)))),
        })))
    }
}

#[test]
fn activity_does_not_enable_delegation_or_use_a_disabled_custom_route() {
    let mut config = Config::default();
    assert_eq!(
        endpoint(&config),
        Some(reiclaw_config::tachi::DEFAULT_TACHI_ENDPOINT)
    );
    config.tachi.endpoint = "http://127.0.0.1:12345/mcp".into();
    assert_eq!(endpoint(&config), None);
    assert!(!config.tachi.enabled);
}
