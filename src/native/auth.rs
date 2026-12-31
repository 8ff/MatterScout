//! Owner-managed access to the loopback dashboard and HTTP MCP endpoint.
//! Device control, the same-user Unix socket and local stdio work independently.
//! Only digests are persisted. Codes, cookies and agent keys are distinct.
mod cli;
mod invites;
pub(super) use invites::{GUIDE_URL, Grant, INVITE_SECONDS, TEMP_SECONDS, invite_hash};
mod storage;
#[cfg(test)]
mod tests;

use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
pub(crate) use cli::Command;
use rand::RngExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

pub(super) const URL: &str = "http://127.0.0.1:5580/mcp";
pub(super) const SESSION_SECONDS: u64 = 30 * 24 * 60 * 60;
const CODE_SECONDS: u64 = 10 * 60;
const TRIES: u8 = 8;
pub(super) const LIMIT: usize = 16;
const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const MAX_NAME: usize = 48;

pub(super) type Digest = [u8; 32];

fn digest(domain: &[u8], value: &str) -> Digest {
    Sha256::new()
        .chain_update(domain)
        .chain_update(value.as_bytes())
        .finalize()
        .into()
}

fn random_secret(prefix: &str) -> Zeroizing<String> {
    use std::fmt::Write;
    let mut value = Zeroizing::new(String::with_capacity(prefix.len() + 64));
    value.push_str(prefix);
    for byte in rand::random::<[u8; 32]>() {
        write!(value, "{byte:02x}").unwrap();
    }
    value
}

fn code_hash(value: &str) -> Digest {
    let compact = Zeroizing::new(
        value
            .chars()
            .filter(|c| *c != '-' && !c.is_ascii_whitespace())
            .map(|c| c.to_ascii_uppercase())
            .collect::<String>(),
    );
    digest(b"sign-in/", &compact)
}

pub(super) fn cookie_hash(value: &str) -> Digest {
    digest(b"browser/", value)
}

pub(super) fn bearer_hash(value: &str) -> Option<Digest> {
    // Accept a conventional Base64-encoded random key, including its padding.
    // The key stays byte-for-byte identical to the one supplied by the owner.
    let token = value.trim_end_matches('=');
    ((32..=128).contains(&value.len())
        && value.len() - token.len() <= 2
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b)))
    .then(|| digest(b"agent/", value))
}

