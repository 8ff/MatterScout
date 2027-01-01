//! Server-rendered, script-free HTML. All names, rooms and readings are
//! untrusted display text. Only numeric paths in the inventory become controls.
mod access;
pub(super) use access::{browser_code, invite_page, key_page, login};
pub(super) mod builder;
mod details;
mod report;
pub(super) use report::support_report;
mod events;
pub(super) mod gateway;
mod home;
mod links;
pub(super) mod migration;
mod preferences;
mod products;
pub(super) use preferences::Theme;

use events::changes;
use home::{home, metric, outlet};
mod samples;
pub(super) use samples::{demo_home, demo_map};
mod topology;

use super::{
    PairStage,
    labels::Label,
    mesh::Mesh,
    reports::{Path, Value},
    watch::{self, Event},
};
use crate::rules::{OffTimers, Record, Rule, Target};
use std::{
    collections::{BTreeMap, VecDeque},
    fmt::Write,
    time::Instant,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Page {
    Devices,
    Device(u64),
    Mesh,
    LiveMesh,
    Rules,
    Events,
    DeviceEvents(u64),
    EventFilters(Option<u64>),
    Pair,
    Progress,
    Settings,
}

#[derive(Default, Clone, Copy)]
pub(super) enum PairStatus {
    #[default]
    Idle,
    Working(Instant),
    Complete(u64),
    Pending(u64),
    Failed,
}

impl PairStatus {
    pub fn running(self) -> bool {
        matches!(self, Self::Working(_))
    }
}

#[derive(Default, Clone)]
pub(super) struct Readout {
    pub samples: Vec<String>,
    pub at: Option<Instant>,
}

#[derive(Default, Clone, Copy)]
pub(super) struct Health {
    pub started: Option<Instant>,
    pub checked: Option<Instant>,
    pub failures: u8,
}

#[derive(Default, Clone)]
pub(super) struct Snapshot {
    pub demo: bool,
    pub theme: Theme,
    pub access: super::auth::View,
    pub settings: super::settings::View,
    pub stage: PairStage,
    pub health: Health,
    pub cards: Vec<Card>,
    pub rules: Vec<Record>,
    pub preview: bool,
    pub activity: Activity,
    pub pairing: PairStatus,
    pub labels_error: bool,
    pub rules_error: bool,
    pub refresh_paused: bool,
}

impl Snapshot {
    pub fn card(&self, node: u64) -> Option<&Card> {
        self.cards.iter().find(|c| c.node == node)
    }

    fn name(&self, node: u64) -> String {
        self.card(node).map_or_else(
            || format!("Node {node}"),
            |c| format!("{} · #{node}", c.title()),
        )
    }
}

#[derive(Default, Clone)]
pub(super) struct Card {
    pub node: u64,
    pub name: String,
    pub label: Label,
    pub pending: bool,
    pub online: bool,
    pub paths: Vec<Path>,
    pub contacts: Vec<u16>,
    pub known_plug: bool,
    pub on_demand: bool,
    pub readings: Vec<String>,
    pub outlets: Vec<(u16, Option<bool>)>,
    pub readout: Readout,
}

impl Card {
    pub(super) fn inventory(node: &super::store::Node) -> Self {
        let paths: Vec<_> = node
            .paths
            .iter()
            .filter_map(|s| watch::path_of(s))
            .collect();
        let contacts = paths
            .iter()
            .filter_map(|path| match *path {
                Path::Boolean(ep) if node.is_contact(ep) => Some(ep),
                _ => None,
            })
            .collect();
        Self {
            node: node.id,
            name: node.name.clone(),
            pending: !node.active(),
            paths,
            contacts,
            known_plug: node.active() && crate::ble::is_grillplats(node.vendor, node.product),
            on_demand: node
                .paths
                .iter()
                .any(|path| super::readings::on_demand(path).is_some()),
            ..Self::default()
        }
    }

    pub(in crate::native) fn title(&self) -> &str {
        if self.label.name.is_empty() {
            display_name(&self.name)
        } else {
            &self.label.name
        }
    }

    pub(super) fn is_contact(&self, ep: u16) -> bool {
        self.contacts.contains(&ep)
    }

    fn contact_label(&self, ep: u16, label: &str) -> String {
        if self.contacts.len() > 1 {
            format!("{label} · Endpoint {ep}")
        } else {
            label.to_owned()
        }
    }

    fn kind(&self) -> (&'static str, &'static str) {
        // A light, relay or plug can all expose On/Off. Neither the
        // product name nor the user's display name establishes its type.
        if !self.outlets.is_empty() || self.paths.iter().any(|p| matches!(p, Path::Power(_))) {
            if self.known_plug {
                ("plug", "Smart plug")
            } else {
                ("power", "On/off device")
            }
        } else if self.paths.iter().any(|p| matches!(p, Path::Button(_))) {
            ("remote", "Remote")
        } else if self.paths.iter().any(|p| matches!(p, Path::Motion(_))) {
            ("motion", "Motion sensor")
        } else if !self.contacts.is_empty() {
            ("contact", "Door / window sensor")
        } else if self
            .paths
            .iter()
            .any(|p| matches!(p, Path::Temperature(_) | Path::Humidity(_)))
        {
            ("climate", "Climate sensor")
        } else if self.paths.iter().any(|p| matches!(p, Path::Boolean(_))) {
            ("other", "Sensor")
        } else {
            ("other", "Matter device")
        }
    }

    // Online status comes from subscriptions. A paired node with none
    // cannot report its availability, even if it supports manual reads.
    pub(super) fn paired_without_reports(&self) -> bool {
        !self.pending
            && self.paths.is_empty()
            && self.readings.is_empty()
            && self.outlets.is_empty()
    }

    fn partial(&self) -> bool {
        self.online && !self.pending && self.readings.len() < self.paths.len()
    }

    fn state(&self) -> (&'static str, &'static str) {
        if self.pending {
            ("offline", "Pending")
        } else if self.paired_without_reports() {
            ("paired", "Paired")
        } else if !self.online {
            ("offline", "Offline")
        } else if self.partial() {
            ("partial", "Partial")
        } else {
            ("online", "Online")
        }
    }
}

#[derive(Default, Clone)]
pub(super) struct Survey {
    pub mesh: Option<Mesh>,
    pub previous_parents: BTreeMap<u64, Parent>,
    pub captured: Option<std::time::SystemTime>,
    pub loading: bool,
    pub failed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Parent {
    Gateway,
    Device(u64),
}

/// Only compare resolved identities. Router numbers and child locators are
/// temporary and can change even though a device stayed with the same parent.
impl Survey {
    pub fn parents(&self) -> BTreeMap<u64, Parent> {
        let mut parents = BTreeMap::new();
        if let Some(mesh) = &self.mesh {
            for router in &mesh.routers {
                let parent = if router.local {
                    Parent::Gateway
                } else if let Some(id) = router.node {
                    Parent::Device(id)
                } else {
                    continue;
                };
                for child in &router.children {
                    if let Some(id) = child.node {
                        parents.insert(id, parent);
                    }
                }
            }
        }
        parents
    }
}

/// Short, memory-only history of device changes. Initial snapshots, setup
/// codes, commands and service diagnostics stay out of this list.
#[derive(Clone, Default)]
pub(super) struct Activity {
    changes: VecDeque<(Instant, u64, Path, Value)>,
    checks: OffTimers,
}

impl Activity {
    pub fn observe(&mut self, event: Event) {
        if let Event::Update {
            node,
            path,
            value,
            at,
        } = event
        {
            self.changes.push_front((at, node, path, value));
            self.changes
                .make_contiguous()
                .sort_by_key(|v| std::cmp::Reverse(v.0));
            self.changes.truncate(64);
        }
    }
    pub fn timers(&mut self, timers: &OffTimers) {
        self.checks.clone_from(timers);
    }
}

fn escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn icon(kind: &str) -> String {
    let shape = match kind {
        "devices" => {
            r#"<rect x="3" y="3" width="7" height="7" rx="2"/><rect x="14" y="3" width="7" height="7" rx="2"/><rect x="3" y="14" width="7" height="7" rx="2"/><rect x="14" y="14" width="7" height="7" rx="2"/>"#
        }
        "mesh" => {
            r#"<path d="m6.4 15.4 4-8m3.2 0 4 8M8 18h8"/><circle cx="12" cy="5" r="3"/><circle cx="5" cy="18" r="3"/><circle cx="19" cy="18" r="3"/>"#
        }
        "events" => r#"<path d="M2 12h5l3-9 4 18 3-9h5"/>"#,
        "pause" => {
            r#"<rect x="5" y="4" width="4" height="16" rx="1"/><rect x="15" y="4" width="4" height="16" rx="1"/>"#
        }
        "play" => {
            r#"<path d="M6 4a1 1 0 0 1 1.5-.85l13 8a1 1 0 0 1 0 1.7l-13 8A1 1 0 0 1 6 20Z"/>"#
        }
        "clock" => r#"<circle cx="12" cy="12" r="9"/><path d="M12 6v6l4 2"/>"#,
        "power" => r#"<path d="M12 2v10m-5-7a9 9 0 1 0 10 0"/>"#,
        "contact" => {
            r#"<rect x="3" y="4" width="10" height="16" rx="2"/><rect x="17" y="6" width="4" height="12" rx="1.5"/><path d="M8 8h.1"/>"#
        }
        "temperature" => {
            r#"<path d="M9 13V5a3 3 0 1 1 6 0v8a5 5 0 1 1-6 0ZM12 8v9"/><circle cx="12" cy="17" r="1"/>"#
        }
        "humidity" => {
            r#"<path d="M12 2C8 8 5 11 5 15a7 7 0 0 0 14 0C19 11 16 8 12 2ZM9 15q0 2 2 3"/>"#
        }
        "plus" => r#"<path d="M5 12h14M12 5v14"/>"#,
        "signal" => {
            r#"<path d="M4 9a12 12 0 0 1 16 0M7 12a8 8 0 0 1 10 0M10 15a4 4 0 0 1 4 0"/><circle cx="12" cy="18" r=".85"/>"#
        }
        "check" => r#"<path d="m5 12 4 4L19 6"/>"#,
        "gateway" => {
            r#"<path d="M4 19V9l8-6 8 6v10M7 15l5-4 5 4"/><circle cx="7" cy="16" r="1.5"/><circle cx="17" cy="16" r="1.5"/><circle cx="12" cy="10" r="1.5"/>"#
        }
        "refresh" => {
            r#"<path d="M20 11a8 8 0 0 0-14-4L4 9m0-5v5h5m-5 4a8 8 0 0 0 14 4l2-2m0 5v-5h-5"/>"#
        }
        "plug" => {
            r#"<path d="M8 3v5m8-5v5M5 8h14v3a7 7 0 0 1-14 0zM12 18v3"/><path d="M10 12h4"/>"#
        }
        "remote" => {
            r#"<rect x="5" y="2" width="14" height="20" rx="4"/><path d="M5 12h14m-7-6v2m-2 9h4"/>"#
        }
        "motion" => {
            r#"<circle cx="11" cy="5" r="2"/><path d="m4 13 2-3 4.5-1.5 3 4 3 1M10 10l-1 5-4 5m4-5 4 1.5L15 21m2-16a5 5 0 0 1 1.5 4M20 3a8 8 0 0 1 2 7"/>"#
        }
        "climate" => {
            r#"<path d="M6 13V5a3 3 0 0 1 6 0v8a5 5 0 1 1-6 0ZM9 9v8"/><circle cx="9" cy="17" r="1"/><path d="M18 6q-3 4-3 6a3 3 0 1 0 6 0q0-2-3-6Z"/>"#
        }
        "settings" => {
            r#"<path d="m9.5 3 .6-1h3.8l.6 2.2 2.1 1.2 2.2-.5 2 3.4-1.6 1.6v3.8l1.6 1.7-2 3.4-2.2-.5-2.1 1.2-.6 2.5h-3.8l-.6-2.5-2.1-1.2-2.2.5-2-3.4 1.6-1.7V10L3.2 8.3l2-3.4 2.2.5 2.1-1.2z"/><circle cx="12" cy="12" r="3.25"/>"#
        }
        "bell" => {
            r#"<path d="M18 10a6 6 0 0 0-12 0c0 5-2 5-2 7h16c0-2-2-2-2-7M10 20a2.3 2.3 0 0 0 4 0M12 2v2"/>"#
        }
        "code" => r#"<path d="m7 7-5 5 5 5m10-10 5 5-5 5M14 4l-4 16"/>"#,
        "download" => r#"<path d="M12 3v12m-5-5 5 5 5-5M4 15v5h16v-5"/>"#,
        "slack" => {
            r#"<path d="M5 8h5m4 0V3m5 13h-5m-4 0v5M8 4.5v-1m11.5 7h1m-4.5 9v1m-11.5-7h-1" stroke-width="3.3" />"#
        }
        "automation" => {
            r#"<rect x="3" y="3" width="6" height="6" rx="2"/><rect x="15" y="15" width="6" height="6" rx="2"/><path d="M6 9v5a4 4 0 0 0 4 4h5m-3-3 3 3-3 3"/>"#
        }
        "arrow" => r#"<path d="M4 12h16m-6-6 6 6-6 6"/>"#,
        _ => r#"<path d="m12 2 9 5v10l-9 5-9-5V7zM3 7l9 5 9-5m-9 5v10"/>"#,
    };
    format!(
        r#"<svg aria-hidden="true" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">{shape}</svg>"#
    )
}

const DEMO_STYLE: &str = include_str!("dashboard/demo.css");
const STYLE: &str = concat!(
    include_str!("dashboard/style.css"),
    include_str!("dashboard/themes.css"),
    include_str!("dashboard/navigation.css")
);
const PREFERENCES: &str = include_str!("dashboard/preferences.css");
const ACCESS_STYLE: &str = include_str!("dashboard/access.css");
const HOME_STYLE: &str = include_str!("dashboard/home.css");
const EVENTS_STYLE: &str = include_str!("dashboard/events.css");
const RULES_STYLE: &str = concat!(
    include_str!("dashboard/rules.css"),
    include_str!("dashboard/notification-rules.css")
);
const DETAIL_STYLE: &str = include_str!("dashboard/details.css");
const MAP_STYLE: &str = include_str!("dashboard/topology.css");

const BRAND: &str = r##"<header class="site-header"><div class="wrap bar"><a href="/" class="brandlink">
<svg class="brand" aria-hidden="true" width="42" height="42" viewBox="0 0 44 44" fill="none">
<path d="M4 31V17L22 4l18 13v14" stroke="currentColor" stroke-width="3.5" stroke-linecap="round" stroke-linejoin="round"/>
<path d="m11 34 11-13 11 13" stroke="#a594ff" stroke-linejoin="round" stroke-width="3"/>
<g fill="currentColor"><circle cx="11" cy="34" r="4.5"/><circle cx="33" cy="34" r="4.5"/><circle fill="#ff83cd" cx="22" cy="21" r="5"/></g></svg>
<h1>Matter<span>Scout</span></h1></a>"##;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Notice<'a> {
    Confirmed(&'a str),
    Warning(&'a str),
    AccessWarning(&'a str),
}

fn document(title: &str, styles: &[&str], theme: Theme) -> String {
    let palette = theme.slug;
    let background = theme.background;
    let scheme = theme.scheme();
    let title = escape(title);
    let mut html = format!(
        r##"<!doctype html><html lang="en" data-theme="{palette}"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="{scheme}"><meta name="theme-color" content="{background}">
<title>{title} · MatterScout</title><style>{STYLE}"##
    );
    for css in styles {
        html.push_str(css);
    }
    html.push_str(r##"</style></head><body><a class="skip" href="#main">Skip to content</a>"##);
    html
}

/// These public pages never contain saved device names, credentials or paths.
pub(super) fn setup(theme: Theme, status: crate::stack::Setup) -> String {
    radio_page(theme, status, false)
}

pub(super) fn waiting(theme: Theme, status: crate::stack::Setup) -> String {
    radio_page(theme, status, true)
}

fn radio_page(theme: Theme, status: crate::stack::Setup, waiting: bool) -> String {
    use crate::stack::Setup;
    let (title, hint) = match status {
        Setup::Missing => (
            "No USB stick detected",
            "Connect one base SMLIGHT SLZB-07 with OpenThread RCP firmware to the Linux gateway.",
        ),
        Setup::Multiple => (
            "More than one USB stick detected",
            "Leave just the SMLIGHT SLZB-07 for this gateway connected, then try again.",
        ),
        Setup::Access => (
            "USB stick unavailable",
            "Check that the gateway user can read and write the SLZB-07 serial device. Close other programs using it.",
        ),
        Setup::Tunnel => (
            "Thread network interface unavailable",
            "Enable /dev/net/tun and allow the gateway account to read and write it.",
        ),
        Setup::Recovery => (
            "Check your saved gateway",
            "MatterScout couldn't open this directory's gateway data. Stop any other controller, check permissions and restore the matching backup if needed. Do not initialize a new network.",
        ),
        Setup::Detected => (
            "Set up your gateway",
            "The SLZB-07 is visible. To pair real accessories, install the gateway on this Linux host. Moving your home? Import your encrypted backup during gateway setup.",
        ),
    };
    let mut html = document(title, &[DEMO_STYLE], theme);
    html.push_str(products::defs());
    html.push_str(BRAND);
    write!(
        html,
        r#"</div></header><main id="main" class="wrap" tabindex="-1">
<article class="usb-guide" aria-labelledby="radio-status"><div class="usb-art">{}</div><div>
<small class="usb-label">Thread gateway</small><h2 id="radio-status" role="status">{title}</h2>
<p>{hint}</p>"#,
        products::art("gateway")
    )
    .unwrap();
    if status == Setup::Recovery {
        html.push_str(r#"<p>Stop this page with Ctrl+C before retrying.</p>
<a class="primary" href="https://github.com/8ff/MatterScout/blob/main/docs/operations.md#troubleshooting" rel="noreferrer">Recovery guide</a>"#);
    } else if waiting {
        write!(html, r#"<p>MatterScout will retry automatically. If this page stops responding while the gateway starts, refresh in a minute.</p>
<a class="primary" href="/">{} Check again</a>"#,icon("refresh")).unwrap();
    } else if status == Setup::Detected {
        write!(html, r#"<div class="usb-actions"><a class="primary" href="https://github.com/8ff/MatterScout/blob/main/docs/installation.md#quick-install" rel="noreferrer">Open installation guide {}</a><a href="/demo">Try sample devices</a></div>"#,icon("arrow")).unwrap();
    } else {
        if crate::container::enabled() && status == Setup::Missing {
            html.push_str("<p>This container can only see USB devices shared with it. To use a real stick, run the gateway installer on the host.</p>");
        }
        write!(html,r#"<div class="usb-actions"><a class="primary" href="/demo">Try sample devices {}</a><a href="/">{} Check again</a></div>"#,icon("arrow"),icon("refresh")).unwrap();
        html.push_str(
            r#"<small>Sample devices work without hardware. Changes are temporary.</small>"#,
        );
    }
    if waiting || status != Setup::Detected {
        html.push_str(r#"<a class="usb-link" href="https://github.com/8ff/MatterScout/blob/main/docs/installation.md#quick-install" rel="noreferrer">Installation and USB setup guide</a>"#);
    }
    html.push_str("</div></article></main></body></html>");
    html
}

/// Render request errors without echoing form data, URLs or diagnostics.
pub(super) fn problem(status: &str, theme: Theme) -> String {
    let access_help;
    let (heading, body, href, action) = match status {
        "503 Service Unavailable" => {
            access_help = format!(
                "Run {} status on the gateway to check the access file. Try again after fixing the reported problem.",
                super::auth::Command::prefix()
            );
            (
                "Access settings unavailable",
                access_help.as_str(),
                "/",
                "Try again",
            )
        }
        "403 Forbidden" => (
            "Reload the gateway",
            "The form has expired or the action is unavailable. Check the device before trying again.",
            "/",
            "Open dashboard",
        ),
        "404 Not Found" => (
            "Page unavailable",
            "This page or device is unavailable.",
            "/",
            "All devices",
        ),
        "413 Content Too Large" => (
            "Photo too large",
            "Crop the image to one Matter QR code. Choose a JPEG or PNG file up to 8 MB.",
            "/pair",
            "Back to pairing",
        ),
        "408 Request Timeout" => (
            "Request timed out",
            "The gateway did not receive the complete request. Check the current state before trying again.",
            "/",
            "Open dashboard",
        ),
        _ => (
            "Check the form",
            "The gateway could not read this request. Check the fields and try again.",
            "/",
            "Open dashboard",
        ),
    };
    let mut html = document(heading, &[], theme);
    html.push_str(BRAND);
    write!(html,r#"</div></header><main id="main" tabindex="-1" class="wrap"><article class="problem"><h2>{heading}</h2><p class="hint">{body}</p><a class="primary" href="{href}">{action} {}</a></article></main></body></html>"#,icon("arrow")).unwrap();
    html
}

/// Only the current page's styles and art travel over the local connection.
fn start(
    section: Page,
    data: &Snapshot,
    notice: Option<Notice<'_>>,
    survey: Option<&Survey>,
) -> String {
    let layout;
    let (title, styles): (&str, &[&str]) = match section {
        Page::Devices => ("Devices", &[HOME_STYLE, EVENTS_STYLE, RULES_STYLE]),
        Page::Device(_) => (
            "Device settings",
            &[HOME_STYLE, EVENTS_STYLE, RULES_STYLE, DETAIL_STYLE],
        ),
        Page::Pair | Page::Progress => ("Add device", &[DETAIL_STYLE]),
        Page::Mesh | Page::LiveMesh => {
            layout = topology::grid_css(survey);
            ("Thread mesh", &[MAP_STYLE, &layout])
        }
        Page::Rules => ("Rules", &[RULES_STYLE]),
        Page::Settings => ("Settings", &[PREFERENCES, ACCESS_STYLE, migration::STYLE]),
        Page::Events | Page::DeviceEvents(_) => ("Events", &[EVENTS_STYLE]),
        Page::EventFilters(_) => ("Filter events", &[EVENTS_STYLE]),
    };
    let mut html = if data.demo {
        let mut extra = styles.to_vec();
        extra.push(DEMO_STYLE);
        document(title, &extra, data.theme)
    } else {
        document(title, styles, data.theme)
    };
    if matches!(section, Page::Device(_) | Page::Pair | Page::Progress) {
        html.push_str(products::defs());
    }
    html.push_str(BRAND);
    html.push_str(r#"<nav aria-label="Gateway">"#);
    for (page, url, label, symbol) in [
        (Page::Devices, "/", "Devices", "devices"),
        (Page::Mesh, "/mesh", "Thread mesh", "mesh"),
        (Page::Rules, "/rules", "Rules", "automation"),
        (Page::Events, "/events", "Events", "events"),
        (Page::Settings, "/settings", "Settings", "settings"),
    ] {
        let selected = if section == page
            || (page == Page::Mesh && section == Page::LiveMesh)
            || (page == Page::Events
                && matches!(section, Page::DeviceEvents(_) | Page::EventFilters(_)))
            || (page == Page::Devices && matches!(section, Page::Device(_)))
        {
            r#" aria-current="page""#
        } else {
            ""
        };
        let label = if page == Page::Mesh {
            r#"<span class="mesh-long">Thread mesh</span><span class="mesh-short" aria-hidden="true">Mesh</span>"#
        } else {
            label
        };
        write!(
            html,
            r#"<a href="{url}"{selected}>{}<span>{label}</span></a>"#,
            icon(symbol)
        )
        .unwrap();
    }
    html.push_str("</nav>");
    if data.demo {
        write!(
            html,
            r#"<a class="primary add" href="/setup">{} Exit demo</a>"#,
            icon("gateway")
        )
        .unwrap();
    } else if !data.preview {
        let (url, label) = if data.pairing.running() {
            ("/pair/status", "Pairing…")
        } else {
            ("/pair", "Add device")
        };
        write!(
            html,
            r#"<a class="primary add" href="{url}">{} {label}</a>"#,
            icon("plus")
        )
        .unwrap();
    }
    html.push_str(r#"</div></header><main id="main" class="wrap" tabindex="-1">"#);
    if data.demo {
        let info = match section {
            Page::Devices => {
                "Try the wall switch or toggle the closet light. Changes last until you stop the demo."
            }
            Page::Rules => {
                "Try a single press on a sample switch to run its rules. Sensor readings are examples."
            }
            _ => "Only sample devices respond. Changes stay in this demo.",
        };
        write!(html, r#"<aside class="demo-banner" role="status">{}<div><strong>Demo mode</strong> <span>Simulated devices</span><p>{info}</p></div></aside>"#,icon("gateway")).unwrap();
    }
    if data.preview {
        html.push_str(r#"<p class="notice"><strong>Preview mode.</strong> Controls and edits are disabled. Rules will not switch devices on or off.</p>"#);
    }
    if data.labels_error {
        html.push_str(r#"<p class="notice">Could not read saved names. Showing the original product names.</p>"#);
    }
    if data.rules_error {
        html.push_str(r#"<p class="notice">Could not read saved rules. Check the gateway log before making changes.</p>"#);
    }
    if section != Page::Settings {
        feedback(&mut html, notice);
    }
    html
}

fn feedback(html: &mut String, notice: Option<Notice<'_>>) {
    if let Some(notice) = notice {
        let (class, message) = match notice {
            Notice::Confirmed(message) => (" confirmed", message),
            Notice::Warning(message) | Notice::AccessWarning(message) => ("", message),
        };
        write!(
            html,
            r#"<p class="notice{class}" role="status">{}</p>"#,
            escape(message)
        )
        .unwrap();
    }
}

pub(super) fn rule_feedback(
    data: &Snapshot,
    csrf: &str,
    original: Option<&crate::rules::Key>,
    text: &str,
    catalog: &str,
    result: Result<(String, Vec<String>), &str>,
) -> String {
    let mut html = start(Page::Rules, data, None, None);
    html.push_str(r#"<section><div class="heading"><h2>Rule JSON</h2><a href="/rules">Back to rules</a></div>"#);
    links::reference(&mut html, data);
    html.push_str(r#"<article class="rule">"#);
    match result {
        Ok((summary, warnings)) => {
            write!(html,r#"<p class="check-result valid" role="status">Syntax valid. Devices and actions match. Nothing has been saved.</p><p class="rule-preview"><bdi>{}</bdi></p>"#,escape(&summary)).unwrap();
            for warning in warnings {
                write!(html, r#"<p class="hint">{}</p>"#, escape(&warning)).unwrap();
            }
        }
        Err(problem) => {
            write!(
                html,
                r#"<p class="check-result invalid" role="status">{}</p>"#,
                escape(problem)
            )
            .unwrap();
        }
    }
    links::json_form(&mut html, csrf, original, text, catalog);
    html.push_str("</article></section></main></body></html>");
    html
}

pub(super) fn render(
    section: Page,
    data: &Snapshot,
    csrf: &str,
    notice: Option<Notice<'_>>,
    map: Option<&Survey>,
) -> String {
    let mut html = start(section, data, notice, map);
    match section {
        Page::Devices => home(&mut html, data, csrf),
        Page::Events => changes(&mut html, data, None, 64),
        Page::DeviceEvents(id) => changes(&mut html, data, Some(id), 64),
        Page::EventFilters(filter) => events::choose_filter(&mut html, data, filter),
        Page::Device(node) => {
            if let Some(card) = data.card(node) {
                details::device_page(&mut html, data, card, csrf);
            } else {
                html.push_str("<p>Device unavailable.</p>");
            }
        }
        Page::Pair | Page::Progress if data.demo => html.push_str(r#"<p class="notice">Pairing requires a real gateway. <a href="/setup">Exit demo and set up USB</a></p>"#),
        Page::Pair | Page::Progress => details::pair(&mut html, data, section, csrf),
        Page::Rules => links::editor(&mut html, data, csrf),
        Page::Settings => preferences::render(&mut html, data, csrf, notice),
        Page::Mesh | Page::LiveMesh => {
            topology::diagram(&mut html, data, map, section == Page::LiveMesh)
        }
    }
    html.push_str("</main></body></html>");
    html
}

fn age(at: Instant) -> String {
    age_seconds(at.elapsed().as_secs())
}

fn age_seconds(seconds: u64) -> String {
    match seconds {
        0..=4 => "Just now".into(),
        5..=59 => format!("{seconds} s ago"),
        60..=3599 => format!("{} min ago", seconds / 60),
        3600..=86399 => format!("{} h ago", seconds / 3600),
        _ => format!("{} d ago", seconds / 86400),
    }
}

fn display_name(name: &str) -> &str {
    match name.trim() {
        "" => "Unnamed device",
        "MYGGSPRAY wrlss mtn sensor" => "MYGGSPRAY motion sensor",
        "TIMMERFLOTTE temp/hmd sensor" => "TIMMERFLOTTE climate sensor",
        other => other,
    }
}

fn unpack(line: &str) -> (Option<u16>, &str) {
    if let Some((num, text)) = line
        .strip_prefix("endpoint ")
        .and_then(|s| s.split_once(' '))
        && let Ok(ep) = num.parse::<u16>()
    {
        return (Some(ep), text.trim_start());
    }
    (None, line)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(rule: Rule) -> Record {
        Record {
            button_revision: None,
            notification: None,
            id: "000000000000000a".into(),
            version: "000000000000000b".into(),
            name: String::new(),
            enabled: true,
            origin: crate::rules::Origin::Legacy,
            rule,
        }
    }

    fn render(
        cards: &[Card],
        rules: &[Rule],
        preview: bool,
        token: &str,
        notice: Option<&str>,
        activity: &Activity,
    ) -> String {
        let data = Snapshot {
            cards: cards.to_vec(),
            rules: rules.iter().copied().map(record).collect(),
            preview,
            activity: activity.clone(),
            ..Default::default()
        };
        super::render(
            Page::Devices,
            &data,
            token,
            notice.map(Notice::Warning),
            None,
        )
    }

    fn fixture(node: u64, name: &str, readings: &[&str]) -> Card {
        Card {
            node,
            name: name.into(),
            online: true,
            readings: readings.iter().map(|s| s.to_string()).collect(),
            outlets: vec![],
            ..Default::default()
        }
    }

    fn paired_node() -> crate::native::store::Node {
        crate::native::store::Node {
            id: 4,
            vendor: 0x1234,
            product: 0x1000,
            name: "Thread accessory".into(),
            paths: Vec::new(),
            device_index: std::num::NonZeroU8::new(1),
            pending_index: None,
        }
    }

    #[test]
    fn a_paired_device_without_live_reports_is_neither_offline_nor_pending() {
        let mut node = paired_node();
        let mut data = Snapshot {
            cards: vec![Card::inventory(&node)],
            pairing: PairStatus::Complete(node.id),
            ..Default::default()
        };
        let page = |data: &Snapshot, kind| super::render(kind, data, "token", None, None);
        let home = page(&data, Page::Devices);
        assert!(home.contains("1 paired") && home.contains(">Paired</span>"));
        assert!(home.contains("No supported controls or readings yet."));
        assert!(!home.contains(">Offline</span>") && !home.contains("Waiting for"));
        let details = page(&data, Page::Device(4));
        assert!(details.contains(">Paired</span>") && details.contains(r#"action="/refresh""#));
        assert!(!details.contains(r#"action="/read""#) && !details.contains("Waiting for"));
        let result = page(&data, Page::Progress);
        assert!(result.contains("Device paired") && result.contains("no supported controls"));

        node.paths.push("0/47/12".into());
        data.cards[0] = Card::inventory(&node);
        let details = page(&data, Page::Device(4));
        assert!(details.contains(r#"action="/read""#) && details.contains("on request"));
        data.cards[0].readout = Readout {
            samples: vec!["endpoint 0  battery 87 %".into()],
            at: Some(Instant::now()),
        };
        assert!(page(&data, Page::Devices).contains("Battery 87 %"));
        assert!(page(&data, Page::Device(4)).contains("battery 87 %"));

        data.cards.push(Card {
            node: 5,
            pending: true,
            ..Default::default()
        });
        let home = page(&data, Page::Devices);
        assert!(home.contains("1 pending") && !home.contains("reconnect"));
        data.cards.push(Card {
            node: 6,
            paths: vec![Path::Motion(1)],
            ..Default::default()
        });
        let home = page(&data, Page::Devices);
        assert!(home.contains("1 offline · 1 pending") && home.contains("Waiting for a report"));
        assert!(home.contains(">Offline</span>") && home.contains(">Pending</span>"));
        assert!(home.contains("0 of 1 online"));
        let card = &mut data.cards[2];
        card.online = true;
        card.readings.push("endpoint 1  motion detected".into());
        card.paths.push(Path::Motion(2));
        let home = page(&data, Page::Devices);
        assert!(home.contains("0 of 1 online") && home.contains("1 partial · 1 pending"));
        assert!(!home.contains("reconnect"));
        data.cards[2].readings.push("endpoint 2  clear".into());
        let home = page(&data, Page::Devices);
        assert!(home.contains("1 of 1 online") && home.contains("1 pending"));
        assert!(!home.contains("readings are unavailable"));
    }

    #[test]
    fn multiple_contacts_share_a_device_without_relabeling_other_boolean_sensors() {
        let mut node = paired_node();
        for ep in 1..=3 {
            node.paths.push(format!("{ep}/69/0"));
            node.paths
                .push(crate::native::store::boolean_descriptor(ep, ep != 2));
        }
        let mut card = Card::inventory(&node);
        assert_eq!(card.contacts, [1, 3]);
        card.readings = vec![
            "endpoint 1  boolean state true".into(),
            "endpoint 2  boolean state false".into(),
            "endpoint 3  boolean state false".into(),
        ];
        card.online = true;
        card.readout = Readout {
            samples: card.readings.clone(),
            at: Some(Instant::now()),
        };
        let data = Snapshot {
            cards: vec![card],
            ..Default::default()
        };
        let details = super::render(Page::Device(4), &data, "token", None, None);
        for expected in [
            "Contact · Endpoint 1",
            "Contact · Endpoint 3",
            ">Closed</strong>",
            ">Open</strong>",
            "boolean state false",
        ] {
            assert_eq!(details.matches(expected).count(), 2, "{expected}");
        }
        assert!(!details.contains("Contact · Endpoint 2"));
    }

    #[test]
    fn on_off_is_a_capability_and_plug_art_requires_a_known_product() {
        let mut node = paired_node();
        node.name = "GRILLPLATS".into();
        node.paths.push("1/6/0".into());
        let mut card = Card::inventory(&node);
        assert_eq!(card.kind(), ("power", "On/off device"));
        card.label.name = "Reading light".into();
        card.outlets.push((1, Some(false)));
        card.online = true;
        let data = Snapshot {
            cards: vec![card],
            ..Default::default()
        };
        let page = super::render(Page::Device(4), &data, "token", None, None);
        assert!(page.contains("Reading light") && page.contains(r#"action="/power""#));
        assert!(page.contains(r##"href="#pa-control""##) && !page.contains("Smart plug"));

        node.vendor = 0x117c;
        node.name = "Power control".into();
        let plug = Card::inventory(&node);
        assert_eq!(plug.kind(), ("plug", "Smart plug"));
        assert!(products::art(plug.kind().0).contains("#pa-plug"));
    }

    #[test]
    fn renders_a_local_home_with_a_single_power_target() {
        let cards = [
            fixture(
                3,
                "BILRESA",
                &[
                    "endpoint 1  button ×1  event 101",
                    "endpoint 2  button ×2  event 102",
                ],
            ),
            Card {
                outlets: vec![(1, Some(true))],
                ..fixture(4, "GRILLPLATS", &["endpoint 1  on"])
            },
            fixture(5, "MYGGSPRAY", &["endpoint 2  motion clear"]),
            fixture(
                6,
                "TIMMERFLOTTE",
                &[
                    "endpoint 1  temperature 21.50 °C (70.70 °F)",
                    "endpoint 2  humidity 37.73 %",
                ],
            ),
        ];
        let rules = [Rule::Button(crate::rules::ButtonRule {
            node: 3,
            button: 2,
            presses: 1,
            target: Target {
                node: 4,
                endpoint: 1,
            },
            on: true,
        })];
        let page = render(&cards, &rules, false, "token", None, &Activity::default());
        for text in [
            "<title>Devices · MatterScout</title>",
            "<h1>Matter<span>Scout</span></h1>",
            "4 of 4 online",
            "Button 1",
            "Button 2",
            "Last press · #102",
            "Double press",
            "clear",
            "21.50 °C",
            "70.70 °F",
            "37.73 %",
            "Button 2",
            r#"<form method="post" action="/power""#,
            r#"name="csrf" value="token""#,
            r#"name="node" value="4""#,
            r#"name="endpoint" value="1""#,
            r#"name="state" value="on""#,
            r#"name="state" value="off""#,
        ] {
            assert!(page.contains(text), "missing {text}");
        }
        assert_eq!(page.matches("<form ").count(), 1);
        assert_eq!(page.matches("Last press").count(), 1);
        assert_eq!(page.matches("<style>").count(), 1);
        assert!(!page.contains(" style="));
        assert!(!page.contains("<script"));
        assert!(!page.contains("https://"));
    }

    #[test]
    fn renaming_a_switch_and_its_target_preserves_the_rules_and_power_controls() {
        let mut data = Snapshot {
            cards: vec![
                Card {
                    paths: vec![Path::Button(2)],
                    ..fixture(3, "BILRESA", &["endpoint 2  button"])
                },
                Card {
                    paths: vec![Path::Power(1)],
                    outlets: vec![(1, Some(true))],
                    ..fixture(4, "GRILLPLATS", &["endpoint 1  on"])
                },
            ],
            rules: vec![record(Rule::Button(crate::rules::ButtonRule {
                node: 3,
                button: 2,
                presses: 1,
                target: Target {
                    node: 4,
                    endpoint: 1,
                },
                on: true,
            }))],
            ..Default::default()
        };
        let editor = |s: &Snapshot| super::render(Page::Rules, s, "token", None, None);
        let before = editor(&data);
        data.cards[0].label.name = "Wall & desk".into();
        data.cards[1].label.name = "Ceiling light".into();
        data.cards[1].label.room = "Upstairs".into();
        let after = editor(&data);
        for field in [
            r#"name="id" value="000000000000000a""#,
            r#"name="version" value="000000000000000b""#,
            "&quot;event&quot;: &quot;single_press&quot;",
            "&quot;button&quot;: &quot;Button 2&quot;",
        ] {
            assert!(before.contains(field) && after.contains(field));
        }
        assert!(after.contains("&quot;device&quot;: &quot;Wall &amp; desk&quot;"));
        assert!(after.contains("&quot;turn_on&quot;: &quot;Ceiling light&quot;"));
        assert!(!after.contains("&quot;3-2&quot;") && !after.contains("&quot;4-1&quot;"));
        let home = super::render(Page::Devices, &data, "token", None, None);
        assert!(home.contains("Upstairs"));
        assert!(home.contains(r#"name="node" value="4""#));
        assert!(home.contains(r#"name="endpoint" value="1""#));
    }

    #[test]
    fn escapes_dynamic_html_including_hidden_values() {
        let card = Card {
            outlets: vec![(2, Some(false))],
            ..fixture(
                2,
                "<svg onload='x'>",
                &["endpoint 9  <other>", "motion <test>"],
            )
        };
        let page = render(
            &[card],
            &[],
            false,
            "a\" & b",
            Some("<script>"),
            &Activity::default(),
        );
        for text in [
            "&lt;svg onload=&#39;x&#39;&gt;",
            "&lt;other&gt;",
            "&lt;test&gt;",
            "a&quot; &amp; b",
            "&lt;script&gt;",
        ] {
            assert!(page.contains(text), "missing {text}");
        }
        assert!(!page.contains("<script"));
        assert!(!page.contains("<svg onload"));
    }

    #[test]
    fn recent_changes_are_bounded_and_countdowns_follow_the_actual_timer() {
        let mut activity = Activity::default();
        let now = Instant::now();
        let target = Target {
            node: 4,
            endpoint: 1,
        };
        let mut timers = OffTimers::default();
        let link = crate::rules::Rule::Motion {
            revision: 0,
            sensor: Target {
                node: 5,
                endpoint: 2,
            },
            target,
            off_delay_secs: 90,
        };
        timers.resume(crate::rules::Shutoff::new(target, &[link]), now);
        activity.timers(&timers);
        let cards = [Card {
            outlets: vec![(1, Some(true))],
            ..fixture(4, "GRILLPLATS <safe>", &["endpoint 1  on"])
        }];
        let page = |recent: &Activity| render(&cards, &[link], false, "token", None, recent);
        activity.observe(Event::Ready {
            node: 4,
            path: Path::Power(1),
            initial: Some(Value::Power(true)),
        });
        assert!(!page(&activity).contains("Recent changes"));
        for elapsed in (0..10).rev() {
            activity.observe(Event::Update {
                node: 4,
                path: Path::Power(1),
                value: Value::Power(elapsed % 2 == 0),
                at: now - std::time::Duration::from_secs(elapsed),
            });
        }
        let html = page(&activity);
        assert!(html.contains("Auto-off check in"));
        assert_eq!(html.matches("href=\"/device/4\"").count(), 10);
        assert!(!html.contains("<safe>"));
        assert!(html.find("Turned on") < html.find("Turned off"));
        assert!(html.contains("Just now"));
        timers.cancel(target);
        activity.timers(&timers);
        assert!(!page(&activity).contains("Auto-off check"));
    }

    #[test]
    fn controls_require_an_online_valid_outlet_and_live_mode() {
        let mut card = fixture(7, "Other", &["endpoint 10  on"]);
        let page = |card: &Card, preview| {
            render(
                std::slice::from_ref(card),
                &[],
                preview,
                "token",
                None,
                &Activity::default(),
            )
        };
        assert!(!page(&card, false).contains("<form"));
        card.outlets = vec![(0, Some(true)), (u16::MAX, Some(false)), (3, None)];
        assert!(!page(&card, false).contains("<form"));
        card.outlets = vec![(1, Some(true))];
        assert!(!page(&card, true).contains("<form"));
        card.online = false;
        let offline = page(&card, false);
        assert!(!offline.contains("<form"));
        assert!(offline.contains("reconnect"));
        assert!(
            render(&[], &[], false, "", None, &Activity::default()).contains("Waiting for devices")
        );
    }
}
