//! Listen for fresh Matter BLE advertisements on BlueZ's hci0.
use std::{collections::HashMap, fs, os::unix::fs::MetadataExt, time::Duration};

use anyhow::{Context, Result, anyhow, bail, ensure};
use async_io::Timer;
use futures_lite::{
    Stream, StreamExt,
    future::{block_on, or, yield_now},
};
use rs_matter::transport::network::{BtAddr, btp::AdvData};
use zbus::{
    Connection, MatchRule, Message, MessageStream, Proxy,
    connection::Builder,
    message::Type,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

const MATTER: &str = "0000fff6-0000-1000-8000-00805f9b34fb";
const DEVICE: &str = "org.bluez.Device1";
const HCI0: &str = "/org/bluez/hci0/dev_";
type Properties = HashMap<String, OwnedValue>;

// Both discovery and pairing authenticate to the host system bus. For
// D-Bus EXTERNAL, report the UID the kernel maps our process to, even
// when the gateway runs as UID 0 inside a rootless Podman container.
fn host_uid() -> Result<u32> {
    mapped_uid(
        fs::metadata("/proc/self")?.uid(),
        &fs::read_to_string("/proc/self/uid_map")?,
    )
    .context("Could not determine the gateway's host user")
}

fn mapped_uid(uid: u32, mapping: &str) -> Option<u32> {
    for row in mapping.lines() {
        let mut columns = row.split_whitespace();
        let inside = columns.next()?.parse::<u32>().ok()?;
        let outside = columns.next()?.parse::<u32>().ok()?;
        let count = columns.next()?.parse::<u32>().ok()?;
        if count == 0 || columns.next().is_some() {
            return None;
        }
        if let Some(offset) = uid.checked_sub(inside).filter(|offset| *offset < count) {
            return outside.checked_add(offset);
        }
    }
    None
}

// Bound discovery controls without shortening the SDK's later GATT calls.
async fn bounded<T>(task: impl Future<Output = Result<T>>) -> Result<T> {
    or(
        async {
            Timer::after(Duration::from_secs(4)).await;
            bail!("BlueZ timed out. Check Bluetooth and try again.")
        },
        task,
    )
    .await
}

pub(crate) async fn open_bluez() -> Result<Connection> {
    bounded(async {
        let bus = Builder::system()
            .map_err(|_| anyhow!("Cannot locate the system bus"))?
            .user_id(host_uid()?)
            .build()
            .await
            .map_err(|_| anyhow!("Cannot reach BlueZ on the system bus"))?;
        let powered: bool = adapter(&bus)
            .await?
            .get_property("Powered")
            .await
            .map_err(|_| anyhow!("Check BlueZ and the hci0 Bluetooth adapter"))?;
        ensure!(
            powered,
            "Bluetooth hci0 is off. Turn it on before scanning."
        );
        Ok(bus)
    })
    .await
}

async fn adapter(bus: &Connection) -> Result<Proxy<'static>> {
    Proxy::new(bus, "org.bluez", "/org/bluez/hci0", "org.bluez.Adapter1")
        .await
        .map_err(|_| anyhow!("Cannot access the BlueZ hci0 adapter"))
}

#[derive(Debug, PartialEq, Eq)]
enum Discovery {
    Owned,
    Shared,
}

// Another client can be starting a scan. Give BlueZ time to add our own
// session before listening passively on a confirmed active discovery.
async fn start_discovery(
    start: impl AsyncFn() -> zbus::Result<Message>,
    active: impl AsyncFnOnce() -> zbus::Result<bool>,
) -> Result<Discovery> {
    for attempt in 0..3 {
        if attempt > 0 {
            Timer::after(Duration::from_millis(100)).await;
        }
        match start().await {
            Ok(_) => return Ok(Discovery::Owned),
            Err(zbus::Error::MethodError(name, ..))
                if name.as_str() == "org.bluez.Error.InProgress" => {}
            Err(_) => bail!("Could not start BlueZ discovery. Check Bluetooth and try again."),
        }
    }
    ensure!(
        active().await.unwrap_or(false),
        "Bluetooth discovery is busy. Try again shortly."
    );
    Ok(Discovery::Shared)
}

