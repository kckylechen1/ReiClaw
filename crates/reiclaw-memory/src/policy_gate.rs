use crate::policy::{PolicyEnforcer, PolicyViolation};
use crate::traits::{Memory, MemoryCategory};

pub async fn validate_store(
    memory: &dyn Memory,
    policy: &PolicyEnforcer,
    namespace: &str,
    category: &MemoryCategory,
) -> Result<(), PolicyViolation> {
    policy.validate_store(namespace, category)?;

    // A disabled quota accepts any count. Counting a scope walks the whole
    // store on some backends, so only count for a quota that can reject.
    if policy.namespace_limit_enabled() {
        let namespace_count = memory
            .count_in_scope(Some(namespace), None)
            .await
            .unwrap_or(usize::MAX as u64);
        policy.check_namespace_limit(usize::try_from(namespace_count).unwrap_or(usize::MAX))?;
    }

    if policy.category_limit_enabled() {
        let category_count = memory
            .count_in_scope(None, Some(category))
            .await
            .unwrap_or(usize::MAX as u64);
        policy.check_category_limit(usize::try_from(category_count).unwrap_or(usize::MAX))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::MemoryEntry;
    use async_trait::async_trait;
    use reiclaw_config::schema::MemoryPolicyConfig;
    use std::sync::{Arc, Mutex};

    /// A counted scope, as the `(namespace, category)` pair requested.
    type CountedScope = (Option<String>, Option<String>);

    /// Records every scope count.
    #[derive(Clone, Default)]
    struct ScopeCounts(Arc<Mutex<Vec<CountedScope>>>);

    /// Reports `count` for every scope, or fails when it is an error.
    struct CountingMemory {
        counts: ScopeCounts,
        count: Result<u64, &'static str>,
    }

    fn counting(counts: &ScopeCounts, count: u64) -> CountingMemory {
        CountingMemory {
            counts: counts.clone(),
            count: Ok(count),
        }
    }

    impl ::reiclaw_api::attribution::Attributable for CountingMemory {
        fn role(&self) -> ::reiclaw_api::attribution::Role {
            ::reiclaw_api::attribution::Role::Memory(
                ::reiclaw_api::attribution::MemoryKind::InMemory,
            )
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
            Ok(Vec::new())
        }

        async fn get(&self, _key: &str) -> anyhow::Result<Option<MemoryEntry>> {
            Ok(None)
        }

        async fn list(
            &self,
            _category: Option<&MemoryCategory>,
            _session_id: Option<&str>,
        ) -> anyhow::Result<Vec<MemoryEntry>> {
            Ok(Vec::new())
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
            _key: &str,
            _content: &str,
            _category: MemoryCategory,
            _session_id: Option<&str>,
            _namespace: Option<&str>,
            _importance: Option<f64>,
            _agent_id: Option<&str>,
        ) -> anyhow::Result<()> {
            Ok(())
        }

        async fn recall_for_agents(
            &self,
            _allowed_agent_ids: &[&str],
            _query: &str,
            _limit: usize,
            _session_id: Option<&str>,
            _since: Option<&str>,
            _until: Option<&str>,
        ) -> anyhow::Result<Vec<MemoryEntry>> {
            Ok(Vec::new())
        }

        async fn count_in_scope(
            &self,
            namespace: Option<&str>,
            category: Option<&MemoryCategory>,
        ) -> anyhow::Result<u64> {
            self.counts.0.lock().unwrap().push((
                namespace.map(str::to_owned),
                category.map(ToString::to_string),
            ));
            self.count.map_err(anyhow::Error::msg)
        }
    }

    fn policy(max_entries_per_namespace: usize, max_entries_per_category: usize) -> PolicyEnforcer {
        PolicyEnforcer::new(&MemoryPolicyConfig {
            max_entries_per_namespace,
            max_entries_per_category,
            ..MemoryPolicyConfig::default()
        })
    }

    #[tokio::test]
    async fn disabled_quotas_do_not_count_scopes() {
        let counts = ScopeCounts::default();

        validate_store(
            &counting(&counts, u64::MAX),
            &policy(0, 0),
            "default",
            &MemoryCategory::Core,
        )
        .await
        .unwrap();

        assert!(
            counts.0.lock().unwrap().is_empty(),
            "a disabled quota must not walk the store: {:?}",
            counts.0.lock().unwrap()
        );
    }

    #[tokio::test]
    async fn enabled_quotas_count_only_their_own_scope() {
        let counts = ScopeCounts::default();

        let error = validate_store(
            &counting(&counts, u64::MAX),
            &policy(3, 0),
            "journal",
            &MemoryCategory::Daily,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            error,
            PolicyViolation::NamespaceQuotaExceeded { .. }
        ));
        assert_eq!(
            *counts.0.lock().unwrap(),
            vec![(Some("journal".to_owned()), None)]
        );
        counts.0.lock().unwrap().clear();

        let error = validate_store(
            &counting(&counts, u64::MAX),
            &policy(0, 3),
            "journal",
            &MemoryCategory::Daily,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            error,
            PolicyViolation::CategoryQuotaExceeded { .. }
        ));
        assert_eq!(
            *counts.0.lock().unwrap(),
            vec![(None, Some(MemoryCategory::Daily.to_string()))]
        );
    }

    #[tokio::test]
    async fn both_quotas_still_reject_on_the_category_after_the_namespace_passes() {
        let counts = ScopeCounts::default();

        let error = validate_store(
            &counting(&counts, 1),
            &policy(3, 1),
            "journal",
            &MemoryCategory::Daily,
        )
        .await
        .unwrap_err();

        assert!(matches!(
            error,
            PolicyViolation::CategoryQuotaExceeded { max: 1, current: 1 }
        ));
        assert_eq!(
            *counts.0.lock().unwrap(),
            vec![
                (Some("journal".to_owned()), None),
                (None, Some(MemoryCategory::Daily.to_string()))
            ]
        );
    }

    #[tokio::test]
    async fn namespace_only_quota_admits_below_the_limit_without_counting_categories() {
        let counts = ScopeCounts::default();

        validate_store(
            &counting(&counts, 2),
            &policy(3, 0),
            "journal",
            &MemoryCategory::Daily,
        )
        .await
        .unwrap();

        assert_eq!(
            *counts.0.lock().unwrap(),
            vec![(Some("journal".to_owned()), None)]
        );
    }

    #[tokio::test]
    async fn failed_count_still_rejects_an_enabled_quota() {
        let counts = ScopeCounts::default();
        let memory = CountingMemory {
            counts,
            count: Err("scope count failed"),
        };

        let error = validate_store(&memory, &policy(0, 3), "journal", &MemoryCategory::Daily)
            .await
            .unwrap_err();

        assert!(matches!(
            error,
            PolicyViolation::CategoryQuotaExceeded { max: 3, current } if current == usize::MAX
        ));
    }
}
