//! SQLite-backed session persistence with FTS5 search.

use crate::session_backend::{
    REQUEST_RECEIPT_PROTECTION_MINUTES, RequestReceipt, SessionBackend, SessionCheckpoint,
    SessionContext, SessionFtsHit, SessionMetadata, SessionQuery, SessionState, SessionWindow,
    TimestampedMessage,
};
use anyhow::{Context, Result};
use parking_lot::{Mutex, MutexGuard};
use reiclaw_api::model_provider::ChatMessage;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

mod affect;
pub mod agent_tasks;
mod bridge_intake;
mod checkpoints;
mod delegation;
mod delegation_origin;
#[cfg(test)]
mod delegation_origin_tests;
mod inference;
mod observer;
pub use delegation::{
    CandidateDispatchClaim, CandidateDispatchClaimInput, CandidateDispatchRecord,
    CandidateDispatchState, DispatchBindingRow, ProxyContinuationAdmission,
    ProxyContinuationReservation, ProxyContinuationState,
};
pub use delegation_origin::{DelegationSessionFacts, OperatorDelegation};
pub mod reminder_occurrences;
#[cfg(test)]
mod review_source_tests;

/// Request receipts kept per session (see `record_request`).
const REQUEST_RECEIPTS_PER_SESSION: i64 = 256;
/// Hard bound on the whole `session_requests` table. Session keys are
/// client-supplied, so the per-session cap alone cannot bound the table when
/// `session_ttl_hours` is 0 (the default: no sweep ever runs). Under abuse the
/// receipts older than the protected retry window may be reclaimed. While
/// all receipts are protected, new inputs fail closed; no session data is touched.
const REQUEST_RECEIPTS_GLOBAL_CAP: i64 = 16384;

/// How long opening the session store waits on another connection that holds
/// the database.
const OPEN_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// SQLite-backed session store with FTS5 and WAL mode.
pub struct SqliteSessionBackend {
    conn: Mutex<Connection>,
    readers: [Mutex<Connection>; 2],
    next_reader: AtomicUsize,
}

impl SqliteSessionBackend {
    /// Called only by the exclusive gateway owner, before it admits turns.
    /// Opening a reader/backend must never settle another owner's live work.
    pub(crate) fn settle_abandoned_gateway_turns(data_dir: &Path) -> std::io::Result<usize> {
        let path = Self::database_path(data_dir);
        if !path.try_exists()? {
            return Ok(0);
        }
        let conn = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(std::io::Error::other)?;
        conn.busy_timeout(OPEN_BUSY_TIMEOUT)
            .map_err(std::io::Error::other)?;
        let has_state: bool = conn.query_row(
            "SELECT COUNT(*) > 0 FROM pragma_table_info('session_metadata') WHERE name = 'state'",
            [], |row| row.get(0),
        ).map_err(std::io::Error::other)?;
        if !has_state {
            return Ok(0);
        }
        // No migration, replay, history rewrite or non-gateway state change.
        conn.execute(
            "UPDATE session_metadata SET state = 'error', turn_started_at = NULL
             WHERE substr(session_key, 1, 3) = 'gw_' AND state = 'running'",
            [],
        )
        .map_err(std::io::Error::other)
    }

    pub(crate) fn database_path(workspace_dir: &Path) -> PathBuf {
        workspace_dir.join("sessions").join("sessions.db")
    }

    /// Attach to the store initialized by its existing owner without creating
    /// a database or running migrations from a background observer.
    pub fn open_existing(workspace_dir: &Path) -> Result<Self> {
        let path = Self::database_path(workspace_dir);
        let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        conn.busy_timeout(OPEN_BUSY_TIMEOUT)?;
        Self::configure_writer(&conn)?;
        Self::with_readers(conn, &path)
    }

    fn configure_writer(conn: &Connection) -> rusqlite::Result<()> {
        conn.execute_batch(
            "PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA mmap_size = 4194304;",
        )
    }

    // Both constructors own file-backed stores. Open the readers alongside the
    // writer so even infallible trait reads never need to open a file or wait
    // for the writer. Each NO_MUTEX connection has its own exclusive guard.
    fn with_readers(conn: Connection, path: &Path) -> Result<Self> {
        let reader = || -> rusqlite::Result<_> {
            let db = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            db.busy_timeout(OPEN_BUSY_TIMEOUT)?;
            db.execute_batch(
                "PRAGMA query_only = ON;
                 PRAGMA temp_store = MEMORY;
                 PRAGMA mmap_size = 4194304;",
            )?;
            Ok(Mutex::new(db))
        };
        Ok(Self {
            conn: Mutex::new(conn),
            readers: [reader()?, reader()?],
            next_reader: AtomicUsize::new(0),
        })
    }

