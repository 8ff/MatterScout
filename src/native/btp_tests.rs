//! Two SDK BTP engines exchange GATT frames in memory. The operational
//! session still has to discover the node and authenticate over loopback UDP.
//! Frame pump adapted from Project CHIP's rs-matter-transport 0.5.1 tests
//! (Copyright (c) 2024-2026 Project CHIP Authors, Apache-2.0).

use std::{future::pending, net::SocketAddr, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use async_io::Timer;
use futures_lite::future::{block_on, or};
use rs_matter::{
    Matter,
    cert::MAX_CERT_TLV_AND_ASN1_LEN,
    crypto::{TEST_DAC_PRIVKEY, default_crypto},
    dm::devices::test::{
        TEST_BASIC_COMM, TEST_DEV_ATT, TEST_DEV_COMM, TEST_DEV_DET, TEST_PID, TEST_VID,
    },
    persist::DirKvBlobStore,
    transport::network::{Address, BtAddr, btp::Btp},
    utils::futures::{Coalesce, select4},
};

use super::{
    DEVICE, PLUG, accessory,
    bluetooth::{self, Handoff},
    commission, controller,
    identity::Identity,
    interview, socket,
};

const CENTRAL: BtAddr = BtAddr([0xaa; 6]);
pub(super) const PERIPHERAL: BtAddr = BtAddr([0xbb; 6]);

#[derive(Clone, Copy)]
enum Scenario {
    Concurrent,
    RadioSwitch,
    Interrupted,
    ProductionTrust,
}

async fn gatt(
    central: &Btp,
    link: &accessory::TestLink,
    mtu: u16,
    disconnect: Option<&Handoff>,
) -> Result<()> {
    central.set_initiator(true);
    let mut frame = [0; 512];
    loop {
        if let Some(handoff) = disconnect.filter(|_| link.joined()) {
            // The accessory accepted ConnectNetwork. Stop carrying frames
            // before its response can reach the commissioner.
            central.reset();
            link.btp.reset();
            handoff.end_test_link()?;
            return pending().await;
        }
        for (from, addr, to) in [
            (central, CENTRAL, &link.btp),
            (&link.btp, PERIPHERAL, central),
        ] {
            let n = from.process_outgoing(Some(mtu), &mut frame)?;
            ensure!(n <= usize::from(mtu) - 3, "GATT frame exceeds the MTU");
            if n > 0 {
                to.process_incoming(Some(mtu), addr, &frame[..n])?;
            }
        }
        Timer::after(Duration::from_millis(1)).await;
    }
}

async fn exercise(mtu: u16, scenario: Scenario) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let device_store = DirKvBlobStore::new(dir.path().join("accessory"));
    let device_socket = socket()?;
    let SocketAddr::V6(peer) = device_socket.get_ref().local_addr()? else {
        bail!("Expected IPv6 loopback")
    };
    let link = accessory::TestLink::default();
    let central = Btp::new();
    let handoff = Handoff::default();
    let switch = matches!(scenario, Scenario::RadioSwitch);
    let udp = socket()?;
    let matter = Matter::new(
        &TEST_DEV_DET,
        TEST_DEV_COMM,
        &TEST_DEV_ATT,
        udp.get_ref().local_addr()?.port(),
    );
    let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), TEST_DAC_PRIVKEY);
    let (interrupt, interrupted) = async_channel::bounded(1);
    let resolver = async {
        if matches!(scenario, Scenario::Interrupted) {
            // Withhold the first operational address. Dropping enrollment
            // here is a stop after ConnectNetwork, before CommissioningComplete.
            matter
                .transport()
                .mdns_responder()
                .wait_resolve_request()
                .await;
            interrupt.send(()).await?;
        }
        controller::resolve(&matter, peer).await
    };
    let operation = async {
        let identity = Identity::create(dir.path(), &crypto)?;
        let fabric = identity.install(&matter, &crypto)?;
        let mut buf = [0; MAX_CERT_TLV_AND_ASN1_LEN];
        let mut issuer = identity.issuer(&mut buf)?;
        while !central.is_session_established(PERIPHERAL) {
            Timer::after(Duration::from_millis(2)).await;
        }
        if matches!(scenario, Scenario::ProductionTrust) {
            let target = commission::BleTarget {
                fabric,
                node: DEVICE,
                peer: PERIPHERAL,
                passcode: u32::from_le_bytes(*TEST_BASIC_COMM.password.access()),
                expected: Default::default(),
                dataset: accessory::FIXTURE_DATASET,
                handoff: handoff.clone(),
            };
            let error = commission::enroll_ble(&matter, &crypto, &mut issuer, target, |_| {
                panic!("Untrusted fixture reached the inventory")
            })
            .await
            .err()
            .context("Production trusted a test device")?;
            assert_eq!(error.to_string(), "Verifying the device attestation");
            assert!(!link.joined());
            return Ok(());
        }
        let mut reserved = false;
        let enroll = commission::enroll_btp_fixture(
            &matter,
            &crypto,
            &mut issuer,
            fabric,
            handoff.clone(),
            |r| {
                assert!(!link.joined());
                assert_eq!((r.vendor, r.product, r.node), (TEST_VID, TEST_PID, DEVICE));
                assert_eq!(r.device_index.get(), 1);
                reserved = true;
                Ok(())
            },
        );
        let device = or(async { enroll.await.map(Some) }, async {
            interrupted.recv().await?;
            Ok(None)
        })
        .await?;
        assert!(reserved && link.joined());
        let plug = controller::Device {
            matter: &matter,
            crypto: &crypto,
            fabric,
            node: DEVICE,
        };
        let Some(device) = device else {
            assert!(matches!(scenario, Scenario::Interrupted));
            assert!(plug.session().is_none());
            // The accessory still answers a trusted CASE read! That alone
            // cannot justify publishing an interrupted reservation as active.
            assert!(!plug.power(PLUG.endpoint).await?);
            assert!(plug.session().is_some());
            let inventory = interview::interview_fixture(&plug).await?;
            assert!(inventory.has(PLUG.endpoint, "6/0"));
            commission::forget_case(&matter, fabric, DEVICE);
            assert!(plug.session().is_none());
            return Ok(());
        };
        if switch {
            assert!(!central.is_session_established(PERIPHERAL));
        }
        assert!(matter.with_state(|s| {
            s.sessions.get_for_node(fabric, device.node).is_some_and(
                |session| matches!(session.get_peer_addr(), Address::Udp(addr) if addr.ip().is_loopback()),
            )
        }));
        assert!(!plug.power(PLUG.endpoint).await?);
        Ok(())
    };
    let bridge = gatt(&central, &link, mtu, switch.then_some(&handoff));
    select4(
        bluetooth::transport(&matter, &crypto, &udp, &central),
        resolver,
        link.run(&device_socket, device_store),
        or(bridge, operation),
    )
    .coalesce()
    .await
}

fn check(mtu: u16, scenario: Scenario) -> Result<()> {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            block_on(or(exercise(mtu, scenario), async {
                Timer::after(Duration::from_secs(30)).await;
                bail!("In-memory BTP commissioning timed out")
            }))
        })?
        .join()
        .unwrap()
}

#[test]
fn minimum_mtu_fragments_and_reassembles_commissioning() -> Result<()> {
    check(23, Scenario::Concurrent)
}

#[test]
fn losing_ble_during_connect_requires_operational_confirmation() -> Result<()> {
    check(247, Scenario::RadioSwitch)
}

#[test]
fn interrupted_enrollment_can_answer_case_before_commit() -> Result<()> {
    check(247, Scenario::Interrupted)
}

#[test]
fn production_rejects_the_fixture_before_provisioning_thread() -> Result<()> {
    check(247, Scenario::ProductionTrust)
}
