//! A single opaque read position in Cron's existing jobs.db. Keep it
//! independent of deletable cron_jobs and pruned run history. Hyperion
//! owns the unique event IDs, their ordering and the events themselves.
use super::{
    Config, Timestamp, Uuid, apply_last_run_state, format_rfc3339, insert_run_and_prune, params,
    with_existing_initialized_connection,
};
use crate::cron::{CronJob, hyperion::delivery::Notice};
use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior};

pub(in crate::cron) struct Pending {
    pub(in crate::cron) cursor: String,
    generation: String,
}

pub(in crate::cron) struct Claim {
    started: Timestamp,
    run: i64,
}

pub(in crate::cron) fn request(config: &Config, initial_cursor: &str) -> Result<()> {
    with_existing_initialized_connection(config, |conn| {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS hyperion_checkpoint (
                singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                cursor TEXT NOT NULL, requested TEXT, handoff TEXT
            );",
        )?;
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('hyperion_checkpoint') WHERE name='handoff')",
            [], |row| row.get::<_,bool>(0),
        )? {
            tx.execute("ALTER TABLE hyperion_checkpoint ADD COLUMN handoff TEXT", [])?;
        }
        // Never reset a committed cursor. A hint during a read must leave
        // work outstanding, even if that read returns an empty page.
        tx.execute(
            "INSERT INTO hyperion_checkpoint(singleton, cursor, requested) VALUES(1, ?1, ?2)
             ON CONFLICT(singleton) DO UPDATE SET requested = excluded.requested",
            params![initial_cursor, Uuid::new_v4().to_string()],
        )?;
        tx.commit()?;
        Ok(())
    })?
    .context("Cron storage is unavailable")
}

pub(in crate::cron) fn pending(config: &Config) -> Result<Option<Pending>> {
    with_existing_initialized_connection(config, |conn| {
        Ok(conn
            .query_row(
                "SELECT cursor, requested FROM hyperion_checkpoint
             WHERE singleton = 1 AND requested IS NOT NULL",
                [],
                |row| {
                    Ok(Pending {
                        cursor: row.get(0)?,
                        generation: row.get(1)?,
                    })
                },
            )
            .optional()?)
    })?
    .context("Cron storage is unavailable")
}

// Hold the Cron writer while claiming or enqueuing in the outbox. A pause
// or an edit must be ordered with respect to the exact delivery reservation.
fn active(tx: &Transaction<'_>, job: &CronJob) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM cron_jobs WHERE id = ?1 AND agent_alias = ?2
         AND source = 'declarative' AND enabled = 1 AND job_type = 'agent'
         AND uses_memory = 0 AND session_target = 'isolated' AND delete_after_run = 0
         AND prompt IS ?3 AND model IS ?4 AND name IS ?5 AND allowed_tools IS ?6
         AND delivery = ?7)",
        params![
            job.id,
            job.agent_alias,
            job.prompt,
            job.model,
            job.name,
            super::encode_allowed_tools(job.allowed_tools.as_ref())?,
            serde_json::to_string(&job.delivery)?,
        ],
        |row| row.get(0),
    )?)
}

pub(in crate::cron) fn with_current_job(
    config: &Config,
    job: &CronJob,
    action: impl FnOnce() -> Result<bool>,
) -> Result<bool> {
    with_existing_initialized_connection(config, |conn| {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        let claimed = active(&tx, job)? && action()?;
        tx.commit()?;
        Ok(claimed)
    })?
    .context("Cron storage is unavailable")
}

pub(in crate::cron) fn handoff(config: &Config) -> Result<Option<String>> {
    with_existing_initialized_connection(config, |conn| {
        Ok(conn.query_row(
            "SELECT handoff FROM hyperion_checkpoint WHERE singleton = 1",
            [],
            |row| row.get(0),
        )?)
    })?
    .context("Cron storage is unavailable")
}

