//! Authenticate a new device over BLE, provision Thread, then confirm it over
//! its new CASE session. The local simulator exercises the same trust checks
//! with pinned test certificates on an IPv6 loopback socket.
//!
//! The primary network interface lives on endpoint zero. A device with more
//! than one interface can expose Thread on another endpoint. Discover all
//! Network Commissioning feature maps before selecting a single enabled
//! Thread interface. Never change which interfaces are enabled.
//!
//! Adapted from rs-matter-onboard 0.5.1 (Copyright 2026 Project CHIP Authors,
//! Apache-2.0). Phase one uses the generated cluster clients so all attestation
//! checks run before issuing an operational certificate. The SDK drives CASE
//! establishment, operational discovery and CommissioningComplete.

use std::{
    collections::BTreeSet,
    net::{Ipv6Addr, SocketAddrV6},
    num::NonZeroU8,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use futures_lite::future::or;
use rs_matter::{
    Matter,
    cert::{MAX_CERT_TLV_LEN, r#gen::VALID_FOREVER},
    crypto::{CanonAeadKey, Crypto, Rng},
    dm::{
        GlobalElements, ROOT_ENDPOINT_ID as ROOT,
        clusters::decl::{
            basic_information::BasicInformationClient,
            general_commissioning::{CommissioningErrorEnum, GeneralCommissioningClient},
            network_commissioning::{
                self as network, Feature, NetworkCommissioningClient,
                NetworkCommissioningStatusEnum,
            },
            operational_credentials::{
                CertificateChainTypeEnum, NodeOperationalCertStatusEnum,
                OperationalCredentialsClient,
            },
        },
        networks::wireless::ThreadTLV,
    },
    error::ErrorCode,
    im::{AttrPath, AttrResp, GenericPath, ImClient},
    onboard::{Commissioner, noc::NocGenerator},
    sc::ExchangeInitiator,
    tlv::OctetStr,
    transport::{
        exchange::Exchange,
        network::{Address, BtAddr},
    },
};

use super::{
    attestation::{self, Evidence},
    bluetooth::{DeviceIds, Handoff},
};

const FAIL_SAFE_SECONDS: u16 = 120;

// Reservations are durable partway through the first fail-safe. The device
// may have accepted one renewal just before the first one expired. Allow
// both windows and some slack before probing an interrupted enrollment.
pub(super) const RECOVERY_DELAY: Duration = Duration::from_secs(2 * FAIL_SAFE_SECONDS as u64 + 5);

/// A cached CASE session can predate the peer committing or rolling back
/// its provisional fabric. Recovery must establish a new one from scratch.
pub(super) fn forget_case(matter: &Matter<'_>, fabric: NonZeroU8, node: u64) {
    let removed = matter.with_state(|s| s.sessions.remove_case_for_peer(fabric, node));
    if removed != 0 {
        matter.transport().notify_session_removed();
    }
}

/// No Debug implementation. The passcode and dataset are private.
pub(super) struct BleTarget<'a> {
    pub fabric: NonZeroU8,
    pub node: u64,
    pub peer: BtAddr,
    pub passcode: u32,
    pub expected: DeviceIds,
    pub dataset: &'a [u8],
    pub handoff: Handoff,
}

#[derive(Clone, Copy)]
pub(super) struct Reservation {
    pub node: u64,
    pub vendor: u16,
    pub product: u16,
    pub device_index: NonZeroU8,
}

struct Target<'a> {
    fabric: NonZeroU8,
    node: u64,
    peer: Peer,
    passcode: u32,
    expected: DeviceIds,
    dataset: &'a [u8],
    handoff: Handoff,
}

/// The transport determines the verification policy. Real BLE peers cannot
/// select the fixture credentials, even if they advertise the SDK's test IDs.
#[derive(Clone, Copy)]
enum Peer {
    Ble(BtAddr),
    Fixture(Fixture),
}

#[derive(Clone, Copy)]
enum Fixture {
    Loopback(u16),
    #[cfg(test)]
    InMemory,
}

