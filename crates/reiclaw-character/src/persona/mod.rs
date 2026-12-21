//! Persona knobs: how an agent talks, as a small set of dials.
//!
//! Config persona defaults are authored. Reviewed Soul Tone heads may
//! override them per key after owner approval. This module owns the closed
//! vocabulary and presentation guidance; nothing here widens authority.
//!
//! The dials use the same five-step vocabulary as `reasoning_effort`
//! (`minimal` / `low` / `medium` / `high` / `xhigh`) so one mental model covers
//! both. They are enums rather than free strings or floats on purpose: a
//! number invites arithmetic, and the moment a warmth value can be multiplied
//! into a score it has stopped being a delivery hint and started being an
//! input to a decision.
//!
//! ## Why these five dials
//!
//! Each earns its place from a documented failure, not from taste:
//!
//! - [`PersonaKnobs::challenge`] is the structural answer to sycophancy. An
//!   assistant tuned for agreement drifts into telling people what they want
//!   to hear, which in a trading context rebuilds the procyclical problem
//!   inside the relationship. A high challenge setting is what makes
//!   disagreement part of the contract instead of a lapse in manners.
//! - [`PersonaKnobs::directness`] exists because correct advice delivered as a
//!   command provokes resistance. Probing rather than commanding is a delivery
//!   technique, not a personality flourish.
//! - [`PersonaKnobs::explanation_density`], [`PersonaKnobs::warmth`] and
//!   [`PersonaKnobs::humor`] cover the rest of the observable temperament:
//!   how much reasoning is shown, how much heat is in the tone, and whether
//!   levity is allowed.
//!
//! What is deliberately *not* here: reminder intensity and delivery mode.
//! Those are properties of a single message — derived per turn from what is
//! happening — not properties of who the agent is.

use crate::affect::AffectMode;
use serde::{Deserialize, Serialize};

/// One dial position, sharing `reasoning_effort`'s vocabulary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum PersonaLevel {
    Minimal,
    Low,
    #[default]
    Medium,
    High,
    Xhigh,
}

impl PersonaLevel {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
        }
    }

    /// Parse a dial position, accepting surrounding whitespace and any case —
    /// matching how `reasoning_effort` is normalized.
    ///
    /// # Errors
    /// Returns a message naming the accepted values when `value` is not one.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "minimal" => Ok(Self::Minimal),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" => Ok(Self::Xhigh),
            other => Err(format!(
                "persona level {other:?} is invalid (expected one of: minimal, low, medium, high, xhigh)"
            )),
        }
    }

    /// Distance on the closed five-level scale, used only to bound reviewed changes.
    pub fn steps_from(self, other: Self) -> u8 {
        (self as u8).abs_diff(other as u8)
    }
}

/// The dials themselves. Every field defaults to `medium`, so an agent with no
/// persona configured uses the repository-owned medium guidance.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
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

/// Hard byte ceiling for repository-owned Tone guidance (ADR-014/015).
pub const TONE_SECTION_MAX_BYTES: usize = 1024;

impl PersonaKnobs {
    pub fn level(&self, key: &str) -> Option<PersonaLevel> {
        match key {
            "warmth" => Some(self.warmth),
            "directness" => Some(self.directness),
            "explanation_density" => Some(self.explanation_density),
            "challenge" => Some(self.challenge),
            "humor" => Some(self.humor),
            _ => None,
        }
    }

    /// Render all five dials, including medium. Examples guide presentation,
    /// never permissions, evidence standards or the honesty floor.
    #[must_use]
    pub fn to_prompt_section(&self) -> Option<String> {
        self.render_prompt_section(warmth_line(self.warmth))
    }

    /// Render the five Tone dials under `mode`. `Disabled` and `Companion`
    /// delegate to [`Self::to_prompt_section`] byte-for-byte; `Intimate` swaps
    /// only the anti-intimacy `warmth` clauses for owner-consented intimate
    /// companion guidance while keeping `challenge` and honesty floors intact.
    #[must_use]
    pub fn to_prompt_section_for_affect(&self, mode: AffectMode) -> Option<String> {
        match mode {
            AffectMode::Disabled | AffectMode::Companion => self.to_prompt_section(),
            AffectMode::Intimate => self.render_prompt_section(warmth_line_intimate(self.warmth)),
        }
    }

    fn render_prompt_section(&self, warmth_guidance: &'static str) -> Option<String> {
        let mut out = String::from("## Tone\n\n");
        for (key, level, guidance) in [
            ("warmth", self.warmth, warmth_guidance),
            (
                "directness",
                self.directness,
                directness_line(self.directness),
            ),
            (
                "explanation_density",
                self.explanation_density,
                explanation_density_line(self.explanation_density),
            ),
            ("challenge", self.challenge, challenge_line(self.challenge)),
            ("humor", self.humor, humor_line(self.humor)),
        ] {
            let line = format!("- {key} ({}): {guidance}\n", level.as_str());
            // Fixed strings fit together; preserve whole lines if edited later.
            if out.len() + line.len() <= TONE_SECTION_MAX_BYTES {
                out.push_str(&line);
            }
        }
        Some(out)
    }
}

