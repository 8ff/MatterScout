//! Browser-independent notification destinations. The web view exposes
//! status, trigger choices and the script path, never the Slack secret.
//! Only the dashboard can configure or test a destination.
mod delivery;
mod script;
mod slack;
mod storage;

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::rules::{Channel, Record};
use delivery::Queue;

type Check<T = ()> = Result<T, &'static str>;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Filter {
    Rules,
    Button,
    Motion,
    Clear,
    Power,
    Boolean,
    Temperature,
    Humidity,
    Offline,
    Online,
}

impl Filter {
    pub const ALL: [(Self, &'static str, &'static str); 10] = [
        (Self::Rules, "rules", "Rule actions"),
        (Self::Button, "button", "Button press"),
        (Self::Motion, "motion", "Motion detected"),
        (Self::Clear, "clear", "Motion clear"),
        (Self::Power, "power", "Power change"),
        (Self::Boolean, "boolean", "Contact change"),
        (Self::Temperature, "temperature", "Temperature"),
        (Self::Humidity, "humidity", "Humidity"),
        (Self::Offline, "offline", "Device offline"),
        (Self::Online, "online", "Back online"),
    ];

    fn name(self) -> &'static str {
        Self::ALL.iter().find(|f| f.0 == self).unwrap().1
    }
}

#[derive(PartialEq, Eq)]
pub(super) enum Operation {
    Save {
        value: Zeroizing<String>,
        filters: Vec<Filter>,
    },
    Pause,
    Resume,
    Remove,
    Test,
}

#[derive(PartialEq, Eq)]
pub(super) struct Edit {
    pub channel: Channel,
    revision: u64,
    pub operation: Operation,
}

impl Edit {
    pub fn parse(channel: Channel, fields: &mut HashMap<String, Zeroizing<String>>) -> Check<Self> {
        const BAD: &str = "400 Bad Request";
        let revision = fields.remove("revision").ok_or(BAD)?;
        if revision.len() != 16 || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(BAD);
        }
        let revision = u64::from_str_radix(&revision, 16).map_err(|_| BAD)?;
        let operation = match fields.remove("operation").ok_or(BAD)?.as_str() {
            "save" => {
                let field = match channel {
                    Channel::Slack => "webhook",
                    Channel::Script => "path",
                };
                let value = fields.remove(field).ok_or(BAD)?;
                let mut filters = vec![];
                for (kind, key, _) in Filter::ALL {
                    if let Some(field) = fields.remove(key) {
                        if *field != "true" {
                            return Err(BAD);
                        }
                        filters.push(kind);
                    }
                }
                Operation::Save { value, filters }
            }
            "pause" => Operation::Pause,
            "resume" => Operation::Resume,
            "remove" => Operation::Remove,
            "test" => Operation::Test,
            _ => return Err(BAD),
        };
        Ok(Self {
            channel,
            revision,
            operation,
        })
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Destination {
    revision: u64,
    value: Zeroizing<String>,
    filters: Vec<Filter>,
    paused: bool,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    slack: Option<Destination>,
    script: Option<Destination>,
}

/// Rebase the single absolute path when a native installation changes
/// directory or moves into the managed image. Preserve filters, paused flags,
/// destination revisions and webhook details. Never run a handler here.
pub(super) fn backup_config(root: &Path, destination: Option<&Path>) -> anyhow::Result<usize> {
    let original = storage::read(root).map_err(anyhow::Error::msg)?;
    let count = usize::from(original.slack.is_some()) + usize::from(original.script.is_some());
    let mut config = original.clone();
    if let Some(handler) = &mut config.script {
        let old = Path::new(handler.value.as_str());
        let name = old
            .file_name()
            .context("Missing notification handler name")?;
        anyhow::ensure!(
            old.ends_with(Path::new("state/scripts").join(name)),
            "Check the saved notification handler directory."
        );
        if !handler.paused {
            let base = root.canonicalize()?.join("scripts");
            let path = base.join(name);
            script::validate(
                &base,
                path.to_str().context("Expected a UTF-8 handler path")?,
            )
            .map_err(anyhow::Error::msg)?;
        }
        if let Some(target) = destination {
            let path = target.join("scripts").join(name);
            handler.value = Zeroizing::new(
                path.to_str()
                    .context("Expected a UTF-8 gateway path")?
                    .to_owned(),
            );
        }
    }
    if original != config {
        storage::write(root, &original, config)
            .1
            .map_err(anyhow::Error::msg)?;
    }
    Ok(count)
}

impl Config {
    fn get(&self, channel: Channel) -> Option<&Destination> {
        match channel {
            Channel::Slack => self.slack.as_ref(),
            Channel::Script => self.script.as_ref(),
        }
    }

