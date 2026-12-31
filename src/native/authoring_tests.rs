//! Exercise the live authoring path and the dashboard against one disposable
//! inventory. A separate test process gives all real relative paths a private
//! root without changing the working directory under other tests.
use super::*;
use crate::native::{
    PairStage, auth,
    dashboard::{self, Page},
    forms, ipc, web,
};
use futures_lite::future::block_on;
use std::{
    fmt::Write as _,
    fs,
    num::NonZeroU8,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    process::Command,
};

#[test]
fn dashboard_and_mcp_share_the_live_gateway_and_revision_checks() -> Result<()> {
    lifecycle(false)
}

#[test]
fn authenticated_http_tools_apply_and_validate_the_same_dashboard_edits() -> Result<()> {
    lifecycle(true)
}

fn device(inventory: &Json, node: u64) -> &Json {
    let id = node.to_string();
    inventory["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["node"] == id)
        .expect("Missing test device")
}

fn event<'a>(device: &'a Json, name: &str, button: Option<&str>) -> &'a Json {
    device["rule_events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["when"]["event"] == name && item["when"]["button"].as_str() == button)
        .unwrap_or_else(|| panic!("Missing {name} on {}", device["name"]))
}

fn action<'a>(device: &'a Json, verb: &str) -> &'a Json {
    device["rule_actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item[verb].is_string())
        .unwrap_or_else(|| panic!("Missing {verb} on {}", device["name"]))
}

fn edit_key(item: &Json) -> Json {
    json!({"id":item["id"],"version":item["version"]})
}

fn proposal(inventory: &Json, event: &Json, action: &Json) -> Json {
    json!({"catalog_version":inventory["catalog_version"],
        "rule":{"when":event["when"],"then":action}})
}

// Exercise the form decoder with real JSON, including CRLFs, Unicode and
// names containing form delimiters. The catalog belongs outside the rule.
fn browser_body(record: &Json, catalog: &str, rule: &Json) -> Result<String> {
    let mut body = format!(
        "csrf=token&id={}&version={}&catalog={catalog}&rule=",
        record["id"].as_str().unwrap(),
        record["version"].as_str().unwrap()
    );
    for byte in serde_json::to_string_pretty(rule)?
        .replace('\n', "\r\n")
        .bytes()
    {
        write!(body, "%{byte:02X}")?;
    }
    Ok(body)
}

fn browser_change(gw: &Gateway<'_>, body: &str) -> Result<(Change, bool)> {
    let Ok(Action::Json {
        key,
        text,
        check,
        catalog,
    }) = forms::parse("/rules/json", body, "token")
    else {
        bail!("Invalid browser form")
    };
    let cards = gw.dashboard(PairStage::Preparing).cards;
    let change = authoring::Directory::new(&cards).json_change(&text, key, catalog.as_deref())?;
    Ok((change, check))
}

