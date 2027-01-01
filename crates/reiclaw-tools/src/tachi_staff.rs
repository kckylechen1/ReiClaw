//! `tachi_staff` client — the production transport of the Tachi bridge
//! (ADR-017 §3, §5; "ZeroClaw ↔ tachi_staff mapping").
//!
//! ```text
//! start(harness, task, reason, refs) → tachi_staff(action=start, profile=harnesses[harness], …)
//!                                      → StaffReceipt { dispatch_id, state, run_dir }
//! status(dispatch_id)                → tachi_staff(action=status)       → RunStatus
//! result(dispatch_id)                → tachi_staff(action=result)
//!                                      → RunResult (full result.md, at most 64 KiB)
//! cancel(dispatch_id, revision)      → tachi_staff(action=cancel, expected_status_revision)
//!                                      → CancelReceipt, or CancelUnsupported for CLI runs
//! continue_run(dispatch_id, rev, task) → tachi_staff(action=continue, expected_status_revision, task)
//!                                      → ContinueReceipt
//! finish_run(dispatch_id, rev)       → tachi_staff(action=finish, expected_status_revision)
//!                                      → FinishReceipt
//! ```
//!
//! Rules this client keeps:
//!
//! - **Fail closed, never fall back.** A disabled `[tachi]` section, a daemon
//!   that is down, or a broken transport is typed [`TachiStaffError::Unavailable`].
//!   This module holds no process or command capability; there is nothing
//!   local to fall back TO (source scan in `tests.rs`).
//! - **Tachi owns run truth.** The client keeps no ledger, cursor, or cache
//!   of runs. Every answer is read from Tachi when asked.
//! - **The caller names a harness, not an execution.** A harness name is
//!   resolved to a Tachi profile from `[tachi.harnesses]`; an unlisted name is
//!   [`TachiStaffError::UnknownHarness`] and Tachi is never contacted. Tachi
//!   resolves command, working directory, credentials, and sandbox from that
//!   profile.
//! - **Tolerant reads.** Responses are parsed for the fields used here only;
//!   extra fields are ignored so Tachi can grow its receipts freely.

pub use reiclaw_api::tachi_staff::*;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::mcp_era::{PeerEra, PeerProtocol, attach_request_meta};
use crate::mcp_protocol::JsonRpcRequest;
use crate::mcp_transport::{
    HttpTransport, McpRequestLifecycle, McpTransportError, SharedMcpTransportConn,
};
use reiclaw_config::schema::{McpServerConfig, McpTransport};
use reiclaw_config::tachi::TachiConfig;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

/// The one Tachi tool that starts, reads, and cancels delegated runs.
pub const TACHI_STAFF_TOOL: &str = "tachi_staff";
/// Tachi's task read-model name, retained for compatibility. Staff result reads
/// never call it or fall back to its report preview.
pub const TACHI_TASK_TOOL: &str = "tachi_task";
/// Tool profile header. ReiClaw always asks for the ordinary `standard`
/// profile; privileged Tachi profiles need a local proxy capability.
pub const HEADER_PROFILE: &str = "x-tachi-profile";
/// Caller identity header (`reiclaw:<agent alias>` unless configured).
pub const HEADER_AGENT_IDENTITY: &str = "x-tachi-agent-identity";
/// Client product header.
pub const HEADER_CLIENT: &str = "x-tachi-client";
/// Project binding header, sent only when `[tachi].project` is set.
pub const HEADER_PROJECT: &str = "x-tachi-project";

const PROFILE_STANDARD: &str = "standard";
const CLIENT_NAME: &str = "reiclaw";
/// Budget for one Tachi call. A start provisions an environment before it
/// returns its receipt, so it gets more room than a read.
const CALL_TIMEOUT_SECS: u64 = 120;
/// Tachi #2039's named full-report file bound, also enforced on received text.
const RESULT_MAX_BYTES: usize = 64 * 1024;

// ─────────────────────────────────────────────────────────────────────────
// Wire vocabulary
// ─────────────────────────────────────────────────────────────────────────

fn log_failure(op: &str, error: &TachiStaffError) {
    ::reiclaw_log::record!(
        WARN,
        ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Fail)
            .with_outcome(::reiclaw_log::EventOutcome::Failure)
            .with_attrs(json!({ "op": op, "error": reiclaw_providers::sanitize_api_error(&error.to_string()) })),
        "tachi_staff: call failed"
    );
}

// ─────────────────────────────────────────────────────────────────────────
// Client
// ─────────────────────────────────────────────────────────────────────────

/// Settings the client runs with, resolved from `[tachi]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TachiStaffSettings {
    /// Loopback MCP endpoint.
    pub endpoint: String,
    /// `x-tachi-agent-identity` value.
    pub agent_identity: String,
    /// Tachi project name, if bound.
    pub project: Option<String>,
    /// Status poll interval.
    pub poll_interval: Duration,
    /// Harness name → Tachi profile.
    pub harnesses: HashMap<String, String>,
}

