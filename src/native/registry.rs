//! Resolve the gateway’s own Thread devices through the OTBR service registry.
//! Every match must have a current lease on this fabric.
use std::net::{Ipv6Addr, SocketAddrV6};

use anyhow::{Result, bail, ensure};
use futures_lite::future::{block_on, or};
use rs_matter::transport::{
    Transport,
    network::mdns::{DottedName, MdnsBrowseMatch, MdnsBrowseQuery, MdnsRemoteService},
};

use crate::stack;

pub fn list() -> Result<()> {
    let entries = summary()?;
    if entries.is_empty() {
        println!("No active Matter service registrations on this Thread router.");
    } else {
        println!("Thread registrations  •  a lease can remain after power loss");
        for line in entries {
            println!("{line}");
        }
    }
    Ok(())
}

pub(super) fn summary() -> Result<Vec<String>> {
    let services = stack::thread_services()?;
    let nodes = browse(&services)?;
    let mut entries = Vec::new();
    let mut last = None;
    let mut group = 0;
    for (fabric, node) in nodes {
        if last != Some(fabric) {
            group += 1;
            last = Some(fabric);
        }
        entries.push(format!("fabric {group}  node {node}  registered"));
    }
    Ok(entries)
}

#[derive(PartialEq)]
enum Service<'a> {
    Operational(&'a str),
    Commissionable,
}

struct Registration<'a> {
    service: Service<'a>,
    leased: bool,
    port: u16,
    addresses: &'a str,
    txt: &'a str,
}

// ot-ctl lists an unindented service name followed by its indented fields.
// Keep all fields scoped to the same record, including after a deleted entry.
fn registrations(services: &str) -> Result<Vec<Registration<'_>>> {
    let mut lines = services.lines().peekable();
    let mut active = Vec::new();
    while let Some(line) = lines.next() {
        if line == "Done" {
            ensure!(lines.next().is_none(), "Unexpected Thread registry data");
            return Ok(active);
        }
        let Some((name, service)) = line.split_once('.') else {
            continue;
        };
        let hex = |s: &str| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit());
        let service = if service.eq_ignore_ascii_case("_matter._tcp.default.service.arpa.")
            && name.split_once('-').is_some_and(|(f, n)| hex(f) && hex(n))
        {
            Service::Operational(name)
        } else if service.eq_ignore_ascii_case("_matterc._udp.default.service.arpa.") && hex(name) {
            Service::Commissionable
        } else {
            continue;
        };
        let mut deleted = true;
        let mut lease = None;
        let mut port = 0;
        let mut addresses = "";
        let mut txt = "";
        while let Some(field) = lines.next_if(|line| line.starts_with(char::is_whitespace)) {
            let Some((key, value)) = field.trim().split_once(':') else {
                continue;
            };
            let value = value.trim();
            match key {
                "deleted" => deleted = value != "false",
                "remaining lease" => {
                    lease = Some(value.parse::<f64>().is_ok_and(|s| s.is_finite() && s > 0.0))
                }
                "port" => port = value.parse().unwrap_or(0),
                "addresses" => addresses = value,
                "TXT" => txt = value,
                _ => {}
            }
        }
        // Older registry listings without a lease can still be browsed,
        // but resolving a destination always requires a positive lease.
        if !deleted && lease != Some(false) {
            active.push(Registration {
                service,
                leased: lease == Some(true),
                port,
                addresses,
                txt,
            });
        }
    }
    bail!("Incomplete Thread service registry response")
}

// OTBR prints TXT values as hexadecimal octets. Each digit in the ASCII
// decimal D and CM fields is one octet between 0x30 and 0x39.
#[cfg(test)]
fn txt_number(txt: &str, key: &str) -> Option<u16> {
    txt_decimal(txt, key, 4)?.try_into().ok()
}

fn txt_decimal(txt: &str, key: &str, max_digits: usize) -> Option<u32> {
    let mut fields = txt
        .strip_prefix('[')?
        .strip_suffix(']')?
        .split(',')
        .filter_map(|kv| kv.trim().split_once('='))
        .filter(|(name, _)| name.eq_ignore_ascii_case(key));
    let (_, digits) = fields.next()?;
    let (octets, remainder) = digits.as_bytes().as_chunks::<2>();
    if fields.next().is_some() || !remainder.is_empty() || !(1..=max_digits).contains(&octets.len())
    {
        return None;
    }
    octets.iter().try_fold(0u32, |n, pair| match pair {
        [b'3', digit @ b'0'..=b'9'] => n.checked_mul(10u32)?.checked_add(u32::from(digit - b'0')),
        _ => None,
    })
}

