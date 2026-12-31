use super::*;
use std::num::NonZeroU8;

const PLUG: Target = Target {
    node: 4,
    endpoint: 1,
};
const SENSOR: Target = Target {
    node: 5,
    endpoint: 2,
};
const LINK: Rule = Rule::Motion {
    revision: 0,
    sensor: SENSOR,
    target: PLUG,
    off_delay_secs: 90,
};

fn node(id: u64, paths: &[&str]) -> Node {
    Node {
        id,
        vendor: 0x117c,
        product: 3,
        name: "fixture".into(),
        paths: paths.iter().map(|s| s.to_string()).collect(),
        device_index: NonZeroU8::new(2),
        pending_index: None,
    }
}

fn outlet(on: bool) -> Event {
    Event::Ready {
        node: 4,
        path: Path::Power(1),
        initial: Some(Value::Power(on)),
    }
}
fn motion(occupied: bool) -> Event {
    Event::Ready {
        node: 5,
        path: Path::Motion(2),
        initial: Some(Value::Motion(occupied)),
    }
}

// The loopback accessory provides a real outlet, button and motion sensor.
// Inject only the contact's subscription reports at the gateway boundary.
const DOOR: Target = Target {
    node: 8,
    endpoint: 1,
};

pub(super) fn door_node() -> Node {
    Node {
        product: 0x8007,
        ..node(DOOR.node, &["1/69/0"])
    }
}

pub(super) fn add_door_rules(dir: &std::path::Path, target: Target) -> Result<()> {
    for closed in [false, true] {
        rules::change_at(
            dir,
            rules::Change::Create {
                name: String::new(),
                rule: Rule::Contact {
                    sensor: DOOR,
                    closed,
                    target,
                    on: !closed,
                },
                notification: None,
            },
            rules::Origin::Mcp,
            false,
            |_| Ok(()),
        )?;
    }
    Ok(())
}

pub(super) fn door_snapshot(closed: bool) -> Event {
    Event::Ready {
        node: DOOR.node,
        path: Path::Boolean(DOOR.endpoint),
        initial: Some(Value::Boolean(closed)),
    }
}

pub(super) fn door_change(closed: bool, at: Instant) -> Event {
    Event::Update {
        node: DOOR.node,
        path: Path::Boolean(DOOR.endpoint),
        value: Value::Boolean(closed),
        at,
    }
}

#[test]
fn door_requires_a_live_edge_and_a_queued_action_cannot_survive_a_reconnect() -> Result<()> {
    let dir = tempfile::tempdir()?;
    add_door_rules(dir.path(), PLUG)?;
    let load = || rules::records(dir.path());
    let (gw, queues) = Gateway::new(&|_| {}, &load, false, false, None);
    gw.inventory.borrow_mut().add(door_node());
    let lost = Event::Lost {
        node: DOOR.node,
        path: Path::Boolean(DOOR.endpoint),
    };
    // Out-of-sequence updates must not establish a subscription by themselves.
    gw.report(door_change(false, Instant::now()));
    gw.report(door_change(true, Instant::now()));
    gw.report(door_snapshot(true));
    gw.report(door_change(true, Instant::now()));
    assert!(queues.work.is_empty());
    assert_eq!(gw.history.borrow().latest(PLUG), None);

    gw.report(door_change(false, Instant::now()));
    let Work::Input(at, input, saved) = queues.work.try_recv()? else {
        bail!("Expected a contact event")
    };
    let effects: Vec<_> = saved.iter().filter_map(|r| r.rule.action(input)).collect();
    assert_eq!(effects, [(PLUG, true)]);
    assert!(gw.history.borrow().fresh(PLUG, Some(input), at));
    gw.report(door_change(false, Instant::now()));
    gw.report(lost);
    gw.report(door_change(true, Instant::now()));
    gw.report(door_change(false, Instant::now()));
    gw.report(door_snapshot(true));
    gw.report(door_change(true, Instant::now()));
    assert!(queues.work.is_empty());
    assert_eq!(gw.history.borrow().latest(PLUG), Some(at));
    assert!(!gw.history.borrow().fresh(PLUG, Some(input), at));

    // A real transition after the new snapshot works again. A rapid close
    // supersedes the queued open before the writer can issue it.
    let opened = Instant::now();
    gw.report(door_change(false, opened));
    let closed = opened + Duration::from_millis(1);
    gw.report(door_change(true, closed));
    assert_eq!(queues.work.len(), 2);
    assert!(!gw.history.borrow().fresh(PLUG, Some(input), opened));
    assert_eq!(gw.history.borrow().latest(PLUG), Some(closed));
    Ok(())
}

