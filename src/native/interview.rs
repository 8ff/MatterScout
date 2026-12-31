//! Discover only the public inventory needed by our readers and subscriptions.
//! The device's fabric index is local to that device, independent of ours.

use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU8,
};

use anyhow::{Context, Result, anyhow, ensure};
use rs_matter::{
    crypto::Crypto,
    dm::{
        GlobalElements,
        clusters::decl::{descriptor::DeviceTypeStruct, on_off, switch},
        devices::DEV_TYPE_CONTACT_SENSOR,
    },
    im::{AttrData, AttrPath, AttrResp, GenericPath, ImClient},
    tlv::TLVElement,
};

use super::{
    controller::Device,
    readings,
    store::{Node, boolean_descriptor},
};

const ATTRIBUTES: u32 = GlobalElements::AttributeList as u32;
const ACCEPTED: u32 = GlobalElements::AcceptedCmdList as u32;
const FEATURE_MAP: u32 = GlobalElements::FeatureMap as u32;
const MULTI_PRESS_MAX: u32 = switch::AttributeId::MultiPressMax as u32;
const MULTI_PRESS: u32 = switch::Feature::MOMENTARY_SWITCH_MULTI_PRESS.bits();
type Key = (u16, u32, u32);

pub(super) async fn interview(device: &Device<'_, impl Crypto>) -> Result<Node> {
    discover(device, super::production_vendor).await
}

#[cfg(test)]
pub(super) async fn interview_fixture(device: &Device<'_, impl Crypto>) -> Result<Node> {
    use rs_matter::{dm::devices::test::TEST_DEV_DET, transport::network::Address};

    let local = device.matter.with_state(|s| {
        s.sessions.get_for_node(device.fabric, device.node).is_some_and(
            |session| matches!(session.get_peer_addr(), Address::Udp(a) if a.ip().is_loopback()),
        )
    });
    ensure!(
        local && device.node == super::controller::DEVICE,
        "Expected the loopback fixture"
    );
    discover(device, |vendor| vendor == TEST_DEV_DET.vid).await
}

fn request(ep: Option<u16>, cluster: u32, attr: u32) -> AttrPath {
    AttrPath::from_gp(&GenericPath::new(ep, Some(cluster), Some(attr)))
}

async fn discover(
    device: &Device<'_, impl Crypto>,
    accepts_vendor: fn(u16) -> bool,
) -> Result<Node> {
    // One request for public Basic Information, CurrentFabricIndex and
    // Descriptor. Endpoint zero's PartsList enumerates all non-root endpoints.
    let mut info = Inventory::default();
    info.read(
        device,
        &[
            request(Some(0), 40, 2),
            request(Some(0), 40, 3),
            request(Some(0), 40, 4),
            request(Some(0), 62, 5),
            request(Some(0), 29, 3),
            request(None, 29, 1),
        ],
    )
    .await
    .context("Reading device identity and endpoints")?;
    let vendor = info.vendor.context("Missing vendor ID")?;
    ensure!(
        accepts_vendor(vendor),
        "Unexpected or reserved Matter vendor ID"
    );
    let product = info.product.context("Missing product ID")?;
    let name = info.name.take().context("Missing product name")?;
    let index = info.index.context("Missing current fabric index")?;
    let clusters = info.clusters()?;
    // Request only the global AttributeList of interesting servers. No
    // wildcard read of device values, configuration or serial numbers.
    for batch in clusters.chunks(8) {
        let requests: Vec<_> = batch
            .iter()
            .map(|&(ep, cluster)| request(Some(ep), cluster, ATTRIBUTES))
            .collect();
        info.read(device, &requests)
            .await
            .context("Reading supported attributes")?;
    }
    for batch in info.capability_checks(&clusters).chunks(8) {
        info.read(device, batch)
            .await
            .context("Checking power commands, switch features and sensor device types")?;
    }
    Ok(Node {
        id: device.node,
        vendor,
        product,
        name,
        paths: info.paths(&clusters)?,
        device_index: Some(index),
        pending_index: None,
    })
}

