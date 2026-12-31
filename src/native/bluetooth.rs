//! Linux BLE transport for factory-new Thread devices. Discovery only
//! selects a candidate. The commissioner authenticates it before provisioning.

use std::{
    future::{Future, pending, poll_fn},
    net::UdpSocket,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
    time::Duration,
};

use crate::ble::{open_bluez, scan_window};
use anyhow::{Context, Result, anyhow, bail, ensure};
use async_io::{Async, Timer};
use futures_lite::future::or;
use matter_commissioning::{Discriminator, Passcode, encode_manual_code, parse_manual_code};
use rs_matter::{
    Matter,
    crypto::Crypto,
    error::ErrorCode,
    pairing::{
        DiscoveryCapabilities,
        qr::{CommFlowType, QrPayload, TOTAL_PAYLOAD_DATA_SIZE_IN_BYTES},
    },
    tlv::TLVElement,
    transport::network::{
        Address, BtAddr, ChainedNetwork, NetworkSend, NoNetwork,
        btp::{AdvData, bluez},
        mdns::CommissionableFilter,
    },
    utils::codec::base38,
};
use zbus::Connection;
use zeroize::Zeroizing;

pub(super) use rs_matter::transport::network::btp::Btp;

const ADAPTER: &str = "hci0";

/// Once ConnectNetwork is in flight the device may drop BLE to start Thread.
/// Keep the UDP transport alive and let the commissioner confirm over CASE.
#[derive(Clone)]
pub(super) struct Handoff {
    connecting: Arc<AtomicBool>,
    closed: async_channel::Receiver<()>,
    signal: async_channel::Sender<()>,
}

impl Default for Handoff {
    fn default() -> Self {
        let (signal, closed) = async_channel::bounded(1);
        Self {
            connecting: Arc::default(),
            closed,
            signal,
        }
    }
}

impl Handoff {
    pub(super) fn connecting(&self) {
        self.connecting.store(true, Ordering::Release);
    }

    pub(super) async fn disconnected(&self) {
        self.signal.closed().await;
    }

    #[cfg(test)]
    pub(super) fn end_test_link(&self) -> Result<()> {
        self.link_ended()
    }

    fn link_ended(&self) -> Result<()> {
        ensure!(
            self.connecting.load(Ordering::Acquire),
            "Bluetooth connection ended before Thread setup. Wake the device and retry nearby."
        );
        self.closed.close();
        Ok(())
    }
}

/// A label or advertisement may omit one or both IDs. Every known value
/// must agree with Basic Information on the session used for attestation.
#[derive(Clone, Copy, Default)]
pub(super) struct DeviceIds {
    pub vendor: Option<u16>,
    pub product: Option<u16>,
}

impl DeviceIds {
    // Only setup and discovery use zero to mean unknown. Never discard a
    // previously observed ID when a later advertisement omits it.
    fn with_ids(mut self, vendor: u16, product: u16) -> Option<Self> {
        if vendor != 0 {
            if !super::production_vendor(vendor) || self.vendor.is_some_and(|id| id != vendor) {
                return None;
            }
            self.vendor = Some(vendor);
        }
        if product != 0 {
            if self.product.is_some_and(|id| id != product) {
                return None;
            }
            self.product = Some(product);
        }
        Some(self)
    }
}

// Avoid Debug on types containing setup data or a Bluetooth address.
pub(super) struct Peer {
    pub address: BtAddr,
    pub passcode: u32,
    pub expected: DeviceIds,
    pub handoff: Handoff,
}

pub(super) fn valid_setup(code: &str) -> bool {
    Setup::parse(code).is_ok()
}

struct Setup {
    passcode: u32,
    discriminator: Discriminator,
    expected: DeviceIds,
}