impl TachiStaffSettings {
    /// Resolve settings from `[tachi]` for the agent `agent_alias`.
    ///
    /// # Errors
    /// [`TachiStaffError::Unavailable`] when the section is disabled or
    /// invalid: delegation fails closed instead of guessing.
    pub fn from_config(config: &TachiConfig, agent_alias: &str) -> Result<Self, TachiStaffError> {
        if !config.enabled {
            return Err(TachiStaffError::Unavailable(
                "[tachi] is not enabled".to_string(),
            ));
        }
        if let Err((path, reason)) = config.validate() {
            return Err(TachiStaffError::Unavailable(format!(
                "invalid {path}: {reason}"
            )));
        }
        Ok(Self {
            endpoint: config.endpoint.trim().to_string(),
            agent_identity: config.resolved_agent_identity(agent_alias),
            project: config
                .project
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string),
            poll_interval: Duration::from_secs(config.poll_secs),
            harnesses: config
                .harnesses
                .iter()
                .map(|(name, profile)| (name.trim().to_string(), profile.trim().to_string()))
                .collect(),
        })
    }
}

/// Client of Tachi's `tachi_staff` MCP tool over ZeroClaw's MCP HTTP
/// transport. One MCP session is opened lazily and reused for this client's
/// lifetime. A transport failure drops it so the next call opens a fresh one.
pub struct TachiStaffClient {
    settings: TachiStaffSettings,
    session: Mutex<Option<Arc<StaffSession>>>,
    next_session_gen: AtomicU64,
    next_id: AtomicU64,
    request_guard: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl fmt::Debug for TachiStaffClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TachiStaffClient")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

/// Outcome of one JSON-RPC exchange inside an open session.
enum Exchange {
    Answered(Value),
    StaleSession,
    BlockedBeforeWrite,
}

/// Negotiated wire facts belong to the transport session, never to a run.
struct StaffSession {
    generation: u64,
    transport: Box<dyn SharedMcpTransportConn>,
    peer: PeerProtocol,
}

/// Derive a deterministic Tachi-compatible `submission_id` from an agent alias
/// and ReiClaw `request_id`. Tachi accepts only 1-128 ASCII letters, digits,
/// `.`, `_`, or `-`, whereas ReiClaw request IDs may contain `:`.
#[must_use]
pub fn submission_id_for_request(agent_alias: &str, request_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"reiclaw.tachi_submission.v1\0");
    hasher.update(agent_alias.as_bytes());
    hasher.update(b"\0");
    hasher.update(request_id.as_bytes());
    format!("reiclaw-{:x}", hasher.finalize())
}

fn valid_submission_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

impl TachiStaffClient {
    /// Build a client from `[tachi]` for the agent `agent_alias`. No network
    /// traffic happens until the first call.
    ///
    /// # Errors
    /// [`TachiStaffError::Unavailable`] when the section is disabled or
    /// invalid.
    pub fn from_config(config: &TachiConfig, agent_alias: &str) -> Result<Self, TachiStaffError> {
        Ok(Self::new(TachiStaffSettings::from_config(
            config,
            agent_alias,
        )?))
    }

    /// Build a client from resolved settings.
    #[must_use]
    pub fn new(settings: TachiStaffSettings) -> Self {
        Self {
            settings,
            session: Mutex::new(None),
            next_session_gen: AtomicU64::new(1),
            // Canonical bootstrap reserves discover=0 and initialize=1.
            next_id: AtomicU64::new(2),
            request_guard: None,
        }
    }

    /// Recheck host admission at the HTTP writer, including after MCP bootstrap.
    #[must_use]
    pub fn with_request_guard(mut self, guard: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.request_guard = Some(Arc::new(guard));
        self
    }

    /// Listen for Staff-backed task hints on the admitted Streamable HTTP
    /// endpoint. Callers must verify status with a separate canonical read.
    pub async fn watch_task_events(
        &self,
        stop: &tokio_util::sync::CancellationToken,
        mut wake: impl FnMut(&str) + Send,
    ) -> anyhow::Result<()> {
        let transport = HttpTransport::new(&self.transport_config())?
            .with_request_guard(self.request_guard.clone());
        let result = tokio::select! {
            biased;
            _ = stop.cancelled() => Ok(()),
            result = async {
                let peer = tokio::time::timeout(Duration::from_secs(5),
                    crate::mcp_client::open_legacy_event_session(&transport)).await??;
                tokio::time::timeout(Duration::from_secs(300), transport.read_server_events(&peer, |data| {
                    if let Some(dispatch) = staff_event_dispatch(data) {
                        wake(&dispatch);
                    }
                })).await?
            } => result,
        };
        transport.close_event_session().await;
        result
    }

    /// The configured status poll interval.
    #[must_use]
    pub fn poll_interval(&self) -> Duration {
        self.settings.poll_interval
    }

