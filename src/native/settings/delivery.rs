//! The report path can only try to enqueue a small message. HTTPS and
//! subprocess work have separate bounded queues, time budgets and outcomes.
use std::{
    cell::Cell,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use async_channel::{Receiver, Sender, bounded};
use serde::Serialize;
use serde_json::{Value as Json, json};

use super::{
    BUSY, CHANNELS, Channel, Check, Filter, Record, STALE, Settings, Status, script, slack,
};
use crate::{
    native::{
        labels,
        reports::Value,
        watch::{self, Event},
    },
    rules::{Key, Target, Trigger},
};

const CAPACITY: usize = 16;
const FRESH: Duration = Duration::from_secs(30);

struct Job {
    revision: u64,
    queued: Instant,
    rule: Option<Key>,
    alert: Alert,
    test: Option<Sender<Check>>,
}

#[derive(Serialize)]
struct Alert {
    event: &'static str,
    timestamp_ms: u128,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    node: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    endpoint: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<Json>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rule_id: Option<String>,
}

impl Alert {
    fn new(event: &'static str, message: String) -> Self {
        Self {
            event,
            message,
            timestamp_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
            node: None,
            endpoint: None,
            device: None,
            value: None,
            rule_id: None,
        }
    }
}

pub(super) struct Queue {
    tx: Sender<Job>,
    rx: Receiver<Job>,
    busy: Cell<bool>,
    pub last: Cell<Option<Status>>,
    pub dropped: Cell<u64>,
}

impl Default for Queue {
    fn default() -> Self {
        let (tx, rx) = bounded(CAPACITY);
        Self {
            tx,
            rx,
            busy: Cell::default(),
            last: Cell::default(),
            dropped: Cell::default(),
        }
    }
}

impl Queue {
    pub fn pending(&self) -> usize {
        self.rx.len() + usize::from(self.busy.get())
    }
    fn drop_one(&self) {
        self.dropped.set(self.dropped.get().saturating_add(1));
    }

    pub fn reset(&self) {
        while let Ok(job) = self.rx.try_recv() {
            if let Some(reply) = job.test {
                let _ = reply.try_send(Err(STALE));
            }
        }
        self.dropped.set(0);
        self.last.set(None);
    }

    pub async fn test(&self, revision: u64) -> Check {
        if self.pending() > 0 {
            return Err("Delivery is busy. Wait for the queue to finish before testing.");
        }
        let (reply, wait) = bounded(1);
        self.tx
            .try_send(Job {
                revision,
                rule: None,
                queued: Instant::now(),
                alert: Alert::new("test", "Test notification from MatterScout.".to_owned()),
                test: Some(reply),
            })
            .map_err(|_| BUSY)?;
        wait.recv().await.unwrap_or(Err(
            "The gateway stopped before the test could be confirmed.",
        ))
    }
}

struct Signal {
    kind: Filter,
    trigger: Option<Trigger>,
    value: Option<Json>,
    endpoint: Option<u16>,
    text: String,
}

impl Signal {
    fn connection(online: bool) -> Self {
        let (kind, text) = if online {
            (Filter::Online, "Back online")
        } else {
            (Filter::Offline, "Device offline")
        };
        Self {
            kind,
            text: text.into(),
            trigger: None,
            endpoint: None,
            value: Some(json!(online)),
        }
    }

    fn reading(target: Target, path: crate::native::reports::Path, value: Value) -> Self {
        let (kind, trigger, reading) = match value {
            Value::Motion(occupied) => (
                if occupied {
                    Filter::Motion
                } else {
                    Filter::Clear
                },
                Some(Trigger::Motion {
                    motion: target,
                    occupied,
                }),
                json!(occupied),
            ),
            Value::Power(on) => (
                Filter::Power,
                Some(Trigger::Power { power: target, on }),
                json!(on),
            ),
            Value::Boolean(value) => (
                Filter::Boolean,
                Some(Trigger::Boolean {
                    boolean: target,
                    value,
                }),
                json!(value),
            ),
            Value::Button { count, .. } => (
                Filter::Button,
                Some(Trigger::Button {
                    button: target,
                    presses: count,
                }),
                json!(count),
            ),
            Value::Humidity(v) => (
                Filter::Humidity,
                None,
                json!(v.filter(|n| *n <= 10_000).map(|n| f64::from(n) / 100.0)),
            ),
            Value::Temperature(v) => (
                Filter::Temperature,
                None,
                json!(v.filter(|n| *n >= -27_315).map(|n| f64::from(n) / 100.0)),
            ),
        };
        let text = match value {
            Value::Button { count, .. } => format!("Button {} ×{count}", target.endpoint),
            Value::Power(on) => format!("Power {}", if on { "on" } else { "off" }),
            _ => watch::reading(path, Some(value)),
        };
        Self {
            kind,
            trigger,
            value: Some(reading),
            endpoint: Some(target.endpoint),
            text,
        }
    }
}

impl Settings {
    /// A new subscription's snapshot establishes availability without
    /// replaying a press or announcing every sensor on startup.
    pub fn observe(&self, event: Event, went_offline: bool, product: &str, saved: &[Record]) {
        let node = event.node();
        let signal = match event {
            Event::Ready { .. } if self.offline.borrow_mut().remove(&node) => {
                Signal::connection(true)
            }
            Event::Lost { .. } if went_offline && self.offline.borrow_mut().insert(node) => {
                Signal::connection(false)
            }
            Event::Update { path, value, .. } => Signal::reading(
                Target {
                    node,
                    endpoint: watch::endpoint(path),
                },
                path,
                value,
            ),
            _ => return,
        };
        let current = self.config.borrow();
        let Some(config) = current.as_ref() else {
            return;
        };
        for channel in CHANNELS {
            let Some(dest) = config.enabled(channel) else {
                continue;
            };
            // One event, at most one delivery to this channel. A specific
            // enabled rule wins over a matching gateway-wide filter.
            let rule = if dest.filters.contains(&Filter::Rules) {
                saved.iter().find(|r| {
                    r.enabled
                        && Some(r.rule.trigger()) == signal.trigger
                        && r.notification
                            .as_ref()
                            .is_some_and(|n| n.notify.contains(&channel))
                })
            } else {
                None
            };
            if rule.is_none() && !dest.filters.contains(&signal.kind) {
                continue;
            }
            let custom = rule
                .and_then(|r| r.notification.as_ref())
                .map(|n| n.message.as_str())
                .filter(|m| !m.is_empty());
            let mut alert = Alert::new(
                signal.kind.name(),
                custom.unwrap_or(&signal.text).to_owned(),
            );
            alert.node = Some(node.to_string());
            alert.device = Some(
                product
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(80)
                    .collect(),
            );
            alert.endpoint = signal.endpoint;
            alert.value = signal.value.clone();
            alert.rule_id = rule.map(|r| r.id.clone());
            let job = Job {
                revision: dest.revision,
                queued: Instant::now(),
                rule: rule.map(Record::key),
                alert,
                test: None,
            };
            let queue = self.queue(channel);
            if queue.tx.try_send(job).is_err() {
                queue.drop_one();
            }
        }
    }

    pub(super) async fn process(
        &self,
        channel: Channel,
        records: &dyn Fn() -> anyhow::Result<Vec<Record>>,
    ) -> anyhow::Result<()> {
        let queue = self.queue(channel);
        let mut next = Instant::now();
        loop {
            let mut job = queue.rx.recv().await?;
            queue.busy.set(true);
            if channel == Channel::Slack && next > Instant::now() {
                async_io::Timer::at(next).await;
            }
            let current = || {
                self.config
                    .borrow()
                    .as_ref()
                    .and_then(|c| c.enabled(channel))
                    .filter(|d| d.revision == job.revision)
                    .map(|d| d.value.clone())
            };
            let valid_rule = job.rule.as_ref().is_none_or(|key| {
                records().is_ok_and(|saved| {
                    saved
                        .iter()
                        .any(|r| r.enabled && r.id == key.id && r.version == key.version)
                })
            });
            let result = if let Some(value) = current() {
                if !valid_rule || job.queued.elapsed() > FRESH {
                    queue.drop_one();
                    Err("Delivery skipped because the event expired or the rule changed.")
                } else {
                    let root = self.dir.join("scripts");
                    let mut alert = job.alert;
                    next = Instant::now() + Duration::from_secs(1);
                    blocking::unblock(move || {
                        if let Some(node) = alert.node.as_ref().and_then(|s| s.parse::<u64>().ok())
                        {
                            let name = labels::list()
                                .ok()
                                .and_then(|mut names| names.remove(&node))
                                .map(|l| l.name)
                                .filter(|s| !s.is_empty())
                                .or_else(|| alert.device.take().filter(|s| !s.is_empty()))
                                .unwrap_or_else(|| format!("Node {node}"));
                            alert.message = format!("{name} · {}", alert.message);
                            alert.device = Some(name);
                        }
                        match channel {
                            Channel::Slack => slack::send(&value, &alert.message),
                            Channel::Script => {
                                let payload = serde_json::to_vec(&alert)
                                    .map_err(|_| "Could not format the notification.")?;
                                script::send(&root, &value, &payload)
                            }
                        }
                    })
                    .await
                }
            } else {
                Err(STALE)
            };
            queue.busy.set(false);
            if current().is_some() {
                queue.last.set(Some(Status {
                    at: Instant::now(),
                    outcome: result,
                }));
            }
            if let Some(reply) = job.test.take() {
                let _ = reply.try_send(result);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::settings::{Config, Destination};
    use crate::{
        native::reports::Path,
        rules::{Notification, Rule},
    };
    use zeroize::Zeroizing;

    fn available(filters: Vec<Filter>) -> Settings {
        let s = Settings::default();
        let dest = Destination {
            revision: 1,
            value: Zeroizing::new(String::new()),
            filters,
            paused: false,
        };
        s.config.replace(Some(Config {
            slack: Some(dest.clone()),
            script: Some(dest),
        }));
        s
    }
    fn event(path: Path, value: Value) -> Event {
        Event::Update {
            node: 3,
            path,
            value,
            at: Instant::now(),
        }
    }

    #[test]
    fn new_subscriptions_and_partial_outages_are_quiet_then_emit_edges() {
        let s = available(Filter::ALL.map(|(f, _, _)| f).to_vec());
        let awake = Event::Ready {
            node: 3,
            path: Path::Power(1),
            initial: Some(Value::Power(true)),
        };
        let lost = Event::Lost {
            node: 3,
            path: Path::Power(1),
        };
        for report in [awake, lost, awake] {
            s.observe(report, false, "Fixture", &[]);
            assert_eq!(s.slack.pending(), 0);
        }
        for report in [lost, lost, awake, awake] {
            s.observe(report, true, "Fixture", &[]);
        }
        for q in [&s.slack, &s.script] {
            assert_eq!(q.rx.try_recv().unwrap().alert.event, "offline");
            assert_eq!(q.rx.try_recv().unwrap().alert.event, "online");
            assert_eq!(q.pending(), 0);
        }
    }

    #[test]
    fn typed_events_filter_per_destination_without_losing_precision() {
        let s = available(Filter::ALL.map(|(f, _, _)| f).to_vec());
        s.config
            .borrow_mut()
            .as_mut()
            .unwrap()
            .script
            .as_mut()
            .unwrap()
            .filters = vec![Filter::Power];
        for (path, value, kind, expected) in [
            (Path::Power(2), Value::Power(false), "power", json!(false)),
            (
                Path::Button(2),
                Value::Button {
                    number: 12,
                    count: 2,
                },
                "button",
                json!(2),
            ),
            (Path::Motion(2), Value::Motion(true), "motion", json!(true)),
            (Path::Motion(2), Value::Motion(false), "clear", json!(false)),
            (
                Path::Boolean(2),
                Value::Boolean(true),
                "boolean",
                json!(true),
            ),
            (
                Path::Temperature(2),
                Value::Temperature(Some(-1450)),
                "temperature",
                json!(-14.5),
            ),
            (
                Path::Humidity(2),
                Value::Humidity(Some(4587)),
                "humidity",
                json!(45.87),
            ),
            (
                Path::Humidity(2),
                Value::Humidity(None),
                "humidity",
                Json::Null,
            ),
        ] {
            s.observe(event(path, value), false, "Fixture", &[]);
            let item = s.slack.rx.try_recv().unwrap().alert;
            assert_eq!(item.event, kind);
            assert_eq!(item.value, Some(expected));
            assert_eq!(item.endpoint, Some(2));
            assert_eq!(item.node.as_deref(), Some("3"));
            assert_eq!(item.device.as_deref(), Some("Fixture"));
        }
        assert_eq!(s.script.pending(), 1);
        assert_eq!(s.script.rx.try_recv().unwrap().alert.event, "power");
    }

    #[test]
    fn one_matching_rule_takes_precedence_and_pause_does_not_remove_global_filters() {
        let s = available(vec![Filter::Rules, Filter::Motion]);
        let r = Record {
            button_revision: None,
            id: "0000000000000002".into(),
            version: "0000000000000003".into(),
            name: "Occupancy".into(),
            enabled: true,
            origin: crate::rules::Origin::Dashboard,
            rule: Rule::Notify {
                trigger: Trigger::Motion {
                    motion: Target {
                        node: 3,
                        endpoint: 2,
                    },
                    occupied: true,
                },
            },
            notification: Some(Notification {
                notify: vec![Channel::Script],
                message: "Custom text".into(),
            }),
        };
        let report = event(Path::Motion(2), Value::Motion(true));
        s.observe(report, false, "Fixture", std::slice::from_ref(&r));
        assert_eq!(s.script.pending(), 1);
        assert_eq!(s.slack.pending(), 1);
        assert_eq!(s.script.rx.try_recv().unwrap().alert.message, "Custom text");
        assert_eq!(
            s.slack.rx.try_recv().unwrap().alert.message,
            "motion detected"
        );
        s.observe(
            report,
            false,
            "Fixture",
            &[Record {
                enabled: false,
                ..r.clone()
            }],
        );
        assert!(s.script.rx.try_recv().unwrap().rule.is_none());
        s.observe(
            event(Path::Motion(2), Value::Motion(false)),
            false,
            "Fixture",
            &[r],
        );
        assert_eq!(s.script.pending(), 0);
    }

    #[test]
    fn backpressure_is_bounded_and_destination_changes_discard_queued_jobs() {
        let s = available(vec![Filter::Power]);
        let report = event(Path::Power(2), Value::Power(true));
        for _ in 0..CAPACITY + 3 {
            s.observe(report, false, "Fixture", &[]);
        }
        assert_eq!(s.script.pending(), CAPACITY);
        assert_eq!(s.view().script.dropped, 3);
        assert_eq!(s.view().slack.dropped, 3);
        s.script.reset();
        assert_eq!(s.script.pending(), 0);
        assert_eq!(s.slack.pending(), CAPACITY);
    }
}
