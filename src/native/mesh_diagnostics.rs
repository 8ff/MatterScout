//! Read Thread radio identities over the node's authenticated Matter exchange.
//! Addresses are transient join keys. Keep them out of logs and the dashboard.
use anyhow::{Result, bail, ensure};
use rs_matter::{
    crypto::Crypto,
    dm::clusters::decl::{
        general_diagnostics::{InterfaceTypeEnum, NetworkInterface},
        thread_network_diagnostics::NeighborTableStruct,
    },
    im::{AttrPath, AttrResp, GenericPath, ImClient},
    tlv::{FromTLV, Nullable, TLVElement},
};

use super::controller::Device;

#[derive(Default)]
pub(super) struct Radio {
    pub rloc: Option<u16>,
    pub extended: Option<u64>,
    pub children: Vec<RadioChild>,
}

pub(super) struct RadioChild {
    pub rloc: u16,
    pub extended: u64,
    pub age: u32,
    pub average: Option<i8>,
    pub last: Option<i8>,
    pub lq: Option<u8>,
}

pub(super) async fn sample(d: &Device<'_, impl Crypto>, router: bool) -> Result<Radio> {
    let paths = [(53, 64), (53, 63), (51, 0), (53, 7)].map(|(cluster, attr)| {
        AttrPath::from_gp(&GenericPath::new(Some(0), Some(cluster), Some(attr)))
    });
    let paths = &paths[..if router { 4 } else { 3 }];
    let mut chunk = d
        .exchange()
        .await?
        .read_with(|req| req.attr_requests_from(paths)?.fabric_filtered(true)?.end())
        .await?;
    let mut radio = Radio::default();
    let mut interfaces = false;
    let mut neighbors = false;
    loop {
        if let Some(reports) = chunk.response()?.attr_reports {
            for report in reports.iter() {
                // Older devices may omit either diagnostic cluster or an
                // individual optional attribute.
                let AttrResp::Data(data) = report? else {
                    continue;
                };
                let path = data.path.to_gp();
                ensure!(
                    data.path.node.is_none_or(|id| id == d.node)
                        && paths.iter().any(|p| p.to_gp() == path),
                    "Unexpected radio diagnostic response"
                );
                let index = data.path.list_index;
                match path.not_wildcard()? {
                    (0, 53, 64) if index.is_none() => {
                        if let Some(id) = Nullable::<u16>::from_tlv(&data.data)?.into_option() {
                            ensure!(valid_locator(id), "Invalid Thread locator");
                            merge(&mut radio.rloc, id)?;
                        }
                    }
                    (0, 53, 63) if index.is_none() => {
                        if let Some(id) = Nullable::<u64>::from_tlv(&data.data)?.into_option() {
                            ensure!(valid_address(id), "Invalid Thread address");
                            merge(&mut radio.extended, id)?;
                        }
                    }
                    (0, 51, 0) => list(&mut interfaces, index, data.data, |v| radio.interface(v))?,
                    (0, 53, 7) => list(&mut neighbors, index, data.data, |v| radio.neighbor(v))?,
                    _ => bail!("Invalid radio diagnostic path"),
                }
            }
        }
        match chunk.complete().await? {
            Some(next) => chunk = next,
            None => break,
        }
    }
    for child in &radio.children {
        ensure!(
            radio
                .rloc
                .is_none_or(|parent| parent == child.rloc & !0x03ff)
                && radio.extended != Some(child.extended),
            "Inconsistent Thread parent and child"
        );
    }
    Ok(radio)
}

