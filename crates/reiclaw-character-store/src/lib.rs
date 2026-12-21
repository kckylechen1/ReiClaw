//! Owner-scoped persistence for standalone and embedded Character hosts.
mod affect;
mod identity;
pub mod soul;
mod user;
pub use affect::*;
pub use identity::*;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{fs, path::Path};
pub use user::*;
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Soul(#[from] soul::SoulProfileError),
    #[error("Revision conflict")]
    Conflict,
    #[error("Permission denied")]
    Permission,
    #[error("Invalid {0}")]
    Invalid(&'static str),
}
pub type StoreResult<T> = Result<T, Error>;

fn secure_file(path: &Path) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(0o600);
        for suffix in ["", "-wal", "-shm"] {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            match fs::symlink_metadata(&name) {
                Ok(m) if !m.is_file() => {
                    return Err(std::io::Error::other("Expected a regular file"));
                }
                Ok(m) if m.permissions().mode() & 0o077 != 0 => {
                    fs::set_permissions(name, fs::Permissions::from_mode(0o600))?
                }
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
    }
    options.open(path)?;
    Ok(())
}

/// Shared bootstrap schema for the memory host and standalone store.
pub const USER_MODEL_SCHEMA: &str = include_str!("user.sql");

pub struct CharacterStore {
    owner: OwnerId,
    pub identities: AgentIdentityStore,
    pub soul: soul::SoulProfileStore,
    user: Mutex<Connection>,
    affect: Mutex<Connection>,
}
impl CharacterStore {
    pub fn open_dir(dir: impl AsRef<Path>) -> StoreResult<Self> {
        Self::open(dir.as_ref(), "default".into())
    }
    pub fn open_owner(root: impl AsRef<Path>, owner: impl Into<OwnerId>) -> StoreResult<Self> {
        let owner = owner.into();
        if owner.is_empty()
            || owner.len() > 120
            || !owner
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(Error::Invalid("owner ID"));
        }
        let owners = root.as_ref().join("owners");
        let dir = owners.join(&owner);
        if owners.is_symlink() || dir.is_symlink() {
            return Err(Error::Permission);
        }
        Self::open(&dir, owner)
    }
    fn open(dir: &Path, owner: OwnerId) -> StoreResult<Self> {
        fs::create_dir_all(dir)?;
        let connect = |name: &str, ddl: &str| -> StoreResult<_> {
            let path = dir.join(name);
            secure_file(&path)?;
            let db = Connection::open(path)?;
            db.execute_batch(ddl)?;
            Ok(Mutex::new(db))
        };
        Ok(Self {
            owner,
            identities: AgentIdentityStore::new(dir),
            soul: soul::SoulProfileStore::open(dir)?,
            user: connect("user_model.db", USER_MODEL_SCHEMA)?,
            affect: connect("character_affect.db", affect::DDL)?,
        })
    }
    pub fn owner_id(&self) -> &str {
        &self.owner
    }
    pub fn counts(&self) -> StoreResult<std::collections::BTreeMap<String, u64>> {
        let mut counts = std::collections::BTreeMap::new();
        for (db, tables) in [
            (
                &self.soul.conn,
                &[
                    "soul_revisions",
                    "soul_tone_exemplar_revisions",
                    "soul_proposals",
                    "soul_proposal_resolutions",
                    "soul_reflections",
                    "soul_anchors",
                ][..],
            ),
            (
                &self.user,
                &[
                    "user_model_revisions",
                    "user_model_candidates",
                    "user_model_review_receipts",
                ],
            ),
            (
                &self.affect,
                &["character_affect", "character_affect_turns"],
            ),
        ] {
            for t in tables {
                counts.insert(
                    t.to_string(),
                    db.lock()
                        .query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0))?,
                );
            }
        }
        Ok(counts)
    }
}
pub trait SoulRepository: Send + Sync {
    fn load_profile(&self, agent: &str, now: u64) -> StoreResult<soul::SoulProfile>;
}
impl SoulRepository for CharacterStore {
    fn load_profile(&self, agent: &str, now: u64) -> StoreResult<soul::SoulProfile> {
        Ok(self
            .soul
            .ensure_seeded(agent, soul::seed_name_for_agent(agent), now)?)
    }
}
