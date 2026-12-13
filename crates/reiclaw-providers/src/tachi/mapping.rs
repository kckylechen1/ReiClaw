//! Text and native function history accepted by the Tachi inference pilot.
use crate::traits::{ChatMessage, ChatResponse, TokenUsage, ToolCall, ToolResultMessage};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;

fn valid_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn object_arguments(value: &str) -> bool {
    serde_json::from_str::<Value>(value).is_ok_and(|v| v.is_object())
}

fn message(role: &str, content: &str) -> Value {
    let kind = if role == "user" {
        "input_text"
    } else {
        "output_text"
    };
    json!({"type":"message","role":role,"content":[{"type":kind,"text":content}]})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssistantHistory {
    content: Option<String>,
    tool_calls: Vec<ToolCall>,
    reasoning_content: Option<String>,
}

pub(super) fn input(messages: &[ChatMessage]) -> Result<(String, Vec<Value>)> {
    let mut instructions = Vec::new();
    let mut items = Vec::new();
    for m in messages {
        match m.role.as_str() {
            "system" => instructions.push(m.content.as_str()),
            "user" => {
                ensure!(
                    crate::multimodal::parse_image_markers(&m.content)
                        .1
                        .is_empty(),
                    "Tachi inference accepts text input only"
                );
                items.push(message("user", &m.content));
            }
            "assistant" => {
                let envelope = serde_json::from_str::<Value>(&m.content)
                    .ok()
                    .filter(|v| v.get("tool_calls").is_some());
                let Some(value) = envelope else {
                    items.push(message("assistant", &m.content));
                    continue;
                };
                let history: AssistantHistory = serde_json::from_value(value)
                    .context("Unsupported assistant tool history for Tachi inference")?;
                ensure!(
                    history.reasoning_content.is_none(),
                    "Tachi inference cannot replay reasoning history"
                );
                if let Some(text) = history.content {
                    items.push(message("assistant", &text));
                }
                for call in history.tool_calls {
                    ensure!(
                        call.extra_content.is_none()
                            && valid_id(&call.id)
                            && valid_id(&call.name)
                            && object_arguments(&call.arguments),
                        "Unsupported function history for Tachi inference"
                    );
                    items.push(json!({"type":"function_call","call_id":call.id,"name":call.name,"arguments":call.arguments}));
                }
            }
            "tool" => {
                let result: ToolResultMessage = serde_json::from_str(&m.content)
                    .context("Tachi inference requires a structured tool result with a call ID")?;
                ensure!(
                    valid_id(&result.tool_call_id),
                    "Invalid tool result ID for Tachi inference"
                );
                ensure!(
                    crate::multimodal::parse_image_markers(&result.content)
                        .1
                        .is_empty(),
                    "Tachi inference accepts text tool output only"
                );
                items.push(json!({"type":"function_call_output","call_id":result.tool_call_id,"output":result.content}));
            }
            _ => bail!("Unsupported message role for Tachi inference"),
        }
    }
    ensure!(
        (1..=128).contains(&items.len()),
        "Tachi inference requires 1 to 128 input items"
    );
    Ok((instructions.join("\n\n"), items))
}

/// Public chat_with_tools callers may pass the OpenAI nested function envelope
/// or a Responses function. The wire accepts only the latter.
pub(super) fn normalize_tools(tools: &[Value]) -> Result<Vec<Value>> {
    let mut names = HashSet::new();
    ensure!(
        tools.len() <= 64,
        "Tachi inference supports up to 64 function tools"
    );
    let mut result = Vec::with_capacity(tools.len());
    for tool in tools {
        ensure!(
            tool["type"] == "function",
            "Tachi inference accepts function tools only"
        );
        let nested = tool.get("function");
        let definition = nested.unwrap_or(tool);
        if nested.is_some() {
            ensure!(
                tool.as_object().is_some_and(|m| m.len() == 2) && definition.get("type").is_none(),
                "Unsupported nested Tachi function declaration"
            );
        }
        let fields = definition
            .as_object()
            .context("Invalid Tachi function tool")?;
        ensure!(
            fields.keys().all(|key| matches!(
                key.as_str(),
                "type" | "name" | "description" | "parameters" | "strict"
            )),
            "Unsupported Tachi function attribute"
        );
        let name = definition["name"]
            .as_str()
            .filter(|s| valid_id(s))
            .context("Invalid Tachi function name")?;
        ensure!(names.insert(name), "Duplicate Tachi function name");
        let description = fields
            .get("description")
            .map(|v| v.as_str().context("Invalid Tachi function description"))
            .transpose()?
            .unwrap_or_default();
        let strict = fields
            .get("strict")
            .map(|v| v.as_bool().context("Invalid Tachi function strict flag"))
            .transpose()?
            .unwrap_or_default();
        ensure!(
            definition["parameters"].is_object(),
            "Tachi functions require a parameter schema"
        );
        result.push(json!({
            "type": "function",
            "name": name,
            "description": description,
            "parameters": definition["parameters"],
            "strict": strict,
        }));
    }
    Ok(result)
}

pub(super) fn response(items: &[Value], receipt: &Value, names: &[&str]) -> Result<ChatResponse> {
    let mut text = String::new();
    let mut calls = Vec::new();
    let mut ids = HashSet::new();
    let mut refused = false;
    for item in items {
        match item["type"].as_str() {
            Some("output_text") => {
                text.push_str(item["text"].as_str().context("Invalid Tachi output text")?)
            }
            Some("refusal") => {
                text.push_str(item["refusal"].as_str().context("Invalid Tachi refusal")?);
                refused = true;
            }
            Some("function_call") => {
                let id = item["call_id"]
                    .as_str()
                    .filter(|s| valid_id(s))
                    .context("Invalid Tachi function call ID")?;
                let name = item["name"]
                    .as_str()
                    .filter(|s| names.contains(s))
                    .context("Tachi returned an unoffered function")?;
                let arguments = item["arguments"]
                    .as_str()
                    .filter(|s| object_arguments(s))
                    .context("Invalid Tachi function arguments")?;
                ensure!(ids.insert(id), "Duplicate Tachi function call ID");
                calls.push(ToolCall {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    arguments: arguments.to_owned(),
                    extra_content: None,
                });
            }
            _ => bail!("Unsupported Tachi output item"),
        }
    }
    ensure!(
        !refused || calls.is_empty(),
        "Tachi returned both refusal and function calls"
    );
    ensure!(
        !text.trim().is_empty() || !calls.is_empty(),
        "Tachi inference returned empty output"
    );
    let usage = match receipt.get("usage") {
        None | Some(Value::Null) => None,
        Some(value) => Some(TokenUsage {
            input_tokens: Some(
                value["input_tokens"]
                    .as_u64()
                    .context("Invalid Tachi input token count")?,
            ),
            output_tokens: Some(
                value["output_tokens"]
                    .as_u64()
                    .context("Invalid Tachi output token count")?,
            ),
            cached_input_tokens: None,
        }),
    };
    Ok(ChatResponse {
        text: (!text.is_empty()).then_some(text),
        tool_calls: calls,
        usage,
        reasoning_content: None,
    })
}

#[cfg(test)]
mod tests;
