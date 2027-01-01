//! Session-scoped affect persistence inside `sessions.db` (`ADR-028`).
//!
//! Owned by [`super::SqliteSessionBackend`]. Keyed by `(session_key, agent_alias)`
//! and cascaded in the same transaction as `cleanup_stale`, `clear_messages`,
//! `delete_session`, `clear_agent_attribution`, and `rename_agent_attribution`.

use super::SqliteSessionBackend;
use reiclaw_api::affect::{AffectMood, AffectState, DesireFocus};
use rusqlite::{Connection, OptionalExtension, params};
use std::io;

pub(super) fn initialize(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_affect (
            session_key TEXT NOT NULL,
            agent_alias TEXT NOT NULL,
            mood TEXT NOT NULL,
            mood_intensity REAL NOT NULL,
            desire REAL NOT NULL,
            restraint REAL NOT NULL,
            desire_focus TEXT NOT NULL,
            afterglow_until_ms INTEGER,
            last_interaction_ms INTEGER NOT NULL,
            last_tick_ms INTEGER NOT NULL,
            turns_since_last_event INTEGER NOT NULL,
            updated_at TEXT NOT NULL,
            PRIMARY KEY (session_key, agent_alias)
        );
        CREATE INDEX IF NOT EXISTS idx_session_affect_agent ON session_affect(agent_alias);",
    )?;
    Ok(())
}

pub(super) fn delete_for_session_tx(
    tx: &rusqlite::Transaction<'_>,
    session_key: &str,
) -> io::Result<()> {
    tx.execute(
        "DELETE FROM session_affect WHERE session_key = ?1",
        params![session_key],
    )
    .map_err(io::Error::other)?;
    Ok(())
}

pub(super) fn delete_for_agent_tx(
    tx: &rusqlite::Transaction<'_>,
    agent_alias: &str,
) -> io::Result<()> {
    match tx.execute(
        "DELETE FROM session_affect WHERE agent_alias = ?1",
        params![agent_alias],
    ) {
        Ok(_) => Ok(()),
        Err(err) if is_missing_table_error(&err) => Ok(()),
        Err(err) => Err(io::Error::other(err)),
    }
}

pub(super) fn rename_agent_tx(
    tx: &rusqlite::Transaction<'_>,
    from: &str,
    to: &str,
) -> io::Result<()> {
    match tx.execute(
        "UPDATE OR IGNORE session_affect SET agent_alias = ?2 WHERE agent_alias = ?1",
        params![from, to],
    ) {
        Ok(_) => {}
        Err(err) if is_missing_table_error(&err) => return Ok(()),
        Err(err) => return Err(io::Error::other(err)),
    }
    tx.execute(
        "DELETE FROM session_affect WHERE agent_alias = ?1",
        params![from],
    )
    .map_err(io::Error::other)?;
    Ok(())
}

pub(super) fn count_for_agent_conn(conn: &Connection, agent_alias: &str) -> io::Result<usize> {
    let res: rusqlite::Result<i64> = conn.query_row(
        "SELECT COUNT(*) FROM session_affect WHERE agent_alias = ?1",
        params![agent_alias],
        |row| row.get(0),
    );
    match res {
        Ok(count) => Ok(count.max(0) as usize),
        Err(err) if is_missing_table_error(&err) => Ok(0),
        Err(err) => Err(io::Error::other(err)),
    }
}

pub(super) fn sweep_orphans_tx(tx: &rusqlite::Transaction<'_>, cutoff: &str) -> io::Result<()> {
    match tx.execute(
        "DELETE FROM session_affect
         WHERE updated_at < ?1
           AND session_key NOT IN (SELECT session_key FROM session_metadata)",
        params![cutoff],
    ) {
        Ok(_) => Ok(()),
        Err(err) if is_missing_table_error(&err) => Ok(()),
        Err(err) => Err(io::Error::other(err)),
    }
}

fn is_missing_table_error(err: &rusqlite::Error) -> bool {
    err.to_string().contains("no such table: session_affect")
}

