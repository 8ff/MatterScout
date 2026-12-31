use super::*;
use std::{
    fs::{self, Permissions},
    os::unix::fs::{PermissionsExt, symlink},
};

fn setup() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();
    let store = Store::new(dir.path());
    (dir, store)
}

fn signed_in(store: &Store) -> Digest {
    let code = store.challenge().unwrap();
    let cookie = store.login(&code).unwrap().unwrap();
    cookie_hash(&cookie)
}

#[test]
fn owner_has_to_issue_a_single_use_code_and_can_replace_it() {
    let (dir, store) = setup();
    assert!(store.login("no code").unwrap().is_none());
    assert!(!dir.path().join("access.json").exists());
    let first = store.challenge().unwrap();
    let second = store.challenge().unwrap();
    assert!(store.login(&first).unwrap().is_none());
    assert_eq!(second.len(), 14);
    let from_copy = second.to_ascii_lowercase().replace('-', " ");
    let cookie = store.login(&from_copy).unwrap().unwrap();
    assert!(store.login(&second).unwrap().is_none());
    let hash = cookie_hash(&cookie);
    assert!(Store::new(dir.path()).session(&hash).unwrap().is_some());
    assert!(!store.authorized(&bearer_hash(&cookie).unwrap()).unwrap());
    let path = dir.path().join("access.json");
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let raw = fs::read_to_string(&path).unwrap();
    assert!(!raw.contains(first.as_str()) && !raw.contains(second.as_str()));
    assert!(!raw.contains(cookie.as_str()));
    let other = signed_in(&store);
    store.logout(&hash).unwrap();
    assert!(store.session(&hash).unwrap().is_none());
    assert!(store.session(&other).unwrap().is_some());
}

#[test]
fn wrong_attempt_budget_and_fixed_expiry_survive_reloads() {
    let (dir, store) = setup();
    let code = store.challenge().unwrap();
    for _ in 0..TRIES {
        assert!(Store::new(dir.path()).login("incorrect").unwrap().is_none());
    }
    assert!(store.login(&code).unwrap().is_none());
    let hash = signed_in(&store);
    let later = store.challenge().unwrap();
    store
        .edit(|data, now| {
            data.sessions[0].issued = now - SESSION_SECONDS;
            data.code.as_mut().unwrap().issued = now - CODE_SECONDS;
            Ok(())
        })
        .unwrap();
    assert!(store.session(&hash).unwrap().is_none());
    assert!(store.login(&later).unwrap().is_none());
    assert!(!fresh(100, 99, CODE_SECONDS));
    assert!(fresh(100, 100 + CODE_SECONDS - 1, CODE_SECONDS));
    assert!(!fresh(100, 100 + CODE_SECONDS, CODE_SECONDS));
}

#[test]
fn concurrent_submissions_cannot_both_consume_one_code() {
    let (_dir, store) = setup();
    let code = store.challenge().unwrap();
    std::thread::scope(|scope| {
        let threads = (0..8)
            .map(|_| scope.spawn(|| store.login(&code).unwrap().is_some()))
            .collect::<Vec<_>>();
        let count = threads
            .into_iter()
            .map(|t| usize::from(t.join().unwrap()))
            .sum::<usize>();
        assert_eq!(count, 1);
    });
    assert_eq!(store.load().unwrap().sessions.len(), 1);
}

#[test]
fn keys_are_independent_of_sessions_and_stale_forms_cannot_create_more() {
    let (dir, store) = setup();
    let session = signed_in(&store);
    let revision = store.session(&session).unwrap().unwrap().revision;
    let first = store.create(&session, revision, "  Desk  ").unwrap();
    let first_hash = bearer_hash(&first).unwrap();
    assert!(store.authorized(&first_hash).unwrap());
    assert!(store.session(&cookie_hash(&first)).unwrap().is_none());
    assert!(store.create(&session, revision, "duplicate form").is_err());
    let view = store.session(&session).unwrap().unwrap();
    assert_eq!(view.agents.len(), 1);
    assert_eq!(view.agents[0].name, "Desk");
    let second = store.create(&session, view.revision, "").unwrap();
    let second_hash = bearer_hash(&second).unwrap();
    let saved = fs::read_to_string(dir.path().join("access.json")).unwrap();
    assert!(!saved.contains(first.as_str()) && !saved.contains(second.as_str()));
    let owner = signed_in(&store);
    store.logout(&session).unwrap();
    let id = &view.agents[0].id;
    assert!(store.revoke(&session, id).is_err());
    assert!(
        store
            .create(&session, store.load().unwrap().revision, "test")
            .is_err()
    );
    assert!(store.authorized(&first_hash).unwrap());
    store.revoke(&owner, id).unwrap();
    assert!(!Store::new(dir.path()).authorized(&first_hash).unwrap());
    assert!(store.authorized(&second_hash).unwrap());
}