    fn read_conn(&self) -> MutexGuard<'_, Connection> {
        let first = self.next_reader.fetch_add(1, Ordering::Relaxed) % self.readers.len();
        self.readers[first]
            .try_lock()
            .unwrap_or_else(|| self.readers[1 - first].lock())
    }

    /// Open or create the sessions database.
    ///
    /// The daemon's gateway, channels and bridge intake each open this
    /// database when they start, so on a fresh data dir their first opens
    /// race. The switch to WAL is retried while another opener holds the
    /// file, and the schema and column migrations run in one IMMEDIATE
    /// transaction: a later opener waits for the first and then finds every
    /// column in place.
    pub fn new(workspace_dir: &Path) -> Result<Self> {
        let sessions_dir = workspace_dir.join("sessions");
        std::fs::create_dir_all(&sessions_dir).context("Failed to create sessions directory")?;
        let db_path = Self::database_path(workspace_dir);

        let mut conn = Self::open_with_retry(&db_path)?;
        conn.busy_timeout(OPEN_BUSY_TIMEOUT)
            .context("Failed to set the session DB busy timeout")?;

        Self::enable_wal(&conn)?;
        Self::configure_writer(&conn)?;

        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("Failed to lock the session DB for schema setup")?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                id          INTEGER PRIMARY KEY AUTOINCREMENT,
                session_key TEXT NOT NULL,
                role        TEXT NOT NULL,
                content     TEXT NOT NULL,
                created_at  TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_sessions_key ON sessions(session_key);
             CREATE INDEX IF NOT EXISTS idx_sessions_key_id ON sessions(session_key, id);

             CREATE TABLE IF NOT EXISTS session_metadata (
                session_key  TEXT PRIMARY KEY,
                created_at   TEXT NOT NULL,
                last_activity TEXT NOT NULL,
                message_count INTEGER NOT NULL DEFAULT 0,
                name         TEXT
             );

             CREATE TABLE IF NOT EXISTS inference_calls (
                id TEXT PRIMARY KEY NOT NULL,
                session_key TEXT NOT NULL,
                conversation TEXT NOT NULL,
                turn TEXT NOT NULL,
                binding TEXT NOT NULL,
                receipt TEXT,
                updated_at TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_inference_session ON inference_calls(session_key);
             CREATE TABLE IF NOT EXISTS session_requests (
                session_key TEXT NOT NULL,
                request_id  TEXT NOT NULL,
                state       TEXT NOT NULL,
                accepted_at TEXT NOT NULL,
                updated_at  TEXT NOT NULL,
                PRIMARY KEY (session_key, request_id)
             );

             CREATE INDEX IF NOT EXISTS idx_session_requests_accepted ON session_requests(accepted_at);
             CREATE INDEX IF NOT EXISTS idx_session_requests_updated ON session_requests(updated_at);

             CREATE TABLE IF NOT EXISTS session_delegations (
                agent_alias    TEXT NOT NULL,
                request_id     TEXT NOT NULL,
                request_digest TEXT NOT NULL,
                dispatch_id    TEXT,
                route_digest   TEXT,
                PRIMARY KEY (agent_alias, request_id)
             );

             CREATE VIRTUAL TABLE IF NOT EXISTS sessions_fts USING fts5(
                session_key, content, content=sessions, content_rowid=id
             );

             CREATE TRIGGER IF NOT EXISTS sessions_ai AFTER INSERT ON sessions BEGIN
                INSERT INTO sessions_fts(rowid, session_key, content)
                VALUES (new.id, new.session_key, new.content);
             END;
             CREATE TRIGGER IF NOT EXISTS sessions_ad AFTER DELETE ON sessions BEGIN
                INSERT INTO sessions_fts(sessions_fts, rowid, session_key, content)
                VALUES ('delete', old.id, old.session_key, old.content);
             END;
             CREATE TRIGGER IF NOT EXISTS sessions_au AFTER UPDATE ON sessions BEGIN
                INSERT INTO sessions_fts(sessions_fts, rowid, session_key, content)
                VALUES ('delete', old.id, old.session_key, old.content);
                INSERT INTO sessions_fts(rowid, session_key, content)
                VALUES (new.id, new.session_key, new.content);
             END;",
        )
        .context("Failed to initialize session schema")?;

        affect::initialize(&tx)?;
        bridge_intake::initialize(&tx)?;
        checkpoints::initialize(&tx)?;

        // Historical messages have no attributable ingress source. Leave
        // them NULL rather than guessing from the session's latest sender.
        let has_source: bool = tx.query_row(
            "SELECT COUNT(*) > 0 FROM pragma_table_info('sessions') WHERE name = 'message_source'",
            [],
            |row| row.get(0),
        )?;
        if !has_source {
            tx.execute("ALTER TABLE sessions ADD COLUMN message_source TEXT", [])
                .context("Failed to add session message source")?;
        }

        // Migration: add name column to existing databases
        let has_name: bool = tx
            .query_row(
                "SELECT COUNT(*) > 0 FROM pragma_table_info('session_metadata') WHERE name = 'name'",
                [],
                |row| row.get(0),
            )
            .unwrap_or(false);
        if !has_name {
            let _ = tx.execute("ALTER TABLE session_metadata ADD COLUMN name TEXT", []);
        }

        // Migration: add state tracking columns
        let has_state: bool = tx
            .query_row(
                "SELECT COUNT(*) > 0 FROM pragma_table_info('session_metadata') WHERE name = 'state'",
                [],
                |row| row.get(0),
            )
            .unwrap_or(false);
        if !has_state {
            let _ = tx.execute(
                "ALTER TABLE session_metadata ADD COLUMN state TEXT NOT NULL DEFAULT 'idle'",
                [],
            );
            let _ = tx.execute("ALTER TABLE session_metadata ADD COLUMN turn_id TEXT", []);
            let _ = tx.execute(
                "ALTER TABLE session_metadata ADD COLUMN turn_started_at TEXT",
                [],
            );
        }

        // Migration: add agent_alias column for per-agent attribution
        let has_agent_alias: bool = tx
            .query_row(
                "SELECT COUNT(*) > 0 FROM pragma_table_info('session_metadata') WHERE name = 'agent_alias'",
                [],
                |row| row.get(0),
            )
            .unwrap_or(false);
        if !has_agent_alias {
            let _ = tx.execute(
                "ALTER TABLE session_metadata ADD COLUMN agent_alias TEXT",
                [],
            );
            let _ = tx.execute(
                "CREATE INDEX IF NOT EXISTS idx_session_metadata_agent_alias \
                 ON session_metadata(agent_alias)",
                [],
            );
        }

        for (column, ddl) in [
            (
                "channel_id",
                "ALTER TABLE session_metadata ADD COLUMN channel_id TEXT",
            ),
            (
                "room_id",
                "ALTER TABLE session_metadata ADD COLUMN room_id TEXT",
            ),
            (
                "sender_id",
                "ALTER TABLE session_metadata ADD COLUMN sender_id TEXT",
            ),
        ] {
            let present: bool = tx
                .query_row(
                    "SELECT COUNT(*) > 0 FROM pragma_table_info('session_metadata') \
                     WHERE name = ?1",
                    params![column],
                    |row| row.get(0),
                )
                .unwrap_or(false);
            if !present {
                let _ = tx.execute(ddl, []);
            }
        }
        let _ = tx.execute(
            "CREATE INDEX IF NOT EXISTS idx_session_metadata_channel_id \
             ON session_metadata(channel_id)",
            [],
        );
        let _ = tx.execute(
            "CREATE INDEX IF NOT EXISTS idx_session_metadata_room_id \
             ON session_metadata(room_id)",
            [],
        );
        let _ = tx.execute(
            "CREATE INDEX IF NOT EXISTS idx_session_metadata_sender_id \
             ON session_metadata(sender_id)",
            [],
        );

        tx.commit().context("Failed to commit the session schema")?;
        // Opens its own IMMEDIATE transaction, so it runs after the schema
        // transaction rather than inside it; idempotent for late openers.
        delegation::migrate_route_provenance(&mut conn)
            .context("Failed to migrate session schema")?;
        agent_tasks::migrate_agent_tasks(&mut conn)
            .context("Failed to migrate agent task schema")?;
        reminder_occurrences::migrate_reminder_occurrences(&mut conn)
            .context("Failed to migrate reminder occurrence schema")?;

        crate::sqlite_perms::harden_sqlite_owner_only(&db_path);
        Self::with_readers(conn, &db_path)
    }

    /// Open a connection, retrying when a concurrent opener holds an
    /// initialization lock during `sqlite3_open` (e.g. `sqlite3_auto_extension`
    /// before `busy_timeout` can be installed on the new handle).
    fn open_with_retry(db_path: &Path) -> Result<Connection> {
        let deadline = std::time::Instant::now() + OPEN_BUSY_TIMEOUT;
        let mut pause = std::time::Duration::from_millis(5);
        loop {
            match Connection::open(db_path) {
                Ok(conn) => return Ok(conn),
                Err(rusqlite::Error::SqliteFailure(error, _))
                    if matches!(
                        error.code,
                        rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                    ) && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(std::time::Duration::from_millis(100));
                }
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("Failed to open session DB: {}", db_path.display())
                    });
                }
            }
        }
    }

    /// Switch the database to WAL, retrying while another connection holds it.
    ///
    /// A second first-time opener of a fresh file can get `SQLITE_BUSY` from
    /// the journal-mode change at once: SQLite skips the busy handler where
    /// waiting could deadlock, so the busy timeout alone does not cover it.
    fn enable_wal(conn: &Connection) -> Result<()> {
        let deadline = std::time::Instant::now() + OPEN_BUSY_TIMEOUT;
        let mut pause = std::time::Duration::from_millis(5);
        loop {
            match conn.query_row("PRAGMA journal_mode = WAL", [], |row| {
                row.get::<_, String>(0)
            }) {
                Ok(_) => return Ok(()),
                Err(rusqlite::Error::SqliteFailure(error, _))
                    if error.code == rusqlite::ErrorCode::DatabaseBusy
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(std::time::Duration::from_millis(100));
                }
                Err(error) => {
                    return Err(error).context("Failed to switch the session DB to WAL");
                }
            }
        }
    }

    fn append_message(
        &self,
        session_key: &str,
        message: &ChatMessage,
        ingress: Option<&reiclaw_api::review::UserMessageIngress>,
    ) -> std::io::Result<()> {
        if ingress.is_some() && message.role != "user" {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "only user messages carry an ingress source",
            ));
        }
        let source = ingress
            .map(serde_json::to_string)
            .transpose()
            .map_err(std::io::Error::other)?;
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(std::io::Error::other)?;
        let now = reiclaw_api::time::format_rfc3339(jiff::Timestamp::now());
        Self::insert_message(&tx, session_key, message, source.as_deref(), &now)
            .map_err(std::io::Error::other)?;
        tx.commit().map_err(std::io::Error::other)
    }

    fn last_message_id(conn: &Connection, session_key: &str) -> std::io::Result<Option<i64>> {
        conn.prepare_cached(
            "SELECT id FROM sessions WHERE session_key = ?1 ORDER BY id DESC LIMIT 1",
        )
        .and_then(|mut stmt| stmt.query_row(params![session_key], |row| row.get(0)))
        .optional()
        .map_err(std::io::Error::other)
    }

    fn insert_message(
        tx: &rusqlite::Transaction<'_>,
        session_key: &str,
        message: &ChatMessage,
        source: Option<&str>,
        now: &str,
    ) -> rusqlite::Result<()> {
        tx.prepare_cached(
            "INSERT INTO sessions (session_key, role, content, created_at, message_source)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?
        .execute(params![
            session_key,
            message.role,
            message.content,
            now,
            source
        ])?;
        tx.prepare_cached(
            "INSERT INTO session_metadata (session_key, created_at, last_activity, message_count)
             VALUES (?1, ?2, ?3, 1)
             ON CONFLICT(session_key) DO UPDATE SET
                last_activity = excluded.last_activity,
                message_count = message_count + 1",
        )?
        .execute(params![session_key, now, now])?;
        Ok(())
    }
}

fn timestamped_message(
    row: &rusqlite::Row<'_>,
    offset: usize,
) -> rusqlite::Result<TimestampedMessage> {
    let created_at_raw: Option<String> = row.get(offset + 2).ok();
    Ok(TimestampedMessage {
        message: ChatMessage {
            role: row.get(offset)?,
            content: row.get(offset + 1)?,
        },
        created_at: created_at_raw
            .as_deref()
            .and_then(|s| reiclaw_api::time::parse_rfc3339(s).ok()),
        ingress: row
            .get::<_, Option<String>>(offset + 3)?
            .and_then(|raw| serde_json::from_str(&raw).ok()),
    })
}

impl SessionBackend for SqliteSessionBackend {
    fn load(&self, session_key: &str) -> Vec<ChatMessage> {
        let conn = self.read_conn();
        let mut stmt = match conn.prepare_cached(
            "SELECT role, content FROM sessions WHERE session_key = ?1 ORDER BY id ASC",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };

        let rows = match stmt.query_map(params![session_key], |row| {
            Ok(ChatMessage {
                role: row.get(0)?,
                content: row.get(1)?,
            })
        }) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };

