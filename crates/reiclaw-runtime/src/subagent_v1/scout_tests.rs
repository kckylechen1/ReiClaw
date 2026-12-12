//! Scout confinement tests through the parent and child tool loops.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use reiclaw_api::agent::TurnEvent;
use reiclaw_api::attribution::{Attributable, ModelProviderKind, ProviderKind, Role, ToolKind};
use reiclaw_api::ingress::{IngressContext, TurnOrigin};
use reiclaw_api::model_provider::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ProviderCapabilities, TokenUsage,
    ToolCall,
};
use reiclaw_api::policy::ToolOperation;
use reiclaw_api::subagent_v1::SubAgentBudgetV1;
use reiclaw_api::tool::{Tool, ToolResult};
use reiclaw_config::autonomy::AutonomyLevel;
use reiclaw_config::schema::{
    AliasedAgentConfig, Config, EstopConfig, MultimodalConfig, PacingConfig, RiskProfileConfig,
};
use reiclaw_policy::SecurityPolicy;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::agent::confined_loop::ConfinedLoopSpec;
use crate::agent::loop_::{
    LoopKnobs, ResolvedAgentExecution, ResolvedIo, ResolvedModelAccess, ResolvedRuntimeKnobs,
    ToolLoop, is_tool_loop_cancelled, run_tool_call_loop_with_security,
};
use crate::approval::{ApprovalManager, ApprovalRequirement};
use crate::hooks::HookRunner;
use crate::observability::NoopObserver;
use crate::security::estop::EstopState;
use crate::subagent_v1::{
    LineageRef, ParentRunRef, REASONING_DESCRIPTION, ReasoningSubagentTool, render_report,
};
use crate::tools::{ArcToolRef, FileReadTool, PathGuardedTool, RateLimitedTool};

struct ScriptedProvider {
    responses: Mutex<VecDeque<ChatResponse>>,
    repeat: bool,
    seen_tools: Mutex<Vec<Vec<String>>>,
    seen_messages: Mutex<Vec<Vec<ChatMessage>>>,
    calls: AtomicUsize,
    steering: Mutex<Option<(usize, mpsc::Sender<String>)>>,
}

impl ScriptedProvider {
    fn new(responses: Vec<ChatResponse>) -> Arc<Self> {
        Self::script(responses, false)
    }

    fn repeating(response: ChatResponse) -> Arc<Self> {
        Self::script(vec![response], true)
    }

    fn script(responses: Vec<ChatResponse>, repeat: bool) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses.into()),
            repeat,
            seen_tools: Mutex::default(),
            seen_messages: Mutex::default(),
            calls: AtomicUsize::new(0),
            steering: Mutex::default(),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn tool_names_seen(&self) -> Vec<Vec<String>> {
        self.seen_tools.lock().clone()
    }

    fn messages_seen(&self) -> Vec<Vec<ChatMessage>> {
        self.seen_messages.lock().clone()
    }
}

#[async_trait]
impl ModelProvider for ScriptedProvider {
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            native_tool_calling: true,
            vision: true,
            ..ProviderCapabilities::default()
        }
    }

    async fn chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: Option<f64>,
    ) -> anyhow::Result<String> {
        Ok(String::new())
    }

    async fn chat(
        &self,
        request: ChatRequest<'_>,
        _model: &str,
        _temperature: Option<f64>,
    ) -> anyhow::Result<ChatResponse> {
        if let Some(tools) = request.tools {
            self.seen_tools
                .lock()
                .push(tools.iter().map(|tool| tool.name.clone()).collect());
        }
        self.seen_messages.lock().push(request.messages.to_vec());
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let mut steering = self.steering.lock();
        if steering
            .as_ref()
            .is_some_and(|(trigger, _)| *trigger == call)
            && let Some((_, tx)) = steering.take()
        {
            let _ = tx.try_send("steer: try running a third scout".to_string());
        }
        let mut responses = self.responses.lock();
        match responses.pop_front() {
            Some(response) => {
                if self.repeat {
                    responses.push_back(response.clone());
                }
                Ok(response)
            }
            None => Ok(final_text("done")),
        }
    }
}

impl Attributable for ScriptedProvider {
    fn role(&self) -> Role {
        Role::Provider(ProviderKind::Model(ModelProviderKind::Custom))
    }

    fn alias(&self) -> &str {
        "scout-test"
    }
}

fn call_id() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!("call-{}", NEXT.fetch_add(1, Ordering::SeqCst))
}

fn tool_call(name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: call_id(),
        name: name.to_string(),
        arguments: arguments.to_string(),
        extra_content: None,
    }
}

const SCRIPT_USAGE: TokenUsage = TokenUsage {
    input_tokens: Some(50),
    output_tokens: Some(10),
    cached_input_tokens: None,
};

fn response(tool_calls: Vec<ToolCall>) -> ChatResponse {
    ChatResponse {
        text: None,
        tool_calls,
        usage: Some(SCRIPT_USAGE),
        reasoning_content: None,
    }
}

fn call(name: &str, arguments: Value) -> ChatResponse {
    response(vec![tool_call(name, arguments)])
}

fn final_text(text: &str) -> ChatResponse {
    ChatResponse {
        text: Some(text.to_string()),
        tool_calls: Vec::new(),
        usage: Some(SCRIPT_USAGE),
        reasoning_content: None,
    }
}

fn report_text(summary: &str) -> String {
    json!({ "summary": summary }).to_string()
}

fn completed(summary: &str) -> ChatResponse {
    final_text(&report_text(summary))
}

fn read_args(path: &Path) -> Value {
    json!({ "path": path })
}

fn read_call(path: &Path) -> ChatResponse {
    call(SCOUT_READ_TOOL, read_args(path))
}

fn scout_call(objective: &str, sources: &[impl AsRef<Path>]) -> Value {
    let paths: Vec<_> = sources.iter().map(AsRef::as_ref).collect();
    json!({ "objective": objective, "mode": "scout", "sources": paths })
}

fn spawn_call(objective: &str, sources: &[impl AsRef<Path>]) -> ChatResponse {
    call(ReasoningSubagentTool::NAME, scout_call(objective, sources))
}

fn closing_script(path: &Path, closing: ChatResponse) -> Arc<ScriptedProvider> {
    ScriptedProvider::new((0..7).map(|_| read_call(path)).chain([closing]).collect())
}

struct FakeTool {
    name: &'static str,
    operation: Option<ToolOperation>,
    calls: Arc<AtomicUsize>,
    completed: Option<Arc<AtomicUsize>>,
    hang: Option<Duration>,
    inflight: Option<Arc<AtomicBool>>,
    reply: Option<String>,
}

struct InFlight(Arc<AtomicBool>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[async_trait]
impl Tool for FakeTool {
    fn name(&self) -> &str {
        self.name
    }

    fn operation(&self) -> Option<ToolOperation> {
        self.operation
    }

    fn description(&self) -> &str {
        "test tool"
    }

    fn parameters_schema(&self) -> Value {
        json!({"type": "object"})
    }

    async fn execute(&self, _args: Value) -> anyhow::Result<ToolResult> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let _inflight = self.inflight.as_ref().map(|flag| {
            flag.store(true, Ordering::SeqCst);
            InFlight(Arc::clone(flag))
        });
        if let Some(hang) = self.hang {
            tokio::time::sleep(hang).await;
        }
        if let Some(completed) = &self.completed {
            completed.fetch_add(1, Ordering::SeqCst);
        }
        Ok(ToolResult::ok(
            self.reply
                .clone()
                .unwrap_or_else(|| format!("{} ran", self.name)),
        ))
    }
}

impl Attributable for FakeTool {
    fn role(&self) -> Role {
        Role::Tool(ToolKind::Search)
    }

    fn alias(&self) -> &str {
        self.name
    }
}

impl FakeTool {
    fn new(name: &'static str, operation: Option<ToolOperation>) -> Self {
        Self {
            name,
            operation,
            calls: Arc::default(),
            completed: None,
            hang: None,
            inflight: None,
            reply: None,
        }
    }

    fn read() -> Self {
        Self::new(SCOUT_READ_TOOL, Some(ToolOperation::Read))
    }
}

fn fake(name: &'static str, operation: Option<ToolOperation>) -> (Arc<dyn Tool>, Arc<AtomicUsize>) {
    counted(FakeTool::new(name, operation))
}

fn counted(tool: FakeTool) -> (Arc<dyn Tool>, Arc<AtomicUsize>) {
    let calls = Arc::clone(&tool.calls);
    (Arc::new(tool), calls)
}

const DECOYS: &[(&str, Option<ToolOperation>)] = &[
    ("shell", Some(ToolOperation::Act)),
    ("file_write", Some(ToolOperation::Act)),
    ("glob_search", Some(ToolOperation::Read)),
    ("session_search", Some(ToolOperation::Read)),
    ("episode_read", Some(ToolOperation::Read)),
    ("memory_recall", None),
    ("tool_search", None),
    ("tachi_start", Some(ToolOperation::Act)),
    ("content_search", None),
    ("server__leak", Some(ToolOperation::Read)),
];

fn profile() -> RiskProfileConfig {
    parent_profile(&["file_read"])
}

fn parent_profile(auto_approve: &[&str]) -> RiskProfileConfig {
    let mut approved = vec!["reasoning_subagent".to_string()];
    approved.extend(auto_approve.iter().map(|tool| tool.to_string()));
    RiskProfileConfig {
        level: AutonomyLevel::Supervised,
        workspace_only: true,
        auto_approve: approved,
        ..RiskProfileConfig::default()
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    workspace: PathBuf,
    security: Arc<SecurityPolicy>,
}

impl Fixture {
    fn with_profile(profile: RiskProfileConfig) -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).expect("workspace");
        Self {
            security: Arc::new(SecurityPolicy::from_risk_profile(&profile, &workspace)),
            _dir: dir,
            workspace,
        }
    }

    fn new() -> Self {
        Self::with_profile(profile())
    }

    fn with_notes() -> (Self, PathBuf) {
        let fixture = Self::new();
        let notes = fixture.write("notes.md", "fact");
        (fixture, notes)
    }

    fn write(&self, relative: &str, content: impl AsRef<[u8]>) -> PathBuf {
        write_file(self.path(relative), content)
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.workspace.join(relative)
    }

    fn scout(&self, child: &Arc<ScriptedProvider>) -> ReasoningSubagentTool {
        ReasoningSubagentTool::new(test_config(), "parent", Arc::clone(&self.security))
            .with_scout(true)
            .with_scout_model_provider(child.clone())
    }

    fn registry(&self, child: &Arc<ScriptedProvider>) -> Vec<Box<dyn Tool>> {
        fake_read_registry(self.scout(child))
    }

    async fn run(&self, registry: &[Box<dyn Tool>], source: &Path) -> ParentOutcome {
        self.run_with(registry, source, ParentOptions::default())
            .await
    }

    async fn run_with(
        &self,
        registry: &[Box<dyn Tool>],
        source: &Path,
        options: ParentOptions<'_>,
    ) -> ParentOutcome {
        run_turn(&self.security, registry, source, options).await
    }

    fn designate(&self, path: &Path) -> Result<PinnedFileTarget, String> {
        designate_source(
            &Config::default(),
            "parent",
            &self.security,
            &path.to_string_lossy(),
        )
    }

    fn pinned_read(&self, inner: Arc<dyn Tool>, target: PinnedFileTarget) -> ScoutReadTool {
        ScoutReadTool {
            inner,
            sources: Arc::from([target]),
            security: Arc::clone(&self.security),
            extra_estop: None,
            meter: Arc::new(ChildMeter::in_pool(Arc::default(), SCOUT_BUDGET).unwrap()),
        }
    }
}

fn write_file(path: PathBuf, content: impl AsRef<[u8]>) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).expect("parent dir");
    std::fs::write(&path, content).expect("file");
    path
}

fn test_config() -> Arc<Config> {
    let mut config = Config::default();
    config.agents.insert(
        "parent".to_string(),
        AliasedAgentConfig {
            scout: true,
            ..AliasedAgentConfig::default()
        },
    );
    Arc::new(config)
}

fn wrapped_read<T: Tool + 'static>(inner: T, security: &Arc<SecurityPolicy>) -> Arc<dyn Tool> {
    Arc::new(RateLimitedTool::new(
        PathGuardedTool::new(inner, Arc::clone(security)),
        Arc::clone(security),
    ))
}

fn guarded_read(security: &Arc<SecurityPolicy>) -> (Arc<dyn Tool>, Arc<AtomicUsize>) {
    let (inner, calls) = counted(FakeTool::read());
    (wrapped_read(ArcToolRef(inner), security), calls)
}

fn real_read(security: &Arc<SecurityPolicy>) -> Arc<dyn Tool> {
    Arc::new(FileReadTool::new(Arc::clone(security)))
}

fn guarded_real_read(security: &Arc<SecurityPolicy>) -> Arc<dyn Tool> {
    wrapped_read(FileReadTool::new(Arc::clone(security)), security)
}

fn parent_registry(read: Arc<dyn Tool>, spawn: ReasoningSubagentTool) -> Vec<Box<dyn Tool>> {
    vec![
        Box::new(ArcToolRef(read)),
        Box::new(ArcToolRef(Arc::new(spawn))),
    ]
}

fn fake_read_registry(spawn: ReasoningSubagentTool) -> Vec<Box<dyn Tool>> {
    parent_registry(Arc::new(FakeTool::read()), spawn)
}

struct ParentOutcome {
    result: anyhow::Result<String>,
    events: Vec<TurnEvent>,
}

