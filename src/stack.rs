//! Rootless Podman. Only the router's private network namespace needs NET_ADMIN.
//! The native process joins that namespace for IPv6 and mDNS. The dashboard
//! is published separately from the loopback-only router API.
use std::{
    env, fs,
    io::{ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

const OTBR_IMAGE: &str = "docker.io/openthread/border-router@sha256:bf4c90f23032478f2fb39ff78c163e176e29b9bacea9023e2a73625e095f4371";
const ROUTER: &str = "matter-gw-otbr";

// A hung Podman child must not stall a health check or service restart.
fn bounded(program: &str, args: &[&str]) -> Result<Output> {
    let limit = match (program, args.first().copied()) {
        ("podman", Some("run")) => "180s", // Includes the first image download.
        ("podman", Some("stop")) => "20s",
        ("/bin/sh", Some("-ec")) => "35s", // Radio-only startup probe.
        _ => "8s",
    };
    let out = Command::new("timeout")
        .args(["--kill-after=2s", limit, program])
        .args(args)
        .output()
        .context("Install GNU coreutils for bounded gateway commands")?;
    ensure!(
        !matches!(out.status.code(), Some(124 | 137)),
        "{program} {} timed out",
        args[0]
    );
    Ok(out)
}

/// Only pass fixed, read-only commands. The result includes the final Done
/// line. Router output and command parameters must never reach error logs.
pub(crate) fn ot_query(command: &[&str]) -> Result<String> {
    ensure!(!command.is_empty(), "Missing Thread query");
    let output = if crate::container::enabled() {
        bounded("/usr/sbin/ot-ctl", command)?
    } else {
        let mut args = vec!["exec", ROUTER, "ot-ctl"];
        args.extend_from_slice(command);
        bounded("podman", &args)?
    };
    ensure!(output.status.success(), "Could not query the Thread router");
    let text = String::from_utf8(output.stdout)
        .map_err(|_| anyhow::anyhow!("Invalid Thread router response"))?;
    ensure!(
        text.lines().last() == Some("Done"),
        "Incomplete Thread router response"
    );
    Ok(text)
}

pub fn reentered() -> bool {
    env::var_os("MATTER_GW_ENTERED").is_some()
}

fn entered_pid() -> Option<u32> {
    env::var("MATTER_GW_ENTERED")
        .ok()?
        .parse()
        .ok()
        .filter(|pid| *pid > 1)
}

/// Join only the router's network namespace. The executable and the private
/// state directory stay on the host. No host IPv6 routes or listeners change.
pub fn enter_thread_network() -> Result<()> {
    use std::os::unix::process::CommandExt;
    if crate::container::enabled() {
        // The packaged controller and OTBR already share a network namespace.
        return Ok(());
    }
    let data = env::current_dir()?.join("state/otbr");
    let router = Container::load(&data)?.require_running()?;
    let pid: u32 = run(
        "podman",
        &["inspect", "--format", "{{.State.Pid}}", &router.id],
    )?
    .parse()
    .context("Invalid router process ID")?;
    ensure!(pid > 1, "Thread router is down");
    let net = format!("/proc/{pid}/ns/net");
    if fs::read_link("/proc/self/ns/net")? == fs::read_link(&net)? {
        ensure!(
            !reentered() || entered_pid() == Some(pid),
            "The Thread router restarted during namespace entry. Retry the command."
        );
        return Ok(());
    }
    ensure!(
        !reentered(),
        "The router changed network namespaces. Retry after checking status."
    );
    let error = Command::new("podman")
        .args(["unshare", "nsenter", &format!("--net={net}"), "--"])
        .arg(env::current_exe()?)
        .args(env::args_os().skip(1))
        .env("MATTER_GW_ENTERED", pid.to_string())
        .exec();
    Err(error).context("Cannot enter the Thread router's network namespace")
}

struct RouterWatch {
    namespace: PathBuf,
    missed: bool,
}

impl RouterWatch {
    fn exited(&mut self, observed: std::io::Result<PathBuf>) -> bool {
        let missing = match observed {
            // A reused PID in another namespace isn't our router.
            Ok(net) => net != self.namespace,
            Err(e) => e.kind() == ErrorKind::NotFound,
        };
        let confirmed = missing && self.missed;
        self.missed = missing;
        confirmed
    }
}

/// The controller keeps the old network namespace alive even if OTBR exits.
/// Check the verified container PID independently of slower health queries.
/// If /proc is inaccessible, leave recovery to those regular health checks.
pub(crate) async fn watch_router_exit() -> Result<()> {
    let (Some(pid), Ok(namespace)) = (entered_pid(), fs::read_link("/proc/self/ns/net")) else {
        return futures_lite::future::pending().await;
    };
    let path = format!("/proc/{pid}/ns/net");
    let mut watch = RouterWatch {
        namespace,
        missed: false,
    };
    loop {
        async_io::Timer::after(std::time::Duration::from_secs(1)).await;
        if watch.exited(fs::read_link(&path)) {
            bail!("Thread border router exited or changed network namespaces");
        }
    }
}

pub fn srp_running() -> Result<bool> {
    Ok(ot_query(&["srp", "server", "state"])?.lines().next() == Some("running"))
}

pub fn thread_services() -> Result<String> {
    ot_query(&["srp", "server", "service"])
}

fn supported_radio(p: &Path) -> bool {
    p.file_name().is_some_and(|s| {
        s.as_encoded_bytes()
            .starts_with(b"usb-SMLIGHT_SMLIGHT_SLZB-07_")
    })
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum Setup {
    Missing,
    Multiple,
    Access,
    Detected,
    Tunnel,
    Recovery,
}

// Inspect the links without opening the serial port, which could reset a radio.
fn count_radios(dir: &Path) -> std::io::Result<usize> {
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(0),
        other => other?,
    };
    let mut count = 0;
    for entry in entries {
        if supported_radio(&entry?.path()) {
            count += 1;
        }
    }
    Ok(count)
}

fn visible_radios() -> std::io::Result<usize> {
    if crate::container::enabled() {
        return Path::new("/dev/slzb07").try_exists().map(usize::from);
    }
    count_radios(Path::new("/dev/serial/by-id"))
}

pub(crate) fn has_local_state() -> bool {
    // A broken link, inaccessible folder or incomplete transfer needs review.
    !matches!(fs::symlink_metadata("state"), Err(e) if e.kind() == ErrorKind::NotFound)
}

pub(crate) fn setup_status() -> Setup {
    match visible_radios() {
        Ok(0) => Setup::Missing,
        Ok(1) if radio().is_ok() => Setup::Detected,
        Ok(1) | Err(_) => Setup::Access,
        Ok(_) => Setup::Multiple,
    }
}

pub(crate) fn service_status() -> Setup {
    let status = setup_status();
    if status == Setup::Detected && accessible_device(Path::new("/dev/net/tun")).is_err() {
        Setup::Tunnel
    } else {
        status
    }
}

fn select_radio(paths: impl Iterator<Item = PathBuf>) -> Result<PathBuf> {
    let mut matches = paths.filter(|p| supported_radio(p));
    let port = matches
        .next()
        .context("No standard SMLIGHT SLZB-07 found in /dev/serial/by-id")?;
    ensure!(
        matches.next().is_none(),
        "Multiple SLZB-07 sticks detected. Plug in only the intended one."
    );
    Ok(port)
}

pub fn radio() -> Result<PathBuf> {
    let port = if crate::container::enabled() {
        PathBuf::from("/dev/slzb07")
    } else {
        let entries =
            fs::read_dir("/dev/serial/by-id").context("Check that the SLZB-07 is plugged in")?;
        let paths = entries
            .map(|e| e.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        select_radio(paths.into_iter())?
    };
    accessible_device(&port).context("Check SLZB-07 serial permissions or the dialout group.")?;
    Ok(port)
}

fn accessible_device(port: &Path) -> Result<()> {
    ensure!(
        port.metadata()?.file_type().is_char_device(),
        "Invalid character device"
    );
    // Account for ACLs without opening the serial port, which can reset a running radio.
    for access in ["-r", "-w"] {
        ensure!(
            bounded(
                "test",
                &[access, port.to_str().context("Invalid device path")?]
            )?
            .status
            .success(),
            "Need read/write access to the device."
        );
    }
    Ok(())
}

fn run(program: &str, args: &[&str]) -> Result<String> {
    let output = bounded(program, args)?;
    ensure!(
        output.status.success(),
        "{program} {} failed ({}): {}",
        args[0],
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn private_dir(path: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            ensure!(
                path.symlink_metadata()?.is_dir(),
                "Expected a directory at {}",
                path.display()
            );
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

struct Container {
    id: String,
    running: bool,
    listen: crate::listen::Config,
}

impl Container {
    fn verify(info: &Value, data: &Path) -> Result<Self> {
        let bound = info["Mounts"].as_array().is_some_and(|mounts| {
            mounts.iter().any(|m| {
                m["Type"] == "bind"
                    && m["RW"] == true
                    && m["Destination"] == "/data"
                    && m["Source"]
                        .as_str()
                        .is_some_and(|src| Path::new(src) == data)
            })
        });
        ensure!(
            info["Name"] == ROUTER && info["Config"]["Labels"]["io.matter-gw"] == "otbr" && bound,
            "Refusing to manage {ROUTER}. Its label or /data mount does not match this workspace."
        );
        ensure!(
            info["ImageName"] == OTBR_IMAGE,
            "Unexpected border router image"
        );
        let ports = &info["HostConfig"]["PortBindings"];
        let labels = &info["Config"]["Labels"];
        let mode = match labels["io.matterscout.listen"].as_str() {
            Some("all") => crate::listen::Mode::All,
            None | Some("local") => crate::listen::Mode::Local,
            _ => bail!("Unknown dashboard binding"),
        };
        let port = labels["io.matterscout.port"]
            .as_str()
            .unwrap_or("5580")
            .parse()?;
        let listen = crate::listen::Config::new(mode, port)?;
        let mut expected = serde_json::json!({
            "5580/tcp":[{"HostIp":if port == 5580 { mode.address() } else { "127.0.0.1" }, "HostPort":"5580"}],
            "8081/tcp":[{"HostIp":"127.0.0.1", "HostPort":"8081"}]
        });
        if port != 5580 {
            expected["5581/tcp"] =
                serde_json::json!([{"HostIp":mode.address(), "HostPort":port.to_string()}]);
        }
        ensure!(*ports == expected, "Unexpected gateway port bindings");
        ensure!(
            info["HostConfig"]["NetworkMode"]
                .as_str()
                .and_then(|m| m.split(':').next())
                == Some("slirp4netns"),
            "Expected the gateway's private slirp4netns network"
        );
        Ok(Self {
            listen,
            id: info["Id"].as_str().context("Missing container ID")?.into(),
            running: info["State"]["Running"]
                .as_bool()
                .context("Missing container status")?,
        })
    }

    fn inspect(data: &Path) -> Result<Option<Self>> {
        let result = bounded("podman", &["container", "exists", ROUTER])
            .context("Install Podman to manage the gateway")?;
        match result.status.code() {
            Some(1) => return Ok(None),
            Some(0) => {}
            _ => bail!("Could not check {ROUTER} with Podman"),
        }
        Self::load(data).map(Some)
    }

    // A read-only status check needs only one bounded inspection. Reserve
    // the extra existence check for operations that allow a missing router.
    fn load(data: &Path) -> Result<Self> {
        let info: Value = serde_json::from_str(&run("podman", &["container", "inspect", ROUTER])?)?;
        Self::verify(&info[0], data)
    }

    fn require_running(self) -> Result<Self> {
        ensure!(
            self.running,
            "Start this workspace's Thread router with matter-gw up"
        );
        Ok(self)
    }

    fn remove(self) -> Result<()> {
        self.remove_with(|args| run("podman", args).map(|_| ()))
    }

    fn remove_with(self, mut command: impl FnMut(&[&str]) -> Result<()>) -> Result<()> {
        // A group shutdown can lose conmon's exit status even though the
        // router has already stopped. Ordinary rm will refuse a running
        // container. Success (including already absent) confirms cleanup.
        // Both calls use the original verified ID, never a reused name.
        let stop = if self.running {
            command(&["stop", &self.id])
        } else {
            Ok(())
        };
        match command(&["rm", "--ignore", &self.id]) {
            Ok(()) => Ok(()),
            Err(error) => {
                stop.context("Could not stop the Thread router")?;
                Err(error).context("Could not remove the stopped Thread router")
            }
        }
    }
}

fn workspace() -> Result<PathBuf> {
    if crate::container::enabled() {
        crate::container::check_runtime()?;
        return Ok(PathBuf::from("/work/state"));
    }
    let uid = run("id", &["-u"])?;
    ensure!(uid != "0", "Run the gateway as your regular Linux user");
    let state = env::current_dir()?.join("state");
    match state.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        meta => {
            let meta = meta?;
            ensure!(
                meta.is_dir() && meta.uid().to_string() == uid,
                "Expected a gateway state directory owned by the current user"
            );
        }
    }
    Ok(state)
}

// The pinned image creates thread/ with 0755 inside two private ancestors.
// Reject symlinks, foreign owners and writable-by-others directories at every
// level. A leftover temporary settings file is not a usable Thread backup.
pub(crate) fn check_thread_files(state: &Path, require_saved: bool) -> Result<()> {
    let otbr = state.join("otbr");
    let thread = otbr.join("thread");
    let uid = state.symlink_metadata()?.uid();
    for (path, unsafe_bits) in [(state, 0o077), (&otbr, 0o077), (&thread, 0o022)] {
        let m = path
            .symlink_metadata()
            .with_context(|| format!("Missing {}", path.display()))?;
        ensure!(
            m.is_dir() && m.uid() == uid && m.mode() & unsafe_bits == 0,
            "Expected a private gateway directory at {}",
            path.display()
        );
    }
    let mut saved = false;
    for entry in fs::read_dir(&thread)? {
        let entry = entry?;
        let name = entry.file_name();
        let temporary = name.as_encoded_bytes().ends_with(b"-tmp.data");
        let m = match entry.metadata() {
            // A running router can rename a transaction while we inspect it.
            Err(e) if temporary && e.kind() == ErrorKind::NotFound => continue,
            result => result?,
        };
        ensure!(
            m.is_file()
                && m.uid() == uid
                && m.mode() & 0o077 == 0
                && name.as_encoded_bytes().ends_with(b".data"),
            "Unexpected file or permissions in the Thread settings directory"
        );
        saved |= m.len() > 0 && !temporary;
    }
    ensure!(
        !require_saved || saved,
        "Saved Thread settings missing or empty. Restore the matching backup."
    );
    Ok(())
}

fn check_fresh(state: &Path) -> Result<()> {
    check_thread_files(state, false)?;
    for (dir, only) in [(state.to_owned(), "otbr"), (state.join("otbr"), "thread")] {
        for entry in fs::read_dir(dir)? {
            ensure!(
                entry?.file_name() == only,
                "Initialization requires a fresh workspace. Restore existing Thread settings instead."
            );
        }
    }
    Ok(())
}

pub fn verify_running() -> Result<()> {
    if crate::container::enabled() {
        return crate::container::check_runtime();
    }
    Container::load(&workspace()?.join("otbr"))?.require_running()?;
    Ok(())
}

pub fn verify_init() -> Result<()> {
    let state = workspace()?;
    if crate::container::enabled() {
        crate::container::require_pending(&state)?;
        return check_thread_files(&state, false);
    }
    Container::load(&state.join("otbr"))?.require_running()?;
    check_fresh(&state)
}

pub fn validate_service_state() -> Result<()> {
    check_saved_state(&workspace()?)
}

pub(crate) fn check_saved_state(state: &Path) -> Result<()> {
    check_thread_files(state, true)?;
    let uid = state.symlink_metadata()?.uid();
    let native = state.join("native");
    let dir = native
        .symlink_metadata()
        .context("Missing native controller directory")?;
    ensure!(
        dir.is_dir() && dir.uid() == uid && dir.mode() & 0o777 == 0o700,
        "Expected a private native controller directory"
    );
    let file = native
        .join("identity.bin")
        .symlink_metadata()
        .context("Missing controller identity")?;
    ensure!(
        file.is_file() && file.uid() == uid && file.len() > 0 && file.mode() & 0o7777 == 0o600,
        "Expected a private saved controller identity"
    );
    Ok(())
}

// Use the pinned router itself to ask which settings name the RCP selects.
// Before s6 starts, /var/lib/thread must be absent. Keep the scratch files
// in the disposable container, entirely separate from the saved /data.
// The native launcher uses the same probe in a radio-only container.
const PROBE: &str = r#"
set -eu
umask 077
test -c /dev/slzb07
test ! -e /var/lib/thread && test ! -L /var/lib/thread || exit 1
probe=$(mktemp -d)
ln -sT "$probe" /var/lib/thread
trap 'unlink /var/lib/thread; rm -f -- "$probe"/*.data; rmdir -- "$probe"' EXIT
timeout -k 2s 25s /usr/sbin/otbr-agent --auto-attach=0 --radio-version \
    --vendor-name MatterScout --model-name Gateway -B lo -s -d3 "$OT_RCP_DEVICE" >/dev/null 2>&1
find "$probe" -mindepth 1 -maxdepth 1 -type f -printf '%f\n'
"#;
const DEVICE: &str = "OT_RCP_DEVICE=spinel+hdlc+uart:///dev/slzb07?uart-baudrate=460800&uart-flow-control&uart-exclusive";

pub(crate) fn probe_radio(port: Option<&Path>) -> Result<String> {
    let response = if let Some(path) = port {
        bounded(
            "podman",
            &[
                "run",
                "--rm",
                "--network=none",
                "--log-driver=none",
                "--http-proxy=false",
                "--security-opt=no-new-privileges",
                "--cap-drop=all",
                "--group-add",
                "keep-groups",
                &format!("--device={}:/dev/slzb07", path.display()),
                "-e",
                DEVICE,
                "--entrypoint",
                "/bin/sh",
                OTBR_IMAGE,
                "-ec",
                PROBE,
            ],
        )?
    } else {
        ensure!(crate::container::enabled(), "Expected a managed gateway");
        bounded("/bin/sh", &["-ec", PROBE])?
    };
    // No diagnostic here should contain serial numbers or settings names.
    ensure!(
        response.status.success(),
        "Cannot identify the restored gateway's radio. Check the SLZB-07, its firmware and serial permissions."
    );
    String::from_utf8(response.stdout).map_err(|_| anyhow::anyhow!("Invalid radio response"))
}

/// Keep the running namespace intact so existing native clients stay connected.
/// A stopped container may reference an old USB node. Recreate only that
/// container, using the same private Thread state and the current serial path.
fn start(existing: bool) -> Result<Container> {
    let state = workspace()?;
    let port = radio()?;
    let otbr = state.join("otbr");
    let router = Container::inspect(&otbr)?;
    if existing {
        check_thread_files(&state, true)?;
    } else {
        private_dir(&state)?;
        private_dir(&otbr)?;
    }
    let listen = crate::listen::Config::read(&state)?;
    crate::listen::check_native_port(listen.port)?;
    if let Some(r) = router {
        if r.running {
            ensure!(
                r.listen == listen,
                "Dashboard access changed. Stop the controller, run matter-gw down, then restart."
            );
            return Ok(r);
        }
        r.remove()?;
    }
    crate::native::transfer::radio::prepare(&state, || probe_radio(Some(&port)))?;
    let mode = format!("io.matterscout.listen={}", listen.mode.name());
    let port_label = format!("io.matterscout.port={}", listen.port);
    let serial = format!("--device={}:/dev/slzb07", port.display());
    let mount = format!("{}:/data", otbr.display());
    let extra = format!("{}:{}:5581", listen.mode.address(), listen.port);
    let primary = if listen.port == 5580 && listen.mode == crate::listen::Mode::All {
        "0.0.0.0:5580:5580"
    } else {
        "127.0.0.1:5580:5580"
    };
    let mut args = vec![
        "run",
        "--name",
        ROUTER,
        "--label",
        "io.matter-gw=otbr",
        "-d",
        "--network=slirp4netns:cidr=10.0.2.0/24,enable_ipv6=true,port_handler=slirp4netns",
        "--label",
        &mode,
        "--label",
        &port_label,
        "-p",
        primary,
        "-p",
        "127.0.0.1:8081:8081",
        "--cap-add",
        "NET_ADMIN,NET_RAW",
        "--sysctl",
        "net.ipv6.conf.all.forwarding=1",
        "--group-add",
        "keep-groups",
        &serial,
        "--device=/dev/net/tun",
        "-v",
        &mount,
        "-e",
        "OT_REST_LISTEN_ADDR=10.0.2.100",
        "-e",
        "OT_INFRA_IF=tap0",
        "-e",
        DEVICE,
        "-e",
        "OT_LOG_LEVEL=4",
    ];
    if listen.port != 5580 {
        args.extend(["-p", &extra]);
    }
    args.push(OTBR_IMAGE);
    let id = run("podman", &args).context(
        "Could not launch the border router. Check crun, slirp4netns and gateway ports.",
    )?;
    Container::inspect(&otbr)?
        .filter(|r| r.running && r.id == id && r.listen == listen)
        .context("The expected router did not start. Check podman logs matter-gw-otbr")
}

pub fn up(prepare_thread: impl FnOnce() -> Result<bool>) -> Result<bool> {
    start(false)?;
    prepare_thread()
}

// ExecStopPost also runs after a failed start. Record the exact verified
// container for this invocation only after the startup checks have succeeded.
fn service_marker() -> Result<Option<PathBuf>> {
    let Some(dir) = env::var_os("RUNTIME_DIRECTORY") else {
        return Ok(None); // Foreground serve outside the systemd user unit.
    };
    let id = env::var("INVOCATION_ID").context("Missing systemd invocation ID")?;
    invocation_path(Path::new(&dir), &id).map(Some)
}

fn invocation_path(dir: &Path, id: &str) -> Result<PathBuf> {
    ensure!(
        dir.is_absolute()
            && dir.ends_with("matter-gw")
            && id.len() == 32
            && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid systemd runtime directory or invocation"
    );
    Ok(dir.join(format!("router-{id}")))
}

pub fn start_service() -> Result<()> {
    let marker = service_marker()?;
    let router = start(true)?;
    if let Some(path) = marker {
        fs::File::create_new(path)?.write_all(router.id.as_bytes())?;
    }
    Ok(())
}

pub fn service_down() -> Result<()> {
    let Some(marker) = service_marker()? else {
        return Ok(());
    };
    let id = match fs::read_to_string(&marker) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    let state = workspace()?;
    check_saved_state(&state)?;
    let _guard = shutdown_guard(&state.join("native"))?.context("Missing controller directory")?;
    if let Some(router) = Container::inspect(&state.join("otbr"))? {
        ensure!(
            router.id == id,
            "The router has changed since this service started. Leaving it running."
        );
        router.remove()?;
    }
    fs::remove_file(marker)?;
    Ok(())
}

/// Offline exports hold the native controller lock while checking the
/// independently managed border router. Never stop another process here.
pub(crate) fn require_offline_router() -> Result<()> {
    let data = env::current_dir()?.join("state/otbr");
    ensure!(
        Container::inspect(&data)?.is_none_or(|router| !router.running),
        "Stop the border router with matter-gw down before exporting."
    );
    Ok(())
}

pub fn down() -> Result<()> {
    let state = workspace()?;
    let _guard = shutdown_guard(&state.join("native"))?;
    if let Some(router) = Container::inspect(&state.join("otbr"))? {
        router.remove()?;
    }
    Ok(())
}

/// Hold the same directory lock as the controller until the router stops.
/// In particular, a second service failing to start must not take down the
/// first service's router through its ExecStopPost hook.
fn shutdown_guard(dir: &Path) -> Result<Option<fs::File>> {
    match dir.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        result => ensure!(result?.is_dir(), "Expected a native controller directory"),
    }
    let lock = fs::File::open(dir)?;
    lock.try_lock().context(
        "The gateway is using Thread. Stop the running controller or listener before down.",
    )?;
    Ok(Some(lock))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn router_exit_needs_two_consecutive_missing_or_replaced_observations() {
        let mut watch = RouterWatch {
            namespace: "net:[100]".into(),
            missed: false,
        };
        let missing = || Err(ErrorKind::NotFound.into());
        assert!(!watch.exited(missing()));
        assert!(!watch.exited(Ok("net:[100]".into())));
        assert!(!watch.exited(missing()));
        assert!(!watch.exited(Err(ErrorKind::PermissionDenied.into())));
        assert!(!watch.exited(Err(ErrorKind::Interrupted.into())));
        assert!(!watch.exited(missing()));
        assert!(watch.exited(missing()));
        assert!(!watch.exited(Ok("net:[100]".into())));
        assert!(!watch.exited(Ok("net:[200]".into())));
        assert!(watch.exited(Ok("net:[200]".into())));
    }

    #[test]
    fn cleanup_checks_the_verified_id_even_if_stop_loses_the_exit_status() {
        let container = || Container {
            listen: crate::listen::Config::default(),
            id: "fixture-id".into(),
            running: true,
        };
        let mut calls = Vec::new();
        container()
            .remove_with(|args| {
                calls.push(args.join(" "));
                ensure!(args[0] != "stop", "Lost conmon exit status");
                Ok(())
            })
            .unwrap();
        assert_eq!(calls, ["stop fixture-id", "rm --ignore fixture-id"]);
        assert!(container().remove_with(|_| bail!("Still running")).is_err());
        assert!(
            container()
                .remove_with(|args| {
                    ensure!(args[0] == "stop", "Remove failed");
                    Ok(())
                })
                .is_err()
        );
        Container {
            running: false,
            ..container()
        }
        .remove_with(|args| {
            assert_eq!(args, ["rm", "--ignore", "fixture-id"]);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn shutdown_respects_controller_lock_and_fresh_install() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let native = dir.path().join("native");
        assert!(shutdown_guard(&native)?.is_none());
        fs::create_dir(&native)?;
        let active = fs::File::open(&native)?;
        active.try_lock()?;
        assert!(shutdown_guard(&native).is_err());
        drop(active);
        let guard = shutdown_guard(&native)?.unwrap();
        assert!(fs::File::open(&native)?.try_lock().is_err());
        drop(guard);
        fs::File::open(native)?.try_lock()?;
        Ok(())
    }

    #[test]
    fn setup_counts_only_supported_radio_names_without_opening_ports() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("by-id");
        assert_eq!(count_radios(&dir)?, 0);
        fs::create_dir(&dir)?;
        for (name, count) in [
            ("usb-other", 0),
            ("usb-SMLIGHT_SMLIGHT_SLZB-07Mg24_sample", 0),
            ("usb-SMLIGHT_SMLIGHT_SLZB-07_first", 1),
            ("usb-SMLIGHT_SMLIGHT_SLZB-07_second", 2),
        ] {
            // A dangling link is a visible but unusable radio, not an
            // invitation to silently ignore it and select another stick.
            std::os::unix::fs::symlink("unavailable", dir.join(name))?;
            assert_eq!(count_radios(&dir)?, count);
        }
        let invalid = tmp.path().join("invalid");
        fs::write(&invalid, "")?;
        assert!(count_radios(&invalid).is_err());
        Ok(())
    }

    #[test]
    fn requires_one_base_model() {
        let base = PathBuf::from("usb-SMLIGHT_SMLIGHT_SLZB-07_abc-if00-port0");
        let other = PathBuf::from("usb-SMLIGHT_SMLIGHT_SLZB-07Mg24_abc-if00-port0");
        assert!(select_radio([other.clone()].into_iter()).is_err());
        assert_eq!(
            select_radio([base.clone(), other].into_iter()).unwrap(),
            base
        );
        assert!(select_radio([base.clone(), base].into_iter()).is_err());
    }

    #[test]
    fn accepts_only_this_workspaces_private_router() {
        let mut info = json!({
            "Name": ROUTER, "Id": "1234", "State":{"Running":true},
            "ImageName": OTBR_IMAGE,
            "HostConfig":{"NetworkMode":"slirp4netns","PortBindings":{
                "5580/tcp":[{"HostIp":"127.0.0.1","HostPort":"5580"}],
                "8081/tcp":[{"HostIp":"127.0.0.1","HostPort":"8081"}]
            }},
            "Config":{"Labels":{"io.matter-gw":"otbr"}},
            "Mounts":[{"Type":"bind","Source":"/a/state/otbr","Destination":"/data","RW":true}]
        });
        let data = Path::new("/a/state/otbr");
        assert!(
            Container::verify(&info, data)
                .unwrap()
                .require_running()
                .is_ok()
        );
        assert!(Container::verify(&info, Path::new("/b/state/otbr")).is_err());
        info["HostConfig"]["PortBindings"]["5580/tcp"][0]["HostIp"] = json!("0.0.0.0");
        assert!(Container::verify(&info, data).is_err());
        info["Config"]["Labels"]["io.matterscout.listen"] = json!("all");
        assert_eq!(
            Container::verify(&info, data).unwrap().listen,
            crate::listen::Config::default()
        );
        info["State"]["Running"] = json!(false);
        assert!(
            Container::verify(&info, data)
                .unwrap()
                .require_running()
                .is_err()
        );
        for (pointer, other) in [
            ("/Name", "other"),
            ("/ImageName", "other"),
            ("/Config/Labels/io.matter-gw", "other"),
            ("/HostConfig/NetworkMode", "host"),
            ("/HostConfig/PortBindings/8081~1tcp/0/HostIp", "0.0.0.0"),
            ("/HostConfig/PortBindings/5580~1tcp/0/HostPort", "9999"),
            ("/Mounts/0/Type", "volume"),
            ("/Mounts/0/RW", "false"),
            ("/Mounts/0/Destination", "/elsewhere"),
        ] {
            let mut conflicting = info.clone();
            *conflicting.pointer_mut(pointer).unwrap() = json!(other);
            assert!(Container::verify(&conflicting, data).is_err(), "{pointer}");
        }
    }

    #[test]
    fn initialization_is_exclusive_to_a_fresh_gateway() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("state");
        private_dir(&state)?;
        private_dir(&state.join("otbr"))?;
        assert!(check_fresh(&state).is_err());
        private_dir(&state.join("otbr/thread"))?;
        check_fresh(&state)?;
        let rules = state.join("rules.json");
        fs::write(&rules, b"[]")?;
        assert!(check_fresh(&state).is_err());
        fs::remove_file(rules)?;
        private_dir(&state.join("native"))?;
        assert!(check_fresh(&state).is_err());
        Ok(())
    }

    #[test]
    fn service_needs_real_private_thread_settings() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("state");
        let thread = state.join("otbr/thread");
        for path in [&state, &state.join("otbr"), &thread] {
            private_dir(path)?;
        }
        fs::set_permissions(&thread, fs::Permissions::from_mode(0o755))?;
        assert!(check_thread_files(&state, true).is_err());
        let file = thread.join("0_abc.data");
        let tmp = thread.join("0_abc-tmp.data");
        fs::write(&tmp, b"fixture")?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        assert!(check_thread_files(&state, true).is_err());
        fs::rename(&tmp, &file)?;
        check_thread_files(&state, true)?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644))?;
        assert!(check_thread_files(&state, true).is_err());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
        fs::write(&file, [])?;
        assert!(check_thread_files(&state, true).is_err());
        fs::remove_file(&file)?;
        std::os::unix::fs::symlink(root.path(), &file)?;
        assert!(check_thread_files(&state, true).is_err());
        Ok(())
    }

    #[test]
    fn service_cannot_replace_a_missing_or_insecure_identity() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("state");
        let thread = state.join("otbr/thread");
        let native = state.join("native");
        for path in [&state, &state.join("otbr"), &thread, &native] {
            private_dir(path)?;
        }
        let settings = thread.join("0_abc.data");
        fs::write(&settings, b"fixture")?;
        fs::set_permissions(&settings, fs::Permissions::from_mode(0o600))?;
        let identity = native.join("identity.bin");
        assert!(check_saved_state(&state).is_err());
        assert!(!identity.exists());
        fs::write(&identity, b"fixture")?;
        fs::set_permissions(&identity, fs::Permissions::from_mode(0o600))?;
        check_saved_state(&state)?;
        fs::set_permissions(&identity, fs::Permissions::from_mode(0o640))?;
        assert!(check_saved_state(&state).is_err());
        fs::remove_file(&identity)?;
        std::os::unix::fs::symlink(settings, &identity)?;
        assert!(check_saved_state(&state).is_err());
        Ok(())
    }

    #[test]
    fn cleanup_is_scoped_to_one_service_invocation() -> Result<()> {
        let dir = Path::new("/run/user/1000/matter-gw");
        let first = "a".repeat(32);
        let second = "b".repeat(32);
        assert_ne!(
            invocation_path(dir, &first)?,
            invocation_path(dir, &second)?
        );
        assert!(invocation_path(dir, "../other").is_err());
        assert!(invocation_path(Path::new("."), &first).is_err());
        Ok(())
    }
}
