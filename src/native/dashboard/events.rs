//! Recent reports are relative to the time the page was rendered.
//! Holding the page affects only the browser's refresh behavior.
use super::*;

pub(super) fn refresh(html: &mut String, path: &str, paused: bool, interval: u8) {
    let (label, hint, query, symbol) = if paused {
        (
            "Resume refresh",
            "Auto-refresh paused".to_owned(),
            "",
            "play",
        )
    } else {
        (
            "Pause refresh",
            format!("Refreshes every {interval} s"),
            "?refresh=paused",
            "pause",
        )
    };
    write!(html,r#"<div class="live-tools"><a class="auto-refresh" href="{path}{query}" title="{label}" aria-label="{label}. {hint}"><span>{hint}</span>{}</a>
<a class="refresh" href="{path}{}" aria-label="Refresh now">{}<span>Refresh</span></a></div>"#,
      icon(symbol), if paused{"?refresh=paused"}else{""},icon("refresh")).unwrap();
}

fn event_path(filter: Option<u64>) -> String {
    filter
        .map(|id| format!("/events/{id}"))
        .unwrap_or_else(|| "/events".into())
}

fn refresh_query(data: &Snapshot) -> &'static str {
    if data.refresh_paused {
        "?refresh=paused"
    } else {
        ""
    }
}

