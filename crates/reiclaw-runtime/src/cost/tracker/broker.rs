//! Append-only admission and authoritative settlement in the ordinary cost ledger.
use super::*;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};

#[derive(Serialize, Deserialize)]
pub(super) struct Admission {
    id: String,
    model: String,
    session_id: String,
    agent_alias: Option<String>,
    task_id: Option<String>,
    #[serde(with = "reiclaw_api::time::serde")]
    timestamp: jiff::Timestamp,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum LedgerRow {
    Usage(CostRecord),
    Pending { broker_pending: Admission },
}

impl Admission {
    fn into_unknown(self) -> CostRecord {
        CostRecord {
            id: self.id,
            session_id: self.session_id,
            agent_alias: self.agent_alias,
            task_id: self.task_id,
            usage: TokenUsage {
                model: self.model,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                total_tokens: 0,
                pricing_available: false,
                cost_usd: 0.0,
                timestamp: self.timestamp,
            },
        }
    }
}

pub(super) fn is_unsettled(record: &CostRecord) -> bool {
    record.id.starts_with("tachi:") && !record.usage.pricing_available
}

pub(super) fn project(
    row: LedgerRow,
    pending: &mut HashMap<String, Admission>,
    on_record: &mut impl FnMut(CostRecord),
) {
    match row {
        LedgerRow::Usage(record) => {
            pending.remove(&record.id);
            on_record(record);
        }
        LedgerRow::Pending { broker_pending } => {
            pending.insert(broker_pending.id.clone(), broker_pending);
        }
    }
}

pub(super) fn project_remaining(
    pending: HashMap<String, Admission>,
    on_record: impl FnMut(CostRecord),
) {
    pending
        .into_values()
        .map(Admission::into_unknown)
        .for_each(on_record);
}

impl CostTracker {
    /// Correlate a possible upstream attempt before sending. The local policy
    /// applies to accrued spend. No price estimate or per-call cap is created.
    pub fn reserve_broker_call(
        &self,
        id: &str,
        model: &str,
        agent: Option<&str>,
        task_id: Option<&str>,
    ) -> Result<()> {
        let config = self.config_snapshot();
        let mut storage = self.lock_storage();
        let mut file = storage.writer()?;
        let key = format!("tachi:{id}");
        if storage.find_broker_record(&key)?.is_some() {
            anyhow::bail!("Tachi invocation was already recorded");
        }
        if config.enabled {
            let (day, month) = storage.get_aggregated_costs()?;
            anyhow::ensure!(
                day <= config.daily_limit_usd && month <= config.monthly_limit_usd,
                "Tachi inference would exceed the existing cost tracking limits"
            );
        }
        let row = LedgerRow::Pending {
            broker_pending: Admission {
                id: key,
                model: model.to_owned(),
                session_id: self.session_id.clone(),
                agent_alias: agent.filter(|_| config.track_per_agent).map(str::to_owned),
                task_id: task_id.map(str::to_owned),
                timestamp: jiff::Timestamp::now(),
            },
        };
        CostStorage::append(&mut file, &row)?;
        storage.aggregates_current = false;
        Ok(())
    }

    /// Settle actual input tokens, output tokens and micro-USD. An absent
    /// authoritative cost leaves the admission unresolved and correctable.
    pub fn settle_broker_call(&self, id: &str, actual: Option<(u64, u64, u64)>) -> Result<bool> {
        self.settle_recorded_call(id, actual, true)
    }

    /// Historical calls may predate cost tracking. Reconcile only a recorded
    /// admission, preserving the attribution and period of the original call.
    pub fn settle_prior_broker_call(
        &self,
        id: &str,
        actual: Option<(u64, u64, u64)>,
    ) -> Result<()> {
        self.settle_recorded_call(id, actual, false).map(|_| ())
    }

    fn settle_recorded_call(
        &self,
        id: &str,
        actual: Option<(u64, u64, u64)>,
        require_admission: bool,
    ) -> Result<bool> {
        let Some((input, output, micros)) = actual else {
            return Ok(false);
        };
        let mut storage = self.lock_storage();
        if !require_admission && !storage.path.try_exists()? {
            return Ok(false);
        }
        let mut file = storage.writer()?;
        let Some(mut record) = storage.find_broker_record(&format!("tachi:{id}"))? else {
            anyhow::ensure!(
                !require_admission,
                "No cost admission for the Tachi invocation"
            );
            return Ok(false);
        };
        let usd = micros as f64 / 1_000_000.0;
        if record.usage.pricing_available {
            anyhow::ensure!(
                (
                    record.usage.input_tokens,
                    record.usage.output_tokens,
                    record.usage.cost_usd
                ) == (input, output, usd),
                "Tachi settlement conflicts with the recorded receipt"
            );
            return Ok(false);
        }
        record.usage.input_tokens = input;
        record.usage.output_tokens = output;
        record.usage.total_tokens = input
            .checked_add(output)
            .context("Invalid Tachi token total")?;
        record.usage.cost_usd = usd;
        record.usage.pricing_available = true;
        CostStorage::append(&mut file, &record)?;
        storage.aggregates_current = false;
        if record.session_id == self.session_id {
            let mut totals = self.lock_session_totals();
            let bucket = totals.entry(record.agent_alias).or_default();
            bucket.cost_usd += usd;
            bucket.total_tokens += record.usage.total_tokens;
            bucket.request_count += 1;
        }
        Ok(true)
    }
}

impl CostStorage {
    fn find_broker_record(&self, id: &str) -> Result<Option<CostRecord>> {
        let mut found = None;
        self.for_each_record(|record| {
            if record.id == id {
                found = Some(record);
            }
        })?;
        Ok(found)
    }

