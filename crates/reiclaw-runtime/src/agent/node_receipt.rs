//! Evidence for a WS turn only. Neither these IDs nor the presence of a
//! receipt authorize a tool call. Arguments, replies and provider-supplied
//! call IDs never enter the operator projection.
use crate::approval::store::AuditDecision;
pub use reiclaw_log::node_receipt::Stage;
use reiclaw_log::node_receipt::{Receipt, record};
use sha2::{Digest, Sha256};
use std::{cell::RefCell, future::Future};

struct Turn {
    agent: String,
    session_sha256: String,
    turn_id: String,
}

tokio::task_local! {
    static TURN: Turn;
    // One runtime run may restart the provider iteration counter after steering.
    pub(super) static STEERING_ROUND: usize;
    static CALL: RefCell<Receipt>;
}

pub fn digest(id: &str) -> String {
    hex::encode(Sha256::digest(id.as_bytes()))
}

pub async fn scope_turn<F: Future>(
    agent: &str,
    session: &str,
    turn_id: &str,
    work: F,
) -> F::Output {
    TURN.scope(
        Turn {
            agent: agent.to_owned(),
            session_sha256: digest(session),
            turn_id: turn_id.to_owned(),
        },
        work,
    )
    .await
}

fn node(name: &str) -> Option<(&str, &str)> {
    let (device, cap) = name.strip_prefix("node:")?.split_once(':')?;
    // IDs are issued as canonical UUIDs by the identity store. Do not
    // persist arbitrary model text in a fabricated tool name.
    let id = uuid::Uuid::parse_str(device).ok()?;
    (id.to_string() == device && reiclaw_api::node_capability::invocable(cap).is_some())
        .then_some((device, cap))
}

pub(crate) async fn scope_call<F: Future>(
    run_id: &str,
    iteration: usize,
    index: usize,
    name: &str,
    tool_call_id: &str,
    work: F,
) -> F::Output {
    let Some((device, capability)) = node(name) else {
        return work.await;
    };
    let Ok(steering_round) = STEERING_ROUND.try_with(|round| *round) else {
        return work.await;
    };
    let Ok(metadata) = TURN.try_with(|turn| Receipt {
        turn_id: turn.turn_id.clone(),
        agent: turn.agent.clone(),
        session_sha256: turn.session_sha256.clone(),
        run_id: run_id.to_owned(),
        steering_round,
        iteration,
        index,
        tool_call_sha256: digest(tool_call_id),
        device: device.into(),
        capability: capability.into(),
        stage: Stage::Prompted,
        approval_id: None,
        connection_id: None,
        revision: None,
        call_id: None,
    }) else {
        return work.await;
    };
    CALL.scope(RefCell::new(metadata), work).await
}

pub fn record_prompt(name: &str, id: &str) {
    let _ = CALL.try_with(|slot| {
        let mut call = slot.borrow_mut();
        if node(name) == Some((&call.device, &call.capability)) {
            call.approval_id = Some(id.into());
            record(&call);
        }
    });
}

pub(crate) fn record_decision(decision: AuditDecision) {
    let _ = CALL.try_with(|slot| {
        let mut call = slot.borrow_mut();
        call.stage = match decision {
            AuditDecision::Granted => Stage::Granted,
            AuditDecision::Denied => Stage::Denied,
            AuditDecision::TimedOut => Stage::TimedOut,
            _ => return,
        };
        record(&call);
    });
}

/// A pending invocation outlives the task that queued it. Capture the
/// originating slot once, never infer a turn from the socket that replies.
#[derive(Clone)]
pub struct Invocation(Receipt);

impl Invocation {
    pub fn capture(
        device: &str,
        cap: &str,
        connection_id: &str,
        revision: u64,
        call_id: &str,
    ) -> Option<Self> {
        let mut call = CALL.try_with(|slot| slot.borrow().clone()).ok()?;
        if device != call.device || cap != call.capability {
            return None;
        }
        call.connection_id = Some(connection_id.to_owned());
        call.revision = Some(revision);
        call.call_id = Some(call_id.to_owned());
        Some(Self(call))
    }

    pub fn record(&self, stage: Stage) {
        let mut receipt = self.0.clone();
        receipt.stage = stage;
        record(&receipt);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scopes_follow_the_slot_not_reused_provider_ids_or_the_completing_task() {
        let device = uuid::Uuid::new_v4().to_string();
        let name = format!("node:{device}:system.info");
        assert!(node("node:synthetic-private:system.info").is_none());
        let capture = || async {
            tokio::task::yield_now().await;
            assert!(Invocation::capture(&device, "test.echo", "ws", 1, "call").is_none());
            Invocation::capture(&device, "system.info", "ws", 1, "call")
        };
        assert!(
            scope_call("run", 1, 0, &name, "private", capture())
                .await
                .is_none()
        );
        let (a, b, c) = scope_turn("owner", "private-chat", "turn", async {
            let first = || scope_call("run", 0, 0, &name, "private", capture());
            let (a, b) = STEERING_ROUND
                .scope(0, async {
                    tokio::join!(
                        first(),
                        scope_call("run", 0, 4, &name, "private", capture())
                    )
                })
                .await;
            let c = STEERING_ROUND.scope(1, first()).await;
            (a.unwrap().0, b.unwrap().0, c.unwrap().0)
        })
        .await;
        let slot = |r: &Receipt| (r.steering_round, r.iteration, r.index);
        assert_eq!(
            [slot(&a), slot(&b), slot(&c)],
            [(0, 0, 0), (0, 0, 4), (1, 0, 0)]
        );
        assert_eq!(a.run_id, c.run_id);
        assert_eq!(a.tool_call_sha256, c.tool_call_sha256);
        assert_eq!(a.tool_call_sha256, b.tool_call_sha256);
        assert_eq!(a.session_sha256, digest("private-chat"));
        assert!(!serde_json::to_string(&a).unwrap().contains("private"));
        assert!(capture().await.is_none());
    }
}