impl Peer {
    fn address(self) -> Address {
        match self {
            Self::Ble(addr) => Address::Btp(addr),
            Self::Fixture(Fixture::Loopback(port)) => {
                Address::Udp(SocketAddrV6::new(Ipv6Addr::LOCALHOST, port, 0, 0).into())
            }
            #[cfg(test)]
            Self::Fixture(Fixture::InMemory) => Address::Btp(super::btp_tests::PERIPHERAL),
        }
    }
}

/// ConnectNetwork takes the raw, network-order Extended PAN ID. Check the
/// entire dataset up front because the SDK iterator stops at malformed input.
fn thread_network_id(dataset: &[u8]) -> Result<&[u8]> {
    const EXTENDED_PAN_ID: u8 = 2;
    ensure!(dataset.len() <= 254, "Thread dataset is too large");
    let mut consumed = 0;
    let mut network_id = None;
    for (tag, bytes) in ThreadTLV::new(dataset) {
        consumed += 2 + bytes.len();
        if tag == EXTENDED_PAN_ID {
            ensure!(
                bytes.len() == 8 && network_id.is_none(),
                "Invalid Thread Extended PAN ID"
            );
            network_id = Some(bytes);
        }
    }
    ensure!(consumed == dataset.len(), "Malformed Thread dataset");
    network_id.context("Missing Thread Extended PAN ID")
}

/// Persist the verified device as pending before it can join Thread. Only
/// promote it to active after commissioning over CASE returns successfully.
pub(super) async fn enroll_ble<C: Crypto>(
    matter: &Matter<'_>,
    crypto: &C,
    issuer: &mut NocGenerator<'_>,
    device: BleTarget<'_>,
    reserve: impl FnOnce(Reservation) -> Result<()>,
) -> Result<Reservation> {
    let target = Target {
        fabric: device.fabric,
        node: device.node,
        peer: Peer::Ble(device.peer),
        passcode: device.passcode,
        expected: device.expected,
        dataset: device.dataset,
        handoff: device.handoff,
    };
    commission(matter, crypto, issuer, target, reserve).await
}

/// The simulator can supply only its ephemeral UDP port. No caller-provided
/// address, passcode or device identity can select the test trust anchor.
pub(super) async fn enroll_fixture<C: Crypto>(
    matter: &Matter<'_>,
    crypto: &C,
    issuer: &mut NocGenerator<'_>,
    fabric: NonZeroU8,
    port: u16,
) -> Result<NonZeroU8> {
    ensure!(
        issuer.icac_id().is_some(),
        "The simulator requires an intermediate certificate"
    );
    ensure!(port != 0, "The simulator requires a local UDP port");
    let target = fixture_target(fabric, Fixture::Loopback(port), Handoff::default());
    let device = commission(matter, crypto, issuer, target, |_| Ok(())).await?;
    println!("Thread  •  test accessory joined the simulated network");
    Ok(device.device_index)
}

#[cfg(test)]
pub(super) async fn enroll_btp_fixture<C: Crypto>(
    matter: &Matter<'_>,
    crypto: &C,
    issuer: &mut NocGenerator<'_>,
    fabric: NonZeroU8,
    handoff: Handoff,
    reserve: impl FnOnce(Reservation) -> Result<()>,
) -> Result<Reservation> {
    let target = fixture_target(fabric, Fixture::InMemory, handoff);
    commission(matter, crypto, issuer, target, reserve).await
}

fn fixture_target(fabric: NonZeroU8, fixture: Fixture, handoff: Handoff) -> Target<'static> {
    use rs_matter::dm::devices::test::{TEST_BASIC_COMM, TEST_PID, TEST_VID};
    Target {
        fabric,
        node: super::controller::DEVICE,
        peer: Peer::Fixture(fixture),
        passcode: u32::from_le_bytes(*TEST_BASIC_COMM.password.access()),
        expected: DeviceIds {
            vendor: Some(TEST_VID),
            product: Some(TEST_PID),
        },
        dataset: super::accessory::FIXTURE_DATASET,
        handoff,
    }
}

fn check_ids(expected: DeviceIds, vendor: u16, product: u16) -> Result<()> {
    ensure!(
        expected.vendor.is_none_or(|id| id == vendor)
            && expected.product.is_none_or(|id| id == product),
        "The device in the pairing window has a different vendor or product ID"
    );
    Ok(())
}

