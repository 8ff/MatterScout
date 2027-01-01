//! One supervised gateway in a private, rootless OTBR container.
//! The host launcher owns Podman. There is no container engine in this image.
use std::{env, fs, os::unix::fs::MetadataExt, path::Path};

use anyhow::{Context, Result, ensure};

use crate::{Router, native, prepare_mesh, stack, wait_for};

const PENDING: &str = ".starting";
const STATE: &str = "/work/state";

pub fn enabled() -> bool {
    env::var_os("MATTERSCOUT_IMAGE").as_deref() == Some("1".as_ref())
}

pub(crate) fn command() -> &'static str {
    if enabled() {
        "~/.local/bin/matterscout"
    } else {
        "matter-gw"
    }
}

/// Even commands that do not use the controller socket (for example auth)
/// must not write files into an unfinished first installation.
pub(crate) fn check_ready() -> Result<()> {
    ensure!(
        !has_directory(&Path::new(STATE).join(PENDING))?,
        "MatterScout is still starting. Wait for the dashboard and retry."
    );
    Ok(())
}

// The image uses container UID 0 mapped to the owner's non-root host UID.
// The normal host integration continues to require an ordinary user.
fn mapped_owner(map: &str) -> bool {
    map.lines().any(|row| {
        let mut fields = row.split_whitespace();
        fields.next() == Some("0")
            && fields
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .is_some_and(|id| id > 0)
            && fields.next() == Some("1")
            && fields.next().is_none()
    })
}

fn same_directory(a: &Path, b: &Path) -> Result<bool> {
    let a = a.symlink_metadata()?;
    let b = b.symlink_metadata()?;
    Ok(a.is_dir() && b.is_dir() && a.dev() == b.dev() && a.ino() == b.ino())
}

pub fn check_runtime() -> Result<()> {
    ensure!(
        enabled()
            && Path::new("/run/.containerenv").is_file()
            && env::current_dir()? == Path::new("/work")
            && fs::metadata("/proc/self")?.uid() == 0
            && mapped_owner(&fs::read_to_string("/proc/self/uid_map")?),
        "Start the packaged gateway with the rootless MatterScout launcher"
    );
    let root = Path::new(STATE);
    for path in [root.to_owned(), root.join("otbr")] {
        let info = path.symlink_metadata()?;
        ensure!(
            info.is_dir() && info.uid() == 0 && info.mode() & 0o7777 == 0o700,
            "Expected a private, owner-mapped data directory"
        );
    }
    ensure!(
        same_directory(&root.join("otbr"), Path::new("/data"))?,
        "The router and controller must share the same persistent Thread data"
    );
    Ok(())
}

fn only(path: &Path, names: &[&str]) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let name = entry?.file_name();
        ensure!(
            names.iter().any(|allowed| name == *allowed),
            "Unexpected files in a new installation. Check the backup before continuing."
        );
    }
    Ok(())
}

