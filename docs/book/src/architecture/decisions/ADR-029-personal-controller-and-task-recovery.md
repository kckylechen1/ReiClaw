---
id: ADR-029
title: Personal controller and task recovery
date: 2026-12-12
status: accepted
relates-to:
  - ADR-017
  - ADR-025
  - ADR-026
  - ADR-027
  - ADR-028
---

# ADR-029: Personal controller and task recovery

## Status

Accepted by the owner on 2026-12-12 following [#851](https://github.com/kckylechen1/ReiClaw/issues/851).
This amends [ADR-027](./ADR-027-owner-workflow-closure-and-scoped-services.md)
and its attention extension to [ADR-025](./ADR-025-long-context-sleep-memory-and-delegation-continuity.md).
[#388](https://github.com/kckylechen1/ReiClaw/issues/388) remains the direction baseline.
[#374](https://github.com/kckylechen1/ReiClaw/issues/374) remains the only execution index.
Implementation, installation and live acceptance each require separate evidence.

## Decision

One agent remembers the owner's preferences and decisions, understands conversation
and corrections, operates tools and authorized devices, delegates through Tachi,
tracks work through delivery, and stays available across computers, phones and robots.
Each surface retains its permissions and privacy limits. Add a mechanism only when
it improves a specific interaction or prevents a concrete loss. Use a direct query
or a deterministic rule when it produces the same result.

### Recover the same task

For ADR-027 sections 1 and 3 and acceptance item 5, the first product test is a
single task that survives a lost connection, a body restart and a device change.

1. Find recent work without making the user remember an internal ID. Verify the
   operator, agent, route and live visibility of the source. Show only authorized
   task references. Ask the user to disambiguate multiple matches.
2. Read canonical status from Tachi. A missing start receipt leaves the outcome
   uncertain. Never issue a replacement start to resolve that uncertainty.
3. Apply an explicit user correction only at a supported boundary on the original
   dispatch. Recheck authorization and the exact revision, reserve before sending,
   and reconcile an unknown outcome before retrying. Ordinary running status alone
   cannot establish support for live steering.
4. Recover state even without an external notification destination. Recovery grants
   no permission to send or continue automatically. A second question must reach
   the user. Repeated observation of the same waiting revision alone does not
   justify another model judgment. Preserve retries for transient failures.
5. Distinguish execution, acceptance of the result and delivery. Test disconnects
   before and after transmission, stale revisions, revoked access and missed events.
   Count actual starts and continuations and verify the result from a second device.

Retire the foreground Staff experience mirror (#509/#511), including the extra
status read after a cancellation request. Tachi retains execution truth and
historical evaluation records. Do not add a replacement queue or a local learner.

### Keep useful intervention

This narrows ADR-027 section 2, slice 2 and acceptance item 1.
Keep Advisor, confined parallel Scout reads, shared budgets, cancellation,
user corrections, named peers and a single terminal report. Routine progress
takes zero extra supervisor inferences. Return missing facts and blockers to
the parent. A changed objective requires fresh admission.

Move timestamp-only Recall to a direct L0 read. Retire the child mode only after
proving equivalent opt-in, operator and session binding, revocation checks,
archive receipts, time windows, limits and minimal output. Never substitute
ordinary archive summaries. Preserve the authorization shared with peer messages.

### Keep explicit attention controls

This replaces ADR-027 section 6, slice 5 and acceptance item 7.
Cancel the proposed sleep-time distillation (#818). A snooze postpones a reminder.
Repetition, silence and delivery acknowledgements do not establish a preference.

Use the existing authenticated, scoped mute and unmute actions for precise
instructions. Clarify ambiguous targets. Keep broader changes in User Model review.
Retain bounded receipts (#817) for retry, ordering, undo and delivery. Verify that
an old unmute cannot reverse a newer mute after restart and repeated snoozes create
no rule. Never suppress approval, authentication, uncertain outcomes, emergency
stops, security, sandbox or Soul drift alerts through discretionary preferences.
Use canonical event classes even when routine events share the same source.

### Limit new work

For ADR-027 section 5, schedule a named read-only check through existing cron
and outbox owners only when needed (#819). Add correlation for demonstrated
diagnostic gaps (#820). Defer passive Node events until a concrete producer
and consumer need them (#821).

Hold [Affect](./ADR-028-session-affect-engine-and-intimate-mode-isolation.md)
expansion pending a blind comparison of no state, discrete state and the existing
numerical model. Keep dialogue, model, Soul, memory and privacy isolation constant.
Judge continuity, preference and task accuracy. Keep the current defaults and
all intimate-mode protections.

## Consequences

Keep current consumers until the relevant replacement or explicit retirement
passes its checks. A rollback must preserve claims, receipts, access restrictions
and historical data. Reverting the mirror removal cannot reconstruct observations
that were never collected. No new store, permission or deployment follows from
this decision.
