use super::*;
use reiclaw_character::{
    affect::*,
    projection::*,
    reflection::*,
    review::{ReflectionMessage, UserMessageSource},
    soul::*,
    user_model::ApplicabilityContext,
};
use reiclaw_character_store::{
    AffectRepository, CharacterKey, CharacterStore, SessionKey, SoulRepository, StoreResult,
    UserModelRepository, VersionedAffect, soul::SoulReflectionReceipt,
};
pub use reiclaw_character_store::{Candidate, Error};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(serde::Deserialize)]
#[serde(tag = "target", rename_all = "snake_case", deny_unknown_fields)]
pub enum Proposal {
    Soul {
        layer: SoulProposalLayer,
        proposal: String,
        rationale: String,
        trait_key: Option<String>,
        level: Option<String>,
        story_kind: Option<StoryKind>,
        retire_index: Option<u32>,
    },
    UserModel(Candidate),
}

#[derive(serde::Deserialize)]
#[serde(tag = "target", rename_all = "snake_case", deny_unknown_fields)]
pub enum Review {
    Soul { id: i64, approve: bool },
    UserModel { id: String, approve: bool },
}

/// One service belongs to one host-selected owner and agent. The MCP caller
/// selects a session, never the owner directory or review policy.
pub struct CharacterService {
    store: CharacterStore,
    policy: HostPolicy,
    agent: String,
    character: CharacterKey,
}
impl CharacterService {
    pub fn new(store: CharacterStore, agent: &str, policy: HostPolicy) -> StoreResult<Self> {
        let character = CharacterKey {
            owner_id: store.owner_id().into(),
            agent_id: store.identities.resolve_or_mint(agent)?,
        };
        Ok(Self {
            store,
            agent: agent.into(),
            policy,
            character,
        })
    }
    pub fn agent(&self) -> &str {
        &self.agent
    }
    fn mode(&self) -> AffectMode {
        self.policy.affect_context.effective_mode()
    }
    fn key(&self, session: &str) -> SessionKey {
        SessionKey {
            character: self.character.clone(),
            session_id: session.into(),
        }
    }
    fn current(&self, session: &str, now: i64) -> StoreResult<VersionedAffect> {
        let mode = self.mode();
        if !mode.is_enabled() {
            return Ok(VersionedAffect {
                state: AffectState::initial(mode, now),
                revision: 0,
            });
        }
        let (stored, revision) = self.store.load(&self.key(session))?;
        let state = match stored {
            Some(state) => tick(&state, mode, now),
            _ => AffectState::initial(mode, now),
        };
        Ok(VersionedAffect { state, revision })
    }
    fn persona(&self, p: &SoulProfile) -> PersonaKnobs {
        let base = self.policy.default_persona;
        p.tone.as_ref().map_or(base, |t| t.value.layered_over(base))
    }
    pub fn character_soul_get(&self, now: i64) -> StoreResult<SoulProfile> {
        let mut profile = self.store.load_profile(&self.agent, seconds(now))?;
        if self.policy.affect_context.device_bound {
            profile.story = None;
            profile.tone_exemplars = None;
        }
        Ok(profile)
    }
    pub fn character_persona_get(&self, now: i64) -> StoreResult<PersonaKnobs> {
        Ok(self.persona(&self.character_soul_get(now)?))
    }
    pub fn character_user_model_get(
        &self,
        session: &str,
        channel: &str,
        now: i64,
    ) -> StoreResult<Value> {
        Ok(json!(self.store.applicable(
            &ApplicabilityContext::new(&self.agent, channel, session),
            seconds(now)
        )?))
    }
    pub fn character_affect_get(&self, session: &str, now: i64) -> StoreResult<Value> {
        let current = self.current(session, now)?;
        Ok(json!({
                "state":current.state,
                "state_revision":current.revision,"visual_hint":current.state.visual_hint()}))
    }
    pub fn character_context(&self, session: &str, channel: &str, now: i64) -> StoreResult<Value> {
        let soul = self.character_soul_get(now)?;
        let current = self.current(session, now)?;
        let affect = self.policy.affect_context;
        let persona = self.persona(&soul);
        let projection = project_character(&CharacterProjectionInput {
            soul: Some(&soul),
            persona: self.policy.default_persona,
            affect,
        });
        Ok(json!({
                "agent_id":self.agent,
                "agent_uuid":self.character.agent_id,"persona":persona,
                "state_revision":current.revision,
                "identity":render_identity(&soul),
                "principles":render_principles(&soul),
                "tone":persona.to_prompt_section_for_affect(self.mode()),
                "story":render_story(&soul),
                "affect":affect.render(&current.state,now),
                "user_model":self.character_user_model_get(session,channel,now)?,
                "section":projection.section}))
    }
    pub fn character_turn_begin(
        &self,
        session: &str,
        channel: &str,
        id: Option<String>,
        now: i64,
    ) -> StoreResult<Value> {
        let context = self.character_context(session, channel, now)?;
        Ok(json!({
                "turn_id":id.unwrap_or_else(||Uuid::new_v4().to_string()),"agent_id":self.agent,
                "agent_uuid":self.character.agent_id,
                "state_revision":context["state_revision"],
                "persona":context["persona"],
                "context":context}))
    }
    pub fn character_turn_end(
        &self,
        session: &str,
        id: &str,
        expected: u64,
        output: &str,
        now: i64,
    ) -> StoreResult<Value> {
        // A device or disabled surface cannot replay private replies from an
        // interactive session or replace its state with a disabled snapshot.
        if !self.mode().is_enabled() {
            return Ok(json!({"clean_output":output,"state_revision":0,"visual_hint":null}));
        }
        let key = self.key(session);
        if let Some(result) = self.store.turn(&key, id)? {
            return Ok(json!(result));
        }
        let current = self.current(session, now)?;
        if current.revision != expected {
            return self
                .store
                .turn(&key, id)?
                .map(|result| json!(result))
                .ok_or(Error::Conflict);
        }
        let (clean, event) = strip_trailing_affect_tag(output, self.mode());
        let next = transition(&current.state, event.as_ref(), self.mode(), true, now);
        Ok(json!(
            self.store
                .finish_turn(&key, id, expected, &next, clean, now)?
        ))
    }
    pub fn character_event(
        &self,
        session: &str,
        expected: u64,
        event: AffectEvent,
        now: i64,
    ) -> StoreResult<Value> {
        let mode = self.mode();
        if !mode.is_enabled()
            || matches!(event.mood,Some(AffectEventMood::Mood(m)) if !m.is_allowed_in(mode))
            || (mode != AffectMode::Intimate
                && (event.focus.is_some() || event.afterglow.is_some()))
        {
            return Err(Error::Permission);
        }
        if event.is_empty() {
            return Err(Error::Invalid("empty event"));
        }
        let current = self.current(session, now)?;
        if current.revision != expected {
            return Err(Error::Conflict);
        }
        let state = transition(&current.state, Some(&event), mode, true, now);
        let revision = self
            .store
            .compare_and_set(&self.key(session), expected, &state, now)?;
        Ok(json!({"state":state,"state_revision":revision,"visual_hint":state.visual_hint()}))
    }
    pub fn character_reset(&self, session: &str) -> StoreResult<Value> {
        let revision = self.store.reset(&self.key(session))?;
        Ok(json!({"state_revision":revision}))
    }
    fn pending(&self, p: NewSoulProposal, now: u64) -> StoreResult<Value> {
        let outcome = self
            .store
            .soul
            .submit_proposal_with_tone(&self.agent, p, now, || Some(self.policy.default_persona))?;
        let (id, created) = match outcome {
            SoulProposalOutcome::Recorded { id } => (id, true),
            SoulProposalOutcome::AlreadyPending { id } => (id, false),
        };
        Ok(json!({"target":"soul","id":id,"pending":true,"created":created}))
    }
    pub fn character_propose(
        &self,
        session: &str,
        proposal: Proposal,
        now: i64,
    ) -> StoreResult<Value> {
        match proposal {
            Proposal::Soul {
                layer,
                proposal,
                rationale,
                trait_key,
                level,
                story_kind,
                retire_index,
            } => self.pending(
                NewSoulProposal {
                    layer,
                    proposal,
                    rationale,
                    trait_key,
                    level,
                    story_kind,
                    retire_index,
                    session_ref: Some(session.into()),
                },
                seconds(now),
            ),
            Proposal::UserModel(c) => Ok(
                json!({"target":"user_model","pending":true,"id":self.store.submit_candidate(&c,seconds(now))?}),
            ),
        }
    }
    pub fn character_review(&self, review: Review, now: i64) -> StoreResult<Value> {
        if !self.policy.owner_review_enabled {
            return Err(Error::Permission);
        }
        match review {
            Review::Soul { id, approve } => {
                let decision = if approve {
                    SoulProposalResolution::Accepted
                } else {
                    SoulProposalResolution::Dismissed
                };
                let revision = self.store.soul.resolve_proposal_with_tone(
                    &self.agent,
                    id,
                    decision,
                    None,
                    None,
                    seconds(now),
                    || Some(self.policy.default_persona),
                )?;
                Ok(json!({"approved":approve,"revision":revision}))
            }
            Review::UserModel { id, approve } => Ok(
                json!({"approved":approve,"revision":self.store.review_candidate(&id,approve,seconds(now))?}),
            ),
        }
    }
    pub fn character_reflect(
        &self,
        session: &str,
        texts: &[String],
        output: Option<&str>,
        now: i64,
    ) -> StoreResult<Value> {
        if self.policy.affect_context.device_bound {
            return Err(Error::Permission);
        }
        let now = seconds(now);
        let last = self.store.soul.last_reflection(&self.agent)?;
        let due = match reflection_due(last.as_ref(), now) {
            ReflectionDue::StartClock => "start_clock",
            ReflectionDue::NotYet => "not_yet",
            ReflectionDue::Due { .. } => "due",
        };
        if texts.is_empty() && output.is_none() {
            return Ok(json!({"due":due}));
        }
        if texts.is_empty()
            || texts.iter().map(String::len).sum::<usize>() > REFLECTION_INPUT_MAX_BYTES
        {
            return Err(Error::Invalid("owner messages"));
        }
        let mut messages = OwnerMessages::default();
        for raw in texts {
            let text = owner_text(raw).ok_or(Error::Invalid("owner message"))?;
            messages.messages.push(ReflectionMessage {
                session_id: session.into(),
                at_unix: now,
                text,
                source: UserMessageSource::Channel {
                    sender_id: "unverified-mcp".into(),
                },
            });
        }
        let store = &self.store.soul;
        let Some(output) = output else {
            let profile = store.profile(&self.agent)?;
            let input = reflection_input(
                &profile,
                self.persona(&profile),
                &store.proposals(&self.agent, true)?,
                &messages,
                None,
            );
            return Ok(json!({"due":due,"input":input,"system_prompt":REFLECTION_SYSTEM_PROMPT}));
        };
        if output.len() > 16 * 1024
            || !serde_json::from_str::<Value>(output)?["proposals"].is_array()
        {
            return Err(Error::Invalid("reflection output"));
        }
        let mut proposals = Vec::new();
        for mut proposal in parse_reflection(output, &messages, |_| Uuid::new_v4().to_string()) {
            // Caller-provided messages are suggestions, not verified owner evidence.
            proposal.session_ref = Some("unverified_mcp_reflection".into());
            proposal.rationale = proposal
                .rationale
                .replace("Owner evidence:", "MCP suggestion:");
            proposals.push(self.pending(proposal, now)?);
        }
        store.record_reflection(
            &self.agent,
            &SoulReflectionReceipt {
                period_from_unix: last.map_or(now, |r| r.ran_at_unix),
                messages_read: texts.len() as u64,
                proposals_created: proposals.iter().filter(|p| p["created"] == true).count() as u64,
                user_model_candidates_created: 0,
                outcome: OUTCOME_OK.into(),
                ran_at_unix: now,
                drift: None,
            },
        )?;
        Ok(json!({"due":due,"proposals":proposals}))
    }
    pub fn character_status(&self) -> StoreResult<Value> {
        Ok(json!({
                "storage":"ready","agent_id":self.agent,
                "agent_uuid":self.character.agent_id,
                "capabilities": {
                    "sqlite": true,
                    "affect_mode": self.mode(),
                    "owner_review_enabled": self.policy.owner_review_enabled,
                    "reflection": !self.policy.affect_context.device_bound
                },
                "counts":self.store.counts()?}))
    }
}
fn seconds(now: i64) -> u64 {
    now.max(0) as u64 / 1000
}
