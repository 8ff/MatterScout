//! Rust CLI and Matter transport. A running gateway owns the only instance
//! of the controller. One-shot commands can also work with it stopped.
use std::{
    cell::Cell,
    io::{self, Write},
    net::{Ipv6Addr, UdpSocket},
    num::NonZeroU8,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use async_io::{Async, Timer};
use clap::Subcommand;
use futures_lite::future::{block_on, or};
use rs_matter::{
    BasicCommData, Matter,
    attest::DeviceAttestation,
    basic_info::BasicInfoConfig,
    cert::MAX_CERT_TLV_AND_ASN1_LEN,
    crypto::{
        CanonPkcPublicKeyRef, CanonPkcSecretKey, CanonPkcSecretKeyRef, Crypto, default_crypto,
    },
    transport::network::{
        IpAddr, MatterRemoteService,
        mdns::{DottedName, MdnsRemoteService},
    },
    utils::futures::{Coalesce, select3},
};

use super::{
    PairStage,
    bluetooth::{self, Btp},
    commission,
    controller::Device,
    countdown::Journal,
    interview,
    ipc::{self, Request},
    readings, registry, runner,
    store::{Node, Store},
};
use crate::{
    PowerState, Router,
    rules::{self, Target},
    stack,
};
use zeroize::Zeroizing;

#[derive(Subcommand)]
pub enum Command {
    /// Internal packaging test against the isolated simulated accessory.
    #[command(hide = true)]
    Check,
    /// Show Thread service registrations. A lease can outlive a device.
    Registrations,
    /// Run the local dashboard and apply the saved rules.
    Run {
        /// Observe and preview actions, without controlling outlets.
        #[arg(long)]
        dry_run: bool,
        /// Disable the local dashboard.
        #[arg(long)]
        no_dashboard: bool,
    },
    /// Pair a nearby Matter-over-Thread device over Bluetooth using its QR text or setup number.
    Pair {
        /// Do not echo the setup code as you type.
        #[arg(long)]
        hidden: bool,
    },
    /// Show saved devices and active subscription status.
    Nodes,
    /// Read the current values from a device directly over Thread.
    Read { node: u64 },
    /// Rediscover a paired device's endpoints, including interrupted additions.
    Refresh { node: u64 },
    /// Follow button, motion, contact, temperature, humidity and plug changes.
    Watch { node: Option<u64> },
    /// Send one on/off command and verify the result.
    Power {
        node: u64,
        endpoint: u16,
        state: PowerState,
    },
}

// A controller never advertises itself as an accessory or opens a local
// commissioning window. The library requires these responder-only fields.
// Empty credentials make that role unavailable.
struct ControllerOnly;

impl DeviceAttestation for ControllerOnly {
    fn cert_declaration(&self) -> &[u8] {
        &[]
    }
    fn pai(&self) -> &[u8] {
        &[]
    }
    fn dac(&self) -> &[u8] {
        &[]
    }
    fn dac_pub_key(&self) -> CanonPkcPublicKeyRef<'_> {
        CanonPkcPublicKeyRef::new(&[0; 65])
    }
    fn dac_priv_key(&self) -> CanonPkcSecretKeyRef<'_> {
        CanonPkcSecretKeyRef::new(&[0; 32])
    }
}

// Only forward numerical session establishment failures. The SDK's full
// protocol debug output can include sensitive commissioning material.
struct CaseStatus;
impl log::Log for CaseStatus {
    fn enabled(&self, meta: &log::Metadata<'_>) -> bool {
        meta.level() == log::Level::Error && meta.target().ends_with("case::initiator")
    }
    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            let status = record.args().to_string();
            if status.starts_with("CASE Sigma1 failed: general=")
                || status.starts_with("CASE failed: general=")
            {
                eprintln!("{status}");
            } else {
                eprintln!(
                    "Session establishment error at {} line {}",
                    record.target(),
                    record.line().unwrap_or(0)
                );
            }
        }
    }
    fn flush(&self) {}
}

enum Operation {
    Single(Request),
    Watch(Option<u64>),
    Run { dry_run: bool, dashboard: bool },
    Service,
}

/// A machine boot must never initialize a replacement for an absent identity.
/// Run this before starting the router, then lock and reopen the same store
/// from inside the router namespace for the lifetime of the controller.
pub(crate) fn validate_service_store() -> Result<()> {
    checked_inventory().map(|_| ())
}

