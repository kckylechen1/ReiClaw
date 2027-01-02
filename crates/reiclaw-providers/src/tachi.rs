//! Explicit foreground chat route through the owner's local Tachi inference broker.
mod mapping;
mod transport;

use crate::traits::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ProviderCapabilities, ProviderNoReplay,
    StreamChunk, StreamError, StreamEvent, StreamOptions, StreamResult, ToolsPayload,
};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use futures_util::stream::{self, BoxStream, StreamExt};
use reiclaw_api::attribution::{Attributable, ModelProviderKind, ProviderKind, Role};
use reiclaw_api::tool::ToolSpec;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};
use tokio::sync::mpsc;

pub use crate::traits::InferenceUnavailable;
pub use transport::connect_private as connect_tachi_inference;

/// Canonical endpoint, shared with the owner-invoked discovery command.
pub fn default_socket() -> Result<PathBuf> {
    let home = std::env::var_os("TACHI_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|p| p.join(".tachi")))
        .context("Set TACHI_HOME to locate the local inference broker")?;
    Ok(home.join("inference/v1.sock"))
}

/// Recover only the receipt on the original binding, never the output or a new invocation.
pub async fn lookup_receipt(
    socket: &std::path::Path,
    conversation: uuid::Uuid,
    turn: uuid::Uuid,
    id: String,
    binding: uuid::Uuid,
) -> Result<Value> {
    let binding = transport::Binding {
        conversation,
        turn,
        id,
        binding,
    };
    transport::receipt(socket, &binding).await
}

pub struct TachiProvider {
    max_output_tokens: u32,
    deadline_ms: u64,
    socket: PathBuf,
}

fn tools_payload(tools: &[ToolSpec]) -> Vec<Value> {
    crate::responses::convert_tools(Some(tools))
        .unwrap_or_default()
        .into_iter()
        .map(|tool| json!(tool))
        .collect()
}

fn no_replay(error: anyhow::Error) -> anyhow::Error {
    if error.is::<InferenceUnavailable>() {
        return error;
    }
    ProviderNoReplay(error.to_string()).into()
}

struct LiveBrokerStream {
    rx: mpsc::UnboundedReceiver<String>,
    fut: Pin<Box<dyn Future<Output = Result<ChatResponse>> + Send>>,
    streamed_text: String,
    pending: VecDeque<StreamResult<StreamEvent>>,
    done: bool,
}

impl LiveBrokerStream {
    fn new(
        rx: mpsc::UnboundedReceiver<String>,
        fut: Pin<Box<dyn Future<Output = Result<ChatResponse>> + Send>>,
    ) -> Self {
        Self {
            rx,
            fut,
            streamed_text: String::new(),
            pending: VecDeque::new(),
            done: false,
        }
    }

    fn drain_deltas(&mut self) {
        while let Ok(delta) = self.rx.try_recv() {
            if !delta.is_empty() {
                self.streamed_text.push_str(&delta);
                self.pending
                    .push_back(Ok(StreamEvent::TextDelta(StreamChunk::delta(delta))));
            }
        }
    }
}

impl futures_util::Stream for LiveBrokerStream {
    type Item = StreamResult<StreamEvent>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        this.drain_deltas();
        if let Some(item) = this.pending.pop_front() {
            return Poll::Ready(Some(item));
        }
        if this.done {
            return Poll::Ready(None);
        }

        match this.fut.as_mut().poll(cx) {
            Poll::Pending => {
                if let Poll::Ready(Some(delta)) = this.rx.poll_recv(cx)
                    && !delta.is_empty()
                {
                    this.streamed_text.push_str(&delta);
                    this.drain_deltas();
                    return Poll::Ready(Some(Ok(StreamEvent::TextDelta(StreamChunk::delta(
                        delta,
                    )))));
                }
                Poll::Pending
            }
            Poll::Ready(result) => {
                this.done = true;
                this.drain_deltas();
                match result {
                    Err(err) => {
                        this.pending
                            .push_back(Err(match err.downcast::<InferenceUnavailable>() {
                                Ok(unavailable) => unavailable.into(),
                                Err(error) => ProviderNoReplay(error.to_string()).into(),
                            }));
                    }
                    Ok(resp) => {
                        let final_text = resp.text.unwrap_or_default();
                        if !final_text.starts_with(&this.streamed_text) {
                            this.pending
                                .push_back(Err(StreamError::NoReplay(ProviderNoReplay(
                                    "Tachi terminal output snapshot diverged from streamed deltas"
                                        .into(),
                                ))));
                        } else {
                            if final_text.len() > this.streamed_text.len() {
                                let remainder = final_text[this.streamed_text.len()..].to_owned();
                                this.streamed_text.push_str(&remainder);
                                this.pending.push_back(Ok(StreamEvent::TextDelta(
                                    StreamChunk::delta(remainder),
                                )));
                            }
                            for call in resp.tool_calls {
                                this.pending.push_back(Ok(StreamEvent::ToolCall(call)));
                            }
                            if let Some(usage) = resp.usage {
                                this.pending.push_back(Ok(StreamEvent::Usage(usage)));
                            }
                            this.pending.push_back(Ok(StreamEvent::Final));
                        }
                    }
                }
                Poll::Ready(this.pending.pop_front())
            }
        }
    }
}

