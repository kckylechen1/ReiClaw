//! Tool-I/O policy at the log rendering boundary. Tool execution, model
//! history and receipts retain their original values.

use super::redact::scrub_credentials_value;
use reiclaw_log::{ResolvedPolicy, ToolIoCapture};
use serde_json::{Map, Value};

const INPUT_FIELDS: &[&str] = &["input", "arguments"];
const OUTPUT_FIELDS: &[&str] = &["output", "result", "error", "error_reason", "reason"];

tokio::task_local! {
    /// Omit raw Scout I/O from logs (ADR-027 §2.5).
    static SUPPRESS_TOOL_LOG_BODIES: bool;
}

pub(crate) async fn scope_suppress_tool_log_bodies<F: std::future::Future>(
    suppress: bool,
    future: F,
) -> F::Output {
    SUPPRESS_TOOL_LOG_BODIES.scope(suppress, future).await
}

pub(crate) fn tool_log_bodies_suppressed() -> bool {
    SUPPRESS_TOOL_LOG_BODIES
        .try_with(|flag| *flag)
        .unwrap_or(false)
}

/// Keep diagnostic metadata while applying the live policy to every body
/// field used by canonical tool-call logging. Input and output each share one
/// byte budget, including error text, so duplicate fields cannot multiply the
/// configured cap. Existing field shapes survive unless truncation requires
/// a text preview; explicit metadata identifies that case.
pub(crate) fn tool_log_attributes(tool: &str, mut attributes: Value) -> Value {
    let Some(fields) = attributes.as_object_mut() else {
        return Value::Null;
    };
    if tool_log_bodies_suppressed() {
        strip_body_fields_metadata_only(fields, INPUT_FIELDS, "tool_input");
        strip_body_fields_metadata_only(fields, OUTPUT_FIELDS, "tool_output");
        fields.insert("tool_log_metadata_only".to_string(), Value::Bool(true));
        return attributes;
    }
    let policy = reiclaw_log::tool_io_policy();
    capture_fields(
        fields,
        tool,
        INPUT_FIELDS,
        "tool_input",
        policy.as_ref(),
        true,
    );
    capture_fields(
        fields,
        tool,
        OUTPUT_FIELDS,
        "tool_output",
        policy.as_ref(),
        false,
    );
    attributes
}

fn strip_body_fields_metadata_only(
    fields: &mut Map<String, Value>,
    body_fields: &[&str],
    metadata_prefix: &str,
) {
    let original_bytes = body_fields
        .iter()
        .filter_map(|name| fields.remove(*name))
        .filter(|value| !value.is_null())
        .map(|value| {
            value
                .as_str()
                .map_or_else(|| value.to_string().len(), str::len)
        })
        .reduce(usize::saturating_add);
    if let Some(original_bytes) = original_bytes {
        fields.insert(
            format!("{metadata_prefix}_original_bytes"),
            Value::from(original_bytes),
        );
    }
}

fn capture_fields(
    fields: &mut Map<String, Value>,
    tool: &str,
    body_fields: &[&str],
    metadata_prefix: &str,
    policy: Option<&ResolvedPolicy>,
    input: bool,
) {
    let mut policy = policy.cloned();
    let mut original_bytes = 0usize;
    let mut truncated = false;
    let mut captured = false;
    for &name in body_fields {
        let Some(value) = fields.remove(name) else {
            continue;
        };
        let Some(policy) = policy.as_mut() else {
            continue;
        };
        if !policy.tool_io.captures_io() || policy.is_tool_denylisted(tool) {
            continue;
        }
        let redacted = leak_scan_values(scrub_credentials_value(value));
        if redacted.is_null() {
            fields.insert(name.to_string(), redacted);
            continue;
        }
        let text = redacted
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| redacted.to_string());
        let capture = if input {
            reiclaw_log::capture_tool_input(policy, tool, &text)
        } else {
            reiclaw_log::capture_tool_output(policy, tool, &text)
        };
        if let Some(ToolIoCapture {
            text,
            original_bytes: bytes,
            truncated: field_truncated,
        }) = capture
        {
            captured = true;
            original_bytes = original_bytes.saturating_add(bytes);
            truncated |= field_truncated;
            policy.tool_io_truncate_bytes =
                policy.tool_io_truncate_bytes.saturating_sub(text.len());
            fields.insert(
                name.to_string(),
                if field_truncated {
                    Value::String(text)
                } else {
                    redacted
                },
            );
        }
    }
    if captured {
        fields.insert(
            format!("{metadata_prefix}_truncated"),
            Value::Bool(truncated),
        );
        fields.insert(
            format!("{metadata_prefix}_original_bytes"),
            Value::from(original_bytes),
        );
    }
}

/// The structured scrub handles credential-named keys (including composite
/// values); the existing leak scanner additionally catches bare credential
/// formats in ordinary text leaves. Neither pass touches the data path.
fn leak_scan_values(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(crate::security::scrub(&text)),
        Value::Array(values) => Value::Array(values.into_iter().map(leak_scan_values).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, value)| (key, leak_scan_values(value)))
                .collect(),
        ),
        other => other,
    }
}
