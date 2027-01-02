use reiclaw_api::memory_traits::Memory;
use std::sync::Arc;

pub struct DefaultMemoryStrategy {
    memory: Arc<dyn Memory>,
    memory_config: reiclaw_config::schema::MemoryConfig,
    workspace_dir: std::path::PathBuf,
}

impl DefaultMemoryStrategy {
    pub fn new(
        memory: Arc<dyn Memory>,
        memory_config: reiclaw_config::schema::MemoryConfig,
        workspace_dir: impl Into<std::path::PathBuf>,
    ) -> Self {
        Self {
            memory,
            memory_config,
            workspace_dir: workspace_dir.into(),
        }
    }

    /// Convenience constructor that takes the live `MemoryConfig` so
    /// `run_governance` uses the operator's actual settings (archive
    /// windows, hygiene toggle, etc.) rather than hardcoded defaults.
    pub fn with_config(
        memory: Arc<dyn Memory>,
        memory_config: reiclaw_config::schema::MemoryConfig,
        workspace_dir: impl Into<std::path::PathBuf>,
    ) -> Self {
        Self::new(memory, memory_config, workspace_dir)
    }

    /// Run memory governance (cleanup, archiving, background consolidation).
    pub async fn run_governance(&self) -> anyhow::Result<()> {
        // Capture the existing factory cadence before hygiene advances it.
        // An explicit strategy call obeys the same configuration/window and
        // cannot re-run governance after the factory already consumed it.
        let light_sleep_due = self.memory_config.hygiene_enabled
            && reiclaw_memory::hygiene::is_due(&self.workspace_dir).unwrap_or(true);
        // Delegate to the existing hygiene routine.
        // Phase 1: `hygiene::run_if_due` returns `Result<()>`.
        // A structured report will be wired in a follow-up when hygiene
        // exposes per-action counters.
        reiclaw_memory::hygiene::run_if_due(&self.memory_config, &self.workspace_dir)?;
        // Tachi / memcore light-sleep on the live `Memory` handle (trait
        // default is no-op). The factory hygiene cadence in
        // `create_memory_with_storage_and_routes` is the primary live path;
        // this keeps the strategy surface honest without a second DB open.
        if light_sleep_due {
            self.memory.run_light_sleep_governance()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use reiclaw_api::attribution::{Attributable, MemoryKind, Role};
    use reiclaw_api::memory_traits::{MemoryCategory, MemoryEntry};
    use reiclaw_api::model_provider::ModelProvider;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;

    /// Minimal Memory stub that counts maintenance calls.
    #[derive(Default)]
    struct CountingMemory {
        enrichment_calls: AtomicUsize,
        governance_calls: AtomicUsize,
    }

    impl Attributable for CountingMemory {
        fn role(&self) -> Role {
            Role::Memory(MemoryKind::None)
        }
        fn alias(&self) -> &str {
            "counting"
        }
    }

    #[async_trait]
    impl Memory for CountingMemory {
        fn name(&self) -> &str {
            "counting"
        }
        async fn store(
            &self,
            _key: &str,
            _content: &str,
            _category: MemoryCategory,
            _session_id: Option<&str>,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn recall(
            &self,
            _query: &str,
            _limit: usize,
            _session_id: Option<&str>,
            _since: Option<&str>,
            _until: Option<&str>,
        ) -> anyhow::Result<Vec<MemoryEntry>> {
            Ok(vec![])
        }
        async fn get(&self, _key: &str) -> anyhow::Result<Option<MemoryEntry>> {
            Ok(None)
        }
        async fn list(
            &self,
            _category: Option<&MemoryCategory>,
            _session_id: Option<&str>,
        ) -> anyhow::Result<Vec<MemoryEntry>> {
            Ok(vec![])
        }
        async fn forget(&self, _key: &str) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn forget_for_agent(&self, _key: &str, _agent_id: &str) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn count(&self) -> anyhow::Result<usize> {
            Ok(0)
        }
        async fn health_check(&self) -> bool {
            true
        }
        async fn store_with_agent(
            &self,
            key: &str,
            content: &str,
            category: MemoryCategory,
            session_id: Option<&str>,
            _namespace: Option<&str>,
            _importance: Option<f64>,
            _agent_id: Option<&str>,
        ) -> anyhow::Result<()> {
            self.store(key, content, category, session_id).await
        }
        async fn recall_for_agents(
            &self,
            _allowed_agent_ids: &[&str],
            query: &str,
            limit: usize,
            session_id: Option<&str>,
            since: Option<&str>,
            until: Option<&str>,
        ) -> anyhow::Result<Vec<MemoryEntry>> {
            self.recall(query, limit, session_id, since, until).await
        }
        async fn run_llm_enrichment(
            &self,
            _provider: &dyn ModelProvider,
            _model: &str,
        ) -> anyhow::Result<usize> {
            self.enrichment_calls.fetch_add(1, Ordering::SeqCst);
            Ok(0)
        }

        fn run_light_sleep_governance(&self) -> anyhow::Result<()> {
            self.governance_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn governance_obeys_configuration_and_existing_cadence() {
        for (hygiene_enabled, already_ran, expected) in
            [(false, false, 0), (true, true, 0), (true, false, 1)]
        {
            let tmp = TempDir::new().unwrap();
            let config = reiclaw_config::schema::MemoryConfig {
                hygiene_enabled,
                ..Default::default()
            };
            if already_ran {
                reiclaw_memory::hygiene::run_if_due(&config, tmp.path()).unwrap();
            }
            let counter = Arc::new(CountingMemory::default());
            let strategy = DefaultMemoryStrategy::new(counter.clone(), config, tmp.path());
            strategy.run_governance().await.unwrap();
            strategy.run_governance().await.unwrap();
            assert_eq!(counter.governance_calls.load(Ordering::SeqCst), expected);
            assert_eq!(counter.enrichment_calls.load(Ordering::SeqCst), 0);
        }
    }
}
