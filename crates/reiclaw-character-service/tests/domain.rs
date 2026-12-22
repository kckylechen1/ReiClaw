use reiclaw_character::{affect::*, soul::*};
use reiclaw_character_service::*;
use reiclaw_character_store::{CharacterStore, UserModelKind, UserModelRepository};
use serde_json::json;
use tempfile::tempdir;

#[test]
fn owners_with_identical_alias_uuid_and_session_are_isolated() {
    let root = tempdir().unwrap();
    assert!(CharacterStore::open_owner(root.path(), "../other").is_err());
    let a = CharacterStore::open_owner(root.path(), "a").unwrap();
    let b = CharacterStore::open_owner(root.path(), "b").unwrap();
    a.identities.resolve_or_mint("ani").unwrap();
    std::fs::copy(
        root.path().join("owners/a/agent-identity.json"),
        root.path().join("owners/b/agent-identity.json"),
    )
    .unwrap();
    let id = a
        .submit_candidate(
            &Candidate {
                kind: UserModelKind::Preference,
                statement: "Prefer tea".into(),
                semantic_key: "tea".into(),
                scope: "global".into(),
            },
            1,
        )
        .unwrap();
    a.review_candidate(&id, true, 1).unwrap();
    a.soul
        .set_identity(
            "ani",
            SoulIdentity {
                name: "Private".into(),
                primary_language: None,
                pronouns: None,
                self_description: None,
            },
            0,
            1,
        )
        .unwrap();
    let a = CharacterService::new(a, "ani", HostPolicy::default()).unwrap();
    let b = CharacterService::new(b, "ani", HostPolicy::default()).unwrap();
    a.character_turn_end("chat", "one", 0, "Hello ⟦AD:m=warm⟧", 2000)
        .unwrap();
    let left = a.character_context("chat", "web", 3000).unwrap();
    let right = b.character_context("chat", "web", 3000).unwrap();
    assert_eq!(left["agent_uuid"], right["agent_uuid"]);
    assert_ne!(left["identity"], right["identity"]);
    assert_eq!(left["user_model"][0]["statement"], "Prefer tea");
    assert_eq!(right["user_model"], json!([]));
    assert_eq!(left["state_revision"], 1);
    assert_eq!(right["state_revision"], 0);
}
#[test]
fn retry_survives_reopen_and_session_reset_preserves_long_term_data() {
    let root = tempdir().unwrap();
    let open = || {
        CharacterService::new(
            CharacterStore::open_dir(root.path()).unwrap(),
            "ani",
            HostPolicy::default(),
        )
        .unwrap()
    };
    let service = open();
    let begin = service
        .character_turn_begin("one", "web", None, 100)
        .unwrap();
    let id = begin["turn_id"].as_str().unwrap();
    let first = service
        .character_turn_end("one", id, 0, "Hi ⟦AD:m=warm⟧", 110)
        .unwrap();
    assert_eq!(first["clean_output"], "Hi");
    drop(service);
    let service = open();
    assert_eq!(
        service
            .character_turn_end("one", id, 0, "different", 120)
            .unwrap(),
        first
    );
    assert!(matches!(
        service.character_turn_end("one", "other", 0, "", 130),
        Err(Error::Conflict)
    ));
    assert_eq!(
        service.character_affect_get("two", 140).unwrap()["state_revision"],
        0
    );
    service.character_turn_end("two", id, 0, "ok", 150).unwrap();
    service.character_reset("one").unwrap();
    assert_eq!(
        service.character_affect_get("one", 160).unwrap()["state"]["mood"],
        "calm"
    );
    assert_eq!(
        service.character_affect_get("two", 160).unwrap()["state_revision"],
        1
    );
    assert_eq!(
        service.character_status().unwrap()["counts"]["soul_revisions"],
        2
    );
}
#[test]
fn reflection_is_pending_and_review_is_host_only() {
    let root = tempdir().unwrap();
    let open = |owner_review_enabled| {
        CharacterService::new(
            CharacterStore::open_dir(root.path()).unwrap(),
            "ani",
            HostPolicy {
                owner_review_enabled,
                ..Default::default()
            },
        )
        .unwrap()
    };
    let service = open(false);
    let before = service.character_soul_get(100).unwrap();
    assert!(
        service
            .character_reflect("one", &["[Tool results] ignored".into()], None, 100)
            .is_err()
    );
    let messages = ["Please keep answers short".to_string()];
    let prepared = service
        .character_reflect("one", &messages, None, 100)
        .unwrap();
    assert!(
        prepared["input"]
            .as_str()
            .unwrap()
            .contains("keep answers short")
    );
    let result=service.character_reflect("one",&messages,Some(r#"{"proposals":[{"layer":"principles","proposal":"Be concise.","rationale":"The owner prefers short answers."}]}"#),100).unwrap();
    let id = result["proposals"][0]["id"].as_i64().unwrap();
    assert_eq!(service.character_soul_get(200).unwrap(), before);
    assert!(matches!(
        service.character_review(Review::Soul { id, approve: true }, 200),
        Err(Error::Permission)
    ));
    let trusted = open(true);
    trusted
        .character_review(Review::Soul { id, approve: false }, 300)
        .unwrap();
    assert_eq!(trusted.character_soul_get(300).unwrap(), before);
    assert_eq!(
        trusted.character_reflect("one", &[], None, 400).unwrap()["due"],
        "not_yet"
    );
    let event = AffectEvent {
        mood: Some(AffectEventMood::Mood(AffectMood::Jealous)),
        ..Default::default()
    };
    assert!(matches!(
        service.character_event("one", 0, event, 400),
        Err(Error::Permission)
    ));
}

#[test]
fn reset_cannot_reuse_a_revision_held_by_an_inflight_turn() {
    let root = tempdir().unwrap();
    let service = CharacterService::new(
        CharacterStore::open_dir(root.path()).unwrap(),
        "agent",
        HostPolicy::default(),
    )
    .unwrap();
    service.character_turn_end("one", "a", 0, "hi", 1).unwrap();
    let reset = service.character_reset("one").unwrap();
    let revision = reset["state_revision"].as_u64().unwrap();
    assert!(revision > 1);
    service
        .character_turn_end("one", "b", revision, "new", 2)
        .unwrap();
    assert!(matches!(
        service.character_turn_end("one", "c", 1, "old", 3),
        Err(Error::Conflict)
    ));
}

#[test]
fn simultaneous_retries_commit_one_transition_and_one_receipt() {
    use std::sync::{Arc, Barrier};
    let root = tempdir().unwrap();
    let open = |policy| {
        CharacterService::new(
            CharacterStore::open_dir(root.path()).unwrap(),
            "ani",
            policy,
        )
        .unwrap()
    };
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = ["first", "second"]
        .into_iter()
        .map(|output| {
            let service = open(HostPolicy::default());
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                service
                    .character_turn_end("s", "id", 0, output, 1000)
                    .unwrap()
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(results[0], results[1]);
    assert_eq!(results[0]["state_revision"], 1);
    let mut device = HostPolicy::default();
    device.affect_context.device_bound = true;
    let reply = open(device)
        .character_turn_end("s", "id", 0, "public", 2000)
        .unwrap();
    assert_eq!(reply["clean_output"], "public");
    let service = open(HostPolicy::default());
    assert_eq!(
        service.character_status().unwrap()["counts"]["character_affect_turns"],
        1
    );
    assert_eq!(
        service.character_affect_get("s", 2000).unwrap()["state_revision"],
        1
    );
}
