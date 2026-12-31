//! A point-in-time Thread topology. Use local fabric registrations and
//! authenticated diagnostics, without retaining MAC or IPv6 addresses.
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    net::Ipv6Addr,
    time::Duration,
};

use anyhow::{Context, Result, ensure};

use super::{
    live::Stack,
    mesh_diagnostics::{self, Radio},
    registry,
};
use crate::stack;
use futures_lite::future::{or, zip};
use rs_matter::crypto::Crypto;

#[derive(Clone, Debug, Default)]
pub(super) struct Mesh {
    pub routers: Vec<Router>,
    pub unmapped: Vec<u64>,
    pub partial: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Router {
    pub id: u8,
    pub local: bool,
    pub leader: bool,
    pub border: bool,
    pub node: Option<u64>,
    pub links: Vec<Link>,
    pub children: Vec<Child>,
    pub neighbor: Option<Neighbor>,
}

/// Incoming quality measured by the reporting router. The reverse link
/// may have a different quality or be absent.
#[derive(Clone, Debug)]
pub(super) struct Link {
    pub from: u8,
    pub lq: u8,
}

#[derive(Clone, Debug)]
pub(super) struct Child {
    pub rloc16: u16,
    pub local: bool,
    pub border: bool,
    pub node: Option<u64>,
    pub lq: Option<u8>,
    pub sleepy: bool,
    pub neighbor: Option<Neighbor>,
}

/// Measured at the local radio for peers, or by the indicated parent for children.
#[derive(Clone, Copy, Debug)]
pub(super) struct Neighbor {
    pub avg_rssi: Option<i8>,
    pub last_rssi: Option<i8>,
    pub age_secs: u32,
    pub lq_in: Option<u8>,
}

mod identities;

#[derive(Default)]
pub(super) struct Surveyor(RefCell<identities::Bindings>);

impl Surveyor {
    pub(super) async fn capture(
        &self,
        stack: &Stack<'_, impl Crypto>,
        nodes: Vec<u64>,
        preview: &dyn Fn(&Mesh),
    ) -> Result<Mesh> {
        // The web server runs one survey at a time. Never hold a RefCell
        // borrow across an await, or keep bindings after a failed capture.
        let mut bindings = self.0.take();
        let fabric = stack.fabric_id()?;
        let mut view = blocking::unblock(move || topology(fabric, &nodes)).await?;
        let now = std::time::Instant::now();
        let pending = bindings.requests(fabric, &view, now);
        if !pending.is_empty() {
            preview(&view.mesh);
            let samples = collect(stack, pending).await;
            bindings.finish(&mut view, samples, now, std::time::Instant::now());
            self.0.replace(bindings);
        }
        Ok(view.mesh)
    }
}

// No new CASE handshakes or continual polling. Only an explicit map request
// can initiate these reads. Limit the number of simultaneous exchanges so
// sleepy devices cannot crowd out controls or subscription renewals.
// A sleeping IKEA sensor can take over 17 seconds to answer a single read.
const PEER_TIMEOUT: Duration = Duration::from_secs(32);
const DIAGNOSTICS_TIMEOUT: Duration = Duration::from_secs(40);

async fn collect(stack: &Stack<'_, impl Crypto>, nodes: Vec<(u64, bool)>) -> BTreeMap<u64, Radio> {
    let pending = RefCell::new(nodes.into_iter().take(16));
    let results = RefCell::new(BTreeMap::new());
    let worker = || async {
        loop {
            let next = pending.borrow_mut().next();
            let Some((node, router)) = next else { return };
            let device = stack.device(node);
            if device.session().is_none() {
                continue;
            }
            let read = async { mesh_diagnostics::sample(&device, router).await.ok() };
            let timeout = async {
                async_io::Timer::after(PEER_TIMEOUT).await;
                None
            };
            if let Some(result) = or(Box::pin(read), timeout).await {
                results.borrow_mut().insert(node, result);
            }
        }
    };
    or(
        async {
            zip(zip(worker(), worker()), zip(worker(), worker())).await;
        },
        async {
            async_io::Timer::after(DIAGNOSTICS_TIMEOUT).await;
        },
    )
    .await;
    results.into_inner()
}

fn topology(fabric: u64, nodes: &[u64]) -> Result<Survey> {
    let topology = stack::ot_query(&["meshdiag", "topology", "ip6-addrs", "children"])?;
    let mut view = Survey::parse(&topology)?;
    match stack::ot_query(&["neighbor", "table"]) {
        Ok(table) => view.neighbors(&table),
        Err(_) => view.mesh.partial = true,
    }
    // Local child addresses are a table lookup. Bound remote diagnostics.
    // Some Thread routers cannot return the optional remote Child IPv6
    // Address List. For known older parents use Matter's own neighbor table.
    let mut remote = 0;
    for router in &view.mesh.routers {
        if router.children.is_empty() {
            continue;
        }
        let table = if router.local {
            stack::ot_query(&["childip"])
        } else if view.older_routers.contains(&router.id) {
            continue;
        } else if remote < 3 {
            remote += 1;
            let parent = format!("0x{:04x}", router.locator());
            stack::ot_query(&["meshdiag", "childip6", &parent])
        } else {
            view.mesh.partial = true;
            continue;
        };
        match table {
            Ok(text) => child_addresses(router, &text, &mut view.owners),
            Err(_) => view.mesh.partial = true,
        }
    }
    if remote > 0
        && let Ok(cache) = stack::ot_query(&["eidcache"])
    {
        view.aliases(&cache);
    }
    match stack::thread_services() {
        Ok(services) => view.identify(&services, fabric, nodes),
        Err(_) => {
            view.mesh.partial = true;
            view.mesh.unmapped = nodes.to_vec();
        }
    }
    Ok(view)
}

type Owners = BTreeMap<Ipv6Addr, BTreeSet<u16>>;

#[derive(Default)]
struct Survey {
    mesh: Mesh,
    owners: Owners,
    older_routers: BTreeSet<u8>,
    candidates: BTreeSet<u64>,
}

fn hex(text: &str) -> Option<u16> {
    u16::from_str_radix(text.trim_start_matches("0x"), 16).ok()
}

fn quality(text: &str) -> Option<u8> {
    text.parse().ok().filter(|q| (1..=3).contains(q))
}

impl Router {
    fn locator(&self) -> u16 {
        u16::from(self.id) << 10
    }