impl Setup {
    fn parse(code: &str) -> Result<Self> {
        let code = code.trim();
        ensure!(
            code.is_ascii() && code.len() <= 1024,
            "Invalid Matter setup code"
        );
        let (passcode, discriminator, vendor, product) = if let Some(body) =
            code.strip_prefix("MT:")
        {
            // rs-matter accepts the optional TLV fields on printed labels.
            // Keep Base38 punctuation intact, including '-' in QR strings.
            let mut buf = Zeroizing::new([0; 640]);
            let qr = QrPayload::parse(code, buf.as_mut())
                .map_err(|_| anyhow!("Invalid Matter QR payload"))?;
            ensure!(
                qr.version() == 0
                    && matches!(
                        qr.comm_flow(),
                        CommFlowType::Standard | CommFlowType::UserIntent
                    ),
                "Unsupported Matter commissioning flow"
            );
            ensure!(
                qr.discovery_capabilities()
                    .contains(DiscoveryCapabilities::BLE),
                "This QR code does not advertise Bluetooth pairing"
            );
            if !qr.optional_data().is_empty() {
                let optional = TLVElement::new(qr.optional_data());
                optional.confirm_anon()?;
                optional.structure()?;
                ensure!(
                    optional.raw_value()?.len() + 1 == qr.optional_data().len(),
                    "Unexpected extra data in Matter QR payload"
                );
            }
            let len = TOTAL_PAYLOAD_DATA_SIZE_IN_BYTES + qr.optional_data().len();
            let fields = (
                Passcode::new(qr.passcode()).map_err(|_| anyhow!("Invalid Matter setup PIN"))?,
                Discriminator::new(qr.discriminator())
                    .map_err(|_| anyhow!("Invalid QR discriminator"))?,
                qr.vid(),
                qr.pid(),
            );
            // The SDK's streaming decoder can stop short of malformed
            // suffixes. Require the full input to round-trip without loss.
            ensure!(
                buf[TOTAL_PAYLOAD_DATA_SIZE_IN_BYTES - 1] & 0xf0 == 0
                    && base38::encode(&buf[..len]).eq(body.chars()),
                "Invalid Matter QR payload"
            );
            fields
        } else {
            let digits = Zeroizing::new(
                code.chars()
                    .filter(|c| !c.is_ascii_whitespace() && *c != '-')
                    .collect::<String>(),
            );
            let manual = parse_manual_code(&digits)
                .map_err(|_| anyhow!("Invalid Matter number. Check all 11 or 21 digits."))?;
            ensure!(
                Zeroizing::new(encode_manual_code(&manual)) == digits,
                "Invalid Matter number"
            );
            (
                manual.passcode,
                manual.discriminator,
                manual.vendor_id.unwrap_or_default(),
                manual.product_id.unwrap_or_default(),
            )
        };
        let expected = DeviceIds::default()
            .with_ids(vendor, product)
            .context("The setup code uses a test or reserved Matter vendor ID")?;
        Ok(Self {
            passcode: passcode.as_u32(),
            discriminator,
            expected,
        })
    }

    fn filter(&self) -> CommissionableFilter {
        let d = self.discriminator;
        CommissionableFilter {
            discriminator: (!d.is_short()).then(|| d.as_u16()),
            short_discriminator: d.is_short().then(|| d.short()),
            ..Default::default()
        }
    }

    // Returning Some stops discovery immediately on ambiguity.
    fn observe(&self, found: &mut Option<Peer>, address: BtAddr, adv: &AdvData) -> Option<()> {
        if !self.discriminator.matches_advertised(adv.discriminator()) {
            return None;
        }
        if let Some(peer) = found {
            if peer.address != address {
                // A second address is ambiguous only if it also fits the label.
                return self.expected.with_ids(adv.vid(), adv.pid()).map(|_| ());
            }
            let Some(expected) = peer.expected.with_ids(adv.vid(), adv.pid()) else {
                // One address reported inconsistent identities.
                return Some(());
            };
            peer.expected = expected;
            return None;
        }
        let expected = self.expected.with_ids(adv.vid(), adv.pid())?;
        *found = Some(Peer {
            address,
            passcode: self.passcode,
            expected,
            handoff: Handoff::default(),
        });
        None
    }
}

