//! Foreground Scouts and direct archive reads in one parent turn draw from the same
//! ledger. A dropped future leaves its in-flight allowance charged: losing a
//! response does not prove the upstream did no work.

use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use reiclaw_api::model_provider::TokenUsage;
use reiclaw_api::subagent_v1::{SubAgentBudgetV1, SubAgentUsage};
use reiclaw_providers::reliable::ChatBudgetExhausted;

pub(super) const SPAWNS_PER_TURN: usize = 4;
// Preserve the total resources of the two original 32K-token, 16-action runs.
const TURN_TOKENS: u64 = 65_536;
const TURN_ACTIONS: u32 = 32;
const ATTEMPT_ALLOWANCE: u64 = TURN_TOKENS / SPAWNS_PER_TURN as u64;

#[derive(Default)]
struct ChildUsage {
    charged: u64,
    input: u64,
    output: u64,
    actions: u32,
}

#[derive(Default)]
pub(crate) struct ScoutPool {
    children: Mutex<Vec<ChildUsage>>,
}

tokio::task_local! { static POOL: Arc<ScoutPool>; }

pub(crate) async fn scope_scout_turn<F: std::future::Future>(future: F) -> F::Output {
    let pool = POOL.try_with(Arc::clone).unwrap_or_default();
    POOL.scope(pool, future).await
}

pub(crate) async fn scope_scout_turn_with<F: std::future::Future>(
    pool: Arc<ScoutPool>,
    future: F,
) -> F::Output {
    POOL.scope(pool, future).await
}

pub(super) struct ChildMeter {
    pool: Arc<ScoutPool>,
    index: usize,
    budget: SubAgentBudgetV1,
    start: Instant,
}

impl ChildMeter {
    pub fn admit(budget: SubAgentBudgetV1) -> Option<Self> {
        Self::in_pool(POOL.try_with(Arc::clone).ok()?, budget)
    }

    pub(super) fn in_pool(pool: Arc<ScoutPool>, budget: SubAgentBudgetV1) -> Option<Self> {
        let mut children = pool.children.lock();
        let index = children.len();
        if index >= SPAWNS_PER_TURN {
            return None;
        }
        children.push(ChildUsage::default());
        drop(children);
        Some(Self {
            pool,
            index,
            budget,
            start: Instant::now(),
        })
    }

    pub fn remaining_time(&self) -> Duration {
        Duration::from_secs(self.budget.time_limit_secs).saturating_sub(self.start.elapsed())
    }

    pub fn time_exhausted(&self) -> bool {
        self.remaining_time().is_zero()
    }

    fn remaining_tokens(&self, children: &[ChildUsage]) -> u64 {
        let charged = children
            .iter()
            .fold(0_u64, |n, c| n.saturating_add(c.charged));
        TURN_TOKENS.saturating_sub(charged).min(
            self.budget
                .max_tokens
                .saturating_sub(children[self.index].charged),
        )
    }

    fn may_act(&self, children: &[ChildUsage]) -> bool {
        !self.time_exhausted()
            && children[self.index].actions < self.budget.max_actions
            && children.iter().map(|c| c.actions).sum::<u32>() < TURN_ACTIONS
            && self.remaining_tokens(children) != 0
    }

    pub fn tokens_exhausted(&self) -> bool {
        self.remaining_tokens(&self.pool.children.lock()) == 0
    }

    pub fn exhausted(&self) -> bool {
        !self.may_act(&self.pool.children.lock())
    }

    pub fn try_record_action(&self) -> bool {
        let mut children = self.pool.children.lock();
        if !self.may_act(&children) {
            return false;
        }
        children[self.index].actions += 1;
        true
    }

    pub fn reserve_attempt(&self) -> Result<u64, ChatBudgetExhausted> {
        let mut children = self.pool.children.lock();
        if !self.may_act(&children) {
            return Err(ChatBudgetExhausted);
        }
        let held = self.remaining_tokens(&children).min(ATTEMPT_ALLOWANCE);
        let child = &mut children[self.index];
        child.actions += 1;
        child.charged += held;
        Ok(held)
    }

    /// A complete receipt replaces its reservation. A missing counter keeps
    /// the allowance, and any known usage above it is charged as well.
    pub fn settle(&self, held: u64, usage: Option<&TokenUsage>) -> bool {
        let Some(usage) = usage else { return false };
        let input = usage.input_tokens.unwrap_or(0);
        let output = usage.output_tokens.unwrap_or(0);
        let known = input.saturating_add(output);
        let complete = usage.input_tokens.is_some() && usage.output_tokens.is_some();
        let mut children = self.pool.children.lock();
        let child = &mut children[self.index];
        child.input = child.input.saturating_add(input);
        child.output = child.output.saturating_add(output);
        let charge = if complete { known } else { known.max(held) };
        child.charged = child.charged.saturating_sub(held).saturating_add(charge);
        complete && known <= held && child.charged <= self.budget.max_tokens
    }

    pub fn usage(&self) -> SubAgentUsage {
        let children = self.pool.children.lock();
        let child = &children[self.index];
        SubAgentUsage {
            elapsed_ms: self.start.elapsed().as_millis() as u64,
            tokens_in: child.input,
            tokens_out: child.output,
            actions: child.actions,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subagent_v1::scout::SCOUT_BUDGET;

    #[tokio::test]
    async fn concurrent_reservations_consume_disjoint_credit_across_steering_rounds() {
        let pool = Arc::default();
        let reserve = || async {
            let child = ChildMeter::admit(SCOUT_BUDGET).unwrap();
            let held = child.reserve_attempt().unwrap();
            (child, held)
        };
        let ((a, first), (b, second), (c, _), (d, _)) =
            scope_scout_turn_with(Arc::clone(&pool), async {
                tokio::join!(reserve(), reserve(), reserve(), reserve())
            })
            .await;
        assert_eq!(first, ATTEMPT_ALLOWANCE);
        assert!(a.reserve_attempt().is_err());
        assert!(b.reserve_attempt().is_err());
        assert!(!c.try_record_action());
        assert!(!a.settle(first, None));
        assert!(!b.settle(
            second,
            Some(&TokenUsage {
                input_tokens: Some(30),
                ..Default::default()
            })
        ));
        assert!(d.reserve_attempt().is_err());
        scope_scout_turn_with(
            pool,
            scope_scout_turn(async {
                assert!(ChildMeter::admit(SCOUT_BUDGET).is_none());
            }),
        )
        .await;
        assert_eq!(b.usage().tokens_in, 30);
    }

    #[test]
    fn full_receipts_only_refund_unused_credit_and_reads_share_the_action_ceiling() {
        let pool = Arc::default();
        let a = ChildMeter::in_pool(Arc::clone(&pool), SCOUT_BUDGET).unwrap();
        let b = ChildMeter::in_pool(Arc::clone(&pool), SCOUT_BUDGET).unwrap();
        let c = ChildMeter::in_pool(pool, SCOUT_BUDGET).unwrap();
        let held = a.reserve_attempt().unwrap();
        let usage = TokenUsage {
            input_tokens: Some(20),
            output_tokens: Some(30),
            ..Default::default()
        };
        assert!(a.settle(held, Some(&usage)));
        assert_eq!(a.usage().actions, 1);
        for _ in 1..SCOUT_BUDGET.max_actions {
            assert!(a.try_record_action());
        }
        for _ in 0..SCOUT_BUDGET.max_actions {
            assert!(b.try_record_action());
        }
        assert!(c.reserve_attempt().is_err());
        assert!(!c.try_record_action());
    }
}
