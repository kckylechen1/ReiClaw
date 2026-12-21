# Character MCP server

Run one synchronous stdio process per trusted owner and agent. The process reads one JSON-RPC message per line and flushes each response to stdout.

```sh
cargo run --offline -p reiclaw-character-server -- --data-dir ./characters --owner-id alice --agent-id ani
```

Omit `--owner-id` to point directly at an existing directory containing `soul.db` and `user_model.db`. With an owner ID, files live under `owners/<id>/` inside the data directory. IDs accept ASCII letters, digits, underscores and hyphens. Give the process a private directory.

The host fixes the alias, affect policy and review authority at startup. Only use `--allow-owner-review` for a trusted owner connection. Every caller on that connection can approve permanent changes. The caller can choose a session and channel within the owner's data, so a session ID alone provides no access control.

## Turn contract

1. Call `character_turn_begin` with `session_id`, optional `channel` and an optional unique `turn_id`. Use the projected context for that turn.
2. Pass the same session, returned turn ID, `state_revision` as `expected_revision`, and complete `assistant_output` to `character_turn_end`. Display `clean_output`. A streaming client must strip markers before displaying tokens.
3. Retry an uncertain completion with the same ID. A different turn with a stale revision fails. Reload context before reconciling that turn.

The Character store owns `character_affect.db`. It retains cleaned replies for retries until `character_reset` clears that session and advances its revision. Disabled and device-bound turns pass through without reading or writing cached replies. Affect follows the agent UUID in `agent-identity.json`. Existing Soul rows and UserModel agent scopes keep their alias keys. Renaming an identity does not rewrite those records.

## Pending changes

The following are example `tools/call` parameters. Use the returned ID and matching target for owner review.

```json
{"name":"character_propose","arguments":{"target":"soul","layer":"principles","proposal":"Keep explanations concise.","rationale":"The owner asked for shorter answers."}}
```

```json
{"name":"character_propose","arguments":{"target":"user_model","kind":"preference","statement":"Prefers tea.","semantic_key":"drink","scope":"agent:ani"}}
```

```json
{"name":"character_review","arguments":{"target":"soul","id":1,"approve":true}}
```

Call `character_reflect` with no arguments for cadence, with `owner_messages` as an array of strings to prepare input, or with those messages and an `output` object containing `proposals` to queue suggestions. The host supplies model output. The server makes no network calls.