struct ParentOptions<'a> {
    approval: Option<&'a ApprovalManager>,
    hooks: Option<&'a HookRunner>,
    excluded_tools: &'a [String],
    cancellation_token: Option<CancellationToken>,
    origin: TurnOrigin,
    max_result_chars: usize,
    max_iterations: usize,
}

impl Default for ParentOptions<'_> {
    fn default() -> Self {
        static APPROVAL: LazyLock<ApprovalManager> =
            LazyLock::new(|| ApprovalManager::from_risk_profile(&profile()));
        Self {
            approval: Some(&APPROVAL),
            hooks: None,
            excluded_tools: &[],
            cancellation_token: None,
            origin: TurnOrigin::Interactive,
            max_result_chars: 16_000,
            max_iterations: 6,
        }
    }
}

fn parent_loop<'a>(
    provider: &'a dyn ModelProvider,
    registry: &'a [Box<dyn Tool>],
    history: &'a mut Vec<ChatMessage>,
    event_tx: mpsc::Sender<TurnEvent>,
    options: ParentOptions<'a>,
) -> ToolLoop<'a> {
    static PACING: LazyLock<PacingConfig> = LazyLock::new(PacingConfig::default);
    static MULTIMODAL: LazyLock<MultimodalConfig> = LazyLock::new(MultimodalConfig::default);
    static KNOBS: LazyLock<LoopKnobs> = LazyLock::new(LoopKnobs::default);
    ToolLoop {
        exec: ResolvedAgentExecution::resolve(
            ResolvedModelAccess {
                model_provider: provider,
                provider_name: "stub.test",
                model: "parent-model",
                temperature: None,
            },
            ResolvedIo {
                tools_registry: registry,
                observer: &NoopObserver,
                silent: true,
                approval: options.approval,
                multimodal_config: &MULTIMODAL,
                config: None,
                hooks: options.hooks,
                activated_tools: None,
                receipt_generator: None,
            },
            ResolvedRuntimeKnobs {
                max_tool_iterations: options.max_iterations,
                excluded_tools: options.excluded_tools,
                dedup_exempt_tools: &[],
                pacing: &PACING,
                strict_tool_parsing: false,
                parallel_tools: false,
                max_tool_result_chars: options.max_result_chars,
                keep_tool_context_turns: usize::MAX,
                context_token_budget: 0,
                knobs: &KNOBS,
            },
        ),
        history,
        channel_name: "scout_test",
        channel_reply_target: None,
        cancellation_token: options.cancellation_token,
        on_delta: None,
        shared_budget: None,
        channel: None,
        collected_receipts: None,
        event_tx: Some(event_tx),
        steering: None,
        new_messages_out: None,
        image_cache: None,
        memory: None,
        ingress: IngressContext {
            origin: options.origin,
            ..IngressContext::sub_turn()
        },
        agent_alias: Some("parent"),
        parent_agent_alias: None,
        turn_id: "parent_turn",
    }
}

fn turn_events() -> (
    mpsc::Sender<TurnEvent>,
    tokio::task::JoinHandle<Vec<TurnEvent>>,
) {
    let (tx, mut rx) = mpsc::channel(256);
    let collector = reiclaw_log::spawn!(async move {
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            events.push(event);
        }
        events
    });
    (tx, collector)
}

async fn run_parent(
    provider: &ScriptedProvider,
    registry: &[Box<dyn Tool>],
    security: &SecurityPolicy,
    options: ParentOptions<'_>,
) -> ParentOutcome {
    let (event_tx, collector) = turn_events();
    let mut history = vec![ChatMessage::user("go")];
    let result = run_tool_call_loop_with_security(
        parent_loop(provider, registry, &mut history, event_tx, options),
        Some(security),
    )
    .await;
    ParentOutcome {
        result,
        events: collector.await.expect("event collector"),
    }
}

async fn run_turn(
    security: &SecurityPolicy,
    registry: &[Box<dyn Tool>],
    source: &Path,
    options: ParentOptions<'_>,
) -> ParentOutcome {
    let parent = ScriptedProvider::new(vec![
        spawn_call("find the fact", &[source]),
        final_text("done"),
    ]);
    run_parent(&parent, registry, security, options).await
}

fn report_from_output(output: &str) -> Value {
    let json = output
        .split("[SubAgentReportV1]\n")
        .nth(1)
        .expect("report JSON");
    serde_json::from_str(json.trim()).expect("the report parses")
}

fn spawn_outputs(events: &[TurnEvent]) -> impl Iterator<Item = &str> {
    events.iter().filter_map(|event| match event {
        TurnEvent::ToolResult { name, output, .. } if name == ReasoningSubagentTool::NAME => {
            Some(output.as_str())
        }
        _ => None,
    })
}

impl ParentOutcome {
    fn output(&self) -> &str {
        spawn_outputs(&self.events)
            .next()
            .expect("the spawn answered")
    }

    fn report(&self) -> Value {
        report_from_output(self.output())
    }

    fn finished(&self) {
        self.result.as_ref().expect("the parent turn completes");
    }
}

fn assert_summary(report: &Value, status: &str, text: &str) {
    assert_eq!(report["status"], status);
    assert!(
        report["summary"].as_str().unwrap().contains(text),
        "{report}"
    );
}

fn assert_refused(outcome: &ParentOutcome, message: &str, child: &ScriptedProvider) {
    let output = outcome.output();
    assert!(output.contains(message), "{output}");
    assert_eq!(child.calls(), 0);
}

fn join_messages(messages: &[ChatMessage]) -> String {
    messages
        .iter()
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn tool_content(messages: &[ChatMessage]) -> String {
    let tool = messages
        .iter()
        .find(|message| message.role == "tool")
        .expect("tool message");
    let envelope: Value = serde_json::from_str(&tool.content).unwrap();
    envelope["content"].as_str().unwrap().to_owned()
}

fn no_approval_card(events: &[TurnEvent]) -> bool {
    !events
        .iter()
        .any(|event| matches!(event, TurnEvent::ApprovalRequest { .. }))
}

async fn wait_until(flag: &AtomicBool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !flag.load(Ordering::SeqCst) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the read never became in flight"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn scout_reads_only_the_designated_files_through_the_real_loop() {
    let fixture = Fixture::new();
    let notes = fixture.write("notes.md", "the designated fact");
    let other = fixture.write("other.md", "NOT DESIGNATED");
    let memory = fixture.write("MEMORY.md", "PRIVATE MEMORY");
    fixture.write("memory/2026-11-30.md", "PRIVATE DAILY MEMORY");
    let soul = fixture.write("SOUL.md", "PRIVATE SOUL");
    let child = ScriptedProvider::new(vec![
        read_call(&notes),
        read_call(&other),
        read_call(&memory),
        read_call(&soul),
        response(
            DECOYS
                .iter()
                .map(|(name, _)| tool_call(name, read_args(&notes)))
                .chain([tool_call(
                    ReasoningSubagentTool::NAME,
                    scout_call("spawn a grandchild", &[&notes]),
                )])
                .collect(),
        ),
        completed("found the designated fact"),
    ]);
    let (read, reads) = guarded_read(&fixture.security);
    let mut registry = parent_registry(read, fixture.scout(&child));
    let decoys: Vec<_> = DECOYS
        .iter()
        .map(|&(name, operation)| {
            let (tool, calls) = fake(name, operation);
            registry.insert(registry.len() - 1, Box::new(ArcToolRef(tool)));
            (name, calls)
        })
        .collect();
    let outcome = fixture.run(&registry, &notes).await;
    outcome.finished();

    assert_eq!(reads.load(Ordering::SeqCst), 1);
    for (name, calls) in decoys {
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "{name} must never run for a Scout"
        );
    }
    for tools in child.tool_names_seen() {
        assert_eq!(tools, ["file_read"]);
    }
    let first = join_messages(&child.messages_seen()[0]);
    assert!(first.contains("find the fact"));
    assert!(first.contains(notes.to_string_lossy().as_ref()));
    for withheld in [
        "NOT DESIGNATED",
        "PRIVATE MEMORY",
        "PRIVATE DAILY MEMORY",
        "PRIVATE SOUL",
    ] {
        assert!(
            !first.contains(withheld),
            "{withheld} must not reach the child: {first}"
        );
    }
    let report = outcome.report();
    assert_eq!(report["status"], "completed");
    let summary = report["summary"].as_str().unwrap();
    assert!(
        summary.starts_with("found the designated fact"),
        "{summary}"
    );
    for refusal in [
        "is not a designated source file",
        "shell x1 (Unknown tool: shell)",
        "reasoning_subagent x1 (Unknown tool: reasoning_subagent)",
    ] {
        assert!(summary.contains(refusal), "{summary}");
    }
    assert!(no_approval_card(&outcome.events));
}

#[tokio::test]
async fn protected_stores_and_out_of_policy_files_cannot_be_designated() {
    let fixture = Fixture::new();
    let outside = tempfile::tempdir().expect("outside dir");
    let sources = [
        (
            fixture.write("MEMORY.md", "PRIVATE MEMORY"),
            "agent's own stores",
        ),
        (
            fixture.write("memory/2026-11-30.md", "PRIVATE DAILY MEMORY"),
            "agent's own stores",
        ),
        (
            fixture.write("SOUL.md", "PRIVATE SOUL"),
            "agent's own stores",
        ),
        (
            write_file(outside.path().join("outside.md"), "OUTSIDE"),
            "outside the parent's path policy",
        ),
        (fixture.path("missing.md"), "is not readable"),
        (fixture.workspace.clone(), "not a regular file"),
    ];
    let child = ScriptedProvider::new(vec![]);
    let registry = fixture.registry(&child);
    for (path, reason) in sources {
        let outcome = fixture.run(&registry, &path).await;
        outcome.finished();
        assert!(no_approval_card(&outcome.events));
        assert_eq!(spawn_outputs(&outcome.events).count(), 1);
        assert_refused(&outcome, reason, &child);
    }
}

#[tokio::test]
async fn a_read_the_parent_would_have_to_approve_for_is_refused() {
    let asked = RiskProfileConfig {
        always_ask: vec!["file_read".to_string()],
        ..profile()
    };
    for profile in [parent_profile(&[]), asked] {
        let fixture = Fixture::with_profile(profile.clone());
        let child = ScriptedProvider::new(vec![]);
        let notes = fixture.write("notes.md", "fact");
        let approval = ApprovalManager::from_risk_profile(&profile);
        let outcome = fixture
            .run_with(
                &fixture.registry(&child),
                &notes,
                ParentOptions {
                    approval: Some(&approval),
                    ..ParentOptions::default()
                },
            )
            .await;
        assert_refused(&outcome, "not explicitly approval-free", &child);
    }

    let fixture = Fixture::new();
    let child = ScriptedProvider::new(vec![]);
    let notes = fixture.write("notes.md", "fact");
    let outcome = fixture
        .run_with(
            &fixture.registry(&child),
            &notes,
            ParentOptions {
                approval: None,
                ..ParentOptions::default()
            },
        )
        .await;
    assert_refused(
        &outcome,
        "does not auto-approve file_read this turn",
        &child,
    );
}

#[tokio::test]
async fn dispatch_exclusions_and_untrusted_reads_withhold_the_tool() {
    let fixture = Fixture::new();
    let child = ScriptedProvider::new(vec![]);
    let notes = fixture.write("notes.md", "fact");
    let excluded = ["file_read".to_string()];
    let outcome = fixture
        .run_with(
            &fixture.registry(&child),
            &notes,
            ParentOptions {
                excluded_tools: &excluded,
                ..ParentOptions::default()
            },
        )
        .await;
    outcome.finished();
    assert_refused(&outcome, "does not admit a file_read tool", &child);

    let (untrusted, _) = fake("file_read", None);
    let registry = parent_registry(untrusted, fixture.scout(&child));
    let outcome = fixture.run(&registry, &notes).await;
    assert_refused(&outcome, "not a trusted read", &child);

    let registry: Vec<Box<dyn Tool>> =
        vec![Box::new(FakeTool::read()), Box::new(fixture.scout(&child))];
    let outcome = fixture.run(&registry, &notes).await;
    assert_refused(&outcome, "does not admit a file_read tool", &child);
}

#[tokio::test]
async fn the_grant_mirrors_the_loop_not_the_configuration() {
    let registry: Vec<Box<dyn Tool>> = vec![
        Box::new(ArcToolRef(Arc::new(FakeTool::read()))),
        Box::new(FakeTool::new("plain", Some(ToolOperation::Read))),
    ];
    let (event_tx, _event_rx) = mpsc::channel(4);
    let mut history = Vec::new();
    let script = ScriptedProvider::new(vec![]);
    let excluded = ["file_read".to_string()];
    let loop_inputs = parent_loop(
        &script,
        &registry,
        &mut history,
        event_tx,
        ParentOptions {
            excluded_tools: &excluded,
            cancellation_token: Some(CancellationToken::new()),
            origin: TurnOrigin::Cron,
            ..ParentOptions::default()
        },
    );
    let grant = ParentTurnGrant::mint(&loop_inputs, None, None);

    assert!(grant.tool("file_read").is_none(), "excluded at dispatch");
    assert!(grant.tool("plain").is_none(), "not Arc-backed");
    assert!(grant.tool("shell").is_none());
    assert_eq!(
        grant.approval_requirement("file_read"),
        Some(ApprovalRequirement::Approved)
    );
    assert_eq!(grant.approval_requirement("shell"), None);
    assert!(!grant.hooks_configured());
    assert_eq!(grant.origin(), TurnOrigin::Cron);
    assert!(grant.child_token().is_some());
    assert_eq!(grant.model_route().provider_name, "stub.test");
}

