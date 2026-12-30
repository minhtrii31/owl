//! Core data structures, histograms, impact classification, and merging rules for usage tracking.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Schema version for persisted usage records and CLI JSON output.
pub const SCHEMA_VERSION: u32 = 1;

/// Shortest time a peak is taken over, everywhere in Owl. Programs of this user are read at least
/// every two seconds while the display is on.
pub const PEAK_WINDOW_SECS: f64 = 1.0;

/// Default CPU temperature threshold (°C) that opens a hot period.
pub const DEFAULT_HOT_C: f64 = 80.0;

/// Most space all of it may take on disk.
pub const MAX_STORAGE_BYTES: u64 = 20_000_000;

/// Days for which graphs and single runs are kept.
pub const DETAIL_DAYS: u32 = 7;

/// What kind of program or build an entry represents.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum BuildKind {
    #[default]
    Installed,
    System,
    Debug,
    Release,
    AppBundle,
    Compiling,
    Standalone,
}

impl BuildKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Installed => "App",
            Self::System => "macOS",
            Self::Debug => "Debug build",
            Self::Release => "Release build",
            Self::AppBundle => "Project app",
            Self::Compiling => "Compiling",
            Self::Standalone => "Program",
        }
    }

    pub fn is_compiling(self) -> bool {
        self == Self::Compiling
    }
}

/// Identifies a specific build of an app or executable.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct BuildKey {
    #[serde(rename = "v", default)]
    pub version: String,
    #[serde(rename = "x", default)]
    pub exe_id: String,
}

impl BuildKey {
    pub fn id(&self) -> String {
        let short = self.short_exe();
        match (self.version.is_empty(), short.is_empty()) {
            (true, true) => "unknown".into(),
            (false, true) => self.version.clone(),
            (true, false) => short.to_owned(),
            (false, false) => format!("{}@{short}", self.version),
        }
    }

    pub fn short_exe(&self) -> &str {
        let s = self.exe_id.strip_prefix("sha:").unwrap_or(&self.exe_id);
        let n = s.len().min(8);
        &s[..n]
    }

    pub fn display(&self) -> String {
        let short = self.short_exe();
        match (self.version.is_empty(), short.is_empty()) {
            (true, true) => "Unknown build".into(),
            (false, true) => self.version.clone(),
            (true, false) => short.to_owned(),
            (false, false) => format!("{} · {short}", self.version),
        }
    }
}

/// Bucket edges for sparse histograms so aggregates and p95 merge associatively.
pub const CPU_EDGES: &[f64] = &[
    0.05, 0.1, 0.2, 0.35, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 5.0, 7.0, 10.0, 15.0, 20.0, 25.0,
    30.0, 40.0, 50.0, 65.0, 80.0, 100.0, 125.0, 150.0, 200.0, 250.0, 300.0, 400.0, 500.0, 700.0,
    1000.0, 1500.0, 2000.0,
];

pub const MEM_EDGES: &[f64] = &[
    1e6, 1.5e6, 2e6, 3e6, 4e6, 6e6, 8e6, 12e6, 16e6, 24e6, 32e6, 40e6, 48e6, 64e6, 80e6, 96e6,
    128e6, 160e6, 192e6, 256e6, 320e6, 384e6, 512e6, 640e6, 768e6, 1e9, 1.25e9, 1.5e9, 2e9, 2.5e9,
    3e9, 4e9, 6e9, 8e9, 12e9, 16e9, 24e9, 32e9, 48e9, 64e9,
];

pub const GPU_EDGES: &[f64] = &[
    0.1, 0.25, 0.5, 1.0, 2.0, 3.5, 5.0, 7.5, 10.0, 15.0, 20.0, 30.0, 40.0, 50.0, 65.0, 80.0, 95.0,
    100.0,
];

/// Which figure a histogram bin belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Cpu = 0,
    Gpu = 1,
    Mem = 2,
}

impl Kind {
    fn edges(self) -> &'static [f64] {
        match self {
            Self::Cpu => CPU_EDGES,
            Self::Gpu => GPU_EDGES,
            Self::Mem => MEM_EDGES,
        }
    }
}

/// Sparse histograms of all figures in one sorted list. The weight of a bin is time in tenths
/// of a second, so a percentile says how much of the time was spent below it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hist(Vec<(u16, u32)>);

impl Hist {
    fn bins(&self, kind: Kind) -> &[(u16, u32)] {
        let at = |k: u16| self.0.partition_point(|b| b.0 < k * 64);
        &self.0[at(kind as u16)..at(kind as u16 + 1)]
    }

    fn add(&mut self, id: u16, weight: u32) {
        match self.0.binary_search_by_key(&id, |b| b.0) {
            Ok(i) => self.0[i].1 = self.0[i].1.saturating_add(weight),
            Err(i) => {
                if self.0.len() == self.0.capacity() {
                    self.0.reserve_exact(4);
                }
                self.0.insert(i, (id, weight));
            }
        }
    }

    pub fn record(&mut self, kind: Kind, value: f64, secs: f64) {
        if value.is_finite() && value >= 0.0 && secs > 0.0 {
            let i = kind.edges().partition_point(|&e| value > e) as u16;
            self.add(kind as u16 * 64 + i, ((secs * 10.0).round() as u32).max(1));
        }
    }

