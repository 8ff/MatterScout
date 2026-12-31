use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use mdns_sd::{RecvTimeoutError, ServiceDaemon, ServiceEvent, TxtProperties};

type Records = BTreeMap<String, TxtProperties>;

pub fn scan() -> Result<()> {
    let mdns = ServiceDaemon::new()?;
    let thread = mdns.browse("_meshcop._udp.local.")?;
    let matter = mdns.browse("_matterc._udp.local.")?;
    let mut routers = Records::new();
    let mut devices = Records::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        for (rx, records) in [(&thread, &mut routers), (&matter, &mut devices)] {
            match rx.recv_timeout(Duration::from_millis(25)) {
                Ok(ServiceEvent::ServiceResolved(service)) => {
                    records.insert(
                        service.fullname.to_ascii_lowercase(),
                        service.txt_properties,
                    );
                }
                Ok(ServiceEvent::ServiceRemoved(_, name)) => {
                    records.remove(&name.to_ascii_lowercase());
                }
                Err(RecvTimeoutError::Disconnected) => bail!("mDNS discovery stopped early"),
                _ => {}
            }
        }
    }
    mdns.shutdown()?;

    println!("Thread border routers found on the LAN  {}", routers.len());
    for router in routers.values() {
        println!("  {}", describe(router));
    }
    if network_count(&routers) > 1 {
        println!(
            "Multiple Thread networks detected. Check which network the commissioning device uses."
        );
    }
    let open = devices.values().filter(|txt| window_open(txt)).count();
    println!("Matter pairing windows advertised on the LAN  {open}");
    println!("New devices advertising only over Bluetooth won't appear in this scan.");
    Ok(())
}

fn describe(txt: &TxtProperties) -> String {
    let field = |key| {
        txt.get_property_val_str(key)
            .filter(|s| !s.is_empty())
            .unwrap_or("?")
            .escape_debug()
    };
    format!(
        "{} {} · Thread {} · network \"{}\"",
        field("vn"),
        field("mn"),
        field("tv"),
        field("nn")
    )
}

fn network_count(routers: &Records) -> usize {
    // Compare the binary extended PAN IDs without printing them. Names can collide.
    routers
        .values()
        .filter_map(|txt| txt.get_property_val("xp").flatten())
        .filter(|xp| xp.len() == 8)
        .collect::<HashSet<_>>()
        .len()
}

fn window_open(txt: &TxtProperties) -> bool {
    matches!(txt.get_property_val_str("CM"), Some("1" | "2"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdns_sd::IntoTxtProperties;

    #[test]
    fn escapes_terminal_controls_and_omits_private_fields() {
        let txt = [("nn", "home\n\x1b[1m"), ("id", "private")]
            .as_slice()
            .into_txt_properties();
        assert_eq!(
            describe(&txt),
            r#"? ? · Thread ? · network "home\n\u{1b}[1m""#
        );
    }

    #[test]
    fn counts_distinct_valid_network_ids_even_with_the_same_name() {
        let records = ["12345678", "12345678", "abcdefgh", ""]
            .into_iter()
            .enumerate()
            .map(|(i, xp)| {
                (
                    i.to_string(),
                    [("nn", "Home"), ("xp", xp)]
                        .as_slice()
                        .into_txt_properties(),
                )
            })
            .collect();
        assert_eq!(network_count(&records), 2);
    }

    #[test]
    fn counts_only_open_pairing_windows() {
        for mode in ["0", "1", "2", ""] {
            let txt = [("CM", mode)].as_slice().into_txt_properties();
            assert_eq!(window_open(&txt), mode == "1" || mode == "2");
        }
    }
}