// An agent can build every proposal from the inventory, without inferring
// Boolean polarity, endpoint numbers or device types from product names.
async fn closet(
    gw: &Gateway<'_>,
    call: &impl AsyncFn(&'static str, Json) -> Result<Json>,
    inventory: &Json,
) -> Result<()> {
    let plug = device(inventory, 4);
    let on = action(plug, "turn_on");
    let off = action(plug, "turn_off");
    let door = device(inventory, 8);
    let motion = device(inventory, 5);
    let detected = event(motion, "motion_detected", None);
    let mut occupancy = proposal(inventory, detected, on);
    let before = fs::read("state/rules.json")?;
    for invalid in [
        occupancy.clone(),
        proposal(inventory, detected, off),
        proposal(inventory, event(motion, "motion_cleared", None), off),
        proposal(inventory, event(plug, "turned_on", None), off),
        proposal(inventory, event(plug, "turned_off", None), on),
    ] {
        assert!(call("validate_rule", invalid.clone()).await.is_err());
        assert!(call("create_rule", invalid).await.is_err());
    }
    // Same product name as a real door, but either the product ID or
    // endpoint is different. These inputs can still notify when configured.
    for id in [9, 12] {
        let other = device(inventory, id);
        assert!(!other["rule_support"].as_str().unwrap().is_empty());
        for name in ["became_true", "became_false"] {
            let change = event(other, name, None);
            assert_eq!(change["actions"], json!(["notify"]));
            let mut bad = proposal(inventory, change, on);
            assert!(call("validate_rule", bad.clone()).await.is_err());
            bad["rule"]["when"]["event"] = json!("opened");
            assert!(call("create_rule", bad).await.is_err());
        }
    }
    let pending = device(inventory, 11);
    assert_eq!(pending["pending"], true);
    assert_eq!(pending["rule_events"], json!([]));
    assert_eq!(pending["rule_actions"], json!([]));
    let climate = device(inventory, 6);
    assert_eq!(climate["rule_events"], json!([]));
    assert_eq!(climate["rule_actions"], json!([]));
    assert!(!climate["rule_support"].as_str().unwrap().is_empty());
    let mut wrong = proposal(inventory, detected, on);
    wrong["rule"]["when"]["device"] = climate["name"].clone();
    wrong["rule"]["then"]["off_after_clear_seconds"] = json!(90);
    assert!(call("validate_rule", wrong).await.is_err());
    for delay in [json!(0), json!(86400), json!(86401), json!(-1), json!(0.5)] {
        let mut timed = occupancy.clone();
        timed["rule"]["then"]["off_after_clear_seconds"] = delay.clone();
        let result = call("validate_rule", timed).await;
        assert_eq!(result.is_ok(), delay == 0 || delay == 86400, "{delay}");
    }
    assert_eq!(fs::read("state/rules.json")?, before);

    occupancy["rule"]["then"]["off_after_clear_seconds"] = json!(90);
    let preview = call("validate_rule", occupancy.clone()).await?;
    assert_eq!(preview["rule"], occupancy["rule"]);
    assert!(preview["summary"].as_str().unwrap().contains("90"));
    let motion = call("create_rule", occupancy).await?["record"].clone();
    let mut saved = vec![motion];
    let existing = gw.active()?;
    assert_eq!(existing.len(), 2);
    let mut validated = Vec::new();
    for (name, closed, effect) in [("opened", false, on), ("closed", true, off)] {
        let change = event(door, name, None);
        assert_eq!(change["when"], json!({"device":"Closet door","event":name}));
        for verb in ["turn_on", "turn_off", "notify"] {
            assert!(change["actions"].as_array().unwrap().contains(&json!(verb)));
        }
        let args = proposal(inventory, change, effect);
        let before = fs::read("state/rules.json")?;
        let preview = call("validate_rule", args.clone()).await?;
        assert_eq!(preview["saved"], false);
        assert_eq!(preview["rule"], args["rule"]);
        assert!(preview["summary"].as_str().unwrap().contains("Closet door"));
        let warnings = preview["warnings"].as_array().unwrap();
        let expected = if closed { "immediate" } else { "90" };
        assert!(
            warnings
                .iter()
                .any(|warning| warning.as_str().unwrap().contains(expected))
        );
        assert_eq!(fs::read("state/rules.json")?, before);
        validated.push((args, closed, preview));
    }
    assert_eq!(gw.active()?, existing);
    for (args, closed, preview) in validated {
        let added = call("create_rule", args.clone()).await?["record"].clone();
        assert_eq!(added["enabled"], true);
        assert_eq!(added["warnings"], preview["warnings"]);
        assert!(call("create_rule", args).await.is_err());
        assert!(gw.active()?.contains(&Rule::Contact {
            sensor: Target {
                node: 8,
                endpoint: 1
            },
            closed,
            target: Target {
                node: 4,
                endpoint: 1
            },
            on: !closed,
        }));
        saved.push(added);
    }
    let current = call("list_rules", json!({})).await?;
    let entries = current["rules"].as_array().unwrap();
    assert_eq!(entries.len(), 4);
    for rule in &saved {
        assert!(
            entries
                .iter()
                .any(|item| item["id"] == rule["id"] && item["rule"] == rule["rule"])
        );
    }
    let active = gw.active()?;
    assert!(existing.iter().all(|rule| active.contains(rule)));
    for record in saved {
        assert_eq!(
            call("delete_rule", edit_key(&record)).await?["deleted"],
            true
        );
    }
    Ok(())
}

async fn stale_names(
    gw: &Gateway<'_>,
    call: &impl AsyncFn(&'static str, Json) -> Result<Json>,
    inventory: &Json,
    original: &Json,
) -> Result<()> {
    // A second plug takes over the old name between validation and saving.
    // The rule key is still current, so only the catalog can detect this.
    let mut edit = edit_key(original);
    edit["catalog_version"] = inventory["catalog_version"].clone();
    edit["rule"] = original["rule"].clone();
    let before = fs::read("state/rules.json")?;
    let active = gw.active()?;
    let body = browser_body(
        original,
        inventory["catalog_version"].as_str().unwrap(),
        &edit["rule"],
    )?;
    let draft = proposal(
        inventory,
        event(device(inventory, 7), "double_press", Some("ON")),
        action(device(inventory, 4), "turn_off"),
    );
    assert_eq!(call("validate_rule", draft.clone()).await?["valid"], true);
    assert_eq!(call("validate_rule", edit.clone()).await?["valid"], true);
    assert!(browser_change(gw, &body).is_ok());
    labels::update(4, "Bedside lamp", "Office")?;
    labels::update(10, "Desk & lamp", "Office")?;
    let renamed = call("list_devices", json!({})).await?;
    let listed = call("list_rules", json!({})).await?;
    assert_ne!(renamed["catalog_version"], inventory["catalog_version"]);
    assert_eq!(renamed["catalog_version"], listed["catalog_version"]);
    let record = &listed["rules"][0];
    assert_eq!(edit_key(record), edit_key(original));
    assert_eq!(record["rule"]["then"]["turn_off"], "Bedside lamp");
    assert!(record["summary"].as_str().unwrap().contains("Bedside lamp"));
    assert!(call("validate_rule", edit.clone()).await.is_err());
    assert!(call("update_rule", edit.clone()).await.is_err());
    assert!(call("create_rule", draft).await.is_err());
    assert!(browser_change(gw, &body).is_err());
    edit["catalog_version"] = listed["catalog_version"].clone();
    edit["rule"] = record["rule"].clone();
    assert_eq!(call("validate_rule", edit.clone()).await?["valid"], true);

    // Even swapping two button labels on the same device is a new binding.
    set_buttons("ON", "OFF")?;
    let swapped = call("list_rules", json!({})).await?;
    assert_ne!(swapped["catalog_version"], listed["catalog_version"]);
    assert_eq!(swapped["rules"][0]["rule"]["when"]["button"], "ON");
    assert!(call("update_rule", edit).await.is_err());

    // An ambiguous label is never sufficient, even with a fresh catalog.
    // A client can still copy the exact disambiguated actions from discovery.
    labels::update(10, "Bedside lamp", "Office")?;
    let twins = call("list_devices", json!({})).await?;
    let first = action(device(&twins, 4), "turn_on");
    let second = action(device(&twins, 10), "turn_on");
    assert_ne!(first, second);
    let tap = event(device(&twins, 7), "single_press", Some("ON"));
    let ambiguous = proposal(&twins, tap, &json!({"turn_on":"Bedside lamp"}));
    assert!(call("create_rule", ambiguous).await.is_err());
    for effect in [first, second] {
        let args = proposal(&twins, tap, effect);
        let preview = call("validate_rule", args.clone()).await?;
        assert_eq!(preview["rule"], args["rule"]);
    }
    assert_eq!(fs::read("state/rules.json")?, before);
    assert_eq!(gw.active()?, active);
    set_buttons("OFF", "ON")?;
    labels::update(10, "", "")?;
    labels::update(4, "Desk & lamp", "Office")?;
    Ok(())
}

fn set_buttons(first: &str, second: &str) -> Result<()> {
    labels::update_with_buttons(
        7,
        "Wall switch",
        "Office",
        &BTreeMap::from([(1, first.into()), (2, second.into())]),
    )
}

fn lifecycle(over_http: bool) -> Result<()> {
    const MARKER: &str = "MATTER_GW_ISOLATED_RULE_TEST";
    if std::env::var_os(MARKER).is_none() {
        let tmp = tempfile::tempdir()?;
        let result = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                std::thread::current()
                    .name()
                    .context("Unnamed test thread")?,
            ])
            .current_dir(tmp.path())
            .env(MARKER, "1")
            .output()?;
        ensure!(
            result.status.success(),
            "Isolated rule check failed. {}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        ensure!(
            tmp.path().join("checked").exists(),
            "Isolated rule test did not run"
        );
        return Ok(());
    }
    fs::DirBuilder::new().mode(0o700).create("state")?;
    fs::DirBuilder::new().mode(0o700).create("state/native")?;
    let key = if over_http {
        let store = auth::Store::new("state");
        let cookie = store
            .login(&store.challenge()?)?
            .context("Expected sign-in")?;
        let link = store.invite(&auth::cookie_hash(&cookie), 0, "Fixture")?;
        let secret = link.split_once('#').context("Expected a link fragment")?.1;
        let hash = auth::invite_hash(secret).context("Expected an invite")?;
        Some(
            store
                .claim(&hash)?
                .context("Expected temporary MCP access")?,
        )
    } else {
        None
    };
    let call = async |name: &'static str, arguments: Json| -> Result<Json> {
        let Some(key) = &key else {
            return blocking::unblock(move || {
                ipc::call_tool(name.into(), arguments.as_object().unwrap().clone())
            })
            .await;
        };
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}});
        let reply = web::post_tool(key, &request.to_string()).await;
        assert!(reply.starts_with("HTTP/1.1 200 OK"));
        assert!(!reply.contains(key.as_str()));
        let data: Json = serde_json::from_str(reply.split_once("\r\n\r\n").unwrap().1)?;
        assert_eq!(data["id"], 1);
        let result = &data["result"];
        if result["isError"] == true {
            bail!("{name}: {}", result["content"][0]["text"]);
        }
        assert!(result["structuredContent"].is_object());
        Ok(result["structuredContent"].clone())
    };
    let load = || rules::records(FsPath::new("state"));
    let (mut gw, queues) = Gateway::new(&|_| {}, &load, false, false, None);
    gw.settings = Settings::open(std::env::current_dir()?.join("state"));
    for (id, paths) in [
        (4, vec!["1/6/0"]),
        (5, vec!["2/1030/0"]),
        (6, vec!["1/1026/0"]),
        (7, vec!["1/59/65532", "2/59/65532"]),
        (8, vec!["1/69/0"]),
        (9, vec!["1/69/0"]),
        (10, vec!["1/6/0"]),
        (11, vec!["1/69/0"]),
        (12, vec!["2/69/0"]),
        (13, vec!["1/59/65532", "2/59/65532"]),
    ] {
        let node = Node {
            id,
            vendor: 0x117c,
            product: if matches!(id, 8 | 11 | 12) { 0x8007 } else { 1 },
            name: match id {
                8 | 9 | 11 | 12 => "MYGGBETT door/window sensor".into(),
                7 | 13 => "BILRESA dual button".into(),
                _ => format!("Device {id}"),
            },
            device_index: if id == 11 { None } else { NonZeroU8::new(1) },
            pending_index: None,
            paths: paths.into_iter().map(String::from).collect(),
        };
        let file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(format!("state/native/node-{id}.json"))?;
        serde_json::to_writer(file, &node)?;
        gw.inventory.borrow_mut().add(node);
    }
    gw.inventory.borrow_mut().observe(Event::Ready {
        node: 4,
        path: Path::Power(1),
        initial: Some(Value::Power(false)),
    });
    labels::update(4, "Desk & lamp", "Office")?;
    labels::update(5, "Closet motion", "Office")?;
    labels::update(8, "Closet door", "Office")?;
    set_buttons("OFF", "ON")?;
    let server = Server::bind()?;
    let answer = async {
        loop {
            let (req, _, responder) = server.next().await?.into_parts();
            let Request::Author(op) = req else {
                bail!("Expected only rule operations")
            };
            responder.reply(
                gw.author(op)
                    .await
                    .and_then(|v| Ok(vec![serde_json::to_string(&v)?])),
            );
        }
    };
    let scenario = async {
        let devices = call("list_devices", json!({})).await?;
        let rules = call("list_rules", json!({})).await?;
        let capabilities = call("get_capabilities", json!({})).await?;
        let catalog = devices["catalog_version"].as_str().unwrap();
        assert_eq!(catalog.len(), 16);
        assert!(catalog.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f')));
        assert_eq!(rules["catalog_version"], catalog);
        assert_eq!(rules["rules"], json!([]));
        assert_eq!(capabilities["writable"], true);
        assert_eq!(capabilities["schema_version"], 3);
        for info in [&devices, &capabilities] {
            let policy = info["rule_policy"].as_str().unwrap();
            assert!(policy.contains("stop") && policy.contains("code"));
        }
        for (closed, description) in [(true, "closed"), (false, "open")] {
            gw.inventory.borrow_mut().observe(Event::Ready {
                node: 8,
                path: Path::Boolean(1),
                initial: Some(Value::Boolean(closed)),
            });
            let live = call("list_devices", json!({})).await?;
            assert_eq!(live["catalog_version"], catalog);
            let contact = &device(&live, 8)["live"][0];
            assert_eq!(contact["measurement"], "contact");
            assert_eq!(contact["value"], description);
        }
        let lamp = device(&devices, 4);
        let remote = device(&devices, 7);
        assert_eq!(lamp["name"], "Desk & lamp");
        assert_eq!(lamp["live"][0]["value"], false);
        assert!(remote.get("rule_inputs").is_none());
        let legacy_inventory = gw.author(Operation::Devices).await?;
        assert_eq!(legacy_inventory["reconnect_for_named_rules"], true);
        let policy = legacy_inventory["rule_policy"].as_str().unwrap();
        assert!(policy.contains("reconnect their MatterScout MCP client"));
        assert!(policy.contains("Do not edit code or restart the gateway"));
        assert_eq!(devices["reconnect_for_named_rules"], false);
        assert_eq!(
            device(&legacy_inventory, 7)["rule_inputs"][1]["button"],
            "7-2"
        );
        let tap = event(remote, "single_press", Some("ON"));
        assert_eq!(
            tap["when"],
            json!({"device":"Wall switch","event":"single_press","button":"ON"})
        );
        assert_eq!(
            event(device(&devices, 13), "single_press", Some("Button 1"))["when"]["button"],
            "Button 1"
        );
        let mut named = proposal(&devices, tap, action(lamp, "turn_on"));
        named["rule"]["name"] = json!("Reading <lamp>");
        let legacy = json!({"rule":{"name":"Reading <lamp>","when":{"button":"7-2","presses":1},
            "then":{"power":"4-1","state":"on"}}});
        let mut invalid = legacy.clone();
        invalid["rule"]["then"]["power"] = json!("6-1");
        assert!(call("create_rule", invalid).await.is_err());
        let mut missing = named.clone();
        missing.as_object_mut().unwrap().remove("catalog_version");
        let mut bad_button = named.clone();
        bad_button["rule"]["when"]["button"] = json!("Unassigned");
        let mut conflicting = named.clone();
        conflicting["rule"]["then"]["turn_off"] = json!("Desk & lamp");
        let mut positional = named.clone();
        positional["rule"]["then"] = json!(["Desk & lamp"]);
        let mut mixed = named.clone();
        mixed["rule"]["when"]["presses"] = json!(1);
        let mut tagged = named.clone();
        tagged["rule"]["when"]["event"] = json!({"single_press":null});
        for bad in [missing, bad_button, conflicting, positional, mixed, tagged] {
            assert!(call("validate_rule", bad.clone()).await.is_err());
            assert!(call("create_rule", bad).await.is_err());
        }
        assert_eq!(call("validate_rule", legacy.clone()).await?["valid"], true);
        let preview = call("validate_rule", named.clone()).await?;
        assert_eq!(preview["valid"], true);
        assert_eq!(preview["saved"], false);
        assert_eq!(preview["rule"], named["rule"]);
        assert!(preview["warnings"].is_array());
        let sentence = preview["summary"].as_str().unwrap();
        for label in ["Wall switch", "ON", "Desk & lamp"] {
            assert!(sentence.contains(label), "{sentence}");
        }
        assert!(!FsPath::new("state/rules.json").exists());
        assert!(queues.work.is_empty() || matches!(queues.work.try_recv(), Ok(Work::RulesChanged)));
        // A numeric write from a previous client still reads back in the
        // current human-readable format, with the same physical binding.
        let created = call("create_rule", legacy.clone()).await?["record"].clone();
        assert_eq!(created["origin"], "mcp");
        assert_eq!(created["enabled"], true);
        assert_eq!(created["rule"], named["rule"]);
        // A stopped gateway has no socket or subscription data available to
        // "rule list". Its saved inventory gives the same human sentence.
        let local = crate::native::saved_summaries(&load()?)?;
        assert_eq!(local.as_slice(), [created["summary"].as_str().unwrap()]);
        assert_eq!(gw.active()?.len(), 1);
        assert!(call("create_rule", named.clone()).await.is_err());
        let page = dashboard::render(
            Page::Rules,
            &gw.dashboard(PairStage::Preparing),
            "token",
            None,
            None,
        );
        for expected in [
            "Reading &lt;lamp&gt;",
            "Desk &amp; lamp",
            "AI · MCP",
            created["id"].as_str().unwrap(),
            &format!(r#"name="catalog" value="{catalog}""#),
        ] {
            assert!(page.contains(expected), "{expected}");
        }
        let editor = page
            .split("<textarea")
            .skip(1)
            .filter_map(|element| {
                let (attrs, rest) = element.split_once('>')?;
                let (draft, _) = rest.split_once("</textarea>")?;
                (attrs.contains(r#"name="rule""#) && !draft.trim().is_empty()).then(|| {
                    draft
                        .replace("&quot;", "\"")
                        .replace("&#39;", "'")
                        .replace("&lt;", "<")
                        .replace("&gt;", ">")
                        .replace("&amp;", "&")
                })
            })
            .find(|draft| draft.contains("Reading <lamp>"))
            .context("No editable rule")?;
        assert_eq!(serde_json::from_str::<Json>(&editor)?, named["rule"]);
        let mut next = proposal(
            &devices,
            event(remote, "double_press", Some("OFF")),
            action(lamp, "turn_off"),
        );
        next["rule"]["name"] = json!("Reading + café");
        let fields = browser_body(&created, catalog, &next["rule"])?;
        let before = fs::read("state/rules.json")?;
        for dry in [true, false] {
            let body = if dry {
                format!("{fields}&check=true")
            } else {
                fields.clone()
            };
            let (change, check) = browser_change(&gw, &body)?;
            assert_eq!(check, dry);
            assert_eq!(gw.dashboard_change(change, check).await, Outcome::Done);
            if check {
                assert_eq!(fs::read("state/rules.json")?, before);
                assert!(!FsPath::new("state/native/countdowns.json").exists());
                assert_eq!(call("list_rules", json!({})).await?["rules"][0], created);
            }
        }
        let current = call("list_rules", json!({})).await?["rules"][0].clone();
        assert_eq!(current["id"], created["id"]);
        assert_ne!(current["version"], created["version"]);
        assert_eq!(current["origin"], "mcp");
        assert_eq!(current["rule"], next["rule"]);
        assert!(matches!(gw.active()?.as_slice(),
            [Rule::Button(b)] if b.node == 7 && b.button == 1 && b.presses == 2 && !b.on && b.target.node == 4 && b.target.endpoint == 1));
        closet(&gw, &call, &devices).await?;
        stale_names(&gw, &call, &devices, &current).await?;
        assert!(!FsPath::new("state/native/countdowns.json").exists());
        while let Ok(work) = queues.work.try_recv() {
            assert!(matches!(work, Work::RulesChanged));
        }
        let fresh = call("list_devices", json!({})).await?;
        assert_eq!(device(&fresh, 4)["live"][0]["value"], false);
        assert!(call("delete_rule", edit_key(&created)).await.is_err());
        let mut pause = edit_key(&current);
        pause["enabled"] = json!(false);
        let paused = call("set_rule_enabled", pause).await?["record"].clone();
        assert!(!gw.dashboard(PairStage::Preparing).rules[0].enabled);
        assert!(gw.active()?.is_empty());
        let mut change = edit_key(&paused);
        change["rule"] = named["rule"].clone();
        change["catalog_version"] = fresh["catalog_version"].clone();
        let preview = call("validate_rule", change.clone()).await?;
        assert_eq!(preview["would_be_enabled"], false);
        let updated = call("update_rule", change).await?["record"].clone();
        assert_eq!(updated["enabled"], false);
        let mut resume = edit_key(&updated);
        resume["enabled"] = json!(true);
        let restored = call("set_rule_enabled", resume).await?["record"].clone();
        assert_eq!(gw.active()?.len(), 1);
        assert_eq!(
            call("delete_rule", edit_key(&restored)).await?["deleted"],
            true
        );
        assert!(gw.dashboard(PairStage::Preparing).rules.is_empty());
        for (preview, monitor) in [(true, false), (false, true)] {
            let (viewer, _) = Gateway::new(&|_| {}, &load, preview, monitor, None);
            assert_eq!(
                viewer.author(Operation::Capabilities).await?["writable"],
                false
            );
            let op = authoring::parse("create_rule", legacy.as_object().unwrap().clone())?;
            assert!(viewer.author(op).await.is_err());
            assert!(load()?.is_empty());
        }
        // An opt-in notification is just data for the process selected by
        // the owner. The MCP cannot install or invoke a handler itself.
        let notice = json!({"rule":{"when":{"power":"4-1","on":true},
            "then":{"notify":["script"],"message":"Light on"}}});
        assert_eq!(
            call("get_capabilities", json!({})).await?["notification_channels"],
            json!([])
        );
        assert!(call("validate_rule", notice.clone()).await.is_err());
        let file = std::env::current_dir()?.join("state/scripts/fixture.sh");
        fs::write(&file, b"#!/bin/sh\ncat >> received.jsonl\n")?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700))?;
        let change = async |fields: &str| -> Result<()> {
            let revision = gw.settings.view().script.revision;
            let body = format!("csrf=token&revision={revision:016x}&{fields}");
            let Ok(Action::Settings(edit)) = forms::parse("/settings/script", &body, "token")
            else {
                bail!("Bad settings form");
            };
            gw.settings.apply(edit).await.map_err(anyhow::Error::msg)
        };
        change(&format!(
            "operation=save&path={}&power=true&rules=true",
            file.display()
        ))
        .await?;
        let available = call("get_capabilities", json!({})).await?;
        assert_eq!(available["notification_channels"], json!(["script"]));
        assert!(!available.to_string().contains("fixture.sh"));
        let output = FsPath::new("state/scripts/received.jsonl");
        // Every advertised notification input must work as copied. This
        // includes generic Boolean inputs sharing a product name, and both
        // buttons on the unnamed second remote.
        let snapshot = call("list_devices", json!({})).await?;
        let before = fs::read("state/rules.json")?;
        for item in snapshot["devices"].as_array().unwrap() {
            for event in item["rule_events"].as_array().unwrap() {
                assert!(
                    event["actions"]
                        .as_array()
                        .unwrap()
                        .contains(&json!("notify"))
                );
                let args = proposal(
                    &snapshot,
                    event,
                    &json!({"notify":["script"],"message":"Test & verify"}),
                );
                let preview = call("validate_rule", args.clone()).await?;
                assert_eq!(preview["rule"], args["rule"]);
                assert_eq!(preview["saved"], false);
            }
        }
        assert_eq!(fs::read("state/rules.json")?, before);
        let mut both = proposal(
            &snapshot,
            event(device(&snapshot, 8), "opened", None),
            action(device(&snapshot, 4), "turn_on"),
        );
        both["rule"]["then"]["notify"] = json!(["script"]);
        both["rule"]["then"]["message"] = json!("The door opened.");
        let preview = call("validate_rule", both.clone()).await?;
        assert_eq!(preview["rule"], both["rule"]);
        let combined = call("create_rule", both).await?["record"].clone();
        assert_eq!(combined["rule"], preview["rule"]);
        assert_eq!(
            call("delete_rule", edit_key(&combined)).await?["deleted"],
            true
        );
        assert!(!output.exists());
        assert_eq!(call("validate_rule", notice.clone()).await?["valid"], true);
        let created = call("create_rule", notice).await?["record"].clone();
        assert!(created["enabled"].as_bool().unwrap());
        assert!(!output.exists());
        let ready = Event::Ready {
            node: 4,
            path: Path::Power(1),
            initial: Some(Value::Power(false)),
        };
        gw.report(ready);
        assert_eq!(gw.settings.view().script.pending, 0);
        gw.report(Event::Update {
            node: 4,
            path: Path::Power(1),
            value: Value::Power(true),
            at: Instant::now(),
        });
        while gw.settings.view().script.pending > 0 {
            Timer::after(Duration::from_millis(5)).await;
        }
        let text = fs::read_to_string(output)?;
        assert_eq!(text.lines().count(), 1);
        let value: Json = serde_json::from_str(&text)?;
        assert_eq!(value["rule_id"], created["id"]);
        assert_eq!(value["message"], "Desk & lamp · Light on");
        assert_eq!(value["node"], "4");
        assert_eq!(value["value"], true);
        assert_eq!(value["endpoint"], 1);
        assert_eq!(value["event"], "power");
        assert!(!text.contains("fixture") && !text.contains("Office"));
        let mut pause = edit_key(&created);
        pause["enabled"] = json!(false);
        let paused = call("set_rule_enabled", pause).await?["record"].clone();
        change("operation=pause").await?;
        let mut resume = edit_key(&paused);
        resume["enabled"] = json!(true);
        assert!(call("set_rule_enabled", resume).await.is_err());
        change("operation=resume").await?;
        let mut resume = edit_key(&paused);
        resume["enabled"] = json!(true);
        let resumed = call("set_rule_enabled", resume).await?["record"].clone();
        assert_eq!(
            call("delete_rule", edit_key(&resumed)).await?["deleted"],
            true
        );
        gw.report(Event::Update {
            node: 4,
            path: Path::Power(1),
            value: Value::Power(false),
            at: Instant::now(),
        });
        while gw.settings.view().script.pending > 0 {
            Timer::after(Duration::from_millis(5)).await;
        }
        let lines = fs::read_to_string(output)?;
        assert_eq!(lines.lines().count(), 2);
        let second: Json = serde_json::from_str(lines.lines().nth(1).unwrap())?;
        assert_eq!(second["value"], false);
        assert!(second.get("rule_id").is_none());
        change("operation=remove").await?;
        assert!(gw.settings.view().rule_channels().is_empty());
        fs::write("checked", b"ok")?;
        Ok(())
    };
    block_on(or(
        or(or(server.serve(), answer), gw.settings.run(gw.records)),
        or(scenario, async {
            Timer::after(Duration::from_secs(15)).await;
            bail!("Isolated authoring check timed out")
        }),
    ))
}