    pub fn merge(&mut self, other: &Self) {
        for &(id, w) in &other.0 {
            self.add(id, w);
        }
    }

    /// What is left after taking away a part that was recorded into both.
    fn minus(&self, part: &Self) -> Self {
        let mut out = self.clone();
        for &(id, w) in &part.0 {
            if let Ok(i) = out.0.binary_search_by_key(&id, |b| b.0) {
                out.0[i].1 = out.0[i].1.saturating_sub(w);
            }
        }
        out.0.retain(|b| b.1 > 0);
        out
    }

    /// Quantile `q` from 0 to 1, interpolated within its bin.
    pub fn quantile(&self, kind: Kind, q: f64) -> Option<f64> {
        let bins = self.bins(kind);
        let total: u64 = bins.iter().map(|b| u64::from(b.1)).sum();
        let target = total as f64 * q.clamp(0.0, 1.0);
        let mut seen = 0.0;
        for &(id, w) in bins {
            let w = f64::from(w);
            if seen + w >= target {
                let (lo, hi) = range(kind, id);
                return Some(lo + (hi - lo) * ((target - seen) / w).clamp(0.0, 1.0));
            }
            seen += w;
        }
        None
    }

    /// Seconds spent in bins that reach `value` or more.
    fn secs_from(&self, kind: Kind, value: f64) -> f64 {
        self.bins(kind)
            .iter()
            .filter(|b| range(kind, b.0).1 >= value)
            .map(|b| f64::from(b.1) / 10.0)
            .sum()
    }
}

fn range(kind: Kind, id: u16) -> (f64, f64) {
    let e = kind.edges();
    let i = (id % 64) as usize;
    let last = e[e.len() - 1];
    (
        if i == 0 {
            0.0
        } else {
            e[(i - 1).min(e.len() - 1)]
        },
        e.get(i).copied().unwrap_or(last * 1.25),
    )
}

/// Counters and distributions of one app, build or state. They add up: merging two of them gives
/// the same figures as recording everything into one. Every group of figures has its own time,
/// which stays 0 when macOS did not tell them, so that they are shown as unknown and not as 0.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Metrics {
    pub secs: f64,
    pub samples: u64,
    pub cpu_secs: f64,
    pub cpu_total_ns: u64,
    /// Highest share of one core over `PEAK_WINDOW_SECS` or longer.
    pub cpu_peak: f64,
    pub pcpu_total_ns: u64,
    /// Processor energy only; macOS does not tell that of other parts per process.
    pub energy_secs: f64,
    pub energy_total_nj: u64,
    pub mem_secs: f64,
    pub mem_weighted_sum: f64,
    pub mem_last: Option<u64>,
    pub mem_peak: Option<u64>,
    pub io_secs: f64,
    pub disk_read_bytes: u64,
    pub disk_write_bytes: u64,
    pub wakeups_total: u64,
    pub gpu_secs: f64,
    pub gpu_total_ns: u64,
    pub gpu_peak: f64,
    /// Work macOS did for this app, and work this app did for others. Never added to its own.
    pub billed_sys_ns: u64,
    pub serviced_sys_ns: u64,
    pub hist: Hist,
}

/// What happened during one interval. `None` is a figure macOS did not tell.
#[derive(Clone, Copy, Debug, Default)]
pub struct Observation {
    pub dt_secs: f64,
    pub cpu_ns: Option<u64>,
    pub pcpu_ns: Option<u64>,
    pub gpu_ns: Option<u64>,
    pub energy_nj: Option<u64>,
    pub mem_bytes: Option<u64>,
    pub mem_peak_bytes: Option<u64>,
    pub disk_read: Option<u64>,
    pub disk_write: Option<u64>,
    pub wakeups: Option<u64>,
    pub billed_sys_ns: u64,
    pub serviced_sys_ns: u64,
}

impl Metrics {
    pub fn record(&mut self, o: &Observation) {
        let dt = o.dt_secs;
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        self.secs += dt;
        self.samples += 1;
        if let Some(ns) = o.cpu_ns {
            self.cpu(ns, dt);
        }
        if let Some(ns) = o.gpu_ns {
            self.gpu(ns, dt);
        }
        if let Some(nj) = o.energy_nj {
            self.energy_secs += dt;
            self.energy_total_nj += nj;
        }
        if let Some(mem) = o.mem_bytes {
            self.mem_secs += dt;
            self.mem_weighted_sum += mem as f64 * dt;
            self.mem_last = Some(mem);
            self.hist.record(Kind::Mem, mem as f64, dt);
        }
        self.mem_peak = self.mem_peak.max(o.mem_bytes).max(o.mem_peak_bytes);
        if o.disk_read.is_some() || o.disk_write.is_some() || o.wakeups.is_some() {
            self.io_secs += dt;
            self.disk_read_bytes += o.disk_read.unwrap_or(0);
            self.disk_write_bytes += o.disk_write.unwrap_or(0);
            self.wakeups_total += o.wakeups.unwrap_or(0);
        }
        self.pcpu_total_ns += o.pcpu_ns.unwrap_or(0);
        self.billed_sys_ns += o.billed_sys_ns;
        self.serviced_sys_ns += o.serviced_sys_ns;
    }

