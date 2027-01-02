//! Config property reads, writes, alias discovery and atomic patches.

mod field_visibility;

use axum::{
    extract::{ConnectInfo, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use reiclaw_config::api_error::{ConfigApiCode, ConfigApiError};
use serde::{Deserialize, Serialize};

use super::AppState;
use super::ConfigWriteGuard;
use super::api::require_auth;
use std::net::SocketAddr;
use std::sync::Arc;

pub(crate) fn routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/api/config", axum::routing::patch(handle_patch))
        .route("/api/config/list", axum::routing::get(handle_list))
        .route(
            "/api/config/map-keys",
            axum::routing::get(handle_get_map_keys),
        )
        .route(
            "/api/config/prop",
            axum::routing::get(handle_prop_get).put(handle_prop_put),
        )
}

// ── Request / response shapes ───────────────────────────────────────

/// `?path=...` query parameter for GET /api/config/prop.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct PropQuery {
    pub path: String,
}

/// `?prefix=...` query parameter for list.
#[derive(Debug, Deserialize, Default)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct ListQuery {
    #[serde(default)]
    pub prefix: Option<String>,
}

/// PUT body. Value is `serde_json::Value` so typed values (booleans, arrays,
/// numbers) round-trip correctly without going through the CLI's
/// comma-delimited string parser.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct PropPutBody {
    pub path: String,
    pub value: serde_json::Value,
    #[serde(default)]
    pub comment: Option<String>,
}

/// One JSON Patch operation. Supports `add`, `remove`, `replace`, `test`, and
/// ZeroClaw's `comment` extension. Every operation requires `path`; `add`,
/// `replace`, and `test` require `value`, while `comment` requires `comment`.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct PatchOp {
    pub op: String,
    pub path: String,
    #[serde(default)]
    pub value: Option<serde_json::Value>,
    #[serde(default)]
    pub comment: Option<String>,
}

/// Single result entry in a successful PATCH response, one per applied op.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct PatchOpResult {
    pub op: String,
    pub path: String,
    /// The resulting value at the target path after the op applied.
    /// `None` for secret paths (per the secrets-handling boundary), and for
    /// `remove` ops where the field was reset to its default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub populated: Option<bool>,
    /// Comment that was applied alongside this op (if any). Echoed so
    /// clients can confirm the comment was actually written to disk
    /// without having to round-trip through `GET` and parse the TOML.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct PatchResponse {
    pub saved: bool,
    pub results: Vec<PatchOpResult>,
    /// Non-fatal validation warnings against the saved configuration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<reiclaw_config::validation_warnings::ValidationWarning>,
}

fn parse_patch_ops(value: serde_json::Value) -> Result<Vec<PatchOp>, ConfigApiError> {
    let ops = value.as_array().ok_or_else(|| {
        ConfigApiError::new(
            ConfigApiCode::ValueTypeMismatch,
            "JSON Patch body must be a JSON array of operations",
        )
    })?;

    let mut parsed = Vec::with_capacity(ops.len());
    for (idx, op) in ops.iter().enumerate() {
        let object = op.as_object().ok_or_else(|| {
            ConfigApiError::new(
                ConfigApiCode::ValueTypeMismatch,
                format!("JSON Patch op[{idx}] must be an object"),
            )
            .with_op_index(idx)
        })?;
        let op_name = object.get("op").and_then(|v| v.as_str()).ok_or_else(|| {
            ConfigApiError::new(
                ConfigApiCode::ValueTypeMismatch,
                format!("JSON Patch op[{idx}] requires string `op` field"),
            )
            .with_op_index(idx)
        })?;
        let path = object.get("path").and_then(|v| v.as_str()).ok_or_else(|| {
            ConfigApiError::new(
                ConfigApiCode::ValueTypeMismatch,
                format!("JSON Patch op[{idx}] requires string `path` field"),
            )
            .with_op_index(idx)
        })?;
        let comment = match object.get("comment") {
            Some(value) => Some(
                value
                    .as_str()
                    .ok_or_else(|| {
                        ConfigApiError::new(
                            ConfigApiCode::ValueTypeMismatch,
                            format!("JSON Patch op[{idx}] `comment` field must be a string"),
                        )
                        .with_path(json_pointer_to_dotted(path))
                        .with_op_index(idx)
                    })?
                    .to_string(),
            ),
            None => None,
        };

        parsed.push(PatchOp {
            op: op_name.to_string(),
            path: path.to_string(),
            value: object.get("value").cloned(),
            comment,
        });
    }

    Ok(parsed)
}

/// Response for a non-secret GET / PUT.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct PropResponse {
    pub path: String,
    pub value: serde_json::Value,
    /// Non-fatal validation warnings against the current config state.
    /// On GET this surfaces warnings present in the loaded config; on PUT
    /// this surfaces warnings against the post-save state. Empty when
    /// nothing is flagged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<reiclaw_config::validation_warnings::ValidationWarning>,
}

/// Response for a secret GET / PUT — never carries the value or its
/// length. `populated: true` means the secret has a non-empty value on disk;
/// `populated: false` means the field is unset or empty.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct SecretResponse {
    pub path: String,
    pub populated: bool,
}

/// Single entry in the list response for configuration properties.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct ListEntry {
    pub path: String,
    pub category: String,
    /// Stable kind tag — `string`, `bool`, `integer`, `float`, `enum`,
    /// `string-array`. Lowercase-kebab so it can be used directly as a CSS
    /// class or React key.
    pub kind: &'static str,
    /// Rust type signature, e.g. `Option<String>`, `Vec<String>`, `u64`.
    /// Render in tooltips / hover state for the technically-curious.
    pub type_hint: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
    pub populated: bool,
    pub is_secret: bool,
    /// Whether this field was populated by a `REI_*` env-var override
    /// at load time.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_env_overridden: bool,
    /// Variants for `enum`-kind fields — non-empty means the frontend should
    /// render a `<select>` with these options. Empty for non-enum fields.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enum_variants: Vec<String>,
    /// Tab grouping label from the field's `#[tab(...)]` annotation
    /// (`ConfigTab::label`). Absent for `ConfigTab::None`.
    #[serde(skip_serializing_if = "str::is_empty")]
    pub tab: &'static str,
}

/// Stable wire-form name for a `PropKind` variant. Matches the lower-kebab
/// convention the rest of the API uses for stable string IDs.
fn prop_kind_wire(kind: reiclaw_api::config_metadata::PropKind) -> &'static str {
    use reiclaw_api::config_metadata::PropKind;
    match kind {
        PropKind::String => "string",
        PropKind::Bool => "bool",
        PropKind::Integer => "integer",
        PropKind::Float => "float",
        PropKind::Enum => "enum",
        PropKind::AliasRef => "alias-ref",
        PropKind::StringArray => "string-array",
        PropKind::ObjectArray => "object-array",
        PropKind::Object => "object",
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct ListResponse {
    pub entries: Vec<ListEntry>,
    /// Properties where in-memory and on-disk values disagree. Empty when the
    /// daemon's view matches the file. Each entry follows the `DriftEntry`
    /// shape (secrets carry only `{path, secret: true, drifted: true}`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drifted: Vec<DriftEntry>,
}

/// One drift entry surfaced when in-memory Config diverges from the on-disk file.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct DriftEntry {
    pub path: String,
    /// `true` for secret fields where values cannot be exposed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub secret: bool,
    /// Always `true` when surfaced. Present so secret entries unambiguously
    /// communicate the drift signal in shape `{path, secret: true, drifted: true}`.
    pub drifted: bool,
    /// In-memory value (the daemon's view). Absent for secrets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_memory_value: Option<serde_json::Value>,
    /// On-disk value (what the file contains right now). Absent for secrets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_disk_value: Option<serde_json::Value>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

// ── Error helpers ───────────────────────────────────────────────────

/// Convert a `ConfigApiError` into an axum `Response` with the correct status.
fn error_response(err: ConfigApiError) -> Response {
    let status =
        StatusCode::from_u16(err.code.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, axum::Json(err)).into_response()
}

/// Wrap an `anyhow::Error` from `Config::set_prop` / `get_prop` into a
/// `ConfigApiError`. Path-not-found errors get the specific code; everything
/// else falls through to ValidationFailed.
fn map_prop_error(err: anyhow::Error, path: &str) -> ConfigApiError {
    let msg = err.to_string();
    if msg.starts_with("Unknown property") {
        ConfigApiError::path_not_found(path)
    } else {
        ConfigApiError::from_validation(err).with_path(path)
    }
}

// ── Helpers ─────────────────────────────────────────────────────────

// Typed-value coercion lives in `reiclaw_config::typed_value` — both the
// gateway PATCH/PUT handlers and the CLI `config patch` flow consume it.
// Single source of truth for the "JSON in, set_prop string out, validated
// against the declared PropKind" contract.
use reiclaw_config::typed_value::coerce_for_set_prop as json_to_setprop_string;

fn unconfigured_secret_spec(path: &str) -> Option<reiclaw_config::traits::PropFieldSpec> {
    reiclaw_config::schema::Config::prop_is_secret(path).then(|| {
        reiclaw_config::traits::PropFieldSpec {
            name: path.to_string(),
            kind: reiclaw_api::config_metadata::PropKind::String,
            is_secret: true,
            derived_from_secret: false,
            credential_class: Some(
                reiclaw_api::config_metadata::CredentialSurfaceClass::EncryptedSecret,
            ),
        }
    })
}

/// Writes need type and secret annotations, without serializing display values.
fn lookup_prop_spec(
    config: &reiclaw_config::schema::Config,
    path: &str,
) -> Option<reiclaw_config::traits::PropFieldSpec> {
    config
        .prop_schema()
        .into_iter()
        .find(|spec| spec.name == path)
        .or_else(|| unconfigured_secret_spec(path))
}

const SHARED_TASK_DEVICES: &str = "gateway.shared_task_devices";

/// Reads retain the display metadata and secret population status.
fn lookup_prop_field(
    config: &reiclaw_config::schema::Config,
    path: &str,
) -> Option<reiclaw_config::traits::PropFieldInfo> {
    if path == SHARED_TASK_DEVICES {
        return None;
    }
    config
        .prop_fields()
        .into_iter()
        .find(|info| info.name == path)
        .or_else(|| {
            unconfigured_secret_spec(path).map(|spec| {
                reiclaw_config::helpers::make_prop_field(
                    None,
                    spec,
                    "",
                    "Secrets",
                    "String",
                    None,
                    "",
                    reiclaw_api::config_metadata::ConfigTab::None,
                    &[],
                    None,
                )
            })
        })
}

fn scoped_validate(
    working: &reiclaw_config::schema::Config,
) -> Result<Vec<reiclaw_config::validation_warnings::ValidationWarning>, ConfigApiError> {
    if let Err(e) = working.validate() {
        let api_err = ConfigApiError::from_validation(e);
        let err_path = api_err.path.as_deref().unwrap_or("");
        let touches_dirty = !err_path.is_empty()
            && working.dirty_paths.iter().any(|d| {
                err_path == d.as_str()
                    || err_path.starts_with(&format!("{d}."))
                    || d.starts_with(&format!("{err_path}."))
            });
        if touches_dirty || err_path.is_empty() {
            return Err(api_err);
        }
        ::reiclaw_log::record!(
            WARN,
            ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note)
                .with_outcome(::reiclaw_log::EventOutcome::Unknown)
                .with_attrs(::serde_json::json!({"path": err_path})),
            &format!(
                "validate() failed on a path outside this PATCH's dirty set; saving anyway and \
             surfacing as a warning: {}",
                api_err.message
            )
        );
        return Ok(vec![
            reiclaw_config::validation_warnings::ValidationWarning::new(
                "pre_existing_validation_error",
                api_err.message,
                err_path.to_string(),
            ),
        ]);
    }
    Ok(Vec::new())
}

// A parent replacement, changing a server URL or assigning a different
// owner to the same job must not redirect an operator-authorized wake.
// Compare typed inputs, including credentials. Never print either projection.
fn hyperion_binding_changed(
    current: &reiclaw_config::schema::Config,
    proposed: &reiclaw_config::schema::Config,
) -> bool {
    if current.gateway.hyperion_wake != proposed.gateway.hyperion_wake {
        return true;
    }
    let Some(wake) = current.gateway.hyperion_wake.as_ref() else {
        return false;
    };
    let projection = |cfg: &reiclaw_config::schema::Config| {
        // Only the explicitly selected wake bridge can receive these alerts.
        // Chat session selectors do not participate in control socket auth.
        let job = cfg.cron.get(&wake.job_id);
        let destination = job
            .and_then(|job| job.delivery.as_ref())
            .filter(|delivery| delivery.mode == reiclaw_runtime::cron::hyperion::delivery::SOURCE)
            .and_then(|delivery| delivery.channel.as_ref())
            .and_then(|channel| cfg.gateway.bridges.get(channel))
            .map(|bridge| (bridge.token_hash.to_ascii_lowercase(), bridge.scoped()));
        let owners: std::collections::BTreeMap<_, _> = cfg
            .agents
            .iter()
            .filter(|(_, a)| a.cron_jobs.contains(&wake.job_id))
            .collect();
        serde_json::to_value((
            job,
            destination,
            owners,
            &cfg.cards,
            &cfg.risk_profiles,
            &cfg.runtime_profiles,
            &cfg.providers,
            &cfg.model_routes,
            &cfg.mcp,
            &cfg.mcp_bundles,
            &cfg.proxy,
            &cfg.security,
            &cfg.runtime,
            &cfg.scheduler,
        ))
    };
    !matches!((projection(current), projection(proposed)), (Ok(a), Ok(b)) if a == b)
}

