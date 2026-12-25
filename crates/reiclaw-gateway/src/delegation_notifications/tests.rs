use super::*;
use futures_util::FutureExt;
use reiclaw_infra::session_backend::SessionBackend;
use reiclaw_infra::session_sqlite::{ProxyContinuationAdmission, SqliteSessionBackend};
use reiclaw_tools::tachi_delegation::route_fingerprint;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

fn fixture_config() -> (tempfile::TempDir, Config) {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = Config {
        data_dir: tmp.path().to_path_buf(),
        ..Config::default()
    };
    config.tachi.enabled = true;
    config.tachi.result_notification = Some(reiclaw_config::tachi::DelegationNotificationConfig {
        bridge: "tg".into(),
        recipient: "owner".into(),
        thread_id: None,
    });
    config.gateway.bridges.insert(
        "tg".into(),
        reiclaw_config::schema::GatewayBridgeConfig {
            token_hash: "ab".repeat(32),
            ..Default::default()
        },
    );
    config.agents.insert("butler".into(), Default::default());
    (tmp, config)
}

/// Seed a binding under the CURRENT route so the observer's provenance
/// check passes (pass `None` to seed a stale route for mismatch tests).
fn seed_binding(
    backend: &SqliteSessionBackend,
    config: &Config,
    agent: &str,
    request: &str,
    dispatch: &str,
    route: Option<&str>,
) {
    let digest = route
        .unwrap_or(&route_fingerprint(&config.tachi, agent))
        .to_string();
    let session_key = format!("source:{agent}:{request}");
    backend
        .set_session_agent_alias(&session_key, agent)
        .unwrap();
    let origin = DelegationOrigin {
        session_key,
        scope: DelegationOriginScope::SessionFacts {
            operator_subject: "cd".repeat(32),
            agent_id: agent.into(),
            memory_session_id: Some(format!("memory:{agent}:{request}")),
        },
    };
    backend
        .claim_delegation_request_with_origin(
            agent,
            request,
            "request-digest",
            &digest,
            Some(&origin),
        )
        .expect("claim");
    backend
        .bind_delegation_request(agent, request, "request-digest", &digest, dispatch)
        .expect("bind");
}

fn status(state: RunState) -> RunStatus {
    RunStatus {
        dispatch_id: "d".into(),
        state,
        revision: None,
        closure_kind: None,
        result_written: None,
        updated_at: None,
        read_projection: None,
        native: Default::default(),
    }
}

fn delegation_rows(tmp: &tempfile::TempDir) -> Vec<serde_json::Value> {
    BridgeOutbox::shared(tmp.path())
        .unwrap()
        .list("tg", 0, 100)
        .unwrap()
        .into_iter()
        .filter(|item| item["source_kind"] == "delegation")
        .collect()
}

fn completed_fetch(
    _agent: &str,
    _dispatch: &str,
    _route: &reiclaw_config::tachi::TachiConfig,
) -> BoxFuture<'static, anyhow::Result<RunStatus>> {
    async { Ok(status(RunState::Completed)) }.boxed()
}

#[tokio::test]
async fn terminal_states_notify_once_agents_are_scoped_and_unknown_never_notifies() {
    let (tmp, mut config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    // Two agents sharing the SAME request id must produce two distinct
    // notifications (agent-scoped identity).
    config.agents.insert("maid".into(), Default::default());
    let shared = RwLock::new(config);
    seed_binding(
        &backend,
        &shared.read(),
        "butler",
        "req-00000001",
        "disp-1",
        None,
    );
    seed_binding(
        &backend,
        &shared.read(),
        "maid",
        "req-00000001",
        "disp-2",
        None,
    );
    seed_binding(
        &backend,
        &shared.read(),
        "butler",
        "req-00000002",
        "disp-3",
        None,
    );
    seed_binding(
        &backend,
        &shared.read(),
        "butler",
        "req-00000003",
        "disp-4",
        None,
    );
    let stop = tokio_util::sync::CancellationToken::new();
    let mut rotation = Rotation::default();

    let fetch = |_agent: &str, dispatch: &str, _route: &reiclaw_config::tachi::TachiConfig| {
        let dispatch = dispatch.to_string();
        async move {
            match dispatch.as_str() {
                "disp-4" => Err(anyhow::Error::msg("daemon unreachable")),
                "disp-3" => Ok(status(RunState::Working)),
                _ => Ok(status(RunState::Completed)),
            }
        }
        .boxed()
    };
    let notified = reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch)
        .await
        .unwrap();
    assert_eq!(notified, 2, "only terminal runs notify");

    let rows = delegation_rows(&tmp);
    assert_eq!(rows.len(), 2, "two agents, same request id, two rows");
    assert_eq!(rows[0]["source_id"], "butler\u{1f}req-00000001");
    assert_eq!(rows[1]["source_id"], "maid\u{1f}req-00000001");
    assert_eq!(rows[0]["event_id"], "completed\u{1f}thread\u{1f}-");
    assert_eq!(rows[0]["delivery_state"], "accepted");

    // Re-observation is suppressed by the binding's notified marker even
    // if the outbox's own dedup receipts were evicted entirely.
    let evicted = BridgeOutbox::shared(tmp.path()).unwrap();
    let _ = evicted; // rows deleted below through a fresh connection
    {
        let path = tmp.path().join("sessions").join("bridge_outbox.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("DELETE FROM bridge_outbox", []).unwrap();
    }
    let again = reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch)
        .await
        .unwrap();
    assert_eq!(again, 0, "notified marker outlives outbox retention");
    assert!(delegation_rows(&tmp).is_empty());

    // A later, different outcome on the same request is a new event.
    let fetch_failed =
        |_agent: &str, dispatch: &str, _route: &reiclaw_config::tachi::TachiConfig| {
            let dispatch = dispatch.to_string();
            async move {
                if dispatch == "disp-1" {
                    Ok(status(RunState::Failed))
                } else {
                    Err(anyhow::Error::msg("skip others"))
                }
            }
            .boxed()
        };
    reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch_failed)
        .await
        .unwrap();
    let rows = delegation_rows(&tmp);
    assert_eq!(
        rows.len(),
        1,
        "distinct outcome is a distinct canonical event"
    );
    assert_eq!(rows[0]["source_id"], "butler\u{1f}req-00000001");
    assert_eq!(rows[0]["event_id"], "failed\u{1f}thread\u{1f}-");
}

#[tokio::test]
async fn stale_route_is_never_queried_and_pagination_wraps() {
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    // Stale route: the observer must refuse to QUERY this dispatch at
    // all (not merely skip the enqueue) — proven by a fetch counter.
    seed_binding(
        &backend,
        &config,
        "butler",
        "req-stale",
        "disp-stale",
        Some("stale"),
    );
    // Fresh bindings; page size 2 forces multi-page coverage.
    for index in 1..=3 {
        seed_binding(
            &backend,
            &config,
            "butler",
            &format!("req-p{index}"),
            &format!("disp-p{index}"),
            None,
        );
    }
    let shared = RwLock::new(config);
    let stop = tokio_util::sync::CancellationToken::new();
    let queried = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut rotation = Rotation {
        page_size: 2,
        ..Rotation::default()
    };
    let counter = std::sync::Arc::clone(&queried);
    let fetch =
        move |_agent: &str, _dispatch: &str, _route: &reiclaw_config::tachi::TachiConfig| {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async move { Ok(status(RunState::Completed)) }.boxed()
        };
    // First page: rows 1-2 (stale first, then p1). The stale dispatch
    // must not be counted.
    let notified = reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch)
        .await
        .unwrap();
    assert_eq!(notified, 1);
    assert_eq!(queried.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(rotation.cursor > 0, "full page advances the cursor");

    // Second page: p2 AND p3 (page size 2) — both terminal, both notified.
    let notified = reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch)
        .await
        .unwrap();
    assert_eq!(notified, 2, "p2 and p3 terminal on the second page");
    assert!(rotation.cursor > 0);
    // Third pass: page past the end is short → wraps to 0, nothing new.
    let notified = reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch)
        .await
        .unwrap();
    assert_eq!(notified, 0, "short page wraps with nothing left");
    assert_eq!(rotation.cursor, 0, "short page resets the cursor");
    // Fourth pass from 0: (stale, p1) — stale is NEVER queried; p1 is
    // queried but marker-suppressed.
    let notified = reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch)
        .await
        .unwrap();
    assert_eq!(notified, 0, "stale row never notifies; p1 already marked");
    // Total queries: p1 once per sweep-window visit + p2 + p3 — never stale.
    assert_eq!(queried.load(std::sync::atomic::Ordering::SeqCst), 4);
    // Wait: p3's second pass queried p3 only (rows after cursor 4 = stale? no:
    // rows are (stale, p1, p2, p3) by rowid; page from cursor>0 picks the rest.
    let rows = delegation_rows(&tmp);
    assert_eq!(rows.len(), 3, "three fresh terminals, stale absent");
    assert!(
        !rows
            .iter()
            .any(|row| row["source_id"].as_str().unwrap().contains("req-stale"))
    );
}

#[tokio::test]
async fn static_table_walks_to_full_depth_and_churn_forces_the_rewind() {
    let (tmp, config) = fixture_config();
    let shared = RwLock::new(config);
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    for index in 0..18 {
        seed_binding(
            &backend,
            &shared.read(),
            "butler",
            &format!("req-r{index:02}"),
            &format!("disp-r{index:02}"),
            None,
        );
    }
    let stop = tokio_util::sync::CancellationToken::new();
    let queries = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut rotation = Rotation {
        page_size: 2,
        ..Rotation::default()
    };
    let counter = std::sync::Arc::clone(&queries);
    let fetch =
        move |_agent: &str, _dispatch: &str, _route: &reiclaw_config::tachi::TachiConfig| {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Ok(status(RunState::Completed)) }.boxed()
        };

    // STATIC table, 9 full pages: the rewind must NOT fire — the sweep
    // walks every page to its natural end regardless of depth.
    for _ in 0..9 {
        reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch)
            .await
            .unwrap();
        assert!(rotation.cursor > 0, "static pages always advance");
    }
    assert_eq!(
        queries.load(std::sync::atomic::Ordering::SeqCst),
        18,
        "all 18 rows covered — the tail is reachable at any depth"
    );
    let _ = reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch).await;
    assert_eq!(rotation.cursor, 0, "the empty page wraps naturally");

    // CHURN: with the counter already high, insert rows BEYOND the
    // sweep's original extent — the next full page must force the wrap.
    for index in 18..22 {
        seed_binding(
            &backend,
            &shared.read(),
            "butler",
            &format!("req-c{index:02}"),
            &format!("disp-c{index:02}"),
            None,
        );
    }
    // One pass re-walks from the top (fresh sweep, extent 22).
    reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch)
        .await
        .unwrap();
    assert!(rotation.sweep_max_rowid > 0);
    // Simulate the sweep being outrun: park the cursor AT the sweep's
    // original extent, set the counter at the threshold, and insert
    // beyond it — the next page is entirely churn.
    rotation.cursor = rotation.sweep_max_rowid;
    rotation.full_pages_since_wrap = REWIND_PASSES;
    for index in 22..26 {
        seed_binding(
            &backend,
            &shared.read(),
            "butler",
            &format!("req-x{index:02}"),
            &format!("disp-x{index:02}"),
            None,
        );
    }
    reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch)
        .await
        .unwrap();
    assert_eq!(
        rotation.cursor, 0,
        "a full page beyond the sweep extent forces the rewind"
    );
    assert_eq!(rotation.full_pages_since_wrap, 0);
}

#[tokio::test]
async fn target_flip_a_to_b_to_a_stays_silent_after_retention_loss() {
    let (tmp, config) = fixture_config();
    let shared = RwLock::new(config.clone());
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(
        &backend,
        &shared.read(),
        "butler",
        "req-flip",
        "disp-flip",
        None,
    );
    let stop = tokio_util::sync::CancellationToken::new();

    async fn notify_once(
        config: Config,
        tmp: &tempfile::TempDir,
        stop: &tokio_util::sync::CancellationToken,
    ) -> usize {
        let shared = RwLock::new(config);
        let mut rotation = Rotation::default();
        // Evict the outbox before every observation: only the marker
        // list can suppress re-notification. Ensure the schema exists
        // first (the very first eviction precedes any enqueue).
        BridgeOutbox::shared(tmp.path()).unwrap();
        let path = tmp.path().join("sessions").join("bridge_outbox.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("DELETE FROM bridge_outbox", []).unwrap();
        drop(conn);
        reconcile(&shared, tmp.path(), stop, &mut rotation, &|a, d, r| {
            completed_fetch(a, d, r)
        })
        .await
        .unwrap()
    }

    // A → B → A with eviction each time: A once, B once, A silent.
    assert_eq!(
        notify_once(config.clone(), &tmp, &stop).await,
        1,
        "A notified"
    );
    let mut to_b = config.clone();
    to_b.tachi
        .result_notification
        .as_mut()
        .expect("target")
        .recipient = "owner-b".into();
    assert_eq!(
        notify_once(to_b, &tmp, &stop).await,
        1,
        "B notified (new destination)"
    );
    assert_eq!(
        notify_once(config, &tmp, &stop).await,
        0,
        "A stays silent: remembered across the flip despite eviction"
    );
}

#[tokio::test]
async fn target_change_re_notifies_the_new_destination() {
    let (tmp, config) = fixture_config();
    let shared = RwLock::new(config.clone());
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(
        &backend,
        &shared.read(),
        "butler",
        "req-t1",
        "disp-t1",
        None,
    );
    let stop = tokio_util::sync::CancellationToken::new();
    let mut rotation = Rotation::default();
    // First destination notified + marked.
    reconcile(&shared, tmp.path(), &stop, &mut rotation, &|a, d, r| {
        completed_fetch(a, d, r)
    })
    .await
    .unwrap();
    assert_eq!(delegation_rows(&tmp).len(), 1);

    // Evict the outbox entirely (retention loss) AND change the target:
    // the destination-scoped marker must let the new target be notified.
    {
        let path = tmp.path().join("sessions").join("bridge_outbox.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("DELETE FROM bridge_outbox", []).unwrap();
    }
    let mut retargeted = config;
    retargeted
        .tachi
        .result_notification
        .as_mut()
        .expect("target")
        .recipient = "owner-new".into();
    let shared = RwLock::new(retargeted);
    let notified = reconcile(&shared, tmp.path(), &stop, &mut rotation, &|a, d, r| {
        completed_fetch(a, d, r)
    })
    .await
    .unwrap();
    assert_eq!(notified, 1, "a new destination is a new notification");
    let rows = delegation_rows(&tmp);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["recipient"], "owner-new");

    // Same destination again after another eviction: suppressed by the
    // now-destination-scoped marker.
    {
        let path = tmp.path().join("sessions").join("bridge_outbox.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("DELETE FROM bridge_outbox", []).unwrap();
    }
    let notified = reconcile(&shared, tmp.path(), &stop, &mut rotation, &|a, d, r| {
        completed_fetch(a, d, r)
    })
    .await
    .unwrap();
    assert_eq!(
        notified, 0,
        "same destination stays suppressed past eviction"
    );
    assert!(delegation_rows(&tmp).is_empty());
}

fn with_thread(config: &Config, thread: Option<&str>) -> Config {
    let mut next = config.clone();
    next.tachi
        .result_notification
        .as_mut()
        .expect("target")
        .thread_id = thread.map(str::to_string);
    next
}

fn deliverable(config: &Config, tmp: &tempfile::TempDir) -> Vec<Option<String>> {
    let outbox = BridgeOutbox::shared(tmp.path()).unwrap();
    outbox
        .pending("tg", 0, 100)
        .unwrap()
        .into_iter()
        .filter(|row| row.source_kind == DELEGATION && permits_delivery(config, &outbox, row))
        .map(|row| row.thread_id)
        .collect()
}

#[tokio::test]
async fn queued_notice_retargeted_to_another_thread_same_recipient_is_not_lost() {
    // Regression (#566 review): notice queued for thread A, NOT yet
    // delivered; the target moves to thread B of the SAME recipient.
    // A is withheld by permits_delivery, so B must get its own row —
    // neither the notified marker nor the outbox dedup may suppress it.
    let (tmp, base) = fixture_config();
    let thread_a = with_thread(&base, Some("thread-a"));
    let thread_b = with_thread(&base, Some("thread-b"));
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(&backend, &thread_a, "butler", "req-th", "disp-th", None);
    let stop = tokio_util::sync::CancellationToken::new();
    let mut rotation = Rotation::default();
    let fetch = |a: &str, d: &str, r: &reiclaw_config::tachi::TachiConfig| completed_fetch(a, d, r);

    let shared = RwLock::new(thread_a.clone());
    assert_eq!(
        reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch)
            .await
            .unwrap(),
        1
    );
    assert_eq!(deliverable(&thread_a, &tmp), vec![Some("thread-a".into())]);

    // Retarget to thread B before A was delivered.
    let shared = RwLock::new(thread_b.clone());
    assert_eq!(
        reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch)
            .await
            .unwrap(),
        1,
        "thread B is a new destination"
    );
    assert_eq!(
        deliverable(&thread_b, &tmp),
        vec![Some("thread-b".into())],
        "exactly the B notice is deliverable under the B target"
    );
    let rows = delegation_rows(&tmp);
    assert_eq!(rows.len(), 2, "A and B rows coexist");
    assert_ne!(rows[0]["event_id"], rows[1]["event_id"]);

    // Steady state at B: no further rows.
    assert_eq!(
        reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch)
            .await
            .unwrap(),
        0
    );
    // Flip back to A: already marked → no new row, and the still-queued
    // A row becomes deliverable again (exactly one A notice).
    let shared = RwLock::new(thread_a.clone());
    assert_eq!(
        reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch)
            .await
            .unwrap(),
        0
    );
    assert_eq!(deliverable(&thread_a, &tmp), vec![Some("thread-a".into())]);
    assert_eq!(delegation_rows(&tmp).len(), 2);
}