async fn discover(bus: &Connection, setup: &Setup) -> Result<Peer> {
    let filter = setup.filter();
    eprintln!("Looking for a matching Matter-over-Thread device on Bluetooth…");
    // Manual codes contain only four discriminator bits. Allow a full
    // discovery window to detect ambiguity instead of picking arbitrarily.
    for _ in 0..4 {
        let mut found: Option<Peer> = None;
        scan_window(bus, Duration::from_secs(5), |addr, adv| {
            ensure!(
                !adv.matches(&filter) || setup.observe(&mut found, addr, adv).is_none(),
                "Ambiguous Bluetooth discovery. Open pairing on only one device or use its QR code."
            );
            Ok(())
        })
        .await?;
        if let Some(peer) = found {
            return Ok(peer);
        }
    }
    bail!(
        "No matching Matter-over-Thread device found. Reopen pairing on the device and move it closer."
    )
}

// The BTP sender normally queues packets even before a handshake. Do not
// buffer late messages for a closed session. A full BTP send queue would
// hold up the SDK's shared transmit loop and unrelated UDP subscriptions.
struct Connected<'a>(&'a Btp);

impl NetworkSend for Connected<'_> {
    async fn send_to(&mut self, data: &[u8], addr: Address) -> Result<(), rs_matter::error::Error> {
        let peer = addr.btp().ok_or(ErrorCode::NoNetworkInterface)?;
        let mut send = std::pin::pin!(self.0.send(data, peer));
        // A reset also wakes a send blocked on a full queue. Check again
        // on that wakeup so the stale frame cannot enter a new session.
        poll_fn(|cx| {
            if self.0.is_session_established(peer) {
                send.as_mut().poll(cx)
            } else {
                Poll::Ready(Err(ErrorCode::NoNetworkInterface.into()))
            }
        })
        .await
    }
}

/// A single transport runs for the controller's entire lifetime. Starting
/// or ending a pairing session must leave the Thread subscriptions running.
pub(super) async fn transport<C: Crypto>(
    matter: &Matter<'_>,
    crypto: &C,
    udp: &Async<UdpSocket>,
    btp: &Btp,
) -> Result<()> {
    let tx = ChainedNetwork::new(Address::is_btp, Connected(btp), udp);
    let rx = ChainedNetwork::new(Address::is_btp, btp, udp);
    let _ = matter.run(crypto, tx, rx, NoNetwork).await;
    bail!("Matter Bluetooth and UDP transport stopped")
}

struct Link<'a>(&'a Btp);

impl Drop for Link<'_> {
    fn drop(&mut self) {
        self.0.reset();
    }
}