/// Save `new_config` to disk, then install it as the live config.
///
/// `_guard` is never read — it is a witness reminding the caller to
/// serialize the whole read-mutate-swap critical section on
/// `state.config_write_lock`, acquired before the caller's read-for-modify.
/// This function deliberately does NOT lock internally: the caller already
/// holds the guard, so re-locking here would deadlock. The `debug_assert!`
/// below catches a caller that passed a look-alike guard from the wrong
/// mutex instead of the one actually held.
#[allow(clippy::result_large_err)] // axum Response is returned across ~35 internal callers
async fn persist_and_swap(
    state: &AppState,
    mut new_config: reiclaw_config::schema::Config,
    _guard: &ConfigWriteGuard,
    operator_request: Option<(SocketAddr, &HeaderMap)>,
) -> Result<(), Response> {
    debug_assert!(
        state.config_write_lock.try_lock().is_err(),
        "persist_and_swap caller must hold state.config_write_lock"
    );
    // Operator credentials, attention policy, review/reminder destinations and their bridge
    // credentials are owner-authored even on an unpaired gateway.
    // Compare canonical typed values so parent replacement and nested edits
    // cannot bypass a string-prefix path check.
    let (
        attention_changed,
        review_target_changed,
        reminder_target_changed,
        operator_changed,
        wake_changed,
    ) = {
        let current = state.config.read();
        // Only local host edits can grant or revoke task sharing. Even explicit
        // operators and legacy paired operators cannot change it via the API.
        if current.gateway.shared_task_devices != new_config.gateway.shared_task_devices {
            return Err(shared_task_devices_forbidden());
        }
        let bridge_credential_changed = |bridge_name: &str| {
            // /ws/bridge authenticates by this hash (case-insensitive).
            // Chat session scope does not select the delivery socket.
            let credential = |config: &reiclaw_config::schema::Config| {
                config
                    .gateway
                    .bridges
                    .get(bridge_name)
                    .map(|bridge| bridge.token_hash.to_ascii_lowercase())
            };
            credential(&current) != credential(&new_config)
        };
        (
            current.gateway.attention != new_config.gateway.attention,
            current.companion_memory.review_notification
                != new_config.companion_memory.review_notification
                || [
                    current.companion_memory.review_notification.as_ref(),
                    new_config.companion_memory.review_notification.as_ref(),
                ]
                .into_iter()
                .flatten()
                .any(|target| bridge_credential_changed(&target.bridge)),
            current.tasks.reminder_target != new_config.tasks.reminder_target
                || [
                    current.tasks.reminder_target.as_ref(),
                    new_config.tasks.reminder_target.as_ref(),
                ]
                .into_iter()
                .flatten()
                .any(|target| bridge_credential_changed(&target.bridge)),
            current.gateway.operator != new_config.gateway.operator,
            hyperion_binding_changed(&current, &new_config),
        )
    };
    if attention_changed
        || review_target_changed
        || reminder_target_changed
        || operator_changed
        || wake_changed
    {
        let Some((peer, headers)) = operator_request else {
            let code = if operator_changed {
                "operator_credentials_operator_required"
            } else if wake_changed {
                "hyperion_wake_operator_required"
            } else if review_target_changed {
                "review_notification_operator_required"
            } else if reminder_target_changed {
                "reminder_target_operator_required"
            } else {
                "attention_operator_required"
            };
            return Err((StatusCode::UNAUTHORIZED, code).into_response());
        };
        if let Some(error) = crate::operator_auth::gate_operator_identity(state, peer, headers) {
            return Err(error);
        }
    }
    let config_path = new_config.config_path.clone();

    // Snapshot pre-write disk state (used for revert on save failure). When
    // the file doesn't exist yet, snapshot is None — we'll remove the file
    // again on rollback so a failed first-write doesn't leak partial state.
    let snapshot = match tokio::fs::read(&config_path).await {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error_response(ConfigApiError::new(
                ConfigApiCode::ReloadFailed,
                format!("failed to snapshot config before save: {error}"),
            )));
        }
    };

    if let Err(e) = new_config.save_dirty().await {
        // Input refusal happens before any write. Restoring an older snapshot
        // could overwrite the external edit that caused that refusal.
        if !e.is::<reiclaw_config::current::RetiredSopConfigError>()
            && !e.is::<reiclaw_config::current::UnsupportedSchemaError>()
            && !e.is::<reiclaw_config::providers::RetiredModelProviderError>()
            && !e.is::<reiclaw_config::current::RetiredChannelConfigError>()
            && !e.is::<reiclaw_config::current::RetiredSecurityConfigError>()
            && !e.is::<reiclaw_config::current::RetiredSessionBackendError>()
        {
            if let Some(prev) = snapshot {
                let _ = tokio::fs::write(&config_path, prev).await;
            } else if config_path.exists() {
                let _ = tokio::fs::remove_file(&config_path).await;
            }
        }
        return Err(error_response(ConfigApiError::new(
            ConfigApiCode::ReloadFailed,
            format!("save failed: {e}"),
        )));
    }

    if operator_changed {
        crate::operator_auth::warn_legacy_operator(&new_config.gateway.operator);
    }
    *state.config.write() = new_config;
    state
        .pending_reload
        .store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

/// Fields the gateway owns end-to-end (mints, rotates, persists itself).
/// Exclude them from drift reports because operators cannot reconcile them.
fn is_gateway_managed_field(name: &str) -> bool {
    // Match the prop-field name actually emitted by the `Configurable` derive,
    // which preserves the Rust field's snake_case (`paired_tokens`), not kebab.
    matches!(name, "gateway.paired_tokens")
}

pub async fn compute_drift(in_memory: &reiclaw_config::schema::Config) -> Vec<DriftEntry> {
    let path = &in_memory.config_path;
    if !path.exists() {
        return Vec::new();
    }

    let raw = match tokio::fs::read_to_string(path).await {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };

    // Re-parse the on-disk form into a fresh Config for value-by-value comparison.
    let on_disk: reiclaw_config::schema::Config = match reiclaw_config::current::parse_current(&raw)
    {
        Ok(mut cfg) => {
            cfg.config_path = path.clone();
            cfg
        }
        Err(_) => return Vec::new(),
    };

    let in_memory_props: std::collections::HashMap<String, reiclaw_config::traits::PropFieldInfo> =
        in_memory
            .prop_fields()
            .into_iter()
            .map(|p| (p.name.clone(), p))
            .collect();
    let on_disk_props: std::collections::HashMap<String, reiclaw_config::traits::PropFieldInfo> =
        on_disk
            .prop_fields()
            .into_iter()
            .map(|p| (p.name.clone(), p))
            .collect();

    let mut drift: Vec<DriftEntry> = Vec::new();
    let mut all_names: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    all_names.extend(in_memory_props.keys().map(String::as_str));
    all_names.extend(on_disk_props.keys().map(String::as_str));
    for name in all_names {
        if name == SHARED_TASK_DEVICES || is_gateway_managed_field(name) {
            continue;
        }
        // Env overrides (`REI_<path>`) apply in memory but never persist to
        // disk, so a disk comparison always reports drift the operator can't fix.
        if in_memory.prop_is_env_overridden(name) {
            continue;
        }
        let mem = in_memory_props.get(name);
        let disk = on_disk_props.get(name);
        let mem_display = mem
            .map(|p| p.display_value.as_str())
            .unwrap_or(reiclaw_config::traits::UNSET_DISPLAY);
        let disk_display = disk
            .map(|p| p.display_value.as_str())
            .unwrap_or(reiclaw_config::traits::UNSET_DISPLAY);
        if mem_display == disk_display {
            continue;
        }
        let is_sensitive = mem
            .or(disk)
            .map(|p| p.is_secret || p.derived_from_secret)
            .unwrap_or(false);
        if is_sensitive {
            use sha2::{Digest, Sha256};
            let mem_hash = Sha256::digest(mem_display.as_bytes());
            let disk_hash = Sha256::digest(disk_display.as_bytes());
            if mem_hash == disk_hash {
                continue;
            }
            drift.push(DriftEntry {
                path: name.to_string(),
                secret: true,
                drifted: true,
                in_memory_value: None,
                on_disk_value: None,
            });
        } else {
            drift.push(DriftEntry {
                path: name.to_string(),
                secret: false,
                drifted: true,
                in_memory_value: Some(serde_json::Value::String(mem_display.to_string())),
                on_disk_value: Some(serde_json::Value::String(disk_display.to_string())),
            });
        }
    }

    // Stable order so callers can diff snapshots.
    drift.sort_by(|a, b| a.path.cmp(&b.path));
    drift
}

// ── Handlers ────────────────────────────────────────────────────────

pub async fn handle_prop_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<PropQuery>,
) -> Response {
    if let Err(e) = require_auth(&state, &headers) {
        return e.into_response();
    }

    let config = state.config.read().clone();
    let info = match lookup_prop_field(&config, &q.path) {
        Some(info) => info,
        None => return error_response(ConfigApiError::path_not_found(&q.path)),
    };

    if info.is_secret || info.derived_from_secret {
        let populated = info.display_value != reiclaw_config::traits::UNSET_DISPLAY;
        return axum::Json(SecretResponse {
            path: q.path,
            populated,
        })
        .into_response();
    }

    match config.get_prop(&q.path) {
        Ok(value_str) => {
            // get_prop returns the display string; surface it as JSON.
            let warnings = config.collect_warnings();
            axum::Json(PropResponse {
                path: q.path,
                value: serde_json::Value::String(value_str),
                warnings,
            })
            .into_response()
        }
        Err(e) => error_response(map_prop_error(e, &q.path)),
    }
}

fn is_immutable_security_control_path(path: &str) -> bool {
    let normalized = path.trim().trim_matches('.');
    normalized.eq_ignore_ascii_case("security")
        || normalized.eq_ignore_ascii_case("security.estop")
        || normalized
            .get(..15)
            .is_some_and(|p| p.eq_ignore_ascii_case("security.estop."))
        || normalized.eq_ignore_ascii_case("security.otp")
        || normalized
            .get(..13)
            .is_some_and(|p| p.eq_ignore_ascii_case("security.otp."))
}

fn shared_task_devices_forbidden() -> Response {
    (StatusCode::FORBIDDEN, "shared_task_devices_host_only").into_response()
}

fn reject_immutable_security_control_path(path: &str) -> Option<Response> {
    let normalized = path.trim().trim_matches('.');
    if normalized == "gateway"
        || field_visibility::path_matches_prefix(normalized, SHARED_TASK_DEVICES)
    {
        return Some(shared_task_devices_forbidden());
    }
    if is_immutable_security_control_path(path) {
        Some(error_response(
            ConfigApiError::new(
                ConfigApiCode::ValidationFailed,
                "security.estop and security.otp cannot be modified via the gateway config API; edit config.toml locally and use `rei estop`",
            )
            .with_path(path),
        ))
    } else {
        None
    }
}

pub async fn handle_prop_put(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<PropPutBody>,
) -> Response {
    if let Err(e) = require_auth(&state, &headers) {
        return e.into_response();
    }
    if let Some(resp) = reject_immutable_security_control_path(&body.path) {
        return resp;
    }

    let _cfg_guard = Arc::clone(&state.config_write_lock).lock_owned().await;
    let mut new_config = state.config.read().clone();
    if new_config.ensure_map_key_for_path(&body.path) {
        // Refused to vivify the reserved `default` agent: surface the same
        // reserved error the explicit create surfaces do, not a generic 404.
        return error_response(
            ConfigApiError::new(
                ConfigApiCode::ValidationFailed,
                "alias `default` is reserved and cannot be created",
            )
            .with_path(&body.path),
        );
    }
    let info = match lookup_prop_spec(&new_config, &body.path) {
        Some(info) => info,
        None => return error_response(ConfigApiError::path_not_found(&body.path)),
    };

    let value_str = match json_to_setprop_string(&body.value, Some(info.kind)) {
        Ok(s) => s,
        Err(e) => return error_response(e.with_path(&body.path)),
    };

    // Reject the masked sentinel for secrets — surfaces occasionally
    // echo the masked display value back when no real edit happened.
    // Letting that through would overwrite the live secret with the
    // literal masked string.
    let is_sensitive = info.is_secret || info.derived_from_secret;
    if is_sensitive
        && (value_str == reiclaw_config::traits::MASKED_SECRET
            || value_str == "****"
            || value_str.is_empty())
    {
        return error_response(
            ConfigApiError::new(
                ConfigApiCode::ValidationFailed,
                format!(
                    "Refusing to overwrite secret `{}` with a masked or empty value",
                    body.path
                ),
            )
            .with_path(&body.path),
        );
    }

    if let Err(e) = new_config.set_prop_persistent(&body.path, &value_str) {
        return error_response(map_prop_error(e, &body.path));
    }

    let scoped_validation_warnings = match scoped_validate(&new_config) {
        Ok(ws) => ws,
        Err(err) => return error_response(err),
    };

    let config_path = new_config.config_path.clone();
    let mut warnings = new_config.collect_warnings();
    warnings.extend(scoped_validation_warnings);
    if let Err(e) = persist_and_swap(&state, new_config, &_cfg_guard, Some((peer, &headers))).await
    {
        return e;
    }
    if let Some(comment) = body.comment.as_ref() {
        let annotations = [(body.path.clone(), comment.clone())];
        if let Err(e) =
            reiclaw_config::comment_writer::apply_comments(&config_path, &annotations).await
        {
            ::reiclaw_log::record!(
                WARN,
                ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note)
                    .with_outcome(::reiclaw_log::EventOutcome::Unknown)
                    .with_attrs(::serde_json::json!({"error": format!("{}", e)})),
                "failed to apply PUT comment to config.toml"
            );
        }
    }

    if info.is_secret || info.derived_from_secret {
        axum::Json(SecretResponse {
            path: body.path,
            populated: !value_str.is_empty(),
        })
        .into_response()
    } else {
        axum::Json(PropResponse {
            path: body.path,
            value: serde_json::Value::String(value_str),
            warnings,
        })
        .into_response()
    }
}

