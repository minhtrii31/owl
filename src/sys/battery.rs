//! The built-in battery.
use super::{cf, iokit};
use objc2_core_foundation::CFDictionary;
use serde::Serialize;
use std::sync::Mutex;
use std::time::{Duration, Instant};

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
    /// What the power adapter could give.
    pub adapter_watts: Option<i64>,
    /// What it gives right now.
    pub adapter_now: Option<f64>,
}

type Profile = (Option<i64>, Option<bool>);

/// Changes over weeks, so it is read a few times a day; what could not be read is tried again
/// soon. `system_profiler` is the only source of the figures System Settings shows.
fn profile() -> Profile {
    static P: Mutex<Option<(Instant, Profile)>> = Mutex::new(None);
    let mut p = P.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, v)) = &*p
        && at.elapsed() < keeps(v)
    {
        return *v;
    }
    let v =
        parse(&crate::run::tool("/usr/sbin/system_profiler", &["SPPowerDataType", "-json"]).out);
    *p = Some((Instant::now(), v));
    v
}

fn keeps(v: &Profile) -> Duration {
    Duration::from_secs(if *v == (None, None) { 60 } else { 6 * 3600 })
}

/// The maximum capacity, and whether macOS says that the battery needs service. A word that is
/// not known says nothing.
fn parse(s: &str) -> Profile {
    let word = |k: &str| s.split(&format!("\"{k}\"")).nth(1)?.split('"').nth(1);
    (
        word("sppower_battery_health_maximum_capacity")
            .and_then(|v| v.trim_end_matches('%').parse().ok()),
        match word("sppower_battery_health") {
            Some("Good" | "Normal") => Some(false),
            Some(
                "Fair"
                | "Poor"
                | "Check Battery"
                | "Service Battery"
                | "Service Recommended"
                | "Replace Soon"
                | "Replace Now",
            ) => Some(true),
            _ => None,
        },
    )
}

pub fn health() -> Option<i64> {
    profile().0
}

/// Does macOS say that the battery needs service?
pub fn worn() -> Option<bool> {
    profile().1
}

/// Without the health, which takes long to find out.
pub fn read() -> Option<Battery> {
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
        health: None,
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
            .or_else(|| s.sub("BatteryData", "Temperature"))
            .map(|t| t as f64 / 100.0)
            .filter(|t| (1.0..100.0).contains(t)),
        adapter_watts: adapter.filter(|_| plugged),
        adapter_now: s
            .sub("PowerTelemetryData", "SystemPowerIn")
            .map(|mw| mw as f64 / 1000.0)
            .filter(|w| plugged && (0.0..500.0).contains(w)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_macos_says_that_a_battery_needs_service() {
        let t = |w: &str| {
            parse(&format!(
                r#"{{"sppower_battery_health" : "{w}", "sppower_battery_health_maximum_capacity" : "71%"}}"#
            ))
        };
        assert_eq!(
            t("Good"),
            (Some(71), Some(false)),
            "a low capacity alone is no fault"
        );
        assert_eq!(t("Poor"), (Some(71), Some(true)));
        assert_eq!(t("Something new"), (Some(71), None));
        assert_eq!(parse(""), (None, None));
        assert!(keeps(&parse("")) < keeps(&t("Good")), "tried again soon");
    }
}
