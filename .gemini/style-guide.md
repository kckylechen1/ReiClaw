# Reviewing ReiClaw

Use the repository's [AGENTS.md](../AGENTS.md) and the issue for this PR. ReiClaw is one personal agent with a lasting identity. It remembers the owner, understands corrections, uses tools and authorized devices, delegates through Tachi, follows work to delivery and serves the same owner across devices. [ADR-029](../docs/book/src/architecture/decisions/ADR-029-personal-controller-and-task-recovery.md) sets the current recovery and attention rules.

## Review the changed behavior

Trace the actual caller to the component that owns the result. Use only the questions relevant to this diff.

- **Identity and memory.** Could a session or device see another scope's data? Can an inference overwrite an explicit decision? Check consent, revocation, privacy and what survives a restart.
- **Conversation and approvals.** After a reconnect, correction or second-window decision, does the UI show the right turn and only one result? Confirm the request and authority still match before an action runs.
- **Tools and devices.** Follow a request from Gateway to its tool or Node. Verify an unauthorized request stops before execution. Check for secrets in errors, logs and persisted output. A paired device does not inherit administrative approval rights.
- **Delegation and delivery.** Tachi owns external execution. Trace timeouts, retries and restart recovery on the original task. A lost receipt must not cause a second start. Keep approval and safety decisions visible through mute and snooze.
- **Replacement and compatibility.** Identify retained consumers, configuration, migrations and tests. Confirm the replacement runs on the production path. Separate offline evidence from live acceptance.
- **CI.** Trace a failing command to the required result. Check how a skipped job, path classification or stale cache could hide a failure.

## Report findings

Lead with the highest-impact reachable issue. Cite the changed file and line, the triggering input or sequence, the observable consequence and the smallest useful fix or regression test. Distinguish observations from assumptions. Check unsafe code, resource leaks and production error handling where the diff can cause a failure. Avoid speculative rewrites, unrelated style changes and repeated findings. If the diff has no actionable issue, say so briefly.
