//! Pairing forms, device metadata and explicit, on-demand reads.
use super::*;
use crate::native::{forms::MAX_DEVICE_BUTTONS, labels::MAX_BUTTON_NAME};
use std::collections::BTreeSet;

pub(super) fn pair(html: &mut String, data: &Snapshot, section: Page, token: &str) {
    if data.preview {
        return;
    }
    html.push_str(r#"<section class="setup-flow"><div class="heading"><h2>Add device</h2><a href="/">All devices</a></div>"#);
    match (section, data.pairing) {
        (_, PairStatus::Working(start)) => progress(html, data.stage, start),
        (Page::Progress, PairStatus::Complete(node) | PairStatus::Pending(node)) => {
            outcome(html, data, node);
        }
        (Page::Progress, PairStatus::Failed) => {
            let help = match data.stage {
                PairStage::Preparing => {
                    "Check the gateway’s Bluetooth adapter and Thread connection."
                }
                PairStage::Scanning => {
                    "Put one nearby Matter over Thread device in pairing mode and check its setup code."
                }
                PairStage::Connecting => {
                    "The Bluetooth connection failed. Move the device closer to the gateway and wake it."
                }
                PairStage::Verifying => {
                    "MatterScout could not verify the device. Check the setup code and confirm the device supports Matter over Thread."
                }
                PairStage::Joining | PairStage::Interviewing => {
                    "Check the device list for a pending entry. Retry discovery before pairing again."
                }
            };
            write!(
                html,
                r#"<p class="notice" role="status">Pairing did not finish. {help}</p>"#
            )
            .unwrap();
            setup_form(html, token);
        }
        (Page::Progress, PairStatus::Idle) => {
            html.push_str(r#"<p class="notice">No pairing is in progress. Check the device list before starting another attempt.</p>"#);
            setup_form(html, token);
        }
        _ => setup_form(html, token),
    }
    html.push_str("</section>");
}

fn pairing_art(html: &mut String) {
    write!(
        html,
        r#"<div class="setup-art" aria-hidden="true">{}
<svg class="setup-radio" viewBox="0 0 112 112" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round">
<circle cx="56" cy="56" r="53" opacity=".1"/><circle cx="56" cy="56" r="38" opacity=".2"/>
<path d="M3 56H30M82 56H109" stroke-dasharray="1 6" stroke-width="3"/>
<circle cx="56" cy="56" r="23" fill="currentColor"/>
<path d="M49 49 63 63 55 69V43L63 49 49 63" stroke="var(--paper)" stroke-width="2.5"/>
</svg>{}</div>"#,
        products::art("gateway"),
        products::art("remote")
    )
    .unwrap();
}

fn setup_form(html: &mut String, token: &str) {
    let token = escape(token);
    html.push_str(r#"<article class="setup-sheet"><div class="setup-guide">"#);
    pairing_art(html);
    write!(
        html,
        r#"<h3>Pair a Matter over Thread device</h3>
<p>Bring one unpaired device close to the gateway and put it in pairing mode.</p>
<details class="setup-help"><summary>How to enter pairing mode</summary>
<p>Follow the pairing instructions for your model.</p>
<p><strong>IKEA examples</strong></p>
<p>On BILRESA, MYGGBETT, MYGGSPRAY or TIMMERFLOTTE, press the small system button once.</p>
<p>For GRILLPLATS, plug it in or press the on/off button once.</p></details>
</div><div class="setup-panel">
<form class="edit setup-manual" method="post" action="/pair" autocomplete="off">
<input type="hidden" name="csrf" value="{token}">
<label for="code">Matter setup code or QR text</label>
<input id="code" name="code" type="password" autocomplete="off" spellcheck="false" autocapitalize="off" autocorrect="off" required maxlength="1024" placeholder="Code or QR text" aria-describedby="format">
<small id="format">Your code is hidden. Numbers can include spaces and dashes. Keep all MT: punctuation.</small>
<div class="row"><button class="primary">Start pairing {}</button><a href="/">Cancel</a></div>
</form>
<details class="setup-photo"><summary>
<svg aria-hidden="true" width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round">
<path d="M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 13v4h4v4m3-7h-3m-4 5v3m7-5v3"/><path d="M5.5 6.5h2m9 0h2m-13 11h2"/>
</svg>Pair from a QR photo</summary>
<form class="edit" method="post" action="/pair/photo" enctype="multipart/form-data" autocomplete="off">
<input type="hidden" name="csrf" value="{token}">
<label for="photo">Photo of one Matter QR code</label>
<input id="photo" type="file" name="photo" accept="image/png,image/jpeg" required aria-describedby="photo-format">
<small id="photo-format">JPEG or PNG, up to 8 MB and 25 megapixels. The gateway reads the photo locally and discards it.</small>
<div class="row"><button class="primary">Pair from photo</button></div>
</form></details>
<form class="edit" method="post" action="/pair/scan"><input type="hidden" name="csrf" value="{token}">
<small>Not sure whether the device is in pairing mode? Listen for nearby Matter devices over Bluetooth for 10 seconds.</small>
<div class="row"><button class="refresh">Scan nearby devices</button></div></form></div></article>
<p class="setup-note">MatterScout uses Bluetooth for setup and Thread for control. Wi-Fi-only devices are unsupported. Setup codes stay out of URLs, device names and gateway logs.</p>"#,
        icon("arrow")
    )
    .unwrap();
}

fn progress(html: &mut String, stage: PairStage, start: Instant) {
    let current = match stage {
        PairStage::Preparing => 1,
        PairStage::Scanning => 2,
        PairStage::Connecting => 3,
        PairStage::Verifying => 4,
        PairStage::Joining => 5,
        PairStage::Interviewing => 6,
    };
    let steps = [
        "Check the radio and Thread network",
        "Find the device over Bluetooth",
        "Connect over Bluetooth",
        "Verify the device and install credentials",
        "Join Thread and confirm the connection",
        "Discover controls and sensors",
    ];
    html.push_str(r#"<article class="setup-sheet"><div class="setup-guide">"#);
    pairing_art(html);
    write!(
        html,
        r#"<h3>Pairing in progress</h3>
<p>Keep the device nearby. Pairing can take up to five minutes and continues if you leave this page.</p>
</div><div class="setup-panel">
<p class="setup-time" role="status">Step {current} of {} · {} s elapsed</p>
<ol class="setup-steps" role="list" aria-label="Pairing steps">"#,
        steps.len(),
        start.elapsed().as_secs()
    )
    .unwrap();
    for (i, label) in steps.iter().enumerate() {
        let number = i + 1;
        if number < current {
            write!(
                html,
                r#"<li class="setup-done"><span>{}</span><b class="sr">Completed </b>{label}</li>"#,
                icon("check")
            )
            .unwrap();
        } else {
            let state = if number == current {
                r#" aria-current="step""#
            } else {
                ""
            };
            write!(
                html,
                r#"<li{state}><span aria-hidden="true">{number}</span>{label}</li>"#
            )
            .unwrap();
        }
    }
    write!(
        html,
        r#"</ol><div class="setup-update"><a href="/pair/status">{} Check progress</a><small>Updates every 2 s</small></div></div></article>"#,
        icon("refresh")
    )
    .unwrap();
}

fn limited_support(c: &Card) -> &'static str {
    if c.on_demand {
        "Measurements are available on request. This device has no supported live reports."
    } else {
        "MatterScout found no supported controls or readings for this device."
    }
}

fn outcome(html: &mut String, data: &Snapshot, node: u64) {
    let card = data.card(node);
    let (symbol, heading, text, button, target) = match card {
        Some(c) if c.paired_without_reports() => (
            "check",
            "Device paired",
            limited_support(c),
            "Open device",
            format!("/device/{node}"),
        ),
        Some(c) if !c.pending && !data.labels_error => (
            "check",
            "Device paired",
            "Choose a name and room, then review the available controls and readings.",
            "Name this device",
            format!("/device/{node}#device-settings"),
        ),
        Some(c) if !c.pending => (
            "check",
            "Device paired",
            "Open the device to check its reports.",
            "Open device",
            format!("/device/{node}"),
        ),
        Some(_) => (
            "clock",
            "Setup needs attention",
            "The gateway reserved a node. Open the device and retry discovery before pairing again.",
            "Open device",
            format!("/device/{node}"),
        ),
        None => (
            "clock",
            "Setup needs attention",
            "Check the device list for a pending entry before pairing again.",
            "Check devices",
            "/".to_owned(),
        ),
    };
    let kind = card.map_or("other", |c| c.kind().0);
    write!(
        html,
        r#"<article class="setup-result"><div class="setup-badge">{}
<span class="setup-{symbol}">{}</span></div>
<h3>{heading}</h3><p>{}</p><p>{text}</p><div class="row"><a class="primary" href="{target}">{button}</a>
<a href="/pair">Add another</a></div></article>"#,
        products::art(kind),
        icon(symbol),
        escape(&data.name(node))
    )
    .unwrap();
}

pub(super) fn device_page(html: &mut String, data: &Snapshot, c: &Card, token: &str) {
    let id = c.node;
    let (kind, label) = c.kind();
    let (state, status) = c.state();
    write!(
        html,
        r#"<section><div class="heading"><h2>Device details</h2><a href="/">All devices</a></div>
<div class="detail-grid"><article class="detail-reports {kind} {state}">
<div class="detail-profile"><div class="detail-art">{}</div><div class="detail-name">
<small>{label} · Node {id}</small><h3>{}</h3>"#,
        products::art(kind),
        escape(c.title())
    )
    .unwrap();
    if !c.name.is_empty()
        && c.name != c.title()
        && (!c.label.name.is_empty() || data.preview || data.demo)
    {
        write!(html, "<small>{}</small>", escape(&c.name)).unwrap();
    }
    if (data.preview || data.demo) && !c.label.room.is_empty() {
        write!(html, "<small>Room · {}</small>", escape(&c.label.room)).unwrap();
    }
    write!(html, r#"</div><span class="status">{status}</span></div>"#).unwrap();
    if c.pending {
        html.push_str(r#"<p class="notice">Setup is incomplete. Wake the device and retry discovery. If the gateway could not confirm pairing, wait at least 4 minutes 5 seconds after the gateway reserved this node.</p>"#);
    } else {
        reports(html, c, data.preview, token);
    }
    if !data.preview && !data.demo {
        tools(html, c, token);
    }
    html.push_str("</article>");
    if !data.preview && !data.demo && !data.labels_error {
        settings(html, data, c, token);
    }
    html.push_str("</div></section>");
    links::summary(html, data, Some(id));
    changes(html, data, Some(id), 8);
}

fn reports(html: &mut String, c: &Card, preview: bool, token: &str) {
    let heading = if c.paired_without_reports() {
        "Device support"
    } else {
        "Live reports"
    };
    write!(html, r#"<div class="detail-heading"><h4>{heading}</h4>"#).unwrap();
    if !c.paths.is_empty() {
        write!(
            html,
            "<small>{} of {} subscriptions active</small>",
            c.readings.len(),
            c.paths.len()
        )
        .unwrap();
    }
    html.push_str(r#"</div><div class="metrics">"#);
    for &(ep, on) in &c.outlets {
        outlet(html, c, ep, on, preview, token);
    }
    for row in &c.readings {
        let (ep, text) = unpack(row);
        if matches!(text, "on" | "off") && c.outlets.iter().any(|&(n, _)| Some(n) == ep) {
            continue;
        }
        metric(html, c, ep, text, None);
    }
    if c.paired_without_reports() {
        write!(html, "<small>{}</small>", limited_support(c)).unwrap();
    } else if c.readings.is_empty() && c.outlets.is_empty() {
        html.push_str("<small>Waiting for a report</small>");
    }
    html.push_str("</div>");
    if let Some(at) = c.readout.at {
        write!(
            html,
            r#"<div class="detail-heading"><h4>Direct reading</h4><small>{}</small></div>"#,
            age(at)
        )
        .unwrap();
        // A button descriptor confirms the endpoint but carries no measurement.
        let mut samples = c
            .readout
            .samples
            .iter()
            .map(|row| unpack(row))
            .filter(|&(_, value)| value != "button")
            .peekable();
        if samples.peek().is_none() {
            html.push_str("<small>No direct measurements available.</small>");
            return;
        }
        html.push_str(r#"<ul class="detail-values">"#);
        for (ep, value) in samples {
            if let Some((label, state)) = home::contact_reading(c, ep, value) {
                write!(
                    html,
                    "<li><span>{label}</span><strong>{state}</strong></li>"
                )
                .unwrap();
                continue;
            }
            write!(html, "<li><span>{}</span>", escape(value)).unwrap();
            if let Some(ep) = ep {
                write!(html, "<small>Endpoint {ep}</small>").unwrap();
            }
            html.push_str("</li>");
        }
        html.push_str("</ul>");
    }
}

fn tools(html: &mut String, c: &Card, token: &str) {
    let token = escape(token);
    let can_read = !c.pending && (!c.paired_without_reports() || c.on_demand);
    html.push_str(r#"<div class="detail-tools">"#);
    for (path, button, symbol) in [
        ("/read", "Read now", "refresh"),
        ("/refresh", "Retry discovery", "mesh"),
    ] {
        if path == "/read" && !can_read {
            continue;
        }
        write!(
            html,
            r#"<form method="post" action="{path}"><input type="hidden" name="csrf" value="{token}"><input type="hidden" name="node" value="{}"><button>{}{button}</button></form>"#,
            c.node,
            icon(symbol)
        )
        .unwrap();
    }
    html.push_str("</div>");
    if can_read {
        html.push_str(r#"<small>Read now checks battery, energy and sensor values when available. Sleeping devices may take a minute to reply. Retry discovery checks endpoints.</small>"#);
    } else if !c.pending {
        html.push_str("<small>Retry discovery checks for newly supported features. You can keep this device paired.</small>");
    }
    if !c.pending {
        write!(
            html,
            r#"<div class="detail-support"><h4>Missing a feature?</h4>
<small id="report-help">Wake the device to check its Matter capabilities. This can take a minute. The report stays local and excludes live readings.</small>
<form method="post" action="/device/report">
<input type="hidden" name="csrf" value="{token}"><input type="hidden" name="node" value="{}">
<button class="refresh" aria-describedby="report-help">{} Preview support report</button>
</form></div>"#,
            c.node,
            icon("code")
        )
        .unwrap();
    }
}

fn settings(html: &mut String, data: &Snapshot, c: &Card, token: &str) {
    let id = c.node;
    write!(
        html,
        r#"<article class="detail-settings" id="device-settings"><h3>Name and room</h3>
<small>Renaming this device keeps your rules working.</small>
<form class="edit" action="/device" method="post" autocomplete="off">
<input type="hidden" name="csrf" value="{}"><input type="hidden" name="node" value="{id}">
<input type="hidden" name="label_revision" value="{}">
<label for="name">Display name</label>
<input id="name" name="name" maxlength="64" placeholder="{}" value="{}" aria-describedby="default">
<small id="default">Leave blank to use the product name.</small>
<label for="room">Room <span>(optional)</span></label>
<input id="room" name="room" maxlength="48" placeholder="Choose or enter a room" value="{}" list="rooms">
<datalist id="rooms">"#,
        escape(token),
        c.label.revision(),
        escape(display_name(&c.name)),
        escape(&c.label.name),
        escape(&c.label.room)
    )
    .unwrap();
    let rooms: BTreeSet<_> = data
        .cards
        .iter()
        .map(|c| &c.label.room)
        .filter(|s| !s.is_empty())
        .collect();
    for room in rooms {
        write!(html, r#"<option value="{}"></option>"#, escape(room)).unwrap();
    }
    html.push_str("</datalist>");
    button_names(html, c);
    write!(html, r#"<div class="row"><button class="primary">Save changes</button><a href="/mesh">View mesh {}</a></div></form></article>"#, icon("arrow")).unwrap();
}

fn button_names(html: &mut String, card: &Card) {
    if card.pending {
        return;
    }
    let buttons: BTreeSet<_> = card
        .paths
        .iter()
        .filter_map(|&path| match path {
            Path::Button(ep) if (1..u16::MAX).contains(&ep) => Some(ep),
            _ => None,
        })
        .collect();
    if buttons.is_empty() {
        return;
    }
    write!(
        html,
        r#"<fieldset class="detail-buttons" aria-describedby="button-help">
<legend>Button names <span>(optional)</span></legend>
<small id="button-help">Press a button and check <a href="/events/{}" target="_blank" rel="noopener">Events<span class="sr"> (opens in a new tab)</span></a> for its number. Give each button a different name or leave it blank.</small><div>"#,
        card.node
    )
    .unwrap();
    let more = buttons.len() > MAX_DEVICE_BUTTONS;
    for ep in buttons.into_iter().take(MAX_DEVICE_BUTTONS) {
        let name = card
            .label
            .buttons
            .get(&ep)
            .map(String::as_str)
            .unwrap_or("");
        write!(
            html,
            r#"<label for="button_{ep}">Button {ep}<input id="button_{ep}" name="button_{ep}" maxlength="{MAX_BUTTON_NAME}" value="{}" autocapitalize="off" spellcheck="false"></label>"#,
            escape(name)
        )
        .unwrap();
    }
    html.push_str("</div>");
    if more {
        write!(
            html,
            "<small>You can name the first {MAX_DEVICE_BUTTONS} buttons here.</small>"
        )
        .unwrap();
    }
    html.push_str("</fieldset>");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_help_separates_transport_requirements_from_brand_examples() {
        let mut html = String::new();
        pair(&mut html, &Snapshot::default(), Page::Pair, "test-token");
        assert!(html.contains("Pair a Matter over Thread device"));
        assert!(html.contains("Bluetooth for setup and Thread for control"));
        let (intro, help) = html.split_once(r#"<details class="setup-help">"#).unwrap();
        assert!(!intro.contains("IKEA"));
        assert!(
            help.contains("IKEA examples")
                && help.contains("BILRESA")
                && help.contains("GRILLPLATS")
        );
        for stage in [PairStage::Scanning, PairStage::Verifying] {
            let data = Snapshot {
                stage,
                pairing: PairStatus::Failed,
                ..Default::default()
            };
            html.clear();
            pair(&mut html, &data, Page::Progress, "test-token");
            let (notice, _) = html.split_once("</p>").unwrap();
            assert!(notice.contains("Matter over Thread"));
            assert!(!notice.contains("IKEA"));
        }
    }

    #[test]
    fn pairing_progress_follows_the_reported_stage_without_another_form() {
        let mut data = Snapshot {
            pairing: PairStatus::Working(Instant::now()),
            ..Default::default()
        };
        for (index, stage) in [
            PairStage::Preparing,
            PairStage::Scanning,
            PairStage::Connecting,
            PairStage::Verifying,
            PairStage::Joining,
            PairStage::Interviewing,
        ]
        .into_iter()
        .enumerate()
        {
            data.stage = stage;
            let mut html = String::new();
            pair(&mut html, &data, Page::Pair, "test-token");
            assert!(html.contains(&format!("Step {} of 6", index + 1)));
            assert_eq!(html.matches(r#"aria-current="step""#).count(), 1);
            assert!(!html.contains("<form") && !html.contains("test-token"));
        }
    }

    #[test]
    fn direct_read_distinguishes_button_descriptors_from_measurements() {
        let mut card = Card {
            readout: Readout {
                samples: vec!["endpoint 2  button".into()],
                at: Some(Instant::now()),
            },
            ..Default::default()
        };
        let mut html = String::new();
        reports(&mut html, &card, false, "");
        assert!(html.contains("No direct measurements available"));
        card.readout.samples.push("endpoint 3  battery 81 %".into());
        html.clear();
        reports(&mut html, &card, false, "");
        assert!(html.contains("battery 81 %") && html.contains("Endpoint 3"));
        assert!(!html.contains("Endpoint 2") && !html.contains("No direct measurements"));
    }

    #[test]
    fn contact_readout_and_live_report_use_the_same_open_closed_meaning() {
        let card = Card {
            contacts: vec![1],
            paths: vec![Path::Boolean(1)],
            readings: vec!["endpoint 1  boolean state false".into()],
            readout: Readout {
                samples: vec![
                    "endpoint 1  boolean state true".into(),
                    "endpoint 2  boolean state false".into(),
                ],
                at: Some(Instant::now()),
            },
            ..Default::default()
        };
        let mut html = String::new();
        reports(&mut html, &card, false, "");
        assert!(html.contains(">Open</strong>"));
        assert!(html.contains("<span>Contact</span><strong>Closed</strong>"));
        assert_eq!(html.matches("boolean state").count(), 1);
        assert!(html.contains("Endpoint 2"));
    }

    #[test]
    fn only_usable_buttons_get_editable_names_with_escaped_values() {
        let mut data = Snapshot::default();
        let mut card = Card {
            node: 7,
            paths: vec![
                Path::Button(2),
                Path::Button(0),
                Path::Button(1),
                Path::Button(2),
                Path::Button(u16::MAX),
                Path::Motion(3),
            ],
            ..Default::default()
        };
        card.label.buttons.insert(1, "Top <&\"".into());
        let render = |data: &Snapshot, card: &Card| {
            let mut html = String::new();
            device_page(&mut html, data, card, "test");
            html
        };
        let html = render(&data, &card);
        let hidden = format!(r#"name="label_revision" value="{}""#, card.label.revision());
        assert_eq!(html.matches(&hidden).count(), 1);
        assert_eq!(html.matches(r#"name="button_"#).count(), 2);
        assert!(html.contains(r#"href="/events/7" target="_blank""#));
        assert!(html.contains(r#"name="button_1" maxlength="32" value="Top &lt;&amp;&quot;""#));
        assert!(html.contains(r#"name="button_2" maxlength="32" value="""#));
        assert!(html.find("button_1") < html.find("button_2"));
        assert!(!html.contains("Top <"));
        data.preview = true;
        assert!(!render(&data, &card).contains("button_1"));
        assert!(!render(&data, &card).contains("label_revision"));
        data.preview = false;
        card.pending = true;
        assert!(!render(&data, &card).contains("button_1"));
        card.pending = false;
        card.paths = vec![Path::Power(1)];
        assert!(!render(&data, &card).contains("Button names"));
        assert!(render(&data, &card).contains(&hidden));
        card.paths = (1..=100).map(Path::Button).collect();
        assert_eq!(
            render(&data, &card).matches(r#"name="button_"#).count(),
            MAX_DEVICE_BUTTONS
        );
    }

    #[test]
    fn outlet_and_device_actions_escape_the_token_once() {
        let mut data = Snapshot::default();
        data.cards.push(Card {
            node: 4,
            outlets: vec![(1, Some(true))],
            online: true,
            ..Default::default()
        });
        let mut html = String::new();
        device_page(&mut html, &data, &data.cards[0], "a&b");
        assert!(html.contains(r#"action="/power""#));
        assert_eq!(
            html.matches(r#"name="csrf" value="a&amp;b""#).count(),
            html.matches("<form").count()
        );
    }
}
