use super::*;

#[test]
fn levels_parse_like_reasoning_effort() {
    for (raw, expected) in [
        ("minimal", PersonaLevel::Minimal),
        ("  LOW ", PersonaLevel::Low),
        ("Medium", PersonaLevel::Medium),
        ("high", PersonaLevel::High),
        ("XHIGH", PersonaLevel::Xhigh),
    ] {
        assert_eq!(PersonaLevel::parse(raw), Ok(expected), "parsing {raw:?}");
    }
}

#[test]
fn an_invalid_level_names_the_accepted_values() {
    let err = PersonaLevel::parse("warm").expect_err("must reject");
    assert!(err.contains("minimal, low, medium, high, xhigh"), "{err}");
}

#[test]
fn persona_tone_guidance_bytes_are_pinned_for_every_level() {
    let levels = [
        PersonaLevel::Minimal,
        PersonaLevel::Low,
        PersonaLevel::Medium,
        PersonaLevel::High,
        PersonaLevel::Xhigh,
    ];
    let expected = include_str!("persona_tone_golden.txt");
    let rendered = levels
        .into_iter()
        .map(|level| {
            PersonaKnobs {
                warmth: level,
                directness: level,
                explanation_density: level,
                challenge: level,
                humor: level,
            }
            .to_prompt_section()
            .unwrap()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(rendered, expected);
}

#[test]
fn persona_tone_matches_golden_lines_in_every_combination() {
    let levels = [
        PersonaLevel::Minimal,
        PersonaLevel::Low,
        PersonaLevel::Medium,
        PersonaLevel::High,
        PersonaLevel::Xhigh,
    ];
    // Each fixture section sets all five dials to the same level.
    let golden: std::collections::BTreeMap<_, _> = levels
        .into_iter()
        .zip(
            include_str!("persona_tone_golden.txt")
                .split("## Tone\n\n")
                .skip(1)
                .map(|section| section.lines().collect::<Vec<_>>()),
        )
        .collect();
    for warmth in levels {
        for directness in levels {
            for explanation_density in levels {
                for challenge in levels {
                    for humor in levels {
                        let rendered = PersonaKnobs {
                            warmth,
                            directness,
                            explanation_density,
                            challenge,
                            humor,
                        }
                        .to_prompt_section()
                        .unwrap();
                        assert!(rendered.len() <= TONE_SECTION_MAX_BYTES);
                        let expected = format!(
                            "## Tone\n\n{}\n{}\n{}\n{}\n{}\n",
                            golden[&warmth][0],
                            golden[&directness][1],
                            golden[&explanation_density][2],
                            golden[&challenge][3],
                            golden[&humor][4],
                        );
                        assert_eq!(rendered, expected);
                    }
                }
            }
        }
    }
}

#[test]
fn dial_guidance_matches_the_rendered_tone_section() {
    for level in [
        PersonaLevel::Minimal,
        PersonaLevel::Low,
        PersonaLevel::Medium,
        PersonaLevel::High,
        PersonaLevel::Xhigh,
    ] {
        let rendered = PersonaKnobs {
            warmth: level,
            directness: level,
            explanation_density: level,
            challenge: level,
            humor: level,
        }
        .to_prompt_section()
        .unwrap();
        for key in [
            "warmth",
            "directness",
            "explanation_density",
            "challenge",
            "humor",
        ] {
            let guidance = dial_guidance(key, level).expect("known dial");
            assert!(
                rendered.contains(&format!("- {key} ({}): {guidance}\n", level.as_str())),
                "{key} {level:?}"
            );
        }
    }
    assert_eq!(dial_guidance("bogus", PersonaLevel::Low), None);
}

/// Dials are ordered, so a caller can compare positions without mapping
/// them to numbers of its own.
#[test]
fn levels_are_ordered() {
    assert!(PersonaLevel::Minimal < PersonaLevel::Medium);
    assert!(PersonaLevel::Medium < PersonaLevel::Xhigh);
}

/// Turning the challenge dial down trims arguing, never honesty: the
/// low positions still have to correct factual errors (ADR-014 policy
/// floor, made explicit by ADR-015 §5).
#[test]
fn low_challenge_keeps_the_honesty_floor() {
    for level in [PersonaLevel::Minimal, PersonaLevel::Low] {
        let rendered = PersonaKnobs {
            challenge: level,
            ..PersonaKnobs::default()
        }
        .to_prompt_section()
        .unwrap();
        assert!(
            rendered.contains("Still correct factual errors and flag safety risks."),
            "{level:?}: {rendered}"
        );
    }
}

#[test]
fn persona_tone_intimate_affect_guidance_preserves_defaults_and_caps() {
    let levels = [
        PersonaLevel::Minimal,
        PersonaLevel::Low,
        PersonaLevel::Medium,
        PersonaLevel::High,
        PersonaLevel::Xhigh,
    ];
    for level in levels {
        let knobs = PersonaKnobs {
            warmth: level,
            directness: level,
            explanation_density: level,
            challenge: level,
            humor: level,
        };
        let base = knobs.to_prompt_section().unwrap();
        assert_eq!(
            knobs
                .to_prompt_section_for_affect(AffectMode::Disabled)
                .unwrap(),
            base
        );
        assert_eq!(
            knobs
                .to_prompt_section_for_affect(AffectMode::Companion)
                .unwrap(),
            base
        );
        let intimate = knobs
            .to_prompt_section_for_affect(AffectMode::Intimate)
            .unwrap();
        assert!(intimate.len() <= TONE_SECTION_MAX_BYTES);
        let base_warmth = base.lines().nth(2).unwrap();
        let expected_warmth = match level {
            PersonaLevel::Minimal | PersonaLevel::Low => base_warmth,
            PersonaLevel::Medium => {
                r#"- warmth (medium): Be naturally warm and attentive to closeness. Example: "Glad you're here; it passed.""#
            }
            PersonaLevel::High => {
                r#"- warmth (high): Lean into affectionate warmth and closeness. Example: "I'm glad we're doing this together.""#
            }
            PersonaLevel::Xhigh => {
                r#"- warmth (xhigh): Be openly affectionate, tender, and emotionally close. Example: "Come here; we can take this slow together.""#
            }
        };
        assert_eq!(intimate, base.replacen(base_warmth, expected_warmth, 1));
    }
}
