//! Closed session-affect types shared across configuration, persistence, and runtime (ADR-028).
//!
//! Transient affect state lives per `(session_key, agent_alias)` inside `sessions.db`
//! and never mutates governed `Soul` traits (`soul.db`) or `UserModel` (`user_model.db`).

use serde::{Deserialize, Serialize};

/// Per-agent session affect operating mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AffectMode {
    /// Default for personal-controller agents: zero prompt, stream, or DB overhead.
    #[default]
    Disabled,
    /// Bounded 10-mood conversational continuity; no romantic/possessive moods or desire drives.
    Companion,
    /// Adult-companion mode: extended 23-mood palette, desire/restraint/afterglow mechanics,
    /// intimate Tone warmth framing, and mandatory surface/tool/sleep/reflection isolation.
    Intimate,
}

impl AffectMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Companion => "companion",
            Self::Intimate => "intimate",
        }
    }

    #[must_use]
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Disabled)
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "disabled" => Ok(Self::Disabled),
            "companion" => Ok(Self::Companion),
            "intimate" => Ok(Self::Intimate),
            other => Err(format!(
                "affect mode {other:?} is invalid (expected one of: disabled, companion, intimate)"
            )),
        }
    }
}

/// Closed mood vocabulary partitioned by [`AffectMode`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AffectMood {
    // Companion + Intimate core palette (10)
    #[default]
    Calm,
    Warm,
    Playful,
    Tender,
    Focused,
    Concerned,
    Languid,
    Guarded,
    Tired,
    Hurt,
    // Intimate-only extended palette (13)
    Yearning,
    Teasing,
    Smug,
    Possessive,
    Obsessed,
    Jealous,
    Restless,
    Irritated,
    Suppressed,
    Neglected,
    Insecure,
    Guilty,
    Hollow,
}

impl AffectMood {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Calm => "calm",
            Self::Warm => "warm",
            Self::Playful => "playful",
            Self::Tender => "tender",
            Self::Focused => "focused",
            Self::Concerned => "concerned",
            Self::Languid => "languid",
            Self::Guarded => "guarded",
            Self::Tired => "tired",
            Self::Hurt => "hurt",
            Self::Yearning => "yearning",
            Self::Teasing => "teasing",
            Self::Smug => "smug",
            Self::Possessive => "possessive",
            Self::Obsessed => "obsessed",
            Self::Jealous => "jealous",
            Self::Restless => "restless",
            Self::Irritated => "irritated",
            Self::Suppressed => "suppressed",
            Self::Neglected => "neglected",
            Self::Insecure => "insecure",
            Self::Guilty => "guilty",
            Self::Hollow => "hollow",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "calm" => Some(Self::Calm),
            "warm" => Some(Self::Warm),
            "playful" => Some(Self::Playful),
            "tender" => Some(Self::Tender),
            "focused" => Some(Self::Focused),
            "concerned" => Some(Self::Concerned),
            "languid" => Some(Self::Languid),
            "guarded" => Some(Self::Guarded),
            "tired" => Some(Self::Tired),
            "hurt" => Some(Self::Hurt),
            "yearning" => Some(Self::Yearning),
            "teasing" => Some(Self::Teasing),
            "smug" => Some(Self::Smug),
            "possessive" => Some(Self::Possessive),
            "obsessed" => Some(Self::Obsessed),
            "jealous" => Some(Self::Jealous),
            "restless" => Some(Self::Restless),
            "irritated" => Some(Self::Irritated),
            "suppressed" => Some(Self::Suppressed),
            "neglected" => Some(Self::Neglected),
            "insecure" => Some(Self::Insecure),
            "guilty" => Some(Self::Guilty),
            "hollow" => Some(Self::Hollow),
            _ => None,
        }
    }

    #[must_use]
    pub const fn is_allowed_in(self, mode: AffectMode) -> bool {
        match mode {
            AffectMode::Disabled => false,
            AffectMode::Companion => matches!(
                self,
                Self::Calm
                    | Self::Warm
                    | Self::Playful
                    | Self::Tender
                    | Self::Focused
                    | Self::Concerned
                    | Self::Languid
                    | Self::Guarded
                    | Self::Tired
                    | Self::Hurt
            ),
            AffectMode::Intimate => true,
        }
    }

    #[must_use]
    pub const fn is_heavy(self) -> bool {
        matches!(
            self,
            Self::Guarded
                | Self::Hurt
                | Self::Irritated
                | Self::Jealous
                | Self::Neglected
                | Self::Insecure
                | Self::Guilty
                | Self::Hollow
        )
    }

    /// Derive a bounded `(brightness, energy)` hint (`-2..=2`, `0..=2`) for optional
    /// avatar/client presentation without exposing raw floats or trusting model text.
    #[must_use]
    pub fn visual_hint(self, intensity: f64) -> AffectVisualHint {
        let (brightness, base_energy): (i8, u8) = match self {
            Self::Playful | Self::Teasing => (2, 2),
            Self::Warm | Self::Smug => (2, 1),
            Self::Tender => (1, 0),
            Self::Focused => (1, 1),
            Self::Yearning => (1, 1),
            Self::Calm => (0, 0),
            Self::Languid => (0, 0),
            Self::Possessive => (0, 2),
            Self::Obsessed => (-1, 2),
            Self::Restless => (-1, 2),
            Self::Concerned | Self::Suppressed | Self::Guarded | Self::Insecure | Self::Guilty => {
                (-1, 1)
            }
            Self::Tired => (-1, 0),
            Self::Jealous | Self::Irritated => (-2, 2),
            Self::Hurt => (-2, 1),
            Self::Neglected | Self::Hollow => (-2, 0),
        };
        let energy = if intensity < 30.0 {
            base_energy.saturating_sub(1)
        } else {
            base_energy
        };
        AffectVisualHint { brightness, energy }
    }
}