/// One pairing at a time. Reset any buffered segments even if the caller
/// cancels the future during discovery, the handshake or a command.
pub(super) async fn run<F: Future<Output = Result<R>>, R>(
    btp: &Btp,
    code: &str,
    stage: &std::cell::Cell<super::PairStage>,
    pair: impl FnOnce(Peer) -> F,
) -> Result<R> {
    btp.reset();
    let _link = Link(btp);
    let setup = Setup::parse(code)?;
    let bus = open_bluez().await?;
    stage.set(super::PairStage::Scanning);
    let peer = match discover(&bus, &setup).await {
        Ok(peer) => peer,
        Err(error) => {
            let _ = bus.close().await;
            return Err(error);
        }
    };
    stage.set(super::PairStage::Connecting);
    eprintln!("Connecting to the device over Bluetooth…");
    let address = peer.address;
    let handoff = peer.handoff.clone();
    let central = async {
        // BlueZ diagnostics can contain the peer address. Provide a local
        // phase-specific error instead of forwarding D-Bus error strings.
        let _ = bluez::run_central(&bus, Some(ADAPTER), address, btp).await;
        btp.reset();
        handoff.link_ended()?;
        pending::<Result<R>>().await
    };
    let operation = async {
        let ready = async {
            while !btp.is_session_established(address) {
                Timer::after(Duration::from_millis(25)).await;
            }
            Ok(())
        };
        let timeout = async {
            Timer::after(Duration::from_secs(40)).await;
            bail!("Bluetooth handshake timed out. Wake the device and try again nearby.")
        };
        or(ready, timeout).await?;
        stage.set(super::PairStage::Verifying);
        eprintln!("Bluetooth connected. Verifying the device…");
        pair(peer).await
    };
    let result = or(central, operation).await;
    // Own a private bus connection so dropping a pending GATT future releases
    // this client's notification subscription even on an early pairing error.
    let _ = bus.close().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_lite::future::{block_on, poll_once};
    use matter_commissioning::{CommissioningFlow, SetupPayload, encode_qr};
    use rs_matter::basic_info::BasicInfoConfig;

    const PEER: BtAddr = BtAddr([0xbb; 6]);
    const IKEA: u16 = 0x117c;
    const OTHER: u16 = 0x1234;

    #[test]
    #[ignore = "requires Linux hci0 powered on and access to the BlueZ system bus"]
    fn bluez_scan_smoke() -> Result<()> {
        block_on(async {
            let bus = open_bluez().await?;
            // Discard every advertisement. No peer selection or GATT connection.
            let result = scan_window(&bus, Duration::from_secs(5), |_, _| Ok(())).await;
            let _ = bus.close().await;
            result
        })
    }

    fn label() -> SetupPayload {
        SetupPayload {
            version: 0,
            vendor_id: Some(IKEA),
            product_id: Some(21),
            commissioning_flow: CommissioningFlow::Standard,
            discovery_capabilities: matter_commissioning::DiscoveryCapabilities::BLE,
            discriminator: Discriminator::new(0x123).unwrap(),
            passcode: Passcode::new(20_202_021).unwrap(),
        }
    }

    fn adv(vid: u16, pid: u16, disc: u16) -> AdvData {
        AdvData::new(
            &BasicInfoConfig {
                vid,
                pid,
                ..BasicInfoConfig::new()
            },
            disc,
        )
    }

    fn candidate(setup: &Setup, adv: &AdvData) -> Option<Peer> {
        let mut found = None;
        assert!(setup.observe(&mut found, PEER, adv).is_none());
        found
    }

    fn short_setup() -> Result<Setup> {
        let mut payload = label();
        payload.vendor_id = None;
        payload.product_id = None;
        Setup::parse(&encode_manual_code(&payload))
    }

    #[test]
    fn typed_code_preserves_leading_zero_and_checks_for_ambiguity() -> Result<()> {
        let mut payload = label();
        payload.vendor_id = None;
        payload.product_id = None;
        let digits = encode_manual_code(&payload);
        assert!(digits.starts_with('0'));
        let setup = Setup::parse(&format!(
            "{}-{} {}",
            &digits[..4],
            &digits[4..7],
            &digits[7..]
        ))?;
        let hidden = adv(0, 0, 0x1ff);
        assert!(hidden.matches(&setup.filter()));
        assert!(!adv(IKEA, 21, 0x200).matches(&setup.filter()));
        let mut found = None;
        assert!(setup.observe(&mut found, PEER, &hidden).is_none());
        let ids = found.as_ref().unwrap().expected;
        assert!(ids.vendor.is_none() && ids.product.is_none());
        assert!(setup.observe(&mut found, PEER, &hidden).is_none());
        assert!(setup.observe(&mut found, BtAddr([1; 6]), &hidden).is_some());
        Ok(())
    }

    #[test]
    fn qr_selects_full_discriminator_and_product() -> Result<()> {
        let payload = label();
        let setup = Setup::parse(&encode_qr(&payload)?)?;
        let hidden = adv(0, 0, 0x123);
        let peer = candidate(&setup, &hidden).unwrap();
        assert_eq!(peer.expected.product, Some(21));
        assert_eq!(peer.expected.vendor, Some(IKEA));
        assert!(peer.passcode == payload.passcode.as_u32());
        assert!(hidden.matches(&setup.filter()));
        assert!(candidate(&setup, &adv(IKEA, 22, 0x123)).is_none());
        assert!(candidate(&setup, &adv(IKEA, 21, 0x124)).is_none());
        assert!(candidate(&setup, &adv(OTHER, 21, 0x123)).is_none());
        let mut found = Some(peer);
        let other = BtAddr([1; 6]);
        assert!(
            setup
                .observe(&mut found, other, &adv(OTHER, 21, 0x123))
                .is_none()
        );
        assert!(setup.observe(&mut found, other, &hidden).is_some());
        Ok(())
    }

    #[test]
    fn qr_and_extended_codes_retain_each_id_during_anonymous_discovery() -> Result<()> {
        for (vendor, product) in [(OTHER, 21), (OTHER, 0), (0, 21), (0, 0)] {
            let mut payload = label();
            payload.vendor_id = Some(vendor);
            payload.product_id = Some(product);
            for (code, short_discriminator) in [
                (encode_qr(&payload)?, false),
                (encode_manual_code(&payload), true),
            ] {
                let setup = Setup::parse(&code)?;
                for (vid, pid) in [(0, 0), (OTHER, 0), (0, 21), (OTHER, 21)] {
                    let ids = candidate(&setup, &adv(vid, pid, 0x123)).unwrap().expected;
                    assert_eq!(ids.vendor, (vendor != 0 || vid != 0).then_some(OTHER));
                    assert_eq!(ids.product, (product != 0 || pid != 0).then_some(21));
                }
                assert_eq!(
                    candidate(&setup, &adv(IKEA, 0, 0x123)).is_none(),
                    vendor != 0
                );
                assert_eq!(
                    candidate(&setup, &adv(0, 22, 0x123)).is_none(),
                    product != 0
                );
                // Both manual forms carry only the top four discriminator bits.
                assert_eq!(
                    candidate(&setup, &adv(0, 0, 0x1fc)).is_some(),
                    short_discriminator
                );
            }
        }
        Ok(())
    }

    #[test]
    fn short_code_retains_each_advertised_id_and_rejects_conflicts() -> Result<()> {
        let setup = short_setup()?;
        for (first, second) in [((OTHER, 0), (0, 21)), ((0, 21), (OTHER, 0))] {
            let mut found = None;
            for (vendor, product) in [first, second, (0, 0)] {
                assert!(
                    setup
                        .observe(&mut found, PEER, &adv(vendor, product, 0x1fa))
                        .is_none()
                );
                if (vendor, product) == first {
                    let ids = found.as_ref().unwrap().expected;
                    assert_eq!(ids.vendor, (vendor != 0).then_some(OTHER));
                    assert_eq!(ids.product, (product != 0).then_some(21));
                }
            }
            let ids = found.as_ref().unwrap().expected;
            assert_eq!((ids.vendor, ids.product), (Some(OTHER), Some(21)));
            for conflict in [adv(IKEA, 0, 0x1fa), adv(0, 22, 0x1fa)] {
                assert!(setup.observe(&mut found, PEER, &conflict).is_some());
            }
        }
        Ok(())
    }

    #[test]
    fn discovery_rejects_test_and_reserved_vendors_even_with_a_short_code() -> Result<()> {
        let short = short_setup()?;
        for vendor in [1, IKEA, OTHER, 0xfff0, 0xfff1, 0xfff4, 0xfff5, 0xffff] {
            let mut payload = label();
            payload.vendor_id = Some(vendor);
            let production = vendor <= 0xfff0;
            assert_eq!(valid_setup(&encode_qr(&payload)?), production);
            assert_eq!(valid_setup(&encode_manual_code(&payload)), production);
            assert_eq!(
                candidate(&short, &adv(vendor, 0, 0x123)).is_some(),
                production
            );
        }
        Ok(())
    }

    #[test]
    fn qr_accepts_one_optional_structure_and_requires_a_complete_payload() -> Result<()> {
        let code = encode_qr(&label())?;
        let mut bytes: Vec<u8> = base38::decode(&code[3..]).collect::<Result<_, _>>()?;
        let qr = |data: &[u8]| format!("MT:{}", base38::encode(data).collect::<String>());
        bytes.extend_from_slice(&[0x15, 0x2c, 0, 1, b'X', 0x18]); // Optional serial number
        Setup::parse(&qr(&bytes))?;
        assert!(Setup::parse(&format!("{}!", qr(&bytes))).is_err());
        bytes.push(0x18);
        assert!(Setup::parse(&qr(&bytes)).is_err());
        bytes.truncate(TOTAL_PAYLOAD_DATA_SIZE_IN_BYTES);
        bytes[TOTAL_PAYLOAD_DATA_SIZE_IN_BYTES - 1] |= 0xf0;
        assert!(Setup::parse(&qr(&bytes)).is_err());
        Ok(())
    }

    #[test]
    fn errors_do_not_echo_setup_material() {
        let mut payload = label();
        payload.discovery_capabilities = matter_commissioning::DiscoveryCapabilities::ON_NETWORK;
        let mut bad = encode_manual_code(&payload);
        let digit = if bad.pop() == Some('9') { '0' } else { '9' };
        bad.push(digit);
        for code in [bad, encode_qr(&payload).unwrap(), "MT:INVALID!".to_owned()] {
            let error = Setup::parse(&code).err().unwrap();
            assert!(!format!("{error:#}").contains(&code));
        }
    }

    #[test]
    fn bluetooth_loss_only_hands_off_after_connect_network() {
        let handoff = Handoff::default();
        assert!(handoff.link_ended().is_err());
        let listener = handoff.clone();
        handoff.connecting();
        assert!(block_on(poll_once(listener.disconnected())).is_none());
        handoff.link_ended().unwrap();
        assert!(block_on(poll_once(listener.disconnected())).is_some());
    }

    #[test]
    fn cancelled_link_clears_the_send_queue_and_can_pair_again() -> Result<()> {
        let btp = Btp::new();
        let mut send = Connected(&btp);
        for address in [PEER, BtAddr([0xcc; 6])] {
            let mut bytes = [0; 512];
            let device = Btp::new();
            let mtu = Some(200);
            {
                let mut attempt = Box::pin(async {
                    let _link = Link(&btp);
                    btp.set_initiator(true);
                    let len = btp.process_outgoing(mtu, &mut bytes).unwrap();
                    device
                        .process_incoming(mtu, BtAddr([0xaa; 6]), &bytes[..len])
                        .unwrap();
                    let len = device.process_outgoing(mtu, &mut bytes).unwrap();
                    btp.process_incoming(mtu, address, &bytes[..len]).unwrap();
                    pending::<()>().await
                });
                assert!(block_on(poll_once(attempt.as_mut())).is_none());
                assert!(btp.is_session_established(address));
                // Cancel with data still queued. The next handshake and
                // send must both succeed without waiting for a timeout.
                block_on(poll_once(send.send_to(&[1], Address::Btp(address)))).unwrap()?;
                let mut blocked = std::pin::pin!(send.send_to(&[2], Address::Btp(address)));
                assert!(block_on(poll_once(blocked.as_mut())).is_none());
                drop(attempt);
                assert!(block_on(poll_once(blocked)).is_some_and(|r| r.is_err()));
            }
            assert!(!btp.is_session_established(address));
            assert!(block_on(send.send_to(&[2], Address::Btp(address))).is_err());
        }
        Ok(())
    }
}
