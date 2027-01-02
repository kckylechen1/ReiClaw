//! Host-owned identities for ZeroClaw's optional shared memory kernel.
//!
//! Profile and role are admission requirements, never a request to reshape or
//! adopt an existing store. Legacy and foreign stores are refused: the one-time
//! offline conversions were retired, so nothing converts them.

use portable_kernel::{DbOpenContext, StoreProfile};

// Catch accidental feature unification with the full product at compile time.
const _: () = assert!(portable_kernel::IS_PORTABLE_BUILD);
const _: () = assert!(!portable_kernel::ADMIN_SURFACE_ENABLED);

/// Operator guidance appended when runtime refuses a store it cannot admit.
pub(crate) const LEGACY_STORE_UNSUPPORTED: &str = "legacy and foreign stores are unsupported; \
     the offline migration tool was retired, so restore a supported store or start a fresh one";

/// Which ZeroClaw owner may admit a shared-kernel database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KernelStoreKind {
    Memory,
}

impl KernelStoreKind {
    /// Stable role persisted in the database's write-once identity.
    #[must_use]
    pub const fn role(self) -> &'static str {
        match self {
            Self::Memory => "reiclaw-memory",
        }
    }

    /// Preserve the caller's create/migration intent and require this owner.
    #[must_use]
    pub fn context(self, context: DbOpenContext) -> DbOpenContext {
        context
            .with_exact_profile(StoreProfile::PortableKernel)
            .with_exact_role(self.role())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memorycore::MemoryCore;
    use portable_kernel::MemoryStore;
    use rusqlite::{Connection, OpenFlags};
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;

    fn store_path(workspace: &Path) -> PathBuf {
        workspace.join("memory/memorycore.db")
    }

    fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                assert!(entry.file_type().unwrap().is_file());
                (
                    PathBuf::from(entry.file_name()),
                    std::fs::read(entry.path()).unwrap(),
                )
            })
            .collect()
    }

    fn seed_store(path: &Path, context: DbOpenContext) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let store = MemoryStore::open_with_context(path.to_str().unwrap(), &context).unwrap();
        store
            .set_state("zeroclaw_contract", "probe", r#"{"value":"preserved"}"#)
            .unwrap();
    }

    fn assert_runtime_refuses_unchanged(workspace: &Path) {
        let path = store_path(workspace);
        let before = files(path.parent().unwrap());
        let error = MemoryCore::new("memorycore", workspace)
            .map(drop)
            .expect_err("runtime must refuse");
        assert!(
            error.to_string().contains(LEGACY_STORE_UNSUPPORTED),
            "{error:#}"
        );
        assert_eq!(
            files(path.parent().unwrap()),
            before,
            "runtime changed the source"
        );
    }

    #[test]
    fn runtime_creates_owned_portable_memory_store() {
        let tmp = TempDir::new().unwrap();
        let generic = MemoryCore::new("memorycore", tmp.path()).unwrap();
        assert_eq!(
            generic.store_handle().lock().store_profile(),
            StoreProfile::PortableKernel
        );
        assert_eq!(
            generic.store_handle().lock().db_label(),
            KernelStoreKind::Memory.role()
        );
        drop(generic);
        let path = store_path(tmp.path());
        assert_eq!(
            portable_kernel::db::store_profile_stamp(&path).unwrap(),
            Some(StoreProfile::PortableKernel)
        );
        let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(
            portable_kernel::db::store_identity::store_role_stamp(&conn)
                .unwrap()
                .as_deref(),
            Some(KernelStoreKind::Memory.role())
        );
        for table in [
            "audit_log",
            "agent_known_state",
            "llm_usage",
            "sandbox_rules",
            "sandbox_policies",
            "sandbox_exec_audit",
            "hub_capabilities",
            "vault_entries",
            "vault_key_health",
            "provider_accounts",
            "model_deployments",
            "foundry_jobs",
            "exec_envs",
            "dispatch_outcomes",
            "mirror_eval_runs",
            "session_claims",
            "agent_identities",
            "identity_admissions",
            "a2a_envelopes",
        ] {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
                    [table],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(!exists, "MemoryCore created product table {table}");
        }
        drop(conn);
        MemoryCore::new("memorycore", tmp.path()).expect("matching role survives restart");
    }

    #[test]
    fn runtime_refuses_wrong_profile_role_and_unowned_stores() {
        for context in [
            DbOpenContext::create_fresh()
                .with_exact_profile(StoreProfile::TachiFull)
                .with_exact_role(KernelStoreKind::Memory.role()),
            DbOpenContext::create_fresh()
                .with_exact_profile(StoreProfile::PortableKernel)
                .with_exact_role("reiclaw-companion"),
            DbOpenContext::create_fresh().with_exact_profile(StoreProfile::PortableKernel),
        ] {
            let tmp = TempDir::new().unwrap();
            let path = store_path(tmp.path());
            seed_store(&path, context);
            assert_runtime_refuses_unchanged(tmp.path());
        }
    }

    #[test]
    fn runtime_refuses_owned_older_schema_without_upgrade() {
        let tmp = TempDir::new().unwrap();
        let path = store_path(tmp.path());
        seed_store(
            &path,
            KernelStoreKind::Memory.context(DbOpenContext::create_fresh()),
        );
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(
            None,
            "user_version",
            portable_kernel::db::PORTABLE_OUTPUT_STAMP - 1,
        )
        .unwrap();
        drop(conn);
        assert_runtime_refuses_unchanged(tmp.path());
    }

    #[test]
    fn runtime_refuses_unversioned_and_legacy_files_without_identity_adoption() {
        for version in [0, 38] {
            let tmp = TempDir::new().unwrap();
            let path = store_path(tmp.path());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE legacy_probe(value TEXT); INSERT INTO legacy_probe VALUES ('preserved');").unwrap();
            conn.pragma_update(None, "user_version", version).unwrap();
            drop(conn);
            assert_runtime_refuses_unchanged(tmp.path());
        }
    }
}
