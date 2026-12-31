use super::*;
use futures_lite::future::block_on;
use std::{
    fs::{self, Permissions},
    os::unix::fs::{PermissionsExt, symlink},
};
use tempfile::TempDir;

const DEMO: &str = "https://hooks.slack.com/services/T_DEMO/B_DEMO/test-only-placeholder";

fn temp() -> TempDir {
    let tmp = tempfile::tempdir().unwrap();
    fs::set_permissions(tmp.path(), Permissions::from_mode(0o700)).unwrap();
    tmp
}
fn save(revision: u64, value: &str, filters: Vec<Filter>) -> Edit {
    Edit {
        channel: Channel::Slack,
        revision,
        operation: Operation::Save {
            value: Zeroizing::new(value.to_owned()),
            filters,
        },
    }
}

#[test]
fn changes_are_private_persistent_and_reject_stale_or_invalid_edits() {
    let dir = temp();
    let root = dir.path();
    let file = root.join("settings.json");
    let s = Settings::open(root.to_owned());
    assert!(!s.active());
    assert!(!file.exists());
    let apply = |edit| block_on(s.apply(edit));
    assert!(apply(save(0, "", vec![Filter::Button])).is_err());
    assert!(apply(save(0, DEMO, vec![])).is_err());
    assert!(!file.exists());
    apply(save(0, DEMO, vec![Filter::Button, Filter::Rules])).unwrap();
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(s.view().rule_channels(), vec![Channel::Slack]);
    assert_eq!(s.slack.pending(), 0);
    let saved = fs::read(&file).unwrap();
    let rev = s.view().slack.revision;
    assert_ne!(rev, 0);
    s.slack.dropped.set(2);
    apply(save(rev, "", vec![Filter::Button, Filter::Rules])).unwrap();
    assert_eq!(s.view().slack.revision, rev);
    assert_eq!(s.view().slack.dropped, 2);
    assert_eq!(apply(save(0, DEMO, vec![Filter::Online])), Err(STALE));
    assert!(apply(save(rev, "https://invalid.example", vec![Filter::Online])).is_err());
    assert!(fs::read(&file).unwrap() == saved);
    apply(save(rev, "", vec![Filter::Power])).unwrap();
    assert_eq!(s.view().rule_channels(), vec![]);
    let loaded = Settings::open(root.to_owned());
    assert!(loaded.active());
    assert_eq!(loaded.view().slack.filters, vec![Filter::Power]);
    assert_eq!(
        loaded
            .config
            .borrow()
            .as_ref()
            .unwrap()
            .slack
            .as_ref()
            .unwrap()
            .value
            .as_str(),
        DEMO
    );
    let change = |operation| Edit {
        channel: Channel::Slack,
        revision: s.view().slack.revision,
        operation,
    };
    apply(change(Operation::Pause)).unwrap();
    assert!(!s.active());
    let old = Edit {
        channel: Channel::Slack,
        revision: loaded.view().slack.revision,
        operation: Operation::Remove,
    };
    assert_eq!(block_on(loaded.apply(old)), Err(STALE));
    assert!(apply(change(Operation::Test)).is_err());
    let revision = s.view().slack.revision;
    apply(save(revision, "", vec![Filter::Rules])).unwrap();
    assert!(!s.active());
    apply(change(Operation::Resume)).unwrap();
    assert!(s.active());
    apply(change(Operation::Remove)).unwrap();
    assert!(!s.active());
    assert!(
        !fs::read_to_string(file)
            .unwrap()
            .contains("test-only-placeholder")
    );
    assert!(!Settings::open(root.to_owned()).view().slack.configured());
}

#[test]
fn malformed_or_exposed_files_disable_delivery_and_are_not_overwritten() {
    let dir = temp();
    let file = dir.path().join("settings.json");
    let load = || Settings::open(dir.path().to_owned());
    let check = || {
        let s = load();
        assert!(!s.active() && s.view().error);
        assert_eq!(
            block_on(s.apply(save(0, DEMO, vec![Filter::Power]))),
            Err(UNAVAILABLE)
        );
    };
    fs::write(&file, b"{broken").unwrap();
    fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    check();
    assert_eq!(fs::read(&file).unwrap(), b"{broken");
    fs::remove_file(&file).unwrap();
    block_on(load().apply(save(0, DEMO, vec![Filter::Button]))).unwrap();
    fs::set_permissions(&file, Permissions::from_mode(0o640)).unwrap();
    check();
    fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    let backup = dir.path().join("copy");
    fs::rename(&file, &backup).unwrap();
    symlink(&backup, &file).unwrap();
    check();
    fs::remove_file(&file).unwrap();
    fs::hard_link(&backup, &file).unwrap();
    check();
    fs::remove_file(&file).unwrap();
    fs::write(&file, vec![b' '; 17000]).unwrap();
    fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    check();
}

#[test]
fn script_test_requires_a_saved_path_and_is_one_json_line() {
    let dir = temp();
    let s = Settings::open(dir.path().to_owned());
    let root = dir.path().join("scripts");
    let output = root.join("log");
    let file = root.join("notify");
    fs::write(&file, b"#!/bin/sh\ncat >> log\n").unwrap();
    fs::set_permissions(&file, Permissions::from_mode(0o700)).unwrap();
    let configure = |value: &str| Edit {
        channel: Channel::Script,
        revision: 0,
        operation: Operation::Save {
            value: Zeroizing::new(value.to_string()),
            filters: vec![Filter::Rules],
        },
    };
    let test = || Edit {
        channel: Channel::Script,
        revision: s.view().script.revision,
        operation: Operation::Test,
    };
    block_on(async {
        assert!(s.apply(test()).await.is_err());
        assert!(s.apply(configure("/bin/sh")).await.is_err());
        s.apply(configure("notify")).await.unwrap();
        assert_eq!(s.view().script_path, file.to_str().unwrap());
        assert!(!output.exists());
        assert_eq!(s.view().rule_channels(), vec![Channel::Script]);
        let scenario = async {
            s.apply(test()).await.unwrap();
            assert_eq!(s.view().script.last.unwrap().outcome, Ok(()));
            let text = fs::read_to_string(&output).unwrap();
            assert_eq!(text.lines().count(), 1);
            let payload: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(payload["event"], "test");
            assert!(payload.get("node").is_none());
            assert!(!text.contains("services/") && !text.contains("notify"));
            fs::remove_file(file).unwrap();
            assert!(s.apply(test()).await.is_err());
            assert!(s.view().script.last.unwrap().outcome.is_err());
            s.apply(Edit {
                operation: Operation::Pause,
                ..test()
            })
            .await
            .unwrap();
            assert!(!s.active());
            assert!(
                s.apply(Edit {
                    operation: Operation::Resume,
                    ..test()
                })
                .await
                .is_err()
            );
            s.apply(Edit {
                operation: Operation::Remove,
                ..test()
            })
            .await
            .unwrap();
            assert!(!s.view().script.configured());
            Ok(())
        };
        let timeout = async {
            async_io::Timer::after(std::time::Duration::from_secs(4)).await;
            anyhow::bail!("fixture did not finish")
        };
        futures_lite::future::or(
            s.run(&|| Ok(vec![])),
            futures_lite::future::or(scenario, timeout),
        )
        .await
        .unwrap();
    });
}
