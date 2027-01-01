//! Full gateway transfer. Backups include private keys, access records,
//! timers, notification secrets and owner-installed handlers. A restore
//! stages and verifies these files before publishing a new directory. It
//! never executes a handler. A live export also checks the attached network.
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions, Permissions},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

use age::secrecy::SecretString;
use anyhow::{Context, Result, ensure};
use rs_matter::crypto::{CanonPkcSecretKey, default_crypto};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use tempfile::NamedTempFile;
use zeroize::Zeroizing;

use super::{auth, countdown, identity::Identity, labels, settings, store};
use crate::{rules, stack};

mod archive;
pub(crate) mod radio;
mod thread;
use archive::{pack, unpack};

const MAX_ENTRIES: usize = 1024;
const MAX_PLAIN: usize = 8 * 1024 * 1024;
pub(super) const MAX_UPLOAD: usize = 12 * 1024 * 1024;
// Bound the scrypt memory cost on both sides, including on small ARM boards.
const WORK_FACTOR: u8 = 17;
const CHANGED: &str =
    "The gateway changed during the backup. Wait until pairing and edits finish, then retry.";
const INVALID: &str = "The backup is incomplete or unsupported.";
const EXISTS: &str = "This directory already has gateway state. Restore into a fresh installation.";
const PRIVATE: &str = "Use an owner-only gateway directory with private, regular data files.";

#[derive(PartialEq, Eq)]
struct Item {
    name: String,
    directory: bool,
    executable: bool,
    modified: Duration,
    data: Zeroizing<Vec<u8>>,
}

// Only the private scripts tree is allowed to contain executable files.
// Reject noncanonical paths before joining anything to the staging directory.
fn accepted(name: &str) -> bool {
    if let Some(path) = name.strip_prefix("scripts/") {
        return path.len() <= 3072
            && path.split('/').count() <= 64
            && path.split('/').all(|part| {
                part.len() <= 255
                    && !matches!(part, "" | "." | "..")
                    && !part.chars().any(|c| c.is_control() || c == '\\')
            });
    }
    if matches!(
        name,
        "native/identity.bin"
            | "native/labels.json"
            | "native/countdowns.json"
            | "rules.json"
            | "settings.json"
            | "updates.json"
            | "dashboard-listen"
            | "access.json"
    ) {
        return true;
    }
    if let Some(id) = name
        .strip_prefix("native/node-")
        .and_then(|s| s.strip_suffix(".json"))
    {
        return id
            .parse::<u64>()
            .is_ok_and(|n| n > 0 && id == n.to_string());
    }
    name.strip_prefix("otbr/thread/").is_some_and(|file| {
        file.len() <= 80
            && file.len() > 5
            && !file.starts_with('.')
            && file.ends_with(".data")
            && !file.ends_with("-tmp.data")
            && file
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    })
}

fn absent(path: &Path) -> bool {
    matches!(path.symlink_metadata(), Err(e) if e.kind()==ErrorKind::NotFound)
}

fn open_regular(path: &Path, private: bool) -> Result<File> {
    let f = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = f.metadata()?;
    ensure!(
        meta.is_file()
            && (!private
                || (meta.mode() & 0o077 == 0
                    && meta.nlink() == 1
                    && meta.uid() == rustix::process::geteuid().as_raw())),
        PRIVATE
    );
    Ok(f)
}

fn inventory(state: &Path, dir: &str, paths: &mut BTreeSet<String>) -> Result<()> {
    let path = state.join(dir);
    let m = path.symlink_metadata()?;
    ensure!(
        m.is_dir() && m.uid() == rustix::process::geteuid().as_raw() && m.mode() & 0o022 == 0,
        PRIVATE
    );
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let leaf = entry.file_name();
        let leaf = leaf.to_str().context(INVALID)?;
        let name = if dir.is_empty() {
            leaf.to_owned()
        } else {
            format!("{dir}/{leaf}")
        };
        if name == radio::MARKER {
            // This one-boot receipt is generated locally, never archived.
            radio::pending(state)?.context(INVALID)?;
            continue;
        }
        if matches!(
            name.as_str(),
            "actions.lock" | "native/.labels.lock" | "native/controller.sock"
        ) || (dir == "otbr/thread" && leaf.ends_with("-tmp.data"))
        {
            continue;
        }
        if matches!(name.as_str(), "native" | "otbr" | "otbr/thread" | "scripts") {
            inventory(state, &name, paths)?;
        } else {
            ensure!(
                accepted(&name),
                "Unknown gateway file. Review the state directory before exporting. Nothing was omitted."
            );
            paths.insert(name.clone());
            ensure!(paths.len() <= MAX_ENTRIES, "Too many backup files.");
            if entry.file_type()?.is_dir() {
                ensure!(name.starts_with("scripts/"), INVALID);
                inventory(state, &name, paths)?;
            }
        }
    }
    Ok(())
}

