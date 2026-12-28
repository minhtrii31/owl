//! Live readings. One thread samples; everyone else reads the shared state.
//! Only what someone is looking at is measured, so an idle Owl costs next to nothing.
use crate::env::Env;
use crate::fsutil;
use crate::sys::{battery, bluetooth, hid, host, iokit, power, proc, smc};
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const PROCS: u32 = 1;
pub const SENSORS: u32 = 2;
pub const GPU: u32 = 4;
pub const DISKS: u32 = 8;
pub const BLUETOOTH: u32 = 16;
pub const BATTERY: u32 = 32;
pub const ALL: u32 = 63;

#[derive(Clone, Debug, Default, Serialize)]
pub struct Core {
    pub kind: String,
    pub percent: f64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Net {
    /// "en0"
    pub name: String,
    /// "Wi-Fi"
    pub label: String,
    pub address: Option<String>,
    /// Bytes per second.
    pub down: u64,
    pub up: u64,
    /// Bytes since the Mac started.
    pub received: u64,
    pub sent: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Proc {
    pub pid: i32,
    pub name: String,
    pub path: Option<PathBuf>,
    /// Percent of one core, as in Activity Monitor.
    pub cpu: f64,
    pub mem: u64,
    /// Bytes per second. Only known for processes of this user.
    pub disk: u64,
    pub uid: u32,
    pub start: u64,
}

/// All processes of one app in one row.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Group {
    pub name: String,
    pub app: Option<PathBuf>,
    pub cpu: f64,
    pub mem: u64,
    /// Bytes per second.
    pub disk: u64,
    pub procs: Vec<Proc>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Snap {
    pub at: i64,
    pub cpu: f64,
    pub cores: Vec<Core>,
    pub load: [f64; 3],
    pub memory: host::Memory,
    pub gpu: Option<f64>,
    pub gpu_memory: Option<u64>,
    pub net: Vec<Net>,
    pub down: u64,
    pub up: u64,
    pub disk_read: u64,
    pub disk_write: u64,
    pub volumes: Vec<crate::disk::Volume>,
    pub temperatures: hid::Temperatures,
    pub fans: Vec<smc::Fan>,
    pub watts: Option<power::Watts>,
    pub system_watts: Option<f64>,
    pub battery: Option<battery::Battery>,
    pub bluetooth: Vec<bluetooth::Device>,
    pub uptime: u64,
    pub groups: Vec<Group>,
    #[serde(default)]
    pub cpu_ok: bool,
    #[serde(default)]
    pub memory_ok: bool,
    #[serde(default)]
    pub fans_ok: bool,
    #[serde(default)]
    pub disk_io_ok: bool,
}

impl Snap {
    pub fn mem_percent(&self) -> f64 {
        if self.memory.total == 0 {
            0.0
        } else {
            self.memory.used as f64 * 100.0 / self.memory.total as f64
        }
    }
    /// The startup disk.
    pub fn disk(&self) -> Option<&crate::disk::Volume> {
        self.volumes
            .iter()
            .find(|v| v.path == Path::new("/"))
            .or(self.volumes.first())
    }
    /// Average over the cores of one kind.
    pub fn kinds(&self) -> Vec<(String, usize, f64)> {
        let mut v: Vec<(String, usize, f64)> = Vec::new();
        for c in &self.cores {
            match v.iter_mut().find(|k| k.0 == c.kind) {
                Some(k) => {
                    k.1 += 1;
                    k.2 += c.percent;
                }
                None => v.push((c.kind.clone(), 1, c.percent)),
            }
        }
        v.iter_mut().for_each(|k| k.2 /= k.1 as f64);
        v
    }
}

struct Seen {
    start: u64,
    cpu_ns: u64,
    disk: u64,
    at: Instant,
}

struct Known {
    start: u64,
    name: String,
    path: Option<PathBuf>,
    app: Option<PathBuf>,
    uid: u32,
}

pub struct Sampler {
    env: Env,
    last: Instant,
    ticks: Vec<(u64, u64)>,
    kinds: Vec<String>,
    net: HashMap<String, (u64, u64)>,
    labels: HashMap<String, String>,
    addresses: (Option<Instant>, HashMap<String, String>),
    disk: DiskTracker,
    volumes: (Option<Instant>, Vec<crate::disk::Volume>),
    bluetooth: (Option<Instant>, Vec<bluetooth::Device>),
    sensors: Option<hid::Sensors>,
    sensors_retry: Option<Instant>,
    gpu_heat: Option<(Instant, f64)>,
    smc: Option<smc::Smc>,
    smc_retry: Option<Instant>,
    energy: Option<power::Energy>,
    energy_retry: Option<Instant>,
    seen: HashMap<i32, Seen>,
    known: HashMap<i32, Known>,
    others: (Option<Instant>, HashMap<i32, proc::Usage>),
    other_cpu: HashMap<i32, f64>,
    ps_prev: (Option<Instant>, HashMap<i32, u64>),
    top_stream: Option<proc::TopStream>,
    top_at: Option<Instant>,
}

fn stale(t: Option<Instant>, secs: u64) -> bool {
    t.is_none_or(|t| t.elapsed() >= Duration::from_secs(secs))
}

#[derive(Default)]
struct DiskTracker {
    prev: HashMap<u64, (u64, u64)>,
}

impl DiskTracker {
    fn update(&mut self, current: Option<HashMap<u64, (u64, u64)>>, dt: f64) -> Option<(u64, u64)> {
        let Some(cur) = current else {
            self.prev.clear();
            return None;
        };
        let (mut r, mut w) = (0u64, 0u64);
        for (id, &(cr, cw)) in &cur {
            if let Some(&(pr, pw)) = self.prev.get(id)
                && cr >= pr
                && cw >= pw
            {
                r += cr - pr;
                w += cw - pw;
            }
        }
        self.prev = cur;
        let dt = dt.max(0.05);
        Some(((r as f64 / dt) as u64, (w as f64 / dt) as u64))
    }
}

fn disk_counters() -> Option<HashMap<u64, (u64, u64)>> {
    let services = iokit::services("IOBlockStorageDriver");
    if services.is_empty() {
        return None;
    }
    let mut map = HashMap::new();
    for s in services {
        let Some(id) = s.entry_id() else {
            continue;
        };
        let Some(r) = s.sub("Statistics", "Bytes (Read)") else {
            continue;
        };
        let Some(w) = s.sub("Statistics", "Bytes (Write)") else {
            continue;
        };
        map.insert(id, (r as u64, w as u64));
    }
    (!map.is_empty()).then_some(map)
}

/// Percent of one core used between two readings of a counter in nanoseconds.
fn share(before: u64, now: u64, dt: f64) -> f64 {
    now.saturating_sub(before) as f64 / (dt.max(0.05) * 1e7)
}

impl Sampler {
    pub fn new(env: &Env) -> Self {
        let mut disk = DiskTracker::default();
        let _ = disk.update(disk_counters(), 1.0);
        Self {
            env: env.clone(),
            last: Instant::now(),
            ticks: host::cpu_ticks(),
            kinds: host::core_kinds(),
            net: host::traffic()
                .into_iter()
                .map(|t| (t.name, (t.received, t.sent)))
                .collect(),
            labels: HashMap::new(),
            addresses: (None, HashMap::new()),
            disk,
            volumes: (None, vec![]),
            bluetooth: (None, vec![]),
            sensors: None,
            sensors_retry: None,
            gpu_heat: None,
            smc: None,
            smc_retry: None,
            energy: None,
            energy_retry: None,
            seen: HashMap::new(),
            known: HashMap::new(),
            others: (None, HashMap::new()),
            other_cpu: HashMap::new(),
            ps_prev: (None, HashMap::new()),
            top_stream: None,
            top_at: None,
        }
    }

    /// `want` is a set of the constants above; CPU, memory, network and disk activity always come along.
    pub fn sample(&mut self, want: u32) -> Snap {
        let dt = self.last.elapsed().as_secs_f64().max(0.05);
        self.last = Instant::now();
        let mem = host::memory();
        let mut s = Snap {
            at: fsutil::now(),
            load: host::load(),
            uptime: host::uptime(),
            memory_ok: mem.is_some(),
            memory: mem.unwrap_or_default(),
            ..Default::default()
        };

        let t = host::cpu_ticks();
        let (mut busy, mut total) = (0, 0);
        for (i, now) in t.iter().enumerate() {
            // The kernel's counters are 32 bits wide and wrap.
            let d = |a: u64, b: u64| u64::from((a as u32).wrapping_sub(b as u32));
            let old = self.ticks.get(i).copied().unwrap_or(*now);
            let b = d(now.0, old.0);
            let idle = d(now.1 - now.0, old.1 - old.0);
            busy += b;
            total += b + idle;
            s.cores.push(Core {
                kind: self.kinds.get(i).cloned().unwrap_or_default(),
                percent: if b + idle == 0 {
                    0.0
                } else {
                    b as f64 * 100.0 / (b + idle) as f64
                },
            });
        }
        s.cpu_ok = !t.is_empty();
        s.cpu = if total == 0 {
            0.0
        } else {
            busy as f64 * 100.0 / total as f64
        };
        self.ticks = t;

        if stale(self.addresses.0, 30) {
            let mut all = host::addresses();
            if !self.env.live {
                // A picture of a sandbox must not tell the address of the Mac it was taken on.
                all.values_mut().for_each(|a| *a = "192.0.2.10".into());
            }
            self.addresses = (Some(Instant::now()), all);
            // Adapters come and go while Owl runs.
            self.labels = host::interface_names();
        }
        for n in host::traffic() {
            let old = self
                .net
                .insert(n.name.clone(), (n.received, n.sent))
                .unwrap_or((n.received, n.sent));
            let rate = |a: u64, b: u64| (a.saturating_sub(b) as f64 / dt) as u64;
            let (down, up) = (rate(n.received, old.0), rate(n.sent, old.1));
            // Tunnels and bridges carry the same bytes again, so only hardware counts in the total.
            if n.name.starts_with("en") || n.name.starts_with("pdp_ip") {
                s.down += down;
                s.up += up;
            }
            let address = self.addresses.1.get(&n.name).cloned();
            let tunnel = n.name.starts_with("utun")
                || n.name.starts_with("ipsec")
                || n.name.starts_with("ppp");
            if n.up && n.name != "lo0" && (address.is_some() || down + up > 0) {
                let label = self.labels.get(&n.name).cloned().unwrap_or_else(|| {
                    if tunnel {
                        "VPN".into()
                    } else if n.name.starts_with("awdl") || n.name.starts_with("llw") {
                        "AirDrop and Handoff".into()
                    } else if n.name.starts_with("bridge") {
                        "Sharing".into()
                    } else {
                        n.name.clone()
                    }
                });
                s.net.push(Net {
                    name: n.name,
                    label,
                    address,
                    down,
                    up,
                    received: n.received,
                    sent: n.sent,
                });
            }
        }
        if let Some((r, w)) = self.disk.update(disk_counters(), dt) {
            s.disk_io_ok = true;
            s.disk_read = r;
            s.disk_write = w;
        }

        if want & GPU != 0 {
            for g in iokit::services("IOAccelerator") {
                let n = |k| g.sub("PerformanceStatistics", k);
                if let Some(p) = n("Device Utilization %") {
                    s.gpu = Some(s.gpu.unwrap_or(0.0).max(p as f64));
                }
                if let Some(m) = n("In use system memory") {
                    s.gpu_memory = Some(s.gpu_memory.unwrap_or(0) + m as u64);
                }
            }
        }
        if want & DISKS != 0 {
            if stale(self.volumes.0, 20) {
                self.volumes = (Some(Instant::now()), crate::disk::volumes(&self.env));
            }
            s.volumes.clone_from(&self.volumes.1);
        }
        if want & BATTERY != 0 {
            s.battery = battery::read(want & SENSORS != 0);
        }
        if want & BLUETOOTH != 0 {
            if stale(self.bluetooth.0, 60) {
                self.bluetooth = (Some(Instant::now()), bluetooth::devices());
            }
            s.bluetooth.clone_from(&self.bluetooth.1);
        }
        if want & SENSORS != 0 {
            if self.sensors.is_none() && stale(self.sensors_retry, 30) {
                self.sensors = hid::Sensors::open();
                self.sensors_retry = Some(Instant::now());
            }
            s.temperatures = hid::group(
                self.sensors
                    .as_ref()
                    .map(hid::Sensors::read)
                    .unwrap_or_default(),
            );
            // The graphics part is switched on for moments only. What it said last holds for a while.
            match s.temperatures.gpu {
                Some(t) => self.gpu_heat = Some((Instant::now(), t)),
                None => {
                    s.temperatures.gpu =
                        self.gpu_heat.filter(|g| !stale(Some(g.0), 60)).map(|g| g.1);
                }
            }
            if self.smc.is_none() && stale(self.smc_retry, 30) {
                self.smc = smc::Smc::open();
                self.smc_retry = Some(Instant::now());
            }
            if let Some(c) = &self.smc {
                s.system_watts = c.system_watts();
                match c.fans_checked() {
                    Some(fans) => {
                        s.fans_ok = true;
                        s.fans = fans;
                    }
                    None => {
                        s.fans_ok = false;
                        // Drop SMC connection on read error so a transient failure can reconnect.
                        self.smc = None;
                        self.smc_retry = Some(Instant::now());
                    }
                }
            }
            if self.energy.is_none() && stale(self.energy_retry, 30) {
                self.energy = power::Energy::open();
                self.energy_retry = Some(Instant::now());
            }
            s.watts = self.energy.as_mut().and_then(|e| e.read(s.system_watts));
        }
        if want & PROCS != 0 {
            s.groups = self.processes();
        } else if !self.known.is_empty() || self.top_stream.is_some() {
            self.known = HashMap::new();
            self.seen = HashMap::new();
            self.others = (None, HashMap::new());
            self.other_cpu = HashMap::new();
            self.ps_prev = (None, HashMap::new());
            self.top_stream = None;
            self.top_at = None;
        }
        s
    }

    fn processes(&mut self) -> Vec<Group> {
        // SAFETY: getuid never fails.
        let me = unsafe { libc::getuid() };
        // Keep one persistent `top` stream only while the process view is open so subsequent
        // samples reuse `top`'s state instead of paying the full cold scan every 6 seconds.
        if self.top_stream.is_none() {
            self.top_stream = Some(proc::TopStream::start(6));
        }
        if let Some((at, map)) = self.top_stream.as_ref().and_then(proc::TopStream::latest)
            && self.top_at != Some(at)
        {
            if let Some(t) = self.others.0 {
                let dt = at.duration_since(t).as_secs_f64();
                for (p, u) in &map {
                    if *p == 0
                        && let Some(prev) = self.others.1.get(p)
                    {
                        self.other_cpu.insert(*p, share(prev.cpu_ns, u.cpu_ns, dt));
                    }
                }
            }
            self.others = (Some(at), map);
            self.top_at = Some(at);
        }
        // `ps` gives sub-second CPU times for all non-kernel processes at minimal cost.
        if stale(
            self.ps_prev.0,
            if self.other_cpu.len() <= 1 { 2 } else { 6 },
        ) {
            let now = Instant::now();
            let times = proc::ps_times();
            if let Some(t) = self.ps_prev.0 {
                let dt = now.duration_since(t).as_secs_f64();
                for (p, cpu_ns) in &times {
                    if let Some(&prev_ns) = self.ps_prev.1.get(p) {
                        self.other_cpu.insert(*p, share(prev_ns, *cpu_ns, dt));
                    }
                }
            }
            self.ps_prev = (Some(now), times);
        }
        let rows = crate::sys::usage::procs_all();
        let mut alive = HashMap::with_capacity(rows.len() + 1);
        let mut groups: HashMap<String, Group> = HashMap::new();
        let entries = rows
            .into_iter()
            .map(|r| (r.pid, r.start_sec, r.uid))
            .chain([(0, 0, 0)]);
        for (pid, start, row_uid) in entries {
            let known = match self.known.remove(&pid) {
                Some(k) if k.start == start && (start > 0 || k.path == proc::path(pid)) => k,
                _ => {
                    let mut d = describe(pid, start);
                    if pid != 0 && d.uid == 0 && row_uid != 0 {
                        d.uid = row_uid;
                    }
                    d
                }
            };
            let (mut cpu, mut mem, mut disk) = (0.0, 0, 0);
            if let Some(u) = (known.uid == me && pid != 0)
                .then(|| proc::usage(pid))
                .flatten()
            {
                let now = Instant::now();
                let io = u.disk_read + u.disk_write;
                if let Some(o) = self.seen.get(&pid).filter(|o| o.start == start) {
                    let dt = now.duration_since(o.at).as_secs_f64();
                    cpu = share(o.cpu_ns, u.cpu_ns, dt);
                    disk = (io.saturating_sub(o.disk) as f64 / dt.max(0.05)) as u64;
                }
                mem = u.mem;
                self.seen.insert(
                    pid,
                    Seen {
                        start,
                        cpu_ns: u.cpu_ns,
                        disk: io,
                        at: now,
                    },
                );
            } else if let Some(u) = self.others.1.get(&pid) {
                mem = u.mem;
                cpu = self.other_cpu.get(&pid).copied().unwrap_or(0.0);
            }
            if pid == 0 && mem == 0 {
                continue;
            }
            let (key, name) = match &known.app {
                Some(a) => (
                    a.to_string_lossy().into_owned(),
                    a.file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ),
                None => (
                    format!(
                        "{}\0{}\0{}",
                        known
                            .path
                            .as_ref()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        known.name,
                        known.uid
                    ),
                    known.name.clone(),
                ),
            };
            let g = groups.entry(key).or_insert_with(|| Group {
                name,
                app: known.app.clone(),
                ..Default::default()
            });
            g.cpu += cpu;
            g.mem += mem;
            g.disk += disk;
            g.procs.push(Proc {
                pid,
                name: known.name.clone(),
                path: known.path.clone(),
                cpu,
                mem,
                disk,
                uid: known.uid,
                start,
            });
            alive.insert(pid, known);
        }
        self.seen.retain(|p, _| alive.contains_key(p));
        self.known = alive;
        let mut v: Vec<Group> = groups.into_values().collect();
        for g in &mut v {
            g.procs.sort_by_key(|p| std::cmp::Reverse(p.mem));
        }
        v.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then(b.mem.cmp(&a.mem)));
        v
    }
}

fn outer_app(p: &Path) -> Option<PathBuf> {
    p.ancestors()
        .filter(|a| crate::safety::is_app(a))
        .last()
        .map(Path::to_path_buf)
}

fn describe(pid: i32, start: u64) -> Known {
    if pid == 0 {
        return Known {
            start,
            name: "kernel_task".into(),
            path: None,
            app: None,
            uid: 0,
        };
    }
    let i = proc::info(pid);
    let path = proc::path(pid);
    let app = path.as_deref().and_then(outer_app).or_else(|| {
        // Only helpers of apps, such as web content, count as their owner's. A tool started in Terminal does not.
        let xpc = path
            .as_ref()
            .is_some_and(|p| p.to_string_lossy().contains(".xpc/"));
        let r = if xpc { proc::responsible(pid) } else { pid };
        (r > 0 && r != pid)
            .then(|| proc::path(r).and_then(|p| outer_app(&p)))
            .flatten()
    });
    let name = path
        .as_deref()
        .map(fsutil::name)
        .filter(|n| !n.is_empty())
        .or_else(|| i.as_ref().map(|i| i.name.clone()))
        .unwrap_or_else(|| format!("process {pid}"));
    // The file of a system extension is called "com.example.app.network-extension".
    let name = path
        .as_deref()
        .and_then(|p| {
            p.ancestors()
                .find(|a| a.extension().is_some_and(|e| e == "systemextension"))
        })
        .and_then(|b| plist::Value::from_file(b.join("Contents/Info.plist")).ok())
        .and_then(|v| {
            v.as_dictionary()?
                .get("CFBundleDisplayName")?
                .as_string()
                .map(str::to_owned)
        })
        .filter(|n| !n.trim().is_empty())
        .unwrap_or(name);
    Known {
        start,
        name,
        path,
        app,
        uid: proc::owner(pid).unwrap_or(0),
    }
}

/// macOS stops working, or logs the user out, without these.
const VITAL: &[&str] = &[
    "kernel_task",
    "launchd",
    "WindowServer",
    "loginwindow",
    "opendirectoryd",
    "coreaudiod",
    "securityd",
    "logd",
];

/// Ends a process group the user picked. Apps are asked to quit; force ends them at once.
pub fn end(env: &Env, g: &Group, force: bool) -> Result<(), String> {
    crate::sys::host_call(env, || end_group(env, g, force))
}

fn end_group(env: &Env, g: &Group, force: bool) -> Result<(), String> {
    if let Some(p) = g.procs.iter().find(|p| VITAL.contains(&p.name.as_str())) {
        return Err(format!(
            "{} keeps macOS running, so Owl does not end it",
            p.name
        ));
    }
    if g.procs.iter().any(|p| p.pid == std::process::id() as i32) {
        return Err("This is Owl. Quit it from its menu".into());
    }
    // SAFETY: getuid never fails.
    let me = unsafe { libc::getuid() };
    // Helpers outside the bundle, such as web content, end with their app.
    let inside = |p: &&Proc| match (&g.app, &p.path) {
        (Some(a), Some(p)) => p.starts_with(a),
        _ => true,
    };
    let mine: Vec<(i32, Option<PathBuf>, u64)> = g
        .procs
        .iter()
        .filter(|p| p.uid == me)
        .filter(inside)
        .map(|p| (p.pid, p.path.clone(), p.start))
        .collect();
    if mine.is_empty() {
        return Err(format!("{} belongs to the system or another user", g.name));
    }
    let wait = Duration::from_secs(if force { 3 } else { 10 });
    if crate::running::quit_these_checked(env, &mine, force, wait).is_empty() {
        Ok(())
    } else if force {
        Err(format!("{} is still running", g.name))
    } else {
        Err(format!(
            "{} is still running. It may be asking you to save something",
            g.name
        ))
    }
}

// ---- history and the sampling thread ----

/// Five minutes at the fastest rate.
const KEEP: usize = 300;

pub const SERIES: &[&str] = &[
    "cpu",
    "gpu",
    "memory",
    "down",
    "up",
    "read",
    "write",
    "temperature",
    "power",
    "battery",
    "swap",
];

#[derive(Default)]
pub struct Shared {
    pub now: Snap,
    pub history: HashMap<&'static str, VecDeque<(i64, f32)>>,
    pub serial: u64,
}

impl Shared {
    fn push(&mut self, s: &Snap) {
        let values = [
            Some(s.cpu),
            s.gpu,
            Some(s.mem_percent()),
            Some(s.down as f64),
            Some(s.up as f64),
            Some(s.disk_read as f64),
            Some(s.disk_write as f64),
            s.temperatures.cpu,
            s.system_watts,
            s.battery.as_ref().map(|b| b.percent as f64),
            Some(s.memory.swap_used as f64),
        ];
        for (k, v) in SERIES.iter().zip(values) {
            let q = self.history.entry(k).or_default();
            // One NaN marks a time without readings, so graphs do not draw a line across it.
            let v = v.map_or(f32::NAN, |v| v as f32);
            if v.is_nan() && q.back().is_none_or(|l| l.1.is_nan()) {
                continue;
            }
            q.push_back((s.at, v));
            if q.len() > KEEP {
                q.pop_front();
            }
        }
    }
    pub fn series(&self, k: &str) -> Vec<(i64, f32)> {
        self.history
            .get(k)
            .map(|q| q.iter().copied().collect())
            .unwrap_or_default()
    }
}

pub struct Monitor {
    pub data: Mutex<Shared>,
    want: AtomicU32,
    interval_ms: AtomicU32,
    stop: AtomicBool,
    wake: (Mutex<bool>, Condvar),
}

impl Monitor {
    pub fn start(env: &Env, on_tick: impl Fn(&Snap) + Send + 'static) -> Arc<Self> {
        let m = Arc::new(Self {
            data: Mutex::default(),
            want: AtomicU32::new(0),
            interval_ms: AtomicU32::new(3000),
            stop: AtomicBool::new(false),
            wake: Default::default(),
        });
        let (me, env) = (m.clone(), env.clone());
        let r = std::thread::Builder::new()
            .name("monitor".into())
            .spawn(move || {
                let mut s = Sampler::new(&env);
                std::thread::sleep(Duration::from_millis(250));
                while !me.stop.load(Relaxed) {
                    let snap = objc2::rc::autoreleasepool(|_| s.sample(me.want.load(Relaxed)));
                    if let Ok(mut d) = me.data.lock() {
                        d.push(&snap);
                        d.now = snap.clone();
                        d.serial += 1;
                    }
                    on_tick(&snap);
                    let ms = u64::from(me.interval_ms.load(Relaxed));
                    if let Ok(g) = me.wake.0.lock()
                        && let Ok((mut g, _)) =
                            me.wake
                                .1
                                .wait_timeout_while(g, Duration::from_millis(ms), |w| !*w)
                    {
                        *g = false;
                    }
                }
            });
        debug_assert!(r.is_ok());
        m
    }

