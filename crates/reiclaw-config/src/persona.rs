//! Configurable persona dials. Keep the config methods on this DTO and
//! run the same tone contracts against both sides of the conversion.

use reiclaw_api::affect::AffectMode;
use reiclaw_macros::Configurable;
use serde::{Deserialize, Serialize};

use reiclaw_character::persona::PersonaKnobs as DomainKnobs;
pub use reiclaw_character::persona::{PersonaLevel, TONE_SECTION_MAX_BYTES, dial_guidance};

impl crate::config::HasPropKind for PersonaLevel {
    const PROP_KIND: crate::config::PropKind = crate::config::PropKind::Enum;
}

/// The dials themselves. Every field defaults to `medium`, so an agent with no
/// persona configured uses the repository-owned medium guidance.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Configurable)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
#[prefix = "persona"]
pub struct PersonaKnobs {
    /// How much heat is in the voice, from clinical to openly friendly.
    pub warmth: PersonaLevel,
    /// Probing versus stating. Low asks questions and leaves the conclusion to
    /// the reader; high states the conclusion first.
    pub directness: PersonaLevel,
    /// How much of the reasoning is shown alongside the answer.
    pub explanation_density: PersonaLevel,
    /// Willingness to disagree, push back, and say the unwelcome thing. This
    /// is the anti-sycophancy dial; turning it down is a deliberate act.
    pub challenge: PersonaLevel,
    /// Whether levity is permitted.
    pub humor: PersonaLevel,
}

impl From<PersonaKnobs> for DomainKnobs {
    fn from(value: PersonaKnobs) -> Self {
        Self {
            warmth: value.warmth,
            directness: value.directness,
            explanation_density: value.explanation_density,
            challenge: value.challenge,
            humor: value.humor,
        }
    }
}

impl From<DomainKnobs> for PersonaKnobs {
    fn from(value: DomainKnobs) -> Self {
        Self {
            warmth: value.warmth,
            directness: value.directness,
            explanation_density: value.explanation_density,
            challenge: value.challenge,
            humor: value.humor,
        }
    }
}

impl PersonaKnobs {
    pub fn level(&self, key: &str) -> Option<PersonaLevel> {
        DomainKnobs::from(*self).level(key)
    }

    #[must_use]
    pub fn to_prompt_section(&self) -> Option<String> {
        DomainKnobs::from(*self).to_prompt_section()
    }

    #[must_use]
    pub fn to_prompt_section_for_affect(&self, mode: AffectMode) -> Option<String> {
        DomainKnobs::from(*self).to_prompt_section_for_affect(mode)
    }
}

#[cfg(test)]
#[path = "../../reiclaw-character/src/persona/tests.rs"]
mod tests;