pub(crate) async fn scan_window(
    bus: &Connection,
    duration: Duration,
    observe: impl FnMut(BtAddr, &AdvData) -> Result<()>,
) -> Result<()> {
    let adapter = adapter(bus).await?;
    let (sender, signals, discovery) = bounded(async {
        // The Matter UUID can appear only in ServiceData. Ask BlueZ to
        // forward repeats and select the UUID ourselves on each fresh signal.
        let filters = HashMap::from([
            ("Transport", Value::from("le")),
            ("DuplicateData", Value::from(true)),
        ]);
        let configured = adapter
            .call_method("SetDiscoveryFilter", &filters)
            .await
            .map_err(|_| anyhow!("Could not configure Bluetooth discovery"))?;
        let sender = configured
            .header()
            .sender()
            .context("Missing BlueZ bus identity")?
            .as_str()
            .to_owned();
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender("org.bluez")?
            .build();
        // Subscribe before StartDiscovery so its first advertisement cannot
        // race us. Neither a cached Device1 nor an RSSI change is a sighting.
        let signals = MessageStream::for_match_rule(rule, bus, Some(256))
            .await
            .map_err(|_| anyhow!("Could not listen for Bluetooth advertisements"))?;
        let discovery = start_discovery(
            async || adapter.call_method("StartDiscovery", &()).await,
            async || adapter.get_property("Discovering").await,
        )
        .await?;
        Ok((sender, signals, discovery))
    })
    .await?;

    // Drop the receiver before StopDiscovery so a full queue cannot block
    // its reply. Always release our own session before opening a GATT link.
    let result = listen(&sender, signals, duration, observe).await;
    if discovery == Discovery::Owned {
        bounded(async {
            adapter
                .call_method("StopDiscovery", &())
                .await
                .map_err(|_| anyhow!("Could not release BlueZ discovery session"))?;
            Ok(())
        })
        .await?;
    }
    result
}

async fn listen(
    sender: &str,
    mut signals: impl Stream<Item = zbus::Result<Message>> + Unpin,
    duration: Duration,
    mut observe: impl FnMut(BtAddr, &AdvData) -> Result<()>,
) -> Result<()> {
    let elapsed = async {
        Timer::after(duration).await;
        Ok(())
    };
    let receive = async {
        while let Some(Ok(message)) = signals.next().await {
            // zbus cannot resolve a well-known sender while matching locally.
            if message
                .header()
                .sender()
                .is_some_and(|name| name.as_str() == sender)
                && let Some((address, data)) = advertisement(message)
            {
                observe(address, &data)?;
            }
            // A busy adapter must not starve either timeout or Matter traffic.
            yield_now().await;
        }
        bail!("Bluetooth discovery stopped unexpectedly. Check BlueZ and try again.")
    };
    or(elapsed, receive).await
}

pub fn scan() -> Result<()> {
    eprintln!("Listening for Matter Bluetooth advertisements for 10 seconds…");
    let devices = nearby()?;
    if devices.is_empty() {
        println!(
            "No Matter devices found over Bluetooth. Put your Matter over Thread device in pairing mode near the gateway and scan again.\n\
             For example, press ON/OFF once on an unpaired IKEA GRILLPLATS. On an unpaired IKEA BILRESA, MYGGBETT, MYGGSPRAY or TIMMERFLOTTE, press the system button once."
        );
    }
    for device in devices {
        println!("{device}");
    }
    Ok(())
}

/// Advertiser addresses are only used for deduplication within this scan.
pub(crate) fn nearby() -> Result<Vec<String>> {
    let mut devices = HashMap::new();
    block_on(async {
        let bus = open_bluez().await?;
        let result = scan_window(&bus, Duration::from_secs(10), |address, data| {
            if devices.len() < 128 {
                devices.insert(address.0, (data.vid(), data.pid()));
            }
            Ok(())
        })
        .await;
        let _ = bus.close().await;
        result
    })?;
    let mut found = Vec::with_capacity(devices.len());
    for (vid, pid) in devices.values() {
        let product = product_label(*vid, *pid);
        found.push(format!("{product}  VID 0x{vid:04X}  PID 0x{pid:04X}"));
    }
    found.sort();
    Ok(found)
}

// A display hint shared with the dashboard. Regional GRILLPLATS models
// have several product IDs. Pairing verifies identity separately.
pub(crate) fn is_grillplats(vendor: u16, product: u16) -> bool {
    matches!((vendor, product), (0x117c, 0x1000 | 0x1003..=0x1008))
}

fn product_label(vendor: u16, product: u16) -> &'static str {
    match (vendor, product) {
        _ if is_grillplats(vendor, product) => "IKEA GRILLPLATS smart plug",
        (0x117c, 0x3000) => "IKEA MYGGSPRAY motion sensor",
        (0x117c, 0x8001) => "IKEA BILRESA dual button",
        (0x117c, 0x8005) => "IKEA TIMMERFLOTTE temperature and humidity sensor",
        (0x117c, 0x8007) => "IKEA MYGGBETT door/window sensor",
        (0x117c, _) => "IKEA",
        _ => "Matter",
    }
}

