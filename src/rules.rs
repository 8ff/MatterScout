//! Local power and notification actions. Readers always see a complete snapshot.
use std::{
    collections::{HashMap, HashSet},
    fmt,
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
mod records;
mod spec;
pub(crate) use records::demo_change;
use records::update;
pub use records::{Change, Key, Origin, Record, change_at, records};
pub(crate) use spec::Spec;

pub const MAX_DELAY: u32 = 86_400;
pub const MAX_MESSAGE: usize = 240;
#[cfg(test)]
pub(crate) use records::{edit_at, legacy_record};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Press {
    pub node: u64,
    pub endpoint: u16,
    pub count: u8,
    pub number: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Button(Press),
    Contact {
        node: u64,
        endpoint: u16,
        closed: bool,
    },
    Motion {
        node: u64,
        endpoint: u16,
        occupied: bool,
    },
}

// Keep one cancellable shutoff per outlet on the same event loop that
// handles the buttons. No sleeping worker can outlive a newer input.
#[derive(Clone, Default)]
pub struct OffTimers(HashMap<Target, (Instant, Shutoff)>);

/// A snapshot of every motion link for one outlet. Changing the links or
/// their delays must invalidate an earlier pending shutoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shutoff {
    pub target: Target,
    links: Vec<(Target, u32)>,
    // Aligned with links. An empty vector preserves the old countdown
    // format for groups made entirely of untouched legacy links.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    revisions: Vec<u64>,
}

impl Shutoff {
    pub fn new(target: Target, saved: &[Rule]) -> Self {
        let (links, mut revisions): (Vec<_>, Vec<_>) = saved
            .iter()
            .filter_map(|rule| match *rule {
                Rule::Motion {
                    sensor,
                    target: out,
                    off_delay_secs,
                    revision,
                } if out == target => Some(((sensor, off_delay_secs), revision)),
                _ => None,
            })
            .unzip();
        if revisions.iter().all(|&revision| revision == 0) {
            revisions.clear();
        }
        Self {
            target,
            links,
            revisions,
        }
    }

    pub fn delay(&self) -> u32 {
        self.links
            .iter()
            .map(|(_, delay)| *delay)
            .max()
            .unwrap_or(0)
    }

    pub fn sensors(&self) -> impl Iterator<Item = Target> + '_ {
        self.links.iter().map(|&(sensor, _)| sensor)
    }
}

impl OffTimers {
    /// A sensor can change while the event stream is down. Only resume
    /// countdowns that the new snapshot positively confirms are still clear.
    #[cfg(test)]
    pub fn retain_clear(&mut self, clear: impl Fn(Target) -> bool) {
        self.0.retain(|_, (_, group)| group.sensors().all(&clear));
    }

    pub fn take_affected(&mut self, sensor: Target) -> Vec<Shutoff> {
        self.0
            .extract_if(|_, (_, group)| group.sensors().any(|s| s == sensor))
            .map(|(_, (_, group))| group)
            .collect()
    }

    pub fn cancel(&mut self, target: Target) {
        self.0.remove(&target);
    }

    pub fn apply(
        &mut self,
        rule: Rule,
        input: Input,
        at: Instant,
        saved: &[Rule],
    ) -> Option<(Target, bool, u32)> {
        let (target, on) = rule.action(input)?;
        // An explicit button or contact action, or new motion, supersedes
        // the previous deadline for this outlet alone.
        self.cancel(target);
        if !on && matches!(rule, Rule::Motion { .. }) {
            let group = Shutoff::new(target, saved);
            let delay = group.delay();
            if delay > 0 {
                self.0
                    .insert(target, (at + Duration::from_secs(delay.into()), group));
            }
            return Some((target, false, delay));
        }
        Some((target, on, 0))
    }

    /// Require a full new clear interval after recovering a known pending
    /// shutoff. This never invents a link from an initial sensor report.
    pub fn resume(&mut self, group: Shutoff, now: Instant) {
        let delay = Duration::from_secs(u64::from(group.delay().max(1)));
        self.0.insert(group.target, (now + delay, group));
    }

    pub fn wait(&self, now: Instant, max: Duration) -> Duration {
        self.0
            .values()
            .map(|(deadline, _)| deadline.saturating_duration_since(now))
            .fold(max, Duration::min)
    }

    /// A CLI edit can reach the dashboard before the controller processes the
    /// next report. Show a countdown only for the exact active motion group.
    pub fn current_deadline(&self, target: Target, records: &[Record]) -> Option<Instant> {
        let (deadline, group) = self.0.get(&target)?;
        let active: Vec<_> = records
            .iter()
            .filter(|r| r.enabled)
            .map(|r| r.rule)
            .collect();
        (*group == Shutoff::new(target, &active)).then_some(*deadline)
    }

    #[cfg(test)]
    pub fn deadlines(&self) -> impl Iterator<Item = (Target, Instant)> + '_ {
        self.0.iter().map(|(&target, (at, _))| (target, *at))
    }

    pub fn take_due(&mut self, now: Instant) -> Option<Shutoff> {
        let target = self
            .0
            .iter()
            .find_map(|(&target, &(deadline, _))| (deadline <= now).then_some(target))?;
        self.0.remove(&target).map(|(_, group)| group)
    }
}

