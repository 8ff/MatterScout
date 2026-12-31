//! A live map should not address every sleeping sensor on every refresh.
//! Keep a short-lived tag only for an unambiguous, authenticated child
//! identity corroborated by its parent. All measurements come from the new
//! survey. No addresses, signal readings or other diagnostics are cached.
use super::{Radio, Survey};
use std::{
    collections::{BTreeMap, BTreeSet, hash_map::RandomState},
    hash::BuildHasher,
    time::{Duration, Instant},
};

const MAX_AGE: Duration = Duration::from_secs(600);

struct Binding {
    parent: u64,
    locator: u16,
    tag: u64,
    verified: Instant,
}

#[derive(Default)]
pub(super) struct Bindings {
    fabric: u64,
    candidates: BTreeSet<u64>,
    tags: RandomState,
    children: BTreeMap<u64, Binding>,
}

impl Bindings {
    pub fn requests(&mut self, fabric: u64, view: &Survey, now: Instant) -> Vec<(u64, bool)> {
        if self.fabric != fabric || self.candidates != view.candidates {
            self.children.clear();
            self.fabric = fabric;
            self.candidates.clone_from(&view.candidates);
        }
        self.children.retain(|_, b| {
            now.duration_since(b.verified) < MAX_AGE
                && view.mesh.routers.iter().any(|router| {
                    router.node == Some(b.parent)
                        && !router.local
                        && router.children.iter().any(|child| {
                            !child.local && child.node.is_none() && child.rloc16 == b.locator
                        })
                })
        });
        let mut requests = view.diagnostic_requests();
        requests.retain(|(id, router)| *router || !self.children.contains_key(id));
        requests
    }

    pub fn finish(
        &mut self,
        view: &mut Survey,
        mut samples: BTreeMap<u64, Radio>,
        started: Instant,
        now: Instant,
    ) {
        let previous = std::mem::take(&mut self.children);
        for (&node, b) in &previous {
            if now.duration_since(b.verified) < MAX_AGE
                && let Some(address) = parent_address(&samples, b.parent, b.locator)
                && self.tags.hash_one(address) == b.tag
            {
                // Pass only the confirmed address through the usual ambiguity
                // checks. An old locator on its own can never identify a child.
                samples.entry(node).or_insert(Radio {
                    extended: Some(address),
                    ..Default::default()
                });
            }
        }
        view.apply_radios(&samples);
        for router in &view.mesh.routers {
            let Some(parent) = router.node else { continue };
            for child in &router.children {
                let Some(node) = child.node else { continue };
                if view.candidates.contains(&node)
                    && let Some(address) = samples.get(&node).and_then(|r| r.extended)
                    && parent_address(&samples, parent, child.rloc16) == Some(address)
                {
                    // Reconfirmations never renew the child's original TTL.
                    let verified = previous.get(&node).map_or(started, |b| b.verified);
                    self.children.insert(
                        node,
                        Binding {
                            parent,
                            locator: child.rloc16,
                            tag: self.tags.hash_one(address),
                            verified,
                        },
                    );
                }
            }
        }
    }
}

fn parent_address(samples: &BTreeMap<u64, Radio>, parent: u64, locator: u16) -> Option<u64> {
    let report = samples.get(&parent)?;
    if report.rloc.is_some_and(|here| here != locator & !0x03ff) {
        return None;
    }
    report
        .children
        .iter()
        .find(|child| child.rloc == locator)
        .map(|child| child.extended)
}

#[cfg(test)]
mod tests {
    use super::super::{Child, Mesh, Router, mesh_diagnostics::RadioChild};
    use super::*;

    const FULL: [(u64, bool); 2] = [(4, true), (5, false)];
    const PARENT: [(u64, bool); 1] = [(4, true)];
    const POSITION: u16 = 0x0811;

