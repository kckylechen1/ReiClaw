//! Explicit foreground chat route through the owner's local Tachi inference broker.
mod mapping;
mod transport;

use crate::traits::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ProviderCapabilities, ProviderNoReplay,
    ToolsPayload,
};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use reiclaw_api::attribution::{Attributable, ModelProviderKind, ProviderKind, Role};
use reiclaw_api::tool::ToolSpec;
use serde_json::{Value, json};
use std::path::PathBuf;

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
    ProviderNoReplay(error.to_string()).into()
}

impl TachiProvider {
    pub fn new(max_output_tokens: u32, deadline_ms: u64) -> Result<Self> {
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
            socket: default_socket()?,
        })
    }

    async fn request(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        model: &str,
        temperature: Option<f64>,
    ) -> Result<ChatResponse> {
        let context = crate::broker_turn::current()?;
        ensure!(
            temperature.is_none_or(|t| (0.0..=2.0).contains(&t)),
            "Unsupported Tachi temperature"
        );
        let (instructions, input) = mapping::input(messages)?;
        let tools = mapping::normalize_tools(tools)?;
        let call = json!({"instructions": instructions, "input": input, "tools": tools,
            "stream": false, "temperature": temperature, "max_output_tokens": self.max_output_tokens,
            "deadline_ms": self.deadline_ms});
        let reply = transport::invoke(
            &self.socket,
            context.conversation,
            context.turn,
            model,
            call,
            |binding, receipt| context.record(&binding.id, binding.binding, receipt),
        )
        .await?;
        let names: Vec<_> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        mapping::response(&reply.output, &reply.receipt, &names)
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
}

impl Attributable for TachiProvider {
    fn role(&self) -> Role {
        Role::Provider(ProviderKind::Model(ModelProviderKind::OpenAi))
    }
    fn alias(&self) -> &str {
        "openai.default"
    }
}
