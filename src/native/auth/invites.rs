//! One link exchanges for one short-lived credential. A claim replaces the
//! verifier under the same lock as revocation, keeping the public ID intact.
use super::*;

pub(in crate::native) const GUIDE_URL: &str = "http://127.0.0.1:5580/agent";
pub(in crate::native) const INVITE_SECONDS: u64 = 10 * 60;
pub(in crate::native) const TEMP_SECONDS: u64 = 30 * 60;
const INVITE_PREFIX: &str = "mgwi_";
const TEMP_PREFIX: &str = "mgwt_";

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::native) enum Grant {
    #[default]
    Permanent,
    Invite {
        issued: u64,
    },
    Temporary {
        issued: u64,
    },
}

impl Grant {
    pub(super) fn permanent(&self) -> bool {
        matches!(self, Self::Permanent)
    }

    pub fn pending(&self) -> bool {
        matches!(self, Self::Invite { .. })
    }

    fn lifetime(self) -> Option<(u64, u64)> {
        match self {
            Self::Permanent => None,
            Self::Invite { issued } => Some((issued, INVITE_SECONDS)),
            Self::Temporary { issued } => Some((issued, TEMP_SECONDS)),
        }
    }

    pub(super) fn valid(self, now: u64) -> bool {
        self.lifetime()
            .is_none_or(|(issued, limit)| fresh(issued, now, limit))
    }

    pub fn description(self) -> String {
        let Some((issued, limit)) = self.lifetime() else {
            return "Permanent key".into();
        };
        let Ok(now) = clock() else {
            return "Check gateway time".into();
        };
        if !self.valid(now) {
            return "Expired".into();
        }
        let minutes = (limit - (now - issued)).div_ceil(60);
        if self.pending() {
            format!("Unclaimed invite · {minutes} min to claim")
        } else {
            format!("Temporary access · {minutes} min left")
        }
    }
}

pub(super) fn reserved(value: &str) -> bool {
    [INVITE_PREFIX, TEMP_PREFIX].iter().any(|prefix| {
        value
            .strip_prefix(prefix)
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    })
}

pub(in crate::native) fn invite_hash(value: &str) -> Option<Digest> {
    (value.starts_with(INVITE_PREFIX) && reserved(value)).then(|| digest(b"invite/", value))
}

impl Data {
    pub(super) fn issue_invite(
        &mut self,
        now: u64,
        name: &str,
    ) -> Result<(String, Zeroizing<String>)> {
        let secret = random_secret(INVITE_PREFIX);
        let hash = invite_hash(&secret).context("Could not issue the invite")?;
        let id = self.insert(name, hash, Grant::Invite { issued: now })?;
        let url = Zeroizing::new(format!("{GUIDE_URL}#{}", secret.as_str()));
        Ok((id, url))
    }
}

impl Store {
    pub fn invite(&self, session: &Digest, revision: u64, name: &str) -> Result<Zeroizing<String>> {
        self.edit(|data, now| {
            data.check_creation(session, revision)?;
            Ok(data.issue_invite(now, name)?.1)
        })
    }

    pub fn claim(&self, hash: &Digest) -> Result<Option<Zeroizing<String>>> {
        self.edit(|data, now| {
            // edit() has already pruned elapsed grants, even across restarts.
            let Some(agent) = data
                .agents
                .iter_mut()
                .find(|a| a.grant.pending() && bool::from(a.hash.ct_eq(hash)))
            else {
                return Ok(None);
            };
            let token = random_secret(TEMP_PREFIX);
            agent.hash = bearer_hash(&token).context("Could not create temporary access")?;
            agent.grant = Grant::Temporary { issued: now };
            data.revision = rand::random();
            Ok(Some(token))
        })
    }
}