#[tokio::test]
async fn thread_less_and_threaded_targets_are_distinct_destinations() {
    let (tmp, base) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(&backend, &base, "butler", "req-nt", "disp-nt", None);
    let stop = tokio_util::sync::CancellationToken::new();
    let mut rotation = Rotation::default();
    let fetch = |a: &str, d: &str, r: &reiclaw_config::tachi::TachiConfig| completed_fetch(a, d, r);
    let shared = RwLock::new(base.clone());
    reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch)
        .await
        .unwrap();
    // New thread-less events cannot collide with a legacy threaded row.
    assert_eq!(
        delegation_rows(&tmp)[0]["event_id"],
        "completed\u{1f}thread\u{1f}-"
    );
    let shared = RwLock::new(with_thread(&base, Some("t")));
    assert_eq!(
        reconcile(&shared, tmp.path(), &stop, &mut rotation, &fetch)
            .await
            .unwrap(),
        1
    );
}

#[test]
fn marker_destinations_are_thread_exact() {
    let list = marker_push("", &marker_entry("completed", "tg", "owner", Some("a")));
    assert!(already_notified(
        &list,
        "completed",
        "tg",
        "owner",
        Some("a")
    ));
    assert!(!already_notified(
        &list,
        "completed",
        "tg",
        "owner",
        Some("b")
    ));
    assert!(!already_notified(&list, "completed", "tg", "owner", None));
    // Empty thread is distinct from no thread.
    assert_ne!(
        marker_entry("completed", "tg", "owner", Some("")),
        marker_entry("completed", "tg", "owner", None)
    );
    assert_ne!(
        destination_event_id("completed", Some("")),
        destination_event_id("completed", None)
    );
}

fn legacy_notice_fixture(
    thread: Option<&str>,
    marked: bool,
) -> (tempfile::TempDir, Config, String, i64) {
    let (tmp, base) = fixture_config();
    let config = with_thread(&base, thread);
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(
        &backend,
        &config,
        "butler",
        "legacy-request",
        "legacy-dispatch",
        None,
    );
    let rowid = backend.list_dispatch_bindings_page(0, 1).unwrap()[0].rowid;
    let id = BridgeOutbox::shared(tmp.path())
        .unwrap()
        .enqueue_source(
            "tg",
            "owner",
            thread,
            "legacy notice",
            DELEGATION,
            "butler\u{1f}legacy-request",
            "completed",
        )
        .unwrap();
    if marked {
        backend
            .mark_binding_notified(rowid, "completed\u{1f}tg\u{1f}owner")
            .unwrap();
    }
    (tmp, config, id, rowid)
}