impl SqliteSessionBackend {
    pub(super) fn load_session_affect_impl(
        &self,
        session_key: &str,
        agent_alias: &str,
    ) -> io::Result<Option<AffectState>> {
        if session_key.is_empty() || agent_alias.is_empty() {
            return Ok(None);
        }
        let conn = self.read_conn();
        let row = conn.query_row(
            "SELECT mood, mood_intensity, desire, restraint, desire_focus,
                    afterglow_until_ms, last_interaction_ms, last_tick_ms,
                    turns_since_last_event
             FROM session_affect
             WHERE session_key = ?1 AND agent_alias = ?2",
            params![session_key, agent_alias],
            |row| {
                let mood_raw: String = row.get(0)?;
                let mood_intensity: f64 = row.get(1)?;
                let desire: f64 = row.get(2)?;
                let restraint: f64 = row.get(3)?;
                let focus_raw: String = row.get(4)?;
                let afterglow_until_ms: Option<i64> = row.get(5)?;
                let last_interaction_ms: i64 = row.get(6)?;
                let last_tick_ms: i64 = row.get(7)?;
                let turns_raw: i64 = row.get(8)?;
                Ok((
                    mood_raw,
                    mood_intensity,
                    desire,
                    restraint,
                    focus_raw,
                    afterglow_until_ms,
                    last_interaction_ms,
                    last_tick_ms,
                    turns_raw,
                ))
            },
        );
        let parsed = match row.optional() {
            Ok(Some(tuple)) => tuple,
            Ok(None) => return Ok(None),
            Err(err) if is_missing_table_error(&err) => return Ok(None),
            Err(err) => return Err(io::Error::other(err)),
        };
        let mood = AffectMood::parse(&parsed.0).unwrap_or(AffectMood::Calm);
        let desire_focus = DesireFocus::parse(&parsed.4).unwrap_or(DesireFocus::None);
        let turns_since_last_event = u32::try_from(parsed.8.max(0)).unwrap_or(u32::MAX);
        Ok(Some(AffectState {
            mood,
            mood_intensity: if parsed.1.is_finite() {
                parsed.1.clamp(0.0, 100.0)
            } else {
                30.0
            },
            desire: if parsed.2.is_finite() {
                parsed.2.clamp(0.0, 100.0)
            } else {
                0.0
            },
            restraint: if parsed.3.is_finite() {
                parsed.3.clamp(0.0, 100.0)
            } else {
                0.0
            },
            desire_focus,
            afterglow_until_ms: parsed.5,
            last_interaction_ms: parsed.6,
            last_tick_ms: parsed.7,
            turns_since_last_event,
        }))
    }

