//! Use the gateway's endpoint list as a hint. Every value, including both
//! Basic Information identifiers, comes from the operational Matter session.

use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use rs_matter::{
    crypto::Crypto,
    dm::clusters::decl::{
        basic_information::BasicInformationClient,
        boolean_state::BooleanStateClient,
        electrical_energy_measurement::{
            ElectricalEnergyMeasurementClient, EnergyMeasurementStruct,
        },
        electrical_power_measurement::ElectricalPowerMeasurementClient,
        illuminance_measurement::IlluminanceMeasurementClient,
        power_source::PowerSourceClient,
        relative_humidity_measurement::RelativeHumidityMeasurementClient,
    },
    error::{Error, ErrorCode},
    tlv::Nullable,
};

use super::controller::Device;

/// Guard against a stale node-to-product mapping. These are model identifiers,
/// never a replacement for device attestation during commissioning.
pub(super) async fn verify(d: &Device<'_, impl Crypto>, vendor: u16, product: u16) -> Result<()> {
    let info = d.exchange().await?.basic_information();
    ensure!(
        info.vendor_id_read(0).await? == vendor,
        "Unexpected Matter vendor ID"
    );
    let info = d.exchange().await?.basic_information();
    ensure!(
        info.product_id_read(0).await? == product,
        "Unexpected Matter product ID"
    );
    Ok(())
}

// Order the main measurements before optional detail and battery diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Power,
    Motion,
    Temperature,
    Humidity,
    Boolean,
    Illuminance,
    Watts,
    ImportedEnergy,
    Battery,
    Voltage,
}

fn parse(path: &str) -> Option<(Kind, u16)> {
    let (endpoint, suffix) = path.split_once('/')?;
    if !endpoint.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let ep: u16 = endpoint.parse().ok()?;
    let kind = match suffix {
        "6/0" => Kind::Power,
        "1030/0" => Kind::Motion,
        "1026/0" => Kind::Temperature,
        "1029/0" => Kind::Humidity,
        "69/0" => Kind::Boolean,
        "1024/0" => Kind::Illuminance,
        "144/8" => Kind::Watts,
        "145/1" => Kind::ImportedEnergy,
        "47/12" => Kind::Battery,
        "47/11" => Kind::Voltage,
        _ => return None,
    };
    (ep != u16::MAX).then_some((kind, ep))
}

pub(super) fn supported(path: &str) -> bool {
    parse(path).is_some()
}

/// Attributes available through a manual read, without a live subscription.
pub(super) fn on_demand(path: &str) -> Option<(&'static str, u16)> {
    let (kind, ep) = parse(path)?;
    let name = match kind {
        Kind::Illuminance => "illuminance_lux",
        Kind::Watts => "power_w",
        Kind::ImportedEnergy => "energy_imported_kwh",
        Kind::Battery => "battery_percent",
        Kind::Voltage => "battery_voltage_v",
        _ => return None,
    };
    Some((name, ep))
}

fn select(paths: &[String]) -> BTreeSet<(Kind, u16)> {
    paths.iter().filter_map(|path| parse(path)).collect()
}

pub(super) async fn read(d: &Device<'_, impl Crypto>, paths: &[String]) -> Result<Vec<String>> {
    let selected = select(paths);
    let mut lines = Vec::with_capacity(selected.len());
    for (kind, ep) in selected {
        let value = kind
            .read(d, ep)
            .await
            .with_context(|| format!("Reading {kind:?} on endpoint {ep}"))?;
        lines.push(format!("endpoint {ep}  {value}"));
    }
    Ok(lines)
}

fn measured<T>(name: &str, raw: Option<T>, format: impl FnOnce(T) -> String) -> String {
    let value = raw.map(format).unwrap_or_else(|| "unavailable".into());
    format!("{name} {value}")
}

pub(super) fn temperature(raw: Option<i16>) -> String {
    measured("temperature", raw.filter(|&v| v >= -27315), |v| {
        let c = f64::from(v) / 100.0;
        format!("{c:.2} °C ({:.2} °F)", c * 1.8 + 32.0)
    })
}

pub(super) fn humidity(raw: Option<u16>) -> String {
    measured("humidity", raw.filter(|&v| v <= 10000), |v| {
        format!("{:.2} %", f64::from(v) / 100.0)
    })
}

fn battery(raw: Option<u8>) -> String {
    measured("battery", raw.filter(|&v| v <= 200), |v| {
        format!("{} %", f64::from(v) / 2.0)
    })
}

fn illuminance(raw: Option<u16>) -> String {
    measured("illuminance", raw.filter(|&v| v != u16::MAX), |v| match v {
        0 => "below measurement range".into(),
        _ => format!("{:.1} lx", 10f64.powf(f64::from(v - 1) / 10000.0)),
    })
}

