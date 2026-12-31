//! Start a fresh controller on the saved fabric and run actual subscriptions,
//! commands, countdown persistence and sensor verification against ::1.

use std::{
    collections::HashSet,
    fs,
    net::{SocketAddr, SocketAddrV6},
    path::Path as Directory,
};

use futures_lite::future::block_on;
use rs_matter::{
    Matter,
    crypto::{TEST_DAC_PRIVKEY, default_crypto},
    dm::devices::test::{TEST_DEV_ATT, TEST_DEV_COMM, TEST_DEV_DET},
    persist::DirKvBlobStore,
};

use super::*;
use crate::{
    native::{
        BUTTON, DEVICE, PLUG, SENSOR, THERMOMETER,
        accessory::{self, Control},
        bluetooth::{self, Btp},
        controller::{self, Device},
        countdown::Journal,
        interview, socket,
        store::Store,
    },
    rules::ButtonRule,
};

const BUTTON_ON: ButtonRule = ButtonRule {
    node: DEVICE,
    button: BUTTON,
    presses: 1,
    target: PLUG,
    on: true,
};

const RULES: [Rule; 2] = [
    Rule::Button(BUTTON_ON),
    Rule::Motion {
        revision: 0,
        sensor: SENSOR,
        target: PLUG,
        off_delay_secs: 1,
    },
];

#[derive(Clone, Copy)]
enum Scenario {
    Closet(u32),
    Door,
    SupportReport,
    RuleLifecycle,
    Pressure,
    StaleWrite,
    PassiveRecovery,
    RecoveryAfterRead,
}

struct Trace<'a> {
    controls: &'a Sender<Control>,
    reports: Receiver<Event>,
    notifications: Receiver<()>,
    native: &'a Directory,
    rules: &'a Directory,
}

impl Trace<'_> {
    async fn ready(&self, recovering: bool) -> Result<()> {
        let mut waiting = HashMap::from([
            (Path::Button(BUTTON), None),
            (Path::Power(PLUG.endpoint), Some(Value::Power(false))),
            (Path::Motion(SENSOR.endpoint), Some(Value::Motion(false))),
            (
                Path::Temperature(THERMOMETER),
                Some(Value::Temperature(Some(2175))),
            ),
        ]);
        let mut lost = HashSet::new();
        while !waiting.is_empty() {
            match self.reports.recv().await? {
                Event::Lost {
                    node: DEVICE, path, ..
                } if recovering => {
                    assert!(
                        waiting.contains_key(&path),
                        "Lost a restored path: {path:?}"
                    );
                    assert!(lost.insert(path), "Duplicate loss for {path:?}");
                }
                Event::Ready {
                    node: DEVICE,
                    path,
                    initial,
                } => {
                    assert_eq!(
                        waiting.remove(&path),
                        Some(initial),
                        "Unexpected snapshot for {path:?}"
                    );
                    assert_eq!(lost.remove(&path), recovering, "Missing loss for {path:?}");
                }
                other => bail!("Unexpected report while subscribing: {other:?}"),
            }
        }
        Ok(())
    }

    async fn press(&self, presses: u8) -> Result<u64> {
        self.controls.send(Control::Press(presses)).await?;
        let event = self.reports.recv().await?;
        let Event::Update {
            node: DEVICE,
            path: Path::Button(BUTTON),
            value: Value::Button { count, number },
            ..
        } = event
        else {
            bail!("Expected a fresh button event, got {event:?}")
        };
        assert_eq!(count, presses);
        Ok(number)
    }

    async fn report(&self, expected: Value) -> Result<Instant> {
        match self.reports.recv().await? {
            Event::Update {
                node: DEVICE,
                value,
                at,
                ..
            } if value == expected => Ok(at),
            other => bail!("Expected {expected:?}, got {other:?}"),
        }
    }

    async fn motion(&self, occupied: bool) -> Result<Instant> {
        self.controls.send(Control::Motion(occupied)).await?;
        self.report(Value::Motion(occupied)).await
    }

    fn pending(&self) -> Result<bool> {
        Ok(Journal::open(self.native, &rules::load(self.rules)?)?
            .pending()
            .any(|group| group.target == PLUG))
    }

    async fn wait_pending(&self, pending: bool) -> Result<()> {
        while self.pending()? != pending {
            self.notifications.recv().await?;
        }
        Ok(())
    }

    async fn reboot(&self, gateway: &Gateway<'_>, device: &Device<'_, impl Crypto>) -> Result<u32> {
        // The accessory restores its previous outlet state. Switch it off and
        // observe the change so replay of an old ON request will be visible.
        gateway.manual(DEVICE, PLUG.endpoint, false).await?;
        self.report(Value::Power(false)).await?;
        let stale = device.session().context("No CASE session before outage")?;
        let (ready, rebooted) = bounded(1);
        self.controls.send(Control::PowerCycle(ready)).await?;
        rebooted.recv().await?;
        assert_eq!(device.session(), Some(stale));
        Ok(stale)
    }
}

