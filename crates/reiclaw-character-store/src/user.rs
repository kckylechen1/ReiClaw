use super::*;
use reiclaw_character::user_model::{ApplicabilityContext, Scope};
pub const USER_MODEL_STATEMENT_MAX_BYTES: usize = 240;

pub fn validate_review_text(text: &str) -> Result<(), rusqlite::Error> {
    if text.trim().is_empty()
        || text.len() > USER_MODEL_STATEMENT_MAX_BYTES
        || text.chars().any(char::is_control)
    {
        return Err(rusqlite::Error::InvalidParameterName(
            "statement must be a non-empty single line of at most 240 bytes".into(),
        ));
    }
    Ok(())
}

fn is_owner_correction_key(key: &str) -> bool {
    key.strip_prefix("oc.").is_some_and(|digest| {
        digest.len() == 60
            && digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// U5 corrections use an agent/session-local namespace, while historical
/// semantic-key supersession remains unchanged for every other producer.
fn owner_correction_key(agent: &str, session: &str, semantic_key: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(b"owner-correction\0");
    for part in [agent, session, semantic_key] {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    let digest = format!("{:x}", digest.finalize());
    format!("oc.{}", &digest[..60])
}

/// Resolve provenance from the immutable candidate, never from revision prose
/// or a duplicated agent column. Malformed reserved-namespace rows project nowhere.
fn correction_evidence_matches(evidence: &str, agent: &str, session: &str, key: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(evidence) else {
        return false;
    };
    let Some(submitted_key) = value["submitted_semantic_key"].as_str() else {
        return false;
    };
    let Some(messages) = value["messages"].as_array() else {
        return false;
    };
    if value["origin"] != "owner_correction"
        || value["agent"] != agent
        || agent.trim().is_empty()
        || agent.trim() != agent
        || session.trim().is_empty()
        || session.trim() != session
        || session.chars().any(char::is_control)
        || messages.len() != 1
        || submitted_key.is_empty()
        || submitted_key.len() > 64
        || !submitted_key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        || owner_correction_key(agent, session, submitted_key) != key
    {
        return false;
    }
    let message = &messages[0];
    message["session_id"] == session
        && message["at_unix"].as_u64().is_some()
        && message["owner_text"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty())
        && serde_json::from_value::<reiclaw_character::review::UserMessageSource>(
            message["source"].clone(),
        )
        .is_ok()
}

/// What kind of statement this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserModelKind {
    Value,
    Goal,
    Preference,
    Habit,
    Constraint,
}

impl UserModelKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Value => "value",
            Self::Goal => "goal",
            Self::Preference => "preference",
            Self::Habit => "habit",
            Self::Constraint => "constraint",
        }
    }
}

/// How a revision earned authority. Frequency and confidence never appear
/// here — evidence quality is not authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorityClass {
    OwnerAuthored,
    OwnerRatified,
}

/// An append-only revision. The active head for a semantic key is derived
/// at read time (latest applicable revision), so supersession never edits
/// history.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UserModelRevision {
    pub id: String,
    pub semantic_key: String,
    pub kind: UserModelKind,
    pub statement: String,
    pub scope: String,
    pub authority: AuthorityClass,
    pub supersedes: Option<String>,
    pub valid_from_unix: u64,
    pub valid_until_unix: Option<u64>,
    pub source_candidate: Option<String>,
    pub created_at_unix: u64,
}
fn admit_agent_heads(
    conn: &Connection,
    heads: Vec<UserModelRevision>,
    agent: &str,
) -> Result<Vec<UserModelRevision>, rusqlite::Error> {
    let mut admitted = Vec::new();
    for head in heads {
        if !is_owner_correction_key(&head.semantic_key) {
            admitted.push(head);
            continue;
        }
        let Some(candidate) = head.source_candidate.as_deref() else {
            // Historical owner statements have no candidate provenance.
            admitted.push(head);
            continue;
        };
        let provenance = conn.query_row(
            "SELECT semantic_key, scope, evidence FROM user_model_candidates WHERE id = ?1",
            [candidate],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        );
        let (key, scope, evidence) = match provenance {
            Ok(value) => value,
            Err(rusqlite::Error::QueryReturnedNoRows) => continue,
            Err(error) => return Err(error),
        };
        // Pre-U5 producers created global candidates, including candidates
        // later narrowed to a session. Their keys were never reserved.
        if scope == "global" {
            admitted.push(head);
            continue;
        }
        let Some(Scope::Session(session)) = Scope::parse(&scope) else {
            continue;
        };
        if key == head.semantic_key
            && scope == head.scope
            && scope == Scope::Session(session.clone()).to_string()
            && correction_evidence_matches(&evidence, agent, &session, &key)
        {
            admitted.push(head);
        }
    }
    Ok(admitted)
}

fn kind_from_str(raw: &str) -> Option<UserModelKind> {
    match raw {
        "value" => Some(UserModelKind::Value),
        "goal" => Some(UserModelKind::Goal),
        "preference" => Some(UserModelKind::Preference),
        "habit" => Some(UserModelKind::Habit),
        "constraint" => Some(UserModelKind::Constraint),
        _ => None,
    }
}

fn authority_from_str(raw: &str) -> Option<AuthorityClass> {
    match raw {
        "owner_authored" => Some(AuthorityClass::OwnerAuthored),
        "owner_ratified" => Some(AuthorityClass::OwnerRatified),
        _ => None,
    }
}