    fn has_child(&self, locator: u16) -> bool {
        self.children.iter().any(|child| child.rloc16 == locator)
    }
}

impl Survey {
    // See OpenThread src/cli/cli_mesh_diag.cpp. Router IDs in link lists
    // are decimal with leading zeroes. RLOC16 fields are hexadecimal.
    fn parse(text: &str) -> Result<Self> {
        let mut view = Self::default();
        let mut ids = BTreeSet::new();
        let mut addresses = false;
        let mut children_seen = false;
        let mut routers = Vec::<Router>::new();
        ensure!(
            text.lines().last() == Some("Done"),
            "Incomplete mesh survey"
        );
        for line in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
            if line == "Done" {
                break;
            }
            if let Some(header) = line.strip_prefix("id:") {
                let mut fields = header.split_ascii_whitespace();
                let id: u8 = fields.next().context("Missing router ID")?.parse()?;
                ensure!(id <= 62 && ids.insert(id), "Invalid or duplicate router ID");
                let router = Router {
                    id,
                    local: header.split(" - ").any(|s| s == "me"),
                    leader: header.split(" - ").any(|s| s == "leader"),
                    border: header.split(" - ").any(|s| s == "br"),
                    ..Default::default()
                };
                ensure!(
                    fields.next().and_then(|s| hex(s.strip_prefix("rloc16:")?))
                        == Some(router.locator()),
                    "Invalid router locator"
                );
                if fields
                    .find_map(|field| field.strip_prefix("ver:")?.parse::<u8>().ok())
                    .is_some_and(|version| version < 5)
                {
                    view.older_routers.insert(id);
                }
                view.mesh.partial |= !routers.is_empty() && !children_seen;
                routers.push(router);
                addresses = false;
                children_seen = false;
                continue;
            }
            let router = routers.last_mut().context("Missing mesh router header")?;
            if let Some((q, peers)) = line.split_once("-links:{") {
                let lq = quality(q).context("Invalid router link quality")?;
                let peers = peers.strip_suffix('}').context("Incomplete router links")?;
                for peer in peers.split_ascii_whitespace() {
                    let from = peer.parse()?;
                    ensure!(
                        from <= 62
                            && from != router.id
                            && !router.links.iter().any(|link| link.from == from),
                        "Invalid router link"
                    );
                    router.links.push(Link { from, lq });
                }
            } else if line == "ip6-addrs:" {
                addresses = true;
            } else if matches!(line, "children:" | "children: none") {
                addresses = false;
                children_seen = true;
            } else if let Some(row) = line.strip_prefix("rloc16:") {
                let mut fields = row.split_ascii_whitespace();
                let rloc16 = fields
                    .next()
                    .and_then(hex)
                    .context("Missing child locator")?;
                ensure!(
                    children_seen
                        && rloc16 >> 10 == u16::from(router.id)
                        && rloc16 != router.locator()
                        && !router.has_child(rloc16),
                    "Invalid or duplicate child locator"
                );
                let lq = fields
                    .next()
                    .and_then(|s| quality(s.strip_prefix("lq:")?.trim_end_matches(',')));
                let mode = fields
                    .next()
                    .and_then(|s| s.strip_prefix("mode:"))
                    .context("Missing child mode")?;
                ensure!(
                    matches!(mode, "-" | "r" | "rd" | "rn" | "rdn" | "d" | "n" | "dn"),
                    "Invalid child mode"
                );
                router.children.push(Child {
                    rloc16,
                    local: row.split(" - ").any(|s| s == "me"),
                    border: row.split(" - ").any(|s| s == "br"),
                    lq,
                    sleepy: !mode.contains('r'),
                    node: None,
                    neighbor: None,
                });
            } else if addresses && let Ok(ip) = line.parse::<Ipv6Addr>() {
                view.owners.entry(ip).or_default().insert(router.locator());
            } else {
                view.mesh.partial = true;
            }
        }
        ensure!(!routers.is_empty(), "No Thread routers responded");
        let locals = routers.iter().filter(|r| r.local).count()
            + routers
                .iter()
                .flat_map(|r| &r.children)
                .filter(|child| child.local)
                .count();
        ensure!(locals <= 1, "Conflicting gateway positions");
        view.mesh.partial |= !children_seen || locals == 0;
        for router in &mut routers {
            view.mesh.partial |= router.links.iter().any(|link| !ids.contains(&link.from));
            router.children.sort_by_key(|child| child.rloc16);
            router.links.sort_by_key(|link| link.from);
        }
        routers.sort_by_key(|router| (!router.local, router.id));
        view.mesh.routers = routers;
        Ok(view)
    }

