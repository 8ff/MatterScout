//! Standalone Matter controller. Only the fixture and its disposable identity
//! use the SDK’s built-in test credentials on IPv6 loopback.
mod accessory;
mod attestation;
pub(crate) mod auth;
mod authoring;
mod bluetooth;
#[cfg(test)]
mod btp_tests;
mod commission;
mod controller;
mod countdown;
mod dashboard;
mod dispatch;
mod forms;
mod identity;
mod interview;
mod ipc;
mod labels;
mod live;
pub(crate) mod mcp;
mod mesh;
mod mesh_diagnostics;
mod policy;
mod qr;
mod readings;
mod registry;
mod reports;
mod runner;
mod settings;
mod store;
mod support;
pub(crate) mod transfer;
mod updates;
mod watch;
mod web;

/// Common (0), SDK test vendors (0xfff1..=0xfff4) and reserved values are
/// never production identities. Advertising zero to omit a VID is separate.
fn production_vendor(vid: u16) -> bool {
    (1..=0xfff0).contains(&vid)
}

/// Only a phase is shared with the dashboard. Never place a passcode,
/// address, session or error from the BLE stack in the status page.
#[derive(Clone, Copy, Default)]
enum PairStage {
    #[default]
    Preparing,
    Scanning,
    Connecting,
    Verifying,
    Joining,
    Interviewing,
}

pub(crate) use authoring::saved_summaries;
pub use live::Command;
pub(crate) use live::{check_state, initialize_empty_store, serve, validate_service_store};
pub(crate) use qr::decode_worker;
pub(crate) use store::validate_bindings;
pub(crate) use web::demo;

use std::{
    fs::Permissions,
    net::{Ipv6Addr, SocketAddr, SocketAddrV6, UdpSocket},
    os::unix::fs::PermissionsExt,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use async_channel::Sender;
use async_io::{Async, Timer};
use futures_lite::future::{block_on, or};
use rs_matter::{
    Matter,
    crypto::{Crypto, TEST_DAC_PRIVKEY, default_crypto},
    dm::devices::test::{TEST_DEV_ATT, TEST_DEV_COMM, TEST_DEV_DET},
    persist::DirKvBlobStore,
    transport::network::NoNetwork,
    utils::futures::{Coalesce, select4},
};

use crate::rules::{ButtonRule, Input, OffTimers, Press, Rule, Shutoff, Target};
use accessory::Control;
use controller::{DEVICE, Device};
use reports::{Path, Reports, Value};

const PLUG: Target = Target {
    node: DEVICE,
    endpoint: 1,
};
const SENSOR: Target = Target {
    node: DEVICE,
    endpoint: 2,
};
const THERMOMETER: u16 = 3;
const BUTTON: u16 = 4;
const LINK: Rule = Rule::Motion {
    revision: 0,
    sensor: SENSOR,
    target: PLUG,
    off_delay_secs: 90,
};

pub fn check() -> Result<()> {
    // Two Matter stacks keep large fixed-sized buffers in their futures.
    // Avoid relying on the platform's stack size for main or the test harness.
    std::thread::Builder::new()
        .name("matter-loopback".into())
        .stack_size(32 * 1024 * 1024)
        .spawn(|| {
            block_on(or(run(), async {
                Timer::after(Duration::from_secs(60)).await;
                bail!("Native controller check timed out")
            }))
        })?
        .join()
        .map_err(|_| anyhow!("Native controller check stopped unexpectedly"))?
}

fn socket() -> Result<Async<UdpSocket>> {
    let udp = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0))
        .context("IPv6 loopback is required for the native check")?;
    Ok(Async::new(udp)?)
}

async fn run() -> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("matter-gw-check-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir()?;
    let state = directory.path();
    let accessory_state = DirKvBlobStore::new(directory.path().join("accessory"));
    let udp = socket()?;
    let SocketAddr::V6(peer) = udp.get_ref().local_addr()? else {
        bail!("Expected an IPv6 loopback address")
    };
    let (sender, receiver) = async_channel::bounded(4);
    println!("rs-matter  •  simulated accessory on IPv6 loopback");
    let scenario = async {
        boot(peer, state, &sender, false)
            .await
            .context("First controller boot")?;
        // Drop the complete stack, all sessions and its UDP socket. The device
        // stays alive. The second stack can only reconnect using the file store.
        boot(peer, state, &sender, true)
            .await
            .context("Restarted controller")?;
        Ok(())
    };
    let accessory = async {
        accessory::run(udp, receiver, accessory_state)
            .await
            .context("Simulated accessory")?;
        bail!("Simulated accessory stopped early")
    };
    or(accessory, scenario).await?;
    directory.close()?;
    println!("Passed  •  temporary controller state removed");
    Ok(())
}