#[test]
fn an_unverified_boolean_source_cannot_drive_a_previously_linked_outlet() -> Result<()> {
    let dir = tempfile::tempdir()?;
    add_door_rules(dir.path(), PLUG)?;
    let load = || rules::records(dir.path());
    for unverified in [
        Node {
            name: "MYGGBETT door/window sensor".into(),
            ..node(DOOR.node, &["1/69/0"])
        },
        Node {
            device_index: None,
            ..door_node()
        },
        Node {
            paths: vec!["2/69/0".into()],
            ..door_node()
        },
    ] {
        let (gw, queues) = Gateway::new(&|_| {}, &load, false, false, None);
        gw.inventory.borrow_mut().add(unverified);
        gw.report(door_snapshot(true));
        gw.report(door_change(false, Instant::now()));
        assert!(queues.work.is_empty());
        assert_eq!(gw.history.borrow().latest(PLUG), None);
    }
    Ok(())
}

#[test]
fn an_expired_contact_report_does_not_replace_a_motion_shutoff() -> Result<()> {
    let dir = tempfile::tempdir()?;
    add_door_rules(dir.path(), PLUG)?;
    let load = || {
        let mut records = rules::records(dir.path())?;
        records.push(rules::legacy_record(LINK)?);
        Ok(records)
    };
    let (gw, queues) = Gateway::new(&|_| {}, &load, false, false, None);
    gw.inventory.borrow_mut().add(door_node());
    gw.report(door_snapshot(true));
    let clear = Instant::now() - Duration::from_secs(90);
    gw.history.borrow_mut().requested(PLUG, clear);
    let check = Check {
        group: Shutoff::new(PLUG, &gw.active()?),
        intent: Some(clear),
        at: Instant::now(),
    };
    assert!(gw.current(&check));
    gw.report(door_change(
        false,
        Instant::now() - FRESH - Duration::from_secs(1),
    ));
    assert!(queues.work.is_empty());
    assert!(gw.current(&check));
    gw.report(door_change(true, Instant::now()));
    assert!(!gw.current(&check));
    Ok(())
}

#[test]
fn refreshing_optional_meter_paths_keeps_the_outlet_online() {
    let mut view = Inventory::default();
    view.add(node(4, &["1/6/0", "2/144/8"]));
    view.observe(outlet(true));
    view.add(node(4, &["1/6/0", "2/144/8", "2/145/1"]));
    let card = view.0[&4].card();
    assert!(card.online);
    assert_eq!(card.outlets, [(1, Some(true))]);
    assert_eq!(card.readings, ["endpoint 1  on"]);
    view.add(node(4, &["2/6/0"]));
    assert!(!view.0[&4].card().online);
    assert_eq!(view.0[&4].card().outlets, [(2, None)]);
}

#[test]
fn restart_requires_a_journal_live_outlet_and_every_sensor_clear() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut view = Inventory::default();
    view.add(node(4, &["1/6/0"]));
    view.add(node(5, &["2/1030/0"]));
    let now = Instant::now();
    let mut empty = Delays::load(dir.path(), &[LINK])?;
    empty.recover(now, |_| Some(true))?;
    assert!(
        empty
            .running
            .take_due(now + Duration::from_secs(100))
            .is_none()
    );
    empty.pending(&Shutoff::new(PLUG, &[LINK]))?;
    drop(empty);
    let mut restored = Delays::load(dir.path(), &[LINK])?;
    view.observe(motion(false));
    restored.recover(now, |g| view.recovery(g))?;
    assert!(
        restored
            .running
            .take_due(now + Duration::from_secs(200))
            .is_none()
    );
    view.observe(outlet(true));
    restored.recover(now, |g| view.recovery(g))?;
    assert!(
        restored
            .running
            .take_due(now + Duration::from_secs(89))
            .is_none()
    );
    assert!(
        restored
            .running
            .take_due(now + Duration::from_secs(90))
            .is_some()
    );
    restored.cancel(PLUG)?;
    assert!(
        Delays::load(dir.path(), &[LINK])?
            .running
            .take_due(now + Duration::from_secs(120))
            .is_none()
    );
    Ok(())
}

