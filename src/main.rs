// SPDX-License-Identifier: GPL-3.0-or-later

mod actions;
mod ble;
mod container;
mod discovery;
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
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    #[command(flatten)]
    Devices(native::Command),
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
    let action = Cli::parse().command;
    if container::enabled()
        && !matches!(
            action,
            Action::Devices(native::Command::Check) | Action::DecodeQr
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
        Action::Serve => return serve(&router),
        Action::ContainerPrepare => container::prepare(),
        Action::ContainerStart => container::start(&router),
        Action::Mcp => native::mcp::serve(),
        Action::Auth(cmd) => cmd.execute(),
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

fn serve(router: &Router) -> Result<ExitCode> {
    // enter_thread_network re-execs this command after switching network
    // namespaces. Only the initial process can use the host's loopback API.
    if !stack::reentered() {
        // Invalid transfers need manual repair. A missing USB radio can
        // recover automatically on a later service attempt.
        if let Err(e) = stack::validate_service_state().and_then(|_| {
            retry_store_lock(native::validate_service_store, Duration::from_millis(250))
        }) {
            eprintln!("Cannot start from the saved gateway state. {e:#}");
            return Ok(ExitCode::from(78));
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
        };
        assert!(!unit.lines().any(|line| line.starts_with("ExecStartPre=")));
        assert!(matches!(parse("ExecStart="), Action::Serve));
        assert!(matches!(parse("ExecStopPost="), Action::ServiceDown));
        for dev in ["up", "init", "run", "down", "status", "check-state"] {
            Cli::try_parse_from(["matter-gw", dev]).unwrap();
        }
    }
}
