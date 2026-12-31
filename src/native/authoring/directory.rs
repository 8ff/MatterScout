//! Human names are a view over stable bindings, never the identity used to
//! execute rules. Discovery, the JSON editor and MCP share this directory.
//! An edit carries its catalog version outside the user's rule. Renaming a
//! device or swapping two labels cannot silently retarget an open draft.
use std::{
    collections::{BTreeMap, BTreeSet},
    mem::discriminant,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::devices::ReadingMode;
use crate::{
    native::{dashboard::Card, reports::Path, watch::endpoint},
    rules::{Change, Channel, Key, MAX_DELAY, Origin, Record, Rule, Spec, Target, Trigger},
};

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Event {
    SinglePress,
    DoublePress,
    Opened,
    Closed,
    MotionDetected,
    MotionCleared,
    TurnedOn,
    TurnedOff,
    BecameTrue,
    BecameFalse,
}

impl Event {
    fn actions(self) -> &'static [&'static str] {
        match self {
            Self::SinglePress | Self::DoublePress | Self::Opened | Self::Closed => {
                &["turn_on", "turn_off", "notify"]
            }
            Self::MotionDetected => &["turn_on", "notify"],
            _ => &["notify"],
        }
    }
}

// Absent fields are optional. Explicit null (including a null power action)
// is a malformed instruction, not an instruction to quietly drop an effect.
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct When {
    device: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    button: Option<String>,
    event: Event,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Then {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    turn_on: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    turn_off: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    off_after_clear_seconds: Option<u32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    notify: Option<Vec<Channel>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    message: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Named {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    name: String,
    when: When,
    then: Then,
}

impl When {
    fn summary(&self) -> String {
        use Event::*;
        let device = &self.device;
        match self.event {
            SinglePress | DoublePress => {
                let button = self.button.as_deref().unwrap_or("button");
                let count = if self.event == SinglePress {
                    "once"
                } else {
                    "twice"
                };
                format!("Press {button} {count} on {device}")
            }
            Opened => format!("{device} opens"),
            Closed => format!("{device} closes"),
            MotionDetected => format!("{device} detects motion"),
            MotionCleared => format!("{device} stops detecting motion"),
            TurnedOn => format!("{device} turns on"),
            TurnedOff => format!("{device} turns off"),
            BecameTrue => format!("{device} changes to true"),
            BecameFalse => format!("{device} changes to false"),
        }
    }
}

/// The guided editor uses the same event names and permissions as named JSON.
pub struct EventChoice<'a> {
    pub trigger: Trigger,
    when: &'a When,
}

impl EventChoice<'_> {
    pub fn label(&self) -> String {
        self.when.summary()
    }

    pub fn allows(&self, verb: &str) -> bool {
        self.when.event.actions().contains(&verb)
    }

    pub fn value(&self) -> Value {
        json!(self.when)
    }
}

impl Named {
    fn formatted(&self) -> String {
        fn clause(value: &impl Serialize) -> String {
            serde_json::to_string_pretty(value)
                .expect("rule clause")
                .lines()
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(" ")
        }
        let name = if self.name.is_empty() {
            String::new()
        } else {
            format!("  \"name\": {},\n", clause(&self.name))
        };
        format!(
            "{{\n{name}  \"when\": {},\n  \"then\": {}\n}}",
            clause(&self.when),
            clause(&self.then)
        )
    }

    fn summary(&self) -> String {
        let trigger = self.when.summary();
        let mut actions = Vec::new();
        if let Some(target) = &self.then.turn_on {
            actions.push(format!("Turn on {target}"));
        }
        if let Some(target) = &self.then.turn_off {
            actions.push(format!("Turn off {target}"));
        }
        if let Some(seconds) = self.then.off_after_clear_seconds {
            actions.push(match seconds {
                0 => "Turn off when motion clears".to_owned(),
                1 => "Turn off after 1 second without motion".to_owned(),
                _ => format!("Turn off after {seconds} seconds without motion"),
            });
        }
        if let Some(channels) = &self.then.notify {
            let destinations: Vec<_> = channels
                .iter()
                .map(|c| match c {
                    Channel::Slack => "Slack",
                    Channel::Script => "script",
                })
                .collect();
            actions.push(format!("Notify via {}", destinations.join(" and ")));
        }
        format!("{trigger} → {}", actions.join(" · "))
    }
}