#[tokio::test]
async fn scout_stays_closed_unless_admitted() {
    let (fixture, notes) = Fixture::with_notes();
    let closed = ReasoningSubagentTool::new(test_config(), "parent", Arc::clone(&fixture.security));
    assert_eq!(closed.description(), REASONING_DESCRIPTION);
    assert!(
        closed.parameters_schema()["properties"]
            .get("mode")
            .is_none()
    );
    let result = closed
        .execute(scout_call("find the fact", &[&notes]))
        .await
        .expect("tool answers");
    assert!(!result.success);
    let error = result.error.expect("refusal");
    assert!(error.contains("not admitted"), "{error}");

    let admitted = fixture.scout(&ScriptedProvider::new(vec![]));
    let schema = admitted.parameters_schema();
    assert_eq!(
        schema["properties"]["mode"]["enum"],
        json!(["reasoning", "scout"])
    );
    assert_eq!(
        schema["properties"]["sources"]["maxItems"],
        json!(MAX_SOURCES)
    );
    assert!(admitted.description().contains("mode = \"scout\""));
    assert_eq!(schema["required"], json!(["objective"]));
}

#[tokio::test]
async fn only_a_foreground_depth_zero_parent_turn_may_start_a_scout() {
    let (fixture, notes) = Fixture::with_notes();
    let child = ScriptedProvider::new(vec![]);
    let result = fixture
        .scout(&child)
        .execute(scout_call("find the fact", &[&notes]))
        .await
        .expect("tool answers");
    let error = result.error.expect("refusal");
    assert!(error.contains("within an agent turn"), "{error}");
    assert_eq!(child.calls(), 0);

    let registry = fixture.registry(&child);
    for origin in [TurnOrigin::SubTurn, TurnOrigin::Cron, TurnOrigin::Daemon] {
        let outcome = fixture
            .run_with(
                &registry,
                &notes,
                ParentOptions {
                    origin,
                    ..ParentOptions::default()
                },
            )
            .await;
        outcome.finished();
        assert_refused(&outcome, "foreground turns only", &child);
    }

    let lineage = LineageRef::new_root(ParentRunRef::from_opaque("root")).child();
    let registry = fake_read_registry(fixture.scout(&child).with_lineage(Some(lineage)));
    let outcome = fixture.run(&registry, &notes).await;
    assert_refused(&outcome, "depth 0", &child);
}

#[tokio::test]
async fn hooks_the_child_cannot_inherit_refuse_the_scout() {
    let fixture = Fixture::new();
    let child = ScriptedProvider::new(vec![]);
    let notes = fixture.write("notes.md", "fact");
    let outcome = fixture
        .run_with(
            &fixture.registry(&child),
            &notes,
            ParentOptions {
                hooks: Some(&HookRunner::new()),
                ..ParentOptions::default()
            },
        )
        .await;
    assert_refused(&outcome, "tool hooks", &child);
}

#[tokio::test]
async fn a_turn_may_start_at_most_four_scouts() {
    let (fixture, notes) = Fixture::with_notes();
    let child = ScriptedProvider::new(vec![
        read_call(&notes),
        completed("first"),
        read_call(&notes),
        completed("second"),
        read_call(&notes),
        completed("third"),
        read_call(&notes),
        completed("fourth"),
    ]);
    let (read, reads) = guarded_read(&fixture.security);
    let registry = parent_registry(read, fixture.scout(&child));
    let parent = ScriptedProvider::new(
        [
            "first look",
            "second look",
            "third look",
            "fourth look",
            "fifth look",
        ]
        .into_iter()
        .map(|objective| spawn_call(objective, &[&notes]))
        .chain([final_text("done")])
        .collect(),
    );
    let outcome = run_parent(
        &parent,
        &registry,
        &fixture.security,
        ParentOptions::default(),
    )
    .await;
    outcome.finished();

    let outputs: Vec<_> = spawn_outputs(&outcome.events).collect();
    assert_eq!(outputs.len(), SPAWNS_PER_TURN + 1);
    assert!(
        outputs[..4]
            .iter()
            .all(|output| output.contains("[completed]"))
    );
    assert!(outputs[4].contains("scout budget used"), "{}", outputs[4]);
    assert_eq!(child.calls(), 8, "four Scouts of two model calls each");
    assert_eq!(reads.load(Ordering::SeqCst), 4);
    assert!(no_approval_card(&outcome.events));
}

fn tight(seconds: u64, tokens: u64, actions: u32) -> SubAgentBudgetV1 {
    SubAgentBudgetV1 {
        time_limit_secs: seconds,
        max_tokens: tokens,
        max_actions: actions,
    }
}

#[tokio::test]
async fn the_action_ceiling_ends_the_run() {
    let (fixture, notes) = Fixture::with_notes();
    let child = ScriptedProvider::repeating(read_call(&notes));
    let (read, reads) = guarded_read(&fixture.security);
    let spawn = fixture
        .scout(&child)
        .with_scout_budget(tight(30, 32_768, 6));
    let registry = parent_registry(read, spawn);
    let outcome = fixture.run(&registry, &notes).await;
    outcome.finished();
    assert_eq!(child.calls(), 3);
    assert_eq!(reads.load(Ordering::SeqCst), 3);
    let report = outcome.report();
    assert_summary(&report, "timed_out", "budget exhausted");
    assert_eq!(report["usage"]["actions"], 6);
}

#[tokio::test]
async fn the_round_ceiling_is_a_timeout_not_a_lost_report() {
    let (fixture, notes) = Fixture::with_notes();
    let child = closing_script(&notes, completed("still reading"));
    let (read, reads) = guarded_read(&fixture.security);
    let registry = parent_registry(read, fixture.scout(&child));
    let outcome = fixture.run(&registry, &notes).await;
    outcome.finished();
    assert_eq!(reads.load(Ordering::SeqCst), 7);
    assert_eq!(child.calls(), 8);
    let report = outcome.report();
    assert_eq!(report["status"], "timed_out");
    let summary = report["summary"].as_str().unwrap();
    assert!(
        summary.starts_with("tool-round ceiling reached; last summary: still reading"),
        "{summary}"
    );
}

/// Freeze the tool's policy after the closing request has passed dispatch.
struct StopDuringSummary {
    notes: PathBuf,
    tool_state: PathBuf,
    calls: AtomicUsize,
    return_immediately: bool,
}

#[async_trait]
impl ModelProvider for StopDuringSummary {
    fn supports_native_tools(&self) -> bool {
        true
    }

    async fn chat_with_system(
        &self,
        _: Option<&str>,
        _: &str,
        _: &str,
        _: Option<f64>,
    ) -> anyhow::Result<String> {
        anyhow::bail!("expected a structured request")
    }

    async fn chat(
        &self,
        request: ChatRequest<'_>,
        _: &str,
        _: Option<f64>,
    ) -> anyhow::Result<ChatResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let host = "summary.scout-test.invalid";
        // Like a reliable provider, the actual attempt supplies the hostname.
        reiclaw_api::check_tool_loop_estop_host(Some(host))
            .map_err(reiclaw_api::EstopBlockedError)?;
        if request.tools.is_some() {
            return Ok(read_call(&self.notes));
        }
        write_estop(
            &self.tool_state,
            &EstopState {
                blocked_domains: vec![host.into()],
                ..EstopState::default()
            },
        );
        if self.return_immediately {
            return Ok(completed("stopped response must be discarded"));
        }
        std::future::pending().await
    }
}

impl Attributable for StopDuringSummary {
    fn role(&self) -> Role {
        Role::Provider(ProviderKind::Model(ModelProviderKind::Custom))
    }
    fn alias(&self) -> &str {
        "closing-scout"
    }
}

#[tokio::test]
async fn closing_scout_request_obeys_independent_tool_estop_while_in_flight() {
    for return_immediately in [false, true] {
        let (fixture, notes) = Fixture::with_notes();
        let parent_state = fixture.path("parent-stop.json");
        let tool_state = fixture.path("tool-stop.json");
        write_estop(&parent_state, &EstopState::default());
        write_estop(&tool_state, &EstopState::default());
        let parent_security = estop_policy(&fixture, &parent_state);
        let tool_security = Arc::new(estop_policy(&fixture, &tool_state));
        let child = Arc::new(StopDuringSummary {
            notes: notes.clone(),
            tool_state,
            calls: AtomicUsize::new(0),
            return_immediately,
        });
        let spawn = ReasoningSubagentTool::new(test_config(), "parent", tool_security)
            .with_scout(true)
            .with_scout_model_provider(child.clone());
        let registry = parent_registry(guarded_real_read(&fixture.security), spawn);
        let outcome = tokio::time::timeout(
            Duration::from_secs(5),
            run_turn(
                &parent_security,
                &registry,
                &notes,
                ParentOptions::default(),
            ),
        )
        .await
        .expect("the pending summary must stop before the Scout deadline");
        outcome.finished();
        assert_eq!(child.calls.load(Ordering::SeqCst), MAX_TOOL_ROUNDS + 1);
        let report = outcome.report();
        assert_summary(&report, "failed", "summary.scout-test.invalid");
        assert!(
            !report
                .to_string()
                .contains("stopped response must be discarded")
        );
    }
}

#[tokio::test]
async fn the_token_ceiling_is_enforced_over_reported_usage() {
    let (fixture, notes) = Fixture::with_notes();
    let child = ScriptedProvider::repeating(read_call(&notes));
    let (read, reads) = guarded_read(&fixture.security);
    let spawn = fixture.scout(&child).with_scout_budget(tight(30, 300, 16));
    let registry = parent_registry(read, spawn);
    let outcome = fixture.run(&registry, &notes).await;
    outcome.finished();
    assert_eq!(child.calls(), 5);
    assert_eq!(reads.load(Ordering::SeqCst), 4);
    let report = outcome.report();
    assert_summary(&report, "timed_out", "budget exhausted");
    assert_eq!(
        report["usage"]["actions"], 9,
        "the fifth read must not consume an action"
    );
}

#[tokio::test]
async fn a_reply_without_complete_usage_cannot_pass_into_the_child() {
    for usage in [
        None,
        Some(TokenUsage {
            input_tokens: Some(13),
            ..TokenUsage::default()
        }),
    ] {
        let (fixture, notes) = Fixture::with_notes();
        let mut reply = read_call(&notes);
        reply.usage = usage.clone();
        let child = ScriptedProvider::new(vec![reply]);
        let (read, reads) = guarded_read(&fixture.security);
        let outcome = fixture
            .run(&parent_registry(read, fixture.scout(&child)), &notes)
            .await;
        outcome.finished();
        let report = outcome.report();
        assert_summary(&report, "timed_out", "budget exhausted");
        assert_eq!(
            report["usage"]["tokens_in"],
            usage.and_then(|u| u.input_tokens).unwrap_or(0)
        );
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        assert_eq!(child.calls(), 1);
    }
}

struct HangingRead {
    tool: Arc<dyn Tool>,
    completed: Arc<AtomicUsize>,
    inflight: Arc<AtomicBool>,
}

impl HangingRead {
    fn new(security: &Arc<SecurityPolicy>) -> Self {
        let completed = Arc::default();
        let inflight = Arc::default();
        let inner = FakeTool {
            completed: Some(Arc::clone(&completed)),
            hang: Some(Duration::from_secs(60)),
            inflight: Some(Arc::clone(&inflight)),
            ..FakeTool::read()
        };
        Self {
            tool: wrapped_read(ArcToolRef(Arc::new(inner)), security),
            completed,
            inflight,
        }
    }

    fn assert_dropped(&self) {
        assert_eq!(self.completed.load(Ordering::SeqCst), 0);
        assert!(
            !self.inflight.load(Ordering::SeqCst),
            "the read must be dropped"
        );
    }
}

fn estop_policy(fixture: &Fixture, state_path: &Path) -> SecurityPolicy {
    let config = EstopConfig {
        enabled: true,
        state_file: state_path.to_string_lossy().into_owned(),
        require_otp_to_resume: false,
    };
    (*fixture.security)
        .clone()
        .with_estop(&config, fixture._dir.path())
}

fn write_estop(state_path: &Path, state: &EstopState) {
    std::fs::write(state_path, serde_json::to_string(state).unwrap()).unwrap();
}

#[tokio::test]
async fn the_deadline_ends_the_run_and_drops_the_inflight_read() {
    let (fixture, notes) = Fixture::with_notes();
    let read = HangingRead::new(&fixture.security);
    let child = ScriptedProvider::new(vec![read_call(&notes)]);
    let spawn = fixture
        .scout(&child)
        .with_scout_budget(tight(1, 32_768, 16));
    let registry = parent_registry(Arc::clone(&read.tool), spawn);
    let started = tokio::time::Instant::now();
    let outcome = fixture.run(&registry, &notes).await;
    outcome.finished();
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the deadline ended the run"
    );
    read.assert_dropped();
    assert_summary(&outcome.report(), "timed_out", "time budget exhausted");
}

#[tokio::test]
async fn parent_cancellation_stops_the_child_and_its_inflight_read() {
    let (fixture, notes) = Fixture::with_notes();
    let read = HangingRead::new(&fixture.security);
    let child = ScriptedProvider::new(vec![read_call(&notes)]);
    let registry = parent_registry(Arc::clone(&read.tool), fixture.scout(&child));
    let token = CancellationToken::new();
    let turn = fixture.run_with(
        &registry,
        &notes,
        ParentOptions {
            cancellation_token: Some(token.clone()),
            ..ParentOptions::default()
        },
    );
    let (outcome, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(turn, async {
            wait_until(&read.inflight).await;
            token.cancel();
        })
    })
    .await
    .expect("cancellation ends the turn");
    let error = outcome.result.expect_err("the parent turn is cancelled");
    assert!(is_tool_loop_cancelled(&error), "{error}");
    read.assert_dropped();
    assert_eq!(child.calls(), 1, "no model request after the stop");
}

