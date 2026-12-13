use super::*;
use reiclaw_api::time::epoch_second;
use reiclaw_config::schema::DeliveryConfigDecl;
use reiclaw_infra::bridge_outbox::BridgeOutbox;
use rusqlite::Connection;

fn configured(tmp: &TempDir) -> Config {
    let mut cfg = fixture(tmp);
    cfg.gateway
        .bridges
        .entry("alerts".into())
        .or_default()
        .token_hash = "a".repeat(64);
    cfg.cron.get_mut(JOB).unwrap().delivery = Some(DeliveryConfigDecl {
        mode: delivery::SOURCE.into(),
        channel: Some("alerts".into()),
        to: Some("owner".into()),
        thread_id: Some("news".into()),
        ..Default::default()
    });
    sync_declarative_jobs(&cfg, &cfg.cron).unwrap();
    cfg
}

fn db(cfg: &Config) -> Connection {
    Connection::open(cfg.data_dir.join("cron/jobs.db")).unwrap()
}

fn admit(cfg: &Config, critical: bool, id: &str) -> String {
    request_catch_up(cfg).unwrap();
    let pending = checkpoint::pending(cfg).unwrap().unwrap();
    let (job, _) = binding(cfg).unwrap();
    let event = reader::Event {
        event_id: id.into(),
        cursor: "admitted".into(),
        eligible: true,
        trusted_critical: critical,
        kind: "risk_alert".into(),
        materiality: "critical".into(),
    };
    let notice = delivery::notice(cfg, &job, &event).unwrap().unwrap();
    checkpoint::advance(
        cfg,
        &pending,
        &event.cursor,
        false,
        Some((&job, "event reference", Some(&notice))),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        list_runs(cfg, JOB, 1).unwrap()[0]
            .delivery_status
            .as_deref(),
        Some("pending")
    );
    checkpoint::handoff(cfg).unwrap().unwrap()
}

#[test]
fn original_checkpoint_migrates_without_resetting_cursor_or_enabling_announcements() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = configured(&tmp);
    db(&cfg).execute_batch(
        "CREATE TABLE hyperion_checkpoint (singleton INTEGER PRIMARY KEY, cursor TEXT NOT NULL, requested TEXT);
         INSERT INTO hyperion_checkpoint VALUES(1, 'preserved', NULL);"
    ).unwrap();
    request_catch_up(&cfg).unwrap();
    assert_eq!(
        checkpoint::pending(&cfg).unwrap().unwrap().cursor,
        "preserved"
    );
    assert!(checkpoint::handoff(&cfg).unwrap().is_none());
    let previous = binding(&cfg).unwrap().0;
    for mode in ["announce", "unknown", ""] {
        let mut bad = cfg.clone();
        bad.cron
            .get_mut(JOB)
            .unwrap()
            .delivery
            .as_mut()
            .unwrap()
            .mode = mode.into();
        sync_declarative_jobs(&bad, &bad.cron).unwrap();
        assert!(binding(&bad).is_err());
        assert!(binding(&cfg).is_err());
        assert!(
            !checkpoint::with_current_job(&cfg, &previous, || panic!("stale declaration")).unwrap()
        );
    }
    sync_declarative_jobs(&cfg, &cfg.cron).unwrap();
    cfg.gateway.bridges.get_mut("alerts").unwrap().device = Some(Default::default());
    assert!(binding(&cfg).is_err());
    cfg.gateway.bridges.clear();
    assert!(binding(&cfg).is_err());
}

#[test]
fn interrupted_transfer_replays_only_the_same_receipt_even_after_confirmation() {
    let tmp = TempDir::new().unwrap();
    let cfg = configured(&tmp);
    let raw = admit(&cfg, false, "go-critical:opaque:42");
    clear_stale_locks(&cfg).unwrap();
    request_catch_up(&cfg).unwrap();
    let pending = checkpoint::pending(&cfg).unwrap().unwrap();
    let job = binding(&cfg).unwrap().0;
    let result = checkpoint::transfer(&cfg, &job, &raw, |_| anyhow::bail!("outbox full"));
    assert!(result.is_err());
    checkpoint::advance(&cfg, &pending, "skipped", false, None).unwrap();
    assert_eq!(
        checkpoint::pending(&cfg).unwrap().unwrap().cursor,
        "admitted"
    );
    assert_eq!(checkpoint::handoff(&cfg).unwrap().unwrap(), raw);
    delivery::flush_pending(&cfg).unwrap();
    let out = BridgeOutbox::open(&cfg.data_dir).unwrap();
    let row = out.pending("alerts", 0, 1).unwrap().remove(0);
    assert!(!delivery::trusted_critical(&row));
    assert!(row.event_id.starts_with("standard:"));
    assert!(row.event_id.ends_with(":go-critical:opaque:42"));
    assert!(row.content.contains("go-critical:opaque:42"));
    assert_eq!(row.thread_id.as_deref(), Some("news"));
    assert!(
        delivery::claim(&cfg, &out, &row, || Ok(Some(
            epoch_second(Timestamp::now())
        )))
        .unwrap()
    );
    assert!(out.ack("alerts", &row.id).unwrap());
    // Restore the old Cron side to simulate losing its commit after a
    // successful outbox insert and a rapid acknowledgement from the bridge.
    db(&cfg)
        .execute("UPDATE hyperion_checkpoint SET handoff=?1", [raw])
        .unwrap();
    delivery::flush_pending(&cfg).unwrap();
    assert!(checkpoint::handoff(&cfg).unwrap().is_none());
    assert!(out.pending("alerts", 0, 10).unwrap().is_empty());
    assert!(out.is_resolved("alerts", &row.id).unwrap());
    let runs = list_runs(&cfg, JOB, 10).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].execution_status.as_deref(), Some("unknown"));
    assert_eq!(runs[0].delivery_status.as_deref(), Some("accepted"));
}

