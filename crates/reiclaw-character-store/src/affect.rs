use super::*;
use reiclaw_character::affect::{AffectState, AffectVisualHint};

pub(crate) const DDL: &str = "PRAGMA journal_mode=WAL;
PRAGMA busy_timeout=5000;
CREATE TABLE IF NOT EXISTS character_affect(
 owner_id TEXT NOT NULL,agent_id TEXT NOT NULL,session_id TEXT NOT NULL,
 state_json TEXT NOT NULL,revision INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,
 PRIMARY KEY(owner_id,agent_id,session_id));
CREATE TABLE IF NOT EXISTS character_affect_turns(
 owner_id TEXT NOT NULL,agent_id TEXT NOT NULL,session_id TEXT NOT NULL,turn_id TEXT NOT NULL,
 clean_output TEXT NOT NULL,state_revision INTEGER NOT NULL,visual_hint_json TEXT NOT NULL,created_at_ms INTEGER NOT NULL,
 PRIMARY KEY(owner_id,agent_id,session_id,turn_id));";

pub struct VersionedAffect {
    pub state: AffectState,
    pub revision: u64,
}
#[derive(Debug, serde::Serialize, PartialEq)]
pub struct TurnResult {
    pub clean_output: String,
    pub state_revision: u64,
    pub visual_hint: AffectVisualHint,
}
pub trait AffectRepository: Send + Sync {
    /// Keep the revision even when a reset has cleared the session state.
    fn load(&self, key: &SessionKey) -> StoreResult<(Option<AffectState>, u64)>;
    fn compare_and_set(
        &self,
        key: &SessionKey,
        expected_revision: u64,
        state: &AffectState,
        now_ms: i64,
    ) -> StoreResult<u64>;
    fn reset(&self, key: &SessionKey) -> StoreResult<u64>;
    fn turn(&self, key: &SessionKey, id: &str) -> StoreResult<Option<TurnResult>>;
    fn finish_turn(
        &self,
        key: &SessionKey,
        id: &str,
        expected: u64,
        state: &AffectState,
        clean: String,
        now: i64,
    ) -> StoreResult<TurnResult>;
}
impl CharacterStore {
    fn parts<'a>(&self, key: &'a SessionKey) -> StoreResult<[&'a str; 3]> {
        if key.character.owner_id != self.owner {
            return Err(Error::Permission);
        }
        Ok([
            &key.character.owner_id,
            &key.character.agent_id,
            &key.session_id,
        ])
    }
}
fn cached(
    db: &Connection,
    [owner, agent, session]: [&str; 3],
    id: &str,
) -> StoreResult<Option<TurnResult>> {
    let row: Option<(String, u64, String)> = db
        .query_row(
            "SELECT clean_output, state_revision, visual_hint_json FROM character_affect_turns
         WHERE owner_id=? AND agent_id=? AND session_id=? AND turn_id=?",
            [owner, agent, session, id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    row.map(|(clean_output, state_revision, hint)| {
        Ok(TurnResult {
            clean_output,
            state_revision,
            visual_hint: serde_json::from_str(&hint)?,
        })
    })
    .transpose()
}
fn save(
    db: &Connection,
    [owner, agent, session]: [&str; 3],
    expected: u64,
    state: &AffectState,
    now: i64,
) -> StoreResult<u64> {
    let json = serde_json::to_string(state)?;
    let count = if expected == 0 {
        db.execute(
            "INSERT INTO character_affect VALUES(?,?,?,?,1,?) ON CONFLICT DO NOTHING",
            params![owner, agent, session, json, now],
        )?
    } else {
        db.execute(
            "UPDATE character_affect SET state_json=?, revision=revision+1, updated_at_ms=?
             WHERE owner_id=? AND agent_id=? AND session_id=? AND revision=?",
            params![json, now, owner, agent, session, expected],
        )?
    };
    if count != 1 {
        return Err(Error::Conflict);
    }
    Ok(expected + 1)
}
impl AffectRepository for CharacterStore {
    fn load(&self, key: &SessionKey) -> StoreResult<(Option<AffectState>, u64)> {
        let row: Option<(String, u64)> = self
            .affect
            .lock()
            .query_row(
                "SELECT state_json, revision FROM character_affect
             WHERE owner_id=? AND agent_id=? AND session_id=?",
                self.parts(key)?,
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            Some((json, revision)) => Ok((serde_json::from_str(&json)?, revision)),
            None => Ok((None, 0)),
        }
    }
    fn compare_and_set(
        &self,
        key: &SessionKey,
        expected: u64,
        state: &AffectState,
        now: i64,
    ) -> StoreResult<u64> {
        save(&self.affect.lock(), self.parts(key)?, expected, state, now)
    }
    fn reset(&self, key: &SessionKey) -> StoreResult<u64> {
        let mut db = self.affect.lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // A DELETE would let a pre-reset writer match a reused revision.
        let revision = tx.query_row(
            "INSERT INTO character_affect VALUES(?,?,?,'null',1,unixepoch('subsec')*1000)
             ON CONFLICT(owner_id,agent_id,session_id) DO UPDATE SET
                state_json='null', revision=revision+1, updated_at_ms=excluded.updated_at_ms
             RETURNING revision",
            self.parts(key)?,
            |r| r.get(0),
        )?;
        tx.execute(
            "DELETE FROM character_affect_turns WHERE owner_id=? AND agent_id=? AND session_id=?",
            self.parts(key)?,
        )?;
        tx.commit()?;
        Ok(revision)
    }
    fn turn(&self, key: &SessionKey, id: &str) -> StoreResult<Option<TurnResult>> {
        cached(&self.affect.lock(), self.parts(key)?, id)
    }
    fn finish_turn(
        &self,
        key: &SessionKey,
        id: &str,
        expected: u64,
        state: &AffectState,
        clean: String,
        now: i64,
    ) -> StoreResult<TurnResult> {
        let mut db = self.affect.lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let parts = self.parts(key)?;
        if let Some(result) = cached(&tx, parts, id)? {
            return Ok(result);
        }
        let revision = save(&tx, parts, expected, state, now)?;
        let [owner, agent, session] = parts;
        let hint = state.visual_hint();
        tx.execute(
            "INSERT INTO character_affect_turns VALUES(?,?,?,?,?,?,?,?)",
            params![
                owner,
                agent,
                session,
                id,
                clean,
                revision,
                serde_json::to_string(&hint)?,
                now
            ],
        )?;
        tx.commit()?;
        Ok(TurnResult {
            clean_output: clean,
            state_revision: revision,
            visual_hint: hint,
        })
    }
}