/// Called only during the container's initial setup, before OTBR starts.
pub(crate) fn initialize_empty_store() -> Result<()> {
    let no_dac = CanonPkcSecretKey::new();
    let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), no_dac.reference());
    let store = Store::open(&crypto, true)?;
    ensure!(
        store.nodes()?.is_empty(),
        "Expected a new controller inventory"
    );
    Ok(())
}

fn checked_inventory() -> Result<(Vec<Node>, usize)> {
    let no_dac = CanonPkcSecretKey::new();
    let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), no_dac.reference());
    let store = Store::open(&crypto, false)?;
    let nodes = store.nodes()?;
    let saved = rules::list()?;
    super::validate_bindings(&saved)?;
    Ok((nodes, saved.len()))
}

/// Check display metadata when verifying a copy. A broken display name alone
/// must never take a working installation's switches offline during startup.
pub(crate) fn check_state() -> Result<()> {
    let (nodes, rules) = checked_inventory()?;
    let labels = super::labels::list()?;
    ensure!(
        labels
            .keys()
            .all(|id| nodes.iter().any(|node| node.id == *id)),
        "Names or rooms refer to missing devices"
    );
    let paired = nodes.iter().filter(|node| node.active()).count();
    println!(
        "Offline check passed. Thread settings present, controller identity loaded.\n{paired} paired, {} pending, {} labeled, {rules} rules.",
        nodes.len() - paired,
        labels.len()
    );
    Ok(())
}

pub(crate) fn serve() -> Result<()> {
    stack::enter_thread_network()?;
    Operation::Service.start()
}

impl Command {
    pub fn execute(self) -> Result<()> {
        let op = match self {
            Self::Check => return super::check(),
            Self::Registrations => return registry::list(),
            Self::Nodes => Operation::Single(Request::Nodes),
            Self::Read { node } => Operation::Single(Request::Read { node }),
            Self::Refresh { node } => Operation::Single(Request::Refresh { node }),
            Self::Power {
                node,
                endpoint,
                state,
            } => Operation::Single(Request::Power {
                node,
                endpoint,
                on: matches!(state, PowerState::On),
            }),
            Self::Run {
                dry_run,
                no_dashboard,
            } => Operation::Run {
                dry_run,
                dashboard: !no_dashboard,
            },
            Self::Watch { node } => {
                if let Some(id) = node {
                    ensure!(Store::paired(id)?, "No paired node {id}");
                }
                Operation::Watch(node)
            }
            Self::Pair { hidden } => {
                // Re-exec before asking. Setup codes never travel in argv, the
                // environment, URLs, or the persistent inventory.
                stack::enter_thread_network()?;
                eprintln!("Open pairing on the Matter-over-Thread device and keep it nearby.");
                let code = if hidden {
                    rpassword::prompt_password("Matter setup code or MT: payload (hidden): ")
                        .context("Enter the setup code in a local terminal")?
                } else {
                    eprint!("Matter setup code or MT: payload: ");
                    io::stderr().flush()?;
                    let mut code = String::new();
                    io::stdin().read_line(&mut code)?;
                    code
                };
                ensure!(
                    !code.trim().is_empty() && code.len() <= 1026,
                    "Expected a Matter setup code or QR payload"
                );
                eprintln!(
                    "Searching over Bluetooth. Pairing and joining Thread can take several minutes."
                );
                Operation::Single(Request::Pair { code })
            }
        };
        match &op {
            Operation::Single(req) if ipc::forward(req.clone())? => return Ok(()),
            Operation::Watch(node) if ipc::forward_watch(*node)? => return Ok(()),
            // Only native commands can take over when the controller is
            // stopped. In the image a missing socket means the supervised
            // service is starting or stopping and still needs its lock.
            _ if crate::container::enabled() => {
                bail!("MatterScout is unavailable. Check the user service and retry.")
            }
            Operation::Single(Request::Nodes | Request::Pair { .. }) => (),
            _ => stack::enter_thread_network()?,
        }
        op.start()
    }
}

impl Operation {
    fn start(self) -> Result<()> {
        // Matter's fixed packet buffers live in futures on this thread.
        std::thread::Builder::new()
            .name("matter-gw".into())
            .stack_size(32 * 1024 * 1024)
            .spawn(move || block_on(self.run()))?
            .join()
            .map_err(|_| anyhow!("Matter controller stopped unexpectedly"))?
    }
}