    /// Processor time that was read on its own schedule.
    pub fn cpu(&mut self, ns: u64, dt: f64) {
        let pct = ns as f64 / (dt * 1e7);
        self.cpu_secs += dt;
        self.cpu_total_ns += ns;
        self.hist.record(Kind::Cpu, pct, dt);
        if dt >= PEAK_WINDOW_SECS * 0.8 {
            self.cpu_peak = self.cpu_peak.max(pct);
        }
    }

    /// Graphics time that was read on its own schedule.
    pub fn gpu(&mut self, ns: u64, dt: f64) {
        let pct = ns as f64 / (dt * 1e7);
        self.gpu_secs += dt;
        self.gpu_total_ns += ns;
        self.hist.record(Kind::Gpu, pct, dt);
        if dt >= PEAK_WINDOW_SECS * 0.8 {
            self.gpu_peak = self.gpu_peak.max(pct);
        }
    }

    pub fn merge(&mut self, o: &Self) {
        self.secs += o.secs;
        self.samples += o.samples;
        self.cpu_secs += o.cpu_secs;
        self.cpu_total_ns += o.cpu_total_ns;
        self.cpu_peak = self.cpu_peak.max(o.cpu_peak);
        self.pcpu_total_ns += o.pcpu_total_ns;
        self.energy_secs += o.energy_secs;
        self.energy_total_nj += o.energy_total_nj;
        self.mem_secs += o.mem_secs;
        self.mem_weighted_sum += o.mem_weighted_sum;
        self.mem_last = o.mem_last.or(self.mem_last);
        self.mem_peak = self.mem_peak.max(o.mem_peak);
        self.io_secs += o.io_secs;
        self.disk_read_bytes += o.disk_read_bytes;
        self.disk_write_bytes += o.disk_write_bytes;
        self.wakeups_total += o.wakeups_total;
        self.gpu_secs += o.gpu_secs;
        self.gpu_total_ns += o.gpu_total_ns;
        self.gpu_peak = self.gpu_peak.max(o.gpu_peak);
        self.billed_sys_ns += o.billed_sys_ns;
        self.serviced_sys_ns += o.serviced_sys_ns;
        self.hist.merge(&o.hist);
    }

    /// What is left after taking away a part that was recorded into both: the time without
    /// sound, for example, from the whole time and the time with sound.
    pub fn minus(&self, part: &Self) -> Self {
        let hist = self.hist.minus(&part.hist);
        // The highest value of the rest is only known to the width of its bin.
        let peak = |kind: Kind, whole: f64, part: f64| {
            if whole > part {
                return whole;
            }
            hist.bins(kind)
                .last()
                .map_or(0.0, |b| range(kind, b.0).1.min(whole))
        };
        Self {
            secs: (self.secs - part.secs).max(0.0),
            samples: self.samples.saturating_sub(part.samples),
            cpu_secs: (self.cpu_secs - part.cpu_secs).max(0.0),
            cpu_total_ns: self.cpu_total_ns.saturating_sub(part.cpu_total_ns),
            cpu_peak: peak(Kind::Cpu, self.cpu_peak, part.cpu_peak),
            pcpu_total_ns: self.pcpu_total_ns.saturating_sub(part.pcpu_total_ns),
            energy_secs: (self.energy_secs - part.energy_secs).max(0.0),
            energy_total_nj: self.energy_total_nj.saturating_sub(part.energy_total_nj),
            mem_secs: (self.mem_secs - part.mem_secs).max(0.0),
            mem_weighted_sum: (self.mem_weighted_sum - part.mem_weighted_sum).max(0.0),
            mem_last: self.mem_last,
            mem_peak: self.mem_peak,
            io_secs: (self.io_secs - part.io_secs).max(0.0),
            disk_read_bytes: self.disk_read_bytes.saturating_sub(part.disk_read_bytes),
            disk_write_bytes: self.disk_write_bytes.saturating_sub(part.disk_write_bytes),
            wakeups_total: self.wakeups_total.saturating_sub(part.wakeups_total),
            gpu_secs: (self.gpu_secs - part.gpu_secs).max(0.0),
            gpu_total_ns: self.gpu_total_ns.saturating_sub(part.gpu_total_ns),
            gpu_peak: peak(Kind::Gpu, self.gpu_peak, part.gpu_peak),
            billed_sys_ns: self.billed_sys_ns.saturating_sub(part.billed_sys_ns),
            serviced_sys_ns: self.serviced_sys_ns.saturating_sub(part.serviced_sys_ns),
            hist,
        }
    }

    pub fn cpu_avg(&self) -> Option<f64> {
        (self.cpu_secs > 0.0).then_some(self.cpu_total_ns as f64 / (self.cpu_secs * 1e7))
    }

    pub fn cpu_p95(&self) -> Option<f64> {
        let p = self.hist.quantile(Kind::Cpu, 0.95)?;
        Some(p.min(self.cpu_max()?))
    }

    pub fn cpu_max(&self) -> Option<f64> {
        // A run shorter than the window has no reading over all of it.
        self.cpu_avg().map(|a| a.max(self.cpu_peak))
    }

