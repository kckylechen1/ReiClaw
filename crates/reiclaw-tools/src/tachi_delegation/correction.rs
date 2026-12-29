//! Private approval for a supervised next turn or a research brief. Live policy
//! and a redeemed approval belong to the same foreground turn. Neither can
//! be supplied by the model, restored from history, or inherited by a worker.
use super::*;
pub use reiclaw_api::delegation_request::is_operator_instruction as is_correction;
use reiclaw_api::delegation_request::{CONFIRM_OPERATOR_INSTRUCTION, DelegationOrigin};
use reiclaw_api::review::{OWNER_CORRECTION_CONTEXT, UserMessageSource};
use reiclaw_infra::session_sqlite::{DispatchBindingRow, ProxyContinuationAdmission};
use std::cell::RefCell;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NextTurn {
    request_id: String,
    task: String,
    continue_at_revision: u64,
}

struct Observation {
    db: Arc<SqliteSessionBackend>,
    row: DispatchBindingRow,
    origin: DelegationOrigin,
    revision: u64,
    route: String,
}

enum Target {
    Next(Arc<Observation>),
    Research {
        alias: String,
        harness: String,
        route: String,
        origin: DelegationOrigin,
    },
}

impl Target {
    fn current(&self) -> bool {
        match self {
            Self::Next(seen) => seen.current(),
            Self::Research {
                alias,
                harness,
                route,
                origin,
            } => {
                source(alias, route).as_ref() == Some(origin)
                    && TURN
                        .try_with(|turn| {
                            (turn.research_route)(alias, harness).as_ref() == Some(route)
                        })
                        .unwrap_or(false)
            }
        }
    }
}

enum State {
    Empty,
    Observed(Arc<Observation>),
    Prompted(Arc<Target>, String),
    Approved(Arc<Target>, String),
    Spent,
}

type LivePolicy = dyn Fn(&str, &str) -> bool + Send + Sync;

type ResearchRoute = dyn Fn(&str, &str) -> Option<String> + Send + Sync;

struct Turn {
    allowed: Box<LivePolicy>,
    state: RefCell<State>,
    first_start_is_research: std::cell::OnceCell<bool>,
    research_route: Box<ResearchRoute>,
}

tokio::task_local! {
    static TURN: Turn;
}

/// The paired WS gateway supplies a non-spending check of current permissions,
/// emergency stop, approval route and the configured Staff endpoint.
pub async fn scope<F: std::future::Future>(
    allowed: impl Fn(&str, &str) -> bool + Send + Sync + 'static,
    future: F,
) -> F::Output {
    scope_with_research(allowed, |_, _| None, future).await
}

/// Use the same foreground source and live policy for a bounded gathering job.
/// The profile mapping is checked again at each HTTP write, including after preflight.
pub async fn scope_with_research<F: std::future::Future>(
    allowed: impl Fn(&str, &str) -> bool + Send + Sync + 'static,
    research_route: impl Fn(&str, &str) -> Option<String> + Send + Sync + 'static,
    future: F,
) -> F::Output {
    TURN.scope(
        Turn {
            allowed: Box::new(allowed),
            research_route: Box::new(research_route),
            state: RefCell::new(State::Empty),
            first_start_is_research: std::cell::OnceCell::new(),
        },
        CONFIRM_OPERATOR_INSTRUCTION.scope(confirm, future),
    )
    .await
}

/// Reserve the kind of start at the approval gate, before even a denied
/// prompt. A later model call cannot drop the brief and switch harnesses.
/// Ordinary turns keep their existing approval policy.
pub fn admit_start(args: &Value) -> bool {
    let research = args.get("research").is_some();
    TURN.try_with(|turn| {
        let first = &turn.first_start_is_research;
        first.set(research).is_ok() || (!research && first.get() == Some(&false))
    })
    .unwrap_or(!research)
}

/// A rejected switch to ordinary work can repeat the private question.
pub fn research_turn() -> bool {
    TURN.try_with(|turn| turn.first_start_is_research.get() == Some(&true))
        .unwrap_or(false)
}

fn source(alias: &str, route: &str) -> Option<DelegationOrigin> {
    if !TURN
        .try_with(|turn| (turn.allowed)(alias, route))
        .unwrap_or(false)
    {
        return None;
    }
    let origin = DELEGATION_ORIGIN_CONTEXT
        .try_with(|resolve| resolve(alias))
        .ok()??;
    (matches!(origin.scope, DelegationOriginScope::SessionFacts { .. })
        && visible(&origin.session_key))
    .then_some(origin)
}

pub(super) fn research_grant(
    alias: &str,
    route: &str,
    args: &Value,
) -> Option<impl Fn() -> bool + Send + Sync + 'static + use<>> {
    let target = take(args)?;
    let Target::Research {
        alias: approved,
        route: admitted,
        ..
    } = target.as_ref()
    else {
        return None;
    };
    (alias == approved && route == admitted && target.current()).then_some(move || target.current())
}

fn visible(key: &str) -> bool {
    DELEGATION_SOURCE_FILTER
        .try_with(|filter| filter(key))
        .unwrap_or(false)
}

