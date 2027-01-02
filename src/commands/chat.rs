//! `rei chat`: a thin client of the gateway's chat socket.
//!
//! The gateway owns the conversation; this command only attaches to a
//! session, forwards what the user types and renders what every attached
//! client receives. Closing it leaves a running turn going.

use std::borrow::Cow;
use std::io::Write;

use anyhow::Result;
use reiclaw_gateway_client::{Client, ConnectOptions, Decision, Frame, Rejected};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::config::Config;

/// This machine's gateway as a WebSocket base URL.
fn local_gateway_url(config: &Config) -> String {
    let host = match config.gateway.host.as_str() {
        "0.0.0.0" => "127.0.0.1",
        "::" | "[::]" => "[::1]",
        host => host,
    };
    let prefix = config.gateway.path_prefix.as_deref().unwrap_or("");
    format!("ws://{host}:{}{prefix}", config.gateway.port)
}

/// Resolve a plaintext token from the environment or paired client configuration.
fn resolve_gateway_bearer_token(config: &Config) -> Option<String> {
    for key in ["REI_GATEWAY_TOKEN", "REI_ACP_BRIDGE_TOKEN"] {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    config
        .gateway
        .paired_tokens
        .iter()
        .map(|t| t.trim())
        .find(|t| t.starts_with("zc_"))
        .map(str::to_string)
}

/// What a typed line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Input<'a> {
    Quit,
    Cancel,
    Nothing,
    Message(&'a str),
    Answer { request_id: &'a str, text: &'a str },
    InvalidAnswer,
}

fn parse_input(line: &str) -> Input<'_> {
    let line = line.trim();
    if let Some(rest) = line.strip_prefix("/answer") {
        if rest.is_empty() {
            return Input::InvalidAnswer;
        }
        if rest.starts_with(char::is_whitespace) {
            return match rest.trim_start().split_once(char::is_whitespace) {
                Some((request_id, text)) if !request_id.is_empty() && !text.trim().is_empty() => {
                    Input::Answer {
                        request_id,
                        text: text.trim(),
                    }
                }
                _ => Input::InvalidAnswer,
            };
        }
    }
    match line {
        "/quit" | "/exit" => Input::Quit,
        "/cancel" => Input::Cancel,
        "" => Input::Nothing,
        text => Input::Message(text),
    }
}

/// A disallowed standing grant leaves a one-shot prompt open.
fn parse_decision(line: &str, single_use: bool) -> Option<Decision> {
    match line.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => Some(Decision::Approve),
        "a" | "always" => (!single_use).then_some(Decision::Always),
        _ => Some(Decision::Deny),
    }
}

pub async fn run(
    config: &Config,
    agent: String,
    session: String,
    gateway: Option<String>,
    message: Option<String>,
) -> Result<()> {
    let gateway = gateway.unwrap_or_else(|| local_gateway_url(config));
    let options = ConnectOptions {
        gateway: gateway.clone(),
        agent: agent.clone(),
        session_id: Some(session),
        token: resolve_gateway_bearer_token(config),
    };
    let mut client = match Client::connect_with_surface(&options, "cli").await {
        Ok(client) => client,
        Err(e) => {
            ::reiclaw_log::record!(
                WARN,
                ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Fail)
                    .with_outcome(::reiclaw_log::EventOutcome::Failure)
                    .with_attrs(::serde_json::json!({
                        "gateway": &gateway,
                        "error": format!("{e:#}"),
                    })),
                "chat could not attach to the gateway"
            );
            // A refusal (unknown agent, bad token) needs a different fix
            // than an unreachable gateway.
            if e.downcast_ref::<Rejected>().is_some() {
                anyhow::bail!("The gateway at {gateway} refused the chat: {e:#}");
            }
            anyhow::bail!(
                "Could not attach to the gateway at {gateway}: {e:#}. Start it with `rei daemon` or `rei gateway start`, or pass --gateway."
            );
        }
    };

    let one_shot = message.is_some();
    if let Some(message) = message {
        client.send_message(&message).await?;
    }

    if !one_shot {
        let history = client.session().message_count.to_string();
        let session_id = client.session().session_id.clone();
        println!(
            "Session {session_id} with {agent}, {history} earlier messages. /quit leaves, /cancel or Ctrl+C stops a running turn."
        );
    }
    chat_loop(&mut client, BufReader::new(tokio::io::stdin()), one_shot).await?;
    client.close().await
}