#[derive(Default)]
struct Inventory {
    vendor: Option<u16>,
    product: Option<u16>,
    name: Option<String>,
    index: Option<NonZeroU8>,
    lists: BTreeMap<Key, BTreeSet<u32>>,
    excluded_power: BTreeSet<u16>,
    switch_features: BTreeMap<u16, u32>,
    press_limits: BTreeMap<u16, u8>,
}

impl Inventory {
    async fn read(&mut self, device: &Device<'_, impl Crypto>, paths: &[AttrPath]) -> Result<()> {
        let mut chunk = device
            .exchange()
            .await?
            .read_with(|req| req.attr_requests_from(paths)?.fabric_filtered(true)?.end())
            .await?;
        loop {
            if let Some(reports) = chunk.response()?.attr_reports {
                for report in reports.iter() {
                    self.report(device.node, paths, report?)?;
                }
            }
            match chunk.complete().await? {
                Some(next) => chunk = next,
                None => return Ok(()),
            }
        }
    }

    fn report(&mut self, node: u64, paths: &[AttrPath], report: AttrResp<'_>) -> Result<()> {
        let path = match &report {
            AttrResp::Data(data) => &data.path,
            AttrResp::Status(status) => &status.path,
        };
        let key = path.to_gp().not_wildcard()?;
        ensure!(
            path.node.is_none_or(|id| id == node)
                && paths.iter().any(|p| p.endpoint.is_none_or(|e| e == key.0)
                    && p.cluster == Some(key.1)
                    && p.attr == Some(key.2)),
            "Unexpected inventory response"
        );
        let result = match report {
            AttrResp::Data(data) => self.record(key, data),
            AttrResp::Status(status) => Err(anyhow!(
                "Inventory read of {:?} returned {:?}",
                status.path.to_gp(),
                status.status.status
            )),
        };
        // An inaccessible or malformed power capability disqualifies only
        // this output, even if an earlier chunk contained both commands.
        if result.is_err() && matches!(key, (_, 6, ACCEPTED | FEATURE_MAP)) {
            self.excluded_power.insert(key.0);
            return Ok(());
        }
        result
    }