#[test]
fn changed_destination_or_elapsed_deadline_does_not_resurrect_a_handoff() {
    for expired in [true, false] {
        let tmp = TempDir::new().unwrap();
        let mut cfg = configured(&tmp);
        let raw = admit(&cfg, true, "risk-1");
        if expired {
            let mut data: serde_json::Value = serde_json::from_str(&raw).unwrap();
            data[1]["expires_at"] = 0.into();
            db(&cfg)
                .execute(
                    "UPDATE hyperion_checkpoint SET handoff=?1",
                    [data.to_string()],
                )
                .unwrap();
        } else {
            cfg.cron.get_mut(JOB).unwrap().delivery.as_mut().unwrap().to =
                Some("someone-else".into());
            sync_declarative_jobs(&cfg, &cfg.cron).unwrap();
        }
        delivery::flush_pending(&cfg).unwrap();
        assert!(checkpoint::handoff(&cfg).unwrap().is_none());
        let out = BridgeOutbox::open(&cfg.data_dir).unwrap();
        assert_eq!(out.len("alerts").unwrap(), 0);
        assert_eq!(
            list_runs(&cfg, JOB, 1).unwrap()[0]
                .delivery_status
                .as_deref(),
            Some(if expired { "expired" } else { "cancelled" })
        );
    }
}

#[test]
fn critical_obeys_owner_actions_and_live_binding_even_with_deferred_claim() {
    let tmp = TempDir::new().unwrap();
    let cfg = configured(&tmp);
    admit(&cfg, true, "risk-1");
    delivery::flush_pending(&cfg).unwrap();
    let out = BridgeOutbox::open(&cfg.data_dir).unwrap();
    let row = out.pending("alerts", 0, 1).unwrap().remove(0);
    assert!(delivery::trusted_critical(&row));
    let now = epoch_second(Timestamp::now());
    let (job, _) = binding(&cfg).unwrap();
    pause_job(&cfg, JOB).unwrap();
    assert!(!checkpoint::with_current_job(&cfg, &job, || panic!("paused")).unwrap());
    assert!(!delivery::claim(&cfg, &out, &row, || Ok(Some(now))).unwrap());
    resume_job(&cfg, JOB).unwrap();
    let mut changed = cfg.clone();
    changed.mcp.servers[0].url = Some("http://127.0.0.1:2/mcp".into());
    assert!(!delivery::claim(&changed, &out, &row, || Ok(Some(now))).unwrap());
    changed = cfg.clone();
    changed.gateway.hyperion_wake = None;
    assert!(!delivery::claim(&changed, &out, &row, || Ok(Some(now))).unwrap());
    let action = |verb, until| {
        out.owner_action(
            "alerts",
            "owner",
            delivery::SOURCE,
            JOB,
            &row.id,
            verb,
            until,
            "operator",
        )
        .unwrap()
    };
    assert!(action("mute", None));
    assert!(!delivery::claim(&cfg, &out, &row, || Ok(Some(now))).unwrap());
    assert!(action("unmute", None));
    assert!(action("snooze", Some(now + 600)));
    assert!(!delivery::claim(&cfg, &out, &row, || Ok(Some(now + 599))).unwrap());
    assert!(delivery::claim(&cfg, &out, &row, || Ok(Some(now + 600))).unwrap());
    out.mark_attempt_unknown("alerts", &row.id).unwrap();
    assert!(!delivery::claim(&cfg, &out, &row, || Ok(Some(now + 601))).unwrap());
    assert_eq!(
        out.inspect("alerts", &row.id).unwrap().unwrap()["delivery_state"],
        "unknown"
    );
}

#[test]
fn quiet_boundary_and_expiry_are_decided_under_both_writers() {
    let tmp = TempDir::new().unwrap();
    let cfg = configured(&tmp);
    admit(&cfg, false, "quiet-boundary");
    delivery::flush_pending(&cfg).unwrap();
    let out = BridgeOutbox::open(&cfg.data_dir).unwrap();
    let row = out.pending("alerts", 0, 1).unwrap().remove(0);
    let mut cron = db(&cfg);
    let mut bridge = Connection::open(cfg.data_dir.join("sessions/bridge_outbox.db")).unwrap();
    let mut checked = false;
    let at_quiet_start = || {
        for observer in [&mut cron, &mut bridge] {
            observer.busy_timeout(std::time::Duration::ZERO).unwrap();
            let error = observer
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .expect_err("sample quiet hours only after acquiring both writers");
            assert_eq!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy)
            );
        }
        checked = true;
        Ok(None)
    };
    assert!(!delivery::claim(&cfg, &out, &row, at_quiet_start).unwrap());
    assert!(checked);
    assert!(!delivery::claim(&cfg, &out, &row, || Ok(Some(row.expires_at))).unwrap());
    assert_eq!(
        out.inspect("alerts", &row.id).unwrap().unwrap()["delivery_state"],
        "accepted"
    );
}
