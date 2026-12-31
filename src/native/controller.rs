//! rs-matter controller operations. Commissioning here is specific to the
//! disposable loopback fixture. The operational exchanges use its saved fabric.
//!
//! Adapted from project-chip/rs-matter v0.5.1's commissioning and reboot
//! tests (Copyright 2026 Project CHIP Authors, Apache-2.0).

use std::{net::SocketAddrV6, num::NonZeroU8, path::Path};

use anyhow::{Context, Result, ensure};
use rs_matter::{
    Matter,
    cert::MAX_CERT_TLV_AND_ASN1_LEN,
    crypto::Crypto,
    dm::clusters::{
        app::on_off::OnOffClient,
        decl::{
            occupancy_sensing::{OccupancyBitmap, OccupancySensingClient},
            temperature_measurement::TemperatureMeasurementClient,
        },
    },
    sc::ExchangeInitiator,
    transport::{
        exchange::Exchange,
        network::{
            IpAddr, MatterRemoteService,
            mdns::{DottedName, MdnsRemoteService},
        },
    },
};

use super::{commission, identity::Identity};

pub(super) const DEVICE: u64 = 200;

/// The synthetic node is already known to the test. Answer resolution
/// requests locally without advertising or querying the LAN.
pub(super) async fn resolve(matter: &Matter<'_>, peer: SocketAddrV6) -> Result<()> {
    ensure!(peer.ip().is_loopback(), "Expected an IPv6 loopback peer");
    let mdns = matter.transport().mdns_responder();
    loop {
        let service = mdns.wait_resolve_request().await;
        ensure!(
            matches!(
                service,
                MatterRemoteService::Operational {
                    node_id: DEVICE,
                    ..
                }
            ),
            "Unexpected device in test discovery"
        );
        let mut name = rs_matter::utils::storage::String::<128>::new();
        service.instance_name(&mut name);
        matter.transport().try_deposit_mdns_resolve(
            &MdnsRemoteService {
                instance_name: DottedName(name.as_str()),
                port: Some(peer.port()),
                addrs: std::iter::once(IpAddr::V6(*peer.ip())),
                txt: std::iter::empty(),
                scope_id: 0,
            },
            &[],
        );
    }
}

/// No setup-code, address or storage options are exposed to the CLI. Only the
/// generated fixture uses a test certificate and the SDK's public test PIN.
pub(super) async fn commission_fixture(
    matter: &Matter<'_>,
    crypto: &impl Crypto,
    peer: SocketAddrV6,
    directory: &Path,
) -> Result<NonZeroU8> {
    ensure!(peer.ip().is_loopback(), "Refusing to pair outside the test");
    ensure!(!matter.has_fabrics(), "Expected a fresh controller");
    let identity = Identity::create(directory, crypto)?;
    let fabric = identity.install(matter, crypto)?;
    let mut buf = [0; MAX_CERT_TLV_AND_ASN1_LEN];
    let mut issuer = identity.issuer(&mut buf)?;
    commission::enroll_fixture(matter, crypto, &mut issuer, fabric, peer.port())
        .await
        .context("Pairing the loopback device")?;
    Ok(fabric)
}

pub(super) fn restore(
    matter: &Matter<'_>,
    crypto: &impl Crypto,
    directory: &Path,
) -> Result<NonZeroU8> {
    Identity::load(directory, crypto)
        .context("Reloading the controller identity")?
        .install(matter, crypto)
}

pub(super) struct Device<'a, C> {
    pub matter: &'a Matter<'a>,
    pub crypto: &'a C,
    pub fabric: NonZeroU8,
    pub node: u64,
}

impl<C: Crypto> Device<'_, C> {
    pub fn session(&self) -> Option<u32> {
        self.matter.with_state(|state| {
            state
                .sessions
                .get_for_node(self.fabric, self.node)
                .map(|s| s.id())
        })
    }

    pub(super) async fn exchange(&self) -> Result<Exchange<'_>> {
        Exchange::initiate(self.matter, self.crypto, self.fabric, self.node)
            .await
            .context("Opening a Matter exchange")
    }

    pub async fn power(&self, endpoint: u16) -> Result<bool> {
        let exchange = self.exchange().await?;
        let session = exchange.id().session_id();
        match exchange.on_off().on_off_read(endpoint).await {
            Ok(value) => Ok(value),
            Err(e) if e.is_peer_unresponsive() => {
                // After power loss the device may have forgotten the session.
                // Never evict a newer exchange's session or replay an invoke.
                self.matter.with_state(|state| {
                    state.sessions.expire_where(|s| s.id() == session);
                });
                self.matter.transport().notify_session_removed();
                Ok(self
                    .exchange()
                    .await?
                    .on_off()
                    .on_off_read(endpoint)
                    .await?)
            }
            Err(e) => Err(e.into()),
        }
    }

    pub async fn set_power(&self, endpoint: u16, on: bool) -> Result<()> {
        self.set_power_if(endpoint, on, || Ok(())).await
    }

    pub async fn set_power_if(
        &self,
        endpoint: u16,
        on: bool,
        check: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let exchange = self.exchange().await?;
        // The peer might have needed discovery or an entirely new session.
        // Check the originating input once more, just before the invoke.
        check()?;
        let session = exchange.id().session_id();
        let cluster = exchange.on_off();
        let result = if on {
            cluster.on(endpoint).await
        } else {
            cluster.off(endpoint).await
        };
        if let Err(error) = result {
            if !error.is_peer_unresponsive() {
                return Err(error.into());
            }
            self.matter
                .with_state(|state| state.sessions.expire_where(|s| s.id() == session));
            self.matter.transport().notify_session_removed();
            // A lost reply doesn't prove that the relay failed to switch.
            // Confirm the result against a new session, never replay the write.
        }
        ensure!(
            self.power(endpoint).await? == on,
            "Outlet did not confirm the command"
        );
        Ok(())
    }

    pub async fn motion(&self, endpoint: u16) -> Result<bool> {
        let reading = self
            .exchange()
            .await?
            .occupancy_sensing()
            .occupancy_read(endpoint)
            .await?;
        Ok(reading.contains(OccupancyBitmap::OCCUPIED))
    }

    pub async fn temperature(&self, endpoint: u16) -> Result<Option<i16>> {
        let reading = self
            .exchange()
            .await?
            .temperature_measurement()
            .measured_value_read(endpoint)
            .await?;
        Ok(reading.into())
    }
}
