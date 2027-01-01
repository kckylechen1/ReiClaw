//! Operational changes only. The dispatcher applies the named tool approval
//! rules. The tool checks the actual action against the execution policy.
mod snapshots;

use crate::security::{LeakDetector, LeakResult, SecurityPolicy};
use async_trait::async_trait;
use parking_lot::RwLock;
use reiclaw_api::policy::ToolOperation;
use reiclaw_api::tool::{Tool, ToolResult};
use reiclaw_config::api_error::ConfigApiError;
use reiclaw_config::composition::Composition;
use reiclaw_config::current::parse_current;
use reiclaw_config::helpers::resolve_field_path;
use reiclaw_config::schema::Config;
use reiclaw_config::traits::{MASKED_SECRET, PropFieldSpec, PropKind, UNSET_DISPLAY};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::Arc;

const PROTECTED: &str = "protected_surface";
const INVALID: &str = "invalid_arguments";
const DENIED: &str = "policy_denied";
const IO_ERROR: &str = "config_io_error";
const RESTART: &str = "restart_required";
const MAX_CHANGES: usize = 16;
const HARNESS: &str = "tachi.harnesses.";
type Result<T> = std::result::Result<T, &'static str>;

// Registries are per agent. Hold across the entire read / validate / publish
// transaction, including latest-snapshot selection and rotation.
static WRITER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    path: String,
    value: String,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    #[serde(alias = "list")]
    Inspect {
        prefix: Option<String>,
    },
    Preview {
        changes: Vec<Change>,
    },
    Apply {
        changes: Vec<Change>,
    },
    Snapshots {},
    Rollback {
        snapshot_id: Option<String>,
    },
}

impl Request {
    fn operation(&self) -> ToolOperation {
        match self {
            Self::Apply { .. } | Self::Rollback { .. } => ToolOperation::Act,
            Self::Inspect { .. } | Self::Preview { .. } | Self::Snapshots {} => ToolOperation::Read,
        }
    }
}

pub struct ConfigManageTool {
    root: Arc<Config>,
    live: Option<Arc<RwLock<Config>>>,
    security: Arc<SecurityPolicy>,
    agent: String,
}

fn sensitive(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    value.contains(MASKED_SECRET)
        || [
            "enc2:",
            "enc:",
            "vault:",
            "op://",
            "****",
            "sk-",
            "ghp_",
            "github_pat_",
            "bearer ",
            "-----begin ",
            "token=",
            "key=",
            "password=",
            "signature=",
        ]
        .iter()
        .any(|part| lower.contains(part))
        || (lower.contains("://") && lower.contains('@'))
        || !matches!(LeakDetector::new().scan(value), LeakResult::Clean)
}

fn credential(path: &str) -> bool {
    Config::prop_is_secret(path)
        || path.split('.').any(|key| {
            let key = key.to_ascii_lowercase().replace('-', "_");
            [
                "api_key",
                "apikey",
                "password",
                "passphrase",
                "secret",
                "credential",
                "oauth",
                "authorization",
                "private_key",
                "headers",
                "cookie",
            ]
            .iter()
            .any(|s| key.contains(s))
                || key == "token"
                || key.ends_with("_token")
        })
}

fn classified(spec: &PropFieldSpec) -> bool {
    spec.is_secret
        || spec.derived_from_secret
        || spec.credential_class.is_some()
        || matches!(spec.kind, PropKind::Object | PropKind::ObjectArray)
        || credential(&spec.name)
}

