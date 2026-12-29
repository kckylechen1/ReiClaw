# Delegation & SubAgents

## Current behavior and accepted follow-up

The default L1 entrypoint is the zero-tool Advisor. The optional [Scout](#scout)
child reads designated files. The parent can separately enable [Recall](#recall)
to query archive timestamps directly for the authorized chat session. Both
settings default to off.
Named peers can deliver information, clarify an existing request, or explicitly
request bounded work from an admitted receiver. See
[Peer groups](../channels/peer-groups.md#delivery-and-execution-boundaries).

## Restricted bridge control

An edge client can use `POST /api/agents/{agent}/delegations/{operation}` with
`operation` equal to `start`, `status`, `result`, `cancel` or `list`. The bearer
must belong to an explicitly restricted **device bridge**, with that exact
agent, an admitted session and the corresponding `tachi_start`, `tachi_status`,
`tachi_result` or `tachi_cancel` operation. `list` uses `tachi_status`. Missing
grants are closed; legacy bridges, paired tokens and operator tokens do not
gain this surface. Existing chat-only device grants are unchanged.

The same live agent/card tool permissions and configured action limits apply.
This ingress maintains one action bucket per agent across its HTTP calls; it
does not merge that counter with the Agent tool loop's sender buckets. A
supervised start or cancellation requires fresh approval even with wildcard
auto-approval. This HTTP facade cannot approve: it returns `403` with
`output.code = "approval_required"` when approval is required. It does not
change the agent's risk profile or create a resumable approval request. Such
work stays on the existing Agent tool/interactive-approval path; no voice
text, `approved` field or bridge token can stand in for an owner decision.

For a separately admitted task agent, the bridge scope can match successive
voice windows without changing a chat-only profile:

```toml
[gateway.bridges.robot_tasks]
token_hash = "<SHA-256 of a separately minted bridge token>"
session_prefix = "yonbo-task-"

[gateway.bridges.robot_tasks.device]
# risk_profile may be omitted for delegation-only bridges; chat requires a valid public-tier profile.
agent = "task_agent"
operations = ["tachi_start", "tachi_status", "tachi_result", "tachi_cancel"]
```

The referenced agent, its risk/runtime profiles and harness map must already
be explicitly configured. This fragment does not authorize an otherwise
forbidden or approval-requiring tool, and a token also registered for operator
or paired-device authority is refused here.

Every JSON request contains `version: 1` and an admitted `session_id`:

| Operation | Other request fields |
| --- | --- |
| `start` | `request_id`, `harness` alias, `task` (1–16,384 bytes), `staffing_reason`; optional `issue_ref`, `pr_ref`, `flow_id` |
| `status`, `result` | `request_id` |
| `cancel` | `request_id`, `expected_status_revision` from canonical status |
| `list` | Optional `limit` from 1 to 20; default 20 |

Unknown, duplicate and operation-inapplicable fields are refused. No raw
command, working directory, model, dispatch ID or approval flag is accepted.
The owner-configured harness alias resolves through the existing Tachi map.

Replies have `{version, operation, request_id, success, output, error}`.
`output` is the existing tool's structured JSON, not a model paraphrase.
Successful replies use HTTP `200`; tool semantic failures use `409`, current
authorization/approval refusals `403`, invalid credentials `401`, malformed
requests `400` and ingress limits `429`. A transport deadline uses `504`.
For `list`, the envelope's `request_id` is null and `output` contains
`items` and `has_more`. Each item contains `request_id`, nullable `dispatch_id`,
`submission` (`bound` or `unresolved`) and `route_matches`. This is a bounded
projection of existing agent-owned SQLite bindings, including uncertain starts;
it is not execution status. Another agent's rows are excluded. A route mismatch
remains visible for recovery, while reads/control refuse to send that old
dispatch to the new route. There is no new task database or schema migration.

The session ID scopes ingress only. Delegations belong to the configured
agent, so another bridge explicitly granted `tachi_status`, `tachi_result` or
`tachi_cancel` for that same agent can inspect or control that agent's requests
from earlier sessions. There is no claim of per-session or per-bridge task
isolation. Use separate agent bindings when the owner requires that boundary.

The first accepted start returns `output.receipt`. A repeated already-bound
request returns `output.dispatch_id` with `accepted: true, replayed: true`;
it does not fabricate the original receipt. Unresolved claims never start a
second worker. If the client loses the HTTP reply, it inspects the same request
ID. It must not mint a replacement ID to escape uncertainty. The server lets
an admitted submission finish its existing claim/bind operation independently
of HTTP disconnect, bounded to 125 seconds and eight concurrent control calls.
Gateway shutdown/deadline can leave the claim unresolved. A late access
revocation or any missing/error response is not proof that nothing started.

Foreground chat cancellation and closing an audio window never call Tachi
cancel. When the owner sends a chat message with a paired credential, the
agent's `tachi_cancel` needs no approval unless `always_ask` covers it, and it
works after the hourly action budget is spent. This includes a message that
holds only attachments and a task started in another chat with the same
credential. Bridges, voice, wake turns and this HTTP facade keep the approval
and budget rules. Scheduled runs keep the budget rule. Explicit task
cancellation retains `requested`, `confirmed` and
`termination_unconfirmed` receipts; unsupported backends remain
`cancel_unsupported`. Result text remains an `untrusted_external_report`, with
`accepted_by_body: false`. Existing BridgeOutbox terminal notifications remain
the proactive delivery owner; this HTTP facade adds no second notification loop.

Upstream comparison: `zeroclaw-labs/zeroclaw` at
`1a79f89d1e18ed2af337cae73b1a02a6defd57c5` retains a local background delegate
and control-plane task owner in `crates/zeroclaw-runtime/src/tools/delegate.rs`.
This fork's baseline `5b25d8ee8cb218996b7dd0961d27b1ac489c0fe7` already uses
Tachi and durable request bindings instead. This facade reuses those owners;
no upstream execution engine is ported or existing consumer retired.

A SubAgent is an **ephemeral child run** spawned by a parent agent. Under the frozen SubAgent contract (#202), a child receives a bounded, admitted context (never the parent's identity, credentials, registry, memory UUID, or channel handles) and returns a typed result to the parent, which stays the only user-facing persona.

There is no `[subagents.*]` block in the schema (the daemon-wide `[subagents]` coordinator-limit section retired with the control-plane migration wall); SubAgents are not a separate configuration concept.

## External work through Tachi

L2 work uses the thin `tachi_start`, `tachi_status`, `tachi_result`,
`tachi_cancel`, and `tachi_watch` tools. Their execution settings come from
owner-admitted `[tachi.harnesses]` profiles. They are included in minimal
composition, but `[tachi]` stays disabled and its harness map empty by default.
There is no local external-worker fallback. L1 does not require Tachi
**delegation**, but its inference path follows
[ADR-024](../architecture/decisions/ADR-024-bounded-tachi-provider-broker.md):
before broker cutover it can use the retained direct provider; after a
sole-broker cutover unavailable inference returns typed `inference-unavailable`
without direct fallback. Non-model operations retain their own availability.
External work includes research, review, and end-to-end/computer-use evaluation
as well as coding; this Staff adapter is not Tachi's entire product scope.

In a paired operator text chat, use `tachi_status({"recent":5})` to recover
task references after reconnecting or reopening the agent. Supply either
`recent` (1 to 20) or `request_id`. Discovery uses a bounded window of local
claims, newest first. By default it requires the same paired credential.
The stable agent, live source namespace and Tachi route must still match.
Voice, device bridges and turns without an operator grant cannot use this
chat lookup. The device HTTP list above keeps its own authorization.

Each item contains only `request_id`, `same_session` and `submission`.
Ask which task the user means when there are several candidates. Read a
`bound` task by ID for canonical status. An `unresolved` request may already
have started. Never issue another start to recover it.

A start requires task-specific text, a harness alias, a truthful staffing
reason, and a stable `request_id`. For example:

```json
{"request_id":"adapter-review-1","harness":"codex","task":"Review the Codex adapter on GitHub","staffing_reason":"explicit_user_request"}
```

The Gateway sends chat clients the complete arguments beside a short summary,
unless they exceed 32 KiB. AniPet shows them before the owner decides. The
browser and chat platforms show the short summary. Text recognized as a
credential is replaced by a marker that starts with `[REDACTED`.

Acceptance returns a canonical dispatch reference; it does not mean the work
finished. Later operations use the same local request ID. `tachi_cancel`
also requires the exact last-observed `expected_status_revision`.
`tachi_watch` polls for 1–30 seconds; a nonterminal answer at its deadline is
still running or waiting. It is not a push stream or a background notification.
Use immediate status reads to keep chat and voice responsive.
Status and watch preserve Tachi's `read_projection`: a canonical working receipt
can coexist with orphaned execution, unavailable control, and unknown outcome.

### Ask for a research brief

For a long comparison, use one gathering job. The owner must already have enabled
project-bound Tachi delegation and mapped a harness alias such as `research` to
`codex_sol_research` under `[tachi.harnesses]`. This profile must be installed in
the local Tachi daemon. An unsupported or unavailable profile stops the request
before the question is sent. There is no automatic fallback.

In paired text chat the body can propose the following `tachi_start` arguments.

```json
{
  "request_id": "format-1",
  "harness": "research",
  "staffing_reason": "explicit_user_request",
  "task": "Which reader supports both file formats?",
  "research": {
    "decision": "Choose the reader for the importer",
    "ruled_out": "Converting files on a third-party server",
    "stop_when": "Both formats have a documented version and a test case"
  }
}
```

Review the whole brief on the initiating client. Approval is private and valid
once, even under full autonomy. Never include personal details, chat history,
Soul or User Model content. Each field of the brief and the question can contain
up to 4096 bytes. The assembled task must fit in 16384 bytes. Other context,
task links and profile overrides are rejected. The profile confines writes and
does not inject Tachi tools. Native host reads and network access remain possible.

Tachi limits the job to a single read-only turn of at most 900 seconds. Keep
chat available. After a result notice, use the same request ID with
`tachi_result`. Check the sources behind the conclusion with authorized tools.
Distinguish verified claims from open questions and report partial evidence
on timeout. The existing notification does not run a new model turn by itself.

### Continue a task on another paired device

Pair each browser or installed client separately. On each device open
**Pairing**, find **This device** and copy the ID next to its name. On the
Gateway host, add both IDs to the existing `[gateway]` section of
`config.toml`. Replace these examples with the actual IDs.

```toml
[gateway]
require_pairing = true
session_persistence = true
shared_task_devices = [
  "ab9d9a6a-8576-4212-a761-b8ea1ed62611",
  "3be45f21-dee3-44e3-ab62-a003a709fcc3",
]
```

Restart the Gateway to apply the host edit. Only list devices you own.
The list defaults to empty and accepts up to 32 distinct device UUIDs.
All listed, currently paired clients can recover each other's eligible
tasks in text chat with the same agent. Ask about a recent task, read its
status or report, or give a supervised worker another instruction. The
client sending the instruction must approve it once in that chat.
Sharing grants no cancellation, transcript, memory or approval access.
Existing operator requirements for other APIs still apply.

To stop sharing, remove the ID on the host and apply the change. To
disconnect a lost device, revoke its pairing under **Pairing**. Pairing
again creates a new ID. The new device needs a fresh entry even if the
name matches. Keep pairing codes and tokens out of this list.

### Read-only tasks close themselves

A worker that cannot change files has nothing left to do once its report is in,
but Tachi keeps the session open for another instruction until its time runs out
and then marks it failed. When task notices are configured, the Gateway closes
such a run as soon as it sees the report. The report stays readable through
`tachi_result`. A follow-up question starts a new task.

A worker that can change files stays open for the owner. So does a run whose
write access is not stated, whose last turn was cut short, or which needs an
owner decision.

### Correct a supervised task

In a paired text chat, give the instruction you want the existing worker to
receive. In that same turn the agent reads `tachi_status` by request ID.
Only a supervised native session waiting for instructions with live control
can offer `next_turn`. Ordinary work in progress, requests for authentication
and worker questions do not qualify. This path requires direct approval in
chat and permission to recheck status without an extra prompt.

If status offers revision 7 and the user's entire message is
“Include the caller in the review.”, the agent can request one more turn.

```json
{"request_id":"adapter-review-1","continue_at_revision":7,"task":"Include the caller in the review."}
```

This form of `tachi_start` can only continue the original dispatch. Omit
all start options. The instruction must match the operator's current text
after trimming, fit in 4,096 bytes and pass outbound content checks unchanged.
The same paired operator must approve the complete instruction once, even
under full autonomy. Declining or timing out ends the offer for this user
turn. The gateway rechecks the source, route, permissions and revision.
A successful receipt confirms submission only. Tachi owns final closure.

Manual instructions share the existing limit of three continuations per
dispatch with automatic replies. If a receipt is lost, status can report
`instruction_outcome` as `unresolved`. Reconcile the outcome in Tachi.
Never repeat the instruction or start a replacement to resolve uncertainty.

### Unattended delegation notices

Delegated runs that finish while nobody is watching are delivered through the
existing attention pipeline (#63), not a new one. With an explicit destination
configured:

```toml
[tachi.result_notification]
bridge = "telegram" # Must already exist in gateway.bridges.
recipient = "<owner-chat-id>"
# thread_id = "<optional-topic-id>"
```

the gateway walks the stored request/dispatch bindings once a minute, asks
each dispatch for its status, and enqueues one notice per terminal outcome
(`completed`, `failed`, `canceled`, or a `partial` closure that needs input)
into the same bridge outbox the cron path uses. Deduplication is twofold: the
outbox's canonical `(source_kind, source_id, event_id)` identity, where
`source_id` scopes by both owning agent and request, and a `notified_outcome`
marker persisted on the delegation claim itself (a bounded history of the
destinations this outcome was already notified to), which outlives the
outbox's dedup-retention window so an evicted receipt cannot resurrect a
notice. Residuals, stated plainly: a crash or marker-write failure in the
small window between enqueue and the marker write can re-notify once after
retention eviction; more than eight distinct destination switches on one
binding start evicting the oldest remembered destinations (a switch back to
an evicted destination re-notifies it); and a binding table that grows by a
full page of new claims every minute forever would delay deep rows'
observations: the forced rewind keeps the head re-observed, not an
unbounded tail.
Re-observing the same outcome never queues a second notice **for the same
destination**; changing `bridge`/`recipient` to a new target legitimately
notifies the new target again, and a *different* outcome on the same request
is always a new event. `thread_id` is not part of the outbox identity: editing
only the thread withholds (not redirects) still-undelivered notices.
Observation also honors route provenance: a dispatch is queried only when the
current `[tachi]` route fingerprint matches the binding's stored digest (the
same `route_conflict` protection the interactive tools apply), and a failing
status query is an unknown outcome that never notifies; execution truth stays
with Tachi's receipts. Notices are withheld when the agent is disabled or the
destination stops matching, and delivery follows the attention policy (quiet
hours, snooze, mute) like any other source.

Terminal Episode persistence has a separate receipt on the existing session
binding. A completed or partial run with a written result can recover from a
transient Result read or Episode write failure on its next eligible observer
visit, even after its notice was delivered. Recovery uses the same route and
agent checks and the existing 500-binding page / 60-second sweep budget; it does
not resend the notice or create a new queue. Disabled or unsupported memory
backends and ineligible terminal states do not trigger Result reads.

A successful Episode receipt prevents further Result reads and Episode writes,
including after restart. An older notification marker without this receipt is
pending: an existing scoped `delegation:<request_id>` Episode satisfies it
without being overwritten; otherwise the observer attempts the canonical Result.
Archived Episodes are preserved. A successful empty or ineligible result is remembered for its
canonical revision and reconsidered only when that revision changes. Transport
and persistence failures remain pending for later bounded sweeps. The sessions
store owns this receipt; the memory store remains the source of Episode content.

A managed, supervised native session can remain canonically working while
paused at an `awaiting_instruction` turn boundary. When the same status receipt
confirms running execution and available control, and lacks cancellation or
completion recovery, that boundary can enqueue one review notice per turn on
the existing configured destination. The observer does not infer a question or
an authorization from the pause or worker output, and never automatically sends
a follow-up at that boundary. Unavailable or orphaned control stays nonterminal
and does not produce this notice. A successful native `continue` or `finish`
reply identifies the accepted mutation; `finish` can still report a working
run at acceptance, so read canonical status to establish completion.

These recovery facts do not imply completion or trigger a replacement launch.

For a successful MCP response, the first `content` block is Tachi's canonical
JSON payload and must be a text block containing one complete JSON value.
Tachi may append independent call diagnostics, including stuck warnings on
cached reads; these later blocks never extend or replace the payload. Missing,
non-text or malformed first blocks fail closed, including trailing garbage
inside that block. Tool-error and JSON-RPC refusals remain failures; tool-error
diagnostics retain all text blocks even when a block looks like a valid receipt.

The existing SQLite session owner stores a request payload digest, immutable
route fingerprint and dispatch reference in `sessions/sessions.db`; Tachi
still owns execution state. The primary key is the true local agent alias plus
`request_id`, regardless of endpoint, caller identity or project changes. The
payload digest covers admitted arguments and their resolved harness profile;
the separate route fingerprint records endpoint, protocol caller identity and
project at admission. A claim is committed before a start is sent. Concurrent
and repeated requests cannot resend that claim, including when the process
restarts before the response is recorded. A known reference is replayed; reuse
with changed arguments or route fails. A claim with no known reference
is **unresolved**, not proof that the worker failed or never started. It is
retained independently of chat history cleanup. Do not bypass it with a new ID;
reconcile the dispatch with the owner in Tachi. Automatic reconciliation is
unsupported because the current Staff facade has no request idempotency key.
If session setup fails before any start is transmitted, its matching pending
claim is released and the same request ID may safely retry. After transmission,
an ambiguous outcome always retains the claim; a crash also remains conservative.
SQLite WAL/NORMAL preserves process-crash safety, not a stronger power-loss
guarantee. Delegation uses the SQLite session store. The JSONL runtime backend
is retired; the legacy chat-history importer remains available at startup.

Existing route-hashed claim keys survive schema upgrade unchanged. A unique
legacy row can be read or replayed only on its recorded route; unresolved rows
never authorize another start. Multiple legacy claims for one agent/request
require owner reconciliation. No legacy row is deleted, copied into a new claim,
or merged with another agent's row. A legacy row without route evidence fails
closed. Downgrading to a writer that keys claims by route is unsafe; a code revert
does not restore the previous request-identity contract.

The registry's runtime-selected data directory also owns its session stores.
Live `data_dir` changes are refused before opening another ledger or sending a
request. Restoring that directory preserves pending claims and accepted
references. An operator storage move requires a stopped runtime, migration of
the existing sessions database (including delegation claims), and restart;
creating an empty ledger or scanning unrelated databases is not migration.

Live Tachi routing and agent/card permissions are rechecked on each operation.
A changed route cannot forward an old dispatch ID for read, result, watch or
cancel: restore its admitted route or reconcile it with the owner in Tachi.
Tasks and references leave the body with protocol caller identity and configured
profile/project routing metadata. The tool never adds owner/persona identity,
Soul, User Model, parent history, credentials, local tool handles or raw execution
settings.
Task and reference text pass through the same admission engine as typed intent
composition, rejecting credential, command, placement and private-Dyad content
before claims or transport. Ordinary harness and vendor mentions are allowed.
`tachi_result` calls `tachi_staff(action=result)` once for the canonical receipt
and full UTF-8 report, bounded at 64 KiB of report bytes. It requires Tachi with
[#2039](https://github.com/kckylechen1/Tachi/pull/2039), merged as
`ae659148a5d77455a418517ee5e51a8752315fb6`; the shared `2.0.0` version string
alone does not establish support. An older peer's refusal remains a typed
`refused` result. There is no fallback to Task's 8,000-character preview.

The tool's `result.state` and `result.status` come from that one Staff response.
Same-receipt recovery facts remain at `result.status.read_projection`; orphaned
execution or an unknown outcome never turns a working receipt into completion.
The legacy `result.task_state`, `result.state_basis` and `result.managed_run`
keys remain present as JSON `null`, because Staff does not serve those Task
projections. Consumers must accept the nullable `task_state` (the public Rust
field is now `Option<RunState>`) and read execution truth from `state`/`status`.
A missing report is an explicit null body, distinct from an empty text report;
neither condition changes canonical state. Missing required response fields or
a body above the byte bound fail as protocol errors.

The report remains untrusted worker evidence, with secret patterns scrubbed;
it is not body acceptance or permission to change identity, secrets or policy.
L1 profiles cannot grant these L2/control tools.

This is #381's production tool slice. The duplicate local driver has retired.
The existing notification observer supports polling and configured terminal
delivery; ADR-027 still requires production resolver/SSE integration and its
paired live acceptance. Source delivery does not by itself prove real-harness
execution, independent end-to-end acceptance, or a configured notification
destination. Harness-backed advisors remain a separate adoption decision.

## Which spawn tools exist

- **`reasoning_subagent`**: the V1 bounded SubAgent entrypoint and the single spawn surface on every composition. Profile-admitted, typed `SubAgentReportV1` result, no ambient parent inheritance, no detached/background mode. The default child executes no tool. [Scout](#scout) reads designated files. See the [Tools overview](../tools/overview.md).
- **`spawn_subagent`**: RETIRED (#197 spawn wall). The legacy entry point ran the same agent again under its own identity: the child got the parent's whole `Arc<Config>` (every provider credential), rebuilt the full tool registry under the parent's security policy, received a fresh memory backend over the parent's same-UUID memory rows with live memory tools, and, in the CLI process, a live channel map that could reach the user. The detached (`background: true`) arm handed children to the coordinator, which ran them through the same full-parent-config path. Every one of those inheritance axes is forbidden for child paths by the frozen contract (SA-7a/7c/7d/7e, SA-13, SA-17), and the tool's only value proposition was that inheritance, so it was deleted rather than reduced. The name is reserved in `RETIRED_OPERATOR_TOOL_NAMES`: no plugin or skill can re-register it.
- **`delegate`**: RETIRED (#197 wall 1). The legacy delegation tool handed children the parent's live tool Arcs, per-alias API-key clones, the parent's fallback credential, and channel-wired handles. External delegated execution uses the Tachi bridge; ephemeral child work uses admitted SubAgent profiles. An independent configured peer keeps its own identity and session. Retaining that relationship does not restore the retired full-parent-inheritance launcher.

## Where the capabilities went

- **Run a bounded subtask out of the main conversation** → the V1 `reasoning_subagent` entrypoint: profile-admitted, content-only context bundles, typed `SubAgentReportV1` results, run-scoped child identity, no parent credentials or registry.
- **Run external or durable delegated work** → the Tachi bridge and canonical run receipts. **Communicate with an independent configured peer** → the retained peer relationship with its own receiving authority; message delivery, ongoing work, and new execution are distinct operations under ADR-027.
- **Background fan-out with task ids and result polling** → Tachi-owned durable work. The local coordinator child store was deleted with the control-plane migration wall; durable task/attempt truth lives in Tachi through the bridge.

## Advisor

An agent can run on a fast model and consult a stronger **advisor** model when a question is hard. Point `advisor` at a configured model provider alias:

```toml
[providers.models.anthropic.opus]
model = "claude-opus-4-7"

[agents.assistant]
model_provider = "groq.fast"
advisor = "model:anthropic.opus"     # consult this model for hard questions
advisor_max_calls_per_turn = 2       # optional; default 2
```

- **The agent decides when.** The advisor is consulted through the same `reasoning_subagent` tool: with `advisor` set, that tool's child runs on the advisor model instead of the agent's own, and its description tells the model it is consulting an advisor. The input is still `{ "objective": string }`, and the tool result names the advisor's `type.alias` so the UI shows who answered.
- **Only the objective is sent.** The advisor gets no transcript, tools, or memory. The agent writes the question plus a short summary of the facts needed; objectives over 8 KiB are refused with a tool error (this cap applies to every `reasoning_subagent` call).
- **Per-turn cap.** At most `advisor_max_calls_per_turn` consultations per turn (default 2, at least 1). A further call in the same turn returns a tool error saying the advisor budget is used.
- **Cost.** The advisor's token usage is recorded in the turn's cost tracker under the advisor's `type.alias` and the calling agent, so `/api/cost?agent=<alias>` includes it.
- **Privacy.** The advisor's vendor sees the objective text. Choose an advisor whose vendor you are willing to send that content to.
- **Validation.** A `model:` target must name a configured `[providers.models.<type>.<alias>]` entry. `harness:<name>` parses but is refused for now: advisors backed by an external harness come with #381.

## Scout

A `reasoning_subagent` call can run a read-only **Scout** child. It reads the files the call names and returns the same structured report, so file bodies stay out of the agent's own context. It is refused until the operator admits it for the agent:

```toml
[agents.assistant]
scout = true
```

- **Admission needs every one of these.** `scout = true` on the agent. `file_read` listed in the agent's risk profile `auto_approve` and not in `always_ask`, so the parent's own approval policy auto-approves it that turn. A foreground turn of a depth-zero parent, with no tool hooks configured. The call's `sources`: 1 to 8 regular files inside the parent's path policy. Refusals at config, origin, depth, hooks, or argument validation do not consume a Scout slot; once a call reserves a slot and enters source admission, it counts against the per-turn limit (the parent `reasoning_subagent` dispatch still counts as a parent `Act` under the parent's rate policy). A disabled Scout is omitted from the available modes.
- **The child holds one tool.** The parent's own `file_read`, behind the parent's path guard, pinned by canonical path and (on Unix) file identity (`dev`/`ino`) to the `sources` of the call so the file checked at admission is the regular file opened for reading. The agent's own stores are never handed over: `MEMORY.md` and `memory/` across every workspace root (including symlinked `memory/` directories, symlinked daily logs or protected files, the agent's original workspace under a `session_cwd`, and sibling workspaces), persona files (`SOUL.md`, `IDENTITY.md`, `USER.md`), `data_dir`, `config.toml`, and direct files in the install root are refused as sources, while ordinary files under `<install>/agents/<alias>/workspace/` remain readable. Scout refuses a source when it cannot inspect a protected workspace or journal directory to rule out a symlink to that source. Every other tool (shell, writes, memory and session reads, MCP and deferred tools, `reasoning_subagent` itself) is absent from the child, so a child that names one gets an unknown-tool refusal and never an approval card.
- **The parent turn's facts decide, not configuration.** Each turn the tool loop records what it actually admits: its first-match registry handles, dispatch exclusions, approval decisions, hooks, origin, turn emergency-stop handle, active model route (updated after per-iteration vision routing), tool-result truncation limit, and cancellation token. A Scout uses only what that record grants, and checks it again on every call.
- **Route and privacy.** The child runs strictly on the enclosing parent turn iteration's live routed/reliability provider handle (never the advisor's, and failing closed when a low-level caller does not attach a live parent provider handle instead of building a second adapter from `family.alias`), so `/ws/chat`, CLI, and channel turns preserve the parent's active route without sending file content to a second vendor. Its model access is text-only and quotes media markers in both child requests and returned reports, so neither the child nor the parent loop implicitly reads local image attachments from Scout outputs. Raw child tool I/O bodies, LLM request histories, and raw child LLM replies are omitted from structured logs (metadata only, ADR-027 §2.5), and only the objective and source paths enter the child: no transcript, memory or bundle.
- **Ceilings.** 30 seconds covering both source admission and execution, 32,768 tokens (stopping before the next read or request once exhausted), 16 model requests and tool calls, 7 tool rounds, and at most 4 Scout runs and direct archive reads combined per parent turn. File admission and pinned reads run on blocking worker threads. Parent cancellation or deadline expiry stops waiting for an in-flight filesystem call and skips the remaining admission sources. Model requests, including the final summary, honor both the parent and tool emergency-stop policies while awaiting a reply.
- **Result.** The same `SubAgentReportV1`, deterministically bounded across every field before it reaches the parent so both the serialized JSON and the tool's rendered report stay within 32 KiB and the parent's `max_tool_result_chars` (before any optional parent HMAC tool-receipt suffix is appended). Its summary records refused calls (with overflow count when capped), runs under the child's run-scoped principal (`agent_alias = run_ref`, `parent_agent_alias = parent`), and never attaches an advisor label. Reaching the round ceiling always ends `timed_out`, whether the closing summary is JSON or plain prose.

The parent can request multiple Scout calls or archive reads in one model response. With `parallel_tools` enabled, an approval-free batch runs concurrently. The four-slot limit and aggregate admission budget of 65,536 tokens and 32 actions span the foreground turn, including any new admissions after user steering. Each actual provider attempt reserves allowance before dispatch. A complete usage report settles its reservation. Unknown usage, cancellation and failed attempts consume the reserved allowance. These limits govern local admission; the upstream provider reports actual billing.

A child can report progress alongside an ordinary native read. A terminal request and a tool call in the same reply are rejected together. The run retains up to two typed observations about admitted sources and includes them in its terminal report. A standalone partial finding, missing context, or a blocker ends the run with an incomplete report so the foreground parent can act on the evidence gap. A child can request cancellation or a tools-free closing report using the evidence already gathered. These requests are handled by the runtime without a parent-model decision.

When user steering is queued, a child checks with the foreground parent before starting another read or model request. It stops with one report containing any captured findings and its original run reference. The foreground parent receives the user's correction and the report at the tool-batch boundary. It interprets the correction and decides whether to admit follow-up work under the same turn budget. A child keeps its original assignment and sources. The parent can also cancel in-flight children. Raw child tool output and user steering text stay outside the child control path.

## Recall

Set `recall = true` in the agent configuration to let the parent call `episode_read` with `mode = "archive_times"`. The default is off. This mode returns timestamps directly without a child model call. Omit `mode` for ordinary episode reads.

The foreground turn must admit both `reasoning_subagent` and `episode_read` without an approval prompt. The risk profile must explicitly auto-approve `episode_read`. The read requires a paired operator with a live grant for this exact chat, checked again before returning the result. The same parent lineage, active provider, cancellation and emergency stop checks apply. Each read consumes one of the four shared slots and one action, with a 30-second deadline.

For example, to check when a recent result from this chat was archived, call `episode_read` with `{"mode":"archive_times","since":"2026-11-01T00:00:00Z"}`. Only optional inclusive RFC 3339 `since` and `until` bounds are accepted alongside this mode. The result contains two timestamp lists.

- `dialogue_archived_through` gives the time of the last assistant message in each matching complete archive batch. Each watermark must still identify a persisted assistant message in the same session.
- `delegated_results_archived_at` gives the result timestamp stored in each matching completed or partial delegation Episode. Each requires an unrevoked request binding for the same operator, agent and history session, a local archive receipt, and the matching Episode. The timestamp describes the recorded result. Live execution status belongs to Tachi.

Each read examines at most eight dialogue records in the requested window and the eight newest eligible archived request bindings. Older results may be omitted. The parent receives timestamps only. Private notes, transcripts, task or request names, Episode prose, daily digests, and Soul and User Model contents stay outside this projection. Device and voice turns have no Recall access.

## Recursion

Local recursion stays denied (frozen contract D1): a v1 child cannot spawn a child: the `reasoning_subagent` admission refuses any spawning lineage deeper than the parent's root. One immutable spawn lineage (`LineageRef`, SA-9) threads L1 admission, so a child cannot reset its depth by rebuilding a registry. Independent peer communication needs its own bounded request/reply and cycle controls under ADR-027; it is not another L1 lineage. The runtime-profile `max_delegation_depth` key retired with the spawn tools: legacy files carrying it are ignored with a load warning. Cron `JobType::Agent` runs are top-level roots, not continuations of an interactive parent's lineage.

## Advisor and read-only child boundaries

1. **No parent credentials or config tree.** Model access is an opaque host-resolved binding (SA-7d); the child never holds provider keys.
2. **No ambient parent memory or write authority.** The Advisor receives only its admitted objective, not memory tools, a live parent backend, or a parent agent UUID (SA-7e/SA-17). The [Scout](#scout) receives the parent's `file_read` over the files its call designates and nothing else: it cannot acquire `memory_store`/`memory_forget`/`memory_purge`, reach the agent's own stores, or bypass device/session privacy. Suggested changes return to the parent for disposition.
3. **No channel handles.** Child construction takes no parent channel handles. Profile admission and the child tool catalog refuse `ask_user` and `escalate_to_human`. The current run returns a terminal report. Scout can return an incomplete report with a typed reason. Only the parent may decide to ask the owner.
4. **No parent-alias identity.** The child runs under a run-scoped principal (SA-13), auditable as its own actor.
5. **One parent-owned result path.** The current child returns a `SubAgentReportV1` (SA-21). ADR-027 adds bounded structured interim events and steering to the same run contract, followed by one terminal report. Raw tool streams, external messaging, and a second durable task ledger remain excluded (SA-26).

## Current limits and accepted follow-up

1. **Local recursion beyond the parent.** Structural refusal at admission, not a budget.
2. **A separate long-lived identity for the child.** Children are run-scoped principals; the long-lived personal Agent identity remains the parent's.
3. **Detached/background local children.** The retired tools' detached arms died with them; durable background work belongs to the Tachi bridge.
4. **Changing the assignment mid-run.** User steering reaches the foreground parent. Changes to an active child's objective or sources require a new admitted run.
5. **A child messaging the user directly.** User input and final wording belong to the parent (SA-7c/SA-25).

## History

- #814 and #851 retain separate settings for Scout and direct archive reads (`agents.<alias>.scout` and `agents.<alias>.recall`). Each loop invocation records its own admission in `ParentTurnGrant`.
- #197 wall 1 removed the `delegate` tool (live parent-registry handout, credential clones, channel-wired handles; its config surface retired with it).
- The #197 spawn wall removed the `spawn_subagent` tool (same-alias full-parent-inheritance child; full config clone; detached coordinator producer). The teaching sections that used to document its gates, output strings, and verification greps were deleted with the tool; the tool's own module is gone from the tree.
- The control-plane migration wall (wall 4) deleted the durable control plane itself: the `zeroclaw-coordinator` child host, the announce chain, and the `data/control_plane.db` task ledger. Its last production writer died with the spawn wall; durable task/attempt truth is Tachi's through the bridge. Legacy `control_plane.db` files stay in place, never read or rewritten, and are reported by a once-per-boot warning.
