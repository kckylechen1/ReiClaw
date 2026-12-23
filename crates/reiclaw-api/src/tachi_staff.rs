//! Shared Tachi Staff receipts and error vocabulary (ADR-017).

use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;

/// Why the body is handing work to Tachi instead of doing it itself. Mirrors
/// Tachi's `TachiDispatchReason`; Tachi refuses a start without one.
///
/// Use [`StaffingReason::ExplicitUserRequest`] when the owner asked for the
/// delegation. Otherwise the model picks the reason that is true.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StaffingReason {
    /// The owner explicitly asked for this work to be delegated.
    ExplicitUserRequest,
    /// The work must outlive this conversation or process.
    DurableCrossSession,
    /// The work must run on, or be reachable from, another device.
    CrossDeviceRemote,
    /// The body has no native way to do this work itself.
    NativeSubagentUnavailable,
}

impl StaffingReason {
    /// Every reason, in Tachi's order.
    pub const ALL: [Self; 4] = [
        Self::ExplicitUserRequest,
        Self::DurableCrossSession,
        Self::CrossDeviceRemote,
        Self::NativeSubagentUnavailable,
    ];

    /// The wire spelling Tachi expects.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExplicitUserRequest => "explicit_user_request",
            Self::DurableCrossSession => "durable_cross_session",
            Self::CrossDeviceRemote => "cross_device_remote",
            Self::NativeSubagentUnavailable => "native_subagent_unavailable",
        }
    }

    /// Parse a wire spelling (for a model-chosen reason). Unknown text is
    /// `None`, never a default reason.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|reason| reason.as_str() == value.trim())
    }
}

/// Optional references bound to a start. Tachi stores them on the run; they
/// never select how the run executes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StaffRefs {
    /// GitHub issue reference, for example `owner/repo#123`.
    pub issue_ref: Option<String>,
    /// GitHub pull request reference.
    pub pr_ref: Option<String>,
    /// Tachi flow id for feature-scoped linkage.
    pub flow_id: Option<String>,
    /// Optional durable submission key for timeout-safe recovery on Tachi peers
    /// bound to a project. Must contain 1-128 ASCII letters, digits, `.`, `_`, or `-`.
    pub submission_id: Option<String>,
}

/// Outcome of querying Tachi for a durable `submission_id` reservation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmissionRecovery {
    /// Tachi confirmed the run is durably bound and its receipt is readable.
    Bound { dispatch_id: String },
    /// Tachi could not confirm a complete bound run; never auto-retry.
    Unconfirmed,
}

/// A Tachi task state (`TASK_STATE_*`). Unknown states are kept verbatim so
/// a newer Tachi never makes a read fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunState {
    /// `TASK_STATE_SUBMITTED`.
    Submitted,
    /// `TASK_STATE_WORKING`.
    Working,
    /// `TASK_STATE_INPUT_REQUIRED`: terminal only when `closure_kind` is
    /// `partial`.
    InputRequired,
    /// `TASK_STATE_COMPLETED`.
    Completed,
    /// `TASK_STATE_FAILED`.
    Failed,
    /// `TASK_STATE_CANCELED`.
    Canceled,
    /// Any other state string.
    Other(String),
}

impl RunState {
    /// Parse a Tachi state string.
    #[must_use]
    pub fn from_wire(value: &str) -> Self {
        match value {
            "TASK_STATE_SUBMITTED" => Self::Submitted,
            "TASK_STATE_WORKING" => Self::Working,
            "TASK_STATE_INPUT_REQUIRED" => Self::InputRequired,
            "TASK_STATE_COMPLETED" => Self::Completed,
            "TASK_STATE_FAILED" => Self::Failed,
            "TASK_STATE_CANCELED" => Self::Canceled,
            other => Self::Other(other.to_string()),
        }
    }

    /// The Tachi state string.
    #[must_use]
    pub fn as_wire(&self) -> &str {
        match self {
            Self::Submitted => "TASK_STATE_SUBMITTED",
            Self::Working => "TASK_STATE_WORKING",
            Self::InputRequired => "TASK_STATE_INPUT_REQUIRED",
            Self::Completed => "TASK_STATE_COMPLETED",
            Self::Failed => "TASK_STATE_FAILED",
            Self::Canceled => "TASK_STATE_CANCELED",
            Self::Other(other) => other,
        }
    }
}

