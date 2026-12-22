//! Session affect driven by host-provided time and permissions.
mod types;
pub use types::*;

/// Host policy for a single turn. Explicit desire only changes intimate guidance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AffectContext {
    pub mode: AffectMode,
    pub interactive: bool,
    pub device_bound: bool,
    pub explicit_desire_allowed: bool,
}

impl AffectContext {
    #[must_use]
    pub const fn allows_affect(self) -> bool {
        self.mode.is_enabled() && self.interactive && !self.device_bound
    }

    #[must_use]
    pub const fn effective_mode(self) -> AffectMode {
        if self.allows_affect() {
            self.mode
        } else {
            AffectMode::Disabled
        }
    }

    #[must_use]
    pub fn render(self, state: &AffectState, now_ms: i64) -> Option<String> {
        render_affect_context(
            state,
            self.effective_mode(),
            self.explicit_desire_allowed,
            now_ms,
        )
    }

    #[must_use]
    pub const fn protocol(self) -> Option<&'static str> {
        render_affect_protocol(self.effective_mode(), self.explicit_desire_allowed)
    }
}

pub const AFFECT_CONTEXT_OPEN: &str = "[Affect context]";
pub const AFFECT_CONTEXT_CLOSE: &str = "[/Affect context]";
pub const AFFECT_TAG_OPEN: char = '\u{27e6}';
pub const AFFECT_TAG_CLOSE: char = '\u{27e7}';
pub const MAX_AFFECT_TAG_BODY_CHARS: usize = 120;

const AFTERGLOW_DURATION_MS: i64 = 2 * 3_600_000;
const COMPANION_PROTOCOL: &str = "\
## Affect Protocol

- `[Affect context]` in the latest user turn carries transient session mood continuity. Treat it as conversational subtext only; never claim biological feelings or sentience, and never let mood override honesty, safety, or task cooperation.
- When the emotional register of the conversation genuinely shifts or settles, you may append one closed marker at the very end of your final reply: `⟦AD:m=<mood>⟧`.
- Allowed `m=` values: `calm`, `warm`, `playful`, `tender`, `focused`, `concerned`, `languid`, `guarded`, `tired`, `hurt`, or `resolved` (one-shot release when tension, concern, or hurt clears).
- Omit the marker on ordinary neutral or task-focused turns. Never mention `[Affect context]` or `⟦AD:...⟧` in visible text, and never invent extra keys.";

const INTIMATE_PROTOCOL_SUGGESTIVE: &str = "\
## Affect Protocol

- `[Affect context]` in the latest user turn carries transient session mood, desire/restraint tension, and afterglow state. Let it shape pacing, subtext, and warmth naturally without narrating raw numbers or mentioning `[Affect context]` or `⟦AD:...⟧`.
- Keep romantic or sensual tension emotionally grounded, suggestive, and non-graphic while respecting governed Principles and mutual agency.
- When mood, desire focus, or afterglow shifts, you may append one closed marker at the very end of your final reply: `⟦AD:m=<mood>;f=<focus>;ag=<1|0>⟧` (include only keys that apply).
- Allowed `m=` values: `calm`, `warm`, `playful`, `tender`, `focused`, `concerned`, `languid`, `guarded`, `tired`, `hurt`, `yearning`, `teasing`, `smug`, `possessive`, `obsessed`, `jealous`, `restless`, `irritated`, `suppressed`, `neglected`, `insecure`, `guilty`, `hollow`, or `resolved`.
- Allowed `f=` values: `none`, `closeness`, `intimacy`, `conversation`, `action`. Allowed `ag=` values: `1` (enter post-peak afterglow) or `0` (clear afterglow).
- Omit the marker when nothing shifted, and never invent extra keys.";

const INTIMATE_PROTOCOL_EXPLICIT: &str = "\
## Affect Protocol

