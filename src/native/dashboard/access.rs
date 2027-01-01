//! Browser sign-in and owner-managed agent keys.
use super::*;
use crate::native::auth::{self, GUIDE_URL, INVITE_SECONDS, TEMP_SECONDS};

fn page(title: &str, theme: Theme) -> String {
    let mut html = document(title, &[ACCESS_STYLE], theme);
    html.push_str(BRAND);
    html.push_str(r#"</div></header><main class="wrap access-page" id="main" tabindex="-1">"#);
    html
}

fn token(csrf: &str) -> String {
    format!(
        r#"<input type="hidden" name="csrf" value="{}">"#,
        escape(csrf)
    )
}

pub(in crate::native) fn login(
    theme: Theme,
    csrf: &str,
    next: &str,
    error: Option<&str>,
) -> String {
    let (where_to_run, command) = if crate::container::enabled() {
        (
            "On the gateway, run this command as the user who installed MatterScout. Paste the code below.",
            "~/.local/bin/matterscout login",
        )
    } else if auth::Command::prefix() == "~/.local/bin/matter-gw auth" {
        (
            "Run this command in the gateway’s working directory, then paste the code below.",
            "~/.local/bin/matter-gw auth login",
        )
    } else {
        (
            "Run this command in the project folder on the gateway, then paste the code below.",
            "./matter-ai login",
        )
    };
    let mut html = page("Sign in", theme);
    write!(
        html,
        r#"<article class="access-sheet">
<div class="access-title"><h2>Sign in</h2>{}</div>
<form class="access-body" method="post" action="/login">
{}<input type="hidden" name="next" value="{}">
<p>{where_to_run}</p>
<code class="access-command">{command}</code>"#,
        include_str!("horizon.svg"),
        token(csrf),
        escape(next)
    )
    .unwrap();
    let invalid = if let Some(message) = error {
        write!(
            html,
            r#"<p class="notice" id="login-error" role="alert">{}</p>"#,
            escape(message)
        )
        .unwrap();
        r#" aria-invalid="true" aria-describedby="login-error code-help""#
    } else {
        r#" aria-describedby="code-help""#
    };
    write!(html, r#"<label for="login-code">Sign-in code</label>
<input id="login-code" name="code" type="text" autocomplete="one-time-code" spellcheck="false" autocapitalize="characters" placeholder="XXXX-XXXX-XXXX" required{invalid}>
<small id="code-help">The code expires in 10 minutes. You can also get one from Settings → Access → Browsers in a signed-in browser.</small>
<button class="primary">Sign in {}</button>
<small>This browser will stay signed in for 30 days.</small>
</form></article></main></body></html>"#, icon("arrow")).unwrap();
    html
}

pub(in crate::native) fn browser_code(theme: Theme, code: &str) -> String {
    let mut html = page("Sign in another browser", theme);
    write!(html,r##"<article class="access-sheet"><div class="access-title"><h2>One-time sign-in code</h2></div>
<div class="access-body"><p>Enter this code on your other browser within 10 minutes. Anyone with it can control your home and export the gateway.</p><code class="access-command">{}</code>
<a href="/settings#agents">Back to Settings</a></div></article></main></body></html>"##,escape(code)).unwrap();
    html
}

pub(super) fn settings(html: &mut String, csrf: &str, data: &Snapshot, notice: Option<Notice<'_>>) {
    let access = &data.access;
    let token = token(csrf);
    write!(html, r#"<section id="agents"><div class="heading"><h2>Access</h2>
<form method="post" action="/auth/logout">{token}<button class="refresh">Sign out<span class="sr"> of this browser</span></button></form></div>"#).unwrap();
    feedback(html, notice);
    if data.preview {
        html.push_str("</section>");
        return;
    }
    let room = access.agents.len() < auth::LIMIT;
    write!(html,r#"<details class="agent-options"><summary>Browsers · {} signed in</summary>
<div class="agent-intro"><form method="post" action="/auth/browser" class="backup-form">{token}
<p>Sign in another browser you trust. Issuing a new code cancels the previous one.</p><button class="refresh">Get a sign-in code</button></form>
<form method="post" action="/auth/logout-all" class="backup-form">{token}
<label class="ack"><input type="checkbox" name="confirm" value="all" required><span>Sign out this browser too and cancel pending codes.</span></label>
<button class="destructive">Sign out all browsers</button></form></div></details>"#,access.browsers).unwrap();
    write!(html, r#"<article class="agent-panel"><div class="agent-intro">
<div><h3>Invite an agent</h3>
<p class="quiet">Send a trusted local agent one link and your request. It can see devices and create, edit or delete rules. For rule access alone, use an agent without terminal or file access to the gateway.</p>
<p class="invite-time">{} min to claim · {} min of access</p></div>"#, INVITE_SECONDS / 60, TEMP_SECONDS / 60).unwrap();
    if room {
        write!(html, r#"<form method="post" action="/auth/invite" class="agent-create">
{token}<input type="hidden" name="revision" value="{}">
<label for="invite-name">Agent name <span>(optional)</span></label>
<div class="row"><input id="invite-name" name="name" maxlength="48" autocomplete="off" placeholder="e.g. Desk assistant">
<button class="primary">{} Create invite link</button></div></form>"#, access.revision, icon("plus")).unwrap();
    } else {
        html.push_str(r#"<p class="quiet">All 16 places are in use. Revoke a key or invite to add another.</p>"#);
    }
    write!(
        html,
        r#"</div>
<details class="agent-options"><summary>Permanent keys and MCP setup</summary>
<div class="agent-intro"><div><h3>Permanent keys</h3>
<p class="quiet">For agents you use regularly. Keys stay active until you revoke them.</p>
<p class="agent-address">MCP URL <code>{}</code></p>
<p class="agent-address"><a href="/agent">Agent guide</a> <code>{GUIDE_URL}</code></p></div>"#,
        auth::URL
    )
    .unwrap();
    if room {
        write!(html, r#"<form method="post" action="/auth/create" class="agent-create">
{token}<input type="hidden" name="revision" value="{}">
<label for="agent-name">Agent name <span>(optional)</span></label>
<div class="row"><input id="agent-name" name="name" maxlength="48" autocomplete="off" placeholder="e.g. Laptop">
<button class="refresh">{} Create key</button></div></form>"#, access.revision, icon("plus")).unwrap();
    }
    html.push_str("</div></details>");
    if room {
        write!(html,r#"<details class="agent-options"><summary>Use an existing agent key</summary>
<form method="post" action="/auth/add-key" class="backup-form">{token}<input name="revision" type="hidden" value="{}">
<p>Only use a dedicated random key for this gateway. Its holder can read your devices and change your rules.</p>
<label>Agent name<input name="name" maxlength="48" autocomplete="off"></label>
<label>Gateway key<input name="key" type="password" autocomplete="off" minlength="32" maxlength="128" required></label>
<button class="refresh">Add key</button></form></details>"#,access.revision).unwrap();
    }
    if !access.agents.is_empty() {
        html.push_str(r##"<div class="agent-list-title"><h3>Agents and invites</h3><a class="refresh" href="/settings/access">Refresh</a></div>
<ul class="agent-keys" aria-label="Agents and invites">"##);
        for agent in &access.agents {
            let id = escape(&agent.id);
            let name = escape(&agent.name);
            let status = escape(&agent.grant.description());
            let (kind, message) = if agent.grant.pending() {
                (
                    "invite",
                    "This link will stop working. If already claimed, the agent will lose access.",
                )
            } else {
                (
                    "key",
                    "This agent will lose access immediately. Saved rules will keep running.",
                )
            };
            write!(
                html,
                r#"<li><div><bdi>{name}</bdi><small>{status} · ID <code>{id}</code></small></div>
<details><summary>Revoke<span class="sr"> {kind} {id} for <bdi>{name}</bdi></span></summary>
<form method="post" action="/auth/revoke">{token}<input type="hidden" name="id" value="{id}">
<p>{message}</p>
<button>Revoke {kind}</button></form></details></li>"#
            )
            .unwrap();
        }
        html.push_str("</ul>");
    }
    html.push_str("</article></section>");
}

pub(in crate::native) fn invite_page(theme: Theme, link: &str) -> String {
    let mut html = page("Invite link ready", theme);
    write!(html, r##"<article class="access-sheet agent-result">
<div class="access-title"><h2>Invite link ready</h2><span class="icon">{}</span></div>
<div class="access-body">
<p><strong>Copy this private link now.</strong> Paste it into your agent’s chat along with your request.</p>
<label for="agent-invite">One-time link</label>
<textarea id="agent-invite" rows="4" dir="ltr" readonly spellcheck="false" autocomplete="off" aria-describedby="invite-help">{}</textarea>
<p class="quiet" id="invite-help">Anyone who claims it within {} minutes can see devices and manage rules for {} minutes. You can revoke access at any time.</p>
<p class="invite-example">“Use only this link’s rule tools. Make a double tap on the desk switch turn off the lamp. If unsupported, explain and stop.”</p>
<small>Share the full link, including the part after #. The agent needs HTTP access to this gateway.</small>
<a class="primary" href="/settings#agents">Done</a>
</div></article></main></body></html>"##, icon("check"), escape(link), INVITE_SECONDS / 60, TEMP_SECONDS / 60).unwrap();
    html
}

pub(in crate::native) fn key_page(theme: Theme, key: &str) -> String {
    let mut html = page("Agent key created", theme);
    write!(html, r##"<article class="access-sheet agent-result">
<div class="access-title"><h2>Agent key created</h2><span class="icon">{}</span></div>
<div class="access-body">
<p><strong>Copy the key now.</strong> You’ll only see it once.</p>
<p class="quiet">In your agent’s MCP settings, enter the server URL and use the key as the bearer token.</p>
<label for="agent-url">Server URL</label>
<textarea id="agent-url" rows="2" dir="ltr" readonly spellcheck="false" autocomplete="off">{}</textarea>
<label for="agent-key">Agent key</label>
<textarea id="agent-key" rows="4" dir="ltr" readonly spellcheck="false" autocomplete="off">{}</textarea>
<a class="primary" href="/settings#agents">Done</a>
</div></article></main></body></html>"##, icon("check"), escape(crate::native::auth::URL), escape(key)).unwrap();
    html
}
