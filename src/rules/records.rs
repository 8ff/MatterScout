//! One durable store for CLI, dashboard and MCP changes. Only enabled
//! records are projected into the executable rule list.
use std::{
    collections::HashSet,
    fs::{self, File, Permissions},
    io::{ErrorKind, Write},
    num::NonZeroU64,
    os::unix::fs::PermissionsExt,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use super::{
    Notification, Rule, Spec, plain_text,
    spec::{object, present},
    validate,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Mcp,
    Dashboard,
    Cli,
    Legacy,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Key {
    pub id: String,
    pub version: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Stored", into = "Stored")]
pub struct Record {
    pub id: String,
    pub version: String,
    pub name: String,
    pub enabled: bool,
    pub origin: Origin,
    pub rule: Rule,
    pub notification: Option<Notification>,
    // Keep the original storage key. Immediate power commands (buttons and
    // contacts) retain their revision across name or notification edits.
    pub(crate) button_revision: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    id: String,
    version: String,
    enabled: bool,
    origin: Origin,
    #[serde(deserialize_with = "object")]
    rule: Spec,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    countdown_revision: Option<NonZeroU64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    button_revision: Option<String>,
}

impl From<Record> for Stored {
    fn from(record: Record) -> Self {
        let rule = Spec::from_record(&record);
        let countdown_revision = match record.rule {
            Rule::Motion { revision, .. } => NonZeroU64::new(revision),
            Rule::Button(_) | Rule::Contact { .. } | Rule::Notify { .. } => None,
        };
        Self {
            id: record.id,
            version: record.version,
            button_revision: record.button_revision,
            enabled: record.enabled,
            origin: record.origin,
            rule,
            countdown_revision,
        }
    }
}

impl TryFrom<Stored> for Record {
    type Error = anyhow::Error;
    fn try_from(stored: Stored) -> Result<Self> {
        let (name, mut rule, notification) = stored.rule.into_rule(true)?;
        if let Some(saved) = stored.countdown_revision {
            let Rule::Motion {
                ref mut revision, ..
            } = rule
            else {
                anyhow::bail!("Only a motion power link can have a countdown");
            };
            *revision = saved.get();
        }
        Ok(Self {
            id: stored.id,
            version: stored.version,
            button_revision: stored.button_revision,
            enabled: stored.enabled,
            origin: stored.origin,
            name,
            rule,
            notification,
        })
    }
}

impl Record {
    /// A rule edit needs its current version. A queued relay action is still
    /// valid if only the name or notification changed during the wait.
    pub(crate) fn power_key(&self) -> Key {
        Key {
            id: self.id.clone(),
            version: self
                .button_revision
                .as_ref()
                .unwrap_or(&self.version)
                .clone(),
        }
    }
    pub fn key(&self) -> Key {
        Key {
            id: self.id.clone(),
            version: self.version.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Create {
        name: String,
        rule: Rule,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        notification: Option<Notification>,
    },
    Update {
        key: Key,
        name: String,
        rule: Rule,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        notification: Option<Notification>,
    },
    SetEnabled {
        key: Key,
        enabled: bool,
    },
    Delete {
        key: Key,
    },
}

const FILE: &str = "rules.json";
const SCHEMA: u8 = 1;
const ALLOCATED: u64 = 1 << 63;
const PREVIEW: &str = "0000000000000000";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Store {
    schema: u8,
    // Retained even after removing the final rule. Legacy keys use the
    // lower half of the ID space, new keys use a monotonic sequence above it.
    generation: u64,
    records: Vec<Record>,
}

fn name(value: &str) -> Result<&str> {
    ensure!(
        plain_text(value),
        "Rule name contains control or directional characters"
    );
    let trimmed = value.trim();
    ensure!(
        trimmed.chars().count() <= 80,
        "Rule name exceeds 80 characters"
    );
    Ok(trimmed)
}

// Deterministic FNV-1a over the canonical legacy payload, independent of
// whitespace and list order. IDs identify bindings, versions include values.
fn legacy_tag(domain: u8, rule: Rule) -> Result<String> {
    let bytes = serde_json::to_vec(&rule)?;
    let hash = std::iter::once(domain)
        .chain(bytes)
        .fold(0xcbf29ce484222325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        });
    Ok(format!("{:016x}", (hash & !ALLOCATED).max(1)))
}

pub(crate) fn legacy_record(rule: Rule) -> Result<Record> {
    let mut binding = rule;
    match &mut binding {
        Rule::Notify { .. } => anyhow::bail!("Legacy rules do not include notification channels"),
        Rule::Contact { .. } => anyhow::bail!("Legacy rules do not include contact actions"),
        Rule::Button(button) => button.on = false,
        Rule::Motion {
            off_delay_secs,
            revision,
            ..
        } => {
            *off_delay_secs = 0;
            *revision = 0;
        }
    }
    Ok(Record {
        id: legacy_tag(b'i', binding)?,
        button_revision: None,
        version: legacy_tag(b'v', rule)?,
        name: String::new(),
        origin: Origin::Legacy,
        enabled: true,
        rule,
        notification: None,
    })
}

fn tag(value: &str) -> Result<u64> {
    ensure!(
        value.len() == 16
            && value != PREVIEW
            && value
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "Invalid saved rule ID or version"
    );
    Ok(u64::from_str_radix(value, 16)?)
}

impl Store {
    fn read(dir: &Path) -> Result<Self> {
        let path = dir.join(FILE);
        match path.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(Self {
                    schema: SCHEMA,
                    generation: 0,
                    records: Vec::new(),
                });
            }
            meta => ensure!(meta?.is_file(), "Expected rules.json to be a regular file"),
        }
        let data = fs::read(&path)?;
        let store = if data.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'[') {
            let legacy: Vec<Rule> =
                serde_json::from_slice(&data).context("Invalid legacy rules")?;
            Self {
                schema: SCHEMA,
                generation: 0,
                records: legacy
                    .into_iter()
                    .map(legacy_record)
                    .collect::<Result<_>>()?,
            }
        } else {
            serde_json::from_slice(&data).context("Invalid rule store")?
        };
        store.validate()?;
        Ok(store)
    }

    fn validate(&self) -> Result<()> {
        ensure!(self.schema == SCHEMA, "Unsupported rule store format");
        ensure!(self.generation < ALLOCATED, "Invalid rule store generation");
        let mut ids = HashSet::new();
        let mut versions = HashSet::new();
        let mut deliveries = HashSet::new();
        for entry in &self.records {
            let id = tag(&entry.id)?;
            let version = tag(&entry.version)?;
            ensure!(
                ((id < ALLOCATED && entry.origin == Origin::Legacy)
                    || (id > ALLOCATED && id < version))
                    && version != ALLOCATED
                    && version <= (ALLOCATED | self.generation)
                    && ids.insert(id)
                    && (version < ALLOCATED || versions.insert(version)),
                "Duplicate or invalid rule identifier"
            );
            if let Some(saved) = &entry.button_revision {
                let prior = tag(saved)?;
                ensure!(
                    entry.enabled
                        && matches!(entry.rule, Rule::Button(_) | Rule::Contact { .. })
                        && prior < version
                        && (entry.origin == Origin::Legacy || prior > id),
                    "Invalid immediate power revision"
                );
            }
            ensure!(name(&entry.name)? == entry.name, "Invalid saved rule name");
            if let Some(n) = &entry.notification {
                n.validate()?;
                let trigger = entry.rule.trigger();
                for &channel in &n.notify {
                    ensure!(
                        deliveries.insert((trigger, channel)),
                        "Duplicate notification for {trigger}. This channel is already assigned to that trigger. Check paused rules too."
                    );
                }
            } else {
                ensure!(
                    !matches!(entry.rule, Rule::Notify { .. }),
                    "Choose a notification channel."
                );
            }
        }
        // Paused rules reserve their bindings too. Resuming must never cause
        // competing actions on the same trigger and endpoint.
        validate(&self.records.iter().map(|r| r.rule).collect::<Vec<_>>())
    }

    fn allocate(&mut self) -> Result<String> {
        ensure!(
            self.generation < ALLOCATED - 1,
            "Rule version space exhausted"
        );
        self.generation += 1;
        Ok(format!("{:016x}", ALLOCATED | self.generation))
    }

    fn find(&self, key: &Key) -> Result<usize> {
        self.records
            .iter()
            .position(|r| r.id == key.id && r.version == key.version)
            .context("This rule changed or was removed. Refresh and try again.")
    }

    fn apply(&mut self, change: Change, origin: Origin) -> Result<Record> {
        let (index, mut next) = match change {
            Change::Create {
                name: title,
                rule,
                notification,
            } => (
                None,
                Record {
                    id: self.allocate()?,
                    button_revision: None,
                    version: String::new(),
                    name: name(&title)?.into(),
                    enabled: true,
                    origin,
                    rule,
                    notification,
                },
            ),
            Change::Update {
                key,
                name: title,
                rule,
                notification,
            } => {
                let i = self.find(&key)?;
                (
                    Some(i),
                    Record {
                        name: name(&title)?.into(),
                        rule,
                        notification,
                        ..self.records[i].clone()
                    },
                )
            }
            Change::SetEnabled { key, enabled } => {
                let i = self.find(&key)?;
                (
                    Some(i),
                    Record {
                        enabled,
                        ..self.records[i].clone()
                    },
                )
            }
            Change::Delete { key } => {
                let i = self.find(&key)?;
                self.allocate()?;
                return Ok(self.records.remove(i));
            }
        };
        if let Some(n) = &mut next.notification {
            n.validate()?;
            n.message = n.message.trim().into();
        }
        // A request never supplies the authoritative countdown revision. Keep
        // it only when the old motion and its enabled state are unchanged.
        if let Rule::Motion {
            sensor,
            target,
            off_delay_secs,
            revision,
        } = &mut next.rule
        {
            // The old CLI allowed a longer duration. Preserve that setting
            // through metadata changes and pause/resume, never assign it to
            // a different link or extend it further.
            ensure!(*off_delay_secs <= super::MAX_DELAY || index.is_some_and(|i|
                matches!(self.records[i].rule, Rule::Motion {sensor:s,target:t,off_delay_secs:d,..}
                    if s == *sensor && t == *target && d == *off_delay_secs)),
                "Choose a clear delay from 0 to {} seconds.",super::MAX_DELAY);
            *revision = match index.map(|i| &self.records[i]) {
                Some(Record {
                    enabled,
                    rule:
                        Rule::Motion {
                            sensor: s,
                            target: t,
                            off_delay_secs: delay,
                            revision: prior,
                        },
                    ..
                }) if *enabled == next.enabled
                    && s == sensor
                    && t == target
                    && delay == off_delay_secs =>
                {
                    *prior
                }
                _ => rand::random::<NonZeroU64>().get(),
            };
        }
        if index.is_some_and(|i| self.records[i] == next) {
            return Ok(next);
        }
        next.button_revision = index
            .map(|i| &self.records[i])
            .filter(|old| {
                old.enabled
                    && next.enabled
                    && next.rule == old.rule
                    && matches!(next.rule, Rule::Button(_) | Rule::Contact { .. })
            })
            .map(|old| old.power_key().version);
        next.version = self.allocate()?;
        if let Some(i) = index {
            self.records[i] = next.clone();
        } else {
            self.records.push(next.clone());
        }
        Ok(next)
    }
}

pub fn records(dir: &Path) -> Result<Vec<Record>> {
    Ok(Store::read(dir)?.records)
}

/// Apply the same validation and version checks in a disposable dashboard.
/// Never open a rules file or commit a failed or previewed change.
pub(crate) fn demo_change(
    records: &mut Vec<Record>,
    generation: &mut u64,
    change: Change,
    check_only: bool,
    check: impl FnOnce(&Record) -> Result<()>,
) -> Result<()> {
    let mut next = Store {
        schema: SCHEMA,
        generation: *generation,
        records: records.clone(),
    };
    let affected = next.apply(change, Origin::Dashboard)?;
    ensure!(
        next.records.len() <= 32,
        "The demo supports up to 32 rules."
    );
    next.validate()?;
    check(&affected)?;
    if !check_only {
        *generation = next.generation;
        *records = next.records;
    }
    Ok(())
}

pub fn change_at(
    dir: &Path,
    change: Change,
    origin: Origin,
    dry_run: bool,
    check: impl FnOnce(&Record) -> Result<()>,
) -> Result<Record> {
    transaction(dir, dry_run, |store| {
        let create = matches!(change, Change::Create { .. });
        let generation = store.generation;
        let validate_binding = matches!(
            change,
            Change::Create { .. }
                | Change::Update { .. }
                | Change::SetEnabled { enabled: true, .. }
        );
        let mut affected = store.apply(change, origin)?;
        if validate_binding {
            check(&affected)?;
        }
        if dry_run && store.generation != generation && store.records.contains(&affected) {
            // A preview cannot authorize a later edit against a real record.
            affected.version = PREVIEW.into();
            if create {
                affected.id = PREVIEW.into();
            }
        }
        Ok(affected)
    })
}

pub(super) fn update(dir: &Path, changes: &[Rule], add: bool) -> Result<()> {
    update_checked(dir, changes, add, |_| Ok(()))
}

pub(super) fn update_checked(
    dir: &Path,
    changes: &[Rule],
    add: bool,
    check: impl FnOnce(&[Rule]) -> Result<()>,
) -> Result<()> {
    transaction(dir, false, |store| {
        check(changes)?;
        for &rule in changes {
            let existing = store.records.iter().find(|r| r.rule.same_binding(rule));
            let change = if !add {
                Change::Delete {
                    key: existing.context("No exact matching rule")?.key(),
                }
            } else if let Some(entry) = existing
                && matches!(rule, Rule::Motion { .. })
            {
                // CLI motion retuning preserves notifications and metadata.
                Change::Update {
                    key: entry.key(),
                    name: entry.name.clone(),
                    rule,
                    notification: entry.notification.clone(),
                }
            } else {
                Change::Create {
                    name: String::new(),
                    rule,
                    notification: None,
                }
            };
            store.apply(change, Origin::Cli)?;
        }
        Ok(())
    })
}

fn transaction<T>(
    dir: &Path,
    dry_run: bool,
    apply: impl FnOnce(&mut Store) -> Result<T>,
) -> Result<T> {
    ensure!(
        dir.symlink_metadata()
            .context("Start the gateway to create state/")?
            .is_dir(),
        "Expected a real state directory"
    );
    // The directory inode stays stable across replacement of rules.json.
    let directory = File::open(dir)?;
    directory.lock()?;
    let mut store = Store::read(dir)?;
    let before = store.generation;
    let result = apply(&mut store)?;
    store.validate()?;
    if !dry_run && store.generation != before {
        let mut tmp = NamedTempFile::new_in(dir)?;
        tmp.as_file()
            .set_permissions(Permissions::from_mode(0o600))?;
        serde_json::to_writer_pretty(&mut tmp, &store)?;
        tmp.write_all(b"\n")?;
        tmp.as_file().sync_all()?;
        tmp.persist(dir.join(FILE)).map_err(|e| e.error)?;
        directory.sync_all().context("The rule change was installed but disk synchronization failed. Read the current rules before retrying.")?;
    }
    Ok(result)
}

#[cfg(test)]
pub(crate) fn edit_at(dir: &Path, old: Option<Rule>, new: Option<Rule>) -> Result<()> {
    let current = old
        .map(|rule| {
            records(dir)?
                .into_iter()
                .find(|entry| entry.rule == rule)
                .context("Missing old rule")
        })
        .transpose()?;
    let change = match (current, new) {
        (Some(entry), Some(rule)) => Change::Update {
            key: entry.key(),
            name: entry.name,
            rule,
            notification: entry.notification,
        },
        (Some(entry), None) => Change::Delete { key: entry.key() },
        (None, Some(rule)) => Change::Create {
            name: String::new(),
            rule,
            notification: None,
        },
        (None, None) => anyhow::bail!("Empty rule edit"),
    };
    change_at(dir, change, Origin::Dashboard, false, |_| Ok(()))?;
    Ok(())
}