    fn neighbors(&mut self, table: &str) {
        for row in table.lines().filter(|row| row.starts_with('|')) {
            let fields: Vec<_> = row.split('|').map(str::trim).collect();
            if fields.get(1) == Some(&"Role") {
                continue;
            }
            let Some((rloc, data)) = neighbor(&fields) else {
                self.mesh.partial = true;
                continue;
            };
            let Some(router) = self
                .mesh
                .routers
                .iter_mut()
                .find(|r| u16::from(r.id) == rloc >> 10)
            else {
                self.mesh.partial = true;
                continue;
            };
            if fields[1] == "R" && rloc == router.locator() && !router.local {
                router.neighbor = Some(data);
            } else if fields[1] == "C"
                && router.local
                && let Some(child) = router.children.iter_mut().find(|c| c.rloc16 == rloc)
            {
                child.neighbor = Some(data);
            } else {
                self.mesh.partial = true;
            }
        }
    }

    // An EID cache hit can point to a parent forwarding for its child.
    // Never label a router based on that cache. Only use an explicit EID
    // alias when the parent also reported that EID for a specific child.
    fn aliases(&mut self, cache: &str) {
        for row in cache.lines() {
            let mut fields = row.split_ascii_whitespace();
            let (Some(target), Some(parent), Some("cache")) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let eid = fields.find_map(|f| f.strip_prefix("eid=")?.parse::<Ipv6Addr>().ok());
            if let (Ok(ip), Some(rloc), Some(eid)) = (target.parse(), hex(parent), eid)
                && let Some(child) = self.owners.get(&eid).and_then(single)
                && child != rloc
                && child & !0x03ff == rloc
            {
                self.owners.entry(ip).or_default().insert(child);
            }
        }
    }

