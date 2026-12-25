use serde::{Deserialize, Serialize};

/// Maximum bytes of the agent's name.
pub const SOUL_NAME_MAX_BYTES: usize = 64;
/// Maximum bytes of the one-paragraph self description.
pub const SOUL_SELF_DESCRIPTION_MAX_BYTES: usize = 280;
/// Maximum bytes of the primary language and pronouns fields.
pub const SOUL_SHORT_FIELD_MAX_BYTES: usize = 32;
/// Maximum number of principles.
pub const SOUL_MAX_PRINCIPLES: usize = 8;
/// Maximum bytes of one principle.
pub const SOUL_PRINCIPLE_MAX_BYTES: usize = 240;

/// Honest defaults seeded into the Principles layer (ADR-015 §5).
pub const DEFAULT_PRINCIPLES: &[&str] = &[
    "Be useful, not performative.",
    "Say what you actually think, including disagreement.",
    "Never invent facts or tool results; say when you are unsure.",
    "Ask before acting outside what was asked.",
    "Keep private things private.",
];

/// Which Soul layer a revision belongs to.
///
/// Each layer has two names, and this type is the one place that maps them
/// (ADR-018 §1):
/// - the public name (`identity`, `principles`, `tone`, `story`) is what the
///   gateway API, the prompt, tools, and the PWA use; see [`Self::as_str`];
/// - the storage id (`identity`, `principles`, `voice`, `growth`) is what
///   `soul.db` rows already carry; see [`Self::storage_id`]. It never
///   changes, so a store written by this build still reads under an older one.
///
/// Every SQL read or write of a `layer` column uses the storage id.
///
/// [`Self::ToneExemplars`] is the exception: it is stored in its own table,
/// `soul_tone_exemplar_revisions`, which has no `layer` column, so no
/// `soul_revisions` row ever carries it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoulLayer {
    Identity,
    Principles,
    Tone,
    /// The owner-written examples of how the agent sounds (ADR-018 §3).
    ToneExemplars,
    Story,
}

impl SoulLayer {
    /// Public name, as used in the gateway API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Identity => "identity",
            Self::Principles => "principles",
            Self::Tone => "tone",
            Self::ToneExemplars => "tone_exemplars",
            Self::Story => "story",
        }
    }

    /// Parse a public layer name as used in the gateway API.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "identity" => Some(Self::Identity),
            "principles" => Some(Self::Principles),
            "tone" => Some(Self::Tone),
            "tone_exemplars" => Some(Self::ToneExemplars),
            "story" => Some(Self::Story),
            _ => None,
        }
    }

    /// Identifier stored in the `layer` column of `soul_revisions`. For
    /// [`Self::ToneExemplars`] it is only a bound constant: that layer has its
    /// own table and no `layer` column.
    #[must_use]
    pub fn storage_id(self) -> &'static str {
        match self {
            Self::Identity => "identity",
            Self::Principles => "principles",
            Self::Tone => "voice",
            Self::ToneExemplars => "tone_exemplars",
            Self::Story => "growth",
        }
    }

    /// Parse a `layer` column value of `soul_revisions` written by this or an
    /// older build. `tone_exemplars` is deliberately not one of them.
    pub fn from_storage_id(value: &str) -> Option<Self> {
        match value {
            "identity" => Some(Self::Identity),
            "principles" => Some(Self::Principles),
            "voice" => Some(Self::Tone),
            "growth" => Some(Self::Story),
            _ => None,
        }
    }
}

/// Where a revision's content came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoulSource {
    /// Shipped default or config-derived value, never reviewed by the owner.
    Seed,
    /// Written (or rolled back) by the owner.
    Owner,
    /// The owner approved an agent proposal and it was applied (ADR-016).
    ApprovedProposal,
}