    /// True when `[tachi].project` is set, which Tachi requires for durable
    /// `submission_id` start reservations and recovery.
    #[must_use]
    pub fn has_project_binding(&self) -> bool {
        self.settings.project.is_some()
    }

    /// The Tachi profile a harness name maps to.
    ///
    /// # Errors
    /// [`TachiStaffError::UnknownHarness`] for an unlisted name.
    pub fn profile_for(&self, harness: &str) -> Result<&str, TachiStaffError> {
        self.settings
            .harnesses
            .get(harness.trim())
            .map(String::as_str)
            .ok_or_else(|| TachiStaffError::UnknownHarness(harness.trim().to_string()))
    }

    /// Start a delegated run on `harness` using a freshly negotiated MCP session
    /// so an idle peer restart cannot strand a durable `TachiDelegation` claim
    /// in `submission_unresolved`, and publish that session on success.
    pub async fn start_fresh(
        &self,
        harness: &str,
        task: &str,
        reason: StaffingReason,
        refs: &StaffRefs,
    ) -> Result<StaffReceipt, TachiStaffError> {
        self.start_inner(harness, task, reason, refs, true).await
    }

    /// Start a delegated run on `harness`.
    ///
    /// # Errors
    /// `UnknownHarness` and an empty task are refused before Tachi is
    /// contacted. `Unavailable` means session setup failed before the start
    /// POST. After transmission an unreadable/missing answer is always
    /// `SubmissionUnknown`; an explicit refusal remains `Refused`.
    pub async fn start(
        &self,
        harness: &str,
        task: &str,
        reason: StaffingReason,
        refs: &StaffRefs,
    ) -> Result<StaffReceipt, TachiStaffError> {
        self.start_inner(harness, task, reason, refs, false).await
    }

