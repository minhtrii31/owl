//! Temperature sensors of Apple chips. They are published as HID services,
//! readable by any process, through functions IOKit exports without headers.
use super::cf;
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOHIDEventSystemClientCreate(a: *const CFType) -> *const CFType;
    fn IOHIDEventSystemClientSetMatching(c: *const CFType, m: *const CFDictionary) -> i32;
    fn IOHIDEventSystemClientCopyServices(c: *const CFType) -> *const CFType;
    fn IOHIDServiceClientCopyEvent(s: *const CFType, kind: i64, o: i32, t: i64) -> *const CFType;
    fn IOHIDServiceClientCopyProperty(s: *const CFType, k: *const CFString) -> *const CFType;
    fn IOHIDEventGetFloatValue(e: *const CFType, field: i32) -> f64;
}

const TEMPERATURE: i64 = 15;

pub struct Sensors {
    list: Vec<(String, CFRetained<CFType>)>,
    _client: CFRetained<CFType>,
}

impl Sensors {
    pub fn open() -> Option<Self> {
        // SAFETY: create and copy functions return +1 objects or null.
        unsafe {
            let c = cf::own(IOHIDEventSystemClientCreate(std::ptr::null()))?;
            let m = CFDictionary::<CFString, CFNumber>::from_slices(
                &[
                    &*CFString::from_str("PrimaryUsagePage"),
                    &*CFString::from_str("PrimaryUsage"),
                ],
                &[&*CFNumber::new_i32(0xff00), &*CFNumber::new_i32(5)],
            );
            IOHIDEventSystemClientSetMatching(&raw const *c, (&raw const *m).cast());
            let all = cf::own(IOHIDEventSystemClientCopyServices(&raw const *c))?;
            let key = CFString::from_str("Product");
            let list = cf::items(&all)
                .into_iter()
                .filter_map(|s| {
                    let n = cf::own(IOHIDServiceClientCopyProperty(
                        &raw const *s,
                        &raw const *key,
                    ))?;
                    Some((cf::text(&n)?, s))
                })
                .collect();
            Some(Self { list, _client: c })
        }
    }

    /// Keeps only the sensors that `Temperatures::cpu` is made of, so that reading costs less.
    pub fn only_cpu(mut self) -> Self {
        let named = |s: &str| of_cpu(&s.to_lowercase());
        let some = self.list.iter().any(|(n, _)| named(n));
        self.list.retain(|(n, _)| {
            if some {
                named(n)
            } else {
                n.to_lowercase().contains("tdie")
            }
        });
        self
    }

    pub fn read(&self) -> Vec<(String, f64)> {
        self.list
            .iter()
            .filter_map(|(n, s)| {
                // SAFETY: the event is +1; the field is the temperature level.
                let t = unsafe {
                    let e = cf::own(IOHIDServiceClientCopyEvent(
                        &raw const **s,
                        TEMPERATURE,
                        0,
                        0,
                    ))?;
                    IOHIDEventGetFloatValue(&raw const *e, (TEMPERATURE as i32) << 16)
                };
                (1.0..130.0).contains(&t).then(|| (n.clone(), t))
            })
            .collect()
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, PartialEq)]
pub struct Temperatures {
    /// Mean over the cores that are on.
    pub cpu: Option<f64>,
    /// The hottest sensor. A mean hides it among cool ones.
    pub cpu_max: Option<f64>,
    pub gpu: Option<f64>,
    pub battery: Option<f64>,
    pub storage: Option<f64>,
    /// Every sensor as macOS names it.
    pub all: Vec<(String, f64)>,
}

/// Sensors inside a part of the chip that is switched off answer exactly 30 degrees.
fn asleep(name: &str, t: f64) -> bool {
    name.contains(" MTR ") && t == 30.0
}

fn of_cpu(name: &str) -> bool {
    name.contains("acc mtr") || name.contains("cpu")
}