        rows.filter_map(|r| r.ok()).collect()
    }

    fn load_with_timestamps(&self, session_key: &str) -> Vec<TimestampedMessage> {
        let conn = self.read_conn();
        let mut stmt = match conn.prepare_cached(
            "SELECT role, content, created_at, message_source FROM sessions WHERE session_key = ?1 ORDER BY id ASC",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };

        let rows = match stmt.query_map(params![session_key], |row| timestamped_message(row, 0)) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };

        rows.filter_map(|r| r.ok()).collect()
    }

    fn load_recent_messages(
        &self,
        session_key: &str,
        before_id: Option<i64>,
        limit: usize,
    ) -> std::io::Result<Vec<(i64, TimestampedMessage)>> {
        let limit = i64::try_from(limit).map_err(std::io::Error::other)?;
        let conn = self.read_conn();
        // A separate cursor statement lets SQLite seek on both index columns.
        // An optional OR predicate would walk newer rows before the cursor.
        let sql = if before_id.is_some() {
            "SELECT id, role, content, created_at, message_source
             FROM sessions INDEXED BY idx_sessions_key_id
             WHERE session_key = ?1 AND id < ?2 ORDER BY id DESC LIMIT ?3"
        } else {
            "SELECT id, role, content, created_at, message_source
             FROM sessions INDEXED BY idx_sessions_key_id
             WHERE session_key = ?1 ORDER BY id DESC LIMIT ?2"
        };
        let mut stmt = conn.prepare_cached(sql).map_err(std::io::Error::other)?;
        let decode = |row: &rusqlite::Row<'_>| Ok((row.get(0)?, timestamped_message(row, 1)?));
        let rows = match before_id {
            Some(id) => stmt.query_map(params![session_key, id, limit], decode),
            None => stmt.query_map(params![session_key, limit], decode),
        };
        let mut messages = rows
            .map_err(std::io::Error::other)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(std::io::Error::other)?;
        messages.reverse();
        Ok(messages)
    }

    fn append(&self, session_key: &str, message: &ChatMessage) -> std::io::Result<()> {
        self.append_message(session_key, message, None)
    }

    fn append_with_ingress(
        &self,
        session_key: &str,
        message: &ChatMessage,
        ingress: &reiclaw_api::review::UserMessageIngress,
    ) -> std::io::Result<()> {
        self.append_message(session_key, message, Some(ingress))
    }

    fn remove_last(&self, session_key: &str) -> std::io::Result<bool> {
        let mut writer = self.conn.lock();
        let tx = writer
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(std::io::Error::other)?;

        let last_id = Self::last_message_id(&tx, session_key)?;
        let Some(id) = last_id else {
            return Ok(false);
        };

        tx.execute("DELETE FROM sessions WHERE id = ?1", params![id])
            .map_err(std::io::Error::other)?;

        // Update metadata count
        tx.execute(
            "UPDATE session_metadata SET message_count = MAX(0, message_count - 1)
             WHERE session_key = ?1",
            params![session_key],
        )
        .map_err(std::io::Error::other)?;

        tx.commit().map_err(std::io::Error::other)?;
        Ok(true)
    }

    /// Efficiently update the last message in-place (single UPDATE instead of
    /// DELETE + INSERT). Used for incremental persistence during streaming.
    fn update_last(&self, session_key: &str, message: &ChatMessage) -> std::io::Result<bool> {
        let mut conn = self.conn.lock();
        // Serialize with appenders on other handles and keep the history,
        // FTS trigger and metadata update atomic if any write fails.
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(std::io::Error::other)?;

        let last_id = Self::last_message_id(&tx, session_key)?;
        let Some(id) = last_id else {
            return Ok(false);
        };

        tx.prepare_cached("UPDATE sessions SET role = ?1, content = ?2 WHERE id = ?3")
            .and_then(|mut stmt| stmt.execute(params![message.role, message.content, id]))
            .map_err(std::io::Error::other)?;

        let now = reiclaw_api::time::format_rfc3339(jiff::Timestamp::now());
        tx.prepare_cached("UPDATE session_metadata SET last_activity = ?1 WHERE session_key = ?2")
            .and_then(|mut stmt| stmt.execute(params![now, session_key]))
            .map_err(std::io::Error::other)?;

        tx.commit().map_err(std::io::Error::other)?;
        Ok(true)
    }

    fn list_sessions(&self) -> Vec<String> {
        let conn = self.read_conn();
        let mut stmt = match conn
            .prepare_cached("SELECT session_key FROM session_metadata ORDER BY last_activity DESC")
        {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };

        let rows = match stmt.query_map([], |row| row.get(0)) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };

        rows.filter_map(|r| r.ok()).collect()
    }

    fn list_sessions_with_metadata(&self) -> Vec<SessionMetadata> {
        let conn = self.read_conn();
        let mut stmt = match conn.prepare_cached(
            "SELECT session_key, created_at, last_activity, message_count, name, agent_alias, channel_id, room_id, sender_id
             FROM session_metadata ORDER BY last_activity DESC",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };

        let rows = match stmt.query_map([], |row| {
            let key: String = row.get(0)?;
            let created_str: String = row.get(1)?;
            let activity_str: String = row.get(2)?;
            let count: i64 = row.get(3)?;
            let name: Option<String> = row.get(4)?;
            let agent_alias: Option<String> = row.get(5)?;
            let channel_id: Option<String> = row.get(6)?;
            let room_id: Option<String> = row.get(7)?;
            let sender_id: Option<String> = row.get(8)?;

            let created = reiclaw_api::time::parse_rfc3339(&created_str)
                .unwrap_or_else(|_| jiff::Timestamp::now());
            let activity = reiclaw_api::time::parse_rfc3339(&activity_str)
                .unwrap_or_else(|_| jiff::Timestamp::now());

            #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
            Ok(SessionMetadata {
                key,
                name,
                created_at: created,
                last_activity: activity,
                message_count: count as usize,
                agent_alias,
                channel_id,
                room_id,
                sender_id,
            })
        }) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };

        rows.filter_map(|r| r.ok()).collect()
    }

    fn cleanup_stale(&self, ttl_hours: u32) -> std::io::Result<usize> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(std::io::Error::other)?;
        let cutoff = reiclaw_api::time::format_rfc3339(
            jiff::Timestamp::now()
                .checked_sub(jiff::SignedDuration::from_hours(i64::from(ttl_hours)))
                .map_err(std::io::Error::other)?,
        );

        // Find stale sessions
        let stale_keys: Vec<String> = {
            let mut stmt = tx
                .prepare_cached(
                    "SELECT session_key FROM session_metadata WHERE last_activity < ?1
                     AND NOT EXISTS (
                         SELECT 1 FROM bridge_sources JOIN bridge_inputs USING(source_key)
                         WHERE bridge_sources.session_key = session_metadata.session_key
                           AND bridge_inputs.state IN ('pending', 'running', 'steered', 'outcome_unknown')
                     )",
                )
                .map_err(std::io::Error::other)?;
            let rows = stmt
                .query_map(params![cutoff], |row| row.get(0))
                .map_err(std::io::Error::other)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(std::io::Error::other)?
        };

        let count = stale_keys.len();
        for key in &stale_keys {
            tx.execute("DELETE FROM sessions WHERE session_key = ?1", params![key])
                .map_err(std::io::Error::other)?;
            tx.execute(
                "DELETE FROM session_metadata WHERE session_key = ?1",
                params![key],
            )
            .map_err(std::io::Error::other)?;
            tx.execute(
                "DELETE FROM session_requests WHERE session_key = ?1",
                params![key],
            )
            .map_err(std::io::Error::other)?;
            tx.execute("DELETE FROM inference_calls WHERE session_key=?1", [key])
                .map_err(std::io::Error::other)?;
            affect::delete_for_session_tx(&tx, key)?;
            checkpoints::delete_for_session_tx(&tx, key)?;
            bridge_intake::redact_session_inputs(&tx, key)?;
        }

        tx.execute("DELETE FROM inference_calls WHERE updated_at < ?1 AND NOT EXISTS (
             SELECT 1 FROM session_metadata WHERE session_metadata.session_key = inference_calls.session_key)", [&cutoff])
            .map_err(std::io::Error::other)?;
        // Receipts are keyed by client-supplied session ids and can outlive
        // (or never have) a metadata row; the per-key cap in `record_request`
        // does not bound them across keys. Sweep receipts whose session no
        // longer exists once they are older than the TTL. Recent orphans stay:
        // a request can be recorded before the session's first append.
        tx.execute(
            "DELETE FROM session_requests
             WHERE updated_at < ?1
               AND session_key NOT IN (SELECT session_key FROM session_metadata)",
            params![cutoff],
        )
        .map_err(std::io::Error::other)?;
        affect::sweep_orphans_tx(&tx, &cutoff)?;
        tx.commit().map_err(std::io::Error::other)?;
        Ok(count)
    }

    fn clear_messages(&self, session_key: &str) -> std::io::Result<usize> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(std::io::Error::other)?;

        delegation_origin::revoke_for_session(&tx, session_key).map_err(std::io::Error::other)?;

        tx.execute(
            "DELETE FROM sessions WHERE session_key = ?1",
            params![session_key],
        )
        .map_err(std::io::Error::other)?;

        let count = tx.changes() as usize;

        if count > 0 {
            tx.execute(
                "UPDATE session_metadata SET message_count = 0, last_activity = ?1 WHERE session_key = ?2",
                params![reiclaw_api::time::format_rfc3339(jiff::Timestamp::now()), session_key],
            )
            .map_err(std::io::Error::other)?;
        }
        tx.execute(
            "DELETE FROM inference_calls WHERE session_key=?1",
            [session_key],
        )
        .map_err(std::io::Error::other)?;
        affect::delete_for_session_tx(&tx, session_key)?;
        checkpoints::delete_for_session_tx(&tx, session_key)?;
        bridge_intake::redact_session_inputs(&tx, session_key)?;
        tx.commit().map_err(std::io::Error::other)?;
        Ok(count)
    }

    fn delete_session(&self, session_key: &str) -> std::io::Result<bool> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(std::io::Error::other)?;

        // Check if session exists
        let exists: bool = tx
            .query_row(
                "SELECT COUNT(*) > 0 FROM session_metadata WHERE session_key = ?1",
                params![session_key],
                |row| row.get(0),
            )
            .map_err(std::io::Error::other)?;

        // Delete messages (FTS5 trigger handles sessions_fts cleanup)
        tx.execute(
            "DELETE FROM sessions WHERE session_key = ?1",
            params![session_key],
        )
        .map_err(std::io::Error::other)?;

        // Delete metadata
        tx.execute(
            "DELETE FROM session_metadata WHERE session_key = ?1",
            params![session_key],
        )
        .map_err(std::io::Error::other)?;

        tx.execute(
            "DELETE FROM session_requests WHERE session_key = ?1",
            params![session_key],
        )
        .map_err(std::io::Error::other)?;
        tx.execute(
            "DELETE FROM inference_calls WHERE session_key=?1",
            [session_key],
        )
        .map_err(std::io::Error::other)?;
        affect::delete_for_session_tx(&tx, session_key)?;
        checkpoints::delete_for_session_tx(&tx, session_key)?;
        bridge_intake::redact_session_inputs(&tx, session_key)?;
        tx.commit().map_err(std::io::Error::other)?;
        Ok(exists)
    }

    fn clear_agent_attribution(&self, agent_alias: &str) -> std::io::Result<usize> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(std::io::Error::other)?;
        affect::delete_for_agent_tx(&tx, agent_alias)?;
        let rows = tx
            .execute(
                "UPDATE session_metadata SET agent_alias = NULL WHERE agent_alias = ?1",
                params![agent_alias],
            )
            .map_err(std::io::Error::other)?;
        tx.commit().map_err(std::io::Error::other)?;
        Ok(rows)
    }

    fn rename_agent_attribution(&self, from: &str, to: &str) -> std::io::Result<usize> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(std::io::Error::other)?;
        affect::rename_agent_tx(&tx, from, to)?;
        let rows = tx
            .execute(
                "UPDATE session_metadata SET agent_alias = ?2 WHERE agent_alias = ?1",
                params![from, to],
            )
            .map_err(std::io::Error::other)?;
        tx.commit().map_err(std::io::Error::other)?;
        Ok(rows)
    }

    fn count_agent_attribution(&self, agent_alias: &str) -> std::io::Result<usize> {
        // Mirror the `WHERE agent_alias = ?1` predicate `rename_agent_attribution`
        // re-points across both `session_metadata` and `session_affect`, so the
        // residue probe matches everything a resume moves.
        let conn = self.read_conn();
        let meta_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM session_metadata WHERE agent_alias = ?1",
                params![agent_alias],
                |row| row.get(0),
            )
            .map_err(std::io::Error::other)?;
        let affect_count = affect::count_for_agent_conn(&conn, agent_alias)?;
        Ok((meta_count.max(0) as usize).saturating_add(affect_count))
    }

    fn session_exists(&self, session_key: &str) -> bool {
        let conn = self.read_conn();
        conn.query_row(
            "SELECT 1 FROM session_metadata WHERE session_key = ?1 LIMIT 1",
            params![session_key],
            |_| Ok(()),
        )
        .is_ok()
    }

    fn set_session_name(&self, session_key: &str, name: &str) -> std::io::Result<()> {
        let conn = self.conn.lock();
        let name_val = if name.is_empty() { None } else { Some(name) };
        conn.execute(
            "UPDATE session_metadata SET name = ?1 WHERE session_key = ?2",
            params![name_val, session_key],
        )
        .map_err(std::io::Error::other)?;
        Ok(())
    }

    fn get_session_name(&self, session_key: &str) -> std::io::Result<Option<String>> {
        let conn = self.read_conn();
        conn.query_row(
            "SELECT name FROM session_metadata WHERE session_key = ?1",
            params![session_key],
            |row| row.get(0),
        )
        .map_err(std::io::Error::other)
    }

    fn get_session_metadata(&self, session_key: &str) -> Option<SessionMetadata> {
        let conn = self.read_conn();
        conn.prepare_cached(
            "SELECT session_key, created_at, last_activity, message_count, name, agent_alias, channel_id, room_id, sender_id
             FROM session_metadata WHERE session_key = ?1",
        ).ok()?.query_row(
            params![session_key],
            |row| {
                let key: String = row.get(0)?;
                let created_str: String = row.get(1)?;
                let activity_str: String = row.get(2)?;
                let count: i64 = row.get(3)?;
                let name: Option<String> = row.get(4)?;
                let agent_alias: Option<String> = row.get(5)?;
                let channel_id: Option<String> = row.get(6)?;
                let room_id: Option<String> = row.get(7)?;
                let sender_id: Option<String> = row.get(8)?;

                let created = reiclaw_api::time::parse_rfc3339(&created_str)
                    .unwrap_or_else(|_| jiff::Timestamp::now());
                let activity = reiclaw_api::time::parse_rfc3339(&activity_str)
                    .unwrap_or_else(|_| jiff::Timestamp::now());

                #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
                Ok(SessionMetadata {
                    key,
                    name,
                    created_at: created,
                    last_activity: activity,
                    message_count: count as usize,
                    agent_alias,
                    channel_id,
                    room_id,
                    sender_id,
                })
            },
        )
        .ok()
    }

    fn set_session_state(
        &self,
        session_key: &str,
        state: &str,
        turn_id: Option<&str>,
    ) -> std::io::Result<()> {
        let conn = self.conn.lock();
        let now = reiclaw_api::time::format_rfc3339(jiff::Timestamp::now());
        let started_at = if state == "running" {
            Some(now.as_str())
        } else {
            None
        };
        conn.execute(
            "UPDATE session_metadata SET state = ?1, turn_id = ?2, turn_started_at = ?3
             WHERE session_key = ?4",
            params![state, turn_id, started_at, session_key],
        )
        .map_err(std::io::Error::other)?;
        Ok(())
    }

    fn bridge_resume(
        &self,
        source: &reiclaw_api::bridge_intake::BridgeSource,
    ) -> std::io::Result<reiclaw_api::bridge_intake::BridgeResume> {
        self.bridge_resume_impl(source)
    }

    fn bridge_receipt(
        &self,
        source: &reiclaw_api::bridge_intake::BridgeSource,
        update_id: i64,
    ) -> std::io::Result<Option<reiclaw_api::bridge_intake::BridgeReceipt>> {
        self.bridge_receipt_impl(source, update_id)
    }

    fn bridge_record(
        &self,
        source: &reiclaw_api::bridge_intake::BridgeSource,
        input: &reiclaw_api::bridge_intake::BridgeInput,
    ) -> std::io::Result<reiclaw_api::bridge_intake::BridgeReceipt> {
        self.bridge_record_impl(source, input)
    }

    fn bridge_claim(
        &self,
        source: &reiclaw_api::bridge_intake::BridgeSource,
        update_id: i64,
    ) -> std::io::Result<bool> {
        self.bridge_claim_impl(source, update_id)
    }

    fn bridge_finish(
        &self,
        source: &reiclaw_api::bridge_intake::BridgeSource,
        update_id: i64,
        state: &str,
    ) -> std::io::Result<()> {
        self.bridge_finish_impl(source, update_id, state)
    }

    fn stage_checkpoint(
        &self,
        session_key: &str,
        up_to_message_id: i64,
        digest: &str,
    ) -> std::io::Result<SessionCheckpoint> {
        self.stage_checkpoint_impl(session_key, up_to_message_id, digest)
    }

    fn promote_staged_checkpoint(
        &self,
        session_key: &str,
    ) -> std::io::Result<Option<SessionCheckpoint>> {
        self.promote_staged_checkpoint_impl(session_key)
    }

    fn promote_staged_checkpoint_if_covered(
        &self,
        session_key: &str,
        covered_message_id: i64,
    ) -> std::io::Result<Option<SessionCheckpoint>> {
        self.promote_staged_checkpoint_bounded_impl(session_key, Some(covered_message_id))
    }

    fn load_session_window(&self, session_key: &str) -> std::io::Result<SessionWindow> {
        self.load_session_window_impl(session_key)
    }

    fn load_session_window_if_advanced(
        &self,
        session_key: &str,
        applied_watermark: i64,
    ) -> std::io::Result<Option<SessionWindow>> {
        self.load_session_window_if_advanced_impl(session_key, applied_watermark)
    }

    fn search_session_fts(
        &self,
        allowed_session_keys: &[&str],
        query: &str,
        limit: usize,
    ) -> std::io::Result<Vec<SessionFtsHit>> {
        self.search_session_fts_impl(allowed_session_keys, query, limit)
    }

    fn load_session_affect(
        &self,
        session_key: &str,
        agent_alias: &str,
    ) -> std::io::Result<Option<reiclaw_api::affect::AffectState>> {
        self.load_session_affect_impl(session_key, agent_alias)
    }

    fn save_session_affect(
        &self,
        session_key: &str,
        agent_alias: &str,
        state: &reiclaw_api::affect::AffectState,
    ) -> std::io::Result<()> {
        self.save_session_affect_impl(session_key, agent_alias, state)
    }

    fn delete_session_affect(&self, session_key: &str, agent_alias: &str) -> std::io::Result<()> {
        self.delete_session_affect_impl(session_key, agent_alias)
    }

    fn session_affect_aliases(&self, session_key: &str) -> Vec<String> {
        self.session_affect_aliases_impl(session_key)
    }

    fn record_request(
        &self,
        session_key: &str,
        request_id: &str,
        state: &str,
    ) -> std::io::Result<Option<RequestReceipt>> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(std::io::Error::other)?;
        let known = tx
            .prepare_cached(
                "SELECT state FROM session_requests WHERE session_key = ?1 AND request_id = ?2",
            )
            .and_then(|mut stmt| stmt.query_row(params![session_key, request_id], |row| row.get(0)))
            .optional()
            .map_err(std::io::Error::other)?;
        if let Some(state) = known {
            return Ok(Some(RequestReceipt::Duplicate { state }));
        }
        let cutoff = reiclaw_api::time::format_rfc3339(
            jiff::Timestamp::now()
                - jiff::SignedDuration::from_mins(i64::from(REQUEST_RECEIPT_PROTECTION_MINUTES)),
        );
        let per_session: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM session_requests WHERE session_key = ?1",
                params![session_key],
                |r| r.get(0),
            )
            .map_err(std::io::Error::other)?;
        if per_session >= REQUEST_RECEIPTS_PER_SESSION {
            tx.execute(
                "DELETE FROM session_requests WHERE session_key = ?1 AND accepted_at < ?2",
                params![session_key, cutoff],
            )
            .map_err(std::io::Error::other)?;
        }
        let global: i64 = tx
            .query_row("SELECT COUNT(*) FROM session_requests", [], |r| r.get(0))
            .map_err(std::io::Error::other)?;
        if global >= REQUEST_RECEIPTS_GLOBAL_CAP {
            tx.execute(
                "DELETE FROM session_requests WHERE accepted_at < ?1",
                params![cutoff],
            )
            .map_err(std::io::Error::other)?;
        }
        let (per_session, global): (i64, i64) = tx.query_row(
            "SELECT (SELECT COUNT(*) FROM session_requests WHERE session_key = ?1), (SELECT COUNT(*) FROM session_requests)",
            params![session_key], |r| Ok((r.get(0)?, r.get(1)?))).map_err(std::io::Error::other)?;
        if per_session >= REQUEST_RECEIPTS_PER_SESSION || global >= REQUEST_RECEIPTS_GLOBAL_CAP {
            return Err(std::io::Error::other(
                "protected request receipt capacity exhausted",
            ));
        }
        let now = reiclaw_api::time::format_rfc3339(jiff::Timestamp::now());
        tx.prepare_cached(
            "INSERT INTO session_requests (session_key, request_id, state, accepted_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?4)",
        )
        .and_then(|mut stmt| stmt.execute(params![session_key, request_id, state, now]))
        .map_err(std::io::Error::other)?;
        tx.commit().map_err(std::io::Error::other)?;
        Ok(Some(RequestReceipt::Recorded))
    }

    fn set_request_state(
        &self,
        session_key: &str,
        request_id: &str,
        state: &str,
    ) -> std::io::Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE session_requests SET state = ?1, updated_at = ?2
             WHERE session_key = ?3 AND request_id = ?4",
            params![
                state,
                reiclaw_api::time::format_rfc3339(jiff::Timestamp::now()),
                session_key,
                request_id
            ],
        )
        .map_err(std::io::Error::other)?;
        Ok(())
    }

    fn get_session_state(&self, session_key: &str) -> std::io::Result<Option<SessionState>> {
        let conn = self.read_conn();
        conn.query_row(
            "SELECT state, turn_id, turn_started_at FROM session_metadata WHERE session_key = ?1",
            params![session_key],
            |row| {
                let state: String = row.get(0)?;
                let turn_id: Option<String> = row.get(1)?;
                let started_str: Option<String> = row.get(2)?;
                let turn_started_at =
                    started_str.and_then(|s| reiclaw_api::time::parse_rfc3339(&s).ok());
                Ok(SessionState {
                    state,
                    turn_id,
                    turn_started_at,
                })
            },
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(std::io::Error::other(other)),
        })
    }

    fn list_running_sessions(&self) -> Vec<SessionMetadata> {
        let conn = self.read_conn();
        let mut stmt = match conn.prepare_cached(
            "SELECT session_key, created_at, last_activity, message_count, name, agent_alias, channel_id, room_id, sender_id
             FROM session_metadata WHERE state = 'running' ORDER BY turn_started_at DESC",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };

        let rows = match stmt.query_map([], |row| {
            let key: String = row.get(0)?;
            let created_str: String = row.get(1)?;
            let activity_str: String = row.get(2)?;
            let count: i64 = row.get(3)?;
            let name: Option<String> = row.get(4)?;
            let agent_alias: Option<String> = row.get(5)?;
            let channel_id: Option<String> = row.get(6)?;
            let room_id: Option<String> = row.get(7)?;
            let sender_id: Option<String> = row.get(8)?;
            let created = reiclaw_api::time::parse_rfc3339(&created_str)
                .unwrap_or_else(|_| jiff::Timestamp::now());
            let activity = reiclaw_api::time::parse_rfc3339(&activity_str)
                .unwrap_or_else(|_| jiff::Timestamp::now());
            #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
            Ok(SessionMetadata {
                key,
                name,
                created_at: created,
                last_activity: activity,
                message_count: count as usize,
                agent_alias,
                channel_id,
                room_id,
                sender_id,
            })
        }) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };

        rows.filter_map(|r| r.ok()).collect()
    }

    fn list_stuck_sessions(&self, threshold_secs: u64) -> Vec<SessionMetadata> {
        let conn = self.read_conn();
        let Ok(threshold_secs) = i64::try_from(threshold_secs) else {
            return Vec::new();
        };
        let Ok(cutoff) =
            jiff::Timestamp::now().checked_sub(jiff::SignedDuration::from_secs(threshold_secs))
        else {
            return Vec::new();
        };
        let cutoff = reiclaw_api::time::format_rfc3339(cutoff);
        let mut stmt = match conn.prepare_cached(
            "SELECT session_key, created_at, last_activity, message_count, name, agent_alias, channel_id, room_id, sender_id
             FROM session_metadata
             WHERE state = 'running' AND turn_started_at < ?1
             ORDER BY turn_started_at ASC",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };

        let rows = match stmt.query_map(params![cutoff], |row| {
            let key: String = row.get(0)?;
            let created_str: String = row.get(1)?;
            let activity_str: String = row.get(2)?;
            let count: i64 = row.get(3)?;
            let name: Option<String> = row.get(4)?;
            let agent_alias: Option<String> = row.get(5)?;
            let channel_id: Option<String> = row.get(6)?;
            let room_id: Option<String> = row.get(7)?;
            let sender_id: Option<String> = row.get(8)?;
            let created = reiclaw_api::time::parse_rfc3339(&created_str)
                .unwrap_or_else(|_| jiff::Timestamp::now());
            let activity = reiclaw_api::time::parse_rfc3339(&activity_str)
                .unwrap_or_else(|_| jiff::Timestamp::now());
            #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
            Ok(SessionMetadata {
                key,
                name,
                created_at: created,
                last_activity: activity,
                message_count: count as usize,
                agent_alias,
                channel_id,
                room_id,
                sender_id,
            })
        }) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };

        rows.filter_map(|r| r.ok()).collect()
    }

    fn search(&self, query: &SessionQuery) -> Vec<SessionMetadata> {
        let Some(keyword) = &query.keyword else {
            return self.list_sessions_with_metadata();
        };

        let conn = self.read_conn();
        #[allow(clippy::cast_possible_wrap)]
        let limit = query.limit.unwrap_or(50) as i64;

        // FTS5 search
        let mut stmt = match conn.prepare_cached(
            "SELECT DISTINCT f.session_key
             FROM sessions_fts f
             WHERE sessions_fts MATCH ?1
             LIMIT ?2",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };

        // Quote each word for FTS5
        let fts_query: String = keyword
            .split_whitespace()
            .map(|w| format!("\"{w}\""))
            .collect::<Vec<_>>()
            .join(" OR ");

        let keys: Vec<String> = match stmt.query_map(params![fts_query, limit], |row| row.get(0)) {
            Ok(r) => r.filter_map(|r| r.ok()).collect(),
            Err(_) => return Vec::new(),
        };

        // Look up metadata for matched sessions
        keys.iter()
            .filter_map(|key| {
                conn.query_row(
                    "SELECT created_at, last_activity, message_count, name, agent_alias, channel_id, room_id, sender_id FROM session_metadata WHERE session_key = ?1",
                    params![key],
                    |row| {
                        let created_str: String = row.get(0)?;
                        let activity_str: String = row.get(1)?;
                        let count: i64 = row.get(2)?;
                        let name: Option<String> = row.get(3)?;
                        let agent_alias: Option<String> = row.get(4)?;
                        let channel_id: Option<String> = row.get(5)?;
                        let room_id: Option<String> = row.get(6)?;
                        let sender_id: Option<String> = row.get(7)?;
                        Ok(SessionMetadata {
                            key: key.clone(),
                            name,
                            created_at: reiclaw_api::time::parse_rfc3339(&created_str)
                                .unwrap_or_else(|_| jiff::Timestamp::now()),
                            last_activity: reiclaw_api::time::parse_rfc3339(&activity_str)
                                .unwrap_or_else(|_| jiff::Timestamp::now()),
                            #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
                            message_count: count as usize,
                            agent_alias,
                            channel_id,
                            room_id,
                            sender_id,
                        })
                    },
                )
                .ok()
            })
            .collect()
    }

    fn set_session_agent_alias(&self, session_key: &str, agent_alias: &str) -> std::io::Result<()> {
        let conn = self.conn.lock();
        let alias_val = if agent_alias.is_empty() {
            None
        } else {
            Some(agent_alias)
        };
        let now = reiclaw_api::time::format_rfc3339(jiff::Timestamp::now());
        conn.execute(
            "INSERT INTO session_metadata (session_key, created_at, last_activity, message_count, agent_alias)
             VALUES (?1, ?2, ?3, 0, ?4)
             ON CONFLICT(session_key) DO UPDATE SET agent_alias = excluded.agent_alias",
            params![session_key, now, now, alias_val],
        )
        .map_err(std::io::Error::other)?;
        Ok(())
    }

    fn get_session_agent_alias(&self, session_key: &str) -> std::io::Result<Option<String>> {
        let conn = self.read_conn();
        conn.query_row(
            "SELECT agent_alias FROM session_metadata WHERE session_key = ?1",
            params![session_key],
            |row| row.get(0),
        )
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(std::io::Error::other(other)),
        })
    }

    fn set_session_context(
        &self,
        session_key: &str,
        context: SessionContext<'_>,
    ) -> std::io::Result<()> {
        let conn = self.conn.lock();
        fn normalize(v: Option<&str>) -> Option<&str> {
            v.map(str::trim).filter(|s| !s.is_empty())
        }
        let channel_id = normalize(context.channel_id);
        let room_id = normalize(context.room_id);
        let sender_id = normalize(context.sender_id);
        let now = reiclaw_api::time::format_rfc3339(jiff::Timestamp::now());
        conn.execute(
            "INSERT INTO session_metadata
                (session_key, created_at, last_activity, message_count, channel_id, room_id, sender_id)
             VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6)
             ON CONFLICT(session_key) DO UPDATE SET
                channel_id = COALESCE(excluded.channel_id, session_metadata.channel_id),
                room_id    = COALESCE(excluded.room_id,    session_metadata.room_id),
                sender_id  = COALESCE(excluded.sender_id,  session_metadata.sender_id)",
            params![session_key, now, now, channel_id, room_id, sender_id],
        )
        .map_err(std::io::Error::other)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn open_existing_preserves_missing_store_and_configures_connections() {
        let tmp = TempDir::new().unwrap();
        let path = SqliteSessionBackend::database_path(tmp.path());
        assert!(SqliteSessionBackend::open_existing(tmp.path()).is_err());
        assert!(!tmp.path().join("sessions").exists());
        std::fs::create_dir(tmp.path().join("sessions")).unwrap();
        assert!(SqliteSessionBackend::open_existing(tmp.path()).is_err());
        assert!(!path.exists());

        Connection::open(path)
            .unwrap()
            .execute_batch("CREATE TABLE legacy(id);")
            .unwrap();
        let db = SqliteSessionBackend::open_existing(tmp.path()).unwrap();
        let writer = db.conn.lock();
        let pragma = |conn: &Connection, name: &str| {
            conn.pragma_query_value(None, name, |row| row.get::<_, i64>(0))
                .unwrap()
        };
        assert_eq!(pragma(&writer, "busy_timeout"), 5000);
        assert_eq!(pragma(&writer, "synchronous"), 1);
        assert_eq!(pragma(&writer, "temp_store"), 2);
        assert!(writer.prepare("SELECT * FROM sessions").is_err());
        for reader in &db.readers {
            let reader = reader.lock();
            assert_eq!(pragma(&reader, "query_only"), 1);
            assert_eq!(pragma(&reader, "busy_timeout"), 5000);
            assert!(reader.execute("INSERT INTO legacy VALUES (1)", []).is_err());
        }
    }

    #[test]
    fn wal_readers_see_only_committed_messages_while_writer_is_held() {
        let tmp = TempDir::new().unwrap();
        let db = SqliteSessionBackend::new(tmp.path()).unwrap();
        db.append("s", &ChatMessage::user("before")).unwrap();
        let (send, recv) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let mut writer = db.conn.lock();
            let tx = writer
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            tx.execute("UPDATE sessions SET content = 'after'", [])
                .unwrap();
            scope.spawn(|| {
                let window = db.load_session_window("s").unwrap();
                send.send(window.delta_messages[0].1.message.content.clone())
                    .unwrap();
            });
            scope.spawn(|| {
                send.send(db.load_with_timestamps("s")[0].message.content.clone())
                    .unwrap();
            });
            scope.spawn(|| {
                let recent = db.load_recent_messages("s", None, 1).unwrap();
                send.send(recent[0].1.message.content.clone()).unwrap();
            });
            for _ in 0..3 {
                assert_eq!(
                    recv.recv_timeout(std::time::Duration::from_secs(2))
                        .unwrap(),
                    "before"
                );
            }
            tx.commit().unwrap();
        });
        assert_eq!(
            db.load_session_window("s").unwrap().delta_messages[0]
                .1
                .message
                .content,
            "after"
        );
        assert_eq!(db.load_with_timestamps("s")[0].message.content, "after");
        assert_eq!(
            db.load_recent_messages("s", None, 1).unwrap()[0]
                .1
                .message
                .content,
            "after"
        );
    }

    #[test]
    fn record_request_waits_for_writer_and_serializes_competing_handles() {
        use std::sync::{Barrier, mpsc};
        let tmp = TempDir::new().unwrap();
        let owner = SqliteSessionBackend::new(tmp.path()).unwrap();
        let observer = SqliteSessionBackend::open_existing(tmp.path()).unwrap();
        let (send, recv) = mpsc::channel();
        let start = Barrier::new(2);
        std::thread::scope(|scope| {
            let mut writer = owner.conn.lock();
            let tx = writer
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            scope.spawn(|| {
                start.wait();
                send.send(observer.record_request("s", "contended", "accepted"))
                    .unwrap();
            });
            start.wait();
            assert!(matches!(
                recv.recv_timeout(std::time::Duration::from_millis(300)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            tx.commit().unwrap();
            drop(writer);
            let first = owner.record_request("s", "contended", "accepted").unwrap();
            let second = recv.recv().unwrap().unwrap();
            let recorded = Some(RequestReceipt::Recorded);
            let duplicate = Some(RequestReceipt::Duplicate {
                state: "accepted".into(),
            });
            assert!(
                (first == recorded && second == duplicate)
                    || (second == recorded && first == duplicate)
            );
        });
    }

    /// The daemon's gateway, channels and bridge intake open the store
    /// together when it starts. On a fresh data dir every one of them must
    /// get a working store, not a lost `ALTER` race or a busy journal-mode
    /// switch.
    #[test]
    fn concurrent_first_openers_of_a_fresh_store_all_succeed() {
        const TRIALS: usize = 40;
        const OPENERS: usize = 4;
        for trial in 0..TRIALS {
            let tmp = TempDir::new().unwrap();
            let start = std::sync::Arc::new(std::sync::Barrier::new(OPENERS));
            let openers: Vec<_> = (0..OPENERS)
                .map(|opener| {
                    let (dir, start) = (tmp.path().to_path_buf(), std::sync::Arc::clone(&start));
                    std::thread::spawn(move || {
                        start.wait();
                        let backend = SqliteSessionBackend::new(&dir).map_err(|error| {
                            format!("trial {trial}, opener {opener}: {error:#}")
                        })?;
                        backend
                            .append(&format!("opener-{opener}"), &ChatMessage::user("hello"))
                            .map_err(|error| {
                                format!("trial {trial}, opener {opener} append: {error:#}")
                            })
                    })
                })
                .collect();
            for opener in openers {
                opener.join().unwrap().unwrap();
            }
            let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
            assert_eq!(backend.list_sessions().len(), OPENERS);
        }
    }

    #[test]
    fn round_trip_sqlite() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend
            .append("user1", &ChatMessage::user("hello"))
            .unwrap();
        backend
            .append("user1", &ChatMessage::assistant("hi"))
            .unwrap();

        let msgs = backend.load("user1");
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[1].role, "assistant");
    }

    #[test]
    fn normalized_session_key_and_history_survive_restart() {
        let tmp = TempDir::new().unwrap();
        let runtime_key =
            reiclaw_api::session_keys::sanitize_session_key("telegram_C123_1.2_user one");
        {
            let store = SqliteSessionBackend::new(tmp.path()).unwrap();
            let backend: &dyn SessionBackend = &store;
            assert!(backend.load("nonexistent").is_empty());
            backend
                .append(&runtime_key, &ChatMessage::user("first"))
                .unwrap();
            backend
                .append(&runtime_key, &ChatMessage::assistant("ack"))
                .unwrap();
        }
        let store = SqliteSessionBackend::new(tmp.path()).unwrap();
        let listed = store.list_sessions();
        assert_eq!(listed, vec![runtime_key]);
        let messages = store.load(&listed[0]);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[0].content, "first");
        assert_eq!(messages[1].role, "assistant");
        assert_eq!(messages[1].content, "ack");

        // Keys are bound SQL values, including punctuation that used to need
        // filename escaping in the retired backend.
        store
            .append("telegram/thread:123/user", &ChatMessage::user("test"))
            .unwrap();
        assert_eq!(store.load("telegram/thread:123/user").len(), 1);
    }

    #[test]
    fn update_last_via_trait_is_atomic_with_metadata_and_fts() {
        let tmp = TempDir::new().unwrap();
        let store = SqliteSessionBackend::new(tmp.path()).unwrap();
        let backend: &dyn SessionBackend = &store;
        let key = "update_test";
        assert!(
            !backend
                .update_last("missing", &ChatMessage::assistant("new"))
                .unwrap()
        );
        backend.append(key, &ChatMessage::user("first")).unwrap();
        backend.append(key, &ChatMessage::assistant("old")).unwrap();
        let before = backend.get_session_metadata(key).unwrap();
        store
            .conn
            .lock()
            .execute_batch(
                "CREATE TEMP TRIGGER reject_last_activity BEFORE UPDATE ON session_metadata
             BEGIN SELECT RAISE(ABORT, 'injected metadata failure'); END;",
            )
            .unwrap();

        assert!(
            backend
                .update_last(key, &ChatMessage::assistant("new"))
                .is_err()
        );
        let messages = backend.load(key);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].content, "first");
        assert_eq!(messages[1].content, "old");
        let after = backend.get_session_metadata(key).unwrap();
        assert_eq!(after.last_activity, before.last_activity);
        assert_eq!(after.message_count, 2);
        let matches = |keyword: &str| {
            backend.search(&SessionQuery {
                keyword: Some(keyword.into()),
                limit: Some(10),
            })
        };
        assert_eq!(matches("old").len(), 1);
        assert!(matches("new").is_empty());

        store
            .conn
            .lock()
            .execute_batch("DROP TRIGGER reject_last_activity;")
            .unwrap();
        assert!(
            backend
                .update_last(key, &ChatMessage::assistant("new"))
                .unwrap()
        );
        let messages = backend.load(key);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].content, "first");
        assert_eq!(messages[1].content, "new");
        assert!(matches("old").is_empty());
        assert_eq!(matches("new").len(), 1);
    }

    #[test]
    fn concurrent_update_and_append_preserve_a_serial_history_across_handles() {
        for _ in 0..16 {
            let tmp = TempDir::new().unwrap();
            let updater = SqliteSessionBackend::new(tmp.path()).unwrap();
            let appender = SqliteSessionBackend::new(tmp.path()).unwrap();
            let key = "concurrent_update";
            updater.append(key, &ChatMessage::user("first")).unwrap();
            updater.append(key, &ChatMessage::assistant("old")).unwrap();
            let start = std::sync::Barrier::new(3);
            std::thread::scope(|scope| {
                let update = scope.spawn(|| {
                    start.wait();
                    updater.update_last(key, &ChatMessage::assistant("new"))
                });
                let append = scope.spawn(|| {
                    start.wait();
                    appender.append(key, &ChatMessage::user("concurrent"))
                });
                start.wait();
                assert!(update.join().unwrap().unwrap());
                append.join().unwrap().unwrap();
            });
            let messages = updater.load(key);
            let contents: Vec<_> = messages
                .iter()
                .map(|message| message.content.as_str())
                .collect();
            // Either writer can acquire SQLite's transaction first. The append
            // must never be lost by an overlapping history rewrite.
            assert!(
                contents == ["first", "new", "concurrent"] || contents == ["first", "old", "new"],
                "non-serial history: {contents:?}"
            );
            assert_eq!(updater.get_session_metadata(key).unwrap().message_count, 3);
        }
    }

    #[test]
    fn remove_last_sqlite() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend.append("u", &ChatMessage::user("a")).unwrap();
        backend.append("u", &ChatMessage::user("b")).unwrap();

        assert!(backend.remove_last("u").unwrap());
        let msgs = backend.load("u");
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].content, "a");
    }

    #[test]
    fn remove_last_rolls_back_on_metadata_failure() {
        let tmp = TempDir::new().unwrap();
        let db = SqliteSessionBackend::new(tmp.path()).unwrap();
        db.append("s", &ChatMessage::user("retained")).unwrap();
        db.conn
            .lock()
            .execute_batch(
                "CREATE TRIGGER reject_count BEFORE UPDATE ON session_metadata
             BEGIN SELECT RAISE(ABORT, 'metadata unavailable'); END;",
            )
            .unwrap();
        assert!(db.remove_last("s").is_err());
        assert_eq!(db.load("s")[0].content, "retained");
        assert_eq!(db.get_session_metadata("s").unwrap().message_count, 1);
    }

    #[test]
    fn remove_last_empty_sqlite() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        assert!(!backend.remove_last("nonexistent").unwrap());
    }

    #[test]
    fn list_sessions_sqlite() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend.append("a", &ChatMessage::user("hi")).unwrap();
        backend.append("b", &ChatMessage::user("hey")).unwrap();

        let sessions = backend.list_sessions();
        assert_eq!(sessions.len(), 2);
    }

    #[test]
    fn metadata_tracks_counts() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend.append("s1", &ChatMessage::user("a")).unwrap();
        backend.append("s1", &ChatMessage::user("b")).unwrap();
        backend.append("s1", &ChatMessage::user("c")).unwrap();

        let meta = backend.list_sessions_with_metadata();
        assert_eq!(meta.len(), 1);
        assert_eq!(meta[0].message_count, 3);
    }

    #[test]
    fn fts5_search_finds_content() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend
            .append(
                "code_chat",
                &ChatMessage::user("How do I parse JSON in Rust?"),
            )
            .unwrap();
        backend
            .append("weather", &ChatMessage::user("What's the weather today?"))
            .unwrap();

        let results = backend.search(&SessionQuery {
            keyword: Some("Rust".into()),
            limit: Some(10),
        });
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].key, "code_chat");
    }

    #[test]
    fn fts5_update_trigger_syncs_index() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend
            .append("chat", &ChatMessage::user("hello world"))
            .unwrap();

        // Verify initial content is searchable
        let results = backend.search(&SessionQuery {
            keyword: Some("hello".into()),
            limit: Some(10),
        });
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].key, "chat");

        // Directly update the session content (simulates update_last behavior)
        {
            let conn = backend.conn.lock();
            conn.execute(
                "UPDATE sessions SET content = ?1 WHERE session_key = ?2",
                params!["goodbye world", "chat"],
            )
            .unwrap();
        }

        // Old keyword should no longer match
        let results = backend.search(&SessionQuery {
            keyword: Some("hello".into()),
            limit: Some(10),
        });
        assert!(results.is_empty());

        // New keyword should match after UPDATE trigger syncs FTS index
        let results = backend.search(&SessionQuery {
            keyword: Some("goodbye".into()),
            limit: Some(10),
        });
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].key, "chat");
    }

    #[test]
    fn cleanup_stale_removes_old_sessions() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        // Insert a session with old timestamp
        {
            let conn = backend.conn.lock();
            let old_time = reiclaw_api::time::format_rfc3339(
                jiff::Timestamp::now() - jiff::SignedDuration::from_hours(100),
            );
            conn.execute(
                "INSERT INTO sessions (session_key, role, content, created_at) VALUES (?1, ?2, ?3, ?4)",
                params!["old_session", "user", "ancient", old_time],
            ).unwrap();
            conn.execute(
                "INSERT INTO session_metadata (session_key, created_at, last_activity, message_count) VALUES (?1, ?2, ?3, 1)",
                params!["old_session", old_time, old_time],
            ).unwrap();
        }

        backend
            .append("new_session", &ChatMessage::user("fresh"))
            .unwrap();

        let cleaned = backend.cleanup_stale(48).unwrap(); // 48h TTL
        assert_eq!(cleaned, 1);

        let sessions = backend.list_sessions();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0], "new_session");
    }

    #[test]
    fn cleanup_stale_sweeps_request_receipts() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        let old_time = reiclaw_api::time::format_rfc3339(
            jiff::Timestamp::now() - jiff::SignedDuration::from_hours(100),
        );

        // A stale session with a receipt, and an old orphaned receipt whose
        // session never got a metadata row.
        {
            let conn = backend.conn.lock();
            conn.execute(
                "INSERT INTO session_metadata (session_key, created_at, last_activity, message_count) VALUES (?1, ?2, ?2, 0)",
                params!["stale", old_time],
            ).unwrap();
            for key in ["stale", "orphan_old"] {
                conn.execute(
                    "INSERT INTO session_requests (session_key, request_id, state, accepted_at, updated_at) VALUES (?1, 'r1', 'done', ?2, ?2)",
                    params![key, old_time],
                ).unwrap();
            }
        }
        // A live session's receipt and a fresh orphan (recorded before the
        // session's first append) must survive.
        backend.append("live", &ChatMessage::user("hi")).unwrap();
        backend.record_request("live", "r1", "accepted").unwrap();
        backend
            .record_request("orphan_new", "r1", "accepted")
            .unwrap();

        assert_eq!(backend.cleanup_stale(48).unwrap(), 1);

        let remaining: Vec<String> = {
            let conn = backend.conn.lock();
            let mut stmt = conn
                .prepare("SELECT session_key FROM session_requests ORDER BY session_key")
                .unwrap();
            stmt.query_map([], |row| row.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert_eq!(
            remaining,
            vec!["live".to_string(), "orphan_new".to_string()]
        );
    }

    #[test]
    fn clear_messages_removes_rows_keeps_metadata() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend.append("s1", &ChatMessage::user("hello")).unwrap();
        backend.append("s1", &ChatMessage::assistant("hi")).unwrap();
        backend.set_session_name("s1", "My Session").unwrap();

        let cleared = backend.clear_messages("s1").unwrap();
        assert_eq!(cleared, 2);
        assert!(backend.load("s1").is_empty());
        // Session still exists in metadata with name preserved
        let meta = backend.list_sessions_with_metadata();
        assert_eq!(meta.len(), 1);
        assert_eq!(meta[0].message_count, 0);
        assert_eq!(meta[0].name.as_deref(), Some("My Session"));
    }

    #[test]
    fn clear_messages_empty_returns_zero() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        assert_eq!(backend.clear_messages("nonexistent").unwrap(), 0);
    }

    #[test]
    fn clear_messages_does_not_affect_other_sessions() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend.append("s1", &ChatMessage::user("hello")).unwrap();
        backend.append("s2", &ChatMessage::user("world")).unwrap();

        backend.clear_messages("s1").unwrap();
        assert!(backend.load("s1").is_empty());
        assert_eq!(backend.load("s2").len(), 1);
    }

    #[test]
    fn clear_messages_then_append_works() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend.append("s1", &ChatMessage::user("old")).unwrap();
        backend.clear_messages("s1").unwrap();
        backend.append("s1", &ChatMessage::user("new")).unwrap();

        let messages = backend.load("s1");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content, "new");
        // Metadata count should reflect the new message
        let meta = backend.list_sessions_with_metadata();
        assert_eq!(meta[0].message_count, 1);
    }

    #[test]
    fn request_receipts_record_once_and_report_duplicates_with_state() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        assert_eq!(
            backend.record_request("s1", "r1", "accepted").unwrap(),
            Some(RequestReceipt::Recorded)
        );
        // The same id on another session is a different request.
        assert_eq!(
            backend.record_request("s2", "r1", "accepted").unwrap(),
            Some(RequestReceipt::Recorded)
        );
        backend.set_request_state("s1", "r1", "done").unwrap();
        assert_eq!(
            backend.record_request("s1", "r1", "accepted").unwrap(),
            Some(RequestReceipt::Duplicate {
                state: "done".into()
            })
        );

        // Receipts survive reopening the database.
        drop(backend);
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        assert!(matches!(
            backend.record_request("s1", "r1", "accepted").unwrap(),
            Some(RequestReceipt::Duplicate { .. })
        ));
    }

    #[test]
    fn request_receipts_are_bounded_and_deleted_with_the_session() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        backend.append("s1", &ChatMessage::user("hello")).unwrap();
        for i in 0..REQUEST_RECEIPTS_PER_SESSION {
            backend
                .record_request("s1", &format!("r{i}"), "accepted")
                .unwrap();
        }
        assert!(
            backend
                .record_request("s1", "overflow", "accepted")
                .is_err()
        );
        assert_eq!(
            backend.record_request("s1", "r0", "accepted").unwrap(),
            Some(RequestReceipt::Duplicate {
                state: "accepted".into()
            })
        );
        // Capacity may reclaim receipts only after the protected retry window.
        let old = reiclaw_api::time::format_rfc3339(
            jiff::Timestamp::now()
                - jiff::SignedDuration::from_mins(
                    i64::from(REQUEST_RECEIPT_PROTECTION_MINUTES) + 1,
                ),
        );
        backend
            .conn
            .lock()
            .execute(
                "UPDATE session_requests SET accepted_at = ?1 WHERE request_id = 'r0'",
                params![old],
            )
            .unwrap();
        backend.set_request_state("s1", "r0", "done").unwrap();
        assert_eq!(
            backend
                .record_request("s1", "overflow", "accepted")
                .unwrap(),
            Some(RequestReceipt::Recorded)
        );
        assert!(matches!(
            backend.record_request("s1", "r1", "accepted").unwrap(),
            Some(RequestReceipt::Duplicate { .. })
        ));
        assert!(backend.delete_session("s1").unwrap());
        assert_eq!(
            backend.record_request("s1", "r1", "accepted").unwrap(),
            Some(RequestReceipt::Recorded)
        );
    }

    #[test]
    fn request_receipts_are_globally_bounded_across_sessions() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        for i in 0..REQUEST_RECEIPTS_GLOBAL_CAP {
            backend
                .record_request(&format!("gw_{i}"), "r1", "accepted")
                .unwrap();
        }
        for i in 0..200 {
            assert!(
                backend
                    .record_request(&format!("overflow_{i}"), "r1", "accepted")
                    .is_err()
            );
        }
        let rows: i64 = backend
            .conn
            .lock()
            .query_row("SELECT COUNT(*) FROM session_requests", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, REQUEST_RECEIPTS_GLOBAL_CAP);
        assert!(matches!(
            backend.record_request("gw_0", "r1", "accepted").unwrap(),
            Some(RequestReceipt::Duplicate { .. })
        ));
        let old = reiclaw_api::time::format_rfc3339(
            jiff::Timestamp::now()
                - jiff::SignedDuration::from_mins(
                    i64::from(REQUEST_RECEIPT_PROTECTION_MINUTES) + 1,
                ),
        );
        backend
            .conn
            .lock()
            .execute(
                "UPDATE session_requests SET accepted_at = ?1 WHERE session_key = 'gw_0'",
                params![old],
            )
            .unwrap();
        assert_eq!(
            backend.record_request("new", "r1", "accepted").unwrap(),
            Some(RequestReceipt::Recorded)
        );
        assert!(matches!(
            backend.record_request("gw_1", "r1", "accepted").unwrap(),
            Some(RequestReceipt::Duplicate { .. })
        ));
    }

    #[test]
    fn delete_session_removes_all_data() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend.append("s1", &ChatMessage::user("hello")).unwrap();
        backend.append("s1", &ChatMessage::assistant("hi")).unwrap();
        backend.append("s2", &ChatMessage::user("other")).unwrap();

        assert!(backend.delete_session("s1").unwrap());
        assert!(backend.load("s1").is_empty());
        assert_eq!(backend.list_sessions().len(), 1);
        assert_eq!(backend.list_sessions()[0], "s2");
    }

    #[test]
    fn delete_session_returns_false_for_missing() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        assert!(!backend.delete_session("nonexistent").unwrap());
    }

    #[test]
    fn session_exists_tracks_metadata_row() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        assert!(!backend.session_exists("ghost"));

        backend
            .append("ghost", &ChatMessage::user("first"))
            .unwrap();
        assert!(backend.session_exists("ghost"));

        assert!(backend.delete_session("ghost").unwrap());
        assert!(!backend.session_exists("ghost"));
    }

    #[test]
    fn set_session_name_persists() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend.append("s1", &ChatMessage::user("hello")).unwrap();
        backend.set_session_name("s1", "My Session").unwrap();

        let meta = backend.list_sessions_with_metadata();
        assert_eq!(meta.len(), 1);
        assert_eq!(meta[0].name.as_deref(), Some("My Session"));
    }

    #[test]
    fn set_session_name_updates_existing() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend.append("s1", &ChatMessage::user("hello")).unwrap();
        backend.set_session_name("s1", "First").unwrap();
        backend.set_session_name("s1", "Second").unwrap();

        let meta = backend.list_sessions_with_metadata();
        assert_eq!(meta[0].name.as_deref(), Some("Second"));
    }

    #[test]
    fn sessions_without_name_return_none() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend.append("s1", &ChatMessage::user("hello")).unwrap();

        let meta = backend.list_sessions_with_metadata();
        assert_eq!(meta.len(), 1);
        assert!(meta[0].name.is_none());
    }

    // ── session state tests ─────────────────────────────────────────

    #[test]
    fn session_state_idle_to_running() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        backend.append("s1", &ChatMessage::user("hello")).unwrap();

        backend
            .set_session_state("s1", "running", Some("turn-1"))
            .unwrap();
        let state = backend.get_session_state("s1").unwrap().unwrap();
        assert_eq!(state.state, "running");
        assert_eq!(state.turn_id.as_deref(), Some("turn-1"));
        assert!(state.turn_started_at.is_some());
    }

    #[test]
    fn session_state_running_to_idle() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        backend.append("s1", &ChatMessage::user("hello")).unwrap();

        backend
            .set_session_state("s1", "running", Some("turn-1"))
            .unwrap();
        backend.set_session_state("s1", "idle", None).unwrap();

        let state = backend.get_session_state("s1").unwrap().unwrap();
        assert_eq!(state.state, "idle");
        assert!(state.turn_id.is_none());
        assert!(state.turn_started_at.is_none());
    }

    #[test]
    fn session_state_running_to_error() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        backend.append("s1", &ChatMessage::user("hello")).unwrap();

        backend
            .set_session_state("s1", "running", Some("turn-1"))
            .unwrap();
        backend
            .set_session_state("s1", "error", Some("turn-1"))
            .unwrap();

        let state = backend.get_session_state("s1").unwrap().unwrap();
        assert_eq!(state.state, "error");
        assert_eq!(state.turn_id.as_deref(), Some("turn-1"));
    }

    #[test]
    fn list_running_sessions_returns_running_only() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend.append("s1", &ChatMessage::user("a")).unwrap();
        backend.append("s2", &ChatMessage::user("b")).unwrap();
        backend.append("s3", &ChatMessage::user("c")).unwrap();

        backend
            .set_session_state("s1", "running", Some("t1"))
            .unwrap();
        backend
            .set_session_state("s2", "running", Some("t2"))
            .unwrap();
        // s3 stays idle (default)

        let running = backend.list_running_sessions();
        assert_eq!(running.len(), 2);
        let keys: Vec<&str> = running.iter().map(|m| m.key.as_str()).collect();
        assert!(keys.contains(&"s1"));
        assert!(keys.contains(&"s2"));
    }

    #[test]
    fn list_stuck_sessions_detects_old_running() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        backend.append("s1", &ChatMessage::user("a")).unwrap();

        // Manually set an old turn_started_at
        {
            let conn = backend.conn.lock();
            let old_time = reiclaw_api::time::format_rfc3339(
                jiff::Timestamp::now() - jiff::SignedDuration::from_secs(600),
            );
            conn.execute(
                "UPDATE session_metadata SET state = 'running', turn_id = 'old', turn_started_at = ?1 WHERE session_key = 's1'",
                params![old_time],
            ).unwrap();
        }

        let stuck = backend.list_stuck_sessions(300); // 5 min threshold
        assert_eq!(stuck.len(), 1);
        assert_eq!(stuck[0].key, "s1");

        // Not stuck if threshold is longer
        let not_stuck = backend.list_stuck_sessions(900); // 15 min threshold
        assert_eq!(not_stuck.len(), 0);
    }

    #[test]
    fn get_session_state_nonexistent() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        let state = backend.get_session_state("nonexistent").unwrap();
        assert!(state.is_none());
    }

    #[test]
    fn session_state_migration_preserves_data() {
        let tmp = TempDir::new().unwrap();
        // Create backend (runs migration)
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        backend.append("s1", &ChatMessage::user("hello")).unwrap();

        // Re-open (migration should be idempotent)
        drop(backend);
        let backend2 = SqliteSessionBackend::new(tmp.path()).unwrap();
        let msgs = backend2.load("s1");
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].content, "hello");

        // State should default to idle
        let state = backend2.get_session_state("s1").unwrap().unwrap();
        assert_eq!(state.state, "idle");
    }

    #[test]
    fn empty_name_clears_to_none() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend.append("s1", &ChatMessage::user("hello")).unwrap();
        backend.set_session_name("s1", "Named").unwrap();
        backend.set_session_name("s1", "").unwrap();

        let meta = backend.list_sessions_with_metadata();
        assert!(meta[0].name.is_none());
    }

    // ── get_session_metadata tests ─────────────────────────────────

    #[test]
    fn get_session_metadata_returns_full_metadata() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend.append("s1", &ChatMessage::user("hello")).unwrap();
        backend.append("s1", &ChatMessage::assistant("hi")).unwrap();
        backend.set_session_name("s1", "My Chat").unwrap();

        let meta = backend.get_session_metadata("s1").unwrap();
        assert_eq!(meta.key, "s1");
        assert_eq!(meta.name.as_deref(), Some("My Chat"));
        assert_eq!(meta.message_count, 2);
    }

    #[test]
    fn get_session_metadata_returns_none_for_missing() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        assert!(backend.get_session_metadata("nonexistent").is_none());
    }

    #[test]
    fn agent_alias_roundtrips_through_metadata() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend.append("s1", &ChatMessage::user("hello")).unwrap();
        backend.set_session_agent_alias("s1", "scout").unwrap();

        let meta = backend.get_session_metadata("s1").unwrap();
        assert_eq!(meta.agent_alias.as_deref(), Some("scout"));

        let listed = backend.list_sessions_with_metadata();
        let row = listed.iter().find(|m| m.key == "s1").unwrap();
        assert_eq!(row.agent_alias.as_deref(), Some("scout"));

        // Standalone getter also works.
        let alias = backend.get_session_agent_alias("s1").unwrap();
        assert_eq!(alias.as_deref(), Some("scout"));
    }

    #[test]
    fn rename_agent_attribution_repoints_only_matching_sessions() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        backend.append("s1", &ChatMessage::user("hi")).unwrap();
        backend.set_session_agent_alias("s1", "scout").unwrap();
        backend.append("s2", &ChatMessage::user("yo")).unwrap();
        backend.set_session_agent_alias("s2", "other").unwrap();

        // Rename scout → ranger: the conversation history is kept and its
        // attribution follows the renamed agent (contrast clear, which NULLs it).
        let n = backend.rename_agent_attribution("scout", "ranger").unwrap();
        assert_eq!(n, 1);
        assert_eq!(
            backend.get_session_agent_alias("s1").unwrap().as_deref(),
            Some("ranger")
        );
        // unrelated session untouched
        assert_eq!(
            backend.get_session_agent_alias("s2").unwrap().as_deref(),
            Some("other")
        );
        // unknown source → 0
        assert_eq!(backend.rename_agent_attribution("ghost", "x").unwrap(), 0);
    }

    #[test]
    fn agent_alias_set_before_any_append_upserts_metadata() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        // No prior append — metadata row does not exist yet. UPSERT
        // path must still record the alias so the WS handshake can
        // attribute the session before the first user message lands.
        backend.set_session_agent_alias("s1", "scout").unwrap();

        let alias = backend.get_session_agent_alias("s1").unwrap();
        assert_eq!(alias.as_deref(), Some("scout"));
    }

    #[test]
    fn session_context_roundtrips_channel_room_sender() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend.append("s1", &ChatMessage::user("hello")).unwrap();
        backend
            .set_session_context(
                "s1",
                SessionContext {
                    channel_id: Some("telegram.clamps"),
                    room_id: Some("1234567890"),
                    sender_id: Some("@user:matrix"),
                },
            )
            .unwrap();

        let meta = backend.get_session_metadata("s1").unwrap();
        assert_eq!(meta.channel_id.as_deref(), Some("telegram.clamps"));
        assert_eq!(meta.room_id.as_deref(), Some("1234567890"));
        assert_eq!(meta.sender_id.as_deref(), Some("@user:matrix"));

        // Second call with partial context must NOT clear the columns
        // already filled in — set_session_context is additive.
        backend
            .set_session_context(
                "s1",
                SessionContext {
                    channel_id: None,
                    room_id: Some("1234567890"),
                    sender_id: None,
                },
            )
            .unwrap();
        let meta = backend.get_session_metadata("s1").unwrap();
        assert_eq!(meta.channel_id.as_deref(), Some("telegram.clamps"));
        assert_eq!(meta.sender_id.as_deref(), Some("@user:matrix"));
    }

    #[test]
    fn session_context_creates_metadata_row_before_first_append() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend
            .set_session_context(
                "s1",
                SessionContext {
                    channel_id: Some("telegram.production"),
                    room_id: None,
                    sender_id: Some("@alice"),
                },
            )
            .unwrap();

        let meta = backend.get_session_metadata("s1").unwrap();
        assert_eq!(meta.channel_id.as_deref(), Some("telegram.production"));
        assert_eq!(meta.sender_id.as_deref(), Some("@alice"));
        assert!(meta.room_id.is_none());
    }

    #[test]
    fn get_session_metadata_matches_list() {
        let tmp = TempDir::new().unwrap();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();

        backend.append("s1", &ChatMessage::user("a")).unwrap();
        backend.append("s1", &ChatMessage::user("b")).unwrap();
        backend.append("s2", &ChatMessage::user("c")).unwrap();

        let single = backend.get_session_metadata("s1").unwrap();
        let all = backend.list_sessions_with_metadata();
        let from_list = all.iter().find(|m| m.key == "s1").unwrap();

        assert_eq!(single.message_count, from_list.message_count);
        assert_eq!(single.name, from_list.name);
        assert_eq!(single.created_at, from_list.created_at);
        assert_eq!(single.last_activity, from_list.last_activity);
    }
}