fn print(lines: Vec<String>) -> Result<()> {
    let mut stdout = io::stdout().lock();
    for line in lines {
        writeln!(stdout, "{line}")?;
    }
    Ok(())
}

fn inventory_status(node: &Node, subscriptions: Option<usize>) -> &'static str {
    if !node.active() {
        return "pending";
    }
    let live = node
        .paths
        .iter()
        .filter_map(|p| super::watch::path_of(p))
        .count();
    if live == 0 {
        return if node.paths.iter().any(|p| readings::on_demand(p).is_some()) {
            "paired · readings on request"
        } else {
            "paired · no supported controls or readings"
        };
    }
    match subscriptions {
        None => "paired",
        Some(0) => "waiting for reports",
        Some(count) if count < live => "partial",
        Some(_) => "online",
    }
}

pub(super) fn describe(node: &Node, subscriptions: Option<usize>) -> String {
    let state = inventory_status(node, subscriptions);
    let mut line = format!("node {}  {state}  {}", node.id, node.name);
    if let Ok(labels) = super::labels::list()
        && let Some(label) = labels.get(&node.id)
    {
        if !label.name.is_empty() {
            line.push_str("  ·  ");
            line.push_str(&label.name);
        }
        if !label.room.is_empty() {
            line.push_str("  ·  ");
            line.push_str(&label.room);
        }
    }
    line
}

impl Operation {
    async fn run(self) -> Result<()> {
        if log::set_logger(&CaseStatus).is_ok() {
            log::set_max_level(log::LevelFilter::Error);
        }
        let no_dac = CanonPkcSecretKey::new();
        let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), no_dac.reference());
        let init = matches!(self, Self::Single(Request::Pair { .. }) | Self::Run { .. });
        if matches!(self, Self::Single(Request::Nodes))
            && std::path::Path::new("state").is_dir()
            && std::path::Path::new("state/native")
                .symlink_metadata()
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            println!("No controller state yet. Run matter-gw pair to add a first device.");
            return Ok(());
        }
        let store = Store::open(&crypto, init)?;
        if matches!(self, Self::Single(Request::Nodes)) {
            eprintln!("Controller offline. Showing saved devices.");
            return print(store.nodes()?.iter().map(|n| describe(n, None)).collect());
        }

        let udp = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0))?;
        let port = udp.local_addr()?.port();
        let udp = Async::new(udp)?;
        let info = BasicInfoConfig::new();
        let unused = BasicCommData {
            password: Default::default(),
            discriminator: 0,
        };
        let matter = Matter::new(&info, unused.into(), &ControllerOnly, port);
        let fabric = store.identity.install(&matter, &crypto)?;
        let compressed =
            matter.with_state(|s| s.fabrics.fabric(fabric).map(|f| f.compressed_fabric_id()))?;
        let btp = Btp::new();
        let stack = Stack {
            matter: &matter,
            crypto: &crypto,
            store: &store,
            fabric,
            btp: &btp,
            stage: Cell::default(),
        };
        let work = async {
            match self {
                Self::Single(request) => print(stack.request(request).await?),
                Self::Run { dry_run, dashboard } => runner::run(&stack, dry_run, dashboard).await,
                Self::Service => runner::run(&stack, false, true).await,
                Self::Watch(node) => runner::watch(&stack, node).await,
            }
        };
        select3(
            bluetooth::transport(&matter, &crypto, &udp, &btp),
            resolve(&matter, compressed),
            Box::pin(work),
        )
        .coalesce()
        .await
    }
}

pub(super) struct Stack<'a, C> {
    pub(super) matter: &'a Matter<'a>,
    pub(super) crypto: &'a C,
    pub(super) store: &'a Store,
    fabric: NonZeroU8,
    btp: &'a Btp,
    pub(super) stage: Cell<PairStage>,
}

#[cfg(test)]
impl<'a, C> Stack<'a, C> {
    pub(super) fn fixture(device: &Device<'a, C>, store: &'a Store, btp: &'a Btp) -> Self {
        Self {
            matter: device.matter,
            crypto: device.crypto,
            store,
            fabric: device.fabric,
            btp,
            stage: Cell::default(),
        }
    }
}

