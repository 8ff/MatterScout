//! Signed-in browser operations that never enter the rules or MCP interfaces.
use super::*;
use crate::native::{
    auth,
    dashboard::gateway::{self as panel, ResultPage},
    registry, updates,
};
use std::{
    io::{Read, Write},
    os::unix::{fs::FileTypeExt, net::UnixStream},
    process::{Command, Stdio},
};

const SOCKET: &str = "/host/control";
const UNAVAILABLE: &str = "Couldn’t complete the request. Check your connection, the installation and the gateway service log.";
const STALE: &str =
    "The selected release has changed or the review expired. Check for updates again.";
const BACKUP: &str = "Export a new backup from this browser before stopping. The gateway may have changed since your last backup.";

pub(in crate::native) fn managed() -> bool {
    crate::container::enabled()
        && std::fs::symlink_metadata(SOCKET).is_ok_and(|m| m.file_type().is_socket())
}

fn stable(value: &str) -> bool {
    updates::version(value).is_some()
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Operation {
    Scan,
    Status,
    Check,
    Install(String),
    Automatic { revision: u64, enabled: bool },
    Listen(crate::listen::Config),
    Stop,
}

impl Operation {
    pub(super) fn parse(path: &str, body: &str, csrf: &str) -> Parsed<Self> {
        let fields = forms::fields(body, csrf)?;
        let value = |key: &str| fields.get(key).map(|s| s.as_str());
        match path {
            "/pair/scan" if fields.is_empty() => Ok(Self::Scan),
            "/gateway/status" if fields.is_empty() => Ok(Self::Status),
            "/gateway/check" if fields.is_empty() => Ok(Self::Check),
            "/gateway/listen" if fields.len() == 2 => {
                let mode = match value("listen") {
                    Some("all") => crate::listen::Mode::All,
                    Some("local") => crate::listen::Mode::Local,
                    _ => return Err(BAD),
                };
                let port = decimal(value("port").ok_or(BAD)?)?;
                Ok(Self::Listen(
                    crate::listen::Config::new(mode, port).map_err(|_| BAD)?,
                ))
            }
            "/gateway/automatic" if fields.len() == 2 => {
                let enabled = match value("automatic") {
                    Some("on") => true,
                    Some("off") => false,
                    _ => return Err(BAD),
                };
                let revision = decimal(value("revision").ok_or(BAD)?)?;
                Ok(Self::Automatic { revision, enabled })
            }
            "/gateway/stop" if fields.len() == 1 && value("confirm") == Some("stop") => {
                Ok(Self::Stop)
            }
            "/gateway/install" if fields.len() == 2 && value("confirm") == Some("install") => {
                let version = value("version").filter(|s| stable(s)).ok_or(BAD)?;
                Ok(Self::Install(version.to_owned()))
            }
            _ => Err(BAD),
        }
    }

    pub(super) async fn execute(
        self,
        gate: &access::Gate,
        owner: auth::Digest,
        csrf: &str,
        theme: Theme,
    ) -> String {
        let saved = gate.saved.get();
        let store = gate.store.clone();
        let stopping = self == Self::Stop || matches!(self, Self::Listen(_) if managed());
        if stopping {
            gate.moving.set(Some(Instant::now()));
        }
        let outcome = blocking::unblock(move || {
            if !store.session(&owner).is_ok_and(|v| v.is_some()) {
                return ResultPage::Problem("Please sign in again.");
            }
            match self {
                Self::Status => status(),
                Self::Scan => match crate::ble::nearby() {
                    Ok(found) => ResultPage::Nearby(found),
                    Err(_) => ResultPage::Problem(
                        "Bluetooth scan unavailable. Check that BlueZ is running and Bluetooth is on, then retry.",
                    ),
                },
                Self::Stop => {
                    if !managed() {
                        return ResultPage::Problem(UNAVAILABLE);
                    }
                    let unchanged = saved.is_some_and(|(session, at, receipt)| {
                        session == owner && at.elapsed() < Duration::from_secs(900)
                            && receipt.matches(store.root()).unwrap_or(false)
                    });
                    if !unchanged {
                        return ResultPage::Problem(BACKUP);
                    }
                    match host("stop").as_deref() {
                        Ok("accepted") => ResultPage::Stopping,
                        _ => ResultPage::Problem(UNAVAILABLE),
                    }
                }
                Self::Listen(config) => {
                    let state = store.root();
                    let Ok(previous) = crate::listen::Config::read(state) else {
                        return ResultPage::Problem("Check your dashboard access settings.");
                    };
                    if previous == config {
                        return ResultPage::Problem("These settings are already saved.");
                    }
                    if previous.port != config.port && config.port != 5580 {
                        if managed() {
                            match host(&format!("test-port {} {}", config.mode.name(), config.port)).as_deref() {
                                Ok("available") => (),
                                Ok("permission") => return ResultPage::Problem("Port 80 needs permission on the host. Run ~/.local/bin/matterscout listen all 80 in a gateway terminal to enable network access, or choose an unprivileged port."),
                                _ => return ResultPage::Problem("That port is unavailable. Check the host or choose another port."),
                            }
                        } else if crate::listen::check_native_port(config.port).is_err() {
                            return ResultPage::Problem("Choose an unprivileged port or use the managed gateway for port 80.");
                        }
                    }
                    if config.save(state).is_err() {
                        return ResultPage::Problem("Couldn’t change dashboard access. Reopen Settings and try again.");
                    }
                    let restarting = managed() && matches!(host("apply-listen").as_deref(), Ok("accepted"));
                    ResultPage::Listen { config, restarting }
                }
                Self::Automatic { revision, enabled } => {
                    if managed() && updates::change(store.root(), revision, enabled).is_ok() {
                        ResultPage::PreferenceSaved
                    } else {
                        ResultPage::Problem("Couldn’t change automatic updates. Reopen Settings and try again.")
                    }
                }
                Self::Check => {
                    let result = if managed() { host("check") } else { native_update(None) };
                    match result.as_deref() {
                        Ok("current") => ResultPage::Current,
                        Ok(text) if text.strip_prefix("available ").is_some_and(stable) => {
                            ResultPage::Available(text["available ".len()..].to_owned())
                        }
                        _ => ResultPage::Problem(UNAVAILABLE),
                    }
                }
                Self::Install(version) => {
                    if managed() {
                        match host(&format!("install {version}")).as_deref() {
                            Ok("accepted") => ResultPage::Installing(version),
                            Ok("stale") => ResultPage::Problem(STALE),
                            _ => ResultPage::Problem(UNAVAILABLE),
                        }
                    } else if native_update(Some(&version)).is_ok() {
                        ResultPage::NativeUpdated(version)
                    } else {
                        ResultPage::Problem(UNAVAILABLE)
                    }
                }
            }
        }).await;
        if stopping {
            if matches!(
                outcome,
                ResultPage::Stopping
                    | ResultPage::Listen {
                        restarting: true,
                        ..
                    }
            ) {
                gate.saved.set(None);
            } else {
                gate.moving.set(None);
            }
        }
        if matches!(outcome, ResultPage::PreferenceSaved) {
            return redirect("/settings#gateway");
        }
        let status = if matches!(outcome, ResultPage::Problem(_)) {
            "422 Unprocessable Content"
        } else {
            "200 OK"
        };
        themed_response(status, "", &panel::render(theme, csrf, outcome), theme)
    }
}

// Runs on the existing dashboard executor, even when no browser is open.
// File I/O and the bounded host RPCs run off the Matter event loop.
pub(super) async fn automatic<V: Fn() -> Snapshot, P, M>(server: &Server<V, P, M>) -> Result<()> {
    let idle = || {
        !server.busy.get()
            && !server.uploading.get()
            && !server.reading.get()
            && !server
                .gate
                .moving
                .get()
                .is_some_and(|at| at.elapsed() < Duration::from_secs(120))
            && !server.gate.recent_backup()
            && {
                let view = (server.view)();
                !view.preview && !view.demo && !view.pairing.running()
            }
    };
    let mut delay = 300;
    loop {
        Timer::after(Duration::from_secs(delay)).await;
        delay = 60;
        if !server.gate.recent_backup()
            && managed()
            && check_once(server.gate.store.root(), &server.busy, idle, host)
                .await
                .is_err()
        {
            // Don't repeatedly contact GitHub if the disk or settings are unavailable.
            delay = 3600;
            eprintln!("Automatic updates paused. Check the update preference and gateway storage.");
        }
    }
}

async fn check_once(
    state: &std::path::Path,
    busy: &Cell<bool>,
    idle: impl Fn() -> bool,
    request: impl Fn(&str) -> Result<String> + Send + Copy + 'static,
) -> Result<()> {
    use updates::Outcome;
    let dir = state.to_owned();
    let policy = blocking::unblock(move || updates::read(&dir)).await?;
    if !policy.due(updates::now()) || !idle() {
        return Ok(());
    }
    let response = blocking::unblock(move || request("auto-check")).await;
    // The owner can turn updates off, start pairing or export while GitHub
    // responds. A stale check must never override a later opt-in decision.
    let checked = updates::now();
    let outcome = match response.as_deref() {
        Ok("current") => Outcome::Current,
        Ok(line)
            if line.strip_prefix("available ").is_some_and(|v| {
                updates::version(v).is_some_and(|n| Some(n) > updates::version(updates::CURRENT))
            }) =>
        {
            Outcome::Requested(line["available ".len()..].to_owned())
        }
        _ => Outcome::Unavailable,
    };
    // A current or failed check still counts if an export or pairing began
    // during the request. Keep its result until a safe time to save it. For
    // an actual release, obtain a fresh offer on the next idle tick instead.
    while !idle() {
        if matches!(outcome, Outcome::Requested(_)) {
            return Ok(());
        }
        Timer::after(Duration::from_secs(60)).await;
    }
    // Reserve the same slot as export until the final status write. A late
    // refusal from the host must not invalidate a newly saved move receipt.
    busy.set(true);
    let _slot = Slot(busy);
    let dir = state.to_owned();
    blocking::unblock(move || -> Result<()> {
        if updates::read(&dir)? != policy {
            return Ok(());
        }
        let target = match &outcome {
            Outcome::Requested(v) => Some(v.clone()),
            _ => None,
        };
        let (attempt, digest) = policy.record(&dir, checked, outcome)?;
        if let Some(target) = target {
            let command = format!("auto-install {target} {digest}");
            if !matches!(request(&command).as_deref(), Ok("accepted")) {
                attempt.record(&dir, updates::now(), Outcome::Failed)?;
            }
        }
        Ok(())
    })
    .await
}

fn status() -> ResultPage {
    let thread = crate::router::Router::inside()
        .status()
        .unwrap_or_else(|_| "Thread router unavailable".into());
    let bluetooth = futures_lite::future::block_on(async {
        let Ok(bus) = crate::ble::open_bluez().await else {
            return false;
        };
        let _ = bus.close().await;
        true
    });
    ResultPage::Status {
        thread,
        bluetooth,
        registrations: registry::summary().ok(),
    }
}

fn host(command: &str) -> Result<String> {
    let mut socket = UnixStream::connect(SOCKET)?;
    socket.set_read_timeout(Some(Duration::from_secs(30)))?;
    socket.set_write_timeout(Some(Duration::from_secs(3)))?;
    writeln!(socket, "{command}")?;
    let mut response = String::new();
    socket.take(64).read_to_string(&mut response)?;
    Ok(response
        .strip_suffix('\n')
        .context("Incomplete reply")?
        .to_owned())
}

// A standalone controller may only replace its own get.sh-managed symlink.
// Use the same embedded installer and manifest validation as the CLI.
fn native_update(target: Option<&str>) -> Result<String> {
    anyhow::ensure!(
        !crate::container::enabled() && crate::standalone(),
        "The installed executable has changed."
    );
    let mut command = Command::new("sh");
    command.args(["-c", include_str!("../../../get.sh"), "get.sh"]);
    let current = env!("CARGO_PKG_VERSION");
    if let Some(version) = target {
        command.args(["--install-release", current, version]);
    } else {
        command.args(["--check-from", current]);
    }
    let output = command.stdin(Stdio::null()).output()?;
    anyhow::ensure!(output.status.success(), "Update failed");
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixed_requests_require_csrf_and_confirmation() {
        let parse = |path: &str, body: &str| Operation::parse(path, body, "token");
        for path in ["/pair/scan", "/gateway/status", "/gateway/check"] {
            assert!(parse(path, "csrf=token").is_ok());
            assert!(parse(path, "csrf=other").is_err());
            assert!(parse(path, "csrf=token&extra=1").is_err());
        }
        for path in ["/gateway/install", "/gateway/stop"] {
            assert!(parse(path, "csrf=token").is_err());
            assert!(parse(path, "csrf=other&confirm=stop").is_err());
        }
        assert_eq!(
            parse("/gateway/stop", "csrf=token&confirm=stop"),
            Ok(Operation::Stop)
        );
        assert_eq!(
            parse(
                "/gateway/install",
                "csrf=token&confirm=install&version=1.2.3"
            ),
            Ok(Operation::Install("1.2.3".to_owned()))
        );
        for v in [
            "",
            "01.2.3",
            "1.2",
            "v1.2.3",
            "1.2.3-beta",
            "1.2.3%0A",
            "1.2.3+",
            "1.2.3.4",
            "1.2.3&version=1.2.3",
        ] {
            assert!(
                parse(
                    "/gateway/install",
                    &format!("csrf=token&confirm=install&version={v}")
                )
                .is_err()
            );
        }
    }

    #[test]
    fn listen_form_requires_owner_and_a_single_known_mode() {
        let parse = |body: &str| Operation::parse("/gateway/listen", body, "token");
        for mode in [crate::listen::Mode::All, crate::listen::Mode::Local] {
            assert_eq!(
                parse(&format!("csrf=token&listen={}&port=80", mode.name())),
                Ok(Operation::Listen(crate::listen::Config { mode, port: 80 }))
            );
        }
        for invalid in [
            "listen=all&port=5580",
            "csrf=token&listen=all&port=8081",
            "csrf=token&listen=local&port=65536",
            "csrf=token&listen=all&port=0",
            "csrf=token&listen=all&port=80&port=5580",
            "csrf=bad&listen=all&port=80",
            "csrf=token&listen=0.0.0.0",
            "csrf=token&listen=all&listen=local",
            "csrf=token&listen=all&extra=1",
        ] {
            assert!(parse(invalid).is_err());
        }
    }

    #[test]
    fn automatic_preference_requires_owner_form_and_revision() {
        let parse = |body: &str| Operation::parse("/gateway/automatic", body, "token");
        for (action, enabled) in [("on", true), ("off", false)] {
            assert_eq!(
                parse(&format!("csrf=token&automatic={action}&revision=4")),
                Ok(Operation::Automatic {
                    revision: 4,
                    enabled
                })
            );
        }
        for body in [
            "automatic=on&revision=1",
            "csrf=other&automatic=on&revision=1",
            "csrf=token&automatic=true&revision=1",
            "csrf=token&automatic=on",
            "csrf=token&automatic=on&revision=-1",
            "csrf=token&automatic=on&revision=2&automatic=off",
            "csrf=token&automatic=on&revision=1&version=1.2.3",
        ] {
            assert!(parse(body).is_err(), "{body}");
        }
    }

    #[test]
    fn unattended_checks_respect_owner_activity_and_cancellation() -> Result<()> {
        use std::{fs, os::unix::fs::PermissionsExt};
        let tmp = tempfile::tempdir()?;
        let state = tmp.path();
        fs::create_dir(state.join("otbr"))?;
        for dir in [state.to_owned(), state.join("otbr")] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        let forbidden = |_: &str| -> Result<String> { panic!("Unexpected contact with host") };
        let release = |line: &str| {
            assert_eq!(line, "auto-check");
            Ok("available 999.2.1".into())
        };
        futures_lite::future::block_on(async {
            check_once(state, &Cell::new(false), || true, forbidden).await?;
            updates::change(state, 0, true)?;
            check_once(state, &Cell::new(false), || false, forbidden).await?;
            let idle = Cell::new(true);
            check_once(state, &Cell::new(false), || idle.replace(false), release).await?;
            assert!(updates::read(state)?.due(updates::now()));
            let first = Cell::new(true);
            check_once(
                state,
                &Cell::new(false),
                || {
                    if !first.replace(false) {
                        updates::change(state, 1, false).unwrap();
                        updates::change(state, 2, true).unwrap();
                    }
                    true
                },
                release,
            )
            .await?;
            assert!(updates::read(state)?.due(updates::now()));
            check_once(
                state,
                &Cell::new(false),
                || true,
                |line| {
                    if line == "auto-check" {
                        return Ok("available 999.2.1".into());
                    }
                    let digest = line.strip_prefix("auto-install 999.2.1 ").unwrap();
                    assert!(digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()));
                    Ok("accepted".into())
                },
            )
            .await?;
            check_once(state, &Cell::new(false), || true, forbidden).await?;
            let policy = updates::read(state)?;
            assert!(policy.status(updates::now()).contains("999.2.1"));
            Ok(())
        })
    }

    #[test]
    fn scheduled_install_rejects_invalid_or_old_versions_and_handles_failures() -> Result<()> {
        use std::{fs, os::unix::fs::PermissionsExt};
        let tmp = tempfile::tempdir()?;
        let state = tmp.path();
        fs::create_dir(state.join("otbr"))?;
        for dir in [state.to_owned(), state.join("otbr")] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        futures_lite::future::block_on(async {
            for (reply, expected) in [
                ("available 1.2.3-rc", "Couldn’t check"),
                ("available 0.0.0", "Couldn’t check"),
                ("unavailable", "Couldn’t check"),
                ("current", "No newer"),
                ("available 999.0.0", "didn’t complete"),
            ] {
                updates::change(state, updates::read(state)?.revision, true)?;
                check_once(
                    state,
                    &Cell::new(false),
                    || true,
                    move |line| {
                        if line == "auto-check" {
                            return Ok(reply.into());
                        }
                        assert_eq!(reply, "available 999.0.0");
                        Ok("unavailable".into())
                    },
                )
                .await?;
                let policy = updates::read(state)?;
                assert!(policy.status(updates::now()).contains(expected));
                assert!(!policy.due(updates::now()));
                updates::change(state, policy.revision, false)?;
            }
            Ok(())
        })
    }
}