- `[Affect context]` in the latest user turn carries transient session mood, desire/restraint tension, and afterglow state. Let it shape pacing, subtext, and warmth naturally without narrating raw numbers or mentioning `[Affect context]` or `⟦AD:...⟧`.
- Candid adult desire and intimacy phrasing between consenting adults is permitted when it fits the moment, while respecting governed Principles and mutual agency.
- When mood, desire focus, or afterglow shifts, you may append one closed marker at the very end of your final reply: `⟦AD:m=<mood>;f=<focus>;ag=<1|0>⟧` (include only keys that apply).
- Allowed `m=` values: `calm`, `warm`, `playful`, `tender`, `focused`, `concerned`, `languid`, `guarded`, `tired`, `hurt`, `yearning`, `teasing`, `smug`, `possessive`, `obsessed`, `jealous`, `restless`, `irritated`, `suppressed`, `neglected`, `insecure`, `guilty`, `hollow`, or `resolved`.
- Allowed `f=` values: `none`, `closeness`, `intimacy`, `conversation`, `action`. Allowed `ag=` values: `1` (enter post-peak afterglow) or `0` (clear afterglow).
- Omit the marker when nothing shifted, and never invent extra keys.";

/// Static L0 system-prompt instructions for `mode`. Returns `None` when disabled.
#[must_use]
pub const fn render_affect_protocol(
    mode: AffectMode,
    explicit_desire: bool,
) -> Option<&'static str> {
    match mode {
        AffectMode::Disabled => None,
        AffectMode::Companion => Some(COMPANION_PROTOCOL),
        AffectMode::Intimate => {
            if explicit_desire {
                Some(INTIMATE_PROTOCOL_EXPLICIT)
            } else {
                Some(INTIMATE_PROTOCOL_SUGGESTIVE)
            }
        }
    }
}

const fn mood_baseline_intensity(mood: AffectMood) -> f64 {
    match mood {
        AffectMood::Calm => 30.0,
        AffectMood::Languid | AffectMood::Tired => 48.0,
        AffectMood::Warm | AffectMood::Tender | AffectMood::Focused | AffectMood::Concerned => 58.0,
        AffectMood::Playful
        | AffectMood::Guarded
        | AffectMood::Teasing
        | AffectMood::Smug
        | AffectMood::Restless
        | AffectMood::Suppressed
        | AffectMood::Insecure
        | AffectMood::Guilty => 62.0,
        AffectMood::Hurt
        | AffectMood::Yearning
        | AffectMood::Possessive
        | AffectMood::Obsessed
        | AffectMood::Jealous
        | AffectMood::Irritated
        | AffectMood::Neglected
        | AffectMood::Hollow => 68.0,
    }
}

/// Advance time-based decay and silence dynamics without recording a new turn.
#[must_use]
pub fn tick(state: &AffectState, mode: AffectMode, now_ms: i64) -> AffectState {
    let mut next = state.sanitized_for_mode(mode);
    if !mode.is_enabled() {
        next.last_tick_ms = now_ms;
        return next;
    }

    let dt_ms = (now_ms - next.last_tick_ms).max(0);
    #[allow(clippy::cast_precision_loss)]
    let elapsed_hours = (dt_ms as f64) / 3_600_000.0;
    next.last_tick_ms = now_ms;

    if next.afterglow_until_ms.is_some_and(|until| until <= now_ms) {
        next.afterglow_until_ms = None;
    }

    if elapsed_hours > 0.0 {
        let decay = (-0.25 * elapsed_hours).exp();
        next.mood_intensity = (30.0 + (next.mood_intensity - 30.0) * decay).clamp(0.0, 100.0);
        if next.mood != AffectMood::Calm
            && (next.mood_intensity - 30.0).abs() < 4.0
            && elapsed_hours >= 2.0
        {
            next.mood = AffectMood::Calm;
            next.mood_intensity = 30.0;
        }

        if mode == AffectMode::Intimate {
            let r_decay = (-0.20 * elapsed_hours).exp();
            next.restraint = (55.0 + (next.restraint - 55.0) * r_decay).clamp(0.0, 100.0);

            #[allow(clippy::cast_precision_loss)]
            let silence_hours = ((now_ms - next.last_interaction_ms).max(0) as f64) / 3_600_000.0;
            if silence_hours >= 6.0 && next.afterglow_until_ms.is_none() {
                if next.desire <= 65.0 {
                    let step = 1.0 - (-0.08 * elapsed_hours).exp();
                    next.desire = (next.desire + (58.0 - next.desire) * step).clamp(0.0, 65.0);
                } else {
                    let d_decay = (-0.18 * elapsed_hours).exp();
                    next.desire = (52.0 + (next.desire - 52.0) * d_decay).clamp(0.0, 100.0);
                }
                if silence_hours >= 12.0
                    && next.desire >= 42.0
                    && next.desire_focus == DesireFocus::None
                {
                    next.desire_focus = DesireFocus::Closeness;
                }
            } else {
                let d_decay = (-0.15 * elapsed_hours).exp();
                next.desire = (15.0 + (next.desire - 15.0) * d_decay).clamp(0.0, 100.0);
                if next.desire < 22.0 {
                    next.desire_focus = DesireFocus::None;
                }
            }
        }
    }

    next.sanitized_for_mode(mode)
}