pub(super) fn example(value: Value) -> String {
    serde_json::from_value::<Named>(value)
        .expect("well-formed sample")
        .formatted()
}

#[derive(Serialize)]
struct Device {
    name: String,
    room: String,
    pending: bool,
    // Reading support alone cannot change a rule binding or invalidate a draft.
    #[serde(skip)]
    reading_mode: ReadingMode,
    inputs: Vec<(When, Trigger)>,
    outputs: Vec<(String, Target)>,
}

impl Device {
    fn selectors(&self) -> impl Iterator<Item = String> + '_ {
        std::iter::once(&self.name)
            .chain(self.inputs.iter().map(|(w, _)| &w.device))
            .map(|name| display_key(name))
    }

    fn new(card: &Card, name: String) -> Self {
        let mut device = Self {
            name,
            room: card.label.room.clone(),
            pending: card.pending,
            reading_mode: ReadingMode::new(card.pending, !card.paths.is_empty(), card.on_demand),
            inputs: vec![],
            outputs: vec![],
        };
        if card.pending {
            return device;
        }
        let mut paths = card.paths.clone();
        paths.sort_by_key(|&p| {
            (
                endpoint(p),
                match p {
                    Path::Button(_) => 0,
                    Path::Power(_) => 1,
                    Path::Motion(_) => 2,
                    Path::Boolean(_) => 3,
                    Path::Temperature(_) => 4,
                    Path::Humidity(_) => 5,
                },
            )
        });
        paths.dedup();
        for &path in &paths {
            let ep = endpoint(path);
            if ep == 0 || ep == u16::MAX {
                continue;
            }
            let target = Target {
                node: card.node,
                endpoint: ep,
            };
            let mut name = device.name.clone();
            // A single outlet or sensor needs no port selector. On a strip
            // or compound device, advertise each distinct function by name.
            if !matches!(path, Path::Button(_))
                && paths.iter().any(|p| {
                    discriminant(p) == discriminant(&path) && *p != path && endpoint(*p) != 0
                })
            {
                let role = match path {
                    Path::Power(_) if card.known_plug => "Outlet",
                    Path::Power(_) => "Output",
                    Path::Motion(_) => "Motion sensor",
                    _ => "Sensor",
                };
                name = format!("{name} · {role} {ep}");
            }
            let mut add = |event, trigger| {
                let button = matches!(path, Path::Button(_)).then(|| card.label.button(ep));
                device.inputs.push((
                    When {
                        device: name.clone(),
                        button,
                        event,
                    },
                    trigger,
                ));
            };
            match path {
                Path::Button(_) => {
                    add(
                        Event::SinglePress,
                        Trigger::Button {
                            button: target,
                            presses: 1,
                        },
                    );
                    add(
                        Event::DoublePress,
                        Trigger::Button {
                            button: target,
                            presses: 2,
                        },
                    );
                }
                Path::Motion(_) => {
                    add(
                        Event::MotionDetected,
                        Trigger::Motion {
                            motion: target,
                            occupied: true,
                        },
                    );
                    add(
                        Event::MotionCleared,
                        Trigger::Motion {
                            motion: target,
                            occupied: false,
                        },
                    );
                }
                Path::Power(_) => {
                    add(
                        Event::TurnedOn,
                        Trigger::Power {
                            power: target,
                            on: true,
                        },
                    );
                    add(
                        Event::TurnedOff,
                        Trigger::Power {
                            power: target,
                            on: false,
                        },
                    );
                    device.outputs.push((name, target));
                }
                Path::Boolean(_) => {
                    let contact = card.is_contact(ep);
                    add(
                        if contact {
                            Event::Opened
                        } else {
                            Event::BecameFalse
                        },
                        Trigger::Boolean {
                            boolean: target,
                            value: false,
                        },
                    );
                    add(
                        if contact {
                            Event::Closed
                        } else {
                            Event::BecameTrue
                        },
                        Trigger::Boolean {
                            boolean: target,
                            value: true,
                        },
                    );
                }
                _ => (),
            }
        }
        device
    }
}

pub(in crate::native) struct Directory {
    devices: BTreeMap<u64, Device>,
    version: String,
}