// A list starts with an array. Later chunks can append a single element
// with a null ListIndex. Indexed replacements are not part of a read.
fn list(
    started: &mut bool,
    index: Option<Nullable<u16>>,
    value: TLVElement<'_>,
    mut accept: impl FnMut(TLVElement<'_>) -> Result<()>,
) -> Result<()> {
    if let Some(index) = index {
        ensure!(
            *started && index.is_none(),
            "Invalid diagnostic list append"
        );
        return accept(value);
    }
    ensure!(!*started, "Duplicate diagnostic list");
    *started = true;
    for item in value.array()?.iter() {
        accept(item?)?;
    }
    Ok(())
}

fn merge<T: Eq + Copy>(slot: &mut Option<T>, value: T) -> Result<()> {
    ensure!(
        slot.is_none_or(|old| old == value),
        "Conflicting Thread identity"
    );
    *slot = Some(value);
    Ok(())
}

fn valid_locator(id: u16) -> bool {
    // Router ID 63 is reserved for anycast, child IDs run from 1 to 511.
    id >> 10 <= 62 && id & 0x03ff <= 511
}

fn valid_address(id: u64) -> bool {
    id != 0 && id != u64::MAX
}

impl Radio {
    fn interface(&mut self, value: TLVElement<'_>) -> Result<()> {
        let interface = NetworkInterface::new(value);
        if !matches!(interface.r#type(), Ok(InterfaceTypeEnum::Thread))
            || !interface.is_operational()?
        {
            return Ok(());
        }
        if let Ok(bytes) = interface.hardware_address()?.0.try_into() {
            let id = u64::from_be_bytes(bytes);
            if valid_address(id) {
                merge(&mut self.extended, id)?;
            }
        }
        for ip in interface.i_pv_6_addresses()?.iter() {
            let ip = ip?;
            // Only a mesh-local RLOC has the IID 0000:00ff:fe00:xxxx.
            // The last two bytes of an ordinary EID have no routing meaning.
            if ip.len() == 16 && ip[0] == 0xfd && ip[8..14] == [0, 0, 0, 0xff, 0xfe, 0] {
                let id = u16::from_be_bytes([ip[14], ip[15]]);
                if valid_locator(id) {
                    merge(&mut self.rloc, id)?;
                }
            }
        }
        Ok(())
    }

    fn neighbor(&mut self, value: TLVElement<'_>) -> Result<()> {
        let neighbor = NeighborTableStruct::new(value);
        if !neighbor.is_child()? {
            return Ok(());
        }
        let rloc = neighbor.rloc_16()?;
        let extended = neighbor.ext_address()?;
        ensure!(
            valid_locator(rloc)
                && rloc & 0x03ff != 0
                && valid_address(extended)
                && self.children.iter().all(|c| c.rloc != rloc
                    && c.extended != extended
                    && c.rloc >> 10 == rloc >> 10),
            "Invalid or conflicting Thread child"
        );
        self.children.push(RadioChild {
            rloc,
            extended,
            age: neighbor.age()?,
            average: neighbor.average_rssi()?.into_option().filter(|&v| v != 127),
            last: neighbor.last_rssi()?.into_option().filter(|&v| v != 127),
            lq: neighbor.lqi().ok().filter(|&v| v <= 3),
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rs_matter::{
        tlv::{
            TLVTag::{Anonymous, Context},
            TLVWrite,
        },
        utils::storage::WriteBuf,
    };

    #[test]
    fn fallback_requires_active_thread_and_a_real_locator() -> Result<()> {
        let mut radio = Radio::default();
        for (kind, up, ip, expected) in [
            (2, true, "fd00::ff:fe00:401", None),
            (4, false, "fd00::ff:fe00:401", None),
            (4, true, "fd00::401", None),
            (4, true, "fd00::ff:fe00:fc00", None),
            (4, true, "fd00::ff:fe00:401", Some(0x401)),
        ] {
            let mut buf = [0; 80];
            let mut w = WriteBuf::new(&mut buf);
            w.start_struct(&Anonymous)?;
            w.bool(&Context(1), up)?;
            w.str(&Context(4), &0x1234_u64.to_be_bytes())?;
            w.start_array(&Context(6))?;
            w.str(&Anonymous, &ip.parse::<std::net::Ipv6Addr>()?.octets())?;
            w.end_container()?;
            w.u8(&Context(7), kind)?;
            w.end_container()?;
            radio.interface(TLVElement::new(w.as_slice()))?;
            assert_eq!(radio.rloc, expected);
            assert_eq!(radio.extended, (kind == 4 && up).then_some(0x1234));
        }
        assert!(merge(&mut radio.rloc, 0x0402).is_err());
        Ok(())
    }

    #[test]
    fn child_list_accepts_valid_chunks_and_ignores_peer_routers() -> Result<()> {
        let mut radio = Radio::default();
        let mut started = false;
        let mut buf = [0; 80];
        let mut w = WriteBuf::new(&mut buf);
        w.start_struct(&Anonymous)?;
        w.u64(&Context(0), 0x1234)?;
        w.u32(&Context(1), 20)?;
        w.u16(&Context(2), 0x401)?;
        w.u8(&Context(5), 3)?;
        w.i8(&Context(6), -63)?;
        w.null(&Context(7))?;
        w.bool(&Context(13), true)?;
        w.end_container()?;
        let row = TLVElement::new(w.as_slice());
        let append = || Some(Nullable::none());
        assert!(list(&mut started, append(), row.clone(), |v| radio.neighbor(v)).is_err());
        // Initial array contains a neighbor with IsChild=false.
        let array = TLVElement::new(&[0x16, 0x15, 0x28, 13, 0x18, 0x18]);
        list(&mut started, None, array, |v| radio.neighbor(v))?;
        list(&mut started, append(), row.clone(), |v| radio.neighbor(v))?;
        assert_eq!(radio.children.len(), 1);
        let c = &radio.children[0];
        assert_eq!(
            (c.age, c.average, c.last, c.lq),
            (20, Some(-63), None, Some(3))
        );
        assert!(radio.neighbor(row).is_err());
        Ok(())
    }
}