async fn observe(config: &Config, tmp: &tempfile::TempDir) -> usize {
    reconcile(
        &RwLock::new(config.clone()),
        tmp.path(),
        &tokio_util::sync::CancellationToken::new(),
        &mut Rotation::default(),
        &completed_fetch,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn legacy_pending_receipt_recovers_thread_before_retarget() {
    for (old_thread, new_thread) in [
        (Some("thread-a"), Some("thread-b")),
        (Some("thread-a"), None),
        (None, Some("thread-b")),
    ] {
        let (tmp, original, old_id, rowid) = legacy_notice_fixture(old_thread, true);
        let outbox = BridgeOutbox::shared(tmp.path()).unwrap();
        let old_row = outbox.pending("tg", 0, 100).unwrap().remove(0);
        let retargeted = with_thread(&original, new_thread);

        assert_eq!(observe(&retargeted, &tmp).await, 1);
        assert_eq!(
            deliverable(&retargeted, &tmp),
            vec![new_thread.map(str::to_string)],
            "the new target has one deliverable notice, including a target with no thread"
        );
        let rows = outbox.pending("tg", 0, 100).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows.iter().find(|row| row.id == old_id), Some(&old_row));
        assert_ne!(rows[0].event_id, rows[1].event_id);
        assert_eq!(observe(&retargeted, &tmp).await, 0);
        assert_eq!(observe(&original, &tmp).await, 0);
        assert_eq!(
            deliverable(&original, &tmp),
            vec![old_thread.map(str::to_string)],
            "returning to the old target resumes its original pending row"
        );

        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        let marker = backend.binding_notified_marker(rowid).unwrap().unwrap();
        assert!(!marker_contains(&marker, "completed\u{1f}tg\u{1f}owner"));
        for thread in [old_thread, new_thread] {
            assert!(already_notified(
                &marker,
                "completed",
                "tg",
                "owner",
                thread
            ));
        }

        // Once the old destination is recovered, retention cannot turn
        // its legacy marker back into a wildcard over future destinations.
        assert!(
            outbox
                .claim(
                    "tg",
                    &old_id,
                    reiclaw_api::time::epoch_second(jiff::Timestamp::now())
                )
                .unwrap()
        );
        outbox.mark_sent("tg", &old_id).unwrap();
        assert!(outbox.ack("tg", &old_id).unwrap());
        let connection =
            rusqlite::Connection::open(tmp.path().join("sessions").join("bridge_outbox.db"))
                .unwrap();
        connection
            .execute("DELETE FROM bridge_outbox WHERE id = ?1", [&old_id])
            .unwrap();
        assert_eq!(observe(&original, &tmp).await, 0);
        assert_eq!(
            observe(&with_thread(&original, Some("thread-c")), &tmp).await,
            1
        );
    }
}

#[tokio::test]
async fn legacy_attempts_and_owner_actions_survive_recovery_without_replay() {
    for state in [
        "accepted",
        "sent",
        "unknown",
        "confirmed",
        "dismissed",
        "expired",
    ] {
        // With no marker, this is the crash-after-enqueue window. With
        // the old marker, it is an ordinary pre-upgrade notification.
        for marked in [false, true] {
            let (tmp, original, old_id, _) = legacy_notice_fixture(Some("thread-a"), marked);
            let outbox = BridgeOutbox::shared(tmp.path()).unwrap();
            let source_id = "butler\u{1f}legacy-request";
            let now = reiclaw_api::time::epoch_second(jiff::Timestamp::now());
            match state {
                "accepted" => {
                    outbox
                        .owner_action(
                            "tg",
                            "owner",
                            DELEGATION,
                            source_id,
                            &old_id,
                            "snooze",
                            Some(now + 3600),
                            "operator",
                        )
                        .unwrap();
                }
                "sent" | "unknown" | "confirmed" => {
                    assert!(outbox.claim("tg", &old_id, now).unwrap());
                    if state != "unknown" {
                        outbox.mark_sent("tg", &old_id).unwrap();
                    }
                    if state == "confirmed" {
                        assert!(outbox.ack("tg", &old_id).unwrap());
                    }
                }
                "dismissed" => {
                    outbox
                        .owner_action(
                            "tg", "owner", DELEGATION, source_id, &old_id, "dismiss", None,
                            "operator",
                        )
                        .unwrap();
                }
                "expired" => {
                    let connection = rusqlite::Connection::open(
                        tmp.path().join("sessions").join("bridge_outbox.db"),
                    )
                    .unwrap();
                    connection
                        .execute(
                            "UPDATE bridge_outbox SET expires_at = ?1 WHERE id = ?2",
                            rusqlite::params![now - 1, &old_id],
                        )
                        .unwrap();
                    outbox.purge_expired().unwrap();
                }
                _ => unreachable!(),
            }
            outbox
                .owner_action(
                    "tg", "owner", DELEGATION, source_id, &old_id, "mute", None, "operator",
                )
                .unwrap();
            let before = outbox.inspect("tg", &old_id).unwrap().unwrap();
            assert_eq!(before["delivery_state"], state);
            assert_eq!(observe(&original, &tmp).await, 0);
            assert_eq!(
                delegation_rows(&tmp).len(),
                1,
                "a recovered receipt never gets replayed"
            );
            assert_eq!(outbox.inspect("tg", &old_id).unwrap().unwrap(), before);

            let retargeted = with_thread(&original, Some("thread-b"));
            assert_eq!(observe(&retargeted, &tmp).await, 1);
            assert_eq!(outbox.inspect("tg", &old_id).unwrap().unwrap(), before);
            let new_row = outbox
                .pending("tg", 0, 100)
                .unwrap()
                .into_iter()
                .find(|row| row.thread_id.as_deref() == Some("thread-b"))
                .unwrap();
            assert!(
                !outbox.claim("tg", &new_row.id, now).unwrap(),
                "source mute still applies at the new thread"
            );
            assert_eq!(observe(&original, &tmp).await, 0);
        }
    }
}

#[tokio::test]
async fn legacy_marker_without_receipt_keeps_conservative_suppression() {
    let (tmp, original, old_id, _) = legacy_notice_fixture(Some("thread-a"), true);
    let outbox = BridgeOutbox::shared(tmp.path()).unwrap();
    assert!(
        outbox
            .claim(
                "tg",
                &old_id,
                reiclaw_api::time::epoch_second(jiff::Timestamp::now())
            )
            .unwrap()
    );
    outbox.mark_sent("tg", &old_id).unwrap();
    assert!(outbox.ack("tg", &old_id).unwrap());
    let connection =
        rusqlite::Connection::open(tmp.path().join("sessions").join("bridge_outbox.db")).unwrap();
    connection.execute("DELETE FROM bridge_outbox", []).unwrap();
    for thread in [Some("thread-a"), Some("thread-b"), None] {
        assert_eq!(observe(&with_thread(&original, thread), &tmp).await, 0);
    }
    assert!(delegation_rows(&tmp).is_empty());
    // Evidence was lost only for this recipient/outcome, not all targets.
    let mut new_recipient = original;
    new_recipient
        .tachi
        .result_notification
        .as_mut()
        .unwrap()
        .recipient = "owner-new".into();
    assert_eq!(observe(&new_recipient, &tmp).await, 1);
}

#[tokio::test]
async fn legacy_receipt_read_failure_preserves_prior_enqueue_markers() {
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    for request in ["first-request", "legacy-request"] {
        seed_binding(&backend, &config, "butler", request, request, None);
    }
    let bindings = backend.list_dispatch_bindings_page(0, 10).unwrap();
    backend
        .mark_binding_notified(bindings[1].rowid, "completed\u{1f}tg\u{1f}owner")
        .unwrap();
    let outbox = BridgeOutbox::shared(tmp.path()).unwrap();
    let old_id = outbox
        .enqueue_source(
            "tg",
            "owner",
            Some("thread-a"),
            "legacy notice",
            DELEGATION,
            "butler\u{1f}legacy-request",
            "completed",
        )
        .unwrap();
    let connection =
        rusqlite::Connection::open(tmp.path().join("sessions").join("bridge_outbox.db")).unwrap();
    connection
        .execute(
            "UPDATE bridge_outbox SET thread_id = x'80' WHERE id = ?1",
            [&old_id],
        )
        .unwrap();
    let result = reconcile(
        &RwLock::new(config),
        tmp.path(),
        &tokio_util::sync::CancellationToken::new(),
        &mut Rotation::default(),
        &completed_fetch,
    )
    .await;
    assert!(
        result.is_err(),
        "a malformed receipt is not treated as missing"
    );
    assert_eq!(delegation_rows(&tmp).len(), 2);
    let first = backend
        .binding_notified_marker(bindings[0].rowid)
        .unwrap()
        .unwrap();
    assert!(already_notified(&first, "completed", "tg", "owner", None));
    assert_eq!(
        backend
            .binding_notified_marker(bindings[1].rowid)
            .unwrap()
            .as_deref(),
        Some("completed\u{1f}tg\u{1f}owner"),
        "failed recovery must not erase the legacy history"
    );
}

#[tokio::test]
async fn disabled_agent_and_uneigible_config_withhold_notifications() {
    let (tmp, mut config) = fixture_config();
    let shared = RwLock::new(config.clone());
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(
        &backend,
        &shared.read(),
        "butler",
        "req-00000001",
        "disp-1",
        None,
    );
    let stop = tokio_util::sync::CancellationToken::new();
    let mut rotation = Rotation::default();

    // Agent disabled, section still eligible: zero enqueues.
    config.agents.insert(
        "butler".into(),
        reiclaw_config::schema::AliasedAgentConfig {
            enabled: false,
            ..Default::default()
        },
    );
    let shared = RwLock::new(config.clone());
    assert_eq!(
        reconcile(&shared, tmp.path(), &stop, &mut rotation, &|a, d, r| {
            completed_fetch(a, d, r)
        })
        .await
        .unwrap(),
        0
    );

    // Agent re-enabled, section disabled: still zero, no error.
    config.agents.insert("butler".into(), Default::default());
    config.tachi.enabled = false;
    let shared = RwLock::new(config);
    assert_eq!(
        reconcile(&shared, tmp.path(), &stop, &mut rotation, &|a, d, r| {
            completed_fetch(a, d, r)
        })
        .await
        .unwrap(),
        0
    );
}

#[test]
fn permits_delivery_gates_on_owning_agent_and_section() {
    let (tmp, mut config) = fixture_config();
    let outbox = BridgeOutbox::shared(tmp.path()).unwrap();
    let row = |source_id: &str, bridge: &str, to: &str| reiclaw_infra::bridge_outbox::OutboxItem {
        seq: 1,
        id: "id".into(),
        bridge: bridge.into(),
        to: to.into(),
        thread_id: None,
        content: String::new(),
        source_kind: DELEGATION.into(),
        source_id: source_id.into(),
        event_id: "completed".into(),
        delivery_state: "accepted".into(),
        snoozed_until: None,
        expires_at: 0,
    };
    assert!(permits_delivery(
        &config,
        &outbox,
        &row("butler\u{1f}req-1", "tg", "owner")
    ));
    // Wrong owner scoping: an agent that does not exist.
    assert!(!permits_delivery(
        &config,
        &outbox,
        &row("ghost\u{1f}req-1", "tg", "owner")
    ));
    // A malformed or manually stored composite owner cannot borrow an
    // enabled prefix's authority. Request ids contain no separator.
    assert!(!permits_delivery(
        &config,
        &outbox,
        &row("butler\u{1f}ghost\u{1f}req-1", "tg", "owner")
    ));
    // Disabled owner withholds even though the request ran.
    config.agents.insert(
        "butler".into(),
        reiclaw_config::schema::AliasedAgentConfig {
            enabled: false,
            ..Default::default()
        },
    );
    assert!(!permits_delivery(
        &config,
        &outbox,
        &row("butler\u{1f}req-1", "tg", "owner")
    ));
    config.agents.insert("butler".into(), Default::default());
    // Section off withholds queued-unsent rows.
    config.tachi.enabled = false;
    assert!(!permits_delivery(
        &config,
        &outbox,
        &row("butler\u{1f}req-1", "tg", "owner")
    ));
    config.tachi.enabled = true;
    // Mismatched destination withholds.
    assert!(!permits_delivery(
        &config,
        &outbox,
        &row("butler\u{1f}req-1", "tg", "other")
    ));
}

#[test]
fn partial_input_required_is_attention_worthy() {
    let mut partial = status(RunState::InputRequired);
    partial.closure_kind = Some("partial".into());
    assert_eq!(terminal_outcome(&partial), Some("partial"));
    let blocked = status(RunState::InputRequired);
    assert_eq!(terminal_outcome(&blocked), None);
    assert_eq!(terminal_outcome(&status(RunState::Submitted)), None);
}

type MemoryReadHook = dyn Fn(&str) + Send + Sync;

struct RecordingMemory {
    episodes: parking_lot::Mutex<Vec<EpisodeRecord>>,
    recall_entries: parking_lot::Mutex<Vec<reiclaw_api::memory_traits::MemoryEntry>>,
    reads: parking_lot::Mutex<Vec<(&'static str, Option<String>)>>,
    read_hook: Option<Arc<MemoryReadHook>>,
    fail_commit: bool,
    commit_failures: AtomicUsize,
    commit_calls: AtomicUsize,
    kind: reiclaw_api::attribution::MemoryKind,
}

impl RecordingMemory {
    fn new(fail_commit: bool) -> Self {
        Self {
            episodes: parking_lot::Mutex::new(Vec::new()),
            recall_entries: parking_lot::Mutex::new(Vec::new()),
            reads: parking_lot::Mutex::new(Vec::new()),
            read_hook: None,
            fail_commit,
            commit_failures: AtomicUsize::new(0),
            commit_calls: AtomicUsize::new(0),
            kind: reiclaw_api::attribution::MemoryKind::InMemory,
        }
    }
}

impl reiclaw_api::attribution::Attributable for RecordingMemory {
    fn role(&self) -> reiclaw_api::attribution::Role {
        reiclaw_api::attribution::Role::Memory(self.kind)
    }
    fn alias(&self) -> &str {
        "recording_memory"
    }
}

#[async_trait::async_trait]
impl Memory for RecordingMemory {
    fn name(&self) -> &str {
        "recording"
    }
    async fn store(
        &self,
        _key: &str,
        _content: &str,
        _category: reiclaw_api::memory_traits::MemoryCategory,
        _session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    async fn recall(
        &self,
        _query: &str,
        _limit: usize,
        _session_id: Option<&str>,
        _since: Option<&str>,
        _until: Option<&str>,
    ) -> anyhow::Result<Vec<reiclaw_api::memory_traits::MemoryEntry>> {
        Ok(self.recall_entries.lock().clone())
    }
    async fn get(
        &self,
        _key: &str,
    ) -> anyhow::Result<Option<reiclaw_api::memory_traits::MemoryEntry>> {
        Ok(None)
    }
    async fn get_for_agent(
        &self,
        key: &str,
        agent_id: &str,
    ) -> anyhow::Result<Option<reiclaw_api::memory_traits::MemoryEntry>> {
        self.episodes
            .lock()
            .iter()
            .find(|ep| ep.episode_id == key && ep.agent_id == agent_id)
            .map(|ep| {
                serde_json::from_value(serde_json::json!({
                    "id": ep.episode_id, "key": ep.episode_id,
                    "content": serde_json::to_string(ep).unwrap(),
                    "category": "sleep_episode", "timestamp": ep.ended_at,
                    "session_id": ep.session_key, "agent_id": ep.agent_id,
                    "namespace": "sleep_episode"
                }))
                .map_err(Into::into)
            })
            .transpose()
    }
    async fn list(
        &self,
        _category: Option<&reiclaw_api::memory_traits::MemoryCategory>,
        _session_id: Option<&str>,
    ) -> anyhow::Result<Vec<reiclaw_api::memory_traits::MemoryEntry>> {
        Ok(Vec::new())
    }
    async fn forget(&self, _key: &str) -> anyhow::Result<bool> {
        Ok(false)
    }
    async fn forget_for_agent(&self, _key: &str, _agent_id: &str) -> anyhow::Result<bool> {
        Ok(false)
    }
    async fn count(&self) -> anyhow::Result<usize> {
        Ok(0)
    }
    async fn health_check(&self) -> bool {
        true
    }
    async fn store_with_agent(
        &self,
        _key: &str,
        _content: &str,
        _category: reiclaw_api::memory_traits::MemoryCategory,
        _session_id: Option<&str>,
        _namespace: Option<&str>,
        _importance: Option<f64>,
        _agent_id: Option<&str>,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    async fn recall_for_agents(
        &self,
        _allowed_agent_ids: &[&str],
        _query: &str,
        _limit: usize,
        session_id: Option<&str>,
        _since: Option<&str>,
        _until: Option<&str>,
    ) -> anyhow::Result<Vec<reiclaw_api::memory_traits::MemoryEntry>> {
        self.reads
            .lock()
            .push(("recall", session_id.map(str::to_owned)));
        if let Some(hook) = &self.read_hook {
            tokio::task::yield_now().await;
            hook("recall");
        }
        // Intentionally ignore the filter so resolver defense-in-depth is exercised.
        Ok(self.recall_entries.lock().clone())
    }
    async fn commit_episode(&self, episode: &EpisodeRecord) -> anyhow::Result<String> {
        self.commit_calls.fetch_add(1, Ordering::SeqCst);
        if self.fail_commit
            || self
                .commit_failures
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
        {
            anyhow::bail!("simulated episode commit failure");
        }
        episode.validate()?;
        self.episodes.lock().push(episode.clone());
        Ok(episode.episode_id.clone())
    }
    async fn read_episodes_in_window(
        &self,
        _agent_id: &str,
        _since: Option<&str>,
        _until: Option<&str>,
        session_id: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<EpisodeRecord>> {
        self.reads
            .lock()
            .push(("episode", session_id.map(str::to_owned)));
        if let Some(hook) = &self.read_hook {
            tokio::task::yield_now().await;
            hook("episode");
        }
        Ok(self.episodes.lock().iter().take(limit).cloned().collect())
    }
}

struct ScriptedModelProvider {
    reply: String,
    seen_prompts: parking_lot::Mutex<Vec<(Option<String>, String)>>,
    reply_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl ScriptedModelProvider {
    fn new(reply: impl Into<String>) -> Self {
        Self {
            reply: reply.into(),
            seen_prompts: parking_lot::Mutex::new(Vec::new()),
            reply_hook: None,
        }
    }
}

impl reiclaw_api::attribution::Attributable for ScriptedModelProvider {
    fn role(&self) -> reiclaw_api::attribution::Role {
        reiclaw_api::attribution::Role::Provider(reiclaw_api::attribution::ProviderKind::Model(
            reiclaw_api::attribution::ModelProviderKind::OpenAi,
        ))
    }
    fn alias(&self) -> &str {
        "scripted_provider"
    }
}

#[async_trait::async_trait]
impl ModelProvider for ScriptedModelProvider {
    async fn chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        _model: &str,
        _temperature: Option<f64>,
    ) -> anyhow::Result<String> {
        self.seen_prompts
            .lock()
            .push((system_prompt.map(str::to_string), message.to_string()));
        if let Some(hook) = &self.reply_hook {
            tokio::task::yield_now().await;
            hook();
        }
        Ok(self.reply.clone())
    }
    async fn chat_with_history(
        &self,
        _messages: &[reiclaw_api::model_provider::ChatMessage],
        _model: &str,
        _temperature: Option<f64>,
    ) -> anyhow::Result<String> {
        Ok(self.reply.clone())
    }
}

struct FixedResolver(Option<String>);

#[async_trait::async_trait]
impl ContinuationResolver for FixedResolver {
    async fn resolve(&self, _ctx: &ContinuationContext<'_>) -> anyhow::Result<Resolution> {
        Ok(self
            .0
            .clone()
            .map_or(Resolution::Declined, Resolution::Answer))
    }
}

/// Read through another connection so a sender observes committed state,
/// rather than the reservation writer's in-memory view or transaction.
fn persisted_continuation(data_dir: &Path, request: &str) -> (u8, Option<u64>, String) {
    rusqlite::Connection::open(data_dir.join("sessions/sessions.db"))
        .unwrap()
        .query_row(
            "SELECT proxy_continuations, last_proxy_revision, proxy_continuation_state
             FROM session_delegations WHERE request_id = ?1",
            [request],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

/// Exercise the existing observer with a fresh rotation and its normal DB
/// opens. A new canonical revision must not itself reconcile an unknown send.
async fn continuation_pass(
    config: &RwLock<Config>,
    data_dir: &Path,
    revision: u64,
    resolver: &dyn ContinuationResolver,
    send_continue: ContinueSender<'_>,
) -> anyhow::Result<usize> {
    let fetch_status = move |_a: &str, dispatch: &str, _r: &reiclaw_config::tachi::TachiConfig| {
        let dispatch_id = dispatch.to_string();
        async move {
            Ok(RunStatus {
                dispatch_id,
                state: RunState::InputRequired,
                revision: Some(revision),
                closure_kind: None,
                result_written: None,
                updated_at: None,
                read_projection: Some(serde_json::json!({"question": "Column naming convention?"})),
                native: Default::default(),
            })
        }
        .boxed()
    };
    let deps = SweepDeps {
        fetch_status: &fetch_status,
        fetch_result: None,
        send_continue: Some(send_continue),
        send_finish: None,
        continuation_resolver: Some(resolver),
        authorize_source: Some(&|_, _| true),
        memory: None,
    };
    reconcile_with_deps(
        config,
        data_dir,
        &tokio_util::sync::CancellationToken::new(),
        &mut Rotation::default(),
        &deps,
    )
    .await
}

#[test]
fn proxy_judgment_survives_destination_churn_without_displacing_notices() {
    let mut list = marker_push("", "proxy_declined:10");
    for i in 0..=MARKER_LIST_CAP {
        list = marker_push(
            &list,
            &marker_entry("input_required:10", "tg", &i.to_string(), None),
        );
    }
    assert!(marker_contains(&list, "proxy_declined:10"));
    assert!(already_notified(
        &list,
        "input_required:10",
        "tg",
        "1",
        None
    ));
    assert!(!already_notified(
        &list,
        "input_required:10",
        "tg",
        "0",
        None
    ));
    assert!(!marker_contains(
        &marker_push(&list, "proxy_declined:11"),
        "proxy_declined:10"
    ));
}

fn no_continue(
    _: &DispatchBindingRow,
    _: &reiclaw_config::tachi::TachiConfig,
    _: u64,
    _: &str,
) -> BoxFuture<'static, Result<ContinueReceipt, TachiStaffError>> {
    panic!("owner decision must not send a continuation")
}

#[tokio::test]
async fn input_notices_and_negative_judgments_survive_reopen_per_revision() {
    struct Decisions(AtomicUsize);
    #[async_trait::async_trait]
    impl ContinuationResolver for Decisions {
        async fn resolve(&self, ctx: &ContinuationContext<'_>) -> anyhow::Result<Resolution> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(match ctx.revision {
                10 => Resolution::Declined,
                11 => Resolution::Answer(" ".into()), // safety gate rejects empty answers
                _ => panic!("unexpected revision"),
            })
        }
    }
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(&backend, &config, "butler", "req", "disp", None);
    drop(backend);
    let shared = RwLock::new(config);
    let resolver = Decisions(AtomicUsize::new(0));
    let outbox = BridgeOutbox::shared(tmp.path()).unwrap();
    let conn = rusqlite::Connection::open(tmp.path().join("sessions/bridge_outbox.db")).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER fail_enqueue BEFORE INSERT ON bridge_outbox
        BEGIN SELECT RAISE(ABORT, 'injected enqueue failure'); END;",
    )
    .unwrap();
    assert!(
        continuation_pass(&shared, tmp.path(), 10, &resolver, &no_continue)
            .await
            .is_err()
    );
    conn.execute_batch("DROP TRIGGER fail_enqueue").unwrap();
    for (rev, expected) in [(10, 1), (10, 0), (11, 1), (11, 0)] {
        assert_eq!(
            continuation_pass(&shared, tmp.path(), rev, &resolver, &no_continue)
                .await
                .unwrap(),
            expected
        );
    }
    let rows = outbox.pending("tg", 0, 100).unwrap();
    assert_eq!(rows.len(), 2);
    for (row, rev) in rows.iter().zip([10, 11]) {
        assert_eq!(
            row.event_id,
            destination_event_id(&format!("input_required:{rev}"), None)
        );
        assert!(permits_delivery(&shared.read(), &outbox, row));
        assert!(!row.content.contains("Column naming"));
    }
    conn.execute("DELETE FROM bridge_outbox", []).unwrap();
    for (thread, expected) in [(None, 0), (Some("b"), 1), (None, 0)] {
        shared
            .write()
            .tachi
            .result_notification
            .as_mut()
            .unwrap()
            .thread_id = thread.map(str::to_string);
        assert_eq!(
            continuation_pass(&shared, tmp.path(), 11, &resolver, &no_continue)
                .await
                .unwrap(),
            expected
        );
    }
    let rows = outbox.pending("tg", 0, 100).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].thread_id.as_deref(), Some("b"));
    assert!(!permits_delivery(&shared.read(), &outbox, &rows[0]));
    assert_eq!(resolver.0.load(Ordering::SeqCst), 2);
    assert_eq!(
        persisted_continuation(tmp.path(), "req"),
        (0, None, "idle".into())
    );
}

#[tokio::test]
async fn transient_or_deferred_resolution_does_not_freeze_a_revision() {
    struct Retry(AtomicUsize);
    #[async_trait::async_trait]
    impl ContinuationResolver for Retry {
        async fn resolve(&self, _: &ContinuationContext<'_>) -> anyhow::Result<Resolution> {
            match self.0.fetch_add(1, Ordering::SeqCst) {
                0 => anyhow::bail!("temporary provider failure"),
                1 => Ok(Resolution::Deferred),
                2 => Ok(Resolution::Declined),
                _ => panic!("repeated a completed judgment"),
            }
        }
    }
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(&backend, &config, "butler", "req", "disp", None);
    let shared = RwLock::new(config);
    let resolver = Retry(AtomicUsize::new(0));
    for expected in [1, 0, 0, 0] {
        assert_eq!(
            continuation_pass(&shared, tmp.path(), 10, &resolver, &no_continue)
                .await
                .unwrap(),
            expected
        );
    }
    assert_eq!(resolver.0.load(Ordering::SeqCst), 3);
    assert_eq!(delegation_rows(&tmp).len(), 1);
}

fn seed_legacy_input(
    tmp: &tempfile::TempDir,
    backend: &SqliteSessionBackend,
    rowid: i64,
    marker_only: bool,
) {
    if marker_only {
        backend
            .mark_binding_notified(rowid, &marker_entry("input_required", "tg", "owner", None))
            .unwrap();
    } else {
        BridgeOutbox::shared(tmp.path())
            .unwrap()
            .enqueue_source(
                "tg",
                "owner",
                None,
                "old",
                DELEGATION,
                &source_identity("butler", "req"),
                &destination_event_id("input_required", None),
            )
            .unwrap();
    }
}

#[tokio::test]
async fn legacy_input_is_attributed_before_auto_continue_and_never_hides_next_auth() {
    for (marker_only, retarget_and_fail) in [(true, false), (false, false), (false, true)] {
        let (tmp, config) = fixture_config();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        seed_binding(&backend, &config, "butler", "req", "disp", None);
        let rowid = backend.list_dispatch_bindings_page(0, 1).unwrap()[0].rowid;
        seed_legacy_input(&tmp, &backend, rowid, marker_only);
        let shared = RwLock::new(config);
        // The old destination B has no thread. Start in thread A, then return
        // to B during submission while its audit enqueue is unavailable.
        let audit_failure = retarget_and_fail.then(|| {
            shared
                .write()
                .tachi
                .result_notification
                .as_mut()
                .unwrap()
                .thread_id = Some("a".into());
            let conn =
                rusqlite::Connection::open(tmp.path().join("sessions/bridge_outbox.db")).unwrap();
            conn.execute_batch(
                "CREATE TRIGGER fail_audit BEFORE INSERT ON bridge_outbox
                WHEN NEW.event_id LIKE 'proxy_continued:%'
                BEGIN SELECT RAISE(ABORT, 'injected audit failure'); END;",
            )
            .unwrap();
            conn
        });
        let calls = AtomicUsize::new(0);
        let send = |row: &DispatchBindingRow,
                    _: &reiclaw_config::tachi::TachiConfig,
                    revision: u64,
                    _: &str| {
            assert_eq!(revision, 10);
            if retarget_and_fail {
                shared
                    .write()
                    .tachi
                    .result_notification
                    .as_mut()
                    .unwrap()
                    .thread_id = None;
            } else {
                let list = backend.binding_notified_marker(row.rowid).unwrap().unwrap();
                assert!(already_notified(
                    &list,
                    "legacy_uncertain:input_required:10",
                    "tg",
                    "owner",
                    None
                ));
            }
            calls.fetch_add(1, Ordering::SeqCst);
            async {
                Ok(ContinueReceipt {
                    dispatch_id: "disp".into(),
                    state: RunState::Working,
                    status_revision: Some(11),
                })
            }
            .boxed()
        };
        let resolver = FixedResolver(Some("Use WAL mode.".into()));
        let result = continuation_pass(&shared, tmp.path(), 10, &resolver, &send).await;
        if let Some(conn) = audit_failure {
            assert!(format!("{:#}", result.unwrap_err()).contains("injected audit failure"));
            conn.execute_batch("DROP TRIGGER fail_audit").unwrap();
            let list = backend.binding_notified_marker(rowid).unwrap().unwrap();
            assert!(already_notified(
                &list,
                "legacy_uncertain:input_required:10",
                "tg",
                "owner",
                None
            ));
        } else {
            assert_eq!(result.unwrap(), 1);
        }
        let fetch = |_: &str, _: &str, _: &reiclaw_config::tachi::TachiConfig| {
            async {
                let mut status = source_question("disp");
                status.revision = Some(11);
                status.read_projection = Some(serde_json::json!({"auth_required":true}));
                Ok(status)
            }
            .boxed()
        };
        let deps = SweepDeps {
            fetch_status: &fetch,
            fetch_result: None,
            send_continue: Some(&send),
            send_finish: None,
            continuation_resolver: Some(&resolver),
            authorize_source: Some(&|_, _| true),
            memory: None,
        };
        for expected in [1, 0] {
            assert_eq!(
                reconcile_with_deps(
                    &shared,
                    tmp.path(),
                    &tokio_util::sync::CancellationToken::new(),
                    &mut Rotation::default(),
                    &deps
                )
                .await
                .unwrap(),
                expected
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let rows = BridgeOutbox::shared(tmp.path())
            .unwrap()
            .pending("tg", 0, 100)
            .unwrap();
        assert_eq!(
            rows.len(),
            if marker_only || retarget_and_fail {
                2
            } else {
                3
            }
        );
        let auth = rows.last().unwrap();
        assert_eq!(auth.thread_id, None);
        assert_eq!(
            auth.event_id,
            destination_event_id("input_required:11", None)
        );
        assert!(auth.content.contains("AUTH_REQUIRED"));
    }
}

#[tokio::test]
async fn legacy_input_marker_or_outbox_quarantines_only_one_revision() {
    for marker_only in [true, false] {
        let (tmp, config) = fixture_config();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        seed_binding(&backend, &config, "butler", "req", "disp", None);
        let rowid = backend.list_dispatch_bindings_page(0, 1).unwrap()[0].rowid;
        seed_legacy_input(&tmp, &backend, rowid, marker_only);
        // Audit markers were already written by older binaries.
        let old = backend
            .binding_notified_marker(rowid)
            .unwrap()
            .unwrap_or_default();
        backend
            .mark_binding_notified(
                rowid,
                &marker_push(
                    &old,
                    &marker_entry("proxy_continued:9", "tg", "owner", None),
                ),
            )
            .unwrap();
        let shared = RwLock::new(config);
        for (rev, expected) in [(10, 0), (10, 0), (11, 1), (11, 0)] {
            assert_eq!(
                continuation_pass(&shared, tmp.path(), rev, &FixedResolver(None), &no_continue)
                    .await
                    .unwrap(),
                expected
            );
        }
        let list = backend.binding_notified_marker(rowid).unwrap().unwrap();
        assert!(already_notified(
            &list,
            "legacy_uncertain:input_required:10",
            "tg",
            "owner",
            None
        ));
        assert!(!already_notified(
            &list,
            "input_required:10",
            "tg",
            "owner",
            None
        ));
        let rows = delegation_rows(&tmp);
        assert_eq!(rows.len(), if marker_only { 1 } else { 2 });
        assert_eq!(
            rows.last().unwrap()["event_id"],
            destination_event_id("input_required:11", None)
        );
    }
}

fn mute_task(outbox: &BridgeOutbox, item: &reiclaw_infra::bridge_outbox::OutboxItem) {
    let (source, id) = (&item.source_id, &item.id);
    assert!(
        outbox
            .owner_action(
                "tg", "owner", DELEGATION, source, id, "mute", None, "operator"
            )
            .unwrap()
    );
}

#[tokio::test]
async fn only_structured_authorization_can_promote_a_muted_partial_notice() {
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(&backend, &config, "butler", "req", "d", None);
    let shared = RwLock::new(config);
    let stop = tokio_util::sync::CancellationToken::new();
    let outbox = BridgeOutbox::shared(tmp.path()).unwrap();
    for (auth, revision, outcome) in [(false, 2, "partial"), (true, 3, "input_required:3")] {
        let mut partial = status(RunState::InputRequired);
        partial.closure_kind = Some("partial".into());
        partial.revision = Some(revision);
        partial.read_projection = Some(serde_json::json!({
            "question": "How should we display AUTH_REQUIRED?", "auth_required": auth
        }));
        // The conservative automatic continuation gate still refuses both.
        assert!(matches!(
            ProxyContinuationGate::with_prior_count("d", 0).evaluate(&partial),
            Err(ProxyContinuationError::AuthRequired)
        ));
        let fetch = |_: &str, _: &str, _: &reiclaw_config::tachi::TachiConfig| {
            futures_util::future::ready(Ok(partial.clone())).boxed()
        };
        assert_eq!(
            reconcile(&shared, tmp.path(), &stop, &mut Rotation::default(), &fetch)
                .await
                .unwrap(),
            1
        );
        let item = outbox.pending("tg", 0, 4).unwrap().pop().unwrap();
        assert_eq!(item.event_id, destination_event_id(outcome, None));
        if !auth {
            mute_task(&outbox, &item);
        }
        let now = reiclaw_api::time::epoch_second(jiff::Timestamp::now());
        assert_eq!(outbox.claim("tg", &item.id, now).unwrap(), auth);
    }
}

#[tokio::test]
async fn input_required_auth_required_hard_escalates_once_without_calling_resolver() {
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(&backend, &config, "butler", "req-auth", "disp-auth", None);
    let shared = RwLock::new(config);
    let stop = tokio_util::sync::CancellationToken::new();
    let mut rotation = Rotation::default();

    let resolver_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    struct PanicIfCalled(Arc<std::sync::atomic::AtomicBool>);
    #[async_trait::async_trait]
    impl ContinuationResolver for PanicIfCalled {
        async fn resolve(&self, _ctx: &ContinuationContext<'_>) -> anyhow::Result<Resolution> {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(Resolution::Answer("should not run".into()))
        }
    }
    let resolver = PanicIfCalled(Arc::clone(&resolver_called));

    let auth_revision = std::sync::atomic::AtomicU64::new(1);
    let fetch_status = |_a: &str, _d: &str, _r: &reiclaw_config::tachi::TachiConfig| {
        let revision = auth_revision.load(Ordering::SeqCst);
        async move {
            Ok(RunStatus {
                dispatch_id: "disp-auth".into(),
                state: RunState::InputRequired,
                revision: Some(revision),
                closure_kind: None,
                result_written: None,
                updated_at: None,
                read_projection: Some(
                    serde_json::json!({"auth_required": true, "question": "Approve OAuth?"}),
                ),
                native: Default::default(),
            })
        }
        .boxed()
    };
    let send_continue = |_d: &DispatchBindingRow,
                         _r: &reiclaw_config::tachi::TachiConfig,
                         _rev: u64,
                         _ans: &str| {
        async { panic!("AUTH_REQUIRED must never invoke continue_run") }.boxed()
    };
    let deps = SweepDeps {
        fetch_status: &fetch_status,
        fetch_result: None,
        send_continue: Some(&send_continue),
        send_finish: None,
        continuation_resolver: Some(&resolver),
        authorize_source: Some(&|_, _| true),
        memory: None,
    };

    assert_eq!(
        reconcile_with_deps(&shared, tmp.path(), &stop, &mut rotation, &deps)
            .await
            .unwrap(),
        1
    );
    assert!(!resolver_called.load(std::sync::atomic::Ordering::SeqCst));
    let rows = delegation_rows(&tmp);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["event_id"], "input_required:1\u{1f}thread\u{1f}-");
    let pending = BridgeOutbox::shared(tmp.path())
        .unwrap()
        .pending("tg", 0, 100)
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].content.contains("AUTH_REQUIRED"));

    // Second pass stays deduplicated.
    assert_eq!(
        reconcile_with_deps(&shared, tmp.path(), &stop, &mut rotation, &deps)
            .await
            .unwrap(),
        0
    );
    assert_eq!(delegation_rows(&tmp).len(), 1);
    auth_revision.store(2, Ordering::SeqCst);
    assert_eq!(
        reconcile_with_deps(&shared, tmp.path(), &stop, &mut rotation, &deps)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        delegation_rows(&tmp)[1]["event_id"],
        destination_event_id("input_required:2", None)
    );
    assert!(!resolver_called.load(Ordering::SeqCst));
}