impl TachiProvider {
    pub fn new(max_output_tokens: u32, deadline_ms: u64) -> Result<Self> {
        Self::with_socket(default_socket()?, max_output_tokens, deadline_ms)
    }

    pub(crate) fn with_socket(
        socket: PathBuf,
        max_output_tokens: u32,
        deadline_ms: u64,
    ) -> Result<Self> {
        ensure!(
            (1..=8192).contains(&max_output_tokens),
            "Tachi max_tokens must be between 1 and 8192"
        );
        ensure!(
            (1..=60_000).contains(&deadline_ms),
            "Tachi timeout must be between 1 and 60000 milliseconds"
        );
        Ok(Self {
            max_output_tokens,
            deadline_ms,
            socket,
        })
    }

    fn prepare_call(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        temperature: Option<f64>,
        stream: bool,
    ) -> Result<(Value, Vec<String>)> {
        ensure!(
            temperature.is_none_or(|t| (0.0..=2.0).contains(&t)),
            "Unsupported Tachi temperature"
        );
        let (instructions, input) = mapping::input(messages)?;
        let tools = mapping::normalize_tools(tools)?;
        let names = tools
            .iter()
            .filter_map(|t| t["name"].as_str().map(str::to_owned))
            .collect();
        let call = json!({"instructions": instructions, "input": input, "tools": tools,
            "stream": stream, "temperature": temperature, "max_output_tokens": self.max_output_tokens,
            "deadline_ms": self.deadline_ms});
        Ok((call, names))
    }

    async fn request(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        model: &str,
        temperature: Option<f64>,
    ) -> Result<ChatResponse> {
        let context = crate::broker_turn::current()?;
        let (call, names) = self.prepare_call(messages, tools, temperature, false)?;
        let reply = transport::invoke(
            &self.socket,
            context.conversation,
            context.turn,
            model,
            call,
            |binding, receipt| context.record(&binding.id, binding.binding, receipt),
        )
        .await?;
        let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
        mapping::response(&reply.output, &reply.receipt, &name_refs)
    }

