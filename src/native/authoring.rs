//! The editor and agents speak in names. Only the live gateway resolves them
//! to permanent Matter bindings. Numeric input remains accepted for migration.
mod catalog;
mod devices;
mod directory;
pub(super) use directory::{Directory, EventChoice};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::json;
use serde_json::{Map, Value};

use crate::rules::{Change, Key, MAX_DELAY, MAX_MESSAGE, Record, Spec};
pub(super) use catalog::{capabilities, tools};
pub(super) use devices::device;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Operation {
    // Existing local stdio processes use Devices and need v2 selectors
    // until they reconnect. New clients see only the named vocabulary.
    Devices,
    Inventory,
    Capabilities,
    Rules,
    Proposal {
        rule: Value,
        original: Option<Key>,
        catalog_version: String,
        dry_run: bool,
    },
    Edit {
        change: Change,
        dry_run: bool,
    },
}

/// Keep `rule list` useful on a stopped installation and in offline backups.
pub(crate) fn saved_summaries(records: &[Record]) -> Result<Vec<String>> {
    use super::{dashboard::Card, labels, store::Store};
    let mut labels = labels::list()?;
    let cards: Vec<_> = Store::inventory(std::path::Path::new("state/native"))?
        .iter()
        .map(|node| {
            let mut card = Card::inventory(node);
            card.label = labels.remove(&node.id).unwrap_or_default();
            card
        })
        .collect();
    let directory = Directory::new(&cards);
    Ok(records.iter().map(|r| directory.summary(r)).collect())
}

pub(super) fn pretty_rule(record: &Record) -> String {
    Spec::from_record(record).formatted()
}

pub(super) fn examples() -> impl Iterator<Item = String> {
    catalog::examples().into_iter().map(directory::example)
}

fn key(args: &mut Map<String, Value>) -> Result<Key> {
    let mut token = |field: &str| -> Result<String> {
        if let Some(Value::String(value)) = args.remove(field)
            && value.len() == 16
            && value.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
        {
            return Ok(value);
        }
        bail!("Pass the current id and version from list_rules.");
    };
    Ok(Key {
        id: token("id")?,
        version: token("version")?,
    })
}

const BAD_SPEC: &str = "Check the when and then fields. Use one trigger, exact node-endpoint IDs such as 7-2 and only the fields shown in the examples. Remove duplicate keys.";

/// Return whether the rule has a power target. Spec::into_rule checks
/// channel uniqueness and message contents for all entry points.
fn validate_effect(then: &Map<String, Value>) -> Result<bool> {
    ensure!(
        then.keys().all(|field| matches!(
            field.as_str(),
            "power" | "state" | "off_delay_secs" | "notify" | "message"
        )),
        "Use only then.power, state, off_delay_secs, notify and message. Notification destinations are configured separately."
    );
    if let Some(notify) = then.get("notify") {
        const CHANNELS: &str =
            "Set then.notify to [\"slack\"], [\"script\"] or [\"slack\", \"script\"].";
        let channels = notify.as_array().context(CHANNELS)?;
        ensure!(
            !channels.is_empty()
                && channels
                    .iter()
                    .all(|c| matches!(c.as_str(), Some("slack" | "script"))),
            CHANNELS
        );
    }
    if let Some(message) = then.get("message") {
        ensure!(
            then.contains_key("notify"),
            "Add then.notify to send then.message, or remove the message."
        );
        ensure!(
            message.is_string(),
            "Use up to {MAX_MESSAGE} plain text characters in then.message or omit it for the default message."
        );
    }
    if let Some(power) = then.get("power") {
        ensure!(
            power.is_string(),
            "Set then.power to the ID of a plug or light, for example \"4-1\"."
        );
        Ok(true)
    } else {
        ensure!(
            !then.contains_key("state") && !then.contains_key("off_delay_secs"),
            "Set then.power to use then.state or then.off_delay_secs."
        );
        ensure!(
            then.contains_key("notify"),
            "Add a power action, then.notify, or both."
        );
        Ok(false)
    }
}