#[derive(Debug, Clone, Copy, Hash, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub node: u64,
    pub endpoint: u16,
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "node {} endpoint {}", self.node, self.endpoint)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", try_from = "String")]
pub enum Channel {
    Slack,
    Script,
}

impl TryFrom<String> for Channel {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "slack" => Ok(Self::Slack),
            "script" => Ok(Self::Script),
            _ => Err("Use slack or script for each notification channel."),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Notification {
    pub notify: Vec<Channel>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
}

impl Notification {
    fn validate(&self) -> Result<()> {
        ensure!(
            matches!(self.notify.as_slice(), [_])
                || matches!(self.notify.as_slice(), [a, b] if a != b),
            "Choose one or both notification channels without duplicates."
        );
        ensure!(
            self.message.chars().count() <= MAX_MESSAGE && plain_text(&self.message),
            "Use a plain notification message of at most {MAX_MESSAGE} characters."
        );
        Ok(())
    }
}

fn plain_text(value: &str) -> bool {
    !value.chars().any(|ch| {
        ch.is_control()
            || matches!(ch,
            '\u{061c}' | '\u{200b}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{206f}' | '\u{feff}')
    })
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Trigger {
    Button {
        #[serde(with = "spec::reference")]
        button: Target,
        presses: u8,
    },
    Motion {
        #[serde(with = "spec::reference")]
        motion: Target,
        #[serde(default = "detected", skip_serializing_if = "is_detected")]
        occupied: bool,
    },
    Power {
        #[serde(with = "spec::reference")]
        power: Target,
        on: bool,
    },
    Boolean {
        #[serde(with = "spec::reference")]
        boolean: Target,
        value: bool,
    },
}

fn detected() -> bool {
    true
}

fn is_detected(value: &bool) -> bool {
    *value
}

impl Trigger {
    pub fn source(self) -> Target {
        match self {
            Self::Button { button, .. } => button,
            Self::Motion { motion, .. } => motion,
            Self::Power { power, .. } => power,
            Self::Boolean { boolean, .. } => boolean,
        }
    }

    fn validate(self) -> Result<()> {
        let source = self.source();
        matter_endpoint(source.node, source.endpoint)?;
        if let Self::Button { presses, .. } = self {
            ensure!(matches!(presses, 1 | 2), "Set presses to 1 or 2.");
        }
        Ok(())
    }
}

impl fmt::Display for Trigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Button { button, presses } => write!(
                f,
                "{button} {} press",
                if presses == 1 { "single" } else { "double" }
            ),
            Self::Motion { motion, occupied } => write!(
                f,
                "{motion} motion {}",
                if occupied { "detected" } else { "clear" }
            ),
            Self::Power { power, on } => {
                write!(f, "{power} power {}", if on { "on" } else { "off" })
            }
            Self::Boolean { boolean, value } => write!(f, "{boolean} boolean {value}"),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ButtonRule {
    pub node: u64,
    pub button: u16,
    pub presses: u8,
    pub target: Target,
    pub on: bool,
}

impl fmt::Display for ButtonRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "node {} button {} {} press → {} {}",
            self.node,
            self.button,
            if self.presses == 1 {
                "single"
            } else {
                "double"
            },
            self.target,
            if self.on { "on" } else { "off" },
        )
    }
}

// Keep the original button JSON intact so an existing gateway can be upgraded in place.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Eq, PartialEq)]
#[serde(untagged, deny_unknown_fields)]
pub enum Rule {
    Button(ButtonRule),
    Contact {
        sensor: Target,
        closed: bool,
        target: Target,
        on: bool,
    },
    Motion {
        sensor: Target,
        target: Target,
        // Existing motion links switch off immediately unless configured.
        #[serde(default)]
        off_delay_secs: u32,
        // Assigned only by the persistence transaction. Zero denotes an
        // existing unversioned link or an unsaved request.
        #[serde(default, skip_serializing_if = "unversioned")]
        revision: u64,
    },
    Notify {
        trigger: Trigger,
    },
}

fn unversioned(revision: &u64) -> bool {
    *revision == 0
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Button(r) => r.fmt(f),
            Self::Contact {
                sensor,
                closed,
                target,
                on,
            } => write!(
                f,
                "{sensor} contact {} → {target} {}",
                if *closed { "closes" } else { "opens" },
                if *on { "on" } else { "off" }
            ),
            Self::Notify { trigger } => write!(f, "{trigger} → notify"),
            Self::Motion {
                sensor,
                target,
                off_delay_secs,
                ..
            } => {
                write!(f, "{sensor} motion → {target} (detected on, clear off")?;
                if *off_delay_secs != 0 {
                    write!(f, " after {off_delay_secs} s")?;
                }
                write!(f, ")")
            }
        }
    }
}

impl Rule {
    pub fn trigger(self) -> Trigger {
        match self {
            Self::Button(b) => Trigger::Button {
                button: Target {
                    node: b.node,
                    endpoint: b.button,
                },
                presses: b.presses,
            },
            // Keep the same trigger identity as pre-existing Boolean alerts
            // so the same change and channel can never notify twice.
            Self::Contact { sensor, closed, .. } => Trigger::Boolean {
                boolean: sensor,
                value: closed,
            },
            Self::Motion { sensor, .. } => Trigger::Motion {
                motion: sensor,
                occupied: true,
            },
            Self::Notify { trigger } => trigger,
        }
    }