impl Observation {
    fn current(&self) -> bool {
        let row = &self.row;
        source(&row.agent_alias, &self.route).as_ref() == Some(&self.origin)
            && row
                .origin
                .as_ref()
                .is_some_and(|origin| visible(&origin.session_key))
            && self
                .db
                .operator_task_dispatch(
                    &row.agent_alias,
                    &self.origin,
                    &self.route,
                    &row.request_id,
                    &task_peers(),
                )
                .is_ok_and(|live| {
                    live.is_some_and(|live| {
                        live.rowid == row.rowid
                            && live.dispatch_id == row.dispatch_id
                            && live.origin == row.origin
                    })
                })
    }
}

fn waiting(status: &RunStatus) -> Option<(u64, u64)> {
    if status_indicates_auth_required(status) {
        return None;
    }
    Some((status.supervised_native_waiting_turn()?, status.revision?))
}

/// Only an explicit status read can offer the next turn. Observing a worker
/// yields no authority to act. The user must separately confirm the payload.
pub(super) fn observe(
    db: Arc<SqliteSessionBackend>,
    alias: &str,
    request_id: &str,
    route: &str,
    status: &RunStatus,
) -> Option<(&'static str, Value)> {
    TURN.try_with(|turn| {
        let mut state = turn.state.borrow_mut();
        if matches!(*state, State::Observed(_)) {
            *state = State::Empty;
        }
    })
    .ok()?;
    let origin = source(alias, route)?;
    let row = db
        .operator_task_dispatch(alias, &origin, route, request_id, &task_peers())
        .ok()??;
    if row.dispatch_id != status.dispatch_id || !visible(&row.origin.as_ref()?.session_key) {
        return None;
    }
    if let Some(blocker) = db
        .proxy_continuation_blocker(
            &row,
            status.revision.unwrap_or_default(),
            MAX_PROXY_CONTINUATIONS_PER_DISPATCH,
        )
        .ok()?
    {
        return matches!(blocker, ProxyContinuationAdmission::Unresolved)
            .then(|| ("instruction_outcome", json!("unresolved")));
    }
    let (turn_number, revision) = waiting(status)?;
    TURN.try_with(|turn| {
        let mut state = turn.state.borrow_mut();
        if !matches!(*state, State::Empty) {
            return None;
        }
        *state = State::Observed(Arc::new(Observation {
            db,
            row,
            origin,
            revision,
            route: route.to_owned(),
        }));
        Some((
            "next_turn",
            json!({
                "after_turn":turn_number,
                "continue_at_revision":revision,
                "approval_required":true
            }),
        ))
    })
    .ok()?
}

/// Resolve the paired owner before showing a private prompt. Corrections
/// require the exact instruction and reference observed in this turn.
pub fn approval_subject(args: &Value) -> Option<String> {
    let owner = OWNER_CORRECTION_CONTEXT
        .try_with(|resolve| resolve())
        .ok()??;
    if args.get("research").is_some() {
        let start: StartArgs = serde_json::from_value(args.clone()).ok()?;
        start.research.as_ref()?.prepare(&start).ok()?;
        let alias = owner.agent_alias;
        let harness = start.harness.trim().to_owned();
        let route = TURN
            .try_with(|turn| (turn.research_route)(&alias, &harness))
            .ok()??;
        let origin = source(&alias, &route)?;
        if owner.ingress.source != UserMessageSource::Operator
            || owner.session_key != origin.session_key
            || !valid_request_id(&start.request_id)
            || crate::tachi_admission::scan_text(&start.request_id).is_err()
        {
            return None;
        }
        let DelegationOriginScope::SessionFacts {
            operator_subject, ..
        } = &origin.scope
        else {
            return None;
        };
        let subject = operator_subject.clone();
        return TURN
            .try_with(|turn| {
                let mut state = turn.state.borrow_mut();
                if !matches!(*state, State::Empty | State::Observed(_)) {
                    return None;
                }
                *state = State::Prompted(
                    Arc::new(Target::Research {
                        alias,
                        harness,
                        route,
                        origin,
                    }),
                    hash(args),
                );
                Some(subject)
            })
            .ok()?;
    }
    let next: NextTurn = serde_json::from_value(args.clone()).ok()?;
    let observation = TURN
        .try_with(|turn| match &*turn.state.borrow() {
            State::Observed(seen) => Some(seen.clone()),
            _ => None,
        })
        .ok()??;
    if owner.ingress.source != UserMessageSource::Operator
        || owner.agent_alias != observation.row.agent_alias
        || owner.session_key != observation.origin.session_key
        || owner.ingress.text.trim() != next.task
        || next.request_id != observation.row.request_id
        || next.continue_at_revision != observation.revision
        || !valid_request_id(&next.request_id)
        || next.task.len() > MAX_TASK_CONTEXT_BRIEF_BYTES
        || crate::tachi_admission::scan_text(&next.request_id).is_err()
        || prepare_outbound_task_with_brief(&next.task, None).ok()? != next.task
        || reiclaw_providers::scrub_secret_patterns(&next.task) != next.task
        || !observation.current()
    {
        return None;
    }
    let DelegationOriginScope::SessionFacts {
        operator_subject, ..
    } = &observation.origin.scope
    else {
        return None;
    };
    let subject = operator_subject.clone();
    // Spend the prompt now. Denial, expiry or a second model attempt
    // cannot generate another question in this user turn.
    TURN.try_with(|turn| {
        *turn.state.borrow_mut() = State::Prompted(Arc::new(Target::Next(observation)), hash(args));
    })
    .ok()?;
    Some(subject)
}