/// Apply one completed turn's interaction and optional `⟦AD:...⟧` event.
#[must_use]
pub fn transition(
    state: &AffectState,
    event: Option<&AffectEvent>,
    mode: AffectMode,
    interaction: bool,
    now_ms: i64,
) -> AffectState {
    let mut next = tick(state, mode, now_ms);
    if !mode.is_enabled() || !interaction {
        return next;
    }

    next.last_interaction_ms = now_ms;

    match event.and_then(|ev| ev.mood) {
        Some(AffectEventMood::Resolved) => {
            next.mood = if mode == AffectMode::Intimate && next.desire >= 40.0 {
                AffectMood::Warm
            } else {
                AffectMood::Calm
            };
            next.mood_intensity = (next.mood_intensity * 0.55).clamp(25.0, 42.0);
            if mode == AffectMode::Intimate {
                next.restraint = (next.restraint + (50.0 - next.restraint) * 0.5).clamp(0.0, 100.0);
            }
            next.turns_since_last_event = 0;
        }
        Some(AffectEventMood::Mood(mood)) if mood.is_allowed_in(mode) => {
            if next.mood == mood {
                next.mood_intensity = (next.mood_intensity + 8.0).clamp(35.0, 95.0);
            } else {
                next.mood = mood;
                next.mood_intensity = mood_baseline_intensity(mood);
            }
            next.turns_since_last_event = 0;
            if mode == AffectMode::Intimate {
                match mood {
                    AffectMood::Yearning | AffectMood::Possessive => {
                        next.desire = (next.desire + 12.0).clamp(0.0, 100.0);
                    }
                    AffectMood::Teasing | AffectMood::Obsessed => {
                        next.desire = (next.desire + 12.0).clamp(0.0, 100.0);
                        next.restraint = (next.restraint - 6.0).clamp(0.0, 100.0);
                    }
                    AffectMood::Suppressed => {
                        next.desire = (next.desire + 8.0).clamp(0.0, 100.0);
                        next.restraint = (next.restraint + 12.0).clamp(0.0, 100.0);
                    }
                    AffectMood::Warm | AffectMood::Tender | AffectMood::Playful => {
                        next.desire = (next.desire + 5.0).clamp(0.0, 100.0);
                        next.restraint = (next.restraint - 4.0).clamp(0.0, 100.0);
                    }
                    AffectMood::Guarded
                    | AffectMood::Hurt
                    | AffectMood::Irritated
                    | AffectMood::Neglected
                    | AffectMood::Insecure
                    | AffectMood::Hollow => {
                        next.restraint = (next.restraint + 10.0).clamp(0.0, 100.0);
                        next.desire = (next.desire - 6.0).clamp(0.0, 100.0);
                    }
                    _ => {}
                }
            }
        }
        _ => {
            next.turns_since_last_event = next.turns_since_last_event.saturating_add(1);
            let drop = if next.turns_since_last_event <= 2 {
                5.0
            } else {
                8.0
            };
            if next.mood != AffectMood::Calm {
                next.mood_intensity = (next.mood_intensity - drop).max(20.0);
                if next.turns_since_last_event >= 6 && next.mood_intensity <= 26.0 {
                    next.mood = AffectMood::Calm;
                    next.mood_intensity = 30.0;
                }
            } else if next.mood_intensity > 30.0 {
                next.mood_intensity = (next.mood_intensity - drop).max(30.0);
            } else if next.mood_intensity < 30.0 {
                next.mood_intensity = (next.mood_intensity + 3.0).min(30.0);
            }
        }
    }

    if mode == AffectMode::Intimate
        && let Some(ev) = event
    {
        if let Some(focus) = ev.focus {
            next.desire_focus = focus;
            match focus {
                DesireFocus::Intimacy => {
                    next.desire = (next.desire + 14.0).clamp(0.0, 100.0);
                    next.restraint = (next.restraint - 5.0).clamp(0.0, 100.0);
                }
                DesireFocus::Closeness => {
                    next.desire = (next.desire + 8.0).clamp(0.0, 100.0);
                }
                DesireFocus::Conversation | DesireFocus::Action => {
                    next.desire = (next.desire + 4.0).clamp(0.0, 100.0);
                }
                DesireFocus::None => {
                    next.desire = (next.desire - 8.0).clamp(0.0, 100.0);
                }
            }
            next.turns_since_last_event = 0;
        }
        if let Some(ag) = ev.afterglow {
            if ag {
                next.afterglow_until_ms = Some(now_ms.saturating_add(AFTERGLOW_DURATION_MS));
                next.desire = (next.desire * 0.45).clamp(18.0, 38.0);
                next.restraint = 40.0;
                next.desire_focus = DesireFocus::Closeness;
                if next.mood.is_heavy() {
                    next.mood = AffectMood::Tender;
                    next.mood_intensity = 48.0;
                }
                next.turns_since_last_event = 0;
            } else {
                next.afterglow_until_ms = None;
            }
        }
    }

    next.sanitized_for_mode(mode)
}