impl<C: Crypto> Stack<'_, C> {
    pub(super) fn fabric_id(&self) -> Result<u64> {
        Ok(self.matter.with_state(|s| {
            s.fabrics
                .fabric(self.fabric)
                .map(|f| f.compressed_fabric_id())
        })?)
    }

    pub(super) fn device(&self, node: u64) -> Device<'_, C> {
        Device {
            matter: self.matter,
            crypto: self.crypto,
            fabric: self.fabric,
            node,
        }
    }

    pub(super) async fn request(&self, request: Request) -> Result<Vec<String>> {
        let pairing = matches!(request, Request::Pair { .. });
        let limit = if pairing { 300 } else { 60 };
        let operation = async {
            match request {
                Request::Nodes => Ok(self
                    .store
                    .nodes()?
                    .iter()
                    .map(|n| describe(n, None))
                    .collect()),
                Request::Read { node } => self.read(node).await,
                Request::Refresh { node } => self.refresh(node).await,
                Request::Power { node, endpoint, on } => {
                    // A one-shot command while the listener is stopped has
                    // the same priority as a dashboard override. A pending
                    // shutoff must not come back at the next startup.
                    self.power(node, endpoint, on, || {
                        Journal::open(self.store.directory(), &rules::list()?)?
                            .cancel(Target { node, endpoint })
                    })
                    .await
                }
                Request::Pair { code } => self.pair(Zeroizing::new(code)).await,
                Request::Watch => bail!("Watch requires a streaming connection"),
                Request::Author(_) => bail!("Rule authoring requires a running gateway"),
            }
        };
        let result = or(operation, async {
            Timer::after(Duration::from_secs(limit)).await;
            bail!("Matter command timed out. Check the node before retrying.")
        })
        .await;
        if pairing {
            let removed = self.matter.with_state(|s| {
                s.sessions
                    .expire_where(|session| session.get_peer_addr().is_btp())
            });
            if removed != 0 {
                self.matter.transport().notify_session_removed();
            }
        }
        result
    }

    async fn pair(&self, code: Zeroizing<String>) -> Result<Vec<String>> {
        self.stage.set(PairStage::Preparing);
        let node = self.store.next_id()?;
        let dataset = blocking::unblock(thread_dataset).await?;
        let mut buf = [0; MAX_CERT_TLV_AND_ASN1_LEN];
        let issuer = &mut self.store.identity.issuer(&mut buf)?;
        let result = bluetooth::run(self.btp, &code, &self.stage, |peer| async move {
            let target = commission::BleTarget {
                fabric: self.fabric,
                node,
                peer: peer.address,
                passcode: peer.passcode,
                expected: peer.expected,
                dataset: &dataset,
                handoff: peer.handoff,
            };
            let device = commission::enroll_ble(self.matter, self.crypto, issuer, target, |r| {
                self.stage.set(PairStage::Joining);
                self.store.reserve(r)
            })
            .await?;
            self.store
                .commit(device)
                .context("Saving the device's commissioning confirmation")
        })
        .await;
        if let Err(error) = result {
            if self.store.node(node)?.is_some() {
                return Err(error).with_context(|| {
                    format!(
                        "Node {node} is pending. Run {} refresh {node} before pairing again",
                        crate::container::command()
                    )
                });
            }
            return Err(error);
        }
        self.stage.set(PairStage::Interviewing);
        let mut lines = self.refresh(node).await.with_context(|| {
            format!(
                "Pairing completed. Run {} refresh {node} to finish discovery",
                crate::container::command()
            )
        })?;
        let entry = self.store.node(node)?.context("Missing saved device")?;
        lines.insert(0, format!("Paired node {node}  {}", entry.name));
        Ok(lines)
    }

    async fn refresh(&self, id: u64) -> Result<Vec<String>> {
        let refresh = self.store.begin_refresh(id)?;
        if refresh.needs_fresh_case {
            commission::forget_case(self.matter, self.fabric, id);
        }
        let interview = interview::interview(&self.device(id)).await;
        let fresh = if refresh.needs_fresh_case {
            interview.with_context(|| {
                format!(
                    "Node {id} is still unconfirmed. Wake the device and retry {} refresh {id}",
                    crate::container::command()
                )
            })
        } else {
            interview
        }?;
        refresh.finish_live(&fresh)?;
        let mut lines = vec![format!("node {id}  {}  endpoints verified", fresh.name)];
        lines.extend(
            fresh
                .paths
                .iter()
                .filter(|path| !path.contains("/29/0/"))
                .map(|path| format!("node {id}  {path}")),
        );
        Ok(lines)
    }

    async fn read(&self, id: u64) -> Result<Vec<String>> {
        let node = self.store.node(id)?.context("Unknown node")?;
        ensure!(
            node.active(),
            "Pending enrollment. Run {} refresh {id}.",
            crate::container::command()
        );
        let d = self.device(id);
        readings::verify(&d, node.vendor, node.product).await?;
        let mut lines = vec![format!("node {id}  {}  direct Matter read", node.name)];
        lines.extend(
            readings::read(&d, &node.paths)
                .await?
                .into_iter()
                .map(|v| format!("node {id}  {v}")),
        );
        for path in &node.paths {
            if let Some(ep) = path.strip_suffix("/59/65532") {
                lines.push(format!("node {id}  endpoint {ep}  button"));
            }
        }
        Ok(lines)
    }

    pub(super) async fn power(
        &self,
        id: u64,
        endpoint: u16,
        on: bool,
        check: impl FnOnce() -> Result<()>,
    ) -> Result<Vec<String>> {
        let node = self.store.node(id)?.context("Unknown node")?;
        ensure!(node.has(endpoint, "6/0"), "No confirmed On/Off endpoint");
        let device = self.device(id);
        device.set_power_if(endpoint, on, check).await?;
        let value = if on { "on" } else { "off" };
        Ok(vec![format!(
            "node {id}  endpoint {endpoint}  confirmed {value}"
        )])
    }
}

