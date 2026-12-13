//! Only the configured job and a canonical Go push may create an alert.
//! The outbox owns attention, delivery attempts and platform receipts.
use super::{Config, CronJob, binding, checkpoint, reader};
use crate::cron::DeliveryConfig;
use crate::security::outbound::{
    outbound_content_format_for_channel, redact_channel_outbound_leaks,
};
use anyhow::{Context, Result, ensure};
use jiff::Timestamp;
use reiclaw_api::time::epoch_second;
use reiclaw_infra::bridge_outbox::{BridgeOutbox, OutboxItem, ROW_TTL};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const SOURCE: &str = "hyperion_wake";
const CRITICAL: &str = "go-critical";
const STANDARD: &str = "standard";

#[derive(Serialize, Deserialize)]
pub(in crate::cron) struct Notice {
    event: String,
    expires_at: i64,
}

pub(super) fn validate(config: &Config, delivery: &DeliveryConfig) -> Result<()> {
    if delivery.mode == "none" {
        return Ok(());
    }
    let exact = |s: &str| !s.is_empty() && s == s.trim() && !s.chars().any(char::is_control);
    ensure!(
        delivery.mode == SOURCE
            && delivery.channel.as_deref().is_some_and(|name| {
                exact(name)
                    && config
                        .gateway
                        .bridges
                        .get(name)
                        .is_some_and(|b| !b.scoped())
            })
            && delivery.to.as_deref().is_some_and(exact)
            && delivery.thread_id.as_deref().is_none_or(exact),
        "Hyperion delivery requires an exact bridge and recipient in hyperion_wake mode"
    );
    Ok(())
}

// Never reroute an old event after a change of job, agent, ledger or
// destination. Credential rotation preserves the intended recipient. The
// gateway verifies the current credential and socket generation at claim.
fn fingerprint(config: &Config, job: &CronJob) -> Result<String> {
    let server = reader::server(config)?;
    let bytes = serde_json::to_vec(&(
        &job.id,
        &job.agent_alias,
        &job.delivery,
        &server.name,
        &server.url,
    ))?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

pub(super) fn notice(
    config: &Config,
    job: &CronJob,
    event: &reader::Event,
) -> Result<Option<Notice>> {
    if job.delivery.mode != SOURCE || !event.eligible {
        return Ok(None);
    }
    let class = if event.trusted_critical {
        CRITICAL
    } else {
        STANDARD
    };
    let route = fingerprint(config, job)?;
    Ok(Some(Notice {
        event: format!("{class}:{route}:{}", event.event_id),
        expires_at: epoch_second(Timestamp::now()) + ROW_TTL.as_secs() as i64,
    }))
}

// Split only the two host-owned fields. An opaque ledger ID can contain
// colons, including the full critical prefix, without changing its class.
fn decode(event: &str) -> Option<(&str, &str, &str)> {
    let (class, rest) = event.split_once(':')?;
    let (route, id) = rest.split_once(':')?;
    (matches!(class, CRITICAL | STANDARD)
        && route.len() == 64
        && route
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && !id.trim().is_empty()
        && id.len() <= 256
        && !id.chars().any(char::is_control))
    .then_some((class, route, id))
}

/// This only classifies a candidate for quiet hours. A successful claim
/// under the live binding is still required, including for critical alerts.
pub fn trusted_critical(row: &OutboxItem) -> bool {
    row.source_kind == SOURCE && matches!(decode(&row.event_id), Some((CRITICAL, _, _)))
}

fn enqueue(config: &Config, job: &CronJob, notice: &Notice) -> Result<&'static str> {
    if notice.expires_at <= epoch_second(Timestamp::now()) {
        return Ok("expired");
    }
    let (class, route, id) = decode(&notice.event).context("Invalid Hyperion handoff")?;
    let delivery = &job.delivery;
    if delivery.mode != SOURCE || fingerprint(config, job)? != route {
        return Ok("cancelled");
    }
    let bridge = delivery
        .channel
        .as_deref()
        .context("Missing Hyperion bridge")?;
    let recipient = delivery
        .to
        .as_deref()
        .context("Missing Hyperion recipient")?;
    let label = if class == CRITICAL {
        "Critical Hyperion risk alert"
    } else {
        "Hyperion alert"
    };
    // Never forward model output, event text, positions or markup from
    // arbitrary IDs. The complete event reference remains in the receipt.
    let reference = if id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b))
    {
        format!("{label}. Review event {id} in Hyperion.")
    } else {
        format!("{label}. Review the event in Hyperion.")
    };
    let content = redact_channel_outbound_leaks(
        &reference,
        &config.security.leak_detection,
        outbound_content_format_for_channel(bridge),
    );
    BridgeOutbox::shared(&config.data_dir)?.enqueue_source_deadline(
        bridge,
        recipient,
        delivery.thread_id.as_deref(),
        &content,
        SOURCE,
        &job.id,
        &notice.event,
        Some(notice.expires_at),
    )?;
    Ok("accepted")
}

pub(super) fn flush_pending(config: &Config) -> Result<()> {
    let Some(raw) = checkpoint::handoff(config)? else {
        return Ok(());
    };
    let (job, _) = binding(config)?;
    checkpoint::transfer(config, &job, &raw, |notice| enqueue(config, &job, notice))
}

/// The control socket holds its live configuration and generation guards.
/// Order the final check against cron edits, then let the outbox atomically
/// enforce expiry, mute, snooze, dismissal and uncertain delivery.
pub fn claim(
    config: &Config,
    outbox: &BridgeOutbox,
    row: &OutboxItem,
    admit: impl FnOnce() -> Result<Option<i64>>,
) -> Result<bool> {
    let Some((_, route, _)) = decode(&row.event_id) else {
        return Ok(false);
    };
    if row.source_kind != SOURCE || !outbox.is_for_data_dir(&config.data_dir) {
        return Ok(false);
    }
    let Ok((job, _)) = binding(config) else {
        return Ok(false);
    };
    if job.delivery.mode != SOURCE
        || job.id != row.source_id
        || job.delivery.channel.as_deref() != Some(&row.bridge)
        || job.delivery.to.as_deref() != Some(&row.to)
        || job.delivery.thread_id != row.thread_id
        || fingerprint(config, &job)? != route
    {
        return Ok(false);
    }
    checkpoint::with_current_job(config, &job, || {
        outbox.claim_with_admission(&row.bridge, &row.id, admit)
    })
}