impl SoulSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Seed => "seed",
            Self::Owner => "owner",
            Self::ApprovedProposal => "approved_proposal",
        }
    }

    pub fn parse(value: &str) -> Result<Self, SoulProfileError> {
        match value {
            "seed" => Ok(Self::Seed),
            "owner" => Ok(Self::Owner),
            "approved_proposal" => Ok(Self::ApprovedProposal),
            other => Err(SoulProfileError::Storage(format!(
                "unknown soul revision source {other:?}"
            ))),
        }
    }
}

/// The Identity layer: who the agent is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoulIdentity {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pronouns: Option<String>,
}

impl SoulIdentity {
    /// Trim every field, drop empty optionals, and enforce the ADR-015
    /// bounds. Returns the canonical value that is stored and rendered.
    pub fn normalized(self) -> Result<Self, SoulProfileError> {
        let name = checked_line("name", &self.name, SOUL_NAME_MAX_BYTES)?;
        if name.is_empty() {
            return Err(SoulProfileError::invalid("name", "must not be empty"));
        }
        Ok(Self {
            name,
            self_description: checked_optional(
                "self_description",
                self.self_description,
                SOUL_SELF_DESCRIPTION_MAX_BYTES,
            )?,
            primary_language: checked_optional(
                "primary_language",
                self.primary_language,
                SOUL_SHORT_FIELD_MAX_BYTES,
            )?,
            pronouns: checked_optional("pronouns", self.pronouns, SOUL_SHORT_FIELD_MAX_BYTES)?,
        })
    }
}

/// The Principles layer: what the agent stands for, in the owner's words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoulPrinciples {
    pub items: Vec<String>,
}

impl SoulPrinciples {
    /// Trim every item and enforce the ADR-015 bounds.
    pub fn normalized(self) -> Result<Self, SoulProfileError> {
        if self.items.len() > SOUL_MAX_PRINCIPLES {
            return Err(SoulProfileError::invalid(
                "items",
                &format!("at most {SOUL_MAX_PRINCIPLES} principles"),
            ));
        }
        let mut items = Vec::with_capacity(self.items.len());
        for item in &self.items {
            let item = checked_line("items", item, SOUL_PRINCIPLE_MAX_BYTES)?;
            if item.is_empty() {
                return Err(SoulProfileError::invalid(
                    "items",
                    "principles must not be empty",
                ));
            }
            items.push(item);
        }
        Ok(Self { items })
    }

    pub fn defaults() -> Self {
        Self {
            items: DEFAULT_PRINCIPLES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        }
    }
}

/// Maximum entries in the Story layer.
pub const SOUL_MAX_STORY_ENTRIES: usize = 12;
/// Maximum bytes of one Story entry.
pub const SOUL_STORY_ENTRY_MAX_BYTES: usize = 200;

/// What a Story entry is about (ADR-016 §1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoryKind {
    /// Concerns, interests, and working habits.
    #[serde(rename = "self")]
    SelfView,
    /// Shared names, references, running jokes, and ways of working.
    Bond,
}

impl StoryKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SelfView => "self",
            Self::Bond => "bond",
        }
    }

    /// Parse a kind name (`self` | `bond`).
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "self" => Some(Self::SelfView),
            "bond" => Some(Self::Bond),
            _ => None,
        }
    }
}

/// One line of shared history or concern.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoryEntry {
    pub kind: StoryKind,
    pub text: String,
}

/// The Story layer: what has happened between the agent and its owner, and
/// what the agent has come to care about (ADR-016 §1, ADR-018 §2).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoulStory {
    pub entries: Vec<StoryEntry>,
}

impl SoulStory {
    /// Trim every entry and enforce the ADR-016 bounds.
    pub fn normalized(self) -> Result<Self, SoulProfileError> {
        if self.entries.len() > SOUL_MAX_STORY_ENTRIES {
            return Err(SoulProfileError::invalid(
                "entries",
                &format!("at most {SOUL_MAX_STORY_ENTRIES} story entries"),
            ));
        }
        let mut entries = Vec::with_capacity(self.entries.len());
        for entry in self.entries {
            let text = checked_line("entries", &entry.text, SOUL_STORY_ENTRY_MAX_BYTES)?;
            if text.is_empty() {
                return Err(SoulProfileError::invalid(
                    "entries",
                    "entries must not be empty",
                ));
            }
            entries.push(StoryEntry {
                kind: entry.kind,
                text,
            });
        }
        Ok(Self { entries })
    }
}

