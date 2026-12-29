---
id: ADR-031
title: ReiClaw as chief of staff, with a desktop companion as the first entry point
date: 2026-12-22
status: accepted
relates-to:
  - ADR-017
  - ADR-023
  - ADR-025
  - ADR-027
  - ADR-029
  - ADR-030
---

# ADR-031: ReiClaw as chief of staff, with a desktop companion as the first entry point

## Status

Accepted by the owner on 2026-12-22. ReiClaw is a chief of staff, it does deep research itself, phone
work waits, and Ani is its first persona. Implementation, installation and live acceptance each
require separate evidence.

This amends:

- [ADR-030](./ADR-030-body-brain-dispatcher-and-node-entry-points.md): the first milestone and slice
  order, and the routing row that sends all research to external agents.
- [ADR-017](./ADR-017-personal-agent-body-edges-and-delegation.md) §3 and
  [ADR-027](./ADR-027-owner-workflow-closure-and-scoped-services.md) §2: the body leads research;
  Tachi still owns any external execution inside it.

[ADR-023](./ADR-023-realtime-voice-carrier-with-body-delegation.md) stays in force without change.
[#388](https://github.com/kckylechen1/ReiClaw/issues/388) remains the direction baseline and
[#374](https://github.com/kckylechen1/ReiClaw/issues/374) the only execution index.

Corrected on 2026-12-22: the first version said that no code reads harness sessions started outside
Tachi. `tachi history` already did. The decision is unchanged, and slice 3 reuses those readers.

Amended by the owner on 2026-12-23 after the first live setup: AniPet asks for approval itself, the
voice entry is labelled as a trial and the body uses the owner's one Tachi daemon.

Amended by the owner on 2026-12-29: AniPet skin packs and Codex pet export may proceed in the AniPet
repository before slices 1–4 pass. They change appearance only and touch no Gateway contract.

## Context

ADR-030 calls the body a brain and dispatcher. "Brain" sets no limit on what belongs in it. A chief
of staff does: it knows the owner, decides who does what, follows the work, prepares the decision and
interrupts only when needed.

Findings on 2026-12-22, from source at `b3942f33de` and local records:

- AniPet, a separate macOS companion, became the surface the owner uses daily. Its text chat with a
  real Gateway passed in isolation with simulated inference. It is not paired with the resident body.
- AniPet's live voice connects directly to the provider. It can read a persona projection when it has
  a voice device credential. It sends no transcript and no work to the body.
- ADR-023 Amendment 1 gives device voice a public tier with no memory and no delegation. ADR-030's
  first milestone, delegating by voice, cannot pass under that tier.
- The L1 Scout reads up to eight designated files within 30 seconds. It cannot search the web or
  outlive the turn, so it cannot carry deep research.
- Tachi's `tachi history` command already searches local Codex, Claude Code, Antigravity and OpenCode
  sessions. It is an owner-run command for one exact workspace at a time and returns conversation
  steps. ReiClaw does not call it, so the body still cannot say how yesterday's Codex work went.
- `/ws/bridge` already delivers queued notices with quiet hours, deduplication and receipts.
  [#63](https://github.com/kckylechen1/ReiClaw/issues/63) lacks a chosen real channel.

## Decision

### 1. The role decides what belongs in ReiClaw

Before adding a capability, ask whether a chief of staff would do it personally.

| Work | Who does it |
| --- | --- |
| Know the owner: memory, decisions, preferences, open commitments | Body |
| Triage, brief a worker, follow up, check the result, report | Body |
| Research: frame the question, judge sources, write the conclusion | Body, with gathering help from Tachi workers |
| Code, builds, deployment and other changes to systems | Tachi-managed workers |
| Independent review | A Tachi-managed worker that did not produce the work |
| Character art, animation, window placement | AniPet |

The body reads and judges. Work that changes a repository or an external system goes out, under the
existing approval rules. Reminders, memory and other direct L0 tools stay in the body.

### 2. The body leads research

Choose the smallest form that answers the question.

| Form | Used for | Mechanism |
| --- | --- | --- |
| Lookup | One fact or a few sources | L0 tools in the current turn |
| Comparison | A bounded set of known files | Existing L1 Scouts |
| Deep research | Many sources, or longer than a turn should hold | One Tachi gathering job, then a body turn |

Deep research runs in four steps:

1. **Brief.** The body writes the question, the decision it serves, options already ruled out, the
   stopping condition and a budget. It asks the owner only for a missing fact that changes the search.
2. **Gather.** One read-only Tachi job collects sources and extracts. The worker may use its own
   subagents inside its grant. The configured Tachi profile enforces read-only access, not the task
   text. The worker receives the redacted brief under ADR-025 §8, never Soul, the User
   Model or raw conversation history.
3. **Judge.** The canonical result wakes the body through the existing observer. The body opens the
   sources its conclusion depends on and marks each key claim as checked or unchecked.
4. **Report.** The body writes the answer in its own voice: conclusion first, then the evidence, what
   would change it and what remains unknown. It never forwards the worker's report as its own finding.

The conversation stays free while the job runs. A correction such as "focus on price" goes to the
original dispatch at a supported boundary (ADR-029). If the budget ends first, the body reports a
partial answer as partial.

This adds no background runner, research store or second task ledger. Tachi owns the job, the session
store owns the conversation and the dispatch binding. Start with one job per question. Add parallel
jobs only after a real question shows that one is insufficient, because joining several results needs
its own recovery rules. Research by the body does not count as independent review of its own work.

### 3. AniPet is the first entry point

AniPet replaces the robot as the first milestone and the phone as the first client to accept. The
robot and the phone later reuse the same contracts.

- **Ani is a persona of ReiClaw.** ReiClaw is the role and Ani is how it presents itself. AniPet is
  the application that shows her. See the persona rules below.
- **Harness figures are not personas.** Figures for Codex, Gemini or other harnesses show the state
  of their work. They hold no separate memory or conversation.
- **Two scoped credentials for now.** Chat uses an ordinary paired client credential. Notices use a
  separate bridge credential. One client credential for both is the goal and needs its own reviewed
  Gateway slice. Neither may carry operator rights. Configure `gateway.operator.token_hashes`
  before pairing: with an empty list, a paired client keeps legacy operator access.
- **Presentation only.** AniPet does not open the Soul, User Model or memory stores. Window activity
  it observes may drive animation but never proves that a task finished.
- **The owner decides in AniPet.** Sending the owner to another surface before the request expires
  does not work in practice. AniPet shows the complete task up to the Gateway's size limit, says when
  text is missing or hidden as a possible credential and offers refuse or approve once. It uses the
  existing `/ws/chat` approval frames, answers only for a turn it started and never decides on its
  own. No choice means that the Gateway refuses. Which tools need approval does not change.
- **One Tachi daemon.** The body delegates to the daemon that already holds the owner's harnesses and
  projects. A second daemon only for the body had no harness to run and is retired.

AniPet stays in its own repository. ReiClaw owns the Gateway contracts it consumes.

#### Persona rules

| Belongs to the persona | Shared by every persona |
| --- | --- |
| Name, self-description, language and pronouns (Identity) | Principles and the honesty floor |
| Tone and its exemplars | User Model, memory and Story |
| Appearance and sound, owned by the client | Tasks, approvals, permissions and credentials |

Changing persona changes how ReiClaw looks and sounds. It never changes what ReiClaw knows, may do or
has promised.

Soul is stored per agent, and each agent has one Identity. The owner sets the one configured agent's
Identity and Tone to Ani through the existing operator path. A second persona is a choice of Identity
and Tone above the shared layers. Do not create a second agent alias for it, because an alias also
separates sessions, tasks and permissions.

**Amended 2026-12-25:** the owner asked for the robot to keep its own persona beside Ani. A
[restricted device bridge](../../gateway/api.md#restricted-device-bridges) may now carry an
owner-written persona. It replaces Identity and Tone for that credential and adds nothing to the Soul
store. The client cannot select it, and the public device tier does not change. Device sessions still
see no memory or Story, and no User Model beyond the facts that the owner already consented to share
with a voice provider.

### 4. The body can see work it did not start

The owner opens many tasks directly in a harness. A chief of staff that sees only its own dispatches
gives a wrong picture. Tachi provides a read-only activity view for the body. Reuse the session
readers behind `tachi history`. What is new is listing sessions across workspaces, returning metadata
without conversation text, and an admitted interface that the body can call.

- **Fields:** harness, title, project, start and last activity times, an observed state and a
  reference for opening the original. No transcript, prompt, tool output or credential by default.
- **Consent:** off by default, enabled by the owner for each named harness, on the local computer only.
- **Honest state:** a quiet session is "no recent activity", not "done". Observed activity stays
  separate from canonical Tachi runs and never enters their ledger.
- **No control:** the view cannot steer, resume or cancel a session. To continue such work, the body
  points to the original session or proposes a new Tachi run. It first warns that the original may
  still be active. A new run needs the usual admission.

Reading a session's content to summarize it is a separate, explicit request for that session.

### 5. Ani carries the reports

AniPet connects as a bridge and becomes the first real channel for #63. The existing outbox,
attention policy and receipts apply. AniPet confirms delivery only after the notice is on screen.
Delivery does not mean that the owner read it, agreed or formed a preference.

Interrupt for a decision only the owner can make, a blocked task or a requested result. Routine
progress waits until the owner asks. Start with a status answer on request. Add a scheduled briefing
only if the owner asks for one.

### 6. Voice follows text

Text reaches real memory and delegation first. The current direct voice call remains a trial and
gains no further capability. AniPet labels it as a trial without memory, so the owner does not take
it for the same Ani. ADR-030 §3 still applies: the carrier connection and its credentials
move behind the Gateway before voice becomes a daily entry point.

The ADR-023 public tier remains the limit for voice. Giving a call that the owner starts on their own
unlocked computer more access would relax a protected boundary, and the owner chose to keep the limit
for now. After slices 1–4 pass, a separate slice may let voice draft a request that the owner's click
sends as ordinary text. Speaking private answers would still send them to the voice provider, so that
needs its own decision.

## Slices

Each slice maps to an existing #374 child issue.

| Order | Slice | Exit evidence | Issues |
| --- | --- | --- | --- |
| 1 | Pair AniPet with the resident body and configure one agent and its inference | A real answer uses a remembered fact, the session survives a restart and an operator request from Ani is refused | #379, #519 |
| 2 | One read-only task from Ani through Tachi, reported back by Ani | One start, one notice and one receipt after a disconnect | #381, #63 |
| 3 | Read-only harness activity view | The status answer matches a hand check of the enabled harnesses | #381 |
| 4 | Body-led deep research | One real question answered with checked sources while chat stays usable | #381, #380 |
| 5 | Voice carrier behind the Gateway | ADR-023 §7 measurements | #687 |
| Later | Robot entry point | ADR-030 slice 2 | #535 |
| Later | Phone acceptance | The existing #379 steps | #379 |

## Acceptance

The owner asks Ani, "How did yesterday's Codex tasks go?" The answer separates finished, stalled and
waiting-for-you, names its evidence and says what it cannot see. The owner answers, "Continue that
one." The body resolves which task is meant, starts or continues it once through the correct path and
reports the result once.

Until slices 1–4 pass, new characters, harness costumes and screen understanding wait in ReiClaw.
Appearance work that stays inside AniPet, such as skin packs and Codex pet export, may proceed
because it changes no Gateway contract, persona rule or authority.

## Consequences

- The product gets a surface the owner already uses, and existing chat, delegation and outbox
  contracts gain their first daily consumer.
- The robot, phone and voice milestones move later.
- The activity view exposes existing privacy-sensitive readers to the body and needs its own reviewed
  change in Tachi.
- Harness session formats are not stable contracts. A reader that cannot parse one reports it as
  unavailable instead of guessing.
- Research quality depends on the body's configured model and on opening sources, which costs time.

## Owner decisions on 2026-12-29

1. Start with Codex and Claude Code for activity. The owner opts into each reader separately.
   Only task metadata is in scope. Viewing a task grants no control of its session.
2. Use one read-only gathering job per research question, limited to 15 minutes. On timeout,
   give the checked part of the answer and identify missing evidence. Do not automatically retry.

## Not in scope

- A second main agent, a persona for each harness, or switching personas inside one client.
- The personal credential vault for accounts and payment details.
- Changes to Soul, User Model, approval or voice authority.
