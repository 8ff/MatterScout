//! A restart hint for motion shutoffs that were already counting down.
//! The caller holds the private store lock. A recovered entry still needs
//! fresh outlet and motion reports before starting a full new interval.
use std::{
    collections::HashSet,
    fs::{File, Permissions},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::rules::{Rule, Shutoff, Target};

const FILE: &str = "countdowns.json";
const LIMIT: usize = 64 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    started: SystemTime,
    group: Shutoff,
}

impl Entry {
    fn recent(&self, now: SystemTime) -> bool {
        let delay = self.group.delay();
        delay > 0
            && now
                .duration_since(self.started)
                .is_ok_and(|age| age <= Duration::from_secs(u64::from(delay) + 120))
    }
}

pub(super) struct Journal {
    dir: PathBuf,
    entries: Vec<Entry>,
}

/// Validate the journal without performing startup cleanup on the source.
pub(super) fn validate_backup(dir: &Path) -> Result<usize> {
    Ok(read_entries(dir)?.len())
}

fn read_entries(dir: &Path) -> Result<Vec<Entry>> {
    let path = dir.join(FILE);
    let meta = match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        result => result?,
    };
    ensure!(
        meta.is_file() && meta.mode() & 0o7777 == 0o600 && meta.nlink() == 1,
        "Expected a private countdown file with mode 0600"
    );
    ensure!(meta.len() <= LIMIT as u64, "Countdown file too large");
    let mut data = Vec::new();
    File::open(path)?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut data)?;
    ensure!(data.len() <= LIMIT, "Countdown file too large");
    let entries: Vec<Entry> =
        serde_json::from_slice(&data).context("Invalid motion countdown journal")?;
    let mut targets = HashSet::new();
    ensure!(
        entries.iter().all(|e| targets.insert(e.group.target)),
        "Duplicate countdown target"
    );
    Ok(entries)
}

impl Journal {
    pub(super) fn open(dir: &Path, saved: &[Rule]) -> Result<Self> {
        let mut journal = Self {
            dir: dir.to_owned(),
            entries: Vec::new(),
        };
        let mut entries = read_entries(dir)?;
        let now = SystemTime::now();
        let original = entries.len();
        entries.retain(|e| e.recent(now) && e.group == Shutoff::new(e.group.target, saved));
        if entries.len() == original {
            journal.entries = entries;
        } else {
            // A later rule edit must not resurrect a discarded countdown.
            journal.commit(entries)?;
        }
        Ok(journal)
    }

    pub(super) fn pending(&self) -> impl Iterator<Item = &Shutoff> {
        self.pending_at(SystemTime::now())
    }

    pub(super) fn pending_at(&self, now: SystemTime) -> impl Iterator<Item = &Shutoff> {
        self.entries
            .iter()
            .filter(move |entry| entry.recent(now))
            .map(|entry| &entry.group)
    }

    /// Call only for a new clear transition. Recovery must not extend the
    /// original age limit each time the gateway restarts.
    pub(super) fn remember(&mut self, group: &Shutoff) -> Result<()> {
        if group.delay() == 0 {
            return self.cancel(group.target);
        }
        let started = SystemTime::now();
        let mut next = self.entries.clone();
        next.retain(|e| e.group.target != group.target && e.recent(started));
        next.push(Entry {
            started,
            group: group.clone(),
        });
        self.commit(next)
    }

    pub(super) fn cancel(&mut self, target: Target) -> Result<()> {
        if self.entries.iter().any(|e| e.group.target == target) {
            let mut next = self.entries.clone();
            next.retain(|e| e.group.target != target);
            self.commit(next)?;
        }
        Ok(())
    }

    pub(super) fn clear(&mut self) -> Result<()> {
        if !self.entries.is_empty() {
            self.commit(Vec::new())?;
        }
        Ok(())
    }