#[test]
fn a_disconnected_or_occupied_room_does_not_allow_recovery() {
    let mut view = Inventory::default();
    view.add(node(4, &["1/6/0"]));
    view.add(node(5, &["2/1030/0"]));
    let group = Shutoff::new(PLUG, &[LINK]);
    view.observe(outlet(true));
    view.observe(motion(true));
    assert_eq!(view.recovery(&group), Some(false));
    view.observe(Event::Lost {
        node: 5,
        path: Path::Motion(2),
    });
    assert_eq!(view.recovery(&group), None);
    assert!(!view.clear(SENSOR));
    view.observe(motion(false));
    assert_eq!(view.recovery(&group), Some(true));
    view.observe(outlet(false));
    assert_eq!(view.recovery(&group), Some(false));
}
#[test]
fn partial_clear_cannot_supersede_an_occupied_rooms_on_command() {
    let second = Target {
        node: 6,
        endpoint: 2,
    };
    let other = Target {
        node: 7,
        endpoint: 1,
    };
    let link = |target| Rule::Motion {
        sensor: second,
        target,
        off_delay_secs: 30,
        revision: 0,
    };
    let load = || {
        [LINK, link(PLUG), link(other)]
            .into_iter()
            .map(rules::legacy_record)
            .collect()
    };
    let (gw, queues) = Gateway::new(&|_| {}, &load, false, false, None);
    for n in [5, 6] {
        gw.inventory.borrow_mut().add(node(n, &["2/1030/0"]));
    }
    let now = Instant::now();
    let motion = |node, detected, ms| Event::Update {
        node,
        path: Path::Motion(2),
        value: Value::Motion(detected),
        at: now + Duration::from_millis(ms),
    };
    gw.report(motion(5, true, 0));
    gw.report(motion(6, false, 1));
    assert_eq!(gw.history.borrow().latest(PLUG), Some(now));
    assert_eq!(
        gw.history.borrow().latest(other),
        Some(now + Duration::from_millis(1))
    );
    let Work::Input(_, input, first) = queues.work.try_recv().unwrap() else {
        panic!()
    };
    assert!(first.iter().any(|r| r.rule == LINK));
    assert!(gw.history.borrow().fresh(PLUG, Some(input), now));
    let Work::Input(_, _, partial) = queues.work.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(partial, [rules::legacy_record(link(other)).unwrap()]);
    gw.report(motion(5, false, 2));
    let Work::Input(_, _, last) = queues.work.try_recv().unwrap() else {
        panic!()
    };
    let group = Shutoff::new(PLUG, &last.iter().map(|r| r.rule).collect::<Vec<_>>());
    assert_eq!(group.sensors().count(), 2);
    assert_eq!(group.delay(), 90);
}

#[test]
fn original_clear_not_dispatch_time_identifies_a_check() -> Result<()> {
    let (gw, _) = Gateway::new(
        &|_| {},
        &|| Ok(vec![rules::legacy_record(LINK)?]),
        false,
        false,
        None,
    );
    let at = Instant::now();
    let clear = at - Duration::from_secs(93);
    let button = at - Duration::from_millis(1);
    gw.history.borrow_mut().requested(PLUG, clear);
    let group = Shutoff::new(PLUG, &[LINK]);
    let mut delays = Delays::default();
    delays.arm(&group, clear)?;
    let check = Check {
        group,
        at,
        intent: delays.intent(PLUG),
    };
    assert!(gw.current(&check));
    gw.history.borrow_mut().requested(PLUG, button);
    assert!(gw.history.borrow().valid(PLUG, at));
    assert!(!gw.current(&check));
    Ok(())
}

#[test]
fn a_delay_edit_retires_the_exact_saved_timer_but_a_noop_preserves_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut d = Delays::load(dir.path(), &[LINK])?;
    let start = Instant::now();
    let group = Shutoff::new(PLUG, &[LINK]);
    d.arm(&group, start)?;
    d.running.resume(group, start);
    d.reconcile(&[LINK])?;
    assert_eq!(d.intent(PLUG), Some(start));
    let mut changed = LINK;
    if let Rule::Motion { revision, .. } = &mut changed {
        *revision = 42;
    }
    d.reconcile(&[changed])?;
    assert!(
        d.running
            .take_due(start + Duration::from_secs(93))
            .is_none()
    );
    assert!(d.intent(PLUG).is_none());
    assert_eq!(
        super::super::countdown::Journal::open(dir.path(), &[LINK])?
            .pending()
            .count(),
        0
    );
    Ok(())
}