    async fn start_inner(
        &self,
        harness: &str,
        task: &str,
        reason: StaffingReason,
        refs: &StaffRefs,
        force_fresh_session: bool,
    ) -> Result<StaffReceipt, TachiStaffError> {
        let profile = self.profile_for(harness)?.to_string();
        let task = task.trim();
        if task.is_empty() {
            return Err(TachiStaffError::Refused(
                "task must not be empty".to_string(),
            ));
        }
        let mut args = json!({
            "action": "start",
            "format": "json",
            "task": task,
            "staffing_reason": reason.as_str(),
            "profile": profile,
        });
        if let Some(object) = args.as_object_mut() {
            let submission_id = if self.settings.project.is_some() {
                match refs
                    .submission_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    Some(key) if valid_submission_id(key) => Some(key.to_string()),
                    Some(_) => {
                        return Err(TachiStaffError::Refused(
                            "submission_id must contain 1-128 ASCII letters, digits, '.', '_' or '-'"
                                .to_string(),
                        ));
                    }
                    None => None,
                }
            } else {
                None
            };
            let optional = [
                ("project", self.settings.project.as_ref()),
                ("issue_ref", refs.issue_ref.as_ref()),
                ("pr_ref", refs.pr_ref.as_ref()),
                ("flow_id", refs.flow_id.as_ref()),
                ("submission_id", submission_id.as_ref()),
            ];
            for (key, value) in optional {
                if let Some(value) = value.map(|v| v.trim()).filter(|v| !v.is_empty()) {
                    object.insert(key.to_string(), Value::String(value.to_string()));
                }
            }
        }
        let op = if force_fresh_session {
            "start_fresh"
        } else {
            "start"
        };
        let payload = self.call(op, TACHI_STAFF_TOOL, args).await?;
        let receipt: StaffReceipt = decode("start", payload)
            .map_err(|error| TachiStaffError::SubmissionUnknown(error.to_string()))?;
        if receipt.dispatch_id.trim().is_empty() || receipt.run_dir.trim().is_empty() {
            return Err(TachiStaffError::SubmissionUnknown(
                "start receipt has no dispatch reference".to_string(),
            ));
        }
        Ok(receipt)
    }

    /// Read a run's canonical status.
    ///
    /// # Errors
    /// `Unavailable`, `Refused` (for example an unknown `dispatch_id`), or
    /// `Protocol`.
    pub async fn status(&self, dispatch_id: &str) -> Result<RunStatus, TachiStaffError> {
        let args = json!({
            "action": "status",
            "format": "json",
            "dispatch_id": dispatch_id,
        });
        let payload = self.call("status", TACHI_STAFF_TOOL, args).await?;
        let status: RunStatus = decode("status", payload)?;
        if status.dispatch_id != dispatch_id {
            return Err(TachiStaffError::Protocol(
                "status dispatch mismatch".to_string(),
            ));
        }
        Ok(status)
    }

    /// Recover a prior `start` reservation by its durable `submission_id`.
    /// Returns [`SubmissionRecovery::Bound`] only when Tachi reports a bound
    /// dispatch with a readable receipt; `incomplete` and `unconfirmed` stay
    /// [`SubmissionRecovery::Unconfirmed`] and never authorize retry.
    ///
    /// # Errors
    /// `Refused` when no project is bound or the key is malformed, plus
    /// `Unavailable` / `Protocol`.
    pub async fn recover_submission(
        &self,
        submission_id: &str,
    ) -> Result<SubmissionRecovery, TachiStaffError> {
        #[derive(Deserialize)]
        struct RecoveryBody {
            #[serde(default)]
            dispatch_id: Option<String>,
            submission: SubmissionMeta,
            #[serde(default)]
            receipt_available: Option<bool>,
        }
        #[derive(Deserialize)]
        struct SubmissionMeta {
            submission_id: String,
            binding_state: String,
        }
        let Some(project) = self.settings.project.as_deref() else {
            return Err(TachiStaffError::Refused(
                "submission recovery requires a bound [tachi].project".to_string(),
            ));
        };
        let key = submission_id.trim();
        if !valid_submission_id(key) {
            return Err(TachiStaffError::Refused(
                "submission_id must contain 1-128 ASCII letters, digits, '.', '_' or '-'"
                    .to_string(),
            ));
        }
        let args = json!({
            "action": "status",
            "format": "json",
            "submission_id": key,
            "project": project,
        });
        let payload = self.call("status", TACHI_STAFF_TOOL, args).await?;
        let response: RecoveryBody = decode("status", payload)?;
        if response.submission.submission_id != key {
            return Err(TachiStaffError::Protocol(
                "submission recovery id mismatch".to_string(),
            ));
        }
        if response.submission.binding_state == "bound"
            && response.receipt_available == Some(true)
            && let Some(dispatch_id) = response
                .dispatch_id
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty())
        {
            return Ok(SubmissionRecovery::Bound { dispatch_id });
        }
        Ok(SubmissionRecovery::Unconfirmed)
    }

    /// Read the canonical receipt and full bounded report through Staff result.
    /// Requires Tachi #2039; an older peer's refusal never falls back to Task.
    ///
    /// # Errors
    /// `Unavailable`, `Refused`, or `Protocol`.
    pub async fn result(&self, dispatch_id: &str) -> Result<RunResult, TachiStaffError> {
        #[derive(Deserialize)]
        struct StaffResult {
            #[serde(flatten)]
            status: RunStatus,
            result: ResultBody,
        }
        #[derive(Deserialize)]
        struct ResultBody {
            // Missing reports are explicit `body: null`, not a missing object
            // or field that could hide a malformed or incompatible response.
            body: Value,
            #[serde(default)]
            truncated: bool,
        }
        let args = json!({
            "action": "result",
            "format": "json",
            "dispatch_id": dispatch_id,
        });
        let payload = self.call("result", TACHI_STAFF_TOOL, args).await?;
        let response: StaffResult = decode("result", payload)?;
        if response.status.dispatch_id != dispatch_id {
            return Err(TachiStaffError::Protocol(
                "result dispatch mismatch".to_string(),
            ));
        }
        let body = match response.result.body {
            Value::Null => None,
            Value::String(body) if body.len() <= RESULT_MAX_BYTES => Some(body),
            Value::String(_) => {
                return Err(TachiStaffError::Protocol(
                    "result report exceeds the 64 KiB byte limit".to_string(),
                ));
            }
            _ => {
                return Err(TachiStaffError::Protocol(
                    "result report body is neither text nor null".to_string(),
                ));
            }
        };
        Ok(RunResult {
            state: response.status.state.clone(),
            status: response.status,
            task_state: None,
            state_basis: None,
            managed_run: None,
            body,
            truncated: response.result.truncated,
        })
    }

    /// Ask Tachi to cancel a run, quoting the revision last read by
    /// [`Self::status`].
    ///
    /// # Errors
    /// `CancelUnsupported` for runs Tachi cannot cancel (every CLI-backed run
    /// today), `StaleRevision` when the run moved on, `Refused` for any other
    /// typed refusal, plus `Unavailable` / `Protocol`.
    pub async fn cancel(
        &self,
        dispatch_id: &str,
        expected_revision: u64,
    ) -> Result<CancelReceipt, TachiStaffError> {
        #[derive(Deserialize)]
        struct Wire {
            receipt: String,
            #[serde(default)]
            reason: Option<String>,
            #[serde(default)]
            observed_status_revision: Option<u64>,
            #[serde(default)]
            state: Option<RunState>,
        }
        let args = json!({
            "action": "cancel",
            "dispatch_id": dispatch_id,
            "expected_status_revision": expected_revision,
        });
        let payload = self.call("cancel", TACHI_STAFF_TOOL, args).await?;
        let wire: Wire = decode("cancel", payload)?;
        let outcome = match wire.receipt.as_str() {
            "cancellation_requested" => CancelOutcome::Requested,
            "cancellation_confirmed" => CancelOutcome::Confirmed,
            "termination_unconfirmed" => CancelOutcome::TerminationUnconfirmed,
            "cancellation_unavailable" => {
                let reason = wire.reason.unwrap_or_else(|| "unspecified".to_string());
                let error = match reason.as_str() {
                    "stale_status_revision" => TachiStaffError::StaleRevision {
                        expected: expected_revision,
                        observed: wire.observed_status_revision,
                    },
                    "non_managed_custom_execution"
                    | "non_managed_custom_owner"
                    | "unsupported_platform"
                    | "controller_epoch_mismatch"
                    | "absent_same_daemon_handle" => TachiStaffError::CancelUnsupported { reason },
                    _ => TachiStaffError::Refused(format!("cancellation unavailable: {reason}")),
                };
                log_failure("cancel", &error);
                return Err(error);
            }
            other => {
                let error = TachiStaffError::Protocol(format!("unknown cancel receipt `{other}`"));
                log_failure("cancel", &error);
                return Err(error);
            }
        };
        Ok(CancelReceipt {
            outcome,
            state: wire.state,
        })
    }

    /// Continue an admitted run with a follow-up `task` instruction,
    /// quoting `expected_status_revision` from the last canonical [`Self::status`]
    /// read.
    ///
    /// # Errors
    /// Empty `dispatch_id` or `task` is refused before Tachi is contacted.
    /// After transmission, a missing/dropped/unreadable receipt returns
    /// [`TachiStaffError::SubmissionUnknown`] and is never replayed automatically.
    /// Stale revision refusals map to [`TachiStaffError::StaleRevision`];
    /// unsupported operations and invalid-state refusals map to
    /// [`TachiStaffError::Refused`].
    pub async fn continue_run(
        &self,
        dispatch_id: &str,
        expected_status_revision: u64,
        task: &str,
    ) -> Result<ContinueReceipt, TachiStaffError> {
        let dispatch_id = dispatch_id.trim();
        if dispatch_id.is_empty() {
            return Err(TachiStaffError::Refused(
                "dispatch_id must not be empty".to_string(),
            ));
        }
        let task = task.trim();
        if task.is_empty() {
            return Err(TachiStaffError::Refused(
                "task must not be empty".to_string(),
            ));
        }
        let args = json!({
            "action": "continue",
            "format": "json",
            "dispatch_id": dispatch_id,
            "expected_status_revision": expected_status_revision,
            "task": task,
        });
        self.call_revisioned_mutation(
            "continue",
            dispatch_id,
            expected_status_revision,
            args,
            |receipt: &ContinueReceipt| receipt.dispatch_id.as_str(),
        )
        .await
    }

    /// Finish a supervised run at its admitted turn boundary, quoting
    /// `expected_status_revision` from the last canonical [`Self::status`] read.
    ///
    /// # Errors
    /// Empty `dispatch_id` is refused before Tachi is contacted.
    /// After transmission, a missing/dropped/unreadable receipt returns
    /// [`TachiStaffError::SubmissionUnknown`] and is never replayed automatically.
    /// Stale revision refusals map to [`TachiStaffError::StaleRevision`];
    /// unsupported operations and invalid-state refusals map to
    /// [`TachiStaffError::Refused`].
    pub async fn finish_run(
        &self,
        dispatch_id: &str,
        expected_status_revision: u64,
    ) -> Result<FinishReceipt, TachiStaffError> {
        let dispatch_id = dispatch_id.trim();
        if dispatch_id.is_empty() {
            return Err(TachiStaffError::Refused(
                "dispatch_id must not be empty".to_string(),
            ));
        }
        let args = json!({
            "action": "finish",
            "format": "json",
            "dispatch_id": dispatch_id,
            "expected_status_revision": expected_status_revision,
        });
        self.call_revisioned_mutation(
            "finish",
            dispatch_id,
            expected_status_revision,
            args,
            |receipt: &FinishReceipt| receipt.dispatch_id.as_str(),
        )
        .await
    }

    async fn call_revisioned_mutation<T: serde::de::DeserializeOwned>(
        &self,
        op: &str,
        dispatch_id: &str,
        expected_status_revision: u64,
        args: Value,
        get_dispatch_id: impl FnOnce(&T) -> &str,
    ) -> Result<T, TachiStaffError> {
        let payload = match self.call(op, TACHI_STAFF_TOOL, args).await {
            Ok(payload) => payload,
            Err(TachiStaffError::Refused(detail)) => {
                let mapped = map_revisioned_refusal(expected_status_revision, detail);
                if matches!(mapped, TachiStaffError::StaleRevision { .. }) {
                    log_failure(op, &mapped);
                }
                return Err(mapped);
            }
            Err(error) => return Err(error),
        };
        check_revisioned_payload_refusal(op, expected_status_revision, &payload)?;
        let receipt: T = decode(op, payload)
            .map_err(|error| TachiStaffError::SubmissionUnknown(error.to_string()))?;
        if get_dispatch_id(&receipt) != dispatch_id {
            let error = TachiStaffError::Protocol(format!("{op} dispatch mismatch"));
            log_failure(op, &error);
            return Err(error);
        }
        Ok(receipt)
    }

    /// Poll [`Self::status`] every [`Self::poll_interval`] until the run is
    /// terminal or `max_wait` has passed; returns the last status read.
    ///
    /// # Errors
    /// The first failing status read.
    pub async fn wait_until_terminal(
        &self,
        dispatch_id: &str,
        max_wait: Duration,
    ) -> Result<RunStatus, TachiStaffError> {
        let deadline = tokio::time::Instant::now() + max_wait;
        let mut last = None;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return last.ok_or_else(|| {
                    TachiStaffError::Unavailable(
                        "status watch deadline elapsed before the first receipt".to_string(),
                    )
                });
            }
            let status = match tokio::time::timeout(remaining, self.status(dispatch_id)).await {
                Ok(result) => result?,
                Err(_) => {
                    return last.ok_or_else(|| {
                        TachiStaffError::Unavailable(
                            "status watch deadline elapsed before the first receipt".to_string(),
                        )
                    });
                }
            };
            if status.is_terminal() || tokio::time::Instant::now() >= deadline {
                return Ok(status);
            }
            last = Some(status);
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            tokio::time::sleep(self.settings.poll_interval.min(remaining)).await;
        }
    }

    // ── transport ───────────────────────────────────────────────────────

    fn transport_config(&self) -> McpServerConfig {
        let mut headers = HashMap::from([
            (HEADER_PROFILE.to_string(), PROFILE_STANDARD.to_string()),
            (
                HEADER_AGENT_IDENTITY.to_string(),
                self.settings.agent_identity.clone(),
            ),
            (HEADER_CLIENT.to_string(), CLIENT_NAME.to_string()),
        ]);
        if let Some(project) = &self.settings.project {
            headers.insert(HEADER_PROJECT.to_string(), project.clone());
        }
        McpServerConfig {
            name: "tachi".to_string(),
            transport: McpTransport::Http,
            url: Some(self.settings.endpoint.clone()),
            headers,
            tool_timeout_secs: Some(CALL_TIMEOUT_SECS),
            ..McpServerConfig::default()
        }
    }

    fn request(&self, method: &str, params: Value) -> JsonRpcRequest {
        JsonRpcRequest::new(self.next_id.fetch_add(1, Ordering::Relaxed), method, params)
    }

    async fn open_session(&self) -> Result<StaffSession, TachiStaffError> {
        let transport = HttpTransport::new(&self.transport_config())
            .map(|transport| transport.with_request_guard(self.request_guard.clone()))
            .map_err(|err| TachiStaffError::Unavailable(format!("transport: {err:#}")))?;
        // Reuse the canonical discover/legacy bootstrap. Directly sending the
        // modern revision in initialize is rejected by modern Tachi peers.
        let opened = tokio::time::timeout(
            Duration::from_secs(CALL_TIMEOUT_SECS),
            crate::mcp_client::open_session(&transport, "tachi", 0),
        )
        .await
        .map_err(|_| TachiStaffError::Unavailable("MCP bootstrap timed out".to_string()))?
        .map_err(|err| TachiStaffError::Unavailable(format!("{err:#}")))?;
        Ok(StaffSession {
            generation: self.next_session_gen.fetch_add(1, Ordering::Relaxed),
            transport: Box::new(transport),
            peer: opened.peer,
        })
    }

    async fn evict_session(&self, generation: u64, clear_any: bool) {
        let mut session = self.session.lock().await;
        if clear_any
            || session
                .as_ref()
                .is_some_and(|current| current.generation == generation)
        {
            *session = None;
        }
    }

    async fn exchange(
        &self,
        session: &StaffSession,
        tool: &str,
        args: &Value,
    ) -> Result<Exchange, TachiStaffError> {
        let params = json!({ "name": tool, "arguments": args.clone() });
        let params = match session.peer.era {
            PeerEra::Modern => attach_request_meta(params, &session.peer.version),
            PeerEra::Legacy => params,
        };
        let request = self.request("tools/call", params);
        let lifecycle = McpRequestLifecycle::uncoordinated_for_peer(0, &session.peer);
        let sent = tokio::time::timeout(
            Duration::from_secs(CALL_TIMEOUT_SECS),
            session.transport.send_and_recv(&request, &lifecycle),
        )
        .await
        .map_err(|_| TachiStaffError::Unavailable(format!("{tool} timed out")))?;
        let response = match sent {
            Ok(response) => response,
            Err(err)
                if matches!(
                    err.downcast_ref::<McpTransportError>(),
                    Some(McpTransportError::StaleSession { .. })
                ) =>
            {
                return Ok(Exchange::StaleSession);
            }
            Err(err)
                if matches!(
                    err.downcast_ref(),
                    Some(McpTransportError::BlockedBeforeWrite)
                ) =>
            {
                return Ok(Exchange::BlockedBeforeWrite);
            }
            Err(err) => return Err(TachiStaffError::Unavailable(format!("{err:#}"))),
        };
        if let Some(error) = response.error {
            return Err(TachiStaffError::Refused(format!(
                "{tool} ({}): {}",
                error.code, error.message
            )));
        }
        let result = response
            .result
            .ok_or_else(|| TachiStaffError::Protocol(format!("{tool}: empty result")))?;
        let content = result.get("content").and_then(Value::as_array);
        if result.get("isError").and_then(Value::as_bool) == Some(true) {
            let text = content
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            let detail = if text.is_empty() {
                format!("{tool} returned an error without detail")
            } else {
                text
            };
            return Err(TachiStaffError::Refused(detail));
        }
        // Tachi emits the canonical JSON in the first content block and may
        // append independent call diagnostics (including on cache hits).
        // Later blocks neither extend nor replace that authoritative payload.
        let text = content
            .and_then(|items| items.first())
            .filter(|item| item.get("type").and_then(Value::as_str) == Some("text"))
            .and_then(|item| item.get("text").and_then(Value::as_str))
            .ok_or_else(|| {
                TachiStaffError::Protocol(format!("{tool}: first content block is not text"))
            })?;
        serde_json::from_str(text)
            .map(Exchange::Answered)
            .map_err(|err| TachiStaffError::Protocol(format!("{tool}: result is not JSON: {err}")))
    }

    /// Retry stale sessions for reads only. A 404/410 arrives after the POST;
    /// it does not prove that a mutating request was never dispatched.
    ///
    /// `start_fresh` always opens a fresh session before transmitting `tools/call`
    /// so an idle peer restart cannot turn a new delegation claim into an
    /// unresolved claim, and publishes the new session on success for follow-up
    /// status/cancel/result calls. In-flight exchanges do not hold the session
    /// mutex so `cancel` and `status` never queue behind a slow `start`.
    async fn call(&self, op: &str, tool: &str, args: Value) -> Result<Value, TachiStaffError> {
        let log_op = if op == "start_fresh" { "start" } else { op };
        if op == "start_fresh" {
            let conn = match self.open_session().await {
                Ok(conn) => Arc::new(conn),
                Err(error) => {
                    // Only this path can return Unavailable for start:
                    // tools/call has not been constructed or transmitted.
                    let error = TachiStaffError::Unavailable(error.to_string());
                    log_failure(log_op, &error);
                    return Err(error);
                }
            };
            return match self.exchange(&conn, tool, &args).await {
                Ok(Exchange::Answered(payload)) => {
                    *self.session.lock().await = Some(conn);
                    Ok(payload)
                }
                Ok(Exchange::BlockedBeforeWrite) => Err(TachiStaffError::Unavailable(
                    "current host policy blocked transmission".into(),
                )),
                Ok(Exchange::StaleSession) => {
                    self.evict_session(conn.generation, true).await;
                    let error = TachiStaffError::SubmissionUnknown(format!(
                        "MCP session expired after {log_op} POST"
                    ));
                    log_failure(log_op, &error);
                    Err(error)
                }
                Err(error) => {
                    if !matches!(&error, TachiStaffError::Refused(detail)
                        if !detail.to_ascii_lowercase().contains("session"))
                    {
                        self.evict_session(conn.generation, true).await;
                    }
                    let error = if !matches!(error, TachiStaffError::Refused(_)) {
                        TachiStaffError::SubmissionUnknown(error.to_string())
                    } else {
                        error
                    };
                    log_failure(log_op, &error);
                    Err(error)
                }
            };
        }

        let mut reopened = false;
        loop {
            let conn = {
                let mut session = self.session.lock().await;
                match session.as_ref().filter(|_| !reopened).cloned() {
                    Some(conn) => conn,
                    None => match self.open_session().await {
                        Ok(conn) => {
                            let conn = Arc::new(conn);
                            *session = Some(Arc::clone(&conn));
                            conn
                        }
                        Err(error) => {
                            *session = None;
                            log_failure(op, &error);
                            return Err(error);
                        }
                    },
                }
            };
            match self.exchange(&conn, tool, &args).await {
                Ok(Exchange::Answered(payload)) => return Ok(payload),
                Ok(Exchange::BlockedBeforeWrite) => {
                    return Err(TachiStaffError::Unavailable(
                        "current host policy blocked transmission".into(),
                    ));
                }
                Ok(Exchange::StaleSession) if matches!(op, "status" | "result") && !reopened => {
                    self.evict_session(conn.generation, false).await;
                    reopened = true;
                }
                Ok(Exchange::StaleSession) => {
                    self.evict_session(conn.generation, false).await;
                    let error = if is_mutating_op(op) {
                        TachiStaffError::SubmissionUnknown(format!(
                            "MCP session expired after {op} POST"
                        ))
                    } else {
                        TachiStaffError::Unavailable("MCP session expired".to_string())
                    };
                    log_failure(op, &error);
                    return Err(error);
                }
                Err(error) => {
                    // A peer may report a session error as a JSON-RPC or tool
                    // refusal instead of HTTP 404. Discard a suspect session,
                    // but never authorize a retry based on free-form text.
                    if !matches!(&error, TachiStaffError::Refused(detail)
                        if !detail.to_ascii_lowercase().contains("session"))
                    {
                        self.evict_session(conn.generation, false).await;
                    }
                    let error =
                        if is_mutating_op(op) && !matches!(error, TachiStaffError::Refused(_)) {
                            TachiStaffError::SubmissionUnknown(error.to_string())
                        } else {
                            error
                        };
                    log_failure(op, &error);
                    return Err(error);
                }
            }
        }
    }
}

