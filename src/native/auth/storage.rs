//! One private atomic file shared by the CLI and dashboard. No cached grant
//! can survive revocation. The directory lock also serializes one-time codes.
use std::{
    fs::{File, OpenOptions, Permissions},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
};

use anyhow::{Context, Result, ensure};
use tempfile::NamedTempFile;
use zeroize::Zeroizing;

use super::{Data, Store, clock};

const FILE: &str = "access.json";
const LIMIT: u64 = 32 * 1024;

impl Store {
    fn directory(&self) -> Result<File> {
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&self.dir)
            .context("Open the private state directory from the gateway folder.")?;
        let meta = dir.metadata()?;
        // SAFETY: geteuid takes no arguments. The gateway also runs in a user namespace.
        ensure!(
            meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o777 == 0o700,
            "The gateway's state directory must be owned by this user with mode 0700."
        );
        Ok(dir)
    }

    fn read(&self) -> Result<Data> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.dir.join(FILE))
        {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Data::default()),
            other => other.context("Opening gateway access data")?,
        };
        let meta = file.metadata()?;
        // SAFETY: geteuid takes no arguments.
        ensure!(
            meta.is_file()
                && meta.nlink() == 1
                && meta.uid() == unsafe { libc::geteuid() }
                && meta.mode() & 0o777 == 0o600
                && meta.len() <= LIMIT,
            "Check gateway access file permissions (0600)."
        );
        let mut bytes = Zeroizing::new(Vec::new());
        file.take(LIMIT + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= LIMIT as usize, "Invalid access file");
        let data: Data = serde_json::from_slice(&bytes)
            .ok()
            .context("Invalid gateway access file")?;
        data.validate()?;
        Ok(data)
    }

    pub(super) fn load(&self) -> Result<Data> {
        self.directory()?;
        let mut data = self.read()?;
        data.prune(clock()?);
        Ok(data)
    }

    pub(super) fn edit<T>(&self, update: impl FnOnce(&mut Data, u64) -> Result<T>) -> Result<T> {
        let dir = self.directory()?;
        dir.lock().context("Locking gateway access data")?;
        let mut data = self.read()?;
        let before = Zeroizing::new(serde_json::to_vec(&data)?);
        let now = clock()?;
        data.prune(now);
        let result = update(&mut data, now)?;
        data.validate()?;
        let out = Zeroizing::new(serde_json::to_vec(&data)?);
        if out != before {
            ensure!(
                out.len() <= LIMIT as usize,
                "Access data exceeds the file limit"
            );
            let mut tmp = NamedTempFile::new_in(&self.dir)?;
            tmp.as_file()
                .set_permissions(Permissions::from_mode(0o600))?;
            tmp.write_all(&out)?;
            tmp.as_file().sync_all()?;
            tmp.persist(self.dir.join(FILE))
                .context("Saving gateway access data")?;
            dir.sync_all()
                .context("Access data changed. Verify it with auth status.")?;
        }
        Ok(result)
    }
}