impl<'de> Deserialize<'de> for RunState {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::from_wire(&raw))
    }
}

impl fmt::Display for RunState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_wire())
    }
}

/// What Tachi answers to an accepted start. Tachi guarantees these three
/// fields and a durable `status.json` before it answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaffReceipt {
    /// Canonical run id; every later call names the run by it.
    pub dispatch_id: String,
    /// Initial state, `TASK_STATE_WORKING` for a fresh run.
    pub state: RunState,
    /// Tachi's run directory (on the Tachi machine).
    pub run_dir: String,
}

/// A projection of Tachi's canonical `status.json` for one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunStatus {
    /// Canonical run id.
    pub dispatch_id: String,
    /// Current state.
    pub state: RunState,
    /// Receipt revision; `cancel` must quote it. Historical receipts may not
    /// carry one.
    #[serde(default, rename = "status_revision")]
    pub revision: Option<u64>,
    /// `partial` closes an `INPUT_REQUIRED` run.
    #[serde(default)]
    pub closure_kind: Option<String>,
    /// Whether the run has written `result.md`.
    #[serde(default)]
    pub result_written: Option<bool>,
    /// Last update time as Tachi wrote it.
    #[serde(default)]
    pub updated_at: Option<String>,
    /// Same-response execution/control/recovery facts. These do not rewrite
    /// canonical state or imply a terminal outcome after a daemon restart.
    #[serde(default)]
    pub read_projection: Option<serde_json::Value>,
    /// Independent native supervision facts, not a rewrite of canonical state.
    #[serde(flatten)]
    pub native: NativeStaffStatus,
}

/// Narrow read-only view of Tachi's optional managed native control fields.
/// Worker output and permission details are not carried by this view.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NativeStaffStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    execution_classification: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_session: Option<NativeStaffSession>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct NativeStaffSession {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    supervised: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn: Option<u64>,
    /// Server-enforced filesystem grant and how the last turn ended. Used only
    /// by [`RunStatus::finished_read_only_report`], so callers do not see them.
    #[serde(skip)]
    writable: Option<bool>,
    #[serde(skip)]
    stop_reason: Option<String>,
}

impl<'de> Deserialize<'de> for NativeStaffStatus {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde_json::Value;
        let wire = serde_json::Map::<String, Value>::deserialize(deserializer)?;
        let execution_classification = wire
            .get("execution_classification")
            .and_then(Value::as_str)
            .map(str::to_owned);
        // These receipt fields fence native control even if the read
        // projection still reports a live same-daemon controller. Retain no
        // field content, and do not project a usable boundary when present.
        let control_blocked = ["cancellation", "completion_recovery", "resolved_completion"]
            .iter()
            .any(|key| wire.contains_key(*key));
        let native_session = if control_blocked {
            None
        } else {
            wire.get("native_session")
                .and_then(Value::as_object)
                .map(|session| NativeStaffSession {
                    supervised: session.get("supervised").and_then(Value::as_bool),
                    phase: session
                        .get("phase")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    turn: session.get("turn").and_then(Value::as_u64),
                    writable: session
                        .get("sandbox")
                        .and_then(|sandbox| sandbox.get("writable"))
                        .and_then(Value::as_bool),
                    stop_reason: session
                        .get("stop_reason")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                })
        };
        Ok(Self {
            execution_classification,
            native_session,
        })
    }
}

impl RunStatus {
    /// A supervised native turn boundary is still canonically Working. This
    /// observation says nothing about the question, approval or authority to send.
    #[must_use]
    pub fn supervised_native_waiting_turn(&self) -> Option<u64> {
        let session = self.native.native_session.as_ref()?;
        let projection = self.read_projection.as_ref()?;
        if self.state != RunState::Working
            || self.closure_kind.as_deref() == Some("partial")
            || self.revision.is_none_or(|revision| revision == 0)
            || self.native.execution_classification.as_deref() != Some("managed_native_acp")
            || session.supervised != Some(true)
            || session.phase.as_deref() != Some("awaiting_instruction")
            || projection
                .get("execution_state")
                .and_then(serde_json::Value::as_str)
                != Some("running")
            || projection
                .get("control_state")
                .and_then(serde_json::Value::as_str)
                != Some("available")
        {
            return None;
        }
        session.turn.filter(|turn| *turn > 0)
    }