async fn recover_subscriptions(
    gateway: &Gateway<'_>,
    device: &Device<'_, impl Crypto>,
    trace: &Trace<'_>,
    before: u64,
    read: bool,
) -> Result<()> {
    let stale = trace.reboot(gateway, device).await?;
    let start = Instant::now();
    // This press belongs to the event log in the initial snapshot of the
    // next subscription. Replaying it as an input would switch the outlet on.
    trace.controls.send(Control::Press(1)).await?;
    if read {
        assert!(!device.power(PLUG.endpoint).await?);
        assert!(device.session().is_some_and(|id| id != stale));
        gateway.manual(DEVICE, PLUG.endpoint, true).await?;
        assert!(device.power(PLUG.endpoint).await?);
        gateway.manual(DEVICE, PLUG.endpoint, false).await?;
        println!("Direct controls recovered in {:?}", start.elapsed());
    }

    // No fresh read in the passive case. Let the negotiated heartbeat lapse
    // and the real subscription supervisor discover the broken session.
    trace.ready(true).await?;
    println!(
        "Subscriptions recovered in {:?} (early read = {read})",
        start.elapsed()
    );
    assert!(device.session().is_some_and(|id| id != stale));
    assert!(!device.power(PLUG.endpoint).await?);
    assert!(!trace.pending()?);
    let double = trace.press(2).await?;
    assert!(double > before, "Replayed pre-outage button event");
    assert!(!device.power(PLUG.endpoint).await?);
    assert!(trace.press(1).await? > double);
    trace.report(Value::Power(true)).await?;
    assert!(device.power(PLUG.endpoint).await?);
    Ok(())
}