async fn commission<C: Crypto>(
    matter: &Matter<'_>,
    crypto: &C,
    issuer: &mut NocGenerator<'_>,
    target: Target<'_>,
    reserve: impl FnOnce(Reservation) -> Result<()>,
) -> Result<Reservation> {
    ensure!(
        (1..=0xffff_ffef_ffff_ffff).contains(&target.node),
        "Invalid operational node ID"
    );
    let network_id = thread_network_id(target.dataset)?;
    matter.with_state(|state| -> Result<()> {
        let fabric = state.fabrics.fabric(target.fabric)?;
        ensure!(
            issuer.fabric_id() == fabric.fabric_id()
                && issuer.icac_id().is_some() != fabric.icac().is_empty(),
            "The certificate issuer does not match the controller fabric"
        );
        ensure!(
            target.node != fabric.node_id(),
            "Cannot assign the controller's node ID"
        );
        Ok(())
    })?;
    let id = Exchange::establish_pase(matter, crypto, target.peer.address(), target.passcode)
        .await
        .context("Establishing the pairing session")?;
    let mut session = Session {
        matter,
        crypto,
        id,
        armed: false,
    };
    let installed: Result<Reservation> = async {
        let (device, thread_endpoint) = session.install(issuer, &target).await?;
        reserve(device).context("Saving the verified device reservation")?;
        session
            .join_thread(thread_endpoint, target.dataset, network_id, &target.handoff)
            .await?;
        Ok(device)
    }
    .await;

    let mut scratch = [0; MAX_CERT_TLV_LEN];
    let commissioner = Commissioner::new(matter, crypto, target.fabric, issuer, &mut scratch);
    let device = match installed {
        Ok(device) => device,
        Err(error) => {
            // Never disarm a fail-safe the device didn't grant us. Its own
            // timer still expires if the reply or rollback is lost.
            let unconfirmed = session.armed && commissioner.disarm_fail_safe(id).await.is_err();
            commissioner.end_pase(id);
            if unconfirmed {
                return Err(error)
                    .context("Device rollback unconfirmed. Wait for its fail-safe to expire");
            }
            return Err(error);
        }
    };

    // Even if a node ID was reused, phase two must use the new credentials.
    forget_case(matter, target.fabric, target.node);
    let attempts = if matches!(target.peer, Peer::Ble(_)) {
        // A sleepy accessory can take tens of seconds to attach and register
        // with the border router. Each SDK discovery attempt waits up to 5 s.
        12
    } else {
        Commissioner::<&C>::DEFAULT_CASE_ATTEMPTS
    };
    let result = confirm_once(matter, crypto, target.fabric, target.node, attempts).await;
    commissioner.end_pase(id);
    result.context("Could not confirm commissioning over the new operational session")?;
    Ok(device)
}

/// The SDK's complete_via_case retry loop includes the final command. Only
/// retry discovery and CASE here. A lost command response leaves the durable
/// reservation pending until the device can be checked after the fail-safe.
async fn confirm_once(
    matter: &Matter<'_>,
    crypto: &impl Crypto,
    fabric: NonZeroU8,
    node: u64,
    mut attempts: u8,
) -> Result<()> {
    let exchange = loop {
        match Exchange::initiate(matter, crypto, fabric, node).await {
            Ok(exchange) => break exchange,
            Err(e)
                if attempts > 1
                    && (e.is_peer_unresponsive()
                        || matches!(
                            e.code(),
                            ErrorCode::NotFound | ErrorCode::NoSession | ErrorCode::Busy
                        )) =>
            {
                attempts -= 1;
            }
            Err(e) => return Err(e).context("Establishing the operational session"),
        }
    };
    let response = exchange
        .general_commissioning()
        .commissioning_complete(ROOT)
        .await?;
    let status = response.response()?.error_code()?;
    response.complete().await?;
    ensure!(
        status == CommissioningErrorEnum::OK,
        "Device refused commissioning completion ({status:?})"
    );
    Ok(())
}

const NETWORK_COMMISSIONING: u32 = network::FULL_CLUSTER.id;
const FEATURE_MAP: u32 = GlobalElements::FeatureMap as u32;