// run_central reconstructs the Device1 path in this same byte order.
fn address(path: &str) -> Option<BtAddr> {
    let mut fields = path.strip_prefix(HCI0)?.split('_');
    let mut bytes = [0; 6];
    for byte in &mut bytes {
        let part = fields.next()?;
        if part.len() != 2 {
            return None;
        }
        *byte = u8::from_str_radix(part, 16).ok()?;
    }
    fields.next().is_none().then_some(BtAddr(bytes))
}

fn advertisement(msg: Message) -> Option<(BtAddr, AdvData)> {
    if msg.message_type() != Type::Signal {
        return None;
    }
    let header = msg.header();
    let body = msg.body();
    let (peer, mut props) = match (header.interface()?.as_str(), header.member()?.as_str()) {
        ("org.freedesktop.DBus.ObjectManager", "InterfacesAdded") => {
            let (path, mut interfaces): (OwnedObjectPath, HashMap<String, Properties>) =
                body.deserialize().ok()?;
            (address(path.as_str())?, interfaces.remove(DEVICE)?)
        }
        ("org.freedesktop.DBus.Properties", "PropertiesChanged") => {
            let peer = address(header.path()?.as_str())?;
            let (iface, props, _): (String, Properties, Vec<String>) = body.deserialize().ok()?;
            if iface != DEVICE {
                return None;
            }
            (peer, props)
        }
        _ => return None,
    };
    let services = Properties::try_from(props.remove("ServiceData")?).ok()?;
    let (_, data) = services
        .into_iter()
        .find(|(uuid, _)| uuid.eq_ignore_ascii_case(MATTER))?;
    let bytes = Vec::<u8>::try_from(data).ok()?;
    Some((peer, AdvData::parse_service_data(&bytes)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::ObjectPath;

    #[test]
    fn maps_current_uid_for_host_and_rootless_bluez_clients() {
        assert_eq!(mapped_uid(1000, " 0 0 4294967295\n"), Some(1000));
        let podman = "0 1000 1\n1 100000 65536\n";
        assert_eq!(mapped_uid(0, podman), Some(1000));
        assert_eq!(mapped_uid(1, podman), Some(100000));
        assert_eq!(mapped_uid(65536, podman), Some(165535));
        assert_eq!(mapped_uid(65537, podman), None);
        // A non-root process can also have its own entry after a range.
        let keep_id = "0 100000 1000\n1000 1000 1\n1001 101000 64536\n";
        assert_eq!(mapped_uid(1000, keep_id), Some(1000));
        assert_eq!(mapped_uid(1002, keep_id), Some(101001));
    }

    #[test]
    fn unmapped_or_invalid_uids_have_no_fallback() {
        for mapping in ["", "1 1000 1", "0 1000 0", "0 1000", "0 x 1", "0 1000 1 2"] {
            assert_eq!(mapped_uid(0, mapping), None);
        }
        assert_eq!(mapped_uid(2, "0 4294967294 3"), None);
    }

    #[test]
    fn scan_labels_only_known_models_from_the_matching_vendor() {
        for product in [0x1000, 0x1003, 0x1004, 0x1005, 0x1006, 0x1007, 0x1008] {
            assert!(product_label(0x117c, product).contains("GRILLPLATS"));
        }
        assert!(product_label(0x117c, 0x8007).contains("MYGGBETT"));
        assert_eq!(product_label(0x117c, 0x1002), "IKEA");
        assert_eq!(product_label(0x1234, 0x1000), "Matter");
        assert_eq!(product_label(0x1234, 0x8007), "Matter");
    }

    fn props(uuid: &str, data: &[u8]) -> HashMap<&'static str, Value<'static>> {
        let services = HashMap::from([(uuid.to_owned(), Value::from(data.to_vec()))]);
        HashMap::from([("ServiceData", Value::from(services))])
    }

    const PATH: &str = "/org/bluez/hci0/dev_01_23_AB_CD_EF_45";
    const SENDER: &str = ":1.17";
    const DATA: &[u8] = &[0, 0x01, 0x0F, 0x7C, 0x11, 0x34, 0x12, 1];

    fn changed(path: &str, sender: &str, props: HashMap<&str, Value<'_>>) -> Message {
        Message::signal(path, "org.freedesktop.DBus.Properties", "PropertiesChanged")
            .unwrap()
            .sender(sender)
            .unwrap()
            .build(&(DEVICE, props, Vec::<String>::new()))
            .unwrap()
    }

    #[test]
    fn new_and_repeated_commissioning_advertisements() {
        let path = ObjectPath::try_from(PATH).unwrap();
        let info = props(MATTER, DATA);
        let added = Message::signal("/", "org.freedesktop.DBus.ObjectManager", "InterfacesAdded")
            .unwrap()
            .build(&(&path, HashMap::from([(DEVICE, &info)])))
            .unwrap();
        for msg in [
            added,
            changed(PATH, SENDER, props(&MATTER.to_uppercase(), DATA)),
        ] {
            let (peer, adv) = advertisement(msg).unwrap();
            assert_eq!(peer, BtAddr([0x01, 0x23, 0xab, 0xcd, 0xef, 0x45]));
            assert_eq!(
                (adv.discriminator(), adv.vid(), adv.pid()),
                (0xf01, 0x117c, 0x1234)
            );
            assert!(adv.additional_data());
        }
    }

    #[test]
    fn ignores_other_services_incomplete_and_non_commissioning_data() {
        for (uuid, data) in [("other", DATA), (MATTER, &[0; 7]), (MATTER, &[2; 8])] {
            assert_eq!(
                advertisement(changed(PATH, SENDER, props(uuid, data))),
                None
            );
        }
        for path in [
            "/org/bluez/hci1/dev_01_23_AB_CD_EF_45",
            "/org/bluez/hci0/dev_1_23_AB_CD_EF_45",
            "/org/bluez/hci0/dev_01_23_AB_CD_EF",
            "/org/bluez/hci0/dev_01_23_AB_CD_EF_45_67",
            "/org/bluez/hci0/dev_01_23_AB_CD_EF_45/service0001",
            "/org/bluez/hci0/dev_ZZ_23_AB_CD_EF_45",
        ] {
            assert_eq!(
                advertisement(changed(path, SENDER, props(MATTER, DATA))),
                None
            );
        }
    }

    #[test]
    fn only_fresh_service_data_reaches_the_observer_including_repeats() {
        use futures_lite::stream;
        let old = "/org/bluez/hci0/dev_01_02_03_04_05_06";
        let get = Message::method_call("/", "GetManagedObjects")
            .unwrap()
            .build(&())
            .unwrap();
        let objects = HashMap::from([(
            ObjectPath::try_from(old).unwrap(),
            HashMap::from([(DEVICE, props(MATTER, DATA))]),
        )]);
        let cached = Message::method_return(&get.header())
            .unwrap()
            .sender(SENDER)
            .unwrap()
            .build(&objects)
            .unwrap();
        let rssi = changed(old, SENDER, HashMap::from([("RSSI", Value::from(-60i16))]));
        let unrelated = changed(old, ":1.32", props(MATTER, DATA));
        let fresh = |v, p| changed(PATH, SENDER, props(MATTER, &[0, 1, 15, v, 0, p, 0, 0]));
        let signals = stream::iter(
            [
                cached,
                rssi,
                unrelated,
                fresh(7, 0),
                fresh(0, 9),
                fresh(0, 9),
                fresh(8, 9),
            ]
            .into_iter()
            .map(Ok),
        );
        let mut seen = Vec::new();
        let result = block_on(listen(
            SENDER,
            signals,
            Duration::from_secs(1),
            |peer, adv| {
                assert_eq!(Some(peer), address(PATH));
                seen.push((adv.vid(), adv.pid()));
                Ok(())
            },
        ));
        // A stream closed before the timeout cannot establish uniqueness.
        assert!(result.is_err());
        assert_eq!(seen, [(7, 0), (0, 9), (0, 9), (8, 9)]);
        assert!(
            block_on(listen(
                SENDER,
                stream::pending(),
                Duration::from_millis(1),
                |_, _| unreachable!()
            ))
            .is_ok()
        );
    }

    #[test]
    fn retries_start_without_taking_ownership_of_another_clients_scan() {
        let reply = || changed(PATH, SENDER, props(MATTER, DATA));
        let busy = || {
            zbus::Error::MethodError(
                "org.bluez.Error.InProgress".try_into().unwrap(),
                None,
                reply(),
            )
        };
        let retry = std::cell::Cell::new(true);
        let start = async || {
            if retry.replace(false) {
                Err(busy())
            } else {
                Ok(reply())
            }
        };
        assert_eq!(
            block_on(start_discovery(start, async || unreachable!())).unwrap(),
            Discovery::Owned
        );
        let active = block_on(start_discovery(async || Err(busy()), async || Ok(true)));
        assert_eq!(active.unwrap(), Discovery::Shared);
        assert!(block_on(start_discovery(async || Err(busy()), async || Ok(false))).is_err());
        assert!(
            block_on(start_discovery(
                async || Err(zbus::Error::InvalidReply),
                async || unreachable!()
            ))
            .is_err()
        );
    }
}
