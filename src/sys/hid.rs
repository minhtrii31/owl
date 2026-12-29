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
    /// The hottest core. A mean hides it among cool ones.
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

#[cfg(test)]
mod tests {
    use super::*;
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
