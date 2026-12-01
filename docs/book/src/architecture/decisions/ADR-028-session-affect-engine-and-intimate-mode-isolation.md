---
id: ADR-028
title: Session affect engine and intimate companion isolation
date: 2026-12-01
status: accepted
relates-to:
  - ADR-011
  - ADR-012
  - ADR-014
  - ADR-015
  - ADR-016
  - ADR-018
  - ADR-023
  - ADR-025
  - ADR-027
  - crates/reiclaw-api/src/affect.rs
  - crates/reiclaw-config/src/affect.rs
  - crates/reiclaw-config/src/persona.rs
  - crates/reiclaw-infra/src/session_sqlite/affect.rs
  - crates/reiclaw-memory/src/companion/reflection.rs
  - crates/reiclaw-runtime/src/agent/affect.rs
  - crates/reiclaw-runtime/src/agent/persona_projection.rs
  - crates/reiclaw-runtime/src/agent/sleep_compactor/admission.rs
  - crates/reiclaw-runtime/src/agent/soul_reflection.rs
  - crates/reiclaw-runtime/src/agent/turn_context.rs
  - crates/reiclaw-runtime/src/tools/scoped.rs
  - crates/reiclaw-gateway/src/lib.rs
  - crates/reiclaw-gateway/src/reminder_notifications.rs
  - crates/reiclaw-gateway/src/ws.rs
  - crates/reiclaw-gateway/src/ws/device.rs
  - crates/reiclaw-gateway/src/ws/voice_projection.rs
---

# ADR-028: Session Affect Engine and Intimate Companion Isolation

## Status

Accepted by the owner for bounded delivery in issue `#825` under execution index `#374` and Soul/Character tracker `#380`.

Relationships with existing decisions:

- **Preserves [ADR-014](./ADR-014-reviewed-agentsoul-projection.md), [ADR-015](./ADR-015-one-governed-soul.md), [ADR-016](./ADR-016-growth-proposed-by-agent-approved-by-owner.md), and [ADR-018](./ADR-018-soul-character-model.md):** `Soul` (`soul.db`) remains the sole authority for durable character traits (`Identity`, `Principles`, `Tone` five dials plus owner exemplars, and `Story`). Transient session affect never writes to `soul.db` or `user_model.db` and never overrides `Principles` or the `challenge` floor.
- **Extends [ADR-011](./ADR-011-multi-agent-runtime-boundaries.md), [ADR-023](./ADR-023-realtime-voice-carrier-with-body-delegation.md), [ADR-025](./ADR-025-long-context-sleep-memory-and-delegation-continuity.md), and [ADR-027](./ADR-027-owner-workflow-closure-and-scoped-services.md):** per-agent affect modes reuse existing session and agent isolation boundaries, keep `session_affect` inside `sessions.db` under `SqliteSessionBackend`, and enforce explicit surface, tool/delegation, sleep-memory, and reflection isolation when an agent opts into `intimate` companionship.

## Context and provenance

ReiClaw's primary job is a personal controller (`#388`): a reliable agent with durable identity and memory that acts for the owner. `ADR-018` deliberately kept `Soul` focused on stable character traits (`Identity`, `Principles`, `Tone`, `Story`), while tracker `#380` deferred per-conversation mood/affect continuity so short-lived emotional state would never mutate append-only `soul_revisions` or weaken controller honesty floors.

