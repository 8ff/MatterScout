//! Versioned, encrypted-on-export USTAR. The index keeps every filename and
//! the fraction of a second on reservations. Long handler paths are stored
//! under short numeric aliases instead of needing tar header extensions.
use super::*;
use serde::{Deserialize, Serialize};

const MANIFEST: &str = "matterscout-manifest.json";
const INDEX_LIMIT: usize = 512 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u8,
    files: Vec<(String, u32)>,
}

fn member(index: usize, name: &str) -> String {
    if name.len() + 6 <= 100 {
        format!("state/{name}")
    } else {
        format!("long-paths/{index}")
    }
}

pub(super) fn pack(files: &[Item]) -> Result<Zeroizing<Vec<u8>>> {
    let index = Manifest {
        version: 1,
        files: files
            .iter()
            .map(|f| (f.name.clone(), f.modified.subsec_nanos()))
            .collect(),
    };
    let manifest = Zeroizing::new(serde_json::to_vec(&index)?);
    ensure!(
        manifest.len() <= INDEX_LIMIT,
        "The backup contains too many long filenames."
    );
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_PLAIN));
    let mut archive = tar::Builder::new(&mut *bytes);
    let mut append =
        |name: &str, modified, directory: bool, executable: bool, data: &[u8]| -> Result<()> {
            let mut h = tar::Header::new_ustar();
            h.set_entry_type(if directory {
                tar::EntryType::Directory
            } else {
                tar::EntryType::Regular
            });
            h.set_mode(if directory || executable {
                0o700
            } else {
                0o600
            });
            h.set_mtime(modified);
            h.set_size(data.len() as u64);
            h.set_path(name)?;
            h.set_cksum();
            archive.append(&h, data)?;
            Ok(())
        };
    append(MANIFEST, 0, false, false, &manifest)?;
    for (i, item) in files.iter().enumerate() {
        append(
            &member(i, &item.name),
            item.modified.as_secs(),
            item.directory,
            item.executable,
            &item.data,
        )?;
    }
    archive.finish()?;
    drop(archive);
    ensure!(
        bytes.len() <= MAX_PLAIN,
        "This gateway exceeds the backup size limit."
    );
    Ok(bytes)
}

// Process raw USTAR members individually. No links, devices, extensions,
// automatic extraction, archive-controlled owners or special mode bits.
pub(super) fn unpack(bytes: &[u8], out: &Path, target: &Path) -> Result<String> {
    ensure!(bytes.len() <= MAX_PLAIN, INVALID);
    let mut directories = vec![out.to_owned()];
    for dir in ["native", "otbr", "otbr/thread", "scripts"] {
        let path = out.join(dir);
        fs::create_dir(&path)?;
        fs::set_permissions(&path, Permissions::from_mode(0o700))?;
        directories.push(path);
    }
    let mut archive = tar::Archive::new(bytes);
    let mut entries = archive.entries()?.raw(true);
    let manifest: Manifest = {
        let mut header = entries.next().context(INVALID)??;
        ensure!(
            header.path_bytes() == MANIFEST.as_bytes()
                && header.header().entry_type() == tar::EntryType::Regular
                && header.header().mode()? == 0o600
                && header.size() <= INDEX_LIMIT as u64,
            INVALID
        );
        let mut index = Zeroizing::new(Vec::with_capacity(header.size() as usize));
        header.read_to_end(&mut index)?;
        serde_json::from_slice(&index)?
    };
    ensure!(
        manifest.version == 1 && manifest.files.len() <= MAX_ENTRIES,
        INVALID
    );
    ensure!(manifest.files.windows(2).all(|w| w[0].0 < w[1].0), INVALID);
    for (i, (name, nanos)) in manifest.files.iter().enumerate() {
        ensure!(accepted(name) && *nanos < 1_000_000_000, INVALID);
        let mut entry = entries.next().context(INVALID)??;
        let directory = entry.header().entry_type() == tar::EntryType::Directory;
        let mode = entry.header().mode()?;
        ensure!(
            (directory || entry.header().entry_type() == tar::EntryType::Regular)
                && entry.header().as_ustar().is_some()
                && entry.path_bytes() == member(i, name).as_bytes()
                && matches!(mode, 0o600 | 0o700)
                && entry.size() <= MAX_PLAIN as u64,
            INVALID
        );
        let script = name.starts_with("scripts/");
        ensure!(script || (!directory && mode == 0o600), INVALID);
        if directory {
            ensure!(entry.size() == 0 && mode == 0o700, INVALID);
            let path = out.join(name);
            fs::create_dir(&path)?;
            fs::set_permissions(&path, Permissions::from_mode(0o700))?;
            directories.push(path);
            continue;
        }
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(out.join(name))?;
        f.set_permissions(Permissions::from_mode(mode))?;
        let copied = io::copy(&mut entry, &mut f)?;
        ensure!(copied == entry.size(), INVALID);
        let time = UNIX_EPOCH
            .checked_add(Duration::new(entry.header().mtime()?, *nanos))
            .context(INVALID)?;
        f.set_modified(time)?;
        f.sync_all()?;
    }
    ensure!(
        entries.next().is_none() && archive.into_inner() == [0; 512],
        INVALID
    );
    let report = validate(out, Some(target))?;
    // Always derive this locally after validating the archive. A backup cannot
    // supply its own marker or authorize radio changes on ordinary restarts.
    radio::stage(out, &collect(out)?)?;
    for dir in directories.into_iter().rev() {
        File::open(dir)?.sync_all()?;
    }
    Ok(report)
}
