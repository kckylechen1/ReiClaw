use super::*;
use crate::traits::ProviderNoReplay;

#[test]
fn completed_tool_result_round_trips_as_native_history() {
    let tools = normalize_tools(&[json!({"type":"function","function":{"name":"weather",
        "description":"Read the forecast","parameters":{"type":"object"}}})])
    .unwrap();
    assert_eq!(tools[0]["strict"], false);
    let result = response(&[json!({"type":"output_text","text":"Checking."}),
        json!({"type":"function_call","name":"weather","arguments":r#"{"day":1}"#,"call_id":"call_42"})],
        &json!({"usage":{"input_tokens":19,"output_tokens":6}}), &["weather"]).unwrap();
    assert_eq!(result.usage.unwrap().input_tokens, Some(19));
    // NativeToolDispatcher writes this envelope into subsequent tool rounds.
    let messages = [
        ChatMessage::system("A"),
        ChatMessage::system("B"),
        ChatMessage::user("Forecast?"),
        ChatMessage::assistant(
            json!({"content":result.text,"tool_calls":result.tool_calls}).to_string(),
        ),
        ChatMessage::tool(r#"{"tool_call_id":"call_42","content":"Rain"}"#),
    ];
    let (instructions, items) = input(&messages).unwrap();
    assert_eq!(instructions, "A\n\nB");
    assert_eq!(
        items[1]["content"][0],
        json!({"type":"output_text","text":"Checking."})
    );
    assert_eq!(
        items[2],
        json!({"type":"function_call","call_id":"call_42","name":"weather","arguments":r#"{"day":1}"#})
    );
    assert_eq!(
        items[3],
        json!({"type":"function_call_output","call_id":"call_42","output":"Rain"})
    );
}

#[test]
fn opaque_reasoning_and_unbound_tools_are_rejected_before_replay() {
    let msg =
        ChatMessage::assistant(r#"{"tool_calls":[],"content":"ok","reasoning_content":"opaque"}"#);
    assert!(input(&[msg]).is_err());
    let call = json!({"type":"function_call","name":"open","arguments":"{}","call_id":"call_1"});
    assert!(response(std::slice::from_ref(&call), &Value::Null, &["search"]).is_err());
    assert!(response(&[call.clone(), call], &Value::Null, &["open"]).is_err());
}

#[test]
fn refusal_text_remains_visible_and_empty_output_cannot_trigger_fallback() {
    let reply = response(
        &[json!({"type":"refusal","refusal":"No."})],
        &Value::Null,
        &[],
    )
    .unwrap();
    assert_eq!(reply.text.as_deref(), Some("No."));
    assert!(reply.usage.is_none());
    let error = response(
        &[json!({"type":"output_text","text":" "})],
        &Value::Null,
        &[],
    )
    .unwrap_err();
    assert!(ProviderNoReplay::in_chain(&super::super::no_replay(error)));
}
