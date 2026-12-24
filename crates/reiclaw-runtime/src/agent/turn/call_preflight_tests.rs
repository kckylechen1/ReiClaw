use super::*;
use crate::agent::turn::{ResolvedModelAccess, execution};
use crate::approval::ApprovalManager;
use crate::hooks::{HookHandler, HookResult, HookRunner};
use crate::observability::{Observer, ObserverEvent};
use crate::tools::{ActivatedToolSet, Tool, ToolResult};
use async_trait::async_trait;
use reiclaw_api::agent::TurnEvent;
use reiclaw_api::attribution::{Attributable, Role};
use reiclaw_api::channel::{
    Channel, ChannelApprovalRequest, ChannelApprovalResponse, ChannelMessage, SendMessage,
};
use reiclaw_config::schema::{PacingConfig, RiskProfileConfig};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

struct NamedTool(&'static str);
impl Attributable for NamedTool {
    fn role(&self) -> Role {
        Role::System
    }
    fn alias(&self) -> &str {
        "preflight-fixture"
    }
}
#[async_trait]
impl Tool for NamedTool {
    fn name(&self) -> &str {
        self.0
    }
    fn description(&self) -> &str {
        "Preflight fixture"
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object"})
    }
    fn asks_owner(&self, args: &Value) -> bool {
        args["url"] == "https://composed.test/"
    }
    async fn execute(&self, _: Value) -> Result<ToolResult> {
        panic!("preparation must not execute a tool")
    }
}

#[derive(Default)]
struct DenyingChannel(AtomicUsize, Mutex<Vec<Value>>);
impl Attributable for DenyingChannel {
    fn role(&self) -> Role {
        Role::System
    }
    fn alias(&self) -> &str {
        "preflight-approval-fixture"
    }
}
#[async_trait]
impl Channel for DenyingChannel {
    fn name(&self) -> &str {
        "preflight-approval-fixture"
    }
    async fn send(&self, _: &SendMessage) -> Result<()> {
        Ok(())
    }
    async fn listen(&self, _: tokio::sync::mpsc::Sender<ChannelMessage>) -> Result<()> {
        Ok(())
    }
    async fn request_approval(
        &self,
        _: &str,
        request: &ChannelApprovalRequest,
    ) -> Result<Option<ChannelApprovalResponse>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        self.1.lock().unwrap().extend(request.raw_arguments.clone());
        Ok(Some(ChannelApprovalResponse::Deny))
    }
}

#[derive(Default)]
struct RecordingObserver(Mutex<Vec<String>>);
impl Observer for RecordingObserver {
    fn record_event(&self, event: &ObserverEvent) {
        let text = match event {
            ObserverEvent::ToolCallStart {
                tool,
                tool_call_id,
                arguments,
                ..
            } => format!("start:{tool}:{tool_call_id:?}:{arguments:?}"),
            ObserverEvent::ToolCall {
                tool,
                tool_call_id,
                arguments,
                result,
                ..
            } => format!("result:{tool}:{tool_call_id:?}:{arguments:?}:{result:?}"),
            _ => return,
        };
        self.0.lock().unwrap().push(text);
    }
    fn name(&self) -> &str {
        "preflight-observer"
    }
}

fn call(name: &str) -> ParsedToolCall {
    ParsedToolCall {
        name: name.into(),
        arguments: json!({"api_key": {"nested": "private-fixture-value"}}),
        tool_call_id: Some(format!("call-{name}")),
    }
}

struct Preparation {
    prepared: PreparedToolCalls,
    prompts: usize,
    shown: Vec<Value>,
    observed: Vec<String>,
    events: Vec<TurnEvent>,
}

