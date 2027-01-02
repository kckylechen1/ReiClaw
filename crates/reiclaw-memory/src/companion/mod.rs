//! Agent identity, Soul, User Model and reflection.

mod identity;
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