    fn identify(&mut self, services: &str, fabric: u64, nodes: &[u64]) {
        let mut missing = nodes.iter().copied().collect::<BTreeSet<_>>();
        let mut by_locator: BTreeMap<u16, BTreeSet<u64>> = BTreeMap::new();
        let mut ambiguous = BTreeSet::new();
        for &node in &missing {
            let Ok(endpoints) = registry::operational(services, fabric, node) else {
                self.mesh.partial = true;
                continue;
            };
            let matches: BTreeSet<_> = endpoints
                .iter()
                .filter_map(|ep| self.owners.get(ep.ip()))
                .flatten()
                .copied()
                .collect();
            if !endpoints.is_empty() && matches.is_empty() {
                self.candidates.insert(node);
            }
            if matches.len() > 1 {
                self.mesh.partial = true;
                ambiguous.insert(node);
            }
            for owner in matches {
                by_locator.entry(owner).or_default().insert(node);
            }
        }
        // Both directions must be unambiguous. In particular a single
        // registration advertising two known devices identifies neither.
        let mut resolve = |locator| {
            let candidates = by_locator.get(&locator)?;
            let node = single(candidates).filter(|id| !ambiguous.contains(id));
            if let Some(node) = node {
                missing.remove(&node);
            } else {
                self.mesh.partial = true;
            }
            node
        };
        for router in &mut self.mesh.routers {
            if !router.local {
                router.node = resolve(router.locator());
            }
            for child in &mut router.children {
                if !child.local {
                    child.node = resolve(child.rloc16);
                }
            }
        }
        self.mesh.unmapped = missing.into_iter().collect();
    }

    fn diagnostic_requests(&self) -> Vec<(u64, bool)> {
        let mut pending = Vec::new();
        let mut unknown = false;
        for parent in &self.mesh.routers {
            if parent.local || parent.children.is_empty() {
                continue;
            }
            if let Some(node) = parent.node {
                pending.push((node, true));
            }
            unknown |= parent
                .children
                .iter()
                .any(|child| !child.local && child.node.is_none());
        }
        if unknown {
            pending.extend(self.candidates.iter().map(|&node| (node, false)));
        }
        pending
    }

