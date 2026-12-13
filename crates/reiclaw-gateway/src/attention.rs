//! Live attention evaluation. UTC instants map to local wall time, so both
//! occurrences of a folded hour are quiet and skipped spring times need no guess.
use anyhow::{Context, Result};
use jiff::{civil::Time, tz::TimeZone};
use reiclaw_config::attention::AttentionConfig;
use reiclaw_infra::bridge_outbox::OutboxItem;
use reiclaw_runtime::cron::hyperion::delivery as wake_delivery;

pub(crate) fn permits(
    policy: Option<&AttentionConfig>,
    row: &OutboxItem,
    now: jiff::Timestamp,
) -> Result<bool> {
    let Some(policy) = policy else {
        return Ok(true);
    };
    let timezone = TimeZone::get(&policy.timezone).context("attention_invalid_timezone")?;
    let start =
        Time::strptime("%H:%M", &policy.quiet_start).context("attention_invalid_quiet_start")?;
    let end = Time::strptime("%H:%M", &policy.quiet_end).context("attention_invalid_quiet_end")?;
    // Validate the complete policy before permitting even an authorized bypass.
    // Ordinary and critical wakes share a mute key. Only host-classified
    // critical events can use the owner's exact quiet-hours exception.
    if (row.source_kind != wake_delivery::SOURCE || wake_delivery::trusted_critical(row))
        && policy.important_sources.iter().any(|source| {
            source.bridge == row.bridge
                && source.recipient == row.to
                && source.source_kind == row.source_kind
                && source.source_id == row.source_id
        })
    {
        return Ok(true);
    }
    let local = now.to_zoned_datetime(timezone).time();
    let quiet = if start < end {
        local >= start && local < end
    } else {
        local >= start || local < end
    };
    Ok(!quiet)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reiclaw_config::attention::ImportantSource;
    fn candidate(kind: &str, id: &str) -> OutboxItem {
        OutboxItem {
            seq: 1,
            id: "candidate".into(),
            bridge: "tg".into(),
            to: "owner".into(),
            thread_id: None,
            content: "critical".into(),
            source_kind: kind.into(),
            source_id: id.into(),
            event_id: format!("standard:{}:event", "a".repeat(64)),
            delivery_state: "accepted".into(),
            snoozed_until: None,
            expires_at: i64::MAX,
        }
    }

    #[test]
    fn wake_quiet_exception_requires_exact_source_and_host_critical_class() {
        let mut policy = AttentionConfig {
            timezone: "UTC".into(),
            quiet_start: "22:00".into(),
            quiet_end: "08:00".into(),
            important_sources: vec![ImportantSource {
                bridge: "tg".into(),
                recipient: "owner".into(),
                source_kind: wake_delivery::SOURCE.into(),
                source_id: "job".into(),
            }],
        };
        let now = "2026-10-06T23:00:00Z".parse().unwrap();
        let mut row = candidate(wake_delivery::SOURCE, "job");
        assert!(!permits(Some(&policy), &row, now).unwrap());
        assert!(permits(Some(&policy), &row, "2026-10-06T12:00:00Z".parse().unwrap()).unwrap());
        row.event_id = format!("go-critical:{}:event", "a".repeat(64));
        assert!(permits(Some(&policy), &row, now).unwrap());
        policy.important_sources[0].source_id = "other".into();
        assert!(!permits(Some(&policy), &row, now).unwrap());
        policy.important_sources.clear();
        assert!(!permits(Some(&policy), &row, now).unwrap());
    }

    #[test]
    fn dst_fold_gap_and_exact_owner_bypass() {
        let mut policy = AttentionConfig {
            timezone: "America/New_York".into(),
            quiet_start: "01:00".into(),
            quiet_end: "03:00".into(),
            ..Default::default()
        };
        let allowed = |p: &AttentionConfig, instant: &str| {
            permits(Some(p), &candidate("cron", "job"), instant.parse().unwrap()).unwrap()
        };
        assert!(!allowed(&policy, "2026-11-01T05:30:00Z"));
        assert!(!allowed(&policy, "2026-11-01T06:30:00Z"));
        assert!(allowed(&policy, "2026-11-01T08:00:00Z"));
        assert!(!allowed(&policy, "2026-03-08T06:59:59Z"));
        assert!(allowed(&policy, "2026-03-08T07:00:00Z"));
        policy.important_sources.push(ImportantSource {
            bridge: "tg".into(),
            recipient: "other".into(),
            source_kind: "cron".into(),
            source_id: "job".into(),
        });
        assert!(!allowed(&policy, "2026-11-01T06:30:00Z"));
        policy.important_sources[0].recipient = "owner".into();
        assert!(allowed(&policy, "2026-11-01T06:30:00Z"));
        policy.timezone.clear();
        assert!(
            permits(
                Some(&policy),
                &candidate("cron", "job"),
                jiff::Timestamp::now()
            )
            .is_err()
        );
    }
    #[test]
    fn overnight_edges_and_absent_policy_use_no_host_clock() {
        let policy = AttentionConfig {
            timezone: "Asia/Tokyo".into(),
            quiet_start: "22:00".into(),
            quiet_end: "08:00".into(),
            ..Default::default()
        };
        let permitted = |instant: &str| {
            permits(
                Some(&policy),
                &candidate("notice", "id"),
                instant.parse().unwrap(),
            )
            .unwrap()
        };
        assert!(permitted("2026-10-06T12:59:59Z"));
        assert!(!permitted("2026-10-06T13:00:00Z"));
        assert!(!permitted("2026-10-06T22:59:59Z"));
        assert!(permitted("2026-10-06T23:00:00Z"));
        assert!(
            permits(
                None,
                &candidate("notice", "id"),
                "2026-10-06T13:00:00Z".parse().unwrap()
            )
            .unwrap()
        );
    }
}
