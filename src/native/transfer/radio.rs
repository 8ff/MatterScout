//! Rebind an imported POSIX settings file once, before OTBR opens /data.
//! Never rewrite records, copy keys to the radio, or create a new network.
use super::*;
use crate::Router;

pub(super) const MARKER: &str = ".restore-radio";
const MISMATCH: &str = "Restored Thread network could not be verified. Keep the old gateway stopped and check the radio and backup.";
const PROBE: &str =
    "Could not identify one Thread radio. Connect one SLZB-07 with OpenThread firmware and retry.";

// The pinned POSIX implementation formats the factory EUI as an unpadded
// lowercase hexadecimal integer with the default simulation port offset.
pub(super) fn valid_name(name: &str) -> bool {
    name.strip_prefix("0_")
        .and_then(|n| n.strip_suffix(".data"))
        .is_some_and(|hex| {
            (1..=16).contains(&hex.len())
                && !hex.starts_with('0')
                && hex != "ffffffffffffffff"
                && hex
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
}

fn probe_name(output: &str) -> Result<String> {
    let mut names = BTreeSet::new();
    for entry in output.lines() {
        // The version-only command can leave a transaction file, a committed
        // file, or both. Accept just one common base, never a caller path.
        let name = match entry.strip_suffix("-tmp.data") {
            Some(root) => format!("{root}.data"),
            None => entry.to_owned(),
        };
        ensure!(valid_name(&name), PROBE);
        names.insert(name);
    }
    ensure!(names.len() == 1, PROBE);
    names.pop_first().context(PROBE)
}

pub(super) fn stage(state: &Path, files: &[Item]) -> Result<()> {
    let (_, expected) = thread::settings(files)?;
    let mut marker = File::options()
        .create_new(true)
        .mode(0o600)
        .write(true)
        .open(state.join(MARKER))?;
    marker.write_all(&expected)?;
    marker.sync_all()?;
    Ok(())
}

pub(super) fn pending(state: &Path) -> Result<Option<[u8; 32]>> {
    let path = state.join(MARKER);
    if absent(&path) {
        return Ok(None);
    }
    let mut marker = open_regular(&path, true)?;
    ensure!(marker.metadata()?.len() == 32, INVALID);
    let mut expected = [0; 32];
    marker.read_exact(&mut expected)?;
    Ok(Some(expected))
}

pub(crate) fn prepare(state: &Path, probe: impl FnOnce() -> Result<String>) -> Result<()> {
    let Some(expected) = pending(state)? else {
        return Ok(());
    };
    let lock = File::open(state)?;
    lock.try_lock().context(CHANGED)?;
    let files = collect(state)?;
    let (source, saved) = thread::settings(&files)?;
    ensure!(expected == saved, MISMATCH);
    let name = probe_name(&probe()?)?;
    ensure!(
        pending(state)? == Some(expected) && files == collect(state)?,
        CHANGED
    );
    let dir = state.join("otbr/thread");
    let target = dir.join(name);
    let old = state.join(&source.name);
    if target != old {
        // Stopping between this rename and live verification is safe. On a
        // retry the name already matches and the original receipt still applies.
        renameat_with(CWD, old, CWD, target, RenameFlags::NOREPLACE)
            .context("Could not move the restored settings. Existing files were left in place.")?;
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}

pub(crate) fn finish(state: &Path, router: &Router) -> Result<()> {
    let Some(expected) = pending(state)? else {
        return Ok(());
    };
    let active = super::super::live::decode_dataset(router)?;
    confirm(state, expected, &active)
}

fn confirm(state: &Path, expected: [u8; 32], active: &[u8]) -> Result<()> {
    ensure!(
        thread::fingerprint(active)? == expected && pending(state)? == Some(expected),
        MISMATCH
    );
    fs::remove_file(state.join(MARKER))?;
    File::open(state)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn restored(root: &Path) -> Result<PathBuf> {
        let state = root.join("state");
        for dir in ["", "native", "otbr", "otbr/thread"] {
            let p = state.join(dir);
            fs::create_dir(&p)?;
            fs::set_permissions(p, Permissions::from_mode(0o700))?;
        }
        let mut records = thread::sample();
        records.extend([19, 0, 2, 0, 7, 8]); // Other POSIX settings must survive.
        for (name, bytes) in [
            ("native/identity.bin", b"fictional".as_slice()),
            ("otbr/thread/0_a.data", &records),
        ] {
            File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(state.join(name))?
                .write_all(bytes)?;
        }
        stage(&state, &collect(&state)?)?;
        Ok(state)
    }

    #[test]
    fn moves_full_file_once_and_retries_interrupted_start() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = restored(root.path())?;
        let old = state.join("otbr/thread/0_a.data");
        let new = state.join("otbr/thread/0_b.data");
        let before = fs::read(&old)?;
        let inode = old.metadata()?.ino();
        let expected = pending(&state)?.unwrap();
        prepare(&state, || Ok("0_a-tmp.data\n".into()))?;
        assert_eq!(old.metadata()?.ino(), inode);
        prepare(&state, || Ok("0_b.data\n0_b-tmp.data\n".into()))?;
        assert!(absent(&old));
        assert_eq!(new.metadata()?.ino(), inode);
        assert!(fs::read(&new)? == before);
        prepare(&state, || Ok("0_b-tmp.data".into()))?;
        let mut different = thread::sample();
        different[6] ^= 1;
        assert!(confirm(&state, expected, &different[4..]).is_err());
        assert!(pending(&state)?.is_some());
        // OpenThread can return TLVs in a different order.
        let mut active = thread::sample()[4..].to_vec();
        active.rotate_left(5);
        confirm(&state, expected, &active)?;
        prepare(&state, || panic!("ordinary restart must not remap radios"))?;
        assert!(pending(&state)?.is_none());
        Ok(())
    }

    #[test]
    fn rejects_ambiguous_unsafe_or_changed_settings_before_rename() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = restored(root.path())?;
        let old = state.join("otbr/thread/0_a.data");
        let new = state.join("otbr/thread/0_b.data");
        let before = fs::read(&old)?;
        for bad in [
            "",
            "0_0.data",
            "0_012.data",
            "../0_b.data",
            "0_A.data",
            "0_ffffffffffffffff.data",
            "0_a.data\n0_b-tmp.data",
            "0_1.data\nextra",
        ] {
            assert!(prepare(&state, || Ok(bad.into())).is_err());
        }
        assert!(prepare(&state, || anyhow::bail!("probe failed")).is_err());
        symlink(&old, &new)?;
        assert!(prepare(&state, || Ok("0_b.data".into())).is_err());
        fs::remove_file(&new)?;
        fs::copy(&old, &new)?;
        assert!(prepare(&state, || Ok("0_b.data".into())).is_err());
        fs::remove_file(&new)?;
        assert!(
            prepare(&state, || {
                fs::copy(&old, &new)?;
                Ok("0_b.data".into())
            })
            .is_err()
        );
        assert!(fs::read(&new)? == before && fs::read(&old)? == before);
        fs::remove_file(&new)?;
        fs::write(state.join(MARKER), [7; 32])?;
        assert!(prepare(&state, || panic!("wrong receipt")).is_err());
        fs::remove_file(state.join(MARKER))?;
        symlink(&old, state.join(MARKER))?;
        assert!(prepare(&state, || panic!("symlink receipt")).is_err());
        assert!(fs::read(old)? == before);
        Ok(())
    }
}