async fn exercise(
    stack: &Stack<'_, impl Crypto>,
    controls: &Sender<Control>,
    scenario: Scenario,
) -> Result<()> {
    if matches!(scenario, Scenario::Pressure) {
        return pressure(stack).await;
    }
    // The controller identity and rule transactions each lock their own
    // directory. Keep both inside the same private fixture.
    let native = stack.store.directory();
    let dir = native.join("bindings");
    fs::create_dir(&dir)?;
    if !matches!(scenario, Scenario::RuleLifecycle) {
        fs::write(dir.join("rules.json"), serde_json::to_vec(&RULES)?)?;
    }
    if matches!(scenario, Scenario::Door) {
        super::tests::add_door_rules(&dir, PLUG)?;
    }
    let (notify, notifications) = async_channel::unbounded();
    let publish = |_: &str| notify.try_send(()).unwrap();
    let load = || rules::records(&dir);
    let (gateway, queues) = Gateway::new(&publish, &load, false, false, None);
    gateway.reload(stack).await?;
    let (events, reports) = async_channel::unbounded();
    let trace = Trace {
        controls,
        reports,
        notifications,
        native,
        rules: &dir,
    };
    let listen = watch::listen(stack, queues.updates, |event| {
        gateway.report(event);
        events.try_send(event).unwrap();
    });
    let actions = or(
        gateway.process(stack, queues.work),
        gateway.verify(stack, queues.checks),
    );
    let test = async {
        let device = stack.device(DEVICE);
        trace.ready(false).await?;
        assert!(!device.power(PLUG.endpoint).await?);
        assert!(!trace.pending()?);
        if matches!(scenario, Scenario::RuleLifecycle) {
            return rule_lifecycle(stack, &gateway, &trace).await;
        }
        if matches!(scenario, Scenario::Door) {
            return door_and_motion(stack, &gateway, &trace).await;
        }
        if matches!(scenario, Scenario::SupportReport) {
            use crate::native::{forms::Action, web::Outcome};
            let saved = fs::read(dir.join("rules.json"))?;
            let action = Action::Report(DEVICE);
            let Outcome::Report(text) = Box::pin(gateway.manage(stack, action)).await else {
                bail!("Dashboard could not read the loopback device")
            };
            let value: serde_json::Value = serde_json::from_str(&text)?;
            assert_eq!(value["vendor_id"], TEST_DEV_DET.vid);
            assert_eq!(value["product_id"], TEST_DEV_DET.pid);
            assert_eq!(value["partial"], false);
            assert_eq!(value["endpoints"].as_array().unwrap().len(), 5);
            assert_eq!(fs::read(dir.join("rules.json"))?, saved);
            assert!(!gateway.refreshing.get() && !trace.pending()?);
            assert!(gateway.history.borrow().latest(PLUG).is_none());
            assert!(!device.power(PLUG.endpoint).await?);
            // The original subscriptions and button action still work.
            trace.press(1).await?;
            trace.report(Value::Power(true)).await?;
            assert!(device.power(PLUG.endpoint).await?);
            return Ok(());
        }
        let before = trace.press(1).await?;
        trace.report(Value::Power(true)).await?;
        assert!(device.power(PLUG.endpoint).await?);
        let final_delay = match scenario {
            Scenario::Pressure
            | Scenario::RuleLifecycle
            | Scenario::Door
            | Scenario::SupportReport => unreachable!(),
            Scenario::Closet(delay) => delay,
            Scenario::StaleWrite => {
                let stale = trace.reboot(&gateway, &device).await?;
                // The first ON goes to the old session. The gateway must
                // check the outlet on a new CASE session, never retry ON.
                assert!(gateway.manual(DEVICE, PLUG.endpoint, true).await.is_err());
                assert!(device.session().is_some_and(|id| id != stale));
                assert!(!device.power(PLUG.endpoint).await?);
                gateway.manual(DEVICE, PLUG.endpoint, true).await?;
                assert!(device.power(PLUG.endpoint).await?);
                return Ok(());
            }
            Scenario::PassiveRecovery | Scenario::RecoveryAfterRead => {
                let read = matches!(scenario, Scenario::RecoveryAfterRead);
                recover_subscriptions(&gateway, &device, &trace, before, read).await?;
                1
            }
        };

        // Re-entry must remove the first persisted countdown. A manual
        // override then keeps the outlet on beyond the second deadline.
        trace.motion(true).await?;
        trace.motion(false).await?;
        trace.wait_pending(true).await?;
        trace.motion(true).await?;
        trace.wait_pending(false).await?;
        let clear = trace.motion(false).await?;
        trace.wait_pending(true).await?;
        gateway.manual(DEVICE, PLUG.endpoint, true).await?;
        assert!(!trace.pending()?);
        Timer::at(clear + Duration::from_millis(1150)).await;
        assert!(device.power(PLUG.endpoint).await?);

        // Starting from off makes the motion rule's ON command observable.
        gateway.manual(DEVICE, PLUG.endpoint, false).await?;
        trace.report(Value::Power(false)).await?;
        let updated = [
            RULES[0],
            Rule::Motion {
                revision: 0,
                sensor: SENSOR,
                target: PLUG,
                off_delay_secs: final_delay,
            },
        ];
        fs::write(dir.join("rules.json"), serde_json::to_vec(&updated)?)?;
        trace.motion(true).await?;
        trace.report(Value::Power(true)).await?;
        let clear = trace.motion(false).await?;
        trace.wait_pending(true).await?;
        let off = trace.report(Value::Power(false)).await?;
        assert!(off >= clear + Duration::from_secs(final_delay.into()));
        println!(
            "Loopback outlet confirmed off after {:?} clear",
            off - clear
        );
        assert!(!device.power(PLUG.endpoint).await?);
        assert!(!trace.pending()?);
        Ok(())
    };
    or(or(listen, actions), test).await
}