#[tokio::test]
async fn grounded_proxy_continuation_tracks_three_rounds_prevents_same_revision_replay_and_escalates_on_cap()
 {
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(&backend, &config, "butler", "req-loop", "disp-loop", None);
    let shared = RwLock::new(config);
    let stop = tokio_util::sync::CancellationToken::new();
    let mut rotation = Rotation::default();

    let current_rev = Arc::new(std::sync::atomic::AtomicU64::new(10));
    let continue_calls = Arc::new(parking_lot::Mutex::new(Vec::<(u64, String)>::new()));
    let resolver = FixedResolver(Some("Keep snake_case SQLite column names.".into()));

    let rev_for_status = Arc::clone(&current_rev);
    let fetch_status = move |_a: &str, _d: &str, _r: &reiclaw_config::tachi::TachiConfig| {
        let rev = rev_for_status.load(std::sync::atomic::Ordering::SeqCst);
        async move {
            Ok(RunStatus {
                dispatch_id: "disp-loop".into(),
                state: RunState::InputRequired,
                revision: Some(rev),
                closure_kind: None,
                result_written: None,
                updated_at: None,
                read_projection: Some(serde_json::json!({"question": "Column naming convention?"})),
                native: Default::default(),
            })
        }
        .boxed()
    };
    let calls_ref = Arc::clone(&continue_calls);
    let rev_for_continue = Arc::clone(&current_rev);
    let data_dir_for_send = tmp.path().to_path_buf();
    let send_continue = move |_d: &DispatchBindingRow,
                              _r: &reiclaw_config::tachi::TachiConfig,
                              expected_rev: u64,
                              answer: &str| {
        let (count, revision, state) = persisted_continuation(&data_dir_for_send, "req-loop");
        assert_eq!(u64::from(count), expected_rev - 9);
        assert_eq!(revision, Some(expected_rev));
        assert!(
            state.starts_with("reserved:"),
            "send requires a durable reservation"
        );
        calls_ref.lock().push((expected_rev, answer.to_string()));
        let next_rev = expected_rev + 1;
        rev_for_continue.store(next_rev, std::sync::atomic::Ordering::SeqCst);
        async move {
            Ok(ContinueReceipt {
                dispatch_id: "disp-loop".into(),
                state: RunState::Working,
                status_revision: Some(next_rev),
            })
        }
        .boxed()
    };
    let deps = SweepDeps {
        fetch_status: &fetch_status,
        fetch_result: None,
        send_continue: Some(&send_continue),
        send_finish: None,
        continuation_resolver: Some(&resolver),
        authorize_source: Some(&|_, _| true),
        memory: None,
    };

    // Rounds 1, 2, 3 succeed and enqueue transparent audit notes.
    for expected_round in 1..=3u8 {
        assert_eq!(
            reconcile_with_deps(&shared, tmp.path(), &stop, &mut rotation, &deps)
                .await
                .unwrap(),
            1
        );
        let row = backend
            .list_dispatch_bindings_page(0, 10)
            .unwrap()
            .remove(0);
        assert_eq!(row.proxy_continuations, expected_round);
        assert_eq!(row.last_proxy_revision, Some(9 + u64::from(expected_round)));
    }
    assert_eq!(continue_calls.lock().len(), 3);

    // A mute on a routine update must not hide a later decision for the
    // same task. Exercise the producer's real event identities.
    let outbox = BridgeOutbox::shared(tmp.path()).unwrap();
    let routine = outbox.pending("tg", 0, 1).unwrap().remove(0);
    assert_eq!(
        routine.event_id,
        destination_event_id("proxy_continued:10", None)
    );
    mute_task(&outbox, &routine);

    // Round 4 hits the cap -> escalates once via input_required without silencing.
    assert_eq!(
        reconcile_with_deps(&shared, tmp.path(), &stop, &mut rotation, &deps)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        continue_calls.lock().len(),
        3,
        "cap blocks 4th continue_run"
    );
    let rows = delegation_rows(&tmp);
    assert_eq!(rows.len(), 4, "3 audit notes + 1 input_required escalation");
    assert_eq!(rows[3]["event_id"], "input_required:13\u{1f}thread\u{1f}-");
    let decision = outbox.pending("tg", 0, 4).unwrap().remove(3);
    assert_eq!(decision.source_id, routine.source_id);
    let now = reiclaw_api::time::epoch_second(jiff::Timestamp::now());
    assert!(!outbox.claim("tg", &routine.id, now).unwrap());
    assert!(
        outbox.claim("tg", &decision.id, now).unwrap(),
        "a routine update mute must not silence the owner's decision"
    );
    assert!(!outbox.claim("tg", &decision.id, now).unwrap());
    assert!(!outbox.claim("tg", &routine.id, now).unwrap());

    // A new local request binding cannot reset the dispatch's spent budget.
    seed_binding(
        &backend,
        &shared.read(),
        "butler",
        "req-loop-alias",
        "disp-loop",
        None,
    );
    reconcile_with_deps(&shared, tmp.path(), &stop, &mut rotation, &deps)
        .await
        .unwrap();
    assert_eq!(
        continue_calls.lock().len(),
        3,
        "request IDs do not own the cap"
    );

    // Same-revision idempotency check: if revision is still at a previously
    // answered revision, a new dispatch with count=1 and last_proxy_revision=Some(20)
    // must NOT call continue_run again for rev=20.
    seed_binding(
        &backend,
        &shared.read(),
        "butler",
        "req-same-rev",
        "disp-same-rev",
        None,
    );
    let same_row = backend
        .list_dispatch_bindings_page(0, 10)
        .unwrap()
        .into_iter()
        .find(|r| r.request_id == "req-same-rev")
        .unwrap();
    let ProxyContinuationAdmission::Reserved(reservation) = backend
        .reserve_proxy_continuation(&same_row, 20, MAX_PROXY_CONTINUATIONS_PER_DISPATCH)
        .unwrap()
    else {
        panic!("fresh dispatch must admit its first continuation");
    };
    assert!(backend.settle_proxy_continuation(&reservation).unwrap());
    let fetch_same = |_a: &str, d: &str, _r: &reiclaw_config::tachi::TachiConfig| {
        let d = d.to_string();
        async move {
            if d == "disp-same-rev" {
                Ok(RunStatus {
                    dispatch_id: d,
                    state: RunState::InputRequired,
                    revision: Some(20),
                    closure_kind: None,
                    result_written: None,
                    updated_at: None,
                    read_projection: Some(serde_json::json!({"prompt": "Confirm?"})),
                    native: Default::default(),
                })
            } else {
                Err(anyhow::Error::msg("skip"))
            }
        }
        .boxed()
    };
    let same_deps = SweepDeps {
        fetch_status: &fetch_same,
        fetch_result: None,
        send_continue: Some(&send_continue),
        send_finish: None,
        continuation_resolver: Some(&resolver),
        authorize_source: Some(&|_, _| true),
        memory: None,
    };
    assert_eq!(
        reconcile_with_deps(&shared, tmp.path(), &stop, &mut rotation, &same_deps)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        continue_calls.lock().len(),
        3,
        "same revision was not re-answered"
    );
}

#[tokio::test]
async fn continuation_reservation_write_failure_prevents_transmission() {
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(
        &backend,
        &config,
        "butler",
        "req-write-failure",
        "disp-write-failure",
        None,
    );
    let shared = RwLock::new(config);
    let connection = rusqlite::Connection::open(tmp.path().join("sessions/sessions.db")).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER reject_proxy_reservation BEFORE UPDATE OF proxy_continuation_state
         ON session_delegations WHEN NEW.proxy_continuation_state LIKE 'reserved:%'
         BEGIN SELECT RAISE(ABORT, 'injected reservation failure'); END;",
        )
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let send_calls = Arc::clone(&calls);
    let send_continue = move |dispatch: &DispatchBindingRow,
                              _r: &reiclaw_config::tachi::TachiConfig,
                              revision: u64,
                              _answer: &str| {
        send_calls.fetch_add(1, Ordering::SeqCst);
        let dispatch_id = dispatch.dispatch_id.clone();
        async move {
            Ok(ContinueReceipt {
                dispatch_id,
                state: RunState::Working,
                status_revision: Some(revision + 1),
            })
        }
        .boxed()
    };
    let resolver = FixedResolver(Some("Use snake_case.".into()));
    assert!(
        continuation_pass(&shared, tmp.path(), 10, &resolver, &send_continue)
            .await
            .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        persisted_continuation(tmp.path(), "req-write-failure"),
        (0, None, "idle".into())
    );

    connection
        .execute("DROP TRIGGER reject_proxy_reservation", [])
        .unwrap();
    continuation_pass(&shared, tmp.path(), 10, &resolver, &send_continue)
        .await
        .unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "failed reservation did not spend an attempt"
    );
}

#[tokio::test]
async fn concurrent_sweeps_with_the_same_page_transmit_one_continuation() {
    struct BarrierResolver(Arc<tokio::sync::Barrier>);
    #[async_trait::async_trait]
    impl ContinuationResolver for BarrierResolver {
        async fn resolve(&self, _ctx: &ContinuationContext<'_>) -> anyhow::Result<Resolution> {
            self.0.wait().await;
            Ok(Resolution::Answer("Use snake_case.".into()))
        }
    }
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(&backend, &config, "butler", "req-race", "disp-race", None);
    let shared = RwLock::new(config);
    let resolver = BarrierResolver(Arc::new(tokio::sync::Barrier::new(2)));
    let calls = Arc::new(AtomicUsize::new(0));
    let send_calls = Arc::clone(&calls);
    let data_dir = tmp.path().to_path_buf();
    let send_continue = move |dispatch: &DispatchBindingRow,
                              _r: &reiclaw_config::tachi::TachiConfig,
                              revision: u64,
                              _answer: &str| {
        let (count, reserved_revision, state) = persisted_continuation(&data_dir, "req-race");
        assert_eq!((count, reserved_revision), (1, Some(revision)));
        assert!(state.starts_with("reserved:"));
        send_calls.fetch_add(1, Ordering::SeqCst);
        let dispatch_id = dispatch.dispatch_id.clone();
        async move {
            Ok(ContinueReceipt {
                dispatch_id,
                state: RunState::Working,
                status_revision: Some(revision + 1),
            })
        }
        .boxed()
    };
    let (first, second) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(
            continuation_pass(&shared, tmp.path(), 10, &resolver, &send_continue),
            continuation_pass(&shared, tmp.path(), 10, &resolver, &send_continue),
        )
    })
    .await
    .expect("both observers reached the same resolver boundary");
    first.unwrap();
    second.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let (count, revision, state) = persisted_continuation(tmp.path(), "req-race");
    assert_eq!((count, revision), (1, Some(10)));
    assert!(state.starts_with("settled:"));
}

