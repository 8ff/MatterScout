//! Owner-only service, radio and release controls. All actions are explicit
//! form submissions. Rendering Settings never initiates a network request.
use super::*;
const VERSION: &str = env!("CARGO_PKG_VERSION");

pub(super) fn settings(html: &mut String, csrf: &str) {
    let token = escape(csrf);
    write!(html,r#"<section id="gateway"><div class="heading"><h2>Gateway</h2><span class="quiet">v{VERSION}</span></div>
<div class="row"><form method="post" action="/gateway/status"><input name="csrf" type="hidden" value="{token}"><button>Check gateway health</button></form>"#).unwrap();
    let managed = crate::native::web::gateway::managed();
    if managed || (!crate::container::enabled() && crate::standalone()) {
        write!(html,r#"<form method="post" action="/gateway/check"><input name="csrf" type="hidden" value="{token}"><button>Check for updates</button></form></div>
<p class="quiet">An update check contacts GitHub. You’ll review the release before installing.</p>"#).unwrap();
    } else {
        html.push_str(r#"</div><p class="quiet">For installation and updates, see the <a href="https://github.com/8ff/MatterScout#update" rel="noreferrer">update guide</a>.</p>"#);
    }
    if managed {
        write!(html,r##"<details class="agent-options"><summary>Stop this gateway for a move</summary>
<form class="backup-form" action="/gateway/stop" method="post"><input name="csrf" type="hidden" value="{token}">
<p>First <a href="#backup">export a backup</a> in this browser. Stop within 15 minutes, before making more changes. This disables automatic startup and stops devices from responding to this gateway. You’ll need the terminal to start it again.</p>
<label class="ack"><input type="checkbox" name="confirm" value="stop" required><span>I saved the backup and its passphrase and I’m ready to move the radio.</span></label>
<button>Stop and disable this gateway</button></form></details>"##).unwrap();
    }
    html.push_str("</section>");
}

pub(in crate::native) enum ResultPage {
    Current,
    Available(String),
    Installing(String),
    NativeUpdated(String),
    Stopping,
    Nearby(Vec<String>),
    Status {
        thread: String,
        bluetooth: bool,
        registrations: Option<Vec<String>>,
    },
    Problem(&'static str),
}

pub(in crate::native) fn render(theme: Theme, csrf: &str, result: ResultPage) -> String {
    let title = match &result {
        ResultPage::Current => "Up to date",
        ResultPage::Available(_) => "Update available",
        ResultPage::Installing(_) => "Update requested",
        ResultPage::NativeUpdated(_) => "Update installed",
        ResultPage::Stopping => "Stop requested",
        ResultPage::Nearby(_) => "Nearby devices",
        ResultPage::Status { .. } => "Gateway health",
        ResultPage::Problem(_) => "Check your gateway",
    };
    let mut html = document(title, &[ACCESS_STYLE, migration::STYLE], theme);
    html.push_str(BRAND);
    write!(html,r#"</div></header><main class="wrap access-page" id="main" tabindex="-1"><article class="access-sheet transfer-sheet"><div class="access-title"><h2>{title}</h2>{}</div><div class="access-body">"#,include_str!("horizon.svg")).unwrap();
    let back = match &result {
        ResultPage::Nearby(_) => r#"<a class="primary" href="/pair">Back to pairing</a>"#,
        ResultPage::Stopping => "",
        _ => r##"<a href="/settings#gateway">Back to Settings</a>"##,
    };
    match result {
        ResultPage::Status {
            thread,
            bluetooth,
            registrations,
        } => {
            let bluetooth = if bluetooth {
                "Bluetooth is on and ready for pairing."
            } else {
                "Bluetooth unavailable. Check the adapter and BlueZ before pairing."
            };
            write!(html, "<p>MatterScout v{VERSION}</p><p>{}</p><p>{bluetooth}</p><h3>Thread service registrations</h3>",
                escape(&thread)).unwrap();
            match registrations {
                None => html.push_str("<p>Couldn’t read registrations.</p>"),
                Some(entries) if entries.is_empty() => {
                    html.push_str("<p>No current Matter registrations.</p>")
                }
                Some(entries) => list(&mut html, &entries),
            }
            html.push_str(r#"<p class="quiet">A registration can outlast a connection. Check devices for current readings.</p><a href="/">Devices</a><a href="/mesh">Thread mesh</a>"#);
        }
        ResultPage::Nearby(entries) => {
            if entries.is_empty() {
                html.push_str("<p>No Matter setup advertisements in 10 seconds. Wake the accessory and put it in pairing mode near the gateway.</p>");
            } else {
                html.push_str("<p>Seen over Bluetooth in the last 10 seconds. Use the setup code on the device to pair it.</p>");
                list(&mut html, &entries);
            }
        }
        ResultPage::Current => {
            write!(
                html,
                "<p>Running v{VERSION}. GitHub has no newer stable release.</p>"
            )
            .unwrap();
        }
        ResultPage::Available(next) => {
            let next = escape(&next);
            let restart = if crate::container::enabled() {
                "The gateway will restart and the dashboard may disconnect briefly."
            } else {
                "After installation, restart this binary from the same directory to use the new version."
            };
            write!(html, r##"<p>Running v{VERSION}. <a href="https://github.com/8ff/MatterScout/releases/tag/v{next}" rel="noreferrer">Read the release notes for v{next}</a>.</p>
<p>{restart} <a href="/settings#backup">Export a backup</a> before installing.</p>
<form method="post" action="/gateway/install" class="backup-form"><input name="csrf" type="hidden" value="{}"><input name="version" type="hidden" value="{next}">
<label class="ack"><input type="checkbox" required name="confirm" value="install"><span>I’m ready to update to v{next}.</span></label>
<button class="primary">Install v{next}</button></form>"##, escape(csrf)).unwrap();
        }
        ResultPage::Installing(next) => {
            write!(html, "<p>The host will verify and install v{}. Allow a few minutes, then reopen Settings to confirm the version. If it hasn’t changed, check the user service log before retrying.</p>", escape(&next)).unwrap();
        }
        ResultPage::NativeUpdated(next) => {
            write!(
                html,
                "<p>Restart the standalone binary from this gateway’s directory to use v{}.</p>",
                escape(&next)
            )
            .unwrap();
        }
        ResultPage::Stopping => {
            html.push_str("<p>The host will disable startup and stop this gateway. Confirm it has stopped before unplugging your radio. Keep it stopped while its replacement is running.</p>");
        }
        ResultPage::Problem(text) => {
            write!(
                html,
                r#"<p class="notice" role="alert">{}</p>"#,
                escape(text)
            )
            .unwrap();
        }
    }
    html.push_str(back);
    html.push_str("</div></article></main></body></html>");
    html
}

fn list(html: &mut String, items: &[String]) {
    html.push_str("<ul>");
    for item in items {
        write!(html, "<li>{}</li>", escape(item)).unwrap();
    }
    html.push_str("</ul>");
}