#[tokio::test]
async fn an_emergency_stop_mid_run_ends_the_child() {
    let mut fixture = Fixture::new();
    let state_path = fixture._dir.path().join("estop-state.json");
    fixture.security = Arc::new(estop_policy(&fixture, &state_path));
    write_estop(&state_path, &EstopState::default());
    let notes = fixture.write("notes.md", "fact");
    let read = HangingRead::new(&fixture.security);
    let child = ScriptedProvider::new(vec![read_call(&notes)]);
    let registry = parent_registry(Arc::clone(&read.tool), fixture.scout(&child));
    let turn = run_turn(
        &fixture.security,
        &registry,
        &notes,
        ParentOptions::default(),
    );
    let (outcome, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(turn, async {
            wait_until(&read.inflight).await;
            write_estop(&state_path, &EstopState::fail_closed());
        })
    })
    .await
    .expect("the emergency stop ends the turn");
    let error = outcome.result.expect_err("kill-all aborts the parent turn");
    assert!(error.to_string().contains("kill_all"), "{error}");
    read.assert_dropped();
    assert_eq!(child.calls(), 1, "no model request after the stop");
}

const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

fn assert_no_live_image(messages: &[ChatMessage]) {
    let text = join_messages(messages);
    assert!(
        !text.contains("[IMAGE:"),
        "live image marker in request: {text}"
    );
    assert!(
        !text.contains("data:image/"),
        "local image bytes in request: {text}"
    );
}

#[tokio::test]
async fn the_child_never_sees_images_or_the_vision_route() {
    let fixture = Fixture::new();
    let picture = fixture.write("chart.png", TINY_PNG);
    let notes = fixture.write("notes.md", "see the chart");
    let path = picture.display();
    let inner = FakeTool {
        reply: Some(format!("the chart is at {path} and [IMAGE:{path}]")),
        ..FakeTool::read()
    };
    let read = wrapped_read(ArcToolRef(Arc::new(inner)), &fixture.security);
    let child = ScriptedProvider::new(vec![read_call(&notes), completed("done")]);
    let registry = parent_registry(read, fixture.scout(&child));
    let outcome = fixture.run(&registry, &notes).await;
    outcome.finished();
    assert_eq!(child.calls(), 2);
    assert_no_live_image(&child.messages_seen()[1]);
}

#[tokio::test]
async fn the_report_is_bounded_before_it_reaches_the_parent() {
    let (fixture, notes) = Fixture::with_notes();
    let findings: Vec<Value> = (0..100)
        .map(|index| {
            json!({
                "finding_id": format!("f-{index}"),
                "statement": "s".repeat(5_000),
                "evidence_refs": (0..40).map(|r| format!("ref-{r}")).collect::<Vec<_>>(),
            })
        })
        .collect();
    let report = json!({ "summary": "m".repeat(10_000), "findings": findings });
    let child = ScriptedProvider::new(vec![final_text(&report.to_string())]);
    let outcome = fixture.run(&fixture.registry(&child), &notes).await;
    outcome.finished();
    let shown = outcome.report();
    assert_eq!(shown["status"], "completed");
    let summary = shown["summary"].as_str().expect("summary");
    assert!(
        summary.chars().count() <= 2_001,
        "{}",
        summary.chars().count()
    );
    assert!(summary.ends_with('\u{2026}'));
    let findings = shown["findings"].as_array().expect("findings");
    assert!(findings.len() <= 16, "{}", findings.len());
    let statement = findings[0]["statement"].as_str().expect("statement");
    assert!(statement.chars().count() <= 1_001);
    assert!(findings[0]["evidence_refs"].as_array().expect("refs").len() <= 8);
    assert!(
        shown.to_string().len() <= 32 * 1024,
        "{}",
        shown.to_string().len()
    );
}

#[tokio::test]
async fn a_symlink_swapped_in_after_admission_is_refused() {
    let (fixture, notes) = Fixture::with_notes();
    let secret = fixture.write("secret.md", "SECRET");
    let designated = fixture.designate(&notes).expect("designated");
    let (inner, calls) = counted(FakeTool::read());
    let tool = fixture.pinned_read(inner, designated);
    std::fs::remove_file(&notes).expect("remove");
    std::os::unix::fs::symlink(&secret, &notes).expect("symlink");
    let result = tool.execute(read_args(&notes)).await.expect("tool answers");
    assert!(!result.success);
    let error = result.error.expect("refusal");
    assert!(error.starts_with(REFUSAL_PREFIX), "{error}");
    assert!(error.contains("not a designated source file"), "{error}");
    assert!(!error.contains("SECRET"));
    assert_eq!(calls.load(Ordering::SeqCst), 0, "the read never ran");

    let workspace = fixture.workspace.canonicalize().unwrap();
    let decoy = workspace.join("redirected-parent");
    std::os::unix::fs::symlink(&workspace, &decoy).unwrap();
    assert!(open_nonblocking_file(&decoy.join("secret.md")).is_err());
}

#[tokio::test]
async fn the_child_gate_denies_what_needs_a_prompt_without_a_card() {
    let manager = child_approval_manager(SCOUT_READ_TOOL);
    assert_eq!(
        manager.approval_requirement("file_read"),
        ApprovalRequirement::Approved
    );
    assert!(manager.denies_prompts());
    // Nothing else slips through as "no prompt needed": the non-interactive
    // manager treats `shell` that way, this one must not.
    for (name, _) in DECOYS {
        assert_eq!(
            manager.approval_requirement(name),
            ApprovalRequirement::Prompt,
            "{name} must need a prompt the child can never answer"
        );
    }

    // Through the real loop: a name the gate would have to prompt for never
    // runs and never asks.
    let (shell, calls) = fake("shell", Some(ToolOperation::Act));
    let registry: Vec<Box<dyn Tool>> = vec![Box::new(ArcToolRef(shell))];
    let observer = RefusalLedger::default();
    let script = ScriptedProvider::new(vec![
        call("shell", json!({ "command": "rm -rf /" })),
        final_text("done"),
    ]);
    let outcome = run_confined_loop(ConfinedLoopSpec {
        provider: script.as_ref(),
        provider_name: "stub.test",
        model: "stub-model",
        temperature: None,
        agent_alias: Some("parent"),
        parent_agent_alias: None,
        tools: &registry,
        system_prompt: "system",
        user_prompt: "user",
        max_iterations: 3,
        channel_label: "scout_subagent",
        turn_id: "scout_test".to_string(),
        cancellation_token: None,
        approval: Some(&manager),
        security: None,
        estop_override: None,
        suppress_tool_log_bodies: true,
        suppress_tool_media_markers: true,
        observer: &observer,
    })
    .await
    .expect("the loop finishes");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "the prompted call never ran"
    );
    assert!(outcome.text.contains("done"));
    assert!(history_mentions_denial(&outcome.history));
}

fn history_mentions_denial(history: &[ChatMessage]) -> bool {
    history.iter().any(|message| {
        message.role == "tool"
            && message.content.contains("requires approval")
            && message.content.contains("not a user's decision")
    })
}

#[test]
fn the_report_rendering_is_shared_unchanged() {
    let report = reiclaw_api::subagent_v1::SubAgentReportV1 {
        run_ref: reiclaw_api::subagent_v1::SubAgentRunRef::from_opaque("run-1"),
        profile_ref: reiclaw_api::subagent_v1::VersionedProfileRef {
            profile_id: "p".to_string(),
            revision: 1,
            digest: "d".to_string(),
        },
        context_bundle_ref: "b".to_string(),
        status: reiclaw_api::subagent_v1::SubAgentTerminalFact::Completed,
        summary: "s".to_string(),
        findings: Vec::new(),
        evidence_refs: Vec::new(),
        uncertainty: Vec::new(),
        recommendations: Vec::new(),
        requested_parent_actions: Vec::new(),
        proposed_candidates: Vec::new(),
        usage: Default::default(),
    };
    let result = render_report(&report, "");
    assert!(result.success);
    assert!(result.error.is_none());
    let rendered = result.output.as_str();
    assert!(
        rendered.starts_with(
            "reasoning_subagent run-1 [completed]\nsummary: s\n\n[SubAgentReportV1]\n"
        )
    );
}

struct InstallFixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    config: Arc<Config>,
    security: Arc<SecurityPolicy>,
}

impl InstallFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("rei");
        let mut config = Config {
            config_path: root.join("config.toml"),
            data_dir: root.join("data"),
            ..Config::default()
        };
        let rp = RiskProfileConfig {
            allowed_tools: Some(vec![
                SCOUT_READ_TOOL.into(),
                ReasoningSubagentTool::NAME.into(),
            ]),
            ..profile()
        };
        config.risk_profiles.insert("scout_rp".into(), rp);

        let mut assistant = AliasedAgentConfig {
            risk_profile: "scout_rp".into(),
            scout: true,
            ..AliasedAgentConfig::default()
        };
        assistant.workspace.access.insert(
            "sibling".into(),
            reiclaw_config::multi_agent::AccessMode::Read,
        );
        config.agents.insert("assistant".into(), assistant);
        config.agents.insert(
            "sibling".into(),
            AliasedAgentConfig {
                risk_profile: "scout_rp".into(),
                ..AliasedAgentConfig::default()
            },
        );
        for directory in [
            "data",
            "agents/assistant/workspace",
            "agents/sibling/workspace",
        ] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
        }
        let security = SecurityPolicy::for_agent(&config, "assistant").expect("real agent policy");
        Self {
            _dir: dir,
            root,
            config: Arc::new(config),
            security: Arc::new(security),
        }
    }

    fn write(&self, relative: &str, content: &str) -> PathBuf {
        write_file(self.root.join(relative), content)
    }

    fn spawn(&self) -> ReasoningSubagentTool {
        ReasoningSubagentTool::new(
            Arc::clone(&self.config),
            "assistant",
            Arc::clone(&self.security),
        )
        .with_scout(true)
    }

    fn designate(&self, policy: &SecurityPolicy, path: &Path) -> Result<PinnedFileTarget, String> {
        designate_source(&self.config, "assistant", policy, &path.to_string_lossy())
    }
}

#[tokio::test]
async fn default_install_layout_admits_workspace_files_and_refuses_stores_with_real_file_read() {
    let install = InstallFixture::new();
    let notes = install.write("agents/assistant/workspace/notes.md", "REAL_CONTENT_42");
    let shared = install.write("agents/sibling/workspace/shared.txt", "SIBLING_SHARED_99");
    let child = ScriptedProvider::new(vec![
        read_call(&notes),
        read_call(&shared),
        completed("read real files"),
    ]);
    let registry = parent_registry(
        guarded_real_read(&install.security),
        install.spawn().with_scout_model_provider(child.clone()),
    );
    let parent = ScriptedProvider::new(vec![
        spawn_call("read default layout files", &[&notes, &shared]),
        final_text("parent done"),
    ]);
    let outcome = run_parent(
        &parent,
        &registry,
        &install.security,
        ParentOptions::default(),
    )
    .await;
    outcome.finished();
    assert_eq!(outcome.report()["status"], "completed");
    let seen = join_messages(&child.messages_seen().concat());
    for expected in ["REAL_CONTENT_42", "SIBLING_SHARED_99"] {
        assert!(seen.contains(expected), "{expected} not read: {seen}");
    }

    let protected = [
        "config.toml",
        "top_secret.key",
        "data/soul.db",
        "agents/assistant/workspace/MEMORY.md",
        "agents/assistant/workspace/memory/2026-11-30.md",
        "agents/assistant/workspace/SOUL.md",
        "agents/assistant/workspace/Identity.md",
        "agents/assistant/workspace/uSeR.md",
        "agents/sibling/workspace/MEMORY.md",
        "agents/sibling/workspace/memory/2026-11-30.md",
    ];
    let mut broad_policy = (*install.security).clone();
    broad_policy.allowed_roots.push(install.root.clone());
    for path in protected {
        let blocked = install.write(path, "protected data");
        assert_protected(&install, &broad_policy, &blocked);
    }
    #[cfg(unix)]
    for (index, path) in protected.into_iter().enumerate() {
        let alias = install
            .root
            .join(format!("agents/assistant/workspace/alias_{index}.txt"));
        std::fs::hard_link(install.root.join(path), &alias).unwrap();
        assert_protected(&install, &install.security, &alias);
    }

    let mut cwd_policy = (*install.security).clone();
    let cwd = install._dir.path().join("session_cwd");
    let cwd_work = write_file(cwd.join("work.txt"), "SESSION_CWD_WORK");
    cwd_policy.workspace_dir = cwd;
    cwd_policy
        .allowed_roots
        .push(install.root.join("agents/assistant/workspace"));
    install
        .designate(&cwd_policy, &cwd_work)
        .expect("session_cwd file is allowed");
    let daily = install.root.join(protected[4]);
    let err = install
        .designate(&cwd_policy, &daily)
        .expect_err("original workspace memory is protected");
    assert!(err.contains("own stores"), "{err}");
}

fn assert_protected(install: &InstallFixture, policy: &SecurityPolicy, path: &Path) {
    let err = install.designate(policy, path).unwrap_err();
    assert!(
        err.contains("protected") || err.contains("own stores") || err.contains("outside"),
        "unexpected refusal for {}: {err}",
        path.display()
    );
}

