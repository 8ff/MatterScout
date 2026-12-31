//! Execute an explicitly trusted, owner-installed notification handler.
//! Scripts have the gateway user's access to files, devices and the network.

use std::{
    ffi::CString,
    fs::File,
    io::{self, Write},
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{fs::MetadataExt, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const DIRECTORY: &str = "Use a private scripts directory owned by the gateway user with mode 0700.";
const LOCATION: &str = "Choose an absolute path directly inside the scripts directory.";
const FILE: &str = "Choose a regular executable owned by the gateway user with safe permissions.";
const INPUT: &str = "Provide a single line of JSON up to 3072 bytes.";
const START: &str = "Could not start the notification script.";
const FAILED: &str = "Notification script failed.";
const TIMEOUT: &str = "Notification script timed out.";

type Result<T> = std::result::Result<T, &'static str>;

// O_PATH inspects the object without opening a device or blocking on a FIFO.
// Walk one component at a time so an ancestor cannot redirect the lookup.
fn open_at(base: RawFd, name: &str, directory: bool) -> Option<File> {
    let name = CString::new(name).ok()?;
    let mut flags = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    if directory {
        flags |= libc::O_DIRECTORY;
    }
    // SAFETY: name is a live, NUL-terminated string. No creation flags are set.
    let fd = unsafe { libc::openat(base, name.as_ptr(), flags) };
    // SAFETY: openat returned a new descriptor, transferred to File exactly once.
    (fd >= 0).then(|| unsafe { File::from_raw_fd(fd) })
}

fn checked(root: &Path, path: &str) -> Result<(File, File)> {
    let (base, name) = path.rsplit_once('/').ok_or(LOCATION)?;
    if !root.is_absolute()
        || root.as_os_str() != base
        || path.chars().any(char::is_control)
        || !name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(LOCATION);
    }
    let mut dir = open_at(libc::AT_FDCWD, "/", true).ok_or(DIRECTORY)?;
    for part in base.split('/').skip(1) {
        if matches!(part, "" | "." | "..") {
            return Err(LOCATION);
        }
        dir = open_at(dir.as_raw_fd(), part, true).ok_or(DIRECTORY)?;
    }
    // SAFETY: geteuid has no preconditions. Use the UID inside this namespace.
    let uid = unsafe { libc::geteuid() };
    let meta = dir.metadata().map_err(|_| DIRECTORY)?;
    if meta.uid() != uid || meta.mode() & 0o7777 != 0o700 {
        return Err(DIRECTORY);
    }
    let script = open_at(dir.as_raw_fd(), name, false).ok_or(FILE)?;
    let meta = script.metadata().map_err(|_| FILE)?;
    if !meta.is_file()
        || meta.uid() != uid
        || meta.nlink() != 1
        || meta.mode() & 0o100 == 0
        || meta.mode() & 0o6022 != 0
    {
        return Err(FILE);
    }
    Ok((dir, script))
}

pub(super) fn validate(root: &Path, path: &str) -> Result<()> {
    checked(root, path).map(drop)
}

pub(super) fn send(root: &Path, path: &str, payload: &[u8]) -> Result<()> {
    if payload.len() > 3072
        || payload.contains(&b'\n')
        || payload.contains(&b'\r')
        || serde_json::from_slice::<serde_json::Value>(payload).is_err()
    {
        return Err(INPUT);
    }
    let (dir, script) = checked(root, path)?;
    // The entire line fits in one empty Linux pipe (PIPE_BUF is 4096). Close
    // the writer before spawning so a handler that ignores stdin cannot stall us.
    let (reader, mut writer) = io::pipe().map_err(|_| START)?;
    writer.write_all(payload).map_err(|_| START)?;
    writer.write_all(b"\n").map_err(|_| START)?;
    drop(writer);

    let fd = script.as_raw_fd();
    let program = CString::new(path).map_err(|_| LOCATION)?;
    let mut command = Command::new(path);
    command
        .current_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))
        .env_clear()
        .stdin(reader)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    // Use fexecve on the checked inode. Command's normal execvp would retry
    // executable text with /bin/sh on ENOEXEC. A shebang interpreter needs
    // the script descriptor to remain open after exec.
    // SAFETY: the child performs only async-signal-safe operations on a
    // descriptor held through spawn. Both argument arrays are NUL-terminated
    // and reference live C strings. An exec failure always aborts the launch.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1
                || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == -1
            {
                return Err(io::Error::last_os_error());
            }
            let argv = [program.as_ptr(), std::ptr::null()];
            let envp = [c"PATH=/usr/bin:/bin".as_ptr(), std::ptr::null()];
            libc::fexecve(fd, argv.as_ptr(), envp.as_ptr());
            Err(io::Error::last_os_error())
        });
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut child = command.spawn().map_err(|_| START)?;
    finish(&mut child, deadline)
}