pub(super) fn thread_dataset() -> Result<Zeroizing<Vec<u8>>> {
    decode_dataset(&Router::inside())
}

pub(super) fn decode_dataset(router: &Router) -> Result<Zeroizing<Vec<u8>>> {
    let hex = Zeroizing::new(router.dataset()?);
    let mut bytes = Zeroizing::new(Vec::with_capacity(hex.len() / 2));
    for offset in (0..hex.len()).step_by(2) {
        bytes.push(u8::from_str_radix(&hex[offset..offset + 2], 16)?);
    }
    Ok(bytes)
}

/// Resolve only this controller's fabric through the gateway's registry.
/// Run Podman away from the transport so packet acknowledgements never wait
/// on process startup. The device may take a few seconds to publish its new ID.
async fn resolve(matter: &Matter<'_>, fabric: u64) -> Result<()> {
    resolve_with(matter.transport(), fabric, async || {
        blocking::unblock(stack::thread_services).await
    })
    .await
}

async fn resolve_with(
    transport: &rs_matter::transport::Transport,
    fabric: u64,
    mut lookup: impl AsyncFnMut() -> Result<String>,
) -> Result<()> {
    let responder = transport.mdns_responder();
    loop {
        let service = responder.wait_resolve_request().await;
        let MatterRemoteService::Operational {
            compressed_fabric_id,
            node_id,
        } = service
        else {
            continue;
        };
        if compressed_fabric_id != fabric {
            continue;
        }
        let end = Instant::now() + Duration::from_secs(4);
        let mut name = rs_matter::utils::storage::String::<128>::new();
        service.instance_name(&mut name);
        let mut warned = false;
        while transport.mdns_resolve_in_flight() && Instant::now() < end {
            // The SRP subprocess has its own, longer timeout. Never keep the
            // resolver occupied beyond the current SDK request's retry window.
            let snapshot = or(lookup(), async {
                Timer::at(end).await;
                bail!("Thread registry lookup timed out")
            })
            .await;
            if !transport.mdns_resolve_in_flight() {
                break;
            }
            match snapshot.and_then(|data| deposit(transport, &name, fabric, node_id, &data)) {
                Ok(true) => break,
                Err(_) if !warned => {
                    eprintln!("Thread registry temporarily unavailable for node {node_id}");
                    warned = true;
                }
                _ => {}
            }
            Timer::at(end.min(Instant::now() + Duration::from_millis(400))).await;
        }
    }
}

fn deposit(
    transport: &rs_matter::transport::Transport,
    name: &str,
    fabric: u64,
    node: u64,
    services: &str,
) -> Result<bool> {
    // Parse the whole snapshot before publishing any address. A truncated
    // collection or a decoding error is local to this attempt.
    let peers = registry::operational(services, fabric, node)?
        .into_iter()
        .map(|peer| Ok((peer, registry::session_txt(services, fabric, node, peer)?)))
        .collect::<Result<Vec<_>>>()?;
    if peers.is_empty() {
        return Ok(false);
    }
    for (peer, txt) in peers {
        transport.try_deposit_mdns_resolve(
            &MdnsRemoteService {
                instance_name: DottedName(name),
                port: Some(peer.port()),
                addrs: std::iter::once(IpAddr::V6(*peer.ip())),
                txt: txt.iter().map(|(key, value)| (*key, value.as_str())),
                scope_id: 0,
            },
            &[],
        );
    }
    Ok(true)
}

