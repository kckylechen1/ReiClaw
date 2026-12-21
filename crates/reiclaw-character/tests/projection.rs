use reiclaw_character::affect::{AffectContext, AffectMode};
use reiclaw_character::persona::PersonaKnobs;
use reiclaw_character::projection::{CharacterProjectionInput, project_character};
use reiclaw_character::soul::{
    SoulProfile, SoulRevision, SoulSource, SoulStory, SoulToneExemplars, StoryEntry, StoryKind,
    ToneExemplar,
};

fn owner_revision<T>(value: T) -> SoulRevision<T> {
    SoulRevision {
        revision: 1,
        source: SoulSource::Owner,
        created_at_unix: 0,
        rolled_back_from: None,
        proposal_id: None,
        value,
    }
}

#[test]
fn device_bound_projection_excludes_private_layers_even_with_intimate_mode_enabled() {
    let soul = SoulProfile {
        identity: None,
        principles: None,
        tone: None,
        tone_exemplars: Some(owner_revision(SoulToneExemplars {
            exemplars: vec![ToneExemplar {
                situation: "Private example".into(),
                owner_line: "Hello".into(),
                agent_line: "Hi".into(),
            }],
        })),
        story: Some(owner_revision(SoulStory {
            entries: vec![StoryEntry {
                kind: StoryKind::Bond,
                text: "Private story".into(),
            }],
        })),
    };
    let mut input = CharacterProjectionInput {
        soul: Some(&soul),
        persona: PersonaKnobs::default(),
        affect: AffectContext {
            mode: AffectMode::Intimate,
            interactive: true,
            device_bound: false,
            explicit_desire_allowed: true,
        },
    };
    let private = project_character(&input).section.unwrap();
    assert!(private.contains("Private example"));
    assert!(private.contains("Private story"));
    assert!(private.contains("## Affect Protocol"));

    input.affect.device_bound = true;
    assert_eq!(
        project_character(&input).section,
        input.persona.to_prompt_section()
    );
}