// A positive list keeps new policy fields closed, including indirect grants
// through cards, script execution, bundle directories and memory policy.
fn operational(path: &str) -> bool {
    if credential(path) || sensitive(path) {
        return false;
    }
    let parts: Vec<_> = path.split('.').collect();
    match parts.as_slice() {
        [
            "agents",
            _,
            "model_provider" | "summary_provider" | "classifier_provider" | "persona",
        ]
        | [
            "personas",
            _,
            "warmth" | "directness" | "explanation_density" | "challenge" | "humor",
        ]
        | ["skills", "prompt_injection_mode"]
        | [
            "tasks",
            "reminder_target",
            "bridge" | "recipient" | "thread_id",
        ]
        | ["tachi", "poll_secs"]
        | ["pacing", _]
        | [
            "cost",
            "enabled" | "daily_limit_usd" | "monthly_limit_usd" | "warn_at_percent"
            | "track_per_agent",
        ]
        | ["cost", "rates", ..]
        | [
            "memory",
            "auto_save"
            | "hygiene_enabled"
            | "consolidation_extract_facts"
            | "embedding_dimensions"
            | "embedding_cache_size"
            | "vector_weight"
            | "keyword_weight"
            | "search_mode"
            | "min_relevance_score"
            | "chunk_max_tokens"
            | "response_cache_enabled"
            | "response_cache_ttl_minutes"
            | "response_cache_max_entries"
            | "response_cache_hot_entries"
            | "retrieval_stages"
            | "candidate_multiplier"
            | "rerank_enabled"
            | "rerank_threshold"
            | "rerank_strategy"
            | "mmr_lambda"
            | "importance_weight"
            | "recency_weight"
            | "fts_early_return_score"
            | "conflict_threshold"
            | "dedup_jaccard_threshold",
        ] => true,
        ["tachi", "harnesses", name] => {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        }
        _ => false,
    }
}

fn fields(config: &Config) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    for field in config.prop_fields() {
        if sensitive(&field.name) || field.name == "tachi.harnesses" {
            continue;
        }
        let masked = classified(&field.spec())
            || sensitive(&field.display_value)
            || field.name.starts_with("mcp.servers.")
            || field.name.starts_with("hooks.");
        fields.insert(
            field.name,
            if masked {
                MASKED_SECRET.into()
            } else {
                field.display_value
            },
        );
    }
    for (name, value) in &config.tachi.harnesses {
        let path = format!("{HARNESS}{name}");
        if operational(&path) {
            fields.insert(
                path,
                if sensitive(value) {
                    MASKED_SECRET.into()
                } else {
                    value.clone()
                },
            );
        }
    }
    fields
}

fn inspect(live: &Config, disk: Option<&Config>, prefix: &str) -> Value {
    let effective = fields(live);
    let stored = disk.map(fields);
    let paths: BTreeSet<_> = effective
        .keys()
        .chain(stored.iter().flat_map(|m| m.keys()))
        .collect();
    let mut drift = false;
    let mut rows = Vec::new();
    for path in paths {
        if !prefix.is_empty()
            && path != prefix
            && !path
                .strip_prefix(prefix)
                .is_some_and(|s| s.starts_with('.'))
        {
            continue;
        }
        let value = effective.get(path);
        let on_disk = stored.as_ref().and_then(|m| m.get(path));
        // A display mask cannot prove two secrets equal. Do not provide a
        // secret comparison oracle or report ciphertext as plaintext drift.
        let changed = stored.as_ref().and_then(|_| {
            (![value, on_disk]
                .into_iter()
                .flatten()
                .any(|v| v == MASKED_SECRET))
            .then_some(value != on_disk)
        });
        drift |= changed == Some(true);
        rows.push(json!({"path":path,"value":value,"on_disk":on_disk,"drift":changed}));
    }
    json!({"exists":disk.is_some(),"drift":disk.map(|_| drift),"drift_scope":"unmasked","fields":rows})
}

fn check_changes(changes: &[Change]) -> Result<()> {
    if !(1..=MAX_CHANGES).contains(&changes.len()) {
        return Err(INVALID);
    }
    for change in changes {
        let path = &change.path;
        let normalized = path
            .rsplit_once('.')
            .map(|(base, key)| format!("{base}.{}", key.replace('-', "_")));
        if !(operational(path) || normalized.is_some_and(|p| operational(&p)))
            || sensitive(&change.value)
        {
            return Err(PROTECTED);
        }
    }
    Ok(())
}