    /// The revision at which a run that cannot change files has delivered its
    /// report and only waits to be closed. Tachi counts that wait against the
    /// run's lifetime, so an unclosed run ends as failed. `None` unless every
    /// fact is explicit.
    #[must_use]
    pub fn finished_read_only_report(&self) -> Option<u64> {
        self.supervised_native_waiting_turn()?;
        let session = self.native.native_session.as_ref()?;
        // Codex reports `completed`, ACP harnesses report `end_turn`.
        let ended = matches!(
            session.stop_reason.as_deref(),
            Some("completed" | "end_turn")
        );
        (session.writable == Some(false) && ended)
            .then_some(self.revision)
            .flatten()
    }

    /// True when Tachi will not move this run any further: completed,
    /// failed, canceled, or input-required with a partial closure.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        match self.state {
            RunState::Completed | RunState::Failed | RunState::Canceled => true,
            RunState::InputRequired => self.closure_kind.as_deref() == Some("partial"),
            _ => false,
        }
    }
}

/// A run's report (`result.md`), as far as Tachi serves it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunResult {
    /// Canonical execution state from the Staff result receipt, never a task projection.
    pub state: RunState,
    /// Canonical receipt served alongside the report.
    pub status: RunStatus,
    /// Legacy Task facade projection. Staff result reads leave this `None`;
    /// canonical execution state must not be substituted for an absent projection.
    pub task_state: Option<RunState>,
    /// Legacy Task state basis; absent on the Staff result path.
    pub state_basis: Option<String>,
    /// Legacy Task management projection; absent on the Staff result path.
    /// Same-receipt Staff recovery facts remain in `status.read_projection`.
    pub managed_run: Option<serde_json::Value>,
    /// Report text; `None` when the run has not written one.
    pub body: Option<String>,
    /// True when Tachi cut the report at its response cap.
    pub truncated: bool,
}

/// How far an accepted cancellation got.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelOutcome {
    /// Recorded; the run has not stopped yet.
    Requested,
    /// The run is stopped and canceled.
    Confirmed,
    /// Tachi could not prove the process stopped; the run is failed.
    TerminationUnconfirmed,
}

/// Tachi's cancellation receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CancelReceipt {
    /// What happened.
    pub outcome: CancelOutcome,
    /// Run state the receipt reports, when it reports one.
    pub state: Option<RunState>,
}

/// Tachi's receipt for an accepted revision-fenced `continue` action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContinueReceipt {
    /// Canonical run id.
    pub dispatch_id: String,
    /// Run state after accepting the continuation.
    pub state: RunState,
    /// Updated receipt revision, when Tachi reports one.
    #[serde(default)]
    pub status_revision: Option<u64>,
}

/// Tachi's receipt for an accepted `finish` action on a supervised run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishReceipt {
    /// Canonical run id.
    pub dispatch_id: String,
    /// Canonical state at acceptance; a live native run can still be Working.
    pub state: RunState,
    /// Updated receipt revision, when Tachi reports one.
    #[serde(default)]
    pub status_revision: Option<u64>,
}

/// Every way a `tachi_staff` call can fail.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TachiStaffError {
    /// Tachi is disabled, not configured, or not reachable. Delegation stops
    /// here; nothing is run locally instead.
    #[error("Tachi unavailable: {0}")]
    Unavailable(String),
    /// A start was sent, but no trustworthy receipt was received. It may have
    /// started; never retry this request automatically.
    #[error("Tachi submission outcome unknown: {0}")]
    SubmissionUnknown(String),
    /// Tachi answered and refused (validation, admission, unknown run, …).
    #[error("Tachi refused the request: {0}")]
    Refused(String),
    /// The harness name is not listed in `[tachi.harnesses]`.
    #[error("unknown harness `{0}`: not listed in [tachi.harnesses]")]
    UnknownHarness(String),
    /// Tachi cannot cancel this run (today: every CLI-backed run; only
    /// same-daemon managed-custom runs are cancellable).
    #[error("Tachi cannot cancel this run ({reason})")]
    CancelUnsupported { reason: String },
    /// `cancel` quoted a revision the run has moved past; read status again.
    #[error("stale status revision: expected {expected}, run is at {observed:?}")]
    StaleRevision {
        expected: u64,
        observed: Option<u64>,
    },
    /// Tachi answered with something this client cannot read.
    #[error("unreadable Tachi response: {0}")]
    Protocol(String),
}

impl Serialize for RunState {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_wire())
    }
}
