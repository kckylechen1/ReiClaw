pub use reiclaw_character_store::soul::*;

/// Resolve effective values and per-key provenance from the canonical config
/// selection and immutable stored Tone head. The result is never persisted.
pub fn resolve_effective_tone(
    config: &reiclaw_config::schema::Config,
    agent: &str,
    profile: Option<&SoulProfile>,
) -> (
    reiclaw_config::persona::PersonaKnobs,
    std::collections::BTreeMap<String, ToneProvenance>,
) {
    let selection = config.persona_selection_for_agent(agent);
    let base = selection.map_or_else(Default::default, |(knobs, _, _)| *knobs);
    let base_source = selection.map_or(ToneProvenance::Builtin, |(_, persona, card)| {
        ToneProvenance::Persona {
            persona: persona.to_string(),
            card: card.map(str::to_string),
        }
    });
    let head = profile.and_then(|profile| profile.tone.as_ref());
    let effective = head.map_or(base, |head| head.value.layered_over(base));
    let sources = SOUL_TONE_TRAIT_KEYS
        .iter()
        .map(|key| {
            let source = head
                .filter(|head| head.value.heads.contains_key(*key))
                .map_or_else(
                    || base_source.clone(),
                    |head| ToneProvenance::Stored {
                        revision: head.revision,
                    },
                );
            ((*key).to_string(), source)
        })
        .collect();
    (effective, sources)
}

use parking_lot::Mutex;
use reiclaw_character_store::soul::SoulProfileStore as Inner;
use reiclaw_config::persona::PersonaKnobs;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

/// Keep the configuration-facing API and shared handles in the memory host.
pub struct SoulProfileStore(Inner);
impl std::ops::Deref for SoulProfileStore {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}
impl SoulProfileStore {
    pub fn open(dir: &Path) -> Result<Self, SoulProfileError> {
        Inner::open(dir).map(Self)
    }
    /// One shared handle per data directory for the whole process, so the
    /// gateway and the prompt builder see the same connection.
    pub fn shared(data_dir: &Path) -> Result<Arc<Self>, SoulProfileError> {
        static HANDLES: OnceLock<Mutex<HashMap<PathBuf, Arc<SoulProfileStore>>>> = OnceLock::new();
        let handles = HANDLES.get_or_init(|| Mutex::new(HashMap::new()));
        let mut handles = handles.lock();
        if let Some(store) = handles.get(data_dir) {
            return Ok(Arc::clone(store));
        }
        let store = Arc::new(Self::open(data_dir)?);
        handles.insert(data_dir.to_path_buf(), Arc::clone(&store));
        Ok(store)
    }

    pub fn drift(
        &self,
        agent: &str,
        tone: PersonaKnobs,
        now: u64,
    ) -> Result<SoulDrift, SoulProfileError> {
        self.0.drift(agent, tone.into(), now)
    }
    pub fn submit_proposal_with_tone(
        &self,
        agent: &str,
        proposal: NewSoulProposal,
        now: u64,
        tone: impl FnOnce() -> Option<PersonaKnobs>,
    ) -> Result<SoulProposalOutcome, SoulProfileError> {
        self.0
            .submit_proposal_with_tone(agent, proposal, now, || tone().map(Into::into))
    }
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_proposal_with_tone(
        &self,
        agent: &str,
        id: i64,
        resolution: SoulProposalResolution,
        note: Option<String>,
        final_text: Option<String>,
        now: u64,
        tone: impl FnOnce() -> Option<PersonaKnobs>,
    ) -> Result<Option<u64>, SoulProfileError> {
        self.0
            .resolve_proposal_with_tone(agent, id, resolution, note, final_text, now, || {
                tone().map(Into::into)
            })
    }
}