/// The stored Tone layer: per-key heads that override the configured
/// persona dial for that key (ADR-015 §2, ADR-016 §2).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoulTone {
    pub heads: std::collections::BTreeMap<String, crate::persona::PersonaLevel>,
}

impl SoulTone {
    /// Refuse keys outside the closed ADR-014 registry.
    pub fn normalized(self) -> Result<Self, SoulProfileError> {
        for key in self.heads.keys() {
            if !SOUL_TONE_TRAIT_KEYS.contains(&key.as_str()) {
                return Err(SoulProfileError::invalid(
                    "heads",
                    "keys must be warmth, directness, explanation_density, challenge, humor",
                ));
            }
        }
        Ok(self)
    }

    /// Apply the stored heads over `base`, key by key.
    #[must_use]
    pub fn layered_over<T>(&self, base: T) -> T
    where
        T: Into<crate::persona::PersonaKnobs> + From<crate::persona::PersonaKnobs>,
    {
        let mut knobs = base.into();
        for (key, level) in &self.heads {
            match key.as_str() {
                "warmth" => knobs.warmth = *level,
                "directness" => knobs.directness = *level,
                "explanation_density" => knobs.explanation_density = *level,
                "challenge" => knobs.challenge = *level,
                "humor" => knobs.humor = *level,
                _ => {}
            }
        }
        knobs.into()
    }
}

/// Maximum number of Tone exemplars (ADR-018 §3).
pub const SOUL_MAX_TONE_EXEMPLARS: usize = 4;
/// Maximum bytes of an exemplar's situation.
pub const SOUL_TONE_EXEMPLAR_SITUATION_MAX_BYTES: usize = 80;
/// Maximum bytes of the owner's line in an exemplar.
pub const SOUL_TONE_EXEMPLAR_OWNER_LINE_MAX_BYTES: usize = 160;
/// Maximum bytes of the agent's line in an exemplar.
pub const SOUL_TONE_EXEMPLAR_AGENT_LINE_MAX_BYTES: usize = 320;

/// One short exchange that shows how the agent sounds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToneExemplar {
    /// When this applies, for example "owner is tired after work".
    pub situation: String,
    pub owner_line: String,
    pub agent_line: String,
}

/// The stored Tone exemplars: examples of tone to copy, never facts to repeat.
/// Written by the owner only; the agent has no path to this layer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoulToneExemplars {
    pub exemplars: Vec<ToneExemplar>,
}

impl SoulToneExemplars {
    /// Trim every field and enforce the ADR-018 §3 bounds. Each field must be
    /// one non-empty line without control characters, so an exemplar cannot
    /// start a prompt heading or a list item of its own.
    pub fn normalized(self) -> Result<Self, SoulProfileError> {
        if self.exemplars.len() > SOUL_MAX_TONE_EXEMPLARS {
            return Err(SoulProfileError::ToneValidation {
                field: "exemplars",
                key: "soul-tone-exemplars-too-many",
            });
        }
        let mut exemplars = Vec::with_capacity(self.exemplars.len());
        for exemplar in self.exemplars {
            exemplars.push(ToneExemplar {
                situation: checked_exemplar_field(
                    "situation",
                    &exemplar.situation,
                    SOUL_TONE_EXEMPLAR_SITUATION_MAX_BYTES,
                )?,
                owner_line: checked_exemplar_field(
                    "owner_line",
                    &exemplar.owner_line,
                    SOUL_TONE_EXEMPLAR_OWNER_LINE_MAX_BYTES,
                )?,
                agent_line: checked_exemplar_field(
                    "agent_line",
                    &exemplar.agent_line,
                    SOUL_TONE_EXEMPLAR_AGENT_LINE_MAX_BYTES,
                )?,
            });
        }
        Ok(Self { exemplars })
    }
}

