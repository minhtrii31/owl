//! The built-in battery.
use super::{cf, iokit};
use objc2_core_foundation::CFDictionary;
use serde::Serialize;
use std::sync::OnceLock;

#[derive(Clone, Default, Debug, Serialize, PartialEq)]
pub struct Battery {
    pub percent: i64,
    pub charging: bool,
    pub plugged: bool,
    pub cycles: Option<i64>,
    /// Maximum capacity in percent, as in System Settings.
    pub health: Option<i64>,
    pub minutes_left: Option<i64>,
    pub minutes_to_full: Option<i64>,
    /// Watts flowing into (+) or out of (-) the battery.
    pub watts: Option<f64>,
    pub celsius: Option<f64>,
    pub adapter_watts: Option<i64>,
}

/// Changes over weeks, so it is read once. `system_profiler` is the only source of the figure System Settings shows.
pub fn health() -> Option<i64> {
    static H: OnceLock<Option<i64>> = OnceLock::new();
    *H.get_or_init(|| {
        let o = crate::run::tool("/usr/sbin/system_profiler", &["SPPowerDataType", "-json"]).out;
        let v = o
            .split("\"sppower_battery_health_maximum_capacity\"")
            .nth(1)?;
        v.split('"').nth(1)?.trim_end_matches('%').parse().ok()
    })
}

pub fn read(with_health: bool) -> Option<Battery> {
    let s = iokit::services("AppleSmartBattery").into_iter().next()?;
    if !s.flag("BatteryInstalled") {
        return None;
    }
    let max = s.num("MaxCapacity").filter(|m| *m > 0)?;
    let volts = s.num("Voltage").map(|v| v as f64 / 1000.0);
    let amps = s
        .num("InstantAmperage")
        .or_else(|| s.num("Amperage"))
        .map(|a| a as f64 / 1000.0);
    let mins = |k: &str| s.num(k).filter(|m| (1..6000).contains(m));
    let (charging, plugged) = (s.flag("IsCharging"), s.flag("ExternalConnected"));
    let adapter = s
        .get("AdapterDetails")
        .and_then(|a| cf::num(&*cf::get(a.downcast_ref::<CFDictionary>()?, "Watts")?))
        .filter(|w| *w > 0);
    Some(Battery {
        percent: (s.num("CurrentCapacity")? * 100 / max).clamp(0, 100),
        charging,
        plugged,
        cycles: s.num("CycleCount"),
        health: if with_health { health() } else { None },
        minutes_left: if plugged {
            None
        } else {
            mins("AvgTimeToEmpty")
        },
        minutes_to_full: if charging {
            mins("AvgTimeToFull")
        } else {
            None
        },
        watts: volts.zip(amps).map(|(v, a)| v * a),
        celsius: s
            .num("Temperature")
            .or_else(|| s.num("VirtualTemperature"))
            .map(|t| t as f64 / 100.0)
            .filter(|t| (1.0..100.0).contains(t)),
        adapter_watts: adapter,
    })
}