    pub fn target(self) -> Option<Target> {
        match self {
            Self::Button(b) => Some(b.target),
            Self::Motion { target, .. } | Self::Contact { target, .. } => Some(target),
            Self::Notify { .. } => None,
        }
    }

    pub fn action(self, input: Input) -> Option<(Target, bool)> {
        match (self, input) {
            (Self::Button(r), Input::Button(p))
                if (r.node, r.button, r.presses) == (p.node, p.endpoint, p.count) =>
            {
                Some((r.target, r.on))
            }
            (
                Self::Contact {
                    sensor,
                    closed,
                    target,
                    on,
                },
                Input::Contact {
                    node,
                    endpoint,
                    closed: state,
                },
            ) if (sensor.node, sensor.endpoint, closed) == (node, endpoint, state) => {
                Some((target, on))
            }
            (
                Self::Motion { sensor, target, .. },
                Input::Motion {
                    node,
                    endpoint,
                    occupied,
                },
            ) if (sensor.node, sensor.endpoint) == (node, endpoint) => Some((target, occupied)),
            _ => None,
        }
    }

    // CLI edits identify a link independently of its delay and revision.
    fn same_binding(self, other: Rule) -> bool {
        match (self, other) {
            (
                Self::Motion { sensor, target, .. },
                Self::Motion {
                    sensor: s,
                    target: t,
                    ..
                },
            ) => sensor == s && target == t,
            _ => self == other,
        }
    }
}

fn matter_endpoint(node: u64, endpoint: u16) -> Result<()> {
    ensure!(
        (1..=0xffff_ffef_ffff_ffff).contains(&node),
        "Use a valid operational Matter node ID"
    );
    ensure!(
        (1..u16::MAX).contains(&endpoint),
        "Endpoints must be in the range 1–65534"
    );
    Ok(())
}

fn validate(rules: &[Rule]) -> Result<()> {
    let mut bindings = HashSet::new();
    for &rule in rules {
        let trigger = rule.trigger();
        trigger.validate()?;
        let Some(target) = rule.target() else {
            continue;
        };
        matter_endpoint(target.node, target.endpoint)?;
        ensure!(
            bindings.insert((trigger, target)),
            "Duplicate or conflicting rule for {rule}. This trigger already controls that target. Edit the existing rule, including any paused rule."
        );
    }
    Ok(())
}

pub fn list() -> Result<Vec<Rule>> {
    load(Path::new("state"))
}

pub(crate) fn load(dir: &Path) -> Result<Vec<Rule>> {
    Ok(records(dir)?
        .into_iter()
        .filter(|entry| entry.enabled)
        .map(|entry| entry.rule)
        .collect())
}

pub fn add(rules: &[Rule], check: impl FnOnce(&[Rule]) -> Result<()>) -> Result<()> {
    records::update_checked(Path::new("state"), rules, true, check)
}