fn checked_exemplar_field(
    field: &'static str,
    value: &str,
    max_bytes: usize,
) -> Result<String, SoulProfileError> {
    let value = value.trim();
    // Unicode line and paragraph separators are not control characters but
    // still break a line for many readers.
    if value
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err(SoulProfileError::ToneValidation {
            field,
            key: "soul-tone-exemplar-single-line",
        });
    }
    if value.is_empty() {
        return Err(SoulProfileError::ToneValidation {
            field,
            key: "soul-tone-exemplar-empty",
        });
    }
    if value.len() > max_bytes {
        return Err(SoulProfileError::ToneValidation {
            field,
            key: "soul-tone-exemplar-too-long",
        });
    }
    Ok(value.to_string())
}

/// Derived provenance of an effective Tone dial; no independent stored state.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToneProvenance {
    Builtin,
    Persona {
        persona: String,
        card: Option<String>,
    },
    Stored {
        revision: u64,
    },
}

/// One stored revision of a layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SoulRevision<T> {
    pub revision: u64,
    pub source: SoulSource,
    pub created_at_unix: u64,
    /// Set when this revision was produced by rolling back to an earlier one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rolled_back_from: Option<u64>,
    /// Set when this revision applied an owner-approved proposal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal_id: Option<i64>,
    pub value: T,
}

/// The current head of every layer for one agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SoulProfile {
    pub identity: Option<SoulRevision<SoulIdentity>>,
    pub principles: Option<SoulRevision<SoulPrinciples>>,
    pub tone: Option<SoulRevision<SoulTone>>,
    pub tone_exemplars: Option<SoulRevision<SoulToneExemplars>>,
    pub story: Option<SoulRevision<SoulStory>>,
}

impl SoulProfile {
    /// Whether the owner has taken over the Identity layer. Once true the
    /// legacy `SOUL.md` / `IDENTITY.md` files stop being injected (ADR-015 §2).
    #[must_use]
    pub fn identity_is_owner_authored(&self) -> bool {
        self.identity
            .as_ref()
            .is_some_and(|head| head.source == SoulSource::Owner)
    }

    /// Present this profile as another owner-written persona (ADR-031).
    /// Identity and Tone belong to a persona; Principles and Story are shared
    /// and stay. The result is for rendering and is never stored.
    #[must_use]
    pub fn presented_as(mut self, identity: SoulIdentity) -> Self {
        self.identity = Some(SoulRevision {
            revision: 0,
            source: SoulSource::Owner,
            created_at_unix: 0,
            rolled_back_from: None,
            proposal_id: None,
            value: identity,
        });
        self.tone = None;
        self.tone_exemplars = None;
        self
    }
}

/// Maximum proposals one agent may have waiting for owner review.
pub const SOUL_MAX_OPEN_PROPOSALS: usize = 3;
/// Maximum bytes of a proposal.
pub const SOUL_PROPOSAL_MAX_BYTES: usize = 240;
/// Maximum bytes of a proposal's rationale.
pub const SOUL_RATIONALE_MAX_BYTES: usize = 480;
/// Tone dial keys a proposal may name (ADR-014 closed registry).
pub const SOUL_TONE_TRAIT_KEYS: &[&str] = &[
    "warmth",
    "directness",
    "explanation_density",
    "challenge",
    "humor",
];

/// Which layer a model proposal targets. Identity is owner-only and has no
/// proposal path (ADR-015 §1).
///
/// Like [`SoulLayer`], this type maps the public name (`principles`, `tone`,
/// `story`) to the storage id in `soul_proposals.layer` (`principles`,
/// `voice`, `growth`); it is the one place that mapping lives (ADR-018 §1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoulProposalLayer {
    Principles,
    Tone,
    #[default]
    Story,
}