#[tokio::test]
async fn unresolved_continuations_block_new_revisions_and_request_ids() {
    for (case, response) in [
        (
            "unknown",
            Err(TachiStaffError::SubmissionUnknown("receipt dropped".into())),
        ),
        (
            "protocol",
            Err(TachiStaffError::Protocol("unreadable receipt".into())),
        ),
        (
            "refused",
            Err(TachiStaffError::Refused("unverified remote refusal".into())),
        ),
        (
            "stale",
            Err(TachiStaffError::StaleRevision {
                expected: 10,
                observed: Some(11),
            }),
        ),
        (
            "wrong dispatch",
            Ok(ContinueReceipt {
                dispatch_id: "another-dispatch".into(),
                state: RunState::Working,
                status_revision: Some(11),
            }),
        ),
        (
            "non-advancing revision",
            Ok(ContinueReceipt {
                dispatch_id: "disp-unknown".into(),
                state: RunState::Working,
                status_revision: Some(10),
            }),
        ),
    ] {
        let (tmp, config) = fixture_config();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        seed_binding(
            &backend,
            &config,
            "butler",
            "req-unknown",
            "disp-unknown",
            None,
        );
        let shared = RwLock::new(config);
        let calls = Arc::new(AtomicUsize::new(0));
        let send_calls = Arc::clone(&calls);
        let send_continue = move |_d: &DispatchBindingRow,
                                  _r: &reiclaw_config::tachi::TachiConfig,
                                  _revision: u64,
                                  _answer: &str| {
            send_calls.fetch_add(1, Ordering::SeqCst);
            let response = response.clone();
            async move { response }.boxed()
        };
        let resolver = FixedResolver(Some("Use snake_case.".into()));
        continuation_pass(&shared, tmp.path(), 10, &resolver, &send_continue)
            .await
            .unwrap();
        let (count, revision, state) = persisted_continuation(tmp.path(), "req-unknown");
        assert_eq!((count, revision), (1, Some(10)), "{case}");
        assert!(state.starts_with("unknown:"), "{case}: {state}");
        seed_binding(
            &backend,
            &shared.read(),
            "butler",
            "req-new-id",
            "disp-unknown",
            None,
        );
        drop(backend);
        let reopened = SqliteSessionBackend::new(tmp.path()).unwrap();
        assert_eq!(
            reopened.list_dispatch_bindings_page(0, 10).unwrap().len(),
            2
        );
        continuation_pass(&shared, tmp.path(), 11, &resolver, &send_continue)
            .await
            .unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "{case}: new revision/request cannot replay an uncertain send"
        );
        assert_eq!(
            persisted_continuation(tmp.path(), "req-unknown"),
            (count, revision, state)
        );
    }
}

#[tokio::test]
async fn aborted_sender_leaves_a_durable_reservation_that_restart_cannot_replay() {
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(
        &backend,
        &config,
        "butler",
        "req-aborted",
        "disp-aborted",
        None,
    );
    let shared = Arc::new(RwLock::new(config));
    let calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(tokio::sync::Notify::new());
    let task = {
        let config = Arc::clone(&shared);
        let data_dir = tmp.path().to_path_buf();
        let calls = Arc::clone(&calls);
        let entered = Arc::clone(&entered);
        ::reiclaw_log::spawn!(async move {
            let resolver = FixedResolver(Some("Use snake_case.".into()));
            let send_continue = move |_d: &DispatchBindingRow,
                                      _r: &reiclaw_config::tachi::TachiConfig,
                                      _revision: u64,
                                      _answer: &str| {
                calls.fetch_add(1, Ordering::SeqCst);
                let entered = Arc::clone(&entered);
                async move {
                    entered.notify_one();
                    std::future::pending::<Result<ContinueReceipt, TachiStaffError>>().await
                }
                .boxed()
            };
            continuation_pass(&config, &data_dir, 10, &resolver, &send_continue).await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("sender was polled after reservation");
    let (count, revision, state) = persisted_continuation(tmp.path(), "req-aborted");
    assert_eq!((count, revision), (1, Some(10)));
    assert!(state.starts_with("reserved:"));
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    drop(backend);

    let send_calls = Arc::clone(&calls);
    let send_continue = move |dispatch: &DispatchBindingRow,
                              _r: &reiclaw_config::tachi::TachiConfig,
                              revision: u64,
                              _answer: &str| {
        send_calls.fetch_add(1, Ordering::SeqCst);
        let dispatch_id = dispatch.dispatch_id.clone();
        async move {
            Ok(ContinueReceipt {
                dispatch_id,
                state: RunState::Working,
                status_revision: Some(revision + 1),
            })
        }
        .boxed()
    };
    continuation_pass(
        &shared,
        tmp.path(),
        11,
        &FixedResolver(Some("Use snake_case.".into())),
        &send_continue,
    )
    .await
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        persisted_continuation(tmp.path(), "req-aborted"),
        (count, revision, state)
    );
}

#[tokio::test]
async fn continuation_receipt_write_failure_keeps_the_attempt_unresolved() {
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(
        &backend,
        &config,
        "butler",
        "req-receipt-failure",
        "disp-receipt-failure",
        None,
    );
    let shared = RwLock::new(config);
    let data_dir = tmp.path().to_path_buf();
    let calls = Arc::new(AtomicUsize::new(0));
    let send_calls = Arc::clone(&calls);
    let send_continue = move |dispatch: &DispatchBindingRow,
                              _r: &reiclaw_config::tachi::TachiConfig,
                              revision: u64,
                              _answer: &str| {
        let (count, reserved_revision, state) =
            persisted_continuation(&data_dir, "req-receipt-failure");
        assert_eq!((count, reserved_revision), (1, Some(revision)));
        assert!(state.starts_with("reserved:"));
        send_calls.fetch_add(1, Ordering::SeqCst);
        rusqlite::Connection::open(data_dir.join("sessions/sessions.db"))
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER reject_proxy_receipt BEFORE UPDATE OF proxy_continuation_state
             ON session_delegations WHEN NEW.proxy_continuation_state LIKE 'settled:%'
             BEGIN SELECT RAISE(ABORT, 'injected receipt failure'); END;",
            )
            .unwrap();
        let dispatch_id = dispatch.dispatch_id.clone();
        async move {
            Ok(ContinueReceipt {
                dispatch_id,
                state: RunState::Working,
                status_revision: Some(revision + 1),
            })
        }
        .boxed()
    };
    let resolver = FixedResolver(Some("Use snake_case.".into()));
    assert!(
        continuation_pass(&shared, tmp.path(), 10, &resolver, &send_continue)
            .await
            .is_err()
    );
    let (count, revision, state) = persisted_continuation(tmp.path(), "req-receipt-failure");
    assert_eq!((count, revision), (1, Some(10)));
    assert!(state.starts_with("reserved:"));
    rusqlite::Connection::open(tmp.path().join("sessions/sessions.db"))
        .unwrap()
        .execute("DROP TRIGGER reject_proxy_receipt", [])
        .unwrap();
    drop(backend);
    continuation_pass(&shared, tmp.path(), 11, &resolver, &send_continue)
        .await
        .unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "missing local receipt is not evidence of no transmission"
    );
    assert_eq!(
        persisted_continuation(tmp.path(), "req-receipt-failure"),
        (count, revision, state)
    );
}

#[tokio::test]
async fn known_unsent_release_refunds_only_its_attempt_and_preserves_the_revision_fence() {
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(
        &backend,
        &config,
        "butler",
        "req-unsent",
        "disp-unsent",
        None,
    );
    let shared = RwLock::new(config);
    let calls = Arc::new(AtomicUsize::new(0));
    let unavailable = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let send_calls = Arc::clone(&calls);
    let unavailable_for_send = Arc::clone(&unavailable);
    let send_continue = move |dispatch: &DispatchBindingRow,
                              _r: &reiclaw_config::tachi::TachiConfig,
                              revision: u64,
                              _answer: &str| {
        send_calls.fetch_add(1, Ordering::SeqCst);
        let not_sent = unavailable_for_send.load(Ordering::SeqCst);
        let dispatch_id = dispatch.dispatch_id.clone();
        async move {
            if not_sent {
                Err(TachiStaffError::Unavailable(
                    "disabled before transport".into(),
                ))
            } else {
                Ok(ContinueReceipt {
                    dispatch_id,
                    state: RunState::Working,
                    status_revision: Some(revision + 1),
                })
            }
        }
        .boxed()
    };
    let resolver = FixedResolver(Some("Use snake_case.".into()));
    continuation_pass(&shared, tmp.path(), 10, &resolver, &send_continue)
        .await
        .unwrap();
    unavailable.store(true, Ordering::SeqCst);
    continuation_pass(&shared, tmp.path(), 11, &resolver, &send_continue)
        .await
        .unwrap();
    let (count, revision, state) = persisted_continuation(tmp.path(), "req-unsent");
    assert_eq!(
        (count, revision),
        (1, Some(11)),
        "the accepted revision 10 still consumes an attempt"
    );
    assert!(state.starts_with("unsent:"));
    unavailable.store(false, Ordering::SeqCst);
    continuation_pass(&shared, tmp.path(), 10, &resolver, &send_continue)
        .await
        .unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "refund cannot reopen an older accepted revision"
    );
    continuation_pass(&shared, tmp.path(), 11, &resolver, &send_continue)
        .await
        .unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "only the known-unsent revision is retryable"
    );
    let (count, revision, state) = persisted_continuation(tmp.path(), "req-unsent");
    assert_eq!((count, revision), (2, Some(11)));
    assert!(state.starts_with("settled:"));
}

#[tokio::test]
async fn revocation_during_resolution_prevents_sending_or_spending_an_attempt() {
    #[derive(Clone, Copy, Debug)]
    enum Revocation {
        Route,
        Agent,
        DataRoot,
        FrozenTool,
    }
    struct RevokingResolver {
        config: Arc<RwLock<Config>>,
        change: Revocation,
        estop_path: std::path::PathBuf,
    }
    #[async_trait::async_trait]
    impl ContinuationResolver for RevokingResolver {
        async fn resolve(&self, _ctx: &ContinuationContext<'_>) -> anyhow::Result<Resolution> {
            tokio::task::yield_now().await;
            match self.change {
                Revocation::Route => {
                    self.config.write().tachi.endpoint = "http://127.0.0.1:48792/mcp".into();
                }
                Revocation::Agent => {
                    self.config
                        .write()
                        .agents
                        .get_mut("butler")
                        .unwrap()
                        .enabled = false;
                }
                Revocation::DataRoot => {
                    let next_root = self.config.read().data_dir.join("changed-root");
                    self.config.write().data_dir = next_root;
                }
                Revocation::FrozenTool => {
                    let state = reiclaw_policy::estop::EstopState {
                        frozen_tools: vec!["tachi_staff".into()],
                        ..Default::default()
                    };
                    std::fs::write(&self.estop_path, serde_json::to_vec(&state)?)?;
                }
            }
            Ok(Resolution::Answer("Use snake_case.".into()))
        }
    }
    for change in [
        Revocation::Route,
        Revocation::Agent,
        Revocation::DataRoot,
        Revocation::FrozenTool,
    ] {
        let (tmp, mut config) = fixture_config();
        let estop_path = tmp.path().join("estop.json");
        config.security.estop.enabled = true;
        config.security.estop.state_file = estop_path.to_string_lossy().into_owned();
        let estop =
            reiclaw_policy::estop::EstopHandle::for_config(&config.security.estop, tmp.path());
        std::fs::write(
            &estop_path,
            serde_json::to_vec(&reiclaw_policy::estop::EstopState::default()).unwrap(),
        )
        .unwrap();
        assert!(estop.enforce_tool("tachi_staff").is_ok());
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        seed_binding(
            &backend,
            &config,
            "butler",
            "req-revoked",
            "disp-revoked",
            None,
        );
        let shared = Arc::new(RwLock::new(config));
        let resolver = RevokingResolver {
            config: Arc::clone(&shared),
            change,
            estop_path,
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let send_calls = Arc::clone(&calls);
        let send_continue = move |dispatch: &DispatchBindingRow,
                                  _r: &reiclaw_config::tachi::TachiConfig,
                                  revision: u64,
                                  _answer: &str| {
            send_calls.fetch_add(1, Ordering::SeqCst);
            let dispatch_id = dispatch.dispatch_id.clone();
            async move {
                Ok(ContinueReceipt {
                    dispatch_id,
                    state: RunState::Working,
                    status_revision: Some(revision + 1),
                })
            }
            .boxed()
        };
        continuation_pass(&shared, tmp.path(), 10, &resolver, &send_continue)
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 0, "{change:?}");
        assert_eq!(
            persisted_continuation(tmp.path(), "req-revoked"),
            (0, None, "idle".into()),
            "{change:?}"
        );
        if matches!(change, Revocation::FrozenTool) {
            assert!(
                estop.enforce_tool("tachi_staff").is_err(),
                "the shared handle observed the live freeze"
            );
        }
    }
}

#[tokio::test]
async fn unknown_continuation_still_allows_canonical_terminal_notice_and_digestion() {
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(
        &backend,
        &config,
        "butler",
        "req-terminal",
        "disp-terminal",
        None,
    );
    let shared = RwLock::new(config);
    let resolver = FixedResolver(Some("Use snake_case.".into()));
    let calls = Arc::new(AtomicUsize::new(0));
    let send_calls = Arc::clone(&calls);
    let send_continue = move |_d: &DispatchBindingRow,
                              _r: &reiclaw_config::tachi::TachiConfig,
                              _revision: u64,
                              _answer: &str| {
        send_calls.fetch_add(1, Ordering::SeqCst);
        async { Err(TachiStaffError::SubmissionUnknown("receipt dropped".into())) }.boxed()
    };
    continuation_pass(&shared, tmp.path(), 10, &resolver, &send_continue)
        .await
        .unwrap();
    let pending = persisted_continuation(tmp.path(), "req-terminal");
    assert!(pending.2.starts_with("unknown:"));
    let memory = RecordingMemory::new(false);
    let fetch_status = |_a: &str, dispatch: &str, _r: &reiclaw_config::tachi::TachiConfig| {
        let dispatch_id = dispatch.to_string();
        async move {
            Ok(RunStatus {
                dispatch_id,
                state: RunState::Completed,
                revision: Some(12),
                closure_kind: None,
                result_written: Some(true),
                updated_at: Some("2026-11-20T10:00:00Z".into()),
                read_projection: None,
                native: Default::default(),
            })
        }
        .boxed()
    };
    let fetch_result = |_a: &str, dispatch: &str, _r: &reiclaw_config::tachi::TachiConfig| {
        let dispatch_id = dispatch.to_string();
        async move {
            Ok(RunResult {
                state: RunState::Completed,
                status: RunStatus {
                    dispatch_id,
                    ..status(RunState::Completed)
                },
                task_state: None,
                state_basis: None,
                managed_run: None,
                body: Some("Column naming verified and task completed.".into()),
                truncated: false,
            })
        }
        .boxed()
    };
    let deps = SweepDeps {
        fetch_status: &fetch_status,
        fetch_result: Some(&fetch_result),
        send_continue: Some(&send_continue),
        send_finish: None,
        continuation_resolver: Some(&resolver),
        authorize_source: Some(&|_, _| true),
        memory: Some(&memory),
    };
    let notified = reconcile_with_deps(
        &shared,
        tmp.path(),
        &tokio_util::sync::CancellationToken::new(),
        &mut Rotation::default(),
        &deps,
    )
    .await
    .unwrap();
    assert_eq!(notified, 1);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "terminal handling never retries the continuation"
    );
    assert!(
        delegation_rows(&tmp)
            .iter()
            .any(|row| row["event_id"] == "completed\u{1f}thread\u{1f}-")
    );
    let episodes = memory.episodes.lock();
    assert_eq!(episodes.len(), 1);
    assert_eq!(episodes[0].episode_id, "delegation:req-terminal");
    assert_eq!(episodes[0].source_kind, EpisodeSourceKind::DelegationDigest);
    assert!(episodes[0].summary.contains("Column naming verified"));
    assert_eq!(persisted_continuation(tmp.path(), "req-terminal"), pending);
}

fn grounded_origin(memory_session_id: Option<&str>) -> DelegationOrigin {
    DelegationOrigin {
        session_key: "source-session".into(),
        scope: DelegationOriginScope::SessionFacts {
            operator_subject: "cd".repeat(32),
            agent_id: "butler".into(),
            memory_session_id: memory_session_id.map(str::to_owned),
        },
    }
}

fn grounded_binding(
    backend: &SqliteSessionBackend,
    config: &Config,
    origin: Option<&DelegationOrigin>,
) -> DispatchBindingRow {
    if let Some(origin) = origin {
        backend
            .set_session_agent_alias(&origin.session_key, "butler")
            .unwrap();
    }
    let route = route_fingerprint(&config.tachi, "butler");
    backend
        .claim_delegation_request_with_origin("butler", "req-1", "digest", &route, origin)
        .unwrap();
    backend
        .bind_delegation_request("butler", "req-1", "digest", &route, "disp-1")
        .unwrap();
    backend.list_dispatch_bindings_page(0, 1).unwrap().remove(0)
}

fn grounded_context<'a>(
    binding: &'a DispatchBindingRow,
    source_is_current: &'a (dyn Fn() -> bool + Send + Sync),
) -> ContinuationContext<'a> {
    ContinuationContext {
        agent_alias: &binding.agent_alias,
        request_id: &binding.request_id,
        dispatch_id: &binding.dispatch_id,
        revision: 1,
        prompt: Some("Which SQLite journal mode?"),
        read_projection: None,
        binding,
        source_is_current,
    }
}

