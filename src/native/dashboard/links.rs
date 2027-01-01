//! One view of saved rules, regardless of who created them. All mutations
//! identify the revision the user saw. JSON edits also pin the inventory
//! used to translate names into the stable device identities.
use super::*;
use crate::{
    native::authoring::Directory,
    rules::{Channel, Key, MAX_DELAY, MAX_MESSAGE, Origin, Trigger},
};

fn involves(rule: Rule, id: u64) -> bool {
    rule.trigger().source().node == id || rule.target().is_some_and(|target| target.node == id)
}

pub(super) fn card_summary(data: &Snapshot, card: &Card) -> String {
    if card.pending {
        return "Finish pairing".into();
    }
    if data.rules_error {
        return "Rules unavailable".into();
    }
    let mut total = 0;
    let mut paused = 0;
    for record in data.rules.iter().filter(|r| involves(r.rule, card.node)) {
        total += 1;
        paused += usize::from(!record.enabled);
    }
    match (total, paused) {
        (0, _) if card.paired_without_reports() => "No rule support".into(),
        (0, _) if card.kind().0 == "remote" => "No actions assigned".into(),
        (0, _) => "No rules".into(),
        (1, 0) => "1 rule".into(),
        (1, 1) => "1 paused rule".into(),
        (n, 0) => format!("{n} rules"),
        (n, p) if n == p => format!("{n} paused rules"),
        (n, p) => format!("{n} rules · {p} paused"),
    }
}

// Always use the same selectors as the editor, including room and endpoint
// qualifiers. A removed device may have no current inventory entry.
fn device_name(data: &Snapshot, directory: &Directory, target: Target, path: Path) -> String {
    directory
        .endpoint_name(target, path)
        .or_else(|| directory.name(target.node))
        .or_else(|| data.card(target.node).map(Card::title))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Device {}-{}", target.node, target.endpoint))
}

fn power_kind(data: &Snapshot, target: Target) -> &'static str {
    if data.card(target.node).is_some_and(|card| card.known_plug) {
        "plug"
    } else {
        "power"
    }
}

struct PowerAction {
    kind: &'static str,
    command: String,
    off: Option<String>,
}

impl PowerAction {
    fn new(data: &Snapshot, record: &Record, directory: &Directory) -> Option<Self> {
        let target = record.rule.target()?;
        let name = device_name(data, directory, target, Path::Power(target.endpoint));
        let state = match record.rule {
            Rule::Button(button) if !button.on => "off",
            Rule::Contact { on: false, .. } => "off",
            _ => "on",
        };
        let off = match record.rule {
            Rule::Motion {
                sensor,
                off_delay_secs,
                ..
            } => {
                let shared = record.enabled && data.rules.iter().any(|r| {
                    r.enabled && matches!(r.rule, Rule::Motion { target: t, sensor: s, .. } if t == target && s != sensor)
                });
                Some(if shared {
                    let enabled: Vec<_> = data
                        .rules
                        .iter()
                        .filter(|r| r.enabled)
                        .map(|r| r.rule)
                        .collect();
                    let delay = crate::rules::Shutoff::new(target, &enabled).delay();
                    format!(
                        "Off after all sensors stay clear for {delay} s · This rule {off_delay_secs} s"
                    )
                } else if off_delay_secs == 0 {
                    "Off when clear".to_owned()
                } else {
                    format!("Off after {off_delay_secs} s clear")
                })
            }
            _ => None,
        };
        Some(Self {
            kind: power_kind(data, target),
            command: format!("Turn {state} {name}"),
            off,
        })
    }
}

const CHANNEL_LABELS: [(Channel, &str); 2] =
    [(Channel::Slack, "Slack"), (Channel::Script, "Script")];

fn channel_issue(data: &Snapshot, available: &[Channel], channel: Channel) -> Option<&'static str> {
    let destination = data.settings.get(channel);
    if data.settings.error {
        Some("unavailable")
    } else if available.contains(&channel) {
        None
    } else if !destination.configured() {
        Some("not configured")
    } else if destination.paused {
        Some("paused")
    } else {
        Some("disabled for rules")
    }
}