#[test]
fn queued_button_writes_cannot_cross_pause_resume_or_recreation() -> Result<()> {
    use crate::rules::{ButtonRule, Change, Origin};
    let temp = tempfile::tempdir()?;
    let load = || rules::records(temp.path());
    let (gw, _queues) = Gateway::new(&|_| {}, &load, false, false, None);
    let button = Rule::Button(ButtonRule {
        node: 3,
        button: 2,
        presses: 1,
        target: PLUG,
        on: true,
    });
    let edit = |change| rules::change_at(temp.path(), change, Origin::Dashboard, false, |_| Ok(()));
    let create = || {
        edit(Change::Create {
            notification: None,
            rule: button,
            name: "Tap".into(),
        })
    };
    let first = create()?;
    // This is the guard run again after a queued write acquires CASE.
    let entitled = || gw.still_linked(&first.key(), button);
    assert!(entitled()?);
    let motion = edit(Change::Create {
        notification: None,
        rule: LINK,
        name: "Hall".into(),
    })?;
    assert!(entitled()?);
    let with_alert = edit(Change::Update {
        key: first.key(),
        name: first.name.clone(),
        rule: first.rule,
        notification: Some(rules::Notification {
            notify: vec![rules::Channel::Slack],
            message: "Requested".to_string(),
        }),
    })?;
    assert_ne!(with_alert.key(), first.key());
    assert_eq!(with_alert.power_key(), first.key());
    assert!(entitled()?);
    let without_alert = edit(Change::Update {
        key: with_alert.key(),
        name: "Tap".to_string(),
        rule: first.rule,
        notification: None,
    })?;
    assert_eq!(without_alert.power_key(), first.key());
    assert!(entitled()?);
    let paused = edit(Change::SetEnabled {
        key: without_alert.key(),
        enabled: false,
    })?;
    assert!(!entitled()?);
    let resumed = edit(Change::SetEnabled {
        key: paused.key(),
        enabled: true,
    })?;
    assert!(!entitled()?);
    assert!(gw.still_linked(&resumed.key(), button)?);
    edit(Change::Delete { key: resumed.key() })?;
    let recreated = create()?;
    assert!(!gw.still_linked(&resumed.key(), button)?);
    assert!(gw.still_linked(&recreated.key(), button)?);
    edit(Change::Update {
        notification: None,
        key: motion.key(),
        rule: motion.rule,
        name: "Renamed".into(),
    })?;
    assert!(gw.still_linked(&motion.key(), motion.rule)?);
    Ok(())
}

#[test]
fn editing_with_a_full_queue_preserves_other_rooms() -> Result<()> {
    let other = Target {
        node: 9,
        endpoint: 1,
    };
    let second = Rule::Motion {
        sensor: SENSOR,
        target: other,
        off_delay_secs: 30,
        revision: 0,
    };
    let items = RefCell::new(vec![
        rules::legacy_record(LINK)?,
        rules::legacy_record(second)?,
    ]);
    let load = || Ok(items.borrow().clone());
    let (gw, queues) = Gateway::new(&|_| {}, &load, false, false, None);
    let mut delays = Delays::default();
    let now = Instant::now();
    for target in [PLUG, other] {
        let group = Shutoff::new(target, &gw.active()?);
        delays.arm(&group, now)?;
        delays.running.resume(group, now);
    }
    while gw.work.try_send(Work::Ready).is_ok() {}
    items.borrow_mut()[1].enabled = false;
    for _ in 0..30 {
        gw.rules_changed();
    }
    assert!(!gw.overflow.get());
    gw.reconcile_rules(&mut delays)?;
    assert_eq!(delays.intent(PLUG), Some(now));
    assert_eq!(delays.intent(other), None);
    assert_eq!(delays.running.deadlines().count(), 1);
    while queues.work.try_recv().is_ok() {}
    gw.rules_changed();
    gw.rules_changed();
    assert_eq!(queues.work.len(), 1);
    Ok(())
}

#[test]
fn connectivity_is_tracked_while_delivery_is_paused() -> Result<()> {
    use crate::native::forms::{Action, parse};
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir()?;
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700))?;
    let (mut gw, _queues) = Gateway::new(&|_| {}, &|| Ok(Vec::new()), false, false, None);
    gw.settings = Settings::open(root.path().to_owned());
    gw.inventory.borrow_mut().add(node(4, &["1/6/0"]));
    let apply = |params: &str| -> Result<()> {
        let revision = gw.settings.view().slack.revision;
        let data = format!("csrf=local&revision={revision:016x}&{params}");
        let Ok(Action::Settings(edit)) = parse("/settings/slack", &data, "local") else {
            bail!("Invalid test edit")
        };
        futures_lite::future::block_on(gw.settings.apply(edit)).map_err(anyhow::Error::msg)
    };
    // No delivery worker runs in this test. Only the queue is inspected.
    apply(
        "operation=save&webhook=https%3A%2F%2Fhooks.slack.com%2Fservices%2Fdemo%2Fdemo%2Ffixture&offline=true&online=true",
    )?;
    let lost = Event::Lost {
        node: 4,
        path: Path::Power(1),
    };
    gw.report(outlet(false));
    assert_eq!(gw.settings.view().slack.pending, 0);
    gw.report(lost);
    assert_eq!(gw.settings.view().slack.pending, 1);
    apply("operation=save&webhook=&offline=true&online=true")?;
    assert_eq!(gw.settings.view().slack.pending, 1);
    apply("operation=pause")?;
    gw.report(outlet(true));
    assert_eq!(gw.settings.view().slack.pending, 0);
    apply("operation=resume")?;
    gw.report(lost);
    assert_eq!(gw.settings.view().slack.pending, 1);
    gw.report(outlet(true));
    assert_eq!(gw.settings.view().slack.pending, 2);
    Ok(())
}