// rmcp's SEP-2663 notification carries a flattened DetailedTask. Tachi's
// result facade uses tachi-result:<dispatch>:<32 lowercase hex digits>.
fn staff_event_dispatch(data: &str) -> Option<String> {
    let message: Value = serde_json::from_str(data).ok()?;
    if message["jsonrpc"] != "2.0"
        || message["method"] != "notifications/tasks"
        || message.get("id").is_some()
    {
        return None;
    }
    let task = &message["params"];
    if !matches!(
        task["status"].as_str()?,
        "input_required" | "completed" | "failed" | "cancelled"
    ) {
        return None;
    }
    let (dispatch, suffix) = task["taskId"]
        .as_str()?
        .strip_prefix("tachi-result:")?
        .split_once(':')?;
    if dispatch.is_empty()
        || dispatch.len() > 256
        || !dispatch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        || suffix.len() != 32
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    Some(dispatch.to_owned())
}

fn is_mutating_op(op: &str) -> bool {
    matches!(op, "start" | "continue" | "finish")
}

fn extract_observed_revision_from_value(value: &Value) -> Option<u64> {
    value
        .get("observed_status_revision")
        .and_then(Value::as_u64)
        .or_else(|| value.get("observed").and_then(Value::as_u64))
        .or_else(|| value.get("status_revision").and_then(Value::as_u64))
}

