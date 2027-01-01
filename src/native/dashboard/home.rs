//! Home overview and shared live measurements.
use super::*;

const HORIZON: &str = include_str!("horizon.svg");

pub(super) fn home(html: &mut String, data: &Snapshot, csrf: &str) {
    let cards = &data.cards;
    let pending = cards.iter().filter(|c| c.pending).count();
    let unmonitored = cards.iter().filter(|c| c.paired_without_reports()).count();
    let monitored = cards.len() - unmonitored - pending;
    let partial = cards.iter().filter(|c| c.partial()).count();
    let online = cards
        .iter()
        .filter(|c| c.online && !c.pending && !c.paired_without_reports() && !c.partial())
        .count();
    html.push_str(
        r#"<section class="overview" aria-labelledby="overview-title"><div class="overview-copy">"#,
    );
    if cards.is_empty() {
        html.push_str(r#"<h2 id="overview-title">Waiting for devices</h2><p class="intro">Pair a Matter device to get started.</p>"#);
    } else {
        html.push_str(r#"<h2 id="overview-title">"#);
        if pending == cards.len() {
            write!(html, "<span>Devices</span>{pending} pending").unwrap();
        } else if monitored == 0 {
            write!(html, "<span>Devices</span>{unmonitored} paired").unwrap();
        } else {
            let label = if unmonitored + pending == 0 {
                "Devices"
            } else {
                "Monitored"
            };
            write!(html, "<span>{label}</span>{online} of {monitored} online").unwrap();
        }
        html.push_str(r#"</h2><div class="overview-stats">"#);
        if !data.rules_error {
            let active = data.rules.iter().filter(|r| r.enabled).count();
            write!(
                html,
                r#"<a href="/rules"><span>Rules {}</span>{active} enabled</a>"#,
                icon("arrow")
            )
            .unwrap();
        }
        let total: usize = cards.iter().map(|c| c.paths.len()).sum();
        let ready: usize = cards.iter().map(|c| c.readings.len()).sum();
        if total > 0 {
            write!(
                html,
                r#"<div><span>Subscriptions</span>{ready} of {total} active</div>"#
            )
            .unwrap();
        }
        html.push_str("</div>");
    }
    html.push_str("</div>");
    html.push_str(HORIZON);
    html.push_str(r#"</section><section class="inventory"><div class="heading"><h2>Devices</h2>"#);
    events::refresh(html, "/", data.refresh_paused, 12);
    html.push_str("</div>");
    if !cards.is_empty() {
        let offline = monitored - online - partial;
        let problems: Vec<_> = [
            (offline, "offline"),
            (partial, "partial"),
            (pending, "pending"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, label)| format!("{count} {label}"))
        .collect();
        if !problems.is_empty() {
            let note = if offline + partial == 0 {
                "Open a device to finish pairing."
            } else if online + partial == 0 {
                "Waiting for devices to reconnect. Readings may be out of date."
            } else {
                "Some readings are unavailable."
            };
            write!(
                html,
                r#"<p class="notice"><strong>{}</strong> · {note}</p>"#,
                problems.join(" · ")
            )
            .unwrap();
        }
        html.push_str(r#"<div class="grid">"#);
        for card in cards {
            device(html, card, data, csrf);
        }
        if data.demo {
            write!(html, r#"<article class="device health"><div class="top"><div class="identity"><h3><a href="/mesh">Thread gateway</a></h3><small>Sample network</small></div><span class="status">Demo</span><span class="icon">{}</span></div>
<div class="metrics">Explore how the switch, light and sensors connect.</div><div class="foot"><a href="/mesh">View mesh {}</a></div></article>"#,icon("gateway"),icon("arrow")).unwrap();
        } else {
            health(html, data.health);
        }
        html.push_str("</div>");
    } else if data.health.started.is_some() {
        html.push_str(r#"<div class="grid">"#);
        health(html, data.health);
        html.push_str("</div>");
    } else {
        html.push_str(r#"<p class="empty">No devices paired yet.</p>"#);
    }
    html.push_str("</section>");
    let has_events = data
        .activity
        .changes
        .iter()
        .any(|(_, id, _, _)| data.card(*id).is_some());
    let split = has_events && !data.rules_error && !data.rules.is_empty();
    if split {
        html.push_str(r#"<div class="home-lower">"#);
    }
    if !cards.is_empty() {
        links::summary(html, data, None);
    }
    if has_events {
        changes(html, data, None, 8);
    }
    if split {
        html.push_str("</div>");
    }
}

fn health(html: &mut String, state: Health) {
    let Some(started) = state.started else {
        return;
    };
    let seconds = started.elapsed().as_secs();
    let uptime = match seconds {
        0..=59 => format!("{seconds} s"),
        60..=3599 => format!("{} min", seconds / 60),
        3600..=86399 => format!("{} h {} m", seconds / 3600, seconds % 3600 / 60),
        _ => format!("{} d {} h", seconds / 86400, seconds % 86400 / 3600),
    };
    let (kind, status, last) = match state.checked {
        None => ("offline", "Starting", "Pending".to_owned()),
        Some(at) if state.failures > 0 || at.elapsed().as_secs() > 50 => {
            ("partial", "Check radio", age(at))
        }
        Some(at) => ("online", "Connected", age(at)),
    };
    write!(html,r#"<article class="device health {kind}"><div class="top"><div class="identity"><h3><a href="/mesh">Thread gateway</a></h3>
<small>SLZB-07 · USB radio</small></div><span class="status">{status}</span><span class="icon">{}</span></div>
<div class="metrics"><div class="metric"><small>Radio check</small><strong class="detail">{last}</strong></div>
<div class="metric"><small>Controller uptime</small><strong class="detail">{uptime}</strong></div></div>
<div class="foot"><small>{} Border router</small><a href="/mesh">View mesh {}</a></div></article>"#,icon("gateway"),icon("mesh"),icon("arrow")).unwrap();
}

fn device(html: &mut String, c: &Card, data: &Snapshot, csrf: &str) {
    let rows = c.readings.iter().map(|s| unpack(s)).collect::<Vec<_>>();
    let (kind, label) = c.kind();
    let (state, status) = c.state();
    let preview = data.preview;
    let activity = &data.activity;
    let room = if c.label.room.is_empty() {
        String::new()
    } else {
        format!(" · {}", escape(&c.label.room))
    };
    write!(html, r#"<article id="node/{}" class="device {kind} {state}">
<div class="top"><div class="identity"><h3><a href="/device/{}">{}</a></h3><small>{label} · Node {}{room}</small></div>
<span class="status">{status}</span><span class="icon">{}</span></div><div class="metrics">"#, c.node,c.node,escape(c.title()), c.node,icon(kind)).unwrap();
    if !c.online && (!c.readings.is_empty() || c.outlets.iter().any(|(_, on)| on.is_some())) {
        html.push_str(r#"<small class="cached">Last reported</small>"#);
    }
    for &(endpoint, on) in &c.outlets {
        outlet(html, c, endpoint, on, preview, csrf);
        if !preview
            && c.online
            && on == Some(true)
            && let Some(at) = activity.checks.current_deadline(
                Target {
                    node: c.node,
                    endpoint,
                },
                &data.rules,
            )
        {
            let remaining = at
                .saturating_duration_since(Instant::now())
                .as_secs_f64()
                .ceil() as u64;
            if remaining > 0 {
                write!(html,r#"<small class="countdown">Auto-off check in {remaining} s if motion stays clear</small>"#).unwrap();
            }
        }
    }
    let latest = rows
        .iter()
        .filter_map(|(_, text)| press(text).map(|(_, number)| number))
        .max();
    for (ep, text) in rows {
        if matches!(text, "on" | "off") && c.outlets.iter().any(|&(n, _)| Some(n) == ep) {
            continue;
        }
        metric(html, c, ep, text, latest);
    }
    if data.demo && c.paths.contains(&Path::Button(1)) && c.paths.contains(&Path::Button(2)) {
        write!(html,r#"<form method="post" class="demo-press" action="/demo/press" aria-label="Simulate {}">
<input type="hidden" name="csrf" value="{}"><input type="hidden" name="node" value="{}">
<button name="button" value="1">Press 1</button><button name="button" value="2">Press 2</button></form>"#,escape(c.title()),escape(csrf),c.node).unwrap();
    }
    if c.readings.is_empty() && c.outlets.is_empty() {
        html.push_str(if c.pending {
            "<span>Setup is incomplete. Open Details to retry discovery.</span>"
        } else if !c.paired_without_reports() {
            "<span>Waiting for a report</span>"
        } else if c.on_demand {
            "<span>Measurements available on request in Details.</span>"
        } else {
            "<span>No supported controls or readings yet.</span>"
        });
    }
    html.push_str("</div>");
    let links = escape(&links::card_summary(data, c));
    let battery = if let Some(at) = c.readout.at
        && let Some(value) = c
            .readout
            .samples
            .iter()
            .filter_map(|s| unpack(s).1.strip_prefix("battery "))
            .find(|s| s.ends_with(" %"))
    {
        format!(
            " · <span class=\"battery\">Battery {}</span> ({})",
            escape(value),
            age(at).to_lowercase()
        )
    } else {
        String::new()
    };
    write!(html,r#"<div class="foot"><small>{}<span>{links}{battery}</span></small><a href="/device/{}" aria-label="Details and name for node {}">Details {}</a></div></article>"#,icon("automation"),c.node,c.node,icon("arrow")).unwrap();
}

pub(super) fn outlet(
    html: &mut String,
    card: &Card,
    ep: u16,
    on: Option<bool>,
    preview: bool,
    csrf: &str,
) {
    let value = match on {
        Some(true) => "On",
        Some(false) => "Off",
        None => "Unknown",
    };
    let valid = (1..=0xffff_ffef_ffff_ffff).contains(&card.node) && (1..u16::MAX).contains(&ep);
    write!(html, r#"<div class="outlet"><div><small>Power · Endpoint {ep}</small><strong>{value}</strong></div>"#).unwrap();
    if valid && card.online && on.is_some() && !preview && !csrf.is_empty() {
        write!(
            html,
            r#"<form method="post" action="/power" aria-label="Power for node {} endpoint {ep}">
<input type="hidden" name="csrf" value="{}">
<input type="hidden" name="node" value="{}">
<input type="hidden" name="endpoint" value="{ep}">
<button name="state" value="on" aria-pressed="{}">On</button>
<button name="state" value="off" aria-pressed="{}">Off</button>
</form>"#,
            card.node,
            escape(csrf),
            card.node,
            on == Some(true),
            on == Some(false)
        )
        .unwrap();
    } else {
        html.push_str("<small>Controls unavailable</small>");
    }
    html.push_str("</div>");
}

fn press(text: &str) -> Option<(u8, u64)> {
    let (count, number) = text.strip_prefix("button ×")?.split_once("  event ")?;
    Some((count.parse().ok()?, number.parse().ok()?))
}

// Both subscriptions and direct reads use this format. Only confirmed
// contact endpoints may interpret a Boolean State value as an open door.
pub(super) fn contact_reading(
    card: &Card,
    ep: Option<u16>,
    text: &str,
) -> Option<(String, &'static str)> {
    let ep = ep?;
    if !card.is_contact(ep) {
        return None;
    }
    let state = match text {
        "boolean state false" => "Open",
        "boolean state true" => "Closed",
        _ => return None,
    };
    Some((card.contact_label(ep, "Contact"), state))
}

pub(super) fn metric(
    html: &mut String,
    card: &Card,
    ep: Option<u16>,
    text: &str,
    latest: Option<u64>,
) {
    let endpoint = ep.map(|n| format!("Endpoint {n}")).unwrap_or_default();
    html.push_str(r#"<div class="metric">"#);
    if let Some(temperature) = text.strip_prefix("temperature ") {
        let (c, f) = temperature.split_once(" (").unwrap_or((temperature, ""));
        write!(
            html,
            "<small>{}Temperature</small><strong>{}</strong>",
            icon("temperature"),
            escape(c)
        )
        .unwrap();
        if let Some(f) = f.strip_suffix(')') {
            write!(html, "<small>{}</small>", escape(f)).unwrap();
        }
    } else if let Some(humidity) = text.strip_prefix("humidity ") {
        write!(
            html,
            "<small>{}Humidity</small><strong>{}</strong>",
            icon("humidity"),
            escape(humidity)
        )
        .unwrap();
    } else if let Some(motion) = text.strip_prefix("motion ") {
        write!(
            html,
            r#"<small>Motion · {endpoint}</small><strong class="sense">{}</strong>"#,
            escape(motion)
        )
        .unwrap();
    } else if let Some((label, state)) = contact_reading(card, ep, text) {
        write!(
            html,
            r#"<small>{}{label}</small><strong class="sense">{state}</strong>"#,
            icon("contact")
        )
        .unwrap();
    } else if let Some(ep) = ep
        && (text == "button" || press(text).is_some())
    {
        write!(html, "<small>{}</small>", escape(&card.label.button(ep))).unwrap();
        if let Some((count, number)) = press(text) {
            let action = match count {
                0 => "Cancelled".into(),
                1 => "Single press".into(),
                2 => "Double press".into(),
                _ => format!("{count} presses"),
            };
            let (class, prefix) = if Some(number) == latest && count != 0 {
                ("latest", "Last press · #")
            } else {
                ("event-number", "Event #")
            };
            write!(
                html,
                r#"<strong class="press">{action}</strong><small class="{class}">{prefix}{number}</small>"#
            )
            .unwrap();
        } else {
            html.push_str(r#"<strong class="press">No press yet</strong>"#);
        }
    } else {
        write!(
            html,
            r#"<small>{endpoint}</small><strong class="detail">{}</strong>"#,
            escape(text)
        )
        .unwrap();
    }
    html.push_str("</div>");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identified_contacts_show_states_only_on_their_own_endpoint() {
        let card = Card {
            contacts: vec![1],
            ..Default::default()
        };
        let render = |card: &Card, ep, text| {
            let mut html = String::new();
            metric(&mut html, card, ep, text, None);
            html
        };
        for (value, state) in [
            ("boolean state false", "Open"),
            ("boolean state true", "Closed"),
        ] {
            let html = render(&card, Some(1), value);
            assert!(html.contains(&format!(">{state}</strong>")));
            assert!(!html.contains(value));
            assert!(render(&card, Some(2), value).contains(value));
            assert!(render(&card, None, value).contains(value));
            assert!(render(&Card::default(), Some(1), value).contains(value));
        }
        assert!(render(&card, Some(1), "no reading").contains("no reading"));
    }

    #[test]
    fn button_metrics_escape_labels_and_keep_the_gesture() {
        let mut card = Card::default();
        card.label.buttons.insert(2, "<On & Off>".into());
        let mut html = String::new();
        metric(&mut html, &card, Some(2), "button ×2  event 91", Some(91));
        metric(&mut html, &card, Some(1), "button", None);
        assert!(html.contains("&lt;On &amp; Off&gt;"));
        assert!(!html.contains("<On & Off>"));
        assert!(html.contains("Double press") && html.contains("Last press · #91"));
        assert!(html.contains("Button 1") && html.contains("No press yet"));
    }
}
