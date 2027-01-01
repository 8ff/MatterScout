use std::io::{self, IsTerminal, Read, Write};

use anyhow::{Result, ensure};
use clap::Subcommand;
use zeroize::Zeroizing;

use super::{Store, URL, random_secret};

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Print a single-use code for the browser, valid for 10 minutes.
    Login,
    /// Issue a one-time agent link for 30 minutes of access after claiming.
    Invite {
        /// Optional name to identify and revoke the invite.
        name: Option<String>,
        /// Print just the private link.
        #[arg(long)]
        raw: bool,
    },
    /// Generate a new agent key and show it once.
    Connect {
        /// A label so you can revoke this key individually.
        name: Option<String>,
        /// Output just the new key for a password manager or other local client.
        #[arg(long)]
        raw: bool,
    },
    /// Add an existing random key. Reads it privately or from standard input.
    SetKey { name: Option<String> },
    /// List agent access, invite IDs, the MCP URL and browser count.
    Status,
    /// Revoke a key or invite using its ID from auth status.
    Revoke { id: String },
    /// Sign out every browser and cancel pending codes, leaving agent keys alone.
    Logout,
}

impl Command {
    /// Commands shown to the owner run on the host, including for an
    /// installed gateway whose controller runs in a container.
    pub(in crate::native) fn prefix() -> &'static str {
        if crate::container::enabled() {
            "~/.local/bin/matterscout auth"
        } else if crate::standalone() {
            "~/.local/bin/matter-gw auth"
        } else {
            "./matter-ai"
        }
    }

    pub(crate) fn execute(self) -> Result<()> {
        let store = Store::new("state");
        let mut output = io::stdout().lock();
        match self {
            Self::Login => {
                let config = crate::listen::Config::read(std::path::Path::new("state"))?;
                let code = store.challenge()?;
                if config.mode == crate::listen::Mode::All {
                    writeln!(
                        output,
                        "On a trusted network, open http://<gateway-ip>{}/ using the gateway’s IPv4 address.",
                        config.suffix()
                    )?;
                }
                writeln!(
                    output,
                    "On the gateway, open http://127.0.0.1:5580/. Enter this one-time code"
                )?;
                writeln!(output, "\n    {}\n", code.as_str())?;
                writeln!(
                    output,
                    "Expires in 10 minutes. Your browser stays signed in for 30 days."
                )?;
            }
            Self::Invite { name, raw } => {
                let (id, link) = store
                    .edit(|data, now| data.issue_invite(now, name.as_deref().unwrap_or("")))?;
                if !raw {
                    writeln!(
                        output,
                        "Paste this private link and your request into a trusted local agent.\n"
                    )?;
                }
                writeln!(output, "{}", link.as_str())?;
                if !raw {
                    writeln!(
                        output,
                        "\nOne claim within {} minutes gives {} minutes to read devices and manage rules.",
                        super::INVITE_SECONDS / 60,
                        super::TEMP_SECONDS / 60
                    )?;
                    writeln!(
                        output,
                        "Revoke before or after use with {} revoke {id}",
                        Self::prefix()
                    )?;
                }
            }
            Self::Connect { name, raw } => {
                let key = random_secret("mgw_");
                let id = store.edit(|data, _| data.add(name.as_deref().unwrap_or(""), &key))?;
                if raw {
                    writeln!(output, "{}", key.as_str())?;
                } else {
                    writeln!(
                        output,
                        "MCP server URL    {URL}\nBearer token      {}\n",
                        key.as_str()
                    )?;
                    writeln!(output, "Copy this token now. Only its verifier is saved.")?;
                    writeln!(
                        output,
                        "Key ID  {id}    Revoke with {} revoke {id}",
                        Self::prefix()
                    )?;
                }
            }
            Self::SetKey { name } => {
                let key = if io::stdin().is_terminal() {
                    Zeroizing::new(rpassword::prompt_password(
                        "Random API key (32–128 characters): ",
                    )?)
                } else {
                    let mut buf = Zeroizing::new(String::new());
                    ensure!(
                        io::stdin().take(131).read_to_string(&mut buf)? <= 130,
                        "API key too long."
                    );
                    buf
                };
                let id = store.edit(|data, _| {
                    data.add(
                        name.as_deref().unwrap_or(""),
                        key.trim_end_matches(['\r', '\n']),
                    )
                })?;
                writeln!(
                    output,
                    "Agent {id} enabled at {URL}. Use your key as the bearer token."
                )?;
            }
            Self::Status => {
                let data = store.load()?;
                writeln!(
                    output,
                    "Dashboard   http://127.0.0.1:5580/   ({} signed-in browsers)",
                    data.sessions.len()
                )?;
                let pending = data.agents.iter().filter(|a| a.grant.pending()).count();
                writeln!(
                    output,
                    "MCP server  {URL}   ({} active keys, {pending} unclaimed invites)",
                    data.agents.len() - pending
                )?;
                for agent in data.agents {
                    writeln!(
                        output,
                        "  {}   {}   {}",
                        agent.id,
                        agent.grant.description(),
                        agent.name
                    )?;
                }
            }
            Self::Revoke { id } => {
                store.edit(|data, _| data.revoke(&id))?;
                writeln!(output, "Revoked agent {id}.")?;
            }
            Self::Logout => {
                store.edit(|data, _| {
                    data.sessions.clear();
                    data.code = None;
                    Ok(())
                })?;
                writeln!(output, "All browsers signed out and pending codes cleared.")?;
            }
        }
        Ok(())
    }
}