async fn chat_loop<R: tokio::io::AsyncBufRead + Unpin>(
    client: &mut Client,
    input: R,
    one_shot: bool,
) -> Result<()> {
    let mut stdin = input.lines();
    let mut stdin_active = true;

    let mut pending_approval: Option<(String, bool)> = None;
    let mut preview = Some(String::new());
    loop {
        tokio::select! {
            line = stdin.next_line(), if stdin_active => {
                let Some(line) = line? else {
                    if !one_shot { break; }
                    stdin_active = false;
                    if let Some((id, _)) = pending_approval.take() {
                        client.answer_approval(&id, Decision::Deny).await?;
                    }
                    continue;
                };
                match parse_input(&line) {
                    Input::Answer { request_id, text } => {
                        client.answer_question(request_id, text).await?;
                        continue;
                    }
                    Input::InvalidAnswer => {
                        interrupt_preview(&mut preview);
                        println!("Usage: /answer <request_id> <text or choice number>");
                        continue;
                    }
                    _ => {}
                }
                if let Some((request_id, single_use)) = pending_approval.as_ref() {
                    if let Some(decision) = parse_decision(&line, *single_use) {
                        client.answer_approval(request_id, decision).await?;
                        pending_approval = None;
                    } else {
                        interrupt_preview(&mut preview);
                        println!("Only a one-time decision is allowed. [y]es / [N]o");
                    }
                    continue;
                }
                match parse_input(&line) {
                    Input::Quit => break,
                    Input::Cancel => client.cancel().await?,
                    Input::Nothing | Input::InvalidAnswer | Input::Answer { .. } => {}
                    Input::Message(text) => {
                        client.send_message(text).await?;
                    }
                }
            }
            frame = client.next_frame() => {
                let Some(frame) = frame? else {
                    println!("The gateway closed the connection.");
                    return Ok(());
                };
                if let Frame::ApprovalRequest { request_id, one_shot: single_use, .. } = &frame {
                    if stdin_active { pending_approval = Some((request_id.clone(), *single_use)); }
                    else { client.answer_approval(request_id, Decision::Deny).await?; }
                } else if frame.is_terminal() {
                    pending_approval = None;
                }
                render(&frame, &mut preview);
                if frame.is_terminal() {
                    preview = Some(String::new());
                    if one_shot { break; }
                }
            }
            _ = tokio::signal::ctrl_c() => {
                client.cancel().await?;
            }
        }
    }
    Ok(())
}

/// A one-line context and cost summary for a finished turn, when the
/// gateway reported the numbers.
fn usage_line(
    last_input_tokens: Option<u64>,
    max_context_tokens: Option<u64>,
    cost_usd: Option<f64>,
) -> Option<String> {
    let used = last_input_tokens?;
    let context = match max_context_tokens.filter(|max| *max > 0) {
        Some(max) => format!("{}k/{}k ({}%)", used / 1000, max / 1000, used * 100 / max),
        None => format!("{}k", used / 1000),
    };
    let cost = cost_usd.map(|usd| format!("${usd:.4}")).unwrap_or_default();
    Some(format!("[context {context}] {cost}"))
}

/// Once another line interrupts the preview, a suffix alone would be orphaned.
fn interrupt_preview(preview: &mut Option<String>) {
    if preview.as_ref().is_some_and(|text| !text.is_empty()) {
        *preview = None;
    }
}

/// The gateway may withhold a trailing word or send no chunks at all.
/// A terminal cannot retract an earlier preview when the final text differs.
fn answer_tail<'a>(preview: Option<&str>, full_response: &'a str) -> Cow<'a, str> {
    if full_response.is_empty() {
        return Cow::Borrowed("");
    }
    match preview.and_then(|prefix| full_response.strip_prefix(prefix)) {
        Some(tail) => Cow::Borrowed(tail),
        None => Cow::Owned(format!("\n[Final answer]\n{full_response}")),
    }
}

