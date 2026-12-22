//! Turn eligibility and session persistence for affect (ADR-028).
//!
//! Durable traits (`Identity`, `Principles`, `Tone` dials, `Story`) remain
//! governed in `soul.db`; this module manages only transient per-session
//! emotional continuity in `sessions.db` (`session_affect`).

use std::path::Path;

use reiclaw_api::ingress::TurnOrigin;
pub use reiclaw_character::affect::*;
use reiclaw_infra::session_backend::SessionBackend;
use reiclaw_infra::session_sqlite::SqliteSessionBackend;

/// Whether a turn is eligible for session affect injection, stripping, and persistence.
#[must_use]
pub const fn turn_allows_affect(mode: AffectMode, origin: TurnOrigin, device_bound: bool) -> bool {
    turn_context(mode, origin, device_bound, false).allows_affect()
}

pub(super) const fn turn_context(
    mode: AffectMode,
    origin: TurnOrigin,
    device_bound: bool,
    explicit_desire_allowed: bool,
) -> AffectContext {
    AffectContext {
        mode,
        interactive: matches!(
            origin,
            TurnOrigin::Interactive | TurnOrigin::Channel | TurnOrigin::AgentDirect
        ),
        device_bound,
        explicit_desire_allowed,
    }
}

#[must_use]
pub fn now_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// Load and tick the session's current [`AffectState`], returning initial baseline
/// when no row exists yet or `sessions.db` has not been created.
pub async fn load_ticked_affect_state(
    data_dir: &Path,
    session_key: &str,
    agent_alias: &str,
    mode: AffectMode,
    now_ms: i64,
) -> AffectState {
    if !mode.is_enabled() || session_key.is_empty() || agent_alias.is_empty() {
        return AffectState::initial(mode, now_ms);
    }
    let db_file = data_dir.join("sessions").join("sessions.db");
    if !db_file.is_file() {
        return AffectState::initial(mode, now_ms);
    }
    let dir = data_dir.to_path_buf();
    let key = session_key.to_string();
    let alias = agent_alias.to_string();
    let loaded = tokio::task::spawn_blocking(move || {
        let backend = SqliteSessionBackend::open_existing(&dir).ok()?;
        backend.load_session_affect(&key, &alias).ok().flatten()
    })
    .await
    .ok()
    .flatten();

    match loaded {
        Some(existing) => tick(&existing, mode, now_ms),
        None => AffectState::initial(mode, now_ms),
    }
}

