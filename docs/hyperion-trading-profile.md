# Hyperion copilot read profile

The [risk profile fragment](./hyperion-trading-profile.toml) covers the read
queries in [#473](https://github.com/kckylechen1/ReiClaw/issues/473).
It creates no agent, job, connection or approval. Keep it unbound until the
owner has verified the server and the effective agent policy.

| Question | MCP tool | Required action |
| --- | --- | --- |
| How exposed is the portfolio? | `hapi-edge__hapi_risk` | `portfolio_exposure` |
| Which events arrived since the saved cursor? | `hapi-edge__hapi_risk` | `events_since` |
| What is the market regime? | `hapi-edge__hapi_market` | `regime` |
| How does the instrument compare with peers? | `hapi-edge__hapi_scanner` | `peer_relative` |

## Check both permission boundaries

1. **Hyperion controls actions.** Require a dedicated hapi-edge server running
   with `HAPI_TOOL_PROFILE=quant_qa_read_only`. Verify the deployed catalog and
   its call-time action check. A tool description or read-only hint is
   insufficient. Keep the bundle disconnected if the profile is unknown,
   broader (including `copilot`) or missing the required reads.
2. **ReiClaw controls tool names.** Bind the intended alias to
   `risk_profile = "hyperion_trading"` and a single approved MCP bundle
   containing only that server, named `hapi-edge`. Check the effective profile
   after any card override. Use an agent without skill tools, which are
   registered separately. Keep `explicit_only` in both loading modes.
   `tool_search` resolves admitted tools when deferred loading is enabled.
3. **Keep approval separate.** The example uses supervised mode with no
   automatic approvals. Calls that need a decision must have an approver.
   An unattended job cannot rely on this fragment to grant approval.

The four queries are the required minimum. Each tool accepts an `action`
argument. ReiClaw admits the entire tool, so all reads allowed by Hyperion on
that tool are in scope. At Hyperion revision `6969c34047f4` this amounts to
27 reads across the three tools. Check the deployed version against
`docs/Spec/tool_authority_catalog.v1.quant_qa_exact_set.json` and the
`AllowsToolAction` check in `internal/mcpserver/facades.go` before use.

The fragment grants no local shell, file edits, memory tools or delegation.
Keep owner feedback (`event_feedback`), thesis writes, position proposals
and intent confirmation outside this profile. Hyperion owns events and
execution. Trading records stay with Hypermem and Tachi.

## Offline check

The `hyperion_trading_profile_limits_eager_and_deferred_tools` test in
`crates/reiclaw-runtime/src/tools/provider_wire_budget.rs` loads the fragment
and a local MCP fixture. It checks the exposed tool names, deferred lookup
and approval requirements. It cannot verify a deployed Hyperion server,
event delivery or owner feedback.