fn set_changes(config: &mut Config, changes: Vec<Change>) -> Result<BTreeMap<String, String>> {
    let mut previous = BTreeMap::new();
    for change in &changes {
        let raw = &change.path;
        // Only tone dials may create a named entry. Never create an agent.
        if raw.starts_with("personas.") && config.ensure_map_key_for_path(raw) {
            return Err(INVALID);
        }
        if raw.starts_with("tasks.reminder_target.") {
            config
                .tasks
                .reminder_target
                .get_or_insert_with(Default::default);
        }
    }
    let schema = config.prop_schema();
    let known = schema.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
    for change in changes {
        let path = resolve_field_path(&known, &change.path);
        if previous.contains_key(&path) {
            return Err(INVALID);
        }
        if !operational(&path) {
            return Err(PROTECTED);
        }
        // The schema stores harnesses as a plain string map, without
        // per-entry prop setters. Track the leaf so siblings stay untouched.
        let old = if let Some(name) = path.strip_prefix(HARNESS) {
            if change.value.trim().is_empty() {
                return Err("invalid_value");
            }
            config.mark_dirty(&path);
            config
                .tachi
                .harnesses
                .insert(name.into(), change.value)
                .unwrap_or_else(|| UNSET_DISPLAY.into())
        } else {
            let spec = schema
                .iter()
                .find(|s| s.name == path)
                .ok_or("unknown_path")?;
            if classified(spec) {
                return Err(PROTECTED);
            }
            let old = config.get_prop(&path).map_err(|_| "unknown_path")?;
            config
                .set_prop_persistent(&path, &change.value)
                .map_err(|_| "invalid_value")?;
            old
        };
        if sensitive(&old) {
            return Err(PROTECTED);
        }
        previous.insert(path, old);
    }
    Ok(previous)
}

fn validate(config: &Config) -> Result<()> {
    config
        .validate()
        .map_err(|e| ConfigApiError::from_validation(e).code.as_str())?;
    if let Some(target) = &config.tasks.reminder_target {
        target.validate().map_err(|_| "invalid_target")?;
        if !config.gateway.bridges.contains_key(&target.bridge) {
            return Err("dangling_reference");
        }
    }
    Ok(())
}

fn warnings(config: &Config) -> Vec<String> {
    config
        .collect_warnings()
        .into_iter()
        .map(|w| w.code)
        .collect()
}

fn proposed_value(config: &Config, path: &str) -> Result<String> {
    let value = if let Some(name) = path.strip_prefix(HARNESS) {
        config.tachi.harnesses.get(name).cloned()
    } else {
        config.get_prop(path).ok()
    }
    .ok_or("unknown_path")?;
    if sensitive(&value) {
        return Err(PROTECTED);
    }
    Ok(value)
}

// Compare the original TOML trees, before defaults, unknown fields or secret
// masking can erase a difference. A snapshot's metadata is never authority.
fn changed_paths(before: &str, after: &str) -> Result<Vec<String>> {
    fn visit(
        base: &str,
        left: &toml::Table,
        right: &toml::Table,
        paths: &mut Vec<String>,
    ) -> Result<()> {
        for key in left.keys().chain(right.keys()).collect::<BTreeSet<_>>() {
            let (a, b) = (left.get(key), right.get(key));
            if a == b {
                continue;
            }
            let path = if base.is_empty() {
                key.clone()
            } else {
                format!("{base}.{key}")
            };
            if (key.contains('.') && !base.starts_with("cost.rates."))
                || (base == "agents" && (a.is_none() || b.is_none()))
            {
                return Err(PROTECTED);
            }
            if a.is_some_and(toml::Value::is_table) || b.is_some_and(toml::Value::is_table) {
                let empty = toml::Table::new();
                let before = paths.len();
                visit(
                    &path,
                    a.and_then(toml::Value::as_table).unwrap_or(&empty),
                    b.and_then(toml::Value::as_table).unwrap_or(&empty),
                    paths,
                )?;
                if before == paths.len() {
                    return Err(PROTECTED);
                }
            } else {
                if !operational(&path)
                    || [a, b]
                        .into_iter()
                        .flatten()
                        .any(|v| sensitive(&v.to_string()))
                {
                    return Err(PROTECTED);
                }
                paths.push(path);
            }
        }
        Ok(())
    }
    let mut paths = Vec::new();
    visit(
        "",
        &toml::from_str(before).map_err(|_| "invalid_config")?,
        &toml::from_str(after).map_err(|_| "invalid_snapshot")?,
        &mut paths,
    )?;
    Ok(paths)
}

