//! Host publication policy for the live dashboard. Setup and demos have
//! separate listeners and never read gateway state.
use std::{
    fs::File,
    io::{ErrorKind, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use tempfile::NamedTempFile;

const FILE: &str = "dashboard-listen";
const INVALID: &str =
    "Invalid state/dashboard-listen. Use all or local and a valid port in an owner-only file.";
pub(crate) const DEFAULT_PORT: u16 = 5580;

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Mode {
    All,
    Local,
}

impl Mode {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Local => "local",
        }
    }

    pub(crate) fn address(self) -> &'static str {
        match self {
            Self::All => "0.0.0.0",
            Self::Local => "127.0.0.1",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Config {
    pub mode: Mode,
    pub port: u16,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: Mode::All,
            port: DEFAULT_PORT,
        }
    }
}

impl Config {
    pub(crate) fn new(mode: Mode, port: u16) -> Result<Self> {
        ensure!(
            port == 80 || (port >= 1024 && port != 8081),
            "Use port 80 or 1024–65535, excluding the router port 8081."
        );
        Ok(Self { mode, port })
    }

    pub(crate) fn suffix(self) -> String {
        if self.port == 80 {
            String::new()
        } else {
            format!(":{}", self.port)
        }
    }

    pub(crate) fn read(state: &Path) -> Result<Self> {
        let file = match File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(state.join(FILE))
        {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            other => other.context(INVALID)?,
        };
        let meta = file.metadata()?;
        ensure!(
            meta.is_file()
                && meta.nlink() == 1
                && meta.uid() == rustix::process::geteuid().as_raw()
                && meta.mode() & 0o077 == 0,
            INVALID
        );
        let mut value = Vec::new();
        file.take(13).read_to_end(&mut value)?;
        let text = std::str::from_utf8(&value).context(INVALID)?;
        let text = text.strip_suffix('\n').unwrap_or(text);
        let (mode, port) = text.split_once(' ').unwrap_or((text, "5580"));
        let mode = match mode {
            "all" => Mode::All,
            "local" => Mode::Local,
            _ => bail!(INVALID),
        };
        let number = port.parse::<u16>().context(INVALID)?;
        ensure!(number.to_string() == port, INVALID);
        Self::new(mode, number)
    }

    pub(crate) fn save(self, state: &Path) -> Result<()> {
        let dir = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(state)?;
        let meta = dir.metadata()?;
        ensure!(
            meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o077 == 0,
            INVALID
        );
        dir.try_lock().context("Gateway settings are busy")?;
        if Self::read(state)? != self {
            let mut tmp = NamedTempFile::new_in(state)?;
            writeln!(tmp, "{} {}", self.mode.name(), self.port)?;
            tmp.as_file().sync_all()?;
            tmp.persist(state.join(FILE))?;
            dir.sync_all()?;
        }
        Ok(())
    }
}

pub(crate) fn command(mode: Option<Mode>, port: Option<u16>) -> Result<()> {
    let state = Path::new("state");
    if let Some(mode) = mode {
        let config = Config::new(mode, port.unwrap_or(Config::read(state)?.port))?;
        if config.port == 80 && !crate::container::enabled() {
            check_native_port(config.port)?;
        }
        config.save(state)?;
        println!("Restart the gateway to apply the change.");
    }
    let config = Config::read(state)?;
    println!(
        "Dashboard on startup: {} ({}:{})",
        config.mode.name(),
        config.mode.address(),
        config.port
    );
    Ok(())
}

pub(crate) fn check_native_port(port: u16) -> Result<()> {
    let min = std::fs::read_to_string("/proc/sys/net/ipv4/ip_unprivileged_port_start")
        .ok()
        .and_then(|x| x.trim().parse().ok())
        .unwrap_or(1024);
    ensure!(
        port >= min,
        "Use the managed gateway for port 80 or choose an unprivileged port."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    #[test]
    fn absent_defaults_to_all_and_invalid_settings_never_open_a_port() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        assert_eq!(Config::read(dir)?, Config::default());
        for (mode, port) in [(Mode::Local, 5580), (Mode::All, 80), (Mode::All, 65535)] {
            let config = Config::new(mode, port)?;
            config.save(dir)?;
            assert_eq!(Config::read(dir)?, config);
        }
        let file = dir.join(FILE);
        for invalid in [
            "",
            "ALL",
            "all\n\n",
            "local\nall",
            "0.0.0.0",
            "local 0",
            "all 22",
            "all 081",
            "all 8081",
            "local 65536",
            "local 65535\nmore",
        ] {
            fs::write(&file, invalid)?;
            assert!(Config::read(dir).is_err());
        }
        fs::write(&file, "all")?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644))?;
        assert!(Config::read(dir).is_err());
        fs::remove_file(&file)?;
        symlink("missing", &file)?;
        assert!(Config::read(dir).is_err());
        Ok(())
    }
}
