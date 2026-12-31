//! Stable numeric form of a rule, independent of device names. Countdown
//! and editing metadata are stored separately and can never be supplied
//! as part of a proposed rule.
use anyhow::{Context, Result, bail, ensure};
use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{fmt, marker::PhantomData};

use super::{ButtonRule, Channel, MAX_DELAY, Notification, Record, Rule, Target, Trigger};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Spec {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    name: String,
    when: Trigger,
    #[serde(deserialize_with = "object")]
    then: Effects,
}

// Derived struct decoders can also accept positional arrays. Require a JSON
// object without collecting into a map first, which would hide duplicate keys.
pub(super) fn object<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<T, D::Error> {
    struct Object<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
        type Value = T;

        fn expecting(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt.write_str("an object")
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(Object(PhantomData))
}

// Keep the original field order for rules without notifications. Optional
// fields may be omitted, but JSON null is never a valid action value.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Effects {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    state: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    power: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    off_delay_secs: Option<u32>,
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

pub(super) fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn reference(target: Target) -> String {
    format!("{}-{}", target.node, target.endpoint)
}

fn target(value: &str) -> Result<Target> {
    const BAD: &str = "Use a device ID in node-endpoint form, for example 7-2.";
    let (node, endpoint) = value.split_once('-').context(BAD)?;
    let node = node.parse::<u64>().context(BAD)?;
    let endpoint = endpoint.parse::<u16>().context(BAD)?;
    let result = Target { node, endpoint };
    ensure!(
        (1..=0xffff_ffef_ffff_ffff).contains(&node)
            && (1..u16::MAX).contains(&endpoint)
            && value == reference(result),
        BAD
    );
    Ok(result)
}

pub(super) mod reference {
    use super::*;

    pub fn serialize<S: Serializer>(value: &Target, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&reference(*value))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Target, D::Error> {
        target(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

impl Spec {
    /// Keep one clause per line so editors can display the whole rule at a glance.
    /// Let serde escape every value, including quotes and spaces inside names.
    pub(crate) fn formatted(&self) -> String {
        fn clause(value: &impl Serialize) -> String {
            serde_json::to_string_pretty(value)
                .expect("primitive rule clause")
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

    pub(crate) fn from_record(record: &Record) -> Self {
        let (state, off_delay_secs) = match record.rule {
            Rule::Button(ButtonRule { on, .. }) | Rule::Contact { on, .. } => {
                (Some(if on { "on" } else { "off" }), None)
            }
            Rule::Motion { off_delay_secs, .. } => (Some("follow_motion"), Some(off_delay_secs)),
            Rule::Notify { .. } => (None, None),
        };
        let notification = record.notification.as_ref();
        Self {
            name: record.name.clone(),
            when: record.rule.trigger(),
            then: Effects {
                state: state.map(String::from),
                power: record.rule.target().map(reference),
                off_delay_secs,
                notify: notification.map(|n| n.notify.clone()),
                message: notification
                    .filter(|n| !n.message.is_empty())
                    .map(|n| n.message.clone()),
            },
        }
    }

    pub(crate) fn into_rule(self, updating: bool) -> Result<(String, Rule, Option<Notification>)> {
        self.when.validate()?;
        let Effects {
            state,
            power,
            off_delay_secs,
            notify,
            message,
        } = self.then;
        let notification = match (notify, message) {
            (None, None) => None,
            (None, Some(_)) => bail!("A notification message requires then.notify."),
            (Some(notify), message) => {
                ensure!(
                    message.as_ref().is_none_or(|text| !text.trim().is_empty()),
                    "Leave out message to use the default notification text."
                );
                let mut n = Notification {
                    notify,
                    message: message.unwrap_or_default(),
                };
                n.validate()?;
                n.message = n.message.trim().into();
                Some(n)
            }
        };
        let rule = match (self.when, state.as_deref(), power, off_delay_secs) {
            (trigger, None, None, None) => {
                ensure!(
                    notification.is_some(),
                    "Choose a power or notification action."
                );
                Rule::Notify { trigger }
            }
            (
                Trigger::Button { button, presses },
                Some(state @ ("on" | "off")),
                Some(power),
                None,
            ) => Rule::Button(ButtonRule {
                node: button.node,
                button: button.endpoint,
                presses,
                target: target(&power)?,
                on: state == "on",
            }),
            // The paired inventory must additionally confirm this is a
            // contact endpoint before the binding can be saved or used.
            (
                Trigger::Boolean { boolean, value },
                Some(state @ ("on" | "off")),
                Some(power),
                None,
            ) => Rule::Contact {
                sensor: boolean,
                closed: value,
                target: target(&power)?,
                on: state == "on",
            },
            (
                Trigger::Motion {
                    motion,
                    occupied: true,
                },
                Some("follow_motion"),
                Some(power),
                Some(off_delay_secs),
            ) => {
                ensure!(
                    updating || off_delay_secs <= MAX_DELAY,
                    "Choose a clear delay from 0 to 86400 seconds."
                );
                Rule::Motion {
                    sensor: motion,
                    target: target(&power)?,
                    off_delay_secs,
                    revision: 0,
                }
            }
            (Trigger::Button { .. }, ..) => {
                bail!("Button power requires on or off without a delay.")
            }
            (Trigger::Boolean { .. }, ..) => {
                bail!("Contact power requires on or off without a delay.")
            }
            (Trigger::Motion { occupied: true, .. }, ..) => {
                bail!("Motion power requires follow_motion and off_delay_secs.")
            }
            _ => bail!("This trigger supports notifications only."),
        };
        Ok((self.name, rule, notification))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{Change, MAX_MESSAGE, Origin, legacy_record};
    use serde_json::{Value, json};

    fn parse(value: &Value) -> Result<(String, Rule, Option<Notification>)> {
        serde_json::from_value::<Spec>(value.clone())?.into_rule(false)
    }

    #[test]
    fn old_power_actions_retain_their_exact_json() -> Result<()> {
        for text in [
            r#"{"when":{"button":"3-2","presses":2},"then":{"state":"off","power":"4-1"}}"#,
            r#"{"when":{"motion":"5-2"},"then":{"state":"follow_motion","power":"4-1","off_delay_secs":60}}"#,
        ] {
            let (_, rule, notification) = serde_json::from_str::<Spec>(text)?.into_rule(false)?;
            assert!(notification.is_none());
            let record = legacy_record(rule)?;
            assert_eq!(serde_json::to_string(&Spec::from_record(&record))?, text);
            let change = Change::Create {
                name: String::new(),
                rule,
                notification,
            };
            let mut value = serde_json::to_value(&change)?;
            assert!(value["create"].get("notification").is_none());
            assert_eq!(serde_json::from_value::<Change>(value.clone())?, change);
            value["create"]["notification"] = Value::Null;
            assert!(serde_json::from_value::<Change>(value).is_err());
        }
        Ok(())
    }

    #[test]
    fn contact_power_round_trips_both_edges_and_optional_alerts() -> Result<()> {
        for closed in [false, true] {
            let when = json!({"boolean":"8-1", "value":closed});
            for on in [false, true] {
                let mut spec = json!({"when":when,
                    "then":{"state":if on {"on"} else {"off"}, "power":"4-1"}});
                if on {
                    spec["then"]["notify"] = json!(["script"]);
                }
                let (name, rule, notification) = parse(&spec)?;
                assert!(legacy_record(rule).is_err());
                assert_eq!(
                    rule,
                    Rule::Contact {
                        sensor: Target {
                            node: 8,
                            endpoint: 1
                        },
                        closed,
                        target: Target {
                            node: 4,
                            endpoint: 1
                        },
                        on,
                    }
                );
                assert_eq!(serde_json::to_value(rule.trigger())?, when);
                let record = Record {
                    id: "8000000000000001".into(),
                    version: "8000000000000002".into(),
                    enabled: true,
                    origin: Origin::Mcp,
                    name,
                    rule,
                    notification,
                    button_revision: None,
                };
                let saved = serde_json::to_value(&record)?;
                assert_eq!(saved["rule"], spec);
                assert!(saved.get("countdown_revision").is_none());
                assert_eq!(serde_json::from_value::<Record>(saved)?, record);
            }
            for then in [
                json!({"state":"off","power":"4-1","off_delay_secs":0}),
                json!({"state":"follow_motion","power":"4-1"}),
                json!({"state":"toggle","power":"4-1"}),
                json!({"power":"4-1","notify":["slack"]}),
                json!({"state":"off","notify":["slack"]}),
            ] {
                assert!(parse(&json!({"when":when,"then":then})).is_err(), "{then}");
            }
        }
        Ok(())
    }

    #[test]
    fn all_notification_triggers_round_trip_in_records_and_specs() -> Result<()> {
        for when in [
            json!({"button":"3-1","presses":2}),
            json!({"motion":"5-2"}),
            json!({"motion":"5-2","occupied":false}),
            json!({"power":"4-1","on":true}),
            json!({"boolean":"8-1","value":false}),
        ] {
            let spec = json!({"name":"Entrance","when":when,
                "then":{"notify":["script","slack"], "message":"Door open 🔔"}});
            let (name, rule, notification) = parse(&spec)?;
            assert!(matches!(rule, Rule::Notify { .. }));
            assert_eq!(serde_json::to_value(rule.trigger())?, when);
            assert_eq!(rule.target(), None);
            assert!(legacy_record(rule).is_err());
            let record = Record {
                button_revision: None,
                id: "8000000000000001".into(),
                version: "8000000000000002".into(),
                name,
                enabled: true,
                origin: Origin::Mcp,
                rule,
                notification,
            };
            let saved = serde_json::to_string(&record)?;
            assert_eq!(serde_json::from_str::<Record>(&saved)?, record);
            assert_eq!(
                serde_json::from_str::<Value>(&Spec::from_record(&record).formatted())?,
                spec
            );
            assert!(!saved.contains("countdown_revision"));
        }
        Ok(())
    }

    #[test]
    fn combined_notifications_use_the_power_trigger_and_canonical_defaults() -> Result<()> {
        for mut spec in [
            json!({"when":{"button":"3-1","presses":1},
                "then":{"notify":["script"],"state":"on","power":"4-1"}}),
            json!({"when":{"motion":"5-2","occupied":true},
                "then":{"notify":["script"],"state":"follow_motion","power":"4-1","off_delay_secs":90}}),
        ] {
            let (_, rule, notification) = parse(&spec)?;
            let mut record = legacy_record(rule)?;
            record.notification = notification;
            assert_eq!(record.notification.as_ref().unwrap().message, "");
            assert!(rule.target().is_some());
            spec["when"].as_object_mut().unwrap().remove("occupied");
            assert_eq!(serde_json::to_value(Spec::from_record(&record))?, spec);
            assert_eq!(serde_json::to_value(rule.trigger())?, spec["when"]);
        }
        Ok(())
    }

    #[test]
    fn malformed_triggers_actions_channels_and_messages_are_rejected() {
        let button = json!({"button":"3-1","presses":1});
        let action = json!({"notify":["slack"]});
        for when in [
            json!({"button":"3-1","presses":0}),
            json!({"motion":"5-2","occupied":null}),
            json!({"power":"4-1"}),
            json!({"boolean":"8-1","value":1}),
            json!({"boolean":"08-1","value":true}),
            json!({"motion":"5-0"}),
            json!({"power":"4-1","on":true,"extra":true}),
            json!(["3-1", 1]),
        ] {
            assert!(
                parse(&json!({"when":when,"then":action})).is_err(),
                "{when}"
            );
        }
        for then in [
            json!({}),
            json!({"notify":[]}),
            json!({"notify":null}),
            json!({"notify":"slack"}),
            json!({"notify":["email"]}),
            json!({"notify":["slack","slack"]}),
            json!({"notify":[{"slack":null}]}),
            json!({"message":"no channel"}),
            json!({"notify":["slack"],"message":null}),
            json!({"notify":["script"],"url":"no"}),
            json!({"notify":["script"],"power":null}),
            json!({"notify":["script"],"state":"on"}),
            json!({"notify":["script"],"off_delay_secs":0}),
            json!({"notify":["script"],"power":"4-1","state":"on","off_delay_secs":null}),
            json!({"notify":["script"],"power":"4-1","state":"on","off_delay_secs":1}),
            json!(["on", "4-1"]),
        ] {
            assert!(
                parse(&json!({"when":button,"then":then})).is_err(),
                "{then}"
            );
        }
        for when in [
            json!({"power":"4-1","on":true}),
            json!({"boolean":"8-1","value":false}),
            json!({"motion":"5-2","occupied":false}),
        ] {
            assert!(parse(&json!({"when":when,
                "then":{"power":"4-1","state":"follow_motion","off_delay_secs":0,"notify":["script"]}})).is_err());
        }
        let message =
            |text: &str| json!({"when":button,"then":{"notify":["slack"],"message":text}});
        assert!(parse(&message(&"東".repeat(MAX_MESSAGE))).is_ok());
        for text in [
            "",
            "  ",
            "line\nbreak",
            "bidi\u{202e}",
            &"東".repeat(MAX_MESSAGE + 1),
        ] {
            assert!(parse(&message(text)).is_err());
        }
        for text in [
            r#"{"when":{"motion":"5-2","motion":"8-2"},"then":{"notify":["slack"]}}"#,
            r#"{"when":{"motion":"5-2"},"then":{"notify":["slack"],"notify":["script"]}}"#,
        ] {
            assert!(serde_json::from_str::<Spec>(text).is_err());
        }
    }
}