/// Print one frame for the terminal.
fn render(frame: &Frame, preview: &mut Option<String>) {
    match frame {
        Frame::Question {
            request_id,
            prompt,
            choices,
            ..
        } => {
            interrupt_preview(preview);
            println!("\n{prompt}");
            for (n, choice) in choices.iter().enumerate() {
                println!("{}. {choice}", n + 1);
            }
            println!("Answer using /answer {request_id} <text or choice number>");
        }
        Frame::AnswerAck { request_id, status } => {
            interrupt_preview(preview);
            println!("Answer {request_id}: {status}");
        }
        Frame::QuestionClosed { request_id } => {
            interrupt_preview(preview);
            println!("Question {request_id} is closed.");
        }
        Frame::Chunk { content } => {
            if let Some(text) = preview {
                text.push_str(content);
            }
            print!("{content}");
            let _ = std::io::stdout().flush();
        }
        Frame::ToolCall { name, .. } => {
            interrupt_preview(preview);
            println!("\n→ {name}");
        }
        Frame::ApprovalRequest {
            tool,
            arguments_summary,
            one_shot,
            ..
        } => {
            interrupt_preview(preview);
            if *one_shot {
                print!("\nAllow {tool} once? {arguments_summary} [y]es / [N]o: ");
            } else {
                print!("\nAllow {tool}? {arguments_summary} [y]es / [a]lways / [N]o: ");
            }
            let _ = std::io::stdout().flush();
        }
        Frame::Done {
            full_response,
            last_input_tokens,
            max_context_tokens,
            cost_usd,
            ..
        } => {
            println!("{}", answer_tail(preview.as_deref(), full_response));
            if let Some(line) = usage_line(*last_input_tokens, *max_context_tokens, *cost_usd) {
                println!("{line}");
            }
        }
        Frame::Aborted { .. } => println!("\n(turn cancelled)"),
        Frame::Error { message, .. } => {
            eprintln!("\nError: {message}");
        }
        Frame::Ack {
            status,
            state,
            turn,
            ..
        } => {
            if status == "duplicate" {
                interrupt_preview(preview);
                let state = state.as_deref().unwrap_or("unknown");
                println!("Already handled ({state}).");
            } else if turn.as_deref() == Some("steered") {
                interrupt_preview(preview);
                println!("(added to the running turn)");
            }
        }
        Frame::Other(value) => {
            // Cron results and other session events carry their text in
            // one of a few fields; show them instead of dropping them.
            let kind = value["type"].as_str().unwrap_or("event");
            let text = ["output", "message", "content"]
                .iter()
                .find_map(|key| value[*key].as_str());
            if let Some(text) = text
                && !matches!(kind, "agent_start" | "agent_end" | "history_trimmed")
            {
                interrupt_preview(preview);
                println!("\n[{kind}] {text}");
            }
        }
        Frame::Thinking { .. } | Frame::ToolResult { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_completes_the_sanitized_answer_without_repeating_the_preview() {
        assert_eq!(
            answer_tail(Some("On the same "), "On the same task."),
            "task."
        );
        assert_eq!(answer_tail(Some(""), "已完成。"), "已完成。");
        assert_eq!(answer_tail(Some("还需"), "还需确认。"), "确认。");
        assert_eq!(answer_tail(Some("Done."), "Done."), "");
        assert_eq!(answer_tail(Some("Preview"), ""), "");
        assert_eq!(
            answer_tail(Some("First and last"), "First, middle and last"),
            "\n[Final answer]\nFirst, middle and last"
        );
    }

    #[test]
    fn side_reply_interrupts_the_answer_but_hidden_frames_do_not() {
        let mut preview = Some(String::new());
        let chunk = Frame::Chunk {
            content: "On the same ".into(),
        };
        render(&chunk, &mut preview);
        render(
            &Frame::Thinking {
                content: "hidden".into(),
            },
            &mut preview,
        );
        assert_eq!(
            answer_tail(preview.as_deref(), "On the same task."),
            "task."
        );
        render(
            &Frame::Other(serde_json::json!({
                "type": "btw_response", "content": "Side answer"
            })),
            &mut preview,
        );
        assert_eq!(
            answer_tail(preview.as_deref(), "On the same task."),
            "\n[Final answer]\nOn the same task."
        );
    }

    #[test]
    fn invalid_answer_controls_never_become_messages() {
        for line in ["/answer", "/answer q1", "/answer q1   ", "/answer\tq1"] {
            assert_eq!(parse_input(line), Input::InvalidAnswer);
        }
        assert_eq!(
            parse_input("/answer q1 hello world"),
            Input::Answer {
                request_id: "q1",
                text: "hello world"
            }
        );
    }

    #[tokio::test]
    // Tungstenite fixes the handshake callback's error type to an HTTP response.
    #[allow(clippy::result_large_err)]
    async fn one_shot_keeps_reading_gateway_frames_while_stdin_is_idle() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = reiclaw_log::spawn!(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_hdr_async(stream, |_req: &tokio_tungstenite::tungstenite::handshake::server::Request, mut response: tokio_tungstenite::tungstenite::handshake::server::Response| {
                response.headers_mut().insert("sec-websocket-protocol", "reiclaw.v1".parse().unwrap());
                Ok(response)
            }).await.unwrap();
            ws.send(Message::Text(
                serde_json::json!({"type":"session_start", "session_id":"s1"})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            assert!(ws.next().await.is_some());
            ws.send(Message::Text(
                serde_json::json!({"type":"connected"}).to_string().into(),
            ))
            .await
            .unwrap();
            for frame in [
                serde_json::json!({"type":"question", "request_id":"q1", "prompt":"Which?", "choices":[], "timeout_secs":1}),
                serde_json::json!({"type":"question_closed", "request_id":"q1"}),
                serde_json::json!({"type":"done", "full_response":"expired"}),
            ] {
                ws.send(Message::Text(frame.to_string().into()))
                    .await
                    .unwrap();
            }
            let _ = ws.next().await;
        });
        let mut client = Client::connect(&ConnectOptions {
            gateway: format!("ws://{addr}"),
            agent: "owner".into(),
            session_id: None,
            token: None,
        })
        .await
        .unwrap();
        let (_held_writer, read) = tokio::io::duplex(64);
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            chat_loop(&mut client, BufReader::new(read), true),
        )
        .await
        .unwrap()
        .unwrap();
        client.close().await.unwrap();
        server.await.unwrap();
    }

    #[test]
    fn typed_lines_map_to_commands_and_messages() {
        assert_eq!(parse_input("/quit"), Input::Quit);
        assert_eq!(parse_input(" /exit "), Input::Quit);
        assert_eq!(parse_input("/answerx"), Input::Message("/answerx"));
        assert_eq!(
            parse_input("/answer\tq1\tyes"),
            Input::Answer {
                request_id: "q1",
                text: "yes"
            }
        );
        assert_eq!(parse_input("/cancel"), Input::Cancel);
        assert_eq!(parse_input("   "), Input::Nothing);
        assert_eq!(parse_input(" hello "), Input::Message("hello"));
    }

    #[test]
    fn only_yes_or_always_approve() {
        for single_use in [false, true] {
            assert_eq!(parse_decision("y", single_use), Some(Decision::Approve));
            assert_eq!(parse_decision("YES", single_use), Some(Decision::Approve));
            assert_eq!(parse_decision("", single_use), Some(Decision::Deny));
            assert_eq!(parse_decision("sure", single_use), Some(Decision::Deny));
            for answer in ["a", "always"] {
                assert_eq!(
                    parse_decision(answer, single_use),
                    (!single_use).then_some(Decision::Always)
                );
            }
        }
    }

    #[test]
    fn usage_line_needs_a_prompt_size() {
        assert!(usage_line(None, Some(200_000), Some(0.01)).is_none());
    }

    #[test]
    fn resolve_gateway_bearer_token_reads_plaintext_paired_token() {
        let mut config = Config::default();
        config.gateway.paired_tokens = vec!["zc_test".into()];
        assert_eq!(
            resolve_gateway_bearer_token(&config).as_deref(),
            Some("zc_test")
        );
    }

    #[test]
    fn resolve_gateway_bearer_token_ignores_hashed_paired_tokens() {
        let mut config = Config::default();
        config.gateway.paired_tokens = vec!["a".repeat(64)];
        assert!(resolve_gateway_bearer_token(&config).is_none());
    }

    #[test]
    fn the_local_gateway_url_uses_a_reachable_host_and_the_prefix() {
        let mut config = Config::default();
        config.gateway.host = "0.0.0.0".into();
        config.gateway.port = 42617;
        assert_eq!(local_gateway_url(&config), "ws://127.0.0.1:42617");
        config.gateway.path_prefix = Some("/zc".into());
        assert_eq!(local_gateway_url(&config), "ws://127.0.0.1:42617/zc");
        for host in ["::", "[::]"] {
            config.gateway.host = host.into();
            assert_eq!(local_gateway_url(&config), "ws://[::1]:42617/zc");
        }
        config.gateway.host = "example.internal".into();
        assert_eq!(local_gateway_url(&config), "ws://example.internal:42617/zc");
    }
}
