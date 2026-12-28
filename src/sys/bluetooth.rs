//! Charge of connected Bluetooth devices. The report behind System Information
//! covers every kind and, unlike the Bluetooth framework, needs no permission.
use serde::Serialize;

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Device {
    pub name: String,
    pub kind: String,
    /// "Battery", "Left", "Right", "Case" with percent.
    pub levels: Vec<(String, i64)>,
}

pub fn devices() -> Vec<Device> {
    let o = crate::run::tool(
        "/usr/sbin/system_profiler",
        &["SPBluetoothDataType", "-json"],
    );
    parse(&o.out)
}

fn parse(json: &str) -> Vec<Device> {
    let v: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let mut out = Vec::new();
    for c in v["SPBluetoothDataType"].as_array().into_iter().flatten() {
        for d in c["device_connected"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| d.as_object())
            .flatten()
        {
            let (name, d) = d;
            let levels: Vec<(String, i64)> = [
                ("Battery", "device_batteryLevelMain"),
                ("Battery", "device_batteryLevel"),
                ("Left", "device_batteryLevelLeft"),
                ("Right", "device_batteryLevelRight"),
                ("Case", "device_batteryLevelCase"),
            ]
            .iter()
            .filter_map(|(l, k)| {
                Some((
                    (*l).to_owned(),
                    d[*k].as_str()?.trim_end_matches('%').trim().parse().ok()?,
                ))
            })
            .collect();
            out.push(Device {
                name: name.clone(),
                kind: d["device_minorType"].as_str().unwrap_or("Device").into(),
                levels,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_levels() {
        let d = parse(
            r#"{"SPBluetoothDataType":[{"device_connected":[{"Pods":{"device_minorType":"Headphones","device_batteryLevelLeft":"80%","device_batteryLevelCase":"5 %"}},{"Mouse":{}}]}]}"#,
        );
        assert_eq!(d[0].levels, vec![("Left".into(), 80), ("Case".into(), 5)]);
        assert!(d[1].levels.is_empty());
        assert!(parse("nonsense").is_empty());
    }
}
