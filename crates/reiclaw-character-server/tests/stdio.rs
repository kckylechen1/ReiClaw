use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdout, Command, Stdio},
};
struct Client {
    child: Child,
    out: BufReader<ChildStdout>,
}
impl Client {
    fn start(dir: &Path, args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_reiclaw-character-server"))
            .arg("--data-dir")
            .arg(dir)
            .args(["--owner-id", "tester", "--agent-id", "nova"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut client = Self { child, out };
        let info = client.rpc("initialize", json!({"protocolVersion":"2025-06-18"}));
        assert_eq!(info["serverInfo"]["name"], "reiclaw-character-server");
        writeln!(
            client.child.stdin.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        assert_eq!(client.rpc("ping", json!({})), json!({}));
        client
    }
    fn rpc(&mut self, method: &str, params: Value) -> Value {
        writeln!(
            self.child.stdin.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","id":7,"method":method,"params":params})
        )
        .unwrap();
        let mut line = String::new();
        self.out.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], 7);
        assert!(reply["error"].is_null(), "{reply}");
        reply["result"].clone()
    }
    fn call(&mut self, name: &str, args: Value) -> Value {
        let result = self.rpc("tools/call", json!({"name":name,"arguments":args}));
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(result["content"][0]["type"], "text");
        let data: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(data, result["structuredContent"]);
        data
    }
    fn denied(&mut self, name: &str, args: Value) {
        let result = self.rpc("tools/call", json!({"name":name,"arguments":args}));
        assert_eq!(result["isError"], true, "{result}");
    }
    fn close(mut self) {
        drop(self.child.stdin.take());
        assert!(self.child.wait().unwrap().success())
    }
}
#[test]
fn stdio_tools_are_scoped_and_review_is_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Client::start(dir.path(), &[]);
    let tools = c.rpc("tools/list", json!({}));
    assert_eq!(tools["tools"].as_array().unwrap().len(), 13);
    for tool in tools["tools"].as_array().unwrap() {
        assert_eq!(tool["inputSchema"]["type"], "object")
    }
    let status = c.call("character_status", json!({}));
    assert_eq!(status["capabilities"]["owner_review_enabled"], false);
    assert_eq!(status["capabilities"]["affect_mode"], "companion");
    let context = c.call("character_context", json!({}));
    assert_eq!(context["agent_uuid"], status["agent_uuid"]);
    assert!(context["identity"].as_str().unwrap().contains("nova"));
    c.denied("character_context", json!({"agent_id":"other"}));
    let begin = c.call(
        "character_turn_begin",
        json!({"session_id":"s","turn_id":"abc"}),
    );
    assert_eq!(begin["turn_id"], "abc");
    let end = json!({"session_id":"s","turn_id":"abc","expected_revision":begin["state_revision"],"assistant_output":"Hi ⟦AD:m=playful⟧"});
    let result = c.call("character_turn_end", end.clone());
    assert_eq!(result["clean_output"], "Hi");
    assert_eq!(result, c.call("character_turn_end", end));
    let event = c.call(
        "character_event",
        json!({"session_id":"s","expected_revision":1,"event":{"mood":"warm"}}),
    );
    assert_eq!(event["state_revision"], 2);
    assert_eq!(
        c.call("character_affect_get", json!({"session_id":"s"}))["state"]["mood"],
        "warm"
    );
    c.call("character_reset", json!({"session_id":"s"}));
    c.call("character_persona_get", json!({}));
    c.call("character_soul_get", json!({}));
    c.call("character_reflect", json!({}));
    let proposal=c.call("character_propose",json!({"target":"soul","layer":"principles","proposal":"Prefer precise answers.","rationale":"Reduce confusion."}));
    let candidate=c.call("character_propose",json!({"target":"user_model","kind":"preference","semantic_key":"drink","scope":"global","statement":"Likes tea."}));
    assert_eq!(
        c.call("character_user_model_get", json!({}))["revisions"],
        json!([])
    );
    let review = json!({"target":"soul","id":proposal["id"],"approve":true});
    c.denied("character_review", review.clone());
    c.denied(
        "character_review",
        json!({"target":"soul","id":proposal["id"],"approve":true,"owner_review_enabled":true}),
    );
    c.close();
    let mut c = Client::start(dir.path(), &["--allow-owner-review"]);
    assert_eq!(c.call("character_review", review)["revision"], 2);
    c.call(
        "character_review",
        json!({"target":"user_model","id":candidate["id"],"approve":true}),
    );
    assert_eq!(
        c.call("character_user_model_get", json!({}))["revisions"][0]["authority"],
        "owner_ratified"
    );
    c.close();
    let mut c = Client::start(dir.path(), &["--device-bound", "--affect-mode", "intimate"]);
    assert_eq!(
        c.call("character_status", json!({}))["capabilities"]["affect_mode"],
        "disabled"
    );
    c.denied(
        "character_event",
        json!({"expected_revision":0,"event":{"mood":"warm"}}),
    );
    c.close();
}