fn extract_observed_revision_from_text(detail: &str) -> Option<u64> {
    let lower = detail.to_ascii_lowercase();
    for key in ["observed_status_revision", "status_revision", "observed"] {
        if let Some(pos) = lower.find(key) {
            let rest = &lower[pos + key.len()..];
            let trimmed =
                rest.trim_start_matches(|c: char| c == ':' || c == '=' || c.is_whitespace());
            let digits: String = trimmed.chars().take_while(char::is_ascii_digit).collect();
            if !digits.is_empty()
                && let Ok(rev) = digits.parse::<u64>()
            {
                return Some(rev);
            }
        }
    }
    None
}

fn map_revisioned_refusal(expected_status_revision: u64, detail: String) -> TachiStaffError {
    if let Ok(value) = serde_json::from_str::<Value>(&detail) {
        let reason = value
            .get("reason")
            .and_then(Value::as_str)
            .or_else(|| value.get("error").and_then(Value::as_str))
            .or_else(|| value.get("code").and_then(Value::as_str));
        if reason.is_some_and(|r| r.eq_ignore_ascii_case("stale_status_revision")) {
            return TachiStaffError::StaleRevision {
                expected: expected_status_revision,
                observed: extract_observed_revision_from_value(&value),
            };
        }
    }
    let lower = detail.to_ascii_lowercase();
    if lower.contains("stale_status_revision") || lower.contains("stale status revision") {
        return TachiStaffError::StaleRevision {
            expected: expected_status_revision,
            observed: extract_observed_revision_from_text(&detail),
        };
    }
    TachiStaffError::Refused(detail)
}

