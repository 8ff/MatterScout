// SPDX-License-Identifier: GPL-3.0-or-later

mod actions;
mod ble;
mod container;
mod discovery;
mod listen;
mod native;
mod router;
mod rules;
mod stack;

use std::{
    fs::TryLockError,
    process::ExitCode,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use router::Router;

#[derive(Parser)]
#[command(version, about = "MatterScout · Local control for Matter over Thread")]
struct Cli {
    #[command(subcommand)]
    command: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    #[command(flatten)]
    Devices(native::Command),
    /// Open the setup dashboard or resume a configured native gateway in this directory.
    Start,
    /// Update the standalone binary installed by get.sh from GitHub Releases.
    Update {
        /// Report whether a newer stable version is available without installing it.
        #[arg(long)]
        check: bool,
    },
    /// Save a passphrase-encrypted backup of this gateway.
    Export(native::transfer::Export),
    /// Restore an encrypted backup into an empty gateway directory.
    Import(native::transfer::Import),
    /// Status page used by the host while a previously installed radio is missing.
    #[command(hide = true)]
    RadioWait {
        #[arg(long)]
        loopback: bool,
    },
    /// Resume the saved Thread network and verify the border router.
    Up,
    /// Start the router and run the dashboard and rules using existing state only.
    Serve,
    /// Image entrypoint. Validate persisted state before starting OTBR.
    #[command(hide = true)]
    ContainerPrepare,
    /// Supervised in the same network namespace as the border router.
    #[command(hide = true)]
    ContainerStart,
    /// Expose device discovery and rule editing on MCP stdio for a local AI client.
    Mcp,
    /// Show or set dashboard access on the next gateway start.
    Listen {
        mode: Option<listen::Mode>,
        #[arg(requires = "mode")]
        port: Option<u16>,
    },
    /// Sign in a browser or manage agent keys for the local HTTP server.
    #[command(subcommand)]
    Auth(native::auth::Command),
    /// Check an offline backup or stopped installation without starting the radio.
    CheckState,
    /// Release only the router associated with this systemd invocation.
    #[command(hide = true)]
    ServiceDown,
    /// Decode one label in a separate, resource-limited process.
    #[command(hide = true)]
    DecodeQr,
    /// List and preview local rules, and manage button and motion controls.
    #[command(subcommand)]
    Rule(actions::RuleCommand),
    /// Stop the Thread router after exiting the controller. Keeps all saved state.
    Down,
    /// Form a separate Thread network once, on an empty gateway.
    Init {
        #[arg(default_value = "MatterScout")]
        name: String,
    },
    /// Show the USB device, Thread role and paired devices.
    Status,
    /// Listen for unpaired Matter devices over local Bluetooth.
    Scan,
    /// Show nearby border routers and open pairing windows on the host LAN.
    Lan,
}

#[derive(Clone, Copy, ValueEnum)]
enum PowerState {
    On,
    Off,
}

fn main() -> Result<ExitCode> {
    let router = Router::new();
    let action = Cli::parse().command.unwrap_or(Action::Start);
    if matches!(action, Action::Update { .. }) {
        ensure!(
            !container::enabled(),
            "Run matterscout update on the gateway host."
        );
    }
    if container::enabled()
        && !matches!(
            action,
            Action::Devices(native::Command::Check)
                | Action::DecodeQr
                | Action::Start
                | Action::RadioWait { .. }
                | Action::Import(_)
        )
    {
        container::check_runtime()?;
        if !matches!(action, Action::ContainerPrepare | Action::ContainerStart) {
            container::check_ready()?;
        }
        ensure!(
            !matches!(
                action,
                Action::Up
                    | Action::Down
                    | Action::Serve
                    | Action::ServiceDown
                    | Action::Init { .. }
                    | Action::Devices(native::Command::Run { .. })
            ),
            "Manage the packaged gateway with the MatterScout user service"
        );
    }
    match action {
        Action::Devices(cmd) => cmd.execute(),
        Action::Update { check } => update_binary(check),
        Action::Export(args) => args.run(),
        Action::Import(args) => args.run(),
        Action::Start => {
            // A bare launch never initializes the radio or replaces a lost identity.
            // Re-enter exactly as serve does after switching network namespaces.
            if !container::enabled() && (stack::reentered() || stack::has_local_state()) {
                return serve(&router, true);
            }
            native::demo::run()
        }
        Action::RadioWait { loopback } => native::demo::waiting(loopback),
        Action::Serve => return serve(&router, false),
        Action::ContainerPrepare => container::prepare(),
        Action::ContainerStart => container::start(&router),
        Action::Mcp => native::mcp::serve(),
        Action::Auth(cmd) => cmd.execute(),
        Action::Listen { mode, port } => listen::command(mode, port),
        Action::CheckState => {
            stack::validate_service_state()?;
            native::check_state()
        }
        Action::ServiceDown => stack::service_down(),
        Action::DecodeQr => return Ok(native::decode_worker()),
        Action::Up => {
            let configured = stack::up(|| {
                wait_for(|| router.state())?;
                prepare_mesh(&router)
            })?;
            if configured {
                println!("{}", router.status()?);
            } else {
                stack::verify_init()
                    .context("No saved Thread dataset for this radio. Check the transferred state before proceeding.")?;
                println!("No Thread network saved. Run matter-gw init once to create one.");
            }
            Ok(())
        }
        Action::Rule(cmd) => cmd.execute(),
        Action::Down => stack::down(),
        Action::Init { name } => {
            router.create(&name)?;
            println!("Starting independent Thread network {name}…");
            ensure!(
                prepare_mesh(&router)?,
                "Missing Thread dataset after initialization"
            );
            println!("{}", router.status()?);
            Ok(())
        }
        Action::Status => {
            stack::radio()?;
            // The native by-id path contains the stick's unique serial number.
            println!("SLZB-07  USB access confirmed");
            stack::verify_running()?;
            println!("{}", router.status()?);
            router.check()?;
            check_registration()?;
            println!("Thread service registration running");
            native::Command::Nodes.execute()
        }
        Action::Scan => ble::scan(),
        Action::Lan => discovery::scan(),
    }?;
    Ok(ExitCode::SUCCESS)
}

fn standalone() -> bool {
    std::env::var_os("HOME")
        .map(|home| std::path::PathBuf::from(home).join(".local/bin/matter-gw"))
        .is_some_and(|link| {
            link.is_symlink()
                && link
                    .canonicalize()
                    .is_ok_and(|p| std::env::current_exe().is_ok_and(|exe| exe == p))
        })
}

fn update_binary(check: bool) -> Result<()> {
    ensure!(
        standalone(),
        "Only the standalone binary installed by get.sh can self-update. For a managed gateway, use matterscout update."
    );
    let status = std::process::Command::new("sh")
        .args([
            "-c",
            include_str!("../get.sh"),
            "get.sh",
            if check {
                "--check-from"
            } else {
                "--update-from"
            },
            env!("CARGO_PKG_VERSION"),
        ])
        .status()
        .context("Cannot run the built-in updater")?;
    ensure!(
        status.success(),
        "Could not complete the standalone update request."
    );
    Ok(())
}

fn serve(router: &Router, interactive: bool) -> Result<ExitCode> {
    // enter_thread_network re-execs this command after switching network
    // namespaces. Only the initial process can use the host's loopback API.
    if !stack::reentered() {
        // Do not present a broken restore as a new installation. Recheck
        // the saved identity after a potentially long wait for the radio.
        loop {
            if let Err(e) = stack::validate_service_state().and_then(|_| {
                retry_store_lock(native::validate_service_store, Duration::from_millis(250))
            }) {
                eprintln!("Cannot start from the saved gateway state. {e:#}");
                if interactive {
                    native::demo::recovery()?;
                }
                return Ok(ExitCode::from(78));
            }
            if stack::service_status() == stack::Setup::Detected {
                break;
            }
            native::demo::waiting(true)?;
        }
        stack::start_service()?;
        wait_for(|| router.state())?;
        if !prepare_mesh(router)? {
            eprintln!(
                "No saved Thread dataset for this radio. Check the USB stick and restore the matching state."
            );
            return Ok(ExitCode::from(78));
        }
        println!("{}", router.status()?);
    }
    native::serve()?;
    Ok(ExitCode::SUCCESS)
}

// A short-lived CLI read may still own the store during boot. Give it three
// seconds to finish before reporting a conflict. Never retry invalid state.
fn retry_store_lock(mut validate: impl FnMut() -> Result<()>, delay: Duration) -> Result<()> {
    for _ in 0..12 {
        match validate() {
            Err(e)
                if matches!(
                    e.downcast_ref::<TryLockError>(),
                    Some(TryLockError::WouldBlock)
                ) =>
            {
                std::thread::sleep(delay);
            }
            result => return result,
        }
    }
    validate()
}

fn check_registration() -> Result<()> {
    ensure!(
        stack::srp_running()?,
        "Thread service registration is starting. Retry in a few seconds."
    );
    Ok(())
}

fn wait_for<T>(check: impl Fn() -> Result<T>) -> Result<T> {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        match check() {
            Ok(result) => return Ok(result),
            Err(e) if Instant::now() >= deadline => {
                if container::enabled() {
                    return Err(e).context("The border router did not become ready. Check the USB radio and the MatterScout service log.");
                }
                return Err(e).context("Check podman logs matter-gw-otbr. If the USB stick was reconnected, stop the controller, then run matter-gw down and matter-gw up.");
            }
            Err(_) => std::thread::sleep(Duration::from_millis(500)),
        }
    }
}