fn clock() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Challenge {
    hash: Digest,
    issued: u64,
    remaining: u8,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Session {
    hash: Digest,
    issued: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Agent {
    // An omitted grant is the original on-disk format for long-lived keys.
    #[serde(default, skip_serializing_if = "Grant::permanent")]
    grant: Grant,
    id: String,
    name: String,
    hash: Digest,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Data {
    schema: u8,
    revision: u64,
    code: Option<Challenge>,
    sessions: Vec<Session>,
    agents: Vec<Agent>,
}

impl Default for Data {
    fn default() -> Self {
        Self {
            schema: 1,
            revision: 0,
            code: None,
            sessions: vec![],
            agents: vec![],
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct View {
    pub revision: u64,
    pub agents: Vec<AgentView>,
    pub browsers: usize,
}

#[derive(Clone)]
pub(super) struct AgentView {
    pub grant: Grant,
    pub id: String,
    pub name: String,
}

fn printable(name: &str) -> bool {
    name.chars().count() <= MAX_NAME && !name.chars().any(char::is_control)
}

fn fresh(issued: u64, now: u64, limit: u64) -> bool {
    now.checked_sub(issued).is_some_and(|age| age < limit)
}

impl Data {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.schema == 1
                && self.agents.len() <= LIMIT
                && self.sessions.len() <= LIMIT
                && self
                    .code
                    .as_ref()
                    .is_none_or(|c| (1..=TRIES).contains(&c.remaining))
                && self.agents.iter().enumerate().all(|(i, a)| {
                    a.id.len() == 8
                        && a.id.bytes().all(|b| b.is_ascii_hexdigit())
                        && !a.name.is_empty()
                        && printable(&a.name)
                        && !self.agents[..i]
                            .iter()
                            .any(|b| b.id == a.id || b.hash == a.hash)
                }),
            "Invalid gateway access data"
        );
        Ok(())
    }

    fn view(&self) -> View {
        View {
            revision: self.revision,
            browsers: self.sessions.len(),
            agents: self
                .agents
                .iter()
                .map(|a| AgentView {
                    grant: a.grant,
                    id: a.id.clone(),
                    name: a.name.clone(),
                })
                .collect(),
        }
    }

    fn prune(&mut self, now: u64) {
        self.agents.retain(|a| a.grant.valid(now));
        self.sessions
            .retain(|s| fresh(s.issued, now, SESSION_SECONDS));
        if self
            .code
            .as_ref()
            .is_some_and(|c| !fresh(c.issued, now, CODE_SECONDS))
        {
            self.code = None;
        }
    }

    fn browser(&self, hash: &Digest) -> bool {
        self.sessions.iter().any(|s| bool::from(s.hash.ct_eq(hash)))
    }

    fn check_creation(&self, session: &Digest, revision: u64) -> Result<()> {
        ensure!(
            self.browser(session) && self.revision == revision,
            "Reload Settings before creating agent access."
        );
        Ok(())
    }

    fn add(&mut self, name: &str, key: &str) -> Result<String> {
        ensure!(
            !invites::reserved(key),
            "Use a new key for permanent access."
        );
        let hash = bearer_hash(key).context(
            "Use a random key of 32 to 128 characters. Base64 and URL-safe keys are accepted.",
        )?;
        self.insert(name, hash, Grant::Permanent)
    }

    fn insert(&mut self, name: &str, hash: Digest, grant: Grant) -> Result<String> {
        ensure!(
            self.agents.len() < LIMIT,
            "Revoke an old key or invite before adding another."
        );
        ensure!(printable(name), "Use an agent name of up to 48 characters.");
        ensure!(
            !self.agents.iter().any(|a| bool::from(a.hash.ct_eq(&hash))),
            "That key is already in use."
        );
        let id = loop {
            let id = format!("{:08x}", rand::random::<u32>());
            if self.agents.iter().all(|a| a.id != id) {
                break id;
            }
        };
        let name = if name.trim().is_empty() {
            format!("Agent {id}")
        } else {
            name.trim().to_owned()
        };
        self.agents.push(Agent {
            grant,
            id: id.clone(),
            name,
            hash,
        });
        self.revision = rand::random();
        Ok(id)
    }

    fn revoke(&mut self, id: &str) -> Result<()> {
        let i = self
            .agents
            .iter()
            .position(|a| a.id == id)
            .context("No such key or invite. Check auth status.")?;
        self.agents.remove(i);
        self.revision = rand::random();
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct Store {
    dir: PathBuf,
}

/// Verify saved access records without creating grants or extending expiry.
pub(super) fn validate_backup(dir: &Path) -> Result<(usize, usize)> {
    let data = Store::new(dir).load()?;
    Ok((data.sessions.len(), data.agents.len()))
}

impl Store {
    pub(super) fn root(&self) -> &Path {
        &self.dir
    }

    pub fn new(dir: impl AsRef<Path>) -> Self {
        Self {
            dir: dir.as_ref().to_owned(),
        }
    }

    pub(super) fn challenge(&self) -> Result<Zeroizing<String>> {
        self.issue_code(None)
    }

    pub(super) fn issue_code(&self, owner: Option<&Digest>) -> Result<Zeroizing<String>> {
        let mut code = Zeroizing::new(String::with_capacity(14));
        let mut rng = rand::rng();
        for i in 0..12 {
            if i == 4 || i == 8 {
                code.push('-');
            }
            code.push(ALPHABET[rng.random_range(0..32)] as char);
        }
        self.edit(|data, now| {
            if let Some(owner) = owner {
                ensure!(data.browser(owner), "Please sign in again.");
            }
            data.code = Some(Challenge {
                hash: code_hash(&code),
                issued: now,
                remaining: TRIES,
            });
            Ok(())
        })?;
        Ok(code)
    }

    pub fn login(&self, code: &str) -> Result<Option<Zeroizing<String>>> {
        let submitted = code_hash(code);
        self.edit(|data, now| {
            let Some(c) = &mut data.code else {
                return Ok(None);
            };
            if !bool::from(c.hash.ct_eq(&submitted)) {
                c.remaining -= 1;
                if c.remaining == 0 {
                    data.code = None;
                }
                return Ok(None);
            }
            data.code = None;
            let value = random_secret("");
            if data.sessions.len() == LIMIT {
                data.sessions.remove(0);
            }
            data.sessions.push(Session {
                hash: cookie_hash(&value),
                issued: now,
            });
            Ok(Some(value))
        })
    }

    pub fn session(&self, hash: &Digest) -> Result<Option<View>> {
        let data = self.load()?;
        Ok(data.browser(hash).then(|| data.view()))
    }

    pub fn authorized(&self, hash: &Digest) -> Result<bool> {
        Ok(self
            .load()?
            .agents
            .iter()
            .any(|a| !a.grant.pending() && bool::from(a.hash.ct_eq(hash))))
    }

    pub fn logout(&self, hash: &Digest) -> Result<()> {
        self.edit(|data, _| {
            data.sessions.retain(|s| !bool::from(s.hash.ct_eq(hash)));
            Ok(())
        })
    }

    pub(super) fn logout_all(&self, session: &Digest) -> Result<()> {
        self.edit(|data, _| {
            ensure!(data.browser(session), "Please sign in again.");
            data.sessions.clear();
            data.code = None;
            Ok(())
        })
    }

    pub(super) fn add_key(
        &self,
        session: &Digest,
        revision: u64,
        name: &str,
        key: &str,
    ) -> Result<()> {
        self.edit(|data, _| {
            data.check_creation(session, revision)?;
            data.add(name, key).map(drop)
        })
    }

    pub fn create(&self, session: &Digest, revision: u64, name: &str) -> Result<Zeroizing<String>> {
        self.edit(|data, _| {
            data.check_creation(session, revision)?;
            let key = random_secret("mgw_");
            data.add(name, &key)?;
            Ok(key)
        })
    }

    pub fn revoke(&self, session: &Digest, id: &str) -> Result<()> {
        self.edit(|data, _| {
            ensure!(data.browser(session), "Sign in to revoke this key.");
            data.revoke(id)
        })
    }
}
