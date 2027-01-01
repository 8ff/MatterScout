//! Synthetic devices shared by the interactive demo and the browser layout tests.
use super::*;
use crate::{
    native::mesh::{Child, Link, Neighbor, Router},
    rules::{ButtonRule, Origin},
};
#[cfg(test)]
use rs_matter::dm::devices::{DEV_TYPE_DIMMABLE_LIGHT, DEV_TYPE_ROOT_NODE};
use std::time::{Duration, SystemTime};

fn sample() -> Snapshot {
    let now = Instant::now();
    let ago = |s| now - Duration::from_secs(s);
    let device = |node, name: &str, label: &str, room: &str, paths, rows: &[&str]| Card {
        node,
        name: name.into(),
        online: true,
        label: Label {
            name: label.into(),
            room: room.into(),
            ..Default::default()
        },
        paths,
        readings: rows.iter().map(ToString::to_string).collect(),
        ..Default::default()
    };
    let mut outlet = device(
        4,
        "GRILLPLATS smart plug",
        "Closet light",
        "Closet",
        vec![Path::Power(1)],
        &["endpoint 1 on"],
    );
    outlet.known_plug = true;
    outlet.outlets.push((1, Some(true)));
    outlet.readout = Readout {
        samples: vec!["endpoint 1 on".into(), "endpoint 1 power 7.4 W".into()],
        at: Some(ago(24)),
    };
    let cards = vec![
        device(
            3,
            "BILRESA dual button",
            "Wall switch",
            "Closet",
            vec![Path::Button(1), Path::Button(2)],
            &[
                "endpoint 1 button ×2  event 20",
                "endpoint 2 button ×1  event 21",
            ],
        ),
        outlet,
        device(
            5,
            "MYGGSPRAY wrlss mtn sensor",
            "Motion sensor",
            "Closet",
            vec![Path::Motion(2)],
            &["endpoint 2 motion clear"],
        ),
        device(
            6,
            "TIMMERFLOTTE temp/hmd sensor",
            "",
            "",
            vec![Path::Temperature(1), Path::Humidity(2)],
            &[
                "endpoint 1 temperature 22.4 °C (72.3 °F)",
                "endpoint 2 humidity 45.8 %",
            ],
        ),
        device(
            7,
            "BILRESA dual button",
            "",
            "",
            vec![Path::Button(1), Path::Button(2)],
            &["endpoint 1 button", "endpoint 2 button"],
        ),
    ];
    let target = Target {
        node: 4,
        endpoint: 1,
    };
    let mut rules = vec![];
    for (i, rule) in [
        Rule::Button(ButtonRule {
            node: 3,
            button: 2,
            presses: 1,
            target,
            on: true,
        }),
        Rule::Button(ButtonRule {
            node: 3,
            button: 1,
            presses: 1,
            target,
            on: false,
        }),
        Rule::Motion {
            sensor: Target {
                node: 5,
                endpoint: 2,
            },
            target,
            off_delay_secs: 90,
            revision: 0,
        },
    ]
    .into_iter()
    .enumerate()
    {
        rules.push(Record {
            button_revision: None,
            notification: None,
            id: format!("{:016x}", i + 1),
            version: format!("{:016x}", i + 10),
            enabled: true,
            name: String::new(),
            origin: Origin::Legacy,
            rule,
        });
    }
    let mut activity = Activity::default();
    let active: Vec<_> = rules.iter().map(|r| r.rule).collect();
    activity
        .checks
        .resume(crate::rules::Shutoff::new(target, &active), ago(36));
    activity.changes.extend([
        (ago(1), 6, Path::Humidity(2), Value::Humidity(Some(4580))),
        (
            ago(8),
            6,
            Path::Temperature(1),
            Value::Temperature(Some(2240)),
        ),
        (ago(36), 5, Path::Motion(2), Value::Motion(false)),
        (ago(96), 4, Path::Power(1), Value::Power(true)),
        (ago(96), 5, Path::Motion(2), Value::Motion(true)),
        (
            ago(212),
            3,
            Path::Button(2),
            Value::Button {
                count: 1,
                number: 21,
            },
        ),
        (
            ago(253),
            3,
            Path::Button(1),
            Value::Button {
                count: 2,
                number: 20,
            },
        ),
    ]);
    Snapshot {
        cards,
        rules,
        activity,
        health: Health {
            started: Some(ago(4230)),
            checked: Some(ago(9)),
            failures: 0,
        },
        ..Default::default()
    }
}