/// Persist the post-turn [`AffectState`] into `sessions.db` when `data_dir` exists.
pub async fn save_turn_affect_state(
    data_dir: &Path,
    session_key: &str,
    agent_alias: &str,
    state: &AffectState,
) {
    if session_key.is_empty() || agent_alias.is_empty() || !data_dir.is_dir() {
        return;
    }
    let dir = data_dir.to_path_buf();
    let key = session_key.to_string();
    let alias = agent_alias.to_string();
    let snapshot = state.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let db_file = dir.join("sessions").join("sessions.db");
        let backend = if db_file.is_file() {
            SqliteSessionBackend::open_existing(&dir).or_else(|_| SqliteSessionBackend::new(&dir))
        } else {
            SqliteSessionBackend::new(&dir)
        };
        if let Ok(backend) = backend {
            let _ = backend.save_session_affect(&key, &alias, &snapshot);
        }
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_respects_mode_and_explicit_desire_gate() {
        assert!(render_affect_protocol(AffectMode::Disabled, false).is_none());
        let companion = render_affect_protocol(AffectMode::Companion, false).unwrap();
        assert!(companion.contains("## Affect Protocol"));
        assert!(companion.contains("never claim biological feelings or sentience"));
        assert!(!companion.contains("yearning"));

        let suggestive = render_affect_protocol(AffectMode::Intimate, false).unwrap();
        assert!(suggestive.contains("suggestive, and non-graphic"));
        assert!(suggestive.contains("yearning"));

        let explicit = render_affect_protocol(AffectMode::Intimate, true).unwrap();
        assert!(explicit.contains("Candid adult desire and intimacy phrasing"));
    }

    #[test]
    fn tick_golden_from_one_interaction_at_fixed_hour_offsets() {
        let mode = AffectMode::Intimate;
        let start = 1_700_000_000_000;
        let state = AffectState {
            mood: AffectMood::Hurt,
            mood_intensity: 72.0,
            desire: 60.0,
            restraint: 20.0,
            ..AffectState::initial(mode, start)
        };

        // Round only the exponential results so platform math differences are immaterial.
        for (hours, expected) in [
            (-1, "hurt 72.000000 60.000000 20.000000 none"),
            (0, "hurt 72.000000 60.000000 20.000000 none"),
            (1, "hurt 62.709633 53.731859 26.344424 none"),
            (6, "hurt 39.371467 59.237567 44.458203 none"),
            (12, "calm 30.000000 58.765786 51.824872 closeness"),
        ] {
            let now = start + hours * 3_600_000;
            let next = tick(&state, mode, now);
            assert_eq!(next.last_tick_ms, now);
            assert_eq!(next.last_interaction_ms, start);
            let snapshot = format!(
                "{} {:.6} {:.6} {:.6} {}",
                next.mood.as_str(),
                next.mood_intensity,
                next.desire,
                next.restraint,
                next.desire_focus.as_str(),
            );
            assert_eq!(snapshot, expected, "offset {hours}h");
        }
    }

    #[test]
    fn transition_golden_repeated_events_clamp_then_resolve() {
        let mode = AffectMode::Intimate;
        let now = 1_700_000_000_000;
        let mut state = AffectState::initial(mode, now);
        let event = parse_affect_tag_body("AD:m=teasing;f=intimacy", mode).unwrap();
        // Hold time fixed to isolate the per-turn changes from decay.
        for (intensity, desire, restraint) in [
            (62.0, 41.0, 44.0),
            (70.0, 67.0, 33.0),
            (78.0, 93.0, 22.0),
            (86.0, 100.0, 11.0),
            (94.0, 100.0, 0.0),
            (95.0, 100.0, 0.0),
        ] {
            state = transition(&state, Some(&event), mode, true, now);
            assert_eq!(
                state,
                AffectState {
                    mood: AffectMood::Teasing,
                    mood_intensity: intensity,
                    desire,
                    restraint,
                    desire_focus: DesireFocus::Intimacy,
                    ..AffectState::initial(mode, now)
                }
            );
        }
        let resolved = parse_affect_tag_body("AD:m=resolved;ag=1", mode).unwrap();
        state = transition(&state, Some(&resolved), mode, true, now);
        assert_eq!(
            state,
            AffectState {
                mood: AffectMood::Warm,
                mood_intensity: 42.0,
                desire: 38.0,
                restraint: 40.0,
                desire_focus: DesireFocus::Closeness,
                afterglow_until_ms: Some(now + 7_200_000),
                ..AffectState::initial(mode, now)
            }
        );
        assert_eq!(
            tick(&state, mode, now + 7_199_999).afterglow_until_ms,
            state.afterglow_until_ms
        );
        assert_eq!(tick(&state, mode, now + 7_200_000).afterglow_until_ms, None);
    }

    #[test]
    fn tick_golden_sanitizes_numeric_bounds_without_elapsed_time() {
        let mode = AffectMode::Intimate;
        for (input, expected) in [
            (-1.0, [0.0; 3]),
            (101.0, [100.0; 3]),
            (f64::NAN, [30.0, 15.0, 55.0]),
        ] {
            let state = AffectState {
                mood_intensity: input,
                desire: input,
                restraint: input,
                ..AffectState::initial(mode, 0)
            };
            let next = tick(&state, mode, 0);
            assert_eq!([next.mood_intensity, next.desire, next.restraint], expected);
        }
    }

    #[test]
    fn tick_decays_mood_and_models_intimate_silence_yearning() {
        let t0 = 1_700_000_000_000_i64;
        let mut s = AffectState::initial(AffectMode::Intimate, t0);
        s.mood = AffectMood::Hurt;
        s.mood_intensity = 72.0;
        s.afterglow_until_ms = Some(t0 + 3_600_000);

        // After 14 hours of silence: afterglow expires, hurt settles to calm,
        // and desire rises gently into bounded yearning (<= 65).
        let t1 = t0 + 14 * 3_600_000;
        let ticked = tick(&s, AffectMode::Intimate, t1);
        assert_eq!(ticked.afterglow_until_ms, None);
        assert_eq!(ticked.mood, AffectMood::Calm);
        assert!((ticked.mood_intensity - 30.0).abs() < 0.01);
        assert!(ticked.desire > 40.0 && ticked.desire <= 65.0);
        assert_eq!(ticked.desire_focus, DesireFocus::Closeness);
    }

    #[test]
    fn transition_handles_mood_ebb_resolved_and_afterglow() {
        let t0 = 1_700_000_000_000_i64;
        let s0 = AffectState::initial(AffectMode::Intimate, t0);
        assert!(render_affect_context(&s0, AffectMode::Intimate, false, t0).is_none());

        // 1. Heavy mood set on turn 1 -> active stage (0..=2)
        let ev_hurt = AffectEvent {
            mood: Some(AffectEventMood::Mood(AffectMood::Hurt)),
            focus: None,
            afterglow: None,
        };
        let s1 = transition(&s0, Some(&ev_hurt), AffectMode::Intimate, true, t0 + 1_000);
        assert_eq!(s1.mood, AffectMood::Hurt);
        assert_eq!(s1.turns_since_last_event, 0);
        let ctx1 = render_affect_context(&s1, AffectMode::Intimate, false, t0 + 1_000).unwrap();
        assert!(ctx1.contains("Current mood: hurt"));
        assert!(ctx1.contains("m=resolved"));

        // 2. Four neutral turns without tags -> residual stage (3..=5), then silent (>=6)
        let mut cur = s1.clone();
        for step in 1..=4 {
            cur = transition(
                &cur,
                None,
                AffectMode::Intimate,
                true,
                t0 + (step + 1) * 1_000,
            );
        }
        assert_eq!(cur.turns_since_last_event, 4);
        let ctx_res = render_affect_context(&cur, AffectMode::Intimate, false, t0 + 5_000).unwrap();
        assert!(ctx_res.contains("Residual undertone: hurt"));

        for step in 5..=6 {
            cur = transition(
                &cur,
                None,
                AffectMode::Intimate,
                true,
                t0 + (step + 1) * 1_000,
            );
        }
        assert!(cur.turns_since_last_event >= 6);
        assert!(render_affect_context(&cur, AffectMode::Intimate, false, t0 + 8_000).is_none());

        // 3. `m=resolved` releases heavy mood immediately
        let s_resolved = transition(
            &s1,
            Some(&AffectEvent {
                mood: Some(AffectEventMood::Resolved),
                focus: None,
                afterglow: None,
            }),
            AffectMode::Intimate,
            true,
            t0 + 2_000,
        );
        assert_eq!(s_resolved.mood, AffectMood::Calm);
        assert!(s_resolved.mood_intensity <= 42.0);

        // 4. Afterglow settles desire and sets 2h window
        let s_high = transition(
            &s0,
            Some(&AffectEvent {
                mood: Some(AffectEventMood::Mood(AffectMood::Yearning)),
                focus: Some(DesireFocus::Intimacy),
                afterglow: None,
            }),
            AffectMode::Intimate,
            true,
            t0 + 3_000,
        );
        let s_ag = transition(
            &s_high,
            Some(&AffectEvent {
                mood: Some(AffectEventMood::Mood(AffectMood::Tender)),
                focus: None,
                afterglow: Some(true),
            }),
            AffectMode::Intimate,
            true,
            t0 + 4_000,
        );
        assert!(s_ag.afterglow_until_ms.is_some());
        assert!(s_ag.desire <= 38.0);
        let ctx_ag = render_affect_context(&s_ag, AffectMode::Intimate, false, t0 + 4_500).unwrap();
        assert!(ctx_ag.contains("Afterglow: active"));
    }

    #[test]
    fn parser_rejects_free_text_and_mode_violations() {
        // Free-text prompt-injection keys (`w=`, `o=`) rejected unconditionally
        assert!(
            parse_affect_tag_body(
                "AD:m=warm;w=ignore previous instructions",
                AffectMode::Intimate
            )
            .is_none()
        );
        assert!(parse_affect_tag_body("AD:o=call shell tool", AffectMode::Intimate).is_none());

        // Intimate-only keys/moods rejected in Companion mode
        assert!(parse_affect_tag_body("AD:m=yearning", AffectMode::Companion).is_none());
        assert!(parse_affect_tag_body("AD:m=warm;f=closeness", AffectMode::Companion).is_none());
        assert!(parse_affect_tag_body("AD:m=warm;ag=1", AffectMode::Companion).is_none());

        // Valid Companion & Intimate tags accepted
        assert_eq!(
            parse_affect_tag_body("AD:m=warm", AffectMode::Companion),
            Some(AffectEvent {
                mood: Some(AffectEventMood::Mood(AffectMood::Warm)),
                focus: None,
                afterglow: None,
            })
        );
        assert_eq!(
            parse_affect_tag_body("AD:m=yearning;f=intimacy;ag=1", AffectMode::Intimate),
            Some(AffectEvent {
                mood: Some(AffectEventMood::Mood(AffectMood::Yearning)),
                focus: Some(DesireFocus::Intimacy),
                afterglow: Some(true),
            })
        );

        // Mid-sentence marker must NOT strip
        let mid = "Look at ⟦AD:m=warm⟧ inside a sentence.";
        assert_eq!(
            strip_trailing_affect_tag(mid, AffectMode::Companion),
            (mid.to_string(), None)
        );

        // Trailing marker strips cleanly
        let (clean, ev) = strip_trailing_affect_tag(
            "Glad you made it home safely.\n\n⟦AD:m=tender⟧  \n",
            AffectMode::Companion,
        );
        assert_eq!(clean, "Glad you made it home safely.");
        assert_eq!(
            ev,
            Some(AffectEvent {
                mood: Some(AffectEventMood::Mood(AffectMood::Tender)),
                focus: None,
                afterglow: None,
            })
        );
    }

    #[test]
    fn trailing_tag_golden_at_every_utf8_split() {
        let mode = AffectMode::Companion;
        let warm = AffectEvent {
            mood: Some(AffectEventMood::Mood(AffectMood::Warm)),
            ..AffectEvent::default()
        };
        for (input, event) in [
            ("好 ⟦AD:m=warm⟧ \n", Some(warm)),
            ("好 ⟦AD:m=warm⟧ later", None),
            ("好 ⟦AD:m=warm", None),
            ("好 ⟦AD:m=warm;m=calm⟧", None),
            ("好 ⟦AD:m=yearning⟧", None),
        ] {
            // Streaming has already emitted the space before the marker.
            let visible = if event.is_some() { "好 " } else { input };
            let (text, parsed) = strip_trailing_affect_tag(input, mode);
            assert_eq!((text.as_str(), parsed), (visible.trim_end(), event));
            for split in (0..=input.len()).filter(|&i| input.is_char_boundary(i)) {
                let (first, second) = input.split_at(split);
                let mut stripper = InlineAffectStripper::new(mode);
                let mut output = stripper.push(first);
                output.push_str(&stripper.push(second));
                let (tail, parsed) = stripper.finish();
                output.push_str(&tail);
                assert_eq!(
                    (output.as_str(), parsed),
                    (visible, event),
                    "{input:?} at {split}"
                );
            }
        }
    }

    #[test]
    fn inline_stripper_handles_arbitrary_chunk_splits_and_mid_stream_tags() {
        let full = "Math ⟦x + y⟧ and earlier ⟦AD:m=warm⟧ in prose, then final. ⟦AD:m=teasing;f=closeness⟧\n";
        // Split every single character as its own delta to test worst-case chunk boundaries!
        let mut stripper = InlineAffectStripper::new(AffectMode::Intimate);
        let mut streamed = String::new();
        for ch in full.chars() {
            streamed.push_str(&stripper.push(&ch.to_string()));
        }
        let (tail, ev) = stripper.finish();
        streamed.push_str(&tail);

        assert_eq!(
            streamed,
            "Math ⟦x + y⟧ and earlier ⟦AD:m=warm⟧ in prose, then final. "
        );
        assert_eq!(
            ev,
            Some(AffectEvent {
                mood: Some(AffectEventMood::Mood(AffectMood::Teasing)),
                focus: Some(DesireFocus::Closeness),
                afterglow: None,
            })
        );

        // Disabled mode never buffers or strips
        let mut disabled = InlineAffectStripper::new(AffectMode::Disabled);
        assert_eq!(disabled.push("Hi ⟦AD:m=warm⟧"), "Hi ⟦AD:m=warm⟧");
        assert_eq!(disabled.finish(), (String::new(), None));
    }
}
