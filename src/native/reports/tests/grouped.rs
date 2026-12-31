//! Mixed-path and constrained-device subscription tests.

use super::*;

// Use an actual CASE exchange and the fixture's real InteractionModel
// to verify that one subscription can carry attributes and urgent events.
#[test]
fn loopback_groups_power_motion_and_switch_without_replaying_events() -> Result<()> {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(|| block_on(grouped_fixture()))?
        .join()
        .unwrap()
}

async fn grouped_fixture() -> Result<()> {
    use crate::native::{
        BUTTON, PLUG, SENSOR, THERMOMETER,
        accessory::{self, Control},
        controller::{self, DEVICE, Device},
        socket,
    };
    use rs_matter::{
        crypto::{TEST_DAC_PRIVKEY, default_crypto},
        dm::devices::test::{TEST_DEV_ATT, TEST_DEV_COMM, TEST_DEV_DET},
        persist::DirKvBlobStore,
        transport::network::NoNetwork,
    };
    let dir = tempfile::tempdir()?;
    let server = socket()?;
    let std::net::SocketAddr::V6(peer) = server.get_ref().local_addr()? else {
        bail!("Expected IPv6 loopback")
    };
    let (controls, rx) = async_channel::bounded(4);
    let device = accessory::run(server, rx, DirKvBlobStore::new(dir.path().join("fixture")));
    let udp = socket()?;
    let matter = Matter::new(
        &TEST_DEV_DET,
        TEST_DEV_COMM,
        &TEST_DEV_ATT,
        udp.get_ref().local_addr()?.port(),
    );
    let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), TEST_DAC_PRIVKEY);
    let reports = Reports::default();
    let transport = async {
        matter.run(&crypto, &udp, &udp, NoNetwork).await?;
        bail!("Transport stopped")
    };
    let exercise = async {
        let fabric = controller::commission_fixture(&matter, &crypto, peer, dir.path()).await?;
        let device = Device {
            matter: &matter,
            crypto: &crypto,
            fabric,
            node: DEVICE,
        };
        let power = Path::Power(PLUG.endpoint);
        let motion = Path::Motion(SENSOR.endpoint);
        let button = Path::Button(BUTTON);
        let open = || {
            reports.subscribe_group(
                &matter,
                &crypto,
                fabric,
                DEVICE,
                vec![power, motion, button],
            )
        };
        let mut wire = open().await?;
        assert_eq!(
            wire.initial,
            [
                (power, Some(Value::Power(false))),
                (motion, Some(Value::Motion(false))),
                (button, None)
            ]
        );
        let climate = reports
            .subscribe(
                &matter,
                &crypto,
                fabric,
                DEVICE,
                Path::Temperature(THERMOMETER),
            )
            .await?;
        assert_eq!(climate.initial, Some(Value::Temperature(Some(2175))));
        assert_eq!(reports.routes.borrow().len(), 2);
        assert_eq!(reports.active_paths(fabric, DEVICE).len(), 4);
        controls.send(Control::Press(1)).await?;
        let (_, source, Value::Button { number, count: 1 }) = wire.next_timed().await? else {
            bail!("Expected button event")
        };
        assert_eq!(source, button);
        controls.send(Control::Motion(true)).await?;
        assert!(matches!(wire.next_timed().await?, (_, p, Value::Motion(true)) if p == motion));
        device.set_power(PLUG.endpoint, true).await?;
        assert!(matches!(wire.next_timed().await?, (_, p, Value::Power(true)) if p == power));
        drop(wire);
        drop(climate);
        let mut restored = open().await?;
        assert_eq!(
            restored.initial,
            [
                (power, Some(Value::Power(true))),
                (motion, Some(Value::Motion(true))),
                (button, None)
            ]
        );
        controls.send(Control::Press(2)).await?;
        let (
            _,
            source,
            Value::Button {
                number: new,
                count: 2,
            },
        ) = restored.next_timed().await?
        else {
            bail!("Expected only the new button press after reconnect")
        };
        assert_eq!(source, button);
        assert!(new > number);
        Ok(())
    };
    let controller = or(
        transport,
        or(
            controller::resolve(&matter, peer),
            or(reports.serve(&matter, &crypto), exercise),
        ),
    );
    or(or(device, controller), async {
        async_io::Timer::after(Duration::from_secs(60)).await;
        bail!("Grouped loopback test timed out")
    })
    .await
}