    fn survey() -> Survey {
        let router = Router {
            id: 2,
            node: Some(4),
            children: vec![Child {
                rloc16: POSITION,
                node: None,
                lq: None,
                local: false,
                border: false,
                sleepy: true,
                neighbor: None,
            }],
            ..Default::default()
        };
        Survey {
            candidates: BTreeSet::from([5]),
            mesh: Mesh {
                routers: vec![router],
                unmapped: vec![5],
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn parent(extended: u64, average: i8) -> Radio {
        Radio {
            rloc: Some(0x0800),
            children: vec![RadioChild {
                rloc: POSITION,
                extended,
                age: 4,
                average: Some(average),
                last: None,
                lq: Some(2),
            }],
            ..Default::default()
        }
    }

    fn initial(start: Instant) -> Bindings {
        let mut b = Bindings::default();
        let mut v = survey();
        assert_eq!(b.requests(1, &v, start), FULL);
        let device = Radio {
            extended: Some(42),
            ..Default::default()
        };
        b.finish(
            &mut v,
            [(4, parent(42, -70)), (5, device)].into(),
            start,
            start,
        );
        assert_eq!(v.mesh.routers[0].children[0].node, Some(5));
        assert_eq!(b.children.len(), 1);
        b
    }

    #[test]
    fn fresh_parent_reconfirms_identity_and_signal_without_renewing_child_expiry() {
        let start = Instant::now();
        let mut b = initial(start);
        for minute in 1..10 {
            let now = start + Duration::from_secs(60 * minute);
            let mut v = survey();
            assert_eq!(b.requests(1, &v, now), PARENT);
            b.finish(&mut v, [(4, parent(42, -51))].into(), now, now);
            let child = &v.mesh.routers[0].children[0];
            assert_eq!(child.node, Some(5));
            assert_eq!(child.neighbor.unwrap().avg_rssi, Some(-51));
            assert!(!v.mesh.partial && v.mesh.unmapped.is_empty());
        }
        assert_eq!(b.requests(1, &survey(), start + MAX_AGE), FULL);
    }

    #[test]
    fn mismatched_expired_or_missing_parent_evidence_forces_a_new_child_read() {
        let start = Instant::now();
        for variant in 0..4 {
            let mut b = initial(start);
            let mut v = survey();
            assert_eq!(b.requests(1, &v, start), PARENT);
            let mut report = parent(42, -65);
            let mut now = start;
            match variant {
                0 => report.children[0].extended = 43,
                1 => report.rloc = Some(0x1000),
                2 => report.children.clear(),
                _ => now += MAX_AGE,
            }
            b.finish(&mut v, [(4, report)].into(), start, now);
            assert!(v.mesh.partial && v.mesh.routers[0].children[0].node.is_none());
            assert_eq!(b.requests(1, &survey(), now), FULL);
        }
    }

    #[test]
    fn locator_alone_never_seeds_a_binding() {
        let start = Instant::now();
        let mut b = Bindings::default();
        let mut v = survey();
        assert_eq!(b.requests(1, &v, start), FULL);
        let child = Radio {
            rloc: Some(POSITION),
            ..Default::default()
        };
        b.finish(
            &mut v,
            [(4, parent(42, -55)), (5, child)].into(),
            start,
            start,
        );
        assert_eq!(v.mesh.routers[0].children[0].node, Some(5));
        assert_eq!(b.requests(1, &survey(), start), FULL);
    }

    #[test]
    fn topology_registration_and_fabric_changes_discard_the_binding() {
        let start = Instant::now();
        let mut v = survey();
        assert_eq!(initial(start).requests(2, &v, start), FULL);
        v.mesh.routers[0].children[0].rloc16 += 1;
        assert_eq!(initial(start).requests(1, &v, start), FULL);
        let mut v = survey();
        v.mesh.routers[0].node = Some(9);
        assert_eq!(
            initial(start).requests(1, &v, start),
            [(9, true), (5, false)]
        );
        let mut v = survey();
        v.candidates.insert(6);
        assert_eq!(
            initial(start).requests(1, &v, start),
            [(4, true), (5, false), (6, false)]
        );
    }

    #[test]
    fn conflicting_fresh_claims_still_exclude_a_reconfirmed_identity() {
        let start = Instant::now();
        let mut b = initial(start);
        let mut v = survey();
        // Same candidates as at the preceding survey. Device 6 was unknown.
        b.candidates.insert(6);
        v.candidates.insert(6);
        v.mesh.unmapped.push(6);
        assert_eq!(b.requests(1, &v, start), [(4, true), (6, false)]);
        let other = Radio {
            extended: Some(42),
            ..Default::default()
        };
        b.finish(
            &mut v,
            [(4, parent(42, -62)), (6, other)].into(),
            start,
            start,
        );
        assert_eq!(v.mesh.unmapped, [5, 6]);
        assert!(b.children.is_empty());
    }
}