At the same time, owners may configure dedicated companion or adult-companion (`18+`) agents alongside controller agents. Evaluating the MIT-licensed reference [`suki052/unspoken-heart/affect-desire-engine`](https://github.com/suki052/unspoken-heart/tree/main/affect-desire-engine) (inspected at commit `f43d100fc21eb47d97fddfd5302d5057ee530e7d`) identified three mechanisms worth reimplementing cleanly in Rust:

1. **Zero-extra-call trailing state marker:** a compact trailing protocol tag (`⟦AD:...⟧`) emitted only when state meaningfully shifts and stripped from user-visible streaming and persisted replies, avoiding a second classifier model call per turn.
2. **Server-owned time decay and 3-stage turn ebb:** deterministic floating-point decay over elapsed wall-clock hours combined with an interactive turn counter (`turns_since_last_event`) that steps lingering emotion down across three windows (`0..=2` fresh, `3..=5` ebbing, `>=6` silent) so stale emotions do not stick forever when the model stops emitting tags.
3. **Cache-preserving tail injection:** placing dynamic per-turn `[Affect context]` at the tail of the provider-bound `user` message rather than inside the `L0` system prompt, preserving prefix cache hits on `Identity`, `Principles`, `Tone`, `Story`, and tool schemas.

However, four properties of `affect-desire-engine` conflict with ReiClaw's security and governance boundaries and are rejected:

1. **Free-text model self-writes (`w=` want, `o=` openLoop):** letting a turn output write arbitrary prose into future prompt injections creates an unreviewed indirect prompt-injection persistence channel (for example when summarizing untrusted web pages or messages) and duplicates `ADR-025` `session_checkpoints` and `Episode` summaries.
2. **Hardcoded romantic/possessive vocabulary:** moods such as `possessive`, `obsessed`, or `jealous` and `desire`/`restraint`/`afterglow` drives do not belong in a personal controller or platonic companion.
3. **Hostile/uncooperative mood directives:** companion moods must never instruct a task-capable agent to refuse authorized owner work or fabricate sentient grievances.
4. **Unbounded cross-surface and cross-memory bleed:** an adult `intimate` persona must not speak over shared room speakers, trigger external shell/delegation/messaging side effects from roleplay context, or leak intimate roleplay transcripts into `DailyDigest` sleep compaction and weekly `Soul` dial proposals.

## Decision

### 1. Trait vs. state boundary

| Concern | Owner | Store | Lifetime | Mutability |
| --- | --- | --- | --- | --- |
| Character traits (`Identity`, `Principles`, `Tone`, `Story`) | `SoulProfileStore` | `soul.db` | Durable across sessions | Owner-authored or owner-approved proposals (`ADR-016`, `ADR-018`) |
| Conversational affect (`mood`, `mood_intensity`, `desire`, `restraint`, `desire_focus`, `afterglow`) | `SqliteSessionBackend` | `sessions.db` (`session_affect`) | Session-scoped per `(session_key, agent_alias)` | Deterministic pure-function transitions from closed-enum trailing markers and elapsed time |

Affect state is presentation coloring below `Principles`, owner turn instructions, and `Tone` (`ADR-018` §2). It never grants permissions, alters factual honesty, or lowers the `challenge` dial floor.

### 2. Per-agent affect modes (`disabled`, `companion`, `intimate`)

Each `[agents.<alias>]` entry configures:

- `affect_mode`: `"disabled"` (default), `"companion"`, or `"intimate"`.
- `affect_explicit_desire`: `bool` (default `false`), valid only when `affect_mode = "intimate"`. `Config::validate()` rejects `affect_explicit_desire = true` under `"disabled"` or `"companion"`.

Mode semantics:

- **`disabled` (default):** zero prompt additions, zero output buffering, zero `sessions.db` reads or writes, and byte-identical `PersonaKnobs::to_prompt_section()` output (`persona_tone_golden.txt`).
- **`companion`:** enables a closed 10-mood conversational palette (`calm`, `warm`, `playful`, `tender`, `focused`, `concerned`, `languid`, `guarded`, `tired`, `hurt`) plus one-shot `resolved` relief. Desire, restraint, `desire_focus`, and `afterglow` remain fixed at inactive zero baselines and are never rendered. Default anti-intimacy `warmth` wording and full controller honesty/cooperation floors remain active.
- **`intimate`:** enables the extended 23-mood adult-companion palette (adding `yearning`, `teasing`, `smug`, `possessive`, `obsessed`, `jealous`, `restless`, `irritated`, `suppressed`, `neglected`, `insecure`, `guilty`, `hollow`), bounded `desire` (`0..=100`), `restraint` (`0..=100`), closed `desire_focus` (`none`, `closeness`, `intimacy`, `conversation`, `action`), and timed 2-hour `afterglow` (`afterglow_until_ms`). When `affect_explicit_desire = false`, high desire renders restrained closeness/tension cues; when `true`, owner-opted explicit desire phrasing is permitted within provider and safety policy.

### 3. Closed-enum trailing marker (`⟦AD:...⟧`) and streaming stripping

When `affect_mode` is `"companion"` or `"intimate"`, the cacheable `persona_projection` appends a static `## Affect Protocol` section after `## Our story so far` (outside the `ADR-018` `Soul` layer byte caps so `Identity`, `Principles`, `Tone`, and `Story` budgets are never reduced). `turn_context::soul_revision_stamp` encodes `(affect_mode, affect_explicit_desire)` in its low two bits alongside `user_md_retired` so live config reloads re-project `## Tone` and `## Affect Protocol` on the next turn without writing to `soul.db`.

Marker rules:

- Allowed keys are closed enums/booleans only:
  - `m=<mood|resolved>` (validated against `AffectMood::is_allowed_in(mode)`)
  - `f=<none|closeness|intimacy|conversation|action>` (accepted only in `intimate` mode)
  - `ag=<1|0>` (accepted only in `intimate` mode)
- Free-text keys (`w=`, `o=`, or any unknown key), duplicate keys, out-of-mode moods, or marker bodies exceeding 120 characters are rejected; unknown keys invalidate the marker rather than storing arbitrary strings.
- `InlineAffectStripper` buffers a trailing `⟦` candidate (up to 120 body characters, safe across arbitrary UTF-8 byte/chunk boundaries) during provider stream consumption so neither `/ws/chat` chunk deltas nor persisted assistant history ever expose a valid trailing `⟦AD:...⟧` marker. Mid-sentence `⟦...⟧` text, quoted example tags followed by closing punctuation, or unclosed brackets flush verbatim without data loss.
- Each settled `AffectState` derives a deterministic `AffectVisualHint { brightness: i8, energy: u8 }` (`-2..=2`, `0..=2`) from server-validated state for optional avatar/client rendering (`ADR-019`) without trusting raw model prose.

### 4. Pure-function decay, 3-stage turn ebb, and wake invariance

All numeric math lives in pure Rust functions (`tick` and `transition` in `crates/reiclaw-runtime/src/agent/affect.rs`) clamped to `0.0..=100.0`:

1. **Hourly baseline decay (`tick`):** elapsed wall-clock hours between `last_tick_ms` and `now_ms` decay `mood_intensity` toward `30.0` (resetting low-intensity moods back to `calm` after 2+ hours), relax `restraint` toward `55.0`, and in `intimate` mode either decay `desire` toward `15.0` or gently build yearning after 6+ hours of silence (up to `65.0`, shifting `None` focus to `closeness` after 12+ hours). Expired `afterglow_until_ms <= now_ms` clears automatically.
2. **Three-stage interactive turn ebb (`transition`):**
   - Emit `m=resolved`: immediate relief step toward `calm`/`warm` with lowered intensity and reset `turns_since_last_event = 0`.
   - Emit `m=<mood>` (or `f=` / `ag=1` in `intimate` mode): updates mood/focus/afterglow, adjusts `desire`/`restraint` in `intimate` mode (`ag=1` sets a 2-hour `afterglow_until_ms`), and resets `turns_since_last_event = 0`.
   - Omit affect updates on an interactive turn: increments `turns_since_last_event` and steps `mood_intensity` down (`-5.0` per turn for `turns_since_last_event <= 2`; `-8.0` once `turns_since_last_event >= 3`, settling non-`calm` moods back to `calm` once `turns_since_last_event >= 6` and `mood_intensity <= 26.0`). Prompt rendering uses three windows: `0..=2` renders active mood guidance, `3..=5` renders fading residual undertone, and `>=6` omits the mood line.
3. **Background wake invariance:** non-interactive turns (`TurnOrigin::Cron`, `TurnOrigin::Daemon`, `TurnOrigin::SubTurn`) and `device_bound` runs never inject `[Affect context]`, never strip or apply `⟦AD:...⟧` updates, and never increment `turns_since_last_event`.

### 5. Cache-preserving ephemeral L2 tail injection

On eligible interactive turns (`TurnOrigin::Interactive | Channel | AgentDirect`, `affect_mode != Disabled`, non-device-bound, with an active session key):

1. `SessionBackend::load_session_affect` loads `(session_key, agent_alias)` from `session_affect` in `sessions.db` (or initializes a default `calm` snapshot) and runs `tick(now_ms)`.
2. After `prepare_messages_for_iteration` constructs the provider-bound message vector, `[Affect context]\n...\n[/Affect context]` is appended **only** to a cloned tail `user` message in the provider request payload when `render_affect_context` returns `Some(...)`.
3. `turn_state.history`, canonical persisted session messages, `side_query` inputs, and the `L0` system prompt remain untouched. Response caching is bypassed when `affect_mode != Disabled` so dynamic affect state cannot serve stale cached replies.
4. Each provider response is stripped once at the `call_provider_with_affect` boundary across streaming, stream-error fallback, and non-streaming calls (including tool-calling iterations), so neither visible narration nor persisted assistant messages ever leak raw trailing `⟦AD:...⟧` markers or double-strip quoted markers. When the final assistant reply settles (`tool_calls.is_empty()`), `transition(...)` computes the next `AffectState` from the latest turn event and `SessionBackend::save_session_affect` (via `turn::save_turn_affect_state`) persists the updated row.

### 6. Session storage and cleanup cascade

`session_affect` lives inside existing `sessions.db` under `SqliteSessionBackend` (`crates/reiclaw-infra/src/session_sqlite/affect.rs`), keyed by `PRIMARY KEY (session_key, agent_alias)` with an index on `agent_alias`. No new SQLite database file is introduced.

Every session and agent lifecycle boundary cascades atomically inside `Immediate` SQLite transactions alongside message, metadata, request-receipt, and checkpoint updates:

- `clear_messages(session_key)` deletes matching `session_affect` rows;
- `delete_session(session_key)` deletes matching `session_affect` rows;
- `cleanup_stale(ttl_hours)` deletes expired sessions' `session_affect` rows and sweeps stale orphan `session_affect` rows (`updated_at < cutoff`) whose `session_key` has no `session_metadata` row;
- `clear_agent_attribution(agent_alias)` and `rename_agent_attribution(from, to)` atomically delete or re-point (`UPDATE OR IGNORE` followed by `DELETE` for colliding keys) `session_affect` rows alongside `session_metadata`, and `count_agent_attribution(agent_alias)` includes `session_affect` residue.

### 7. Tone framing in `intimate` mode

`PersonaKnobs::to_prompt_section()` remains 100% unchanged so `Disabled` and `Companion` agents preserve `persona_tone_golden.txt` byte-for-byte. `PersonaKnobs::to_prompt_section_for_affect(mode)` delegates to `to_prompt_section()` for `Disabled` and `Companion`, and in `Intimate` mode replaces only the anti-intimacy clauses on `warmth` (`medium`, `high`, `xhigh`) with owner-consented intimate-companion warmth guidance while keeping `TONE_SECTION_MAX_BYTES` (`1024`), `challenge` floors, and factual honesty floors intact.

### 8. Four-way `intimate` mode isolation and live-reload containment

Enabling `affect_mode = "intimate"` activates four mandatory fail-closed boundaries, enforced both at construction and across live config reloads on retained sessions (`Agent::sync_live_config_for_turn` refreshes live `Config`, updates `affect_mode`, `affect_explicit_desire`, and `auto_save`, retains only `intimate_safe_tool_names`, rebuilds `known_tool_names_set`, clears `task_owner`, removes `"tasks"`, `"skills"`, and MCP prompt sections, and clears `activated_tools`):

1. **Device and realtime voice carrier refusal:**
   - `Config::validate()` rejects any `gateway.bridges.<name>.device` binding whose `agent` names an `intimate` agent.
   - `ws::device::Binding::allows` returns `false` for `intimate` agents.
   - `ws::voice_projection::validate_alias` rejects `intimate` agents (`403 Forbidden`) so external speech-to-speech carriers (`ADR-023`) never receive intimate persona projections, and `device_persona_projection` never emits `## Affect Protocol`.
2. **External actuation, delegation, and outbound tool/reminder exclusion:**
   - `ScopedToolRegistry::assemble` strips external actuation, outbound web/capture, filesystem mutation, L1/L2 delegation, peer messaging, task/reminder scheduling, outbound notifications, durable memory mutation, deferred MCP discovery, and Soul/UserModel mutation tools (`INTIMATE_DENIED_TOOLS`: `shell`, `http_request`, `web_fetch`, `web_search_tool`, `screenshot`, `file_write`, `file_edit`, `reasoning_subagent`, `tachi_start`, `tachi_status`, `tachi_result`, `tachi_cancel`, `tachi_watch`, `send_message_to_peer`, `sessions_send`, `notify`, `escalate_to_human`, `task_list`, `cron_add`, `cron_list`, `cron_remove`, `cron_update`, `cron_run`, `cron_runs`, `schedule`, `memory_store`, `memory_forget`, `propose_soul_change`, `note_owner_correction`, `tool_search`, `mcp_resources`, `mcp_prompts`), skips skill tool elevation and MCP server attachment, disables `nodes` device actuation, and withholds outbound bridge task-reminder delivery in `reminder_notifications::permits_delivery` when an owning agent is in `Intimate` mode.
3. **Durable auto-save and sleep-time memory compaction exclusion:**
   - `Agent`, `process_message`, `/ws/chat`, and `POST /webhook` disable `auto_save` on `Intimate` turns; `/ws/chat` runs `sync_live_config_for_turn()` before turn setup, withholds `initial_operator_input`, `owner_ingress`, `correction_resolver`, and `delegation_origin_resolver`, and skips `maybe_compact_ws_turn`.
   - `SleepMemoryAdmission::permits_session` and `permits_episode` return `false` when `affect_mode == Intimate` or when `SessionBackend::session_affect_aliases(session_key)` reports any `Intimate` participant on a shared session, keeping intimate transcripts out of `DailyDigest` and `PinnedDigest` promotion pipelines (`ADR-025`). Because `Intimate` `/ws/chat` turns omit `owner_ingress`, those persisted `user` rows remain unattributed and ineligible for automatic owner-memory or reflection harvesting even if the agent is later reconfigured out of `intimate` mode.
4. **Weekly Soul reflection exclusion:**
   - `soul_reflection::tick_agent` returns before `reflection_due` / `StartClock` for `intimate` agents so intimate roleplay sessions never compute drift, write `SoulReflectionReceipt` rows, or propose permanent `Soul` dial or `UserModel` mutations (`ADR-016`, `ADR-018`). `companion::reflection::owner_text` additionally strips `[Affect context]...[/Affect context]` blocks as defense in depth.

## Consequences

### Positive

- Default controller agents (`affect_mode = "disabled"`) pay zero token, latency, or storage cost and retain byte-identical prompt projections.
- Companion and adult-companion agents gain natural emotional continuity, time decay, and streaming-clean state updates without extra LLM calls or indirect prompt-injection channels.
- Switching an agent to `intimate` coordinates vocabulary, Tone warmth framing, surface privacy, tool containment, and memory/reflection isolation as one atomic policy boundary rather than fragile prompt text alone.

### Trade-offs, mode downgrade, and rollback

- Because free-text `w=`/`o=` fields are excluded by design, open conversational threads continue to rely on `ADR-025` `session_checkpoints` and session transcripts rather than affect tags.
- `intimate` agents are intentionally conversational companions rather than external workflow executors; owners keep controller and Tachi delegation tasks on standard (`disabled` or `companion`) agents.
- Reconfiguring an agent from `intimate` to `companion` sanitizes loaded `AffectState` via `sanitized_for_mode` (resetting intimate-only moods to `calm` at `30.0` and zeroing `desire`, `restraint`, `desire_focus`, and `afterglow_until_ms`); switching to `disabled` bypasses `session_affect` reads and writes immediately.
- Reverting the implementation (`git revert`) requires no `soul.db` or `user_model.db` migration. Existing `session_affect` rows in `sessions.db` stay inert and are ignored by older binaries, and historical `Intimate` session messages persisted without `owner_ingress` remain excluded from owner reflection and sleep compaction.