    /// How long processor use stayed near its peak, at 80% of it or more.
    pub fn cpu_peak_secs(&self) -> f64 {
        if self.cpu_peak > 0.0 {
            self.hist.secs_from(Kind::Cpu, self.cpu_peak * 0.8)
        } else {
            0.0
        }
    }

    pub fn pcpu_avg(&self) -> Option<f64> {
        (self.io_secs > 0.0).then_some(self.pcpu_total_ns as f64 / (self.io_secs * 1e7))
    }

    pub fn gpu_avg(&self) -> Option<f64> {
        (self.gpu_secs > 0.0).then_some(self.gpu_total_ns as f64 / (self.gpu_secs * 1e7))
    }

    pub fn gpu_p95(&self) -> Option<f64> {
        Some(self.hist.quantile(Kind::Gpu, 0.95)?.min(self.gpu_max()?))
    }

    pub fn gpu_max(&self) -> Option<f64> {
        self.gpu_avg().map(|a| a.max(self.gpu_peak))
    }

    pub fn energy_mj(&self) -> Option<f64> {
        (self.energy_secs > 0.0).then_some(self.energy_total_nj as f64 / 1e6)
    }

    pub fn power_mw(&self) -> Option<f64> {
        (self.energy_secs > 0.0).then_some(self.energy_total_nj as f64 / (self.energy_secs * 1e6))
    }

    /// Processor energy as a share of what the battery holds when full. An estimate that leaves
    /// out the display, graphics, storage and network.
    pub fn battery_percent(&self, battery_wh: Option<f64>) -> Option<f64> {
        let wh = battery_wh.filter(|v| v.is_finite() && *v > 0.0)?;
        Some(self.energy_mj()? / 1e3 / (wh * 3600.0) * 100.0)
    }

    pub fn mem_typical(&self) -> Option<u64> {
        let v = self.hist.quantile(Kind::Mem, 0.5)? as u64;
        Some(self.mem_peak.map_or(v, |p| v.min(p)))
    }

    pub fn mem_avg(&self) -> Option<u64> {
        (self.mem_secs > 0.0).then_some((self.mem_weighted_sum / self.mem_secs) as u64)
    }

    pub fn disk_bytes(&self) -> Option<u64> {
        (self.io_secs > 0.0).then(|| self.disk_read_bytes + self.disk_write_bytes)
    }

    pub fn disk_read_bps(&self) -> Option<f64> {
        (self.io_secs > 0.0).then_some(self.disk_read_bytes as f64 / self.io_secs)
    }

    pub fn disk_write_bps(&self) -> Option<f64> {
        (self.io_secs > 0.0).then_some(self.disk_write_bytes as f64 / self.io_secs)
    }

    pub fn wakeups_ps(&self) -> Option<f64> {
        (self.io_secs > 0.0).then_some(self.wakeups_total as f64 / self.io_secs)
    }
}

/// Stored as one flat list, because there are thousands of them in a day.
impl Serialize for Metrics {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let short = |v: f64| (v * 1000.0).round() / 1000.0;
        (
            (
                short(self.secs),
                self.samples,
                short(self.cpu_secs),
                self.cpu_total_ns,
                short(self.cpu_peak),
                self.pcpu_total_ns,
            ),
            (short(self.energy_secs), self.energy_total_nj),
            (
                short(self.mem_secs),
                self.mem_weighted_sum.round(),
                self.mem_last,
                self.mem_peak,
            ),
            (
                short(self.io_secs),
                self.disk_read_bytes,
                self.disk_write_bytes,
                self.wakeups_total,
            ),
            (
                short(self.gpu_secs),
                self.gpu_total_ns,
                short(self.gpu_peak),
            ),
            (self.billed_sys_ns, self.serviced_sys_ns),
            &self.hist.0,
        )
            .serialize(s)
    }
}

impl<'de> Deserialize<'de> for Metrics {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        type Stored = (
            (f64, u64, f64, u64, f64, u64),
            (f64, u64),
            (f64, f64, Option<u64>, Option<u64>),
            (f64, u64, u64, u64),
            (f64, u64, f64),
            (u64, u64),
            Vec<(u16, u32)>,
        );
        let (cpu, energy, mem, io, gpu, sys, mut bins) = Stored::deserialize(d)?;
        bins.sort_unstable_by_key(|b| b.0);
        bins.dedup_by_key(|b| b.0);
        bins.retain(|b| b.0 < 3 * 64);
        Ok(Self {
            secs: cpu.0,
            samples: cpu.1,
            cpu_secs: cpu.2,
            cpu_total_ns: cpu.3,
            cpu_peak: cpu.4,
            pcpu_total_ns: cpu.5,
            energy_secs: energy.0,
            energy_total_nj: energy.1,
            mem_secs: mem.0,
            mem_weighted_sum: mem.1,
            mem_last: mem.2,
            mem_peak: mem.3,
            io_secs: io.0,
            disk_read_bytes: io.1,
            disk_write_bytes: io.2,
            wakeups_total: io.3,
            gpu_secs: gpu.0,
            gpu_total_ns: gpu.1,
            gpu_peak: gpu.2,
            billed_sys_ns: sys.0,
            serviced_sys_ns: sys.1,
            hist: Hist(bins),
        })
    }
}