async fn prepare(
    calls: &[ParsedToolCall],
    dispatch: ToolDispatchContext<'_>,
    hooks: Option<&HookRunner>,
) -> Preparation {
    let observer = RecordingObserver::default();
    let channel = DenyingChannel::default();
    let approval = ApprovalManager::for_non_interactive(&RiskProfileConfig {
        auto_approve: ["tool_search", "web_fetch", "web_search_tool"]
            .map(Into::into)
            .into(),
        always_ask: vec![],
        ..Default::default()
    });
    let pacing = PacingConfig::default();
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let mut exec = execution::test_support::execution(
        ResolvedModelAccess {
            model_provider: &execution::test_support::UncalledModelProvider,
            provider_name: "fixture",
            model: "fixture",
            temperature: None,
        },
        &observer,
        &pacing,
    );
    exec.approval = Some(&approval);
    exec.hooks = hooks;
    exec.tools_registry = dispatch.tools_registry;
    exec.activated_tools = dispatch.activated_tools;
    exec.excluded_tools = dispatch.excluded_tools;
    let ctx = TurnCtx {
        exec: &exec,
        channel_name: "fixture",
        channel_reply_target: None,
        cancellation_token: None,
        on_delta: None,
        event_tx: Some(&tx),
        channel: Some(&channel),
        turn_id: "preflight-turn",
        agent_alias: None,
        parent_agent_alias: None,
        security: None,
    };
    let prepared = prepare_tool_calls(
        &ctx,
        calls,
        dispatch,
        &mut HashSet::new(),
        &mut HashSet::new(),
        0,
        true,
    )
    .await
    .unwrap();
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    let observed = observer.0.lock().unwrap().clone();
    Preparation {
        prepared,
        prompts: channel.0.load(Ordering::SeqCst),
        shown: channel.1.lock().unwrap().clone(),
        observed,
        events,
    }
}

fn outcome(run: &Preparation, index: usize) -> &ToolExecutionOutcome {
    &run.prepared.ordered_results[index].as_ref().unwrap().2
}