fn check_revisioned_payload_refusal(
    op: &str,
    expected_status_revision: u64,
    payload: &Value,
) -> Result<(), TachiStaffError> {
    let reason = payload
        .get("reason")
        .and_then(Value::as_str)
        .or_else(|| payload.get("error").and_then(Value::as_str));
    let receipt_tag = payload.get("receipt").and_then(Value::as_str);
    if reason.is_some_and(|r| r.eq_ignore_ascii_case("stale_status_revision")) {
        let error = TachiStaffError::StaleRevision {
            expected: expected_status_revision,
            observed: extract_observed_revision_from_value(payload),
        };
        log_failure(op, &error);
        return Err(error);
    }
    if receipt_tag
        .is_some_and(|tag| tag.ends_with("_unavailable") || tag == "refused" || tag == "rejected")
        || (reason.is_some() && payload.get("state").is_none_or(Value::is_null))
    {
        let detail = reason.or(receipt_tag).unwrap_or("unspecified");
        let error = TachiStaffError::Refused(format!("{op} unavailable: {detail}"));
        log_failure(op, &error);
        return Err(error);
    }
    Ok(())
}

fn decode<T: serde::de::DeserializeOwned>(op: &str, payload: Value) -> Result<T, TachiStaffError> {
    serde_json::from_value(payload).map_err(|err| {
        let error = TachiStaffError::Protocol(format!("{op}: {err}"));
        log_failure(op, &error);
        error
    })
}
