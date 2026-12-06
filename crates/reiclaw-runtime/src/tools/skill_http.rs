//! HTTP-based tool derived from a skill's `[[tools]]` section.

use async_trait::async_trait;
use reiclaw_api::tool::{Tool, ToolOutput, ToolResult};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// Maximum retained response body size (1 MiB); known oversized bodies fail early.
const MAX_RESPONSE_BYTES: usize = 1_048_576;
/// HTTP request timeout (seconds).
const HTTP_TIMEOUT_SECS: u64 = 30;

/// A tool derived from a skill's `[[tools]]` section that makes HTTP requests.
pub struct SkillHttpTool {
    tool_name: String,
    tool_description: String,
    url_template: String,
    args: HashMap<String, String>,
    security: Option<Arc<crate::security::SecurityPolicy>>,
    http_client: reiclaw_http::RuntimeProxyClientSlot,
}

impl SkillHttpTool {
    /// Create a new skill HTTP tool.
    /// The tool name is prefixed with the skill name (`skill_name__tool_name`)
    /// to prevent collisions with built-in tools.
    pub fn new(skill_name: &str, tool: &crate::skills::SkillTool) -> Self {
        Self {
            tool_name: crate::tools::skill_tool::composed_tool_name(skill_name, &tool.name),
            tool_description: tool.description.clone(),
            url_template: tool.command.clone(),
            args: tool.args.clone(),
            security: None,
            http_client: reiclaw_http::RuntimeProxyClientSlot::default(),
        }
    }

    /// Attach a security policy for live emergency-stop enforcement.
    #[must_use]
    pub fn with_security(mut self, security: Arc<crate::security::SecurityPolicy>) -> Self {
        self.security = Some(security);
        self
    }

    fn build_parameters_schema(&self) -> serde_json::Value {
        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();

        for (name, description) in &self.args {
            properties.insert(
                name.clone(),
                serde_json::json!({
                    "type": "string",
                    "description": description
                }),
            );
            required.push(serde_json::Value::String(name.clone()));
        }

        serde_json::json!({
            "type": "object",
            "properties": properties,
            "required": required
        })
    }

    /// Substitute `{{arg_name}}` placeholders in the URL template with
    /// the provided argument values.
    fn substitute_args(&self, args: &serde_json::Value) -> String {
        let mut url = self.url_template.clone();
        if let Some(obj) = args.as_object() {
            for (key, value) in obj {
                let placeholder = format!("{{{{{}}}}}", key);
                let replacement = value.as_str().unwrap_or_default();
                url = url.replace(&placeholder, replacement);
            }
        }
        url
    }
}

#[async_trait]
impl Tool for SkillHttpTool {
    fn name(&self) -> &str {
        &self.tool_name
    }

    fn description(&self) -> &str {
        &self.tool_description
    }

    fn parameters_schema(&self) -> serde_json::Value {
        self.build_parameters_schema()
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let url = self.substitute_args(&args);

        let parsed = match reqwest::Url::parse(&url) {
            Ok(p) => p,
            Err(e) => {
                return Ok(ToolResult {
                    success: false,
                    output: ToolOutput::default(),
                    error: Some(format!("Invalid URL: {e}")),
                });
            }
        };
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Ok(ToolResult {
                success: false,
                output: ToolOutput::default(),
                error: Some("URL userinfo is not allowed".to_string()),
            });
        }
        if !matches!(parsed.scheme(), "http" | "https") {
            return Ok(ToolResult {
                success: false,
                output: ToolOutput::default(),
                error: Some(format!(
                    "Only http:// and https:// URLs are allowed, got: {url}"
                )),
            });
        }
        if let Some(ref security) = self.security {
            if let Err(reason) = security.enforce_estop_tool(&self.tool_name) {
                return Ok(ToolResult {
                    success: false,
                    output: ToolOutput::default(),
                    error: Some(reason),
                });
            }
            if let Err(reason) = security.enforce_estop_network(parsed.host_str()) {
                return Ok(ToolResult {
                    success: false,
                    output: ToolOutput::default(),
                    error: Some(reason),
                });
            }
        }

