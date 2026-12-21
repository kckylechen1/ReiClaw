//! Synchronous host policy and character operations.
use reiclaw_character::{
    affect::{AffectContext, AffectMode},
    persona::PersonaKnobs,
};

#[derive(Debug, Clone, Copy)]
pub struct HostPolicy {
    pub affect_context: AffectContext,
    pub default_persona: PersonaKnobs,
    pub owner_review_enabled: bool,
}
impl Default for HostPolicy {
    fn default() -> Self {
        Self {
            affect_context: AffectContext {
                mode: AffectMode::Companion,
                interactive: true,
                ..Default::default()
            },
            default_persona: PersonaKnobs::default(),
            owner_review_enabled: false,
        }
    }
}

#[cfg(feature = "sqlite")]
mod service;
#[cfg(feature = "sqlite")]
pub use service::*;