// CumulativeEnergyImported is nullable and optional. Its Energy field (tag 0)
// counts milliwatt-hours. Preserve the counter's full precision when showing kWh.
fn imported_energy(sample: Result<Nullable<EnergyMeasurementStruct<'_>>, Error>) -> Result<String> {
    let raw = match sample {
        Ok(value) => value.into_option().map(|s| s.energy()).transpose()?,
        Err(e)
            if matches!(
                e.code(),
                ErrorCode::AttributeNotFound | ErrorCode::ClusterNotFound
            ) =>
        {
            None
        }
        Err(e) => return Err(e.into()),
    };
    Ok(measured("energy imported", raw, |mwh| {
        let magnitude = mwh.unsigned_abs();
        let sign = if mwh < 0 { "-" } else { "" };
        let kwh = format!(
            "{sign}{}.{:06}",
            magnitude / 1_000_000,
            magnitude % 1_000_000
        );
        format!("{} kWh", kwh.trim_end_matches('0').trim_end_matches('.'))
    }))
}

impl Kind {
    async fn read(self, d: &Device<'_, impl Crypto>, ep: u16) -> Result<String> {
        Ok(match self {
            Self::Power => if d.power(ep).await? { "on" } else { "off" }.into(),
            Self::Motion => if d.motion(ep).await? {
                "motion detected"
            } else {
                "motion clear"
            }
            .into(),
            Self::Temperature => temperature(d.temperature(ep).await?),
            Self::Humidity => {
                let sensor = d.exchange().await?.relative_humidity_measurement();
                humidity(sensor.measured_value_read(ep).await?.into_option())
            }
            Self::Boolean => {
                // Without the Descriptor device type, this could also be a leak sensor.
                let sensor = d.exchange().await?.boolean_state();
                format!("boolean state {}", sensor.state_value_read(ep).await?)
            }
            Self::Illuminance => {
                let sensor = d.exchange().await?.illuminance_measurement();
                illuminance(sensor.measured_value_read(ep).await?.into_option())
            }
            Self::Watts => {
                let meter = d.exchange().await?.electrical_power_measurement();
                let raw = meter.active_power_read(ep).await?;
                measured("active power", raw.into_option(), |v| {
                    format!("{} W", v as f64 / 1000.0)
                })
            }
            Self::ImportedEnergy => {
                let meter = d.exchange().await?.electrical_energy_measurement();
                meter
                    .cumulative_energy_imported_read_with(ep, imported_energy)
                    .await??
            }
            Self::Battery => {
                let source = d.exchange().await?.power_source();
                battery(source.bat_percent_remaining_read(ep).await?.into_option())
            }
            Self::Voltage => {
                let source = d.exchange().await?.power_source();
                let raw = source.bat_voltage_read(ep).await?;
                measured("battery voltage", raw.into_option(), |v| {
                    format!("{:.3} V", f64::from(v) / 1000.0)
                })
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_only_known_numeric_paths_in_priority_order() {
        for path in ["0/47/12", "1/6/0", "1/1026/0", "2/1029/0", "2/1030/0"] {
            assert!(supported(path));
        }
        for path in [
            "*/6/0",
            "+1/6/0",
            "65535/6/0",
            "1/6/0/0",
            "1/40/15",
            "0/59/1",
        ] {
            assert!(!supported(path));
        }
        let paths = ["0/47/12", "2/1030/0", "1/1024/0", "2/1030/0"].map(String::from);
        assert_eq!(
            select(&paths).into_iter().collect::<Vec<_>>(),
            [
                (Kind::Motion, 2),
                (Kind::Illuminance, 1),
                (Kind::Battery, 0)
            ]
        );
    }

    #[test]
    fn respects_matter_units_and_missing_values() {
        assert_eq!(temperature(Some(2175)), "temperature 21.75 °C (71.15 °F)");
        assert_eq!(temperature(Some(-340)), "temperature -3.40 °C (25.88 °F)");
        assert_eq!(temperature(Some(i16::MIN)), "temperature unavailable");
        assert_eq!(humidity(Some(5560)), "humidity 55.60 %");
        assert_eq!(humidity(Some(10001)), "humidity unavailable");
        assert_eq!(illuminance(Some(20001)), "illuminance 100.0 lx");
        assert_eq!(illuminance(Some(0)), "illuminance below measurement range");
        assert_eq!(battery(Some(187)), "battery 93.5 %");
        assert_eq!(battery(None), "battery unavailable");
        assert_eq!(battery(Some(201)), "battery unavailable");
    }

    #[test]
    fn decodes_import_counter_without_conflating_missing_and_zero() -> Result<()> {
        use rs_matter::tlv::{FromTLV, TLVElement};

        fn reading(mwh: i64) -> Result<String> {
            // Anonymous structure, context tag 0 signed 64-bit value, end.
            let mut raw = vec![0x15, 0x23, 0];
            raw.extend(mwh.to_le_bytes());
            raw.push(0x18);
            let value = Nullable::from_tlv(&TLVElement::new(&raw))?;
            imported_energy(Ok(value))
        }
        assert_eq!(reading(0)?, "energy imported 0 kWh");
        assert_eq!(reading(1_234_500)?, "energy imported 1.2345 kWh");
        assert_eq!(reading(1)?, "energy imported 0.000001 kWh");
        assert_eq!(
            imported_energy(Ok(Nullable::none()))?,
            "energy imported unavailable"
        );
        assert_eq!(
            imported_energy(Err(ErrorCode::AttributeNotFound.into()))?,
            "energy imported unavailable"
        );
        assert!(imported_energy(Err(ErrorCode::Failure.into())).is_err());
        Ok(())
    }
}