    pub(super) fn writer(&self) -> Result<File> {
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&self.path)?;
        file.lock().context("Lock cost ledger for writing")?;
        Ok(file)
    }

    pub(super) fn append(file: &mut File, row: &impl Serialize) -> Result<()> {
        // A previous writer may have died between bytes. Preserve that tail
        // for the existing corruption report and keep the new row readable.
        let mut line = Vec::new();
        if file.metadata()?.len() > 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            file.read_exact(&mut last)?;
            if last != [b'\n'] {
                line.push(b'\n');
            }
        }
        serde_json::to_writer(&mut line, row)?;
        line.push(b'\n');
        file.write_all(&line)?;
        file.sync_all().context("Sync cost ledger")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn broker_pending_cost_survives_restart_and_reconciles_once() {
        let dir = TempDir::new().unwrap();
        let mut cfg = CostConfig::default();
        let first = CostTracker::new(cfg.clone(), dir.path()).unwrap();
        fs::write(
            resolve_storage_path(dir.path()).unwrap(),
            b"truncated ledger tail",
        )
        .unwrap();
        first
            .reserve_broker_call("fixture", "enrolled", Some("default"), None)
            .unwrap();
        drop(first);
        let tracker = CostTracker::new(cfg.clone(), dir.path()).unwrap();
        assert!(!tracker.settle_broker_call("fixture", None).unwrap());
        assert_eq!(tracker.get_summary().unwrap().unsettled_broker_calls, 1);
        assert!(matches!(
            tracker.check_budget(0.0).unwrap(),
            BudgetCheck::Allowed
        ));
        assert!(
            fs::read(resolve_storage_path(dir.path()).unwrap())
                .unwrap()
                .starts_with(b"truncated ledger tail\n{")
        );

        let peer = CostTracker::new(cfg.clone(), dir.path()).unwrap();
        std::thread::scope(|scope| {
            let a = scope.spawn(|| {
                tracker
                    .settle_broker_call("fixture", Some((12, 5, 250_000)))
                    .unwrap()
            });
            let b = scope.spawn(|| {
                peer.settle_broker_call("fixture", Some((12, 5, 250_000)))
                    .unwrap()
            });
            assert_ne!(a.join().unwrap(), b.join().unwrap());
        });
        tracker
            .settle_prior_broker_call("fixture", Some((12, 5, 250_000)))
            .unwrap();
        assert!(
            tracker
                .settle_prior_broker_call("fixture", Some((12, 7, 250_000)))
                .is_err()
        );
        tracker
            .settle_prior_broker_call("untracked", Some((9, 4, 100)))
            .unwrap();
        assert!(
            tracker
                .settle_broker_call("untracked", Some((9, 4, 100)))
                .is_err()
        );
        let report = tracker.get_summary_in_bounds(None, None).unwrap();
        assert_eq!(report.request_count, 1);
        assert_eq!(report.rejected_records, 1);
        assert_eq!(report.unsettled_broker_calls, 0);
        assert_eq!(report.daily_cost_usd, 0.25);
        assert_eq!(report.total_tokens, 17);
        assert!(
            tracker
                .settle_broker_call("fixture", Some((12, 6, 250_000)))
                .is_err()
        );
        cfg.daily_limit_usd = 0.2;
        tracker.update_config(cfg);
        assert!(
            tracker
                .reserve_broker_call("new", "enrolled", None, None)
                .is_err()
        );
    }

    #[test]
    fn unresolved_call_keeps_existing_accrued_cost_policy() {
        let dir = TempDir::new().unwrap();
        let mut config = CostConfig {
            enforcement: reiclaw_config::schema::CostEnforcementConfig {
                mode: "block".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let tracker = CostTracker::new(config.clone(), dir.path()).unwrap();
        tracker
            .reserve_broker_call("a", "enrolled", None, None)
            .unwrap();
        tracker
            .reserve_broker_call("b", "enrolled", None, None)
            .unwrap();
        assert!(matches!(
            tracker.check_budget(0.0).unwrap(),
            BudgetCheck::Allowed
        ));
        tracker
            .settle_broker_call("b", Some((10, 2, 250_000)))
            .unwrap();
        config.daily_limit_usd = 0.2;
        tracker.update_config(config);
        assert!(matches!(
            tracker.check_budget(0.0).unwrap(),
            BudgetCheck::Exceeded {
                period: UsagePeriod::Day,
                ..
            }
        ));
        assert!(
            tracker
                .reserve_broker_call("c", "enrolled", None, None)
                .is_err()
        );
        let report = tracker.get_summary_in_bounds(None, None).unwrap();
        assert_eq!(report.unsettled_broker_calls, 1);
        assert_eq!(report.request_count, 2);
        assert_eq!(report.rejected_records, 0);
        let ledger = fs::read_to_string(resolve_storage_path(dir.path()).unwrap()).unwrap();
        assert!(!ledger.lines().next().unwrap().contains("cost_usd"));
    }
}
