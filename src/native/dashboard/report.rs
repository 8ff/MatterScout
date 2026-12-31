//! Human-readable hints from public cluster IDs. Labels are display-only.
//! Never infer a supported action from a cluster's presence.
use super::*;
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Deserialize)]
struct Summary {
    vendor_id: u16,
    product_id: u16,
    partial: bool,
    #[serde(default)]
    endpoints: Vec<Endpoint>,
}

#[derive(Deserialize)]
struct Endpoint {
    server_clusters: Option<Vec<Server>>,
}

#[derive(Deserialize)]
struct Server {
    id: u32,
    used_for_control: bool,
    used_for_events: bool,
    used_for_readings: bool,
}

// Common application clusters in the Matter data model. System and
// vendor-specific clusters remain visible by numeric ID in the JSON.
fn feature(id: u32) -> Option<&'static str> {
    Some(match id {
        6 => "On/off",
        8 => "Level control",
        47 => "Power source",
        59 => "Switch",
        69 => "Boolean state",
        80 => "Mode selection",
        86 => "Temperature control",
        92 => "Smoke and CO alarm",
        96 => "Operating state",
        129 => "Valve control",
        144 => "Electrical power",
        145 => "Electrical energy",
        257 => "Door lock",
        258 => "Window covering",
        513 => "Thermostat",
        514 => "Fan control",
        768 => "Color control",
        1024 => "Illuminance",
        1026 => "Temperature",
        1027 => "Pressure",
        1028 => "Flow",
        1029 => "Humidity",
        1030 => "Occupancy",
        1036 => "Carbon monoxide",
        1037 => "Carbon dioxide",
        1066 => "PM2.5",
        _ => return None,
    })
}

fn features(html: &mut String, endpoints: &[Endpoint]) {
    let mut used = BTreeSet::new();
    let mut other = BTreeSet::new();
    let mut total = 0;
    for endpoint in endpoints {
        for server in endpoint.server_clusters.iter().flatten() {
            total += 1;
            let Some(label) = feature(server.id) else {
                continue;
            };
            if server.used_for_control || server.used_for_events || server.used_for_readings {
                used.insert(label);
            } else {
                other.insert(label);
            }
        }
    }
    // One model can expose the same cluster on several endpoints.
    other.retain(|label| !used.contains(label));
    let labels = |items: BTreeSet<&str>, empty: &str| {
        if items.is_empty() {
            empty.to_owned()
        } else {
            items.into_iter().collect::<Vec<_>>().join(" · ")
        }
    };
    let count = endpoints.len();
    write!(
        html,
        r#"<dl class="report-features"><div><dt>Used by MatterScout</dt><dd>{}</dd></div>
<div><dt>Also advertised</dt><dd>{}</dd></div></dl>
<div class="report-caption"><strong>Full report</strong><small>{count} endpoint{} · {total} server cluster{}</small></div>"#,
        labels(used, "None in use"),
        labels(other, "No other common features identified"),
        if count == 1 { "" } else { "s" },
        if total == 1 { "" } else { "s" }
    )
    .unwrap();
}

/// Both representations use the same bounded JSON. The download requires
/// no browser script, server-side cache, filename input or second device read.
pub(in crate::native) fn support_report(theme: Theme, node: u64, report: &str) -> Option<String> {
    let Summary {
        vendor_id,
        product_id,
        partial,
        endpoints,
    } = serde_json::from_str(report).ok()?;
    let mut html = document("Device support report", &[DETAIL_STYLE], theme);
    html.push_str(BRAND);
    write!(
        html,
        r#"</div></header><main class="wrap report-page" id="main" tabindex="-1">
<section><div class="heading"><h2>Device support report</h2><a href="/device/{node}">Back to device</a></div>
<article><h3>Review before sharing</h3>
<p>Vendor ID <strong>{vendor_id}</strong> and product ID <strong>{product_id}</strong> identify the model.
The summary groups common features across endpoints. The file includes version numbers and capabilities. It excludes readings, names, serial numbers, setup codes and network details.</p>"#
    )
    .unwrap();
    if partial {
        html.push_str(r#"<p class="notice" role="status"><strong>Partial report.</strong> Some details were unavailable. You can share this file or wake the device and try again.</p>"#);
    }
    features(&mut html, &endpoints);
    write!(
        html,
        r#"<pre tabindex="0" role="region" aria-label="Report JSON"><code>{}</code></pre>
<div class="row"><a class="primary" download="matterscout-device-report.json" href="data:application/json;charset=utf-8,"#,
        escape(report)
    )
    .unwrap();
    for byte in report.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                html.push(char::from(byte));
            }
            _ => write!(html, "%{byte:02X}").unwrap(),
        }
    }
    write!(
        html,
        r#"">{} Download JSON</a><small>Nothing has been uploaded.</small></div>
<p class="hint">Describe what’s missing in a <strong>Device support request</strong> on GitHub. Issues are public. The file is optional. Review it first because GitHub uploads attachments immediately.</p>
</article></section></main></body></html>"#,
        icon("download")
    )
    .unwrap();
    Some(html)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paired_device_can_advertise_only_unsupported_features() {
        let report = serde_json::json!({
            "vendor_id": 123, "product_id": 7, "partial": false,
            "endpoints": [{"server_clusters":[
                {"id":257, "used_for_control":false, "used_for_events":false, "used_for_readings":false}
            ]}]
        });
        let html = support_report(Theme::default(), 4, &report.to_string()).unwrap();
        assert!(html.contains("Used by MatterScout</dt><dd>None in use</dd>"));
        assert!(html.contains("Also advertised</dt><dd>Door lock</dd>"));
        assert!(html.contains("1 endpoint · 1 server cluster<"));
        assert!(html.contains("Download JSON"));
    }

    #[test]
    fn advertising_a_cluster_does_not_make_it_a_control() {
        let report = serde_json::json!({
            "vendor_id": 123, "product_id": 7, "partial": false,
            "endpoints": [
                {"server_clusters":[
                    {"id":6, "used_for_control":true, "used_for_events":false, "used_for_readings":true},
                    {"id":8, "used_for_control":false, "used_for_events":false, "used_for_readings":false}
                ]},
                {"server_clusters":[
                    {"id":6, "used_for_control":false, "used_for_events":false, "used_for_readings":false},
                    {"id":305419896, "used_for_control":false, "used_for_events":false, "used_for_readings":false}
                ]},
                {}
            ]
        });
        let html = support_report(Theme::default(), 4, &report.to_string()).unwrap();
        let (header, raw) = html.split_once("<pre").unwrap();
        assert!(header.contains("Used by MatterScout</dt><dd>On/off</dd>"));
        assert!(header.contains("Also advertised</dt><dd>Level control</dd>"));
        assert!(header.contains("3 endpoints · 4 server clusters"));
        assert!(!header.contains("305419896") && raw.contains("305419896"));
        assert!(!html.contains("<form"));
    }
}
