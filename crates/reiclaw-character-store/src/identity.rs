use super::*;
use std::{collections::BTreeMap, io::Write, path::PathBuf};
pub type OwnerId = String;
pub type AgentId = String;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CharacterKey {
    pub owner_id: OwnerId,
    pub agent_id: AgentId,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionKey {
    pub character: CharacterKey,
    pub session_id: String,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Registry {
    #[serde(default = "version")]
    version: u32,
    #[serde(default)]
    agents: BTreeMap<String, String>,
}
fn version() -> u32 {
    1
}

pub struct AgentIdentityStore(PathBuf);
impl AgentIdentityStore {
    pub fn new(dir: impl AsRef<Path>) -> Self {
        Self(dir.as_ref().to_owned())
    }
    fn access<T>(
        &self,
        alias: &str,
        change: impl FnOnce(&mut BTreeMap<String, String>) -> (T, bool),
    ) -> StoreResult<T> {
        validate(alias)?;
        fs::create_dir_all(&self.0)?;
        let lock_path = self.0.join("agent-identity.lock");
        secure_file(&lock_path)?;
        let lock = fs::OpenOptions::new().write(true).open(lock_path)?;
        lock.lock()?;
        let file = self.0.join("agent-identity.json");
        if file.is_symlink() {
            return Err(Error::Permission);
        }
        let mut reg: Registry = match fs::read(&file) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Registry {
                version: version(),
                agents: BTreeMap::new(),
            },
            Err(e) => return Err(e.into()),
        };
        if reg.version != version() {
            return Err(Error::Invalid("identity registry"));
        }
        for id in reg.agents.values_mut() {
            *id = Uuid::parse_str(id.trim())
                .map_err(|_| Error::Invalid("agent UUID"))?
                .to_string();
        }
        let (result, dirty) = change(&mut reg.agents);
        if dirty {
            let tmp = self.0.join(format!(".identity-{}", Uuid::new_v4()));
            secure_file(&tmp)?;
            let mut output = fs::File::create(&tmp)?;
            output.write_all(&serde_json::to_vec_pretty(&reg)?)?;
            output.sync_all()?;
            drop(output);
            fs::rename(tmp, file)?;
        }
        Ok(result)
    }
    pub fn peek(&self, alias: &str) -> StoreResult<Option<AgentId>> {
        self.access(alias, |m| (m.get(alias).cloned(), false))
    }
    pub fn resolve_or_mint(&self, alias: &str) -> StoreResult<AgentId> {
        self.access(alias, |m| {
            if let Some(id) = m.get(alias) {
                return (id.clone(), false);
            }
            let id = Uuid::new_v4().to_string();
            m.insert(alias.into(), id.clone());
            (id, true)
        })
    }
    pub fn rename_alias(&self, from: &str, to: &str) -> StoreResult<bool> {
        validate(to)?;
        self.access(from, |m| {
            if m.contains_key(from) && m.get(from) == m.get(to) {
                return (false, false);
            }
            let id = m
                .entry(from.into())
                .or_insert_with(|| Uuid::new_v4().to_string())
                .clone();
            m.insert(to.into(), id);
            (true, true)
        })
    }
    pub fn invalidate_alias(&self, alias: &str) -> StoreResult<bool> {
        self.access(alias, |m| {
            let changed = m.remove(alias).is_some();
            (changed, changed)
        })
    }
}
fn validate(alias: &str) -> StoreResult<()> {
    if alias.is_empty()
        || alias.trim() != alias
        || alias.len() > 128
        || alias.chars().any(char::is_control)
    {
        return Err(Error::Invalid("agent alias"));
    }
    Ok(())
}