/// Values by state. There are few states and many apps, so this is a small sorted list.
#[derive(Clone, Debug, PartialEq)]
pub struct ByState<T>(Vec<(&'static str, T)>);

pub type States = ByState<Metrics>;

impl<T> Default for ByState<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: Default> ByState<T> {
    pub fn get(&self, key: &str) -> Option<&T> {
        self.0
            .binary_search_by(|x| x.0.cmp(key))
            .ok()
            .map(|i| &self.0[i].1)
    }

    pub fn at(&mut self, key: &'static str) -> &mut T {
        let i = match self.0.binary_search_by(|x| x.0.cmp(key)) {
            Ok(i) => i,
            Err(i) => {
                if self.0.len() == self.0.capacity() {
                    self.0.reserve_exact(2);
                }
                self.0.insert(i, (key, T::default()));
                i
            }
        };
        &mut self.0[i].1
    }

    pub fn iter(&self) -> impl Iterator<Item = (&'static str, &T)> {
        self.0.iter().map(|x| (x.0, &x.1))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl States {
    pub(super) fn drop_where(&mut self, f: impl Fn(&str) -> bool) {
        self.0.retain(|x| !f(x.0));
    }

    pub fn merge(&mut self, o: &Self) {
        for (k, m) in o.iter() {
            self.at(k).merge(m);
        }
    }
}

impl<T: Serialize> Serialize for ByState<T> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_map(self.0.iter().map(|x| (x.0, &x.1)))
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for ByState<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let m = BTreeMap::<String, T>::deserialize(d)?;
        Ok(Self(
            m.into_iter()
                .map(|(k, v)| (super::state::intern(&k), v))
                .collect(),
        ))
    }
}

/// Plain impact level over a period.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Impact {
    #[default]
    Low,
    Medium,
    High,
}

impl Impact {
    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImpactFactor {
    pub metric: String,
    pub level: Impact,
    pub value: f64,
    pub unit: String,
    /// Part of what counts as high; 1 and more is high.
    pub share: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImpactReport {
    pub level: Impact,
    pub score: f64,
    pub factors: Vec<ImpactFactor>,
}

/// The one rule for the impact of an app: its work spread over the time Owl was recording, so
/// that a short burst and a constant load are judged by what they cost the Mac.
///
/// | average over the period | medium from | high from |
/// |---|---|---|
/// | CPU, percent of one core | 5 | 25 |
/// | GPU, percent of its time | 3 | 15 |
/// | processor energy, mW | 150 | 750 |
/// | disk, read and written, MB per second | 0.2 | 2 |
///
/// The highest of the four counts. Figures macOS does not tell are left out.
pub fn impact(m: &Metrics, period_secs: f64) -> ImpactReport {
    let secs = period_secs.max(m.secs).max(1.0);
    let rules = [
        (
            "cpu",
            "percent_of_core",
            m.cpu_avg().map(|_| m.cpu_total_ns as f64 / 1e7),
            5.0,
            25.0,
        ),
        (
            "gpu",
            "gpu_percent",
            m.gpu_avg().map(|_| m.gpu_total_ns as f64 / 1e7),
            3.0,
            15.0,
        ),
        ("energy", "mw", m.energy_mj(), 150.0, 750.0),
        (
            "disk",
            "mb_per_sec",
            m.disk_bytes().map(|b| b as f64 / 1e6),
            0.2,
            2.0,
        ),
    ];
    let mut factors: Vec<ImpactFactor> = rules
        .into_iter()
        .filter_map(|(metric, unit, total, medium, high)| {
            let value = total? / secs;
            Some(ImpactFactor {
                metric: metric.into(),
                level: match value {
                    v if v >= high => Impact::High,
                    v if v >= medium => Impact::Medium,
                    _ => Impact::Low,
                },
                value,
                unit: unit.into(),
                share: value / high,
            })
        })
        .collect();
    factors.sort_by(|a, b| b.share.total_cmp(&a.share));
    ImpactReport {
        level: factors.first().map_or(Impact::Low, |f| f.level),
        score: factors.iter().map(|f| f.share).sum(),
        factors,
    }
}

/// Mean and spread of one figure over finished runs: count, mean, sum of squared distances.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunSpread(f64, f64, f64);

impl RunSpread {
    pub fn push(&mut self, value: f64) {
        if value.is_finite() {
            self.merge(&Self(1.0, value, 0.0));
        }
    }

    pub fn merge(&mut self, o: &Self) {
        let n = self.0 + o.0;
        if n > 0.0 {
            let d = o.1 - self.1;
            self.2 += o.2 + d * d * self.0 * o.0 / n;
            self.1 += d * o.0 / n;
            self.0 = n;
        }
    }

    pub fn count(&self) -> u64 {
        self.0 as u64
    }

    pub fn std_dev(&self) -> Option<f64> {
        (self.0 >= 2.0).then(|| (self.2 / (self.0 - 1.0)).sqrt())
    }
}

/// A figure two builds are compared by.
pub struct Compared {
    pub metric: &'static str,
    pub unit: &'static str,
    /// Smaller differences are never worth mentioning.
    pub least: f64,
    pub of: fn(&Metrics) -> Option<f64>,
}

pub const COMPARED: [Compared; 6] = [
    Compared {
        metric: "cpu",
        unit: "percent_of_core",
        least: 0.5,
        of: Metrics::cpu_avg,
    },
    Compared {
        metric: "gpu",
        unit: "gpu_percent",
        least: 1.0,
        of: Metrics::gpu_avg,
    },
    Compared {
        metric: "power",
        unit: "mw",
        least: 10.0,
        of: Metrics::power_mw,
    },
    Compared {
        metric: "memory",
        unit: "bytes",
        least: 4_000_000.0,
        of: |m| m.mem_avg().map(|v| v as f64),
    },
    Compared {
        metric: "disk",
        unit: "bytes_per_sec",
        least: 50_000.0,
        of: |m| Some(m.disk_read_bps()? + m.disk_write_bps()?),
    },
    Compared {
        metric: "wakeups",
        unit: "per_sec",
        least: 5.0,
        of: Metrics::wakeups_ps,
    },
];

/// How much the finished runs of a build differ in one state, for each of `COMPARED`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StateRunStats(pub [RunSpread; COMPARED.len()]);

impl StateRunStats {
    pub fn push(&mut self, run: &Metrics) {
        for (s, c) in self.0.iter_mut().zip(&COMPARED) {
            if let Some(v) = (c.of)(run) {
                s.push(v);
            }
        }
    }

    pub fn merge(&mut self, o: &Self) {
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            a.merge(b);
        }
    }

    pub fn runs(&self) -> u64 {
        self.0[0].count()
    }
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

fn never(at: &i64) -> bool {
    *at == 0
}

/// One app on one day, or over several days once merged.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AppDay {
    #[serde(rename = "k")]
    pub key: String,
    #[serde(rename = "n")]
    pub name: String,
    #[serde(rename = "a", default, skip_serializing_if = "Option::is_none")]
    pub app_path: Option<String>,
    #[serde(rename = "x", default, skip_serializing_if = "Option::is_none")]
    pub exe_path: Option<String>,
    #[serde(rename = "p", default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    #[serde(rename = "t", default)]
    pub kind: BuildKind,
    #[serde(rename = "m", default, skip_serializing_if = "std::ops::Not::not")]
    pub apple: bool,
    #[serde(rename = "o", default, skip_serializing_if = "std::ops::Not::not")]
    pub is_owl: bool,
    /// Some of its processes belong to another user, so only part of the figures is known.
    #[serde(rename = "q", default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
    #[serde(rename = "f")]
    pub first_seen: i64,
    #[serde(rename = "l")]
    pub last_seen: i64,
    /// When it was last the app in front. 0: not on this day.
    #[serde(rename = "w", default, skip_serializing_if = "never")]
    pub last_front: i64,
    #[serde(rename = "b", default)]
    pub builds: Vec<BuildDay>,
    /// The run that goes on, or the last one of the day.
    #[serde(rename = "r", default)]
    pub run_started: i64,
    /// Memory over the run that goes on: time and bytes, evenly spaced.
    #[serde(rename = "g", default, skip_serializing_if = "Vec::is_empty")]
    pub mem_trend: Vec<(i64, u64)>,
    /// When it used the most: start, end, percent of one core.
    #[serde(rename = "h", default, skip_serializing_if = "Vec::is_empty")]
    pub heavy_windows: Vec<(i64, i64, f64)>,
    /// The run that goes on, for apps whose runs are kept.
    #[serde(rename = "u", default, skip_serializing_if = "Option::is_none")]
    pub run: Option<Box<RunRecord>>,
    /// All builds together. Filled in by `sum`, not stored.
    #[serde(skip)]
    pub total: Metrics,
    #[serde(skip)]
    pub states: States,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BuildDay {
    #[serde(rename = "b")]
    pub build: BuildKey,
    #[serde(rename = "f")]
    pub first_seen: i64,
    #[serde(rename = "l")]
    pub last_seen: i64,
    #[serde(rename = "m")]
    pub total: Metrics,
    #[serde(rename = "s", default, skip_serializing_if = "ByState::is_empty")]
    pub states: States,
    /// How much finished runs differ from each other, by state.
    #[serde(rename = "v", default, skip_serializing_if = "ByState::is_empty")]
    pub run_stats: ByState<StateRunStats>,
    #[serde(rename = "r", default, skip_serializing_if = "is_zero")]
    pub runs: u64,
}

/// Longest list of the times an app used the most.
pub const HEAVY_WINDOWS: usize = 6;

impl AppDay {
    pub fn build(&mut self, key: &BuildKey, at: i64) -> usize {
        if let Some(i) = self.builds.iter().position(|b| b.build == *key) {
            return i;
        }
        self.builds.reserve_exact(1);
        self.builds.push(BuildDay {
            build: key.clone(),
            first_seen: at,
            last_seen: at,
            ..Default::default()
        });
        self.builds.len() - 1
    }

    pub fn runs(&self) -> u64 {
        self.builds.iter().map(|b| b.runs).sum()
    }

    pub fn heavy(&mut self, window: (i64, i64, f64)) {
        self.heavy_windows.push(window);
        self.heavy_windows.sort_by(|a, b| b.2.total_cmp(&a.2));
        self.heavy_windows.truncate(HEAVY_WINDOWS);
    }

    /// Adds a later day of the same app.
    pub fn merge(&mut self, o: &Self) {
        self.first_seen = self.first_seen.min(o.first_seen);
        self.last_seen = self.last_seen.max(o.last_seen);
        self.last_front = self.last_front.max(o.last_front);
        for (mine, other) in [
            (&mut self.app_path, &o.app_path),
            (&mut self.exe_path, &o.exe_path),
            (&mut self.project_root, &o.project_root),
        ] {
            if other.is_some() {
                mine.clone_from(other);
            }
        }
        self.partial |= o.partial;
        for b in &o.builds {
            let i = self.build(&b.build, b.first_seen);
            let mine = &mut self.builds[i];
            mine.first_seen = mine.first_seen.min(b.first_seen);
            mine.last_seen = mine.last_seen.max(b.last_seen);
            mine.total.merge(&b.total);
            mine.states.merge(&b.states);
            for (k, v) in b.run_stats.iter() {
                mine.run_stats.at(k).merge(v);
            }
            mine.runs += b.runs;
        }
        if o.run_started != self.run_started {
            self.run_started = o.run_started;
            self.mem_trend.clear();
        }
        self.mem_trend.extend_from_slice(&o.mem_trend);
        self.run.clone_from(&o.run);
        for w in &o.heavy_windows {
            self.heavy(*w);
        }
    }

    /// Fills in the figures of all builds together, and for every state that can be on or off
    /// the time it was off. Called once, after the last merge.
    pub fn sum(&mut self) {
        self.total = Metrics::default();
        self.states = States::default();
        for b in &mut self.builds {
            self.total.merge(&b.total);
            super::state::fill_opposites(&b.total, &mut b.states);
            self.states.merge(&b.states);
        }
    }
}

/// One run of an app, from its first process to the end of its last one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    #[serde(rename = "k")]
    pub app_key: String,
    #[serde(rename = "b")]
    pub build: BuildKey,
    #[serde(rename = "f")]
    pub started_at: i64,
    #[serde(rename = "l")]
    pub ended_at: i64,
    #[serde(rename = "o", default, skip_serializing_if = "std::ops::Not::not")]
    pub ongoing: bool,
    #[serde(rename = "m")]
    pub metrics: Metrics,
    #[serde(rename = "s", default)]
    pub states: States,
}

/// A stretch of time in the graph of one app, or of the whole Mac under `MAC_KEY`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimelinePoint {
    pub at: i64,
    pub dt_secs: f64,
    pub cpu_pct: f64,
    pub gpu_pct: Option<f64>,
    pub mem_bytes: Option<u64>,
    pub temp_c: Option<f64>,
    /// The state it was in for most of this time.
    pub state: &'static str,
}

/// Name of the whole Mac among the graphs. Its CPU is percent of all cores.
pub const MAC_KEY: &str = "mac";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HeatContributor {
    pub key: String,
    pub name: String,
    pub kind: BuildKind,
    pub energy_mj: Option<f64>,
    pub gpu_ms: Option<f64>,
    pub cpu_percent_of_core: Option<f64>,
    /// Part of macOS that works for other apps. It rose at the same time and is not booked to
    /// any of them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub system_companion: bool,
}

/// A time during which the processor stayed hot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HeatPeriod {
    pub started_at: i64,
    pub ended_at: i64,
    pub peak_c: f64,
    pub threshold_c: f64,
    /// Those with the most processor energy and graphics time, the heaviest first.
    #[serde(default)]
    pub top: Vec<HeatContributor>,
    #[serde(default)]
    pub companions: Vec<HeatContributor>,
}

