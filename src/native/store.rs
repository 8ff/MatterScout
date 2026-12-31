//! The private fabric and its durable inventory. Reserve the assigned node
//! before joining Thread. Only a completed, interviewed node can be operated.
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{ErrorKind, Write},
    num::NonZeroU8,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context, Result, ensure};
use rs_matter::crypto::Crypto;
use serde::{Deserialize, Serialize};

use super::{
    commission::{RECOVERY_DELAY, Reservation},
    identity::{self, Identity},
    readings,
};

const MAX_NODE_BYTES: u64 = 65536;

// Derived evidence from Descriptor.DeviceTypeList, never a subscription or
// a read path. Record negative results too, so they override legacy hints.
const CONTACT: &str = "29/0/contact";
const OTHER: &str = "29/0/other";

pub(super) fn boolean_descriptor(ep: u16, contact: bool) -> String {
    format!("{ep}/{}", if contact { CONTACT } else { OTHER })
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Node {
    pub id: u64,
    pub vendor: u16,
    pub product: u16,
    pub name: String,
    pub paths: Vec<String>,
    pub device_index: Option<NonZeroU8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_index: Option<NonZeroU8>,
}

impl Node {
    pub fn accepts(&self, candidate: &Self) -> bool {
        (self.id, self.vendor, self.product) == (candidate.id, candidate.vendor, candidate.product)
            && candidate.active()
            && self
                .device_index
                .or(self.pending_index)
                .is_none_or(|index| Some(index) == candidate.device_index)
    }

    pub fn has(&self, ep: u16, suffix: &str) -> bool {
        self.active()
            && (1..u16::MAX).contains(&ep)
            && self.paths.contains(&format!("{ep}/{suffix}"))
    }

    /// A Boolean State server can also describe a leak or freeze sensor.
    /// Inventories predating DeviceTypeList recognized just one contact,
    /// [MYGGBETT](https://csa-iot.org/csa_product/myggbett-door-window-sensor/).
    pub fn is_contact(&self, ep: u16) -> bool {
        super::production_vendor(self.vendor)
            && self.has(ep, "69/0")
            && !self.has(ep, OTHER)
            && (self.has(ep, CONTACT) || (self.vendor, self.product, ep) == (0x117c, 0x8007, 1))
    }

    pub fn active(&self) -> bool {
        self.device_index.is_some() && self.pending_index.is_none()
    }

    fn valid_paths(&self) -> bool {
        let mut booleans = BTreeSet::new();
        let mut described = BTreeSet::new();
        for path in &self.paths {
            let Some((raw, suffix)) = path.split_once('/') else {
                return false;
            };
            if readings::supported(path) {
                if suffix == "69/0" && raw != "0" {
                    booleans.insert(raw);
                }
                continue;
            }
            let Ok(ep) = raw.parse::<u16>() else {
                return false;
            };
            if !(1..u16::MAX).contains(&ep) {
                return false;
            }
            match suffix {
                "59/65532" => (),
                CONTACT | OTHER if raw == ep.to_string() && described.insert(raw) => (),
                _ => return false,
            }
        }
        // Older inventories have no markers. An interview that does
        // report types must cover each non-root Boolean endpoint once.
        described.is_empty() || (self.active() && described == booleans)
    }

    fn validate(&self, id: u64) -> Result<()> {
        ensure!(
            self.id == id
                && (identity::ADMIN + 1..=0xffff_ffef_ffff_ffff).contains(&id)
                && super::production_vendor(self.vendor)
                && !(self.device_index.is_some() && self.pending_index.is_some())
                && self
                    .device_index
                    .or(self.pending_index)
                    .is_none_or(|idx| idx.get() < u8::MAX)
                && self.name.chars().count() <= 80
                && self.valid_paths()
                && !self.name.chars().any(char::is_control),
            "Invalid native node record"
        );
        Ok(())
    }
}

/// Normal records, including existing pending reservations, keep their
/// original format. The wrapper is published only between a successful
/// CommissioningComplete response and a successful endpoint interview.
#[derive(Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Record {
    Confirmed { awaiting_interview: Node },
    Plain(Node),
}

impl Record {
    fn node(&self) -> &Node {
        match self {
            Self::Confirmed { awaiting_interview } => awaiting_interview,
            Self::Plain(node) => node,
        }
    }