#[test]
fn four_outlets_fit_three_slots_and_receive_independent_changes() -> Result<()> {
    let reports = Reports::default();
    let events = RefCell::new(Vec::new());
    let publish = |event| events.borrow_mut().push(event);
    let paths: Vec<_> = (1..=4).map(Path::Power).collect();
    let subscribe = async |group: Vec<Path>| {
        let slots = reports.routes.borrow().len();
        ensure!(slots < 3, "Device ran out of subscription slots");
        let key = SubscriptionCtx {
            subscription_id: Some(12 + slots as u32),
            ..KEY
        };
        let members = group
            .into_iter()
            .map(|path| Member {
                path,
                last: Some(Value::Power(false)),
            })
            .collect();
        reports.register(key, members, 60)
    };
    let mut driver = Box::pin(watch::supervise(7, paths.clone(), subscribe, &publish));
    assert!(block_on(poll_once(driver.as_mut())).is_none());
    assert_eq!(reports.routes.borrow().len(), 3);
    assert_eq!(reports.active_paths(KEY.fabric_idx, 7).len(), 4);
    assert_eq!(events.borrow().len(), paths.len());
    for (event, path) in events.take().into_iter().zip(paths) {
        assert!(matches!(
            event, Event::Ready { path: p, initial: Some(Value::Power(false)), .. } if path == p
        ));
    }
    let change = |id, ep, on| {
        let mut buf = [0; 128];
        let mut report =
            attribute(&mut buf, AttrPath::from_gp(&Path::Power(ep).address()), on).unwrap();
        report.subscription_id = Some(id);
        reports.dispatch(
            SubscriptionCtx {
                subscription_id: Some(id),
                ..KEY
            },
            &report,
        )
    };
    for (id, ep) in [(12, 2), (12, 1), (13, 3), (14, 4)] {
        assert_eq!(change(id, ep, true), Ok(()));
        assert_eq!(change(id, ep, true), Ok(()));
    }
    assert!(block_on(poll_once(driver.as_mut())).is_none());
    let updated: Vec<_> = events
        .take()
        .into_iter()
        .map(|e| match e {
            Event::Update {
                path: Path::Power(ep),
                value: Value::Power(true),
                ..
            } => ep,
            _ => panic!("Unexpected change {e:?}"),
        })
        .collect();
    assert_eq!(updated, [2, 1, 3, 4]);
    // A malformed report ends its own wire subscription only. Pending
    // entries on that route are discarded before either loss is reported.
    assert_eq!(change(12, 1, false), Ok(()));
    assert_eq!(change(12, 3, false), Err(IMStatusCode::InvalidAction));
    assert_eq!(change(14, 4, false), Ok(()));
    assert!(block_on(poll_once(driver.as_mut())).is_none());
    assert!(matches!(
        events.take().as_slice(),
        [
            Event::Lost {
                path: Path::Power(1),
                ..
            },
            Event::Lost {
                path: Path::Power(2),
                ..
            },
            Event::Update {
                path: Path::Power(4),
                value: Value::Power(false),
                ..
            }
        ]
    ));
    drop(driver);
    assert!(reports.routes.borrow().is_empty());
    Ok(())
}