// Replay only the door reports. Switch presses, occupancy, subscription
// changes, power commands and the final verification use the loopback peer.
async fn door_and_motion(
    stack: &Stack<'_, impl Crypto>,
    gateway: &Gateway<'_>,
    trace: &Trace<'_>,
) -> Result<()> {
    use super::tests::{door_change, door_node, door_snapshot};

    let device = stack.device(DEVICE);
    gateway.inventory.borrow_mut().add(door_node());
    gateway.report(door_snapshot(true));
    gateway.report(door_change(true, Instant::now()));
    assert_eq!(gateway.history.borrow().latest(PLUG), None);

    // Opening switches on. Closing owns the next command, even if motion
    // has just cleared and started a delayed shutdown.
    gateway.report(door_change(false, Instant::now()));
    trace.report(Value::Power(true)).await?;
    assert!(device.power(PLUG.endpoint).await?);
    trace.motion(true).await?;
    trace.motion(false).await?;
    trace.wait_pending(true).await?;
    let closed = Instant::now();
    gateway.report(door_change(true, closed));
    assert_eq!(gateway.history.borrow().latest(PLUG), Some(closed));
    trace.report(Value::Power(false)).await?;
    assert!(!trace.pending()?);
    assert!(!device.power(PLUG.endpoint).await?);

    // The original button still works. Opening during a countdown retires
    // the older shutdown even when the outlet is already on.
    trace.press(1).await?;
    trace.report(Value::Power(true)).await?;
    trace.motion(true).await?;
    let clear = trace.motion(false).await?;
    trace.wait_pending(true).await?;
    let opened = Instant::now();
    gateway.report(door_change(false, opened));
    assert_eq!(gateway.history.borrow().latest(PLUG), Some(opened));
    trace.wait_pending(false).await?;
    Timer::at(clear + Duration::from_millis(1150)).await;
    assert!(device.power(PLUG.endpoint).await?);
    gateway.report(door_change(true, Instant::now()));
    trace.report(Value::Power(false)).await?;

    // A fresh motion cycle still gets its full original clear interval.
    trace.motion(true).await?;
    trace.report(Value::Power(true)).await?;
    let clear = trace.motion(false).await?;
    trace.wait_pending(true).await?;
    let off = trace.report(Value::Power(false)).await?;
    assert!(off >= clear + Duration::from_secs(1));
    assert!(!device.power(PLUG.endpoint).await?);
    assert!(!trace.pending()?);
    Ok(())
}

async fn rule_lifecycle(
    stack: &Stack<'_, impl Crypto>,
    gateway: &Gateway<'_>,
    trace: &Trace<'_>,
) -> Result<()> {
    use crate::rules::{Change, Origin, Record};

    let device = stack.device(DEVICE);
    let node = stack.store.node(DEVICE)?.context("Missing fixture node")?;
    // Use the shared transaction and notification with the actual interview
    // as the binding check. The production validator reads the live inventory.
    let edit = |change, origin, dry_run| -> Result<Record> {
        let record = rules::change_at(trace.rules, change, origin, dry_run, |rule| {
            let (source, target) = match rule.rule {
                Rule::Notify { .. } | Rule::Contact { .. } => {
                    anyhow::bail!("This fixture expects a button or motion power action")
                }
                Rule::Button(b) => (
                    b.node == node.id && node.has(b.button, "59/65532"),
                    b.target,
                ),
                Rule::Motion { sensor, target, .. } => (
                    sensor.node == node.id && node.has(sensor.endpoint, "1030/0"),
                    target,
                ),
            };
            ensure!(
                source && target.node == node.id && node.has(target.endpoint, "6/0"),
                "Unconfirmed fixture binding"
            );
            Ok(())
        })?;
        if !dry_run {
            gateway.rules_changed();
        }
        Ok(record)
    };
    let enable = |record: &Record, enabled| {
        edit(
            Change::SetEnabled {
                key: record.key(),
                enabled,
            },
            Origin::Dashboard,
            false,
        )
    };
    let ignored_press = async || -> Result<()> {
        // report() records the intent synchronously, before forwarding the
        // event to Trace. Check both that no ON was queued and that it is off.
        let before = gateway.history.borrow().latest(PLUG);
        trace.press(1).await?;
        assert_eq!(gateway.history.borrow().latest(PLUG), before);
        assert!(!device.power(PLUG.endpoint).await?);
        Ok(())
    };
    let switches = async |on| -> Result<()> {
        trace.press(1).await?;
        trace.report(Value::Power(on)).await?;
        assert_eq!(device.power(PLUG.endpoint).await?, on);
        Ok(())
    };

    let create = |rule| Change::Create {
        notification: None,
        name: "Closet".into(),
        rule,
    };
    let bad = Rule::Button(ButtonRule {
        target: SENSOR,
        ..BUTTON_ON
    });
    assert!(edit(create(bad), Origin::Mcp, true).is_err());
    let preview = edit(create(RULES[0]), Origin::Mcp, true)?;
    assert_eq!(preview.rule, RULES[0]);
    assert!(rules::records(trace.rules)?.is_empty());
    ignored_press().await?;

    let button = edit(create(RULES[0]), Origin::Mcp, false)?;
    assert_eq!(button.origin, Origin::Mcp);
    assert_eq!(rules::records(trace.rules)?, std::slice::from_ref(&button));
    switches(true).await?;
    let paused = enable(&button, false)?;
    gateway.manual(DEVICE, PLUG.endpoint, false).await?;
    trace.report(Value::Power(false)).await?;
    ignored_press().await?;
    let resumed = enable(&paused, true)?;
    switches(true).await?;
    let edited = edit(
        Change::Update {
            notification: None,
            key: resumed.key(),
            name: "Closet off".into(),
            rule: Rule::Button(ButtonRule {
                on: false,
                ..BUTTON_ON
            }),
        },
        Origin::Dashboard,
        false,
    )?;
    assert_eq!(edited.id, button.id);
    assert_eq!(edited.origin, Origin::Mcp);
    switches(false).await?;

    let motion = edit(create(RULES[1]), Origin::Mcp, false)?;
    trace.motion(true).await?;
    trace.report(Value::Power(true)).await?;
    let clear = trace.motion(false).await?;
    trace.wait_pending(true).await?;
    let armed = rules::load(trace.rules)?;
    // Pause and resume before yielding. The new revision must invalidate the
    // old countdown even if both notifications see the final enabled state.
    let paused = enable(&motion, false)?;
    let resumed = enable(&paused, true)?;
    assert_ne!(motion.rule, resumed.rule);
    assert!(device.power(PLUG.endpoint).await?);
    // Open with the original rules so the test cannot prune the old entry
    // itself. The running gateway must already have removed it.
    assert_eq!(Journal::open(trace.native, &armed)?.pending().count(), 0);
    Timer::at(clear + Duration::from_millis(1150)).await;
    assert!(device.power(PLUG.endpoint).await?);
    trace.motion(true).await?;
    let clear = trace.motion(false).await?;
    trace.wait_pending(true).await?;
    let off = trace.report(Value::Power(false)).await?;
    assert!(off >= clear + Duration::from_secs(1));
    assert!(!device.power(PLUG.endpoint).await?);
    assert!(!trace.pending()?);
    Ok(())
}