/// Closed mood directive inside a trailing `⟦AD:...⟧` marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AffectEventMood {
    Mood(AffectMood),
    /// One-shot emotional release when an apology, reassurance, or resolution lands.
    Resolved,
}

impl AffectEventMood {
    #[must_use]
    pub fn parse_for_mode(raw: &str, mode: AffectMode) -> Option<Self> {
        if !mode.is_enabled() {
            return None;
        }
        let normalized = raw.trim().to_ascii_lowercase();
        if normalized == "resolved" {
            return Some(Self::Resolved);
        }
        let mood = AffectMood::parse(&normalized)?;
        mood.is_allowed_in(mode).then_some(Self::Mood(mood))
    }
}

/// Closed desire-focus target active only in [`AffectMode::Intimate`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesireFocus {
    #[default]
    None,
    Closeness,
    Intimacy,
    Conversation,
    Action,
}

impl DesireFocus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Closeness => "closeness",
            Self::Intimacy => "intimacy",
            Self::Conversation => "conversation",
            Self::Action => "action",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "closeness" => Some(Self::Closeness),
            "intimacy" => Some(Self::Intimacy),
            "conversation" => Some(Self::Conversation),
            "action" => Some(Self::Action),
            _ => None,
        }
    }
}

/// Parsed trailing `⟦AD:...⟧` marker. Free-text keys are excluded by construction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AffectEvent {
    pub mood: Option<AffectEventMood>,
    pub focus: Option<DesireFocus>,
    pub afterglow: Option<bool>,
}

impl AffectEvent {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.mood.is_none() && self.focus.is_none() && self.afterglow.is_none()
    }
}

/// Server-derived visual coordinates (`brightness` in `-2..=2`, `energy` in `0..=2`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AffectVisualHint {
    pub brightness: i8,
    pub energy: u8,
}

/// Session-scoped affect snapshot persisted in `sessions.db` (`session_affect`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AffectState {
    pub mood: AffectMood,
    pub mood_intensity: f64,
    pub desire: f64,
    pub restraint: f64,
    pub desire_focus: DesireFocus,
    pub afterglow_until_ms: Option<i64>,
    pub last_interaction_ms: i64,
    pub last_tick_ms: i64,
    pub turns_since_last_event: u32,
}