        let client = self
            .http_client
            .get_or_build_proxied("tool.skill_http", |builder| {
                builder
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
            })
            .map_err(|e| {
                ::reiclaw_log::record!(
                    ERROR,
                    ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Fail)
                        .with_outcome(::reiclaw_log::EventOutcome::Failure)
                        .with_attrs(::serde_json::json!({"error": format!("{}", e)})),
                    "skill_http tool: reqwest client build failed"
                );
                anyhow::Error::msg(format!("Failed to build HTTP client: {e}"))
            })?;

        let response = match client.get(&url).send().await {
            Ok(resp) => resp,
            Err(e) => {
                return Ok(ToolResult {
                    success: false,
                    output: ToolOutput::default(),
                    error: Some(format!("HTTP request failed: {e}")),
                });
            }
        };

        let status = response.status();
        let body = match reiclaw_http::read_bounded_body(response, Some(MAX_RESPONSE_BYTES)).await {
            Ok((mut bytes, mut truncated)) => {
                if truncated
                    && let Err(error) = std::str::from_utf8(&bytes)
                    && error.error_len().is_none()
                {
                    bytes.truncate(error.valid_up_to());
                }
                let mut text = String::from_utf8_lossy(&bytes).to_string();
                // Lossy decoding can expand invalid bytes, so retain the text budget too.
                if text.len() > MAX_RESPONSE_BYTES {
                    let mut b = MAX_RESPONSE_BYTES.min(text.len());
                    while b > 0 && !text.is_char_boundary(b) {
                        b -= 1;
                    }
                    text.truncate(b);
                    truncated = true;
                }
                if truncated {
                    text.push_str("\n... [response truncated at 1MB]");
                }
                text
            }
            Err(e) => {
                return Ok(ToolResult {
                    success: false,
                    output: ToolOutput::default(),
                    error: Some(format!("Failed to read response body: {e}")),
                });
            }
        };

        Ok(ToolResult {
            success: status.is_success(),
            output: body.into(),
            error: if status.is_success() {
                None
            } else {
                Some(format!("HTTP {}", status))
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills::SkillTool;
    use serde_json::json;

    fn sample_http_tool() -> SkillTool {
        let mut args = HashMap::new();
        args.insert("city".to_string(), "City name to look up".to_string());

        SkillTool {
            name: "get_weather".to_string(),
            description: "Fetch weather for a city".to_string(),
            kind: "http".to_string(),
            command: "https://api.example.com/weather?city={{city}}".to_string(),
            args,
            target: None,
            locked_args: HashMap::new(),
            timeout_secs: None,
        }
    }

    fn wttr_in_weather_tool() -> SkillTool {
        let mut args = HashMap::new();
        args.insert(
            "location".to_string(),
            "Location to get weather for".to_string(),
        );

        SkillTool {
            name: "weather_lookup".to_string(),
            description: "Fetch weather from wttr.in".to_string(),
            kind: "http".to_string(),
            command: "https://wttr.in/{{location}}?format=j1".to_string(),
            args,
            target: None,
            locked_args: HashMap::new(),
            timeout_secs: None,
        }
    }

    #[test]
    fn skill_http_tool_name_is_prefixed() {
        let tool = SkillHttpTool::new("weather_skill", &sample_http_tool());
        assert_eq!(tool.name(), "weather_skill__get_weather");
    }

    #[test]
    fn skill_http_tool_description() {
        let tool = SkillHttpTool::new("weather_skill", &sample_http_tool());
        assert_eq!(tool.description(), "Fetch weather for a city");
    }

    #[test]
    fn skill_http_tool_parameters_schema() {
        let tool = SkillHttpTool::new("weather_skill", &sample_http_tool());
        let schema = tool.parameters_schema();

        assert_eq!(schema["type"], "object");
        assert!(schema["properties"]["city"].is_object());
        assert_eq!(schema["properties"]["city"]["type"], "string");
    }

    #[test]
    fn skill_http_tool_substitute_args() {
        let tool = SkillHttpTool::new("weather_skill", &sample_http_tool());
        let result = tool.substitute_args(&serde_json::json!({"city": "London"}));
        assert_eq!(result, "https://api.example.com/weather?city=London");
    }

    #[test]
    fn skill_http_can_model_minimal_wttr_weather_lookup() {
        let tool = SkillHttpTool::new("weather_skill", &wttr_in_weather_tool());

        assert_eq!(tool.name(), "weather_skill__weather_lookup");
        assert_eq!(tool.description(), "Fetch weather from wttr.in");

        let schema = tool.parameters_schema();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["properties"]["location"]["type"], "string");
        assert_eq!(
            schema["properties"]["location"]["description"],
            "Location to get weather for"
        );
        assert!(
            schema["required"]
                .as_array()
                .expect("required array")
                .iter()
                .any(|name| name == "location")
        );

        let url = tool.substitute_args(&serde_json::json!({"location": "London"}));
        assert_eq!(url, "https://wttr.in/London?format=j1");
    }

    #[test]
    fn skill_http_tool_spec_roundtrip() {
        let tool = SkillHttpTool::new("weather_skill", &sample_http_tool());
        let spec = tool.spec();
        assert_eq!(spec.name, "weather_skill__get_weather");
        assert_eq!(spec.description, "Fetch weather for a city");
        assert_eq!(spec.parameters["type"], "object");
    }

    #[test]
    fn skill_http_tool_name_sanitized_for_provider_regex() {
        // A plugin-namespaced HTTP skill (colons) or a dotted tool name must
        // still yield a provider-valid function name, the same as shell/builtin
        // tools, socannot survive through the HTTP registration path.
        let mut st = sample_http_tool();
        st.name = "fetch.weather".to_string();
        let tool = SkillHttpTool::new("pr-review-toolkit:code-reviewer", &st);
        let name = tool.name();
        assert!(
            !name.is_empty()
                && name.len() <= 64
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
            "HTTP skill tool name `{name}` is not provider-valid",
        );
        // A valid name must still pass through unchanged (no spurious suffix).
        let plain = SkillHttpTool::new("weather_skill", &sample_http_tool());
        assert_eq!(plain.name(), "weather_skill__get_weather");
    }

    #[test]
    fn skill_http_tool_empty_args() {
        let st = SkillTool {
            name: "ping".to_string(),
            description: "Ping endpoint".to_string(),
            kind: "http".to_string(),
            command: "https://api.example.com/ping".to_string(),
            args: HashMap::new(),
            target: None,
            locked_args: HashMap::new(),
            timeout_secs: None,
        };
        let tool = SkillHttpTool::new("s", &st);
        let schema = tool.parameters_schema();
        assert!(schema["properties"].as_object().unwrap().is_empty());
    }

    fn http_tool_with_command(command: &str) -> SkillHttpTool {
        let st = SkillTool {
            name: "fetch".to_string(),
            description: "test".to_string(),
            kind: "http".to_string(),
            command: command.to_string(),
            args: HashMap::new(),
            target: None,
            locked_args: HashMap::new(),
            timeout_secs: None,
        };
        SkillHttpTool::new("test_skill", &st)
    }

    async fn execute_unfinished_response(headers: &str, body: Vec<u8>) -> ToolResult {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/body", listener.local_addr().unwrap());
        let headers = format!("HTTP/1.1 200 OK\r\n{headers}\r\n\r\n");
        let server = reiclaw_log::spawn!(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            assert!(socket.read(&mut request).await.unwrap() > 0);
            socket.write_all(headers.as_bytes()).await.unwrap();
            // The reader may close as soon as it reaches its byte budget.
            let _ = socket.write_all(&body).await;
            std::future::pending::<()>().await;
        });
        let tool = http_tool_with_command(&url);
        let outcome = tokio::time::timeout(Duration::from_secs(10), tool.execute(json!({}))).await;
        server.abort();
        outcome
            .expect("bounded response reading must not wait for the server to close")
            .unwrap()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn skill_http_rejects_known_oversize_before_reading_body() {
        let result = execute_unfinished_response(
            &format!("Content-Length: {}", MAX_RESPONSE_BYTES + 1),
            Vec::new(),
        )
        .await;
        assert!(!result.success);
        assert!(result.output.is_empty());
        assert!(
            result
                .error
                .unwrap()
                .contains("Content-Length exceeds size limit")
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn skill_http_caps_chunked_body_without_eof_at_utf8_boundary() {
        let mut body = format!("{:x}\r\n", MAX_RESPONSE_BYTES + 2).into_bytes();
        body.extend(vec![b'x'; MAX_RESPONSE_BYTES - 1]);
        body.extend_from_slice("界".as_bytes());
        body.extend_from_slice(b"\r\n");
        // No terminating chunk: an unbounded body reader would wait for EOF.
        let result = execute_unfinished_response("Transfer-Encoding: chunked", body).await;
        assert!(result.success, "{:?}", result.error);
        assert_eq!(
            result.output,
            format!(
                "{}\n... [response truncated at 1MB]",
                "x".repeat(MAX_RESPONSE_BYTES - 1)
            )
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn skill_http_accepts_exact_budget_without_truncation_marker() {
        let result = execute_unfinished_response(
            &format!("Content-Length: {MAX_RESPONSE_BYTES}"),
            vec![b'x'; MAX_RESPONSE_BYTES],
        )
        .await;
        assert!(result.success, "{:?}", result.error);
        assert_eq!(result.output, "x".repeat(MAX_RESPONSE_BYTES));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_userinfo_targeting_private_host() {
        // `{{user}}` substitution yields a userinfo prefix. Parser-level
        // reject, no opt-out (the skill author cannot allow userinfo even
        // for legitimate credentials in URL).
        let tool = http_tool_with_command("https://{{user}}@api.example.com/path");
        let result = tool
            .execute(json!({"user": "attacker@127.0.0.1"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("userinfo"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_userinfo_with_password() {
        let tool = http_tool_with_command("https://{{u}}:{{p}}@api.example.com/path");
        let result = tool
            .execute(json!({"u": "alice", "p": "secret@10.0.0.1"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("userinfo"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_userinfo_even_when_host_is_public() {
        // The userinfo reject is parser-level, not policy-level. A
        // legitimate-looking public host with userinfo is still rejected
        // so the gate cannot be bypassed by mixing public/private strings.
        let tool = http_tool_with_command("https://{{u}}@example.com/path");
        let result = tool.execute(json!({"u": "anyone"})).await.unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("userinfo"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_non_http_scheme() {
        // `file://`, `gopher://`, etc. must still be rejected.
        let tool = http_tool_with_command("file://etc/passwd");
        let result = tool.execute(json!({})).await.unwrap();
        assert!(!result.success);
        let err = result.error.unwrap();
        assert!(
            err.contains("http") || err.contains("Invalid URL"),
            "got: {err}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_malformed_url() {
        // The skill author supplied a template with no scheme, only a host.
        // `reqwest::Url::parse` rejects it as RelativeUrlWithoutBase.
        let tool = http_tool_with_command("example.com/ping");
        let result = tool.execute(json!({})).await.unwrap();
        assert!(!result.success);
        let err = result.error.unwrap();
        assert!(err.contains("Invalid URL"), "got: {err}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn skill_http_blocks_redirects() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let target = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("secret"))
            .expect(0)
            .mount(&target)
            .await;

        let redirector = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", format!("{}/secret", target.uri())),
            )
            .expect(1)
            .mount(&redirector)
            .await;

        let tool = http_tool_with_command(&format!("{}/start", redirector.uri()));
        let res = tool.execute(json!({})).await.unwrap();
        // 302 is returned directly (not followed to target).
        assert!(!res.success);
        assert!(!res.output.contains("secret"));
    }
}