fn revision_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<UserModelRevision> {
    let kind_raw: String = row.get(2)?;
    let authority_raw: String = row.get(5)?;
    Ok(UserModelRevision {
        id: row.get(0)?,
        semantic_key: row.get(1)?,
        kind: kind_from_str(&kind_raw).ok_or(rusqlite::Error::QueryReturnedNoRows)?,
        statement: row.get(3)?,
        scope: row.get(4)?,
        authority: authority_from_str(&authority_raw)
            .ok_or(rusqlite::Error::QueryReturnedNoRows)?,
        supersedes: row.get(6)?,
        valid_from_unix: row.get::<_, i64>(7)?.max(0) as u64,
        valid_until_unix: row.get::<_, Option<i64>>(8)?.map(|v| v.max(0) as u64),
        source_candidate: row.get(9)?,
        created_at_unix: row.get::<_, i64>(10)?.max(0) as u64,
    })
}

#[derive(serde::Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Candidate {
    pub kind: UserModelKind,
    pub statement: String,
    pub semantic_key: String,
    pub scope: String,
}
pub trait UserModelRepository: Send + Sync {
    fn applicable(
        &self,
        context: &ApplicabilityContext,
        now: u64,
    ) -> StoreResult<Vec<UserModelRevision>>;
    fn submit_candidate(&self, c: &Candidate, now: u64) -> StoreResult<String>;
    fn review_candidate(&self, id: &str, approve: bool, now: u64) -> StoreResult<Option<String>>;
}
impl UserModelRepository for CharacterStore {
    fn applicable(
        &self,
        context: &ApplicabilityContext,
        now: u64,
    ) -> StoreResult<Vec<UserModelRevision>> {
        let conn = self.user.lock();
        // Rank before expiry filtering so an expired replacement cannot revive its predecessor.
        let mut stmt = conn.prepare(
            "WITH ranked AS (
                SELECT *, row_number() OVER (
                    PARTITION BY semantic_key, scope ORDER BY created_at_unix DESC, rowid DESC
                ) AS position
                FROM user_model_revisions
                WHERE valid_from_unix <= ?1 AND authority IN ('owner_authored','owner_ratified')
             )
             SELECT id, semantic_key, kind, statement, scope, authority, supersedes,
                    valid_from_unix, valid_until_unix, source_candidate, created_at_unix
             FROM ranked r
             WHERE position = 1 AND (valid_until_unix IS NULL OR valid_until_unix > ?1)
               AND NOT EXISTS (SELECT 1 FROM ranked n WHERE n.supersedes = r.id)
             ORDER BY created_at_unix DESC, id DESC",
        )?;
        let heads = stmt
            .query_map([now], revision_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut heads = admit_agent_heads(&conn, heads, &context.agent_alias)?;
        heads.retain(|r| context.applies_str(&r.scope));
        heads.sort_by_key(|r| match Scope::parse(&r.scope) {
            Some(Scope::Session(_)) => 0,
            Some(Scope::Channel(_)) => 1,
            Some(Scope::Agent(_)) => 2,
            _ => 3,
        });
        let mut seen = std::collections::HashSet::new();
        heads.retain(|r| seen.insert(r.semantic_key.clone()));
        Ok(heads)
    }
    fn submit_candidate(&self, c: &Candidate, now: u64) -> StoreResult<String> {
        validate_review_text(&c.statement)?;
        if c.semantic_key.is_empty()
            || c.semantic_key.len() > 64
            || !c
                .semantic_key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            || is_owner_correction_key(&c.semantic_key)
            || Scope::parse(&c.scope).is_none()
        {
            return Err(Error::Invalid("candidate"));
        }
        let id = Uuid::new_v4().to_string();
        self.user.lock().execute(
            "INSERT INTO user_model_candidates
             (id,kind,statement,semantic_key,scope,created_at_unix) VALUES(?,?,?,?,?,?)",
            params![
                id,
                c.kind.as_str(),
                c.statement,
                c.semantic_key,
                c.scope,
                now
            ],
        )?;
        Ok(id)
    }
    fn review_candidate(&self, id: &str, approve: bool, now: u64) -> StoreResult<Option<String>> {
        let mut conn = self.user.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (key, kind, statement, scope): (String, String, String, String) = tx.query_row(
            "SELECT semantic_key,kind,statement,scope FROM user_model_candidates
             WHERE id=?1 AND NOT EXISTS (
                SELECT 1 FROM user_model_review_receipts WHERE candidate_id=?1
             )",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let revision = if approve {
            validate_review_text(&statement)?;
            if Scope::parse(&scope).is_none()
                || kind_from_str(&kind).is_none()
                || is_owner_correction_key(&key)
            {
                return Err(Error::Invalid("candidate for standalone approval"));
            }
            let rev = Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO user_model_revisions
                    (id, semantic_key, kind, statement, scope, authority, supersedes,
                     valid_from_unix, source_candidate, created_at_unix)
                 VALUES (?1,?2,?3,?4,?5,'owner_ratified',(
                    SELECT id FROM user_model_revisions
                    WHERE semantic_key=?2 AND scope=?5 AND valid_from_unix<=?6
                      AND authority IN ('owner_authored','owner_ratified')
                    ORDER BY created_at_unix DESC, rowid DESC LIMIT 1
                 ),?6,?7,?6)",
                params![rev, key, kind, statement, scope, now, id],
            )?;
            Some(rev)
        } else {
            None
        };
        let action = if approve { "accept" } else { "reject" };
        tx.execute(
            "INSERT INTO user_model_review_receipts
             (id,candidate_id,action,reviewer,at_unix) VALUES(?,?,?,'owner',?)",
            params![Uuid::new_v4().to_string(), id, action, now],
        )?;
        tx.commit()?;
        Ok(revision)
    }
}
