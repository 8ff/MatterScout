//! A per-browser theme and two gateway-wide notification destinations.
use super::{Snapshot, age, escape, icon};
use crate::{
    native::settings::{DestinationView, Filter},
    rules::Channel,
};
use std::fmt::Write;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::native) struct Theme {
    pub(in crate::native) slug: &'static str,
    pub(super) background: &'static str,
    label: &'static str,
}

impl Theme {
    pub const ALL: [Self; 5] = [
        Self {
            slug: "amber",
            label: "Amber",
            background: "#0b0e19",
        },
        Self {
            slug: "dracula",
            label: "Dracula",
            background: "#20212c",
        },
        Self {
            slug: "nord",
            label: "Nord",
            background: "#242c39",
        },
        Self {
            slug: "mocha",
            label: "Catppuccin Mocha",
            background: "#181825",
        },
        Self {
            slug: "solarized",
            label: "Solarized Light",
            background: "#eee8d5",
        },
    ];

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.slug == value)
    }

    pub(super) fn scheme(self) -> &'static str {
        if self.slug == "solarized" {
            "light"
        } else {
            "dark"
        }
    }
}
impl Default for Theme {
    fn default() -> Self {
        Self::ALL[0]
    }
}

// Miniature landscapes share the actual palette of the dashboard. The
// surrounding label and check still use the current page's text colours.
const SCENE: &str = r#"<svg aria-hidden="true" viewBox="0 0 220 72" preserveAspectRatio="xMidYMid slice" fill="none">
<path class="stars" d="M14 25h1m27-12h1m33 8h1m-8-13h1m116 14h1m18-11h1M110 7h1M102 28h1M19 5h1M93 12h1" stroke-width="1.7" stroke-linecap="round"/>
<circle class="disc" cx="144" cy="34" r="23"/>
<path class="stripes" d="M116 34h56m-56 5h56m-56 5h56m-56 5h56" stroke-width="2"/>
<path class="ridge" d="M0 38l20-8 25 12 17-8 22 7 8-6 45 19 42-27 23 10 18-9v44H0z"/>
<path class="peaks" d="M0 45l16 6 37-23 34 21 23-7 32 14 56-17 22 9v24H0z" stroke-linejoin="round" stroke-width="1.5"/>
<path class="water" d="M0 56h220M60 60h44m12 0h51m-92 5h36m-70 4h20m49-1h40m22-5h31" stroke-linecap="round" />
</svg>"#;