    /// Sets what to measure and how often. Takes effect at once when something new is wanted.
    pub fn set(&self, want: u32, interval: Duration) {
        let old = self.want.swap(want, Relaxed);
        let ms = interval.as_millis() as u32;
        let slower = self.interval_ms.swap(ms, Relaxed) > ms;
        if (want & !old != 0 || slower)
            && let Ok(mut g) = self.wake.0.lock()
        {
            *g = true;
            self.wake.1.notify_all();
        }
    }

    pub fn now(&self) -> Snap {
        self.data.lock().map(|d| d.now.clone()).unwrap_or_default()
    }

    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
        if let Ok(mut g) = self.wake.0.lock() {
            *g = true;
            self.wake.1.notify_all();
        }
    }
}

// ---- alerts ----

/// Decides when a reading is worth a notification: once per episode, not on every sample.
#[derive(Default)]
pub struct Alerts {
    since: HashMap<String, i64>,
    last_seen: HashMap<String, i64>,
    told: HashSet<String>,
}

const CPU_HOLD: i64 = 60;
/// Long enough to find out who uses it.
const MEMORY_HOLD: i64 = 10;
const MAX_SAMPLE_GAP: i64 = 120;

impl Alerts {
    pub fn check(&mut self, set: &crate::settings::Settings, s: &Snap) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (k, a) in set.alerts.iter().filter(|(_, a)| a.on) {
            let l = a.limit;
            let (bad, ok, text) = match k.as_str() {
                "cpu" => {
                    if !s.cpu_ok {
                        self.since.remove(k);
                        continue;
                    }
                    let top = s
                        .groups
                        .iter()
                        .filter(|g| g.name != "kernel_task")
                        .max_by(|a, b| a.cpu.total_cmp(&b.cpu))
                        .filter(|g| g.cpu >= 1.0);
                    let msg = match top {
                        Some(g) => format!(
                            "CPU use has been above {l:.0}% for a minute. Most used by {} ({:.0}% of one core).",
                            g.name, g.cpu
                        ),
                        None => format!("CPU use has been above {l:.0}% for a minute."),
                    };
                    (s.cpu >= l, s.cpu < l - 5.0, msg)
                }
                "memory" => {
                    if !s.memory_ok || s.memory.total == 0 {
                        self.since.remove(k);
                        continue;
                    }
                    let top = s
                        .groups
                        .iter()
                        .filter(|g| g.name != "kernel_task")
                        .max_by_key(|g| g.mem)
                        .filter(|g| g.mem > 0);
                    let msg = match top {
                        Some(g) => format!(
                            "Memory use is {:.0}%. Most used by {} ({}).",
                            s.mem_percent(),
                            g.name,
                            fsutil::human_mem(g.mem)
                        ),
                        None => format!("Memory use is {:.0}%.", s.mem_percent()),
                    };
                    (s.mem_percent() >= l, s.mem_percent() < l - 3.0, msg)
                }
                "disk" => {
                    let Some(d) = s.disk() else { continue };
                    let gb = d.available as f64 / 1e9;
                    (
                        gb < l,
                        gb > l + 1.0,
                        format!("{} is available on {}.", fsutil::human(d.available), d.name),
                    )
                }
                "temperature" => {
                    let Some(t) = s.temperatures.cpu else {
                        continue;
                    };
                    (t >= l, t < l - 5.0, format!("The CPU is at {t:.0} °C."))
                }
                "battery" => {
                    let Some(b) = &s.battery else { continue };
                    (
                        b.percent as f64 <= l && !b.plugged,
                        b.plugged || b.percent as f64 > l + 2.0,
                        format!("The battery is at {}%.", b.percent),
                    )
                }
                _ => continue,
            };
            let gap_too_long = self
                .last_seen
                .insert(k.clone(), s.at)
                .is_some_and(|prev| s.at - prev > MAX_SAMPLE_GAP || s.at < prev);
            if ok {
                self.since.remove(k);
                self.told.remove(k);
                continue;
            }
            if !bad {
                // Dropping below threshold breaks continuous duration, while `told` waits for hysteresis.
                self.since.remove(k);
                continue;
            }
            if gap_too_long {
                self.since.insert(k.clone(), s.at);
            }
            let since = *self.since.entry(k.clone()).or_insert(s.at);
            let hold = match k.as_str() {
                "cpu" => CPU_HOLD,
                "memory" => MEMORY_HOLD,
                _ => 0,
            };
            if s.at - since >= hold && self.told.insert(k.clone()) {
                out.push((k.clone(), text));
            }
        }
        out
    }

    /// What has to be measured for the alerts that are on. Processes are read as soon as one
    /// that names an app may be due.
    pub fn wants(&self, set: &crate::settings::Settings) -> u32 {
        let near = ["cpu", "memory"]
            .iter()
            .any(|k| self.since.contains_key(*k) && !self.told.contains(*k));
        let first = if near { PROCS } else { 0 };
        set.alerts
            .iter()
            .filter(|(_, a)| a.on)
            .fold(first, |w, (k, _)| {
                w | match k.as_str() {
                    "disk" => DISKS,
                    "temperature" => SENSORS,
                    "battery" => BATTERY,
                    _ => 0,
                }
            })
    }
}

