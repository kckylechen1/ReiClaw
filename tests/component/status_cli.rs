use tokio::process::Command;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn status_healthcheck_reaches_local_gateway_with_global_proxy_enabled() {
    let gateway = MockServer::start().await;
    let proxy = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&gateway)
        .await;

    let config_dir = tempfile::tempdir().expect("isolated config directory");
    let config_path = config_dir.path().join("config.toml");
    let proxy_uri = proxy.uri();
    std::fs::write(
        &config_path,
        format!(
            "schema_version = 3\n[gateway]\nhost = \"127.0.0.1\"\nport = {}\n\
             [proxy]\nenabled = true\nscope = \"zeroclaw\"\nall_proxy = \"{proxy_uri}\"\n",
            gateway.address().port()
        ),
    )
    .expect("write config");

    let mut command = Command::new(env!("CARGO_BIN_EXE_rei"));
    for (key, _) in std::env::vars_os() {
        if key.to_str().is_some_and(|name| {
            name.starts_with("REI_")
                || name.starts_with("REICLAW_")
                || name.to_ascii_uppercase().ends_with("_PROXY")
        }) {
            command.env_remove(key);
        }
    }
    let output = command
        .arg("--config-dir")
        .arg(config_dir.path())
        .args(["status", "--format", "exit-code"])
        .output()
        .await
        .expect("run rei status");

    assert!(
        output.status.success(),
        "health check failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(proxy.received_requests().await.unwrap().is_empty());
}