async fn boot(
    peer: SocketAddrV6,
    state: &Directory,
    restart: Option<(&Sender<Control>, Scenario)>,
) -> Result<()> {
    let udp = socket()?;
    let matter = Matter::new(
        &TEST_DEV_DET,
        TEST_DEV_COMM,
        &TEST_DEV_ATT,
        udp.get_ref().local_addr()?.port(),
    );
    let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), TEST_DAC_PRIVKEY);
    let btp = Btp::new();
    let operation = async {
        let Some((controls, scenario)) = restart else {
            controller::commission_fixture(&matter, &crypto, peer, state).await?;
            return Ok(());
        };
        let device = Device {
            matter: &matter,
            crypto: &crypto,
            node: DEVICE,
            fabric: controller::restore(&matter, &crypto, state)?,
        };
        // Establish a fresh CASE session before the fixture-only interview.
        assert!(!device.power(PLUG.endpoint).await?);
        let node = interview::interview_fixture(&device).await?;
        let store = Store::fixture(state, &crypto, node)?;
        exercise(&Stack::fixture(&device, &store, &btp), controls, scenario).await
    };
    or(
        bluetooth::transport(&matter, &crypto, &udp, &btp),
        or(controller::resolve(&matter, peer), operation),
    )
    .await
}

async fn workflow(scenario: Scenario) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let udp = socket()?;
    let SocketAddr::V6(peer) = udp.get_ref().local_addr()? else {
        bail!("Expected IPv6 loopback")
    };
    let (sender, receiver) = bounded(4);
    let accessory = accessory::run(
        udp,
        receiver,
        DirKvBlobStore::new(dir.path().join("accessory")),
    );
    let controller = async {
        boot(peer, dir.path(), None).await?;
        boot(peer, dir.path(), Some((&sender, scenario))).await
    };
    or(accessory, controller).await
}

#[test]
fn button_motion_override_and_verified_shutoff_after_restart() -> Result<()> {
    run_workflow(Scenario::Closet(1))
}

#[test]
fn door_reports_control_the_loopback_outlet_alongside_button_and_motion() -> Result<()> {
    run_workflow(Scenario::Door)
}