// Names resolve exactly. Only use this folded form to prevent two distinct
// selectors from looking identical when HTML collapses spaces.
fn display_key(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

impl Directory {
    pub fn new(cards: &[Card]) -> Self {
        // Count names independent of discovery order. Prefer a room qualifier
        // to a node number when two remotes share a product name.
        let mut groups = BTreeMap::new();
        let mut rooms = BTreeMap::new();
        let mut ordered = BTreeMap::new();
        for card in cards {
            let title = display_key(card.title());
            let room = display_key(&card.label.room);
            *groups.entry(title.clone()).or_insert(0) += 1;
            *rooms.entry((title.clone(), room.clone())).or_insert(0) += 1;
            ordered.insert(card.node, (card, title, room));
        }
        let mut devices = BTreeMap::new();
        let mut conflicts = BTreeMap::new();
        for (&node, (card, title, room)) in &ordered {
            let mut name = card.title().to_string();
            if groups[title] > 1 {
                if !room.is_empty() && rooms[&(title.clone(), room.clone())] == 1 {
                    name = format!("{name} ({})", card.label.room);
                } else {
                    name = format!("{name} (#{node})");
                }
            }
            let device = Device::new(card, name);
            for key in device.selectors().collect::<BTreeSet<_>>() {
                *conflicts.entry(key).or_insert(0) += 1;
            }
            devices.insert(node, device);
        }
        // A user-supplied title could literally be "Lamp (Hall)" or
        // "Strip · Outlet 1". Keep all such aliases unique and round-trippable.
        let mut used = BTreeSet::new();
        for (&node, d) in &mut devices {
            if d.selectors().any(|key| conflicts[&key] > 1) {
                let mut name = d.name.clone();
                loop {
                    name.push_str(&format!(" (#{node})"));
                    let candidate = Device::new(ordered[&node].0, name.clone());
                    if !candidate
                        .selectors()
                        .any(|k| conflicts.contains_key(&k) || used.contains(&k))
                    {
                        *d = candidate;
                        break;
                    }
                }
            }
            used.extend(d.selectors());
        }
        // Hash only stable, ordered binding data. Heartbeats, sensor readings
        // and temporary outages don't invalidate an editor or a validation.
        let digest = Sha256::digest(serde_json::to_vec(&devices).expect("rule inventory"));
        let version = format!(
            "{:016x}",
            u64::from_be_bytes(digest[..8].try_into().unwrap())
        );
        Self { devices, version }
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    // Positions are valid only for this exact catalog version. Both iterators
    // follow the stable ordering that goes into the catalog hash.
    pub fn event_choices(&self) -> impl Iterator<Item = EventChoice<'_>> {
        self.devices
            .values()
            .flat_map(|d| &d.inputs)
            .map(|(when, trigger)| EventChoice {
                when,
                trigger: *trigger,
            })
    }

    pub fn power_outputs(&self) -> impl Iterator<Item = &(String, Target)> {
        self.devices.values().flat_map(|d| &d.outputs)
    }

    pub fn events(&self, node: u64) -> Vec<Value> {
        self.devices
            .get(&node)
            .into_iter()
            .flat_map(|d| &d.inputs)
            .map(|(when, _)| json!({"when":when,"actions":when.event.actions()}))
            .collect()
    }

    pub fn actions(&self, node: u64) -> Vec<Value> {
        self.devices
            .get(&node)
            .into_iter()
            .flat_map(|d| &d.outputs)
            .flat_map(|(name, _)| [json!({"turn_on":name}), json!({"turn_off":name})])
            .collect()
    }

    pub fn support(&self, node: u64) -> String {
        let Some(d) = self.devices.get(&node) else {
            return "Unavailable".into();
        };
        if d.pending || (d.inputs.is_empty() && d.outputs.is_empty()) {
            return d.reading_mode.no_rules().into();
        }
        let mut hints = Vec::new();
        if !d.outputs.is_empty() {
            hints.push("Switch power on or off. Power changes can send notifications.");
        }
        for event in [
            Event::SinglePress,
            Event::Opened,
            Event::MotionDetected,
            Event::BecameFalse,
        ] {
            if d.inputs.iter().any(|(w, _)| w.event == event) {
                hints.push(match event {
                    Event::SinglePress => "Single and double presses can control power or notify.",
                    Event::Opened => "Opening and closing can control power or notify.",
                    Event::MotionDetected => "Motion can turn power on with a timed shutoff. Detection and clearing can notify.",
                    _ => "True and false changes can only send notifications.",
                });
            }
        }
        hints.join(" ")
    }

    pub fn name(&self, node: u64) -> Option<&str> {
        self.devices.get(&node).map(|d| d.name.as_str())
    }

    pub fn endpoint_name(&self, target: Target, path: Path) -> Option<&str> {
        self.devices
            .get(&target.node)?
            .inputs
            .iter()
            .find_map(|(w, t)| {
                let same = matches!(
                    (path, t),
                    (Path::Button(_), Trigger::Button { .. })
                        | (Path::Power(_), Trigger::Power { .. })
                        | (Path::Boolean(_), Trigger::Boolean { .. })
                        | (Path::Motion(_), Trigger::Motion { .. })
                );
                (same && t.source() == target).then_some(w.device.as_str())
            })
    }

    fn named(&self, record: &Record) -> Option<Named> {
        let trigger = record.rule.trigger();
        let source = self.devices.get(&trigger.source().node)?;
        let (when, _) = source.inputs.iter().find(|(_, t)| *t == trigger)?;
        let mut then = Then::default();
        if let Some(target) = record.rule.target() {
            let (name, _) = self
                .devices
                .get(&target.node)?
                .outputs
                .iter()
                .find(|(_, t)| *t == target)?;
            match record.rule {
                Rule::Button(crate::rules::ButtonRule { on: false, .. })
                | Rule::Contact { on: false, .. } => then.turn_off = Some(name.clone()),
                Rule::Motion { off_delay_secs, .. } => {
                    then.turn_on = Some(name.clone());
                    then.off_after_clear_seconds = Some(off_delay_secs);
                }
                _ => then.turn_on = Some(name.clone()),
            }
        }
        if let Some(notice) = &record.notification {
            then.notify = Some(notice.notify.clone());
            if !notice.message.is_empty() {
                then.message = Some(notice.message.clone());
            }
        }
        Some(Named {
            name: record.name.clone(),
            when: when.clone(),
            then,
        })
    }

    pub fn summary(&self, record: &Record) -> String {
        self.named(record).map_or_else(
            || "A device for this rule is unavailable. Check its pairing.".to_string(),
            |n| n.summary(),
        )
    }

    pub fn pretty(&self, record: &Record) -> String {
        self.named(record)
            .map_or_else(|| super::pretty_rule(record), |n| n.formatted())
    }

    pub fn warnings(&self, record: &Record, records: &[Record]) -> Vec<String> {
        let mut warnings = vec![];
        let Some(target) = record.rule.target() else {
            return warnings;
        };
        let other: Vec<_> = records
            .iter()
            .filter(|r| r.enabled && r.id != record.id)
            .filter_map(|r| match r.rule {
                Rule::Motion {
                    target: t,
                    off_delay_secs,
                    ..
                } if t == target => Some(off_delay_secs),
                _ => None,
            })
            .collect();
        let Some(delay) = other.iter().max().copied() else {
            return warnings;
        };
        let interval = |secs: u32| match secs {
            0 => "when motion clears".to_string(),
            1 => "after 1 second without motion".to_string(),
            _ => format!("after {secs} seconds without motion"),
        };
        match record.rule {
            Rule::Motion { off_delay_secs, .. } if record.enabled => {
                let longest = delay.max(off_delay_secs);
                warnings.push(if longest==0 {"All linked sensors must be clear before power turns off.".into()}
                    else {format!("All linked sensors must stay clear for {longest} {} before power turns off.", if longest==1 {"second"} else {"seconds"})});
            }
            Rule::Contact {
                closed, on: true, ..
            } => {
                warnings.push(format!(
                    "Motion can still turn this off {}, even if the door stays {}.",
                    interval(delay),
                    if closed { "closed" } else { "open" }
                ));
            }
            Rule::Contact { on: false, .. } => {
                warnings.push("This switches off immediately, even if motion is still detected. New motion can switch it back on.".into());
            }
            _ => (),
        }
        warnings
    }

    pub fn describe(&self, record: &Record, records: &[Record]) -> Value {
        let mut description = json!({
            "id":record.id, "version":record.version, "enabled":record.enabled, "origin":record.origin,
            "summary": self.summary(record), "warnings":self.warnings(record,records),
        });
        description["rule"] = self
            .named(record)
            .map_or_else(|| json!(Spec::from_record(record)), |rule| json!(rule));
        description
    }

    pub fn result(
        &self,
        record: &Record,
        records: &[Record],
        dry_run: bool,
        deleted: bool,
    ) -> Value {
        let mut result = if deleted {
            json!({"deleted":true,"id":record.id})
        } else if dry_run {
            let mut preview = self.describe(record, records);
            json!({"valid":true,"saved":false,"would_be_enabled":record.enabled,
                "rule":preview["rule"].take(),"summary":preview["summary"].take(),"warnings":preview["warnings"].take()})
        } else {
            json!({"saved":true,"record":self.describe(record,records)})
        };
        result["catalog_version"] = json!(self.version);
        result
    }

    pub fn preview(&self, change: &Change, records: &[Record]) -> Option<(String, Vec<String>)> {
        let (key, name, rule, notification) = match change {
            Change::Create {
                name,
                rule,
                notification,
            } => (None, name, rule, notification),
            Change::Update {
                key,
                name,
                rule,
                notification,
            } => (Some(key), name, rule, notification),
            _ => return None,
        };
        // For presentation only. The actual dry run goes through the same
        // transaction as a write, including validation against the store.
        let record = Record {
            id: key.map(|k| k.id.clone()).unwrap_or_default(),
            version: String::new(),
            origin: Origin::Dashboard,
            button_revision: None,
            enabled: key
                .and_then(|k| records.iter().find(|r| r.id == k.id))
                .is_none_or(|r| r.enabled),
            name: name.clone(),
            rule: *rule,
            notification: notification.clone(),
        };
        Some((self.summary(&record), self.warnings(&record, records)))
    }

    fn resolve(&self, rule: Named, original: Option<Key>) -> Result<Change> {
        let Named { name, when, then } = rule;
        ensure!(
            name.chars().count() <= 80,
            "Rule name exceeds 80 characters."
        );
        ensure!(
            matches!(when.event, Event::SinglePress | Event::DoublePress) == when.button.is_some(),
            "For a press, include the exact button name. Leave out button for other events."
        );
        let mut matches = self
            .devices
            .values()
            .flat_map(|d| &d.inputs)
            .filter(|(event, _)| *event == when);
        let Some((_, trigger)) = matches.next() else {
            let source = self.devices.values().find(|d| {
                d.name == when.device || d.inputs.iter().any(|(w, _)| w.device == when.device)
            });
            if let Some(d) = source {
                if d.inputs.is_empty() {
                    bail!(d.reading_mode.no_rules());
                }
                if let Some(button) = &when.button
                    && !d
                        .inputs
                        .iter()
                        .any(|(w, _)| w.button.as_ref() == Some(button))
                {
                    bail!(
                        "Unknown button. Copy the exact button name from the device’s available events."
                    );
                }
                bail!(
                    "This event is not supported by the selected device. Use one of its available events."
                );
            }
            bail!(
                "Unknown or ambiguous device name. Use the exact name from the available events. Rename devices with identical names to distinguish them."
            );
        };
        ensure!(
            matches.next().is_none(),
            "More than one device matches this event. Give them distinct names first."
        );
        let Then {
            turn_on,
            turn_off,
            off_after_clear_seconds,
            notify,
            message,
        } = then;
        let mut effects = json!({});
        let power = match (turn_on, turn_off) {
            (Some(_), Some(_)) => bail!("Choose either turn_on or turn_off for a single event."),
            (Some(name), None) => Some((name, "turn_on")),
            (None, Some(name)) => Some((name, "turn_off")),
            (None, None) => None,
        };
        if let Some((name, action)) = power {
            ensure!(
                when.event.actions().contains(&action),
                "This event cannot use {action}. Choose an action listed for this event."
            );
            let mut outputs = self
                .devices
                .values()
                .flat_map(|d| &d.outputs)
                .filter(|(n, _)| *n == name);
            let (_, target) = outputs.next().with_context(|| {
                self.devices.values()
                    .find(|d| d.name == name && d.inputs.is_empty() && d.outputs.is_empty())
                    .map_or(
                        "Unknown power destination. Copy the exact name from a device with power actions.",
                        |d| d.reading_mode.no_rules(),
                    )
            })?;
            ensure!(
                outputs.next().is_none(),
                "More than one power output matches. Give them distinct names first."
            );
            effects["power"] = json!(format!("{}-{}", target.node, target.endpoint));
            if when.event == Event::MotionDetected {
                let seconds = off_after_clear_seconds.context(
                    "When motion turns a device on, include off_after_clear_seconds from 0 to 86400.")?;
                ensure!(
                    seconds <= MAX_DELAY || original.is_some(),
                    "Set off_after_clear_seconds from 0 to 86400."
                );
                effects["state"] = json!("follow_motion");
                effects["off_delay_secs"] = json!(seconds);
            } else {
                ensure!(
                    off_after_clear_seconds.is_none(),
                    "Only motion_detected can use off_after_clear_seconds."
                );
                effects["state"] = json!(if action == "turn_on" { "on" } else { "off" });
            }
        } else {
            ensure!(
                off_after_clear_seconds.is_none(),
                "A clear delay requires motion_detected and turn_on."
            );
            ensure!(
                notify.is_some(),
                "Choose turn_on, turn_off or notify for this event."
            );
        }
        if let Some(notify) = notify {
            effects["notify"] = json!(notify);
        }
        if let Some(message) = message {
            effects["message"] = json!(message);
        }
        // Resolve once. From this point onward the existing numeric binding,
        // notification and timer checks are shared by all authoring paths.
        let spec = serde_json::from_value(json!({"name":name,"when":trigger,"then":effects}))
            .context("Check the notification channels and message.")?;
        super::change(spec, original)
    }

    pub fn json_change(
        &self,
        text: &str,
        original: Option<Key>,
        catalog: Option<&str>,
    ) -> Result<Change> {
        let value: Value = serde_json::from_str(text)
            .map_err(|err| anyhow::anyhow!("Check the JSON syntax. {err}."))?;
        if let Some(version) = catalog {
            self.check(version)?;
        }
        if !is_named(&value) {
            return super::json_change(text, original);
        }
        ensure!(
            catalog.is_some(),
            "Reload Rules to get the current device names before saving."
        );
        ensure!(
            value.is_object() && value["when"].is_object() && value["then"].is_object(),
            "Use one rule with when and then objects."
        );
        ensure!(
            value["when"]["event"].is_string(),
            "Specify when.event as a string from the device’s available events."
        );
        // Decode the original input so duplicate keys cannot overwrite one
        // another silently, including inside a when or then clause.
        let rule = serde_json::from_str::<Named>(text).map_err(named_error)?;
        self.resolve(rule, original)
    }

    pub fn proposal(&self, rule: Value, original: Option<Key>, catalog: &str) -> Result<Change> {
        self.json_change(&rule.to_string(), original, Some(catalog))
    }

    fn check(&self, catalog: &str) -> Result<()> {
        ensure!(
            catalog == self.version(),
            "The device catalog changed. Reload Rules or call list_devices and list_rules again. Check names and button assignments before retrying."
        );
        Ok(())
    }
}

pub(super) fn is_named(value: &Value) -> bool {
    let when = &value["when"];
    let then = &value["then"];
    when.get("device").is_some()
        || when.get("event").is_some()
        || then.get("turn_on").is_some()
        || then.get("turn_off").is_some()
        || then.get("off_after_clear_seconds").is_some()
}

fn named_error(error: serde_json::Error) -> anyhow::Error {
    let text = error.to_string();
    let hint = if text.starts_with("duplicate field") {
        "Remove duplicate keys. Each field can appear only once."
    } else if text.starts_with("unknown variant") {
        "Unknown event. Copy an event from the device’s available events."
    } else if text.starts_with("unknown field") {
        "Unknown field. Only use keys in the rule examples."
    } else {
        "Check the device, event and action fields. Use a whole number of seconds for a motion delay and only enabled channels for notifications."
    };
    anyhow::anyhow!(
        "{hint} Check line {}, column {}.",
        error.line(),
        error.column()
    )
}