pub fn duration(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60);
    match (d, h) {
        (0, 0) => fsutil::count(m as usize, "minute"),
        (0, h) => format!(
            "{} {}",
            fsutil::count(h as usize, "hour"),
            fsutil::count(m as usize, "minute")
        ),
        (d, h) => format!(
            "{} {}",
            fsutil::count(d as usize, "day"),
            fsutil::count(h as usize, "hour")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    #[test]
    fn samples_are_plausible() {
        let mut s = Sampler::new(&Env::real());
        std::thread::sleep(Duration::from_millis(200));
        s.sample(PROCS | SENSORS | GPU | DISKS | BATTERY);
        std::thread::sleep(Duration::from_millis(300));
        let n = s.sample(PROCS | SENSORS | GPU | DISKS | BATTERY);
        assert!((0.0..=100.0).contains(&n.cpu));
        assert_eq!(
            n.cores.len(),
            host::number("hw.logicalcpu").unwrap() as usize
        );
        assert!(n.cores.iter().all(|c| !c.kind.is_empty()));
        assert!(n.memory.used > 0 && n.memory.used <= n.memory.total);
        assert!(n.uptime > 0);
        assert!(
            n.disk()
                .is_some_and(|d| d.total > d.free && d.available >= d.free)
        );
        assert!(n.groups.iter().any(|g| {
            g.procs
                .iter()
                .any(|p| p.pid == std::process::id() as i32 && p.mem > 0)
        }));
    }

    #[test]
    fn processes_have_their_real_owner() {
        let g = Sampler::new(&Env::real()).processes();
        let of = |n: &str| {
            g.iter()
                .flat_map(|g| &g.procs)
                .find(|p| p.name == n)
                .map(|p| p.uid)
        };
        assert_eq!(of("launchd"), Some(0));
        // Runs as a user of its own on every Mac with a screen.
        assert!(of("WindowServer").is_none_or(|u| u != 0));
    }

    /// Apps of macOS are outside /Applications and once were reported as gone without being asked.
    #[test]
    fn ending_a_process_really_ends_it() {
        let start = || {
            std::process::Command::new("/bin/sleep")
                .arg("60")
                .spawn()
                .unwrap()
        };
        let (mut a, mut b) = (start(), start());
        let one = |c: &std::process::Child| {
            let pid = c.id() as i32;
            Proc {
                pid,
                name: "sleep".into(),
                path: proc::path(pid),
                // SAFETY: getuid never fails.
                uid: unsafe { libc::getuid() },
                ..Default::default()
            }
        };
        let g = Group {
            name: "sleep".into(),
            procs: vec![one(&a)],
            ..Default::default()
        };
        end(&Env::real(), &g, false).unwrap();
        assert!(a.wait().unwrap().code().is_none(), "ended by a signal");
        assert!(b.try_wait().unwrap().is_none(), "another one goes on");
        b.kill().unwrap();
        b.wait().unwrap();
    }

    #[test]
    fn vital_processes_stay_also_inside_a_group() {
        let g = Group {
            name: "loginwindow (loginwindow)".into(),
            procs: vec![Proc {
                pid: 1,
                name: "loginwindow".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(
            end(&Env::real(), &g, true)
                .unwrap_err()
                .contains("keeps macOS running")
        );
    }

    #[test]
    fn a_time_without_readings_is_one_gap() {
        let mut d = Shared::default();
        let snap = |at, gpu| Snap {
            at,
            gpu,
            ..Default::default()
        };
        for (at, g) in [
            (1, None),
            (2, Some(5.0)),
            (3, None),
            (4, None),
            (5, Some(7.0)),
        ] {
            d.push(&snap(at, g));
        }
        let v = d.series("gpu");
        assert_eq!(v.len(), 3);
        assert!(v[0] == (2, 5.0) && v[1].1.is_nan() && v[2] == (5, 7.0));
    }

    #[test]
    fn alerts_fire_once_per_episode() {
        let mut set = Settings::default();
        set.alerts.get_mut("cpu").unwrap().on = true;
        set.alerts.get_mut("cpu").unwrap().limit = 90.0;
        set.alerts.get_mut("memory").unwrap().on = true;
        let mut a = Alerts::default();
        let snap = |at, cpu, used, ok| Snap {
            at,
            cpu,
            cpu_ok: ok,
            memory_ok: ok,
            memory: host::Memory {
                total: 100,
                used,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(a.wants(&set), 0);
        assert!(a.check(&set, &snap(0, 99.0, 95, true)).is_empty());
        assert_eq!(a.wants(&set), PROCS);
        assert_eq!(a.check(&set, &snap(10, 99.0, 95, true)).len(), 1); // memory, CPU not yet
        // Dropping to 86% breaks continuous duration above 90%.
        assert!(a.check(&set, &snap(30, 86.0, 95, true)).is_empty());
        assert!(a.check(&set, &snap(61, 91.0, 95, true)).is_empty());
        // Failed samples neither fire nor reset alerts.
        assert!(a.check(&set, &snap(90, 0.0, 0, false)).is_empty());
        // A true continuous minute above 90% alerts once, even past 900s.
        assert!(a.check(&set, &snap(100, 95.0, 95, true)).is_empty());
        assert!(a.check(&set, &snap(130, 95.0, 95, true)).is_empty());
        assert_eq!(a.check(&set, &snap(161, 95.0, 95, true))[0].0, "cpu");
        assert!(a.check(&set, &snap(1100, 95.0, 95, true)).is_empty());
        // Recovery below hysteresis clears the episode.
        assert!(a.check(&set, &snap(1120, 10.0, 10, true)).is_empty());
        assert!(a.check(&set, &snap(1130, 10.0, 95, true)).is_empty());
        assert_eq!(a.check(&set, &snap(1140, 10.0, 95, true)).len(), 1);
        assert_eq!(a.wants(&set), 0);
    }

    #[test]
    fn disk_tracker_handles_plug_unplug_reset_and_missed_sample() {
        let mut t = DiskTracker::default();
        let m = |pairs: &[(u64, u64, u64)]| -> HashMap<u64, (u64, u64)> {
            pairs.iter().map(|&(id, r, w)| (id, (r, w))).collect()
        };
        assert_eq!(t.update(Some(m(&[(1, 100, 50)])), 1.0), Some((0, 0)));
        assert_eq!(t.update(Some(m(&[(1, 200, 80)])), 1.0), Some((100, 30)));
        // Newly plugged device starts at 0 delta instead of spiking.
        assert_eq!(
            t.update(Some(m(&[(1, 250, 90), (2, 9999, 8888)])), 1.0),
            Some((50, 10))
        );
        // Unplugging device 2 does not zero device 1's rate.
        assert_eq!(t.update(Some(m(&[(1, 300, 100)])), 1.0), Some((50, 10)));
        // Counter reset is ignored.
        assert_eq!(t.update(Some(m(&[(1, 10, 5)])), 1.0), Some((0, 0)));
        // Missed sample clears baseline so the next sample does not spike.
        assert_eq!(t.update(None, 1.0), None);
        assert_eq!(t.update(Some(m(&[(1, 5000, 4000)])), 1.0), Some((0, 0)));
    }
}
