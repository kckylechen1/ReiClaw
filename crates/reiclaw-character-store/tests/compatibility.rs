use reiclaw_character::{
    affect::{AffectMode, AffectState},
    user_model::ApplicabilityContext,
};
use reiclaw_character_store::{soul::*, *};
use rusqlite::Connection;
use std::sync::{Arc, Barrier};
use tempfile::tempdir;

#[test]
fn existing_soul_keeps_history_and_owner_cas() {
    let dir = tempdir().unwrap();
    let db = Connection::open(dir.path().join("soul.db")).unwrap();
    db.execute_batch(include_str!("soul_profile.sql")).unwrap();
    db.execute_batch(
        r#"INSERT INTO soul_revisions(agent,layer,revision,source,body,created_at_unix)
 VALUES ('nova','identity',7,'owner','{"name":"Nova"}',100);"#,
    )
    .unwrap();
    let store = CharacterStore::open_dir(dir.path()).unwrap();
    let profile = store.load_profile("nova", 101).unwrap();
    let identity = profile.identity.unwrap();
    assert_eq!(identity.value.name, "Nova");
    assert_eq!(identity.revision, 7);
    let soul = &store.soul;
    assert!(
        soul.set_identity("nova", identity.value.clone(), 6, 102)
            .is_err()
    );
    assert_eq!(
        soul.set_identity("nova", identity.value, 7, 102)
            .unwrap()
            .revision,
        8
    );
    let proposal = NewSoulProposal {
        layer: SoulProposalLayer::Principles,
        proposal: "Ask before interrupting.".into(),
        rationale: "Protect focus.".into(),
        ..Default::default()
    };
    let SoulProposalOutcome::Recorded { id } = soul.submit_proposal("nova", proposal, 103).unwrap()
    else {
        panic!()
    };
    assert_eq!(soul.profile("nova").unwrap().principles, profile.principles);
    assert_eq!(
        soul.resolve_proposal(
            "nova",
            id,
            SoulProposalResolution::Accepted,
            None,
            None,
            104
        )
        .unwrap(),
        Some(2)
    );
    assert!(soul.proposals("nova", true).unwrap().is_empty());
    assert!(db.execute("DELETE FROM soul_revisions", []).is_err());
    let anchor = soul.set_anchor_to_current("nova", 0, 0, 105).unwrap();
    assert_eq!(soul.anchor("nova").unwrap(), anchor);
}
#[test]
fn existing_user_model_only_projects_current_confirmed_heads_in_scope() {
    let dir = tempdir().unwrap();
    let db = Connection::open(dir.path().join("user_model.db")).unwrap();
    db.execute_batch(include_str!("user_model.sql")).unwrap();
    for (id, key, scope, authority, start, end, previous) in [
        ("g", "g", "global", "owner_authored", 0, None, None),
        ("a", "a", "agent:nova", "owner_ratified", 0, None, None),
        ("b", "b", "agent:other", "owner_ratified", 0, None, None),
        ("c", "c", "channel:web", "owner_authored", 0, None, None),
        (
            "s",
            "s",
            "session:one",
            "owner_ratified",
            10,
            Some(20),
            None,
        ),
        ("shadow", "s", "global", "owner_authored", 0, None, None),
        ("x", "x", "global", "observed", 0, None, None),
        (
            "future",
            "future",
            "global",
            "owner_authored",
            11,
            None,
            None,
        ),
        (
            "expired",
            "expired",
            "global",
            "owner_authored",
            0,
            Some(10),
            None,
        ),
        ("old", "old", "global", "owner_authored", 0, None, None),
        (
            "new",
            "new",
            "global",
            "owner_ratified",
            1,
            None,
            Some("old"),
        ),
    ] {
        db.execute(
            "INSERT INTO user_model_revisions VALUES(?1,?2,'preference',?1,?3,?4,?5,?6,?7,NULL,?6)",
            rusqlite::params![id, key, scope, authority, previous, start, end],
        )
        .unwrap();
    }
    let store = CharacterStore::open_dir(dir.path()).unwrap();
    let ctx = ApplicabilityContext::new("nova", "web", "one");
    let rows = store.applicable(&ctx, 10).unwrap();
    assert_eq!(
        rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["s", "c", "a", "new", "g"]
    );
    let candidate = Candidate {
        kind: UserModelKind::Goal,
        semantic_key: "goal".into(),
        scope: "global".into(),
        statement: "Learn Rust".into(),
    };
    for accept in [false, true] {
        let id = store.submit_candidate(&candidate, 10).unwrap();
        assert_eq!(store.applicable(&ctx, 10).unwrap(), rows);
        assert_eq!(
            store.review_candidate(&id, accept, 10).unwrap().is_some(),
            accept
        );
        assert!(store.review_candidate(&id, true, 10).is_err());
    }
    assert_eq!(store.applicable(&ctx, 10).unwrap().len(), 6);
    assert_eq!(store.counts().unwrap()["user_model_review_receipts"], 2);
}
#[test]
fn rename_and_retirement_preserve_the_v1_contract() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("agent-identity.json");
    let id = uuid::Uuid::new_v4().to_string();
    std::fs::write(
        &file,
        serde_json::json!({"version":1,"agents":{"old":id}}).to_string(),
    )
    .unwrap();
    let ids = AgentIdentityStore::new(dir.path());
    assert_eq!(ids.resolve_or_mint("old").unwrap(), id);
    ids.rename_alias("old", "new").unwrap();
    assert_eq!(ids.peek("new").unwrap(), Some(id.clone()));
    ids.invalidate_alias("old").unwrap();
    assert_ne!(ids.resolve_or_mint("old").unwrap(), id);
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!(data["version"], 1);
    assert_eq!(data["agents"]["new"], id);
}
#[test]
fn independent_writers_cannot_lose_updates() {
    let dir = tempdir().unwrap();
    let key = SessionKey {
        character: CharacterKey {
            owner_id: "default".into(),
            agent_id: "same".into(),
        },
        session_id: "chat".into(),
    };
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|i| {
            let store = CharacterStore::open_dir(dir.path()).unwrap();
            let key = key.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                store.compare_and_set(&key, 0, &AffectState::initial(AffectMode::Companion, i), i)
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| matches!(r, Ok(1))).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Err(Error::Conflict)))
            .count(),
        1
    );
}