    fn enabled(&self, channel: Channel) -> Option<&Destination> {
        self.get(channel).filter(|d| !d.paused)
    }

    fn change(&mut self, root: &Path, edit: Edit) -> Check {
        let slot = match edit.channel {
            Channel::Slack => &mut self.slack,
            Channel::Script => &mut self.script,
        };
        let prior = slot.as_ref();
        if prior.map_or(0, |d| d.revision) != edit.revision {
            return Err(STALE);
        }
        let pausing = matches!(edit.operation, Operation::Pause);
        let (value, filters, paused) = match edit.operation {
            Operation::Save { value, filters } => {
                if filters.is_empty() {
                    return Err("Choose Rule actions or at least one event type.");
                }
                let value = if edit.channel == Channel::Slack && value.trim().is_empty() {
                    prior
                        .ok_or("Enter a Slack incoming webhook URL.")?
                        .value
                        .clone()
                } else if edit.channel == Channel::Script && !value.contains('/') {
                    let path = root.join("scripts").join(value.trim());
                    Zeroizing::new(path.to_str().ok_or("Use a UTF-8 script path.")?.to_owned())
                } else {
                    Zeroizing::new(value.trim().to_owned())
                };
                (value, filters, prior.is_some_and(|d| d.paused))
            }
            Operation::Remove if prior.is_some() => {
                *slot = None;
                return Ok(());
            }
            Operation::Pause | Operation::Resume => {
                let saved = prior.ok_or(STALE)?;
                let paused = matches!(edit.operation, Operation::Pause);
                if saved.paused == paused {
                    return Err(STALE);
                }
                (saved.value.clone(), saved.filters.clone(), paused)
            }
            _ => return Err(STALE),
        };
        // Turning off an unavailable script must still work.
        if !pausing {
            match edit.channel {
                Channel::Slack if !slack::valid(&value) => {
                    return Err(
                        "Enter an HTTPS Slack incoming webhook URL from hooks.slack.com or hooks.slack-gov.com.",
                    );
                }
                Channel::Script => script::validate(&root.join("scripts"), &value)?,
                Channel::Slack => {}
            }
        }
        if prior
            .is_some_and(|old| old.value == value && old.filters == filters && old.paused == paused)
        {
            return Ok(());
        }
        *slot = Some(Destination {
            revision: rand::random::<std::num::NonZeroU64>().get(),
            value,
            filters,
            paused,
        });
        Ok(())
    }
}

pub(super) const CHANNELS: [Channel; 2] = [Channel::Slack, Channel::Script];
const STALE: &str = "This destination changed. Review the latest settings and try again.";
const UNAVAILABLE: &str =
    "Notification settings are unavailable. Check state/settings.json and its permissions.";
const BUSY: &str = "The gateway is processing another change. Please try again.";

#[derive(Clone, Copy)]
pub(super) struct Status {
    pub at: Instant,
    pub outcome: Check,
}

#[derive(Default, Clone)]
pub(super) struct DestinationView {
    pub revision: u64,
    pub filters: Vec<Filter>,
    pub paused: bool,
    pub last: Option<Status>,
    pub dropped: u64,
    pub pending: usize,
}

impl DestinationView {
    pub fn configured(&self) -> bool {
        self.revision != 0
    }
    pub fn active(&self) -> bool {
        self.configured() && !self.paused
    }
}

#[derive(Default, Clone)]
pub(super) struct View {
    pub error: bool,
    pub script_dir: String,
    pub script_path: String,
    pub slack: DestinationView,
    pub script: DestinationView,
}

impl View {
    pub fn get(&self, channel: Channel) -> &DestinationView {
        match channel {
            Channel::Slack => &self.slack,
            Channel::Script => &self.script,
        }
    }

    pub fn rule_channels(&self) -> Vec<Channel> {
        CHANNELS
            .into_iter()
            .filter(|&c| {
                let d = self.get(c);
                d.active() && d.filters.contains(&Filter::Rules)
            })
            .collect()
    }
}

pub(super) struct Settings {
    dir: PathBuf,
    config: RefCell<Option<Config>>,
    changing: Cell<bool>,
    offline: RefCell<HashSet<u64>>,
    slack: Queue,
    script: Queue,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            dir: PathBuf::new(),
            config: RefCell::new(Some(Config::default())),
            changing: Cell::new(false),
            offline: RefCell::default(),
            slack: Queue::default(),
            script: Queue::default(),
        }
    }
}