    fn validate(&self, id: u64) -> Result<()> {
        self.node().validate(id)?;
        if let Self::Confirmed { awaiting_interview } = self {
            ensure!(
                awaiting_interview.pending_index.is_some() && awaiting_interview.paths.is_empty(),
                "Invalid confirmed reservation"
            );
        }
        Ok(())
    }
}

/// Only a permitted refresh can publish the results of a matching interview.
pub(super) struct Refresh<'a> {
    store: &'a Store,
    previous: Node,
    pub needs_fresh_case: bool,
}

impl Refresh<'_> {
    /// Reject a partial re-interview that would break an active rule on the
    /// next boot. New enrollments cannot be referenced by a rule yet.
    pub fn finish_live(self, fresh: &Node) -> Result<()> {
        // A newly learned non-contact type can revoke a legacy contact even
        // when the underlying Boolean State path is still present.
        if !self.previous.active()
            || self.previous.paths.iter().all(|p| {
                fresh.paths.contains(p)
                    && p.strip_suffix("/69/0")
                        .and_then(|raw| raw.parse::<u16>().ok())
                        .is_none_or(|ep| !self.previous.is_contact(ep) || fresh.is_contact(ep))
            })
        {
            return self.finish(fresh);
        }
        let state = self.store.dir.parent().context("Missing state directory")?;
        let lock = File::open(state)?;
        lock.try_lock()
            .context("A rule is changing. Retry device discovery.")?;
        for rule in crate::rules::load(state)? {
            for (path, requirement, role) in bindings(rule) {
                ensure!(
                    path.node != fresh.id || requirement.matches(fresh, path.endpoint),
                    "Discovery lost a {role} endpoint used by an active rule. The saved device was left unchanged."
                );
            }
        }
        self.finish(fresh)
    }

    pub fn finish(self, fresh: &Node) -> Result<()> {
        ensure!(
            self.previous.accepts(fresh),
            "Unexpected product or fabric. The saved inventory was left unchanged"
        );
        self.store.publish(Record::Plain(fresh.clone()))
    }
}

pub(super) struct Store {
    dir: PathBuf,
    lock: File,
    pub identity: Identity,
    #[cfg(test)]
    fixture: Option<Node>,
}

impl Store {
    /// The loopback device is interviewed on its actual CASE session. Keep
    /// its SDK test identity out of the production inventory file format.
    #[cfg(test)]
    pub(super) fn fixture(dir: &Path, crypto: &impl Crypto, node: Node) -> Result<Self> {
        use rs_matter::dm::devices::test::{TEST_PID, TEST_VID};
        ensure!(
            node.active()
                && (node.id, node.vendor, node.product)
                    == (super::controller::DEVICE, TEST_VID, TEST_PID),
            "Expected the interviewed loopback device"
        );
        let lock = File::open(dir)?;
        lock.try_lock()?;
        Ok(Self {
            dir: dir.to_owned(),
            lock,
            identity: Identity::load(dir, crypto)?,
            fixture: Some(node),
        })
    }

    pub fn open(crypto: &impl Crypto, initialize: bool) -> Result<Self> {
        let state = Path::new("state");
        let root = state
            .symlink_metadata()
            .context("Run from your gateway workspace")?;
        ensure!(
            root.is_dir() && root.mode() & 0o077 == 0,
            "Expected a private state directory"
        );
        let dir = state.join("native");
        let fresh = if initialize {
            match fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => {
                    File::open(state)?.sync_all()?;
                    true
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => false,
                Err(e) => return Err(e.into()),
            }
        } else {
            false
        };
        let meta = dir
            .symlink_metadata()
            .context("No controller directory. Check the installation and saved data.")?;
        ensure!(
            meta.is_dir() && meta.mode() & 0o077 == 0 && meta.uid() == root.uid(),
            "Expected a private native controller directory"
        );
        let lock = File::open(&dir)?;
        lock.try_lock()
            .context("Another native controller process is running")?;
        let identity = if fresh || (initialize && fs::read_dir(&dir)?.next().is_none()) {
            Identity::create(&dir, crypto)?
        } else {
            ensure!(
                dir.join(identity::FILE_NAME).try_exists()?,
                "Native identity is missing. Restore it from backup before continuing."
            );
            Identity::load(&dir, crypto)?
        };
        Ok(Self {
            dir,
            lock,
            identity,
            #[cfg(test)]
            fixture: None,
        })
    }

    pub fn directory(&self) -> &Path {
        &self.dir
    }
    fn path(&self, id: u64) -> PathBuf {
        self.dir.join(format!("node-{id}.json"))
    }