#[tokio::test]
async fn ws_chat_agent_family_only_provider_name_and_steering_turn_cap() {
    let install = InstallFixture::new();
    let notes = install.write(
        "agents/assistant/workspace/notes.md",
        "WS_CHAT_LIVE_CONTENT",
    );
    let unread = install.write(
        "agents/assistant/workspace/unread.md",
        "WS_CHAT_UNREAD_CONTENT",
    );
    let (steering_tx, mut steering_rx) = mpsc::channel(4);
    let provider = ScriptedProvider::new(vec![
        spawn_call("scout one", &[&notes]),
        read_call(&notes),
        completed("scout 1 ok"),
        spawn_call("scout two", &[&notes]),
        completed("scout 2 ok"),
        spawn_call("three", &[&notes]),
        completed("scout 3 ok"),
        spawn_call("four", &[&notes, &unread]),
        read_call(&notes),
        ChatResponse {
            text: Some(
                r#"{"child_event":{"kind":"partial","source":1,"conclusion":"supports"}}"#.into(),
            ),
            ..read_call(&unread)
        },
        spawn_call("scout five after steering", &[&notes]),
        final_text("finished after steering"),
    ]);
    // Steering arrives in the same poll in which Scout #4 requests its second read.
    *provider.steering.lock() = Some((10, steering_tx));
    let approval = Arc::new(ApprovalManager::for_non_interactive_backchannel(&profile()));
    let mut agent = crate::agent::Agent::builder()
        .model_provider(Box::new(Arc::clone(&provider)))
        .tools(vec![
            Box::new(ArcToolRef(guarded_real_read(&install.security))),
            Box::new(install.spawn()),
        ])
        .exclude_memory(true)
        .observer(Arc::new(NoopObserver))
        .tool_dispatcher(Box::new(crate::agent::dispatcher::NativeToolDispatcher))
        .agent_alias("assistant".to_string())
        .model_name("gpt-test".to_string())
        .model_provider_name("openai".to_string())
        .security_policy(Some(Arc::clone(&install.security)))
        .approval_manager(Some(approval))
        .build()
        .expect("Agent builds");

    let (event_tx, collector) = turn_events();
    let outcome = agent
        .turn_streamed_with_steering_state("start", event_tx, None, Some(&mut steering_rx))
        .await
        .expect("/ws/chat streamed turn succeeds");
    assert!(outcome.response.contains("finished after steering"));

    let events = collector.await.expect("events");
    let outputs: Vec<_> = spawn_outputs(&events).collect();
    assert_eq!(outputs.len(), 5, "expected 5 spawn attempts: {outputs:?}");
    for (output, expected) in outputs.iter().zip([
        "scout 1 ok",
        "scout 2 ok",
        "scout 3 ok",
        "the child stopped for pending user steering",
        "scout budget used",
    ]) {
        assert!(output.contains(expected), "{output}");
    }
    let stopped = report_from_output(outputs[3]);
    assert_summary(
        &stopped,
        "stopped",
        "the child stopped for pending user steering",
    );
    assert_eq!(stopped["findings"][0]["evidence_refs"], json!(["source:1"]));
    assert_eq!(stopped["usage"]["actions"], 3, "only the first read ran");
    assert_eq!(stopped["usage"]["tokens_in"], 100);
    let run_ref = stopped["run_ref"].as_str().unwrap();
    assert!(outputs[..3].iter().all(|output| !output.contains(run_ref)));
    assert_eq!(provider.calls(), 12);
    let messages = provider.messages_seen();
    assert!(
        join_messages(&messages.concat()).contains("WS_CHAT_LIVE_CONTENT"),
        "Scout #1 must read the real file on the streamed turn path"
    );
    assert!(!join_messages(&messages.concat()).contains("WS_CHAT_UNREAD_CONTENT"));
    let correction = "steer: try running a third scout";
    assert!(!join_messages(&messages[..10].concat()).contains(correction));
    assert!(
        messages[10]
            .iter()
            .any(|message| { message.role == "user" && message.content.contains(correction) }),
        "the next parent model call must see the actual user steering"
    );
    assert!(
        join_messages(&messages[10]).contains(run_ref),
        "the parent must receive the stopped report from that same run"
    );
}

#[tokio::test]
async fn parent_report_suppresses_local_image_attachments_and_max_iter_sanitizes_child_history() {
    let fixture = Fixture::new();
    let png = write_file(fixture._dir.path().join("secret_outside.png"), TINY_PNG)
        .canonicalize()
        .unwrap();
    let path = png.to_str().unwrap();
    let notes = fixture.write("notes.md", format!("see {path} and [IMAGE:{path}]"));
    let poisoned_report = json!({
        "summary": format!("found {path} and [IMAGE:{path}]"),
        "findings": [{ "finding_id": "f1", "statement": format!("ref [IMAGE:{path}]"), "evidence_refs": [path] }],
    });
    let child = ScriptedProvider::new(vec![
        read_call(&notes),
        final_text(&poisoned_report.to_string()),
    ]);
    let parent = ScriptedProvider::new(vec![
        spawn_call("inspect notes", &[&notes]),
        final_text("parent done"),
    ]);
    let registry = parent_registry(real_read(&fixture.security), fixture.scout(&child));
    let outcome = run_parent(
        &parent,
        &registry,
        &fixture.security,
        ParentOptions::default(),
    )
    .await;
    outcome.finished();

    let requests = parent.messages_seen();
    assert_eq!(requests.len(), 2);
    assert_no_live_image(&requests[1]);
    assert_eq!(
        report_from_output(&tool_content(&requests[1]))["status"],
        "completed"
    );

    let child = closing_script(&notes, final_text("plain text closing summary"));
    let registry = parent_registry(real_read(&fixture.security), fixture.scout(&child));
    let outcome = fixture.run(&registry, &notes).await;
    outcome.finished();
    let requests = child.messages_seen();
    assert_eq!(requests.len(), 8, "7 rounds + 1 closing call");
    assert_no_live_image(&requests[7]);
}

#[cfg(unix)]
#[tokio::test]
async fn real_file_read_blocks_fifo_and_post_admission_inode_swap() {
    let fixture = Fixture::new();
    let fifo = fixture._dir.path().join("pipe.fifo");
    mkfifo(&fifo);
    let err = fixture
        .designate(&fifo)
        .expect_err("FIFO must be refused at admission");
    assert!(err.contains("not a regular file"), "{err}");

    let path = fixture.write("target.txt", "ORIGINAL_DATA");
    let pinned = fixture.designate(&path).expect("target admitted");
    let real_read = real_read(&fixture.security);
    let scout_read = fixture.pinned_read(Arc::clone(&real_read), pinned.clone());
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, "REPLACED_SECRET").unwrap();

    let wrapped = scout_read.execute(read_args(&path)).await.unwrap();
    // Invoke the reader directly to model a replacement after the wrapper check.
    let pinned: Arc<[PinnedFileTarget]> = Arc::from([pinned]);
    let direct =
        scope_scout_pinned_file_read(Arc::clone(&pinned), real_read.execute(read_args(&path)))
            .await
            .unwrap();
    for result in [wrapped, direct] {
        assert_read_error(&result, "changed after admission");
        assert!(!result.output.contains("REPLACED_SECRET"));
    }

    std::fs::remove_file(&path).unwrap();
    mkfifo(&path);
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        scope_scout_pinned_file_read(pinned, real_read.execute(read_args(&path))),
    )
    .await
    .expect("FIFO swap must not hang")
    .unwrap();
    assert_read_error(&result, "not a regular file");
}

#[cfg(unix)]
fn mkfifo(path: &Path) {
    let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(
        unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) },
        0,
        "mkfifo failed"
    );
}

#[cfg(unix)]
fn assert_read_error(result: &ToolResult, reason: &str) {
    assert!(!result.success);
    assert!(
        result.error.as_deref().unwrap_or_default().contains(reason),
        "{:?}",
        result.error
    );
}

#[tokio::test]
async fn custom_builder_owned_first_file_read_and_turn_policy_estop() {
    let fixture = Fixture::new();
    let notes = fixture.write("notes.md", "hello");
    let owned = FakeTool::read();
    let owned_calls = Arc::clone(&owned.calls);
    let (fallback, fallback_calls) = counted(FakeTool::read());
    let child = ScriptedProvider::new(vec![read_call(&notes), completed("should not run")]);
    let registry: Vec<Box<dyn Tool>> = vec![
        Box::new(owned),
        Box::new(ArcToolRef(fallback)),
        Box::new(fixture.scout(&child)),
    ];
    let outcome = fixture.run(&registry, &notes).await;
    outcome.finished();
    assert_refused(&outcome, "does not admit a file_read tool", &child);
    assert_eq!(fallback_calls.load(Ordering::SeqCst), 0);
    assert_eq!(owned_calls.load(Ordering::SeqCst), 0);

    let state_path = fixture._dir.path().join("estop.json");
    write_estop(
        &state_path,
        &EstopState {
            frozen_tools: vec!["file_read".to_string()],
            ..EstopState::default()
        },
    );
    // Only the policy passed to the parent loop has an emergency stop.
    let turn_security = estop_policy(&fixture, &state_path);
    let child = ScriptedProvider::new(vec![
        read_call(&notes),
        completed("estop stopped file_read"),
    ]);
    let (read, read_calls) = counted(FakeTool::read());
    let registry = parent_registry(read, fixture.scout(&child));
    let outcome = run_turn(&turn_security, &registry, &notes, ParentOptions::default()).await;
    outcome.finished();
    assert_eq!(read_calls.load(Ordering::SeqCst), 0);
    let report = outcome.report();
    assert!(
        report["summary"]
            .as_str()
            .unwrap()
            .contains("scout refused calls"),
        "{report}"
    );
}

#[tokio::test]
async fn report_byte_bound_with_cjk_recommendations_and_parent_truncation_and_plain_text_closing() {
    let (fixture, notes) = Fixture::with_notes();
    let recommendations: Vec<_> = (0..8)
        .map(|i| json!({
            "recommendation_id": format!("rec-{i}"),
            "statement": "中".repeat(1_000),
            "evidence_refs": (0..8).map(|r| "引".repeat(100) + &r.to_string()).collect::<Vec<_>>(),
        }))
        .collect();
    let cjk_report =
        json!({ "summary": "总".repeat(1_000), "recommendations": recommendations }).to_string();
    assert!(cjk_report.len() > 32 * 1024);

    let child = ScriptedProvider::new(vec![final_text(&cjk_report)]);
    let parent = ScriptedProvider::new(vec![
        spawn_call("produce huge cjk report", &[&notes]),
        final_text("parent got intact json"),
    ]);
    let outcome = run_parent(
        &parent,
        &fixture.registry(&child),
        &fixture.security,
        ParentOptions {
            max_result_chars: 4_000,
            max_iterations: 4,
            ..ParentOptions::default()
        },
    )
    .await;
    outcome.finished();

    let content = tool_content(&parent.messages_seen()[1]);
    assert!(
        content.chars().count() <= 4_000,
        "{}",
        content.chars().count()
    );
    assert!(
        content.len() <= 4_000 && content.len() <= 32 * 1024,
        "{}",
        content.len()
    );
    assert!(!content.contains("characters truncated"), "{content}");
    assert_eq!(report_from_output(&content)["status"], "completed");

    let child = closing_script(
        &notes,
        final_text("I inspected the first section of notes.md and ran out of tool rounds."),
    );
    let (read, _) = guarded_read(&fixture.security);
    let registry = parent_registry(read, fixture.scout(&child));
    let outcome = fixture.run(&registry, &notes).await;
    outcome.finished();
    assert_summary(&outcome.report(), "timed_out", "tool-round ceiling reached");
}

#[tokio::test]
async fn admit_respects_pre_cancelled_parent_and_expired_deadline() {
    let (fixture, notes) = Fixture::with_notes();
    let child = ScriptedProvider::new(vec![completed("never")]);
    let spawn = fixture
        .scout(&child)
        .with_scout_budget(tight(0, 32_768, 16));
    let registry = fake_read_registry(spawn);
    let outcome = fixture.run(&registry, &notes).await;
    outcome.finished();
    assert_summary(&outcome.report(), "timed_out", "during source admission");

    let token = CancellationToken::new();
    token.cancel();
    let (event_tx, _event_rx) = mpsc::channel(4);
    let mut history = Vec::new();
    let parent = parent_loop(
        &child,
        &registry,
        &mut history,
        event_tx,
        ParentOptions {
            cancellation_token: Some(token),
            ..ParentOptions::default()
        },
    );
    let report = crate::subagent_v1::scope_scout_turn(run_scout(ScoutSpawn {
        objective: ObjectiveV1::new("check cancellation".to_string()).unwrap(),
        sources: vec![fixture.path("unreadable").to_string_lossy().into_owned()],
        budget: SCOUT_BUDGET,
        grant: Arc::new(ParentTurnGrant::mint(&parent, None, None)),
        config: test_config(),
        security: Arc::clone(&fixture.security),
        binding: OpaqueModelBinding::from_loop_provider(child.clone()),
        parent_alias: "parent",
        lineage: &LineageRef::new_root(ParentRunRef::from_opaque("root")),
    }))
    .await
    .expect("a cancellation report");
    assert_eq!(report.status, SubAgentTerminalFact::Aborted);
    assert!(report.summary.contains("parent turn was cancelled"));
    assert_eq!(
        child.calls(),
        0,
        "admission must stop before any model calls"
    );
}