#[cfg(test)]
mod resolver_tests {
    use super::*;
    use rs_matter::transport::Transport;

    #[test]
    fn only_devices_with_live_paths_wait_for_subscriptions() {
        let mut node = Node {
            id: 3,
            vendor: 1,
            product: 2,
            name: "Test device".into(),
            device_index: None,
            pending_index: None,
            paths: Vec::new(),
        };
        assert_eq!(inventory_status(&node, Some(0)), "pending");
        node.device_index = NonZeroU8::new(1);
        for count in [None, Some(0)] {
            assert_eq!(
                inventory_status(&node, count),
                "paired · no supported controls or readings"
            );
        }
        node.paths.push("0/47/12".into());
        assert_eq!(
            inventory_status(&node, Some(0)),
            "paired · readings on request"
        );
        node.paths.extend(["1/1026/0".into(), "1/1029/0".into()]);
        assert_eq!(inventory_status(&node, None), "paired");
        assert_eq!(inventory_status(&node, Some(0)), "waiting for reports");
        assert_eq!(inventory_status(&node, Some(1)), "partial");
        assert_eq!(inventory_status(&node, Some(2)), "online");
    }

    fn service(node_id: u64) -> MatterRemoteService {
        MatterRemoteService::Operational {
            compressed_fabric_id: 0xab,
            node_id,
        }
    }

    fn record(node: u64, address: &str, txt: &str) -> String {
        format!(
            "00000000000000AB-{node:016X}._matter._tcp.default.service.arpa.\n    deleted: false\n    remaining lease: 300\n    port: 5540\n    TXT: [{txt}]\n    addresses: [{address}]\nDone\n"
        )
    }

    #[test]
    fn bad_srp_snapshot_is_retried_and_one_bad_txt_does_not_end_discovery() -> Result<()> {
        let transport = Transport::new(None);
        let mut snapshots = [
            Err(anyhow!("Temporary registry read failure")),
            Ok(record(4, "fd00::bad", "SII=31") + "Done\n"),
            Ok(record(4, "fd00::4", "SII=333030")),
            Ok(record(5, "fd00::5", "SII=xyz, SAI=32353030")),
            Ok(record(6, "fd00::6", "SII=353030")),
        ]
        .into_iter();
        let responder = resolve_with(&transport, 0xab, async || {
            snapshots.next().expect("Unexpected extra lookup")
        });
        let client = async {
            let plug = transport.resolve(service(4), 3000).await?;
            assert_eq!(plug.addr(), Some("[fd00::4]:5540".parse()?));
            assert_eq!(plug.sii, Some(300));
            let motion = transport.resolve(service(5), 3000).await?;
            assert_eq!((motion.sii, motion.sai), (None, Some(2500)));
            let climate = transport.resolve(service(6), 3000).await?;
            assert_eq!(climate.addr(), Some("[fd00::6]:5540".parse()?));
            assert_eq!(climate.sii, Some(500));
            Ok(())
        };
        block_on(or(responder, client))?;
        assert!(snapshots.next().is_none());
        Ok(())
    }

    #[test]
    fn cancelled_lookup_cannot_consume_the_next_nodes_snapshot() -> Result<()> {
        let transport = Transport::new(None);
        let (started, waiting) = async_channel::bounded(1);
        let (release, resume) = async_channel::bounded(1);
        let mut count = 0;
        let responder = resolve_with(&transport, 0xab, async || {
            count += 1;
            match count {
                1 => {
                    started.try_send(())?;
                    resume.recv().await?;
                    Ok("Incomplete reply".into())
                }
                2 => Ok(record(5, "fd00::5", "")),
                _ => panic!("Cancelled request kept querying the registry"),
            }
        });
        let client = async {
            or(
                async {
                    transport.resolve(service(4), 3000).await?;
                    bail!("The first request should be cancelled")
                },
                async {
                    waiting.recv().await?;
                    Ok::<_, anyhow::Error>(())
                },
            )
            .await?;
            release.try_send(())?;
            let next = transport.resolve(service(5), 3000).await?;
            assert_eq!(next.addr(), Some("[fd00::5]:5540".parse()?));
            Ok(())
        };
        block_on(or(responder, client))
    }
}