#[test]
fn bounded_keys_and_sessions_have_predictable_limits() {
    let (_dir, store) = setup();
    let oldest = signed_in(&store);
    let mut newest = oldest;
    for _ in 0..LIMIT {
        newest = signed_in(&store);
    }
    assert!(store.session(&oldest).unwrap().is_none());
    assert!(store.session(&newest).unwrap().is_some());
    let mut data = Data::default();
    let key = random_secret("mgw_");
    let padded = format!("{}=", "A".repeat(43));
    assert!(bearer_hash(&padded).is_some());
    assert!(bearer_hash(&padded) != bearer_hash(padded.trim_end_matches('=')));
    assert!(bearer_hash(&format!("{padded}more")).is_none());
    assert!(bearer_hash(&format!("{padded}==")).is_none());
    for bad in ["example\n", "a\tb", &"a".repeat(MAX_NAME + 1)] {
        assert!(data.add(bad, &key).is_err());
    }
    for bad in ["short", &"z".repeat(129), &"hello ".repeat(9)] {
        assert!(data.add("example", bad).is_err());
    }
    data.add("one", &key).unwrap();
    assert!(data.add("again", &key).is_err());
    for _ in 1..LIMIT {
        data.add("", &random_secret("mgw_")).unwrap();
    }
    assert!(data.add("", &random_secret("mgw_")).is_err());
    data.validate().unwrap();
}

#[test]
fn unsafe_or_invalid_storage_fails_closed_without_overwriting_anything() {
    let (dir, store) = setup();
    let path = dir.path().join("access.json");
    let browser = signed_in(&store);
    let key = store.create(&browser, 0, "desk").unwrap();
    let digest = bearer_hash(&key).unwrap();
    let closed = || {
        assert!(store.session(&browser).is_err());
        assert!(store.authorized(&digest).is_err());
        assert!(store.challenge().is_err());
    };
    fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
    closed();
    fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(dir.path(), Permissions::from_mode(0o755)).unwrap();
    closed();
    fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();
    let other = dir.path().join("other");
    fs::hard_link(&path, &other).unwrap();
    closed();
    fs::remove_file(&path).unwrap();
    symlink(&other, &path).unwrap();
    closed();
    fs::remove_file(&path).unwrap();
    fs::rename(&other, &path).unwrap();
    let mut bad = store.load().unwrap();
    bad.schema = 2;
    fs::write(&path, serde_json::to_vec(&bad).unwrap()).unwrap();
    closed();
    fs::write(&path, "invalid").unwrap();
    closed();
    assert_eq!(fs::read_to_string(&path).unwrap(), "invalid");
}

fn ticket(link: &str) -> Digest {
    let (url, code) = link.split_once('#').unwrap();
    assert_eq!(url, GUIDE_URL);
    invite_hash(code).unwrap()
}