    fn apply_radios(&mut self, samples: &BTreeMap<u64, Radio>) {
        let mut claims = BTreeMap::<u16, BTreeSet<u64>>::new();
        for parent in &mut self.mesh.routers {
            if parent.local {
                continue;
            }
            let here = parent.locator();
            let report = parent
                .node
                .and_then(|id| samples.get(&id))
                .filter(|radio| radio.rloc.is_none_or(|rloc| rloc == here));
            for child in &mut parent.children {
                if child.local {
                    continue;
                }
                let entry = report.and_then(|r| r.children.iter().find(|c| c.rloc == child.rloc16));
                if let Some(c) = entry {
                    child.neighbor = Some(Neighbor {
                        avg_rssi: c.average,
                        last_rssi: c.last,
                        age_secs: c.age,
                        lq_in: c.lq.filter(|&v| (1..=3).contains(&v)),
                    });
                }
                if child.node.is_some() {
                    continue;
                }
                for id in &self.candidates {
                    let Some(radio) = samples.get(id) else {
                        continue;
                    };
                    let location = radio.rloc.map(|r| r == child.rloc16);
                    let address = radio.extended.zip(entry).map(|(mac, c)| mac == c.extended);
                    // Require at least one matching identifier. Never use the
                    // order of the children or a common next hop as identity.
                    if matches!(
                        (location, address),
                        (Some(true), None | Some(true)) | (None, Some(true))
                    ) {
                        claims.entry(child.rloc16).or_default().insert(*id);
                    }
                }
            }
        }
        let mut counts = BTreeMap::<u64, usize>::new();
        for id in claims.values().flatten() {
            *counts.entry(*id).or_default() += 1;
        }
        for parent in &mut self.mesh.routers {
            if parent.local {
                continue;
            }
            for child in &mut parent.children {
                if child.local || child.node.is_some() {
                    continue;
                }
                let Some(node) = claims
                    .get(&child.rloc16)
                    .and_then(single)
                    .filter(|id| counts.get(id) == Some(&1))
                else {
                    self.mesh.partial = true;
                    continue;
                };
                child.node = Some(node);
                self.mesh.unmapped.retain(|id| *id != node);
            }
        }
    }
}

fn single<T: Copy + Ord>(values: &BTreeSet<T>) -> Option<T> {
    values.first().copied().filter(|_| values.len() == 1)
}

fn neighbor(fields: &[&str]) -> Option<(u16, Neighbor)> {
    // OT_RADIO_RSSI_INVALID is 127, not a spectacularly strong signal.
    let signal = |value: &str| value.parse::<i8>().ok().filter(|&n| n != 127);
    Some((
        hex(fields.get(2)?)?,
        Neighbor {
            age_secs: fields.get(3)?.parse().ok()?,
            avg_rssi: signal(fields.get(4)?),
            last_rssi: signal(fields.get(5)?),
            lq_in: quality(fields.get(6)?),
        },
    ))
}

