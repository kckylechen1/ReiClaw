//! The provider call step: request announcement, budget enforcement, and the
//! streaming/non-streaming chat dispatch.

use super::context::TurnCtx;
use super::events::StreamDelta;
use super::outcome::{StreamInterruptedAfterOutput, ToolLoopCancelled, is_tool_loop_cancelled};
use super::redact::scrub_credentials;
use super::stream_consume::{StreamOutput, consume_provider_streaming_response_with_affect};
use crate::agent::cost::check_tool_loop_budget;
use crate::cost::types::BudgetCheck;
use crate::observability::ObserverEvent;
use crate::tools::ToolSpec;
use anyhow::Result;
use reiclaw_providers::{ChatMessage, ChatRequest, ChatResponse, ModelProvider, ProviderDispatch};
use std::collections::HashSet;
use std::time::{Duration, Instant};

pub(crate) struct ProviderCallOutcome {
    pub(crate) chat_result: Result<ChatResponse>,
    pub(crate) streamed_live_deltas: bool,
    pub(crate) streamed_protocol_suppressed: bool,
    pub(crate) streamed_visible_text: String,
    pub(crate) streamed_affect_event: Option<reiclaw_api::affect::AffectEvent>,
}

#[derive(Debug)]
pub(crate) struct EstopAbortedError(pub String);

impl std::fmt::Display for EstopAbortedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EstopAbortedError {}

pub(crate) fn is_estop_aborted(err: &anyhow::Error) -> bool {
    err.downcast_ref::<EstopAbortedError>().is_some()
        || err
            .downcast_ref::<reiclaw_api::EstopBlockedError>()
            .is_some()
        || err.to_string().contains(reiclaw_api::ESTOP_ERROR_MARKER)
}

fn effective_ctx_estop_handle(
    ctx: &TurnCtx<'_>,
) -> Option<std::sync::Arc<crate::security::estop::EstopHandle>> {
    super::execution::current_turn_estop()
        .or_else(|| ctx.security.and_then(|s| s.estop_handle().cloned()))
}

pub(crate) fn enforce_ctx_estop_not_killed(ctx: &TurnCtx<'_>) -> Result<()> {
    if let Some(handle) = effective_ctx_estop_handle(ctx) {
        handle
            .enforce_not_killed()
            .map_err(|msg| anyhow::Error::new(EstopAbortedError(msg)))?;
    }
    if let Some(sec) = ctx.security {
        sec.enforce_estop_not_killed()
            .map_err(|msg| anyhow::Error::new(EstopAbortedError(msg)))?;
    }
    Ok(())
}

pub(crate) fn enforce_handle_provider_estop(
    handle: &crate::security::estop::EstopHandle,
    provider: &dyn ModelProvider,
    model: &str,
) -> Result<()> {
    if let Some(host) = provider.endpoint_host_for_model(model) {
        handle
            .enforce_network(Some(&host))
            .map_err(|msg| anyhow::Error::new(EstopAbortedError(msg)))?;
    } else {
        handle
            .enforce_not_killed()
            .map_err(|msg| anyhow::Error::new(EstopAbortedError(msg)))?;
    }
    Ok(())
}

pub(crate) fn estop_host_guard(
    handle: std::sync::Arc<crate::security::estop::EstopHandle>,
) -> reiclaw_api::EstopHostGuard {
    std::sync::Arc::new(move |host: Option<&str>| handle.enforce_network(host))
}

pub(crate) fn enforce_ctx_provider_estop(
    ctx: &TurnCtx<'_>,
    provider: &dyn ModelProvider,
    model: &str,
) -> Result<()> {
    let primary = effective_ctx_estop_handle(ctx);
    if let Some(ref handle) = primary {
        enforce_handle_provider_estop(handle, provider, model)?;
    }
    if let Some(sec_handle) = ctx.security.and_then(|s| s.estop_handle())
        && primary
            .as_ref()
            .is_none_or(|p| !std::sync::Arc::ptr_eq(p, sec_handle))
    {
        enforce_handle_provider_estop(sec_handle, provider, model)?;
    }
    Ok(())
}