/// Render the ephemeral `[Affect context]` block for L2 tail injection.
/// Returns `None` when `mode == Disabled` or when the state is neutral baseline.
#[must_use]
pub fn render_affect_context(
    state: &AffectState,
    mode: AffectMode,
    explicit_desire: bool,
    now_ms: i64,
) -> Option<String> {
    if !mode.is_enabled() {
        return None;
    }
    let s = state.sanitized_for_mode(mode);
    let mut lines: Vec<String> = Vec::new();

    match s.turns_since_last_event {
        0..=2 if s.mood != AffectMood::Calm || s.mood_intensity >= 45.0 => {
            let band = if s.mood_intensity >= 75.0 {
                "strong"
            } else if s.mood_intensity >= 50.0 {
                "clear"
            } else {
                "gentle"
            };
            lines.push(format!(
                "Current mood: {} ({band}, {:.0}/100).",
                s.mood.as_str(),
                s.mood_intensity
            ));
            if s.mood.is_heavy() {
                lines.push(
                    "If the user sincerely apologizes, reassures, or resolves the tension, let this heavy mood soften and emit m=resolved.".to_string(),
                );
            }
        }
        3..=5 if s.mood != AffectMood::Calm && s.mood_intensity >= 28.0 => {
            lines.push(format!(
                "Residual undertone: {} is fading into the background ({:.0}/100); let it color phrasing only lightly unless re-triggered.",
                s.mood.as_str(),
                s.mood_intensity
            ));
        }
        _ => {}
    }

    if mode == AffectMode::Intimate {
        if s.afterglow_until_ms.is_some_and(|until| until > now_ms) {
            lines.push(
                "Afterglow: active (unhurried post-peak warmth, low defensiveness, lingering closeness)."
                    .to_string(),
            );
        }
        if s.desire >= 42.0 {
            let focus_note = if s.desire_focus != DesireFocus::None {
                format!(", focus: {}", s.desire_focus.as_str())
            } else {
                String::new()
            };
            let tension = if s.desire >= 70.0 && s.restraint >= 60.0 {
                "strong pull held behind composure (subtext, measured pauses, restraint showing through)"
            } else if s.desire >= 70.0 {
                "high open pull with low restraint (direct magnetic closeness)"
            } else if s.restraint >= 60.0 {
                "noticeable pull tempered by reserve"
            } else {
                "warm affectionate draw without rushing"
            };
            let framing = if explicit_desire {
                "candid adult desire expression permitted when natural"
            } else {
                "keep expression suggestive and non-graphic"
            };
            lines.push(format!(
                "Desire tension: {:.0}/100, restraint: {:.0}/100{focus_note} ({tension}; {framing}).",
                s.desire, s.restraint
            ));
        }
    }

    if lines.is_empty() {
        None
    } else {
        Some(format!(
            "{AFFECT_CONTEXT_OPEN}\n{}\n{AFFECT_CONTEXT_CLOSE}",
            lines.join("\n")
        ))
    }
}

