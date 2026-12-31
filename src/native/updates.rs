//! Owner opt-in and the last scheduled update attempt. Persist the attempt
//! before submitting work so a restart or rollback cannot cause a tight loop.
use std::{
    fmt::Write as _,
    fs::{File, Permissions},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

const FILE: &str = "updates.json";
const LIMIT: u64 = 1024;
const DAY: u64 = 24 * 3600;
const RETRY: u64 = 3600;
const INVALID: &str = "Invalid automatic update settings";
pub(super) const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    pub enabled: bool,
    pub revision: u64,
    checked: u64,
    result: Outcome,
}

#[derive(Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    #[default]
    Waiting,
    Current,
    Unavailable,
    Requested(String),
    Failed,
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) fn version(text: &str) -> Option<[u32; 3]> {
    let mut fields = text.split('.');
    let mut parts = [0; 3];
    for part in &mut parts {
        let s = fields.next()?;
        if s.len() > 9
            || (s.len() > 1 && s.starts_with('0'))
            || !s.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        *part = s.parse().ok()?;
    }
    fields.next().is_none().then_some(parts)
}

fn private_dir(path: &Path) -> Result<File> {
    let dir = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    let meta = dir.metadata()?;
    ensure!(
        meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o077 == 0,
        INVALID
    );
    Ok(dir)
}

// A separate lock avoids holding the state writer lock during pairing or a
// large export. The host takes it exclusively only at the point of restart.
pub(super) fn activity(state: &Path) -> Result<File> {
    let dir = private_dir(&state.join("otbr"))?;
    dir.try_lock_shared()?;
    Ok(dir)
}

pub(super) fn read(dir: &Path) -> Result<Policy> {
    private_dir(dir)?;
    let file = match File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(FILE))
    {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Policy::default()),
        other => other?,
    };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.nlink() == 1
            && meta.len() <= LIMIT
            && meta.uid() == rustix::process::geteuid().as_raw()
            && meta.mode() & 0o077 == 0,
        INVALID
    );
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LIMIT as usize, INVALID);
    let value: Policy = serde_json::from_slice(&bytes)?;
    ensure!(
        value.revision != 0
            && (value.checked == 0) == (value.result == Outcome::Waiting)
            && (value.enabled || value.checked == 0),
        INVALID
    );
    if let Outcome::Requested(target) = &value.result {
        ensure!(version(target).is_some(), INVALID);
    }
    Ok(value)
}

impl Policy {
    pub fn due(&self, at: u64) -> bool {
        let delay = if self.result == Outcome::Unavailable {
            RETRY
        } else {
            DAY
        };
        // A board with no RTC can correct its clock after the service starts.
        self.enabled
            && at != 0
            && (self.checked == 0
                || self.checked > at.saturating_add(300)
                || at.saturating_sub(self.checked) >= delay)
    }

    pub fn status(&self, at: u64) -> String {
        match &self.result {
            Outcome::Waiting => "The first check will run once the gateway is idle.".into(),
            Outcome::Current => "No newer stable release was available at the last check.".into(),
            Outcome::Unavailable => "Couldn’t check for updates. Retrying in an hour.".into(),
            Outcome::Requested(v) if v == CURRENT => format!("Updated to v{v}."),
            Outcome::Requested(v) if version(v) < version(CURRENT) =>
                "The installed version is newer than the last requested update.".into(),
            Outcome::Requested(v) if at.saturating_sub(self.checked) < 1800 =>
                format!("Installation of v{v} requested. Reopen Settings after the restart."),
            Outcome::Requested(_) | Outcome::Failed =>
                "The update didn’t complete. Check the maintenance log. MatterScout will try again tomorrow.".into(),
        }
    }

    fn save(&self, dir: &Path, previous: &Self) -> Result<String> {
        let lock = private_dir(dir)?;
        lock.lock()?;
        ensure!(read(dir)? == *previous, "Automatic update settings changed");
        let bytes = serde_json::to_vec(self)?;
        ensure!(bytes.len() <= LIMIT as usize, INVALID);
        let mut tmp = NamedTempFile::new_in(dir)?;
        tmp.as_file()
            .set_permissions(Permissions::from_mode(0o600))?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(dir.join(FILE))?;
        lock.sync_all()?;
        let mut hash = String::with_capacity(64);
        for byte in Sha256::digest(&bytes) {
            write!(hash, "{byte:02x}")?;
        }
        Ok(hash)
    }

    pub fn record(&self, dir: &Path, at: u64, result: Outcome) -> Result<(Self, String)> {
        ensure!(
            self.enabled && at > 0 && result != Outcome::Waiting,
            INVALID
        );
        let next = Self {
            checked: at,
            result,
            ..*self
        };
        let digest = next.save(dir, self)?;
        Ok((next, digest))
    }
}

