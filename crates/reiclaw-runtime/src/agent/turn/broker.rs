//! Bind the pilot to the actual foreground conversation at the model-call boundary.
use super::context::TurnCtx;
use crate::agent::cost::{TOOL_LOOP_COST_TRACKING_CONTEXT, record_broker_turn_usage};
use anyhow::{Context as _, Result, ensure};
use reiclaw_api::ingress::TurnOrigin;
use reiclaw_infra::session_sqlite::SqliteSessionBackend;
use reiclaw_providers::broker_turn::{Context, is_final_receipt};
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
    let config = ctx
        .exec
        .config
        .context("Foreground chat has no session store")?;
    let data_dir = config.data_dir.clone();
    let store = tokio::task::spawn_blocking(move || SqliteSessionBackend::new(&data_dir)).await??;
    let tracker = TOOL_LOOP_COST_TRACKING_CONTEXT
        .try_with(Clone::clone)
        .ok()
        .flatten()
        .and_then(|context| context.tracker)
        .filter(|tracker| tracker.is_enabled());
    if config.cost.enabled {
        ensure!(
            tracker.is_some(),
            "Tachi inference could not open the configured cost tracker"
        );
    }
    #[cfg(unix)]
    {
        let pending =
            store.pending_inference(&session, &conversation.to_string(), &turn.to_string())?;
        if !pending.is_empty() {
            // The current config may have disabled cost tracking since the original call.
            let previous_tracker;
            let ledger = if let Some(tracker) = &tracker {
                tracker.as_ref()
            } else {
                previous_tracker =
                    crate::cost::CostTracker::new(config.cost.clone(), &config.data_dir)?;
                &previous_tracker
            };
            reconcile(
                &store,
                ledger,
                &session,
                conversation,
                pending,
                &reiclaw_providers::tachi::default_socket()?,
            )
            .await?;
        }
    }
    let model = model.to_owned();
    Ok(Context::new(
        conversation,
        turn,
        move |id, binding, receipt| {
            if let Some(receipt) = receipt {
                if !is_final_receipt(receipt) {
                    return Ok(());
                }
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
            if receipt.is_none()
                && let Some(tracker) = &tracker
            {
                tracker.reserve_broker_call(id, &model, Some("default"), None)?;
            }
            Ok(())
        },
    ))
}

#[cfg(unix)]
async fn reconcile(
    store: &SqliteSessionBackend,
    tracker: &crate::cost::CostTracker,
    session: &str,
    conversation: Uuid,
    pending: Vec<(String, String, String)>,
    socket: &std::path::Path,
) -> Result<()> {
    use futures_util::stream::{FuturesUnordered, StreamExt};
    let mut reads: FuturesUnordered<_> = pending
        .into_iter()
        .map(|(turn, id, binding)| async move {
            let receipt = reiclaw_providers::tachi::lookup_receipt(
                socket,
                conversation,
                Uuid::parse_str(&turn)?,
                id.clone(),
                Uuid::parse_str(&binding)?,
            )
            .await?;
            Ok::<_, anyhow::Error>((turn, id, binding, receipt))
        })
        .collect();
    while let Some(read) = reads.next().await {
        // An expired, offline or still-active binding stays unresolved. Never turn
        // an old response into input, output or usage for the new conversation turn.
        if let Ok((turn, id, binding, receipt)) = read
            && is_final_receipt(&receipt)
        {
            tracker.settle_prior_broker_call(&id, charge_from_receipt(&receipt))?;
            store.record_inference(
                session,
                &conversation.to_string(),
                &turn,
                &id,
                &binding,
                Some(&receipt),
            )?;
        }
    }
    Ok(())
}

fn charge_from_receipt(receipt: &Value) -> Option<(u64, u64, u64)> {
    let usage = &receipt["usage"];
    // Tachi sets attempt immediately before transmitting. Only these terminal
    // decisions with an explicit null attempt prove no provider request began.
    if receipt.get("attempt").is_some_and(Value::is_null)
        && matches!(
            receipt["state"].as_str(),
            Some(
                "client_not_sent"
                    | "credential_denied"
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::agent::cost::{TOOL_LOOP_TURN_USAGE, TurnUsage};
    use crate::cost::CostTracker;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn later_turn_settles_only_its_prior_receipt_without_replaying_or_charging_this_turn() {
        for final_state in ["completed", "protocol_error"] {
            check_later_settlement(final_state).await;
        }
    }

    async fn check_later_settlement(final_state: &str) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let store = SqliteSessionBackend::new(dir.path()).unwrap();
        let tracker = CostTracker::new(Default::default(), dir.path()).unwrap();
        let conversation = Uuid::new_v4();
        let original = Uuid::new_v4().to_string();
        let current = Uuid::new_v4().to_string();
        let binding = Uuid::new_v4().to_string();
        let id = format!("{}.1.{}", Uuid::new_v4(), Uuid::new_v4());
        store
            .record_inference(
                "session",
                &conversation.to_string(),
                &original,
                &id,
                &binding,
                None,
            )
            .unwrap();
        tracker
            .reserve_broker_call(&id, "fixture", None, None)
            .unwrap();
        let socket = dir.path().join("v1.sock");
        let peer = tokio::net::UnixListener::bind(&socket).unwrap();
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
        let reply = async {
            let attempt = Uuid::new_v4().to_string();
            let states = if final_state == "completed" {
                [
                    ("completed", Some("pending")),
                    ("completed", Some("written")),
                ]
            } else {
                [("running", None), (final_state, None)]
            };
            for (state, delivery) in states {
                let (connection, _) = peer.accept().await.unwrap();
                let mut connection = BufReader::new(connection);
                let mut line = String::new();
                connection.read_line(&mut line).await.unwrap();
                let frame: Value = serde_json::from_str(&line).unwrap();
                let request = &frame["request"];
                assert_eq!(request["op"], "receipt");
                assert_eq!(request["id"], id);
                assert_eq!(request["binding"], binding);
                assert_eq!(request["scope"]["turn"], original);
                let receipt = json!({"v":1,"id":id,"binding":binding,"alias":"openai.default","recipient":"api.openai.com","state":state,"model":"fixture","served_model":"fixture","delivery":delivery, "attempt":attempt,"usage":{"input_tokens":3,"output_tokens":2,"cost_micros":125_000}});
                connection
                    .get_mut()
                    .write_all(format!("{receipt}\n").as_bytes())
                    .await
                    .unwrap();
            }
        };
        let usage = Arc::new(parking_lot::Mutex::new(TurnUsage::default()));
        let recover = TOOL_LOOP_TURN_USAGE.scope(Some(usage.clone()), async {
            for expected in [1, 0, 0] {
                let pending = store
                    .pending_inference("session", &conversation.to_string(), &current)
                    .unwrap();
                reconcile(&store, &tracker, "session", conversation, pending, &socket)
                    .await
                    .unwrap();
                assert_eq!(
                    tracker.get_summary().unwrap().unsettled_broker_calls,
                    expected
                );
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(reply, recover)
        })
        .await
        .unwrap();
        let summary = tracker.get_summary().unwrap();
        assert_eq!(summary.request_count, 1);
        assert!((summary.daily_cost_usd - 0.125).abs() < 1e-9);
        assert_eq!(usage.lock().reported_cost_usd(), None);
    }
}