#[derive(Default)]
struct NetworkInterfaces {
    seen: BTreeSet<u16>,
    thread: Option<u16>,
}

impl NetworkInterfaces {
    fn record(&mut self, report: AttrResp<'_>) -> Result<()> {
        let data = match report {
            AttrResp::Data(data) => data,
            AttrResp::Status(status) => bail!(
                "Reading network interfaces returned {:?}",
                status.status.status
            ),
        };
        let (ep, cluster, attr) = data.path.to_gp().not_wildcard()?;
        ensure!(
            ep != u16::MAX
                && cluster == NETWORK_COMMISSIONING
                && attr == FEATURE_MAP
                && data.path.list_index.is_none(),
            "Unexpected network interface report"
        );
        ensure!(
            self.seen.insert(ep),
            "Repeated network interface report on endpoint {ep}"
        );
        let features = data.data.u32()?;
        if features & Feature::THREAD_NETWORK_INTERFACE.bits() != 0 {
            ensure!(
                features
                    & (Feature::WI_FI_NETWORK_INTERFACE | Feature::ETHERNET_NETWORK_INTERFACE)
                        .bits()
                    == 0,
                "Conflicting interface types on Thread endpoint {ep}"
            );
            ensure!(
                self.thread.is_none(),
                "The device reports multiple Thread interfaces"
            );
            self.thread = Some(ep);
        }
        Ok(())
    }

    fn thread_endpoint(self) -> Result<u16> {
        self.thread.context("The device has no Thread interface")
    }
}

struct Session<'a, C> {
    matter: &'a Matter<'a>,
    crypto: &'a C,
    id: u32,
    armed: bool,
}