// A dangling symlink isn't an absent directory. Reject it (and permission
// errors) before starting the router or deciding whether to create a store.
fn has_directory(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(metadata) => {
            ensure!(
                metadata.is_dir(),
                "Expected a directory at {}",
                path.display()
            );
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

// Only the installer can create this one-use marker. The service may resume
// an interrupted first start, but cannot replace missing data after success.
pub fn require_pending(root: &Path) -> Result<()> {
    let marker = root.join(PENDING);
    let m = marker.symlink_metadata()?;
    ensure!(
        m.is_dir() && m.uid() == root.symlink_metadata()?.uid() && m.mode() & 0o7777 == 0o700,
        "Invalid first-start marker"
    );
    only(&marker, &[])?;
    only(root, &["otbr", "native", PENDING])?;
    only(&root.join("otbr"), &["thread"])?;
    if has_directory(&root.join("otbr/thread"))? {
        stack::check_thread_files(root, false)?;
    }
    let native = root.join("native");
    if has_directory(&native)? {
        only(&native, &["identity.bin"])?;
    }
    Ok(())
}

fn validate_saved() -> Result<()> {
    stack::validate_service_state()?;
    native::validate_service_store()
}

pub fn prepare() -> Result<()> {
    check_runtime()?;
    let root = Path::new(STATE);
    let marker = root.join(PENDING);
    if has_directory(&marker)? {
        require_pending(root)?;
        // Establish the controller identity before any network is formed.
        // If interrupted, never create a new identity alongside saved Thread data.
        if !root.join("native/identity.bin").try_exists()? {
            let thread = root.join("otbr/thread");
            if has_directory(&thread)? {
                only(&thread, &[])?;
            }
        }
        native::initialize_empty_store()?;
    } else {
        validate_saved()
            .context("Incomplete installation. Restore the matching state directory.")?;
        native::transfer::radio::prepare(root, || stack::probe_radio(None))?;
    }
    Ok(())
}

pub fn start(router: &Router) -> Result<()> {
    check_runtime()?;
    let root = Path::new(STATE);
    let marker = root.join(PENDING);
    let pending = has_directory(&marker)?;
    if pending {
        require_pending(root)?;
        native::validate_service_store()?;
    } else {
        validate_saved()?;
    }
    wait_for(|| router.state())?;
    if !prepare_mesh(router)? {
        ensure!(
            pending,
            "Saved Thread network missing. Restore the matching backup."
        );
        // The REST API also refuses to replace any existing active dataset.
        router.create("MatterScout")?;
        ensure!(prepare_mesh(router)?, "Thread network was not saved");
    }
    if pending {
        validate_saved()?;
        fs::remove_dir(marker)?;
        fs::File::open(root)?.sync_all()?;
    }
    native::serve()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};

    fn empty(path: &Path) -> Result<()> {
        fs::DirBuilder::new().mode(0o700).create(path)?;
        Ok(())
    }

    #[test]
    fn image_requires_an_ordinary_host_user_and_matching_data() -> Result<()> {
        assert!(mapped_owner("0 1001 1\n1 100000 65536\n"));
        for invalid in ["0 0 4294967295", "1 2000 1", "0 88 0", "0 1000", ""] {
            assert!(!mapped_owner(invalid));
        }
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let dir = root.join("otbr");
        empty(&dir)?;
        assert!(same_directory(&dir, &dir)?);
        assert!(!same_directory(root, &dir)?);
        symlink(&dir, root.join("link"))?;
        assert!(!same_directory(&dir, &root.join("link"))?);
        Ok(())
    }

    #[test]
    fn bootstrap_never_adopts_saved_data_or_an_unmarked_partial_restore() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("state");
        let thread = root.join("otbr/thread");
        for dir in [&root, &root.join("otbr"), &thread] {
            empty(dir)?;
        }
        assert!(require_pending(&root).is_err());
        fs::write(thread.join("settings.data"), b"existing")?;
        assert!(require_pending(&root).is_err());
        fs::remove_file(thread.join("settings.data"))?;
        empty(&root.join(PENDING))?;
        require_pending(&root)?;
        fs::remove_dir(&thread)?;
        symlink(tmp.path().join("absent"), &thread)?;
        assert!(require_pending(&root).is_err());
        fs::remove_file(&thread)?;
        empty(&thread)?;
        symlink(&root, thread.join("bogus.data"))?;
        assert!(require_pending(&root).is_err());
        fs::remove_file(thread.join("bogus.data"))?;
        empty(&root.join("native"))?;
        fs::write(root.join("native/identity.bin"), b"fixture")?;
        require_pending(&root)?;
        fs::write(root.join("native/node-7.json"), b"fixture")?;
        assert!(require_pending(&root).is_err());
        fs::remove_file(root.join("native/node-7.json"))?;
        fs::set_permissions(root.join(PENDING), fs::Permissions::from_mode(0o755))?;
        assert!(require_pending(&root).is_err());
        fs::remove_dir(root.join(PENDING))?;
        symlink(&thread, root.join(PENDING))?;
        assert!(require_pending(&root).is_err());
        Ok(())
    }
}