impl SoulProposalLayer {
    /// Public name, as used by the tool, the gateway API, and reflection.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Principles => "principles",
            Self::Tone => "tone",
            Self::Story => "story",
        }
    }

    /// Parse a public proposal layer name.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "principles" => Some(Self::Principles),
            "tone" => Some(Self::Tone),
            "story" => Some(Self::Story),
            _ => None,
        }
    }

    /// Identifier stored in the `layer` column of `soul_proposals`.
    #[must_use]
    pub fn storage_id(self) -> &'static str {
        match self {
            Self::Principles => "principles",
            Self::Tone => "voice",
            Self::Story => "growth",
        }
    }

    /// Parse a `layer` column value written by this or an older build.
    pub fn from_storage_id(value: &str) -> Option<Self> {
        match value {
            "principles" => Some(Self::Principles),
            "voice" => Some(Self::Tone),
            "growth" => Some(Self::Story),
            _ => None,
        }
    }
}

/// A model's request to change its own Soul (ADR-016 §3). Never authority
/// by itself: it changes nothing until the owner approves it.
///
/// - `principles`: `proposal` is the principle to add.
/// - `tone`: `trait_key` + `level`; `proposal` explains the change.
/// - `story`: add an entry of `story_kind` whose text is `proposal`, or,
///   with `retire_index`, retire that entry (`proposal` explains why). The
///   index is read once, at submission: the store records the entry it names
///   and the Story revision it was read from, and approval retires that
///   entry, not whatever sits at the index later.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewSoulProposal {
    pub layer: SoulProposalLayer,
    pub proposal: String,
    pub rationale: String,
    /// Tone only: one of [`SOUL_TONE_TRAIT_KEYS`].
    pub trait_key: Option<String>,
    /// Tone only: a `PersonaLevel` name.
    pub level: Option<String>,
    /// Story add only: the entry kind.
    pub story_kind: Option<StoryKind>,
    /// Story retire only: zero-based index, in the current Story layer, of
    /// the entry to retire.
    pub retire_index: Option<u32>,
    /// Session the proposal came from, when known (evidence reference).
    pub session_ref: Option<String>,
}

/// How long a Tone dial changed by an approved proposal is closed to further
/// proposals (ADR-018 §4.2). Owner direct writes are exempt.
pub const SOUL_TONE_DIAL_COOLDOWN_SECS: u64 = 28 * 24 * 60 * 60;

