---
id: ADR-030
title: Body as brain and dispatcher; edge nodes as conversation entry points
date: 2026-12-18
status: accepted
relates-to:
  - ADR-013
  - ADR-017
  - ADR-023
  - ADR-024
  - ADR-029
---

# ADR-030: Body as brain and dispatcher; edge nodes as conversation entry points

## Status

Accepted by the owner on 2026-12-18. This extends [ADR-013](./ADR-013-channels-as-gateway-clients.md),
[ADR-017](./ADR-017-personal-agent-body-edges-and-delegation.md),
[ADR-023](./ADR-023-realtime-voice-carrier-with-body-delegation.md) and
[ADR-029](./ADR-029-personal-controller-and-task-recovery.md) without amending their boundaries.
[#388](https://github.com/kckylechen1/ReiClaw/issues/388) remains the direction baseline.
[#374](https://github.com/kckylechen1/ReiClaw/issues/374) remains the only execution index.
Implementation, installation and live acceptance each require separate evidence.

## Context

The owner uses a commercial assistant that keeps one identity across several personal
computers, each acting as a node you can talk to. That experience is the reference for
this product. The difference the owner keeps is ownership: identity, memory and approvals
stay on the owner's computer instead of a third-party service.

Two framings were considered. A thin model router that forwards each request to a model
was rejected: it conflicts with #388, which forbids reducing the body to a forwarder, and
leaves memory, identity and approvals without an owner. The accepted framing keeps the
body as the brain that routes work.

## Decision

### 1. The body is the brain and the dispatcher

Every node request reaches the body first. The body applies the owner's identity, memory
and approval rules, decides which model, agent or device handles the request, follows the
work through delivery and reports back. It does little work itself and delegates the rest.
Model access remains a separate gateway layer that owns provider APIs, credentials, limits
and usage, and never owns identity, approvals or work lifecycle (#388 §5.2).

### 2. Nodes are also conversation entry points

A node declares typed capabilities and may also declare voice or text input and output.
Speaking to the robot, typing on the laptop or reading on the desktop continues the same
conversation and the same tasks ([ADR-029](./ADR-029-personal-controller-and-task-recovery.md)).
A node is never a second main agent, never exposes an arbitrary shell and does not hold a
full copy of personal memory ([ADR-017](./ADR-017-personal-agent-body-edges-and-delegation.md)).

### 3. Realtime voice stays a carrier

The realtime speech service is the voice surface under [ADR-023](./ADR-023-realtime-voice-carrier-with-body-delegation.md).
Its connection and provider credentials live on the body's gateway host. Nodes send and
receive audio only, so switching providers never changes device software. The persona is
projected from Soul and the current context at session start. The carrier may claim a
capability, observation or completed action only after a body tool returns a receipt.
The current read-only voice query tool is replaced by an entry into the main session.

### 4. Routing

| Request | Handler | Layer |
| --- | --- | --- |
| Spoken turn-taking, small talk, public facts | Realtime carrier | L0 |
| Memory, status, reminders, personal questions | Body | L0 |
| Bounded comparison, summary, reasoning | Body-selected inference model | L1 |
| Code, research, independent review | Tachi-managed external agents | L2 |
| Low-risk device capability (expression, gaze, away mode) | Owning node | L0 |
| Motor actions | Robot node | Closed until the T7 motor gate passes |

### 5. Approval tiers

The body may check status, delegate research and review, and delegate code changes to
feature branches on its own. Merging, deployment and physical motion are proposed by the
body and executed only after explicit owner confirmation, which is recorded. Device-side
safety (software E-stop, away mode, motor gate) is enforced locally by the node and never
depends on a model or a remote service.

## First milestone

The owner says the wake word to the robot and talks to the body on the desktop host. The
body answers, reports status, delegates through Tachi and reports the result by voice when
the work ends. No motor capability is exposed.

## Slices

Each slice maps to an existing #374 child issue; no parallel project is created.

| Order | Slice | Issues | Repository |
| --- | --- | --- | --- |
| 0 | Private LAN HTTPS for the gateway; robot pairs with ordinary client credentials and no operator rights | #379, #519 | ReiClaw |
| 1 | Gateway voice surface: nodes send PCM; carrier connection and persona projection stay on the gateway | #687 | ReiClaw |
| 2 | Resident voice client moves from the desktop onto the robot and connects to the voice surface | #535 | Zeroclaw-Robotic |
| 3 | Voice query tool becomes a main-session entry with the honesty constraint | #510, #381 | ReiClaw |
| 4 | Antigravity becomes a Tachi delegation target | #381 | ReiClaw |
| 5 | Report policy: push now, batch, or ask first | #63 | ReiClaw |
| 6 | Spoken approval for merge and deployment with a recorded confirmation | #630 | ReiClaw |
| Later | Motor capabilities | #626 | Zeroclaw-Robotic |

Slices 0–3 become the leading milestone in #374. Voice-only work does not depend on T7.

## Resolved decisions

1. **Slice 0 (`#379`, `#519`):** Keep `web/` frozen under ADR-026 until an external
   client passes replacement checks; defer S10 deletion. Provide private LAN HTTPS on the
   desktop host via Tailscale Serve (or a host reverse proxy such as Caddy) with no
   in-process tunnel or certificate code, and activate operator credential separation
   (`gateway.operator.token_hashes`) for `#519`.
2. **Inference model selection:** Keep model selection configurable under #388 §5.2
   without locking ADR-030 to a single provider or blocking on ADR-024 S11. `gpt-realtime`
   stays the L0 voice carrier, the body uses the owner's configured primary reasoning model
   for L0/L1 orchestration, and Tachi-managed agents keep their native models for L2 work.
3. **Slice 2 prerequisite (`#535`):** Schedule the `Zeroclaw-Robotic` away-mode work
   (`feat/away-mode`) as a safety prerequisite before moving the resident voice client onto
   the robot, deploying it on the robot's next power-on.

## Not in scope

- Reducing the body to a pure model gateway or moving identity and memory to a third party.
- Running a second main agent or provider credentials on any node.
- Rewriting external agents' native loops for integration.
- Any motor capability before T7 passes.