fn activation(live: Option<&Config>, path: &str) -> &'static str {
    // Only advertise settings the running turn loop re-reads.
    if matches!(
        path,
        "pacing.step_timeout_secs"
            | "pacing.loop_detection_min_elapsed_secs"
            | "pacing.loop_detection_enabled"
            | "pacing.loop_detection_window_size"
            | "pacing.loop_detection_max_repeats"
            | "pacing.loop_ignore_tools"
    ) && live.is_some_and(|c| !c.prop_is_env_overridden(path))
    {
        "live"
    } else {
        RESTART
    }
}

impl ConfigManageTool {
    pub(super) const NAME: &'static str = "config_manage";

    pub(super) fn for_install(
        root: Arc<Config>,
        live: Option<Arc<RwLock<Config>>>,
        security: Arc<SecurityPolicy>,
        agent: &str,
    ) -> Option<Self> {
        let path = &root.config_path;
        // Default config objects point at the owner's home even in tests.
        let explicit = match &root.loaded_from {
            Some(source) => source == path,
            None => *path != Config::default().config_path,
        };
        (explicit
            && path.is_absolute()
            && root.data_dir.is_absolute()
            && path.file_name()? == "config.toml"
            && path.symlink_metadata().ok()?.is_file()
            && security.is_tool_allowed(Self::NAME)
            && Composition::effective(root.composition) == Composition::Full
            && root.affect_mode_for_agent(agent) != reiclaw_api::affect::AffectMode::Intimate)
            .then(|| Self {
                root,
                live,
                security,
                agent: agent.into(),
            })
    }

    fn check_binding(&self, current: &Config) -> Result<()> {
        // A retained registry cannot keep using an old approval decision
        // after a profile/card change or a switch to another install.
        let policy = |cfg: &Config| {
            serde_json::to_value((
                cfg.risk_profile_for_agent(&self.agent),
                cfg.runtime_profile_for_agent(&self.agent),
                cfg.card_for_agent(&self.agent),
                cfg.agent(&self.agent).map(|a| a.enabled),
            ))
            .map_err(|_| DENIED)
        };
        if current.config_path != self.root.config_path
            || current.data_dir != self.root.data_dir
            || Composition::effective(current.composition) != Composition::Full
            || current.affect_mode_for_agent(&self.agent)
                == reiclaw_api::affect::AffectMode::Intimate
            || policy(current)? != policy(&self.root)?
        {
            return Err(DENIED);
        }
        Ok(())
    }