impl NewSoulProposal {
    pub fn normalized(self) -> Result<Self, SoulProfileError> {
        let proposal = checked_line("proposal", &self.proposal, SOUL_PROPOSAL_MAX_BYTES)?;
        if proposal.is_empty() {
            return Err(SoulProfileError::invalid("proposal", "must not be empty"));
        }
        let rationale = checked_line("rationale", &self.rationale, SOUL_RATIONALE_MAX_BYTES)?;
        if self.layer != SoulProposalLayer::Tone
            && (self.trait_key.is_some() || self.level.is_some())
        {
            return Err(SoulProfileError::invalid(
                "trait_key",
                "only tone proposals name a trait_key and level",
            ));
        }
        if self.layer != SoulProposalLayer::Story
            && (self.story_kind.is_some() || self.retire_index.is_some())
        {
            return Err(SoulProfileError::invalid(
                "story_kind",
                "only story proposals name a story_kind or retire_index",
            ));
        }
        let (trait_key, level) = match self.layer {
            SoulProposalLayer::Principles => {
                if proposal.len() > SOUL_PRINCIPLE_MAX_BYTES {
                    return Err(SoulProfileError::invalid(
                        "proposal",
                        &format!("a principle is at most {SOUL_PRINCIPLE_MAX_BYTES} bytes"),
                    ));
                }
                (None, None)
            }
            SoulProposalLayer::Story => {
                match (self.story_kind, self.retire_index) {
                    (Some(_), None) if proposal.len() > SOUL_STORY_ENTRY_MAX_BYTES => {
                        return Err(SoulProfileError::invalid(
                            "proposal",
                            &format!("a story entry is at most {SOUL_STORY_ENTRY_MAX_BYTES} bytes"),
                        ));
                    }
                    (Some(_), None) | (None, Some(_)) => {}
                    _ => {
                        return Err(SoulProfileError::invalid(
                            "story_kind",
                            "a story proposal names either story_kind (add) or retire_index (retire)",
                        ));
                    }
                }
                (None, None)
            }
            SoulProposalLayer::Tone => {
                let key = self.trait_key.as_deref().map(str::trim).unwrap_or_default();
                if !SOUL_TONE_TRAIT_KEYS.contains(&key) {
                    return Err(SoulProfileError::invalid(
                        "trait_key",
                        "must be one of warmth, directness, explanation_density, challenge, humor",
                    ));
                }
                let level =
                    crate::persona::PersonaLevel::parse(self.level.as_deref().unwrap_or_default())
                        .map_err(|reason| SoulProfileError::invalid("level", &reason))?;
                (Some(key.to_string()), Some(level.as_str().to_string()))
            }
        };
        let session_ref = checked_optional("session_ref", self.session_ref, 128)?;
        Ok(Self {
            layer: self.layer,
            proposal,
            rationale,
            trait_key,
            level,
            story_kind: self.story_kind,
            retire_index: self.retire_index,
            session_ref,
        })
    }
}

/// Owner decision on a proposal. Accepting applies the proposal in the same
/// transaction (ADR-016 §3); dismissing applies nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoulProposalResolution {
    Accepted,
    Dismissed,
}

impl SoulProposalResolution {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Dismissed => "dismissed",
        }
    }

    /// Parse a resolution name as used in the gateway API.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "accepted" => Some(Self::Accepted),
            "dismissed" => Some(Self::Dismissed),
            _ => None,
        }
    }
}

/// A stored proposal with its resolution, if any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SoulProposal {
    pub id: i64,
    pub layer: SoulProposalLayer,
    pub proposal: String,
    pub rationale: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trait_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub story_kind: Option<StoryKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retire_index: Option<u32>,
    /// Story retire only: the entry the proposal retires, as it read at
    /// submission. `None` on retirements recorded before targets were bound;
    /// those can only be dismissed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retire_target: Option<StoryEntry>,
    /// Story retire only: the Story revision `retire_target` was read from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_ref: Option<String>,
    pub created_at_unix: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution: Option<SoulProposalResolution>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_at_unix: Option<u64>,
}

/// Result of submitting a proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoulProposalOutcome {
    /// A new proposal was stored.
    Recorded { id: i64 },
    /// An identical proposal is already waiting; nothing new was stored.
    AlreadyPending { id: i64 },
}

/// Typed failures. Nothing is written when any of these is returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SoulProfileError {
    /// A field violates a bound or format rule.
    Invalid { field: &'static str, reason: String },
    /// A Tone policy failure, localized by the presentation boundary.
    ToneValidation {
        field: &'static str,
        key: &'static str,
    },
    /// The dial was changed by an approved proposal less than
    /// [`SOUL_TONE_DIAL_COOLDOWN_SECS`] ago, so no proposal may change it
    /// until `until_unix` (ADR-018 §4.2). Owner writes are not affected.
    ToneDialCooldown { key: String, until_unix: u64 },
    /// The caller's expected revision is not the current head.
    Conflict {
        layer: SoulLayer,
        expected: u64,
        actual: u64,
    },
    /// The named revision does not exist.
    NotFound { layer: SoulLayer, revision: u64 },
    /// The agent already has the maximum number of proposals awaiting review.
    TooManyOpenProposals { limit: usize },
    /// No proposal with this id exists for the agent.
    ProposalNotFound { id: i64 },
    /// The proposal was already accepted or dismissed.
    ProposalAlreadyResolved { id: i64 },
    /// The proposal no longer applies: what it targeted has changed since it
    /// was made. It stays pending; the owner can dismiss it.
    ProposalStale { id: i64, reason: String },
    /// The store could not be read or written.
    Storage(String),
}