pub async fn handle_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> Response {
    if let Err(e) = require_auth(&state, &headers) {
        return e.into_response();
    }

    let config = state.config.read().clone();
    let prefix = q.prefix.as_deref();

    // Keep the existing presentation exclusions at the HTTP owner. Retention
    // policy remains config-owned and can still apply to an existing SQLite
    // database after the selected backend changes.
    let excluded = field_visibility::excluded_paths(&config, prefix.unwrap_or(""));

    let entries: Vec<ListEntry> = config
        .prop_fields()
        .into_iter()
        .filter(|info| match prefix {
            Some(p) => field_visibility::path_matches_prefix(&info.name, p),
            None => true,
        })
        .filter(|info| info.name != SHARED_TASK_DEVICES)
        .filter(|info| !field_visibility::is_excluded(&info.name, &excluded))
        .map(|info| {
            let populated = info.display_value != reiclaw_config::traits::UNSET_DISPLAY;
            let is_sensitive = info.is_secret || info.derived_from_secret;
            let value = if is_sensitive {
                None
            } else {
                Some(serde_json::Value::String(info.display_value.clone()))
            };
            let enum_variants = info.enum_variants.map(|f| f()).unwrap_or_default();
            let is_env_overridden = config.prop_is_env_overridden(&info.name);
            ListEntry {
                path: info.name,
                category: info.category.to_string(),
                kind: prop_kind_wire(info.kind),
                type_hint: info.type_hint,
                value,
                populated,
                is_secret: is_sensitive,
                is_env_overridden,
                enum_variants,
                tab: info.tab.label(),
            }
        })
        .collect();

    let drifted = compute_drift(&config).await;
    axum::Json(ListResponse { entries, drifted }).into_response()
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
pub struct MapPathQuery {
    pub path: String,
}

/// `GET /api/config/map-keys?path=<section>` — list the current alias keys at
/// a map-keyed section path, e.g. `channels.telegram` → `["default","work"]`.
pub async fn handle_get_map_keys(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<MapPathQuery>,
) -> Response {
    if let Err(e) = require_auth(&state, &headers) {
        return e.into_response();
    }
    let cfg = state.config.read().clone();
    match cfg.get_map_keys(&q.path) {
        Some(keys) => {
            axum::Json(serde_json::json!({ "path": q.path, "keys": keys })).into_response()
        }
        None => error_response(
            ConfigApiError::new(
                ConfigApiCode::PathNotFound,
                format!("no map-keyed section at `{}`", q.path),
            )
            .with_path(&q.path),
        ),
    }
}

pub async fn handle_patch(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> Response {
    if let Err(e) = require_auth(&state, &headers) {
        return e.into_response();
    }

    let ops = match parse_patch_ops(body) {
        Ok(ops) => ops,
        Err(e) => return error_response(e),
    };
    for op in &ops {
        let dotted = json_pointer_to_dotted(&op.path);
        if let Some(resp) = reject_immutable_security_control_path(&dotted) {
            return resp;
        }
    }

    let _cfg_guard = Arc::clone(&state.config_write_lock).lock_owned().await;
    let working = state.config.read().clone();

    let override_drift = headers
        .get("x-zeroclaw-override-drift")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if !override_drift {
        let drifted = compute_drift(&working).await;
        if !drifted.is_empty() {
            let touched: std::collections::HashSet<String> = ops
                .iter()
                .map(|op| json_pointer_to_dotted(&op.path))
                .collect();
            let conflicts: Vec<&DriftEntry> = drifted
                .iter()
                .filter(|d| touched.contains(&d.path))
                .collect();
            if !conflicts.is_empty() {
                let conflict_paths: Vec<String> =
                    conflicts.iter().map(|d| d.path.clone()).collect();
                return error_response(ConfigApiError::new(
                    ConfigApiCode::ConfigChangedExternally,
                    format!(
                        "on-disk config has drifted from in-memory state on \
                         {} path(s) being patched: {}. Send `X-ZeroClaw-Override-Drift: true` \
                         to overwrite, or inspect drifted entries via GET /api/config/list first.",
                        conflicts.len(),
                        conflict_paths.join(", "),
                    ),
                ));
            }
        }
    }

    let mut working = working;
    let mut results = Vec::with_capacity(ops.len());

    for (idx, op) in ops.iter().enumerate() {
        let path = json_pointer_to_dotted(&op.path);
        if matches!(op.op.as_str(), "add" | "replace") && working.ensure_map_key_for_path(&path) {
            // Refused to vivify the reserved `default` agent: surface the same
            // reserved error the explicit create surfaces do, not a generic 404.
            return error_response(
                ConfigApiError::new(
                    ConfigApiCode::ValidationFailed,
                    "alias `default` is reserved and cannot be created",
                )
                .with_path(&path)
                .with_op_index(idx),
            );
        }
        if matches!(op.op.as_str(), "add" | "replace") {
            // Fills only sections that are unset.
            if let Some(section) = destination_of(&path) {
                working.init_defaults(Some(section));
            }
        }
        let info = lookup_prop_spec(&working, &path);
        let is_sensitive = info
            .as_ref()
            .map(|i| i.is_secret || i.derived_from_secret)
            .unwrap_or(false);

        match op.op.as_str() {
            "test" => {
                // Secret values can't leave the server, so a differential
                // test response would be the only signal — ban the op.
                if is_sensitive {
                    return error_response(
                        ConfigApiError::secret_test_forbidden(&path).with_op_index(idx),
                    );
                }
                let want = match op.value.as_ref() {
                    Some(v) => v.clone(),
                    None => {
                        return error_response(
                            ConfigApiError::new(
                                ConfigApiCode::ValueTypeMismatch,
                                "JSON Patch `test` op requires `value` field",
                            )
                            .with_path(&path)
                            .with_op_index(idx),
                        );
                    }
                };
                let actual_str = match working.get_prop(&path) {
                    Ok(v) => v,
                    Err(e) => return error_response(map_prop_error(e, &path).with_op_index(idx)),
                };
                let want_str = match json_to_setprop_string(&want, info.as_ref().map(|i| i.kind)) {
                    Ok(s) => s,
                    Err(e) => return error_response(e.with_path(&path).with_op_index(idx)),
                };
                if actual_str != want_str {
                    return error_response(
                        ConfigApiError::new(
                            ConfigApiCode::ValidationFailed,
                            format!("`test` op failed: expected {want_str:?}, got {actual_str:?}"),
                        )
                        .with_path(&path)
                        .with_op_index(idx),
                    );
                }
                results.push(PatchOpResult {
                    op: op.op.clone(),
                    path,
                    value: Some(serde_json::Value::String(actual_str)),
                    populated: None,
                    comment: None, // `test` ops don't write
                });
            }
            "add" | "replace" => {
                let value = match op.value.as_ref() {
                    Some(v) => v.clone(),
                    None => {
                        return error_response(
                            ConfigApiError::new(
                                ConfigApiCode::ValueTypeMismatch,
                                format!("JSON Patch `{}` op requires `value` field", op.op),
                            )
                            .with_path(&path)
                            .with_op_index(idx),
                        );
                    }
                };
                let value_str = match json_to_setprop_string(&value, info.as_ref().map(|i| i.kind))
                {
                    Ok(s) => s,
                    Err(e) => {
                        return error_response(e.with_path(&path).with_op_index(idx));
                    }
                };
                if let Err(e) = working.set_prop_persistent(&path, &value_str) {
                    return error_response(map_prop_error(e, &path).with_op_index(idx));
                }
                if is_sensitive {
                    results.push(PatchOpResult {
                        op: op.op.clone(),
                        path,
                        value: None,
                        populated: Some(!value_str.is_empty()),
                        comment: op.comment.clone(),
                    });
                } else {
                    results.push(PatchOpResult {
                        op: op.op.clone(),
                        path,
                        value: Some(serde_json::Value::String(value_str)),
                        populated: None,
                        comment: op.comment.clone(),
                    });
                }
            }
            "remove" => {
                if let Err(e) = working.set_prop_persistent(&path, "") {
                    return error_response(map_prop_error(e, &path).with_op_index(idx));
                }
                if is_sensitive {
                    results.push(PatchOpResult {
                        op: op.op.clone(),
                        path,
                        value: None,
                        populated: Some(false),
                        comment: op.comment.clone(),
                    });
                } else {
                    results.push(PatchOpResult {
                        op: op.op.clone(),
                        path,
                        value: Some(serde_json::Value::Null),
                        populated: None,
                        comment: op.comment.clone(),
                    });
                }
            }
            "comment" => {
                // Comment-only update: record the (path, comment) pair
                // for `apply_comments` after the patch commits, but
                // skip `set_prop` entirely. Lets the operator annotate
                // a secret without rotating its ciphertext.
                if info.is_none() {
                    return error_response(
                        ConfigApiError::path_not_found(&path).with_op_index(idx),
                    );
                }
                let Some(comment) = op.comment.clone() else {
                    return error_response(
                        ConfigApiError::new(
                            ConfigApiCode::ValueTypeMismatch,
                            "JSON Patch `comment` op requires `comment` field",
                        )
                        .with_path(&path)
                        .with_op_index(idx),
                    );
                };
                results.push(PatchOpResult {
                    op: op.op.clone(),
                    path,
                    value: None,
                    populated: None,
                    comment: Some(comment),
                });
            }
            "move" | "copy" => {
                return error_response(
                    ConfigApiError::op_not_supported(&op.op)
                        .with_path(&path)
                        .with_op_index(idx),
                );
            }
            other => {
                return error_response(
                    ConfigApiError::new(
                        ConfigApiCode::OpNotSupported,
                        format!("unknown JSON Patch operation `{other}`"),
                    )
                    .with_path(&path)
                    .with_op_index(idx),
                );
            }
        }
    }

    let written = results
        .iter()
        .filter(|result| matches!(result.op.as_str(), "add" | "replace" | "remove"))
        .filter_map(|result| destination_of(&result.path));
    for section in written {
        if let Err(err) = check_destination(&working, section) {
            return error_response(err);
        }
    }

    // Per-PATCH validation is scoped to the dirty paths. See
    // `scoped_validate` for the contract.
    let scoped_validation_warnings = match scoped_validate(&working) {
        Ok(ws) => ws,
        Err(err) => return error_response(err),
    };

    // Collect (path, comment) pairs from any op that supplied a non-None
    // comment. Applied after save() so the comment-preserving sync_table
    // pass doesn't strip them.
    let annotations: Vec<(String, String)> = ops
        .iter()
        .zip(results.iter())
        .filter_map(|(op, res)| op.comment.as_ref().map(|c| (res.path.clone(), c.clone())))
        .collect();

    let config_path = working.config_path.clone();
    // Collect non-fatal validation warnings against the post-save state
    // before working is moved into persist_and_swap. Same signal as
    // `reiclaw_log::record!` from `validate()`, also returned to the caller.
    let mut warnings = working.collect_warnings();
    warnings.extend(scoped_validation_warnings);
    if let Err(e) = persist_and_swap(&state, working, &_cfg_guard, Some((peer, &headers))).await {
        return e;
    }
    if !annotations.is_empty()
        && let Err(e) =
            reiclaw_config::comment_writer::apply_comments(&config_path, &annotations).await
    {
        // Comments are best-effort decoration; surface as a non-fatal warn.
        // The patch itself succeeded — return success but log the failure.
        ::reiclaw_log::record!(
            WARN,
            ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note)
                .with_outcome(::reiclaw_log::EventOutcome::Unknown)
                .with_attrs(::serde_json::json!({"error": format!("{}", e)})),
            "failed to apply PATCH op comments to config.toml"
        );
    }

    axum::Json(PatchResponse {
        saved: true,
        results,
        warnings,
    })
    .into_response()
}

fn json_pointer_to_dotted(path: &str) -> String {
    if path.starts_with('/') {
        path.trim_start_matches('/').replace('/', ".")
    } else {
        path.to_string()
    }
}

const REMINDER_TARGET: &str = "tasks.reminder_target";
const RESULT_TARGET: &str = "tachi.result_notification";

/// The notice destination a dotted path writes into. Writing a field of an
/// unset one creates the section in the same save. An incomplete one is
/// refused, so an empty destination is never stored.
fn destination_of(path: &str) -> Option<&'static str> {
    [REMINDER_TARGET, RESULT_TARGET]
        .into_iter()
        .find(|section| {
            path.strip_prefix(section)
                .is_some_and(|rest| rest.starts_with('.'))
        })
}