fn survey() -> Survey {
    let signal = |rssi| {
        Some(Neighbor {
            avg_rssi: Some(rssi),
            last_rssi: Some(rssi - 1),
            age_secs: 7,
            lq_in: Some(3),
        })
    };
    let local = Router {
        id: 3,
        local: true,
        leader: true,
        border: true,
        links: vec![Link { from: 12, lq: 3 }],
        ..Default::default()
    };
    let plug = Router {
        id: 12,
        node: Some(4),
        links: vec![Link { from: 3, lq: 3 }],
        neighbor: signal(-47),
        children: [(3, -59), (5, -64), (6, -72), (7, -54)]
            .into_iter()
            .map(|(node, db)| Child {
                node: Some(node),
                sleepy: true,
                local: false,
                border: false,
                lq: Some(3),
                rloc16: 0x3000 + node as u16,
                neighbor: signal(db),
            })
            .collect(),
        ..Default::default()
    };
    Survey {
        mesh: Some(Mesh {
            routers: vec![local, plug],
            ..Default::default()
        }),
        // The map shows a UTC clock. Keep it stable in the documentation.
        captured: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(61_117)),
        ..Default::default()
    }
}

pub(in crate::native) fn demo_home() -> Snapshot {
    let mut data = sample();
    data.demo = true;
    // Hide the test's historical countdown and healthy physical radio.
    data.activity.checks = OffTimers::default();
    data.health = Health::default();
    data
}

pub(in crate::native) fn demo_map() -> Survey {
    Survey {
        captured: Some(SystemTime::now()),
        ..survey()
    }
}

/// Alternate surveys exercise split parentage, a changing parent, links
/// between nonconsecutive routers, an isolated router and long child names.
#[cfg(test)]
fn mesh_samples(save: &impl Fn(&str, String)) {
    let mut data = sample();
    let mut map = survey();
    data.cards.push(Card {
        node: 8,
        name: "MYGGBETT door/window sensor".into(),
        paths: vec![Path::Boolean(1)],
        online: true,
        ..Default::default()
    });
    let graph = map.mesh.as_mut().unwrap();
    let mut contact = graph.routers[1].children[0].clone();
    contact.node = Some(8);
    contact.rloc16 = 0x0c01;
    graph.routers[0].children.push(contact);
    let export = |name: &str, page, data: &Snapshot, map: &Survey| {
        save(name, render(page, data, "demo", None, Some(map)));
    };
    export("mesh-split", Page::Mesh, &data, &map);
    let mut pair = map.clone();
    for router in &mut pair.mesh.as_mut().unwrap().routers {
        router.children.clear();
    }
    export("mesh-pair", Page::Mesh, &data, &pair);
    let mut isolated = pair.clone();
    for router in &mut isolated.mesh.as_mut().unwrap().routers {
        router.neighbor = None;
        router.links.clear();
    }
    export("mesh-isolated", Page::Mesh, &data, &isolated);
    isolated.mesh.as_mut().unwrap().routers.truncate(1);
    export("mesh-alone", Page::Mesh, &data, &isolated);
    export("mesh-live", Page::LiveMesh, &data, &map);
    data.refresh_paused = true;
    export("mesh-paused", Page::Mesh, &data, &map);
    data.refresh_paused = false;
    let mut spread = map.clone();
    spread.previous_parents = map.parents();
    let routers = &mut spread.mesh.as_mut().unwrap().routers;
    let mut moved = routers[1].children.pop().unwrap();
    moved.rloc16 = 0x0c02;
    moved.lq = Some(1);
    moved.neighbor = None;
    routers[0].children.push(moved);
    export("mesh-moved", Page::Mesh, &data, &spread);
    let mut dense = spread.clone();
    let routers = &mut dense.mesh.as_mut().unwrap().routers;
    routers[1].links.push(Link { from: 15, lq: 2 });
    routers.push(Router {
        id: 15,
        links: vec![Link { from: 3, lq: 1 }, Link { from: 12, lq: 3 }],
        children: (1..=7)
            .map(|id| Child {
                rloc16: 0x3c00 + id,
                local: false,
                border: false,
                node: None,
                lq: (id % 4 != 0).then_some((id % 4) as u8),
                sleepy: id % 2 == 0,
                neighbor: None,
            })
            .collect(),
        ..Default::default()
    });
    routers.push(Router {
        id: 28,
        ..Default::default()
    });
    export("mesh-many", Page::Mesh, &data, &dense);

    let mut single = map.clone();
    let gateway = &mut single.mesh.as_mut().unwrap().routers;
    gateway.truncate(1);
    gateway[0].links.clear();
    export("mesh-one", Page::Mesh, &data, &single);
    let mut west = map.clone();
    west.mesh.as_mut().unwrap().routers[1].children.clear();
    export("mesh-west", Page::Mesh, &data, &west);
    data.cards[0].label.name = "AnExtraLongDeviceNameWithoutSpacesToTestWrapping".into();
    data.cards[1].label.name = "Reading lamp near the upstairs hallway and stairs".into();
    data.cards[5].label.name = "A window sensor with a long label in this bedroom".into();
    export("mesh-wrap", Page::Mesh, &data, &map);
    for router in &mut map.mesh.as_mut().unwrap().routers {
        while router.children.len() < 6 {
            router.children.push(Child {
                rloc16: (u16::from(router.id) << 10) + 20 + router.children.len() as u16,
                local: false,
                border: false,
                node: None,
                lq: None,
                sleepy: false,
                neighbor: None,
            });
        }
    }
    export("mesh-full", Page::Mesh, &data, &map);
}