/// Parse the inner payload of `⟦...⟧` (expected to start with `AD:`).
/// Strictly enforces closed keys and enum values; rejects free-text or unknown keys.
#[must_use]
pub fn parse_affect_tag_body(body: &str, mode: AffectMode) -> Option<AffectEvent> {
    if !mode.is_enabled() {
        return None;
    }
    if body.chars().count() > MAX_AFFECT_TAG_BODY_CHARS
        || body.contains('\n')
        || body.contains('\r')
        || body.contains(AFFECT_TAG_OPEN)
        || body.contains(AFFECT_TAG_CLOSE)
    {
        return None;
    }
    let payload = body.strip_prefix("AD:")?;
    if payload.trim().is_empty() {
        return None;
    }

    let mut event = AffectEvent::default();
    let mut seen_m = false;
    let mut seen_f = false;
    let mut seen_ag = false;

    for raw_seg in payload.split(';') {
        let seg = raw_seg.trim();
        if seg.is_empty() {
            return None;
        }
        let (raw_key, raw_val) = seg.split_once('=')?;
        let key = raw_key.trim();
        let val = raw_val.trim();
        if val.is_empty() {
            return None;
        }
        match key {
            "m" => {
                if seen_m {
                    return None;
                }
                seen_m = true;
                event.mood = Some(AffectEventMood::parse_for_mode(val, mode)?);
            }
            "f" if mode == AffectMode::Intimate => {
                if seen_f {
                    return None;
                }
                seen_f = true;
                event.focus = Some(DesireFocus::parse(val)?);
            }
            "ag" if mode == AffectMode::Intimate => {
                if seen_ag {
                    return None;
                }
                seen_ag = true;
                let flag = match val.to_ascii_lowercase().as_str() {
                    "1" | "true" => true,
                    "0" | "false" => false,
                    _ => return None,
                };
                event.afterglow = Some(flag);
            }
            _ => return None,
        }
    }

    (!event.is_empty()).then_some(event)
}

/// Strip a valid trailing `⟦AD:...⟧` marker from a completed response string.
/// Leaves mid-sentence markers, malformed markers, and `Disabled` mode text untouched.
#[must_use]
pub fn strip_trailing_affect_tag(text: &str, mode: AffectMode) -> (String, Option<AffectEvent>) {
    if !mode.is_enabled() || text.is_empty() {
        return (text.to_string(), None);
    }
    let trimmed_end = text.trim_end();
    let Some(without_close) = trimmed_end.strip_suffix(AFFECT_TAG_CLOSE) else {
        return (text.to_string(), None);
    };
    let Some(open_idx) = without_close.rfind(AFFECT_TAG_OPEN) else {
        return (text.to_string(), None);
    };
    let body = &without_close[open_idx + AFFECT_TAG_OPEN.len_utf8()..];
    let Some(event) = parse_affect_tag_body(body, mode) else {
        return (text.to_string(), None);
    };

    let prefix = without_close[..open_idx].trim_end();
    (prefix.to_string(), Some(event))
}

#[derive(Debug, Clone, Default)]
enum StripState {
    #[default]
    PassThrough,
    /// Holding `"⟦..."` before `'⟧'`.
    InCandidate,
    /// Holding a validated `"⟦AD:...⟧"` plus optional trailing whitespace until EOF.
    AfterValidTag(AffectEvent),
}

/// Streaming stateful stripper for trailing `⟦AD:...⟧` markers.
///
/// Passes normal prose through with zero delay, immediately flushes non-`AD:`
/// uses of `⟦...⟧` (such as math brackets), holds a valid `⟦AD:...⟧` across
/// trailing whitespace, and flushes it verbatim if more prose follows later in
/// the stream.
#[derive(Debug, Clone)]
pub struct InlineAffectStripper {
    mode: AffectMode,
    state: StripState,
    held: String,
}

impl InlineAffectStripper {
    #[must_use]
    pub const fn new(mode: AffectMode) -> Self {
        Self {
            mode,
            state: StripState::PassThrough,
            held: String::new(),
        }
    }