    pub fn next_id(&self) -> Result<u64> {
        let last = self
            .nodes()?
            .last()
            .map(|node| node.id)
            .unwrap_or(identity::ADMIN);
        ensure!(last < 0xffff_ffef_ffff_ffff, "No operational node ID left");
        Ok(last + 1)
    }

    pub fn node(&self, id: u64) -> Result<Option<Node>> {
        #[cfg(test)]
        if let Some(node) = &self.fixture {
            return Ok((node.id == id).then(|| node.clone()));
        }
        Self::entry(&self.dir, id)
    }
    pub(super) fn paired(id: u64) -> Result<bool> {
        Ok(Self::entry(Path::new("state/native"), id)?.is_some_and(|n| n.active()))
    }

    fn entry(dir: &Path, id: u64) -> Result<Option<Node>> {
        Ok(Self::record(dir, id)?.map(|(record, _)| record.node().clone()))
    }

    fn record(dir: &Path, id: u64) -> Result<Option<(Record, SystemTime)>> {
        let path = dir.join(format!("node-{id}.json"));
        let meta = match path.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        ensure!(
            meta.is_file() && meta.len() <= MAX_NODE_BYTES && meta.mode() & 0o077 == 0,
            "Invalid private native node file"
        );
        let record: Record = serde_json::from_slice(&fs::read(path)?)?;
        record.validate(id)?;
        Ok(Some((record, meta.modified()?)))
    }

    pub fn reserve(&self, device: Reservation) -> Result<()> {
        ensure!(
            self.node(device.node)?.is_none(),
            "Node ID already reserved"
        );
        self.publish(Record::Plain(Node {
            id: device.node,
            vendor: device.vendor,
            product: device.product,
            name: "Matter device awaiting commissioning".into(),
            paths: Vec::new(),
            device_index: None,
            pending_index: Some(device.device_index),
        }))
    }

    pub fn commit(&self, device: Reservation) -> Result<()> {
        let mut pending = self.node(device.node)?.context("Missing reservation")?;
        ensure!(
            (pending.vendor, pending.product, pending.pending_index)
                == (device.vendor, device.product, Some(device.device_index)),
            "Unexpected device reservation"
        );
        pending.name = "Matter device awaiting interview".into();
        self.publish(Record::Confirmed {
            awaiting_interview: pending,
        })
    }

    pub fn begin_refresh(&self, id: u64) -> Result<Refresh<'_>> {
        let (record, modified) = Self::record(&self.dir, id)?.context("Unknown node")?;
        let needs_fresh_case = matches!(&record, Record::Plain(n) if !n.active());
        if needs_fresh_case {
            // A failed or interrupted pair may have reached Thread but never
            // committed. Even a full CASE interview can work until rollback.
            let age = modified
                .elapsed()
                .context("Reservation time is in the future. Check the gateway clock")?;
            ensure!(
                age >= RECOVERY_DELAY,
                "Node {id} pairing is unconfirmed. Wait {} seconds before retrying {} refresh {id}",
                RECOVERY_DELAY.as_secs() - age.as_secs(),
                crate::container::command()
            );
        }
        Ok(Refresh {
            store: self,
            previous: record.node().clone(),
            needs_fresh_case,
        })
    }

    fn publish(&self, record: Record) -> Result<()> {
        let id = record.node().id;
        record.validate(id)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir)?;
        serde_json::to_writer_pretty(&mut tmp, &record)?;
        tmp.write_all(b"\n")?;
        ensure!(
            tmp.as_file().metadata()?.len() <= MAX_NODE_BYTES,
            "Native node inventory is too large"
        );
        tmp.as_file().sync_all()?;
        tmp.persist(self.path(id))?;
        self.lock.sync_all()?;
        Ok(())
    }

    pub fn nodes(&self) -> Result<Vec<Node>> {
        #[cfg(test)]
        if let Some(node) = &self.fixture {
            return Ok(vec![node.clone()]);
        }
        Self::inventory(&self.dir)
    }

    // Read public device capabilities without loading the fabric identity
    // or taking the controller lock. Also used by the offline rules list.
    pub(super) fn inventory(dir: &Path) -> Result<Vec<Node>> {
        let mut nodes = Vec::new();
        for file in fs::read_dir(dir)? {
            let name = file?.file_name();
            if let Some(id) = name
                .to_str()
                .and_then(|s| s.strip_prefix("node-"))
                .and_then(|s| s.strip_suffix(".json"))
            {
                nodes.push(Self::entry(dir, id.parse()?)?.context("Native node record vanished")?);
            }
        }
        nodes.sort_by_key(|node| node.id);
        Ok(nodes)
    }
}

