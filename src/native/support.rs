//! Opt-in, read-only support inventory. Only the scalar versions and numeric
//! metadata below may go on the wire or into the export. Never serialize a
//! device record, a Matter report, a TLV stream, a path or an exchange error.
use std::{collections::BTreeMap, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use async_io::Timer;
use futures_lite::future::or;
use rs_matter::{
    crypto::Crypto,
    dm::{
        GlobalElements,
        clusters::decl::{basic_information, descriptor},
    },
    im::{AttrData, AttrPath, AttrResp, GenericPath, ImClient},
    tlv::TLVElement,
};
use serde::Serialize;
use serde_json::json;

use super::{controller::Device, readings, store::Node};

pub(super) const MAX_BYTES: usize = 128 * 1024;
const MAX_ENDPOINTS: usize = 24;
const MAX_CHUNKS: usize = 32;
const MAX_LIST: usize = 256;
// Bound the work before serialization, with extra space charged to objects
// that carry keys, indentation and several fields in the finished report.
const MAX_UNITS: usize = 3800;

const BASIC: u32 = basic_information::FULL_CLUSTER.id;
const HARDWARE: u32 = basic_information::AttributeId::HardwareVersion as u32;
const SOFTWARE: u32 = basic_information::AttributeId::SoftwareVersion as u32;
const DESCRIPTOR: u32 = descriptor::FULL_CLUSTER.id;
const TYPES: u32 = descriptor::AttributeId::DeviceTypeList as u32;
const SERVERS: u32 = descriptor::AttributeId::ServerList as u32;
const CLIENTS: u32 = descriptor::AttributeId::ClientList as u32;
const PARTS: u32 = descriptor::AttributeId::PartsList as u32;
const REVISION: u32 = GlobalElements::ClusterRevision as u32;
const FEATURES: u32 = GlobalElements::FeatureMap as u32;
const ATTRIBUTES: u32 = GlobalElements::AttributeList as u32;
const ACCEPTED: u32 = GlobalElements::AcceptedCmdList as u32;
const GENERATED: u32 = GlobalElements::GeneratedCmdList as u32;
const EVENTS: u32 = GlobalElements::EventList as u32;

// Every request has a concrete attribute ID. Cluster wildcards are confined
// to the six standard, cluster-independent metadata attributes.
fn request(ep: Option<u16>, cluster: Option<u32>, attr: u32) -> AttrPath {
    AttrPath::from_gp(&GenericPath::new(ep, cluster, Some(attr)))
}

fn discovery() -> [AttrPath; 6] {
    [
        request(Some(0), Some(BASIC), HARDWARE),
        request(Some(0), Some(BASIC), SOFTWARE),
        request(Some(0), Some(DESCRIPTOR), PARTS),
        request(None, Some(DESCRIPTOR), TYPES),
        request(None, Some(DESCRIPTOR), SERVERS),
        request(None, Some(DESCRIPTOR), CLIENTS),
    ]
}

fn globals(ep: u16) -> [AttrPath; 6] {
    [REVISION, FEATURES, ATTRIBUTES, ACCEPTED, GENERATED, EVENTS]
        .map(|id| request(Some(ep), None, id))
}

#[derive(Serialize)]
struct DeviceType {
    id: u32,
    revision: u16,
}

#[derive(Default, Serialize)]
struct Endpoint {
    endpoint: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_types: Option<Vec<DeviceType>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_cluster_ids: Option<Vec<u32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    server_clusters: Option<Vec<Cluster>>,
}

#[derive(Default, Serialize)]
struct Cluster {
    id: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    feature_map: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attribute_ids: Option<Vec<u32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accepted_command_ids: Option<Vec<u32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generated_command_ids: Option<Vec<u32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    event_ids: Option<Vec<u32>>,
    used_for_control: bool,
    used_for_readings: bool,
    used_for_events: bool,
}

impl Cluster {
    fn annotate(&mut self, ep: u16, node: &Node) {
        self.used_for_control = self.id == 6 && node.has(ep, "6/0");
        self.used_for_events = self.id == 59 && node.has(ep, "59/65532");
        let prefix = format!("{ep}/{}/", self.id);
        self.used_for_readings = node
            .paths
            .iter()
            .any(|p| p.starts_with(&prefix) && readings::supported(p));
    }

    fn incomplete(&self) -> bool {
        self.revision.is_none() || self.feature_map.is_none()
            || self.accepted_command_ids.is_none() || self.generated_command_ids.is_none()
            // EventList is optional. Absence is significant only if advertised.
            || self.attribute_ids.as_ref().is_none_or(|ids| ids.is_empty()
                || (ids.contains(&EVENTS) && self.event_ids.is_none()))
    }
}

#[derive(Default)]
struct Capture {
    hardware: Option<u16>,
    software: Option<u32>,
    parts: Option<Vec<u16>>,
    endpoints: BTreeMap<u16, Endpoint>,
    units: usize,
    partial: bool,
}

fn scalar<T>(
    slot: &mut Option<T>,
    data: AttrData<'_>,
    parse: impl FnOnce(&TLVElement<'_>) -> Result<T>,
) -> Result<()> {
    ensure!(
        slot.is_none() && data.path.list_index.is_none(),
        "Unexpected scalar"
    );
    *slot = Some(parse(&data.data)?);
    Ok(())
}

fn list<T>(
    slot: &mut Option<Vec<T>>,
    data: AttrData<'_>,
    units: &mut usize,
    weight: usize,
    parse: impl Fn(TLVElement<'_>) -> Result<T>,
) -> Result<()> {
    let array = match data.path.list_index {
        Some(index) => {
            ensure!(index.is_none(), "Unexpected indexed update");
            None
        }
        None => {
            ensure!(slot.is_none(), "Duplicate list");
            let array = data.data.array()?;
            *slot = Some(Vec::new());
            Some(array)
        }
    };
    let items = slot.as_mut().context("Append without an initial list")?;
    let mut push = |item| {
        ensure!(
            items.len() < MAX_LIST && *units + weight <= MAX_UNITS,
            "Metadata limit"
        );
        items.push(parse(item)?);
        *units += weight;
        Ok(())
    };
    let Some(array) = array else {
        return push(data.data);
    };
    for item in array.iter() {
        push(item?)?;
    }
    Ok(())
}

fn id(item: TLVElement<'_>) -> Result<u32> {
    Ok(item.u32()?)
}

impl Capture {
    fn record(&mut self, peer: u64, paths: &[AttrPath], data: AttrData<'_>) -> Result<()> {
        let (ep, cluster, attr) = data.path.to_gp().not_wildcard()?;
        ensure!(
            ep != u16::MAX
                && data.path.node.is_none_or(|n| n == peer)
                && paths.iter().any(|p| p.endpoint.is_none_or(|e| e == ep)
                    && p.cluster.is_none_or(|c| c == cluster)
                    && p.attr == Some(attr)),
            "Unrequested metadata"
        );
        match (ep, cluster, attr) {
            (0, BASIC, HARDWARE) => return scalar(&mut self.hardware, data, |v| Ok(v.u16()?)),
            (0, BASIC, SOFTWARE) => return scalar(&mut self.software, data, |v| Ok(v.u32()?)),
            (0, DESCRIPTOR, PARTS) => {
                return list(&mut self.parts, data, &mut self.units, 1, |v| {
                    let part = v.u16()?;
                    ensure!((1..u16::MAX).contains(&part), "Invalid part");
                    Ok(part)
                });
            }
            _ => (),
        }
        if cluster == DESCRIPTOR && matches!(attr, TYPES | SERVERS | CLIENTS) {
            ensure!(
                self.endpoints.len() < MAX_ENDPOINTS || self.endpoints.contains_key(&ep),
                "Endpoint limit"
            );
            let endpoint = self.endpoints.entry(ep).or_insert_with(|| Endpoint {
                endpoint: ep,
                ..Default::default()
            });
            return match attr {
                TYPES => list(&mut endpoint.device_types, data, &mut self.units, 4, |v| {
                    let entry = descriptor::DeviceTypeStruct::new(v);
                    Ok(DeviceType {
                        id: entry.device_type()?,
                        revision: entry.revision()?,
                    })
                }),
                CLIENTS => list(
                    &mut endpoint.client_cluster_ids,
                    data,
                    &mut self.units,
                    1,
                    id,
                ),
                SERVERS => list(
                    &mut endpoint.server_clusters,
                    data,
                    &mut self.units,
                    16,
                    |v| {
                        Ok(Cluster {
                            id: v.u32()?,
                            ..Default::default()
                        })
                    },
                ),
                _ => unreachable!(),
            };
        }
        // Global metadata is accepted only for servers actually advertised on
        // the endpoint. A reply cannot introduce unrelated endpoints or fields.
        let server = self
            .endpoints
            .get_mut(&ep)
            .and_then(|e| e.server_clusters.as_mut())
            .and_then(|servers| servers.iter_mut().find(|s| s.id == cluster))
            .context("Unadvertised server")?;
        match attr {
            REVISION => scalar(&mut server.revision, data, |v| Ok(v.u16()?)),
            FEATURES => scalar(&mut server.feature_map, data, |v| Ok(v.u32()?)),
            ATTRIBUTES => list(&mut server.attribute_ids, data, &mut self.units, 1, id),
            ACCEPTED => list(
                &mut server.accepted_command_ids,
                data,
                &mut self.units,
                1,
                id,
            ),
            GENERATED => list(
                &mut server.generated_command_ids,
                data,
                &mut self.units,
                1,
                id,
            ),
            EVENTS => list(&mut server.event_ids, data, &mut self.units, 1, id),
            _ => bail!("Unexpected metadata type"),
        }
    }

    async fn read(&mut self, device: &Device<'_, impl Crypto>, paths: &[AttrPath]) -> Result<()> {
        let mut chunk = device
            .exchange()
            .await?
            .read_with(|req| req.attr_requests_from(paths)?.fabric_filtered(true)?.end())
            .await?;
        for _ in 0..MAX_CHUNKS {
            let response = chunk.response()?;
            if let Some(reports) = response.attr_reports {
                for entry in reports.iter() {
                    match entry? {
                        AttrResp::Data(data) => {
                            if self.record(device.node, paths, data).is_err() {
                                self.partial = true;
                            }
                        }
                        AttrResp::Status(status) if status.path.attr == Some(EVENTS) => (),
                        AttrResp::Status(_) => self.partial = true,
                    }
                }
            }
            if self.units >= MAX_UNITS {
                bail!("Support budget reached");
            }
            match chunk.complete().await? {
                Some(next) => chunk = next,
                None => return Ok(()),
            }
        }
        bail!("Too many metadata chunks")
    }

    async fn query(&mut self, device: &Device<'_, impl Crypto>) -> Result<()> {
        self.read(device, &discovery()).await?;
        // Prefer functional endpoints over the larger root system clusters
        // when a sleepy peer or a large bridge runs into our time budget.
        let mut endpoints = self.endpoints.keys().copied().collect::<Vec<_>>();
        endpoints.sort_by_key(|ep| (*ep == 0, *ep));
        for ep in endpoints {
            if self.units >= MAX_UNITS {
                break;
            }
            if self.endpoints[&ep]
                .server_clusters
                .as_ref()
                .is_some_and(|s| !s.is_empty())
                && self.read(device, &globals(ep)).await.is_err()
            {
                self.partial = true;
            }
        }
        Ok(())
    }

    fn render(mut self, node: &Node) -> Result<String> {
        ensure!(
            !self.endpoints.is_empty(),
            "The device returned no usable support metadata. Wake it and try again."
        );
        self.partial |= self.hardware.is_none()
            || self.software.is_none()
            || !self.endpoints.contains_key(&0)
            || self
                .parts
                .as_ref()
                .is_none_or(|p| p.iter().any(|ep| !self.endpoints.contains_key(ep)));
        for (&ep, endpoint) in &mut self.endpoints {
            self.partial |= endpoint.device_types.as_ref().is_none_or(Vec::is_empty)
                || endpoint.client_cluster_ids.is_none()
                || endpoint.server_clusters.as_ref().is_none_or(Vec::is_empty);
            if let Some(servers) = &mut endpoint.server_clusters {
                servers.sort_unstable_by_key(|s| s.id);
                for server in servers {
                    server.annotate(ep, node);
                    self.partial |= server.incomplete();
                }
            }
        }
        let mut result = json!({
            "schema_version":1, "gateway_version":env!("CARGO_PKG_VERSION"),
            "vendor_id":node.vendor, "product_id":node.product, "partial":self.partial,
            "endpoints":self.endpoints.into_values().collect::<Vec<_>>()
        });
        if let Some(version) = self.hardware {
            result["hardware_version"] = json!(version);
        }
        if let Some(version) = self.software {
            result["software_version"] = json!(version);
        }
        let text = serde_json::to_string_pretty(&result)?;
        ensure!(
            text.len() < MAX_BYTES,
            "Support metadata unexpectedly exceeds the report limit."
        );
        Ok(text)
    }
}

/// The caller verifies the operational VID/PID before requesting metadata.
/// No normal pairing, refresh, subscription or reading depends on this read.
pub(super) async fn collect(device: &Device<'_, impl Crypto>, node: &Node) -> Result<String> {
    ensure!(
        node.active() && node.id == device.node,
        "Expected an active paired device"
    );
    let mut data = Capture::default();
    let complete = or(async { data.query(device).await.is_ok() }, async {
        Timer::after(Duration::from_secs(20)).await;
        false
    })
    .await;
    data.partial |= !complete;
    data.render(node)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{self, controller, interview};
    use rs_matter::tlv::Nullable;

    #[test]
    fn only_version_descriptor_and_global_metadata_are_requested() {
        let fields = |requests: [AttrPath; 6]| requests.map(|r| (r.endpoint, r.cluster, r.attr));
        assert_eq!(
            fields(discovery()),
            [
                (Some(0), Some(40), Some(7)),
                (Some(0), Some(40), Some(9)),
                (Some(0), Some(29), Some(3)),
                (None, Some(29), Some(0)),
                (None, Some(29), Some(1)),
                (None, Some(29), Some(2)),
            ]
        );
        assert_eq!(
            fields(globals(13)),
            [65533, 65532, 65531, 65529, 65528, 65530].map(|id| (Some(13), None, Some(id)))
        );
    }

    fn profile() -> Node {
        Node {
            id: 9_876_543_210,
            vendor: 0x1234,
            product: 3,
            name: "Private room and serial".to_string(),
            paths: vec![
                "2/59/65532".into(),
                "3/69/0".into(),
                "3/29/0/contact".into(),
            ],
            device_index: std::num::NonZeroU8::new(2),
            pending_index: None,
        }
    }

    #[test]
    fn partial_chunks_keep_valid_fields_and_reject_unrequested_values() -> Result<()> {
        let node = profile();
        let mut data = Capture::default();
        let read = |cluster, attr, raw| {
            AttrData::new(
                None,
                request(Some(2), Some(cluster), attr),
                TLVElement::new(raw),
            )
        };
        let peer = node.id;
        let intro = discovery();
        let metadata = globals(2);
        data.record(peer, &intro, read(29, 1, &[0x16, 4, 59, 0x18]))?;
        data.record(peer, &intro, read(29, 0, &[0x16, 0x18]))?;
        let mut ty = read(29, 0, &[0x15, 0x24, 0, 15, 0x24, 1, 3, 0x18]);
        ty.path.list_index = Some(Nullable::none());
        data.record(peer, &intro, ty)?;
        let mut append = read(59, EVENTS, &[4, 6]);
        append.path.list_index = Some(Nullable::none());
        assert!(data.record(peer, &metadata, append.clone()).is_err());
        data.record(peer, &metadata, read(59, EVENTS, &[0x16, 4, 1, 0x18]))?;
        data.record(peer, &metadata, append)?;
        let mut wrong = read(59, FEATURES, &[4, 21]);
        wrong.path.node = Some(peer + 1);
        assert!(data.record(peer, &metadata, wrong).is_err());
        assert!(
            data.record(peer, &globals(3), read(59, FEATURES, &[4, 21]))
                .is_err()
        );
        assert!(
            data.record(peer, &metadata, read(6, FEATURES, &[4, 21]))
                .is_err()
        );
        for value in [
            read(59, 0, &[4, 2]),
            read(40, 15, &[0x0c, 3, b'Q', b'A', b'9']),
            read(29, 4, &[0x16, 0x18]),
            read(59, FEATURES, &[0x0c, 3, b'Q', b'A', b'9']),
        ] {
            assert!(data.record(peer, &metadata, value).is_err());
        }
        let text = data.render(&node)?;
        for private in [
            "QA9",
            "9876543210",
            "Private",
            "serial",
            "2/59/65532",
            "3/29/0/contact",
        ] {
            assert!(!text.contains(private));
        }
        let value: serde_json::Value = serde_json::from_str(&text)?;
        assert_eq!(value["partial"], true);
        let ep = &value["endpoints"][0];
        assert_eq!(ep["device_types"], json!([{"id":15,"revision":3}]));
        let cluster = &ep["server_clusters"][0];
        assert_eq!(cluster["event_ids"], json!([1, 6]));
        assert_eq!(cluster["used_for_events"], true);
        assert!(cluster.get("feature_map").is_none());
        Ok(())
    }

    #[test]
    fn large_replies_stop_at_the_budget_and_remain_valid_json() -> Result<()> {
        let node = profile();
        let mut data = Capture::default();
        let mut array = vec![0x16];
        for id in 0..MAX_LIST as u32 {
            array.push(6);
            array.extend((u32::MAX - id).to_le_bytes());
        }
        array.push(0x18);
        let entry = |ep| {
            AttrData::new(
                None,
                request(Some(ep), Some(29), CLIENTS),
                TLVElement::new(&array),
            )
        };
        for ep in 0..=MAX_ENDPOINTS as u16 {
            if data.record(node.id, &discovery(), entry(ep)).is_err() {
                data.partial = true;
            }
        }
        assert!(data.partial);
        assert_eq!(data.units, MAX_UNITS);
        assert_eq!(data.endpoints.len(), MAX_ENDPOINTS);
        let text = data.render(&node)?;
        let result: serde_json::Value = serde_json::from_str(&text)?;
        assert!(text.len() < MAX_BYTES);
        assert_eq!(result["partial"], true);
        assert!(Capture::default().render(&node).is_err());
        Ok(())
    }

    #[test]
    fn report_from_the_loopback_matter_accessory() -> Result<()> {
        std::thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn(|| {
                futures_lite::future::block_on(or(loopback(), async {
                    Timer::after(Duration::from_secs(40)).await;
                    bail!("Loopback support report timed out")
                }))
            })?
            .join()
            .unwrap()
    }

    async fn loopback() -> Result<()> {
        use rs_matter::{
            Matter,
            crypto::{TEST_DAC_PRIVKEY, default_crypto},
            dm::devices::test::{TEST_DEV_ATT, TEST_DEV_COMM, TEST_DEV_DET},
            persist::DirKvBlobStore,
            transport::network::NoNetwork,
        };
        let root = tempfile::tempdir()?;
        let udp = native::socket()?;
        let std::net::SocketAddr::V6(peer) = udp.get_ref().local_addr()? else {
            bail!("Expected IPv6 loopback")
        };
        let (_controls, rx) = async_channel::bounded(1);
        let accessory =
            native::accessory::run(udp, rx, DirKvBlobStore::new(root.path().join("accessory")));
        let controller = native::socket()?;
        let matter = Matter::new(
            &TEST_DEV_DET,
            TEST_DEV_COMM,
            &TEST_DEV_ATT,
            controller.get_ref().local_addr()?.port(),
        );
        let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), TEST_DAC_PRIVKEY);
        let transport = async {
            matter
                .run(&crypto, &controller, &controller, NoNetwork)
                .await?;
            bail!("Loopback transport stopped")
        };
        let check = async {
            let fabric =
                controller::commission_fixture(&matter, &crypto, peer, root.path()).await?;
            let device = Device {
                matter: &matter,
                crypto: &crypto,
                fabric,
                node: controller::DEVICE,
            };
            readings::verify(&device, TEST_DEV_DET.vid, TEST_DEV_DET.pid).await?;
            let node = interview::interview_fixture(&device).await?;
            let text = collect(&device, &node).await?;
            assert!(text.len() < MAX_BYTES && !text.contains(&node.name));
            let report: serde_json::Value = serde_json::from_str(&text)?;
            assert_eq!(report["vendor_id"], node.vendor);
            assert_eq!(report["product_id"], node.product);
            assert!(
                report["hardware_version"].is_number() && report["software_version"].is_number()
            );
            let endpoints = report["endpoints"].as_array().unwrap();
            assert_eq!(endpoints.len(), 5);
            for (ep, id, role) in [
                (1, 6, "used_for_control"),
                (2, 1030, "used_for_readings"),
                (3, 1026, "used_for_readings"),
                (4, 59, "used_for_events"),
            ] {
                let endpoint = &endpoints[ep];
                assert_eq!(endpoint["endpoint"], ep);
                assert!(endpoint["device_types"][0]["revision"].is_number());
                let server = endpoint["server_clusters"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|s| s["id"] == id)
                    .unwrap();
                assert_eq!(server[role], true);
                assert!(server["revision"].is_number());
                assert!(server["feature_map"].is_number());
                assert!(
                    server["attribute_ids"]
                        .as_array()
                        .is_some_and(|ids| ids.contains(&json!(FEATURES)))
                );
                assert!(server["accepted_command_ids"].is_array());
                assert!(server["generated_command_ids"].is_array());
            }
            Ok(())
        };
        or(
            accessory,
            or(transport, or(controller::resolve(&matter, peer), check)),
        )
        .await
    }
}