fn source_episode(session_key: &str, summary: &str) -> EpisodeRecord {
    EpisodeRecord {
        episode_id: format!("episode:{session_key}"),
        agent_id: "butler".into(),
        session_key: session_key.into(),
        started_at: "2026-11-18T00:00:00Z".into(),
        ended_at: "2026-11-18T01:00:00Z".into(),
        up_to_message_id: None,
        summary: summary.into(),
        why_and_tradeoffs: vec![],
        settled_decisions: vec![],
        rejected_options: vec![],
        entities: vec![],
        source_kind: EpisodeSourceKind::Dialogue,
    }
}

fn source_memory(
    session_id: Option<&str>,
    content: &str,
) -> reiclaw_api::memory_traits::MemoryEntry {
    reiclaw_api::memory_traits::MemoryEntry {
        id: content.into(),
        key: "technical-fact".into(),
        content: content.into(),
        category: reiclaw_api::memory_traits::MemoryCategory::Conversation,
        timestamp: "2026-11-18T00:00:00Z".into(),
        session_id: session_id.map(str::to_owned),
        score: None,
        namespace: "conversation".into(),
        importance: None,
        superseded_by: None,
        agent_alias: Some("butler".into()),
        agent_id: Some("butler".into()),
        kind: None,
        pinned: false,
        tenant_id: None,
    }
}

#[tokio::test]
async fn grounded_resolver_uses_only_source_facts_and_excludes_protected_or_unscoped_records() {
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    let row = grounded_binding(
        &backend,
        &config,
        Some(&grounded_origin(Some("memory-source"))),
    );
    let current = || backend.delegation_origin_is_current(&row).unwrap();
    // Seed Soul and UserModel databases in data_dir with marker strings to
    // prove GroundedContinuationResolver never reads or emits them.
    reiclaw_memory::companion::SoulProfileStore::shared(tmp.path())
        .unwrap()
        .ensure_seeded("butler", "SECRET_SOUL_BYTES", 1)
        .unwrap();
    reiclaw_memory::companion::UserModelStore::shared(tmp.path())
        .unwrap()
        .record_owner_statement(
            reiclaw_memory::companion::UserModelKind::Preference,
            "SECRET_USER_MODEL_BYTES",
            "pref.test",
            "global",
            1,
        )
        .unwrap();

    let mem = Arc::new(RecordingMemory::new(false));
    let provider = Arc::new(ScriptedModelProvider::new("Use WAL mode."));
    let resolver = GroundedContinuationResolver::new(
        provider.clone(),
        "test-model",
        None,
        tmp.path().to_path_buf(),
        Some(mem.clone()),
    );

    // Absent prompt -> None without calling provider.
    let mut no_prompt = grounded_context(&row, &current);
    no_prompt.prompt = None;
    assert_eq!(
        resolver.resolve(&no_prompt).await.unwrap(),
        Resolution::Deferred
    );
    assert!(provider.seen_prompts.lock().is_empty());

    // Insufficient facts (empty sessions + empty memory) -> None without calling provider.
    let with_prompt = grounded_context(&row, &current);
    assert_eq!(
        resolver.resolve(&with_prompt).await.unwrap(),
        Resolution::Deferred
    );
    assert!(provider.seen_prompts.lock().is_empty());

    // Add a Soul-namespaced memory entry (must be excluded) and a valid
    // technical EpisodeRecord + session checkpoint.
    let mut protected = source_memory(Some("memory-source"), "SECRET_SOUL_ENTRY");
    protected.namespace = "soul".into();
    let mut foreign = source_memory(Some("memory-source"), "FOREIGN_AGENT_MEMORY");
    foreign.agent_alias = Some("other-agent".into());
    mem.recall_entries.lock().extend([
        protected,
        foreign,
        source_memory(Some("memory-source"), "PERMITTED_SOURCE_MEMORY"),
        source_memory(Some("other-session"), "OTHER_SESSION_MEMORY"),
        source_memory(None, "UNSCOPED_MEMORY"),
    ]);
    let mut episode = source_episode(
        "source-session",
        "SQLite uses WAL mode for concurrent reads.",
    );
    episode.settled_decisions.extend([
        "Enable PRAGMA journal_mode=WAL".into(),
        "Use WAL mode.".into(),
    ]);
    let mut foreign_episode = source_episode("source-session", "FOREIGN_AGENT_EPISODE");
    foreign_episode.agent_id = "other-agent".into();
    mem.episodes.lock().extend([
        episode,
        foreign_episode,
        source_episode("other-session", "OTHER_SESSION_EPISODE"),
    ]);
    for (key, text) in [
        ("source-session", "SQLite PERMITTED_TRANSCRIPT"),
        ("other-session", "SQLite OTHER_SESSION_TRANSCRIPT"),
    ] {
        backend.set_session_agent_alias(key, "butler").unwrap();
        backend
            .append(key, &reiclaw_api::model_provider::ChatMessage::user(text))
            .unwrap();
        let id = backend
            .load_session_window(key)
            .unwrap()
            .delta_messages
            .last()
            .unwrap()
            .0;
        backend
            .stage_checkpoint(key, id, &format!("checkpoint:{text}"))
            .unwrap();
    }

    let answer = resolver.resolve(&with_prompt).await.unwrap();
    assert_eq!(answer, Resolution::Answer("Use WAL mode.".into()));
    {
        let prompts = provider.seen_prompts.lock();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].1.contains("Enable PRAGMA journal_mode=WAL"));
        assert!(prompts[0].1.contains("PERMITTED_SOURCE_MEMORY"));
        assert!(
            prompts[0]
                .1
                .contains("checkpoint:SQLite PERMITTED_TRANSCRIPT")
        );
        for forbidden in [
            "SECRET_SOUL_BYTES",
            "SECRET_USER_MODEL_BYTES",
            "SECRET_SOUL_ENTRY",
            "OTHER_SESSION",
            "FOREIGN_AGENT",
            "UNSCOPED_MEMORY",
        ] {
            assert!(!prompts[0].1.contains(forbidden), "{forbidden}");
        }
    }
    assert!(mem.reads.lock().iter().all(|(kind, scope)| scope.as_deref()
        == Some(if *kind == "episode" {
            "source-session"
        } else {
            "memory-source"
        })));

    // A model abstention is distinct from missing context.
    let insufficient_provider = Arc::new(ScriptedModelProvider::new("INSUFFICIENT_FACTS"));
    let insufficient_resolver = GroundedContinuationResolver::new(
        insufficient_provider,
        "test-model",
        None,
        tmp.path().to_path_buf(),
        Some(mem),
    );
    assert_eq!(
        insufficient_resolver.resolve(&with_prompt).await.unwrap(),
        Resolution::Declined
    );
}

#[tokio::test]
async fn ungranted_deleted_and_recreated_sources_never_reach_memory_or_provider() {
    for case in ["legacy", "source-only", "deleted", "recreated"] {
        let (tmp, config) = fixture_config();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        let mut origin = grounded_origin(Some("memory-source"));
        if case == "source-only" {
            origin.scope = DelegationOriginScope::SourceOnly;
        }
        let row = grounded_binding(&backend, &config, (case != "legacy").then_some(&origin));
        if matches!(case, "deleted" | "recreated") {
            backend.delete_session(&origin.session_key).unwrap();
            if case == "recreated" {
                backend
                    .set_session_agent_alias(&origin.session_key, "butler")
                    .unwrap();
            }
        }
        let memory = Arc::new(RecordingMemory::new(false));
        memory
            .episodes
            .lock()
            .push(source_episode("source-session", "SQLite private fact"));
        memory
            .recall_entries
            .lock()
            .push(source_memory(Some("memory-source"), "private fact"));
        let provider = Arc::new(ScriptedModelProvider::new("Use WAL mode."));
        let resolver = GroundedContinuationResolver::new(
            provider.clone(),
            "test-model",
            None,
            tmp.path().to_path_buf(),
            Some(memory.clone()),
        );
        let current = || backend.delegation_origin_is_current(&row).unwrap();
        assert_eq!(
            resolver
                .resolve(&grounded_context(&row, &current))
                .await
                .unwrap(),
            Resolution::Deferred,
            "{case}"
        );
        assert!(
            memory.reads.lock().is_empty(),
            "{case} must stop before any memory read"
        );
        assert!(provider.seen_prompts.lock().is_empty(), "{case}");
    }
}

#[tokio::test]
async fn source_without_proven_memory_namespace_skips_ordinary_recall() {
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    let row = grounded_binding(&backend, &config, Some(&grounded_origin(None)));
    let memory = Arc::new(RecordingMemory::new(false));
    memory
        .episodes
        .lock()
        .push(source_episode("source-session", "Use WAL mode."));
    memory
        .recall_entries
        .lock()
        .push(source_memory(Some("source-session"), "COLLIDING_MEMORY_ID"));
    let provider = Arc::new(ScriptedModelProvider::new("Use WAL mode."));
    let resolver = GroundedContinuationResolver::new(
        provider.clone(),
        "test-model",
        None,
        tmp.path().to_path_buf(),
        Some(memory.clone()),
    );
    let current = || backend.delegation_origin_is_current(&row).unwrap();
    assert_eq!(
        resolver
            .resolve(&grounded_context(&row, &current))
            .await
            .unwrap(),
        Resolution::Answer("Use WAL mode.".into())
    );
    assert_eq!(
        *memory.reads.lock(),
        [("episode", Some("source-session".into()))]
    );
    assert!(
        !provider.seen_prompts.lock()[0]
            .1
            .contains("COLLIDING_MEMORY_ID")
    );
}

fn source_question(dispatch_id: &str) -> RunStatus {
    let mut question = status(RunState::InputRequired);
    question.dispatch_id = dispatch_id.into();
    question.revision = Some(1);
    question.read_projection = Some(serde_json::json!({"question":"Which SQLite journal mode?"}));
    question
}

#[tokio::test]
async fn source_revoked_during_status_await_stops_before_resolver() {
    struct UnexpectedResolver;
    #[async_trait::async_trait]
    impl ContinuationResolver for UnexpectedResolver {
        async fn resolve(&self, _: &ContinuationContext<'_>) -> anyhow::Result<Resolution> {
            panic!("revoked source reached the resolver");
        }
    }
    let (tmp, config) = fixture_config();
    let backend = Arc::new(SqliteSessionBackend::new(tmp.path()).unwrap());
    grounded_binding(
        &backend,
        &config,
        Some(&grounded_origin(Some("memory-source"))),
    );
    let fetch = |_a: &str, dispatch: &str, _r: &reiclaw_config::tachi::TachiConfig| {
        let backend = backend.clone();
        let dispatch = dispatch.to_owned();
        async move {
            tokio::task::yield_now().await;
            backend.delete_session("source-session").unwrap();
            Ok(source_question(&dispatch))
        }
        .boxed()
    };
    let send = |_d: &DispatchBindingRow,
                _r: &reiclaw_config::tachi::TachiConfig,
                _v: u64,
                _answer: &str|
     -> BoxFuture<'static, Result<ContinueReceipt, TachiStaffError>> {
        async { panic!("revoked source reached the sender") }.boxed()
    };
    let deps = SweepDeps {
        fetch_status: &fetch,
        fetch_result: None,
        send_continue: Some(&send),
        send_finish: None,
        continuation_resolver: Some(&UnexpectedResolver),
        authorize_source: Some(&|_, _| true),
        memory: None,
    };
    reconcile_with_deps(
        &RwLock::new(config),
        tmp.path(),
        &tokio_util::sync::CancellationToken::new(),
        &mut Rotation::default(),
        &deps,
    )
    .await
    .unwrap();
    assert_eq!(
        persisted_continuation(tmp.path(), "req-1"),
        (0, None, "idle".into())
    );
}

#[tokio::test]
async fn live_revocation_at_each_await_stops_further_grounding_and_never_sends() {
    for stage in ["episode", "recall", "provider"] {
        let (tmp, config) = fixture_config();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        grounded_binding(
            &backend,
            &config,
            Some(&grounded_origin(Some("memory-source"))),
        );
        let live = Arc::new(AtomicBool::new(true));
        let mut memory = RecordingMemory::new(false);
        memory
            .episodes
            .lock()
            .push(source_episode("source-session", "SQLite uses WAL."));
        let revoke = live.clone();
        memory.read_hook = Some(Arc::new(move |read| {
            if read == stage {
                revoke.store(false, Ordering::SeqCst);
            }
        }));
        let memory = Arc::new(memory);
        let mut provider = ScriptedModelProvider::new("Use WAL mode.");
        if stage == "provider" {
            let revoke = live.clone();
            provider.reply_hook = Some(Arc::new(move || revoke.store(false, Ordering::SeqCst)));
        }
        let provider = Arc::new(provider);
        let resolver = GroundedContinuationResolver::new(
            provider.clone(),
            "test-model",
            None,
            tmp.path().to_path_buf(),
            Some(memory.clone()),
        );
        let fetch = |_a: &str, dispatch: &str, _r: &reiclaw_config::tachi::TachiConfig| {
            let question = source_question(dispatch);
            async move { Ok(question) }.boxed()
        };
        let sends = AtomicUsize::new(0);
        let send = |_d: &DispatchBindingRow,
                    _r: &reiclaw_config::tachi::TachiConfig,
                    _v: u64,
                    _answer: &str| {
            sends.fetch_add(1, Ordering::SeqCst);
            async { Err(TachiStaffError::Unavailable("unexpected submission".into())) }.boxed()
        };
        let authorize = move |_agent: &str, _origin: &DelegationOrigin| live.load(Ordering::SeqCst);
        let deps = SweepDeps {
            fetch_status: &fetch,
            fetch_result: None,
            send_continue: Some(&send),
            send_finish: None,
            continuation_resolver: Some(&resolver),
            authorize_source: Some(&authorize),
            memory: None,
        };
        reconcile_with_deps(
            &RwLock::new(config),
            tmp.path(),
            &tokio_util::sync::CancellationToken::new(),
            &mut Rotation::default(),
            &deps,
        )
        .await
        .unwrap();
        assert_eq!(
            memory.reads.lock().len(),
            if stage == "episode" { 1 } else { 2 },
            "{stage}"
        );
        assert_eq!(
            provider.seen_prompts.lock().len(),
            usize::from(stage == "provider"),
            "{stage}"
        );
        assert_eq!(sends.load(Ordering::SeqCst), 0, "{stage}");
        assert_eq!(
            persisted_continuation(tmp.path(), "req-1"),
            (0, None, "idle".into()),
            "{stage}"
        );
    }
}

#[test]
fn paired_source_authorizer_rechecks_credential_policy_and_stable_identity() {
    use reiclaw_config::autonomy::AutonomyLevel;
    use reiclaw_memory::companion::{invalidate_alias_identity, resolve_or_mint_agent_identity};
    use reiclaw_runtime::security::pairing::PairingGuard;
    for change in [
        "token",
        "tool",
        "supervised",
        "always-ask",
        "identity",
        "agent",
        "bridge",
        "bridge-uppercase",
        "device-raw",
        "device-sanitized",
        "unknown-source-prefix",
    ] {
        let (tmp, mut config) = fixture_config();
        config.config_path = tmp.path().join("config.toml");
        let profile = "source-full".to_string();
        config.agents.get_mut("butler").unwrap().risk_profile = profile.clone().into();
        config.risk_profiles.insert(
            profile.clone(),
            reiclaw_config::schema::RiskProfileConfig {
                level: AutonomyLevel::Full,
                ..Default::default()
            },
        );
        let store_dir = config.companion_memory.resolved_store_dir(&config.data_dir);
        let identity = resolve_or_mint_agent_identity(&store_dir, "butler").unwrap();
        let subject = "cd".repeat(32);
        let mut origin = DelegationOrigin {
            session_key: "gw_source.a".into(),
            scope: DelegationOriginScope::SessionFacts {
                operator_subject: subject.clone(),
                agent_id: identity.as_str().into(),
                memory_session_id: None,
            },
        };
        let pairing = Arc::new(PairingGuard::new(true, std::slice::from_ref(&subject)));
        let shared = Arc::new(RwLock::new(config));
        let authorize = paired_source_authorizer(shared.clone(), pairing.clone());
        assert!(authorize("butler", &origin), "baseline {change}");
        match change {
            "token" => {
                assert!(pairing.revoke_token_hash(&subject));
            }
            "tool" => {
                shared
                    .write()
                    .risk_profiles
                    .get_mut(&profile)
                    .unwrap()
                    .allowed_tools = Some(vec![]);
            }
            "supervised" => {
                shared
                    .write()
                    .risk_profiles
                    .get_mut(&profile)
                    .unwrap()
                    .level = AutonomyLevel::Supervised;
            }
            "always-ask" => {
                shared
                    .write()
                    .risk_profiles
                    .get_mut(&profile)
                    .unwrap()
                    .always_ask = vec!["tachi_start".into()];
            }
            "identity" => {
                invalidate_alias_identity(&store_dir, "butler").unwrap();
                resolve_or_mint_agent_identity(&store_dir, "butler").unwrap();
            }
            "agent" => {
                shared.write().agents.get_mut("butler").unwrap().enabled = false;
            }
            "bridge" | "bridge-uppercase" => {
                shared
                    .write()
                    .gateway
                    .bridges
                    .get_mut("tg")
                    .unwrap()
                    .token_hash = if change == "bridge-uppercase" {
                    subject.to_ascii_uppercase()
                } else {
                    subject
                };
            }
            "device-raw" | "device-sanitized" => {
                let mut config = shared.write();
                let bridge = config.gateway.bridges.get_mut("tg").unwrap();
                bridge.sessions = vec![if change == "device-raw" {
                    "source.a".into()
                } else {
                    "source_a".into()
                }];
                bridge.device = Some(reiclaw_config::schema::GatewayDeviceBridgeConfig {
                    agent: "butler".into(),
                    risk_profile: None,
                    operations: vec!["tachi_start".into()],
                    persona: None,
                });
            }
            "unknown-source-prefix" => {
                origin.session_key = "cli_source.a".into();
            }
            _ => unreachable!(),
        }
        assert!(!authorize("butler", &origin), "live change: {change}");
    }
}