enum Requirement {
    Attribute(&'static str),
    Contact,
}

impl Requirement {
    fn matches(&self, node: &Node, endpoint: u16) -> bool {
        match self {
            Self::Attribute(suffix) => node.has(endpoint, suffix),
            Self::Contact => node.is_contact(endpoint),
        }
    }
}

fn bindings(
    rule: crate::rules::Rule,
) -> impl Iterator<Item = (crate::rules::Target, Requirement, &'static str)> {
    use crate::rules::{Rule, Trigger};
    use Requirement::{Attribute, Contact};
    let trigger = rule.trigger();
    let (requirement, role) = match trigger {
        Trigger::Button { .. } => (Attribute("59/65532"), "button"),
        Trigger::Motion { .. } => (Attribute("1030/0"), "motion"),
        Trigger::Power { .. } => (Attribute("6/0"), "power"),
        Trigger::Boolean { .. } if matches!(rule, Rule::Contact { .. }) => {
            (Contact, "contact sensor")
        }
        Trigger::Boolean { .. } => (Attribute("69/0"), "Boolean State"),
    };
    std::iter::once((trigger.source(), requirement, role)).chain(
        rule.target()
            .map(|target| (target, Attribute("6/0"), "power")),
    )
}

/// The service publishes each device file with an atomic rename. Binding
/// edits read just those files while the service holds the identity lock.
pub(crate) fn validate_bindings(changes: &[crate::rules::Rule]) -> Result<()> {
    validate_bindings_at(Path::new("state/native"), changes)
}

pub(super) fn validate_bindings_at(dir: &Path, changes: &[crate::rules::Rule]) -> Result<()> {
    for &rule in changes {
        for (path, requirement, role) in bindings(rule) {
            ensure!(
                Store::entry(dir, path.node)?
                    .is_some_and(|node| requirement.matches(&node, path.endpoint)),
                "{path} has no confirmed {role} capability. Check the latest device list and endpoint."
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rs_matter::crypto::{TEST_DAC_PRIVKEY, default_crypto};
    use std::time::Duration;

    fn open_temp(dir: &Path) -> Result<Store> {
        let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), TEST_DAC_PRIVKEY);
        let lock = File::open(dir)?;
        lock.try_lock()?;
        let identity = if dir.join(identity::FILE_NAME).exists() {
            Identity::load(dir, &crypto)?
        } else {
            Identity::create(dir, &crypto)?
        };
        Ok(Store {
            dir: dir.to_owned(),
            lock,
            identity,
            fixture: None,
        })
    }

    fn sample() -> (Reservation, Node) {
        let device = Reservation {
            node: 4,
            vendor: 0x117c,
            product: 12,
            device_index: NonZeroU8::new(2).unwrap(),
        };
        let interview = Node {
            id: device.node,
            vendor: device.vendor,
            product: device.product,
            name: "Plug".into(),
            paths: vec!["1/6/0".into()],
            device_index: Some(device.device_index),
            pending_index: None,
        };
        (device, interview)
    }

    #[test]
    fn confirmed_reservation_survives_restart_and_requires_matching_interview() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = open_temp(dir.path())?;
        let (device, fresh) = sample();
        store.reserve(device)?;
        assert!(store.reserve(device).is_err());
        assert_eq!(store.next_id()?, device.node + 1);
        let other = Reservation {
            product: 99,
            ..device
        };
        assert!(store.commit(other).is_err());
        assert!(store.begin_refresh(device.node).is_err());
        store.commit(device)?;
        drop(store);

        let store = open_temp(dir.path())?;
        assert!(!store.node(device.node)?.unwrap().active());
        let refresh = store.begin_refresh(device.node)?;
        assert!(!refresh.needs_fresh_case);
        let mismatch = Node {
            device_index: NonZeroU8::new(3),
            ..fresh.clone()
        };
        assert!(refresh.finish(&mismatch).is_err());
        assert!(!store.node(device.node)?.unwrap().active());
        store.begin_refresh(device.node)?.finish(&fresh)?;
        let raw: Node = serde_json::from_slice(&fs::read(store.path(device.node))?)?;
        assert!(raw.has(1, "6/0"));
        assert!(!store.begin_refresh(device.node)?.needs_fresh_case);
        assert!(store.commit(device).is_err());
        Ok(())
    }

    #[test]
    fn unconfirmed_and_legacy_pending_wait_for_both_fail_safes_and_require_new_case() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let store = open_temp(dir.path())?;
        let (device, fresh) = sample();
        store.reserve(device)?;
        let path = store.path(device.node);
        for legacy in [false, true] {
            if legacy {
                let mut old = store.node(device.node)?.unwrap();
                old.pending_index = None;
                fs::write(&path, serde_json::to_vec(&old)?)?;
            }
            let file = File::open(&path)?;
            assert!(store.begin_refresh(device.node).is_err());
            file.set_modified(SystemTime::now() + RECOVERY_DELAY)?;
            assert!(store.begin_refresh(device.node).is_err());
            file.set_modified(SystemTime::now() - RECOVERY_DELAY / 2)?;
            assert!(store.begin_refresh(device.node).is_err());
            file.set_modified(SystemTime::now() - RECOVERY_DELAY - Duration::from_secs(1))?;
            let refresh = store.begin_refresh(device.node)?;
            assert!(refresh.needs_fresh_case);
            let wrong = Node {
                product: 99,
                ..fresh.clone()
            };
            assert!(refresh.finish(&wrong).is_err());
            assert!(!store.node(device.node)?.unwrap().active());
        }
        store.begin_refresh(device.node)?.finish(&fresh)?;
        assert!(store.node(device.node)?.unwrap().has(1, "6/0"));
        Ok(())
    }