impl HeatPeriod {
    pub fn secs(&self) -> i64 {
        (self.ended_at - self.started_at).max(0)
    }
}

/// The whole Mac.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MacDay {
    pub secs: f64,
    pub samples: u64,
    pub cores: usize,
    /// Time of all cores together.
    pub cpu_total_ns: u64,
    /// Processor time booked to an app.
    pub attributed_cpu_ns: u64,
    /// The part of it that came from programs too short to be seen themselves.
    pub child_recovered_cpu_ns: u64,
    pub gpu_pct_secs: f64,
    pub gpu_secs: f64,
    pub energy_total_nj: u64,
    pub temp_max_c: Option<f64>,
    pub battery_wh: Option<f64>,
    pub hot_periods: Vec<HeatPeriod>,
}

impl MacDay {
    pub fn merge(&mut self, o: &Self) {
        self.secs += o.secs;
        self.samples += o.samples;
        if o.cores > 0 {
            self.cores = o.cores;
        }
        self.cpu_total_ns += o.cpu_total_ns;
        self.attributed_cpu_ns += o.attributed_cpu_ns;
        self.child_recovered_cpu_ns += o.child_recovered_cpu_ns;
        self.gpu_pct_secs += o.gpu_pct_secs;
        self.gpu_secs += o.gpu_secs;
        self.energy_total_nj += o.energy_total_nj;
        self.temp_max_c = match (self.temp_max_c, o.temp_max_c) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.battery_wh = o.battery_wh.or(self.battery_wh);
        self.hot_periods.extend_from_slice(&o.hot_periods);
    }

