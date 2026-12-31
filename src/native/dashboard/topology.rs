//! Actual adjacencies and parent-child links only. Router IDs are temporary
//! Thread addresses. Matter names are applied only to unambiguous matches.
use super::*;
use crate::native::mesh::{Child, Neighbor, Router};

struct Point {
    node: Option<u64>,
    name: String,
    kind: &'static str,
    role: String,
    local: bool,
}

impl Point {
    fn new(data: &Snapshot, node: Option<u64>, local: bool, role: String, unknown: String) -> Self {
        // A cached survey can predate a change to the paired inventory.
        let card = node
            .and_then(|id| data.card(id))
            .filter(|c| !c.pending && !local);
        let (name, kind) = if local {
            ("SLZB-07".into(), "gateway")
        } else if let Some(card) = card {
            (card.title().to_owned(), card.kind().0)
        } else {
            (unknown, "other")
        };
        Self {
            node: card.map(|c| c.node),
            name,
            kind,
            role,
            local,
        }
    }
    fn router(data: &Snapshot, r: &Router) -> Self {
        let mut role = if r.border {
            format!("Border router {}", r.id)
        } else {
            format!("Router {}", r.id)
        };
        if r.leader {
            role.push_str(" · Leader");
        }
        Self::new(
            data,
            r.node,
            r.local,
            role,
            format!("Thread router {}", r.id),
        )
    }
    fn child(data: &Snapshot, c: &Child) -> Self {
        let role = if c.border {
            "Border router · Child"
        } else if c.sleepy {
            "Sleepy device"
        } else {
            "End device"
        };
        Self::new(
            data,
            c.node,
            c.local,
            role.into(),
            format!("Child {}", c.rloc16 & 0x03ff),
        )
    }
    fn label(&self) -> String {
        let mut name = escape(&self.name);
        if let Some(id) = self.node {
            write!(name, " · #{id}").unwrap();
        }
        name
    }
}

struct Edge {
    point: Point,
    incoming: Option<u8>,
    outgoing: Option<u8>,
    // Index into the survey, present only for router-to-router links.
    peer: Option<usize>,
    neighbor: Option<Neighbor>,
}