pub fn remove(rule: Rule) -> Result<()> {
    update(Path::new("state"), &[rule], false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    const BUTTON: ButtonRule = ButtonRule {
        node: 3,
        button: 1,
        presses: 1,
        target: Target {
            node: 4,
            endpoint: 1,
        },
        on: true,
    };

    const RULE: Rule = Rule::Button(BUTTON);
    const MOTION: Rule = link(0, 0);

    const fn link(off_delay_secs: u32, revision: u64) -> Rule {
        Rule::Motion {
            sensor: Target {
                node: 5,
                endpoint: 2,
            },
            target: BUTTON.target,
            off_delay_secs,
            revision,
        }
    }

    fn revision(rule: Rule) -> u64 {
        let Rule::Motion { revision, .. } = rule else {
            panic!("Expected a motion link")
        };
        revision
    }

    fn save(dir: &Path, change: Change) -> Result<Record> {
        change_at(dir, change, Origin::Dashboard, false, |_| Ok(()))
    }

    fn create(rule: Rule, name: &str) -> Change {
        Change::Create {
            name: name.into(),
            rule,
            notification: None,
        }
    }

    fn set_enabled(entry: &Record, enabled: bool) -> Change {
        Change::SetEnabled {
            key: entry.key(),
            enabled,
        }
    }

    fn notifying(rule: Rule, channels: &[Channel]) -> Change {
        Change::Create {
            name: "Hall".into(),
            rule,
            notification: Some(Notification {
                notify: channels.to_vec(),
                message: String::new(),
            }),
        }
    }

    fn contact(closed: bool, on: bool) -> Rule {
        Rule::Contact {
            sensor: Target {
                node: 8,
                endpoint: 1,
            },
            closed,
            target: BUTTON.target,
            on,
        }
    }

    #[test]
    fn contact_edges_reserve_separate_actions_and_share_alert_identity() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let open = contact(false, true);
        let close = contact(true, false);
        let first = save(dir, notifying(open, &[Channel::Slack]))?;
        let second = save(dir, notifying(close, &[Channel::Slack]))?;
        let edit = |prior: &Record, rule| Change::Update {
            key: prior.key(),
            name: "Door".into(),
            rule,
            notification: None,
        };
        let paused = save(dir, set_enabled(&first, false))?;
        let alert = Rule::Notify {
            trigger: open.trigger(),
        };
        assert!(save(dir, notifying(alert, &[Channel::Slack])).is_err());
        assert!(save(dir, create(contact(false, false), "Conflict")).is_err());
        assert_eq!(load(dir)?, [close]);
        let resumed = save(dir, set_enabled(&paused, true))?;
        assert_ne!(resumed.power_key(), first.power_key());
        let renamed = save(dir, edit(&resumed, open))?;
        assert_ne!(renamed.key(), resumed.key());
        assert_eq!(renamed.power_key(), resumed.power_key());
        assert_eq!(records(dir)?, [renamed.clone(), second]);
        let remapped = save(dir, edit(&renamed, contact(false, false)))?;
        assert_ne!(remapped.power_key(), renamed.power_key());
        assert_eq!(load(dir)?, [remapped.rule, close]);
        Ok(())
    }

    #[test]
    fn contact_only_cancels_the_matching_outlet_countdown_on_the_requested_edge() {
        let other = Target {
            node: 14,
            endpoint: 1,
        };
        let motion = link(90, 0);
        let sibling = Rule::Motion {
            sensor: motion.trigger().source(),
            target: other,
            off_delay_secs: 90,
            revision: 0,
        };
        let clear = Input::Motion {
            node: 5,
            endpoint: 2,
            occupied: false,
        };
        let at = Instant::now();
        let input = |node, endpoint, closed| Input::Contact {
            node,
            endpoint,
            closed,
        };
        for closed in [false, true] {
            let command = contact(closed, !closed);
            let rules = [motion, sibling, command];
            let mut timers = OffTimers::default();
            for rule in [motion, sibling] {
                timers.apply(rule, clear, at, &rules);
            }
            for event in [
                input(8, 1, !closed),
                input(8, 2, closed),
                input(9, 1, closed),
                clear,
            ] {
                assert_eq!(timers.apply(command, event, at, &rules), None);
                assert_eq!(timers.deadlines().count(), 2);
            }
            assert_eq!(
                timers.apply(command, input(8, 1, closed), at, &rules),
                Some((BUTTON.target, !closed, 0))
            );
            let after = at + Duration::from_secs(90);
            assert_eq!(timers.take_due(after).unwrap().target, other);
            assert!(timers.take_due(after).is_none());
            assert_eq!(
                timers.apply(motion, clear, after, &rules),
                Some((BUTTON.target, false, 90))
            );
        }
    }

    #[test]
    fn paused_and_combined_notifications_reserve_each_trigger_and_channel() -> Result<()> {
        use Channel::{Script, Slack};
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let notify = Rule::Notify {
            trigger: RULE.trigger(),
        };
        assert!(save(dir, create(notify, "No delivery")).is_err());
        assert!(save(dir, notifying(notify, &[])).is_err());
        assert!(save(dir, notifying(notify, &[Slack, Slack])).is_err());
        let button = save(dir, notifying(RULE, &[Slack]))?;
        let paused = save(dir, set_enabled(&button, false))?;
        let resume = set_enabled(&paused, true);
        let mut checked = false;
        let attempt = change_at(dir, resume, Origin::Mcp, false, |record| {
            checked = true;
            assert!(record.enabled);
            assert_eq!(record.notification.as_ref().unwrap().notify, [Slack]);
            anyhow::bail!("Slack unavailable")
        });
        assert!(checked && attempt.is_err());
        assert_eq!(records(dir)?, [paused]);
        let saved = fs::read(dir.join("rules.json"))?;
        for channels in [&[Slack][..], &[Script, Slack]] {
            assert!(save(dir, notifying(notify, channels)).is_err());
            assert_eq!(fs::read(dir.join("rules.json"))?, saved);
        }
        let standalone = save(dir, notifying(notify, &[Script]))?;
        assert_eq!(load(dir)?, [notify]);
        let press = Input::Button(Press {
            node: BUTTON.node,
            endpoint: BUTTON.button,
            count: BUTTON.presses,
            number: 7,
        });
        assert!(standalone.rule.action(press).is_none());
        let occupied = save(dir, notifying(MOTION, &[Slack, Script]))?;
        let clear = Rule::Notify {
            trigger: Trigger::Motion {
                motion: occupied.rule.trigger().source(),
                occupied: false,
            },
        };
        save(dir, notifying(clear, &[Slack, Script]))?;
        assert!(
            save(
                dir,
                notifying(
                    Rule::Notify {
                        trigger: MOTION.trigger()
                    },
                    &[Script]
                )
            )
            .is_err()
        );
        assert_eq!(load(dir)?, [notify, occupied.rule, clear]);
        Ok(())
    }

    #[test]
    fn notification_edits_preserve_timers_and_cli_retuning_preserves_notifications() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let original = save(dir, create(link(60, 0), "Hall"))?;
        let timer = Shutoff::new(BUTTON.target, &load(dir)?);
        let mut record = original.clone();
        for message in ["", "Movement", "  Movement detected  "] {
            let updated = save(
                dir,
                Change::Update {
                    key: record.key(),
                    name: record.name.clone(),
                    rule: link(60, 0),
                    notification: Some(Notification {
                        notify: vec![Channel::Slack],
                        message: message.into(),
                    }),
                },
            )?;
            assert_ne!(updated.key(), record.key());
            assert_eq!(updated.rule, original.rule);
            assert_eq!(
                updated.notification.as_ref().unwrap().message,
                message.trim()
            );
            assert_eq!(Shutoff::new(BUTTON.target, &load(dir)?), timer);
            record = updated;
        }
        assert_eq!(records(dir)?, std::slice::from_ref(&record));
        update(dir, &[link(30, 0)], true)?;
        let retuned = records(dir)?.remove(0);
        assert_eq!(retuned.notification, record.notification);
        assert_ne!(revision(retuned.rule), revision(original.rule));
        let plain = save(
            dir,
            Change::Update {
                key: retuned.key(),
                name: retuned.name,
                rule: link(30, 0),
                notification: None,
            },
        )?;
        assert!(plain.notification.is_none());
        assert_eq!(plain.rule, retuned.rule);
        Ok(())
    }

    #[test]
    fn migration_is_lazy_stable_and_preserves_existing_countdowns() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let path = dir.join("rules.json");
        let motion = link(45, 0);
        fs::write(&path, serde_json::to_vec(&[RULE, motion])?)?;
        let mut expected = records(dir)?;
        for entry in &expected {
            assert!(entry.enabled && entry.name.is_empty());
            assert_eq!(entry.origin, Origin::Legacy);
            for value in [&entry.id, &entry.version] {
                assert_eq!(value, &format!("{:016x}", u64::from_str_radix(value, 16)?));
            }
        }
        expected.reverse();
        let data = serde_json::to_vec_pretty(&[motion, RULE])?;
        fs::write(&path, &data)?;
        assert_eq!(records(dir)?, expected);
        let rename = |name: &str| Change::Update {
            key: expected[0].key(),
            name: name.into(),
            rule: link(45, 123),
            notification: None,
        };
        assert_eq!(save(dir, rename("  "))?, expected[0]);
        assert_eq!(fs::read(&path)?, data);
        let renamed = save(dir, rename("  Éclairage 東  "))?;
        assert_eq!(renamed.name, "Éclairage 東");
        assert_eq!(renamed.id, expected[0].id);
        assert_ne!(renamed.version, expected[0].version);
        assert_eq!(renamed.origin, Origin::Legacy);
        assert!(save(dir, rename("stale")).is_err());
        assert_eq!(records(dir)?, [renamed, expected[1].clone()]);
        assert_eq!(load(dir)?, [motion, RULE]);
        assert_eq!(fs::read(&path)?[0], b'{');
        assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
        Ok(())
    }

    #[test]
    fn legacy_long_delays_can_be_preserved_but_never_assigned_to_a_new_link() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let long = link(MAX_DELAY + 60, 123);
        assert!(save(dir, create(long, "Too long")).is_err());
        fs::write(dir.join("rules.json"), serde_json::to_vec(&[long])?)?;
        let old = records(dir)?.remove(0);
        let named = save(
            dir,
            Change::Update {
                key: old.key(),
                name: "Existing schedule".into(),
                rule: long,
                notification: None,
            },
        )?;
        assert_eq!(named.rule, long);
        assert_eq!(load(dir)?, [long]);
        let raw: serde_json::Value = serde_json::from_slice(&fs::read(dir.join("rules.json"))?)?;
        assert_eq!(
            raw["records"][0]["rule"],
            serde_json::json!({
                "name":"Existing schedule","when":{"motion":"5-2"},
                "then":{"power":"4-1","state":"follow_motion","off_delay_secs":MAX_DELAY + 60}
            })
        );
        assert_eq!(raw["records"][0]["countdown_revision"], 123);
        assert!(
            save(
                dir,
                Change::Update {
                    key: named.key(),
                    name: String::new(),
                    rule: link(MAX_DELAY + 1, 0),
                    notification: None,
                }
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn previews_and_failed_endpoint_checks_never_modify_state() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let change = create(RULE, "Lamp");
        let mut checked = false;
        let preview = change_at(dir, change.clone(), Origin::Mcp, true, |record| {
            checked = true;
            assert_eq!(record.rule, RULE);
            assert!(fs::File::open(dir)?.try_lock().is_err());
            Ok(())
        })?;
        assert!(checked);
        let reject = |_: &Record| anyhow::bail!("Missing endpoint");
        assert!(change_at(dir, change.clone(), Origin::Mcp, false, reject).is_err());
        assert_eq!(fs::read_dir(dir)?.count(), 0);
        let saved = save(dir, change)?;
        assert!(save(dir, set_enabled(&preview, false)).is_err());
        let pause = set_enabled(&saved, false);
        let paused = change_at(dir, pause, Origin::Mcp, false, |_| panic!("pause checked"))?;
        let path = dir.join("rules.json");
        let snapshot = fs::read(&path)?;
        for change in [
            set_enabled(&paused, true),
            Change::Update {
                key: paused.key(),
                name: "New".into(),
                rule: MOTION,
                notification: None,
            },
        ] {
            assert!(change_at(dir, change.clone(), Origin::Mcp, false, reject).is_err());
            change_at(dir, change, Origin::Mcp, true, |_| Ok(()))?;
            assert_eq!(fs::read(&path)?, snapshot);
        }
        let delete = Change::Delete { key: paused.key() };
        assert_eq!(
            change_at(dir, delete.clone(), Origin::Mcp, true, reject)?,
            paused
        );
        assert_eq!(fs::read(&path)?, snapshot);
        assert_eq!(change_at(dir, delete, Origin::Mcp, false, reject)?, paused);
        assert!(records(dir)?.is_empty());
        Ok(())
    }

    #[test]
    fn cli_retuning_preserves_paused_metadata_and_invalidates_old_timers() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let first = change_at(dir, create(link(90, 0), "Hall"), Origin::Mcp, false, |_| {
            Ok(())
        })?;
        let paused = save(dir, set_enabled(&first, false))?;
        assert_ne!(revision(paused.rule), revision(first.rule));
        update(dir, &[RULE, link(60, 0)], true)?;
        let saved = records(dir)?;
        assert_eq!(saved[1].origin, Origin::Cli);
        let retuned = &saved[0];
        assert_eq!(retuned.origin, Origin::Mcp);
        assert_eq!(retuned.id, first.id);
        assert_eq!(retuned.name, "Hall");
        assert_ne!(retuned.version, paused.version);
        assert_ne!(revision(retuned.rule), revision(paused.rule));
        assert!(!retuned.enabled);
        assert_eq!(load(dir)?, [RULE]);
        assert!(save(dir, set_enabled(&paused, true)).is_err());
        assert!(save(dir, create(MOTION, "")).is_err());
        update(dir, &[RULE], false)?;
        let edited = save(
            dir,
            Change::Update {
                key: retuned.key(),
                name: "Entry".into(),
                rule: first.rule,
                notification: None,
            },
        )?;
        assert!(load(dir)?.is_empty());
        let resumed = save(dir, set_enabled(&edited, true))?;
        assert_eq!(load(dir)?, [resumed.rule]);
        assert_ne!(revision(resumed.rule), revision(edited.rule));
        assert_ne!(revision(resumed.rule), revision(first.rule));
        assert_eq!(resumed.origin, Origin::Mcp);
        Ok(())
    }

    #[test]
    fn paused_bindings_are_reserved_and_old_keys_never_revive() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let first = save(dir, create(RULE, ""))?;
        let paused = save(dir, set_enabled(&first, false))?;
        let opposite = Rule::Button(ButtonRule {
            on: false,
            ..BUTTON
        });
        for candidate in [RULE, opposite] {
            assert!(save(dir, create(candidate, "")).is_err());
            assert!(update(dir, &[MOTION, candidate], true).is_err());
        }
        assert_eq!(records(dir)?, std::slice::from_ref(&paused));
        let resumed = save(dir, set_enabled(&paused, true))?;
        assert_ne!(resumed.key(), first.key());
        assert!(save(dir, set_enabled(&first, false)).is_err());
        update(dir, &[RULE], false)?;
        assert!(records(dir)?.is_empty());
        let recreated = save(dir, create(RULE, ""))?;
        assert_ne!(recreated.id, resumed.id);
        assert_ne!(recreated.version, resumed.version);
        for stale in [first, paused, resumed] {
            assert!(save(dir, Change::Delete { key: stale.key() }).is_err());
        }
        assert_eq!(records(dir)?, [recreated]);
        Ok(())
    }

    #[test]
    fn invalid_names_and_malformed_stores_are_never_persisted_over() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        for name in ["\tbad", "bad\u{202e}name", "bad\u{2069}", &"台".repeat(81)] {
            assert!(save(dir, create(RULE, name)).is_err());
        }
        assert_eq!(fs::read_dir(dir)?.count(), 0);
        let record = save(dir, create(RULE, &"台".repeat(80)))?;
        let path = dir.join("rules.json");
        let store: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
        for (field, value) in [
            ("/schema", 99.into()),
            ("/generation", 0.into()),
            ("/records/0/rule/name", "bad\n".into()),
            ("/records/0/version", "AF12345678900000".into()),
        ] {
            let mut malformed = store.clone();
            *malformed.pointer_mut(field).unwrap() = value;
            let bytes = serde_json::to_vec(&malformed)?;
            fs::write(&path, &bytes)?;
            assert!(load(dir).is_err());
            assert!(save(dir, set_enabled(&record, false)).is_err());
            assert!(update(dir, &[MOTION], true).is_err());
            assert_eq!(fs::read(&path)?, bytes);
        }
        Ok(())
    }

    #[test]
    fn motion_and_button_rules_are_distinct_and_compatible() {
        let legacy =
            r#"{"node":3,"button":1,"presses":1,"target":{"node":4,"endpoint":1},"on":true}"#;
        assert_eq!(serde_json::from_str::<Rule>(legacy).unwrap(), RULE);
        assert_eq!(serde_json::to_string(&RULE).unwrap(), legacy);
        assert!(validate(&[RULE, MOTION]).is_ok());
        assert!(validate(&[MOTION, MOTION]).is_err());
        assert!(
            validate(&[Rule::Motion {
                sensor: Target {
                    node: 5,
                    endpoint: 0
                },
                target: BUTTON.target,
                off_delay_secs: 0,
                revision: 0,
            }])
            .is_err()
        );
        for occupied in [true, false] {
            let motion = Input::Motion {
                node: 5,
                endpoint: 2,
                occupied,
            };
            assert_eq!(MOTION.action(motion), Some((BUTTON.target, occupied)));
            assert_eq!(RULE.action(motion), None);
            assert_eq!(
                MOTION.action(Input::Motion {
                    node: 5,
                    endpoint: 1,
                    occupied
                }),
                None
            );
            assert_eq!(
                MOTION.action(Input::Motion {
                    node: 6,
                    endpoint: 2,
                    occupied
                }),
                None
            );
        }
    }

    #[test]
    fn existing_motion_links_can_be_retuned_and_removed_without_touching_buttons() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let legacy = r#"{"sensor":{"node":5,"endpoint":2},"target":{"node":4,"endpoint":1}}"#;
        assert_eq!(serde_json::from_str::<Rule>(legacy)?, MOTION);
        update(dir, &[RULE, MOTION], true)?;
        let mut seen = HashSet::from([0, revision(load(dir)?[1])]);
        assert_eq!(seen.len(), 2);
        for seconds in [90, 60, 120, 0, 90] {
            update(dir, &[link(seconds, 0)], true)?;
            let saved = load(dir)?;
            let current = revision(saved[1]);
            assert!(seen.insert(current));
            assert_eq!(saved, [RULE, link(seconds, current)]);
            update(dir, &[link(seconds, u64::MAX)], true)?;
            assert_eq!(load(dir)?, saved);
        }
        update(dir, &[MOTION], false)?;
        assert_eq!(load(dir)?, vec![RULE]);
        Ok(())
    }

    #[test]
    fn legacy_countdowns_survive_only_unchanged_motion_links() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let legacy = link(60, 0);
        let data = serde_json::to_string(&[legacy])?;
        assert!(!data.contains("revision"));
        fs::write(dir.join("rules.json"), data)?;
        let old = Shutoff::new(BUTTON.target, &[legacy]);
        let journal = serde_json::to_string(&old)?;
        assert!(!journal.contains("revisions"));
        assert_eq!(serde_json::from_str::<Shutoff>(&journal)?, old);

        // Saving an identical configuration preserves even a legacy revision.
        edit_at(dir, Some(legacy), Some(link(60, 123)))?;
        update(dir, &[RULE], true)?;
        assert_eq!(Shutoff::new(BUTTON.target, &load(dir)?), old);
        update(dir, &[link(30, 0)], true)?;
        update(dir, &[legacy], true)?;
        let restored = load(dir)?[0];
        assert_ne!(Shutoff::new(BUTTON.target, &[restored]), old);
        assert!(edit_at(dir, Some(legacy), None).is_err());
        Ok(())
    }

    #[test]
    fn removing_and_restoring_a_link_never_reuses_the_old_countdown() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        edit_at(dir, None, Some(link(60, 123)))?;
        let first = load(dir)?[0];
        assert!(![0, 123].contains(&revision(first)));
        let original = Shutoff::new(BUTTON.target, &[first]);
        let journal = serde_json::to_vec(&original)?;
        assert_eq!(serde_json::from_slice::<Shutoff>(&journal)?, original);
        // A UI delete followed by a CLI add cannot reuse an old revision.
        edit_at(dir, Some(first), None)?;
        update(dir, &[first], true)?;
        let second = load(dir)?[0];
        assert_ne!(Shutoff::new(BUTTON.target, &[second]), original);
        assert!(edit_at(dir, Some(first), Some(MOTION)).is_err());
        // A CLI delete followed by a UI add has the same safety property.
        update(dir, &[MOTION], false)?;
        edit_at(dir, None, Some(second))?;
        let third = load(dir)?[0];
        assert_ne!(third, second);
        let changed = link(120, revision(third));
        edit_at(dir, Some(third), Some(changed))?;
        let fourth = load(dir)?[0];
        assert_ne!(revision(third), revision(fourth));
        edit_at(dir, Some(fourth), Some(third))?;
        assert_ne!(load(dir)?[0], third);
        Ok(())
    }

    #[test]
    fn mixed_snapshot_keeps_one_revision_per_link() -> Result<()> {
        let second = Rule::Motion {
            sensor: Target {
                node: 8,
                endpoint: 2,
            },
            target: BUTTON.target,
            off_delay_secs: 30,
            revision: 88,
        };
        let group = Shutoff::new(BUTTON.target, &[MOTION, RULE, second]);
        assert_eq!(group.revisions, [0, 88]);
        assert_eq!(group.delay(), 30);
        assert_eq!(
            serde_json::from_slice::<Shutoff>(&serde_json::to_vec(&group)?)?,
            group
        );
        Ok(())
    }

    #[test]
    fn dashboard_edits_are_exact_and_fail_without_replacing_saved_rules() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let path = dir.join("rules.json");
        let stale_tmp = dir.join(format!(".rules-{}.tmp", std::process::id()));
        fs::write(&stale_tmp, "stale")?;
        assert!(edit_at(dir, None, None).is_err());
        assert!(!path.exists());
        edit_at(dir, None, Some(MOTION))?;
        edit_at(dir, None, Some(RULE))?;
        let old = load(dir)?[0];
        edit_at(dir, Some(old), Some(link(60, 0)))?;
        let changed = load(dir)?[0];
        assert_eq!(load(dir)?, [link(60, revision(changed)), RULE]);
        let opposite = Rule::Button(ButtonRule {
            on: false,
            ..BUTTON
        });
        let invalid = Rule::Button(ButtonRule {
            button: 0,
            ..BUTTON
        });
        let saved = fs::read(&path)?;
        for (old, new) in [
            (Some(old), None),
            (Some(link(0, revision(changed))), Some(RULE)),
            (Some(opposite), None),
            (None, Some(RULE)),
            (None, Some(MOTION)),
            (Some(changed), Some(opposite)),
            (Some(RULE), Some(invalid)),
        ] {
            assert!(edit_at(dir, old, new).is_err());
            assert_eq!(fs::read(&path)?, saved);
        }
        edit_at(dir, Some(RULE), Some(opposite))?;
        edit_at(dir, Some(changed), None)?;
        assert_eq!(load(dir)?, [opposite]);
        assert_eq!(fs::read_to_string(stale_tmp)?, "stale");
        Ok(())
    }

    #[test]
    fn only_one_writer_can_replace_a_given_snapshot() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        edit_at(dir, None, Some(RULE))?;
        let a = Rule::Button(ButtonRule {
            button: 2,
            ..BUTTON
        });
        let b = Rule::Button(ButtonRule {
            presses: 2,
            ..BUTTON
        });
        let winner = std::thread::scope(|scope| {
            let first = scope.spawn(|| edit_at(dir, Some(RULE), Some(a)));
            let second = scope.spawn(|| edit_at(dir, Some(RULE), Some(b)));
            match (first.join().unwrap(), second.join().unwrap()) {
                (Ok(()), Err(_)) => a,
                (Err(_), Ok(())) => b,
                _ => panic!("Expected one successful edit and one stale edit"),
            }
        });
        assert_eq!(load(dir)?, [winner]);
        Ok(())
    }

    #[test]
    fn rejects_bad_inputs_and_conflicting_actions() {
        for invalid in [
            ButtonRule { node: 0, ..BUTTON },
            ButtonRule {
                target: Target {
                    node: u64::MAX,
                    endpoint: 1,
                },
                ..BUTTON
            },
            ButtonRule {
                button: 0,
                ..BUTTON
            },
            ButtonRule {
                target: Target {
                    node: 4,
                    endpoint: u16::MAX,
                },
                ..BUTTON
            },
            ButtonRule {
                presses: 3,
                ..BUTTON
            },
        ] {
            assert!(validate(&[Rule::Button(invalid)]).is_err());
        }
        let mut json = serde_json::to_value(RULE).unwrap();
        json["extra"] = true.into();
        assert!(serde_json::from_value::<Rule>(json).is_err());
        assert!(validate(&[RULE, RULE]).is_err());
        assert!(
            validate(&[
                RULE,
                Rule::Button(ButtonRule {
                    on: false,
                    ..BUTTON
                })
            ])
            .is_err()
        );
    }

    #[test]
    fn concurrent_writes_and_exact_removal() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().to_owned();
        assert!(load(&dir)?.is_empty());
        symlink(&dir, dir.join("link"))?;
        assert!(update(&dir.join("link"), &[RULE], true).is_err());
        std::thread::scope(|scope| {
            for rule in [
                RULE,
                Rule::Button(ButtonRule {
                    target: Target {
                        node: 5,
                        endpoint: 1,
                    },
                    ..BUTTON
                }),
                MOTION,
                Rule::Button(ButtonRule {
                    presses: 2,
                    ..BUTTON
                }),
            ] {
                let path = &dir;
                scope.spawn(move || update(path, &[rule], true).unwrap());
            }
        });
        let saved = load(&dir)?;
        assert_eq!(saved.len(), 4);
        assert!(saved.iter().any(|r| r.same_binding(MOTION)));
        let count = |button, count| {
            let event = Input::Button(Press {
                node: 3,
                endpoint: button,
                count,
                number: 1,
            });
            saved.iter().filter_map(|r| r.action(event)).count()
        };
        assert_eq!(count(1, 1), 2);
        assert_eq!(count(1, 2), 1);
        assert_eq!(count(2, 1), 0);
        assert!(
            update(
                &dir,
                &[Rule::Button(ButtonRule {
                    on: false,
                    ..BUTTON
                })],
                false
            )
            .is_err()
        );
        assert!(update(&dir, &[RULE], true).is_err());
        assert_eq!(saved, load(&dir)?);
        update(&dir, &[MOTION], false)?;
        assert!(!load(&dir)?.iter().any(|r| r.same_binding(MOTION)));
        assert!(load(&dir)?.contains(&RULE));
        update(&dir, &[RULE], false)?;
        assert!(!load(&dir)?.contains(&RULE));
        let path = dir.join("rules.json");
        assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
        fs::write(&path, "{")?;
        assert!(update(&dir, &[RULE], true).is_err());
        assert_eq!(fs::read_to_string(path)?, "{");
        Ok(())
    }
}
