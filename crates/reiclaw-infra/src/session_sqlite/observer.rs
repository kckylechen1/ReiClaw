//! The gateway observes one data directory at a time. Keep one handle per
//! opening policy so a non-migrating attach cannot skip reminder setup.

use super::SqliteSessionBackend;
use anyhow::Result;
use parking_lot::Mutex;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct CachedStore {
    path: PathBuf,
    file: Metadata,
    store: Arc<SqliteSessionBackend>,
}

#[cfg(unix)]
fn same_file(a: &Metadata, b: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

#[cfg(not(unix))]
fn same_file(a: &Metadata, b: &Metadata) -> bool {
    a.created().is_ok_and(|time| Some(time) == b.created().ok())
}

impl SqliteSessionBackend {
    /// Delegation observers must never create or migrate the store.
    pub fn shared_existing(data_dir: &Path) -> Result<Arc<Self>> {
        static CACHE: Mutex<Option<CachedStore>> = Mutex::new(None);
        Self::cached(&CACHE, data_dir, Self::open_existing)
    }

    /// Reminder scans and claims share first-boot initialization.
    pub fn shared_initialized(data_dir: &Path) -> Result<Arc<Self>> {
        static CACHE: Mutex<Option<CachedStore>> = Mutex::new(None);
        Self::cached(&CACHE, data_dir, Self::new)
    }

    fn cached(
        cache: &Mutex<Option<CachedStore>>,
        data_dir: &Path,
        open: fn(&Path) -> Result<Self>,
    ) -> Result<Arc<Self>> {
        let path = Self::database_path(data_dir);
        let mut slot = cache.lock();
        let before = path.metadata();
        if let Some(cached) = slot.as_ref()
            && cached.path == path
            && before
                .as_ref()
                .is_ok_and(|file| same_file(&cached.file, file))
        {
            return Ok(Arc::clone(&cached.store));
        }
        *slot = None;
        let store = Arc::new(open(data_dir)?);
        let file = path.metadata()?;
        #[cfg(not(unix))]
        if file.created().is_err() {
            return Ok(store);
        }
        if let Ok(previous) = before {
            anyhow::ensure!(
                same_file(&previous, &file),
                "Session database changed while opening"
            );
        }
        *slot = Some(CachedStore {
            file,
            path,
            store: Arc::clone(&store),
        });
        Ok(store)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_backend::SessionBackend;
    use reiclaw_api::model_provider::ChatMessage;

    #[test]
    fn observer_reuses_live_database_and_reopens_after_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Mutex::new(None);
        let attach = || {
            SqliteSessionBackend::cached(&cache, dir.path(), SqliteSessionBackend::open_existing)
        };
        assert!(attach().is_err());
        let db = SqliteSessionBackend::new(dir.path()).unwrap();
        let first = attach().unwrap();
        db.append("s", &ChatMessage::user("before")).unwrap();
        assert!(Arc::ptr_eq(&first, &attach().unwrap()));
        assert!(first.session_exists("s"));
        drop(db);
        drop(first);
        std::fs::rename(dir.path().join("sessions"), dir.path().join("old")).unwrap();
        let replacement = SqliteSessionBackend::new(dir.path()).unwrap();
        replacement
            .append("t", &ChatMessage::user("after"))
            .unwrap();
        let second = attach().unwrap();
        assert!(!second.session_exists("s"));
        assert!(second.session_exists("t"));
        std::fs::rename(dir.path().join("sessions"), dir.path().join("removed")).unwrap();
        assert!(attach().is_err());
        assert!(!dir.path().join("sessions").exists());
    }
}