#[test]
fn only_one_claimant_gets_access_and_the_original_id_revokes_it() {
    let (dir, store) = setup();
    let session = signed_in(&store);
    let link = store.invite(&session, 0, "Helper").unwrap();
    let hash = ticket(&link);
    let saved = || fs::read_to_string(dir.path().join("access.json")).unwrap();
    assert!(!saved().contains(link.split_once('#').unwrap().1));
    let view = store.session(&session).unwrap().unwrap();
    assert!(view.agents[0].grant.pending());
    let id = &view.agents[0].id;
    assert!(!store.authorized(&hash).unwrap());
    assert!(store.invite(&session, 0, "repeat").is_err());
    let winners = std::thread::scope(|scope| {
        let threads = (0..8)
            .map(|_| scope.spawn(|| Store::new(dir.path()).claim(&hash).unwrap()))
            .collect::<Vec<_>>();
        threads
            .into_iter()
            .filter_map(|t| t.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(winners.len(), 1);
    assert!(!saved().contains(winners[0].as_str()));
    let access = bearer_hash(&winners[0]).unwrap();
    assert!(Store::new(dir.path()).authorized(&access).unwrap());
    assert!(store.claim(&hash).unwrap().is_none());
    assert!(store.session(&cookie_hash(&winners[0])).unwrap().is_none());
    let after = store.session(&session).unwrap().unwrap();
    assert_eq!(after.agents[0].id, *id);
    assert_eq!(after.agents[0].name, "Helper");
    assert!(matches!(after.agents[0].grant, Grant::Temporary { .. }));
    store.revoke(&session, id).unwrap();
    assert!(!store.authorized(&access).unwrap());
    assert!(
        store
            .edit(|data, _| data.add("Permanent", &winners[0]))
            .is_err()
    );
    assert!(store.claim(&hash).unwrap().is_none());
}

#[test]
fn expired_unused_revoked_and_claimed_grants_leave_existing_access_alone() {
    let (dir, store) = setup();
    let session = signed_in(&store);
    let legacy = store.create(&session, 0, "Existing client").unwrap();
    let legacy_hash = bearer_hash(&legacy).unwrap();
    let file = dir.path().join("access.json");
    let before: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    // Old files have no grant field. They remain usable without migration.
    assert!(before["agents"][0].get("grant").is_none());
    let issue = || {
        ticket(
            &store
                .invite(&session, store.load().unwrap().revision, "One task")
                .unwrap(),
        )
    };
    let cancelled = issue();
    let id = store.load().unwrap().agents[1].id.clone();
    store.revoke(&session, &id).unwrap();
    assert!(store.claim(&cancelled).unwrap().is_none());
    let unused = issue();
    let next = issue();
    let active = store.claim(&next).unwrap().unwrap();
    let active_hash = bearer_hash(&active).unwrap();
    store
        .edit(|data, now| {
            data.agents[1].grant = Grant::Invite {
                issued: now - INVITE_SECONDS,
            };
            data.agents[2].grant = Grant::Temporary {
                issued: now - TEMP_SECONDS,
            };
            Ok(())
        })
        .unwrap();
    assert!(!Store::new(dir.path()).authorized(&active_hash).unwrap());
    assert!(store.claim(&unused).unwrap().is_none());
    assert!(store.claim(&next).unwrap().is_none());
    assert!(store.authorized(&legacy_hash).unwrap());
    let after = store.session(&session).unwrap().unwrap();
    assert_eq!(after.agents.len(), 1);
    assert!(after.agents[0].grant.permanent());
    let after: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert!(before["sessions"] == after["sessions"]);
    assert!(before["agents"] == after["agents"]);
}

#[test]
fn invite_and_temporary_access_have_separate_fixed_deadlines() {
    let issued = 1_000_000;
    for (grant, duration) in [
        (Grant::Invite { issued }, 600),
        (Grant::Temporary { issued }, 1800),
    ] {
        assert!(!grant.valid(issued - 1));
        assert!(grant.valid(issued));
        assert!(grant.valid(issued + duration - 1));
        assert!(!grant.valid(issued + duration));
    }
    let (_dir, store) = setup();
    let session = signed_in(&store);
    let link = store.invite(&session, 0, "").unwrap();
    let secret = link.split_once('#').unwrap().1;
    assert!(store.edit(|data, _| data.add("Reuse", secret)).is_err());
    store.logout(&session).unwrap();
    assert!(
        store
            .invite(&session, store.load().unwrap().revision, "again")
            .is_err()
    );
    // An agent stays independent of the owner's browser.
    assert!(store.claim(&ticket(&link)).unwrap().is_some());
}