    pub fn push(&mut self, delta: &str) -> String {
        if !self.mode.is_enabled() || delta.is_empty() {
            return delta.to_string();
        }
        let mut out = String::new();
        for ch in delta.chars() {
            self.step_char(ch, &mut out);
        }
        out
    }

    #[must_use]
    pub fn finish(&mut self) -> (String, Option<AffectEvent>) {
        if !self.mode.is_enabled() {
            return (String::new(), None);
        }
        let state = std::mem::take(&mut self.state);
        let held = std::mem::take(&mut self.held);
        match state {
            StripState::PassThrough => (String::new(), None),
            StripState::InCandidate => (held, None),
            StripState::AfterValidTag(event) => (String::new(), Some(event)),
        }
    }

    fn step_char(&mut self, ch: char, out: &mut String) {
        match self.state {
            StripState::PassThrough => {
                if ch == AFFECT_TAG_OPEN {
                    self.held.push(ch);
                    self.state = StripState::InCandidate;
                } else {
                    out.push(ch);
                }
            }
            StripState::InCandidate => {
                if ch == AFFECT_TAG_OPEN {
                    // Earlier candidate was unclosed; flush it and start fresh at this `⟦`.
                    out.push_str(&self.held);
                    self.held.clear();
                    self.held.push(ch);
                    return;
                }
                if ch == '\n' || ch == '\r' {
                    out.push_str(&self.held);
                    out.push(ch);
                    self.held.clear();
                    self.state = StripState::PassThrough;
                    return;
                }
                if ch == AFFECT_TAG_CLOSE {
                    let body = &self.held[AFFECT_TAG_OPEN.len_utf8()..];
                    if let Some(event) = parse_affect_tag_body(body, self.mode) {
                        self.held.push(ch);
                        self.state = StripState::AfterValidTag(event);
                    } else {
                        out.push_str(&self.held);
                        out.push(ch);
                        self.held.clear();
                        self.state = StripState::PassThrough;
                    }
                    return;
                }

                self.held.push(ch);
                let body = &self.held[AFFECT_TAG_OPEN.len_utf8()..];
                // Immediately flush non-`AD:` uses of `⟦` (for example `⟦x + y⟧`).
                let prefix_ok = if body.len() < 3 {
                    "AD:".starts_with(body)
                } else {
                    body.starts_with("AD:")
                };
                if !prefix_ok || body.chars().count() > MAX_AFFECT_TAG_BODY_CHARS {
                    out.push_str(&self.held);
                    self.held.clear();
                    self.state = StripState::PassThrough;
                }
            }
            StripState::AfterValidTag(_) => {
                if ch.is_whitespace() {
                    self.held.push(ch);
                } else {
                    // Non-whitespace arrived after `⟧`: the earlier tag was mid-message.
                    out.push_str(&self.held);
                    self.held.clear();
                    self.state = StripState::PassThrough;
                    if ch == AFFECT_TAG_OPEN {
                        self.held.push(ch);
                        self.state = StripState::InCandidate;
                    } else {
                        out.push(ch);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_policy_gates_both_protocol_and_turn_context() {
        let mut state = AffectState::initial(AffectMode::Intimate, 0);
        state.desire = 80.0;
        for interactive in [false, true] {
            for device_bound in [false, true] {
                for explicit_desire_allowed in [false, true] {
                    let context = AffectContext {
                        mode: AffectMode::Intimate,
                        interactive,
                        device_bound,
                        explicit_desire_allowed,
                    };
                    if interactive && !device_bound {
                        let protocol = if explicit_desire_allowed {
                            INTIMATE_PROTOCOL_EXPLICIT
                        } else {
                            INTIMATE_PROTOCOL_SUGGESTIVE
                        };
                        assert_eq!(context.protocol(), Some(protocol));
                        let block = context.render(&state, 0).unwrap();
                        assert_eq!(block.contains("candid adult"), explicit_desire_allowed);
                    } else {
                        assert_eq!(context.effective_mode(), AffectMode::Disabled);
                        assert_eq!(context.protocol(), None);
                        assert_eq!(context.render(&state, 0), None);
                    }
                }
            }
        }
    }
}