    pub(super) fn save_session_affect_impl(
        &self,
        session_key: &str,
        agent_alias: &str,
        state: &AffectState,
    ) -> io::Result<()> {
        if session_key.is_empty() || agent_alias.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "session_key and agent_alias must not be empty",
            ));
        }
        let now_str = reiclaw_api::time::format_rfc3339(jiff::Timestamp::now());
        let conn = self.conn.lock();
        initialize(&conn).map_err(io::Error::other)?;
        conn.execute(
            "INSERT INTO session_affect (
                session_key, agent_alias, mood, mood_intensity, desire, restraint,
                desire_focus, afterglow_until_ms, last_interaction_ms, last_tick_ms,
                turns_since_last_event, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(session_key, agent_alias) DO UPDATE SET
                mood = excluded.mood,
                mood_intensity = excluded.mood_intensity,
                desire = excluded.desire,
                restraint = excluded.restraint,
                desire_focus = excluded.desire_focus,
                afterglow_until_ms = excluded.afterglow_until_ms,
                last_interaction_ms = excluded.last_interaction_ms,
                last_tick_ms = excluded.last_tick_ms,
                turns_since_last_event = excluded.turns_since_last_event,
                updated_at = excluded.updated_at",
            params![
                session_key,
                agent_alias,
                state.mood.as_str(),
                state.mood_intensity.clamp(0.0, 100.0),
                state.desire.clamp(0.0, 100.0),
                state.restraint.clamp(0.0, 100.0),
                state.desire_focus.as_str(),
                state.afterglow_until_ms,
                state.last_interaction_ms,
                state.last_tick_ms,
                i64::from(state.turns_since_last_event),
                now_str,
            ],
        )
        .map_err(io::Error::other)?;
        Ok(())
    }

    pub(super) fn delete_session_affect_impl(
        &self,
        session_key: &str,
        agent_alias: &str,
    ) -> io::Result<()> {
        let conn = self.conn.lock();
        match conn.execute(
            "DELETE FROM session_affect WHERE session_key = ?1 AND agent_alias = ?2",
            params![session_key, agent_alias],
        ) {
            Ok(_) => Ok(()),
            Err(err) if is_missing_table_error(&err) => Ok(()),
            Err(err) => Err(io::Error::other(err)),
        }
    }

    pub(super) fn session_affect_aliases_impl(&self, session_key: &str) -> Vec<String> {
        if session_key.is_empty() {
            return Vec::new();
        }
        let conn = self.read_conn();
        let Ok(mut stmt) = conn.prepare_cached(
            "SELECT DISTINCT agent_alias FROM session_affect WHERE session_key = ?1 ORDER BY agent_alias ASC",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map(params![session_key], |row| row.get::<_, String>(0)) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_backend::SessionBackend;
    use reiclaw_api::model_provider::ChatMessage;

    #[test]
    fn round_trips_and_cascades_across_session_lifecycle() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let backend = SqliteSessionBackend::new(tmp.path()).expect("open backend");

        let state = AffectState {
            mood: AffectMood::Warm,
            mood_intensity: 64.5,
            desire: 42.0,
            restraint: 58.0,
            desire_focus: DesireFocus::Closeness,
            afterglow_until_ms: Some(1_700_000_000_000),
            last_interaction_ms: 1_699_999_000_000,
            last_tick_ms: 1_699_999_500_000,
            turns_since_last_event: 2,
        };

        // 1. Round-trip + per-agent isolation
        backend
            .save_session_affect("s1", "companion_a", &state)
            .expect("save s1");
        assert_eq!(
            backend
                .load_session_affect("s1", "companion_a")
                .expect("load s1"),
            Some(state.clone())
        );
        assert_eq!(
            backend
                .load_session_affect("s1", "other_agent")
                .expect("load other"),
            None
        );

        // 2. Cascade on clear_messages
        backend
            .append("s1", &ChatMessage::user("hello"))
            .expect("append");
        backend.clear_messages("s1").expect("clear s1");
        assert_eq!(
            backend
                .load_session_affect("s1", "companion_a")
                .expect("after clear"),
            None
        );

        // 3. Cascade on delete_session
        backend
            .append("s2", &ChatMessage::user("hello"))
            .expect("append s2");
        backend
            .save_session_affect("s2", "companion_a", &state)
            .expect("save s2");
        backend.delete_session("s2").expect("delete s2");
        assert_eq!(
            backend
                .load_session_affect("s2", "companion_a")
                .expect("after delete"),
            None
        );

        // 4. Cascade on rename_agent_attribution & clear_agent_attribution
        backend
            .save_session_affect("s3", "old_alias", &state)
            .expect("save s3");
        backend
            .rename_agent_attribution("old_alias", "new_alias")
            .expect("rename");
        assert_eq!(
            backend
                .load_session_affect("s3", "old_alias")
                .expect("old gone"),
            None
        );
        assert_eq!(
            backend
                .load_session_affect("s3", "new_alias")
                .expect("new present"),
            Some(state.clone())
        );
        backend
            .clear_agent_attribution("new_alias")
            .expect("clear attribution");
        assert_eq!(
            backend
                .load_session_affect("s3", "new_alias")
                .expect("cleared"),
            None
        );
    }

    #[test]
    fn count_attribution_and_stale_sweep_cover_orphan_session_affect_rows() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let backend = SqliteSessionBackend::new(tmp.path()).expect("open backend");
        let state =
            AffectState::initial(reiclaw_api::affect::AffectMode::Intimate, 1_700_000_000_000);

        // Saving affect without a `session_metadata` row still registers attribution residue.
        backend
            .save_session_affect("orphan_old", "intimate_only", &state)
            .expect("save orphan_old");
        backend
            .save_session_affect("orphan_fresh", "intimate_only", &state)
            .expect("save orphan_fresh");
        assert_eq!(
            backend.session_affect_aliases("orphan_old"),
            vec!["intimate_only".to_string()]
        );
        assert_eq!(
            backend
                .count_agent_attribution("intimate_only")
                .expect("count residue"),
            2
        );

        // Backdate `orphan_old` past the TTL cutoff while leaving `orphan_fresh` recent.
        {
            let conn = backend.conn.lock();
            conn.execute(
                "UPDATE session_affect SET updated_at = '2000-01-01T00:00:00Z' WHERE session_key = 'orphan_old'",
                [],
            )
            .expect("backdate orphan_old");
        }

        backend.cleanup_stale(3_600).expect("cleanup_stale");
        assert_eq!(
            backend
                .load_session_affect("orphan_old", "intimate_only")
                .expect("expired orphan swept"),
            None
        );
        assert!(
            backend
                .load_session_affect("orphan_fresh", "intimate_only")
                .expect("fresh orphan kept")
                .is_some()
        );
        assert_eq!(
            backend
                .count_agent_attribution("intimate_only")
                .expect("count after sweep"),
            1
        );

        // Rename and clear move/remove residue atomically to zero.
        backend
            .rename_agent_attribution("intimate_only", "renamed_intimate")
            .expect("rename");
        assert_eq!(
            backend
                .count_agent_attribution("intimate_only")
                .expect("old count"),
            0
        );
        assert_eq!(
            backend
                .count_agent_attribution("renamed_intimate")
                .expect("new count"),
            1
        );
        backend
            .clear_agent_attribution("renamed_intimate")
            .expect("clear");
        assert_eq!(
            backend
                .count_agent_attribution("renamed_intimate")
                .expect("cleared count"),
            0
        );
    }
}