fn collect(state: &Path) -> Result<Vec<Item>> {
    ensure!(
        absent(&state.join(".starting")) && absent(&state.join(".awaiting-setup")),
        "Wait for a complete first start before exporting."
    );
    stack::check_saved_state(state)?;
    let mut paths = BTreeSet::new();
    inventory(state, "", &mut paths)?;
    let mut remaining = MAX_PLAIN - 2048;
    let mut items = Vec::with_capacity(paths.len());
    for name in paths {
        let path = state.join(&name);
        let script = name.starts_with("scripts/");
        let stat = path.symlink_metadata()?;
        if script && stat.is_dir() {
            remaining = remaining.checked_sub(512).context(INVALID)?;
            items.push(Item {
                name,
                modified: Duration::ZERO,
                directory: true,
                executable: false,
                data: Zeroizing::new(Vec::new()),
            });
            continue;
        }
        ensure!(stat.is_file(), PRIVATE);
        let file = open_regular(&path, !script)?;
        let meta = file.metadata()?;
        ensure!(
            meta.nlink() == 1
                && meta.mode() & 0o6022 == 0
                && meta.uid() == rustix::process::geteuid().as_raw(),
            PRIVATE
        );
        let executable = script && meta.mode() & 0o100 != 0;
        let modified = meta.modified()?.duration_since(UNIX_EPOCH)?;
        let size = usize::try_from(meta.len())?;
        ensure!(
            size <= remaining,
            "This gateway exceeds the backup size limit."
        );
        let mut data = Zeroizing::new(Vec::with_capacity(size + 1));
        file.take(size as u64 + 1).read_to_end(&mut data)?;
        ensure!(data.len() == size, CHANGED);
        remaining = remaining
            .checked_sub(512 + data.len().next_multiple_of(512))
            .context("This gateway exceeds the backup size limit.")?;
        items.push(Item {
            name,
            directory: false,
            executable,
            modified,
            data,
        });
    }
    Ok(items)
}

fn validate(state: &Path, destination: Option<&Path>) -> Result<String> {
    stack::check_saved_state(state)?;
    let dir = state.join("native");
    let no_dac = CanonPkcSecretKey::new();
    let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), no_dac.reference());
    Identity::load(&dir, &crypto)?;
    let inventory = store::Store::inventory(&dir)?;
    let records = rules::records(state)?;
    store::validate_bindings_at(
        &dir,
        &records
            .iter()
            .filter(|r| r.enabled)
            .map(|r| r.rule)
            .collect::<Vec<_>>(),
    )?;
    let labels = labels::load(&dir)?;
    ensure!(
        labels
            .keys()
            .all(|id| inventory.iter().any(|n| n.id == *id)),
        INVALID
    );
    let active = inventory.iter().filter(|n| n.active()).count();
    let (sessions, agents) = auth::validate_backup(state)?;
    let timers = countdown::validate_backup(&dir)?;
    let channels = settings::backup_config(state, destination)?;
    let config = crate::listen::Config::read(state)?;
    let access = match config.mode {
        crate::listen::Mode::All => "All IPv4 interfaces",
        crate::listen::Mode::Local => "Local only",
    };
    let updates = if super::updates::read(state)?.enabled {
        " Automatic updates are on."
    } else {
        ""
    };
    let count = |n: usize, label: &str| format!("{n} {label}{}", if n == 1 { "" } else { "s" });
    Ok(format!(
        "{active} paired, {} pending, {} labeled. {} ({} paused), {}, {}, {} and {}.{updates} Dashboard: {access}, port {}.",
        inventory.len() - active,
        labels.len(),
        count(records.len(), "rule"),
        records.iter().filter(|r| !r.enabled).count(),
        count(timers, "timer record"),
        count(channels, "notification channel"),
        count(sessions, "browser"),
        count(agents, "agent grant"),
        config.port
    ))
}

