//! Energy used by CPU, GPU and Neural Engine, from the counters `powermetrics`
//! reads. The library has no header, so it is looked up at run time.
use super::cf;
use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType};
use std::ffi::{CStr, c_void};
use std::time::Instant;

type P = *const CFType;

#[derive(Clone, Copy)]
struct Api {
    copy_channels: unsafe extern "C" fn(P, P, u64, u64, u64) -> P,
    subscribe: unsafe extern "C" fn(P, P, *mut P, u64, P) -> P,
    sample: unsafe extern "C" fn(P, P, P) -> P,
    delta: unsafe extern "C" fn(P, P, P) -> P,
    name: unsafe extern "C" fn(P) -> P,
    unit: unsafe extern "C" fn(P) -> P,
    value: unsafe extern "C" fn(P, i32) -> i64,
}

impl Api {
    #[allow(clippy::missing_transmute_annotations)] // the field types say it
    fn load() -> Option<Self> {
        static CACHE: std::sync::OnceLock<Option<Api>> = std::sync::OnceLock::new();
        *CACHE.get_or_init(|| {
            // SAFETY: libIOReport is opened at most once per process and closed if any symbol is missing.
            unsafe {
                let l = libc::dlopen(c"/usr/lib/libIOReport.dylib".as_ptr(), libc::RTLD_LAZY);
                if l.is_null() {
                    return None;
                }
                let f = |n: &CStr| {
                    let p = libc::dlsym(l, n.as_ptr());
                    (!p.is_null()).then_some(p)
                };
                let (
                    Some(copy_channels),
                    Some(subscribe),
                    Some(sample),
                    Some(delta),
                    Some(name),
                    Some(unit),
                    Some(value),
                ) = (
                    f(c"IOReportCopyChannelsInGroup"),
                    f(c"IOReportCreateSubscription"),
                    f(c"IOReportCreateSamples"),
                    f(c"IOReportCreateSamplesDelta"),
                    f(c"IOReportChannelGetChannelName"),
                    f(c"IOReportChannelGetUnitLabel"),
                    f(c"IOReportSimpleGetIntegerValue"),
                )
                else {
                    libc::dlclose(l);
                    return None;
                };
                Some(Self {
                    copy_channels: std::mem::transmute::<*mut c_void, _>(copy_channels),
                    subscribe: std::mem::transmute::<*mut c_void, _>(subscribe),
                    sample: std::mem::transmute::<*mut c_void, _>(sample),
                    delta: std::mem::transmute::<*mut c_void, _>(delta),
                    name: std::mem::transmute::<*mut c_void, _>(name),
                    unit: std::mem::transmute::<*mut c_void, _>(unit),
                    value: std::mem::transmute::<*mut c_void, _>(value),
                })
            }
        })
    }
}

pub struct Energy {
    api: Api,
    sub: CFRetained<CFType>,
    chans: CFRetained<CFType>,
    last: Option<(CFRetained<CFType>, Instant)>,
    cpu_filter: CpuFilter,
}

#[derive(Default)]
struct CpuFilter {
    prev_ok: bool,
}

impl CpuFilter {
    /// Drops CPU readings that follow a zero/missing/bad sample or exceed what the Mac can draw.
    /// For ordinary processes on macOS 27.3.1, "CPU Energy" normally reads zero and occasionally
    /// flushes an accumulated burst in one delta, producing impossible wattage spikes.
    fn filter(&mut self, cpu: Option<f64>, system_watts: Option<f64>) -> Option<f64> {
        let c = cpu.filter(|v| v.is_finite() && *v > 0.0);
        let limit = match system_watts.filter(|s| s.is_finite() && *s > 0.0) {
            Some(sys) => sys * 1.25 + 1.5,
            None => 300.0,
        };
        let plausible = c.is_some_and(|v| v <= limit);
        let out = if self.prev_ok && plausible { c } else { None };
        self.prev_ok = plausible;
        out
    }

    fn reset(&mut self) {
        self.prev_ok = false;
    }
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize, PartialEq)]
pub struct Watts {
    /// None when macOS withholds the CPU counters or emits unreliable bursts.
    pub cpu: Option<f64>,
    pub gpu: f64,
    pub ane: f64,
}

impl Energy {
    pub fn open() -> Option<Self> {
        let api = Api::load()?;
        let g = CFString::from_str("Energy Model");
        let nul = std::ptr::null();
        // SAFETY: functions named copy or create return +1 objects or null.
        unsafe {
            let c = cf::own((api.copy_channels)((&raw const *g).cast(), nul, 0, 0, 0))?;
            let m = objc2_core_foundation::CFMutableDictionary::new_copy(
                None,
                0,
                c.downcast_ref::<CFDictionary>(),
            )?;
            let mut out = nul;
            let sub = cf::own((api.subscribe)(
                nul,
                (&raw const *m).cast(),
                &mut out,
                0,
                nul,
            ))?;
            Some(Self {
                api,
                sub,
                chans: cf::own(out)?,
                last: None,
                cpu_filter: CpuFilter::default(),
            })
        }
    }