impl Edge {
    fn quality(&self) -> Option<u8> {
        match (self.incoming, self.outgoing) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
    fn text(&self) -> String {
        let lq = |v: Option<u8>| v.map_or_else(|| "—".to_owned(), |n| format!("{n}/3"));
        if self.peer.is_some() {
            format!("{} in · {} out", lq(self.incoming), lq(self.outgoing))
        } else {
            lq(self.incoming)
        }
    }
}

fn dbm(value: Option<i8>) -> String {
    value.map_or_else(|| "—".to_owned(), |n| format!("{n} dBm"))
}

const BARS: &str = r#"<span class="bars" aria-hidden="true"><i></i><i></i><i></i></span>"#;

/// The only generated CSS is a set of numeric grid lines. It travels in
/// the page's nonced stylesheet. Each arc spans the natural heights of the
/// intervening rows, even when a device name wraps or there are many children.
pub(super) fn grid_css(survey: Option<&Survey>) -> String {
    let mut css = String::new();
    if let Some(mesh) = survey.and_then(|s| s.mesh.as_ref()) {
        for i in 0..mesh.routers.len() {
            let line = i + 1;
            write!(
                css,
                ".from-{i}{{grid-row-start:{line}}}.to-{i}{{grid-row-end:{line}}}"
            )
            .unwrap();
        }
    }
    css
}

fn reading(html: &mut String, edge: &Edge) {
    write!(
        html,
        r#"<span class="quality">{BARS}<span class="sr">Link quality </span>{}</span>"#,
        edge.text()
    )
    .unwrap();
    if let Some(power) = edge.neighbor.and_then(|n| n.avg_rssi) {
        write!(
            html,
            r#"<span class="rssi"><span class="sr">Average RSSI </span>{power} dBm</span>"#
        )
        .unwrap();
    }
}

fn draw_point(html: &mut String, p: &Point, leaf: Option<(&Edge, usize, usize)>) {
    let slot = if leaf.is_some() { "child" } else { "hub" };
    let q = leaf
        .and_then(|(edge, _, _)| edge.quality())
        .unwrap_or_default();
    let role = escape(&p.role);
    let title = escape(&p.name);
    let name = match p.node {
        Some(id) => format!(r#"<a href="/device/{id}" title="{title}">{title}</a>"#),
        None if p.local => format!(r#"<span class="sr">USB gateway </span>{title}"#),
        None => title,
    };
    let id = p.node.map(|id| format!(" · #{id}")).unwrap_or_default();
    let glyph = if p.node.is_none() && !p.local && leaf.is_none() {
        "signal"
    } else {
        p.kind
    };
    write!(html, r#"<div class="point {slot} {} q{q}">"#, p.kind).unwrap();
    if let Some((_, index, total)) = leaf {
        // One SVG per child. Fan rows have equal height. In the coordinate
        // space of this row the parent's y is the centre of the whole fan.
        let y = 10 * total as isize - 20 * index as isize;
        write!(html, r#"<svg class="spoke" viewBox="0 0 100 20" preserveAspectRatio="none" aria-hidden="true"><path vector-effect="non-scaling-stroke" d="M0 {y} H31 C89 {y} 71 10 100 10"/></svg>"#).unwrap();
    }
    write!(
        html,
        r#"<span class="radio-icon">{}</span><div class="point-label"><h3>{name}</h3><small>{role}{id}</small>"#,
        icon(glyph)
    ).unwrap();
    if let Some((edge, _, _)) = leaf {
        html.push_str(r#"<div class="point-data">"#);
        reading(html, edge);
        html.push_str("</div>");
    }
    html.push_str("</div></div>");
}

/// Both the map and the table use the same undirected router edges. Never
/// turn a spanning tree (or a missing diagnostic) into an inferred route.
fn network(html: &mut String, data: &Snapshot, mesh: &Mesh, groups: &[Vec<Edge>]) {
    let routers = &mesh.routers;
    let bridge = (routers.len() == 2)
        .then(|| groups[0].iter().find(|e| e.peer == Some(1)))
        .flatten();
    let layout = match routers.as_slice() {
        [r] if r.children.is_empty() => "single",
        [r] if r.children.len() <= 6 => "fan",
        [a, b] if bridge.is_some() && a.children.len().max(b.children.len()) <= 6 => {
            match (a.children.is_empty(), b.children.is_empty()) {
                (true, true) => "pair",
                (true, false) => "east-only",
                (false, true) => "west-only",
                (false, false) => "both",
            }
        }
        _ => "stack",
    };
    let mut connected = vec![false; routers.len()];
    for (i, group) in groups.iter().enumerate() {
        for peer in group.iter().filter_map(|e| e.peer) {
            connected[i] = true;
            connected[peer] = true;
        }
    }
    let lanes = if connected.contains(&true) {
        "peers"
    } else {
        "isolated"
    };
    write!(
        html,
        r#"<div class="canvas {layout} {lanes}" role="group" aria-label="Thread connections">"#
    )
    .unwrap();

    for (i, group) in groups.iter().enumerate() {
        let router = &routers[i];
        let mut root = Point::router(data, router);
        if routers.len() > 1 && !connected[i] && router.children.is_empty() {
            root.role.push_str(" · No links reported");
        }
        let side = if i == 0 && routers.len() > 1 {
            "west"
        } else {
            "east"
        };
        write!(html,r#"<div class="station {side}" role="group" aria-label="Links at {}"><div class="trunk">"#, root.label()).unwrap();
        draw_point(html, &root, None);
        if let Some(link) = bridge.filter(|_| i == 1) {
            let q = link.quality().unwrap_or_default();
            write!(html, r#"<div class="bridge point-data q{q}"><span class="sr">Link measured at R{} </span>"#, routers[0].id).unwrap();
            reading(html, link);
            html.push_str("</div>");
        }
        html.push_str("</div>");
        let children = &group[group.partition_point(|e| e.peer.is_some())..];
        if !children.is_empty() {
            write!(
                html,
                r#"<div class="branches" role="group" aria-label="Children of {}">"#,
                root.label()
            )
            .unwrap();
            for (k, child) in children.iter().enumerate() {
                draw_point(html, &child.point, Some((child, k, children.len())));
            }
            html.push_str("</div>");
        }
        html.push_str("</div>");
    }
    for (i, group) in groups.iter().enumerate() {
        for edge in group {
            let Some(j) = edge.peer else { continue };
            // Longer links bow further out in the left margin of a stacked
            // map. The same edge runs horizontally between the two hubs on
            // a wide two-router map. Neither path is shown for missing links.
            let q = edge.quality().unwrap_or_default();
            let bend = if routers.len() == 2 {
                -22
            } else {
                65 - (90 * (j - i) as i32 / (routers.len() - 1) as i32)
            };
            write!(html, r#"<svg class="join from-{i} to-{j} q{q}" viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true"><path class="bow" vector-effect="non-scaling-stroke" d="M100 0 C{bend} 0 {bend} 100 100 100"/><path class="flat" vector-effect="non-scaling-stroke" d="M0 50 H100"/></svg>"#).unwrap();
        }
    }
    html.push_str("</div>");
}

fn peer_edge(data: &Snapshot, root: &Router, peer: &Router, index: usize) -> Option<Edge> {
    // A direct neighbor report establishes adjacency, even if meshdiag did
    // not include a quality in either direction. Its RSSI and LQ In are
    // measured at the USB gateway and cannot describe another router's link.
    let received = |at: &Router, from: &Router| {
        at.links
            .iter()
            .find(|l| l.from == from.id)
            .map(|l| l.lq)
            .or_else(|| from.neighbor.filter(|_| at.local)?.lq_in)
    };
    let incoming = received(root, peer);
    let outgoing = received(peer, root);
    let neighbor = if root.local {
        peer.neighbor
    } else if peer.local {
        root.neighbor
    } else {
        None
    };
    if incoming.is_none() && outgoing.is_none() && neighbor.is_none() {
        return None;
    }
    Some(Edge {
        point: Point::router(data, peer),
        incoming,
        outgoing,
        peer: Some(index),
        neighbor,
    })
}

fn edges(data: &Snapshot, mesh: &Mesh, index: usize) -> Vec<Edge> {
    let root = &mesh.routers[index];
    let mut edges: Vec<_> = mesh
        .routers
        .iter()
        .enumerate()
        .skip(index + 1)
        .filter_map(|(i, peer)| peer_edge(data, root, peer, i))
        .collect();
    let first_child = edges.len();
    for c in &root.children {
        let neighbor = if c.local {
            // While the gateway is itself a Thread child, its receiver
            // sees this parent, never the parent's other children.
            root.neighbor
        } else {
            c.neighbor
        };
        edges.push(Edge {
            point: Point::child(data, c),
            peer: None,
            incoming: neighbor.and_then(|n| n.lq_in).or(c.lq),
            outgoing: None,
            neighbor,
        });
    }
    // A child may acquire a new locator. Use the stable Matter ID for
    // both the diagram and table. Unknown radios stay in locator order.
    edges[first_child..].sort_by_key(|e| (e.point.node.is_none(), e.point.node));
    edges
}

pub(super) fn diagram(html: &mut String, data: &Snapshot, survey: Option<&Survey>, live: bool) {
    let Some(survey) = survey else {
        return;
    };
    let captured = survey
        .captured
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|elapsed| {
            let sec = elapsed.as_secs() % 86_400;
            format!(
                "Surveyed {:02}:{:02}:{:02} UTC",
                sec / 3600,
                sec / 60 % 60,
                sec % 60
            )
        })
        .unwrap_or_default();
    let interval = crate::native::web::MESH_LIVE_SECS;
    let manual = if live { "/mesh?refresh=live" } else { "/mesh" };
    let (toggle, caption) = if live {
        ("/mesh?refresh=paused", "Pause live")
    } else {
        ("/mesh?refresh=live", "Start live")
    };
    let caption_time = if data.demo { "Sample map" } else { &captured };
    write!(html, r#"<section class="radio"><div class="heading"><h2>Thread mesh</h2><span class="summary">{caption_time}</span>"#).unwrap();
    if live && !data.demo {
        write!(
            html,
            r#"<span class="map-status">Live · {interval} s</span>"#
        )
        .unwrap();
    }
    if !data.demo {
        write!(html, r#"<div class="map-controls"><a class="refresh" href="{manual}">{} Refresh</a><a class="refresh watch" href="{toggle}">{} {caption}</a></div>"#, icon("refresh"), icon(if live {"pause"} else {"signal"})).unwrap();
    }
    html.push_str("</div>");
    let Some(mesh) = &survey.mesh else {
        let (status, hint) = if data.refresh_paused {
            (
                "Live view paused",
                "Select Refresh to read the latest survey.",
            )
        } else if survey.loading {
            (
                "Reading Thread links…",
                "This page will update automatically.",
            )
        } else if survey.failed {
            (
                "Could not update the map",
                "Check the router and try again in 30 seconds.",
            )
        } else {
            ("No survey yet", "Refresh to read the Thread links.")
        };
        write!(
            html,
            r#"<div class="mesh-plot survey-status" role="status"><span class="radio-icon">{}</span>
<h3>{status}</h3><p>{hint}</p></div></section>"#,
            icon("signal")
        )
        .unwrap();
        return;
    };
    if survey.failed {
        html.push_str(r#"<p class="notice">Could not update the map. Links shown are from the last successful survey. Check the router and try again in 30 seconds.</p>"#);
    }
    let count = mesh.routers.iter().map(|r| r.children.len()).sum::<usize>();
    let attached = mesh
        .routers
        .iter()
        .flat_map(|r| {
            r.node
                .into_iter()
                .chain(r.children.iter().filter_map(|ch| ch.node))
        })
        .filter(|&id| data.card(id).is_some_and(|c| !c.pending))
        .count();
    let routers = mesh.routers.len();
    let plural = |n| if n == 1 { "" } else { "s" };
    if mesh.partial {
        html.push_str(r#"<p class="notice">Some Thread diagnostics were unavailable. Only reported links are shown.</p>"#);
    }
    let groups: Vec<_> = (0..routers).map(|i| edges(data, mesh, i)).collect();
    let links: usize = groups.iter().map(Vec::len).sum();
    write!(html,r#"<div class="mesh-plot"><div class="legend"><span>{routers} router{} · {count} end device{} · {attached} identified</span>"#,plural(routers),plural(count)).unwrap();
    if links == 0 {
        html.push_str("<span>No radio links reported</span>");
    } else {
        html.push_str(r#"<span class="sample solid">Router link</span><span class="sample dashed">Child link</span>"#);
    }
    html.push_str("</div>");
    network(html, data, mesh, &groups);
    let mut rows = String::new();
    for (router, group) in mesh.routers.iter().zip(&groups) {
        for edge in group {
            measurement(&mut rows, router, edge);
        }
    }
    html.push_str("</div>");
    changes_since_survey(html, data, survey);
    html.push_str(r#"<p class="hint">"#);
    if data.demo {
        html.push_str("This sample shows how devices connect to the Thread network. Select a device to see its details.");
    } else if survey.loading && !data.refresh_paused {
        html.push_str(r#"<span role="status">Reading Thread links… Battery devices can take a moment to reply. This page updates automatically.</span>"#);
    } else if data.refresh_paused {
        html.push_str("Live view paused. Select Refresh to check again.");
    } else if live {
        write!(html, "Live view checks again {interval} seconds after each survey. Pause to read the measurements.").unwrap();
    } else {
        if attached != 0 {
            html.push_str("Select a device to open its settings. ");
        }
        html.push_str("Refresh reuses this survey for 30 seconds unless the device list changes.");
    }
    html.push_str("</p></section>");
    let mut unmapped = mesh
        .unmapped
        .iter()
        .copied()
        .filter(|&id| data.card(id).is_some_and(|c| !c.pending))
        .peekable();
    if unmapped.peek().is_some() {
        let (heading, description) = if survey.loading && !data.refresh_paused {
            (
                "Matching devices",
                "Waiting for radio details to confirm these connections.",
            )
        } else {
            (
                "Location unknown",
                "These devices could not be matched to a single radio in this survey.",
            )
        };
        write!(html, r#"<section class="unmapped"><div class="heading"><h2>{heading}</h2></div><article><p>{description}</p><ul>"#).unwrap();
        for id in unmapped {
            write!(
                html,
                r#"<li><a href="/device/{id}">{}</a></li>"#,
                escape(&data.name(id))
            )
            .unwrap();
        }
        html.push_str("</ul></article></section>");
    }
    if !rows.is_empty() {
        write!(html,r#"<section><div class="heading"><h2>Radio measurements</h2><span class="summary">{links} link{}</span></div>
<div class="table-box" tabindex="0" role="region" aria-label="Radio measurements">
<table><thead><tr><th scope="col">Device</th><th scope="col">Connection</th><th scope="col">Link quality</th><th scope="col">Avg RSSI</th><th scope="col">Last RSSI</th><th scope="col">Age</th></tr></thead><tbody>{rows}</tbody></table></div>
<details class="radio-guide"><summary>How to read the measurements</summary>
<p><b>Link quality</b> runs from 1 to 3, with 3 strongest. In and out refer to the router in the Connection column. Bars show the lower of the two reported qualities, or the only one available.</p>
<p><b>RSSI</b> is signal strength in dBm. Values closer to zero are stronger. The parent measures child links and the USB gateway measures direct router links.</p>
<p><b>Age</b> shows how long before the survey reading the receiver last heard its neighbor. A dash means no measurement.</p>
</details></section>"#,plural(links)).unwrap();
    }
}

fn changes_since_survey(html: &mut String, data: &Snapshot, survey: &Survey) {
    if survey.previous_parents.is_empty() || survey.failed {
        return;
    }
    let present = |node| data.card(node).is_some_and(|card| !card.pending);
    let name = |parent| match parent {
        Parent::Gateway => Some("SLZB-07".to_owned()),
        Parent::Device(node) if present(node) => Some(escape(&data.name(node))),
        _ => None,
    };
    for (node, now) in survey.parents() {
        if let Some(&old) = survey.previous_parents.get(&node)
            && old != now
            && present(node)
            && let (Some(before), Some(after)) = (name(old), name(now))
        {
            write!(html, r#"<p class="moved"><strong>{}</strong> changed parent from {before} to {after} since the previous survey.</p>"#, escape(&data.name(node))).unwrap();
        }
    }
}

fn measurement(rows: &mut String, router: &Router, edge: &Edge) {
    let neighbor = edge.neighbor;
    let average = dbm(neighbor.and_then(|n| n.avg_rssi));
    let latest = dbm(neighbor.and_then(|n| n.last_rssi));
    let last = neighbor.map_or_else(|| "—".into(), |n| format!("{} s", n.age_secs));
    let relation = if edge.peer.is_some() { "Peer" } else { "Child" };
    let mut name = edge.point.label();
    if let Some(node) = edge.point.node {
        name = format!(r#"<a href="/device/{node}">{name}</a>"#);
    }
    let q = edge.quality().unwrap_or_default();
    write!(
        rows,
        r#"<tr><th scope="row">{name}</th><td>{relation} of R{}</td>
<td><span class="quality q{q}">{BARS}{}</span></td>
<td>{average}</td><td>{latest}</td><td>{last}</td></tr>"#,
        router.id,
        edge.text()
    )
    .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::mesh::Link;
    use std::time::{Duration, UNIX_EPOCH};

    fn signal(lq_in: Option<u8>) -> Neighbor {
        Neighbor {
            avg_rssi: Some(-67),
            last_rssi: Some(-70),
            age_secs: 7,
            lq_in,
        }
    }

    fn router(id: u8, links: &[(u8, u8)]) -> Router {
        Router {
            id,
            local: id == 1,
            border: id == 1,
            links: links.iter().map(|&(from, lq)| Link { from, lq }).collect(),
            ..Router::default()
        }
    }

    fn child(rloc16: u16, local: bool) -> Child {
        Child {
            rloc16,
            local,
            border: local,
            node: None,
            lq: Some(2),
            sleepy: !local,
            neighbor: None,
        }
    }

    fn render(data: &Snapshot, survey: Survey) -> String {
        let mut html = String::new();
        diagram(&mut html, data, Some(&survey), false);
        html
    }

    #[test]
    fn multihop_directions_and_gateway_signal_are_per_link() {
        let mut relay = router(2, &[(1, 1), (3, 2)]);
        relay.neighbor = Some(signal(Some(2)));
        let mut far = router(3, &[]);
        far.children.push(child(0x0c01, false));
        let mesh = Mesh {
            routers: vec![router(1, &[(2, 3)]), relay, far],
            ..Mesh::default()
        };
        let data = Snapshot::default();
        let first = edges(&data, &mesh, 0);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].text(), "3/3 in · 1/3 out");
        assert_eq!(first[0].quality(), Some(1));
        let second = edges(&data, &mesh, 1);
        assert_eq!(second[0].text(), "2/3 in · — out");
        assert!(second[0].neighbor.is_none());
        let html = render(
            &data,
            Survey {
                mesh: Some(mesh),
                ..Survey::default()
            },
        );
        assert_eq!(html.matches("Peer of R").count(), 2);
        assert!(html.contains("Child of R3"));
        assert_eq!(html.matches("-70 dBm").count(), 1);
        assert!(html.contains("class=\"join from-") && html.contains("point child"));
    }

    #[test]
    fn direct_neighbor_is_visible_even_with_no_topology_quality() {
        let mut peer = router(2, &[]);
        peer.neighbor = Some(signal(None));
        let mut mesh = Mesh {
            routers: vec![router(1, &[]), peer],
            ..Mesh::default()
        };
        let data = Snapshot::default();
        let links = edges(&data, &mesh, 0);
        assert_eq!(links[0].quality(), None);
        assert_eq!(links[0].neighbor.unwrap().age_secs, 7);
        mesh.routers[1].neighbor = Some(signal(Some(3)));
        assert_eq!(edges(&data, &mesh, 0)[0].text(), "3/3 in · — out");
        let html = render(
            &data,
            Survey {
                mesh: Some(mesh),
                ..Survey::default()
            },
        );
        assert_eq!(html.matches("class=\"canvas ").count(), 1);
    }

    #[test]
    fn relay_is_drawn_once_with_its_own_children_and_escaped_name() {
        let data = Snapshot {
            cards: vec![Card {
                node: 4,
                name: "Lamp \"A\" & <B>".into(),
                ..Card::default()
            }],
            ..Snapshot::default()
        };
        let mut relay = router(12, &[(1, 1)]);
        relay.node = Some(4);
        relay.children = vec![child(0x3001, false), child(0x3002, false)];
        relay.children[1].lq = None;
        let html = render(
            &data,
            Survey {
                mesh: Some(Mesh {
                    routers: vec![router(1, &[(12, 3)]), relay],
                    ..Mesh::default()
                }),
                ..Survey::default()
            },
        );
        let (map, table) = html.split_once("Radio measurements").unwrap();
        assert_eq!(map.matches("class=\"canvas ").count(), 1);
        assert_eq!(map.matches("/device/4").count(), 1);
        assert!(map.contains("Lamp &quot;A&quot; &amp; &lt;B&gt;"));
        assert!(!html.contains("<B>"));
        assert!(map.contains("3/3 in · 1/3 out"));
        assert!(map.contains("point child other q2"));
        assert!(map.contains("point child other q0"));
        assert_eq!(table.matches("Peer of R1").count(), 1);
        assert_eq!(table.matches("Child of R12").count(), 2);
        assert!(table.contains("/device/4"));
    }

    #[test]
    fn shared_peer_and_dense_branch_keep_every_reported_link_once() {
        let mut relay = router(3, &[]);
        relay.children = (1..=10).map(|n| child(0x0c00 + n, false)).collect();
        let html = render(
            &Snapshot::default(),
            Survey {
                mesh: Some(Mesh {
                    routers: vec![router(1, &[(3, 2)]), router(2, &[(3, 3)]), relay],
                    ..Mesh::default()
                }),
                ..Survey::default()
            },
        );
        assert_eq!(html.matches("point hub").count(), 3);
        assert_eq!(html.matches("class=\"join from-").count(), 2);
        assert_eq!(html.matches("point child").count(), 10);
        assert_eq!(html.matches("Child of R3").count(), 10);
        assert_eq!(html.matches("Peer of R1").count(), 1);
        assert_eq!(html.matches("Peer of R2").count(), 1);
    }

    fn split_map() -> (Snapshot, Survey) {
        let cards = [4, 5, 6, 8].map(|node| Card {
            node,
            name: format!("Device <{node}>"),
            ..Default::default()
        });
        let mut local = router(1, &[(2, 3)]);
        local.children.push(child(0x0401, false));
        local.children[0].node = Some(8);
        let mut plug = router(2, &[(1, 3)]);
        plug.node = Some(4);
        plug.children = vec![child(0x0801, false), child(0x0802, false)];
        plug.children[0].node = Some(6);
        plug.children[1].node = Some(5);
        let survey = Survey {
            mesh: Some(Mesh {
                routers: vec![local, plug],
                ..Default::default()
            }),
            ..Survey::default()
        };
        (
            Snapshot {
                cards: cards.to_vec(),
                ..Default::default()
            },
            survey,
        )
    }

    #[test]
    fn split_parents_share_one_canvas_in_stable_matter_order() {
        let (data, survey) = split_map();
        let html = render(&data, survey);
        let (map, table) = html.split_once("Radio measurements").unwrap();
        assert_eq!(map.matches("class=\"canvas ").count(), 1);
        assert!(map.contains("canvas both peers"));
        assert_eq!(map.matches("point hub").count(), 2);
        assert_eq!(map.matches("point child").count(), 3);
        assert_eq!(map.matches("class=\"spoke\"").count(), 3);
        assert_eq!(map.matches("class=\"join from-0 to-1 q3\"").count(), 1);
        for id in [4, 5, 6, 8] {
            assert_eq!(map.matches(&format!("href=\"/device/{id}\"")).count(), 1);
        }
        let (gateway, plug) = map.split_once("station east").unwrap();
        assert!(gateway.contains("/device/8") && !gateway.contains("/device/5"));
        assert!(plug.find("/device/5").unwrap() < plug.find("/device/6").unwrap());
        assert_eq!(table.matches("Child of R1").count(), 1);
        assert_eq!(table.matches("Child of R2").count(), 2);
        assert_eq!(table.matches("Peer of R1").count(), 1);
    }

    #[test]
    fn cycles_and_an_isolated_router_show_only_reported_links() {
        let (data, mut survey) = split_map();
        let mesh = survey.mesh.as_mut().unwrap();
        mesh.routers.push(router(3, &[(1, 1), (2, 2)]));
        mesh.routers.push(router(4, &[]));
        let css = grid_css(Some(&survey));
        let html = render(&data, survey);
        let (map, table) = html.split_once("Radio measurements").unwrap();
        assert_eq!(map.matches("point hub").count(), 4);
        assert_eq!(map.matches("class=\"join ").count(), 3);
        assert_eq!(map.matches("No links reported").count(), 1);
        assert_eq!(table.matches("Peer of R").count(), 3);
        for (i, j) in [(0, 1), (0, 2), (1, 2)] {
            assert_eq!(map.matches(&format!("join from-{i} to-{j} ")).count(), 1);
            assert!(css.contains(&format!(".from-{i}{{grid-row-start:{}}}", i + 1)));
            assert!(css.contains(&format!(".to-{j}{{grid-row-end:{}}}", j + 1)));
        }
        assert!(!map.contains(" to-3 "));
    }

    #[test]
    fn reparenting_is_reported_only_for_known_devices_and_stable_parent_identities() {
        let (data, mut survey) = split_map();
        survey.previous_parents = survey.parents();
        let mut moved = survey.clone();
        let routers = &mut moved.mesh.as_mut().unwrap().routers;
        let mut door = routers[0].children.remove(0);
        door.rloc16 = 0x0803;
        routers[1].children.push(door);
        let html = render(&data, moved.clone());
        assert_eq!(html.matches("changed parent").count(), 1);
        assert!(html.contains(
            "Device &lt;8&gt; · #8</strong> changed parent from SLZB-07 to Device &lt;4&gt; · #4"
        ));
        assert!(!html.contains("Device <8>"));
        moved.mesh.as_mut().unwrap().routers[1].node = None;
        assert!(!render(&data, moved).contains("changed parent"));
        let routers = &mut survey.mesh.as_mut().unwrap().routers;
        routers[1].id = 12;
        routers[0].links[0].from = 12;
        for c in &mut routers[1].children {
            c.rloc16 += 0x2800;
        }
        assert!(!render(&data, survey).contains("changed parent"));
    }

    #[test]
    fn live_toggle_and_pause_are_local_to_the_requested_map() {
        let (mut data, mut survey) = split_map();
        let page = |mode, data: &Snapshot, survey: &Survey| {
            super::super::render(mode, data, "sample", None, Some(survey))
        };
        let html = page(Page::LiveMesh, &data, &survey);
        assert!(html.contains("Pause live") && html.contains("href=\"/mesh?refresh=paused\""));
        assert!(html.contains("href=\"/mesh\" aria-current=\"page\""));
        assert!(!html.contains("<script") && !html.contains(" style="));
        survey.loading = true;
        assert!(page(Page::LiveMesh, &data, &survey).contains("Reading Thread links"));
        data.refresh_paused = true;
        let paused = page(Page::Mesh, &data, &survey);
        assert!(paused.contains("Start live") && paused.contains("href=\"/mesh?refresh=live\""));
        assert!(paused.contains("Live view paused"));
        assert!(!paused.contains("updates automatically"));
    }

    #[test]
    fn when_gateway_is_a_child_its_rssi_only_applies_to_its_parent() {
        let mut parent = router(2, &[]);
        parent.neighbor = Some(signal(Some(3)));
        parent.children = vec![child(0x0801, true), child(0x0802, false)];
        let mesh = Mesh {
            routers: vec![parent],
            ..Mesh::default()
        };
        let links = edges(&Snapshot::default(), &mesh, 0);
        assert!(links[0].point.local);
        assert_eq!(links[0].point.name, "SLZB-07");
        assert_eq!(links[0].quality(), Some(3));
        assert!(links[1].neighbor.is_none());
        assert_eq!(links[1].quality(), Some(2));
    }

    #[test]
    fn preview_distinguishes_sleeping_devices_from_finished_unmatched_results() {
        let data = Snapshot {
            cards: vec![Card {
                node: 6,
                name: "Reading room".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let html = render(
            &data,
            Survey {
                loading: true,
                mesh: Some(Mesh {
                    routers: vec![router(1, &[])],
                    unmapped: vec![6],
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        assert!(html.contains("Reading Thread links") && html.contains("Matching devices"));
        assert!(html.contains("/device/6") && !html.contains("Location unknown"));
    }

    #[test]
    fn partial_survey_separates_unmapped_devices_and_omits_pending_labels() {
        let data = Snapshot {
            cards: vec![
                Card {
                    node: 7,
                    name: "Unplaced".into(),
                    ..Card::default()
                },
                Card {
                    node: 8,
                    name: "Pending".into(),
                    pending: true,
                    ..Card::default()
                },
            ],
            ..Snapshot::default()
        };
        let mut root = router(1, &[]);
        let mut leaf = child(0x0401, false);
        leaf.node = Some(8);
        root.children.push(leaf);
        let survey = Survey {
            mesh: Some(Mesh {
                routers: vec![root],
                partial: true,
                unmapped: vec![7],
            }),
            captured: Some(UNIX_EPOCH + Duration::from_secs(86_400 + 3_723)),
            failed: true,
            ..Survey::default()
        };
        let html = render(&data, survey);
        assert!(html.contains("Surveyed 01:02:03 UTC"));
        assert!(html.contains("last successful survey"));
        assert!(html.contains("Some Thread diagnostics were unavailable"));
        assert!(html.contains("0 identified"));
        assert!(html.contains("Child 1") && html.contains("Sleepy device"));
        assert!(!html.contains("/device/8"));
        let (map, missing) = html.split_once("Location unknown").unwrap();
        assert!(!map.contains("/device/7"));
        assert!(missing.contains("/device/7"));
    }
}