impl<C: Crypto> Session<'_, C> {
    fn exchange(&self) -> Result<Exchange<'_>> {
        Ok(Exchange::initiate_for_session(
            self.matter.transport(),
            self.crypto,
            self.id,
        )?)
    }

    async fn arm(&mut self) -> Result<()> {
        let arm = self
            .exchange()?
            .general_commissioning()
            .arm_fail_safe(ROOT, |request| {
                request
                    .expiry_length_seconds(FAIL_SAFE_SECONDS)?
                    .breadcrumb(0)?
                    .end()
            })
            .await
            .context("Arming the device fail-safe")?;
        let status = arm.response()?.error_code()?;
        let completion = arm.complete().await;
        // A successful response grants the fail-safe even if completing
        // this exchange fails. Keep an earlier grant across a failed renewal.
        self.armed |= status == CommissioningErrorEnum::OK;
        completion?;
        ensure!(
            status == CommissioningErrorEnum::OK,
            "Device refused the fail-safe ({status:?})"
        );
        Ok(())
    }

    async fn discover_thread(&self) -> Result<u16> {
        let path = AttrPath::from_gp(&GenericPath::new(
            None,
            Some(NETWORK_COMMISSIONING),
            Some(FEATURE_MAP),
        ));
        let mut interfaces = NetworkInterfaces::default();
        let mut chunk = self
            .exchange()?
            .read_with(|req| {
                req.attr_requests_from(std::slice::from_ref(&path))?
                    .fabric_filtered(true)?
                    .end()
            })
            .await
            .context("Discovering the device's network interfaces")?;
        // A later chunk can contain another candidate. Never provision the
        // first response until the entire wildcard read has succeeded.
        loop {
            if let Some(reports) = chunk.response()?.attr_reports {
                for report in reports.iter() {
                    interfaces.record(report?)?;
                }
            }
            match chunk.complete().await? {
                Some(next) => chunk = next,
                None => return interfaces.thread_endpoint(),
            }
        }
    }

    async fn prepare_thread(&self) -> Result<u16> {
        let endpoint = self.discover_thread().await?;
        let enabled = self
            .exchange()?
            .network_commissioning()
            .interface_enabled_read(endpoint)
            .await
            .context("Checking the device's Thread interface")?;
        ensure!(enabled, "The device's Thread interface is disabled");

        // Preserve the factory regulatory settings, including the unknown
        // country code XX. The computer's locale does not determine location.
        let mode = self
            .exchange()?
            .general_commissioning()
            .regulatory_config_read(ROOT)
            .await?;
        let country = self
            .exchange()?
            .basic_information()
            .location_read_with(ROOT, |value| value.map(str::to_owned))
            .await??;
        ensure!(
            country.len() == 2 && country.bytes().all(|b| b.is_ascii_uppercase()),
            "Device reported an invalid regulatory country"
        );
        let config = self
            .exchange()?
            .general_commissioning()
            .set_regulatory_config(ROOT, |request| {
                request
                    .new_regulatory_config(mode)?
                    .country_code(&country)?
                    .breadcrumb(0)?
                    .end()
            })
            .await
            .context("Setting the device regulatory configuration")?;
        let status = config.response()?.error_code()?;
        config.complete().await?;
        ensure!(
            status == CommissioningErrorEnum::OK,
            "Device refused the regulatory configuration ({status:?})"
        );
        Ok(endpoint)
    }

    async fn join_thread(
        &mut self,
        endpoint: u16,
        dataset: &[u8],
        network_id: &[u8],
        handoff: &Handoff,
    ) -> Result<()> {
        let add = self
            .exchange()?
            .network_commissioning()
            .add_or_update_thread_network(endpoint, |request| {
                request
                    .operational_dataset(OctetStr::new(dataset))?
                    .breadcrumb(None)?
                    .end()
            })
            .await
            .context("Provisioning the Thread network")?;
        let status = add.response()?.networking_status()?;
        add.complete().await?;
        ensure!(
            status == NetworkCommissioningStatusEnum::Success,
            "Device rejected the Thread network ({status:?})"
        );

        // Renew the same fail-safe just before attachment, while BLE is still
        // available. Some devices switch radios before replying to Connect.
        self.arm().await?;
        let client = self.exchange()?.network_commissioning();
        handoff.connecting();
        let reply = or(
            async {
                client
                    .connect_network(endpoint, |request| {
                        request
                            .network_id(OctetStr::new(network_id))?
                            .breadcrumb(None)?
                            .end()
                    })
                    .await
                    .map(Some)
            },
            async {
                handoff.disconnected().await;
                Ok(None)
            },
        )
        .await;
        match reply {
            Ok(Some(connect)) => {
                let status = connect.response()?.networking_status()?;
                connect.complete().await?;
                ensure!(
                    status == NetworkCommissioningStatusEnum::Success,
                    "Device could not join Thread ({status:?})"
                );
            }
            // Never repeat ConnectNetwork on a lost reply. Only the new
            // operational CASE session can confirm the device actually joined.
            Ok(None) => {}
            Err(e) if e.code() == ErrorCode::RxTimeout => {}
            Err(e) => return Err(e).context("Connecting the device to Thread"),
        }
        Ok(())
    }

    async fn install(
        &mut self,
        issuer: &mut NocGenerator<'_>,
        target: &Target<'_>,
    ) -> Result<(Reservation, u16)> {
        self.arm().await?;
        let vendor = self
            .exchange()?
            .basic_information()
            .vendor_id_read(ROOT)
            .await?;
        let product = self
            .exchange()?
            .basic_information()
            .product_id_read(ROOT)
            .await?;
        // Even anonymous discovery must attest these exact Basic Information
        // values over this same PASE session before any credentials are issued.
        check_ids(target.expected, vendor, product)?;
        let thread_endpoint = self.prepare_thread().await?;
        let csr = self.verified_csr(vendor, product, target.peer).await?;
        let noc = issuer
            .generate(self.crypto, &csr, target.node, &[], VALID_FOREVER)
            .context("Signing the verified device request")?;

        // Copy only the certificate chain and the sensitive SDK key wrapper
        // needed by the generated clients. Never hold the lock across await.
        let (root, intermediate, ipk, subject, admin_vendor) = self.matter.with_state(|state| {
            let fabric = state.fabrics.fabric(target.fabric)?;
            Ok::<_, rs_matter::error::Error>((
                fabric.root_ca().to_vec(),
                fabric.icac().to_vec(),
                CanonAeadKey::from(fabric.ipk().epoch_key()),
                fabric.node_id(),
                fabric.vendor_id(),
            ))
        })?;
        self.exchange()?
            .operational_credentials()
            .add_trusted_root_certificate(ROOT, |request| {
                request.root_ca_certificate(OctetStr::new(&root))?.end()
            })
            .await
            .context("Installing the controller's root certificate")?;
        let add = self
            .exchange()?
            .operational_credentials()
            .add_noc(ROOT, |request| {
                request
                    .noc_value(OctetStr::new(noc))?
                    .icac_value((!intermediate.is_empty()).then(|| OctetStr::new(&intermediate)))?
                    .ipk_value(OctetStr::new(ipk.access()))?
                    .case_admin_subject(subject)?
                    .admin_vendor_id(admin_vendor)?
                    .end()
            })
            .await
            .context("Installing the device operational certificate")?;
        let status = add.response()?.status_code()?;
        let index = add.response()?.fabric_index()?;
        add.complete().await?;
        ensure!(
            status == NodeOperationalCertStatusEnum::OK,
            "Device rejected its operational certificate ({status:?})"
        );
        let device_index = index
            .filter(|&value| value != u8::MAX)
            .and_then(NonZeroU8::new)
            .context("Device returned no valid fabric index")?;
        Ok((
            Reservation {
                node: target.node,
                vendor,
                product,
                device_index,
            },
            thread_endpoint,
        ))
    }

    async fn certificate(&self, kind: CertificateChainTypeEnum) -> Result<Vec<u8>> {
        let response = self
            .exchange()?
            .operational_credentials()
            .certificate_chain_request(ROOT, |request| request.certificate_type(kind)?.end())
            .await
            .context("Reading the device attestation chain")?;
        let certificate = response.response()?.certificate()?.0.to_vec();
        response.complete().await?;
        Ok(certificate)
    }

    async fn verified_csr(&self, vendor_id: u16, product_id: u16, peer: Peer) -> Result<Vec<u8>> {
        let challenge = self
            .matter
            .with_state(|state| Some(*state.sessions.get(self.id)?.get_att_challenge()?.access()))
            .context("Missing pairing session challenge")?;
        let dac = self
            .certificate(CertificateChainTypeEnum::DACCertificate)
            .await?;
        let pai = self
            .certificate(CertificateChainTypeEnum::PAICertificate)
            .await?;
        let mut nonce = [0; 32];
        self.crypto.rand()?.fill_bytes(&mut nonce);
        let attestation = self
            .exchange()?
            .operational_credentials()
            .attestation_request(ROOT, |request| {
                request.attestation_nonce(OctetStr::new(&nonce))?.end()
            })
            .await
            .context("Requesting device attestation")?;
        let verified = {
            let response = attestation.response()?;
            let evidence = Evidence {
                vendor_id,
                product_id,
                dac: &dac,
                pai: &pai,
                elements: response.attestation_elements()?.0,
                signature: response.attestation_signature()?.0,
            };
            match peer {
                Peer::Ble(_) => attestation::verify(self.crypto, &challenge, &nonce, evidence),
                Peer::Fixture(_) => {
                    attestation::verify_test(self.crypto, &challenge, &nonce, evidence)
                }
            }
        };
        attestation.complete().await?;
        let verified = verified.context("Verifying the device attestation")?;

        let mut csr_nonce = [0; 32];
        self.crypto.rand()?.fill_bytes(&mut csr_nonce);
        let csr = self
            .exchange()?
            .operational_credentials()
            .csr_request(ROOT, |request| {
                request
                    .csr_nonce(OctetStr::new(&csr_nonce))?
                    .is_for_update_noc(None)?
                    .end()
            })
            .await
            .context("Requesting a device CSR")?;
        let result = {
            let response = csr.response()?;
            verified.verify_csr(
                &csr_nonce,
                response.nocsr_elements()?.0,
                response.attestation_signature()?.0,
            )
        };
        csr.complete().await?;
        result.context("Verifying the signed operational certificate request")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rs_matter::{
        im::{AttrData, AttrStatus, IMStatusCode},
        tlv::{Nullable, TLVElement},
    };

    // Synthetic FeatureMap reports for Wi-Fi, Thread and Ethernet. Use both
    // compact and full-width integer encodings a device can send over PASE.
    const WIFI: &[u8] = &[0x04, 1];
    const THREAD: &[u8] = &[0x04, 2];
    const ETHERNET: &[u8] = &[0x04, 4];

    fn interface(ep: u16, encoded: &[u8]) -> AttrData<'_> {
        let path = AttrPath::from_gp(&GenericPath::new(Some(ep), Some(49), Some(0xfffc)));
        AttrData::new(None, path, TLVElement::new(encoded))
    }

    fn select(reports: &[(u16, &[u8])]) -> Result<u16> {
        let mut interfaces = NetworkInterfaces::default();
        for &(ep, encoded) in reports {
            interfaces.record(interface(ep, encoded).into())?;
        }
        interfaces.thread_endpoint()
    }

    #[test]
    fn finds_thread_on_the_primary_or_a_secondary_interface() -> Result<()> {
        assert_eq!(select(&[(0, THREAD)])?, 0);
        assert_eq!(select(&[(0, WIFI), (1, ETHERNET), (13, THREAD)])?, 13);
        assert_eq!(select(&[(13, THREAD), (0, WIFI)])?, 13);
        // Ignore unrelated feature flags without truncating endpoint IDs.
        assert_eq!(
            select(&[(257, &[0x06, 2, 0, 0, 0x80]), (0, ETHERNET)])?,
            257
        );
        Ok(())
    }

    #[test]
    fn rejects_missing_ambiguous_or_contradictory_thread_interfaces() {
        assert!(select(&[]).is_err());
        assert!(select(&[(0, WIFI), (2, ETHERNET)]).is_err());
        assert!(select(&[(0, THREAD), (2, THREAD)]).is_err());
        assert!(select(&[(2, THREAD), (2, THREAD)]).is_err());
        assert!(select(&[(0, WIFI), (0, THREAD)]).is_err());
        assert!(select(&[(0, &[0x04, 3])]).is_err());
        assert!(select(&[(1, &[0x04, 6])]).is_err());
    }

    #[test]
    fn malformed_or_incomplete_network_discovery_cannot_select_thread() -> Result<()> {
        assert!(select(&[(u16::MAX, THREAD)]).is_err());
        assert!(select(&[(0, THREAD), (1, &[0x09])]).is_err());
        let data = interface(1, THREAD);
        for change in [
            |p: &mut AttrPath| p.endpoint = None,
            |p: &mut AttrPath| p.cluster = Some(48),
            |p: &mut AttrPath| p.attr = Some(4),
            |p: &mut AttrPath| p.list_index = Some(Nullable::none()),
        ] {
            let mut bad = data.clone();
            change(&mut bad.path);
            assert!(NetworkInterfaces::default().record(bad.into()).is_err());
        }
        let mut interfaces = NetworkInterfaces::default();
        interfaces.record(interface(0, THREAD).into())?;
        let status = AttrStatus::new(data.path, IMStatusCode::UnsupportedAttribute, None);
        assert!(interfaces.record(status.into()).is_err());
        Ok(())
    }

    #[test]
    fn basic_information_must_match_each_known_id() {
        for vendor in [None, Some(0x1234)] {
            for product in [None, Some(21)] {
                let ids = DeviceIds { vendor, product };
                assert!(check_ids(ids, 0x1234, 21).is_ok());
                for other in [0, 0x117c] {
                    assert_eq!(check_ids(ids, other, 21).is_err(), vendor.is_some());
                }
                for other in [0, 22] {
                    assert_eq!(check_ids(ids, 0x1234, other).is_err(), product.is_some());
                }
            }
        }
    }

    #[test]
    fn thread_id_preserves_byte_order_and_rejects_ambiguous_datasets() -> Result<()> {
        let id = [2, 8, 0, 1, 2, 3, 4, 5, 6, 7];
        let dataset = [&[1, 2, 0, 4][..], &id, &[3, 1, b'A']].concat();
        assert_eq!(thread_network_id(&dataset)?, &id[2..]);
        assert!(thread_network_id(&[]).is_err());
        assert!(thread_network_id(&[2, 1, 7]).is_err());
        assert!(thread_network_id(&id.repeat(2)).is_err());
        assert!(thread_network_id(&dataset[..dataset.len() - 1]).is_err());
        assert!(thread_network_id(&[0; 255]).is_err());
        Ok(())
    }
}