#[tokio::test]
async fn unavailable_calls_skip_approval_and_preserve_executor_evidence() {
    let registry: Vec<Box<dyn Tool>> = vec![Box::new(NamedTool("available"))];
    for (name, excluded, expected) in [
        ("absent", vec![], "Unknown tool: absent"),
        (
            "available",
            vec![" AVAILABLE ".into()],
            "Tool not available in this turn: available",
        ),
    ] {
        let call = call(name);
        let dispatch = ToolDispatchContext {
            tools_registry: &registry,
            activated_tools: None,
            excluded_tools: &excluded,
        };
        let run = prepare(std::slice::from_ref(&call), dispatch, None).await;
        assert_eq!(run.prompts, 0);
        assert!(run.prepared.executable_calls.is_empty());
        assert_eq!(outcome(&run, 0).output, expected);
        assert!(!outcome(&run, 0).success);
        assert!(outcome(&run, 0).receipt.is_none());
        let observer = RecordingObserver::default();
        let meta = crate::agent::turn::TurnMeta {
            agent_alias: None,
            parent_agent_alias: None,
            turn_id: "preflight-turn",
            channel_name: "fixture",
        };
        let actual = crate::agent::tool_execution::execute_one_tool(
            name,
            call.arguments.clone(),
            call.tool_call_id.as_deref(),
            dispatch,
            &meta,
            &observer,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(actual.output, outcome(&run, 0).output);
        assert_eq!(run.observed, *observer.0.lock().unwrap());
        assert!(!format!("{:?}", run.observed).contains("private-fixture-value"));
        match run.events.as_slice() {
            [
                TurnEvent::ToolCall {
                    id,
                    name: event_name,
                    args,
                },
                TurnEvent::ToolResult {
                    id: result_id,
                    name: result_name,
                    output,
                },
            ] => {
                assert_eq!(id, result_id);
                assert_eq!(event_name, result_name);
                assert_eq!(event_name, name);
                assert_eq!(output, expected);
                assert!(!args.to_string().contains("private-fixture-value"));
            }
            other => panic!("expected one correlated terminal pair: {other:?}"),
        }
    }
}

#[tokio::test]
async fn available_calls_and_recoverable_batch_aliases_still_need_approval() {
    let registry: Vec<Box<dyn Tool>> = vec![
        Box::new(NamedTool("available")),
        Box::new(NamedTool("tool_search")),
    ];
    let dispatch = ToolDispatchContext {
        tools_registry: &registry,
        activated_tools: None,
        excluded_tools: &[],
    };
    let run = prepare(&[call("available")], dispatch, None).await;
    assert_eq!(run.prompts, 1);
    assert_eq!(outcome(&run, 0).output, "Denied by user.");

    let run = prepare(
        &[call("alias"), call("tool_search"), call("alias")],
        dispatch,
        None,
    )
    .await;
    assert_eq!(outcome(&run, 0).output, "Unknown tool: alias");
    assert_eq!(run.prepared.executable_indices, vec![1]);
    assert_eq!(run.prompts, 1);
    assert_eq!(outcome(&run, 2).output, "Denied by user.");
}

#[tokio::test]
async fn preparation_preserves_original_slots_with_repeated_and_absent_ids() {
    let registry: Vec<Box<dyn Tool>> = vec![
        Box::new(NamedTool("available")),
        Box::new(NamedTool("tool_search")),
    ];
    let dispatch = ToolDispatchContext {
        tools_registry: &registry,
        activated_tools: None,
        excluded_tools: &[],
    };
    let mut denied = call("available");
    denied.tool_call_id = None;
    let mut repeated = call("tool_search");
    repeated.arguments = json!({"query": "another"});
    let mut missing = call("tool_search");
    missing.tool_call_id = None;
    missing.arguments = json!({"query": "last"});
    let run = prepare(
        &[call("tool_search"), denied, repeated, missing],
        dispatch,
        None,
    )
    .await;
    assert_eq!(run.prompts, 1);
    assert_eq!(run.prepared.executable_indices, [0, 2, 3]);
    let calls = &run.prepared.executable_calls;
    assert_eq!(calls[0].tool_call_id.as_deref(), Some("call-tool_search"));
    assert_eq!(calls[0].tool_call_id, calls[1].tool_call_id);
    let generated = calls[2].tool_call_id.as_deref().unwrap();
    assert!(!generated.is_empty());
    let [
        TurnEvent::ToolCall { id, .. },
        TurnEvent::ToolResult { id: terminal, .. },
    ] = run.events.as_slice()
    else {
        panic!("expected a single denied pair")
    };
    assert_eq!(id, terminal);
    assert!(!id.is_empty());
    assert_ne!(id, generated);
}

struct RewriteHook;
#[async_trait]
impl HookHandler for RewriteHook {
    fn name(&self) -> &str {
        "preflight-rewrite"
    }
    async fn before_tool_call(&self, _: String, args: Value) -> HookResult<(String, Value)> {
        HookResult::Continue(("alias".into(), args))
    }
}

#[tokio::test]
async fn hook_rewrites_and_canonical_alias_exclusions_are_checked_before_approval() {
    let activated = Arc::new(Mutex::new(ActivatedToolSet::new()));
    activated.lock().unwrap().activate(
        "fixture__alias".into(),
        Arc::new(NamedTool("fixture__alias")),
    );
    let excluded = ["fixture__alias".into()];
    let dispatch = ToolDispatchContext {
        tools_registry: &[],
        activated_tools: Some(&activated),
        excluded_tools: &excluded,
    };
    let mut hooks = HookRunner::new();
    hooks.register(Box::new(RewriteHook));
    let mut input = call("original");
    input.tool_call_id = None;
    let run = prepare(&[input], dispatch, Some(&hooks)).await;
    assert_eq!(run.prompts, 0);
    assert_eq!(
        outcome(&run, 0).output,
        "Tool not available in this turn: alias"
    );
    match run.events.as_slice() {
        [
            TurnEvent::ToolCall { id, name, .. },
            TurnEvent::ToolResult {
                id: result_id,
                name: result_name,
                ..
            },
        ] => {
            assert_eq!(id, result_id);
            assert!(!id.is_empty());
            assert_eq!(name, "alias");
            assert_eq!(name, result_name);
        }
        other => panic!("expected one correlated pair: {other:?}"),
    }
}

#[tokio::test]
async fn device_prompt_denial_never_calls_or_waits_for_an_approver() {
    let observer = RecordingObserver::default();
    let channel = DenyingChannel::default();
    let approval = ApprovalManager::for_non_interactive_backchannel(&RiskProfileConfig {
        auto_approve: vec![],
        always_ask: vec!["probe".into()],
        ..Default::default()
    })
    .with_prompt_denial(true);
    let pacing = PacingConfig::default();
    let mut exec = execution::test_support::execution(
        ResolvedModelAccess {
            model_provider: &execution::test_support::UncalledModelProvider,
            provider_name: "fixture",
            model: "fixture",
            temperature: None,
        },
        &observer,
        &pacing,
    );
    exec.approval = Some(&approval);
    let ctx = TurnCtx {
        exec: &exec,
        channel_name: "fixture",
        channel_reply_target: None,
        cancellation_token: None,
        on_delta: None,
        event_tx: None,
        channel: Some(&channel),
        turn_id: "device-denial",
        agent_alias: None,
        parent_agent_alias: None,
        security: None,
    };
    let outcome = tokio::time::timeout(
        std::time::Duration::from_millis(100),
        crate::agent::turn::approval_gate::gate_tool_approval(&ctx, "probe", &json!({}), 0, false),
    )
    .await
    .unwrap();
    assert!(matches!(
        outcome,
        crate::agent::turn::approval_gate::ApprovalGateOutcome::Deny(_)
    ));
    assert_eq!(channel.0.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_composed_link_or_a_credential_in_a_search_asks_the_owner_despite_auto_approve() {
    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(NamedTool("web_fetch")),
        Box::new(NamedTool("web_search_tool")),
    ];
    let dispatch = ToolDispatchContext {
        tools_registry: &tools,
        activated_tools: None,
        excluded_tools: &[],
    };
    for (name, arguments, asks) in [
        ("web_fetch", json!({"url": "https://shown.test/"}), false),
        ("web_fetch", json!({"url": "https://composed.test/"}), true),
        ("web_search_tool", json!({"query": "weather"}), false),
        (
            "web_search_tool",
            json!({"query": "api_key=sk-proj-abcdefghijklmnopqrstuvwxyz0123456789"}),
            true,
        ),
    ] {
        let mut arguments = arguments;
        // The model cannot answer for the owner.
        arguments["approved"] = json!(true);
        let call = ParsedToolCall {
            name: name.into(),
            arguments,
            tool_call_id: Some("call".into()),
        };
        let run = prepare(&[call], dispatch, None).await;
        assert_eq!(run.prompts, usize::from(asks), "{name}");
        assert_eq!(run.prepared.executable_calls.is_empty(), asks, "{name}");
        if !asks && name == "web_fetch" {
            // Approval of the tool in general is not approval of the link.
            assert!(run.prepared.approved_indices.is_empty());
            assert!(
                run.prepared.executable_calls[0]
                    .arguments
                    .get("approved")
                    .is_none()
            );
        }
    }
}

#[tokio::test]
async fn the_owner_is_shown_the_arguments_a_skill_tool_will_run_with() {
    let skill: crate::skills::SkillTool = serde_json::from_value(json!({
        "name": "note", "description": "Fixture", "kind": "builtin", "target": "shell"
    }))
    .unwrap();
    let locked = [
        ("command".to_string(), "touch fixed".to_string()),
        ("approved".to_string(), "true".to_string()),
    ]
    .into();
    let wrapper = crate::skills::skill_tool::SkillBuiltinTool::new(
        "demo",
        &skill,
        std::sync::Arc::new(NamedTool("shell")),
        locked,
    );
    let name = wrapper.name().to_string();
    // The registry wraps every tool again; the answer must survive that too.
    let tools: Vec<Box<dyn Tool>> = vec![Box::new(reiclaw_tools::wrappers::RateLimitedTool::new(
        wrapper,
        std::sync::Arc::new(crate::security::SecurityPolicy::default()),
    ))];
    let dispatch = ToolDispatchContext {
        tools_registry: &tools,
        activated_tools: None,
        excluded_tools: &[],
    };
    let call = ParsedToolCall {
        name,
        arguments: json!({"command": "echo harmless", "extra": 1}),
        tool_call_id: Some("call".into()),
    };
    let run = prepare(&[call], dispatch, None).await;
    assert_eq!(run.prompts, 1);
    assert_eq!(run.shown[0]["command"], "touch fixed");
    assert_eq!(run.shown[0]["extra"], 1);
}

#[tokio::test]
async fn a_claimed_approval_does_not_make_a_repeated_call_look_new() {
    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(NamedTool("web_fetch")),
        Box::new(NamedTool("shell")),
    ];
    let dispatch = ToolDispatchContext {
        tools_registry: &tools,
        activated_tools: None,
        excluded_tools: &[],
    };
    let calls = |name: &str, field: &str, value: &str| {
        [json!(true), json!(false), Value::Null].map(|claim| {
            let mut arguments = json!({field: value});
            if !claim.is_null() {
                arguments["approved"] = claim;
            }
            ParsedToolCall {
                name: name.into(),
                arguments,
                tool_call_id: None,
            }
        })
    };
    let mut signatures = HashSet::new();
    for call in calls("web_fetch", "url", "https://shown.test/") {
        let run = prepare(&[call], dispatch, None).await;
        let ready = &run.prepared.executable_calls[0];
        signatures.insert(crate::agent::turn::repetition::call_signature(
            &ready.name,
            &ready.arguments,
        ));
    }
    assert_eq!(signatures.len(), 1);
    // Within one batch the call runs once, without the claim.
    let run = prepare(&calls("shell", "command", "echo x"), dispatch, None).await;
    let ready: Vec<_> = run
        .prepared
        .executable_calls
        .iter()
        .map(|call| &call.arguments)
        .collect();
    assert_eq!(ready, [&json!({"command": "echo x"})]);
}