fn delivery_warning(html: &mut String, data: &Snapshot, record: &Record, available: &[Channel]) {
    let Some(action) = &record.notification else {
        return;
    };
    let mut issues = Vec::new();
    for (channel, label) in CHANNEL_LABELS {
        if action.notify.contains(&channel)
            && let Some(reason) = channel_issue(data, available, channel)
        {
            issues.push(format!("{label} {reason}."));
        }
    }
    if issues.is_empty() {
        return;
    }
    if record.rule.target().is_some() && record.enabled && !data.preview {
        issues.push("Power control stays active.".into());
    }
    write!(html, r#"<small class="delivery-warning">{} <a href="/settings#notifications">Notification settings</a></small>"#, escape(&issues.join(" "))).unwrap();
}

fn kind(data: &Snapshot, trigger: Trigger) -> &'static str {
    match trigger {
        Trigger::Button { .. } => "remote",
        Trigger::Motion { .. } => "motion",
        Trigger::Power { power, .. } => power_kind(data, power),
        Trigger::Boolean { boolean, .. } => {
            if data
                .card(boolean.node)
                .is_some_and(|c| c.is_contact(boolean.endpoint))
            {
                "contact"
            } else {
                "other"
            }
        }
    }
}

struct Description {
    kind: &'static str,
    when: String,
    source: String,
    power: Option<PowerAction>,
    notify: Option<&'static str>,
}

impl Description {
    fn new(data: &Snapshot, record: &Record, directory: &Directory) -> Self {
        let trigger = record.rule.trigger();
        let input = trigger.source();
        let card = data.card(input.node);
        let (path, when) = match trigger {
            Trigger::Button { button, presses } => {
                let label = card.map_or_else(
                    || format!("Button {}", button.endpoint),
                    |c| c.label.button(button.endpoint),
                );
                let gesture = if presses == 1 {
                    "Single press"
                } else {
                    "Double press"
                };
                (Path::Button(input.endpoint), format!("{gesture} · {label}"))
            }
            Trigger::Motion { occupied, .. } => (
                Path::Motion(input.endpoint),
                if occupied {
                    "Motion detected"
                } else {
                    "Motion clears"
                }
                .to_owned(),
            ),
            Trigger::Power { on, .. } => (
                Path::Power(input.endpoint),
                if on {
                    "Power turns on"
                } else {
                    "Power turns off"
                }
                .to_owned(),
            ),
            Trigger::Boolean { value, .. } => {
                let text = if card.is_some_and(|c| c.is_contact(input.endpoint)) {
                    if value {
                        "Contact closes"
                    } else {
                        "Contact opens"
                    }
                    .to_owned()
                } else {
                    format!("State becomes {value}")
                };
                (Path::Boolean(input.endpoint), text)
            }
        };
        let source = device_name(data, directory, input, path);
        let power = PowerAction::new(data, record, directory);
        let notify = record
            .notification
            .as_ref()
            .map(|action| match action.notify.as_slice() {
                [Channel::Slack] => "Notify via Slack",
                [Channel::Script] => "Notify via script",
                [] => "Notification unavailable",
                _ => "Notify via Slack and script",
            });
        Self {
            kind: kind(data, trigger),
            when,
            source,
            power,
            notify,
        }
    }

    fn flow(&self, html: &mut String) {
        let (kind, symbol) = if let Some(power) = &self.power {
            (power.kind, power.kind)
        } else {
            ("notify", "bell")
        };
        write!(
            html,
            r#"<span class="rule-step {}"><span class="icon">{}</span>
<span><span class="sr">When </span><b>{}</b><small>{}</small></span></span>
<span class="rule-step effect {kind}">{}<span class="icon">{}</span>
<span><span class="sr">Then </span>"#,
            self.kind,
            icon(self.kind),
            escape(&self.when),
            escape(&self.source),
            icon("arrow"),
            icon(symbol)
        )
        .unwrap();
        if let Some(power) = &self.power {
            write!(html, "<b>{}</b>", escape(&power.command)).unwrap();
            if let Some(off) = &power.off {
                write!(html, "<small>{}</small>", escape(off)).unwrap();
            }
            if let Some(action) = self.notify {
                write!(html, "<small>{action}</small>").unwrap();
            }
        } else if let Some(action) = self.notify {
            write!(html, "<b>{action}</b>").unwrap();
        }
        html.push_str("</span></span>");
    }
}

fn status(enabled: bool) -> &'static str {
    if enabled {
        r#"<span class="rule-state">Enabled</span>"#
    } else {
        r#"<span class="rule-state paused">Paused</span>"#
    }
}

