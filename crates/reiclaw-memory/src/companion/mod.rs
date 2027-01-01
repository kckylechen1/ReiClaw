//! Companion-memory PortableKernel store.
//!
//! Sibling of the generic [`crate::Memory`] backend. `MemoryCore` must never
//! open this file. Runtime opens always deny schema migration, and legacy
//! stores are refused: the offline conversion tool was retired.

use std::sync::Arc;

use reiclaw_config::schema::Config;

#[cfg(feature = "memorycore")]
mod store;
#[cfg(feature = "memorycore")]
pub use store::CompanionStore;

#[cfg(not(feature = "memorycore"))]
mod stub;
#[cfg(not(feature = "memorycore"))]
pub use stub::CompanionStore;

mod identity;
#[cfg(all(test, feature = "memorycore"))]
#[path = "tests/legacy_capture.rs"]
mod legacy_capture;
mod outbox;
pub mod reflection;
mod soul_profile;
mod soul_store;
mod user_model;
mod user_model_scope;
pub use identity::{
    aliases_for_identity, invalidate_alias as invalidate_alias_identity,
    peek as peek_agent_identity, rename_alias as rename_alias_identity,
    resolve_or_mint as resolve_or_mint_agent_identity,
};
pub use outbox::{
    OUTBOX_OBSERVE_INTERVAL_SECS, OUTBOX_PENDING_AGE_WARN_SECS, companion_outbox_health,
    probe_companion_outbox_health,
};
pub use soul_profile::{
    AnchorRollback, AnchorSource, DEFAULT_PRINCIPLES, DialDrift, NewSoulProposal,
    SOUL_MAX_OPEN_PROPOSALS, SOUL_MAX_PRINCIPLES, SOUL_MAX_STORY_ENTRIES, SOUL_MAX_TONE_EXEMPLARS,
    SOUL_NAME_MAX_BYTES, SOUL_PRINCIPLE_MAX_BYTES, SOUL_PROFILE_DB_FILE, SOUL_PROPOSAL_MAX_BYTES,
    SOUL_RATIONALE_MAX_BYTES, SOUL_SELF_DESCRIPTION_MAX_BYTES, SOUL_SHORT_FIELD_MAX_BYTES,
    SOUL_STORY_ENTRY_MAX_BYTES, SOUL_TONE_DIAL_COOLDOWN_SECS,
    SOUL_TONE_EXEMPLAR_AGENT_LINE_MAX_BYTES, SOUL_TONE_EXEMPLAR_OWNER_LINE_MAX_BYTES,
    SOUL_TONE_EXEMPLAR_SITUATION_MAX_BYTES, SOUL_TONE_TRAIT_KEYS, SoulAnchor, SoulDrift,
    SoulIdentity, SoulLayer, SoulPrinciples, SoulProfile, SoulProfileError, SoulProfileStore,
    SoulProposal, SoulProposalLayer, SoulProposalOutcome, SoulProposalResolution,
    SoulReflectionReceipt, SoulRevision, SoulSource, SoulStory, SoulTone, SoulToneExemplars,
    StoryEntry, StoryKind, ToneExemplar, resolve_effective_tone, seed_name_for_agent,
};
pub use user_model::validate_review_text as validate_user_model_review_text;
pub use user_model::{
    AuthorityClass, ReviewAction, USER_MODEL_MAX_OPEN_REFLECTION_CANDIDATES,
    USER_MODEL_PROJECTION_DEFAULT_MAX_CHARS, USER_MODEL_STATEMENT_MAX_BYTES, UserModelCandidate,
    UserModelKind, UserModelReviewReceipt, UserModelRevision, UserModelStateProjection,
    UserModelStore, is_candidate_already_reviewed, is_user_model_head_conflict,
    project_active_heads, project_applicable_heads,
};
#[cfg(feature = "voice-surface")]
pub use user_model::{VoiceConsentAction, VoiceConsentReceipt, validate_voice_provider};
pub use user_model_scope::{ApplicabilityContext, Scope};

/// Construct the companion store from config.
///
/// Returns `Ok(None)` when `[companion_memory].enable` is false, or when this
/// build was compiled without the `memorycore` feature (no memcore / no AGPL).
///
/// # Errors
/// Returns when enable is true, memcore is available, and the PortableKernel
/// file cannot be opened under the frozen deny-migration runtime posture.
pub fn create_companion_store(config: &Config) -> anyhow::Result<Option<Arc<CompanionStore>>> {
    if !config.companion_memory.enable {
        return Ok(None);
    }

    #[cfg(not(feature = "memorycore"))]
    {
        ::reiclaw_log::record!(
            WARN,
            ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note)
                .with_outcome(::reiclaw_log::EventOutcome::Unknown),
            "companion_memory.enable is true but this build was compiled without \
             `memory-core`; companion store stays closed. Rebuild with \
             `--features memory-core` to open it."
        );
        Ok(None)
    }

    #[cfg(feature = "memorycore")]
    {
        let path = config.companion_memory.db_path(&config.data_dir);
        let store = CompanionStore::open_runtime(&path)?;
        Ok(Some(Arc::new(store)))
    }
}