async fn run_provider_future_with_estop<F, T>(
    ctx: &TurnCtx<'_>,
    provider: &dyn ModelProvider,
    model: &str,
    cancel_token: Option<&tokio_util::sync::CancellationToken>,
    step_timeout: Option<Duration>,
    fut: F,
) -> Result<T>
where
    F: std::future::Future<Output = Result<T>>,
{
    enforce_ctx_provider_estop(ctx, provider, model)?;
    let has_estop = effective_ctx_estop_handle(ctx).is_some()
        || ctx.security.and_then(|s| s.estop_handle()).is_some();
    tokio::pin!(fut);
    let timeout_sleep = step_timeout.map(tokio::time::sleep);
    tokio::pin!(timeout_sleep);

    loop {
        let poll_sleep = has_estop.then(|| tokio::time::sleep(Duration::from_millis(100)));
        tokio::select! {
            biased;
            () = async {
                if let Some(token) = cancel_token {
                    token.cancelled().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => return Err(ToolLoopCancelled.into()),
            res = &mut fut => return res,
            () = async {
                if let Some(t) = timeout_sleep.as_mut().as_pin_mut() {
                    t.await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                let secs = step_timeout.map_or(0, |d| d.as_secs());
                anyhow::bail!(
                    "LLM inference step timed out after {secs}s (step_timeout_secs)"
                );
            }
            () = async {
                if let Some(sleep) = poll_sleep {
                    sleep.await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                enforce_ctx_provider_estop(ctx, provider, model)?;
            }
        }
    }
}

pub(crate) async fn announce_llm_request(
    ctx: &TurnCtx<'_>,
    history: &[ChatMessage],
    active_model_provider: &dyn ModelProvider,
    active_model_provider_name: &str,
    active_model: &str,
    iteration: usize,
) -> Instant {
    // ── Progress: LLM thinking ────────────────────────────
    if let Some(tx) = ctx.on_delta {
        let phase = if iteration == 0 {
            "\u{1f914} Thinking...\n".to_string()
        } else {
            format!("\u{1f914} Thinking (round {})...\n", iteration + 1)
        };
        let _ = tx.send(StreamDelta::Status(phase)).await;
    }

    ctx.exec.observer.record_event(&ObserverEvent::LlmRequest {
        model_provider: active_model_provider_name.to_string(),
        model: active_model.to_string(),
        messages_count: history.len(),
        channel: Some(ctx.channel_name.to_string()),
        agent_alias: ctx.agent_alias.map(|s| s.to_string()),
        parent_agent_alias: ctx.parent_agent_alias.map(|s| s.to_string()),
        turn_id: Some(ctx.turn_id.to_string()),
    });
    {
        let _provider_guard = ::reiclaw_log::attribution_span!(active_model_provider).entered();
        let mut attrs = ::serde_json::json!({
            "iteration": iteration + 1,
            "messages_count": history.len(),
            "model": active_model,
            "trace_id": ctx.turn_id,
        });
        // Opt-in request payload capture (observability.log_llm_request_payload,
        // default off). Confined runs with body suppression omit message bodies
        // completely (ADR-027 §2.5).
        if super::tool_logging::tool_log_bodies_suppressed() {
            if let ::serde_json::Value::Object(map) = &mut attrs {
                map.insert("tool_log_metadata_only".to_string(), true.into());
            }
        } else if let Some((policy, truncate_bytes)) = ::reiclaw_log::llm_request_payload_policy()
            && policy.captures_payload()
            && let ::serde_json::Value::Object(map) = &mut attrs
        {
            let rendered: Vec<::serde_json::Value> = history
                .iter()
                .map(|m| {
                    ::serde_json::json!({"role": m.role.as_str(), "content": m.content.as_str()})
                })
                .collect();
            let serialized = ::serde_json::to_string(&rendered).unwrap_or_default();
            let scrubbed = scrub_credentials(&serialized);
            if let Some(capture) =
                ::reiclaw_log::capture_llm_request(policy, truncate_bytes, &scrubbed)
            {
                map.insert(
                    "request_messages".to_string(),
                    ::serde_json::Value::String(capture.text),
                );
                if capture.truncated {
                    map.insert("request_messages_truncated".to_string(), true.into());
                    map.insert(
                        "request_messages_original_bytes".to_string(),
                        capture.original_bytes.into(),
                    );
                }
            }
        }
        ::reiclaw_log::record!(
            INFO,
            ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Send)
                .with_category(::reiclaw_log::EventCategory::Provider)
                .with_attrs(attrs),
            "llm_request"
        );
    }

    let llm_started_at = Instant::now();

    // Fire void hook before LLM call
    if let Some(hooks) = ctx.exec.hooks {
        hooks
            .fire_llm_input(history, ctx.exec.model_access.model)
            .await;
    }

    llm_started_at
}

/// Budget enforcement — block if limit exceeded (no-op when not scoped).
pub(crate) fn enforce_tool_loop_budget() -> Result<()> {
    let budget = check_tool_loop_budget();
    if matches!(budget, Some(BudgetCheck::Unsettled { block: true })) {
        anyhow::bail!("Current-period cost is unknown while a broker invocation remains unsettled");
    }
    if let Some(BudgetCheck::Exceeded {
        current_usd,
        limit_usd,
        period,
    }) = budget
    {
        ::reiclaw_log::record!(
            WARN,
            ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Reject)
                .with_category(::reiclaw_log::EventCategory::Provider)
                .with_outcome(::reiclaw_log::EventOutcome::Failure)
                .with_attrs(::serde_json::json!({
                    "current_usd": current_usd,
                    "limit_usd": limit_usd,
                    "period": format!("{period:?}"),
                })),
            "tool-call loop budget exceeded"
        );
        anyhow::bail!(
            "Budget exceeded: ${:.4} of ${:.2} {:?} limit. Cannot make further API calls until the budget resets.",
            current_usd,
            limit_usd,
            period
        );
    }
    Ok(())
}

// Stream errors have no typed status/auth variant. Keep classification local to
// the fallback boundary: provider-declared auth failures are terminal, while
// transport/IO errors (including auth-looking URLs or OS permission errors) are not.
fn is_stream_auth_error(error: &anyhow::Error) -> bool {
    use reiclaw_providers::traits::StreamError;

    let Some(StreamError::ModelProvider(message)) = error.downcast_ref::<StreamError>() else {
        return false;
    };
    let lower = message.to_ascii_lowercase();
    // These are the auth hints used by reliable::is_non_retryable, plus expired
    // tokens from reliable::is_auth_error. Deliberately exclude its bare
    // `access_token` hint: a request URL can contain that without an auth failure.
    [
        "invalid api key",
        "incorrect api key",
        "missing api key",
        "api key not set",
        "authentication failed",
        "auth failed",
        "unauthorized",
        "forbidden",
        "permission denied",
        "access denied",
        "invalid token",
        "token expired",
    ]
    .iter()
    .any(|hint| lower.contains(hint))
}

/// One provider call: streaming via `consume_provider_streaming_response`
/// with non-streaming fallback, or plain non-streaming chat with optional
/// per-step timeout and cancel select. See [`ProviderCallOutcome`] for the
/// cancel asymmetry this function must preserve.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn call_provider(
    ctx: &TurnCtx<'_>,
    active_model_provider: &dyn ModelProvider,
    active_model: &str,
    prepared_messages: &[ChatMessage],
    request_tools: Option<&[ToolSpec]>,
    known_tool_names: &HashSet<String>,
    should_consume_provider_stream: bool,
    iteration: usize,
) -> Result<ProviderCallOutcome> {
    call_provider_with_affect(
        ctx,
        active_model_provider,
        active_model,
        prepared_messages,
        request_tools,
        known_tool_names,
        should_consume_provider_stream,
        iteration,
        reiclaw_api::affect::AffectMode::Disabled,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn call_provider_with_affect(
    ctx: &TurnCtx<'_>,
    active_model_provider: &dyn ModelProvider,
    active_model: &str,
    prepared_messages: &[ChatMessage],
    request_tools: Option<&[ToolSpec]>,
    known_tool_names: &HashSet<String>,
    should_consume_provider_stream: bool,
    iteration: usize,
    affect_mode: reiclaw_api::affect::AffectMode,
) -> Result<ProviderCallOutcome> {
    let mut streamed_live_deltas = false;
    let mut streamed_protocol_suppressed = false;
    let mut streamed_visible_text = String::new();
    let mut streamed_affect_event = None;
    let mut stripped_in_stream = false;

    enforce_ctx_provider_estop(ctx, active_model_provider, active_model)?;

    let primary_estop = effective_ctx_estop_handle(ctx);
    let secondary_estop = ctx
        .security
        .and_then(|s| s.estop_handle())
        .filter(|sec| {
            primary_estop
                .as_ref()
                .is_none_or(|primary| !std::sync::Arc::ptr_eq(primary, sec))
        })
        .cloned();
    let estop_guard: Option<reiclaw_api::EstopHostGuard> = match (primary_estop, secondary_estop) {
        (Some(primary), Some(secondary)) => Some(std::sync::Arc::new(move |host: Option<&str>| {
            primary.enforce_network(host)?;
            secondary.enforce_network(host)
        })),
        (Some(handle), None) | (None, Some(handle)) => Some(estop_host_guard(handle)),
        (None, None) => None,
    };

    reiclaw_api::TOOL_LOOP_ESTOP_HOST_GUARD
        .scope(estop_guard, async {
            let mut chat_result = if should_consume_provider_stream {
                // Attribution is opened by ProviderDispatch::from_ref(...).stream_chat
                // inside `consume_provider_streaming_response`; the caller does not
                // wrap a second attribution_span! here.
                let mut delivered_event_text = String::new();
                let stream_future = consume_provider_streaming_response_with_affect(
                    active_model_provider,
                    prepared_messages,
                    request_tools,
                    known_tool_names,
                    active_model,
                    ctx.exec.model_access.temperature,
                    ctx.cancellation_token,
                    StreamOutput {
                        on_delta: ctx.on_delta,
                        event_tx: ctx.event_tx,
                        delivered_event_text: &mut delivered_event_text,
                    },
                    ctx.exec.strict_tool_parsing || active_model_provider.uses_broker_receipts(active_model),
                    affect_mode,
                );
                // Let `consume_provider_streaming_response` handle `ctx.cancellation_token`
                // directly so cancel after streamed deltas returns `StreamCancelledAfterOutput`
                // instead of being preempted by bare `ToolLoopCancelled`.
                match run_provider_future_with_estop(
                    ctx,
                    active_model_provider,
                    active_model,
                    None,
                    None,
                    stream_future,
                )
                .await
                {
                    Ok(streamed) => {
                        streamed_live_deltas = streamed.forwarded_live_deltas;
                        streamed_protocol_suppressed = streamed.suppressed_protocol;
                        streamed_visible_text = streamed.forwarded_visible_text;
                        streamed_affect_event = streamed.affect_event;
                        stripped_in_stream = true;
                        let reasoning_content = if streamed.reasoning_content.is_empty() {
                            None
                        } else {
                            Some(streamed.reasoning_content)
                        };
                        Ok(reiclaw_providers::ChatResponse {
                            text: Some(streamed.response_text),
                            tool_calls: streamed.tool_calls,
                            usage: streamed.usage,
                            reasoning_content,
                        })
                    }
                    Err(stream_err) if is_estop_aborted(&stream_err) => {
                        // The outer estop poll may drop the consumer while it
                        // waits on either the provider or a backpressured sink.
                        // Preserve only successfully delivered text via the
                        // existing interrupted-stream history path, with no
                        // fallback, retry, or successful completion.
                        if stream_err
                            .downcast_ref::<StreamInterruptedAfterOutput>()
                            .is_some()
                        {
                            Err(stream_err)
                        } else if !delivered_event_text.is_empty() {
                            // Retain the typed stop as the source: domain-stop
                            // text does not contain the generic estop marker.
                            let message = stream_err.to_string();
                            Err(stream_err.context(StreamInterruptedAfterOutput {
                                partial_text: delivered_event_text,
                                message,
                            }))
                        } else {
                            return Err(stream_err);
                        }
                    }
                    Err(stream_err)
                        if is_tool_loop_cancelled(&stream_err)
                            || reiclaw_api::model_provider::ProviderNoReplay::in_chain(&stream_err)
                            || is_stream_auth_error(&stream_err)
                            || stream_err
                                .downcast_ref::<StreamInterruptedAfterOutput>()
                                .is_some() =>
                    {
                        Err(stream_err)
                    }
                    Err(stream_err) => {
                        enforce_ctx_provider_estop(ctx, active_model_provider, active_model)?;
                        ::reiclaw_log::record!(
                            WARN,
                            ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Fail)
                                .with_category(::reiclaw_log::EventCategory::Provider)
                                .with_outcome(::reiclaw_log::EventOutcome::Failure)
                                .with_attrs(::serde_json::json!({
                                    "model": active_model,
                                    "iteration": iteration + 1,
                                    "error": scrub_credentials(&stream_err.to_string()),
                                    "trace_id": ctx.turn_id,
                                })),
                            "llm_stream_fallback: provider stream failed, falling back to non-streaming chat"
                        );
                        let dispatcher = ProviderDispatch::from_ref(active_model_provider);
                        let chat_future = dispatcher.chat(
                            ChatRequest {
                                messages: prepared_messages,
                                tools: request_tools,
                                thinking: reiclaw_api::NATIVE_THINKING_OVERRIDE
                                    .try_with(Clone::clone)
                                    .ok()
                                    .flatten(),
                            },
                            active_model,
                            ctx.exec.model_access.temperature,
                        );
                        match run_provider_future_with_estop(
                            ctx,
                            active_model_provider,
                            active_model,
                            ctx.cancellation_token,
                            None,
                            chat_future,
                        )
                        .await
                        {
                            Err(err) if is_estop_aborted(&err) => return Err(err),
                            other => other,
                        }
                    }
                }
            } else {
                // Non-streaming path: wrap with optional per-step timeout from
                // pacing config to catch hung model responses.
                let dispatcher = ProviderDispatch::from_ref(active_model_provider);
                let chat_future = dispatcher.chat(
                    ChatRequest {
                        messages: prepared_messages,
                        tools: request_tools,
                        thinking: reiclaw_api::NATIVE_THINKING_OVERRIDE
                            .try_with(Clone::clone)
                            .ok()
                            .flatten(),
                    },
                    active_model,
                    ctx.exec.model_access.temperature,
                );

                let step_timeout = ctx.exec.pacing
                    .step_timeout_secs
                    .filter(|&secs| secs > 0)
                    .map(Duration::from_secs);
                match run_provider_future_with_estop(
                    ctx,
                    active_model_provider,
                    active_model,
                    ctx.cancellation_token,
                    step_timeout,
                    chat_future,
                )
                .await
                {
                    Err(err)
                        if is_estop_aborted(&err) || is_tool_loop_cancelled(&err) =>
                    {
                        return Err(err);
                    }
                    other => other,
                }
            };

            if affect_mode.is_enabled()
                && !stripped_in_stream
                && let Ok(ref mut resp) = chat_result
                && let Some(raw_text) = resp.text.as_deref()
            {
                let (clean_text, parsed_event) =
                    crate::agent::affect::strip_trailing_affect_tag(raw_text, affect_mode);
                resp.text = Some(clean_text);
                streamed_affect_event = parsed_event;
            }

            Ok(ProviderCallOutcome {
                chat_result,
                streamed_live_deltas,
                streamed_protocol_suppressed,
                streamed_visible_text,
                streamed_affect_event,
            })
        })
        .await
}

#[cfg(test)]
mod payload_capture_tests {
    use super::super::context::TurnCtx;
    use super::super::execution::{ResolvedAgentExecution, ResolvedModelAccess, test_support};
    use super::announce_llm_request;
    use crate::observability::NoopObserver;
    use async_trait::async_trait;
    use reiclaw_api::attribution::{Attributable, ModelProviderKind, ProviderKind, Role};
    use reiclaw_config::schema::PacingConfig;
    use reiclaw_log::LogConfig;
    use reiclaw_providers::{ChatMessage, ModelProvider};

    /// Minimal provider stub. Only `chat_with_system` is required by
    /// `ModelProvider`; `announce_llm_request` never calls it (it only opens
    /// `attribution_span!` over the provider), so a trivial reply is fine.
    struct StubProvider;

    #[async_trait]
    impl ModelProvider for StubProvider {
        async fn chat_with_system(
            &self,
            _system_prompt: Option<&str>,
            _message: &str,
            _model: &str,
            _temperature: Option<f64>,
        ) -> anyhow::Result<String> {
            Ok(String::new())
        }
    }

    impl Attributable for StubProvider {
        fn role(&self) -> Role {
            Role::Provider(ProviderKind::Model(ModelProviderKind::Custom))
        }
        fn alias(&self) -> &str {
            "stub-provider"
        }
    }

    fn test_ctx<'a>(exec: &'a ResolvedAgentExecution<'a>) -> TurnCtx<'a> {
        TurnCtx {
            exec,
            parent_agent_alias: None,
            channel_name: "test",
            channel_reply_target: None,
            cancellation_token: None,
            on_delta: None,
            event_tx: None,
            channel: None,
            agent_alias: None,
            turn_id: "trace-req-test",
            security: None,
        }
    }

    async fn next_llm_request(
        rx: &mut tokio::sync::broadcast::Receiver<serde_json::Value>,
    ) -> serde_json::Value {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let step = remaining.min(std::time::Duration::from_millis(50));
            match tokio::time::timeout(step, rx.recv()).await {
                Ok(Ok(value)) => {
                    let ours = value
                        .get("attributes")
                        .and_then(|a| a.get("trace_id"))
                        .and_then(|v| v.as_str())
                        == Some("trace-req-test");
                    if ours && value.get("message").and_then(|v| v.as_str()) == Some("llm_request")
                    {
                        return value;
                    }
                }
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => break,
                Err(_elapsed) => {}
            }
        }
        panic!("did not observe an llm_request broadcast record within the deadline");
    }

    fn install_writer(payload_mode: &str) {
        let cfg = LogConfig {
            log_llm_request_payload: payload_mode.into(),
            log_tool_io_truncate_bytes: 40,
            log_persistence: "none".into(),
            ..LogConfig::default()
        };
        reiclaw_log::init_from_config(&cfg, std::path::Path::new("/"));
    }

    // The raw credential embedded in one message. The rendering-layer scrubber
    // (`redact::scrub_credentials`) matches the `api_key: <value>` pattern and
    // redacts the value, preserving only its first 4 chars. The unique secret
    // tail below must NOT survive into the captured payload.
    const SECRET_TAIL: &str = "ABCDEF1234567890SECRET";

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn llm_request_payload_redacts_truncates_and_off_omits() {
        // Serialize against writer::tests and the broadcast-hook tests for the
        // whole test: we drive `record!` -> LogCaptureLayer -> broadcast hook,
        // and a parallel `clear_broadcast_hook` would otherwise drop our event.
        let _writer_guard = reiclaw_log::__private_test_writer_lock();
        let _hook_guard = reiclaw_log::__private_test_hook_lock();

        reiclaw_log::try_install_capture_subscriber();
        let mut rx = reiclaw_log::subscribe_or_install();

        let observer = NoopObserver;
        let pacing = PacingConfig::default();
        let provider = StubProvider;
        let exec = test_support::execution(
            ResolvedModelAccess {
                model_provider: &provider,
                provider_name: "stub",
                model: "stub-model",
                temperature: None,
            },
            &observer,
            &pacing,
        );
        let history = vec![
            ChatMessage::system("You are a helpful assistant."),
            ChatMessage::user(format!("deploy with api_key: sk-{SECRET_TAIL} please")),
        ];

        // ---- ON: redacted + truncate cap 40 ----
        install_writer("redacted");
        while rx.try_recv().is_ok() {}

        let ctx = test_ctx(&exec);
        let _ = announce_llm_request(&ctx, &history, &provider, "stub", "stub-model", 0).await;
        let on_record = next_llm_request(&mut rx).await;

        let attrs = on_record
            .get("attributes")
            .expect("llm_request record carries attributes");
        let request_messages = attrs
            .get("request_messages")
            .and_then(|v| v.as_str())
            .expect("request_messages present and a String when capture is on");
        assert!(
            !request_messages.contains(SECRET_TAIL),
            "captured payload must not contain the raw secret; got: {request_messages}"
        );
        assert_eq!(
            attrs
                .get("request_messages_truncated")
                .and_then(|v| v.as_bool()),
            Some(true),
            "payload exceeds the 40-byte cap so it must be flagged truncated"
        );
        let original_bytes = attrs
            .get("request_messages_original_bytes")
            .and_then(|v| v.as_u64())
            .expect("request_messages_original_bytes is a number");
        assert!(
            original_bytes > 40,
            "original payload byte length must exceed the cap; got {original_bytes}"
        );
        assert!(
            attrs.get("messages_count").is_some(),
            "messages_count is always present"
        );

        // ---- OFF: payload omitted entirely ----
        install_writer("off");
        while rx.try_recv().is_ok() {}

        let ctx = test_ctx(&exec);
        let _ = announce_llm_request(&ctx, &history, &provider, "stub", "stub-model", 0).await;
        let off_record = next_llm_request(&mut rx).await;

        let off_attrs = off_record
            .get("attributes")
            .expect("llm_request record carries attributes");
        assert!(
            off_attrs.get("request_messages").is_none(),
            "request_messages must be absent when the policy is off"
        );
        assert!(
            off_attrs.get("request_messages_truncated").is_none(),
            "no truncation metadata when capture is off"
        );
        assert!(
            off_attrs.get("messages_count").is_some(),
            "messages_count is present regardless of payload policy"
        );

        reiclaw_log::clear_broadcast_hook();
    }
}

#[cfg(test)]
mod fallback_tests {
    use super::super::execution::{ResolvedAgentExecution, ResolvedModelAccess, test_support};
    use super::*;
    use crate::observability::NoopObserver;
    use reiclaw_config::schema::PacingConfig;
    use reiclaw_providers::openai::OpenAiResponsesModelProvider;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn test_ctx<'a>(exec: &'a ResolvedAgentExecution<'a>) -> TurnCtx<'a> {
        TurnCtx {
            exec,
            parent_agent_alias: None,
            channel_name: "test",
            channel_reply_target: None,
            cancellation_token: None,
            on_delta: None,
            event_tx: None,
            channel: None,
            agent_alias: None,
            turn_id: "trace-req-test",
            security: None,
        }
    }

    #[tokio::test]
    async fn auth_stream_failure_sends_one_endpoint_request() {
        for status in [401, 403] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(status).set_body_string("rejected"))
                .mount(&server)
                .await;
            let provider = OpenAiResponsesModelProvider::builder("auth-test")
                .api_url(&server.uri())
                .credential(Some("test-key"))
                .build();
            let observer = NoopObserver;
            let pacing = PacingConfig::default();
            let exec = test_support::execution(
                ResolvedModelAccess {
                    model_provider: &provider,
                    provider_name: "stub",
                    model: "stub-model",
                    temperature: None,
                },
                &observer,
                &pacing,
            );
            let outcome = call_provider(
                &test_ctx(&exec),
                &provider,
                "test-model",
                &[ChatMessage::user("hello")],
                None,
                &HashSet::new(),
                true,
                0,
            )
            .await
            .unwrap();
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 1, "HTTP {status} must not retry");
            let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
            assert_eq!(body["stream"], true);
            let error = outcome.chat_result.unwrap_err().to_string();
            assert!(error.contains(&status.to_string()), "{error}");
            assert!(error.contains("model_provider stream error"), "{error}");
        }
    }
    #[derive(Clone, Copy)]
    enum FailureKind {
        Http,
        Provider,
        NoReplay,
    }

    struct FailingStreamProvider {
        error: &'static str,
        kind: FailureKind,
        stream_calls: std::sync::atomic::AtomicUsize,
        chat_calls: std::sync::atomic::AtomicUsize,
    }

    impl reiclaw_api::attribution::Attributable for FailingStreamProvider {
        fn role(&self) -> reiclaw_api::attribution::Role {
            use reiclaw_api::attribution::{ModelProviderKind, ProviderKind, Role};
            Role::Provider(ProviderKind::Model(ModelProviderKind::Custom))
        }

        fn alias(&self) -> &str {
            "fallback-test"
        }
    }

    #[async_trait::async_trait]
    impl ModelProvider for FailingStreamProvider {
        async fn chat_with_system(
            &self,
            _system_prompt: Option<&str>,
            _message: &str,
            _model: &str,
            _temperature: Option<f64>,
        ) -> Result<String> {
            unreachable!("call_provider dispatches chat")
        }

        async fn chat(
            &self,
            request: ChatRequest<'_>,
            model: &str,
            temperature: Option<f64>,
        ) -> Result<ChatResponse> {
            self.chat_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(model, "test-model");
            assert_eq!(temperature, None);
            assert_eq!(request.messages.len(), 1);
            assert_eq!(request.messages[0].content, "hello");
            Ok(ChatResponse {
                text: Some("fallback reply".into()),
                tool_calls: vec![],
                usage: None,
                reasoning_content: None,
            })
        }

        fn stream_chat(
            &self,
            _request: ChatRequest<'_>,
            _model: &str,
            _temperature: Option<f64>,
            _options: reiclaw_providers::traits::StreamOptions,
        ) -> futures_util::stream::BoxStream<
            'static,
            reiclaw_providers::traits::StreamResult<reiclaw_api::model_provider::StreamEvent>,
        > {
            use reiclaw_providers::traits::StreamError;
            self.stream_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let error = match self.kind {
                FailureKind::Http => StreamError::Http(self.error.into()),
                FailureKind::Provider => StreamError::ModelProvider(self.error.into()),
                FailureKind::NoReplay => {
                    reiclaw_api::model_provider::ProviderNoReplay(self.error.into()).into()
                }
            };
            Box::pin(futures_util::stream::once(async move { Err(error) }))
        }
    }

    async fn check_stream_fallback(error: &'static str, kind: FailureKind, should_fallback: bool) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let provider = FailingStreamProvider {
            error,
            kind,
            stream_calls: AtomicUsize::new(0),
            chat_calls: AtomicUsize::new(0),
        };
        let observer = NoopObserver;
        let pacing = PacingConfig::default();
        let exec = test_support::execution(
            ResolvedModelAccess {
                model_provider: &provider,
                provider_name: "stub",
                model: "stub-model",
                temperature: None,
            },
            &observer,
            &pacing,
        );
        let outcome = call_provider(
            &test_ctx(&exec),
            &provider,
            "test-model",
            &[ChatMessage::user("hello")],
            None,
            &HashSet::new(),
            true,
            0,
        )
        .await
        .unwrap();
        assert_eq!(provider.stream_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            provider.chat_calls.load(Ordering::SeqCst),
            usize::from(should_fallback),
            "{error}"
        );
        if should_fallback {
            assert_eq!(
                outcome.chat_result.unwrap().text.as_deref(),
                Some("fallback reply")
            );
        } else {
            assert!(outcome.chat_result.unwrap_err().to_string().contains(error));
        }
    }

    #[tokio::test]
    async fn declared_auth_stream_failure_does_not_fallback() {
        for error in [
            "authentication failed (non_retryable)",
            "OpenAI API key not set",
            "missing api key",
            "invalid api key",
            "incorrect api key",
            "auth failed",
            "unauthorized",
            "forbidden",
            "permission denied",
            "access denied",
            "invalid token",
            "token expired",
        ] {
            check_stream_fallback(error, FailureKind::Provider, false).await;
        }
    }

    #[tokio::test]
    async fn uncertain_broker_stream_is_not_replayed_as_chat() {
        check_stream_fallback("connection reset by peer", FailureKind::NoReplay, false).await;
    }

    #[tokio::test]
    async fn transport_stream_failure_retains_fallback() {
        for error in [
            "connection reset by peer",
            "error sending request for url (https://example.invalid/access_token): connection reset by peer",
            "error sending request for url (https://example.invalid/unauthorized): connection reset by peer",
            "error sending request for url (https://example.invalid/forbidden): connection reset by peer",
            "permission denied",
        ] {
            check_stream_fallback(error, FailureKind::Http, true).await;
        }
    }

    #[tokio::test]
    async fn non_auth_stream_failures_retain_fallback() {
        for error in [
            "400 Bad Request",
            "404 Not Found",
            "429 Too Many Requests",
            "500 Internal Server Error",
            "",
            "0",
        ] {
            check_stream_fallback(error, FailureKind::Provider, true).await;
        }
    }
}