    fn commit(&mut self, entries: Vec<Entry>) -> Result<()> {
        let data = serde_json::to_vec(&entries)?;
        ensure!(data.len() <= LIMIT, "Too many pending motion links");
        let mut tmp = NamedTempFile::new_in(&self.dir)?;
        tmp.as_file()
            .set_permissions(Permissions::from_mode(0o600))?;
        tmp.write_all(&data)?;
        tmp.as_file().sync_all()?;
        tmp.persist(self.dir.join(FILE)).map_err(|e| e.error)?;
        self.entries = entries;
        File::open(&self.dir)?.sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const PLUG: Target = Target {
        node: 4,
        endpoint: 1,
    };
    const OTHER: Target = Target {
        node: 8,
        endpoint: 1,
    };

    fn link(target: Target, delay: u32) -> Rule {
        Rule::Motion {
            revision: 0,
            sensor: Target {
                node: 5,
                endpoint: 2,
            },
            target,
            off_delay_secs: delay,
        }
    }

    #[test]
    fn recovery_and_cancellation_are_per_outlet() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let saved = [link(PLUG, 90), link(OTHER, 30)];
        let a = Shutoff::new(PLUG, &saved);
        let b = Shutoff::new(OTHER, &saved);
        let open = || Journal::open(dir.path(), &saved);
        let mut journal = open()?;
        assert_eq!(journal.pending().count(), 0);
        journal.remember(&a)?;
        journal.remember(&a)?;
        journal.remember(&b)?;
        assert_eq!(fs::metadata(dir.path().join(FILE))?.mode() & 0o7777, 0o600);
        let mut loaded = open()?;
        assert_eq!(loaded.pending().collect::<Vec<_>>(), [&a, &b]);
        loaded.cancel(PLUG)?;
        assert_eq!(open()?.pending().collect::<Vec<_>>(), [&b]);
        loaded.clear()?;
        assert_eq!(open()?.pending().count(), 0);
        Ok(())
    }

    #[test]
    fn losing_one_power_path_keeps_other_endpoints_and_other_plugs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let second = Target {
            endpoint: 2,
            ..PLUG
        };
        let saved = [link(PLUG, 90), link(second, 60), link(OTHER, 30)];
        let open = || Journal::open(dir.path(), &saved);
        let mut journal = open()?;
        for target in [PLUG, second, OTHER] {
            journal.remember(&Shutoff::new(target, &saved))?;
        }
        journal.cancel(PLUG)?;
        let restored = open()?;
        assert_eq!(
            restored.pending().map(|g| g.target).collect::<Vec<_>>(),
            [second, OTHER]
        );
        Ok(())
    }

    #[test]
    fn changed_expired_and_future_entries_never_resume() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let saved = [link(PLUG, 90), link(OTHER, 30)];
        let open = || Journal::open(dir.path(), &saved);
        let mut journal = open()?;
        let a = Shutoff::new(PLUG, &saved);
        let b = Shutoff::new(OTHER, &saved);
        journal.remember(&a)?;
        journal.remember(&b)?;
        let changed = Journal::open(dir.path(), &[link(PLUG, 60), saved[1]])?;
        assert_eq!(changed.pending().collect::<Vec<_>>(), [&b]);
        assert_eq!(open()?.pending().collect::<Vec<_>>(), [&b]);

        let now = SystemTime::now();
        let entry = Entry {
            started: now,
            group: a,
        };
        assert!(entry.recent(now + Duration::from_secs(210)));
        assert!(!entry.recent(now + Duration::from_secs(211)));
        journal.commit(vec![
            Entry {
                started: now - Duration::from_secs(211),
                ..entry
            },
            Entry {
                started: now + Duration::from_secs(600),
                group: b,
            },
        ])?;
        assert_eq!(journal.pending().count(), 0);
        assert_eq!(open()?.pending().count(), 0);
        assert!(open()?.entries.is_empty());
        Ok(())
    }

    #[test]
    fn damaged_or_unsafe_files_cannot_trigger_actions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let saved = [link(PLUG, 90)];
        let open = || Journal::open(dir.path(), &saved);
        let mut journal = open()?;
        journal.remember(&Shutoff::new(PLUG, &saved))?;
        let path = dir.path().join(FILE);
        assert!(
            journal
                .commit(vec![journal.entries[0].clone(); 1024])
                .is_err()
        );
        assert_eq!(open()?.pending().count(), 1);
        fs::set_permissions(&path, Permissions::from_mode(0o644))?;
        assert!(open().is_err());
        fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        fs::write(&path, b"[{")?;
        assert!(open().is_err());
        fs::write(&path, vec![b' '; LIMIT + 1])?;
        assert!(open().is_err());
        fs::remove_file(&path)?;
        std::os::unix::fs::symlink("missing", &path)?;
        assert!(open().is_err());
        Ok(())
    }
}