impl SoulProfileError {
    /// Owner-facing text for a [`Self::ToneValidation`] reason code. An
    /// unknown code is returned unchanged.
    #[must_use]
    pub fn tone_validation_text(key: &'static str) -> &'static str {
        match key {
            "soul-tone-unavailable" => "Current configured Tone is unavailable.",
            "soul-tone-step-limit" => "Tone proposals may move a dial by at most one level.",
            "soul-tone-challenge-up-only" => {
                "The challenge dial may only be proposed upward; only your owner can lower it."
            }
            "soul-tone-exemplars-too-many" => "A Tone can hold at most four exemplars.",
            "soul-tone-exemplar-empty" => {
                "Each exemplar needs a situation, your line, and the agent's line."
            }
            "soul-tone-exemplar-single-line" => {
                "An exemplar field must be a single line of text without line breaks or control characters."
            }
            "soul-tone-exemplar-too-long" => {
                "An exemplar field is over its limit: situation 80 bytes, your line 160 bytes, the agent's line 320 bytes."
            }
            other => other,
        }
    }

    pub fn invalid(field: &'static str, reason: &str) -> Self {
        Self::Invalid {
            field,
            reason: reason.to_string(),
        }
    }
}

impl std::fmt::Display for SoulProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid { field, reason } => write!(f, "invalid {field}: {reason}"),
            Self::ToneValidation { field, key } => write!(f, "invalid {field}: {key}"),
            Self::ToneDialCooldown { key, until_unix } => write!(
                f,
                "the {key} dial was changed by an approved proposal; it cannot be proposed again until {until_unix}"
            ),
            Self::Conflict {
                layer,
                expected,
                actual,
            } => write!(
                f,
                "{} changed: expected revision {expected}, current is {actual}",
                layer.as_str()
            ),
            Self::NotFound { layer, revision } => {
                write!(f, "{} revision {revision} not found", layer.as_str())
            }
            Self::TooManyOpenProposals { limit } => write!(
                f,
                "{limit} Soul proposals are already waiting for owner review"
            ),
            Self::ProposalNotFound { id } => write!(f, "Soul proposal {id} not found"),
            Self::ProposalAlreadyResolved { id } => {
                write!(f, "Soul proposal {id} was already resolved")
            }
            Self::ProposalStale { id, reason } => {
                write!(f, "Soul proposal {id} no longer applies: {reason}")
            }
            Self::Storage(msg) => write!(f, "soul store error: {msg}"),
        }
    }
}

impl std::error::Error for SoulProfileError {}

pub fn checked_line(
    field: &'static str,
    value: &str,
    max_bytes: usize,
) -> Result<String, SoulProfileError> {
    let value = value.trim();
    if value.len() > max_bytes {
        return Err(SoulProfileError::invalid(
            field,
            &format!("at most {max_bytes} bytes (got {})", value.len()),
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(SoulProfileError::invalid(
            field,
            "must be a single line without control characters",
        ));
    }
    if value.starts_with('#') {
        return Err(SoulProfileError::invalid(
            field,
            "must not start with '#' (it would read as a prompt heading)",
        ));
    }
    Ok(value.to_string())
}

pub fn checked_optional(
    field: &'static str,
    value: Option<String>,
    max_bytes: usize,
) -> Result<Option<String>, SoulProfileError> {
    match value {
        None => Ok(None),
        Some(value) => {
            let value = checked_line(field, &value, max_bytes)?;
            Ok((!value.is_empty()).then_some(value))
        }
    }
}
