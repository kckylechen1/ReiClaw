//! Mountable synchronous MCP tools and newline-delimited JSON-RPC.
use reiclaw_character::affect::{AffectEvent, AffectEventMood, AffectMode};
use reiclaw_character_service::{CharacterService, Error};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Write},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolDefinition {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
}
pub type McpError = Error;
pub struct CharacterMcpRouter {
    service: CharacterService,
    tools: Vec<McpToolDefinition>,
}

fn tool(
    name: &'static str,
    description: &'static str,
    extra: Value,
    required: &[&str],
) -> McpToolDefinition {
    let mut properties = json!({"session_id":{"type":"string","minLength":1,"default":"default"},
                    "channel":{"type":"string"},
                    "agent_id":{"type":"string","description":"Must match the host agent."}});
    if let Some(fields) = extra.as_object() {
        for (key, value) in fields {
            properties[key] = value.clone();
        }
    }
    McpToolDefinition {
        name,
        description,
        input_schema: json!({"type":"object","properties":properties,"additionalProperties":false,"required":required}),
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reflection {
    #[serde(default)]
    owner_messages: Vec<String>,
    output: Option<Value>,
}

impl CharacterMcpRouter {
    pub fn new(service: CharacterService) -> Self {
        Self {
            service,
            tools: Self::definitions(),
        }
    }
    pub fn list_tools(&self) -> Vec<McpToolDefinition> {
        self.tools.clone()
    }
    fn definitions() -> Vec<McpToolDefinition> {
        let string = json!({"type":"string"});
        let revision = json!({"type":"integer","minimum":0});
        let target = json!({"enum":["soul","user_model"]});
        vec![
            tool(
                "character_context",
                "Project confirmed character and session context.",
                json!({}),
                &[],
            ),
            tool(
                "character_turn_begin",
                "Start a turn and obtain its revision.",
                json!({"turn_id":string}),
                &[],
            ),
            tool(
                "character_turn_end",
                "Finish once and return cleaned output.",
                json!({"turn_id":string,"assistant_output":string,"expected_revision":revision}),
                &["turn_id", "assistant_output", "expected_revision"],
            ),
            tool(
                "character_event",
                "Apply an explicit session affect event.",
                json!({"expected_revision":revision,
                    "event":{"type":"object",
                    "properties":{"mood":string,"focus":string,"afterglow":{"type":"boolean"}},"additionalProperties":false}}),
                &["expected_revision", "event"],
            ),
            tool(
                "character_reset",
                "Clear affect and turn receipts for this session.",
                json!({}),
                &[],
            ),
            tool(
                "character_affect_get",
                "Read decayed session affect.",
                json!({}),
                &[],
            ),
            tool(
                "character_persona_get",
                "Read effective persona dials.",
                json!({}),
                &[],
            ),
            tool(
                "character_soul_get",
                "Read confirmed Soul layers.",
                json!({}),
                &[],
            ),
            tool(
                "character_user_model_get",
                "Read applicable confirmed preferences.",
                json!({}),
                &[],
            ),
            tool(
                "character_propose",
                "Queue a Soul change (layer, proposal, rationale) or user_model observation (kind, statement, semantic_key, scope).",
                json!({"target":target,
                    "layer":{"enum":["principles","story","tone"]},"proposal":string,"rationale":string,
                    "story_kind":{"enum":["self","bond"]},"trait_key":string,"level":string,"retire_index":revision,
                    "kind":{"enum":["value","goal","preference","habit","constraint"]},
                    "statement":string,"semantic_key":string,"scope":string}),
                &["target"],
            ),
            tool(
                "character_reflect",
                "Check cadence, prepare input from owner_messages, or queue proposals from output.",
                json!({"owner_messages":{"type":"array","items":string},"output":{"type":["object","string"]}}),
                &[],
            ),
            tool(
                "character_review",
                "Approve or reject a pending item. Requires host permission.",
                json!({"target":target,"id":{"type":["string","integer"]},"approve":{"type":"boolean"}}),
                &["target", "id", "approve"],
            ),
            tool(
                "character_status",
                "Report storage counts and host capabilities.",
                json!({}),
                &[],
            ),
        ]
    }
    pub fn call_tool(&self, name: &str, mut args: Value) -> Result<Value, McpError> {
        let service = &self.service;
        let fields = args.as_object_mut().ok_or(Error::Invalid("arguments"))?;
        let definition = self
            .tools
            .iter()
            .find(|t| t.name == name)
            .ok_or(Error::Invalid("tool"))?;
        if fields
            .keys()
            .any(|k| definition.input_schema["properties"].get(k).is_none())
        {
            return Err(Error::Invalid("tool parameter"));
        }
        if let Some(agent) = fields.remove("agent_id")
            && agent != service.agent()
        {
            return Err(Error::Permission);
        }
        let session = fields.remove("session_id").unwrap_or(json!("default"));
        let session = session
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(Error::Invalid("session_id"))?;
        let channel = fields.remove("channel").unwrap_or(json!(""));
        let channel = channel.as_str().ok_or(Error::Invalid("channel"))?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Invalid("system clock"))?
            .as_millis() as i64;
        let expected = || {
            args["expected_revision"]
                .as_u64()
                .ok_or(Error::Invalid("expected_revision"))
        };
        let turn = || {
            args["turn_id"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or(Error::Invalid("turn_id"))
        };
        match name {
            "character_context" => service.character_context(session, channel, now),
            "character_turn_begin" => service.character_turn_begin(
                session,
                channel,
                args.get("turn_id")
                    .map(|_| turn().map(str::to_owned))
                    .transpose()?,
                now,
            ),
            "character_turn_end" => service.character_turn_end(
                session,
                turn()?,
                expected()?,
                args["assistant_output"]
                    .as_str()
                    .ok_or(Error::Invalid("assistant_output"))?,
                now,
            ),
            "character_event" => {
                let rev = expected()?;
                let mut raw = args["event"].take();
                let fields = raw.as_object().ok_or(Error::Invalid("event"))?;
                if fields
                    .keys()
                    .any(|key| !matches!(key.as_str(), "mood" | "focus" | "afterglow"))
                {
                    return Err(Error::Invalid("event field"));
                }
                if let Some(mood) = raw["mood"].as_str() {
                    raw["mood"] = json!(
                        AffectEventMood::parse_for_mode(mood, AffectMode::Intimate)
                            .ok_or(Error::Invalid("mood"))?
                    );
                }
                service.character_event(
                    session,
                    rev,
                    serde_json::from_value::<AffectEvent>(raw)?,
                    now,
                )
            }
            "character_reset" => service.character_reset(session),
            "character_affect_get" => service.character_affect_get(session, now),
            "character_persona_get" => Ok(json!(service.character_persona_get(now)?)),
            "character_soul_get" => Ok(json!(service.character_soul_get(now)?)),
            "character_user_model_get" => {
                Ok(json!({"revisions":service.character_user_model_get(session,channel,now)?}))
            }
            "character_propose" => {
                service.character_propose(session, serde_json::from_value(args)?, now)
            }
            "character_reflect" => {
                let reflection: Reflection = serde_json::from_value(args)?;
                let output = reflection.output.map(|v| match v {
                    Value::String(s) => s,
                    other => other.to_string(),
                });
                service.character_reflect(
                    session,
                    &reflection.owner_messages,
                    output.as_deref(),
                    now,
                )
            }
            "character_review" => service.character_review(serde_json::from_value(args)?, now),
            "character_status" => service.character_status(),
            _ => Err(Error::Invalid("tool")),
        }
    }
    pub fn handle_jsonrpc(&self, request: Value) -> Option<Value> {
        let id = &request["id"];
        if request["jsonrpc"] != "2.0"
            || !request["method"].is_string()
            || !(id.is_null() || id.is_string() || id.is_number())
        {
            return Some(rpc_error(&Value::Null, -32600, "Invalid request"));
        }
        request.get("id")?;
        let params = &request["params"];
        let result = match request["method"].as_str()? {
            "initialize" => {
                let protocol = params["protocolVersion"]
                    .as_str()
                    .filter(|v| {
                        matches!(
                            *v,
                            "2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25"
                        )
                    })
                    .unwrap_or("2025-06-18");
                json!({"protocolVersion":protocol,"capabilities":{"tools":{}},
                    "serverInfo":{"name":"reiclaw-character-server","version":env!("CARGO_PKG_VERSION")}})
            }
            "notifications/initialized" => return None,
            "ping" => json!({}),
            "tools/list" => json!({"tools":self.list_tools()}),
            "tools/call" => {
                let Some(name) = params["name"].as_str() else {
                    return Some(rpc_error(id, -32602, "Missing tool name"));
                };
                match self.call_tool(name, params.get("arguments").cloned().unwrap_or(json!({}))) {
                    Ok(value) => {
                        json!({"content":[{"type":"text","text":value.to_string()}],"structuredContent":value,"isError":false})
                    }
                    Err(Error::Invalid("tool")) => {
                        return Some(rpc_error(id, -32602, "Unknown tool"));
                    }
                    Err(error) => {
                        json!({"content":[{"type":"text","text":error.to_string()}],"isError":true})
                    }
                }
            }
            _ => return Some(rpc_error(id, -32601, "Method not found")),
        };
        Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }
    pub fn serve_stdio<R: BufRead, W: Write>(&self, reader: R, mut writer: W) -> io::Result<()> {
        for line in reader.lines() {
            let response = match serde_json::from_str(&line?) {
                Ok(request) => self.handle_jsonrpc(request),
                Err(_) => Some(rpc_error(&Value::Null, -32700, "Parse error")),
            };
            if let Some(response) = response {
                serde_json::to_writer(&mut writer, &response)?;
                writer.write_all(b"\n")?;
                writer.flush()?;
            }
        }
        Ok(())
    }
}
fn rpc_error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