pub(super) fn summary(html: &mut String, data: &Snapshot, node: Option<u64>) {
    if data.rules_error {
        return; // The page-wide read error already explains why.
    }
    html.push_str(
        r#"<section><div class="heading"><h2>Rules</h2><a href="/rules">View rules</a></div>"#,
    );
    let mut saved = data
        .rules
        .iter()
        .filter(|record| node.is_none_or(|id| involves(record.rule, id)))
        .peekable();
    if saved.peek().is_none() {
        let message = if node
            .and_then(|id| data.card(id))
            .is_some_and(Card::paired_without_reports)
        {
            "No supported rule events or actions for this device."
        } else {
            "No rules assigned."
        };
        write!(html, r#"<p class="empty">{message}</p></section>"#).unwrap();
        return;
    }
    html.push_str(r#"<ul class="rules">"#);
    let available = data.settings.rule_channels();
    let directory = Directory::new(&data.cards);
    for record in saved {
        let description = Description::new(data, record, &directory);
        html.push_str(r#"<li class="rule-flow">"#);
        if !record.name.is_empty() {
            write!(
                html,
                r#"<span class="brief-title">{}</span>"#,
                escape(&record.name)
            )
            .unwrap();
        }
        description.flow(html);
        html.push_str(status(record.enabled));
        delivery_warning(html, data, record, &available);
        html.push_str("</li>");
    }
    html.push_str("</ul></section>");
}

fn hidden(csrf: &str, record: Option<&Record>) -> String {
    hidden_key(csrf, record.map(Record::key).as_ref())
}

pub(super) fn hidden_key(csrf: &str, key: Option<&Key>) -> String {
    let (id, version) = key.map_or(("", ""), |r| (r.id.as_str(), r.version.as_str()));
    format!(
        r#"<input type="hidden" name="csrf" value="{}"><input type="hidden" name="id" value="{}"><input type="hidden" name="version" value="{}">"#,
        escape(csrf),
        escape(id),
        escape(version)
    )
}

// Format each complete object as a directly selectable JSON value. Render
// the very same names and actions that the agent receives from the gateway.
fn fragment(html: &mut String, clause: &str, value: &serde_json::Value) {
    let text = serde_json::to_string_pretty(value)
        .expect("JSON value")
        .lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ");
    write!(
        html,
        r#"<li><span>{clause}</span><code tabindex="0" dir="ltr">{}</code></li>"#,
        escape(&text)
    )
    .unwrap();
}

pub(super) fn reference(html: &mut String, data: &Snapshot) {
    catalog(html, data, &Directory::new(&data.cards));
}

fn catalog(html: &mut String, data: &Snapshot, directory: &Directory) {
    if data.demo {
        html.push_str(r#"<details class="rule-reference"><summary>Devices and examples</summary>
<div class="rule-guide"><p>This example turns on the closet light with a second switch.</p>
<div class="rule-examples"><pre tabindex="0" dir="ltr"><code>{
  "when": {
    "device": "BILRESA dual button",
    "button": "Button 1",
    "event": "single_press"
  },
  "then": { "turn_on": "Closet light" }
}</code></pre></div>
<p>Single presses switch the sample light. Motion readings and the mesh are static examples. Notifications require a configured gateway.</p></div></details>"#);
        return;
    }
    html.push_str(r#"<details class="rule-reference"><summary><svg aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M20 18V3H7a3 3 0 0 0-3 3v12a3 3 0 0 0 3 3h13M4 18a3 3 0 0 1 3-3h13M9 7h6m-6 4h4"/></svg>Devices and examples</summary>
<div class="rule-guide"><p>Open a device to copy an event into <code>when</code> or an action into <code>then</code>. Saved rules follow device renames.</p>
<ul class="rule-devices">"#);
    let mut found = false;
    for card in data.cards.iter().filter(|c| !c.pending) {
        found = true;
        let events = directory.events(card.node);
        let actions = directory.actions(card.node);
        let title = escape(directory.name(card.node).unwrap_or_else(|| card.title()));
        let support = escape(&directory.support(card.node));
        if events.is_empty() && actions.is_empty() {
            write!(
                html,
                r#"<li class="read-only"><bdi>{title}</bdi><span>{support}</span></li>"#
            )
            .unwrap();
            continue;
        }
        write!(html, r#"<li><details><summary><bdi>{title}</bdi><span>{support}</span></summary><ul class="rule-fragments">"#).unwrap();
        for event in &events {
            fragment(html, "when", &event["when"]);
        }
        for action in &actions {
            fragment(html, "then", action);
        }
        html.push_str("</ul></details></li>");
    }
    if !found {
        html.push_str("<li>No paired devices yet.</li>");
    }
    html.push_str(r#"</ul><p class="rule-channels">"#);
    let available = data.settings.rule_channels();
    for (channel, label) in CHANNEL_LABELS {
        if let Some(reason) = channel_issue(data, &available, channel) {
            write!(html, "<span>{label} {reason}</span>").unwrap();
        } else {
            write!(html, r#"<span class="available">{label} enabled</span>"#).unwrap();
        }
    }
    write!(
        html,
        r#"<a href="/settings#notifications">Notification settings</a></p>
<details class="rule-samples"><summary>Example rules</summary>
<p>Replace the sample names with names from your devices. A rule name is optional.</p>
<p>For motion lighting, use <code>turn_on</code> with <code>off_after_clear_seconds</code> from 0 to {MAX_DELAY}. All linked sensors must stay clear for the longest delay.</p>
<p>Use enabled channels in <code>then.notify</code>. The optional <code>then.message</code> accepts up to {MAX_MESSAGE} plain text characters. Alerts report the event, even if power control fails.</p>
<div class="rule-examples">"#
    )
    .unwrap();
    for example in crate::native::authoring::examples() {
        write!(
            html,
            r#"<pre tabindex="0" dir="ltr"><code>{}</code></pre>"#,
            escape(&example)
        )
        .unwrap();
    }
    html.push_str("</div></details></div></details>");
}

pub(super) fn json_form(
    html: &mut String,
    token: &str,
    key: Option<&Key>,
    text: &str,
    catalog: &str,
) {
    let rows = if text.is_empty() {
        5
    } else {
        text.lines().count().clamp(4, 22)
    };
    // HTML consumes the first newline after a textarea start tag. Preserve
    // leading blank lines so a retry keeps the reported JSON line numbers.
    let prefix = if text.starts_with(['\r', '\n']) {
        "\n"
    } else {
        ""
    };
    // Never bless an unversioned draft from an older browser tab with the
    // current selectors on retry. Legacy numeric edits can still round-trip.
    let version = if catalog.is_empty() {
        String::new()
    } else {
        format!(
            r#"<input type="hidden" name="catalog" value="{}">"#,
            escape(catalog)
        )
    };
    write!(
        html,
        r#"<form class="json-form" method="post" action="/rules/json" autocomplete="off">
{}{version}
<textarea name="rule" aria-label="Rule JSON" dir="ltr" spellcheck="false" autocapitalize="off" autocorrect="off" required rows="{rows}" placeholder="Paste a rule or copy an example from Devices and examples.">{prefix}{}</textarea>
<div class="json-actions"><button type="submit" name="check" value="true">Check syntax{}</button><button class="primary" type="submit">Save</button></div></form>"#,
        hidden_key(token, key),
        escape(text),
        icon("check")
    )
    .unwrap();
}

fn composer(html: &mut String, data: &Snapshot, token: &str, directory: &Directory) {
    write!(
        html,
        r#"<details class="new-rule"><summary class="primary">{}<span>New rule</span></summary>
<article class="rule composer"><h3>New rule</h3>"#,
        icon("plus")
    )
    .unwrap();
    builder::choose(html, data, token, directory, None);
    html.push_str(r#"<details class="advanced-rule"><summary>Write JSON</summary>"#);
    json_form(html, token, None, "", directory.version());
    html.push_str("</details>");
    html.push_str("</article></details>");
}

fn item(
    html: &mut String,
    data: &Snapshot,
    token: &str,
    record: &Record,
    available: &[Channel],
    directory: &Directory,
) {
    let kind = kind(data, record.rule.trigger());
    let sentence = escape(&directory.summary(record));
    let name = escape(&record.name);
    let title = if name.is_empty() { &sentence } else { &name };
    let origin = match record.origin {
        Origin::Mcp => "Created via AI · MCP",
        Origin::Dashboard => "Created in Dashboard",
        Origin::Cli => "Created from the command line",
        Origin::Legacy => "Imported rule",
    };
    write!(
        html,
        r#"<article class="rule saved {}" aria-label="{title}">
<div class="rule-top"><span class="icon">{}</span>
<div class="rule-copy"><h3><bdi>{title}</bdi></h3>"#,
        kind,
        icon(kind)
    )
    .unwrap();
    if !name.is_empty() {
        write!(html, "<p><bdi>{sentence}</bdi></p>").unwrap();
    }
    html.push_str(status(record.enabled));
    delivery_warning(html, data, record, available);
    for warning in directory.warnings(record, &data.rules) {
        write!(
            html,
            r#"<small class="rule-note">{}</small>"#,
            escape(&warning)
        )
        .unwrap();
    }
    html.push_str("</div></div>");
    let edit = if data.preview {
        "View JSON"
    } else {
        "Edit rule"
    };
    write!(html, r#"<details class="rule-code"><summary>{}{edit}<span class="sr"> for {title}</span></summary>
<div class="rule-body"><div class="rule-editor-head"><small>{origin}</small>"#, icon("code")).unwrap();
    let text = directory.pretty(record);
    if !data.preview {
        builder::choose(html, data, token, directory, Some(record));
    }
    html.push_str("</div>");
    if data.preview {
        write!(
            html,
            r#"<pre tabindex="0" aria-label="Rule JSON" dir="ltr"><code>{}</code></pre>"#,
            escape(&text)
        )
        .unwrap();
    } else {
        json_form(html, token, Some(&record.key()), &text, directory.version());
        write!(
            html,
            r#"<details class="remove"><summary>Remove rule<span class="sr"> {title}</span></summary>
<form method="post" action="/rules/remove">{}<span>Remove this rule permanently?</span><button>Confirm removal</button></form></details>"#,
            hidden(token, Some(record))
        )
        .unwrap();
    }
    html.push_str("</div></details>");
    if !data.preview {
        let (toggle, symbol) = if record.enabled {
            ("Pause", "pause")
        } else {
            ("Resume", "play")
        };
        write!(
            html,
            r#"<form class="rule-toggle" method="post" action="/rules/enable">{}<input type="hidden" name="enabled" value="{}"><button>{toggle}<span class="sr"> {title}</span>{}</button></form>"#,
            hidden(token, Some(record)),
            !record.enabled,
            icon(symbol)
        )
        .unwrap();
    }
    html.push_str("</article>");
}

pub(super) fn editor(html: &mut String, data: &Snapshot, token: &str) {
    if data.rules_error {
        html.push_str(r#"<section><div class="heading"><h2>Rules</h2><a href="/rules">Try again</a></div></section>"#);
        return;
    }
    let enabled = data.rules.iter().filter(|r| r.enabled).count();
    let paused = data.rules.len() - enabled;
    write!(html,r#"<section class="rule-page"><div class="heading"><h2>Rules</h2><span class="summary">{enabled} enabled · {paused} paused</span></div>"#).unwrap();
    let directory = Directory::new(&data.cards);
    catalog(html, data, &directory);
    if !data.preview {
        composer(html, data, token, &directory);
    }
    if data.rules.is_empty() {
        write!(
            html,
            r#"<p class="empty rule-empty"><span class="rule-diagram" aria-hidden="true">
<span class="remote"><span class="icon">{}</span></span>{}<span class="power"><span class="icon">{}</span></span>
</span><strong>No rules yet</strong>A rule can switch power, send a notification or do both.</p>"#,
            icon("remote"),
            icon("arrow"),
            icon("power")
        )
        .unwrap();
    }
    let available = data.settings.rule_channels();
    for record in &data.rules {
        item(html, data, token, record, &available, &directory);
    }
    html.push_str("</section>");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        native::settings::Filter,
        rules::{ButtonRule, Notification},
    };

    fn fixtures() -> Snapshot {
        let device = |node, name: &str, path| Card {
            node,
            name: name.into(),
            paths: vec![path],
            ..Default::default()
        };
        let target = Target {
            node: 4,
            endpoint: 1,
        };
        Snapshot {
            cards: vec![
                device(3, "Remote", Path::Button(2)),
                device(4, "Reading light", Path::Power(1)),
                device(5, "Hall", Path::Motion(2)),
            ],
            rules: vec![
                Record {
                    button_revision: None,
                    id: "0123456789abcdef".into(),
                    version: "abcdabcdabcdabcd".into(),
                    name: "Bedtime </code><script>".into(),
                    enabled: false,
                    origin: Origin::Mcp,
                    notification: None,
                    rule: Rule::Button(ButtonRule {
                        node: 3,
                        button: 2,
                        presses: 2,
                        target,
                        on: false,
                    }),
                },
                Record {
                    button_revision: None,
                    id: "123456789abcdef0".into(),
                    version: "bcdebcdebcdebcde".into(),
                    name: String::new(),
                    enabled: true,
                    origin: Origin::Dashboard,
                    notification: None,
                    rule: Rule::Motion {
                        sensor: Target {
                            node: 5,
                            endpoint: 2,
                        },
                        target,
                        revision: 1,
                        off_delay_secs: 120,
                    },
                },
            ],
            ..Default::default()
        }
    }

    fn page(data: &Snapshot) -> String {
        render(Page::Rules, data, "csrf&token", None, None)
    }

    #[test]
    fn only_identified_plugs_use_plug_icons_in_rule_triggers_and_actions() {
        let mut data = fixtures();
        let trigger = Trigger::Power {
            power: Target {
                node: 4,
                endpoint: 1,
            },
            on: true,
        };
        for (known, expected) in [(false, "power"), (true, "plug")] {
            data.cards[1].known_plug = known;
            let mut html = String::new();
            summary(&mut html, &data, Some(4));
            assert!(html.contains(&format!("rule-step effect {expected}")));
            assert_eq!(kind(&data, trigger), expected);
        }
    }

    #[test]
    fn a_retry_keeps_leading_blank_lines_in_the_draft() {
        for start in ["\n", "\r\n", "\n\n", "\r"] {
            let draft = format!("{start}{{\"name\":\"A & B\"}}");
            let mut html = String::new();
            json_form(&mut html, "token", None, &draft, "a&b");
            assert!(html.contains(r#"name="catalog" value="a&amp;b""#));
            assert!(html.contains(&format!(">\n{}</textarea>", escape(&draft))));
        }
    }

    #[test]
    fn rules_read_as_sentences_and_fold_away_the_named_json() {
        let data = fixtures();
        let html = page(&data);
        for forbidden in [
            "<script",
            "/rules/button",
            "/rules/motion",
            "<details class=\"rule-code\" open",
            "&quot;3-2&quot;",
            "&quot;4-1&quot;",
            "&quot;presses&quot;",
            "Remote · #3",
            "Endpoint 2",
        ] {
            assert!(!html.contains(forbidden), "{forbidden}");
        }
        for text in [
            "1 enabled · 1 paused",
            "AI · MCP",
            "Dashboard",
            "Bedtime &lt;/code&gt;&lt;script&gt;",
            "Press Button 2 twice on Remote → Turn off Reading light",
            "Hall detects motion",
            "Turn off after 120 seconds without motion",
            "Devices and examples",
            "Choose an event",
            "Choose action",
            "Write JSON",
            "Edit rule",
            "&quot;button&quot;: &quot;Button 2&quot;",
            "&quot;event&quot;: &quot;double_press&quot;",
            "&quot;turn_off&quot;: &quot;Reading light&quot;",
            r#"name="enabled" value="true""#,
            r#"name="enabled" value="false""#,
            "<button>Pause",
            "<button>Resume",
            "Confirm removal",
        ] {
            assert!(html.contains(text), "missing {text}");
        }
        assert_eq!(html.matches("action=\"/rules/").count(), 10);
        assert_eq!(
            html.matches("name=\"check\" value=\"true\">Check syntax")
                .count(),
            3
        );
        assert_eq!(html.matches("type=\"submit\">Save").count(), 3);
        assert_eq!(html.matches("<textarea").count(), 3);
        let directory = Directory::new(&data.cards);
        assert_eq!(
            html.matches(r#"<details class="rule-code"><summary>"#)
                .count(),
            2
        );
        // Only new rules need a separate disclosure for writing JSON.
        assert_eq!(
            html.matches(r#"<details class="advanced-rule">"#).count(),
            1
        );
        assert_eq!(
            html.matches(&format!(
                r#"name="catalog" value="{}""#,
                directory.version()
            ))
            .count(),
            6
        );
        assert_eq!(html.matches(&hidden("csrf&token", None)).count(), 2);
        for record in &data.rules {
            assert_eq!(html.matches(&hidden("csrf&token", Some(record))).count(), 4);
            assert!(html.contains(&format!(
                ">{}</textarea>",
                escape(&directory.pretty(record))
            )));
        }
    }

    #[test]
    fn multiple_motion_links_show_the_shared_delay_and_ignore_paused_links() {
        let mut data = fixtures();
        data.rules[1].enabled = true;
        let mut second = data.rules[1].clone();
        second.id = "23456789abcdef01".into();
        data.cards.push(Card {
            node: 6,
            name: "Landing".into(),
            paths: vec![Path::Motion(2)],
            ..Default::default()
        });
        if let Rule::Motion {
            sensor,
            off_delay_secs,
            ..
        } = &mut second.rule
        {
            sensor.node = 6;
            *off_delay_secs = 180;
        }
        data.rules.push(second);
        let html = page(&data);
        assert_eq!(
            html.matches("All linked sensors must stay clear for 180 seconds")
                .count(),
            2
        );
        assert!(html.contains("Turn off after 120 seconds without motion"));
        let mut shared = String::new();
        summary(&mut shared, &data, None);
        assert_eq!(
            shared
                .matches("Off after all sensors stay clear for 180 s")
                .count(),
            2
        );
        data.rules[2].enabled = false;
        let html = page(&data);
        assert!(!html.contains(r#"class="rule-note""#));
        let mut overview = String::new();
        summary(&mut overview, &data, None);
        assert!(overview.contains("Off after 120 s clear"));
    }

    #[test]
    fn preview_and_failed_reads_cannot_offer_mutations() {
        let mut data = fixtures();
        data.preview = true;
        let preview = page(&data);
        assert!(preview.contains("Rule JSON") && preview.contains("Turn off Reading light"));
        assert!(!preview.contains(&data.rules[0].version));
        data.preview = false;
        data.rules_error = true;
        let error = page(&data);
        assert!(error.contains("Could not read saved rules") && error.contains("Try again"));
        assert!(!error.contains("Turn off Reading light"));
        for html in [preview, error] {
            assert!(
                !html.contains("<form") && !html.contains("<input") && !html.contains("<textarea")
            );
        }
    }

    #[test]
    fn summaries_distinguish_paused_rules_and_filter_by_device() {
        let data = fixtures();
        assert_eq!(card_summary(&data, &data.cards[0]), "1 paused rule");
        assert_eq!(card_summary(&data, &data.cards[1]), "2 rules · 1 paused");
        assert_eq!(card_summary(&data, &data.cards[2]), "1 rule");
        let mut html = String::new();
        summary(&mut html, &data, Some(3));
        assert!(html.contains("Paused") && html.contains("Turn off Reading light"));
        assert!(!html.contains("Motion detected"));
    }

    #[test]
    fn notification_only_rules_follow_the_trigger_device_and_keep_their_json() {
        let mut data = fixtures();
        data.cards.push(Card {
            node: 8,
            name: "Entry & hall".into(),
            paths: vec![Path::Boolean(1)],
            ..Default::default()
        });
        data.rules.truncate(1);
        data.rules[0].name.clear();
        data.rules[0].enabled = true;
        data.rules[0].notification = Some(Notification {
            notify: vec![Channel::Slack],
            message: "Entry & hall </textarea><script>".into(),
        });
        let button = Target {
            node: 3,
            endpoint: 2,
        };
        let power = Target {
            node: 4,
            endpoint: 1,
        };
        let motion = Target {
            node: 5,
            endpoint: 2,
        };
        let boolean = Target {
            node: 8,
            endpoint: 1,
        };
        let directory = Directory::new(&data.cards);
        for (trigger, caption) in [
            (
                Trigger::Button { button, presses: 1 },
                "Single press · Button 2",
            ),
            (
                Trigger::Motion {
                    motion,
                    occupied: false,
                },
                "Motion clears",
            ),
            (
                Trigger::Motion {
                    motion,
                    occupied: true,
                },
                "Motion detected",
            ),
            (Trigger::Power { power, on: true }, "Power turns on"),
            (Trigger::Power { power, on: false }, "Power turns off"),
            (
                Trigger::Boolean {
                    boolean,
                    value: false,
                },
                "State becomes false",
            ),
            (
                Trigger::Boolean {
                    boolean,
                    value: true,
                },
                "State becomes true",
            ),
        ] {
            data.rules[0].rule = Rule::Notify { trigger };
            let html = page(&data);
            let sentence = directory.summary(&data.rules[0]);
            assert!(html.contains(&escape(&sentence)) && sentence.contains("Notify via Slack"));
            assert!(html.contains(&escape(&directory.pretty(&data.rules[0]))));
            assert!(html.contains("Slack not configured.") && !html.contains("<script>"));
            assert!(!html.contains("Power control stays active."));
            let node = trigger.source().node;
            assert_eq!(card_summary(&data, data.card(node).unwrap()), "1 rule");
            let mut related = String::new();
            summary(&mut related, &data, Some(node));
            assert!(related.contains(caption) && related.contains("Notify via Slack"));
            assert!(!related.contains("Turn on ") && !related.contains("Turn off "));
            assert!(related.contains(r#"href="/settings#notifications""#));
            let mut other = String::new();
            summary(&mut other, &data, Some(99));
            assert!(other.contains("No rules assigned."));
        }
    }

    #[test]
    fn delivery_availability_is_independent_of_power_and_rule_enablement() {
        let mut data = fixtures();
        data.rules[1].notification = Some(Notification {
            notify: vec![Channel::Slack, Channel::Script],
            message: String::new(),
        });
        data.settings.slack.revision = 1;
        data.settings.slack.filters.push(Filter::Rules);
        data.settings.script.revision = 2;
        data.settings.script.paused = true;
        let html = page(&data);
        for text in [
            "Hall detects motion",
            "Turn off after 120 seconds without motion",
            "Notify via Slack and script",
            "Slack enabled",
            "Script paused. Power control stays active.",
        ] {
            assert!(html.contains(text), "missing {text}");
        }
        data.settings.script.paused = false;
        assert!(page(&data).contains("Script disabled for rules."));
        data.rules[1].enabled = false;
        assert!(!page(&data).contains("Power control stays active."));
        data.rules[1].enabled = true;
        data.preview = true;
        assert!(!page(&data).contains("Power control stays active."));
        data.preview = false;
        data.settings.script.filters.push(Filter::Rules);
        assert!(!page(&data).contains(r#"class="delivery-warning""#));
        data.settings.error = true;
        assert!(page(&data).contains("Slack unavailable. Script unavailable."));
    }

    #[test]
    fn catalog_shows_actual_events_actions_and_every_named_example() {
        let mut data = fixtures();
        data.cards[0].paths.push(Path::Boolean(1));
        let mut html = String::new();
        reference(&mut html, &data);
        for text in [
            "&quot;event&quot;: &quot;became_true&quot;",
            "&quot;event&quot;: &quot;became_false&quot;",
            "&quot;event&quot;: &quot;turned_on&quot;",
            "&quot;turn_on&quot;: &quot;Reading light&quot;",
            "&quot;turn_off&quot;: &quot;Reading light&quot;",
            "then.notify",
            "then.message",
            "240 plain text characters",
            "off_after_clear_seconds",
            "/settings#notifications",
        ] {
            assert!(html.contains(text), "missing {text}");
        }
        assert_eq!(
            html.matches("<pre ").count(),
            crate::native::authoring::examples().count()
        );
        for example in crate::native::authoring::examples() {
            assert!(html.contains(&escape(&example)));
        }
    }

    #[test]
    fn reference_lists_only_supported_endpoints_and_never_rewrites_the_rule() {
        let mut data = fixtures();
        data.cards[2].pending = true;
        data.cards[0].paths = vec![
            Path::Button(1),
            Path::Button(0),
            Path::Button(u16::MAX),
            Path::Temperature(4),
        ];
        data.cards.push(Card {
            node: 9,
            name: "Temperature & humidity".into(),
            paths: vec![Path::Temperature(1), Path::Humidity(2)],
            ..Default::default()
        });
        let mut guide = String::new();
        reference(&mut guide, &data);
        let devices = guide.split(r#"<p class="rule-channels">"#).next().unwrap();
        for missing in ["Hall", "Button 0", "Button 2", "Button 65535"] {
            assert!(!devices.contains(missing));
        }
        assert!(devices.contains("Button 1"));
        assert!(
            devices.contains("Temperature &amp; humidity") && devices.contains("Readings only")
        );
        let html = page(&data);
        // An unavailable device leaves the persisted numeric fallback intact.
        assert!(
            html.contains(&escape(&crate::native::authoring::pretty_rule(
                &data.rules[0]
            )))
        );
        data.rules.clear();
        let html = page(&data);
        assert!(html.contains("No rules yet") && html.contains("New rule"));
        assert!(!html.contains("Confirm removal"));
    }

    #[test]
    fn contact_states_and_exact_actions_match_on_every_view() {
        let mut data = fixtures();
        data.cards.push(Card {
            node: 8,
            name: "Closet & hall".into(),
            paths: vec![Path::Boolean(1)],
            contacts: vec![1],
            ..Default::default()
        });
        data.rules[0].name.clear();
        data.rules[0].enabled = true;
        for (closed, event, label, action) in [
            (false, "opened", "opens", "on"),
            (true, "closed", "closes", "off"),
        ] {
            data.rules[0].rule = Rule::Contact {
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
            let html = page(&data);
            assert!(html.contains(&format!(
                "Closet &amp; hall {label} → Turn {action} Reading light"
            )));
            assert!(html.contains(&format!("&quot;event&quot;: &quot;{event}&quot;")));
            assert!(!html.contains("became_false") && !html.contains("Boolean"));
            assert!(html.contains(r#"class="rule-note""#));
            let mut compact = String::new();
            summary(&mut compact, &data, Some(8));
            assert!(compact.contains(&format!("Contact {label}")));
            assert!(compact.contains(&format!("Turn {action} Reading light")));
            assert!(!compact.contains("Endpoint") && !compact.contains("4-1"));
        }
    }

    #[test]
    fn physical_button_names_are_independent_of_actions_and_escaped() {
        let mut data = fixtures();
        data.cards[0].label.buttons.insert(2, "ON & <night>".into());
        let mut duplicate = data.cards[0].clone();
        duplicate.node = 7;
        duplicate.label.room = "Kitchen".into();
        data.cards[0].label.room = "Closet".into();
        data.cards.push(duplicate);
        let html = page(&data);
        assert!(html.contains("Remote (Kitchen)"));
        assert!(html.contains(
            "Press ON &amp; &lt;night&gt; twice on Remote (Closet) → Turn off Reading light"
        ));
        assert!(!html.contains("<night>"));
        let mut compact = String::new();
        summary(&mut compact, &data, Some(3));
        assert!(compact.contains("Double press · ON &amp; &lt;night&gt;"));
        assert!(compact.contains("Remote (Closet)") && compact.contains("Turn off Reading light"));
        assert!(!compact.contains("<night>"));
    }
}