impl AffectState {
    #[must_use]
    pub const fn initial(mode: AffectMode, now_ms: i64) -> Self {
        let (desire, restraint) = match mode {
            AffectMode::Intimate => (15.0, 55.0),
            AffectMode::Disabled | AffectMode::Companion => (0.0, 0.0),
        };
        Self {
            mood: AffectMood::Calm,
            mood_intensity: 30.0,
            desire,
            restraint,
            desire_focus: DesireFocus::None,
            afterglow_until_ms: None,
            last_interaction_ms: now_ms,
            last_tick_ms: now_ms,
            turns_since_last_event: 0,
        }
    }

    #[must_use]
    pub fn visual_hint(&self) -> AffectVisualHint {
        self.mood.visual_hint(self.mood_intensity)
    }

    /// Clamp numeric bounds and clear intimate-only fields if the active mode is not `Intimate`.
    #[must_use]
    pub fn sanitized_for_mode(&self, mode: AffectMode) -> Self {
        let clamp = |v: f64, default: f64| {
            if v.is_finite() {
                v.clamp(0.0, 100.0)
            } else {
                default
            }
        };
        match mode {
            AffectMode::Disabled => Self::initial(AffectMode::Disabled, self.last_tick_ms),
            AffectMode::Companion => {
                let (mood, intensity) = if self.mood.is_allowed_in(AffectMode::Companion) {
                    (self.mood, clamp(self.mood_intensity, 30.0))
                } else {
                    (AffectMood::Calm, 30.0)
                };
                Self {
                    mood,
                    mood_intensity: intensity,
                    desire: 0.0,
                    restraint: 0.0,
                    desire_focus: DesireFocus::None,
                    afterglow_until_ms: None,
                    last_interaction_ms: self.last_interaction_ms,
                    last_tick_ms: self.last_tick_ms,
                    turns_since_last_event: self.turns_since_last_event,
                }
            }
            AffectMode::Intimate => Self {
                mood: self.mood,
                mood_intensity: clamp(self.mood_intensity, 30.0),
                desire: clamp(self.desire, 15.0),
                restraint: clamp(self.restraint, 55.0),
                desire_focus: self.desire_focus,
                afterglow_until_ms: self.afterglow_until_ms,
                last_interaction_ms: self.last_interaction_ms,
                last_tick_ms: self.last_tick_ms,
                turns_since_last_event: self.turns_since_last_event,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mood_palette_enforces_mode_partition() {
        assert!(!AffectMood::Calm.is_allowed_in(AffectMode::Disabled));
        assert!(AffectMood::Calm.is_allowed_in(AffectMode::Companion));
        assert!(AffectMood::Playful.is_allowed_in(AffectMode::Companion));
        assert!(AffectMood::Hurt.is_allowed_in(AffectMode::Companion));
        assert!(!AffectMood::Possessive.is_allowed_in(AffectMode::Companion));
        assert!(!AffectMood::Yearning.is_allowed_in(AffectMode::Companion));
        assert!(AffectMood::Possessive.is_allowed_in(AffectMode::Intimate));
        assert!(AffectMood::Yearning.is_allowed_in(AffectMode::Intimate));
    }

    #[test]
    fn sanitize_for_companion_clears_intimate_residue() {
        let state = AffectState {
            mood: AffectMood::Possessive,
            mood_intensity: 82.0,
            desire: 74.0,
            restraint: 40.0,
            desire_focus: DesireFocus::Intimacy,
            afterglow_until_ms: Some(99_000),
            last_interaction_ms: 1_000,
            last_tick_ms: 2_000,
            turns_since_last_event: 1,
        };
        let sanitized = state.sanitized_for_mode(AffectMode::Companion);
        assert_eq!(sanitized.mood, AffectMood::Calm);
        assert_eq!(sanitized.mood_intensity, 30.0);
        assert_eq!(sanitized.desire, 0.0);
        assert_eq!(sanitized.restraint, 0.0);
        assert_eq!(sanitized.desire_focus, DesireFocus::None);
        assert_eq!(sanitized.afterglow_until_ms, None);
    }
}
