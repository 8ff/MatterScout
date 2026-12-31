//! Only named, first-class capabilities enter the public inventory. An
//! optional battery or meter attribute is not a subscribable rule trigger.
use std::collections::HashMap;

use serde::Serialize;
use serde_json::{Value as Json, json};

use crate::native::{
    labels::Label,
    readings,
    reports::{Path, Value},
    store::Node,
    watch,
};

/// Discovery and availability are separate. A manually readable device
/// can be fully paired without ever opening a subscription.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReadingMode {
    Pending,
    Unsupported,
    OnDemand,
    Live,
}

impl ReadingMode {
    pub(super) fn new(pending: bool, live: bool, on_demand: bool) -> Self {
        if pending {
            Self::Pending
        } else if live {
            Self::Live
        } else if on_demand {
            Self::OnDemand
        } else {
            Self::Unsupported
        }
    }

    pub(super) fn no_rules(&self) -> &'static str {
        match self {
            Self::Pending => "Finish pairing to use this device.",
            Self::Unsupported => {
                "Paired. MatterScout has no supported readings, rule events or actions for this device."
            }
            Self::OnDemand => {
                "Dashboard readings on demand only. This device has no rule events or actions."
            }
            Self::Live => "Readings only. This device has no rule events or actions.",
        }
    }

    fn availability(&self, subscribed: usize, total: usize) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Unsupported | Self::OnDemand => "unknown",
            Self::Live if subscribed == 0 => "offline",
            Self::Live if subscribed < total => "partial",
            Self::Live => "online",
        }
    }
}

fn sample(path: Path, value: Option<Value>) -> (&'static str, Json) {
    match (path, value) {
        (Path::Power(_), Some(Value::Power(on))) => ("power", json!(on)),
        (Path::Power(_), _) => ("power", Json::Null),
        (Path::Boolean(_), Some(Value::Boolean(v))) => ("boolean_state", json!(v)),
        (Path::Boolean(_), _) => ("boolean_state", Json::Null),
        (Path::Motion(_), Some(Value::Motion(v))) => ("motion", json!(v)),
        (Path::Motion(_), _) => ("motion", Json::Null),
        (Path::Button(_), Some(Value::Button { count, .. })) => ("last_presses", json!(count)),
        (Path::Button(_), _) => ("last_presses", Json::Null),
        (Path::Temperature(_), Some(Value::Temperature(Some(v)))) if v >= -27315 => {
            ("temperature_c", json!(f64::from(v) / 100.0))
        }
        (Path::Temperature(_), _) => ("temperature_c", Json::Null),
        (Path::Humidity(_), Some(Value::Humidity(Some(v)))) if v <= 10_000 => {
            ("humidity_percent", json!(f64::from(v) / 100.0))
        }
        (Path::Humidity(_), _) => ("humidity_percent", Json::Null),
    }
}

pub(in crate::native) fn device(
    node: &Node,
    current: &HashMap<Path, Option<Value>>,
    label: &Label,
    legacy: bool,
) -> Json {
    let mut inputs = vec![];
    let mut notification_inputs = vec![];
    let mut outputs = vec![];
    let mut live = vec![];
    let mut subscribed = 0;
    let mut on_demand = vec![];
    if node.active() {
        for raw in &node.paths {
            if let Some(path) = watch::path_of(raw) {
                let ep = watch::endpoint(path);
                let subscription = current.get(&path);
                subscribed += usize::from(subscription.is_some());
                let (mut measurement, mut value) = sample(path, subscription.copied().flatten());
                if matches!(path, Path::Boolean(_)) && node.is_contact(ep) {
                    measurement = "contact";
                    value = match value.as_bool() {
                        Some(true) => json!("closed"),
                        Some(false) => json!("open"),
                        None => Json::Null,
                    };
                }
                let mut reading = json!({"endpoint":ep,"subscribed":subscription.is_some(),
                    "measurement":measurement,"value":value});
                if matches!(path, Path::Button(_)) {
                    reading["button"] = json!(label.button(ep));
                    reading["last_event"] = match reading["value"].as_u64() {
                        Some(1) => json!("single_press"),
                        Some(2) => json!("double_press"),
                        _ => Json::Null,
                    };
                }
                live.push(reading);
                // Numeric selectors are only needed by old local stdio clients.
                if !legacy || ep == 0 {
                    continue;
                }
                let reference = format!("{}-{ep}", node.id);
                match path {
                    Path::Power(_) => {
                        outputs
                            .push(json!({"power":reference,"states":["on","off","follow_motion"]}));
                        notification_inputs.push(json!({"power":reference,"on":[true,false]}));
                    }
                    Path::Boolean(_) => {
                        let boolean = json!({"boolean":reference,"value":[true,false]});
                        if node.is_contact(ep) {
                            inputs.push(boolean.clone());
                        }
                        notification_inputs.push(boolean);
                    }
                    Path::Button(_) => {
                        let button = json!({"button":reference,"presses":[1,2]});
                        inputs.push(button.clone());
                        notification_inputs.push(button);
                    }
                    Path::Motion(_) => {
                        inputs.push(json!({"motion":reference}));
                        notification_inputs
                            .push(json!({"motion":reference,"occupied":[true,false]}));
                    }
                    _ => (),
                }
            } else if let Some((measurement, ep)) = readings::on_demand(raw) {
                on_demand.push(json!({"endpoint":ep,"measurement":measurement}));
            }
        }
    }
    let mode = ReadingMode::new(!node.active(), !live.is_empty(), !on_demand.is_empty());
    let mut item = json!({
        "node":node.id.to_string(), "product":node.name,
        "name":if label.name.is_empty() {&node.name} else {&label.name},
        "room":label.room, "pending":!node.active(),
        "online":subscribed > 0,
        "availability":mode.availability(subscribed, live.len()),
        "reading_mode":mode,
        "live":live, "additional_readings_in_dashboard":on_demand,
    });
    if legacy {
        item["rule_inputs"] = Json::Array(inputs);
        item["notification_inputs"] = Json::Array(notification_inputs);
        item["power_outputs"] = Json::Array(outputs);
    }
    item
}
