use super::*;
use serde_json::{Value, json};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use tempfile::TempDir;
use tokio::net::UnixListener;

fn listener() -> (TempDir, PathBuf, UnixListener) {
    let private = tempfile::tempdir().unwrap();
    std::fs::set_permissions(private.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = private.path().join("v1.sock");
    let listener = UnixListener::bind(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    (private, path, listener)
}

fn hello() -> Value {
    json!({
        "v":1, "epoch":"unused-by-discovery", "tick":10,
        "paused":true, "active":1, "alias":"openai.default","wire":"responses",
        "capabilities":["text","function_tools","stream","cancel"],
        "limits":{"frame_bytes":262_144,"output_tokens":8192,"deadline_ms":60_000,"inflight":4,"ttl_seconds":300}
    })
}

async fn reply(listener: UnixListener, bytes: Vec<u8>) {
    let (socket, _) = listener.accept().await.unwrap();
    let mut io = BufReader::new(socket);
    let mut request = String::new();
    io.read_line(&mut request).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&request).unwrap(),
        json!({"v":1,"request":{"op":"hello"}})
    );
    io.get_mut().write_all(&bytes).await.unwrap();
}

#[tokio::test]
async fn paused_broker_reports_limits_over_a_hello_only_connection() {
    let (_dir, path, listener) = listener();
    let payload = format!("{}\n", hello());
    let (report, ()) = tokio::join!(probe(&path), reply(listener, payload.into_bytes()));
    let report = report.unwrap();
    assert!(report.paused);
    assert_eq!(report.active, 1);
    assert_eq!(report.limits.output_tokens, 8192);
    assert_eq!(
        report.capabilities,
        ["text", "function_tools", "stream", "cancel"]
    );
}

#[tokio::test]
async fn refuses_redirected_or_world_accessible_socket_before_contact() {
    let (dir, path, listener) = listener();
    let redirected = dir.path().join("alias.sock");
    symlink(&path, &redirected).unwrap();
    assert!(probe(&redirected).await.is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(probe(&path).await.is_err());
    assert!(
        tokio::time::timeout(Duration::from_millis(30), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn unsupported_or_incomplete_response_never_reports_readiness() {
    let mut wrong_version = hello();
    wrong_version["v"] = json!(2);
    let mut wrong_wire = hello();
    wrong_wire["wire"] = json!("responses\u{1b}");
    for invalid in [wrong_version, wrong_wire] {
        let (_dir, path, listener) = listener();
        let (result, ()) = tokio::join!(
            probe(&path),
            reply(listener, format!("{invalid}\n").into_bytes())
        );
        assert!(result.is_err());
    }
    for bytes in [
        hello().to_string().into_bytes(),
        vec![b'x'; MAX_HELLO_BYTES + 1],
    ] {
        let (_dir, path, listener) = listener();
        let (result, ()) = tokio::join!(probe(&path), reply(listener, bytes));
        assert!(result.is_err());
    }
}