/// Called only after the runtime has redeemed the one-shot grant. No approved
/// bit or call ID crosses the model/tool argument boundary.
fn confirm(args: &Value) -> bool {
    TURN.try_with(|turn| {
        let mut state = turn.state.borrow_mut();
        let State::Prompted(seen, digest) = &*state else {
            return false;
        };
        if *digest != hash(args) || !seen.current() {
            return false;
        }
        *state = State::Approved(seen.clone(), digest.clone());
        true
    })
    .unwrap_or(false)
}

fn take(args: &Value) -> Option<Arc<Target>> {
    TURN.try_with(|turn| {
        let mut state = turn.state.borrow_mut();
        let State::Approved(seen, digest) = &*state else {
            return None;
        };
        let approved = (*digest == hash(args)).then(|| seen.clone());
        *state = State::Spent;
        approved
    })
    .ok()?
}

pub(super) async fn execute(
    alias: &str,
    route: &str,
    args: Value,
    client: TachiStaffClient,
) -> anyhow::Result<ToolResult> {
    let denied = || {
        failure(
            "correction_denied",
            "A current paired operator and a fresh approval of this exact next turn are required. Do not start another task.",
        )
    };
    let approved = take(&args);
    let Some(Target::Next(seen)) = approved.as_deref() else {
        return Ok(denied());
    };
    let next: NextTurn = serde_json::from_value(args)?;
    let row = &seen.row;
    if alias != row.agent_alias || route != seen.route || !seen.current() {
        return Ok(denied());
    }
    let guard = seen.clone();
    let client = client.with_request_guard(move || guard.current());
    let status = match client.status(&row.dispatch_id).await {
        Ok(status) => status,
        Err(error) => return Ok(staff_failure(error)),
    };
    if waiting(&status).map(|(_, rev)| rev) != Some(seen.revision) {
        return Ok(failure(
            "stale_revision",
            "The worker is no longer waiting at that revision. Read status again. No instruction was sent.",
        ));
    }
    if !seen.current() {
        return Ok(denied());
    }
    let db = &seen.db;
    let unresolved = || {
        failure(
            "continuation_unresolved",
            "A next turn may have been sent. Reconcile in Tachi before another instruction. Never restart the task.",
        )
    };
    let reservation = match db.reserve_proxy_continuation(
        row,
        seen.revision,
        MAX_PROXY_CONTINUATIONS_PER_DISPATCH,
    )? {
        ProxyContinuationAdmission::Reserved(reservation) => reservation,
        ProxyContinuationAdmission::Unresolved => return Ok(unresolved()),
        ProxyContinuationAdmission::SourceUnavailable => return Ok(denied()),
        ProxyContinuationAdmission::CapExceeded { .. } => {
            return Ok(failure(
                "continuation_limit",
                "The continuation budget is exhausted. Review the original task in Tachi.",
            ));
        }
        ProxyContinuationAdmission::AlreadyRecorded { .. }
        | ProxyContinuationAdmission::StaleRevision { .. } => {
            return Ok(failure(
                "stale_revision",
                "This revision was already handled or superseded. No instruction was sent.",
            ));
        }
    };
    // A crash after reservation leaves the attempt blocked. Only proof that
    // the writer did not transmit can refund it, even on stale/refused errors.
    let result = client
        .continue_run(&row.dispatch_id, seen.revision, &next.task)
        .await;
    match result {
        Ok(receipt)
            if receipt.dispatch_id == row.dispatch_id
                && receipt
                    .status_revision
                    .is_none_or(|revision| revision > seen.revision) =>
        {
            if !matches!(db.settle_proxy_continuation(&reservation), Ok(true)) {
                return Ok(unresolved());
            }
            Ok(ToolResult::ok(json!({"request_id":row.request_id,
                "instruction_accepted":true, "receipt":receipt})))
        }
        Err(error @ TachiStaffError::Unavailable(_)) => {
            if !matches!(db.release_unsent_proxy_continuation(&reservation), Ok(true)) {
                return Ok(unresolved());
            }
            Ok(staff_failure(error))
        }
        _ => {
            // An unmodified reservation is itself a durable unresolved attempt.
            if !matches!(db.mark_proxy_continuation_unknown(&reservation), Ok(true)) {
                return Ok(failure(
                    "continuation_unresolved",
                    "Could not record the outcome. Reconcile the original task in Tachi. Never resend or restart it.",
                ));
            }
            Ok(unresolved())
        }
    }
}
