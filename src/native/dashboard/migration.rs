//! The temporary setup server has no access to a live gateway. Only the
//! authenticated, running controller renders the export form.
use super::*;
pub(super) const STYLE: &str = include_str!("migration.css");

pub(super) fn settings(html: &mut String, csrf: &str) {
    write!(html,r##"<section id="backup"><div class="heading"><h2>Move or back up your gateway</h2></div>
<p class="quiet">Save your Thread network, paired devices, names, rules, timers, access and notifications in one encrypted file.</p>
<details class="agent-options"><summary>Export a backup</summary>
<form class="backup-form" action="/backup/export" method="post">
<input type="hidden" name="csrf" value="{}">
<p>Choose a unique passphrase. You’ll need it on the new gateway. There’s no reset if you lose it.</p>
<div class="backup-fields"><label>Backup passphrase<input name="password" type="password" autocomplete="new-password" required minlength="12" maxlength="256"></label>
<label>Confirm passphrase<input name="repeat" type="password" autocomplete="new-password" required minlength="12" maxlength="256"></label></div>
<small>Use at least 12 characters. The encrypted backup contains private keys, webhooks, access records and local scripts.</small>
<button class="primary">Export encrypted backup</button>
<p class="quiet">To move, stop this gateway after downloading. On the new host, connect the original or a replacement SLZB-07 and choose <strong>Import backup</strong>. <a href="https://github.com/8ff/MatterScout/blob/main/docs/operations.md#move-to-another-linux-host" rel="noreferrer">Moving guide</a></p>
</form></details></section>"##,escape(csrf)).unwrap();
}

pub(in crate::native) enum Step<'a> {
    SignIn,
    Choose { new: bool },
    Review { report: &'a str, revision: &'a str },
    Finished { restored: bool, managed: bool },
    ExportError,
}

pub(in crate::native) fn render(
    theme: Theme,
    csrf: &str,
    step: Step<'_>,
    notice: Option<&str>,
) -> String {
    let title = match step {
        Step::SignIn => "Set up MatterScout",
        Step::Choose { new: true } => "Set up your gateway",
        Step::Choose { new: false } => "Import backup",
        Step::Review { .. } => "Review your backup",
        Step::Finished {
            restored: true,
            managed: true,
        } => "Finishing import",
        Step::Finished { restored: true, .. } => "Backup imported",
        Step::Finished { .. } => "Setup confirmed",
        Step::ExportError => "Backup not saved",
    };
    let mut html = document(title, &[ACCESS_STYLE, STYLE], theme);
    html.push_str(BRAND);
    write!(html,r#"</div></header><main class="wrap access-page" id="main" tabindex="-1"><article class="access-sheet transfer-sheet"><div class="access-title"><h2>{title}</h2>{}</div><div class="access-body">"#,include_str!("horizon.svg")).unwrap();
    let token = format!(
        r#"<input type="hidden" name="csrf" value="{}">"#,
        escape(csrf)
    );
    if let Some(message) = notice {
        write!(
            html,
            r#"<p class="notice" role="alert">{}</p>"#,
            escape(message)
        )
        .unwrap();
    }
    match step {
        Step::SignIn => {
            write!(html, r#"<form class="backup-form" method="post" action="/setup/login">{token}
<p>Enter the one-time setup code from the gateway terminal.</p>
<label>Setup code<input id="login-code" type="text" name="code" maxlength="32" autocomplete="one-time-code" spellcheck="false" required></label>
<button class="primary">Continue</button><small>The code expires in 10 minutes. Restart setup for a new code.</small></form>"#).unwrap();
        }
        Step::Choose { new } => {
            if new {
                html.push_str("<p>Create a Thread network or bring your existing devices and settings to this gateway.</p>");
                write!(html, r#"<details name="first-start" class="setup-choice"><summary>Start a new gateway</summary>
<form class="backup-form" method="post" action="/setup/new">{token}
<p>A new network starts with no paired devices. To keep your pairings, import a backup instead.</p>
<label class="ack"><input type="checkbox" name="confirm" value="new" required><span>I’m setting up a new network.</span></label>
<button class="primary">Create new network</button></form></details>"#).unwrap();
                let open = if notice.is_some() { " open" } else { "" };
                write!(html, r#"<details name="first-start" class="setup-choice"{open}><summary>Import backup</summary>"#).unwrap();
            }
            write!(html, r#"<form class="backup-form" method="post" action="/setup/review" enctype="multipart/form-data">{token}
<p>Choose the encrypted backup you exported from the old gateway.</p>
<label>Backup file<input type="file" name="backup" required></label>
<label>Backup passphrase<input name="password" type="password" autocomplete="off" required maxlength="256"></label>
<button class="primary">Review backup</button></form>"#).unwrap();
            if new {
                html.push_str("</details>");
            }
        }
        Step::Review { report, revision } => {
            write!(html, r#"<form class="backup-form" method="post" action="/setup/restore">{token}<input name="revision" type="hidden" value="{}">
<p class="verified">Backup verified</p><p>{}</p>
<p>Connect the original SLZB-07 or a replacement with Thread firmware. At first startup, MatterScout checks that the connected radio loads your saved network.</p>
<p>Import restores browser and agent access as of the backup date. Expired access stays expired. Saved notification scripts can run with gateway permissions.</p>
<label class="ack"><input type="checkbox" required name="confirm" value="restore"><span>I trust this backup and the old gateway is stopped.</span></label>
<button class="primary">Import backup</button></form>
<form method="post" action="/setup/cancel"><button class="refresh">Choose another file</button>{token}</form>"#,escape(revision),escape(report)).unwrap();
        }
        Step::Finished { restored, managed } => {
            if restored {
                html.push_str(
                    "<p>Keep the old gateway stopped. Leave the Thread stick connected while MatterScout verifies your network.</p>",
                );
            }
            html.push_str(if managed {
                "<p>Return to the installer terminal. Once it reports that the gateway is ready, open the dashboard and check the radio and devices.</p>"
            } else {
                "<p>Start MatterScout from this directory and confirm the radio and devices are online.</p>"
            });
            html.push_str(r#"<a class="primary" href="/">Open dashboard</a>"#);
        }
        Step::ExportError => html.push_str(r##"<a href="/settings#backup">Back to Settings</a>"##),
    }
    html.push_str("</div></article></main></body></html>");
    html
}