fn prepare_mesh(router: &Router) -> Result<bool> {
    if !router.resume()? {
        return Ok(false);
    }
    // Service registration can lag leader election by several seconds.
    wait_for(check_registration)?;
    native::transfer::radio::finish(std::path::Path::new("state"), router)?;
    Ok(true)
}

#[cfg(test)]
mod service_tests {
    use super::*;

    #[test]
    fn startup_retries_only_temporary_store_contention() {
        let busy = || Err(TryLockError::WouldBlock).context("Controller already running");
        let mut calls = 0;
        let recovered = retry_store_lock(
            || {
                calls += 1;
                if calls < 3 { busy() } else { Ok(()) }
            },
            Duration::ZERO,
        );
        assert!(recovered.is_ok());
        assert_eq!(calls, 3);

        calls = 0;
        let invalid = retry_store_lock(
            || {
                calls += 1;
                anyhow::bail!("Invalid controller identity")
            },
            Duration::ZERO,
        );
        assert!(invalid.is_err());
        assert_eq!(calls, 1);

        calls = 0;
        let blocked = retry_store_lock(
            || {
                calls += 1;
                busy()
            },
            Duration::ZERO,
        );
        assert!(blocked.is_err());
        assert_eq!(calls, 13);
    }

    #[test]
    fn user_unit_runs_checked_startup_and_scoped_cleanup() {
        let unit = include_str!("../deploy/matter-gw.service");
        let parse = |key: &str| {
            let args = unit
                .lines()
                .find_map(|line| line.strip_prefix(key))
                .unwrap();
            Cli::try_parse_from(args.split_whitespace())
                .unwrap()
                .command
                .unwrap()
        };
        assert!(!unit.lines().any(|line| line.starts_with("ExecStartPre=")));
        assert!(matches!(parse("ExecStart="), Action::Serve));
        assert!(matches!(parse("ExecStopPost="), Action::ServiceDown));
        for dev in ["up", "init", "run", "down", "status", "check-state"] {
            Cli::try_parse_from(["matter-gw", dev]).unwrap();
        }
    }
}