#[test]
fn only_a_rejected_selection_splits_and_broken_members_stay_offline() -> Result<()> {
    let interrupted = anyhow::Error::new(rs_matter::error::Error::from(
        rs_matter::error::ErrorCode::RxTimeout,
    ));
    assert!(!rejected_selection(&interrupted));
    let reports = Reports::default();
    let events = RefCell::new(Vec::new());
    let publish = |event| events.borrow_mut().push(event);
    let paths: Vec<_> = (1..=4).map(Path::Button).collect();
    let subscribe = async |group: Vec<Path>| {
        if group.contains(&Path::Button(1)) {
            return Err(anyhow::anyhow!("Unsupported button").context(InvalidSelection));
        }
        ensure!(group.len() == 1, "Unexpected group");
        let n = reports.routes.borrow().len();
        reports.register_one(
            SubscriptionCtx {
                subscription_id: Some(n as u32 + 12),
                ..KEY
            },
            group[0],
            None,
            60,
        )
    };
    let mut driver = std::pin::pin!(watch::supervise(7, paths, subscribe, &publish));
    assert!(block_on(poll_once(driver.as_mut())).is_none());
    let available: Vec<_> = events
        .take()
        .into_iter()
        .map(|event| match event {
            Event::Ready {
                path: Path::Button(ep),
                initial: None,
                ..
            } => ep,
            _ => panic!("Only working buttons may report readiness"),
        })
        .collect();
    assert_eq!(available, [2, 3, 4]);
    assert_eq!(reports.routes.borrow().len(), 3);
    Ok(())
}

#[test]
fn mixed_group_routes_events_by_endpoint_and_primes_each_cursor() -> Result<()> {
    use rs_matter::{
        im::{EventData, EventDataTimestamp, EventPriority},
        tlv::TLVWrite,
    };
    let reports = Reports::default();
    let a = Path::Button(2);
    let b = Path::Button(3);
    let power = Path::Power(1);
    let press = |number| Value::Button { count: 1, number };
    let register = || {
        reports.register(
            KEY,
            vec![
                Member {
                    path: a,
                    last: Some(press(15)),
                },
                Member {
                    path: b,
                    last: Some(press(17)),
                },
                Member {
                    path: power,
                    last: Some(Value::Power(false)),
                },
            ],
            60,
        )
    };
    let send = |a_number, b_number| -> Result<()> {
        let mut data = [0; 16];
        let mut fields = WriteBuf::new(&mut data);
        fields.start_struct(&TLVTag::Context(7))?;
        fields.u8(&TLVTag::Context(0), 1)?;
        fields.u8(&TLVTag::Context(1), 1)?;
        fields.end_container()?;
        let event = |path: Path, number| {
            EventResp::Data(EventData::new(
                EventPath::from_gp(&path.address()),
                number,
                EventPriority::Info,
                EventDataTimestamp::SystemTimestamp(0),
                TLVElement::new(fields.as_slice()),
            ))
        };
        let mut buf = [0; 192];
        let mut raw = WriteBuf::new(&mut buf);
        [event(b, b_number), event(a, a_number)]
            .as_slice()
            .to_tlv(&TLVTag::Anonymous, &mut raw)?;
        let mut attrs = [0; 80];
        let mut report = attribute(&mut attrs, AttrPath::from_gp(&power.address()), true)?;
        report.event_reports = Some(TLVArray::from_tlv(&TLVElement::new(raw.as_slice()))?);
        assert_eq!(reports.dispatch(KEY, &report), Ok(()));
        Ok(())
    };
    let mut stream = register()?;
    assert_eq!(
        stream.initial,
        [(a, None), (b, None), (power, Some(Value::Power(false)))]
    );
    send(16, 17)?;
    send(16, 18)?;
    let fresh = |stream: &mut Subscription<'_>| {
        let (_, path, value) = block_on(poll_once(stream.next_timed())).unwrap().unwrap();
        (path, value)
    };
    assert_eq!(fresh(&mut stream), (power, Value::Power(true)));
    assert_eq!(fresh(&mut stream), (a, press(16)));
    assert_eq!(fresh(&mut stream), (b, press(18)));
    assert!(block_on(poll_once(stream.next_timed())).is_none());
    drop(stream);
    let mut restored = register()?;
    send(16, 18)?;
    assert_eq!(fresh(&mut restored), (power, Value::Power(true)));
    assert!(block_on(poll_once(restored.next_timed())).is_none());
    send(19, 20)?;
    assert_eq!(fresh(&mut restored), (b, press(20)));
    assert_eq!(fresh(&mut restored), (a, press(19)));
    Ok(())
}
