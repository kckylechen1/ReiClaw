//! Bind the pilot to the actual foreground conversation at the model-call boundary.
use super::context::TurnCtx;
use crate::agent::cost::{TOOL_LOOP_COST_TRACKING_CONTEXT, record_broker_turn_usage};
use anyhow::{Context as _, Result, ensure};
use reiclaw_api::ingress::TurnOrigin;
use reiclaw_infra::session_sqlite::SqliteSessionBackend;
use reiclaw_providers::broker_turn::Context;
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub(super) async fn foreground(
    ctx: &TurnCtx<'_>,
    origin: TurnOrigin,
    session: Option<&str>,
    model: &str,
) -> Result<Context> {
    ensure!(
        ctx.agent_alias == Some("default")
            && ctx.parent_agent_alias.is_none()
            && (origin == TurnOrigin::Interactive
                || (origin == TurnOrigin::AgentDirect && ctx.channel_name == "wss")),
        "Tachi inference is enabled only for default-agent foreground chat"
    );
    let turn = Uuid::parse_str(ctx.turn_id).context("Foreground turn needs a UUID")?;
    let session = session.context("Foreground chat has no bound session")?;
    // The CLI's default agent-level key groups unrelated one-shot invocations.
    let session = if origin == TurnOrigin::Interactive && session == "agent:default" {
        format!("cli:{turn}")
    } else {
        session.to_owned()
    };
    // Session keys can contain private user-selected names. The broker only needs
    // a stable opaque UUID. UUIDv8 is the application-defined digest layout.
    let digest = Sha256::digest(format!("reiclaw:inference:default:{session}").as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let conversation = Uuid::from_bytes(bytes);
    let data_dir = ctx
        .exec
        .config
        .context("Foreground chat has no session store")?
        .data_dir
        .clone();
    let store = tokio::task::spawn_blocking(move || SqliteSessionBackend::new(&data_dir)).await??;
    let tracker = TOOL_LOOP_COST_TRACKING_CONTEXT
        .try_with(Clone::clone)
        .ok()
        .flatten()
        .and_then(|context| context.tracker)
        .filter(|tracker| tracker.is_enabled());
    if ctx.exec.config.is_some_and(|c| c.cost.enabled) {
        ensure!(
            tracker.is_some(),
            "Tachi inference could not open the configured cost tracker"
        );
    }
    let model = model.to_owned();
    Ok(Context::new(
        conversation,
        turn,
        move |id, binding, receipt| {
            if let Some(receipt) = receipt {
                let charge = charge_from_receipt(receipt);
                let first = if let Some(tracker) = &tracker {
                    tracker.settle_broker_call(id, charge)?
                } else {
                    true
                };
                if first || charge.is_none() {
                    record_broker_turn_usage(charge);
                }
            }
            store.record_inference(
                &session,
                &conversation.to_string(),
                &turn.to_string(),
                id,
                &binding.to_string(),
                receipt,
            )?;
            if receipt.is_none() {
                if let Some(tracker) = &tracker {
                    tracker.reserve_broker_call(id, &model, Some("default"), None)?;
                }
            }
            Ok(())
        },
    ))
}

fn charge_from_receipt(receipt: &Value) -> Option<(u64, u64, u64)> {
    let usage = &receipt["usage"];
    // Tachi sets attempt immediately before transmitting. Only these terminal
    // decisions with an explicit null attempt prove no provider request began.
    if receipt.get("attempt").is_some_and(Value::is_null)
        && matches!(
            receipt["state"].as_str(),
            Some(
                "credential_denied"
                    | "admission_paused"
                    | "cancelled"
                    | "consumer_lost"
                    | "deadline"
            )
        )
    {
        return Some((0, 0, 0));
    }
    Some((
        usage["input_tokens"].as_u64()?,
        usage["output_tokens"].as_u64()?,
        usage["cost_micros"].as_u64()?,
    ))
}