fn endpoints(
    services: &str,
    matches: impl Fn(&Registration<'_>) -> bool,
) -> Result<Vec<SocketAddrV6>> {
    let mut peers = Vec::new();
    for reg in registrations(services)? {
        if !reg.leased || reg.port == 0 || !matches(&reg) {
            continue;
        }
        if let Some(list) = reg
            .addresses
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
        {
            for address in list.split(',') {
                if let Ok(ip) = address.trim().parse::<Ipv6Addr>()
                    && ip.is_unique_local()
                {
                    peers.push(SocketAddrV6::new(ip, reg.port, 0, 0));
                }
            }
        }
    }
    peers.sort_unstable();
    peers.dedup();
    Ok(peers)
}

#[cfg(test)]
fn pairing(services: &str, discriminator: u16) -> Result<Option<SocketAddrV6>> {
    ensure!(discriminator <= 0xfff, "Invalid Matter discriminator");
    let peers = endpoints(services, |reg| {
        reg.service == Service::Commissionable
            && txt_number(reg.txt, "D") == Some(discriminator)
            && matches!(txt_number(reg.txt, "CM"), Some(1 | 2))
    })?;
    match peers.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(*one)),
        _ => bail!("Multiple pairing endpoints match. Close other pairing windows and retry."),
    }
}

pub(super) fn operational(
    services: &str,
    compressed_fabric_id: u64,
    node: u64,
) -> Result<Vec<SocketAddrV6>> {
    ensure!(
        (1..=0xffff_ffef_ffff_ffff).contains(&node),
        "Invalid Matter node"
    );
    let wanted = format!("{compressed_fabric_id:016x}-{node:016x}");
    endpoints(
        services,
        |reg| matches!(reg.service, Service::Operational(name) if name.eq_ignore_ascii_case(&wanted)),
    )
}

/// The slow-poll intervals advertised by battery devices control when the
/// first encrypted session may be established without needless retransmits.
pub(super) fn session_txt(
    services: &str,
    fabric: u64,
    node: u64,
    peer: SocketAddrV6,
) -> Result<Vec<(&'static str, String)>> {
    let wanted = format!("{fabric:016x}-{node:016x}");
    for reg in registrations(services)? {
        if reg.leased
            && reg.port == peer.port()
            && matches!(reg.service, Service::Operational(name) if name.eq_ignore_ascii_case(&wanted))
            && reg
                .addresses
                .trim_matches(['[', ']'])
                .split(',')
                .any(|ip| ip.trim().parse::<Ipv6Addr>().ok().as_ref() == Some(peer.ip()))
        {
            return Ok(["SII", "SAI", "SAT", "ICD"]
                .into_iter()
                .filter_map(|name| {
                    let n = txt_decimal(reg.txt, name, 10)?;
                    let ok = match name {
                        "ICD" => n <= 1,
                        "SAT" => n <= u16::MAX as u32,
                        _ => (1..=3_600_000).contains(&n),
                    };
                    ok.then(|| (name, n.to_string()))
                })
                .collect());
        }
    }
    Ok(Vec::new())
}