fn snapshot(state: &Path) -> Result<(Vec<Item>, String)> {
    let guard = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(state)?;
    ensure!(
        guard.metadata()?.uid() == rustix::process::geteuid().as_raw(),
        PRIVATE
    );
    // Rule and settings writes hold an exclusive lock here. Identity, labels
    // and OpenThread use separate transactions. Never wait on a controller,
    // and reject a changed inventory, timestamp or byte in the second read.
    guard.try_lock_shared().context(CHANGED)?;
    let files = collect(state)?;
    let report = validate(state, None)?;
    ensure!(files == collect(state)?, CHANGED);
    Ok((files, report))
}

pub(super) fn password(value: Zeroizing<String>) -> Result<SecretString> {
    ensure!(
        value.trim().chars().count() >= 12
            && value.len() <= 256
            && !value.chars().any(char::is_control),
        "Use a unique backup passphrase with at least 12 characters and at most 256 bytes."
    );
    Ok(SecretString::from(value.as_str()))
}

/// Bind a stop-for-move request to the gateway data the owner just saved.
/// OpenThread continuously changes radio counters. Check its active dataset
/// separately from the durable application files. Never expose this value.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Receipt([u8; 32]);

fn receipt(files: &[Item], network: &[u8]) -> Receipt {
    use sha2::{Digest as _, Sha256};
    let mut hash = Sha256::new();
    hash.update(network.len().to_le_bytes());
    hash.update(network);
    for file in files.iter().filter(|f| !f.name.starts_with("otbr/")) {
        hash.update(file.name.len().to_le_bytes());
        hash.update(file.name.as_bytes());
        hash.update([file.directory as u8, file.executable as u8]);
        hash.update(file.modified.as_nanos().to_le_bytes());
        hash.update(file.data.len().to_le_bytes());
        hash.update(&*file.data);
    }
    Receipt(hash.finalize().into())
}

impl Receipt {
    #[cfg(test)]
    pub(super) fn fixture() -> Self {
        receipt(&[], &[])
    }

    pub(super) fn matches(self, state: &Path) -> Result<bool> {
        let (files, _) = snapshot(state)?;
        let network = super::live::thread_dataset()?;
        thread::verify(&files, Some(&network))?;
        Ok(self == receipt(&files, &network))
    }
}

pub(super) fn export(
    state: &Path,
    passphrase: SecretString,
    live: bool,
) -> Result<(String, String, Option<Receipt>)> {
    let (files, report) = snapshot(state)?;
    let active = live.then(super::live::thread_dataset).transpose()?;
    thread::verify(&files, active.as_ref().map(|data| data.as_slice()))?;
    let saved = active.as_ref().map(|data| receipt(&files, data));
    drop(active);
    let bytes = pack(&files)?;
    drop(files);
    let mut recipient = age::scrypt::Recipient::new(passphrase.clone());
    recipient.set_work_factor(WORK_FACTOR);
    let data = age::encrypt_and_armor(&recipient, &bytes)?;
    ensure!(data.len() <= MAX_UPLOAD, INVALID);
    let recovered = decrypt(data.as_bytes(), passphrase)?;
    ensure!(
        recovered.as_slice() == bytes.as_slice(),
        "The encrypted backup did not pass verification."
    );
    Ok((data, report, saved))
}

fn decrypt(ciphertext: &[u8], passphrase: SecretString) -> Result<Zeroizing<Vec<u8>>> {
    ensure!(
        ciphertext.len() <= MAX_UPLOAD
            && ciphertext.starts_with(b"-----BEGIN AGE ENCRYPTED FILE-----")
            && ciphertext
                .strip_suffix(b"\n")
                .unwrap_or(ciphertext)
                .ends_with(b"-----END AGE ENCRYPTED FILE-----"),
        INVALID
    );
    let mut identity = age::scrypt::Identity::new(passphrase);
    identity.set_max_work_factor(WORK_FACTOR);
    let bytes = Zeroizing::new(
        age::decrypt(&identity, ciphertext)
            .map_err(|_| anyhow::anyhow!("Wrong passphrase or damaged backup."))?,
    );
    Ok(bytes)
}

pub(super) struct Staged {
    directory: tempfile::TempDir,
    target: PathBuf,
    pub report: String,
}

pub(super) fn inspect(base: &Path, ciphertext: &[u8], passphrase: SecretString) -> Result<Staged> {
    let target = base.canonicalize()?.join("state");
    ensure!(absent(&target), EXISTS);
    let bytes = decrypt(ciphertext, passphrase)?;
    let staging = tempfile::Builder::new()
        .prefix(".matterscout-restore-")
        .tempdir_in(base)?;
    fs::set_permissions(staging.path(), Permissions::from_mode(0o700))?;
    let report = unpack(&bytes, staging.path(), &target).context(INVALID)?;
    Ok(Staged {
        directory: staging,
        target,
        report,
    })
}