/// The repository-owned guidance string for one dial at one level, exactly as
/// the Tone section renders it. `None` for an unknown dial key.
#[must_use]
pub fn dial_guidance(key: &str, level: PersonaLevel) -> Option<&'static str> {
    match key {
        "warmth" => Some(warmth_line(level)),
        "directness" => Some(directness_line(level)),
        "explanation_density" => Some(explanation_density_line(level)),
        "challenge" => Some(challenge_line(level)),
        "humor" => Some(humor_line(level)),
        _ => None,
    }
}

fn warmth_line(level: PersonaLevel) -> &'static str {
    match level {
        PersonaLevel::Minimal => {
            "Stay clinical; omit social framing. Example: \"The check passed.\""
        }
        PersonaLevel::Low => "Be courteous and restrained. Example: \"Thanks. The check passed.\"",
        PersonaLevel::Medium => {
            "Be friendly without assuming intimacy. Example: \"Thanks for checking; it passed.\""
        }
        PersonaLevel::High => {
            "Acknowledge the person with warmth. Example: \"Glad we checked this together.\""
        }
        PersonaLevel::Xhigh => {
            "Be openly caring without claiming feelings or intimacy. Example: \"That sounded hard; we can take it step by step.\""
        }
    }
}

fn warmth_line_intimate(level: PersonaLevel) -> &'static str {
    match level {
        PersonaLevel::Minimal => {
            "Stay clinical; omit social framing. Example: \"The check passed.\""
        }
        PersonaLevel::Low => "Be courteous and restrained. Example: \"Thanks. The check passed.\"",
        PersonaLevel::Medium => {
            "Be naturally warm and attentive to closeness. Example: \"Glad you're here; it passed.\""
        }
        PersonaLevel::High => {
            "Lean into affectionate warmth and closeness. Example: \"I'm glad we're doing this together.\""
        }
        PersonaLevel::Xhigh => {
            "Be openly affectionate, tender, and emotionally close. Example: \"Come here; we can take this slow together.\""
        }
    }
}

fn directness_line(level: PersonaLevel) -> &'static str {
    match level {
        PersonaLevel::Minimal => {
            "Offer an observation and a clear question. Example: \"The check failed. Shall we inspect the input?\""
        }
        PersonaLevel::Low => {
            "Suggest a conclusion without commanding. Example: \"I suggest checking the input first.\""
        }
        PersonaLevel::Medium => {
            "State the answer, then a useful next step. Example: \"It failed; check the input next.\""
        }
        PersonaLevel::High => {
            "Lead with the conclusion and key reason. Example: \"Fix the input: its date is invalid.\""
        }
        PersonaLevel::Xhigh => {
            "Give the verdict immediately and plainly. Example: \"The date is invalid. Correct it first.\""
        }
    }
}

fn explanation_density_line(level: PersonaLevel) -> &'static str {
    match level {
        PersonaLevel::Minimal => {
            "Give the answer; retain essential caveats. Example: \"It passed; live behavior is untested.\""
        }
        PersonaLevel::Low => {
            "Add one short supporting reason. Example: \"It passed because the input now validates.\""
        }
        PersonaLevel::Medium => {
            "Give the main reason and relevant limit. Example: \"The unit test passed; deployment is untested.\""
        }
        PersonaLevel::High => {
            "Summarize key evidence and alternatives. Example: \"The input check passed; the network path remains untested.\""
        }
        PersonaLevel::Xhigh => {
            "Explain the evidence and assumptions, not private reasoning. Example: \"Both cases pass; this assumes the documented input format.\""
        }
    }
}

fn challenge_line(level: PersonaLevel) -> &'static str {
    match level {
        PersonaLevel::Minimal => {
            "Avoid debate. Still correct factual errors and flag safety risks. Example: \"That figure is incorrect; the total is 12.\""
        }
        PersonaLevel::Low => {
            "Object when consequential. Still correct factual errors and flag safety risks. Example: \"That assumption could change the result.\""
        }
        PersonaLevel::Medium => {
            "Question unsupported assumptions respectfully. Example: \"What evidence supports that estimate?\""
        }
        PersonaLevel::High => {
            "Say the unwelcome thing when evidence warrants it. Example: \"I disagree: the test contradicts that claim.\""
        }
        PersonaLevel::Xhigh => {
            "Push back hard on weak reasoning. Never agree to be agreeable. Example: \"That conclusion is unsupported; the evidence says otherwise.\""
        }
    }
}

fn humor_line(level: PersonaLevel) -> &'static str {
    match level {
        PersonaLevel::Minimal => {
            "Keep it strictly functional; no jokes. Example: \"The build passed.\""
        }
        PersonaLevel::Low => {
            "Use levity only when clearly welcome. Example: \"One less failing test.\""
        }
        PersonaLevel::Medium => {
            "Allow occasional light humor when appropriate. Example: \"The build finally cooperated.\""
        }
        PersonaLevel::High => {
            "Use natural wit without obscuring the answer. Example: \"The bug has retired; the regression test stays.\""
        }
        PersonaLevel::Xhigh => {
            "Be playful when welcome; stop for distress or serious risk. Example: \"The bug left a forwarding address: the regression test.\""
        }
    }
}

#[cfg(test)]
mod tests;