    pub fn cpu_of_core(&self) -> Option<f64> {
        (self.secs > 0.0).then_some(self.cpu_total_ns as f64 / (self.secs * 1e7))
    }

    pub fn cpu_of_mac(&self) -> Option<f64> {
        self.cpu_of_core().map(|v| v / self.cores.max(1) as f64)
    }

    /// Processor time that no app can be named for: the kernel, and programs that came and went
    /// unseen. As a share of everything the Mac did, or `None` when nothing was booked.
    pub fn unattributed_share(&self) -> Option<f64> {
        (self.cpu_total_ns > 0 && self.attributed_cpu_ns > 0).then(|| {
            self.cpu_total_ns.saturating_sub(self.attributed_cpu_ns) as f64
                / self.cpu_total_ns as f64
        })
    }

    pub fn gpu_avg(&self) -> Option<f64> {
        (self.gpu_secs > 0.0).then_some(self.gpu_pct_secs / self.gpu_secs)
    }
}

/// Everything recorded on one day.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DaySummary {
    pub day: String,
    pub mac: MacDay,
    pub apps: BTreeMap<String, AppDay>,
}

impl DaySummary {
    pub fn new(day: String) -> Self {
        Self {
            day,
            ..Default::default()
        }
    }
}

/// A plain usage finding shared by the app detail page, CLI, and Optimize.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub key: String,
    pub app_key: String,
    pub app_name: String,
    pub apple: bool,
    pub severity: Impact,
    pub what: String,
    pub why: String,
    pub help: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorded(parts: &[(f64, u64)]) -> Metrics {
        let mut m = Metrics::default();
        for &(pct, n) in parts {
            for _ in 0..n {
                m.record(&Observation {
                    dt_secs: 1.0,
                    cpu_ns: Some((pct * 1e7) as u64),
                    energy_nj: Some((pct * 1e7) as u64),
                    ..Default::default()
                });
            }
        }
        m
    }

    #[test]
    fn merging_gives_the_same_as_recording_together() {
        let (a, b) = (recorded(&[(1.0, 90)]), recorded(&[(50.0, 10)]));
        let mut merged = a.clone();
        merged.merge(&b);
        assert_eq!(merged, recorded(&[(1.0, 90), (50.0, 10)]));
        let p95 = merged.cpu_p95().unwrap();
        assert!((35.0..=50.0).contains(&p95), "{p95}");
        assert!((merged.cpu_avg().unwrap() - 5.9).abs() < 1e-6);
        assert!((merged.cpu_peak_secs() - 10.0).abs() < 1e-6);
        assert_eq!(merged.gpu_avg(), None);
        assert_eq!(merged.mem_typical(), None);
        let stored: Metrics =
            serde_json::from_str(&serde_json::to_string(&merged).unwrap()).unwrap();
        assert_eq!(stored, merged);
        assert_eq!(merged.minus(&b).cpu_total_ns, a.cpu_total_ns);
    }

    #[test]
    fn impact_is_what_it_cost_over_the_whole_time() {
        let burst = recorded(&[(80.0, 60)]);
        assert_eq!(impact(&burst, 60.0).level, Impact::High);
        assert_eq!(impact(&burst, 8.0 * 3600.0).level, Impact::Low);
        let steady = recorded(&[(6.0, 100)]);
        let r = impact(&steady, 0.0);
        assert_eq!(r.level, Impact::Medium);
        assert_eq!(r.factors[0].metric, "cpu");
        assert_eq!(r.factors.len(), 2);
        assert!(impact(&Metrics::default(), 10.0).factors.is_empty());
    }

    #[test]
    fn the_spread_between_runs_merges() {
        let of = |v: &[f64]| {
            let mut s = RunSpread::default();
            v.iter().for_each(|x| s.push(*x));
            s
        };
        let mut a = of(&[10.0, 12.0, 14.0]);
        a.merge(&of(&[20.0, 22.0]));
        let all = of(&[10.0, 12.0, 14.0, 20.0, 22.0]);
        assert_eq!(a.count(), 5);
        assert!((a.std_dev().unwrap() - all.std_dev().unwrap()).abs() < 1e-9);
        assert_eq!(of(&[1.0]).std_dev(), None);
    }

    #[test]
    fn days_of_one_app_add_up() {
        let day = |cpu: f64, version: &str, started: i64| {
            let mut a = AppDay {
                run_started: started,
                first_seen: started,
                last_seen: started + 100,
                mem_trend: vec![(started, 5)],
                ..Default::default()
            };
            let i = a.build(
                &BuildKey {
                    version: version.into(),
                    exe_id: "x".into(),
                },
                started,
            );
            a.builds[i].total = recorded(&[(cpu, 10)]);
            *a.builds[i].states.at("app:front") = recorded(&[(cpu, 5)]);
            a
        };
        let mut a = day(1.0, "1", 100);
        a.merge(&day(3.0, "1", 100));
        a.merge(&day(5.0, "2", 900));
        a.sum();
        assert_eq!(a.builds.len(), 2);
        assert!((a.total.cpu_avg().unwrap() - 3.0).abs() < 1e-6);
        assert!((a.states.get("app:front").unwrap().secs - 15.0).abs() < 1e-6);
        // Memory is only followed within one run.
        assert_eq!(a.mem_trend, [(900, 5)]);
    }
}