    async fn dispatch(&self, request: Request) -> Result<Value> {
        if crate::agent::turn::execution::current_turn_device_bound()
            || !self.security.is_tool_allowed(Self::NAME)
        {
            return Err(DENIED);
        }
        let operation = request.operation();
        if let Request::Apply { changes } | Request::Preview { changes } = &request {
            check_changes(changes)?;
        }
        self.security
            .enforce_tool_operation(operation, Self::NAME)
            .map_err(|_| DENIED)?;
        let _guard = WRITER.lock().await;
        if let Some(live) = &self.live {
            self.check_binding(&live.read())?;
        }
        if matches!(request, Request::Snapshots {}) {
            return snapshots::list(&self.root.data_dir);
        }
        let file = &self.root.config_path;
        let exists = match file.symlink_metadata() {
            Ok(m) if m.is_file() => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            _ => return Err(IO_ERROR),
        };
        let original = exists
            .then(|| fs::read_to_string(file))
            .transpose()
            .map_err(|_| IO_ERROR)?;
        let disk = original
            .as_deref()
            .map(parse_current)
            .transpose()
            .map_err(|_| "invalid_config")?;
        if let Request::Inspect { prefix } = request {
            let current = self.live.as_ref().map(|live| live.read().clone());
            return Ok(inspect(
                current.as_ref().unwrap_or(&self.root),
                disk.as_ref(),
                prefix.as_deref().unwrap_or("").trim_end_matches('.'),
            ));
        }
        let original = original.ok_or("missing_config")?;
        let mut candidate = disk.ok_or("missing_config")?;
        let (replacement, paths) = match request {
            Request::Rollback { snapshot_id } => {
                let restored = snapshots::load(&self.root.data_dir, snapshot_id.as_deref())?;
                let paths = changed_paths(&original, &restored)?;
                let restored_config = parse_current(&restored).map_err(|_| "invalid_snapshot")?;
                let schema = candidate
                    .prop_schema()
                    .into_iter()
                    .chain(restored_config.prop_schema())
                    .collect::<Vec<_>>();
                for path in &paths {
                    if !path.starts_with(HARNESS)
                        && !schema.iter().any(|s| s.name == *path && !classified(s))
                    {
                        return Err(PROTECTED);
                    }
                }
                candidate = restored_config;
                validate(&candidate)?;
                (restored, paths)
            }
            Request::Preview { changes } | Request::Apply { changes } => {
                let previous = set_changes(&mut candidate, changes)?;
                let validation = validate(&candidate);
                let proposed = previous
                    .keys()
                    .map(|path| Ok((path, proposed_value(&candidate, path)?)))
                    .collect::<Result<BTreeMap<_, _>>>()?;
                if operation == ToolOperation::Read {
                    let live = self.live.as_ref().map(|l| l.read());
                    let changes = previous
                        .iter()
                        .map(|(path, old)| {
                            json!({"path":path,"previous":old,"proposed":proposed.get(path),
                            "activation":activation(live.as_deref(),path)})
                        })
                        .collect::<Vec<_>>();
                    let errors = validation.err().into_iter().collect::<Vec<_>>();
                    return Ok(json!({"valid":errors.is_empty(),"changes":changes,
                        "code":errors.first(),"errors":errors,"warnings":warnings(&candidate)}));
                }
                validation?;
                let rendered = snapshots::render(&mut candidate, &original, file).await?;
                let persisted = parse_current(&rendered).map_err(|_| "persistence_failed")?;
                validate(&persisted)?;
                if changed_paths(&original, &rendered)?
                    .iter()
                    .any(|p| !previous.contains_key(p))
                    || proposed
                        .iter()
                        .any(|(path, value)| proposed_value(&persisted, path).as_ref() != Ok(value))
                {
                    return Err("persistence_failed");
                }
                (rendered, previous.into_keys().collect())
            }
            _ => return Err(INVALID),
        };
        let warnings = warnings(&candidate);
        let mut live = self.live.as_ref().map(|l| l.write());
        if let Some(current) = live.as_deref() {
            self.check_binding(current)?;
        }
        let snapshot = snapshots::publish(&self.root, &original, &replacement, &paths)?;
        let mut overall = "live";
        for path in &paths {
            let Some(current) = live
                .as_deref_mut()
                .filter(|c| activation(Some(c), path) == "live")
            else {
                overall = RESTART;
                continue;
            };
            if candidate
                .get_prop(path)
                .and_then(|v| current.set_prop(path, &v))
                .is_err()
            {
                overall = RESTART;
            }
        }
        Ok(json!({"snapshot_id":snapshot,"applied":paths,"activation":overall,"warnings":warnings}))
    }
}

#[async_trait]
impl Tool for ConfigManageTool {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn operation(&self) -> Option<ToolOperation> {
        // Static capability checks must never grant a mixed tool as read-only.
        Some(ToolOperation::Act)
    }

    fn description(&self) -> &str {
        "Inspect config by prefix, preview or apply operational changes, list snapshots or roll back. Never supply credentials. No daemon restart."
    }

    fn parameters_schema(&self) -> Value {
        json!({"type":"object","additionalProperties":false,"required":["action"],"properties":{
            "action":{"type":"string","enum":["list","inspect","preview","apply","snapshots","rollback"]},
            "prefix":{"type":"string"},"snapshot_id":{"type":"string"},
            "changes":{"type":"array","minItems":1,"maxItems":MAX_CHANGES,"items":{
                "type":"object","required":["path","value"],"additionalProperties":false,
                "properties":{"path":{"type":"string"},"value":{"type":"string"}}
            }}
        }})
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let result = match serde_json::from_value(args) {
            Ok(request) => self.dispatch(request).await,
            Err(_) => Err(INVALID),
        };
        // Parse errors may quote entire source lines, including other fields.
        Ok(match result {
            Ok(value) if value["valid"] == false => {
                let code = value["code"]
                    .as_str()
                    .unwrap_or("validation_failed")
                    .to_owned();
                ToolResult::partial(value, code)
            }
            Ok(value) => ToolResult::ok(value),
            Err(code) => {
                ToolResult::partial(json!({"code":code,"valid":false,"errors":[code]}), code)
            }
        })
    }
}

#[cfg(test)]
mod tests;