/// Drop the previous handle (closing rusqlite) and open again.
///
/// Reload never calls `create_fresh`: if the file exists, runtime open uses
/// `open_existing_deny`. Callers that still hold other `Arc` clones keep the
/// old connection alive until those clones drop.
///
/// # Errors
/// Same as [`create_companion_store`].
pub fn reload_companion_store(
    previous: Option<Arc<CompanionStore>>,
    config: &Config,
) -> anyhow::Result<Option<Arc<CompanionStore>>> {
    drop(previous);
    create_companion_store(config)
}

/// Clone one factory result for the two daemon consumers (gateway + channels).
///
/// Both handles are the same `Arc`, or both `None`. Callers must not open a
/// second store for the other consumer.
#[must_use]
pub fn clone_for_subsystems(
    store: &Option<Arc<CompanionStore>>,
) -> (Option<Arc<CompanionStore>>, Option<Arc<CompanionStore>>) {
    (store.clone(), store.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use reiclaw_config::schema::Config;
    use tempfile::TempDir;

    fn cfg_with(data_dir: &std::path::Path, enable: bool) -> Config {
        let mut config = Config {
            data_dir: data_dir.to_path_buf(),
            ..Config::default()
        };
        config.companion_memory.enable = enable;
        config
    }

    #[test]
    fn enable_false_returns_none_and_creates_no_files() {
        let tmp = TempDir::new().unwrap();
        let config = cfg_with(tmp.path(), false);
        let expected = config.companion_memory.db_path(tmp.path());
        let store = create_companion_store(&config).expect("disabled factory");
        assert!(store.is_none());
        assert!(!expected.exists());
        assert!(!expected.parent().expect("dir").exists());
        let health = companion_outbox_health(store.as_deref());
        assert_eq!(
            health.status,
            reiclaw_api::companion::CompanionOutboxStatus::NotConfigured
        );
        assert_eq!(health.pending_count, 0);
    }

    #[test]
    fn reload_of_disabled_store_stays_none() {
        let tmp = TempDir::new().unwrap();
        let config = cfg_with(tmp.path(), false);
        let reloaded = reload_companion_store(None, &config).expect("reload disabled");
        assert!(reloaded.is_none());
        assert!(!config.companion_memory.db_path(tmp.path()).exists());
    }

    #[cfg(not(feature = "memorycore"))]
    #[test]
    fn enable_true_without_memorycore_feature_returns_none() {
        let tmp = TempDir::new().unwrap();
        let config = cfg_with(tmp.path(), true);
        let store = create_companion_store(&config).expect("feature-off factory");
        assert!(store.is_none());
        assert!(!config.companion_memory.db_path(tmp.path()).exists());
    }

    #[test]
    fn clone_for_subsystems_keeps_both_consumers_on_the_same_arc() {
        let tmp = TempDir::new().unwrap();
        let config = cfg_with(tmp.path(), true);
        let store = create_companion_store(&config).expect("factory once");
        let (gateway, channels) = clone_for_subsystems(&store);
        match (store.as_ref(), gateway.as_ref(), channels.as_ref()) {
            (None, None, None) => {}
            (Some(owner), Some(gw), Some(ch)) => {
                assert!(
                    Arc::ptr_eq(owner, gw) && Arc::ptr_eq(gw, ch),
                    "daemon consumers must share the factory Arc, not reopen"
                );
            }
            _ => panic!("clone_for_subsystems split None/Some across consumers"),
        }
    }

    #[cfg(feature = "memorycore")]
    #[test]
    fn enabled_daemon_composition_injects_one_arc_without_second_create() {
        let tmp = TempDir::new().unwrap();
        let config = cfg_with(tmp.path(), true);
        let store = create_companion_store(&config)
            .expect("factory once")
            .expect("enabled");
        let (gateway, channels) = clone_for_subsystems(&Some(store.clone()));
        let gateway = gateway.expect("gateway clone");
        let channels = channels.expect("channels clone");
        assert!(Arc::ptr_eq(&store, &gateway));
        assert!(Arc::ptr_eq(&gateway, &channels));
        assert_eq!(Arc::strong_count(&store), 3);
    }
}
