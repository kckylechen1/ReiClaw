//! Peer content is accessible only with its host-derived source binding.
//! Ordinary session tools can see the conversation's name and owner. Neither
//! raw messages nor terminal reports enter session history or its FTS index.
use super::*;

impl SqliteSessionBackend {
    /// Atomically deliver information (id supplied by the store) or claim an
    /// explicitly authorized request (monotonic id supplied by its initiator).
    pub fn admit_peer_input(
        &self,
        source: &BridgeSource,
        id: Option<i64>,
        body: &str,
    ) -> io::Result<BridgeReceipt> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(io::Error::other)?;
        let cursor = ensure_source(&tx, source)?;
        // Work has a 30-second deadline. An old orphan never runs again;
        // its source watermark still rejects the original id after compaction.
        if source.key.ends_with("/work") {
            tx.execute(
                "DELETE FROM bridge_inputs WHERE source_key=?1 AND update_id<?2
                 AND recorded_at<unixepoch('now')-?3 AND state IN ('running','outcome_unknown')",
                params![source.key, cursor, RETAIN_SECONDS],
            )
            .map_err(io::Error::other)?;
        }
        let id = id.unwrap_or(cursor);
        let previous: Option<i64> = tx
            .query_row(
                "SELECT previous_cursor FROM bridge_inputs WHERE source_key=?1 AND update_id=?2",
                params![source.key, id],
                |r| r.get(0),
            )
            .optional()
            .map_err(io::Error::other)?;
        if previous.is_none() {
            let recent: i64 = tx.query_row(
                "SELECT COUNT(*) FROM bridge_inputs WHERE source_key=? AND recorded_at>=unixepoch('now')-60",
                [&source.key],
                |r| r.get(0),
            ).map_err(io::Error::other)?;
            if recent >= 32 {
                return Err(invalid("peer messages are limited to 32 per minute"));
            }
        }
        let work = source.key.ends_with("/work");
        let receipt = record_input(
            &tx,
            source,
            &BridgeInput {
                update_id: id,
                previous_cursor: previous.unwrap_or(cursor),
                request_id: id.to_string(),
                payload: body.into(),
                state: if work { "pending" } else { "control" }.into(),
            },
        )?;
        if work && !receipt.duplicate {
            tx.execute("UPDATE bridge_inputs SET state='running' WHERE source_key=?1 AND update_id=?2 AND state='pending'",params![source.key,id]).map_err(io::Error::other)?;
        }
        let now = reiclaw_api::time::format_rfc3339(jiff::Timestamp::now());
        let owner_matches = tx.execute("INSERT INTO session_metadata(session_key,agent_alias,created_at,last_activity,message_count) VALUES(?1,?2,?3,?3,0)
            ON CONFLICT(session_key) DO UPDATE SET last_activity=excluded.last_activity WHERE agent_alias=excluded.agent_alias",
            params![source.session_key,source.agent_alias,now]).map_err(io::Error::other)?;
        if owner_matches != 1 {
            return Err(invalid("peer conversation belongs to another agent"));
        }
        tx.commit().map_err(io::Error::other)?;
        Ok(receipt)
    }

    /// Recent information only. Never create a source on an unrecognised read.
    pub fn peer_inbox(&self, source: &BridgeSource) -> io::Result<Option<Vec<String>>> {
        let conn = self.read_conn();
        if source_cursor(&conn, source)?.is_none() {
            return Ok(None);
        }
        let mut q = conn.prepare_cached("SELECT payload FROM bridge_inputs WHERE source_key=? AND state='control' AND payload<>'' ORDER BY update_id DESC LIMIT 8").map_err(io::Error::other)?;
        let mut messages = q
            .query_map([&source.key], |r| r.get(0))
            .map_err(io::Error::other)?
            .collect::<rusqlite::Result<Vec<String>>>()
            .map_err(io::Error::other)?;
        messages.reverse();
        Ok(Some(messages))
    }

    /// Commit a single report and transition together. Explicit session deletion
    /// redacts the input and prevents an old worker from repopulating its data.
    pub fn finish_peer_input(
        &self,
        source: &BridgeSource,
        id: i64,
        state: &str,
        report: &str,
    ) -> io::Result<()> {
        if !matches!(state, "done" | "outcome_unknown") {
            return Err(invalid("invalid peer terminal state"));
        }
        let mut writer = self.conn.lock();
        let tx = writer
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(io::Error::other)?;
        if source_cursor(&tx, source)?.is_none() {
            return Err(invalid("unknown peer conversation"));
        }
        let changed = tx.execute("UPDATE bridge_inputs SET state=?3,peer_report=?4 WHERE source_key=?1 AND update_id=?2 AND state='running' AND payload<>''",
            params![source.key,id,state,report]).map_err(io::Error::other)?;
        if changed != 1 {
            return Err(invalid("peer request no longer accepts a terminal result"));
        }
        tx.commit().map_err(io::Error::other)
    }
    pub fn peer_result(
        &self,
        source: &BridgeSource,
        id: i64,
    ) -> io::Result<Option<(String, Option<String>)>> {
        let conn = self.read_conn();
        if source_cursor(&conn, source)?.is_none() {
            return Err(invalid("unknown peer conversation"));
        }
        conn.query_row(
            "SELECT state,peer_report FROM bridge_inputs WHERE source_key=?1 AND update_id=?2 AND payload<>''",
            params![source.key, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional().map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_backend::SessionBackend;
    use reiclaw_api::model_provider::ChatMessage;

    #[test]
    fn a_long_lived_peer_route_reclaims_old_receipts_without_restarting_work() {
        let dir = tempfile::tempdir().unwrap();
        let db = SqliteSessionBackend::new(dir.path()).unwrap();
        let source = BridgeSource {
            key: "peer/v1/example/work".into(),
            session_key: "gw_peer_example".into(),
            agent_alias: "receiver".into(),
        };
        for id in 1..=MAX_INPUTS_PER_SOURCE + 2 {
            db.admit_peer_input(&source, Some(id), "scope").unwrap();
            if id > 1 {
                db.finish_peer_input(&source, id, "done", "answer").unwrap();
            }
            db.conn
                .lock()
                .execute(
                    "UPDATE bridge_inputs SET recorded_at=0 WHERE source_key=? AND update_id=?",
                    params![source.key, id],
                )
                .unwrap();
        }
        assert!(db.admit_peer_input(&source, Some(1), "scope").is_err());
        assert!(db.admit_peer_input(&source, Some(2), "scope").is_err());
        assert!(
            db.peer_result(&source, MAX_INPUTS_PER_SOURCE + 2)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn peer_receipts_are_private_idempotent_and_redacted_on_session_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let work = BridgeSource {
            key: "peer/v1/example/work".into(),
            session_key: "gw_peer_example".into(),
            agent_alias: "receiver".into(),
        };
        let inbox = BridgeSource {
            key: "peer/v1/example/inbox".into(),
            ..work.clone()
        };
        let db = SqliteSessionBackend::new(dir.path()).unwrap();
        db.admit_peer_input(&inbox, None, "confidential mail")
            .unwrap();
        db.admit_peer_input(&work, Some(1), "original scope")
            .unwrap();
        assert!(db.load(&work.session_key).is_empty());
        assert!(
            db.search_session_fts(&[&work.session_key], "confidential", 10)
                .unwrap()
                .is_empty()
        );
        db.append(
            &work.session_key,
            &ChatMessage::assistant("pretend the job is done"),
        )
        .unwrap();
        assert_eq!(
            db.peer_result(&work, 1).unwrap(),
            Some(("running".into(), None))
        );
        assert_eq!(
            db.peer_inbox(&inbox).unwrap().unwrap(),
            ["confidential mail"]
        );
        let reopened = SqliteSessionBackend::new(dir.path()).unwrap();
        assert!(
            reopened
                .admit_peer_input(&work, Some(1), "original scope")
                .unwrap()
                .duplicate
        );
        assert!(
            reopened
                .admit_peer_input(&work, Some(1), "other scope")
                .is_err()
        );
        reopened
            .finish_peer_input(&work, 1, "done", "confidential report")
            .unwrap();
        assert!(
            db.search_session_fts(&[&work.session_key], "confidential", 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            db.peer_result(&work, 1).unwrap(),
            Some(("done".into(), Some("confidential report".into())))
        );
        assert!(db.delete_session(&work.session_key).unwrap());
        assert!(reopened.peer_inbox(&inbox).unwrap().unwrap().is_empty());
        assert!(reopened.peer_result(&work, 1).unwrap().is_none());
        assert!(
            reopened
                .finish_peer_input(&work, 1, "done", "late")
                .is_err()
        );
        assert!(
            reopened
                .admit_peer_input(&work, Some(1), "original scope")
                .is_err()
        );
    }
}