    fn record(&mut self, key: Key, data: AttrData<'_>) -> Result<()> {
        let value = data.data;
        // Descriptor.DeviceTypeList is an array of structures. Decode the
        // same way for both the initial array and a chunked append.
        let list_item = |item: TLVElement<'_>| -> Result<u32> {
            if matches!(key, (_, 29, 0)) {
                // SDK accessors return the first matching tag. Reject a
                // conflicting second declaration instead of classifying it.
                let mut fields = BTreeSet::new();
                for field in item.structure()?.iter() {
                    if let Some(tag) = field?.try_ctx()? {
                        ensure!(fields.insert(tag), "Duplicate device type field");
                    }
                }
                let entry = DeviceTypeStruct::new(item);
                ensure!(entry.revision()? > 0, "Invalid device type revision");
                Ok(entry.device_type()?)
            } else {
                Ok(item.u32()?)
            }
        };
        // A list can span reports. The initial array replaces the list and
        // subsequent null ListIndex entries append one value each.
        if let Some(index) = data.path.list_index {
            ensure!(index.is_none(), "Unexpected indexed inventory update");
            self.lists
                .get_mut(&key)
                .context("Missing initial inventory list")?
                .insert(list_item(value)?);
            return Ok(());
        }
        match key {
            (ep, 6, FEATURE_MAP) => {
                if value.u32()? & on_off::Feature::OFF_ONLY.bits() != 0 {
                    self.excluded_power.insert(ep);
                }
            }
            (ep, 59, FEATURE_MAP) => {
                ensure!(
                    self.switch_features.insert(ep, value.u32()?).is_none(),
                    "Duplicate switch feature map"
                );
            }
            (ep, 59, MULTI_PRESS_MAX) => {
                ensure!(
                    self.press_limits.insert(ep, value.u8()?).is_none(),
                    "Duplicate switch press limit"
                );
            }
            (0, 40, 2) => {
                ensure!(self.vendor.is_none(), "Duplicate vendor ID");
                self.vendor = Some(value.u16()?);
            }
            (0, 40, 3) => {
                ensure!(self.name.is_none(), "Duplicate product name");
                let name: String = value
                    .utf8()?
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(80)
                    .collect();
                self.name = Some(if name.trim().is_empty() {
                    "Matter device".into()
                } else {
                    name
                });
            }
            (0, 40, 4) => {
                ensure!(self.product.is_none(), "Duplicate product ID");
                self.product = Some(value.u16()?);
            }
            (0, 62, 5) => {
                ensure!(self.index.is_none(), "Duplicate current fabric index");
                let index = value.u8()?;
                ensure!((1..=254).contains(&index), "Invalid current fabric index");
                self.index = NonZeroU8::new(index);
            }
            _ => {
                if matches!(key, (_, 6, ACCEPTED)) {
                    ensure!(!self.lists.contains_key(&key), "Duplicate command list");
                }
                let mut list = BTreeSet::new();
                for item in value.array()?.iter() {
                    list.insert(list_item(item?)?);
                }
                self.lists.insert(key, list);
            }
        }
        Ok(())
    }

    fn clusters(&self) -> Result<Vec<(u16, u32)>> {
        let parts = self.lists.get(&(0, 29, 3)).context("Missing PartsList")?;
        ensure!(!parts.contains(&0), "Root endpoint listed as its own part");
        let mut selected = Vec::new();
        // Power Source may appear on the root endpoint.
        for part in std::iter::once(0).chain(parts.iter().copied()) {
            ensure!(part < u32::from(u16::MAX), "Invalid descriptor endpoint");
            let ep = part as u16;
            let servers = self
                .lists
                .get(&(ep, 29, 1))
                .with_context(|| format!("Missing ServerList on endpoint {ep}"))?;
            for &cluster in servers {
                if matches!(
                    cluster,
                    6 | 47 | 59 | 69 | 144 | 145 | 1024 | 1026 | 1029 | 1030
                ) {
                    selected.push((ep, cluster));
                }
            }
        }
        Ok(selected)
    }

    fn capability_checks(&self, clusters: &[(u16, u32)]) -> Vec<AttrPath> {
        let mut paths = Vec::new();
        for &(ep, cluster) in clusters {
            let Some(attrs) = self.lists.get(&(ep, cluster, ATTRIBUTES)) else {
                continue; // paths() rejects a missing AttributeList.
            };
            match cluster {
                // OnOff may be readable on an OFF_ONLY device. Check the
                // actual commands and respect any explicit feature restriction.
                6 if ep != 0 && attrs.contains(&0) && attrs.contains(&ACCEPTED) => {
                    paths.push(request(Some(ep), 6, ACCEPTED));
                    if attrs.contains(&FEATURE_MAP) {
                        paths.push(request(Some(ep), 6, FEATURE_MAP));
                    }
                }
                // FeatureMap alone cannot establish MultiPressComplete support.
                59 if attrs.contains(&FEATURE_MAP) && attrs.contains(&MULTI_PRESS_MAX) => {
                    paths.push(request(Some(ep), 59, FEATURE_MAP));
                    paths.push(request(Some(ep), 59, MULTI_PRESS_MAX));
                }
                // Only read DeviceTypeList on endpoints with Boolean State.
                69 if ep != 0 && attrs.contains(&0) => paths.push(request(Some(ep), 29, 0)),
                _ => (),
            }
        }
        paths
    }

    fn supports_power(&self, ep: u16) -> bool {
        ep != 0
            && !self.excluded_power.contains(&ep)
            && self.lists.get(&(ep, 6, ACCEPTED)).is_some_and(|commands| {
                commands.contains(&(on_off::CommandId::Off as u32))
                    && commands.contains(&(on_off::CommandId::On as u32))
            })
    }

    fn paths(&self, clusters: &[(u16, u32)]) -> Result<Vec<String>> {
        let mut paths = Vec::new();
        for &(ep, cluster) in clusters {
            let attrs = self
                .lists
                .get(&(ep, cluster, ATTRIBUTES))
                .with_context(|| format!("Missing AttributeList for {ep}/{cluster}"))?;
            for &attr in attrs {
                // The stored 6/0 path enables both actions in rules and the UI.
                if cluster == 6 && attr == 0 && !self.supports_power(ep) {
                    continue;
                }
                let path = format!("{ep}/{cluster}/{attr}");
                if readings::supported(&path)
                    || (cluster == 59
                        && attr == FEATURE_MAP
                        && ep != 0
                        && self
                            .switch_features
                            .get(&ep)
                            .is_some_and(|bits| bits & MULTI_PRESS != 0)
                        && self.press_limits.get(&ep).is_some_and(|&max| max >= 2))
                {
                    paths.push(path);
                    if ep != 0 && cluster == 69 && attr == 0 {
                        let types = self
                            .lists
                            .get(&(ep, 29, 0))
                            .filter(|list| !list.is_empty())
                            .with_context(|| format!("Missing DeviceTypeList on endpoint {ep}"))?;
                        paths.push(boolean_descriptor(
                            ep,
                            types.contains(&u32::from(DEV_TYPE_CONTACT_SENSOR.dtype)),
                        ));
                    }
                }
            }
        }
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rs_matter::{
        im::{AttrStatus, IMStatusCode},
        tlv::Nullable,
    };

    #[test]
    fn includes_only_advertised_plug_measurements() -> Result<()> {
        let mut info = Inventory::default();
        info.lists.insert((0, 29, 3), [1, 2].into());
        info.lists.insert((0, 29, 1), [29, 40].into());
        info.lists.insert((1, 29, 1), [6, 29].into());
        info.lists.insert((2, 29, 1), [29, 144, 145].into());
        info.lists
            .insert((1, 6, ATTRIBUTES), [0, ACCEPTED, FEATURE_MAP].into());
        info.lists.insert((2, 144, ATTRIBUTES), [8].into());
        info.lists.insert((2, 145, ATTRIBUTES), [0, 1, 2, 3].into());
        let clusters = info.clusters()?;
        let checks = info.capability_checks(&clusters);
        assert_eq!(
            checks,
            [
                request(Some(1), 6, ACCEPTED),
                request(Some(1), 6, FEATURE_MAP)
            ]
        );
        // A readable OnOff value alone cannot enable controls. Exercise
        // the SDK's list encoding with Off followed by a chunked On.
        let mut data = AttrData::new(
            None,
            checks[0].clone(),
            TLVElement::new(&[0x16, 4, 0, 0x18]),
        );
        info.report(7, &checks, data.clone().into())?;
        info.report(
            7,
            &checks,
            AttrData::new(None, checks[1].clone(), TLVElement::new(&[4, 0])).into(),
        )?;
        assert_eq!(info.paths(&clusters)?, ["2/144/8", "2/145/1"]);
        data.path.list_index = Some(Nullable::none());
        data.data = TLVElement::new(&[4, 1]);
        info.report(7, &checks, data.into())?;
        assert_eq!(info.paths(&clusters)?, ["1/6/0", "2/144/8", "2/145/1"]);
        info.lists.insert((2, 145, ATTRIBUTES), [0, 3].into());
        assert_eq!(info.paths(&clusters)?, ["1/6/0", "2/144/8"]);
        Ok(())
    }

    #[test]
    fn only_full_power_outputs_are_actionable_on_multi_endpoint_devices() -> Result<()> {
        let mut info = Inventory::default();
        let clusters: Vec<_> = (0..=9).map(|ep| (ep, 6)).collect();
        for ep in 0..=7 {
            info.lists.insert((ep, 6, ATTRIBUTES), [0, ACCEPTED].into());
        }
        info.lists.insert((8, 6, ATTRIBUTES), [0].into());
        info.lists.insert((9, 6, ATTRIBUTES), [ACCEPTED].into());
        info.lists
            .get_mut(&(6, 6, ATTRIBUTES))
            .unwrap()
            .insert(FEATURE_MAP);
        let checks = info.capability_checks(&clusters);
        assert_eq!(checks.len(), 8);
        assert!(
            checks
                .iter()
                .all(|path| matches!(path.endpoint, Some(1..=7)))
        );
        // Empty, Off-only, On-only, vendor-defined On lookalike, full,
        // conflicting OFF_ONLY flag, then a missing response on endpoint 7.
        for (ep, commands) in [
            (1, vec![]),
            (2, vec![0]),
            (3, vec![1]),
            (4, vec![0, 0x1234_0001]),
            (5, vec![0, 1, 2]),
            (6, vec![0, 1]),
        ] {
            info.lists
                .insert((ep, 6, ACCEPTED), commands.into_iter().collect());
        }
        let flag = [4, on_off::Feature::OFF_ONLY.bits() as u8];
        let data = AttrData::new(
            None,
            request(Some(6), 6, FEATURE_MAP),
            TLVElement::new(&flag),
        );
        info.report(7, &checks, data.into())?;
        assert_eq!(info.paths(&clusters)?, ["5/6/0"]);
        Ok(())
    }

    #[test]
    fn failed_command_metadata_leaves_unrelated_readings_and_required_checks_intact() -> Result<()>
    {
        let mut info = Inventory::default();
        let clusters = [(1, 6), (1, 1026), (2, 6)];
        for ep in [1, 2] {
            info.lists.insert((ep, 6, ATTRIBUTES), [0, ACCEPTED].into());
        }
        info.lists.insert((1, 1026, ATTRIBUTES), [0].into());
        let checks = info.capability_checks(&clusters);
        let unsupported =
            |path| AttrStatus::new(path, IMStatusCode::UnsupportedAttribute, None).into();
        info.report(7, &checks, unsupported(checks[0].clone()))?;
        let mut data = AttrData::new(
            None,
            checks[1].clone(),
            TLVElement::new(&[0x16, 4, 0, 4, 1, 0x18]),
        );
        info.report(7, &checks, data.clone().into())?;
        // Do not accept a partial result from an invalid trailing chunk.
        data.path.list_index = Some(Nullable::none());
        data.data = TLVElement::new(&[0x14]); // null is not a command ID
        info.report(7, &checks, data.into())?;
        assert_eq!(info.paths(&clusters)?, ["1/1026/0"]);

        let required = [request(Some(1), 1026, ATTRIBUTES)];
        assert!(
            info.report(7, &required, unsupported(required[0].clone()))
                .is_err()
        );
        let mut wrong_node = checks[0].clone();
        wrong_node.node = Some(8);
        assert!(info.report(7, &checks, unsupported(wrong_node)).is_err());
        assert!(
            info.report(7, &checks, unsupported(request(Some(9), 6, ACCEPTED)))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn selects_both_switches_and_only_advertised_battery_fields() -> Result<()> {
        let mut info = Inventory::default();
        info.lists.insert((0, 29, 3), [1, 2].into());
        info.lists.insert((0, 29, 1), [29, 40, 47, 62].into());
        info.lists.insert((0, 47, ATTRIBUTES), [0, 12, 15].into());
        for ep in 1..=3 {
            info.lists.insert((ep, 29, 1), [29, 59].into());
            info.lists.insert(
                (ep, 59, ATTRIBUTES),
                [0, 1, MULTI_PRESS_MAX, FEATURE_MAP].into(),
            );
            info.switch_features.insert(ep, MULTI_PRESS);
            info.press_limits.insert(ep, 2);
        }
        let clusters = info.clusters()?;
        assert_eq!(info.capability_checks(&clusters).len(), 4);
        assert_eq!(
            info.paths(&clusters)?,
            ["0/47/12", "1/59/65532", "2/59/65532"]
        );
        info.switch_features.insert(1, 0);
        info.press_limits.insert(2, 1);
        assert_eq!(info.paths(&clusters)?, ["0/47/12"]);
        info.lists.remove(&(1, 59, ATTRIBUTES));
        assert!(info.paths(&clusters).is_err());
        info.lists.remove(&(2, 29, 1));
        assert!(info.clusters().is_err());
        Ok(())
    }

    #[test]
    fn discovers_contacts_by_endpoint_across_chunked_device_type_lists() -> Result<()> {
        let mut info = Inventory::default();
        let clusters = [(1, 69), (2, 69), (3, 69), (4, 69)];
        for ep in 1..=3 {
            info.lists.insert((ep, 69, ATTRIBUTES), [0].into());
        }
        info.lists.insert((4, 69, ATTRIBUTES), [FEATURE_MAP].into());
        let checks = info.capability_checks(&clusters);
        assert_eq!(checks.len(), 3);
        for (ep, path) in (1..=3).zip(&checks) {
            assert_eq!(path.to_gp(), request(Some(ep), 29, 0).to_gp());
        }
        assert!(info.paths(&clusters).is_err());

        // A vendor-defined type with the same low bits is not 0x0015.
        let other = TLVElement::new(&[
            0x16, 0x15, 0x26, 0, 0x15, 0, 0x34, 0x12, 0x24, 1, 1, 0x18, 0x18,
        ]);
        for ep in [1, 2] {
            info.record(
                (ep, 29, 0),
                AttrData::new(None, request(Some(ep), 29, 0), other.clone()),
            )?;
        }
        // DeviceTypeStruct { deviceType: 21, revision: 2 } appended on
        // endpoint two and included directly in the third endpoint's list.
        let mut append = AttrData::new(
            None,
            request(Some(2), 29, 0),
            TLVElement::new(&[0x15, 0x24, 0, 21, 0x24, 1, 2, 0x18]),
        );
        append.path.list_index = Some(Nullable::none());
        info.record((2, 29, 0), append)?;
        info.record(
            (3, 29, 0),
            AttrData::new(
                None,
                request(Some(3), 29, 0),
                TLVElement::new(&[0x16, 0x15, 0x24, 0, 21, 0x24, 1, 2, 0x18, 0x18]),
            ),
        )?;
        assert_eq!(
            info.paths(&clusters)?,
            [
                "1/69/0",
                "1/29/0/other",
                "2/69/0",
                "2/29/0/contact",
                "3/69/0",
                "3/29/0/contact"
            ]
        );
        Ok(())
    }

    #[test]
    fn incomplete_device_type_evidence_cannot_enable_contact_actions() -> Result<()> {
        let mut info = Inventory::default();
        info.lists.insert((1, 69, ATTRIBUTES), [0].into());
        let key = (1, 29, 0);
        for raw in [
            &[0x16, 4, 21, 0x18][..], // primitive instead of DeviceTypeStruct
            &[0x16, 0x15, 0x24, 1, 1, 0x18, 0x18], // missing type
            &[0x16, 0x15, 0x24, 0, 21, 0x18, 0x18], // missing revision
            &[0x16, 0x15, 0x24, 0, 21, 0x24, 1, 0, 0x18, 0x18], // revision zero
            &[0x16, 0x15, 0x24, 0, 21, 0x24, 0, 67, 0x24, 1, 2, 0x18, 0x18], // duplicate type
        ] {
            let invalid = AttrData::new(None, request(Some(1), 29, 0), TLVElement::new(raw));
            assert!(info.record(key, invalid).is_err());
        }
        let mut append = AttrData::new(
            None,
            request(Some(1), 29, 0),
            TLVElement::new(&[0x15, 0x24, 0, 21, 0x24, 1, 2, 0x18]),
        );
        append.path.list_index = Some(Nullable::none());
        assert!(info.record(key, append).is_err());
        info.record(
            key,
            AttrData::new(
                None,
                request(Some(1), 29, 0),
                TLVElement::new(&[0x16, 0x18]),
            ),
        )?;
        assert!(info.paths(&[(1, 69)]).is_err());
        Ok(())
    }

    #[test]
    fn combines_chunked_lists_and_rejects_reserved_fabric_indices() -> Result<()> {
        let mut info = Inventory::default();
        let key = (0, 29, 3);
        // Initial anonymous array [1], followed by an appended unsigned 2.
        let mut parts = AttrData::new(
            None,
            request(Some(0), 29, 3),
            TLVElement::new(&[0x16, 4, 1, 0x18]),
        );
        info.record(key, parts.clone())?;
        parts.path.list_index = Some(Nullable::none());
        parts.data = TLVElement::new(&[4, 2]);
        info.record(key, parts)?;
        assert_eq!(info.lists[&key], [1, 2].into());
        for index in [0, 255, 3] {
            let raw = [4, index];
            let value = AttrData::new(None, request(Some(0), 62, 5), TLVElement::new(&raw));
            assert_eq!(info.record((0, 62, 5), value).is_ok(), index == 3);
        }
        assert_eq!(info.index, NonZeroU8::new(3));
        Ok(())
    }
}