// The outbox and Cron have independent commits. On process loss after
// enqueue, the same source event and deadline resolve to the existing row.
// Never rely on retention of a prunable cron_runs row for delivery.
pub(in crate::cron) fn transfer(
    config: &Config,
    job: &CronJob,
    expected: &str,
    enqueue: impl FnOnce(&Notice) -> Result<&'static str>,
) -> Result<()> {
    with_existing_initialized_connection(config, |conn| {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        if tx.execute(
            "UPDATE hyperion_checkpoint SET handoff = NULL WHERE singleton = 1 AND handoff = ?1",
            [expected],
        )? == 0
        {
            return Ok(());
        }
        ensure!(active(&tx, job)?, "Hyperion delivery binding changed");
        let (run, notice): (i64, Notice) = serde_json::from_str(expected)?;
        let status = enqueue(&notice)?;
        tx.execute(
            "UPDATE cron_runs SET delivery_status=?1 WHERE id=?2 AND delivery_status='pending'",
            params![status, run],
        )?;
        tx.commit()?;
        Ok(())
    })?
    .context("Cron storage is unavailable")
}

// An eligible event advances together with its in-flight receipt. A crash
// after commit leaves an explicit unknown outcome, never a second turn.
// A stale reader or a busy/paused job must not consume the event.
pub(in crate::cron) fn advance(
    config: &Config,
    pending: &Pending,
    next: &str,
    more: bool,
    turn: Option<(&CronJob, &str, Option<&Notice>)>,
) -> Result<Option<Claim>> {
    with_existing_initialized_connection(config, |conn| {
        let tx = conn.unchecked_transaction()?;
        if tx.execute(
            "UPDATE hyperion_checkpoint SET cursor = ?1,
                requested = CASE WHEN ?2 = 0 AND requested = ?3 THEN NULL ELSE requested END
             WHERE singleton = 1 AND cursor = ?4 AND requested IS NOT NULL AND handoff IS NULL",
            params![next, more, pending.generation, pending.cursor],
        )? != 1
        {
            return Ok(None);
        }
        let claim = if let Some((job, reference, notice)) = turn {
            let started = Timestamp::now();
            if !active(&tx, job)?
                || tx.execute(
                    "UPDATE cron_jobs SET locked_at = ?1 WHERE id = ?2 AND locked_at IS NULL",
                    params![format_rfc3339(started), job.id],
                )? != 1
            {
                return Ok(None);
            }
            insert_run_and_prune(
                &tx,
                config,
                &job.id,
                started,
                started,
                "unknown",
                Some(reference),
                0,
                Some("unknown"),
                Some(if notice.is_some() {
                    "pending"
                } else {
                    "not_requested"
                }),
            )?;
            let run = tx.last_insert_rowid();
            ensure!(
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM cron_runs WHERE id = ?1)",
                    [run],
                    |row| row.get::<_, bool>(0)
                )?,
                "Cron history pruned the new Hyperion receipt"
            );
            if let Some(notice) = notice {
                tx.execute(
                    "UPDATE hyperion_checkpoint SET handoff = ?1 WHERE singleton = 1",
                    [serde_json::to_string(&(run, notice))?],
                )?;
            }
            Some(Claim { started, run })
        } else {
            None
        };
        tx.commit()?;
        Ok(claim)
    })?
    .context("Cron storage is unavailable")
}

pub(in crate::cron) fn complete(
    config: &Config,
    job: &CronJob,
    claim: Claim,
    reference: &str,
    succeeded: bool,
) -> Result<()> {
    with_existing_initialized_connection(config, |conn| {
        let tx = conn.unchecked_transaction()?;
        let end = Timestamp::now();
        let status = if succeeded { "ok" } else { "error" };
        ensure!(tx.execute(
            "UPDATE cron_runs SET finished_at = ?1, status = ?2, execution_status = ?6, duration_ms = ?3
             WHERE id = ?4 AND job_id = ?5 AND status = 'unknown'",
            params![format_rfc3339(end), status,
                    end.as_millisecond().saturating_sub(claim.started.as_millisecond()).max(0),
                    claim.run, job.id, if succeeded { "success" } else { "failed" }],
        )? == 1, "Missing Hyperion receipt");
        if tx.execute(
            "UPDATE cron_jobs SET locked_at = NULL WHERE id = ?1 AND locked_at = ?2",
            params![job.id, format_rfc3339(claim.started)],
        )? == 1 {
            apply_last_run_state(&tx, &job.id, end, status, reference)?;
        }
        tx.commit()?;
        Ok(())
    })?
    .context("Cron storage is unavailable")
}
