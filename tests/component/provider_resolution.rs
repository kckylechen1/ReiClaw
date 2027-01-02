//! TG1: ModelProvider End-to-End Resolution Tests

use reiclaw::providers::{ModelProviderRuntimeOptions, create_model_provider_with_options};

fn endpoint_options(url: &str) -> ModelProviderRuntimeOptions {
    ModelProviderRuntimeOptions {
        provider_api_url: Some(url.into()),
        ..ModelProviderRuntimeOptions::default()
    }
}

#[test]
fn factory_openai_with_custom_api_url() {
    let result = create_model_provider_with_options(
        "openai",
        Some("test-key"),
        &endpoint_options("https://custom-openai-proxy.example.com/v1"),
    );
    assert!(
        result.is_ok(),
        "custom OpenAI endpoint should resolve: {}",
        result.err().map(|e| e.to_string()).unwrap_or_default()
    );
}

#[test]
fn factory_openai_ftp_api_url_rejected() {
    let result = create_model_provider_with_options(
        "openai",
        Some("test-key"),
        &endpoint_options("ftp://example.com"),
    );
    assert!(result.is_err(), "ftp scheme should be rejected");
    let err_msg = result.err().unwrap().to_string();
    assert!(
        err_msg.contains("http") && err_msg.contains("https"),
        "error should mention valid schemes: {err_msg}"
    );
}

#[test]
fn factory_openai_chat_completions_url_rejected() {
    let result = create_model_provider_with_options(
        "openai",
        Some("test-key"),
        &endpoint_options("https://api.example.com/v1/chat/completions"),
    );
    assert!(
        result.is_err(),
        "chat/completions endpoint should be rejected"
    );
}

#[test]
fn factory_retired_custom_and_anthropic_prefixes_rejected() {
    for retired in [
        "custom:https://api.example.com/v1",
        "anthropic-custom:https://api.example.com",
    ] {
        let result = create_model_provider_with_options(
            retired,
            Some("test-key"),
            &ModelProviderRuntimeOptions::default(),
        );
        assert!(result.is_err(), "{retired} should fail closed");
    }
}