fn validate_shape(value: &Value) -> Result<()> {
    let (Some(when), Some(then)) = (value["when"].as_object(), value["then"].as_object()) else {
        bail!("Use one rule with when and then objects.");
    };
    if let Some(title) = value.get("name") {
        let title = title
            .as_str()
            .context("Use a string for name or leave the field out.")?;
        ensure!(
            title.chars().count() <= 80,
            "Rule name exceeds 80 characters."
        );
    }
    // Give authors an actionable hint for common edits before strict serde
    // decoding. Unknown fields and duplicate keys still fail that decoding.
    let has_power = validate_effect(then)?;
    match (
        when.get("button"),
        when.get("motion"),
        when.get("power"),
        when.get("boolean"),
    ) {
        (Some(_), None, None, None) => {
            ensure!(
                matches!(when.get("presses").and_then(Value::as_u64), Some(1 | 2)),
                "Set when.presses to the number 1 or 2."
            );
            ensure!(
                !has_power
                    || matches!(
                        then.get("state").and_then(Value::as_str),
                        Some("on" | "off")
                    ),
                "For a button, set then.state to \"on\" or \"off\"."
            );
            ensure!(
                !then.contains_key("off_delay_secs"),
                "Only motion can use then.off_delay_secs."
            );
        }
        (None, Some(_), None, None) => {
            if let Some(occupied) = when.get("occupied") {
                let occupied = occupied
                    .as_bool()
                    .context("Set when.occupied to true or false.")?;
                ensure!(
                    !has_power || occupied,
                    "Motion clear (when.occupied false) can only send notifications. Remove the power action."
                );
            }
            if !has_power {
                return Ok(());
            }
            ensure!(
                then.get("state").and_then(Value::as_str) == Some("follow_motion"),
                "For motion, set then.state to \"follow_motion\"."
            );
            ensure!(
                then.get("off_delay_secs")
                    .and_then(Value::as_u64)
                    .is_some_and(|n| u32::try_from(n).is_ok()),
                "Set then.off_delay_secs to a whole number of seconds from 0 to {MAX_DELAY}."
            );
        }
        (None, None, Some(_), None) | (None, None, None, Some(_)) => {
            ensure!(
                !has_power || when.contains_key("boolean"),
                "Power state changes can only send notifications. Remove the power action."
            );
            let field = if when.contains_key("power") {
                "on"
            } else {
                "value"
            };
            ensure!(
                when.get(field).is_some_and(Value::is_boolean),
                "Set when.{field} to true or false."
            );
        }
        _ => bail!(
            "Set exactly one of when.button, when.motion, when.power or when.boolean to a device ID."
        ),
    }
    Ok(())
}

fn change(spec: Spec, original: Option<Key>) -> Result<Change> {
    let (name, rule, notification) = spec.into_rule(original.is_some())?;
    Ok(match original {
        Some(key) => Change::Update {
            key,
            name,
            rule,
            notification,
        },
        None => Change::Create {
            name,
            rule,
            notification,
        },
    })
}

pub(super) fn json_change(text: &str, original: Option<Key>) -> Result<Change> {
    let value = serde_json::from_str(text)
        .map_err(|err| anyhow::anyhow!("Check the JSON syntax. {err}."))?;
    validate_shape(&value)?;
    // Decode from the original text to reject duplicate object members.
    let spec = serde_json::from_str(text).context(BAD_SPEC)?;
    change(spec, original)
}

/// Decode before opening a socket. Even a malformed tool call cannot be
/// interpreted as e.g. a direct power, commissioning or device-read request.
pub(super) fn parse(name: &str, mut args: Map<String, Value>) -> Result<Operation> {
    let result = match name {
        "list_devices" => Operation::Inventory,
        "get_capabilities" => Operation::Capabilities,
        "list_rules" => Operation::Rules,
        "create_rule" | "update_rule" | "validate_rule" => {
            let dry_run = name == "validate_rule";
            let update = name == "update_rule"
                || (dry_run && (args.contains_key("id") || args.contains_key("version")));
            let value = args
                .remove("rule")
                .context("Pass a rule object with when and then.")?;
            let original = if update { Some(key(&mut args)?) } else { None };
            if directory::is_named(&value) || args.contains_key("catalog_version") {
                let Some(Value::String(catalog_version)) = args.remove("catalog_version") else {
                    bail!(
                        "Copy catalog_version from list_devices alongside rule. Refresh list_rules as well."
                    );
                };
                ensure!(
                    catalog_version.len() == 16
                        && catalog_version
                            .bytes()
                            .all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f')),
                    "Use the current catalog_version from list_devices."
                );
                Operation::Proposal {
                    rule: value,
                    original,
                    catalog_version,
                    dry_run,
                }
            } else {
                validate_shape(&value)?;
                let spec: Spec = serde_json::from_value(value).context(BAD_SPEC)?;
                let change = change(spec, original)?;
                Operation::Edit { change, dry_run }
            }
        }
        "set_rule_enabled" => {
            let key = key(&mut args)?;
            let Some(Value::Bool(enabled)) = args.remove("enabled") else {
                bail!("Set enabled to true or false.");
            };
            Operation::Edit {
                change: Change::SetEnabled { key, enabled },
                dry_run: false,
            }
        }
        "delete_rule" => Operation::Edit {
            change: Change::Delete {
                key: key(&mut args)?,
            },
            dry_run: false,
        },
        _ => bail!("Unknown gateway tool"),
    };
    ensure!(
        args.is_empty(),
        "Unexpected arguments. Use only the fields in the tool schema."
    );
    Ok(result)
}

#[cfg(test)]
mod tests;