impl Staged {
    pub(super) fn publish(self) -> Result<String> {
        let Self {
            directory,
            target,
            report,
        } = self;
        let base = target.parent().context(INVALID)?;
        renameat_with(CWD, directory.path(), CWD, &target, RenameFlags::NOREPLACE)
            .context("Could not publish the restore. Existing state has been left in place.")?;
        let _ = directory.keep();
        File::open(base)?.sync_all()?;
        Ok(report)
    }
}

#[derive(clap::Args)]
pub(crate) struct Export {
    /// New backup file, for example ~/gateway.tar.age. Existing files are never replaced.
    file: PathBuf,
    /// Read a single passphrase line from a private pipe instead of prompting twice.
    #[arg(long)]
    passphrase_stdin: bool,
}

#[derive(clap::Args)]
pub(crate) struct Import {
    /// Trusted backup created by MatterScout. Omit to review the backup in the browser.
    file: Option<PathBuf>,
    #[arg(long, hide = true, conflicts_with = "file")]
    first_start: bool,
    /// Read a single passphrase line from a private pipe instead of prompting.
    #[arg(long)]
    passphrase_stdin: bool,
}

fn prompt(pipe: bool, confirm: bool) -> Result<SecretString> {
    use std::io::{BufRead, IsTerminal};
    let pass = if pipe {
        ensure!(
            !io::stdin().is_terminal(),
            "Use the hidden prompt for interactive entry."
        );
        let mut line = Zeroizing::new(String::new());
        io::stdin().lock().take(259).read_line(&mut line)?;
        if line.ends_with('\n') {
            line.pop();
            if line.ends_with('\r') {
                line.pop();
            }
        }
        line
    } else {
        let pass = Zeroizing::new(rpassword::prompt_password("Backup passphrase: ")?);
        if confirm {
            let again = Zeroizing::new(rpassword::prompt_password("Confirm passphrase: ")?);
            ensure!(pass == again, "Passphrases do not match.");
        }
        pass
    };
    password(pass)
}

fn owner() -> Result<()> {
    ensure!(
        crate::container::enabled() || !rustix::process::geteuid().is_root(),
        "Use the gateway owner's regular account."
    );
    Ok(())
}

impl Export {
    pub(crate) fn run(self) -> Result<()> {
        owner()?;
        ensure!(
            absent(&self.file),
            "Choose a new backup file. The destination already exists."
        );
        let state = Path::new("state");
        let dir = self
            .file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        ensure!(
            !dir.canonicalize()?.starts_with(state.canonicalize()?),
            "Save the backup outside state/."
        );
        let pass = prompt(self.passphrase_stdin, true)?;
        let controller = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(state.join("native"))?;
        controller
            .try_lock()
            .context("Stop the gateway and router before exporting from the command line.")?;
        if !crate::container::enabled() {
            stack::require_offline_router()?;
        }
        let (encrypted, report, _) = export(state, pass, false)?;
        let mut tmp = NamedTempFile::new_in(dir)?;
        tmp.write_all(encrypted.as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(&self.file)
            .context("Could not save a new backup file")?;
        File::open(dir)?.sync_all()?;
        println!(
            "Encrypted backup saved. {report}\nKeep the passphrase separately. Only run one copy of this gateway."
        );
        Ok(())
    }
}

impl Import {
    pub(crate) fn run(self) -> Result<()> {
        owner()?;
        ensure!(absent(Path::new("state")), EXISTS);
        let Some(path) = self.file else {
            ensure!(
                !self.passphrase_stdin && (!self.first_start || crate::container::enabled()),
                "Expected a trusted backup file."
            );
            use std::io::IsTerminal;
            ensure!(
                crate::container::enabled() || io::stderr().is_terminal(),
                "Run setup in an interactive terminal to receive a private sign-in code."
            );
            return super::web::migration::wizard(self.first_start);
        };
        let file = open_regular(&path, false)?;
        ensure!(file.metadata()?.len() <= MAX_UPLOAD as u64, INVALID);
        let mut bytes = Vec::new();
        file.take(MAX_UPLOAD as u64 + 1).read_to_end(&mut bytes)?;
        let pass = prompt(self.passphrase_stdin, false)?;
        let report = inspect(Path::new("."), &bytes, pass)?.publish()?;
        println!(
            "Backup restored. {report}\nKeep the old gateway stopped. Connect the original or a replacement SLZB-07 with Thread firmware before startup. Restored handlers and notification settings apply on startup."
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
