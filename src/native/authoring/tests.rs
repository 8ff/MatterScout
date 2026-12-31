use super::*;
use crate::{
    native::{
        dashboard::Card,
        labels::Label,
        reports::{Path, Value as Sample},
        store::{Node, boolean_descriptor},
    },
    rules::{self, Origin, Rule},
};
use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU8,
};

fn operation(name: &str, args: Value) -> Result<Operation> {
    parse(name, args.as_object().unwrap().clone())
}

fn example_cards() -> Vec<Card> {
    let card = |node, name: &str, path| Card {
        node,
        name: name.into(),
        paths: vec![path],
        ..Default::default()
    };
    let mut switch = card(3, "Desk switch", Path::Button(1));
    switch.paths.push(Path::Button(2));
    switch.label.buttons = [(1, "OFF".into()), (2, "ON".into())].into();
    let mut door = card(8, "Entry door", Path::Boolean(1));
    door.contacts = vec![1];
    let mut entry_switch = card(21, "Entry switch", Path::Button(1));
    entry_switch.paths.push(Path::Button(2));
    entry_switch.label.buttons = switch.label.buttons.clone();
    let mut workshop = card(24, "Workshop switch", Path::Button(1));
    workshop.label.buttons.insert(1, "Chime".into());
    vec![
        switch,
        card(4, "Desk lamp", Path::Power(1)),
        card(5, "Hall sensor", Path::Motion(2)),
        card(6, "Hall light", Path::Power(1)),
        door,
        card(10, "Generic", Path::Boolean(1)),
        entry_switch,
        card(22, "Entry light", Path::Power(1)),
        card(23, "Entry motion", Path::Motion(2)),
        workshop,
    ]
}

// Exercise what readers actually paste into the editor or an MCP client.
// The examples use fictional labels and never need a running gateway.
#[test]
fn documentation_rule_examples_preview_against_the_sample_inventory() -> Result<()> {
    let directory = Directory::new(&example_cards());
    for (page, markdown) in [
        ("README", include_str!("../../../README.md")),
        ("Rules", include_str!("../../../docs/rules.md")),
        ("Agents", include_str!("../../../docs/agents.md")),
        (
            "Notifications",
            include_str!("../../../docs/notifications.md"),
        ),
    ] {
        let mut previews = 0;
        for block in markdown.split("```json").skip(1) {
            let (text, _) = block.split_once("```").context("Unclosed JSON example")?;
            let mut example: Value =
                serde_json::from_str(text).with_context(|| format!("Invalid JSON in {page}"))?;
            if example.get("jsonrpc").is_some() || example.get("timestamp_ms").is_some() {
                continue; // A wire request or an example script payload.
            }
            let change = if page == "Agents" {
                assert!(example["catalog_version"].is_string());
                example["catalog_version"] = json!(directory.version());
                let Operation::Proposal {
                    rule,
                    original,
                    catalog_version,
                    dry_run: true,
                } = operation("validate_rule", example)?
                else {
                    bail!("Expected a named rule preview in {page}");
                };
                directory.proposal(rule, original, &catalog_version)
            } else {
                directory.json_change(text, None, Some(directory.version()))
            }
            .with_context(|| format!("Invalid rule example in {page}: {text}"))?;
            assert!(directory.preview(&change, &[]).is_some(), "{page}");
            previews += 1;
        }
        // The quick start uses the form. The linked guides carry the
        // copyable examples. Check any JSON added to the README as well.
        if page == "README" {
            assert!(markdown.contains("](docs/rules.md)"));
        } else {
            assert!(previews > 0, "No rule examples found in {page}");
        }
    }
    Ok(())
}

