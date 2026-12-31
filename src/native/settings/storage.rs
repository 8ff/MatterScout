//! Secrets stay with the private gateway state. Validate a complete document
//! before installing it. A failed save must not silently reset a destination.
use std::{
    fs::{File, OpenOptions, Permissions},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

use tempfile::NamedTempFile;
use zeroize::Zeroizing;

use super::{Check, Config, STALE, UNAVAILABLE, slack};

const FILE: &str = "settings.json";
const MAX_BYTES: u64 = 16 * 1024;
const WRITE_ERROR: &str = "Could not save notification settings. Check storage and permissions.";

fn directory(dir: &Path) -> Check<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(dir)
        .map_err(|_| UNAVAILABLE)?;
    let meta = file.metadata().map_err(|_| UNAVAILABLE)?;
    // SAFETY: geteuid takes no arguments. The store is owned by the controller's namespace UID.
    if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(UNAVAILABLE);
    }
    Ok(file)
}

pub(super) fn read(dir: &Path) -> Check<Config> {
    directory(dir)?;
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(FILE))
    {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Config::default()),
        other => other.map_err(|_| UNAVAILABLE)?,
    };
    let meta = file.metadata().map_err(|_| UNAVAILABLE)?;
    // SAFETY: geteuid takes no arguments.
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.len() > MAX_BYTES
        || meta.mode() & 0o077 != 0
    {
        return Err(UNAVAILABLE);
    }
    let mut bytes = Zeroizing::new(Vec::with_capacity(meta.len() as usize));
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| UNAVAILABLE)?;
    if bytes.len() > MAX_BYTES as usize {
        return Err(UNAVAILABLE);
    }
    let config: Config = serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)?;
    for d in [&config.slack, &config.script].into_iter().flatten() {
        if d.revision == 0
            || d.filters.is_empty()
            || d.filters
                .iter()
                .enumerate()
                .any(|(i, f)| d.filters[..i].contains(f))
        {
            return Err(UNAVAILABLE);
        }
    }
    if config
        .slack
        .as_ref()
        .is_some_and(|s| !slack::valid(&s.value))
        || config.script.as_ref().is_some_and(|s| {
            !Path::new(s.value.as_str()).is_absolute() || s.value.chars().any(char::is_control)
        })
    {
        return Err(UNAVAILABLE);
    }
    Ok(config)
}

pub(super) fn write(dir: &Path, old: &Config, next: Config) -> (Option<Config>, Check) {
    let install = || -> Check<File> {
        let lock = directory(dir)?;
        lock.lock().map_err(|_| WRITE_ERROR)?;
        if read(dir)? != *old {
            return Err(STALE);
        }
        let mut tmp = NamedTempFile::new_in(dir).map_err(|_| WRITE_ERROR)?;
        tmp.as_file()
            .set_permissions(Permissions::from_mode(0o600))
            .map_err(|_| WRITE_ERROR)?;
        serde_json::to_writer_pretty(&mut tmp, &next).map_err(|_| WRITE_ERROR)?;
        tmp.write_all(b"\n").map_err(|_| WRITE_ERROR)?;
        if tmp.as_file().metadata().map_err(|_| WRITE_ERROR)?.len() > MAX_BYTES {
            return Err(WRITE_ERROR);
        }
        tmp.as_file().sync_all().map_err(|_| WRITE_ERROR)?;
        tmp.persist(dir.join(FILE)).map_err(|_| WRITE_ERROR)?;
        Ok(lock)
    };
    match install() {
        Err(error) => (None,Err(error)),
        Ok(lock) => (Some(next),lock.sync_all().map_err(|_| "Settings were installed, but disk synchronization failed. Check storage before restarting.")),
    }
}