/// Which part of the Mac a sensor name stands for. Names differ between chip generations.
pub fn group(mut all: Vec<(String, f64)>) -> Temperatures {
    all.sort_by(|a, b| a.0.cmp(&b.0));
    let on = |f: &dyn Fn(&str) -> bool| -> Vec<f64> {
        all.iter()
            .filter(|(n, t)| f(&n.to_lowercase()) && !asleep(n, *t))
            .map(|x| x.1)
            .collect()
    };
    let mean = |f: &dyn Fn(&str) -> bool| {
        let v = on(f);
        (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
    };
    let mut cores = on(&of_cpu);
    if cores.is_empty() {
        cores = on(&|n| n.contains("tdie"));
    }
    Temperatures {
        cpu: (!cores.is_empty()).then(|| cores.iter().sum::<f64>() / cores.len() as f64),
        cpu_max: cores.into_iter().reduce(f64::max),
        gpu: mean(&|n| n.contains("gpu")),
        battery: mean(&|n| n.contains("battery")),
        storage: mean(&|n| n.contains("nand")),
        all,
    }
}

/// A part of the Mac with every sensor in it: its name in macOS and what it says. None: it sleeps.
pub type Part = (&'static str, Vec<(String, Option<f64>)>);

/// Every sensor, by the part of the Mac it is in. macOS does not say which core a sensor of the
/// processor belongs to, only which kind of cores.
pub fn parts(all: &[(String, f64)]) -> Vec<Part> {
    const NAMES: &[&str] = &[
        "Efficiency cores",
        "Performance cores",
        "CPU",
        "GPU",
        "Neural Engine",
        "Image processor",
        "Chip",
        "Power controller",
        "Disk",
        "Battery",
        "Other sensors",
    ];
    let of = |n: &str| -> usize {
        let n = n.to_lowercase();
        let has = |k: &str| n.contains(k);
        match () {
            () if has("eacc") => 0,
            () if has("pacc") => 1,
            () if of_cpu(&n) => 2,
            () if has("gpu") => 3,
            () if n.starts_with("ane ") => 4,
            () if n.starts_with("isp ") => 5,
            () if has("soc") => 6,
            () if n.starts_with("pmu") => 7,
            () if has("nand") => 8,
            () if has("battery") => 9,
            () => 10,
        }
    };
    let mut v: Vec<Part> = NAMES.iter().map(|n| (*n, vec![])).collect();
    // A value for calibration stands among the sensors and never changes.
    for (n, t) in all.iter().filter(|x| !x.0.ends_with(" tcal")) {
        v[of(n)].1.push((n.clone(), (!asleep(n, *t)).then_some(*t)));
    }
    v.retain(|p| !p.1.is_empty());
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_sensor_is_listed_once_where_it_belongs() {
        let all: Vec<(String, f64)> = [
            ("ANE MTR Temp Sensor1", 30.0),
            ("GPU MTR Temp Sensor1", 41.0),
            ("NAND CH0 temp", 48.0),
            ("PMGR SOC Die Temp Sensor0", 50.0),
            ("PMU tcal", 51.9),
            ("PMU tdie1", 56.0),
            ("SOC MTR Temp Sensor0", 49.0),
            ("Something new", 33.0),
            ("eACC MTR Temp Sensor0", 47.0),
            ("gas gauge battery", 36.0),
            ("gas gauge battery", 39.0),
            ("pACC MTR Temp Sensor2", 52.0),
        ]
        .map(|(n, t)| (n.to_owned(), t))
        .to_vec();
        let v = parts(&all);
        let count = |k: &str| v.iter().find(|p| p.0 == k).map_or(0, |p| p.1.len());
        assert_eq!(v.iter().map(|p| p.1.len()).sum::<usize>(), all.len() - 1);
        assert_eq!((count("Chip"), count("Battery")), (2, 2));
        assert_eq!(count("Other sensors"), 1, "an unknown name is not lost");
        assert_eq!(
            v.iter().find(|p| p.0 == "Neural Engine").unwrap().1[0].1,
            None
        );
    }

    #[test]
    fn sensors_that_are_off_do_not_count() {
        let v = |l: &[(&str, f64)]| l.iter().map(|(n, t)| ((*n).to_owned(), *t)).collect();
        let t = group(v(&[
            ("GPU MTR Temp Sensor1", 30.0),
            ("GPU MTR Temp Sensor4", 46.0),
            ("pACC MTR Temp Sensor2", 48.0),
            ("eACC MTR Temp Sensor0", 46.0),
            ("gas gauge battery", 30.0),
        ]));
        assert_eq!(
            (t.gpu, t.cpu, t.cpu_max, t.battery),
            (Some(46.0), Some(47.0), Some(48.0), Some(30.0))
        );
        assert_eq!(group(v(&[("GPU MTR Temp Sensor1", 30.0)])).gpu, None);
    }
}