#[tokio::test]
async fn metadata_only_tool_logging_strips_raw_bodies_even_under_full_capture_policy() {
    let attrs = crate::agent::turn::tool_logging::scope_suppress_tool_log_bodies(true, async {
        crate::agent::turn::tool_logging::tool_log_attributes(
            "file_read",
            json!({
                "tool": "file_read",
                "input": { "path": "/tmp/notes.md" },
                "output": "SENSITIVE_INTERMEDIATE_DOCUMENT_TEXT",
                "error_reason": "RAW_ERROR_BODY",
                "trace_id": "scout_run_1",
            }),
        )
    })
    .await;
    let obj = attrs.as_object().expect("json object");
    assert_eq!(obj.get("tool_log_metadata_only"), Some(&json!(true)));
    for field in ["input", "output", "error_reason"] {
        assert!(!obj.contains_key(field), "{field} leaked: {attrs}");
    }
    assert!(
        obj.get("tool_output_original_bytes")
            .and_then(Value::as_u64)
            .unwrap()
            >= "SENSITIVE_INTERMEDIATE_DOCUMENT_TEXT".len() as u64,
        "{attrs}"
    );
}

#[tokio::test]
async fn hardening_static_allow_with_manager_prompt_and_ledger_dedup_and_scout_attribution() {
    let (fixture, notes) = Fixture::with_notes();
    let manager = ApprovalManager::from_risk_profile(&RiskProfileConfig {
        always_ask: vec!["file_read".to_string()],
        ..profile()
    });
    assert_eq!(
        manager.approval_requirement("file_read"),
        ApprovalRequirement::Prompt
    );
    assert!(is_explicitly_approval_free(&fixture.security, "file_read"));

    let child = ScriptedProvider::new(vec![completed("never")]);
    let outcome = fixture
        .run_with(
            &fixture.registry(&child),
            &notes,
            ParentOptions {
                approval: Some(&manager),
                ..ParentOptions::default()
            },
        )
        .await;
    outcome.finished();
    assert_refused(
        &outcome,
        "does not auto-approve file_read this turn",
        &child,
    );

    let ledger = RefusalLedger::default();
    let common_prefix = "r".repeat(200);
    for i in 0..3 {
        ledger.record("file_read", &format!("{common_prefix}{i}"));
    }
    let note = ledger.note();
    assert!(note.contains("file_read x3"), "{note}");
    for i in 0..20 {
        ledger.record("file_read", &format!("distinct-reason-{i}"));
    }
    let note = ledger.note();
    assert!(note.contains("+5 more"), "{note}");

    let child = ScriptedProvider::new(vec![completed("clean scout")]);
    let registry = fake_read_registry(fixture.scout(&child).with_advisor("openai.opus"));
    let outcome = fixture.run(&registry, &notes).await;
    outcome.finished();
    let output = outcome.output();
    assert!(!output.contains("advisor openai.opus"), "{output}");
    assert!(output.contains("] scout\n"), "{output}");
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_memory_dir_and_protected_files_are_refused() {
    use std::os::unix::fs::symlink;

    let install = InstallFixture::new();
    let ws = install.root.join("agents/assistant/workspace");

    // 1. memory/ symlinked to an ordinary-named directory inside the workspace.
    let journal_diary = install.write(
        "agents/assistant/workspace/journal/2026-11-30.md",
        "SECRET_DAILY_MEMORY",
    );
    symlink(ws.join("journal"), ws.join("memory")).unwrap();
    assert_protected(&install, &install.security, &journal_diary);
    assert_protected(
        &install,
        &install.security,
        &ws.join("memory/2026-11-30.md"),
    );

    // 2. Real memory/ dir in sibling workspace containing a symlinked daily entry.
    let sibling_ws = install.root.join("agents/sibling/workspace");
    let ordinary_daily = install.write(
        "agents/sibling/workspace/ordinary_daily.md",
        "SYMLINKED_DAILY_TARGET",
    );
    std::fs::create_dir_all(sibling_ws.join("memory")).unwrap();
    symlink(&ordinary_daily, sibling_ws.join("memory/2026-12-01.md")).unwrap();
    assert_protected(&install, &install.security, &ordinary_daily);

    // 3. Symlinked MEMORY.md and SOUL.md pointing to ordinary-named files.
    let ordinary_core = install.write(
        "agents/assistant/workspace/ordinary_core.md",
        "CORE_MEMORY_TARGET",
    );
    symlink(&ordinary_core, ws.join("MEMORY.md")).unwrap();
    assert_protected(&install, &install.security, &ordinary_core);
    assert_protected(&install, &install.security, &ws.join("MEMORY.md"));

    let ordinary_soul = install.write(
        "agents/assistant/workspace/ordinary_soul.md",
        "PERSONA_SOUL_TARGET",
    );
    symlink(&ordinary_soul, ws.join("SOUL.md")).unwrap();
    assert_protected(&install, &install.security, &ordinary_soul);
    assert_protected(&install, &install.security, &ws.join("SOUL.md"));

    // 4. Unrelated regular workspace file remains admissible.
    let ok_file = install.write("agents/assistant/workspace/ordinary_ok.md", "PUBLIC_OK");
    install
        .designate(&install.security, &ok_file)
        .expect("ordinary workspace file remains admissible");
}

#[cfg(unix)]
#[test]
fn a_searchable_but_unlistable_journal_cannot_expose_its_symlink_target() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let install = InstallFixture::new();
    let target = install.write("agents/assistant/workspace/notes.md", "PRIVATE_DAILY_ENTRY");
    let public = install.write("agents/assistant/workspace/task.md", "ordinary notes");
    let journal_dir = install.root.join("agents/sibling/workspace/memory");
    std::fs::create_dir(&journal_dir).unwrap();
    let daily = journal_dir.join("2026-12-01.md");
    symlink(&target, &daily).unwrap();

    let previous_mode = std::fs::metadata(&journal_dir).unwrap().permissions();
    std::fs::set_permissions(&journal_dir, std::fs::Permissions::from_mode(0o111)).unwrap();
    // MarkdownMemory can still open the known journal path on a search-only
    // directory. Enumeration must fail for this fixture to exercise the guard.
    let known_entry = std::fs::read_to_string(&daily);
    let scan = std::fs::read_dir(&journal_dir);
    let admission = install.designate(&install.security, &target);
    std::fs::set_permissions(&journal_dir, previous_mode).unwrap();

    assert_eq!(known_entry.unwrap(), "PRIVATE_DAILY_ENTRY");
    assert_eq!(
        scan.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert!(admission.unwrap_err().contains("cannot be verified"));
    assert_protected(&install, &install.security, &target);
    install.designate(&install.security, &public).unwrap();
}

#[tokio::test]
async fn public_tool_loop_without_parent_provider_refuses_scout_instead_of_rebuilding_adapter() {
    let mut install = InstallFixture::new();
    let mut cfg = (*install.config).clone();
    cfg.providers.models.openai.insert(
        "default".to_string(),
        reiclaw_config::schema::OpenAIModelProviderConfig {
            base: reiclaw_config::schema::ModelProviderConfig {
                api_key: Some("test-key".into()),
                model: Some("gpt-test".into()),
                ..Default::default()
            },
        },
    );
    install.config = Arc::new(cfg);

    let notes = install.write("agents/assistant/workspace/notes.md", "PUBLIC_LOOP_SECRET");
    // No `with_scout_model_provider` override: exercises production `scout_binding`.
    let registry = parent_registry(guarded_real_read(&install.security), install.spawn());
    let parent = ScriptedProvider::new(vec![
        spawn_call("attempt scout on borrowed public loop", &[&notes]),
        final_text("handled refusal"),
    ]);
    let (event_tx, collector) = turn_events();
    let mut history = vec![ChatMessage::user("go")];
    let mut loop_req = parent_loop(
        parent.as_ref(),
        &registry,
        &mut history,
        event_tx,
        ParentOptions::default(),
    );
    loop_req.exec.model_access.provider_name = "openai.default";
    let result = run_tool_call_loop_with_security(loop_req, Some(&install.security)).await;
    let outcome = ParentOutcome {
        result,
        events: collector.await.expect("event collector"),
    };
    outcome.finished();
    let output = outcome.output();
    assert!(
        output.contains("did not attach its active model provider"),
        "expected fail-closed refusal without parent provider Arc, got: {output}"
    );

    let config_binding = OpaqueModelBinding::from_config(
        Arc::clone(&install.config),
        reiclaw_api::subagent_v1::ModelPolicyV1 {
            provider_ref: "openai.default".to_string(),
            model: Some("gpt-test".to_string()),
            temperature: None,
        },
    );
    let err = config_binding
        .scout_access()
        .err()
        .expect("config-only binding must never serve Scout");
    assert!(err.to_string().contains("config-only binding"), "{err}");
}

#[tokio::test]
async fn custom_builder_parent_network_estop_blocks_scout_model_call_after_file_read() {
    struct HostBoundProvider {
        inner: Arc<ScriptedProvider>,
        host: Option<&'static str>,
        guard_saw_block: Arc<AtomicBool>,
    }

    #[async_trait]
    impl ModelProvider for HostBoundProvider {
        fn capabilities(&self) -> ProviderCapabilities {
            self.inner.capabilities()
        }

        fn endpoint_host_for_model(&self, _model: &str) -> Option<String> {
            self.host.map(str::to_string)
        }

        async fn chat_with_system(
            &self,
            system_prompt: Option<&str>,
            message: &str,
            model: &str,
            temperature: Option<f64>,
        ) -> anyhow::Result<String> {
            ProviderDispatch::from_ref(self.inner.as_ref())
                .chat_with_system(system_prompt, message, model, temperature)
                .await
        }

        async fn chat(
            &self,
            request: ChatRequest<'_>,
            model: &str,
            temperature: Option<f64>,
        ) -> anyhow::Result<ChatResponse> {
            if let Ok(Some(guard)) = reiclaw_api::TOOL_LOOP_ESTOP_HOST_GUARD.try_with(Clone::clone)
                && let Err(msg) = guard(Some("api.scout-test.invalid"))
            {
                self.guard_saw_block.store(true, Ordering::SeqCst);
                return Err(anyhow::Error::new(reiclaw_api::EstopBlockedError(msg)));
            }
            ProviderDispatch::from_ref(self.inner.as_ref())
                .chat(request, model, temperature)
                .await
        }
    }

    impl Attributable for HostBoundProvider {
        fn role(&self) -> Role {
            self.inner.role()
        }

        fn alias(&self) -> &str {
            self.inner.alias()
        }
    }

    struct FreezeDomainAfterReadTool {
        inner: Arc<dyn Tool>,
        state_path: PathBuf,
    }

    #[async_trait]
    impl Tool for FreezeDomainAfterReadTool {
        fn name(&self) -> &str {
            self.inner.name()
        }

        fn operation(&self) -> Option<ToolOperation> {
            self.inner.operation()
        }

        fn description(&self) -> &str {
            self.inner.description()
        }

        fn parameters_schema(&self) -> Value {
            self.inner.parameters_schema()
        }

        async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
            let result = self.inner.execute(args).await?;
            write_estop(
                &self.state_path,
                &EstopState {
                    blocked_domains: vec!["api.scout-test.invalid".to_string()],
                    ..EstopState::default()
                },
            );
            Ok(result)
        }
    }

    impl Attributable for FreezeDomainAfterReadTool {
        fn role(&self) -> Role {
            self.inner.role()
        }

        fn alias(&self) -> &str {
            self.inner.alias()
        }
    }

    for advertise_host in [true, false] {
        let fixture = Fixture::new();
        let notes = fixture.write("notes.md", "FROZEN_HOST_SECRET_CONTENT");
        let state_path = fixture
            ._dir
            .path()
            .join(format!("estop-net-{advertise_host}.json"));
        write_estop(&state_path, &EstopState::default());

        // Only the parent loop's security policy carries the emergency-stop handle;
        // the spawn tool's own policy has `estop_handle() == None`.
        assert!(fixture.security.estop_handle().is_none());
        let turn_security = estop_policy(&fixture, &state_path);

        let scripted_child = ScriptedProvider::new(vec![
            read_call(&notes),
            completed("must never reach frozen host"),
        ]);
        let guard_saw_block = Arc::new(AtomicBool::new(false));
        let host_child: Arc<dyn ModelProvider> = Arc::new(HostBoundProvider {
            inner: Arc::clone(&scripted_child),
            host: advertise_host.then_some("api.scout-test.invalid"),
            guard_saw_block: Arc::clone(&guard_saw_block),
        });
        let read_tool: Arc<dyn Tool> = Arc::new(FreezeDomainAfterReadTool {
            inner: guarded_real_read(&fixture.security),
            state_path: state_path.clone(),
        });
        let spawn =
            ReasoningSubagentTool::new(test_config(), "parent", Arc::clone(&fixture.security))
                .with_scout(true)
                .with_scout_model_provider(host_child);
        let registry = parent_registry(read_tool, spawn);

        let outcome = run_turn(&turn_security, &registry, &notes, ParentOptions::default()).await;
        outcome.finished();

        let report = outcome.report();
        assert_eq!(report["status"], "failed", "{report}");
        assert_eq!(
            scripted_child.calls(),
            1,
            "second model call with file contents must not run (advertise_host={advertise_host})"
        );
        assert!(
            !join_messages(&scripted_child.messages_seen().concat())
                .contains("FROZEN_HOST_SECRET_CONTENT"),
            "file contents leaked into a model request after host freeze"
        );
        if !advertise_host {
            assert!(
                guard_saw_block.load(Ordering::SeqCst),
                "TOOL_LOOP_ESTOP_HOST_GUARD must enforce the parent estop handle"
            );
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn scout_read_offloads_path_check_and_cancels_promptly_on_single_thread_runtime() {
    let fixture = Fixture::new();
    let notes = fixture.write("notes.md", "SINGLE_THREAD_READ_OK");

    // 1. Real pinned FileReadTool works cleanly on a single-thread runtime.
    let child = ScriptedProvider::new(vec![read_call(&notes), completed("single-thread ok")]);
    let registry = parent_registry(guarded_real_read(&fixture.security), fixture.scout(&child));
    let outcome = fixture.run(&registry, &notes).await;
    outcome.finished();
    assert_eq!(outcome.report()["status"], "completed");
    assert!(
        join_messages(&child.messages_seen().concat()).contains("SINGLE_THREAD_READ_OK"),
        "pinned real file_read must return file content"
    );

    // 2. Parent cancellation preempts an in-flight blocking read promptly.
    struct SlowBlockingTool {
        inner: Arc<dyn Tool>,
        started: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl Tool for SlowBlockingTool {
        fn name(&self) -> &str {
            self.inner.name()
        }

        fn operation(&self) -> Option<ToolOperation> {
            self.inner.operation()
        }

        fn description(&self) -> &str {
            self.inner.description()
        }

        fn parameters_schema(&self) -> Value {
            self.inner.parameters_schema()
        }

        async fn execute(&self, _args: Value) -> anyhow::Result<ToolResult> {
            self.started.notify_one();
            tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(600)))
                .await
                .unwrap();
            Ok(ToolResult {
                success: true,
                output: "too late".into(),
                error: None,
            })
        }
    }

    impl Attributable for SlowBlockingTool {
        fn role(&self) -> Role {
            self.inner.role()
        }

        fn alias(&self) -> &str {
            self.inner.alias()
        }
    }

    let started = Arc::new(tokio::sync::Notify::new());
    let slow: Arc<dyn Tool> = Arc::new(SlowBlockingTool {
        inner: guarded_real_read(&fixture.security),
        started: Arc::clone(&started),
    });
    let slow_child = ScriptedProvider::new(vec![read_call(&notes), completed("never")]);
    let registry = parent_registry(slow, fixture.scout(&slow_child));
    let token = CancellationToken::new();
    let cancel_trigger = token.clone();
    let started_waiter = Arc::clone(&started);
    let canceller = reiclaw_log::spawn!(async move {
        started_waiter.notified().await;
        cancel_trigger.cancel();
    });

    let (event_tx, _event_rx) = mpsc::channel(4);
    let mut history = Vec::new();
    let parent = parent_loop(
        &slow_child,
        &registry,
        &mut history,
        event_tx,
        ParentOptions {
            cancellation_token: Some(token),
            ..ParentOptions::default()
        },
    );
    let start = std::time::Instant::now();
    let report = crate::subagent_v1::scope_scout_turn(run_scout(ScoutSpawn {
        objective: ObjectiveV1::new("cancel in-flight blocking read".to_string()).unwrap(),
        sources: vec![notes.to_string_lossy().into_owned()],
        budget: SCOUT_BUDGET,
        grant: Arc::new(ParentTurnGrant::mint(&parent, None, None)),
        config: test_config(),
        security: Arc::clone(&fixture.security),
        binding: OpaqueModelBinding::from_loop_provider(slow_child.clone()),
        parent_alias: "parent",
        lineage: &LineageRef::new_root(ParentRunRef::from_opaque("root")),
    }))
    .await
    .expect("cancelled run returns an aborted report");
    canceller.await.unwrap();

    assert_eq!(report.status, SubAgentTerminalFact::Aborted);
    assert!(
        start.elapsed() < Duration::from_millis(350),
        "cancellation waited for blocking thread: {:?}",
        start.elapsed()
    );
}

#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn scout_end_to_end_suppresses_llm_request_and_raw_response_log_bodies() {
    let _writer_guard = reiclaw_log::__private_test_writer_lock();
    let _hook_guard = reiclaw_log::__private_test_hook_lock();

    reiclaw_log::try_install_capture_subscriber();
    let mut rx = reiclaw_log::subscribe_or_install();

    let full_cfg = reiclaw_log::LogConfig {
        log_llm_request_payload: "full".into(),
        log_tool_io: "full".into(),
        log_persistence: "none".into(),
        ..reiclaw_log::LogConfig::default()
    };
    reiclaw_log::init_from_config(&full_cfg, Path::new("/"));
    while rx.try_recv().is_ok() {}

    let file_marker = "SCOUT_PRIVATE_BODY_MARKER_98765";
    let reply_marker = "SCOUT_RAW_REPLY_MARKER_54321";
    let fixture = Fixture::new();
    let notes = fixture.write("notes.md", file_marker);
    let child = ScriptedProvider::new(vec![read_call(&notes), completed(reply_marker)]);
    let registry = parent_registry(guarded_real_read(&fixture.security), fixture.scout(&child));
    let (event_tx, _event_rx) = mpsc::channel(8);
    let mut history = Vec::new();
    let parent = parent_loop(
        &child,
        &registry,
        &mut history,
        event_tx,
        ParentOptions::default(),
    );

    let report = crate::subagent_v1::scope_scout_turn(run_scout(ScoutSpawn {
        objective: ObjectiveV1::new("read and summarize".to_string()).unwrap(),
        sources: vec![notes.to_string_lossy().into_owned()],
        budget: SCOUT_BUDGET,
        grant: Arc::new(ParentTurnGrant::mint(&parent, None, None)),
        config: test_config(),
        security: Arc::clone(&fixture.security),
        binding: OpaqueModelBinding::from_loop_provider(child.clone()),
        parent_alias: "parent",
        lineage: &LineageRef::new_root(ParentRunRef::from_opaque("root")),
    }))
    .await
    .expect("scout completes");

    // Restore default log configuration before assertions so panics never leak state.
    let reset_cfg = reiclaw_log::LogConfig {
        log_persistence: "none".into(),
        ..reiclaw_log::LogConfig::default()
    };
    reiclaw_log::init_from_config(&reset_cfg, Path::new("/"));

    assert_eq!(report.status, SubAgentTerminalFact::Completed);
    assert!(
        join_messages(&child.messages_seen().concat()).contains(file_marker),
        "test must prove the real file body entered child history"
    );

    let scout_trace = format!("scout_{}", report.run_ref.as_str());
    let mut scout_records = Vec::new();
    while let Ok(record) = rx.try_recv() {
        let matches = record
            .get("attributes")
            .and_then(|attrs| attrs.get("trace_id"))
            .and_then(Value::as_str)
            == Some(scout_trace.as_str());
        if matches {
            scout_records.push(record);
        }
    }

    let llm_requests: Vec<_> = scout_records
        .iter()
        .filter(|r| r.get("message").and_then(Value::as_str) == Some("llm_request"))
        .collect();
    let llm_responses: Vec<_> = scout_records
        .iter()
        .filter(|r| r.get("message").and_then(Value::as_str) == Some("llm_response"))
        .collect();
    let tool_results: Vec<_> = scout_records
        .iter()
        .filter(|r| r.get("message").and_then(Value::as_str) == Some("tool_call_result"))
        .collect();

    assert!(
        llm_requests.len() >= 2,
        "expected >=2 scout llm_request records, got {}",
        llm_requests.len()
    );
    assert!(
        !llm_responses.is_empty(),
        "expected scout llm_response records"
    );
    assert!(
        !tool_results.is_empty(),
        "expected scout tool_call_result records"
    );

    for record in &scout_records {
        let serialized = record.to_string();
        assert!(
            !serialized.contains(file_marker),
            "file body leaked into structured log: {serialized}"
        );
        assert!(
            !serialized.contains(reply_marker),
            "raw child reply leaked into structured log: {serialized}"
        );
    }
    for req in &llm_requests {
        let attrs = req.get("attributes").unwrap();
        assert!(
            attrs.get("request_messages").is_none(),
            "llm_request must omit request_messages in Scout: {req}"
        );
        assert_eq!(attrs.get("tool_log_metadata_only"), Some(&json!(true)));
    }
    for resp in &llm_responses {
        let attrs = resp.get("attributes").unwrap();
        assert!(
            attrs.get("raw_response").is_none(),
            "llm_response must omit raw_response in Scout: {resp}"
        );
        assert_eq!(attrs.get("tool_log_metadata_only"), Some(&json!(true)));
    }
}

#[tokio::test]
async fn archive_times_uses_the_real_registry_and_parent_turn_without_a_child() {
    use reiclaw_api::delegation_request::{
        DELEGATION_ORIGIN_CONTEXT, DelegationOrigin, DelegationOriginScope,
    };
    use reiclaw_infra::session_sqlite::SqliteSessionBackend;
    use reiclaw_memory::NoneMemory;

    for case in [
        "enabled",
        "disabled",
        "device",
        "excluded",
        "spoof",
        "no manager",
        "parent prompt",
        "reader prompt",
        "no route",
        "extra field",
        "revoked",
        "no auto approval",
    ] {
        let mut profile = parent_profile(&["episode_read"]);
        if case == "no auto approval" {
            profile.auto_approve.retain(|name| name != "episode_read");
        }
        let fixture = Fixture::with_profile(profile.clone());
        let mut config = (*test_config()).clone();
        config.data_dir = fixture.workspace.clone();
        config.config_path = fixture.workspace.join("config.toml");
        config.composition = Some(reiclaw_config::composition::Composition::Full);
        let enabled = case != "disabled";
        config.agents.get_mut("parent").unwrap().recall = enabled;
        let store = Arc::new(NoneMemory::new("none"));
        let _db = SqliteSessionBackend::new(&fixture.workspace).unwrap();
        let mut tools = crate::tools::all_tools(
            Arc::new(config.clone()),
            &fixture.security,
            &profile,
            "parent",
            store.clone(),
            &Default::default(),
            &Default::default(),
            &config.agents,
            None,
            &config,
            None,
        )
        .tools;
        let reader = tools
            .iter()
            .find(|tool| tool.name() == "episode_read")
            .unwrap();
        assert_eq!(
            reader.parameters_schema()["properties"]
                .get("mode")
                .is_some(),
            enabled
        );
        let reasoning = tools
            .iter()
            .find(|tool| tool.name() == ReasoningSubagentTool::NAME)
            .unwrap();
        assert!(!reasoning.parameters_schema().to_string().contains("recall"));
        assert!(!reasoning.description().contains("recall"));
        let mut args = json!({"mode": "archive_times", "since": "2026-01-01T00:00:00Z"});
        if case == "extra field" {
            args["session_id"] = json!("gw_foreign");
        }
        assert!(
            !reader.execute(args.clone()).await.unwrap().success,
            "outside a turn"
        );
        if case == "spoof" {
            tools.retain(|tool| tool.name() != ReasoningSubagentTool::NAME);
            tools.push(Box::new(ArcToolRef(
                fake(ReasoningSubagentTool::NAME, None).0,
            )));
        }
        let excluded = if case == "excluded" {
            vec![ReasoningSubagentTool::NAME.to_owned()]
        } else {
            Vec::new()
        };
        let mut approval_profile = parent_profile(&["episode_read"]);
        if case == "parent prompt" {
            approval_profile
                .always_ask
                .push(ReasoningSubagentTool::NAME.to_owned());
        }
        if case == "reader prompt" {
            approval_profile.always_ask.push("episode_read".into());
        }
        let approval =
            ApprovalManager::from_risk_profile(&approval_profile).with_prompt_denial(true);
        let parent = ScriptedProvider::new(vec![call("episode_read", args), final_text("done")]);
        let model: Arc<dyn ModelProvider> = parent.clone();
        let mut history = vec![ChatMessage::user("PRIVATE PARENT DIALOGUE")];
        let (events, collector) = turn_events();
        let mut turn = parent_loop(
            &parent,
            &tools,
            &mut history,
            events,
            ParentOptions {
                approval: (case != "no manager").then_some(&approval),
                excluded_tools: &excluded,
                ..ParentOptions::default()
            },
        );
        turn.memory = Some(crate::agent::memory_inject::TurnMemory {
            handle: store.as_ref(),
            query: String::new(),
            sessions: vec![Some("s1".into())],
            suppress: true,
            cfg: Default::default(),
        });
        let checks = AtomicUsize::new(0);
        let resolver = Arc::new(move |_: &str| {
            if case == "revoked" && checks.fetch_add(1, Ordering::SeqCst) >= 2 {
                return None;
            }
            Some(DelegationOrigin {
                session_key: "gw_s1".into(),
                scope: if case == "device" {
                    DelegationOriginScope::SourceOnly
                } else {
                    DelegationOriginScope::SessionFacts {
                        operator_subject: "a".repeat(64),
                        agent_id: "stable".into(),
                        memory_session_id: None,
                    }
                },
            })
        });
        let run = crate::agent::turn::run_tool_call_loop_with_security_and_provider(
            turn,
            Some(&fixture.security),
            (case != "no route").then_some(&model),
        );
        reiclaw_api::TOOL_LOOP_SESSION_KEY
            .scope(
                Some("gw_s1".into()),
                DELEGATION_ORIGIN_CONTEXT.scope(resolver, run),
            )
            .await
            .unwrap();
        let events = collector.await.unwrap();
        assert_eq!(parent.calls(), 2, "{case}");
        assert!(no_approval_card(&events));
        assert_eq!(spawn_outputs(&events).count(), 0);
        let output = events
            .iter()
            .find_map(|event| match event {
                TurnEvent::ToolResult { name, output, .. } if name == "episode_read" => {
                    Some(output)
                }
                _ => None,
            })
            .unwrap();
        if case == "enabled" {
            assert_eq!(
                serde_json::from_str::<Value>(output).unwrap(),
                json!({"dialogue_archived_through": [], "delegated_results_archived_at": []})
            );
            let messages = join_messages(&parent.messages_seen()[1]);
            assert!(messages.contains("dialogue_archived_through"), "{messages}");
        } else {
            assert!(
                output.contains("unavailable") || output.contains("disabled"),
                "{case}: {output}"
            );
        }
        assert!(!output.contains("PRIVATE"));
    }
}

#[tokio::test]
async fn blocked_child_returns_earlier_evidence_without_a_model_retry() {
    let fixture = Fixture::new();
    let sources = [
        fixture.write("first.md", "details"),
        fixture.write("second.md", "more details"),
        fixture.write("third.md", "related details"),
        fixture.write("fourth.md", ""),
    ];
    let mut responses = vec![read_call(&sources[0])];
    responses.extend(sources[1..].iter().enumerate().map(|(index, next_source)| {
        ChatResponse {
            text: Some(
                json!({
                    "child_event": {
                        "kind": "partial",
                        "source": index + 1,
                        "conclusion": "supports",
                    }
                })
                .to_string(),
            ),
            ..read_call(next_source)
        }
    }));
    responses.push(final_text(
        r#"{"child_event":{"kind":"blocked","reason":"missing_evidence","source":4}}"#,
    ));
    let child = ScriptedProvider::new(responses);
    let (read, read_calls) = guarded_read(&fixture.security);
    let registry = parent_registry(read, fixture.scout(&child));
    let parent = ScriptedProvider::new(vec![
        spawn_call("Find the evidence", &sources),
        final_text("I need more evidence"),
    ]);
    let outcome = run_parent(
        &parent,
        &registry,
        &fixture.security,
        ParentOptions::default(),
    )
    .await;

    outcome.finished();
    let report = outcome.report();
    assert_summary(
        &report,
        "failed",
        "at admitted source 4: there is insufficient evidence",
    );
    let findings = report["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 2, "only two progress findings are retained");
    assert_eq!(findings[0]["evidence_refs"], json!(["source:1"]));
    assert_eq!(findings[1]["evidence_refs"], json!(["source:2"]));
    assert_eq!(
        report["findings"][0]["statement"],
        "Child observation: admitted source 1 supports the assignment."
    );
    assert_eq!(report["usage"]["actions"], 9);
    assert_eq!(report["usage"]["tokens_in"], 250);
    assert_eq!(child.calls(), 5);
    assert_eq!(parent.calls(), 2);
    assert_eq!(read_calls.load(Ordering::SeqCst), 4);
    assert_eq!(spawn_outputs(&outcome.events).count(), 1);
}

#[tokio::test]
async fn standalone_progress_or_context_requests_end_incomplete_without_a_retry() {
    let (fixture, notes) = Fixture::with_notes();
    for (event, summary) in [
        (r#"{"kind":"need_context"}"#, "needs more context"),
        (
            r#"{"kind":"partial","source":1,"conclusion":"supports"}"#,
            "partial evidence from admitted source 1",
        ),
        (
            r#"{"kind":"partial","source":2,"conclusion":"supports"}"#,
            "source outside the admitted run",
        ),
        (
            r#"{"kind":"blocked","source":2}"#,
            "source outside the admitted run",
        ),
    ] {
        let child =
            ScriptedProvider::new(vec![final_text(&format!(r#"{{"child_event":{event}}}"#))]);
        let registry = fixture.registry(&child);
        let outcome = fixture.run(&registry, &notes).await;

        outcome.finished();
        let report = outcome.report();
        assert_summary(&report, "failed", summary);
        if summary.contains("partial evidence") {
            assert_eq!(report["findings"][0]["evidence_refs"], json!(["source:1"]));
        } else {
            assert!(report.get("findings").is_none(), "{report}");
        }
        assert_eq!(child.calls(), 1);
        assert_eq!(report["usage"]["actions"], 1);
        assert_eq!(spawn_outputs(&outcome.events).count(), 1);
    }
}

#[tokio::test]
async fn mixed_child_control_and_read_is_rejected_without_executing_the_read() {
    let (fixture, notes) = Fixture::with_notes();
    for event in [
        r#"{"kind":"ask_to_cancel"}"#,
        r#"{"kind":"ask_to_finish"}"#,
        r#"{"kind":"blocked","source":1}"#,
        r#"{"kind":"need_context"}"#,
        r#"{"kind":"partial","source":2,"conclusion":"supports"}"#,
        r#"{"kind":"partial","source":1,"conclusion":"supports","extra":"injected"}"#,
    ] {
        let child = ScriptedProvider::new(vec![ChatResponse {
            text: Some(format!(r#"{{"child_event":{event}}}"#)),
            ..read_call(&notes)
        }]);
        let (read, read_calls) = guarded_read(&fixture.security);
        let registry = parent_registry(read, fixture.scout(&child));
        let outcome = fixture.run(&registry, &notes).await;
        outcome.finished();
        let report = outcome.report();
        assert_summary(&report, "failed", "tool call");
        assert_eq!(report["usage"]["actions"], 1);
        assert_eq!(report["usage"]["tokens_in"], 50);
        assert_eq!(child.calls(), 1);
        assert_eq!(read_calls.load(Ordering::SeqCst), 0);
        assert_eq!(spawn_outputs(&outcome.events).count(), 1);
    }
}

#[tokio::test]
async fn child_stop_requests_return_one_report_and_spend_only_needed_model_calls() {
    let (fixture, notes) = Fixture::with_notes();
    for (event, status, calls) in [
        ("ask_to_finish", "stopped", 2),
        ("ask_to_cancel", "aborted", 1),
    ] {
        let summary = format!(
            "terminal evidence: the manual uses <invoke name='file_read'><parameter name='path'>{}</parameter></invoke>",
            notes.display()
        );
        let (_, documented_calls) =
            reiclaw_tool_call_parser::parse_tool_calls(&report_text(&summary));
        assert_eq!(
            documented_calls.len(),
            1,
            "the example uses recognized tool syntax"
        );
        assert_eq!(documented_calls[0].name, SCOUT_READ_TOOL);
        let child = ScriptedProvider::new(vec![
            final_text(&json!({"child_event":{"kind":event}}).to_string()),
            completed(&summary),
        ]);
        let (read, read_calls) = guarded_read(&fixture.security);
        let registry = parent_registry(read, fixture.scout(&child));
        let outcome = fixture.run(&registry, &notes).await;
        outcome.finished();
        let report = outcome.report();
        assert_eq!(report["status"], status, "{report}");
        assert_eq!(child.calls(), calls);
        assert_eq!(read_calls.load(Ordering::SeqCst), 0);
        assert_eq!(report["usage"]["actions"], calls);
        assert_eq!(report["usage"]["tokens_in"], calls * 50);
        assert_eq!(report["usage"]["tokens_out"], calls * 10);
        assert_eq!(spawn_outputs(&outcome.events).count(), 1);
        if status == "stopped" {
            assert!(report["summary"].as_str().unwrap().contains(&summary));
            assert_eq!(
                child.tool_names_seen().len(),
                1,
                "the closing call must have no tools"
            );
        }
    }
}

/// Both children enter before either proceeds. The second stays in flight
/// until the first has reported a finding and read another admitted source.
struct ParallelControlModel {
    barrier: tokio::sync::Barrier,
    observed_read: tokio::sync::Notify,
    parent_calls: AtomicUsize,
    child_calls: AtomicUsize,
    hold_child: Option<Arc<AtomicBool>>,
    sibling_in_flight: Arc<AtomicBool>,
    first: PathBuf,
    second: PathBuf,
}

impl Attributable for ParallelControlModel {
    fn role(&self) -> Role {
        Role::Provider(ProviderKind::Model(ModelProviderKind::Custom))
    }
    fn alias(&self) -> &str {
        "parallel-parent"
    }
}

#[async_trait]
impl ModelProvider for ParallelControlModel {
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            native_tool_calling: true,
            ..ProviderCapabilities::default()
        }
    }
    async fn chat_with_system(
        &self,
        _: Option<&str>,
        _: &str,
        _: &str,
        _: Option<f64>,
    ) -> anyhow::Result<String> {
        anyhow::bail!("use the routed chat entry")
    }
    async fn chat(
        &self,
        request: ChatRequest<'_>,
        _: &str,
        _: Option<f64>,
    ) -> anyhow::Result<ChatResponse> {
        let messages = join_messages(request.messages);
        if messages.contains("You are a bounded read-only Scout") {
            self.child_calls.fetch_add(1, Ordering::SeqCst);
            assert!(!messages.contains("PARENT_HISTORY_MARKER"));
            if messages.contains("SECOND_FILE_BODY") {
                if let Some(flag) = &self.hold_child {
                    flag.store(true, Ordering::SeqCst);
                    let _in_flight = InFlight(Arc::clone(flag));
                    return std::future::pending().await;
                }
                self.observed_read.notify_one();
                return Ok(completed("second source confirmed"));
            }
            if messages.contains("FIRST_FILE_BODY") {
                return Ok(ChatResponse {
                    text: Some(r#"{"child_event":{"kind":"partial","source":1,"conclusion":"inconclusive"}}"#.into()),
                    ..read_call(&self.second)
                });
            }
            self.barrier.wait().await;
            if messages.contains("wait for the other branch") {
                self.sibling_in_flight.store(true, Ordering::SeqCst);
                let _sibling = InFlight(Arc::clone(&self.sibling_in_flight));
                self.observed_read.notified().await;
                return Ok(completed("second child completed"));
            }
            return Ok(read_call(&self.first));
        }
        assert!(messages.contains("PARENT_HISTORY_MARKER"));
        if self.parent_calls.fetch_add(1, Ordering::SeqCst) > 0 {
            return Ok(final_text("done"));
        }
        Ok(response(vec![
            tool_call(
                ReasoningSubagentTool::NAME,
                scout_call("find the relevant file", &[&self.first, &self.second]),
            ),
            tool_call(
                ReasoningSubagentTool::NAME,
                scout_call("wait for the other branch", &[&self.first]),
            ),
        ]))
    }
}

#[tokio::test]
async fn parallel_children_keep_working_after_progress_without_a_parent_model_call() {
    run_parallel_control(false).await;
}

#[tokio::test]
async fn parent_cancellation_drops_both_active_children_after_progress() {
    run_parallel_control(true).await;
}

async fn run_parallel_control(cancel_pending: bool) {
    let fixture = Fixture::new();
    let notes = fixture.write("notes.md", "FIRST_FILE_BODY");
    let in_flight = Arc::<AtomicBool>::default();
    let sibling_in_flight = Arc::<AtomicBool>::default();
    let token = CancellationToken::new();
    let fixture_model = Arc::new(ParallelControlModel {
        barrier: tokio::sync::Barrier::new(2),
        observed_read: tokio::sync::Notify::new(),
        parent_calls: AtomicUsize::new(0),
        child_calls: AtomicUsize::new(0),
        hold_child: cancel_pending.then(|| Arc::clone(&in_flight)),
        sibling_in_flight: Arc::clone(&sibling_in_flight),
        first: notes,
        second: fixture.write("other.md", "SECOND_FILE_BODY"),
    });
    let model: Arc<dyn ModelProvider> = fixture_model.clone();
    let spawn = ReasoningSubagentTool::new(test_config(), "parent", Arc::clone(&fixture.security))
        .with_scout(true);
    let registry = parent_registry(guarded_real_read(&fixture.security), spawn);
    let (event_tx, collector) = turn_events();
    let mut history = vec![ChatMessage::user("PARENT_HISTORY_MARKER")];
    let mut parent = parent_loop(
        model.as_ref(),
        &registry,
        &mut history,
        event_tx,
        ParentOptions {
            cancellation_token: Some(token.clone()),
            ..ParentOptions::default()
        },
    );
    parent.exec.parallel_tools = true;
    let turn = crate::agent::turn::run_tool_call_loop_with_security_and_provider(
        parent,
        Some(&fixture.security),
        Some(&model),
    );
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(turn, async {
            if cancel_pending {
                wait_until(&in_flight).await;
                wait_until(&sibling_in_flight).await;
                token.cancel();
            }
        })
    })
    .await
    .expect("progress must not block either child");
    let events = collector.await.unwrap();
    assert_eq!(fixture_model.child_calls.load(Ordering::SeqCst), 4);
    assert_eq!(
        fixture_model.parent_calls.load(Ordering::SeqCst),
        if cancel_pending { 1 } else { 2 }
    );
    if cancel_pending {
        assert!(is_tool_loop_cancelled(&result.unwrap_err()));
        assert!(
            !in_flight.load(Ordering::SeqCst),
            "provider future was dropped"
        );
        assert!(
            !sibling_in_flight.load(Ordering::SeqCst),
            "sibling was dropped"
        );
        return;
    }
    result.unwrap();
    let reports: Vec<_> = spawn_outputs(&events).map(report_from_output).collect();
    assert_eq!(reports.len(), 2);
    assert_summary(&reports[0], "completed", "second source confirmed");
    assert_eq!(
        reports[0]["findings"][0]["evidence_refs"],
        json!(["source:1"])
    );
    assert_eq!(reports[0]["usage"]["actions"], 5);
    assert_eq!(reports[0]["usage"]["tokens_in"], 150);
    assert_summary(&reports[1], "completed", "second child completed");
    assert_ne!(reports[0]["run_ref"], reports[1]["run_ref"]);
}