#[test]
fn schemas_and_examples_match_the_public_vocabulary() -> Result<()> {
    let capabilities = capabilities(true);
    let schema = &capabilities["rule_schema"];
    let effect = &schema["properties"]["then"]["properties"];
    assert_eq!(
        effect["notify"]["items"]["enum"],
        json!(["slack", "script"])
    );
    assert_eq!(effect["notify"]["uniqueItems"], true);
    assert_eq!(effect["notify"]["minItems"], 1);
    assert_eq!(effect["notify"]["maxItems"], 2);
    assert_eq!(effect["message"]["maxLength"], MAX_MESSAGE);
    let mut names = HashSet::new();
    for tool in tools() {
        let name = tool.name.to_string();
        assert!(names.insert(name.clone()));
        assert_eq!(tool.input_schema["additionalProperties"], false);
        if matches!(
            name.as_str(),
            "validate_rule" | "create_rule" | "update_rule"
        ) {
            let portable = &tool.input_schema["properties"]["rule"];
            assert_eq!(portable["properties"], schema["properties"]);
            assert!(portable.get("oneOf").is_none() && portable.get("allOf").is_none());
            assert!(
                tool.input_schema["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item == "catalog_version")
            );
        }
        let read_only = matches!(
            name.as_str(),
            "list_devices" | "get_capabilities" | "list_rules" | "validate_rule"
        );
        let hints = tool.annotations.unwrap();
        assert_eq!(hints.open_world_hint, Some(!read_only));
        assert_eq!(hints.read_only_hint, Some(read_only));
    }
    assert_eq!(names.len(), 8);
    for read in ["list_devices", "get_capabilities", "list_rules"] {
        operation(read, json!({}))?;
        assert!(operation(read, json!({"node":"7"})).is_err());
    }
    let samples = capabilities["examples_using_sample_names"]
        .as_array()
        .unwrap();
    assert_eq!(samples.len(), 5);
    let directory = Directory::new(&example_cards());
    let resolve = |op: Operation, expected_preview: bool| -> Result<Change> {
        let Operation::Proposal {
            rule,
            original,
            catalog_version,
            dry_run,
        } = op
        else {
            panic!()
        };
        assert_eq!(dry_run, expected_preview);
        directory.proposal(rule, original, &catalog_version)
    };
    for (index, item) in samples.iter().enumerate() {
        let Change::Create {
            name,
            rule,
            notification,
        } = resolve(
            operation(
                "validate_rule",
                json!({"rule":item,"catalog_version":directory.version()}),
            )?,
            true,
        )?
        else {
            panic!()
        };
        assert_eq!(notification.is_some(), index >= 3);
        let record = Record {
            button_revision: None,
            id: "0102030405060708".into(),
            version: "1020304050607080".into(),
            name,
            rule,
            notification,
            enabled: true,
            origin: Origin::Dashboard,
        };
        let pretty = directory.pretty(&record);
        assert_eq!(serde_json::from_str::<Value>(&pretty)?, *item);
        assert_eq!(examples().nth(index).unwrap(), pretty);
        let public = directory.describe(&record, &[]);
        assert_eq!(public["rule"], *item);
        assert_eq!(directory.result(&record, &[], true, false)["rule"], *item);
        assert!(!public.to_string().contains("revision"));
        let args = json!({"rule":item,"id":record.id,"version":record.version,"catalog_version":directory.version()});
        let edit = resolve(operation("update_rule", args.clone())?, false)?;
        assert!(
            directory.json_change(&pretty, Some(record.key()), Some(directory.version()))? == edit
        );
        let Change::Update {
            key,
            rule: round_trip,
            notification: edited,
            ..
        } = edit
        else {
            panic!()
        };
        assert_eq!(key, record.key());
        assert_eq!(round_trip, rule);
        assert_eq!(edited, record.notification);
        assert!(operation("create_rule", args).is_err());
    }
    Ok(())
}

#[test]
fn notifications_share_the_json_and_mcp_syntax() -> Result<()> {
    for when in [
        json!({"button":"7-2","presses":2}),
        json!({"motion":"5-2"}),
        json!({"motion":"5-2","occupied":false}),
        json!({"power":"4-1","on":true}),
        json!({"power":"4-1","on":false}),
        json!({"boolean":"8-1","value":true}),
        json!({"boolean":"8-1","value":false}),
    ] {
        let item = json!({"when":when,"then":{"notify":["script","slack"],"message":"é".repeat(MAX_MESSAGE)}});
        let edit = json_change(&item.to_string(), None)?;
        assert!(
            operation("validate_rule", json!({"rule":item}))?
                == Operation::Edit {
                    change: edit.clone(),
                    dry_run: true
                }
        );
        let Change::Create {
            rule: Rule::Notify { trigger },
            notification: Some(notification),
            ..
        } = edit
        else {
            panic!()
        };
        assert_eq!(serde_json::to_value(trigger)?, when);
        assert_eq!(serde_json::to_value(notification)?, item["then"]);
    }
    let combined = json!({"when":{"motion":"5-2","occupied":true},
        "then":{"power":"4-1","state":"follow_motion","off_delay_secs":90,"notify":["script"]}});
    let Change::Create {
        rule: Rule::Motion {
            off_delay_secs: 90, ..
        },
        notification: Some(notification),
        ..
    } = json_change(&combined.to_string(), None)?
    else {
        panic!()
    };
    assert!(notification.message.is_empty());
    Ok(())
}

#[test]
fn malformed_channels_and_notification_destinations_are_rejected() {
    let base = json!({"when":{"motion":"5-2"},"then":{"notify":["slack"]}});
    let reject = |item: Value| {
        assert!(json_change(&item.to_string(), None).is_err(), "{item}");
        for name in ["validate_rule", "create_rule"] {
            assert!(operation(name, json!({"rule":item})).is_err(), "{item}");
        }
    };
    for channels in [
        json!([]),
        json!(null),
        json!("slack"),
        json!(["Slack"]),
        json!(["slack", "slack"]),
        json!(["script", "slack", "script"]),
        json!(["webhook"]),
        json!(["/tmp/run"]),
        json!([{"script":"arbitrary"}]),
        json!([true]),
    ] {
        let mut item = base.clone();
        item["then"]["notify"] = channels;
        reject(item);
    }
    for message in [
        json!(null),
        json!(true),
        json!(" "),
        json!("two\nlines"),
        json!("abc\u{202e}"),
        json!("é".repeat(MAX_MESSAGE + 1)),
    ] {
        let mut item = base.clone();
        item["then"]["message"] = message;
        reject(item);
    }
    for field in [
        "script", "path", "command", "args", "webhook", "url", "token", "settings",
    ] {
        let mut item = base.clone();
        item["then"][field] = json!("arbitrary");
        reject(item);
    }
    for then in [
        json!({}),
        json!({"message":"Missing channels"}),
        json!({"power":"4-1","state":"follow_motion","off_delay_secs":10,"message":"No channel"}),
        json!({"notify":["slack"],"state":"on"}),
        json!({"notify":["script"],"off_delay_secs":30}),
    ] {
        reject(json!({"when":base["when"], "then":then}));
    }
    assert!(
        json_change(
            r#"{"when":{"motion":"5-2"},"then":{"notify":["script"],"notify":["slack"]}}"#,
            None
        )
        .is_err()
    );
}

#[test]
fn notification_inputs_do_not_expand_power_control() {
    for when in [
        json!({"power":"4-1","on":true}),
        json!({"motion":"5-2","occupied":false}),
    ] {
        for then in [
            json!({"power":"4-1","state":"off","notify":["slack"]}),
            json!({"power":"4-1","state":"follow_motion","off_delay_secs":1,"notify":["script"]}),
        ] {
            assert!(operation("create_rule", json!({"rule":{"when":when,"then":then}})).is_err());
        }
    }
    for when in [
        json!({"power":"4-1"}),
        json!({"power":"4-1","on":"true"}),
        json!({"boolean":"8-1","value":1}),
        json!({"boolean":"8-1","on":true}),
        json!({"motion":"5-2","occupied":0}),
        json!({"motion":"5-2","on":true}),
        json!({"button":"7-1","presses":1,"power":"4-1","on":true}),
    ] {
        let item = json!({"when":when,"then":{"notify":["script"]}});
        assert!(
            operation("validate_rule", json!({"rule":item})).is_err(),
            "{item}"
        );
    }
}

#[test]
fn narrow_actions_and_wrong_trigger_combinations_are_rejected() {
    let spec = json!({"when":{"button":"7-2","presses":1},"then":{"power":"4-1","state":"on"}});
    for (field, value) in [
        ("when", json!({"button":"7-1","presses":0})),
        ("when", json!({"button":"7-1","presses":3})),
        ("when", json!({"button":"7-1","presses":1,"motion":"5-2"})),
        ("when", json!({"button":"7-1","presses":"1"})),
        ("when", json!({"motion":"5-2"})),
        ("when", json!({"temperature":"6-2","above":19})),
        ("when", json!(["7-1", 1])),
        (
            "then",
            json!({"power":"4-1","state":"on","off_delay_secs":3}),
        ),
        (
            "then",
            json!({"power":"4-1","state":"follow_motion","off_delay_secs":1}),
        ),
        ("then", json!({"power":"4-1","state":"toggle"})),
        (
            "then",
            json!({"power":"4-1","state":"on","command":"other"}),
        ),
        ("then", json!({"url":"http://example.invalid/"})),
        ("enabled", json!(true)),
        ("revision", json!(1)),
        ("name", json!("x".repeat(81))),
    ] {
        let mut bad = spec.clone();
        bad[field] = value;
        assert!(
            operation("create_rule", json!({"rule":bad})).is_err(),
            "{bad}"
        );
    }
    for field in [
        "node", "command", "script", "id", "version", "origin", "enabled", "force",
    ] {
        let mut args = json!({"rule":spec});
        args[field] = json!("0123456789abcdef");
        assert!(operation("validate_rule", args).is_err(), "{field}");
    }
    for method in [
        "power",
        "read",
        "pair",
        "refresh",
        "exec",
        "update_rule",
        "delete_rule",
        "set_rule_enabled",
    ] {
        assert!(operation(method, json!({"rule":spec})).is_err());
    }
    for value in [json!(null), json!(-1), json!(86401), json!(1.5), json!("1")] {
        assert!(
            operation(
                "create_rule",
                json!({"rule":{"when":{"motion":"5-2"},"then":{
             "power":"4-1","state":"follow_motion","off_delay_secs":value}}})
            )
            .is_err()
        );
    }
    for bad in [
        "0004-1",
        "0-1",
        "4-0",
        "4-65535",
        "4-01",
        "4-+1",
        "4-1 ",
        "1-2-3",
        "+4-1",
        "18446744073709551615-1",
    ] {
        let mut value = spec.clone();
        value["then"]["power"] = json!(bad);
        assert!(operation("validate_rule", json!({"rule":value})).is_err());
    }
}

#[test]
fn inventory_has_stable_references_and_no_fabric_or_private_state() {
    let mut node = Node {
        id: 9_007_199_254_740_993,
        vendor: 0x117c,
        product: 7,
        name: "Fixture".into(),
        paths: [
            "1/59/65532",
            "2/1030/0",
            "3/6/0",
            "4/1026/0",
            "4/1029/0",
            "5/69/0",
            "0/47/12",
            "6/1024/0",
            "7/144/8",
            "7/145/1",
            "0/47/11",
            "0/6/0",
        ]
        .into_iter()
        .map(String::from)
        .collect(),
        device_index: NonZeroU8::new(2),
        pending_index: None,
    };
    let readings = HashMap::from([
        (Path::Button(1), None),
        (Path::Temperature(4), Some(Sample::Temperature(Some(2199)))),
        (Path::Humidity(4), Some(Sample::Humidity(Some(10001)))),
        (Path::Power(3), Some(Sample::Power(false))),
        (Path::Boolean(5), Some(Sample::Boolean(true))),
    ]);
    let label = Label {
        name: "Wall switch".into(),
        room: "Studio".into(),
        ..Default::default()
    };
    let value = device(&node, &readings, &label, true);
    assert_eq!(value["node"], "9007199254740993");
    assert_eq!(value["name"], "Wall switch");
    assert_eq!(value["product"], "Fixture");
    assert_eq!(value["room"], "Studio");
    assert_eq!(
        value["rule_inputs"],
        json!([{"button":"9007199254740993-1","presses":[1,2]},{"motion":"9007199254740993-2"}])
    );
    assert_eq!(
        value["notification_inputs"],
        json!([
            {"button":"9007199254740993-1","presses":[1,2]},
            {"motion":"9007199254740993-2","occupied":[true,false]},
            {"power":"9007199254740993-3","on":[true,false]},
            {"boolean":"9007199254740993-5","value":[true,false]}
        ])
    );
    assert_eq!(value["power_outputs"].as_array().unwrap().len(), 1);
    assert_eq!(value["live"][1]["subscribed"], false);
    assert_eq!(value["live"][2]["value"], false);
    assert_eq!(value["live"][3]["value"], 21.99);
    assert!(value["live"][4]["value"].is_null());
    assert_eq!(
        value["additional_readings_in_dashboard"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    assert_eq!(value["live"][5]["value"], true);
    assert!(value.get("device_index").is_none());
    assert!(value.get("paths").is_none());
    node.pending_index = node.device_index.take();
    let pending = device(&node, &readings, &label, true);
    for field in [
        "rule_inputs",
        "notification_inputs",
        "power_outputs",
        "live",
        "additional_readings_in_dashboard",
    ] {
        assert_eq!(pending[field], json!([]));
    }
    assert_eq!(pending["pending"], true);
    assert_eq!(pending["online"], false);
    assert_eq!(pending["availability"], "pending");
    assert_eq!(pending["reading_mode"], "pending");
}

fn accessory(paths: &[&str]) -> Node {
    Node {
        id: 41,
        vendor: 0x1234,
        product: 7,
        name: "Fixture".into(),
        paths: paths.iter().map(|path| (*path).to_owned()).collect(),
        device_index: NonZeroU8::new(1),
        pending_index: None,
    }
}

#[test]
fn paired_accessories_do_not_imply_reporting_or_rule_support() {
    for (node, mode, availability, explanation) in [
        (
            accessory(&[]),
            "unsupported",
            "unknown",
            "no supported readings",
        ),
        (accessory(&["0/47/12"]), "on_demand", "unknown", "on demand"),
        (accessory(&["1/1026/0"]), "live", "offline", "Readings only"),
    ] {
        let mut cards = example_cards();
        cards.push(Card::inventory(&node));
        let directory = Directory::new(&cards);
        let support = directory.support(node.id);
        assert!(support.contains(explanation), "{support}");
        assert!(directory.events(node.id).is_empty());
        assert!(directory.actions(node.id).is_empty());
        for proposal in [
            json!({"when":{"device":"Fixture","event":"opened"},"then":{"turn_on":"Desk lamp"}}),
            json!({"when":{"device":"Entry door","event":"opened"},"then":{"turn_on":"Fixture"}}),
        ] {
            let Err(error) = directory.proposal(proposal, None, directory.version()) else {
                panic!("Unexpected support for an unsupported rule");
            };
            assert_eq!(error.to_string(), support);
        }
        for legacy in [false, true] {
            // A stale subscription for a different endpoint is not evidence
            // that any of the advertised capabilities are currently live.
            let old = HashMap::from([(Path::Power(5), Some(Sample::Power(true)))]);
            let view = device(&node, &old, &Label::default(), legacy);
            assert_eq!(view["reading_mode"], mode);
            assert_eq!(view["availability"], availability);
            assert_eq!(view["online"], false);
            assert_eq!(view["pending"], false);
            assert_eq!(view["live"].as_array().unwrap().is_empty(), mode != "live");
            assert_eq!(
                view["additional_readings_in_dashboard"]
                    .as_array()
                    .unwrap()
                    .is_empty(),
                mode != "on_demand"
            );
            if legacy {
                for key in ["rule_inputs", "power_outputs", "notification_inputs"] {
                    assert_eq!(view[key], json!([]));
                }
            }
        }
    }
}

#[test]
fn live_devices_distinguish_missing_subscriptions_from_missing_values() {
    let node = accessory(&["1/6/0", "2/6/0", "0/47/12"]);
    let card = Card::inventory(&node);
    let directory = Directory::new(&[card]);
    assert_eq!(
        directory.actions(node.id),
        [
            json!({"turn_on":"Fixture · Output 1"}),
            json!({"turn_off":"Fixture · Output 1"}),
            json!({"turn_on":"Fixture · Output 2"}),
            json!({"turn_off":"Fixture · Output 2"}),
        ]
    );
    let current = HashMap::from([(Path::Power(1), None)]);
    let partial = device(&node, &current, &Label::default(), false);
    assert_eq!(partial["availability"], "partial");
    assert_eq!(partial["reading_mode"], "live");
    assert_eq!(partial["online"], true);
    assert_eq!(partial["live"][0]["subscribed"], true);
    assert!(partial["live"][0]["value"].is_null());
    assert_eq!(partial["live"][1]["subscribed"], false);
    let mut current = current;
    current.insert(Path::Power(2), Some(Sample::Power(false)));
    let online = device(&node, &current, &Label::default(), false);
    assert_eq!(online["availability"], "online");
    assert_eq!(online["online"], true);
    assert_eq!(
        online["additional_readings_in_dashboard"],
        json!([{"measurement":"battery_percent","endpoint":0}])
    );
}

#[test]
fn each_descriptor_confirmed_contact_has_its_own_events_and_power_authority() -> Result<()> {
    let mut node = accessory(&["1/69/0", "2/69/0", "3/69/0"]);
    node.paths.extend([
        boolean_descriptor(1, true),
        boolean_descriptor(2, true),
        boolean_descriptor(3, false),
    ]);
    let mut cards = example_cards();
    cards.push(Card::inventory(&node));
    let directory = Directory::new(&cards);
    let events = directory.events(node.id);
    let current = HashMap::from([
        (Path::Boolean(1), Some(Sample::Boolean(true))),
        (Path::Boolean(2), Some(Sample::Boolean(false))),
        (Path::Boolean(3), Some(Sample::Boolean(false))),
    ]);
    let view = device(&node, &current, &Label::default(), false);
    assert_eq!(view["availability"], "online");
    assert_eq!(view["live"].as_array().unwrap().len(), 3);
    assert_eq!(view["live"][0]["value"], "closed");
    assert_eq!(view["live"][1]["value"], "open");
    assert_eq!(view["live"][2]["value"], false);
    assert_eq!(events.len(), 6);
    for (i, event) in events.iter().enumerate() {
        let ep = i / 2 + 1;
        let when = &event["when"];
        let contact = ep < 3;
        let pair = if contact {
            ["opened", "closed"]
        } else {
            ["became_false", "became_true"]
        };
        assert_eq!(when["event"], pair[i % 2]);
        assert_eq!(when["device"], format!("Fixture · Sensor {ep}"));
        let rule = json!({"when":when, "then":{"turn_on":"Desk lamp"}});
        let result = directory.proposal(rule, None, directory.version());
        if contact {
            let Change::Create { rule, .. } = result? else {
                panic!()
            };
            assert!(
                matches!(rule, Rule::Contact { sensor, .. } if sensor.node == node.id && usize::from(sensor.endpoint) == ep)
            );
        } else {
            assert!(result.is_err());
            assert_eq!(event["actions"], json!(["notify"]));
        }
    }
    Ok(())
}

#[test]
fn validated_preview_has_no_key_or_side_effect() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let rule = json!({"name":"Wall button","when":{"button":"9007199254740993-1","presses":2},
        "then":{"power":"4-1","state":"off"}});
    for (method, preview) in [("validate_rule", true), ("create_rule", false)] {
        let Operation::Edit { change, dry_run } = operation(method, json!({"rule":rule}))? else {
            panic!()
        };
        assert_eq!(dry_run, preview);
        let record = rules::change_at(tmp.path(), change, Origin::Mcp, dry_run, |_| Ok(()))?;
        let output = Directory::new(&[]).result(&record, &[], dry_run, false);
        if preview {
            assert_eq!(output["rule"], rule);
            assert_eq!(output["valid"], true);
            assert_eq!(output["would_be_enabled"], true);
            assert_eq!(output["saved"], false);
            assert!(output.get("id").is_none() && output.get("version").is_none());
            assert!(std::fs::read_dir(tmp.path())?.next().is_none());
        } else {
            assert_eq!(output["record"]["rule"], rule);
            assert_eq!(output["record"]["enabled"], true);
            assert_eq!(rules::load(tmp.path())?, [record.rule]);
        }
    }
    Ok(())
}

#[test]
fn json_diagnostics_and_compact_display_preserve_the_rule() -> Result<()> {
    let sample = r#"{"name":"Room   1, \"A\" & B","when":{"button":"7-2","presses":2},"then":{"power":"4-1","state":"on"}}"#;
    let pretty = serde_json::from_str::<Spec>(sample)?.formatted();
    assert_eq!(pretty.lines().count(), 5);
    assert!(json_change(&pretty, None)? == json_change(sample, None)?);
    for (bad, message) in [
        ("{\n  \"name\":,\n}".to_owned(), "line 2 column"),
        (pretty.replace("\"on\"", "\"blink\""), "then.state"),
        (
            pretty.replace("presses\": 2", "presses\": \"2\""),
            "when.presses",
        ),
        (pretty.replace("\"4-1\"", "null"), "then.power"),
        (
            pretty.replace("\"4-1\"", "\"4-1\", \"power\": \"4-2\""),
            "Check the when",
        ),
    ] {
        assert!(
            json_change(&bad, None)
                .err()
                .is_some_and(|e| e.to_string().contains(message)),
            "{message}"
        );
    }
    Ok(())
}

#[test]
fn every_advertised_event_round_trips_only_its_supported_actions() -> Result<()> {
    let cards = example_cards();
    let directory = Directory::new(&cards);
    let mut events = HashSet::new();
    for card in cards {
        for event in directory.events(card.node) {
            let when = &event["when"];
            let name = when["event"].as_str().unwrap();
            events.insert(name.to_string());
            for action in ["turn_on", "turn_off", "notify"] {
                let mut then = if action == "notify" {
                    json!({"notify":["script"],"message":"A change"})
                } else {
                    json!({(action):"Desk lamp"})
                };
                if name == "motion_detected" && action == "turn_on" {
                    then["off_after_clear_seconds"] = json!(90);
                }
                let rule = json!({"when":when,"then":then});
                let args = directory.proposal(rule.clone(), None, directory.version());
                let permitted = event["actions"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(action));
                assert_eq!(args.is_ok(), permitted, "{rule}");
                if !permitted {
                    continue;
                }
                let Change::Create {
                    name,
                    rule: binding,
                    notification,
                } = args?
                else {
                    panic!()
                };
                let record = Record {
                    rule: binding,
                    notification,
                    name,
                    button_revision: None,
                    enabled: true,
                    id: "0000000000000001".into(),
                    version: "0000000000000002".into(),
                    origin: Origin::Mcp,
                };
                assert_eq!(directory.describe(&record, &[])["rule"], rule);
                assert_eq!(
                    serde_json::from_str::<Value>(&directory.pretty(&record))?,
                    rule
                );
                assert!(
                    directory
                        .summary(&record)
                        .contains(when["device"].as_str().unwrap())
                );
            }
        }
    }
    let public = capabilities(false);
    let schema_events: HashSet<_> = public["triggers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_string())
        .collect();
    assert_eq!(events, schema_events);
    Ok(())
}

#[test]
fn same_named_ports_and_literal_qualifiers_never_redirect_an_action() -> Result<()> {
    let card = |node, name: &str, room: &str| Card {
        node,
        name: name.into(),
        paths: vec![Path::Power(1)],
        label: Label {
            room: room.into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut strip = card(8, "Strip", "");
    strip.known_plug = true;
    strip.paths.extend([Path::Power(2), Path::Power(1)]);
    let mut fixtures = vec![
        card(3, "Lamp", "Kitchen"),
        card(4, "Lamp", "Office"),
        card(5, "Lamp (Kitchen)", ""),
        card(6, "Desk  Lamp", ""),
        card(7, "desk lamp", ""),
        strip,
        card(9, "Strip · Outlet 1", ""),
        card(10, "Lamp (Kitchen) (#3)", ""),
        Card {
            node: 11,
            name: "Switch".into(),
            paths: vec![Path::Button(2)],
            ..Default::default()
        },
    ];
    let directory = Directory::new(&fixtures);
    let press = directory.events(11)[0]["when"].clone();
    let mut selectors = HashSet::new();
    let mut destinations = HashSet::new();
    for card in &fixtures[..8] {
        for action in directory.actions(card.node) {
            let Some(selector) = action["turn_on"].as_str() else {
                continue;
            };
            assert!(
                selectors.insert(
                    selector
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase()
                )
            );
            let proposal = json!({"when":press,"then":action});
            let Change::Create { rule, .. } =
                directory.proposal(proposal, None, directory.version())?
            else {
                panic!()
            };
            let target = rule.target().unwrap();
            assert_eq!(target.node, card.node);
            assert!(destinations.insert(target));
            assert_eq!(
                directory.endpoint_name(target, Path::Power(target.endpoint)),
                Some(selector)
            );
        }
    }
    assert_eq!(destinations.len(), 9);
    for ambiguous in [
        "Lamp",
        "Desk  Lamp",
        "desk lamp",
        "Lamp (Kitchen)",
        "Strip · Outlet 1",
    ] {
        let bad = json!({"when":press,"then":{"turn_on":ambiguous}});
        assert!(directory.proposal(bad, None, directory.version()).is_err());
    }
    fixtures.reverse();
    for card in &mut fixtures {
        card.paths.reverse();
        card.online = true;
        card.readings.push("something changed".into());
    }
    assert_eq!(Directory::new(&fixtures).version(), directory.version());
    fixtures[0].label.buttons.insert(2, "Left".into());
    assert_ne!(Directory::new(&fixtures).version(), directory.version());
    Ok(())
}

#[test]
fn a_bad_named_definition_cannot_silently_drop_or_replace_an_action() {
    let directory = Directory::new(&example_cards());
    let draft =
        r#"{"when":{"device":"Entry door","event":"opened"},"then":{"turn_on":"Desk lamp"}}"#;
    let check = |text: &str| directory.json_change(text, None, Some(directory.version()));
    assert!(check(draft).is_ok());
    assert!(directory.json_change(draft, None, None).is_err());
    assert!(directory.json_change(draft, None, Some("expired")).is_err());
    for proposal in [
        draft.replace(r#""opened""#, r#"{"opened":null}"#),
        draft.replace(r#""opened""#, r#""opened","event":"closed""#),
        draft.replace(r#""Entry door""#, r#""Entry door","device":"Entry door""#),
        draft.replace(r#""Desk lamp""#, r#""Desk lamp","turn_on":"Hall light""#),
        draft.replace(r#""Desk lamp""#, r#""Desk lamp","turn_off":"Hall light""#),
        draft.replace(r#""Desk lamp""#, r#""Desk lamp","notify":null"#),
        draft.replace(r#""Desk lamp""#, r#""Desk lamp","message":"Hello""#),
        draft.replace(
            r#""Desk lamp""#,
            r#""Desk lamp","off_after_clear_seconds":0"#,
        ),
        draft.replace(r#""Desk lamp""#, r#""Desk lamp","state":"off""#),
        draft.replace(
            r#""Desk lamp""#,
            r#""Desk lamp","notify":["script","script"]"#,
        ),
        draft.replace(r#""opened""#, r#""opened","button":null"#),
        draft.replace(r#""opened""#, r#""opened","button":"OFF""#),
        draft.replace(r#""opened""#, r#""opened","presses":1"#),
        draft.replace(r#""opened""#, r#""single_press""#),
        draft.replace(r#""opened""#, r#""became_false""#),
        draft.replace("Entry door", "Generic"),
        draft.replace("Desk lamp", "Generic"),
        draft.replace("Entry door", "entry door"),
    ] {
        assert!(check(&proposal).is_err(), "{proposal}");
    }
}