fn finish(child: &mut Child, deadline: Instant) -> Result<()> {
    let id = child.id();
    // WNOWAIT reserves the leader's PID until the process group is stopped.
    // A handler must wait for its own helpers before returning success.
    let outcome = loop {
        // SAFETY: siginfo_t is a C record. Linux leaves si_signo zero when
        // no exit is pending. waitid writes into our own aligned storage.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        let rc = unsafe { libc::waitid(libc::P_PID, id, &mut info, flags) };
        if rc == 0 && info.si_signo != 0 {
            break Ok(());
        }
        if rc == -1 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ECHILD) {
                return Err(FAILED); // No longer our PID to signal.
            }
            if error.kind() != io::ErrorKind::Interrupted {
                break Err(FAILED);
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break Err(TIMEOUT);
        }
        std::thread::sleep(left.min(Duration::from_millis(20)));
    };
    // SAFETY: process_group(0) assigned the child its own group with this ID.
    // Stop lingering helpers on every exit, including a failed handler.
    let stopped = unsafe { libc::killpg(id as libc::pid_t, libc::SIGKILL) } == 0
        || io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
    if outcome.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|_| FAILED)?;
    outcome?;
    if stopped && status.success() {
        Ok(())
    } else {
        Err(FAILED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    fn fixture(body: &str) -> (tempfile::TempDir, String) {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("notify-test_1.sh");
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        (dir, path.into_os_string().into_string().unwrap())
    }

    #[test]
    fn one_json_line_in_a_clean_environment() {
        let (dir, path) = fixture(
            r#"
            test "$#" = 0
            test "$PATH" = /usr/bin:/bin
            test -z "${HOME+x}"
            cat > delivered
        "#,
        );
        let payload = br#"{"text":"$USER; * | ' \\n"}"#;
        assert_eq!(send(dir.path(), &path, payload), Ok(()));
        assert_eq!(
            fs::read(dir.path().join("delivered")).unwrap(),
            [payload.as_slice(), b"\n"].concat()
        );
    }

    #[test]
    fn ignored_stdin_and_invalid_payloads() {
        let (dir, path) = fixture("exit 0");
        let full = format!(r#""{}""#, "x".repeat(3070));
        assert_eq!(send(dir.path(), &path, full.as_bytes()), Ok(()));
        for invalid in ["", "bad", "{}\n", "[\r]", "{}\n{}", &(full + " ")] {
            assert_eq!(send(dir.path(), &path, invalid.as_bytes()), Err(INPUT));
        }
    }

    #[test]
    fn failed_handler_returns_only_a_fixed_error() {
        let (dir, path) = fixture("echo private; echo private >&2; exit 7");
        assert_eq!(send(dir.path(), &path, b"{}"), Err(FAILED));
    }

    #[test]
    fn executable_text_is_never_implicitly_a_shell_script() {
        let (dir, path) = fixture("exit 0");
        fs::write(&path, ": > unexpected\n").unwrap();
        assert_eq!(send(dir.path(), &path, b"{}"), Err(START));
        assert!(!dir.path().join("unexpected").exists());
    }

    #[test]
    fn rejects_commands_aliases_and_unsafe_directories() {
        let (dir, path) = fixture("exit 0");
        let root = dir.path();
        let base = root.to_str().unwrap();
        for name in [
            "notify",
            "/bin/sh",
            &format!("{path} arg"),
            &format!("{path};run"),
            &format!("{path}\n"),
            &format!("{base}/../notify"),
            &format!("{base}//notify-test_1.sh"),
        ] {
            assert_eq!(validate(root, name), Err(LOCATION));
        }
        let alias = root.join("alias");
        symlink(&path, &alias).unwrap();
        assert_eq!(validate(root, alias.to_str().unwrap()), Err(FILE));
        let linked = root.join("linked");
        symlink(root, &linked).unwrap();
        assert_eq!(
            validate(&linked, &format!("{base}/linked/notify-test_1.sh")),
            Err(DIRECTORY)
        );
        fs::hard_link(&path, root.join("second")).unwrap();
        assert_eq!(validate(root, &path), Err(FILE));
        fs::set_permissions(root, fs::Permissions::from_mode(0o770)).unwrap();
        assert_eq!(validate(root, &path), Err(DIRECTORY));
    }

    #[test]
    fn rechecks_permissions_when_sending() {
        let (dir, path) = fixture("exit 0");
        assert_eq!(validate(dir.path(), &path), Ok(()));
        for mode in [0o600, 0o720, 0o702, 0o2700, 0o4700] {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(send(dir.path(), &path, b"{}"), Err(FILE));
        }
    }

    #[test]
    fn timeout_stops_helpers_as_well_as_the_handler() {
        let (dir, path) = fixture("(sleep 6; : > escaped) &\n: > started\nwait");
        let start = Instant::now();
        assert_eq!(send(dir.path(), &path, b"{}"), Err(TIMEOUT));
        assert!(start.elapsed() >= Duration::from_secs(5));
        assert!(dir.path().join("started").exists());
        std::thread::sleep(Duration::from_millis(1250));
        assert!(!dir.path().join("escaped").exists());
    }
}