fn appearance(html: &mut String, data: &Snapshot, csrf: &str) {
    html.push_str(r#"<section id="appearance" class="appearance"><div class="heading"><h2>Appearance</h2></div>
<p class="quiet">Choose a theme for this browser.</p>"#);
    if data.preview {
        write!(
            html,
            r#"<p class="hint">Current theme · {}</p></section>"#,
            data.theme.label
        )
        .unwrap();
        return;
    }
    write!(
        html,
        r#"<form class="palettes" method="post" action="/settings/theme" aria-label="Theme">
<input type="hidden" name="csrf" value="{csrf}">"#
    )
    .unwrap();
    for t in Theme::ALL {
        let selected = t == data.theme;
        write!(html,r#"<button type="submit" class="swatch" name="theme" value="{}" aria-pressed="{selected}"><span class="scene" data-theme="{}">{SCENE}</span><span class="palette-title">{}<span class="pick">{}</span></span></button>"#,t.slug,t.slug,t.label,icon("check")).unwrap();
    }
    html.push_str("</form></section>");
}

fn hidden(html: &mut String, csrf: &str, rev: u64) {
    write!(html,r#"<input type="hidden" name="csrf" value="{csrf}"><input type="hidden" name="revision" value="{rev:016x}">"#).unwrap();
}

fn filters(html: &mut String, view: &DestinationView) {
    html.push_str(r#"<fieldset><legend>Notify me about</legend><div class="filter-options">"#);
    for (kind, field, label) in Filter::ALL {
        let checked =
            if view.filters.contains(&kind) || (!view.configured() && kind == Filter::Rules) {
                " checked"
            } else {
                ""
            };
        write!(
            html,
            r#"<label><input type="checkbox" name="{field}" value="true"{checked}>{label}</label>"#
        )
        .unwrap();
    }
    html.push_str("</div></fieldset>");
}

fn last_delivery(html: &mut String, view: &DestinationView) {
    if let Some(status) = view.last {
        let at = age(status.at);
        let (class, text) = match status.outcome {
            Ok(()) => ("delivered", "Delivery confirmed"),
            Err(reason) => ("undelivered", reason),
        };
        write!(
            html,
            r#"<p class="delivery {class}">{} · {at}</p>"#,
            escape(text)
        )
        .unwrap();
    } else {
        html.push_str(r#"<p class="delivery">No deliveries since the last change or restart.</p>"#);
    }
    if view.pending > 0 || view.dropped > 0 {
        write!(
            html,
            r#"<small>{} pending · {} skipped</small>"#,
            view.pending, view.dropped
        )
        .unwrap();
    }
}

fn destination(html: &mut String, data: &Snapshot, csrf: &str, channel: Channel) {
    let view = data.settings.get(channel);
    let (key, name, symbol) = match channel {
        Channel::Slack => ("slack", "Slack", "slack"),
        Channel::Script => ("script", "Local script", "code"),
    };
    let (class, state) = if view.active() {
        ("online", "Enabled")
    } else if view.paused {
        ("partial", "Paused")
    } else {
        ("offline", "Off")
    };
    write!(html,r#"<article class="destination {class}" id="{key}" aria-labelledby="{key}-title"><div class="top"><span class="icon">{}</span><h3 id="{key}-title">{name}</h3><span class="status">{state}</span></div>"#,icon(symbol)).unwrap();
    if data.preview {
        html.push_str("</article>");
        return;
    }
    write!(
        html,
        r#"<form class="configure" method="post" action="/settings/{key}" autocomplete="off">"#
    )
    .unwrap();
    hidden(html, csrf, view.revision);
    match channel {
        Channel::Slack => {
            let (hint, placeholder, required) = if view.configured() {
                (
                    "A webhook is saved. Leave this blank to keep it.",
                    "Replace saved webhook",
                    "",
                )
            } else {
                (
                    "Use an incoming webhook for the channel you want to notify.",
                    "Paste webhook URL",
                    " required",
                )
            };
            write!(html,r#"<label for="webhook">Incoming webhook URL</label>
<input type="password" inputmode="url" id="webhook" name="webhook" placeholder="{placeholder}" autocomplete="new-password" maxlength="512" spellcheck="false" aria-describedby="hook-hint"{required}>
<small id="hook-hint">{hint}</small>"#).unwrap();
        }
        Channel::Script => {
            let saved = &data.settings.script_path;
            let name = std::path::Path::new(saved)
                .strip_prefix(&data.settings.script_dir)
                .ok()
                .and_then(|p| p.to_str())
                .unwrap_or(saved);
            let path = escape(name);
            let dir = escape(&data.settings.script_dir);
            write!(html,r#"<label for="script-path">Executable path</label>
<input type="text" id="script-path" name="path" value="{path}" placeholder="Filename or absolute path" required spellcheck="false" autocapitalize="off" autocomplete="off" maxlength="1024" aria-describedby="script-hint">
<small id="script-hint">Script directory · <code>{dir}/</code></small>"#).unwrap();
        }
    }
    filters(html, view);
    let save = if view.configured() {
        "Save changes"
    } else {
        "Save and enable"
    };
    write!(html,r#"<div class="row"><button class="primary" name="operation" value="save">{save}</button></div></form>"#).unwrap();
    if view.configured() {
        write!(
            html,
            r#"<form class="delivery-controls" method="post" action="/settings/{key}">"#
        )
        .unwrap();
        hidden(html, csrf, view.revision);
        if view.active() {
            write!(html,r#"<button class="refresh" name="operation" value="test">{} {}</button><button class="refresh" name="operation" value="pause">Pause</button>"#,icon("bell"), if channel==Channel::Slack {"Send test"} else {"Run test"}).unwrap();
        } else {
            html.push_str(
                r#"<button class="refresh" name="operation" value="resume">Resume</button>"#,
            );
        }
        write!(html,r#"<details><summary>Remove</summary><p class="quiet">Remove the saved destination? Its rules will stop sending here.</p><button name="operation" value="remove">Confirm removal</button></details></form>"#).unwrap();
        last_delivery(html, view);
    }
    match channel {
        Channel::Slack=>html.push_str(r#"<details class="setup"><summary>How to connect Slack</summary><p>In your Slack app settings, enable Incoming Webhooks. Choose Add New Webhook to Workspace, approve a channel and paste its URL here.</p><p>Only the gateway stores the URL. Selected events send the device name and message to that channel. Use Send test to check the saved webhook.</p></details>"#),
        Channel::Script=>html.push_str(r#"<details class="setup"><summary>How to install a script</summary><p>Place a trusted executable in the directory above. Set the directory and file to mode <code>0700</code>. Use a simple filename like <code>notify.sh</code> and a shebang such as <code>#!/bin/sh</code>.</p><p>It runs as the gateway user and receives one JSON line on standard input. Read the message as data. Finish within five seconds and exit with code 0. Run test uses the saved path.</p></details>"#),
    }
    html.push_str("</article>");
}

pub(super) fn render(
    html: &mut String,
    data: &Snapshot,
    csrf: &str,
    notice: Option<super::Notice<'_>>,
) {
    appearance(html, data, csrf);
    if data.demo {
        write!(html,r#"<section><div class="heading"><h2>Demo settings</h2><span class="summary">MatterScout v{}</span></div><p class="quiet">Pairing, notifications and agent access are available on an installed gateway. The demo has no connection to your home.</p><a class="refresh" href="/setup">Set up your gateway</a></section>"#, crate::native::updates::CURRENT).unwrap();
        return;
    }
    let (access_issue, notice) = match notice {
        Some(super::Notice::AccessWarning(_)) => (notice, None),
        _ => (None, notice),
    };
    if !data.preview {
        super::migration::settings(html, csrf);
        super::gateway::settings(html, csrf);
    }
    super::access::settings(html, csrf, data, access_issue);
    html.push_str(r##"<section id="notifications"><div class="heading"><h2>Notifications</h2><a href="/rules">View rules</a></div>"##);
    super::feedback(html, notice);
    if data.settings.error {
        html.push_str(r#"<p class="notice">Notifications are disabled. Check the contents and permissions of <code>state/settings.json</code> and restart the gateway.</p></section>"#);
        return;
    }
    html.push_str(r#"<p class="quiet">Select Rule actions to send alerts from individual rules. Other choices apply to all devices. Each destination receives one alert per matching event.</p><div class="destinations">"#);
    for channel in [Channel::Slack, Channel::Script] {
        destination(html, data, csrf, channel);
    }
    html.push_str("</div></section>");
}