impl Settings {
    /// Called inside the rule transaction, under the same directory lock used
    /// for settings writes. A concurrent pause cannot slip past validation.
    pub fn validate_rule(dir: &Path, record: &Record) -> anyhow::Result<()> {
        if let Some(notify) = &record.notification {
            let config = storage::read(dir).map_err(anyhow::Error::msg)?;
            for &channel in &notify.notify {
                let destination=config.enabled(channel).filter(|d|d.filters.contains(&Filter::Rules))
                    .ok_or_else(||anyhow::anyhow!("Enable {channel:?} and select Rule actions in Settings before using it in a rule."))?;
                if channel == Channel::Script {
                    script::validate(&dir.join("scripts"), &destination.value)
                        .map_err(anyhow::Error::msg)?;
                }
            }
        }
        Ok(())
    }

    pub fn open(dir: PathBuf) -> Self {
        let config = storage::read(&dir);
        if config.is_err() {
            eprintln!("{UNAVAILABLE}");
        } else {
            // Create the drop-in directory only. An executable must always be
            // installed separately by the gateway owner.
            use std::os::unix::fs::DirBuilderExt;
            if let Err(e) = std::fs::DirBuilder::new()
                .mode(0o700)
                .create(dir.join("scripts"))
                && e.kind() != std::io::ErrorKind::AlreadyExists
            {
                eprintln!("Could not create the private notification scripts directory.");
            }
        }
        Self {
            dir,
            config: RefCell::new(config.ok()),
            ..Default::default()
        }
    }

    fn queue(&self, channel: Channel) -> &Queue {
        match channel {
            Channel::Slack => &self.slack,
            Channel::Script => &self.script,
        }
    }

    pub fn view(&self) -> View {
        let current = self.config.borrow();
        let Some(config) = current.as_ref() else {
            return View {
                error: true,
                ..Default::default()
            };
        };
        let describe = |c| {
            let queue = self.queue(c);
            let Some(saved) = config.get(c) else {
                return DestinationView::default();
            };
            DestinationView {
                revision: saved.revision,
                filters: saved.filters.clone(),
                paused: saved.paused,
                last: queue.last.get(),
                dropped: queue.dropped.get(),
                pending: queue.pending(),
            }
        };
        View {
            error: false,
            script_dir: self.dir.join("scripts").display().to_string(),
            script_path: config
                .script
                .as_ref()
                .map_or_else(String::new, |s| s.value.to_string()),
            slack: describe(Channel::Slack),
            script: describe(Channel::Script),
        }
    }

    pub fn active(&self) -> bool {
        self.config.borrow().as_ref().is_some_and(|doc| {
            CHANNELS
                .iter()
                .any(|&channel| doc.enabled(channel).is_some())
        })
    }

    pub async fn apply(&self, edit: Edit) -> Check {
        if self.changing.get() {
            return Err(BUSY);
        }
        let channel = edit.channel;
        let current = self.config.borrow().clone().ok_or(UNAVAILABLE)?;
        if matches!(edit.operation, Operation::Test) {
            let destination = current
                .enabled(channel)
                .ok_or("Enable this destination before sending a test.")?;
            if destination.revision != edit.revision {
                return Err(STALE);
            }
            return self.queue(channel).test(edit.revision).await;
        }
        // Serialize independent browser edits, including the asynchronous
        // fsync. The existing snapshot remains valid until the rename.
        struct Guard<'a>(&'a Cell<bool>);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        self.changing.set(true);
        let _guard = Guard(&self.changing);
        let dir = self.dir.clone();
        let (replacement, result) = blocking::unblock(move || {
            let mut next = current.clone();
            if let Err(e) = next.change(&dir, edit) {
                return (None, Err(e));
            }
            if next == current {
                return (None, Ok(()));
            }
            storage::write(&dir, &current, next)
        })
        .await;
        if let Some(config) = replacement {
            self.config.replace(Some(config));
            self.queue(channel).reset();
        }
        result
    }

    pub async fn run(
        &self,
        records: &dyn Fn() -> anyhow::Result<Vec<Record>>,
    ) -> anyhow::Result<()> {
        futures_lite::future::or(
            self.process(Channel::Slack, records),
            self.process(Channel::Script, records),
        )
        .await
    }
}

#[cfg(test)]
mod tests;