#[tokio::test]
async fn terminal_result_digests_episode_and_remains_fail_soft_on_result_or_commit_errors() {
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(&backend, &config, "butler", "req-ok", "disp-ok", None);
    seed_binding(
        &backend,
        &config,
        "butler",
        "req-partial",
        "disp-partial",
        None,
    );
    seed_binding(
        &backend,
        &config,
        "butler",
        "req-nowrite",
        "disp-nowrite",
        None,
    );
    seed_binding(&backend, &config, "butler", "req-err", "disp-err", None);
    let shared = RwLock::new(config);
    let stop = tokio_util::sync::CancellationToken::new();
    let mut rotation = Rotation::default();
    let mem = Arc::new(RecordingMemory::new(false));

    let fetch_status = |_a: &str, d: &str, _r: &reiclaw_config::tachi::TachiConfig| {
        let d = d.to_string();
        async move {
            let (state, closure_kind, result_written) = match d.as_str() {
                "disp-partial" => (RunState::InputRequired, Some("partial".into()), Some(true)),
                "disp-nowrite" => (RunState::Completed, None, Some(false)),
                _ => (RunState::Completed, None, Some(true)),
            };
            Ok(RunStatus {
                dispatch_id: d,
                state,
                revision: Some(2),
                closure_kind,
                result_written,
                updated_at: Some("2026-11-18T08:00:00Z".into()),
                read_projection: None,
                native: Default::default(),
            })
        }
        .boxed()
    };
    let fetch_result = |_a: &str, d: &str, _r: &reiclaw_config::tachi::TachiConfig| {
        let d = d.to_string();
        async move {
            if d == "disp-err" {
                anyhow::bail!("result endpoint unavailable");
            }
            Ok(RunResult {
                state: RunState::Completed,
                status: RunStatus {
                    dispatch_id: d.clone(),
                    ..status(RunState::Completed)
                },
                task_state: None,
                state_basis: None,
                managed_run: None,
                body: Some(format!("Report for {d}: secret sk-ant-999 scrubbed")),
                truncated: false,
            })
        }
        .boxed()
    };
    let deps = SweepDeps {
        fetch_status: &fetch_status,
        fetch_result: Some(&fetch_result),
        send_continue: None,
        send_finish: None,
        continuation_resolver: None,
        authorize_source: Some(&|_, _| true),
        memory: Some(mem.as_ref()),
    };

    let notified = reconcile_with_deps(&shared, tmp.path(), &stop, &mut rotation, &deps)
        .await
        .unwrap();
    assert_eq!(notified, 4, "all 4 terminal notices still enqueue");
    assert_eq!(delegation_rows(&tmp).len(), 4);

    {
        let episodes = mem.episodes.lock();
        assert_eq!(
            episodes.len(),
            2,
            "only Completed & Partial with result_written!=false and ok fetch commit"
        );
        assert_eq!(episodes[0].episode_id, "delegation:req-ok");
        assert_eq!(episodes[0].source_kind, EpisodeSourceKind::DelegationDigest);
        assert!(episodes[0].summary.contains("[REDACTED]"));
        assert!(!episodes[0].summary.contains("sk-ant-999"));
        assert_eq!(episodes[1].episode_id, "delegation:req-partial");
    }

    // Even when memory.commit_episode fails, terminal #63 notice still delivers!
    seed_binding(
        &backend,
        &shared.read(),
        "butler",
        "req-fail-mem",
        "disp-fail-mem",
        None,
    );
    let failing_mem = RecordingMemory::new(true);
    let deps_fail_mem = SweepDeps {
        fetch_status: &fetch_status,
        fetch_result: Some(&fetch_result),
        send_continue: None,
        send_finish: None,
        continuation_resolver: None,
        authorize_source: Some(&|_, _| true),
        memory: Some(&failing_mem),
    };
    assert_eq!(
        reconcile_with_deps(&shared, tmp.path(), &stop, &mut rotation, &deps_fail_mem)
            .await
            .unwrap(),
        1
    );
    assert_eq!(delegation_rows(&tmp).len(), 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wake_notify_triggers_immediate_sweep_pass() {
    let (tmp, mut config) = fixture_config();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);
    let app = axum::Router::new().route(
        "/mcp",
        axum::routing::post(move || {
            let hits_srv = Arc::clone(&hits_srv);
            async move {
                hits_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                axum::http::StatusCode::SERVICE_UNAVAILABLE
            }
        }),
    );
    let srv = ::reiclaw_log::spawn!(async move {
        let _ = axum::serve(listener, app).await;
    });
    config.tachi.endpoint = format!("http://{addr}/mcp");

    let shared = Arc::new(RwLock::new(config.clone()));
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let (_hints, hint_rx) = mpsc::channel(WAKE_QUEUE_CAP);
    let task = start_with_resolver(
        Arc::clone(&shared),
        None,
        None,
        Arc::new(|_, _| false),
        hint_rx,
        shutdown_rx,
    );
    // Let the initial t=0 pass finish on an empty table (0 hits) and park.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);

    // Seed a binding AFTER t=0 and nudge wake: sweep must run immediately
    // without waiting for the 60s CHECK_INTERVAL.
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(&backend, &config, "butler", "req-wake", "disp-wake", None);
    task.notify();

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while hits.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("wake nudge must trigger an immediate sweep within 5s");

    let _ = shutdown_tx.send(true);
    drop(task);
    srv.abort();
}

#[tokio::test]
async fn managed_native_wait_notifies_only_when_controllable_and_never_sends() {
    struct NoNativeResolver;
    #[async_trait::async_trait]
    impl ContinuationResolver for NoNativeResolver {
        async fn resolve(&self, _: &ContinuationContext<'_>) -> anyhow::Result<Resolution> {
            panic!("a native wait does not authorize resolving a prompt");
        }
    }

    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(
        &backend,
        &config,
        "butler",
        "req-native",
        "disp-native",
        None,
    );
    let shared = RwLock::new(config);
    let stop = tokio_util::sync::CancellationToken::new();
    let base = serde_json::json!({
        "dispatch_id": "disp-native",
        "state": "TASK_STATE_WORKING",
        "status_revision": 10,
        "execution_classification": "managed_native_acp",
        "native_session": {
            "phase": "awaiting_instruction",
            "supervised": true,
            "turn": 1,
            "stop_reason": "end_turn",
            "last_output_preview": "This worker text is not an authoritative question."
        },
        "read_projection": {"execution_state": "running", "control_state": "available"}
    });
    let send = |_: &DispatchBindingRow,
                _: &reiclaw_config::tachi::TachiConfig,
                _: u64,
                _: &str|
     -> BoxFuture<'static, Result<ContinueReceipt, TachiStaffError>> {
        panic!("a native wait does not authorize a mutation");
    };
    let resolver = NoNativeResolver;
    let mut unknown_control = base.clone();
    unknown_control["read_projection"] = serde_json::Value::Null;
    let mut orphan = base.clone();
    orphan["read_projection"]["execution_state"] = "orphaned".into();
    // Even a contradictory claim of control is not enough without the run.
    let mut unavailable = base.clone();
    unavailable["read_projection"]["control_state"] = "unavailable".into();
    let mut partial = base.clone();
    partial["closure_kind"] = "partial".into();
    let mut unsupervised = base.clone();
    unsupervised["native_session"]["supervised"] = false.into();
    let mut generic = base.clone();
    generic["execution_classification"] = "managed_custom".into();
    let mut cancelling = base.clone();
    cancelling["cancellation"] = serde_json::Value::Null;
    let mut recovering = base.clone();
    recovering["completion_recovery"] = serde_json::json!({"fixture": true});
    let mut resolved = base.clone();
    resolved["resolved_completion"] = serde_json::json!({"fixture": true});
    let mut malformed = base.clone();
    malformed["native_session"]["turn"] = "not-a-turn".into();
    let mut already_accepted = base.clone();
    already_accepted["native_session"]["phase"] = "instruction_accepted".into();
    let mut wrong_dispatch = base.clone();
    wrong_dispatch["dispatch_id"] = "another-dispatch".into();
    let mut second_turn = base.clone();
    second_turn["native_session"]["turn"] = 2.into();
    second_turn["status_revision"] = 14.into();
    let mut revision_churn = base.clone();
    revision_churn["status_revision"] = 11.into();
    for (label, wire, expected) in [
        ("no controller proof", unknown_control, 0),
        ("orphaned", orphan, 0),
        ("unavailable", unavailable, 0),
        ("partial", partial, 0),
        ("unsupervised", unsupervised, 0),
        ("generic working", generic, 0),
        ("cancelling", cancelling, 0),
        ("completion recovery", recovering, 0),
        ("already resolved", resolved, 0),
        ("malformed optional native fields", malformed, 0),
        ("instruction already accepted", already_accepted, 0),
        ("wrong dispatch", wrong_dispatch, 0),
        ("live turn", base.clone(), 1),
        ("same turn, advanced revision", revision_churn, 0),
        ("new turn", second_turn, 1),
    ] {
        let status: RunStatus = serde_json::from_value(wire).unwrap();
        assert_eq!(status.state, RunState::Working);
        assert!(!status.is_terminal());
        let fetch = |_: &str, _: &str, _: &reiclaw_config::tachi::TachiConfig| {
            let status = status.clone();
            async move { Ok(status) }.boxed()
        };
        let deps = SweepDeps {
            fetch_status: &fetch,
            fetch_result: None,
            send_continue: Some(&send),
            send_finish: None,
            continuation_resolver: Some(&resolver),
            authorize_source: Some(&|_, _| true),
            memory: None,
        };
        let actual =
            reconcile_with_deps(&shared, tmp.path(), &stop, &mut Rotation::default(), &deps)
                .await
                .unwrap();
        assert_eq!(actual, expected, "{label}");
    }
    // A still-safe observation must not deliver to a replacement route or
    // through a stopped observer after the status await.
    for stop_during_read in [false, true] {
        let stop = tokio_util::sync::CancellationToken::new();
        let config = RwLock::new(shared.read().clone());
        let mut third = base.clone();
        third["native_session"]["turn"] = 3.into();
        third["status_revision"] = 17.into();
        let status: RunStatus = serde_json::from_value(third).unwrap();
        let fetch = |_: &str, _: &str, _: &reiclaw_config::tachi::TachiConfig| {
            if stop_during_read {
                stop.cancel();
            } else {
                config.write().tachi.project = Some("replacement".into());
            }
            let status = status.clone();
            async move { Ok(status) }.boxed()
        };
        let deps = SweepDeps {
            fetch_status: &fetch,
            fetch_result: None,
            send_continue: Some(&send),
            send_finish: None,
            continuation_resolver: Some(&resolver),
            authorize_source: Some(&|_, _| true),
            memory: None,
        };
        assert_eq!(
            reconcile_with_deps(&config, tmp.path(), &stop, &mut Rotation::default(), &deps)
                .await
                .unwrap(),
            0
        );
    }

    let rows = delegation_rows(&tmp);
    assert_eq!(rows.len(), 2);
    for (row, turn) in rows.iter().zip([1, 2]) {
        assert_eq!(
            row["event_id"],
            format!("native_awaiting_instruction:{turn}\u{1f}thread\u{1f}-")
        );
        let db = rusqlite::Connection::open(tmp.path().join("sessions/bridge_outbox.db")).unwrap();
        let content: String = db
            .query_row(
                "SELECT content FROM bridge_outbox WHERE id = ?1",
                [row["id"].as_str().unwrap()],
                |db_row| db_row.get(0),
            )
            .unwrap();
        assert!(content.contains("supervised Tachi turn boundary"));
        assert!(!content.contains("This worker text"));
    }
    assert_eq!(
        persisted_continuation(tmp.path(), "req-native"),
        (0, None, "idle".into()),
        "an observational wait does not reserve an attempt"
    );
}

/// A read-only worker that delivered its report is closed once, at the observed
/// revision. Anything that can change files, or did not end cleanly, waits.
#[tokio::test]
async fn a_finished_read_only_run_is_closed_and_a_writing_run_waits() {
    let (tmp, config) = fixture_config();
    let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
    seed_binding(&backend, &config, "butler", "req-read", "disp-read", None);
    let shared = RwLock::new(config);
    let stop = tokio_util::sync::CancellationToken::new();
    let report = serde_json::json!({
        "dispatch_id": "disp-read",
        "state": "TASK_STATE_WORKING",
        "status_revision": 10,
        "execution_classification": "managed_native_acp",
        "native_session": {
            "phase": "awaiting_instruction",
            "supervised": true,
            "turn": 1,
            "stop_reason": "completed",
            "sandbox": {"writable": false}
        },
        "read_projection": {"execution_state": "running", "control_state": "available"}
    });
    let mut writing = report.clone();
    writing["native_session"]["sandbox"]["writable"] = true.into();
    let mut unknown_grant = report.clone();
    unknown_grant["native_session"]["sandbox"] = serde_json::Value::Null;
    unknown_grant["native_session"]["turn"] = 2.into();
    let mut cut_short = report.clone();
    cut_short["native_session"]["stop_reason"] = "max_tokens".into();
    cut_short["native_session"]["turn"] = 3.into();
    let mut owner_needed = report.clone();
    owner_needed["read_projection"]["auth_required"] = true.into();
    let mut acp = report.clone();
    acp["native_session"]["stop_reason"] = "end_turn".into();
    let mut refused = report.clone();
    refused["native_session"]["turn"] = 4.into();
    for (label, wire, accept, closes, notices) in [
        ("writing run", writing, true, 0, 1),
        ("unknown grant", unknown_grant, true, 0, 1),
        ("turn cut short", cut_short, true, 0, 1),
        ("owner decision", owner_needed, true, 0, 1),
        ("codex report", report, true, 1, 0),
        ("acp report", acp, true, 1, 0),
        ("refused close still tells the owner", refused, false, 1, 1),
    ] {
        let status: RunStatus = serde_json::from_value(wire).unwrap();
        let fetch = |_: &str, _: &str, _: &reiclaw_config::tachi::TachiConfig| {
            let status = status.clone();
            async move { Ok(status) }.boxed()
        };
        let closed = std::sync::Mutex::new(Vec::new());
        let finish = |row: &DispatchBindingRow,
                      _: &reiclaw_config::tachi::TachiConfig,
                      revision: u64|
         -> BoxFuture<'static, Result<FinishReceipt, TachiStaffError>> {
            closed
                .lock()
                .unwrap()
                .push((row.dispatch_id.clone(), revision));
            async move {
                if accept {
                    Ok(FinishReceipt {
                        dispatch_id: "disp-read".into(),
                        state: RunState::Working,
                        status_revision: Some(revision + 1),
                    })
                } else {
                    Err(TachiStaffError::Refused("fixture".into()))
                }
            }
            .boxed()
        };
        let deps = SweepDeps {
            fetch_status: &fetch,
            fetch_result: None,
            send_continue: None,
            send_finish: Some(&finish),
            continuation_resolver: None,
            authorize_source: None,
            memory: None,
        };
        let sent = reconcile_with_deps(&shared, tmp.path(), &stop, &mut Rotation::default(), &deps)
            .await
            .unwrap();
        assert_eq!(sent, notices, "{label}");
        assert_eq!(
            *closed.lock().unwrap(),
            vec![("disp-read".to_string(), 10); closes],
            "{label}"
        );
    }
}