    fn stream_request(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        model: &str,
        temperature: Option<f64>,
        options: StreamOptions,
    ) -> BoxStream<'static, StreamResult<StreamEvent>> {
        let context = match crate::broker_turn::current() {
            Ok(context) => context,
            Err(err) => {
                return stream::once(async move {
                    Err(StreamError::NoReplay(ProviderNoReplay(err.to_string())))
                })
                .boxed();
            }
        };
        let (call, names) = match self.prepare_call(messages, tools, temperature, options.enabled) {
            Ok(pair) => pair,
            Err(err) => {
                return stream::once(async move {
                    Err(StreamError::NoReplay(ProviderNoReplay(err.to_string())))
                })
                .boxed();
            }
        };
        let socket = self.socket.clone();
        let model = model.to_owned();
        let (tx, rx) = mpsc::unbounded_channel::<String>();
        let fut = Box::pin(async move {
            let reply = transport::invoke_with_events(
                &socket,
                context.conversation,
                context.turn,
                &model,
                call,
                |binding, receipt| context.record(&binding.id, binding.binding, receipt),
                |frame| {
                    if matches!(
                        frame["event"].as_str(),
                        Some("response.output_text.delta" | "response.refusal.delta")
                    ) && let Some(delta) = frame["delta"].as_str()
                        && !delta.is_empty()
                    {
                        let _ = tx.send(delta.to_owned());
                    }
                    Ok(())
                },
            )
            .await?;
            let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
            mapping::response(&reply.output, &reply.receipt, &name_refs)
        });
        LiveBrokerStream::new(rx, fut).boxed()
    }
}

#[async_trait]
impl ModelProvider for TachiProvider {
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            native_tool_calling: true,
            ..ProviderCapabilities::default()
        }
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    fn supports_streaming_tool_events(&self) -> bool {
        true
    }

    fn default_max_tokens(&self) -> u32 {
        self.max_output_tokens
    }
    fn default_timeout_secs(&self) -> u64 {
        self.deadline_ms.div_ceil(1000)
    }
    fn default_wire_api(&self) -> &str {
        "responses"
    }

    // Network-kill and blocked-domain gates apply to the real upstream of this
    // fixed broker profile, even though the first hop is a local Unix socket.
    fn endpoint_host(&self) -> Option<String> {
        Some("api.openai.com".into())
    }

    fn uses_broker_receipts(&self, _model: &str) -> bool {
        true
    }

    fn convert_tools(&self, tools: &[ToolSpec]) -> ToolsPayload {
        ToolsPayload::OpenAI {
            tools: tools_payload(tools),
        }
    }

    async fn chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        temperature: Option<f64>,
    ) -> Result<String> {
        let mut history = Vec::with_capacity(2);
        if let Some(system) = system_prompt {
            history.push(ChatMessage::system(system));
        }
        history.push(ChatMessage::user(message));
        self.chat_with_history(&history, model, temperature).await
    }

    async fn chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: Option<f64>,
    ) -> Result<String> {
        self.request(messages, &[], model, temperature)
            .await
            .and_then(|response| response.text.context("Missing text from Tachi inference"))
            .map_err(no_replay)
    }

    async fn chat(
        &self,
        request: ChatRequest<'_>,
        model: &str,
        temperature: Option<f64>,
    ) -> Result<ChatResponse> {
        if request.thinking.is_some() {
            return Err(ProviderNoReplay(
                "Tachi inference does not support extended thinking".into(),
            )
            .into());
        }
        let tools = tools_payload(request.tools.unwrap_or_default());
        self.request(request.messages, &tools, model, temperature)
            .await
            .map_err(no_replay)
    }

    async fn chat_with_tools(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        model: &str,
        temperature: Option<f64>,
    ) -> Result<ChatResponse> {
        self.request(messages, tools, model, temperature)
            .await
            .map_err(no_replay)
    }

    fn stream_chat(
        &self,
        request: ChatRequest<'_>,
        model: &str,
        temperature: Option<f64>,
        options: StreamOptions,
    ) -> BoxStream<'static, StreamResult<StreamEvent>> {
        if request.thinking.is_some() {
            return stream::once(async {
                Err(StreamError::NoReplay(ProviderNoReplay(
                    "Tachi inference does not support extended thinking".into(),
                )))
            })
            .boxed();
        }
        let tools = tools_payload(request.tools.unwrap_or_default());
        self.stream_request(request.messages, &tools, model, temperature, options)
    }

    fn stream_chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: Option<f64>,
        options: StreamOptions,
    ) -> BoxStream<'static, StreamResult<StreamChunk>> {
        self.stream_chat(
            ChatRequest {
                messages,
                tools: None,
                thinking: None,
            },
            model,
            temperature,
            options,
        )
        .filter_map(|item| async move {
            match item {
                Ok(StreamEvent::TextDelta(chunk)) => Some(Ok(chunk)),
                Ok(StreamEvent::Final) => Some(Ok(StreamChunk::final_chunk())),
                Ok(
                    StreamEvent::ToolCall(_)
                    | StreamEvent::Usage(_)
                    | StreamEvent::PreExecutedToolCall { .. }
                    | StreamEvent::PreExecutedToolResult { .. },
                ) => None,
                Err(err) => Some(Err(err)),
            }
        })
        .boxed()
    }

    fn stream_chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        temperature: Option<f64>,
        options: StreamOptions,
    ) -> BoxStream<'static, StreamResult<StreamChunk>> {
        let mut history = Vec::with_capacity(2);
        if let Some(system) = system_prompt {
            history.push(ChatMessage::system(system));
        }
        history.push(ChatMessage::user(message));
        self.stream_chat_with_history(&history, model, temperature, options)
    }
}