#[test]
fn dashboard_samples() {
    let folder = std::path::Path::new("target/dashboard-samples");
    let export = std::env::var_os("MATTER_GW_SAMPLE_PAGES").is_some();
    if export {
        std::fs::create_dir_all(folder).unwrap();
    }
    let mut data = sample();
    data.settings.script_dir = "/srv/matter-gw/state/scripts".into();
    let graph = survey();
    let save = |name: &str, html: String| {
        assert!(html.starts_with("<!doctype html>") && html.ends_with("</body></html>"));
        let scheme = if html.contains(r#"<html lang="en" data-theme="solarized">"#) {
            "light"
        } else {
            "dark"
        };
        assert!(html.contains(&format!(r#"<meta name="color-scheme" content="{scheme}">"#)));
        for unsafe_markup in [
            "<script",
            "onclick=",
            "<iframe",
            "<link rel=\"stylesheet\"",
            "onchange=",
            "oninput=",
        ] {
            assert!(
                !html.contains(unsafe_markup),
                "{name} contains {unsafe_markup}"
            );
        }
        if export {
            std::fs::write(folder.join(format!("{name}.html")), html).unwrap();
        }
    };
    mesh_samples(&save);
    use crate::stack::Setup;
    for (name, issue) in [
        ("waiting-usb", Setup::Missing),
        ("waiting-access", Setup::Access),
        ("waiting-multiple", Setup::Multiple),
        ("waiting-tun", Setup::Tunnel),
        ("recovery", Setup::Recovery),
    ] {
        save(name, waiting(Theme::default(), issue));
    }
    save("setup-ready", setup(Theme::default(), Setup::Detected));
    save(
        "setup-usb",
        setup(Theme::default(), crate::stack::Setup::Missing),
    );
    let demo = demo_home();
    save(
        "demo-mesh",
        render(Page::Mesh, &demo, "demo", None, Some(&demo_map())),
    );
    for (name, section) in [
        ("demo", Page::Devices),
        ("demo-setup", Page::Pair),
        ("demo-settings", Page::Settings),
        ("demo-device", Page::Device(4)),
        ("demo-rules", Page::Rules),
    ] {
        save(name, render(section, &demo, "demo", None, None));
    }
    use migration::Step;
    for (name, step) in [
        ("install-sign-in", Step::SignIn),
        ("install-choose", Step::Choose { new: true }),
        ("install-import", Step::Choose { new: false }),
        (
            "install-review",
            Step::Review {
                report: "4 paired, 1 pending, 4 labeled. 3 rules (1 paused), 1 timer record, 2 notification channels, 1 browser and 2 agent grants.",
                revision: "fictional",
            },
        ),
        (
            "install-finish",
            Step::Finished {
                restored: true,
                managed: true,
            },
        ),
    ] {
        save(name, migration::render(data.theme, "demo", step, None));
    }
    use gateway::ResultPage;
    for (name, result) in [
        (
            "gateway-health",
            ResultPage::Status {
                thread: "Thread network · Example home · Leader".into(),
                bluetooth: false,
                registrations: Some(vec!["Sample registration".into()]),
            },
        ),
        ("gateway-update", ResultPage::Available("1.2.3".into())),
        (
            "gateway-nearby",
            ResultPage::Nearby(vec!["Sample device".into()]),
        ),
        ("gateway-stop", ResultPage::Stopping),
    ] {
        save(name, gateway::render(data.theme, "demo", result));
    }
    let directory = crate::native::authoring::Directory::new(&data.cards);
    let motion = data
        .rules
        .iter()
        .find(|r| matches!(r.rule, Rule::Motion { .. }))
        .unwrap();
    let form = crate::native::forms::Composer {
        key: Some(motion.key()),
        catalog: directory.version().to_owned(),
        event: directory
            .event_choices()
            .position(|e| e.trigger == motion.rule.trigger())
            .unwrap(),
        effects: None,
    };
    let editor = builder::Editor::new(&data, &directory, &form, "demo").unwrap();
    save("choose-action", editor.actions(None));
    save(
        "review-rule",
        editor.preview(&directory.pretty(motion), &directory.summary(motion), &[]),
    );
    save("sign-in", login(data.theme, "demo", "/settings", None));
    save(
        "sign-in-retry",
        login(
            data.theme,
            "demo",
            "/rules",
            Some("That code is invalid or expired. Run the command above for a new code."),
        ),
    );
    save(
        "agent-created",
        key_page(data.theme, &format!("mgw_{}", "f".repeat(64))),
    );
    save(
        "invite-created",
        invite_page(
            data.theme,
            &format!("{}#mgwi_{}", crate::native::auth::GUIDE_URL, "d".repeat(64)),
        ),
    );
    let page = |name: &str, kind, snapshot: &Snapshot| {
        save(name, render(kind, snapshot, "demo", None, Some(&graph)))
    };
    // Render managed controls with fictional state, without a host socket.
    let settings = render(Page::Settings, &data, "demo", None, Some(&graph));
    let mut original = String::new();
    gateway::settings(&mut original, "demo");
    assert!(settings.contains(&original));
    for enabled in [false, true] {
        let mut section = String::new();
        let mut policy = crate::native::updates::Policy::default();
        if enabled {
            policy.enabled = true;
            policy.revision = 1;
        }
        gateway::section(
            &mut section,
            "demo",
            Some(Ok(policy)),
            Ok(crate::listen::Config::default()),
        );
        let (name, action) = if enabled {
            ("automatic-on", "Disable")
        } else {
            ("automatic-off", "Enable")
        };
        assert!(section.contains(&format!("{action} automatic updates")));
        save(name, settings.replacen(&original, &section, 1));
    }
    for (name, kind) in [
        ("home", Page::Devices),
        ("device", Page::Device(4)),
        ("climate", Page::Device(6)),
        ("pair", Page::Pair),
        ("rules", Page::Rules),
        ("mesh", Page::Mesh),
        ("events", Page::Events),
        ("settings", Page::Settings),
        ("filtered", Page::DeviceEvents(3)),
    ] {
        page(name, kind, &data);
    }
    let mut closet = sample();
    closet.cards[0].label.buttons = [(1, "OFF".into()), (2, "ON".into())].into();
    closet.cards.push(Card {
        node: 8,
        name: "MYGGBETT door/window sensor".into(),
        contacts: vec![1],
        online: true,
        paths: vec![Path::Boolean(1)],
        readings: vec!["endpoint 1  boolean state false".into()],
        ..Default::default()
    });
    for closed in [false, true] {
        let mut rule = closet.rules[0].clone();
        rule.id = format!("{:016x}", 4 + u64::from(closed));
        rule.rule = Rule::Contact {
            sensor: Target {
                node: 8,
                endpoint: 1,
            },
            closed,
            target: Target {
                node: 4,
                endpoint: 1,
            },
            on: !closed,
        };
        rule.origin = Origin::Mcp;
        closet.rules.push(rule);
    }
    page("closet-rules", Page::Rules, &closet);
    page("remote", Page::Device(3), &closet);
    page("door", Page::Device(8), &closet);
    let mut light = sample();
    light.cards[1].name = "Thread lamp".into();
    light.cards[1].known_plug = false;
    page("light", Page::Device(4), &light);
    light.cards.push(Card {
        node: 9,
        name: "Shade controller".into(),
        ..Default::default()
    });
    light.cards.push(Card {
        node: 10,
        name: "Battery monitor".into(),
        on_demand: true,
        readout: Readout {
            samples: vec!["endpoint 0  battery 84 %".into()],
            at: Some(Instant::now()),
        },
        ..Default::default()
    });
    page("limited", Page::Devices, &light);
    page("paired-only", Page::Device(9), &light);
    page("on-demand", Page::Device(10), &light);
    // Abbreviated fictional inventory. A partial read got the lamp's
    // application features, but the root endpoint did not reply.
    for (page, partial) in [("support-report", false), ("support-partial", true)] {
        let descriptor = serde_json::json!({
            "id":29, "revision":2, "feature_map":0,
            "attribute_ids":[0,1,2,3,65528,65529,65531,65532,65533],
            "accepted_command_ids":[], "generated_command_ids":[], "event_ids":[],
            "used_for_control":false, "used_for_readings":false, "used_for_events":false
        });
        let mut report = serde_json::json!({
            "schema_version": 1, "gateway_version": env!("CARGO_PKG_VERSION"),
            "vendor_id": 4660, "product_id": 1, "hardware_version": 2,
            "software_version": 1234, "partial": partial,
            "endpoints": [{"endpoint":0, "device_types":[{
                    "id":DEV_TYPE_ROOT_NODE.dtype,"revision":DEV_TYPE_ROOT_NODE.drev}],
                "client_cluster_ids":[], "server_clusters":[descriptor]},
                {"endpoint":1, "device_types":[{
                    "id":DEV_TYPE_DIMMABLE_LIGHT.dtype,"revision":DEV_TYPE_DIMMABLE_LIGHT.drev}],
                "client_cluster_ids":[], "server_clusters":[{"id":6,"revision":6,"feature_map":1,
                    "attribute_ids":[0,65528,65529,65531,65532,65533],"accepted_command_ids":[0,1,2],
                    "generated_command_ids":[],"event_ids":[],"used_for_control":true,
                    "used_for_readings":true,"used_for_events":false},
                    {"id":8,"revision":5,"feature_map":3,
                    "attribute_ids":[0,1,2,3,65528,65529,65531,65532,65533],"accepted_command_ids":[0,1,2,3],
                    "generated_command_ids":[],"event_ids":[],"used_for_control":false,
                    "used_for_readings":false,"used_for_events":false},descriptor]}]
        });
        if partial {
            report["endpoints"].as_array_mut().unwrap().remove(0);
            let object = report.as_object_mut().unwrap();
            object.remove("hardware_version");
            object.remove("software_version");
        }
        let text = serde_json::to_string_pretty(&report).unwrap();
        save(page, support_report(data.theme, 4, &text).unwrap());
    }
    save("expired", problem("403 Forbidden", data.theme));
    {
        use crate::native::settings::{DestinationView, Filter, Status};
        let mut available = sample();
        available.settings.script_dir = "/srv/matter-gw/state/scripts".into();
        available.settings.script_path = "/srv/matter-gw/state/scripts/notify.sh".into();
        available.settings.script = DestinationView {
            revision: 32,
            filters: vec![Filter::Rules, Filter::Power, Filter::Motion],
            last: Some(Status {
                at: Instant::now(),
                outcome: Ok(()),
            }),
            ..Default::default()
        };
        available.settings.slack = DestinationView {
            revision: 28,
            paused: true,
            filters: vec![Filter::Rules, Filter::Button],
            ..Default::default()
        };
        available.rules[1].notification = Some(crate::rules::Notification {
            notify: vec![crate::rules::Channel::Script, crate::rules::Channel::Slack],
            message: "The lamp was requested off".into(),
        });
        available
            .access
            .agents
            .push(crate::native::auth::AgentView {
                grant: crate::native::auth::Grant::Permanent,
                id: "aabbccdd".into(),
                name: "Desk assistant <sample> & lab".into(),
            });
        let issued = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        available
            .access
            .agents
            .push(crate::native::auth::AgentView {
                grant: crate::native::auth::Grant::Invite { issued },
                id: "1a2b3c4d".into(),
                name: "Kitchen helper".into(),
            });
        available
            .access
            .agents
            .push(crate::native::auth::AgentView {
                grant: crate::native::auth::Grant::Temporary { issued },
                id: "5e6f7a8b".into(),
                name: "Personal assistant".into(),
            });
        page("settings-enabled", Page::Settings, &available);
        page("notification-rules", Page::Rules, &available);
        for theme in Theme::ALL {
            available.theme = theme;
            let html = render(Page::Settings, &available, "demo", None, None);
            assert!(html.contains(&format!(r#"value="{}" aria-pressed="true""#, theme.slug)));
            assert_eq!(html.matches(r#"aria-pressed="true""#).count(), 1);
            page(&format!("theme-{}", theme.slug), Page::Settings, &available);
        }
    }
    data.refresh_paused = true;
    page("held", Page::DeviceEvents(3), &data);
    data.refresh_paused = false;
    let directory = crate::native::authoring::Directory::new(&data.cards);
    let text = directory.pretty(&data.rules[2]);
    let key = Some(data.rules[2].key());
    let feedback = |result| {
        rule_feedback(
            &data,
            "demo",
            key.as_ref(),
            &text,
            directory.version(),
            result,
        )
    };
    save(
        "valid",
        feedback(Ok((directory.summary(&data.rules[2]), vec![]))),
    );
    save(
        "invalid",
        feedback(Err("Check the JSON syntax at line 3, column 12.")),
    );
    data.activity = Activity::default();
    data.cards[1].outlets[0].1 = Some(false);
    data.cards[1].readings[0] = "endpoint 1 off".to_owned();
    data.cards[1].readout = Readout::default();
    data.cards[0].readings = data.cards[4].readings.clone();
    page("rest", Page::Devices, &data);
    data = sample();
    data.pairing = PairStatus::Working(Instant::now());
    page("progress", Page::Progress, &data);
    data.pairing = PairStatus::Idle;
    data.cards[0].label.name = "A long device name & a very long room with <brackets>".into();
    data.cards[0].label.room = "An extra-long room description".into();
    data.cards[1].online = false;
    data.cards[3].readings.truncate(1);
    data.cards[4].pending = true;
    data.cards[4].online = false;
    data.rules[0].enabled = false;
    data.rules[0].origin = Origin::Mcp;
    data.rules[0].name = "A paused rule with an intentionally long name for a narrow screen".into();
    data.health.failures = 1;
    page("mixed", Page::Devices, &data);
    page("paused", Page::Rules, &data);
    page("long-mesh", Page::Mesh, &data);
    data.preview = true;
    page("preview", Page::Devices, &data);
    let mut many = sample();
    many.cards[0].label.name = "W".repeat(64);
    many.cards[0].label.room = "R".repeat(48);
    many.cards[1].outlets.push((2, Some(false)));
    many.cards[1].paths.push(Path::Power(2));
    many.cards[1].readings.push("endpoint 2 off".into());
    many.cards[2].readout = Readout {
        at: Some(Instant::now()),
        samples: vec!["endpoint 3 battery 85 %".into()],
    };
    for node in 8..=52 {
        let mut card = many.cards[4].clone();
        card.node = node;
        many.cards.push(card);
    }
    page("many", Page::Devices, &many);
    page("many-events", Page::Events, &many);
    page("many-event-filters", Page::EventFilters(None), &many);
    page("many-rules", Page::Rules, &many);
    for (name, kind) in [
        ("empty", Page::Devices),
        ("empty-rules", Page::Rules),
        ("empty-events", Page::Events),
    ] {
        page(name, kind, &Snapshot::default());
    }
}

#[test]
fn a_cli_motion_edit_hides_only_the_obsolete_countdown() {
    // The CLI replaces the rules file independently of the controller.
    // Render a fresh rules snapshot while activity still holds the old timer.
    let mut data = sample();
    let visible =
        |s: &Snapshot| render(Page::Devices, s, "demo", None, None).contains("Auto-off check in");
    assert!(visible(&data));
    data.rules[0].enabled = false; // An unrelated switch has no effect.
    assert!(visible(&data));
    let motion = data.rules.last_mut().unwrap();
    let Rule::Motion { off_delay_secs, .. } = &mut motion.rule else {
        panic!("expected the sample motion rule")
    };
    *off_delay_secs += 30;
    assert!(!visible(&data));
    data.rules.pop();
    assert!(!visible(&data));
}

#[test]
fn overview_exposes_partial_and_stale_readings_without_available_controls() {
    let mut data = sample();
    data.cards[1].online = false;
    data.cards[3].readings.truncate(1);
    data.cards[4].pending = true;
    data.cards[4].online = false;
    data.health.checked = Some(Instant::now() - Duration::from_secs(60));
    let html = render(Page::Devices, &data, "demo", None, None);
    for expected in [
        "2 of 4 online",
        "1 offline · 1 partial · 1 pending",
        "Check radio",
        "Last reported",
        "Controls unavailable",
    ] {
        assert!(html.contains(expected), "missing {expected}");
    }
    assert!(!html.contains("action=\"/power\""));
    assert!(!html.contains("Auto-off check in"));
}

#[test]
fn pausing_a_filtered_list_keeps_the_filter_and_uses_relative_times() {
    let mut data = sample();
    data.refresh_paused = true;
    let page = render(Page::DeviceEvents(3), &data, "demo", None, None);
    assert!(page.contains("Resume refresh"));
    assert!(page.contains("href=\"/events/3\" title=\"Resume refresh\""));
    assert!(page.contains("href=\"/events/3?filter=choose&amp;refresh=paused\""));
    assert_eq!(page.matches("<time datetime=").count(), 2);
    assert!(!page.contains("Turned on") && page.contains("Button 1 pressed twice"));
    let picker = render(Page::EventFilters(Some(3)), &data, "demo", None, None);
    assert!(picker.contains("href=\"/events/3?refresh=paused\" aria-current"));
    assert!(picker.contains("href=\"/events/3?refresh=paused\">Back to events"));
    assert!(picker.contains("href=\"/events/5?refresh=paused\""));
    assert_eq!(picker.matches("aria-current=\"page\"").count(), 2);
    data.cards[1].paths.push(Path::Power(2));
    let page = render(Page::Events, &data, "demo", None, None);
    assert!(page.contains("Turned on · Endpoint 1"));
}

#[test]
fn large_event_lists_offer_a_picker_and_small_lists_keep_inline_links() {
    let mut data = sample();
    let page = render(Page::Events, &data, "demo", None, None);
    assert!(page.contains("href=\"/events?filter=choose\""));
    let picker = render(Page::EventFilters(None), &data, "demo", None, None);
    assert!(picker.contains("href=\"/events\" aria-current=\"page\">All devices"));
    assert!(picker.contains("href=\"/events/7\""));
    assert!(!picker.contains("refresh=paused"));
    data.cards.truncate(4);
    let page = render(Page::Events, &data, "demo", None, None);
    assert!(!page.contains("filter=choose"));
    assert!(page.contains("href=\"/events/3\""));
}

#[test]
fn page_art_is_local_and_emitted_once_for_repeated_models() {
    let data = sample();
    let home = render(Page::Devices, &data, "demo", None, None);
    let events = render(Page::Events, &data, "demo", None, None);
    let pair = render(Page::Pair, &data, "demo", None, None);
    assert_eq!(home.matches("class=\"horizon\"").count(), 1);
    assert!(!home.contains("id=\"pa-") && !home.contains("product-art"));
    assert_eq!(pair.matches("class=\"product-art\"").count(), 2);
    assert!(!events.contains("class=\"horizon\"") && !events.contains("id=\"pa-"));
    for page in [home, pair, events] {
        let mut ids = std::collections::HashSet::new();
        for attr in page.split(" id=\"").skip(1) {
            let id = attr.split('"').next().unwrap();
            assert!(ids.insert(id), "duplicate {id}");
        }
        for link in page.split("href=\"#").skip(1) {
            let to = link.split('"').next().unwrap();
            assert!(ids.contains(to), "unresolved local reference {to}");
        }
    }
}
