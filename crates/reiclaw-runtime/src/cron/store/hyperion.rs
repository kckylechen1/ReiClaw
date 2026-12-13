//! A single opaque read position in Cron's existing jobs.db. Keep it
//! independent of deletable cron_jobs and pruned run history. Hyperion
//! owns the unique event IDs, their ordering and the events themselves.
use super::{
    Config, Timestamp, Uuid, apply_last_run_state, format_rfc3339, insert_run_and_prune, params,
    with_existing_initialized_connection,
};
use crate::cron::CronJob;
use anyhow::{Context, Result, ensure};
use rusqlite::OptionalExtension;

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
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS hyperion_checkpoint (
                singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                cursor TEXT NOT NULL, requested TEXT
            );",
        )?;
        // Never reset a committed cursor. A hint during a read must leave
        // work outstanding, even if that read returns an empty page.
        conn.execute(
            "INSERT INTO hyperion_checkpoint(singleton, cursor, requested) VALUES(1, ?1, ?2)
             ON CONFLICT(singleton) DO UPDATE SET requested = excluded.requested",
            params![initial_cursor, Uuid::new_v4().to_string()],
        )?;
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

// An eligible event advances together with its in-flight receipt. A crash
// after commit leaves an explicit unknown outcome, never a second turn.
// A stale reader or a busy/paused job must not consume the event.
pub(in crate::cron) fn advance(
    config: &Config,
    pending: &Pending,
    next: &str,
    more: bool,
    turn: Option<(&CronJob, &str)>,
) -> Result<Option<Claim>> {
    with_existing_initialized_connection(config, |conn| {
        let tx = conn.unchecked_transaction()?;
        if tx.execute(
            "UPDATE hyperion_checkpoint SET cursor = ?1,
                requested = CASE WHEN ?2 = 0 AND requested = ?3 THEN NULL ELSE requested END
             WHERE singleton = 1 AND cursor = ?4 AND requested IS NOT NULL",
            params![next, more, pending.generation, pending.cursor],
        )? != 1
        {
            return Ok(None);
        }
        let claim = if let Some((job, reference)) = turn {
            let started = Timestamp::now();
            if tx.execute(
                "UPDATE cron_jobs SET locked_at = ?1
                 WHERE id = ?2 AND agent_alias = ?3 AND source = 'declarative'
                 AND enabled = 1 AND locked_at IS NULL AND job_type = 'agent'
                 AND uses_memory = 0 AND session_target = 'isolated' AND delete_after_run = 0
                 AND prompt IS ?4 AND model IS ?5 AND name IS ?6 AND allowed_tools IS ?7",
                params![
                    format_rfc3339(started),
                    job.id,
                    job.agent_alias,
                    job.prompt,
                    job.model,
                    job.name,
                    super::encode_allowed_tools(job.allowed_tools.as_ref())?
                ],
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
                Some("not_requested"),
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