async fn boot(
    peer: SocketAddrV6,
    state: &std::path::Path,
    controls: &Sender<Control>,
    restarting: bool,
) -> Result<()> {
    let udp = socket()?;
    let matter = Matter::new(
        &TEST_DEV_DET,
        TEST_DEV_COMM,
        &TEST_DEV_ATT,
        udp.get_ref().local_addr()?.port(),
    );
    let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), TEST_DAC_PRIVKEY);
    let reports = Reports::default();
    let transport = async {
        matter.run(&crypto, &udp, &udp, NoNetwork).await?;
        bail!("Controller transport stopped early")
    };
    let exercise = async {
        let fabric = if restarting {
            controller::restore(&matter, &crypto, state)?
        } else {
            controller::commission_fixture(&matter, &crypto, peer, state).await?
        };
        let device = Device {
            matter: &matter,
            crypto: &crypto,
            fabric,
            node: DEVICE,
        };
        ensure!(
            device.temperature(THERMOMETER).await? == Some(2175),
            "Unexpected temperature"
        );
        #[cfg(test)]
        {
            let profile = interview::interview_fixture(&device)
                .await
                .context("Interviewing the fixture")?;
            ensure!(
                profile.paths == ["1/6/0", "2/1030/0", "3/1026/0", "4/59/65532"],
                "Unexpected fixture endpoints"
            );
        }
        if restarting {
            ensure!(device.power(PLUG.endpoint).await?, "Outlet lost its state");
            println!("Restored  •  fresh controller session, outlet on, 21.75 °C");
            check_motion(&device, &reports, controls).await?;
            let old_session = device.session().context("Expected an active session")?;
            let (ready, restored) = async_channel::bounded(1);
            controls.send(Control::PowerCycle(ready)).await?;
            restored
                .recv()
                .await
                .context("Power cycling the accessory")?;
            // The controller still has the stale session. A read can safely
            // be repeated after a timeout. A power command cannot.
            ensure!(
                !device.power(PLUG.endpoint).await?,
                "Expected the outlet off on reboot"
            );
            ensure!(
                device.session().is_some_and(|new| new != old_session),
                "Expected a new session after losing power"
            );
            println!("Power cycle  •  device reconnected without pairing");
            check_button(&device, &reports, controls).await
        } else {
            ensure!(
                !device.power(PLUG.endpoint).await?,
                "Expected an unpowered outlet"
            );
            println!("Paired once  •  outlet off, 21.75 °C");
            check_button(&device, &reports, controls).await
        }
    };
    select4(
        transport,
        controller::resolve(&matter, peer),
        reports.serve(&matter, &crypto),
        exercise,
    )
    .coalesce()
    .await
}

async fn check_button(
    d: &Device<'_, impl Crypto>,
    reports: &Reports,
    controls: &Sender<Control>,
) -> Result<()> {
    let mut plug = reports
        .subscribe(
            d.matter,
            d.crypto,
            d.fabric,
            d.node,
            Path::Power(PLUG.endpoint),
        )
        .await?;
    let mut button = reports
        .subscribe(d.matter, d.crypto, d.fabric, d.node, Path::Button(BUTTON))
        .await?;
    ensure!(
        plug.initial == Some(Value::Power(false)) && button.initial.is_none(),
        "Unexpected initial subscription data"
    );
    let rule = Rule::Button(ButtonRule {
        node: d.node,
        button: BUTTON,
        presses: 1,
        target: PLUG,
        on: true,
    });
    controls.send(Control::Press(1)).await?;
    let Value::Button { count, number } = button.next().await.context("Waiting for the button")?
    else {
        bail!("Expected a completed button press")
    };
    let input = Input::Button(Press {
        node: d.node,
        endpoint: BUTTON,
        count,
        number,
    });
    let (target, on) = rule.action(input).context("Button rule did not match")?;
    d.set_power(target.endpoint, on).await?;
    ensure!(
        plug.next().await? == Value::Power(true),
        "Missing outlet report"
    );
    println!("Button  •  single press turned outlet on, confirmed by report and readback");
    Ok(())
}

async fn check_motion(
    d: &Device<'_, impl Crypto>,
    reports: &Reports,
    controls: &Sender<Control>,
) -> Result<()> {
    let mut motion = reports
        .subscribe(
            d.matter,
            d.crypto,
            d.fabric,
            d.node,
            Path::Motion(SENSOR.endpoint),
        )
        .await?;
    ensure!(
        motion.initial == Some(Value::Motion(false)),
        "Expected a clear sensor"
    );
    // Advance only the rule engine clock. All readings, event messages and
    // commands still travel over a fresh Matter session in real time.
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let mut timers = OffTimers::default();
    d.set_power(PLUG.endpoint, false).await?;
    for (seconds, expected) in [(0, true), (5, false), (94, true), (105, false)] {
        controls.send(Control::Motion(expected)).await?;
        let Value::Motion(occupied) = motion.next().await.context("Waiting for a motion report")?
        else {
            bail!("Expected a motion report")
        };
        ensure!(occupied == expected, "Unexpected motion report");
        let input = Input::Motion {
            node: d.node,
            endpoint: SENSOR.endpoint,
            occupied,
        };
        let (target, on, delay) = timers
            .apply(LINK, input, at(seconds), &[LINK])
            .context("Motion rule did not match")?;
        if delay == 0 {
            d.set_power(target.endpoint, on).await?;
        }
        ensure!(
            timers.take_due(at(seconds + 1)).is_none(),
            "Old shutoff survived re-entry"
        );
        ensure!(d.power(PLUG.endpoint).await?, "Outlet switched off early");
    }
    ensure!(
        timers.take_due(at(194)).is_none(),
        "Shutoff fired before 90 seconds"
    );
    ensure!(
        timers.take_due(at(195)) == Some(Shutoff::new(PLUG, &[LINK])),
        "Expected the new shutoff to fire"
    );
    ensure!(
        !d.motion(SENSOR.endpoint).await?,
        "Sensor is no longer clear"
    );
    d.set_power(PLUG.endpoint, false).await?;
    println!("Motion  •  on, re-entry cancelled off, off after 90 clear seconds (simulated clock)");
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn native_commission_control_and_restart() -> anyhow::Result<()> {
        super::check()
    }
}
