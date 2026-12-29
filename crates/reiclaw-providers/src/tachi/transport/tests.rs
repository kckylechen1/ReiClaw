use super::*;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::TempDir;
use tokio::net::UnixListener;

fn broker() -> (TempDir, PathBuf, UnixListener) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v1.sock");
    let listener = UnixListener::bind(&path).unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    (dir, path, listener)
}

async fn request(listener: &UnixListener, expected: &str) -> (UnixStream, Value) {
    let mut reader = BufReader::new(listener.accept().await.unwrap().0);
    let outer = read_frame(&mut reader, REQUEST_BYTES).await.unwrap();
    assert_eq!(outer["v"], 1);
    assert_eq!(outer["request"]["op"], expected);
    (reader.into_inner(), outer["request"].clone())
}

async fn write(socket: &mut UnixStream, value: Value) {
    let mut bytes = serde_json::to_vec(&value).unwrap();
    bytes.push(b'\n');
    socket.write_all(&bytes).await.unwrap();
}

async fn admit(listener: &UnixListener, conversation: Uuid, turn: Uuid) -> Value {
    let (mut socket, _) = request(listener, "hello").await;
    let epoch = Uuid::new_v4();
    write(&mut socket,json!({"v":1,"wire":"responses","alias":ALIAS,"epoch":epoch.to_string(),"tick":5,"paused":false,"capabilities":["text","function_tools","uncapped_calls"]})).await;
    let (mut socket, body) = request(listener, "admit").await;
    assert_eq!(body["scope"], scope(conversation, turn));
    assert_eq!(body["alias"], ALIAS);
    assert!(
        body["id"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{epoch}.5."))
    );
    let reply = json!({"v":1,"id":body["id"],"binding":Uuid::new_v4().to_string(),"alias":ALIAS,"recipient":"api.openai.com","model":"fixture","attempt":null,"state":"admitted"});
    write(&mut socket, reply.clone()).await;
    reply
}

fn call() -> Value {
    json!({"input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"Hi"}]}],"deadline_ms":3000,"max_output_tokens":30,"stream":false})
}

#[tokio::test]
async fn stopped_broker_is_typed_only_before_send_and_never_replayed() {
    let (_dir, path, listener) = broker();
    drop(listener);
    let binding = Binding {
        id: "existing".into(),
        binding: Uuid::new_v4(),
        conversation: Uuid::new_v4(),
        turn: Uuid::new_v4(),
    };
    assert!(
        !receipt(&path, &binding)
            .await
            .unwrap_err()
            .is::<InferenceUnavailable>()
    );
    let error = invoke(
        &path,
        binding.conversation,
        binding.turn,
        "fixture",
        call(),
        |_, _| panic!("a stopped broker cannot admit a call"),
    )
    .await
    .err()
    .unwrap();
    let error = super::super::no_replay(error);
    assert!(crate::traits::ProviderNoReplay::in_chain(&error));
    let cause = &error.downcast_ref::<InferenceUnavailable>().unwrap().0;
    assert!(cause.is::<std::io::Error>());
    assert!(error.to_string().contains("inference-unavailable"));
}

#[tokio::test]
async fn recovers_completed_receipt_after_final_snapshot_without_second_invoke() {
    let (_dir, path, listener) = broker();
    let (conversation, turn) = (Uuid::new_v4(), Uuid::new_v4());
    let recorded = AtomicBool::new(false);
    let client = invoke(
        &path,
        conversation,
        turn,
        "fixture",
        call(),
        |binding, receipt| {
            assert_eq!(binding.conversation, conversation);
            assert_eq!(binding.turn, turn);
            if let Some(receipt) = receipt {
                assert_eq!(receipt["delivery"], "written");
            } else {
                recorded.store(true, Ordering::SeqCst);
            }
            Ok(())
        },
    );
    let server = async {
        let mut end = admit(&listener, conversation, turn).await;
        let (mut socket, req) = request(&listener, "invoke").await;
        assert!(recorded.load(Ordering::SeqCst));
        assert_eq!(req["call"], call());
        assert_eq!(req["scope"], scope(conversation, turn));
        assert_eq!(req["binding"], end["binding"]);
        write(
            &mut socket,
            json!({"output":[{"type":"output_text","text":"once"}]}),
        )
        .await;
        socket.write_all(br#"{"state":"completed""#).await.unwrap();
        drop(socket);
        let (mut recovery, r) = request(&listener, "receipt").await;
        for key in ["id", "scope", "binding"] {
            assert_eq!(r[key], req[key]);
        }
        end["attempt"] = json!(Uuid::new_v4().to_string());
        end["served_model"] = json!("fixture");
        end["provider_state"] = json!("completed");
        end["state"] = json!("completed");
        end["delivery"] = json!("written");
        end["usage"] = json!({"input_tokens":7,"output_tokens":1,"cost_micros":3});
        write(&mut recovery, end).await;
    };
    let (reply, ()) = tokio::join!(client, server);
    let reply = reply.unwrap();
    assert_eq!(reply.output[0]["text"], "once");
    assert_eq!(reply.receipt["usage"]["cost_micros"], 3);
}

#[tokio::test]
async fn failed_correlation_write_stops_before_invoke() {
    let (_dir, path, listener) = broker();
    let (conversation, turn) = (Uuid::new_v4(), Uuid::new_v4());
    let (reply, _admitted) = tokio::join!(
        invoke(&path, conversation, turn, "fixture", call(), |_, _| bail!(
            "receipt journal unavailable"
        )),
        admit(&listener, conversation, turn)
    );
    assert!(
        reply
            .err()
            .unwrap()
            .to_string()
            .contains("journal unavailable")
    );
    assert!(
        timeout(Duration::from_millis(20), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn dropping_invocation_closes_active_socket() {
    let (_dir, path, listener) = broker();
    let (conversation, turn) = (Uuid::new_v4(), Uuid::new_v4());
    let (started, wait) = tokio::sync::oneshot::channel::<()>();
    let client = async {
        tokio::select! {
            _=wait=>{},
            _=invoke(&path,conversation,turn,"fixture",call(),|_,_|Ok(()))=>panic!("the worker must remain active until the turn is dropped")
        }
    };
    let server = async {
        admit(&listener, conversation, turn).await;
        let (mut socket, _) = request(&listener, "invoke").await;
        started.send(()).unwrap();
        let mut byte = [0u8; 1];
        assert_eq!(
            timeout(CONTROL_TIMEOUT, socket.read(&mut byte))
                .await
                .unwrap()
                .unwrap(),
            0
        );
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn prior_protocol_stops_after_hello() {
    let (_dir, path, listener) = broker();
    let (reply, ()) = tokio::join!(
        invoke(
            &path,
            Uuid::new_v4(),
            Uuid::new_v4(),
            "fixture",
            call(),
            |_, _| panic!("No invocation admitted")
        ),
        async {
            let (mut socket, _) = request(&listener, "hello").await;
            write(&mut socket, json!({"v":1,"alias":ALIAS,"wire":"responses","paused":false,"capabilities":["text","stream","function_tools","cancel"]})).await;
        }
    );
    assert!(
        reply
            .err()
            .unwrap()
            .to_string()
            .contains("does not support uncapped calls")
    );
    assert!(
        timeout(Duration::from_millis(20), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn records_credential_denial_without_releasing_tool_output() {
    let (_dir, path, listener) = broker();
    let (conversation, turn) = (Uuid::new_v4(), Uuid::new_v4());
    let mut recorded = None;
    let server = async {
        let mut denied = admit(&listener, conversation, turn).await;
        let (mut socket, _) = request(&listener, "invoke").await;
        denied["state"] = json!("credential_denied");
        write(&mut socket, denied).await;
    };
    let (reply, ()) = tokio::join!(
        invoke(
            &path,
            conversation,
            turn,
            "fixture",
            call(),
            |_, receipt| {
                recorded = receipt.cloned();
                Ok(())
            }
        ),
        server
    );
    let error = reply.err().unwrap();
    assert_eq!(
        error.downcast_ref::<TachiRefusal>().unwrap().0,
        "credential_denied"
    );
    assert_eq!(recorded.unwrap()["state"], "credential_denied");
}

#[tokio::test]
async fn expired_during_reservation_settles_original_binding_without_a_send() {
    use futures_util::FutureExt;
    let (_dir, path, listener) = broker();
    let (conversation, turn) = (Uuid::new_v4(), Uuid::new_v4());
    let mut settled = None;
    let client = invoke(
        &path,
        conversation,
        turn,
        "fixture",
        call(),
        |binding, receipt| {
            if let Some(frame) = receipt {
                assert_eq!(frame["binding"], binding.binding.to_string());
                settled = Some(frame.clone());
            } else {
                // Advance the deadline inside the synchronous persistence hook.
                // Tokio advances the clock before yielding to other tasks.
                tokio::time::pause();
                let _ = tokio::time::advance(Duration::from_secs(10)).now_or_never();
            }
            Ok(())
        },
    );
    let (reply, admission) = tokio::join!(client, admit(&listener, conversation, turn));
    assert!(reply.err().unwrap().to_string().contains("before invoke"));
    let settled = settled.unwrap();
    assert_eq!(settled["id"], admission["id"]);
    assert_eq!(settled["state"], "client_not_sent");
    assert_eq!(settled.get("attempt"), Some(&Value::Null));
    assert!(
        timeout(Duration::from_millis(20), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn saturated_invoke_closes_only_its_binding_and_records_the_zero_attempt_receipt() {
    let (_dir, path, listener) = broker();
    let (conversation, turn) = (Uuid::new_v4(), Uuid::new_v4());
    let mut settled = None;
    let server = async {
        let mut admission = admit(&listener, conversation, turn).await;
        let (mut socket, invocation) = request(&listener, "invoke").await;
        write(&mut socket, json!({"v":1,"error":"saturated"})).await;
        let (mut socket, cancel) = request(&listener, "cancel").await;
        for field in ["id", "binding", "scope"] {
            assert_eq!(cancel[field], invocation[field]);
        }
        admission["state"] = json!("cancelled");
        write(&mut socket, admission).await;
    };
    let (reply, ()) = tokio::join!(
        invoke(&path, conversation, turn, "fixture", call(), |_, r| {
            settled = r.cloned();
            Ok(())
        }),
        server
    );
    assert_eq!(
        reply
            .err()
            .unwrap()
            .downcast_ref::<TachiRefusal>()
            .unwrap()
            .0,
        "saturated"
    );
    let frame = settled.unwrap();
    assert_eq!(frame["state"], "cancelled");
    assert_eq!(frame.get("attempt"), Some(&Value::Null));
}

#[tokio::test]
async fn upstream_outcome_errors_distinguish_auth_throttle_and_unavailability_without_reinvoking() {
    for (code, wait, expected) in [
        ("upstream_auth", None, "upstream authentication refused"),
        (
            "rate_limited",
            Some(12),
            "upstream rate limited, Retry-After 12s",
        ),
        ("upstream_unavailable", None, "upstream service unavailable"),
        ("private_error_message", None, ""),
    ] {
        let (_dir, path, listener) = broker();
        let (conversation, turn) = (Uuid::new_v4(), Uuid::new_v4());
        let server = async {
            let mut terminal = admit(&listener, conversation, turn).await;
            let (mut socket, _) = request(&listener, "invoke").await;
            terminal["state"] = json!("outcome_unknown");
            terminal["attempt"] = json!(Uuid::new_v4().to_string());
            terminal["usage"] = Value::Null;
            terminal["detail"] = json!(code);
            terminal["retry_after_secs"] = json!(wait);
            write(&mut socket, terminal).await;
        };
        let mut settled = None;
        let (reply, ()) = tokio::join!(
            invoke(&path, conversation, turn, "fixture", call(), |_, r| {
                settled = r.cloned();
                Ok(())
            }),
            server
        );
        let e = reply.err().unwrap();
        let message = e.downcast_ref::<TachiRefusal>().unwrap().to_string();
        assert!(message.contains("outcome_unknown"));
        if expected.is_empty() {
            assert!(!message.contains(code));
        } else {
            assert!(message.contains(expected), "{message}");
        }
        assert!(!settled.unwrap()["attempt"].is_null());
        assert!(
            timeout(Duration::from_millis(20), listener.accept())
                .await
                .is_err()
        );
    }
}