fn browse(services: &str) -> Result<Vec<(u64, u64)>> {
    let names: Vec<_> = registrations(services)?
        .into_iter()
        .filter_map(|reg| match reg.service {
            Service::Operational(name) => Some(name),
            Service::Commissionable => None,
        })
        .collect();
    let query = MdnsBrowseQuery::Operational {
        compressed_fabric_id: None,
    };
    let transport = Transport::new(None);
    let mut nodes = Vec::new();
    let browser = async {
        transport
            .browse(&query, 20, |found| {
                if let MdnsBrowseMatch::Operational {
                    compressed_fabric_id,
                    node_id,
                } = found
                    && (1..=0xffff_ffef_ffff_ffff).contains(&node_id)
                {
                    nodes.push((compressed_fabric_id, node_id));
                }
            })
            .await?;
        Ok(())
    };
    // rs-matter de-duplicates per fabric and asks for more windows when
    // there are more nodes than its internal buffer holds.
    let source = async {
        let responder = transport.mdns_responder();
        loop {
            ensure!(
                responder.wait_browse_request().await == query,
                "Unexpected discovery query"
            );
            for name in &names {
                transport.try_deposit_mdns_browse(&MdnsRemoteService {
                    instance_name: DottedName(name),
                    port: None,
                    addrs: std::iter::empty::<std::net::IpAddr>(),
                    txt: std::iter::empty(),
                    scope_id: 0,
                });
            }
        }
    };
    block_on(or(browser, source))?;
    Ok(nodes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAIR: &str = "0123456789ABCDEF._matterc._udp";
    const NODE: &str = "00000000000000AB-0000000000000010._matter._tcp";

    fn registration(instance: &str, addresses: &str) -> String {
        format!(
            "{instance}.default.service.arpa.\n    deleted: false\n    port: 5541\n    remaining lease: 0.001\n    remaining key-lease: 100.000\n    TXT: [VP=31, D=31323334, CM=32, PI=]\n    addresses: [{addresses}]\n"
        )
    }

    #[test]
    fn preserves_sleepy_device_timing_only_on_the_right_address() {
        let record = registration(NODE, "fd00::1")
            .replace("PI=", "SII=3137303030, SAI=32353030, SAT=31303030, ICD=30");
        let services = format!("{record}Done");
        let peer = "[fd00::1]:5541".parse().unwrap();
        assert_eq!(
            session_txt(&services, 0xab, 16, peer).unwrap(),
            [
                ("SII", "17000".into()),
                ("SAI", "2500".into()),
                ("SAT", "1000".into()),
                ("ICD", "0".into())
            ]
        );
        assert!(
            session_txt(&services, 0xab, 16, "[fd00::2]:5541".parse().unwrap())
                .unwrap()
                .is_empty()
        );
        assert!(session_txt(&services, 0xac, 16, peer).unwrap().is_empty());
        assert!(txt_decimal("[SII=39393939393939393939]", "SII", 10).is_none());
    }

    #[test]
    fn match_long_discriminator_and_reject_ambiguous_windows() {
        let first = registration(PAIR, "fd00::1");
        let alias = registration("123456789ABCDEF0._MATTERC._UDP", "fd00::1");
        let data = format!("{first}{alias}Done\n");
        assert_eq!(
            pairing(&data, 1234).unwrap(),
            Some("[fd00::1]:5541".parse().unwrap())
        );
        assert_eq!(pairing(&data, 1235).unwrap(), None);
        assert!(pairing(&data, 4096).is_err());
        let second = alias.replace("fd00::1", "fd00::2");
        let err = pairing(&format!("{first}{second}Done"), 1234).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Multiple pairing endpoints match. Close other pairing windows and retry."
        );
    }

    #[test]
    fn require_live_commissioning_mode_and_complete_decimal_txt() {
        let data = registration(PAIR, "fd00::1") + "Done";
        assert!(
            pairing(&data.replace("CM=32", "cm=31"), 1234)
                .unwrap()
                .is_some()
        );
        for invalid in ["CM=30", "CM=33", "CM=2", "CM=", "CM=32, CM=30", "other=32"] {
            assert_eq!(
                pairing(&data.replace("CM=32", invalid), 1234).unwrap(),
                None
            );
        }
        for invalid in ["D=3132333", "D=31323334, d=31", "other=31323334"] {
            assert_eq!(
                pairing(&data.replace("D=31323334", invalid), 1234).unwrap(),
                None
            );
        }
        assert!(
            pairing(&data.replace("31323334", "30"), 0)
                .unwrap()
                .is_some()
        );
        assert!(
            pairing(&data.replace("31323334", "34303935"), 4095)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn resolve_only_unique_thread_addresses_on_the_requested_fabric() {
        let first = registration(
            NODE,
            "::1, fe80::1, 2001:db8::1, fd00::2, fd00::1, 192.0.2.1",
        );
        let second = registration(NODE, "fd00::2");
        let other = registration(PAIR, "fd00::3");
        let data = format!("{first}{second}{other}Done\n");
        assert_eq!(
            operational(&data, 0xab, 16).unwrap(),
            ["[fd00::1]:5541", "[fd00::2]:5541"].map(|s| s.parse::<SocketAddrV6>().unwrap())
        );
        assert!(operational(&data, 0xac, 16).unwrap().is_empty());
        assert!(operational(&data, 0xab, 17).unwrap().is_empty());
        assert_eq!(
            pairing(&data, 1234).unwrap(),
            Some("[fd00::3]:5541".parse().unwrap())
        );
    }

    #[test]
    fn skip_deleted_expired_and_malformed_destinations() {
        let data = registration(PAIR, "fd00::1") + &registration(NODE, "fd00::1");
        assert!(operational(&data, 0xab, 16).is_err());
        assert!(pairing(&data, 1234).is_err());
        for (key, value) in [
            ("deleted: false", "deleted: true"),
            ("deleted: false", ""),
            ("remaining lease: 0.001", "remaining lease: 0.000"),
            ("remaining lease: 0.001", "remaining lease: -1"),
            ("remaining lease: 0.001", ""),
            ("5541", "0"),
            ("5541", "65536"),
            ("fd00::1", "fe80::1"),
            ("default.service.arpa.", "local."),
        ] {
            let invalid = data.replace(key, value) + "Done";
            assert!(operational(&invalid, 0xab, 16).unwrap().is_empty());
            assert!(pairing(&invalid, 1234).unwrap().is_none());
        }
    }

    #[test]
    fn discovery_is_fabric_scoped_and_skips_old_and_unpaired_services() {
        let mut data = String::new();
        for id in (1..=10).rev().chain([2, 0, u64::MAX]) {
            data.push_str(&format!("000000000000000A-{id:016x}._matter._tcp.default.service.arpa.\n    deleted: false\n"));
        }
        data.push_str("000000000000000b-0000000000000002._matter._tcp.default.service.arpa.\n    deleted: false\n");
        data.push_str("000000000000000b-0000000000000003._matter._tcp.default.service.arpa.\n    deleted: true\n");
        data.push_str("000000000000000b-0000000000000004._matterc._udp.default.service.arpa.\n    deleted: false\n");
        data.push_str("000000000000000b-XXXXXXXXXXXXXXXX._matter._tcp.default.service.arpa.\n    deleted: false\n");
        assert!(browse(&data).is_err());
        data.push_str("Done\n");
        let expected: Vec<_> = (1..=10).map(|n| (10, n)).chain([(11, 2)]).collect();
        assert_eq!(browse(&data).unwrap(), expected);
    }
}
