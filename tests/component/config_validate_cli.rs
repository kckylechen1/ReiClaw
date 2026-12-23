//! `rei config validate` against the file a normal save writes, where secret
//! fields are encrypted.

use reiclaw_config::schema::{Config, GatewayBridgeConfig};
use std::process::Command;

async fn validate_with_bridge_hash(token_hash: &str) -> (bool, serde_json::Value) {
    let dir = tempfile::tempdir().expect("temp config dir");
    let mut config = Config {
        config_path: dir.path().join("config.toml"),
        ..Config::default()
    };
    config.secrets.encrypt = true;
    config.gateway.bridges.insert(
        "notices".into(),
        GatewayBridgeConfig {
            token_hash: token_hash.into(),
            ..GatewayBridgeConfig::default()
        },
    );
    config.save().await.expect("save config");
    let before = std::fs::read_to_string(&config.config_path).expect("read config");
    assert!(
        before.contains("enc2:") && !before.contains(token_hash),
        "the saved hash should be encrypted"
    );

    let output = Command::new(env!("CARGO_BIN_EXE_rei"))
        .env("REI_CONFIG_DIR", dir.path())
        .args(["config", "validate", "--json"])
        .output()
        .expect("run rei config validate");
    assert_eq!(
        std::fs::read_to_string(&config.config_path).expect("read config again"),
        before,
        "validation must not rewrite the file"
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains(token_hash),
        "the hash must not reach stderr"
    );
    let report = serde_json::from_slice(&output.stdout).expect("JSON report on stdout");
    (output.status.success(), report)
}

#[tokio::test]
async fn encrypted_bridge_hash_is_valid() {
    let (ok, report) = validate_with_bridge_hash(&"ab".repeat(32)).await;
    assert!(ok, "{report}");
    assert_eq!(report["valid"], true);
    assert!(report["error"].is_null());
}

#[tokio::test]
async fn malformed_bridge_hash_still_fails_without_being_printed() {
    let (ok, report) = validate_with_bridge_hash("not-a-sha256-hash").await;
    assert!(!ok);
    assert_eq!(report["valid"], false);
    let error = report["error"].as_str().expect("error text");
    assert!(
        error.contains("gateway.bridges.notices.token_hash"),
        "{error}"
    );
    assert!(!error.contains("not-a-sha256-hash"), "{error}");
}