#[test]
fn dashboard_support_report_preserves_live_subscriptions_and_rules() -> Result<()> {
    run_workflow(Scenario::SupportReport)
}

#[test]
fn mcp_and_dashboard_edits_change_live_actions_and_cancel_old_countdowns() -> Result<()> {
    run_workflow(Scenario::RuleLifecycle)
}

#[test]
#[ignore = "exercises 90 seconds of real elapsed time across a subscription heartbeat"]
fn full_closet_delay() -> Result<()> {
    run_workflow(Scenario::Closet(90))
}

#[test]
fn power_cycle_does_not_replay_unconfirmed_on() -> Result<()> {
    run_workflow(Scenario::StaleWrite)
}

#[test]
#[ignore = "waits for a real missed heartbeat before any controller read"]
fn power_cycle_recovers_subscriptions_without_intervention() -> Result<()> {
    run_workflow(Scenario::PassiveRecovery)
}

#[test]
#[ignore = "waits for subscription recovery after a controller read repairs CASE"]
fn power_cycle_recovers_controls_and_subscriptions_after_a_read() -> Result<()> {
    run_workflow(Scenario::RecoveryAfterRead)
}

fn run_workflow(scenario: Scenario) -> Result<()> {
    let limit = match scenario {
        Scenario::Closet(delay) => 40 + u64::from(delay),
        Scenario::StaleWrite
        | Scenario::Pressure
        | Scenario::RuleLifecycle
        | Scenario::Door
        | Scenario::SupportReport => 40,
        _ => 180,
    };
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            block_on(or(workflow(scenario), async {
                Timer::after(Duration::from_secs(limit)).await;
                bail!("Loopback rule workflow timed out")
            }))
        })?
        .join()
        .unwrap()
}
// No physical devices and no dispatcher polled here. Exercise blocked writer
// admission against the actual controller and its private fixture journal.
async fn pressure(stack: &Stack<'_, impl Crypto>) -> Result<()> {
    use futures_lite::future::poll_once;
    let other = Target {
        node: DEVICE,
        endpoint: 11,
    };
    let rules = [
        RULES[0],
        RULES[1],
        Rule::Button(ButtonRule {
            node: DEVICE,
            button: BUTTON,
            presses: 1,
            target: other,
            on: true,
        }),
        Rule::Motion {
            sensor: SENSOR,
            target: other,
            off_delay_secs: 1,
            revision: 0,
        },
    ];
    let load = || {
        rules
            .iter()
            .copied()
            .map(rules::legacy_record)
            .collect::<Result<Vec<_>>>()
    };
    let dir = stack.store.directory();
    let (gw, _queues) = Gateway::new(&|_| {}, &load, false, false, None);
    let mut delays = Delays::load(dir, &rules)?;
    let at = Instant::now() - Duration::from_secs(1);
    for target in [PLUG, other] {
        let group = Shutoff::new(target, &rules);
        delays.arm(&group, at)?;
        delays.running.resume(group, at);
    }
    let mut writes = Writes::default();
    for _ in 0..32 {
        writes.push(PLUG, pending())?;
    }
    let button = Input::Button(crate::rules::Press {
        node: DEVICE,
        endpoint: BUTTON,
        count: 1,
        number: 101,
    });
    let now = Instant::now();
    gw.history.borrow_mut().remember(button, now, &rules);
    assert!(
        gw.act(stack, now, button, &load()?, &mut delays, &mut writes)
            .is_err()
    );
    assert!(
        delays
            .running
            .take_due(now + Duration::from_secs(2))
            .is_none()
    );
    assert_eq!(Journal::open(dir, &rules)?.pending().count(), 0);
    drop(writes);
    // A disconnected caller with an accepted override must retire the older
    // journal even when the actual command is skipped.
    delays.arm(&Shutoff::new(PLUG, &rules), now)?;
    drop(delays);
    let (gw, q) = Gateway::new(&|_| {}, &load, false, false, None);
    assert!(
        poll_once(gw.manual(DEVICE, PLUG.endpoint, true))
            .await
            .is_none()
    );
    assert!(poll_once(gw.process(stack, q.work)).await.is_none());
    assert_eq!(Journal::open(dir, &rules)?.pending().count(), 0);
    assert!(!stack.device(DEVICE).power(PLUG.endpoint).await?);
    Ok(())
}

#[test]
fn full_queues_and_disconnected_overrides_cannot_revive_a_timer() -> Result<()> {
    run_workflow(Scenario::Pressure)
}