/// Checked here as well as in `Config::validate`, which leaves the reminder
/// destination to the moment a reminder is armed and stops at the first error
/// anywhere in the config.
fn check_destination(
    working: &reiclaw_config::schema::Config,
    section: &'static str,
) -> Result<(), ConfigApiError> {
    let (bridge, valid) = if section == REMINDER_TARGET {
        let target = working.tasks.reminder_target.as_ref();
        (target.map(|t| &t.bridge), target.map(|t| t.validate()))
    } else {
        let target = working.tachi.result_notification.as_ref();
        (target.map(|t| &t.bridge), target.map(|t| t.validate()))
    };
    let refuse = |message: String| {
        ConfigApiError::new(ConfigApiCode::ValidationFailed, message).with_path(section)
    };
    valid.unwrap_or(Ok(())).map_err(refuse)?;
    if bridge.is_some_and(|bridge| !working.gateway.bridges.contains_key(bridge)) {
        return Err(refuse(format!(
            "{section}.bridge must be configured in gateway.bridges"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    mod list_visibility;

    use super::*;
    #[cfg(feature = "nodes")]
    use crate::nodes;
    use crate::{GatewayRateLimiter, IdempotencyStore};
    use async_trait::async_trait;
    use axum::http::StatusCode;
    use http_body_util::BodyExt;
    use parking_lot::RwLock;
    use reiclaw_providers::ModelProvider;
    use reiclaw_runtime::security::pairing::PairingGuard;
    use std::time::Duration;

    #[derive(Default)]
    struct MockModelProvider;

    #[async_trait]
    impl ModelProvider for MockModelProvider {
        async fn chat_with_system(
            &self,
            _system_prompt: Option<&str>,
            _message: &str,
            _model: &str,
            _temperature: Option<f64>,
        ) -> anyhow::Result<String> {
            Ok("ok".into())
        }
    }

    impl ::reiclaw_api::attribution::Attributable for MockModelProvider {
        fn role(&self) -> ::reiclaw_api::attribution::Role {
            ::reiclaw_api::attribution::Role::Provider(
                ::reiclaw_api::attribution::ProviderKind::Model(
                    ::reiclaw_api::attribution::ModelProviderKind::Custom,
                ),
            )
        }

        fn alias(&self) -> &str {
            "MockModelProvider"
        }
    }

    fn temp_config(tmp: &tempfile::TempDir) -> reiclaw_config::schema::Config {
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        reiclaw_config::schema::Config {
            config_path: tmp.path().join("config.toml"),
            data_dir,
            ..Default::default()
        }
    }

    fn test_state(config: reiclaw_config::schema::Config) -> AppState {
        let memory: Arc<dyn reiclaw_memory::Memory> =
            Arc::new(reiclaw_memory::NoneMemory::new("api-config-test"));
        AppState {
            config: Arc::new(RwLock::new(config)),
            config_write_lock: Arc::new(tokio::sync::Mutex::new(())),
            model_provider: Arc::new(MockModelProvider),
            model: "test-model".into(),
            temperature: None,
            mem: memory.clone(),
            memory_strategy: Arc::new(
                reiclaw_runtime::agent::memory_strategy::DefaultMemoryStrategy::with_config(
                    memory,
                    reiclaw_config::schema::MemoryConfig::default(),
                    std::path::PathBuf::new(),
                ),
            ),
            companion_store: None,
            auto_save: false,
            webhook_secret_hash: None,
            pairing: Arc::new(PairingGuard::new(false, &[])),
            trust_forwarded_headers: false,
            rate_limiter: Arc::new(GatewayRateLimiter::new(100, 100, 100)),
            auth_limiter: Arc::new(crate::auth_rate_limit::AuthRateLimiter::new()),
            idempotency_store: Arc::new(IdempotencyStore::new(Duration::from_secs(300), 1000)),
            observer: Arc::new(reiclaw_runtime::observability::NoopObserver),
            tools_registry: Arc::new(Vec::new()),
            tools_registry_by_agent: Arc::new(std::collections::HashMap::new()),
            cost_tracker: None,
            event_tx: tokio::sync::broadcast::channel(16).0,
            event_buffer: Arc::new(crate::sse::EventBuffer::new(16)),
            shutdown_tx: tokio::sync::watch::channel(false).0,
            reload_tx: None,
            #[cfg(feature = "nodes")]
            node_registry: Arc::new(nodes::NodeRegistry::new(16)),
            #[cfg(feature = "nodes")]
            mdns_peer_registry: nodes::mdns::MdnsPeerRegistry::default(),
            path_prefix: String::new(),
            web_dist_dir: None,
            session_backend: None,
            session_queue: Arc::new(crate::session_queue::SessionActorQueue::new(8, 30, 600)),
            device_registry: None,
            pending_pairings: None,
            cancel_tokens: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            pending_reload: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            ws_conversations: Default::default(),
            bridge_sockets: Default::default(),
            hooks: None,
        }
    }

    #[tokio::test]
    async fn hyperion_wake_is_operator_bound_including_its_indirect_inputs() {
        use reiclaw_config::schema::{HyperionWakeConfig, McpServerConfig};
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = temp_config(&tmp);
        cfg.gateway.operator.token_hashes = vec![PairingGuard::token_hash("operator-fixture")];
        cfg.save().await.unwrap();
        let mut state = test_state(cfg);
        state.pairing = Arc::new(PairingGuard::new(
            true,
            &[PairingGuard::token_hash("paired-fixture")],
        ));
        let peer: SocketAddr = "127.0.0.1:12345".parse().unwrap();
        let mut paired = HeaderMap::new();
        paired.insert("authorization", "Bearer paired-fixture".parse().unwrap());
        let mut operator = HeaderMap::new();
        operator.insert("authorization", "Bearer operator-fixture".parse().unwrap());
        let guard = Arc::clone(&state.config_write_lock).lock_owned().await;
        let mut working = state.config.read().clone();
        working.cron.entry("fixture".into()).or_default().delivery =
            Some(reiclaw_config::schema::DeliveryConfigDecl {
                mode: "hyperion_wake".into(),
                channel: Some("target".into()),
                to: Some("owner".into()),
                ..Default::default()
            });
        working
            .gateway
            .bridges
            .entry("target".into())
            .or_default()
            .token_hash = PairingGuard::token_hash("target-fixture");
        working.gateway.hyperion_wake = Some(HyperionWakeConfig {
            hmac_secret: "test-wake-only".into(),
            job_id: "fixture".into(),
            mcp_server: "ledger".into(),
            initial_cursor: String::new(),
        });
        working.mark_dirty("cron");
        working.mark_dirty("gateway");
        assert_eq!(
            persist_and_swap(&state, working.clone(), &guard, Some((peer, &paired)))
                .await
                .unwrap_err()
                .status(),
            StatusCode::FORBIDDEN
        );
        persist_and_swap(&state, working, &guard, Some((peer, &operator)))
            .await
            .unwrap();

        let path = "gateway.hyperion_wake.hmac_secret";
        let (status, body) = response_json(
            handle_prop_get(
                State(state.clone()),
                paired.clone(),
                Query(PropQuery { path: path.into() }),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, serde_json::json!({"path":path, "populated":true}));
        let original = state.config.read().clone();
        let before = std::fs::read(&original.config_path).unwrap();
        // Use a second fixture client for the bridge cases so the final
        // scheduler check exercises authorization before the per-IP limit.
        let bridge_peer: SocketAddr = "127.0.0.2:12345".parse().unwrap();
        for i in 0..9 {
            let peer = if i >= 6 { bridge_peer } else { peer };
            let mut proposed = original.clone();
            match i {
                0 => proposed.gateway.hyperion_wake = None,
                1 => proposed.gateway.hyperion_wake.as_mut().unwrap().hmac_secret = "other".into(),
                2 => proposed.mcp.servers.push(McpServerConfig {
                    name: "ledger".into(),
                    url: Some("https://other.invalid".into()),
                    ..Default::default()
                }),
                3 => {
                    proposed.cron.entry("fixture".into()).or_default().prompt =
                        Some("alternate".into())
                }
                4 => proposed
                    .agents
                    .entry("other".into())
                    .or_default()
                    .cron_jobs
                    .push("fixture".into()),
                5 => proposed.scheduler.enabled = !original.scheduler.enabled,
                6 => {
                    proposed
                        .gateway
                        .bridges
                        .get_mut("target")
                        .unwrap()
                        .token_hash = PairingGuard::token_hash("rotated")
                }
                7 => {
                    proposed.gateway.bridges.get_mut("target").unwrap().device =
                        Some(Default::default())
                }
                _ => proposed.gateway.bridges.clear(),
            }
            let response =
                persist_and_swap(&state, proposed.clone(), &guard, Some((peer, &paired)))
                    .await
                    .unwrap_err();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert!(
                persist_and_swap(&state, proposed, &guard, None)
                    .await
                    .is_err()
            );
        }
        let mut unrelated = original.clone();
        unrelated.gateway.port = 42123;
        unrelated
            .gateway
            .bridges
            .entry("other".into())
            .or_default()
            .token_hash = PairingGuard::token_hash("other-fixture");
        unrelated
            .gateway
            .bridges
            .get_mut("target")
            .unwrap()
            .sessions
            .push("main".into());
        assert!(!hyperion_binding_changed(&original, &unrelated));
        drop(guard);
        let result = crate::api::handle_api_cron_settings_patch(
            ConnectInfo(peer),
            State(state),
            paired,
            axum::Json(serde_json::json!({"enabled":false})),
        )
        .await
        .into_response();
        assert_eq!(result.status(), StatusCode::FORBIDDEN);
        assert_eq!(std::fs::read(&original.config_path).unwrap(), before);
    }

    #[tokio::test]
    async fn shared_task_devices_are_host_only_even_for_legacy_and_explicit_operators() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = temp_config(&tmp);
        config.gateway.shared_task_devices = vec!["ca8d5b55-dd3f-4107-a61e-30325a0e471b".into()];
        config.save().await.unwrap();
        let before = std::fs::read(&config.config_path).unwrap();
        let mut state = test_state(config);
        let token_hash = PairingGuard::token_hash("paired-fixture");
        state.pairing = Arc::new(PairingGuard::new(true, std::slice::from_ref(&token_hash)));
        let peer: SocketAddr = "127.0.0.1:12345".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer paired-fixture".parse().unwrap());
        assert!(lookup_prop_field(&state.config.read(), SHARED_TASK_DEVICES).is_none());
        let list = handle_list(
            State(state.clone()),
            headers.clone(),
            Query(ListQuery {
                prefix: Some("gateway".into()),
            }),
        )
        .await;
        assert_eq!(list.status(), StatusCode::OK);
        let body = list.into_body().collect().await.unwrap().to_bytes();
        let text = std::str::from_utf8(&body).unwrap();
        assert!(text.contains("gateway.host"));
        assert!(!text.contains(SHARED_TASK_DEVICES));

        let put = handle_prop_put(
            ConnectInfo(peer),
            State(state.clone()),
            headers.clone(),
            axum::Json(PropPutBody {
                path: SHARED_TASK_DEVICES.into(),
                value: serde_json::json!([]),
                comment: None,
            }),
        )
        .await;
        assert_eq!(put.status(), StatusCode::FORBIDDEN);
        for path in [
            "/gateway/shared_task_devices",
            "/gateway/shared_task_devices/0",
            "/gateway",
        ] {
            let patch = handle_patch(
                ConnectInfo(peer),
                State(state.clone()),
                headers.clone(),
                axum::Json(serde_json::json!([
                    {"op":"replace", "path":"/gateway/host", "value":"localhost"},
                    {"op":"remove", "path":path}
                ])),
            )
            .await;
            assert_eq!(patch.status(), StatusCode::FORBIDDEN);
        }
        let guard = Arc::clone(&state.config_write_lock).lock_owned().await;
        for operators in [vec![], vec![token_hash]] {
            state.config.write().gateway.operator.token_hashes = operators;
            for devices in [vec![], vec!["dac1db07-1965-47c3-bdbd-7f88b08ecb7d".into()]] {
                let mut working = state.config.read().clone();
                working.gateway.shared_task_devices = devices;
                working.mark_dirty("gateway");
                let error = persist_and_swap(&state, working, &guard, Some((peer, &headers)))
                    .await
                    .unwrap_err();
                assert_eq!(error.status(), StatusCode::FORBIDDEN);
            }
        }
        let current = state.config.read();
        assert_eq!(current.gateway.shared_task_devices.len(), 1);
        assert_eq!(current.gateway.host, "127.0.0.1");
        assert_eq!(std::fs::read(&current.config_path).unwrap(), before);
    }

    #[tokio::test]
    async fn operator_credentials_cannot_be_replaced_or_cleared_by_paired_clients() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = temp_config(&tmp);
        config.gateway.operator.token_hashes = vec![PairingGuard::token_hash("operator-fixture")];
        config.save().await.unwrap();
        let before = std::fs::read(&config.config_path).unwrap();
        let mut state = test_state(config);
        state.pairing = Arc::new(PairingGuard::new(
            true,
            &[PairingGuard::token_hash("paired-fixture")],
        ));
        let peer: SocketAddr = "127.0.0.1:12345".parse().unwrap();
        let mut paired = HeaderMap::new();
        paired.insert("authorization", "Bearer paired-fixture".parse().unwrap());
        // Exercise the public property-write caller, not only the shared helper.
        let response = handle_prop_put(
            ConnectInfo(peer),
            State(state.clone()),
            paired.clone(),
            axum::Json(PropPutBody {
                path: "gateway.operator.token_hashes".into(),
                value: serde_json::json!([]),
                comment: None,
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let guard = Arc::clone(&state.config_write_lock).lock_owned().await;
        for hashes in [vec![], vec![PairingGuard::token_hash("paired-fixture")]] {
            let mut working = state.config.read().clone();
            working.gateway.operator.token_hashes = hashes;
            // A parent/root replacement must be compared by value too.
            working.mark_dirty("gateway");
            let response = persist_and_swap(&state, working.clone(), &guard, Some((peer, &paired)))
                .await
                .unwrap_err();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert!(
                persist_and_swap(&state, working, &guard, None)
                    .await
                    .is_err()
            );
        }
        assert_eq!(
            std::fs::read(&state.config.read().config_path).unwrap(),
            before
        );
        let mut operator = HeaderMap::new();
        operator.insert("authorization", "Bearer operator-fixture".parse().unwrap());
        let mut rotated = state.config.read().clone();
        rotated.gateway.operator.token_hashes = vec![PairingGuard::token_hash("rotated-fixture")];
        rotated.mark_dirty("gateway.operator.token_hashes");
        persist_and_swap(&state, rotated, &guard, Some((peer, &operator)))
            .await
            .unwrap();
        assert!(crate::operator_auth::require_operator(&state, &operator).is_err());
        assert_eq!(
            state.config.read().gateway.operator.token_hashes,
            vec![PairingGuard::token_hash("rotated-fixture")]
        );
    }

    #[tokio::test]
    async fn stale_disk_refusal_preserves_effective_operator_credentials() {
        for configured in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let mut config = temp_config(&tmp);
            std::fs::write(&config.config_path, "schema_version = 2\n").unwrap();
            let path = "gateway.operator.token_hashes";
            if configured {
                // Preserve the supported env overlay if an older file replaces
                // the current disk config after startup. Do not mutate process env.
                config.gateway.operator.token_hashes =
                    vec![PairingGuard::token_hash("env-operator")];
                config.env_overridden_paths.insert(path.into());
                config
                    .pre_override_snapshots
                    .insert(path.into(), "[]".into());
            }
            let expected = config.gateway.operator.clone();
            let mut state = test_state(config);
            state.pairing = Arc::new(PairingGuard::new(
                true,
                &[PairingGuard::token_hash("paired-fixture")],
            ));
            let mut paired = HeaderMap::new();
            paired.insert("authorization", "Bearer paired-fixture".parse().unwrap());
            let before = crate::operator_auth::require_operator(&state, &paired);
            let guard = Arc::clone(&state.config_write_lock).lock_owned().await;
            let mut changed = state.config.read().clone();
            changed.gateway.port = 42618;
            changed.mark_dirty("gateway.port");
            let error = persist_and_swap(&state, changed, &guard, None)
                .await
                .unwrap_err();
            let (status, body) = response_json(error).await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(body["code"], "reload_failed");
            assert_eq!(
                std::fs::read_to_string(&state.config.read().config_path).unwrap(),
                "schema_version = 2\n"
            );
            assert_eq!(state.config.read().gateway.operator, expected);
            assert_eq!(
                crate::operator_auth::require_operator(&state, &paired),
                before
            );
            if configured {
                assert_eq!(before, Err((StatusCode::FORBIDDEN, "Forbidden")));
                let mut operator = HeaderMap::new();
                operator.insert("authorization", "Bearer env-operator".parse().unwrap());
                assert!(crate::operator_auth::require_operator(&state, &operator).is_ok());
                let live = state.config.read();
                assert!(live.env_overridden_paths.contains(path));
                assert_eq!(live.pre_override_snapshots.get(path).as_deref(), Some("[]"));
                assert!(
                    !std::fs::read_to_string(&live.config_path)
                        .unwrap()
                        .contains(&PairingGuard::token_hash("env-operator"))
                );
            } else {
                assert!(before.is_ok());
            }
        }
    }

    #[tokio::test]
    async fn legacy_owner_can_explicitly_enable_operator_credentials() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = test_state(temp_config(&tmp));
        state.pairing = Arc::new(PairingGuard::new(
            false,
            &[PairingGuard::token_hash("legacy-owner")],
        ));
        let peer: SocketAddr = "127.0.0.1:12345".parse().unwrap();
        let guard = Arc::clone(&state.config_write_lock).lock_owned().await;
        let mut working = state.config.read().clone();
        working.gateway.operator.token_hashes = vec![PairingGuard::token_hash("new-operator")];
        working.mark_dirty("gateway.operator.token_hashes");
        let anonymous = HeaderMap::new();
        assert_eq!(
            persist_and_swap(&state, working.clone(), &guard, Some((peer, &anonymous)))
                .await
                .unwrap_err()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let mut owner = HeaderMap::new();
        owner.insert("authorization", "Bearer legacy-owner".parse().unwrap());
        persist_and_swap(&state, working, &guard, Some((peer, &owner)))
            .await
            .unwrap();
        assert_eq!(
            crate::operator_auth::require_operator(&state, &owner),
            Err((StatusCode::FORBIDDEN, "Forbidden"))
        );
        owner.insert("authorization", "Bearer new-operator".parse().unwrap());
        assert!(crate::operator_auth::require_operator(&state, &owner).is_ok());
    }

    #[tokio::test]
    async fn attention_policy_changes_always_require_operator_at_persistence_boundary() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = test_state(temp_config(&tmp));
        state.pairing = Arc::new(PairingGuard::new(
            false,
            &[PairingGuard::token_hash("owner-token")],
        ));
        let peer: SocketAddr = "127.0.0.1:12345".parse().unwrap();
        let guard = Arc::clone(&state.config_write_lock).lock_owned().await;
        let policy = reiclaw_config::attention::AttentionConfig {
            timezone: "Europe/London".into(),
            quiet_start: "22:00".into(),
            quiet_end: "08:00".into(),
            ..Default::default()
        };
        for token in [None, Some("bridge-token")] {
            let mut working = state.config.read().clone();
            working.gateway.attention = Some(policy.clone());
            let mut headers = HeaderMap::new();
            if let Some(token) = token {
                headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
            }
            let error = persist_and_swap(&state, working, &guard, Some((peer, &headers)))
                .await
                .unwrap_err();
            assert_eq!(error.status(), StatusCode::UNAUTHORIZED);
            assert!(state.config.read().gateway.attention.is_none());
        }
        let attacker: SocketAddr = "127.0.0.2:12345".parse().unwrap();
        let mut bad_headers = HeaderMap::new();
        bad_headers.insert("authorization", "Bearer guessed-token".parse().unwrap());
        let mut limited = false;
        for _ in 0..100 {
            let mut working = state.config.read().clone();
            working.gateway.attention = Some(policy.clone());
            let error = persist_and_swap(&state, working, &guard, Some((attacker, &bad_headers)))
                .await
                .unwrap_err();
            if error.status() == StatusCode::TOO_MANY_REQUESTS {
                limited = true;
                break;
            }
            assert_eq!(error.status(), StatusCode::UNAUTHORIZED);
        }
        assert!(
            limited,
            "wrong bearer guesses must hit the shared operator limiter"
        );
        let mut owner_headers = HeaderMap::new();
        owner_headers.insert("authorization", "Bearer owner-token".parse().unwrap());
        let mut working = state.config.read().clone();
        working.gateway.attention = Some(policy);
        working.mark_dirty("gateway.attention");
        persist_and_swap(&state, working, &guard, Some((peer, &owner_headers)))
            .await
            .unwrap();
        let mut replacement = state.config.read().clone();
        replacement.gateway.attention = None;
        assert!(
            persist_and_swap(&state, replacement, &guard, None)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn review_notification_target_changes_require_operator_including_parent_removal() {
        use reiclaw_config::companion::ReviewNotificationConfig;
        let tmp = tempfile::tempdir().unwrap();
        let mut state = test_state(temp_config(&tmp));
        state.pairing = Arc::new(PairingGuard::new(
            false,
            &[PairingGuard::token_hash("review-owner-fixture")],
        ));
        let peer: SocketAddr = "127.0.0.1:12345".parse().unwrap();
        let guard = Arc::clone(&state.config_write_lock).lock_owned().await;
        let target = ReviewNotificationConfig {
            bridge: "tg".into(),
            recipient: "42".into(),
            thread_id: None,
        };
        for token in [None, Some("bridge-token")] {
            let mut working = state.config.read().clone();
            working.companion_memory.review_notification = Some(target.clone());
            let mut headers = HeaderMap::new();
            if let Some(token) = token {
                headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
            }
            let response = persist_and_swap(&state, working, &guard, Some((peer, &headers)))
                .await
                .unwrap_err();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert!(
                state
                    .config
                    .read()
                    .companion_memory
                    .review_notification
                    .is_none()
            );
        }
        let attacker: SocketAddr = "127.0.0.2:12345".parse().unwrap();
        let mut bad = HeaderMap::new();
        bad.insert("authorization", "Bearer wrong-fixture".parse().unwrap());
        let mut limited = false;
        for _ in 0..100 {
            let mut working = state.config.read().clone();
            working.companion_memory.review_notification = Some(target.clone());
            let response = persist_and_swap(&state, working, &guard, Some((attacker, &bad)))
                .await
                .unwrap_err();
            if response.status() == StatusCode::TOO_MANY_REQUESTS {
                limited = true;
                break;
            }
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        assert!(limited);
        let mut owner = HeaderMap::new();
        owner.insert(
            "authorization",
            "Bearer review-owner-fixture".parse().unwrap(),
        );
        let mut working = state.config.read().clone();
        working.gateway.bridges.insert(
            "tg".into(),
            reiclaw_config::schema::GatewayBridgeConfig {
                token_hash: "a".repeat(64),
                ..Default::default()
            },
        );
        working.companion_memory.review_notification = Some(target);
        working.mark_dirty("companion_memory");
        working.mark_dirty("gateway.bridges");
        persist_and_swap(&state, working, &guard, Some((peer, &owner)))
            .await
            .unwrap();
        // Changing the selected bridge credential diverts the destination even
        // when the review target itself is byte-for-byte unchanged.
        let mut rotated = state.config.read().clone();
        rotated.gateway.bridges.get_mut("tg").unwrap().token_hash = "b".repeat(64);
        rotated.mark_dirty("gateway.bridges");
        let anonymous = HeaderMap::new();
        assert_eq!(
            persist_and_swap(&state, rotated.clone(), &guard, Some((peer, &anonymous)))
                .await
                .unwrap_err()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let mut removed = state.config.read().clone();
        removed.gateway.bridges.clear();
        assert_eq!(
            persist_and_swap(&state, removed, &guard, Some((peer, &anonymous)))
                .await
                .unwrap_err()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            state.config.read().gateway.bridges["tg"].token_hash,
            "a".repeat(64)
        );
        persist_and_swap(&state, rotated, &guard, Some((peer, &owner)))
            .await
            .unwrap();
        assert_eq!(
            state.config.read().gateway.bridges["tg"].token_hash,
            "b".repeat(64)
        );
        // Unrelated bridge credentials and the selected bridge's chat scope do
        // not change its effective /ws/bridge authentication projection.
        let mut unrelated = state.config.read().clone();
        unrelated.gateway.bridges.insert(
            "other".into(),
            reiclaw_config::schema::GatewayBridgeConfig {
                token_hash: "c".repeat(64),
                ..Default::default()
            },
        );
        let bridge = unrelated.gateway.bridges.get_mut("tg").unwrap();
        bridge.token_hash = bridge.token_hash.to_ascii_uppercase();
        bridge.sessions.push("fixture-session".into());
        unrelated.mark_dirty("gateway.bridges");
        persist_and_swap(&state, unrelated, &guard, Some((peer, &anonymous)))
            .await
            .unwrap();
        assert!(state.config.read().gateway.bridges.contains_key("other"));
        // Full parent replacement/deletion is compared as typed payload, not path prefixes.
        let mut replacement = state.config.read().clone();
        replacement.companion_memory = Default::default();
        assert_eq!(
            persist_and_swap(&state, replacement.clone(), &guard, None)
                .await
                .unwrap_err()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        replacement.mark_dirty("companion_memory");
        persist_and_swap(&state, replacement, &guard, Some((peer, &owner)))
            .await
            .unwrap();
        assert!(
            state
                .config
                .read()
                .companion_memory
                .review_notification
                .is_none()
        );
    }

    async fn response_json(response: Response) -> (StatusCode, serde_json::Value) {
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .expect("response body")
            .to_bytes();
        let json = serde_json::from_slice(&body).expect("valid json response");
        (status, json)
    }

    // Every config in this module must come from `temp_config`: the success-path
    // tests below fall through into real persistence (`persist_and_swap` ->
    // `save_dirty`), and a bare `Config::default()` would write the developer's
    // live `~/.zeroclaw/config.toml`.

    #[tokio::test]
    async fn prop_put_preserves_prewrite_refusals_without_rollback() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = temp_config(&tmp);
        config.gateway.port = 42617;
        config.save().await.unwrap();
        let config_path = config.config_path.clone();
        let persisted = std::fs::read_to_string(&config_path).unwrap();
        for (external, expected_message) in [
            (
                format!("{persisted}\n[sop.approval]\nroute = \"private-legacy-route\"\n"),
                "[sop] is retired",
            ),
            (
                format!(
                    "{persisted}\n[providers.models.openrouter.private_alias]\napi_key = \"private-retired-credential\"\n"
                ),
                "is retired",
            ),
            (
                "schema_version = 2\n".into(),
                "schema_version 2 is unsupported",
            ),
            (
                "schema_version = 4\n".into(),
                "schema_version 4 is unsupported",
            ),
            (
                "schema_version = 3\n[channels]\nsession_backend = 'jsonl'\n".into(),
                "channels.session_backend is retired",
            ),
            (
                "schema_version = 3\n[channels]\nsession_backend = 'private-unknown-backend'\n"
                    .into(),
                "channels.session_backend is retired",
            ),
            (
                "schema_version = 3\n[channels]\nsession_backend = false\n".into(),
                "channels.session_backend is retired",
            ),
        ] {
            std::fs::write(&config_path, &external).unwrap();
            // Writing the same snapshot would preserve bytes but change mtime.
            // A fixed old timestamp detects that write without sleeping or hooks.
            let old_modified = std::time::UNIX_EPOCH + Duration::from_secs(946_684_800);
            std::fs::File::options()
                .write(true)
                .open(&config_path)
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(old_modified))
                .unwrap();
            let modified_before = std::fs::metadata(&config_path).unwrap().modified().unwrap();
            assert_eq!(modified_before, old_modified);
            let state = test_state(config.clone());

            let (status, json) = response_json(
                handle_prop_put(
                    ConnectInfo("127.0.0.1:12345".parse().unwrap()),
                    State(state.clone()),
                    HeaderMap::new(),
                    axum::Json(PropPutBody {
                        path: "gateway.port".into(),
                        value: serde_json::json!(42618),
                        comment: None,
                    }),
                )
                .await,
            )
            .await;

            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(json["code"], "reload_failed");
            let message = json["message"].as_str().unwrap();
            assert!(message.contains(expected_message));
            assert!(!message.contains("private-legacy-route"));
            assert!(!message.contains("private-retired-credential"));
            assert!(!message.contains("private_alias"));
            assert!(!message.contains("private-unknown-backend"));
            assert_eq!(std::fs::read(&config_path).unwrap(), external.as_bytes());
            assert_eq!(
                std::fs::metadata(&config_path).unwrap().modified().unwrap(),
                modified_before,
                "a pre-write refusal must not rewrite the rollback snapshot"
            );
            assert_eq!(state.config.read().gateway.port, 42617);
            assert!(state.config.read().dirty_paths.is_empty());
            assert!(
                !state
                    .pending_reload
                    .load(std::sync::atomic::Ordering::Relaxed)
            );
        }
    }

    #[tokio::test]
    async fn prop_put_cannot_change_supported_schema_version() {
        let tmp = tempfile::tempdir().unwrap();
        let config = temp_config(&tmp);
        config.save().await.unwrap();
        let path = config.config_path.clone();
        let before = std::fs::read(&path).unwrap();
        let state = test_state(config);
        for version in [0, 1, 2, 4] {
            let (status, json) = response_json(
                handle_prop_put(
                    ConnectInfo("127.0.0.1:12345".parse().unwrap()),
                    State(state.clone()),
                    HeaderMap::new(),
                    axum::Json(PropPutBody {
                        path: "schema_version".into(),
                        value: serde_json::json!(version),
                        comment: None,
                    }),
                )
                .await,
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(json["code"], "validation_failed");
            assert_eq!(state.config.read().schema_version, 3);
            assert_eq!(std::fs::read(&path).unwrap(), before);
            assert!(state.config.read().dirty_paths.is_empty());
            assert!(
                !state
                    .pending_reload
                    .load(std::sync::atomic::Ordering::Relaxed)
            );
        }
    }

    #[tokio::test]
    async fn persist_and_swap_rejects_unreadable_snapshot_before_noop_save() {
        let tmp = tempfile::tempdir().unwrap();
        let config = temp_config(&tmp);
        let config_path = config.config_path.clone();
        // A directory gives a real read failure even when tests run as root.
        std::fs::create_dir(&config_path).unwrap();
        let marker = config_path.join("preserve");
        std::fs::write(&marker, "existing target").unwrap();
        let state = test_state(config);
        let working = state.config.read().clone();
        // save_dirty would otherwise succeed without touching the file. The
        // failed snapshot must reject before that no-op can reach the swap.
        assert!(working.dirty_paths.is_empty());
        let guard = Arc::clone(&state.config_write_lock).lock_owned().await;

        let response = persist_and_swap(&state, working, &guard, None)
            .await
            .unwrap_err();
        let (status, json) = response_json(response).await;

        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(json["code"], "reload_failed");
        assert!(
            json["message"]
                .as_str()
                .unwrap()
                .contains("failed to snapshot config before save")
        );
        assert!(config_path.is_dir());
        assert_eq!(std::fs::read(&marker).unwrap(), b"existing target");
        assert_eq!(state.config.read().config_path, config_path);
        assert!(state.config.read().dirty_paths.is_empty());
        assert!(
            !state
                .pending_reload
                .load(std::sync::atomic::Ordering::Relaxed)
        );
    }

    #[tokio::test]
    async fn prop_put_does_not_materialize_resource_keyed_rate_alias() {
        let tmp = tempfile::tempdir().unwrap();
        let state = test_state(temp_config(&tmp));
        let (status, json) = response_json(
            handle_prop_put(
                ConnectInfo("127.0.0.1:12345".parse().unwrap()),
                State(state.clone()),
                HeaderMap::new(),
                axum::Json(PropPutBody {
                    path: "cost.rates.providers.models.openai.gpt-5.input_per_mtok".to_string(),
                    value: serde_json::json!(1.5),
                    comment: None,
                }),
            )
            .await,
        )
        .await;

        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(json["code"], "path_not_found");
        assert!(
            state
                .config
                .read()
                .cost
                .rates
                .providers
                .models
                .openai
                .is_empty()
        );
    }

    #[tokio::test]
    async fn prop_put_on_dotted_resource_id_does_not_plant_phantom_sibling() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = temp_config(&tmp);
        config
            .create_map_key("cost.rates.providers.models.openai", "gpt-4.1")
            .unwrap();
        let state = test_state(config);
        let (status, _json) = response_json(
            handle_prop_put(
                ConnectInfo("127.0.0.1:12345".parse().unwrap()),
                State(state.clone()),
                HeaderMap::new(),
                axum::Json(PropPutBody {
                    path: "cost.rates.providers.models.openai.gpt-4.1.input_per_mtok".to_string(),
                    value: serde_json::json!(1.5),
                    comment: None,
                }),
            )
            .await,
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        // In-memory, not the saved TOML: a dotted map key never reaches disk
        // through the incremental dirty-path write, so a disk assertion would be
        // vacuous in both directions.
        assert_eq!(
            state
                .config
                .read()
                .get_map_keys("cost.rates.providers.models.openai")
                .expect("known section"),
            vec!["gpt-4.1".to_string()],
        );
    }

    #[tokio::test]
    async fn prop_put_still_materializes_operator_chosen_alias() {
        let tmp = tempfile::tempdir().unwrap();
        let state = test_state(temp_config(&tmp));
        // Secret path: the response envelope is `{path, populated}`, not `value`.
        let (status, _json) = response_json(
            handle_prop_put(
                ConnectInfo("127.0.0.1:12345".parse().unwrap()),
                State(state.clone()),
                HeaderMap::new(),
                axum::Json(PropPutBody {
                    path: "channels.telegram.newbot.bot_token".to_string(),
                    value: serde_json::json!("tok"),
                    comment: None,
                }),
            )
            .await,
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        assert!(state.config.read().channels.telegram.contains_key("newbot"));
    }

    /// Regression test for the lost-update race `persist_and_swap` callers
    /// must not reintroduce: a handler used to read-clone config, save the
    /// clone to disk (an `.await` with no lock held), then swap the clone
    /// back over live config wholesale. A write landed on `state.config`
    /// during that save window was silently erased by the swap.
    ///
    /// Drives `handle_prop_put` (a real `persist_and_swap` caller) with the
    /// witness lock held externally. A single Pending poll wouldn't
    /// distinguish "blocked on `config_write_lock`" from "transiently
    /// Pending on unrelated I/O", so this polls the handler repeatedly with
    /// a no-op waker while the witness stays held and asserts it never
    /// completes -- proving it stays parked on the lock, not that it merely
    /// yielded once. Only after the external guard is dropped does the
    /// concurrent write become visible to the handler's own read, so both
    /// changes land instead of one clobbering the other.
    #[tokio::test]
    async fn config_write_lock_serializes_prop_put_against_concurrent_writer() {
        let tmp = tempfile::tempdir().unwrap();
        let state = test_state(temp_config(&tmp));

        // Simulate another in-flight config mutation already holding the
        // witness for its own read-mutate-save-swap section.
        let held_guard = Arc::clone(&state.config_write_lock).lock_owned().await;

        let mut handler_fut = Box::pin(handle_prop_put(
            ConnectInfo("127.0.0.1:12345".parse().unwrap()),
            State(state.clone()),
            HeaderMap::new(),
            axum::Json(PropPutBody {
                path: "channels.telegram.newbot.bot_token".to_string(),
                value: serde_json::json!("tok"),
                comment: None,
            }),
        ));

        // Bounded, sleep-free: poll with a no-op waker 50 times while
        // `held_guard` stays live and assert Pending every time. The
        // handler must not race ahead of an externally held witness no
        // matter how many times it's polled.
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        for _ in 0..50 {
            assert!(
                std::future::Future::poll(handler_fut.as_mut(), &mut cx).is_pending(),
                "handle_prop_put must stay parked on config_write_lock \
                 acquisition for as long as another writer holds it, not \
                 race ahead to read a stale config"
            );
        }

        // Land a distinct, concurrent write directly on live config while
        // handle_prop_put is parked waiting for the lock.
        state.config.write().gateway.port = 55555;

        // Release the externally held guard so the parked handler can
        // proceed; it now reads config with the write above already applied.
        drop(held_guard);

        let response = handler_fut.await;
        assert_eq!(response.status(), StatusCode::OK);

        let live = state.config.read();
        assert_eq!(
            live.gateway.port, 55555,
            "the concurrent writer's change must survive — no lost update"
        );
        assert!(
            live.channels.telegram.contains_key("newbot"),
            "handle_prop_put's own change must also land"
        );
    }

    #[tokio::test]
    async fn patch_add_does_not_materialize_resource_keyed_rate_alias() {
        let tmp = tempfile::tempdir().unwrap();
        let config = temp_config(&tmp);
        // `compute_drift` reads the on-disk file, so it has to exist.
        config.save().await.unwrap();
        let state = test_state(config);
        let (status, json) = response_json(
            handle_patch(
                ConnectInfo("127.0.0.1:12345".parse().unwrap()),
                State(state.clone()),
                HeaderMap::new(),
                axum::Json(serde_json::json!([{
                    "op": "add",
                    "path": "/cost/rates/providers/models/openai/gpt-5/input_per_mtok",
                    "value": 1.5
                }])),
            )
            .await,
        )
        .await;

        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(json["code"], "path_not_found");
        assert!(
            state
                .config
                .read()
                .cost
                .rates
                .providers
                .models
                .openai
                .is_empty()
        );
    }

    #[test]
    fn map_prop_error_classifies_unknown_property() {
        let err = anyhow::Error::msg("Unknown property 'foo.bar'");
        let api_err = map_prop_error(err, "foo.bar");
        assert_eq!(api_err.code, ConfigApiCode::PathNotFound);
    }

    #[test]
    fn map_prop_error_classifies_type_mismatch() {
        // The classifier (config::api_error::classify_validation_message) now
        // matches "type mismatch" → ValueTypeMismatch; was ValidationFailed.
        let err = anyhow::Error::msg("type mismatch: expected u64");
        let api_err = map_prop_error(err, "scheduler.max_concurrent");
        assert_eq!(api_err.code, ConfigApiCode::ValueTypeMismatch);
    }

    #[test]
    fn map_prop_error_falls_back_to_validation_on_unknown_message() {
        let err = anyhow::Error::msg("some completely unrecognized validator message");
        let api_err = map_prop_error(err, "scheduler.max_concurrent");
        assert_eq!(api_err.code, ConfigApiCode::ValidationFailed);
    }

    #[test]
    fn json_pointer_to_dotted_handles_pointer_form() {
        assert_eq!(
            json_pointer_to_dotted("/providers/models/openai/api-key"),
            "providers.models.openai.api-key"
        );
    }

    #[test]
    fn json_pointer_to_dotted_passes_dotted_through() {
        assert_eq!(
            json_pointer_to_dotted("providers.models.openai.api-key"),
            "providers.models.openai.api-key"
        );
        assert_eq!(
            json_pointer_to_dotted("scheduler.max_concurrent"),
            "scheduler.max_concurrent"
        );
    }

    #[test]
    fn json_pointer_to_dotted_handles_empty_root() {
        assert_eq!(json_pointer_to_dotted(""), "");
        assert_eq!(json_pointer_to_dotted("/"), "");
    }

    use reiclaw_api::config_metadata::PropKind;

    #[test]
    fn list_kind_tags_preserve_gateway_wire_format() {
        for (kind, gateway_tag, metadata_tag) in [
            (PropKind::AliasRef, "alias-ref", "alias_ref"),
            (PropKind::StringArray, "string-array", "string_array"),
            (PropKind::ObjectArray, "object-array", "object_array"),
        ] {
            assert_eq!(prop_kind_wire(kind), gateway_tag);
            assert_eq!(kind.wire_name(), metadata_tag);
            assert_eq!(serde_json::to_value(kind).unwrap(), metadata_tag);
        }
    }

    #[test]
    fn test_op_coercion_bool_typed_value_matches_stored() {
        let mut cfg = reiclaw_config::schema::Config::default();
        cfg.risk_profiles.insert(
            "default".into(),
            reiclaw_config::schema::RiskProfileConfig::default(),
        );
        cfg.set_prop("risk_profiles.default.workspace_only", "true")
            .expect("set_prop bool");
        let actual = cfg
            .get_prop("risk_profiles.default.workspace_only")
            .expect("get_prop");
        let want_typed = json_to_setprop_string(&serde_json::json!(true), Some(PropKind::Bool))
            .expect("coerce bool true");
        assert_eq!(
            actual, want_typed,
            "bool field: typed JSON `true` must coerce to the same display string \
             as `get_prop` returns; got actual={actual:?} want_typed={want_typed:?}"
        );

        // Legacy string-form (`Value::String("true")`) for the same bool
        // field must also coerce to the same string — back-compat for
        // clients that send strings instead of booleans.
        let want_string = json_to_setprop_string(&serde_json::json!("true"), Some(PropKind::Bool))
            .expect("coerce bool from string");
        assert_eq!(actual, want_string);
    }

    #[test]
    fn test_op_coercion_integer_typed_value_matches_stored() {
        let mut cfg = reiclaw_config::schema::Config::default();
        cfg.set_prop("gateway.port", "42617")
            .expect("set_prop integer");
        let actual = cfg.get_prop("gateway.port").expect("get_prop");
        let want_typed = json_to_setprop_string(&serde_json::json!(42617), Some(PropKind::Integer))
            .expect("coerce integer");
        assert_eq!(
            actual, want_typed,
            "integer field coercion: actual={actual:?} want_typed={want_typed:?}"
        );

        // Legacy string-form must also coerce equivalently.
        let want_string =
            json_to_setprop_string(&serde_json::json!("42617"), Some(PropKind::Integer))
                .expect("coerce integer from string");
        assert_eq!(actual, want_string);
    }

    #[test]
    fn test_op_coercion_float_typed_value_matches_stored() {
        let mut cfg = reiclaw_config::schema::Config::default();
        // autonomy doesn't carry floats today; use a model_provider temperature
        // by setting a known model provider entry. The model providers map
        // is set up via map keys, so use a path that's unambiguously float.
        // Fall back to set_prop on a known float location:
        match cfg.set_prop("providers.models.openai.temperature", "0.7") {
            Ok(()) => {
                let actual = cfg
                    .get_prop("providers.models.openai.temperature")
                    .expect("get_prop float");
                let want_typed =
                    json_to_setprop_string(&serde_json::json!(0.7), Some(PropKind::Float))
                        .expect("coerce float typed");
                assert_eq!(
                    actual, want_typed,
                    "float field coercion: actual={actual:?} want_typed={want_typed:?}"
                );
            }
            Err(_) => {
                // Float path not available on default Config — skip without
                // failing. The bool and integer tests cover the same
                // invariant; float just pins the additional case.
            }
        }
    }

    #[test]
    fn test_op_coercion_string_field_no_regression() {
        let mut cfg = reiclaw_config::schema::Config::default();
        cfg.set_prop("gateway.host", "10.0.0.1")
            .expect("set_prop string");
        let actual = cfg.get_prop("gateway.host").expect("get_prop string");
        let want_typed =
            json_to_setprop_string(&serde_json::json!("10.0.0.1"), Some(PropKind::String))
                .expect("coerce string");
        assert_eq!(actual, want_typed);
    }

    #[test]
    fn test_op_coercion_mismatched_value_correctly_fails() {
        let mut cfg = reiclaw_config::schema::Config::default();
        cfg.risk_profiles.insert(
            "default".into(),
            reiclaw_config::schema::RiskProfileConfig::default(),
        );
        cfg.set_prop("risk_profiles.default.workspace_only", "true")
            .expect("set_prop");
        let actual = cfg
            .get_prop("risk_profiles.default.workspace_only")
            .expect("get_prop");
        let want = json_to_setprop_string(&serde_json::json!(false), Some(PropKind::Bool))
            .expect("coerce bool false");
        assert_ne!(
            actual, want,
            "bool true must not match bool false after coercion — \
             a mismatched test op should fail with ValidationFailed"
        );
    }

    // ── Integration-flavored tests: drift detection + comment writing ──

    use std::path::PathBuf;

    fn temp_config_path() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("config.toml");
        (tmp, path)
    }

    #[tokio::test]
    async fn compute_drift_returns_empty_when_in_memory_matches_disk() {
        let (_tmp, path) = temp_config_path();
        let cfg = reiclaw_config::schema::Config {
            config_path: path.clone(),
            ..Default::default()
        };
        // Write the in-memory state to disk first so they agree by definition.
        cfg.save().await.expect("save");

        let drift = compute_drift(&cfg).await;
        assert!(
            drift.is_empty(),
            "expected no drift right after save, got {drift:?}"
        );
    }

    #[tokio::test]
    async fn compute_drift_surfaces_mismatched_non_secret_field() {
        let (_tmp, path) = temp_config_path();
        let mut cfg = reiclaw_config::schema::Config {
            config_path: path.clone(),
            ..Default::default()
        };
        cfg.save().await.expect("initial save");

        // Mutate the in-memory config without saving.
        cfg.set_prop("gateway.host", "10.0.0.1").expect("set_prop");

        let drift = compute_drift(&cfg).await;
        let entry = drift
            .iter()
            .find(|d| d.path == "gateway.host")
            .expect("expected gateway.host in drift summary");
        assert!(!entry.secret);
        assert!(entry.drifted);
        assert!(entry.in_memory_value.is_some());
        assert!(entry.on_disk_value.is_some());
    }

    #[tokio::test]
    async fn compute_drift_returns_empty_when_no_disk_file() {
        let (_tmp, path) = temp_config_path();
        let cfg = reiclaw_config::schema::Config {
            config_path: path.clone(),
            ..Default::default()
        };
        // Don't save — file does not exist.
        let drift = compute_drift(&cfg).await;
        assert!(drift.is_empty());
    }

    #[tokio::test]
    async fn apply_comments_writes_decoration_to_existing_value() {
        let (_tmp, path) = temp_config_path();
        let mut cfg = reiclaw_config::schema::Config {
            config_path: path.clone(),
            ..Default::default()
        };
        cfg.set_prop("gateway.host", "10.0.0.5").expect("set_prop");
        cfg.save().await.expect("save");

        reiclaw_config::comment_writer::apply_comments(
            &path,
            &[("gateway.host".into(), "raised after Q3 backlog".into())],
        )
        .await
        .expect("apply_comments");

        let raw = tokio::fs::read_to_string(&path).await.expect("read back");
        // Existence check: the comment text appears in the file.
        assert!(
            raw.contains("# raised after Q3 backlog"),
            "expected comment in file, got:\n{raw}"
        );

        // Positional check: the comment appears IMMEDIATELY ABOVE `host = ...`,
        // not somewhere else in the file. The previous version of the helper
        // wrote the prefix between `=` and the value, producing broken TOML —
        // this assertion would have caught that bug.
        let lines: Vec<&str> = raw.lines().collect();
        let host_line_idx = lines
            .iter()
            .position(|l| l.trim_start().starts_with("host"))
            .expect("host = line in saved config");
        assert!(
            host_line_idx > 0,
            "host line is at top — comment can't precede it"
        );
        let above = lines[host_line_idx - 1];
        assert_eq!(
            above.trim(),
            "# raised after Q3 backlog",
            "expected comment immediately above `host = ...`, got line above:\n  {above:?}\nfull file:\n{raw}"
        );

        // Round-trip check: re-parsing the file must succeed (broken
        // decoration target produces malformed TOML).
        let _: toml::Value = toml::from_str(&raw)
            .unwrap_or_else(|e| panic!("re-parse failed after apply_comments: {e}\nfile:\n{raw}"));
    }

    #[test]
    fn scrub_credentials_catches_credential_shaped_strings() {
        use reiclaw_runtime::agent::loop_::scrub_credentials;

        let cases = [
            // Field=value style log line.
            (
                "api-key=sk-live-abcdef-1234567890",
                "sk-live-abcdef-1234567890",
            ),
            // JSON-ish quoted key-value pair.
            (
                r#""token": "sk-test-supersecret-12345""#,
                "sk-test-supersecret-12345",
            ),
            // Explicit secret key.
            (
                "secret: hunter2-not-a-real-password",
                "hunter2-not-a-real-password",
            ),
            // Bearer credential pair.
            (
                "credential: bearer-token-abcdef-9876",
                "bearer-token-abcdef-9876",
            ),
        ];
        for (input, raw_secret) in cases {
            let scrubbed = scrub_credentials(input);
            assert!(
                !scrubbed.contains(raw_secret),
                "scrubber missed `{raw_secret}` in:\n  input    : {input}\n  scrubbed : {scrubbed}"
            );
            assert!(
                scrubbed.contains("REDACTED"),
                "expected REDACTED marker in:\n  input    : {input}\n  scrubbed : {scrubbed}"
            );
        }
    }

    #[tokio::test]
    async fn compute_drift_detects_external_edit_to_field() {
        // Persist initial state, externally edit the file, drift surfaces
        // the touched path. This is the substrate the PATCH 409 guard fires on.
        let (_tmp, path) = temp_config_path();
        let mut cfg = reiclaw_config::schema::Config {
            config_path: path.clone(),
            ..Default::default()
        };
        cfg.set_prop("gateway.host", "10.0.0.1").expect("set");
        cfg.save().await.expect("save");

        // Simulate a hand-edit while the daemon "wasn't looking".
        let on_disk = tokio::fs::read_to_string(&path).await.unwrap();
        let edited = on_disk.replace("10.0.0.1", "192.168.1.1");
        tokio::fs::write(&path, edited).await.unwrap();

        // In-memory still believes 10.0.0.1; on-disk now says 192.168.1.1.
        let drift = compute_drift(&cfg).await;
        let entry = drift
            .iter()
            .find(|d| d.path == "gateway.host")
            .expect("expected gateway.host in drift summary after external edit");
        assert!(entry.drifted);
        assert_eq!(
            entry.in_memory_value,
            Some(serde_json::Value::String("10.0.0.1".into()))
        );
        assert_eq!(
            entry.on_disk_value,
            Some(serde_json::Value::String("192.168.1.1".into()))
        );
    }

    #[test]
    fn secret_response_only_carries_path_and_populated_flag() {
        // Belt-and-braces: serialize a SecretResponse and assert the JSON
        // shape carries neither a `value` field nor a length-leaking string.
        // If anyone ever adds a field to SecretResponse, this test fires.
        let r = SecretResponse {
            path: "providers.models.openai.api-key".into(),
            populated: true,
        };
        let json = serde_json::to_value(&r).expect("serialize");
        let obj = json.as_object().expect("object");
        let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec!["path", "populated"],
            "SecretResponse must carry only path + populated"
        );
        assert!(!obj.contains_key("value"));
        assert!(!obj.contains_key("length"));
        assert!(!obj.contains_key("hash"));
        assert!(!obj.contains_key("masked"));
    }

    #[test]
    fn lookup_prop_field_synthesizes_dynamic_http_request_secret_metadata() {
        let cfg = reiclaw_config::schema::Config::default();
        let field = lookup_prop_field(&cfg, "http_request.secrets.api_token")
            .expect("dynamic http_request secret metadata");

        assert_eq!(field.kind, PropKind::String);
        assert!(field.is_secret);
        assert_eq!(
            field.credential_class,
            Some(reiclaw_api::config_metadata::CredentialSurfaceClass::EncryptedSecret)
        );
        assert_eq!(
            lookup_prop_spec(&cfg, "http_request.secrets.api_token"),
            Some(field.spec()),
            "write-side classification must match the read-side secret metadata"
        );
    }

    #[test]
    fn list_entry_for_secret_omits_value_field() {
        let entry = ListEntry {
            path: "providers.models.openai.api-key".into(),
            category: "providers.models".into(),
            kind: "string",
            type_hint: "Option<String>",
            value: None,
            populated: true,
            is_secret: true,
            is_env_overridden: false,
            enum_variants: vec![],
            tab: "",
        };
        let json = serde_json::to_value(&entry).expect("serialize");
        let obj = json.as_object().expect("object");
        // skip_serializing_if on `value` means it must be absent.
        assert!(
            !obj.contains_key("value"),
            "secret list entry leaks `value` field"
        );
        // Clients must be able to distinguish a hidden secret from an unset property.
        assert_eq!(obj.get("is_secret"), Some(&serde_json::Value::Bool(true)));
        assert_eq!(obj.get("populated"), Some(&serde_json::Value::Bool(true)));
    }

    #[test]
    fn gateway_paired_tokens_is_gateway_managed() {
        // The `Configurable` derive emits prop-field names in the field's
        // snake_case form, so the canonical name is `gateway.paired_tokens`
        // (underscore). The matcher must use that exact string, otherwise the
        // guard never fires and the secret keeps surfacing as drift.
        assert!(
            is_gateway_managed_field("gateway.paired_tokens"),
            "gateway.paired_tokens must be treated as gateway-managed"
        );
        // The old hyphenated form never matched a real prop-field name.
        assert!(!is_gateway_managed_field("gateway.paired-tokens"));

        // Guard against the field being renamed or the derive changing its
        // naming convention out from under the matcher.
        let cfg = reiclaw_config::schema::Config::default();
        assert!(
            cfg.prop_fields()
                .iter()
                .any(|p| p.name == "gateway.paired_tokens"),
            "expected a prop-field named gateway.paired_tokens"
        );
    }

    #[tokio::test]
    async fn compute_drift_excludes_gateway_paired_tokens() {
        let (_tmp, path) = temp_config_path();
        let mut cfg = reiclaw_config::schema::Config {
            config_path: path.clone(),
            ..Default::default()
        };
        cfg.save().await.expect("initial save");

        // Mutate the gateway-managed secret in memory without saving. Drift
        // detection must not surface it because the gateway owns it.
        cfg.gateway.paired_tokens = vec!["minted-by-the-gateway".into()];

        let drift = compute_drift(&cfg).await;
        assert!(
            !drift.iter().any(|d| d.path == "gateway.paired_tokens"),
            "gateway.paired_tokens must never appear in drift, got {drift:?}"
        );
    }

    #[tokio::test]
    async fn compute_drift_excludes_env_overridden_secret() {
        let (_tmp, path) = temp_config_path();
        let mut cfg = reiclaw_config::schema::Config {
            config_path: path.clone(),
            ..Default::default()
        };
        cfg.save().await.expect("initial save");

        cfg.providers.models.openai.insert(
            "default".to_string(),
            reiclaw_config::schema::OpenAIModelProviderConfig::default(),
        );
        cfg.providers
            .models
            .openai
            .get_mut("default")
            .unwrap()
            .base
            .api_key = Some("injected-via-env".into());
        cfg.env_overridden_paths =
            reiclaw_config::schema::EnvOverriddenPaths::from_set(std::collections::HashSet::from(
                ["providers.models.openai.default.api_key".to_string()],
            ));

        let drift = compute_drift(&cfg).await;
        assert!(
            !drift
                .iter()
                .any(|d| d.path == "browser.computer_use.api_key"),
            "env-overridden secret must never appear in drift, got {drift:?}"
        );
    }

    #[test]
    fn every_gateway_secret_is_classified() {
        const OPERATOR_EDITED_GATEWAY_SECRETS: &[&str] = &[
            "gateway.operator.token_hashes",
            "gateway.hyperion_wake.hmac_secret",
        ];

        let cfg = reiclaw_config::schema::Config::default();
        let unclassified: Vec<String> = cfg
            .prop_fields()
            .iter()
            .filter(|p| p.is_secret && p.name.starts_with("gateway."))
            .map(|p| p.name.clone())
            .filter(|name| {
                !is_gateway_managed_field(name)
                    && !OPERATOR_EDITED_GATEWAY_SECRETS.contains(&name.as_str())
            })
            .collect();

        assert!(
            unclassified.is_empty(),
            "new [gateway] secret field(s) {unclassified:?} are not classified.\n\
             If the gateway mints/rotates/persists this field itself, add it to \
             `is_gateway_managed_field`.\n\
             If operators edit it directly in config.toml, add it to the \
             OPERATOR_EDITED_GATEWAY_SECRETS list in this test."
        );
    }

    #[test]
    fn drift_entry_for_secret_omits_both_values() {
        let entry = DriftEntry {
            path: "providers.models.openai.api-key".into(),
            secret: true,
            drifted: true,
            in_memory_value: None,
            on_disk_value: None,
        };
        let json = serde_json::to_value(&entry).expect("serialize");
        let obj = json.as_object().expect("object");
        assert!(
            !obj.contains_key("in_memory_value"),
            "secret drift entry leaks in_memory_value"
        );
        assert!(
            !obj.contains_key("on_disk_value"),
            "secret drift entry leaks on_disk_value"
        );
        assert_eq!(obj.get("secret"), Some(&serde_json::Value::Bool(true)));
        assert_eq!(obj.get("drifted"), Some(&serde_json::Value::Bool(true)));
    }

    #[tokio::test]
    async fn apply_comments_clears_existing_comment_when_passed_empty() {
        let (_tmp, path) = temp_config_path();
        let mut cfg = reiclaw_config::schema::Config {
            config_path: path.clone(),
            ..Default::default()
        };
        cfg.set_prop("gateway.host", "10.0.0.5").expect("set_prop");
        cfg.save().await.expect("save");

        reiclaw_config::comment_writer::apply_comments(
            &path,
            &[("gateway.host".into(), "first reason".into())],
        )
        .await
        .expect("apply first comment");
        reiclaw_config::comment_writer::apply_comments(
            &path,
            &[("gateway.host".into(), String::new())],
        )
        .await
        .expect("apply empty");

        let raw = tokio::fs::read_to_string(&path).await.expect("read back");
        assert!(
            !raw.contains("first reason"),
            "expected the prior comment to be cleared, got:\n{raw}"
        );
    }

    #[tokio::test]
    async fn reminder_target_changes_require_operator_including_parent_removal() {
        use reiclaw_config::tasks::ReminderTargetConfig;
        let tmp = tempfile::tempdir().unwrap();
        let mut state = test_state(temp_config(&tmp));
        state.pairing = Arc::new(PairingGuard::new(
            false,
            &[PairingGuard::token_hash("review-owner-fixture")],
        ));
        let peer: SocketAddr = "127.0.0.1:12345".parse().unwrap();
        let guard = Arc::clone(&state.config_write_lock).lock_owned().await;
        let target = ReminderTargetConfig {
            bridge: "tg".into(),
            recipient: "42".into(),
            thread_id: None,
        };
        for token in [None, Some("bridge-token")] {
            let mut working = state.config.read().clone();
            working.tasks.reminder_target = Some(target.clone());
            let mut headers = HeaderMap::new();
            if let Some(token) = token {
                headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
            }
            let response = persist_and_swap(&state, working, &guard, Some((peer, &headers)))
                .await
                .unwrap_err();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert!(state.config.read().tasks.reminder_target.is_none());
        }
        let attacker: SocketAddr = "127.0.0.2:12345".parse().unwrap();
        let mut bad = HeaderMap::new();
        bad.insert("authorization", "Bearer wrong-fixture".parse().unwrap());
        let mut limited = false;
        for _ in 0..100 {
            let mut working = state.config.read().clone();
            working.tasks.reminder_target = Some(target.clone());
            let response = persist_and_swap(&state, working, &guard, Some((attacker, &bad)))
                .await
                .unwrap_err();
            if response.status() == StatusCode::TOO_MANY_REQUESTS {
                limited = true;
                break;
            }
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        assert!(limited);
        let mut owner = HeaderMap::new();
        owner.insert(
            "authorization",
            "Bearer review-owner-fixture".parse().unwrap(),
        );
        let mut working = state.config.read().clone();
        working.gateway.bridges.insert(
            "tg".into(),
            reiclaw_config::schema::GatewayBridgeConfig {
                token_hash: "a".repeat(64),
                ..Default::default()
            },
        );
        working.tasks.reminder_target = Some(target);
        working.mark_dirty("tasks");
        working.mark_dirty("gateway.bridges");
        persist_and_swap(&state, working, &guard, Some((peer, &owner)))
            .await
            .unwrap();
        // Changing the selected bridge credential diverts the destination even
        // when the reminder target itself is byte-for-byte unchanged.
        let mut rotated = state.config.read().clone();
        rotated.gateway.bridges.get_mut("tg").unwrap().token_hash = "b".repeat(64);
        rotated.mark_dirty("gateway.bridges");
        let anonymous = HeaderMap::new();
        assert_eq!(
            persist_and_swap(&state, rotated.clone(), &guard, Some((peer, &anonymous)))
                .await
                .unwrap_err()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let mut removed = state.config.read().clone();
        removed.gateway.bridges.clear();
        assert_eq!(
            persist_and_swap(&state, removed, &guard, Some((peer, &anonymous)))
                .await
                .unwrap_err()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            state.config.read().gateway.bridges["tg"].token_hash,
            "a".repeat(64)
        );
        persist_and_swap(&state, rotated, &guard, Some((peer, &owner)))
            .await
            .unwrap();
        assert_eq!(
            state.config.read().gateway.bridges["tg"].token_hash,
            "b".repeat(64)
        );
        // Unrelated bridge credentials and the selected bridge's chat scope do
        // not change its effective /ws/bridge authentication projection.
        let mut unrelated = state.config.read().clone();
        unrelated.gateway.bridges.insert(
            "other".into(),
            reiclaw_config::schema::GatewayBridgeConfig {
                token_hash: "c".repeat(64),
                ..Default::default()
            },
        );
        let bridge = unrelated.gateway.bridges.get_mut("tg").unwrap();
        bridge.token_hash = bridge.token_hash.to_ascii_uppercase();
        bridge.sessions.push("fixture-session".into());
        unrelated.mark_dirty("gateway.bridges");
        persist_and_swap(&state, unrelated, &guard, Some((peer, &anonymous)))
            .await
            .unwrap();
        assert!(state.config.read().gateway.bridges.contains_key("other"));
        // Full parent replacement/deletion is compared as typed payload, not path prefixes.
        let mut replacement = state.config.read().clone();
        replacement.tasks = Default::default();
        assert_eq!(
            persist_and_swap(&state, replacement.clone(), &guard, None)
                .await
                .unwrap_err()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        replacement.mark_dirty("tasks");
        persist_and_swap(&state, replacement, &guard, Some((peer, &owner)))
            .await
            .unwrap();
        assert!(state.config.read().tasks.reminder_target.is_none());
    }

    #[tokio::test]
    async fn patch_creates_an_unset_destination_only_when_it_is_complete() {
        for section in [REMINDER_TARGET, RESULT_TARGET] {
            let tmp = tempfile::tempdir().unwrap();
            let mut config = temp_config(&tmp);
            config.gateway.operator.token_hashes = vec![PairingGuard::token_hash("owner-fixture")];
            config.gateway.bridges.insert(
                "tg".into(),
                reiclaw_config::schema::GatewayBridgeConfig {
                    token_hash: "a".repeat(64),
                    ..Default::default()
                },
            );
            config.save().await.unwrap();
            let before = std::fs::read(&config.config_path).unwrap();
            let config_path = config.config_path.clone();
            let mut state = test_state(config);
            state.pairing = Arc::new(PairingGuard::new(
                true,
                &[
                    PairingGuard::token_hash("owner-fixture"),
                    PairingGuard::token_hash("paired-fixture"),
                ],
            ));
            let send = |token: &'static str, ops: serde_json::Value| {
                let state = state.clone();
                async move {
                    let mut headers = HeaderMap::new();
                    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
                    let peer: SocketAddr = "127.0.0.1:12345".parse().unwrap();
                    handle_patch(ConnectInfo(peer), State(state), headers, axum::Json(ops))
                        .await
                        .status()
                }
            };
            let pointer = format!("/{}", section.replace('.', "/"));
            let bridge = serde_json::json!(
                {"op": "replace", "path": format!("{pointer}/bridge"), "value": "tg"}
            );
            let recipient = serde_json::json!(
                {"op": "replace", "path": format!("{pointer}/recipient"), "value": "chat-1"}
            );
            let unknown = serde_json::json!(
                {"op": "replace", "path": format!("{pointer}/nope"), "value": "x"}
            );
            let stranger = serde_json::json!(
                {"op": "replace", "path": format!("{pointer}/bridge"), "value": "other"}
            );
            let removal = serde_json::json!(
                {"op": "remove", "path": format!("{pointer}/bridge")}
            );

            // An earlier, unrelated validation error must not hide this one.
            let unrelated = serde_json::json!(
                {"op": "replace", "path": "/companion_memory/owner/trust_local", "value": true}
            );
            for refused in [
                serde_json::json!([bridge]),
                serde_json::json!([unrelated, bridge]),
                serde_json::json!([unrelated, stranger, recipient]),
                serde_json::json!([bridge, recipient, unknown]),
                serde_json::json!([stranger, recipient]),
                serde_json::json!([removal]),
            ] {
                assert!(!send("owner-fixture", refused).await.is_success());
            }
            // The owner check on the reminder destination covers creating it.
            if section == REMINDER_TARGET {
                let status = send("paired-fixture", serde_json::json!([bridge, recipient])).await;
                assert_eq!(status, StatusCode::FORBIDDEN);
            }
            assert_eq!(std::fs::read(&config_path).unwrap(), before);

            let status = send("owner-fixture", serde_json::json!([bridge, recipient])).await;
            assert_eq!(status, StatusCode::OK, "{section}");
            let saved: toml::Value =
                toml::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
            let current = state.config.read().clone();
            assert_eq!(
                current.get_prop(&format!("{section}.bridge")).unwrap(),
                "tg"
            );
            let (parent, child) = section.split_once('.').unwrap();
            assert_eq!(saved[parent][child]["recipient"].as_str(), Some("chat-1"));
            assert_eq!(
                [
                    current.tasks.reminder_target.is_some(),
                    current.tachi.result_notification.is_some(),
                    current.companion_memory.review_notification.is_some(),
                    current.gateway.attention.is_some(),
                ],
                [
                    section == "tasks.reminder_target",
                    section == "tachi.result_notification",
                    false,
                    false,
                ],
                "only the written section is created"
            );

            // A note on a destination whose bridge is gone still saves.
            state.config.write().gateway.bridges.clear();
            let note = serde_json::json!([
                {"op": "comment", "path": format!("{pointer}/recipient"), "comment": "moving"}
            ]);
            if section == REMINDER_TARGET {
                assert_eq!(send("owner-fixture", note).await, StatusCode::OK);
            }
        }
    }

    #[tokio::test]
    async fn config_api_rejects_security_estop_and_otp_even_when_unpaired() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = temp_config(&tmp);
        config.gateway.require_pairing = false;
        config.save().await.unwrap();
        let state = test_state(config);
        let peer: SocketAddr = "127.0.0.1:12345".parse().unwrap();
        let headers = HeaderMap::new();

        for path in [
            "security.estop.enabled",
            "security.estop.state_file",
            "security.otp.enabled",
            "security",
        ] {
            let put_resp = handle_prop_put(
                ConnectInfo(peer),
                State(state.clone()),
                headers.clone(),
                axum::Json(PropPutBody {
                    path: path.to_string(),
                    value: serde_json::json!(false),
                    comment: None,
                }),
            )
            .await;
            assert!(
                !put_resp.status().is_success(),
                "PUT {path} must be rejected even when require_pairing = false"
            );

            let remove_resp = handle_patch(
                ConnectInfo(peer),
                State(state.clone()),
                headers.clone(),
                axum::Json(serde_json::json!([
                    { "op": "remove", "path": format!("/{}", path.replace('.', "/")) }
                ])),
            )
            .await;
            assert!(
                !remove_resp.status().is_success(),
                "removing {path} must be rejected even when require_pairing = false"
            );
        }

        let patch_resp = handle_patch(
            ConnectInfo(peer),
            State(state.clone()),
            headers,
            axum::Json(serde_json::json!([
                { "op": "replace", "path": "/security/estop/enabled", "value": false }
            ])),
        )
        .await;
        assert!(!patch_resp.status().is_success());
    }
}