// Give the device list its own page so a three-second refresh can't
// interrupt the selection. Both choosing and going back keep the prior mode.
pub(super) fn choose_filter(html: &mut String, data: &Snapshot, filter: Option<u64>) {
    let path = event_path(filter);
    let query = refresh_query(data);
    write!(html, r#"<section class="event-picker"><div class="heading"><h2>Filter events</h2><a href="{path}{query}">Back to events</a></div>"#).unwrap();
    filters(html, data, filter);
    html.push_str("</section>");
}

fn filters(html: &mut String, data: &Snapshot, filter: Option<u64>) {
    let chosen = |id| {
        if filter == id {
            r#" aria-current="page""#
        } else {
            ""
        }
    };
    let query = refresh_query(data);
    write!(html,r#"<div class="filters" role="group" aria-label="Filter events"><a href="/events{query}"{}>All devices</a>"#,chosen(None)).unwrap();
    for card in &data.cards {
        let id = card.node;
        write!(
            html,
            r#"<a href="/events/{id}{query}"{}>{}</a>"#,
            chosen(Some(id)),
            escape(&data.name(id))
        )
        .unwrap();
    }
    html.push_str("</div>");
}

fn describe(card: &Card, path: Path, value: Value) -> String {
    let ep = watch::endpoint(path);
    match value {
        Value::Button { count, .. } => {
            let button = card.label.button(ep);
            match count {
                0 => format!("{button} cancelled"),
                1 => format!("{button} pressed"),
                2 => format!("{button} pressed twice"),
                _ => format!("{button} pressed {count} times"),
            }
        }
        Value::Boolean(closed) if path == Path::Boolean(ep) && card.is_contact(ep) => {
            card.contact_label(ep, if closed { "Closed" } else { "Opened" })
        }
        Value::Power(on) => {
            let action = if on { "Turned on" } else { "Turned off" };
            if card
                .paths
                .iter()
                .filter(|p| matches!(p, Path::Power(_)))
                .count()
                > 1
            {
                format!("{action} · Endpoint {ep}")
            } else {
                action.to_owned()
            }
        }
        _ => watch::reading(path, Some(value)),
    }
}

pub(super) fn changes(html: &mut String, data: &Snapshot, filter: Option<u64>, limit: usize) {
    let full = limit > 8;
    let no_reports = match filter {
        Some(id) => data.card(id).is_some_and(Card::paired_without_reports),
        None => !data.cards.is_empty() && data.cards.iter().all(Card::paired_without_reports),
    };
    if no_reports
        && !full
        && let Some(id) = filter
        && !data
            .activity
            .changes
            .iter()
            .any(|(_, node, _, _)| *node == id)
    {
        return;
    }
    let path = event_path(filter);
    if full {
        html.push_str(r#"<section class="event-page"><div class="heading"><h2>Events</h2>"#);
        refresh(html, &path, data.refresh_paused, 3);
        html.push_str("</div>");
        if data.cards.len() > 4 {
            let current = filter
                .map(|id| data.name(id))
                .unwrap_or_else(|| "All devices".into());
            let mode = if data.refresh_paused {
                "&amp;refresh=paused"
            } else {
                ""
            };
            write!(html, r#"<a class="filter-group" href="{path}?filter=choose{mode}">Filter events <span>{}</span></a>"#, escape(&current)).unwrap();
        } else if !data.cards.is_empty() {
            filters(html, data, filter);
        }
    } else {
        let label = if filter.is_some() {
            "Watch events"
        } else {
            "All events"
        };
        write!(html,r#"<section class="activity"><div class="heading"><h2>Recent changes</h2><a href="{path}">{label}</a></div>"#).unwrap();
    }
    if !full
        && filter.is_none()
        && data.activity.changes.len() > 5
        && !data.rules.is_empty()
        && !data.rules_error
    {
        html.push_str(r#"<ul class="changes compact" tabindex="0" aria-label="Recent changes">"#);
    } else {
        html.push_str(r#"<ul class="changes">"#);
    }
    let now = Instant::now();
    let mut found = false;
    for (at, card, path, value) in data
        .activity
        .changes
        .iter()
        .filter(|v| filter.is_none_or(|id| v.1 == id))
        .filter_map(|&(at, node, path, value)| Some((at, data.card(node)?, path, value)))
        .take(limit)
    {
        found = true;
        let elapsed = now.saturating_duration_since(at).as_secs();
        let age = age_seconds(elapsed);
        let id = card.node;
        let kind = card.kind().0;
        let summary = describe(card, path, value);
        // A user identifying the buttons from device settings still needs
        // the physical number after assigning a custom name.
        let number = match path {
            Path::Button(ep)
                if full && filter.is_some() && card.label.buttons.contains_key(&ep) =>
            {
                format!("<small>Button {ep}</small>")
            }
            _ => String::new(),
        };
        let (symbol, accent) = match value {
            Value::Power(true) => ("power", "energized"),
            Value::Power(false) => ("power", "idle"),
            Value::Humidity(_) => ("humidity", kind),
            Value::Temperature(_) => ("temperature", kind),
            _ => (kind, kind),
        };
        write!(
            html,
            r#"<li class="{accent}"><span class="event-symbol">{}</span>
<a href="/device/{id}">{}<small>Node {id}</small></a>
<span class="event-value">{}{number}</span><time datetime="PT{elapsed}S">{age}</time></li>"#,
            icon(symbol),
            escape(card.title()),
            escape(&summary)
        )
        .unwrap();
    }
    if !found {
        html.push_str(if no_reports {
            r#"<li class="quiet">No supported live events.</li>"#
        } else {
            r#"<li class="quiet">Waiting for a device change.</li>"#
        });
    }
    html.push_str("</ul>");
    if full {
        html.push_str(r#"<p class="hint">The gateway keeps the latest 64 changes in memory. Restarting clears this history.</p>"#);
    }
    html.push_str("</section>");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_identified_contacts_report_open_and_close_events() {
        let mut card = Card {
            contacts: vec![1],
            ..Default::default()
        };
        for (closed, expected) in [(true, "Closed"), (false, "Opened")] {
            let reading = Value::Boolean(closed);
            assert_eq!(describe(&card, Path::Boolean(1), reading), expected);
            assert_eq!(
                describe(&card, Path::Boolean(2), reading),
                format!("boolean state {closed}")
            );
            assert_eq!(
                describe(&Card::default(), Path::Boolean(1), reading),
                format!("boolean state {closed}")
            );
        }
        card.contacts.push(3);
        assert_eq!(
            describe(&card, Path::Boolean(3), Value::Boolean(false)),
            "Opened · Endpoint 3"
        );
        assert_eq!(
            describe(&card, Path::Boolean(1), Value::Boolean(true)),
            "Closed · Endpoint 1"
        );
        assert_eq!(
            describe(&card, Path::Boolean(2), Value::Boolean(false)),
            "boolean state false"
        );
    }

    #[test]
    fn filtered_events_identify_the_physical_button_with_its_custom_name() {
        let mut card = Card {
            node: 3,
            paths: vec![Path::Button(1), Path::Button(2)],
            ..Default::default()
        };
        card.label.buttons.insert(1, "<Left>".into());
        let press = Value::Button {
            count: 2,
            number: 91,
        };
        assert_eq!(
            describe(&card, Path::Button(2), press),
            "Button 2 pressed twice"
        );
        let mut data = Snapshot {
            cards: vec![card],
            ..Default::default()
        };
        data.activity
            .changes
            .push_back((Instant::now(), 3, Path::Button(1), press));
        for filter in [None, Some(3)] {
            let mut html = String::new();
            changes(&mut html, &data, filter, 64);
            assert!(html.contains("&lt;Left&gt; pressed twice"));
            assert!(!html.contains("<Left>"));
            assert_eq!(html.contains("<small>Button 1</small>"), filter.is_some());
        }
    }
}