pub(super) fn change(dir: &Path, revision: u64, enabled: bool) -> Result<()> {
    let _activity = activity(dir)?;
    let old = read(dir)?;
    ensure!(
        old.revision == revision && old.enabled != enabled,
        "Update preference changed"
    );
    let next = Policy {
        enabled,
        revision: old
            .revision
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!(INVALID))?,
        ..Policy::default()
    };
    next.save(dir, &old)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    fn gateway() -> Result<tempfile::TempDir> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::create_dir(root.join("otbr"))?;
        for dir in [root.to_owned(), root.join("otbr")] {
            fs::set_permissions(dir, Permissions::from_mode(0o700))?;
        }
        Ok(tmp)
    }

    #[test]
    fn stable_only_and_no_version_downgrade() {
        assert_eq!(version("0.10.13"), Some([0, 10, 13]));
        assert!(version("0.10.0") > version("0.9.9"));
        for invalid in [
            "01.0.0",
            "v0.1.2",
            "0.1.2-rc",
            "1.1",
            "1.0.",
            "1.2.3\n",
            "1.0.0.1",
            "9999999999.0.0",
            "1.-3.2",
        ] {
            assert_eq!(version(invalid), None);
        }
    }

    #[test]
    fn explicit_opt_in_survives_restart_and_stale_writes_fail() -> Result<()> {
        let tmp = gateway()?;
        let dir = tmp.path();
        assert!(!read(dir)?.due(123));
        assert!(!dir.join(FILE).exists());
        change(dir, 0, true)?;
        let pending = read(dir)?;
        assert!(pending.enabled && pending.due(123));
        assert_eq!(dir.join(FILE).metadata()?.mode() & 0o777, 0o600);
        assert!(change(dir, 0, false).is_err());
        let (checked, _) = pending.record(dir, 123, Outcome::Current)?;
        assert_eq!(checked, read(dir)?);
        assert!(!checked.due(123 + DAY - 1));
        assert!(checked.due(123 + DAY));
        change(dir, 1, false)?;
        assert!(checked.record(dir, 124, Outcome::Failed).is_err());
        assert!(!read(dir)?.due(123 + DAY * 10));
        change(dir, 2, true)?;
        assert!(pending.record(dir, 124, Outcome::Failed).is_err());
        assert!(read(dir)?.due(125));
        Ok(())
    }

    #[test]
    fn a_failed_check_retries_in_an_hour_and_a_rollback_waits_a_day() -> Result<()> {
        let tmp = gateway()?;
        let dir = tmp.path();
        change(dir, 0, true)?;
        let now = DAY * 5;
        let (offline, _) = read(dir)?.record(dir, now, Outcome::Unavailable)?;
        assert!(!offline.due(now + RETRY - 1));
        assert!(offline.due(now + RETRY));
        assert!(!offline.due(now - 1));
        assert!(offline.due(now - DAY));
        let (attempt, hash) = offline.record(dir, now, Outcome::Requested("999.1.0".into()))?;
        assert_eq!(hash.len(), 64);
        assert!(attempt.status(now).contains("requested"));
        assert!(attempt.status(now + 1800).contains("didn’t complete"));
        assert!(!attempt.due(now + RETRY));
        assert!(read(dir)?.due(now + DAY));
        let (done, _) = attempt.record(dir, now, Outcome::Requested(CURRENT.into()))?;
        assert!(done.status(now).contains("Updated"));
        let (restored, _) = done.record(dir, now, Outcome::Requested("0.0.1".into()))?;
        assert!(restored.status(now).contains("newer"));
        Ok(())
    }

    #[test]
    fn invalid_or_non_private_files_cannot_enable_updates() -> Result<()> {
        let tmp = gateway()?;
        let dir = tmp.path();
        let file = dir.join(FILE);
        let other = dir.join("unrelated");
        fs::write(&other, b"unchanged")?;
        symlink(&other, &file)?;
        assert!(read(dir).is_err());
        assert!(change(dir, 0, true).is_err());
        assert_eq!(fs::read(other)?, b"unchanged");
        fs::remove_file(&file)?;
        change(dir, 0, true)?;
        fs::set_permissions(&file, Permissions::from_mode(0o644))?;
        assert!(read(dir).is_err());
        fs::set_permissions(&file, Permissions::from_mode(0o600))?;
        for invalid in [
            r#"{"enabled":true}"#,
            r#"{"enabled":true,"checked":0,"revision":0,"result":"waiting"}"#,
            r#"{"enabled":true,"checked":1,"revision":1,"result":{"requested":"broken"}}"#,
            r#"{"enabled":true,"checked":0,"revision":1,"result":"waiting","extra":true}"#,
        ] {
            fs::write(&file, invalid)?;
            assert!(read(dir).is_err());
        }
        fs::write(&file, [b' '; 1025])?;
        assert!(read(dir).is_err());
        Ok(())
    }

    #[test]
    fn restart_excludes_pairing_export_and_preference_changes() -> Result<()> {
        let tmp = gateway()?;
        let dir = tmp.path();
        let installer = File::open(dir.join("otbr"))?;
        let pending = activity(dir)?;
        assert!(installer.try_lock().is_err());
        change(dir, 0, true)?;
        drop(pending);
        installer.try_lock()?;
        assert!(activity(dir).is_err());
        assert!(change(dir, 1, false).is_err());
        drop(installer);
        change(dir, 1, false)?;
        Ok(())
    }
}