/// A delivered terminal notice must not consume the independent Episode retry.
#[tokio::test]
async fn terminal_digest_recovers_after_notice_without_replaying_success() {
    for fail_result in [true, false] {
        let (tmp, config) = fixture_config();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        seed_binding(
            &backend,
            &config,
            "butler",
            "req-recovery",
            "dispatch-recovery",
            None,
        );
        let shared = RwLock::new(config);
        let stop = tokio_util::sync::CancellationToken::new();
        let mut rotation = Rotation::default();
        let memory = RecordingMemory::new(false);
        if !fail_result {
            memory.commit_failures.store(1, Ordering::SeqCst);
        }
        let calls = Arc::new(AtomicUsize::new(0));
        let fetch_status = |_a: &str, d: &str, _r: &reiclaw_config::tachi::TachiConfig| {
            let mut canonical = status(RunState::Completed);
            canonical.dispatch_id = d.into();
            canonical.revision = Some(10);
            canonical.result_written = Some(true);
            async move { Ok(canonical) }.boxed()
        };
        let fetch_result = |_a: &str, d: &str, _r: &reiclaw_config::tachi::TachiConfig| {
            let attempt = calls.fetch_add(1, Ordering::SeqCst);
            let mut canonical = status(RunState::Completed);
            canonical.dispatch_id = d.into();
            canonical.revision = Some(10);
            canonical.result_written = Some(true);
            async move {
                if fail_result && attempt == 0 {
                    anyhow::bail!("one-shot Result transport failure");
                }
                Ok(RunResult {
                    state: canonical.state.clone(),
                    status: canonical,
                    task_state: None,
                    state_basis: None,
                    managed_run: None,
                    body: Some("A harmless canonical result".into()),
                    truncated: false,
                })
            }
            .boxed()
        };
        let deps = SweepDeps {
            fetch_status: &fetch_status,
            fetch_result: Some(&fetch_result),
            send_continue: None,
            send_finish: None,
            continuation_resolver: None,
            authorize_source: None,
            memory: Some(&memory),
        };
        assert_eq!(
            reconcile_with_deps(&shared, tmp.path(), &stop, &mut rotation, &deps)
                .await
                .unwrap(),
            1
        );
        assert_eq!(delegation_rows(&tmp).len(), 1);
        assert!(memory.episodes.lock().is_empty());
        // A new observer / reopened binding store must find the same pending digest.
        drop(backend);
        rotation = Rotation::default();
        assert_eq!(
            reconcile_with_deps(&shared, tmp.path(), &stop, &mut rotation, &deps)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            memory.episodes.lock().len(),
            1,
            "terminal digest must recover after its notice was marked"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let commits = memory.commit_calls.load(Ordering::SeqCst);
        for _ in 0..3 {
            rotation = Rotation::default();
            assert_eq!(
                reconcile_with_deps(&shared, tmp.path(), &stop, &mut rotation, &deps)
                    .await
                    .unwrap(),
                0
            );
        }
        assert_eq!(delegation_rows(&tmp).len(), 1);
        assert_eq!(memory.episodes.lock().len(), 1);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "successful digest must stop Result reads"
        );
        assert_eq!(
            memory.commit_calls.load(Ordering::SeqCst),
            commits,
            "do not overwrite the Episode"
        );
    }
}

#[tokio::test]
async fn terminal_digest_legacy_receipts_and_ineligible_results_are_scoped() {
    use reiclaw_api::attribution::MemoryKind;
    for case in [
        "legacy",
        "existing",
        "empty",
        "none",
        "markdown",
        "unwritten",
        "failed",
        "result_unwritten",
        "wrong_dispatch",
        "route_revoked",
        "collision",
    ] {
        let (tmp, config) = fixture_config();
        let backend = SqliteSessionBackend::new(tmp.path()).unwrap();
        seed_binding(&backend, &config, "butler", "req-edge", "disp-edge", None);
        let binding = backend
            .list_dispatch_bindings_page(0, 10)
            .unwrap()
            .remove(0);
        // A pre-thread marker with no surviving outbox receipt remains suppressed.
        let target = config.tachi.result_notification.as_ref().unwrap();
        backend
            .mark_binding_notified(
                binding.rowid,
                &legacy_marker_entry("completed", &target.bridge, &target.recipient),
            )
            .unwrap();
        let shared = RwLock::new(config);
        let stop = tokio_util::sync::CancellationToken::new();
        let mut memory = RecordingMemory::new(false);
        if case == "none" {
            memory.kind = MemoryKind::None;
        }
        if case == "markdown" {
            memory.kind = MemoryKind::Markdown;
        }
        let revision = AtomicUsize::new(10);
        let calls = AtomicUsize::new(0);
        if matches!(case, "existing" | "collision") {
            memory.episodes.lock().push(EpisodeRecord {
                episode_id: "delegation:req-edge".into(),
                agent_id: "butler".into(),
                session_key: "req-edge".into(),
                started_at: "2026-11-18T00:00:00Z".into(),
                ended_at: "2026-11-18T01:00:00Z".into(),
                up_to_message_id: None,
                summary: "Original retained report".into(),
                why_and_tradeoffs: vec![],
                settled_decisions: vec![],
                rejected_options: vec![],
                entities: vec![],
                source_kind: if case == "collision" {
                    EpisodeSourceKind::Dialogue
                } else {
                    EpisodeSourceKind::DelegationDigest
                },
            });
        }
        let fetch_status = |_a: &str, d: &str, _r: &reiclaw_config::tachi::TachiConfig| {
            let mut canonical = status(if case == "failed" {
                RunState::Failed
            } else {
                RunState::Completed
            });
            canonical.dispatch_id = d.into();
            canonical.revision = Some(revision.load(Ordering::SeqCst) as u64);
            canonical.result_written = Some(case != "unwritten");
            async move { Ok(canonical) }.boxed()
        };
        let fetch_result = |_a: &str, d: &str, _r: &reiclaw_config::tachi::TachiConfig| {
            calls.fetch_add(1, Ordering::SeqCst);
            let mut canonical = status(RunState::Completed);
            canonical.dispatch_id = if case == "wrong_dispatch" {
                "foreign".into()
            } else {
                d.into()
            };
            canonical.revision = Some(revision.load(Ordering::SeqCst) as u64);
            canonical.result_written = Some(case != "result_unwritten");
            if case == "route_revoked" {
                shared.write().tachi.endpoint = "http://127.0.0.1:9/mcp".into();
            }
            async move {
                Ok(RunResult {
                    state: canonical.state.clone(),
                    status: canonical,
                    task_state: None,
                    state_basis: None,
                    managed_run: None,
                    body: Some(
                        if case == "empty" {
                            "  "
                        } else {
                            "Recovered report"
                        }
                        .into(),
                    ),
                    truncated: false,
                })
            }
            .boxed()
        };
        let deps = SweepDeps {
            fetch_status: &fetch_status,
            fetch_result: Some(&fetch_result),
            send_continue: None,
            send_finish: None,
            continuation_resolver: None,
            authorize_source: None,
            memory: Some(&memory),
        };
        for _ in 0..3 {
            reconcile_with_deps(&shared, tmp.path(), &stop, &mut Rotation::default(), &deps)
                .await
                .unwrap();
        }
        let expected_calls = match case {
            "legacy" | "empty" | "route_revoked" | "result_unwritten" => 1,
            "wrong_dispatch" => 3,
            _ => 0,
        };
        assert_eq!(calls.load(Ordering::SeqCst), expected_calls, "{case}");
        assert_eq!(
            memory.episodes.lock().len(),
            usize::from(matches!(case, "legacy" | "existing" | "collision")),
            "{case}"
        );
        assert_eq!(
            memory.commit_calls.load(Ordering::SeqCst),
            usize::from(case == "legacy"),
            "{case}"
        );
        assert_eq!(
            delegation_rows(&tmp).len(),
            usize::from(case == "failed"),
            "legacy notice stays suppressed: {case}"
        );
        let receipt = backend
            .list_dispatch_bindings_page(0, 10)
            .unwrap()
            .remove(0)
            .terminal_digest;
        assert_eq!(
            receipt.as_deref(),
            match case {
                "legacy" | "existing" => Some("stored"),
                "empty" | "result_unwritten" => Some("empty:10"),
                _ => None,
            },
            "{case}"
        );
        if case == "empty" {
            revision.store(11, Ordering::SeqCst);
            reconcile_with_deps(&shared, tmp.path(), &stop, &mut Rotation::default(), &deps)
                .await
                .unwrap();
            assert_eq!(
                calls.load(Ordering::SeqCst),
                2,
                "empty result reconsidered only on new revision"
            );
        }
        if case == "existing" {
            assert_eq!(
                memory.episodes.lock()[0].summary,
                "Original retained report"
            );
        }
    }
}

#[tokio::test]
async fn production_start_uses_sse_hints_then_canonical_status_and_stops_both_workers() {
    use axum::Json;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Sse, sse::Event};
    use serde_json::{Value, json};
    use std::convert::Infallible;
    use std::time::Duration;

    const ANSWER: &str = "SQLite journal mode is WAL.";
    struct Fixture {
        stream: parking_lot::Mutex<Option<mpsc::Receiver<Event>>>,
        calls: mpsc::UnboundedSender<(String, Value)>,
        paused: AtomicBool,
    }

    async fn rpc(
        State(fixture): State<Arc<Fixture>>,
        Json(body): Json<Value>,
    ) -> axum::response::Response {
        let id = &body["id"];
        match body["method"].as_str() {
            Some("initialize") => (
                [("mcp-session-id", "fixture-session")],
                Json(json!({"jsonrpc":"2.0", "id":id, "result":{
                    "protocolVersion":"2025-11-25", "capabilities":{"tools":{}},
                    "serverInfo":{"name":"test-tachi","version":"1"}
                }})),
            )
                .into_response(),
            Some("notifications/initialized") => StatusCode::ACCEPTED.into_response(),
            Some("tools/call") => {
                assert_eq!(body["params"]["name"], "tachi_staff");
                let args = &body["params"]["arguments"];
                let action = args["action"].as_str().unwrap();
                fixture
                    .calls
                    .send((action.to_owned(), args.clone()))
                    .unwrap();
                let dispatch = args["dispatch_id"].as_str().unwrap();
                if dispatch == "disp-stall" {
                    return std::future::pending().await;
                }
                let status = if action == "continue" {
                    json!({"dispatch_id":dispatch, "state":"TASK_STATE_WORKING", "status_revision":8})
                } else if !fixture.paused.load(Ordering::SeqCst) {
                    json!({"dispatch_id":dispatch, "state":"TASK_STATE_WORKING", "status_revision":6})
                } else if dispatch == "disp-auth" {
                    json!({"dispatch_id":dispatch, "state":"TASK_STATE_AUTH_REQUIRED", "status_revision":7})
                } else {
                    json!({"dispatch_id":dispatch, "state":"TASK_STATE_INPUT_REQUIRED",
                           "status_revision":7, "read_projection":{"question":"Which SQLite journal mode?"}})
                };
                Json(json!({"jsonrpc":"2.0","id":id,"result":{
                    "content":[{"type":"text","text":status.to_string()}]
                }}))
                .into_response()
            }
            _ => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "Unexpected message, expect initialize request",
            )
                .into_response(),
        }
    }

    async fn events(State(fixture): State<Arc<Fixture>>, headers: HeaderMap) -> impl IntoResponse {
        assert_eq!(headers["mcp-session-id"], "fixture-session");
        assert_eq!(headers["mcp-protocol-version"], "2025-11-25");
        assert_eq!(headers["x-tachi-agent-identity"], "reiclaw:butler");
        assert_eq!(headers["x-tachi-profile"], "standard");
        assert_eq!(headers["x-tachi-project"], "fixture");
        fixture.calls.send(("sse".into(), Value::Null)).unwrap();
        let rx = fixture.stream.lock().take().unwrap();
        Sse::new(futures_util::StreamExt::map(
            tokio_stream::wrappers::ReceiverStream::new(rx),
            Ok::<_, Infallible>,
        ))
    }

    async fn model(State(fixture): State<Arc<Fixture>>, Json(body): Json<Value>) -> Json<Value> {
        assert_eq!(body["model"], "fixture-model");
        let input = body["input"].as_array().unwrap();
        let last_content = &input.last().unwrap()["content"];
        let raw_prompt = last_content
            .as_str()
            .or_else(|| last_content.as_array()?.last()?["text"].as_str())
            .unwrap();
        let prompt: Value = serde_json::from_str(raw_prompt).unwrap();
        assert_eq!(prompt["worker_question"], "Which SQLite journal mode?");
        assert!(
            prompt["grounded_facts"]
                .as_array()
                .unwrap()
                .contains(&json!(ANSWER))
        );
        fixture.calls.send(("model".into(), Value::Null)).unwrap();
        Json(json!({"output_text": ANSWER}))
    }

    fn hint(dispatch: &str) -> Event {
        Event::default().data(
            json!({
                "jsonrpc":"2.0",
                "method":"notifications/tasks",
                "params":{
                    "taskId":format!("tachi-result:{dispatch}:{}", "a".repeat(32)),
                    "status":"input_required",
                    "statusMessage":"Worker-controlled text must not reach the resolver."
                }
            })
            .to_string(),
        )
    }

    let (tmp, mut config) = fixture_config();
    let (event_tx, event_rx) = mpsc::channel(8);
    let (calls_tx, mut calls) = mpsc::unbounded_channel();
    let fixture = Arc::new(Fixture {
        stream: parking_lot::Mutex::new(Some(event_rx)),
        calls: calls_tx,
        paused: AtomicBool::new(false),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = axum::Router::new()
        .route(
            "/mcp",
            axum::routing::post(rpc)
                .get(events)
                .delete(|| async { StatusCode::NO_CONTENT }),
        )
        .route("/v1/responses", axum::routing::post(model))
        .with_state(Arc::clone(&fixture));
    let server = ::reiclaw_log::spawn!(async move { axum::serve(listener, router).await.unwrap() });

    config.config_path = tmp.path().join("config.toml");
    config.tachi.endpoint = format!("http://{addr}/mcp");
    config.tachi.project = Some("fixture".into());
    let agent = config.agents.get_mut("butler").unwrap();
    agent.model_provider = "openai.fixture".into();
    agent.risk_profile = "source-full".into();
    config.risk_profiles.insert(
        "source-full".into(),
        reiclaw_config::schema::RiskProfileConfig {
            level: reiclaw_config::autonomy::AutonomyLevel::Full,
            ..Default::default()
        },
    );
    config.providers.models.openai.insert(
        "fixture".into(),
        reiclaw_config::schema::OpenAIModelProviderConfig {
            base: reiclaw_config::schema::ModelProviderConfig {
                model: Some("fixture-model".into()),
                uri: Some(format!("http://{addr}/v1")),
                api_key: Some("fixture-api-key".into()),
                ..Default::default()
            },
        },
    );
    let store = SqliteSessionBackend::new(tmp.path()).unwrap();
    let identity = reiclaw_memory::companion::resolve_or_mint_agent_identity(
        &config.companion_memory.resolved_store_dir(tmp.path()),
        "butler",
    )
    .unwrap();
    let subject = "cd".repeat(32);
    let origin = DelegationOrigin {
        session_key: "gw_authorized".into(),
        scope: DelegationOriginScope::SessionFacts {
            operator_subject: subject.clone(),
            agent_id: identity.as_str().into(),
            memory_session_id: None,
        },
    };
    let fingerprint = route_fingerprint(&config.tachi, "butler");
    store
        .set_session_agent_alias(&origin.session_key, "butler")
        .unwrap();
    store
        .append(
            &origin.session_key,
            &reiclaw_api::model_provider::ChatMessage::user(ANSWER),
        )
        .unwrap();
    for dispatch in ["disp-grounded", "disp-auth"] {
        store
            .claim_delegation_request_with_origin(
                "butler",
                dispatch,
                "digest",
                &fingerprint,
                Some(&origin),
            )
            .unwrap();
        store
            .bind_delegation_request("butler", dispatch, "digest", &fingerprint, dispatch)
            .unwrap();
    }

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let task = start(
        Arc::new(RwLock::new(config)),
        Arc::new(reiclaw_runtime::security::pairing::PairingGuard::new(
            true,
            &[subject],
        )),
        Arc::new(reiclaw_memory::NoneMemory::new("none")),
        shutdown_rx,
    );
    let mut initial = std::collections::HashSet::new();
    for _ in 0..3 {
        let (kind, args) = tokio::time::timeout(Duration::from_secs(5), calls.recv())
            .await
            .unwrap()
            .unwrap();
        initial.insert((kind, args["dispatch_id"].as_str().map(str::to_owned)));
    }
    assert_eq!(
        initial,
        [
            ("sse".into(), None),
            ("status".into(), Some("disp-grounded".into())),
            ("status".into(), Some("disp-auth".into())),
        ]
        .into()
    );

    fixture.paused.store(true, Ordering::SeqCst);
    event_tx.send(hint("disp-grounded")).await.unwrap();
    for expected in ["status", "model", "continue"] {
        let (kind, args) = tokio::time::timeout(Duration::from_secs(5), calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kind, expected);
        if kind == "continue" {
            assert_eq!(args["dispatch_id"], "disp-grounded");
            assert_eq!(args["expected_status_revision"], 7);
            assert_eq!(args["task"], ANSWER);
        }
    }

    // A later hint only wakes its own binding. The SSE status still claims
    // input_required while canonical Staff status refuses on AUTH_REQUIRED.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    event_tx.send(hint("disp-auth")).await.unwrap();
    let (kind, args) = tokio::time::timeout(Duration::from_secs(5), calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kind, "status");
    assert_eq!(args["dispatch_id"], "disp-auth");
    let outbox = BridgeOutbox::shared(tmp.path()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            assert!(
                calls.try_recv().is_err(),
                "AUTH_REQUIRED reached model or mutation"
            );
            if outbox.pending("tg", 0, 100).unwrap().iter().any(|item| {
                item.source_kind == DELEGATION
                    && item.source_id == "butler\u{1f}disp-auth"
                    && item.event_id == destination_event_id("input_required:7", None)
                    && item.content.contains("AUTH_REQUIRED")
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    store
        .claim_delegation_request("butler", "disp-stall", "digest", &fingerprint)
        .unwrap();
    store
        .bind_delegation_request("butler", "disp-stall", "digest", &fingerprint, "disp-stall")
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    event_tx.send(hint("disp-stall")).await.unwrap();
    let (kind, args) = tokio::time::timeout(Duration::from_secs(5), calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kind, "status");
    assert_eq!(args["dispatch_id"], "disp-stall");
    shutdown_tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(3), task.stop.cancelled())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), task.shutdown())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), event_tx.closed())
        .await
        .unwrap();
    server.abort();
}