impl Attributable for TachiProvider {
    fn role(&self) -> Role {
        Role::Provider(ProviderKind::Model(ModelProviderKind::OpenAi))
    }
    fn alias(&self) -> &str {
        "openai.default"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};
    use uuid::Uuid;

    fn mock_broker() -> (tempfile::TempDir, PathBuf, UnixListener) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v1.sock");
        let listener = UnixListener::bind(&path).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        (dir, path, listener)
    }

    async fn read_req(listener: &UnixListener) -> (UnixStream, Value) {
        let mut reader = BufReader::new(listener.accept().await.unwrap().0);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let outer: Value = serde_json::from_str(&line).unwrap();
        (reader.into_inner(), outer["request"].clone())
    }

    async fn send_frame(sock: &mut UnixStream, value: Value) {
        let mut bytes = serde_json::to_vec(&value).unwrap();
        bytes.push(b'\n');
        sock.write_all(&bytes).await.unwrap();
    }

    async fn admit_stream(listener: &UnixListener) -> (UnixStream, Value, Value) {
        let (mut hello_sock, hello_req) = read_req(listener).await;
        assert_eq!(hello_req["op"], "hello");
        let epoch = Uuid::new_v4();
        send_frame(
            &mut hello_sock,
            json!({"v":1,"wire":"responses","alias":"openai.default","epoch":epoch.to_string(),"tick":1,"paused":false,"capabilities":["text","function_tools","stream","uncapped_calls"]}),
        )
        .await;
        let (mut admit_sock, admit_req) = read_req(listener).await;
        assert_eq!(admit_req["op"], "admit");
        let admitted = json!({"v":1,"id":admit_req["id"],"binding":Uuid::new_v4().to_string(),"alias":"openai.default","recipient":"api.openai.com","model":"fixture","attempt":null,"state":"admitted"});
        send_frame(&mut admit_sock, admitted.clone()).await;
        let (invoke_sock, invoke_req) = read_req(listener).await;
        assert_eq!(invoke_req["op"], "invoke");
        (invoke_sock, admitted, invoke_req)
    }

    fn test_context() -> (crate::broker_turn::Context, Arc<Mutex<Vec<Option<Value>>>>) {
        let receipts = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&receipts);
        let ctx = crate::broker_turn::Context::new(
            Uuid::new_v4(),
            Uuid::new_v4(),
            move |_, _, receipt| {
                recorded.lock().unwrap().push(receipt.cloned());
                Ok(())
            },
        );
        (ctx, receipts)
    }

    #[tokio::test]
    async fn stopped_broker_stream_preserves_unavailability_and_blocks_fallback() {
        let (_dir, path, listener) = mock_broker();
        drop(listener);
        let provider = TachiProvider::with_socket(path, 128, 3000).unwrap();
        let (ctx, receipts) = test_context();
        let mut stream = crate::broker_turn::FOREGROUND.sync_scope(ctx, || {
            provider.stream_chat(
                ChatRequest {
                    messages: &[ChatMessage::user("hi")],
                    tools: None,
                    thinking: None,
                },
                "fixture",
                None,
                StreamOptions::new(true),
            )
        });
        let error = stream.next().await.unwrap().unwrap_err();
        assert!(
            matches!(&error, StreamError::InferenceUnavailable(e) if e.cause.is::<std::io::Error>())
        );
        assert!(ProviderNoReplay::in_chain(&error.into()));
        assert!(stream.next().await.is_none());
        assert!(receipts.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn streams_live_deltas_then_verified_tool_call_and_usage_without_duplication() {
        let (_dir, path, listener) = mock_broker();
        let provider = TachiProvider::with_socket(path, 128, 3000).unwrap();
        let (ctx, receipts) = test_context();
        let tools = vec![ToolSpec::new("lookup", "Lookup", json!({"type":"object"}))];
        let messages = vec![ChatMessage::user("hi")];
        let events_fut = async {
            let mut s = crate::broker_turn::FOREGROUND.sync_scope(ctx.clone(), || {
                provider.stream_chat(
                    ChatRequest {
                        messages: &messages,
                        tools: Some(&tools),
                        thinking: None,
                    },
                    "fixture",
                    None,
                    StreamOptions::new(true),
                )
            });
            let mut out = Vec::new();
            while let Some(item) = s.next().await {
                out.push(item.unwrap());
            }
            out
        };
        let server = async {
            let (mut sock, mut admitted, req) = admit_stream(&listener).await;
            assert_eq!(req["call"]["stream"], true);
            send_frame(
                &mut sock,
                json!({"event":"response.output_text.delta","output_index":0,"delta":"Hel"}),
            )
            .await;
            send_frame(
                &mut sock,
                json!({"event":"response.output_text.delta","output_index":0,"delta":"lo"}),
            )
            .await;
            send_frame(
                &mut sock,
                json!({"output":[
                    {"type":"output_text","text":"Hello"},
                    {"type":"function_call","call_id":"c1","name":"lookup","arguments":"{}"}
                ]}),
            )
            .await;
            admitted["attempt"] = json!(Uuid::new_v4().to_string());
            admitted["served_model"] = json!("fixture");
            admitted["provider_state"] = json!("completed");
            admitted["state"] = json!("completed");
            admitted["delivery"] = json!("written");
            admitted["usage"] = json!({"input_tokens":5,"output_tokens":2,"cost_micros":1});
            send_frame(&mut sock, admitted).await;
        };
        let (events, ()) = tokio::join!(events_fut, server);
        let text: String = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::TextDelta(c) => Some(c.delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "Hello");
        assert!(
            events
                .iter()
                .any(|e| matches!(e, StreamEvent::ToolCall(tc) if tc.name == "lookup"))
        );
        assert!(events.iter().any(|e| matches!(
            e,
            StreamEvent::Usage(u) if u.input_tokens == Some(5) && u.output_tokens == Some(2)
        )));
        assert!(matches!(events.last(), Some(StreamEvent::Final)));
        assert_eq!(receipts.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn divergent_terminal_snapshot_fails_no_replay() {
        let (_dir, path, listener) = mock_broker();
        let provider = TachiProvider::with_socket(path, 128, 3000).unwrap();
        let (ctx, _) = test_context();
        let messages = vec![ChatMessage::user("hi")];
        let client = async {
            let mut s = crate::broker_turn::FOREGROUND.sync_scope(ctx.clone(), || {
                provider.stream_chat(
                    ChatRequest {
                        messages: &messages,
                        tools: None,
                        thinking: None,
                    },
                    "fixture",
                    None,
                    StreamOptions::new(true),
                )
            });
            let mut last_err = None;
            while let Some(item) = s.next().await {
                if let Err(err) = item {
                    last_err = Some(err);
                }
            }
            last_err
        };
        let server = async {
            let (mut sock, mut admitted, _) = admit_stream(&listener).await;
            send_frame(
                &mut sock,
                json!({"event":"response.output_text.delta","output_index":0,"delta":"A"}),
            )
            .await;
            send_frame(
                &mut sock,
                json!({"output":[{"type":"output_text","text":"B"}]}),
            )
            .await;
            admitted["attempt"] = json!(Uuid::new_v4().to_string());
            admitted["served_model"] = json!("fixture");
            admitted["provider_state"] = json!("completed");
            admitted["state"] = json!("completed");
            admitted["delivery"] = json!("written");
            send_frame(&mut sock, admitted).await;
        };
        let (err, ()) = tokio::join!(client, server);
        assert!(matches!(err, Some(StreamError::NoReplay(_))), "{err:?}");
    }

    #[tokio::test]
    async fn dropping_stream_closes_invoke_socket_immediately() {
        let (_dir, path, listener) = mock_broker();
        let provider = TachiProvider::with_socket(path, 128, 3000).unwrap();
        let (ctx, _) = test_context();
        let messages = vec![ChatMessage::user("hi")];
        let mut s = crate::broker_turn::FOREGROUND.sync_scope(ctx, || {
            provider.stream_chat(
                ChatRequest {
                    messages: &messages,
                    tools: None,
                    thinking: None,
                },
                "fixture",
                None,
                StreamOptions::new(true),
            )
        });
        let client = async {
            let first = s.next().await.unwrap().unwrap();
            assert!(matches!(first, StreamEvent::TextDelta(c) if c.delta == "part"));
            drop(s);
        };
        let server = async {
            let (mut sock, _, _) = admit_stream(&listener).await;
            send_frame(
                &mut sock,
                json!({"event":"response.output_text.delta","output_index":0,"delta":"part"}),
            )
            .await;
            let mut buf = [0u8; 1];
            let n = tokio::time::timeout(std::time::Duration::from_secs(2), sock.read(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(n, 0, "dropping stream must close broker socket");
        };
        tokio::join!(client, server);
    }

    #[tokio::test]
    async fn interrupted_stream_reconciles_receipt_without_replay() {
        let (_dir, path, listener) = mock_broker();
        let provider = TachiProvider::with_socket(path, 128, 3000).unwrap();
        let (ctx, receipts) = test_context();
        let messages = vec![ChatMessage::user("hi")];
        let client = async {
            let mut s = crate::broker_turn::FOREGROUND.sync_scope(ctx.clone(), || {
                provider.stream_chat(
                    ChatRequest {
                        messages: &messages,
                        tools: None,
                        thinking: None,
                    },
                    "fixture",
                    None,
                    StreamOptions::new(true),
                )
            });
            let mut err = None;
            while let Some(item) = s.next().await {
                if let Err(e) = item {
                    err = Some(e);
                }
            }
            err
        };
        let server = async {
            let (mut sock, mut admitted, _) = admit_stream(&listener).await;
            send_frame(
                &mut sock,
                json!({"event":"response.output_text.delta","output_index":0,"delta":"Hi"}),
            )
            .await;
            drop(sock);
            let (mut receipt_sock, req) = read_req(&listener).await;
            assert_eq!(req["op"], "receipt");
            admitted["attempt"] = json!(Uuid::new_v4().to_string());
            admitted["served_model"] = json!("fixture");
            admitted["provider_state"] = json!("completed");
            admitted["state"] = json!("completed");
            admitted["delivery"] = json!("interrupted");
            send_frame(&mut receipt_sock, admitted).await;
        };
        let (err, ()) = tokio::join!(client, server);
        assert!(matches!(err, Some(StreamError::NoReplay(_))), "{err:?}");
        assert_eq!(receipts.lock().unwrap().len(), 2);
    }
}