    /// Average power since the previous call.
    pub fn read(&mut self, system_watts: Option<f64>) -> Option<Watts> {
        let nul = std::ptr::null();
        // SAFETY: as in `open`; channel dictionaries live as long as the delta.
        unsafe {
            let Some(now) = cf::own((self.api.sample)(
                &raw const *self.sub,
                &raw const *self.chans,
                nul,
            )) else {
                self.cpu_filter.reset();
                return None;
            };
            let t = Instant::now();
            let old = self.last.replace((now.clone(), t));
            let Some((old, t0)) = old else {
                self.cpu_filter.reset();
                return None;
            };
            let Some(d) = cf::own((self.api.delta)(&raw const *old, &raw const *now, nul)) else {
                self.cpu_filter.reset();
                return None;
            };
            let Some(list) = d
                .downcast_ref::<CFDictionary>()
                .and_then(|d| cf::get(d, "IOReportChannels"))
            else {
                self.cpu_filter.reset();
                return None;
            };
            let secs = t.duration_since(t0).as_secs_f64().max(0.05);
            let mut w = Watts::default();
            let mut cpu_j = 0.0;
            let mut cpu_seen = false;
            for c in cf::items(&list) {
                let text = |p: P| {
                    p.cast::<CFString>()
                        .as_ref()
                        .map(|s| s.to_string())
                        .unwrap_or_default()
                };
                let n = text((self.api.name)(&raw const *c));
                let scale = match text((self.api.unit)(&raw const *c)).trim() {
                    "mJ" => 1e-3,
                    "uJ" => 1e-6,
                    "nJ" => 1e-9,
                    _ => continue,
                };
                let raw = (self.api.value)(&raw const *c, 0);
                if raw <= 0 {
                    continue;
                }
                let j = raw as f64 * scale;
                let v = j / secs;
                if !v.is_finite() {
                    continue;
                }
                if n.ends_with("CPU Energy") {
                    cpu_j += j;
                    cpu_seen = true;
                } else if n.ends_with("GPU Energy") {
                    w.gpu += v;
                } else if n.starts_with("ANE") {
                    w.ane += v;
                }
            }
            let cpu = cpu_seen.then_some(cpu_j / secs);
            w.cpu = self.cpu_filter.filter(cpu, system_watts);
            Some(w)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_filter_rejects_bursts_and_requires_steady_readings() {
        let mut f = CpuFilter::default();
        // Zeros followed by a deferred burst (huge or plausible) are dropped.
        assert_eq!(f.filter(None, Some(7.4)), None);
        assert_eq!(f.filter(Some(1156.4), Some(7.4)), None);
        assert_eq!(f.filter(None, Some(8.3)), None);
        assert_eq!(f.filter(Some(5.0), Some(8.3)), None);

        // Two consecutive bursts exceeding system power are both dropped, and reset trust.
        let mut f = CpuFilter::default();
        assert_eq!(f.filter(Some(713.6), Some(11.3)), None);
        assert_eq!(f.filter(Some(800.0), Some(11.3)), None);
        assert_eq!(f.filter(Some(6.0), Some(11.3)), None);
        // A second consecutive plausible reading is accepted.
        assert_eq!(f.filter(Some(6.2), Some(11.3)), Some(6.2));

        // Without system power, implausible spikes and non-finite/non-positive values are dropped.
        let mut f = CpuFilter::default();
        assert_eq!(f.filter(Some(713.6), None), None);
        assert_eq!(f.filter(Some(f64::NAN), None), None);
        assert_eq!(f.filter(Some(f64::INFINITY), None), None);
        assert_eq!(f.filter(Some(-1.0), None), None);
        assert_eq!(f.filter(Some(0.0), None), None);
        assert_eq!(f.filter(Some(5.2), None), None);
        assert_eq!(f.filter(Some(5.4), None), Some(5.4));
        // A missing/errored sample resets trust so the next reading must prove itself again.
        f.reset();
        assert_eq!(f.filter(Some(5.5), None), None);
        assert_eq!(f.filter(Some(5.6), None), Some(5.6));
    }
    /// Shows what this chip offers: cargo test channels -- --ignored --nocapture
    #[test]
    #[ignore = "prints hardware details"]
    fn channels() {
        let Some(e) = Energy::open() else { return };
        // SAFETY: as in `read`.
        unsafe {
            let a = cf::own((e.api.sample)(
                &raw const *e.sub,
                &raw const *e.chans,
                std::ptr::null(),
            ))
            .unwrap();
            std::thread::sleep(std::time::Duration::from_secs(1));
            let b = cf::own((e.api.sample)(
                &raw const *e.sub,
                &raw const *e.chans,
                std::ptr::null(),
            ))
            .unwrap();
            let d = cf::own((e.api.delta)(
                &raw const *a,
                &raw const *b,
                std::ptr::null(),
            ))
            .unwrap();
            for c in cf::items(
                &cf::get(
                    d.downcast_ref::<CFDictionary>().unwrap(),
                    "IOReportChannels",
                )
                .unwrap(),
            ) {
                let t = |p: P| {
                    p.cast::<CFString>()
                        .as_ref()
                        .map(|s| s.to_string())
                        .unwrap_or_default()
                };
                println!(
                    "{} {} {}",
                    t((e.api.name)(&raw const *c)),
                    t((e.api.unit)(&raw const *c)),
                    (e.api.value)(&raw const *c, 0)
                );
            }
        }
    }
}