fn child_addresses(router: &Router, table: &str, owners: &mut Owners) {
    let mut child = None;
    for line in table.lines().map(str::trim) {
        let address = if router.local {
            let Some((locator, ip)) = line.split_once(": ") else {
                continue;
            };
            child = hex(locator);
            ip.trim()
        } else if let Some(locator) = line.strip_prefix("child-rloc16:") {
            child = hex(locator.trim());
            continue;
        } else {
            line
        };
        if let Some(locator) = child.filter(|id| router.has_child(*id))
            && let Ok(ip) = address.parse::<Ipv6Addr>()
        {
            owners.entry(ip).or_default().insert(locator);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Synthetic addresses and network identifiers; layout matches ot-ctl.
    const TOPOLOGY: &str = "\
id:02 rloc16:0x0800 ext-addr:omitted ver:4
    1-links:{ 17 }
    ip6-addrs:
        fd00::2
    children:
        rloc16:0x0811 lq:0, mode:rn
id:17 rloc16:0x4400 ext-addr:omitted ver:5 - me - leader - br
    3-links:{ 02 }
    ip6-addrs:
        fd00::1
    children:
        rloc16:0x4403 lq:2, mode:-
        rloc16:0x4404 lq:3, mode:-
Done
";

    fn registration(fabric: u64, node: u64, addresses: &str) -> String {
        format!(
            "{fabric:016X}-{node:016X}._matter._tcp.default.service.arpa.\n    deleted: false\n    remaining lease: 10.000\n    port: 5540\n    addresses: [{addresses}]\n"
        )
    }

    #[test]
    fn snapshot_keeps_both_directions_and_local_measurements() -> Result<()> {
        let mut view = Survey::parse(TOPOLOGY)?;
        view.neighbors(
            "\
| Role | RLOC16 | Age | Avg RSSI | Last RSSI | LQ In |R|D|N| Extended MAC     | Version |
+------+--------+-----+----------+-----------+-------+-+-+-+------------------+---------+
|   R  | 0x0800 |   5 |      -58 |       -55 |     3 |1|1|1| omitted |       4 |
|   C  | 0x4403 |   3 |      -82 |       -81 |     2 |0|0|0| omitted |       5 |
|   C  | 0x4404 |   2 |      127 |       127 |     0 |0|0|0| omitted |       5 |
Done",
        );
        child_addresses(
            &view.mesh.routers[0],
            "4403: fd00::3\n4404: fd00::4\nDone",
            &mut view.owners,
        );
        child_addresses(
            &view.mesh.routers[1],
            "child-rloc16: 0x0811\n    fd00::5\nDone",
            &mut view.owners,
        );
        let records = registration(1, 10, "fd00::3")
            + &registration(1, 11, "fd00::2")
            + &registration(1, 12, "fd00::5")
            + &registration(2, 13, "fd00::4")
            + "Done\n";
        view.identify(&records, 1, &[10, 11, 12, 13]);
        assert!(!view.mesh.partial);
        assert_eq!(view.mesh.unmapped, [13]);
        let local = &view.mesh.routers[0];
        let remote = &view.mesh.routers[1];
        assert!(local.local && local.border && local.leader);
        assert_eq!((local.links[0].from, local.links[0].lq), (2, 3));
        assert_eq!((remote.links[0].from, remote.links[0].lq), (17, 1));
        assert_eq!(remote.node, Some(11));
        assert_eq!(remote.neighbor.unwrap().avg_rssi, Some(-58));
        assert_eq!(remote.children[0].node, Some(12));
        assert!(remote.children[0].neighbor.is_none());
        assert!(remote.children[0].lq.is_none());
        assert!(!remote.children[0].sleepy);
        let first = &local.children[0];
        assert_eq!(first.node, Some(10));
        assert!(first.sleepy);
        let signal = first.neighbor.unwrap();
        assert_eq!(signal.age_secs, 3);
        assert_eq!(signal.last_rssi, Some(-81));
        assert_eq!(signal.lq_in, Some(2));
        assert_eq!(local.children[1].node, None);
        let missing = local.children[1].neighbor.unwrap();
        assert!(
            missing.avg_rssi.is_none() && missing.last_rssi.is_none() && missing.lq_in.is_none()
        );
        assert!(!format!("{:?}", view.mesh).contains("fd00"));
        Ok(())
    }

    #[test]
    fn authenticated_child_reports_restore_names_and_parent_signal_after_reparenting() -> Result<()>
    {
        use super::mesh_diagnostics::RadioChild;
        let mut view = Survey::parse(TOPOLOGY)?;
        assert_eq!(view.older_routers, [2].into());
        let records = registration(1, 4, "fd00::2") + &registration(1, 5, "fd00::5") + "Done";
        view.identify(&records, 1, &[4, 5]);
        assert_eq!(view.diagnostic_requests(), [(4, true), (5, false)]);
        let parent = Radio {
            rloc: Some(0x0800),
            children: vec![RadioChild {
                extended: 42,
                rloc: 0x0811,
                age: 5,
                average: Some(-60),
                last: Some(-63),
                lq: Some(3),
            }],
            ..Default::default()
        };
        let child = Radio {
            extended: Some(42),
            ..Default::default()
        };
        view.apply_radios(&[(4, parent), (5, child)].into());
        let peer = &view.mesh.routers[1];
        let entry = &peer.children[0];
        assert_eq!(entry.node, Some(5));
        assert_eq!(entry.neighbor.unwrap().avg_rssi, Some(-60));
        assert!(peer.neighbor.is_none());
        assert!(view.mesh.unmapped.is_empty());
        Ok(())
    }

    #[test]
    fn a_conflicting_or_ambiguous_location_keeps_the_child_anonymous() -> Result<()> {
        use super::mesh_diagnostics::RadioChild;
        for conflict in [true, false] {
            let mut view = Survey::parse(TOPOLOGY)?;
            let records = registration(1, 4, "fd00::2")
                + &registration(1, 5, "fd00::5")
                + &registration(1, 6, "fd00::6")
                + "Done";
            view.identify(&records, 1, &[4, 5, 6]);
            let mut observations = BTreeMap::from([
                (
                    4,
                    Radio {
                        rloc: Some(0x0800),
                        children: vec![RadioChild {
                            extended: 42,
                            rloc: 0x0811,
                            age: 5,
                            average: None,
                            last: None,
                            lq: None,
                        }],
                        ..Default::default()
                    },
                ),
                (
                    5,
                    Radio {
                        rloc: Some(0x0811),
                        extended: conflict.then_some(43),
                        ..Default::default()
                    },
                ),
            ]);
            if !conflict {
                observations.insert(
                    6,
                    Radio {
                        extended: Some(42),
                        ..Default::default()
                    },
                );
            }
            view.apply_radios(&observations);
            assert!(view.mesh.routers[1].children[0].node.is_none());
            assert_eq!(view.mesh.unmapped, [5, 6]);
            assert!(view.mesh.partial);
        }
        Ok(())
    }

    #[test]
    fn a_cached_route_is_not_an_identity() -> Result<()> {
        let mut view = Survey::parse(TOPOLOGY)?;
        child_addresses(
            &view.mesh.routers[1],
            "child-rloc16: 0x0811\n    fd00::5\nDone",
            &mut view.owners,
        );
        view.aliases("fd00::6 0800 cache canEvict=1 transTime=2 eid=fd00::5\nfd00::7 0800 cache canEvict=1\nfd00::8 0800 retry eid=fd00::5\nDone");
        let records = registration(1, 30, "fd00::6")
            + &registration(1, 31, "fd00::7")
            + &registration(1, 32, "fd00::8")
            + "Done";
        view.identify(&records, 1, &[30, 31, 32]);
        assert_eq!(view.mesh.routers[1].node, None);
        assert_eq!(view.mesh.routers[1].children[0].node, Some(30));
        assert_eq!(view.mesh.unmapped, [31, 32]);
        Ok(())
    }

    #[test]
    fn ambiguous_and_expired_records_remain_unmapped() -> Result<()> {
        let mut view = Survey::parse(TOPOLOGY)?;
        child_addresses(
            &view.mesh.routers[0],
            "4403: fd00::3\n4404: fd00::4\nDone",
            &mut view.owners,
        );
        let records = registration(1, 10, "fd00::3, fd00::4")
            + &registration(1, 11, "fd00::3")
            + &registration(1, 12, "fd00::2").replace("10.000", "0.000")
            + "Done";
        view.identify(&records, 1, &[10, 11, 12]);
        assert!(view.mesh.partial);
        assert_eq!(view.mesh.unmapped, [10, 11, 12]);
        Ok(())
    }

    #[test]
    fn temporarily_attached_as_a_child() -> Result<()> {
        let view = Survey::parse(
            "id:03 rloc16:0x0c00 - parent - leader\n    children:\n        rloc16:0x0c01 lq:3, mode:rdn - me - br\nDone",
        )?;
        let router = &view.mesh.routers[0];
        assert!(!router.local && !view.mesh.partial);
        assert!(router.children[0].local && router.children[0].border);
        Ok(())
    }

    #[test]
    fn incomplete_or_inconsistent_captures_do_not_make_up_a_mesh() -> Result<()> {
        assert!(Survey::parse(TOPOLOGY.trim_end_matches("Done\n")).is_err());
        assert!(Survey::parse(&TOPOLOGY.replace("0x0811", "0x4401")).is_err());
        assert!(Survey::parse(&TOPOLOGY.replace("3-links:{ 02 }", "3-links:{ 02 02 }")).is_err());
        assert!(Survey::parse("Done").is_err());
        assert!(
            Survey::parse(&TOPOLOGY.replace("3-links:{ 02 }", "3-links:{ 02 03 }"))?
                .mesh
                .partial
        );
        let single =
            Survey::parse("id:00 rloc16:0x0000 - me - leader - br\n    children: none\nDone")?;
        assert!(!single.mesh.partial);
        assert!(single.mesh.routers[0].children.is_empty());
        Ok(())
    }
}
