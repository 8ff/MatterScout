//! Signed-in browser operations that never enter the rules or MCP interfaces.
use super::*;
use crate::native::{
    auth,
    dashboard::gateway::{self as panel, ResultPage},
    registry,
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
    let mut components = value.split('.');
    (0..3).all(|_| {
        components.next().is_some_and(|s| {
            !s.is_empty()
                && s.len() <= 9
                && s.bytes().all(|b| b.is_ascii_digit())
                && (s == "0" || !s.starts_with('0'))
        })
    }) && components.next().is_none()
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Operation {
    Scan,
    Status,
    Check,
    Install(String),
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
        let stopping = self == Self::Stop;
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
            if matches!(outcome, ResultPage::Stopping) {
                gate.saved.set(None);
            } else {
                gate.moving.set(None);
            }
        }
        let status = if matches!(outcome, ResultPage::Problem(_)) {
            "422 Unprocessable Content"
        } else {
            "200 OK"
        };
        themed_response(status, "", &panel::render(theme, csrf, outcome), theme)
    }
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
}