    #[test]
    fn invalid_interview_cannot_replace_the_last_readable_inventory() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = open_temp(dir.path())?;
        let (device, fresh) = sample();
        store.publish(Record::Plain(fresh.clone()))?;
        for paths in [vec!["0/59/65532".into()], vec!["1/6/0".into(); 6000]] {
            let invalid = Node {
                paths,
                ..fresh.clone()
            };
            assert!(store.begin_refresh(device.node)?.finish(&invalid).is_err());
            assert!(store.nodes()?[0].has(1, "6/0"));
        }
        Ok(())
    }

    #[test]
    fn incomplete_refresh_cannot_disable_a_saved_rule() -> Result<()> {
        use crate::rules::{self, ButtonRule, Rule, Target};
        let root = tempfile::tempdir()?;
        let dir = root.path().join("native");
        fs::create_dir(&dir)?;
        let store = open_temp(&dir)?;
        let (device, fresh) = sample();
        store.publish(Record::Plain(fresh.clone()))?;
        let dropped = Node {
            paths: vec!["2/6/0".into()],
            ..fresh
        };
        let rule = Rule::Button(ButtonRule {
            node: 3,
            button: 2,
            presses: 1,
            on: true,
            target: Target {
                node: 4,
                endpoint: 1,
            },
        });
        rules::edit_at(root.path(), None, Some(rule))?;
        assert!(
            store
                .begin_refresh(device.node)?
                .finish_live(&dropped)
                .is_err()
        );
        assert!(store.nodes()?[0].has(1, "6/0"));
        rules::edit_at(root.path(), Some(rule), None)?;
        store.begin_refresh(device.node)?.finish_live(&dropped)?;
        assert!(store.nodes()?[0].has(2, "6/0"));
        Ok(())
    }

    #[test]
    fn new_inventory_allows_production_vendors_and_keeps_identity_on_refresh() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = open_temp(dir.path())?;
        let (mut device, mut fresh) = sample();
        for vendor in [0, 0xfff1, 0xfff4, u16::MAX] {
            device.vendor = vendor;
            assert!(store.reserve(device).is_err());
            assert!(store.node(device.node)?.is_none());
        }
        device.vendor = 0x1234;
        store.reserve(device)?;
        store.commit(device)?;
        assert!(store.begin_refresh(device.node)?.finish(&fresh).is_err());
        fresh.vendor = device.vendor;
        store.begin_refresh(device.node)?.finish(&fresh)?;
        assert_eq!(store.node(device.node)?.unwrap().vendor, 0x1234);
        Ok(())
    }

    #[test]
    fn descriptor_evidence_is_bound_to_an_active_boolean_endpoint() -> Result<()> {
        let (_, mut node) = sample();
        node.vendor = 0x1234;
        node.paths = vec!["2/69/0".into(), "3/69/0".into()];
        node.validate(node.id)?;
        assert!(!node.is_contact(2));
        node.paths.push(boolean_descriptor(2, true));
        assert!(node.validate(node.id).is_err());
        node.paths.push(boolean_descriptor(3, false));
        let saved: Node = serde_json::from_slice(&serde_json::to_vec(&node)?)?;
        saved.validate(node.id)?;
        assert!(saved.is_contact(2));
        assert!(!saved.is_contact(3));
        for marker in [
            "0/29/0/contact",
            "1/29/0/contact",
            "02/29/0/contact",
            "2/29/0/contact",
            "3/29/0/contact",
            "3/29/0/unrecognized",
            "65535/29/0/contact",
        ] {
            let mut invalid = saved.clone();
            invalid.paths.push(marker.into());
            assert!(invalid.validate(node.id).is_err(), "{marker}");
        }
        let pending = Node {
            device_index: None,
            ..saved
        };
        assert!(pending.validate(node.id).is_err());
        assert!(!pending.is_contact(2));
        Ok(())
    }

    #[test]
    fn contact_power_requires_a_known_contact_and_a_confirmed_output() -> Result<()> {
        use crate::rules::{self, Rule, Target};
        let root = tempfile::tempdir()?;
        let dir = root.path().join("native");
        fs::create_dir(&dir)?;
        let store = open_temp(&dir)?;
        let (_, plug) = sample();
        let mut sensor = Node {
            id: 8,
            name: "MYGGBETT door/window sensor".into(),
            paths: vec!["1/69/0".into(), "2/69/0".into()],
            ..plug.clone()
        };
        let target = Target {
            node: plug.id,
            endpoint: 1,
        };
        let binding = |endpoint| Rule::Contact {
            sensor: Target { node: 8, endpoint },
            closed: false,
            target,
            on: true,
        };
        let rule = binding(1);
        let alert = Rule::Notify {
            trigger: rule.trigger(),
        };
        let check = |rule| validate_bindings_at(&dir, &[rule]);
        store.publish(Record::Plain(plug))?;
        store.publish(Record::Plain(sensor.clone()))?;
        // A matching product name and Boolean State can also describe
        // unrelated sensors. Existing Boolean notifications still work.
        assert!(check(rule).is_err());
        check(alert)?;
        sensor.name = "Entrance".into();
        sensor.product = 0x8007;
        sensor.vendor = 0x1234;
        assert!(!sensor.is_contact(1));
        let mut discovered = sensor.clone();
        discovered
            .paths
            .extend([boolean_descriptor(1, false), boolean_descriptor(2, true)]);
        store.publish(Record::Plain(discovered))?;
        assert!(check(rule).is_err());
        check(alert)?;
        check(binding(2))?;
        sensor.vendor = 0x117c;
        store.publish(Record::Plain(sensor.clone()))?;
        check(rule)?;
        assert!(check(binding(2)).is_err());
        let pending = Node {
            device_index: None,
            ..sensor.clone()
        };
        store.publish(Record::Plain(pending))?;
        assert!(check(rule).is_err());
        store.publish(Record::Plain(sensor.clone()))?;
        rules::edit_at(root.path(), None, Some(rule))?;
        let mut reclassified = sensor.clone();
        reclassified.paths.push(boolean_descriptor(1, false));
        reclassified.paths.push(boolean_descriptor(2, false));
        reclassified.validate(8)?;
        assert!(!reclassified.is_contact(1));
        // Keeping all existing paths and adding negative evidence must
        // still check active rules, including the legacy model fallback.
        assert!(store.begin_refresh(8)?.finish_live(&reclassified).is_err());
        check(rule)?;
        let dropped = Node {
            paths: vec!["2/69/0".into()],
            ..sensor
        };
        assert!(store.begin_refresh(8)?.finish_live(&dropped).is_err());
        check(rule)?;
        fs::remove_file(store.path(target.node))?;
        assert!(check(rule).is_err());
        check(alert)?;
        Ok(())
    }

    #[test]
    fn pending_nodes_never_enable_control() {
        let (_, mut n) = sample();
        n.device_index = None;
        assert!(!n.has(1, "6/0"));
        n.device_index = NonZeroU8::new(2);
        assert!(n.has(1, "6/0"));
        assert!(!n.has(2, "6/0"));
        assert!(!n.has(1, "1030/0"));
        let mut pending = n.clone();
        pending.pending_index = pending.device_index.take();
        assert!(!pending.has(1, "6/0"));
        assert!(pending.accepts(&n));
        pending.pending_index = NonZeroU8::new(3);
        assert!(!pending.accepts(&n));
        assert!(!n.accepts(&pending));
    }
}
