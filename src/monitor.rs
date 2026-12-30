//! Live readings. One thread samples; everyone else reads the shared state.
//! Only what someone is looking at is measured, so an idle Owl costs next to nothing.
use crate::env::Env;
use crate::fsutil;
use crate::sys::{battery, bluetooth, hid, host, iokit, power, proc, smc, usage, usb};
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

#[cfg(debug_assertions)]
mod play;

pub const PROCS: u32 = 1;
pub const SENSORS: u32 = 2;
pub const GPU: u32 = 4;
pub const DISKS: u32 = 8;
/// What is connected, by cable or by radio.
pub const DEVICES: u32 = 16;
pub const BATTERY: u32 = 32;
/// Whether each disk says that it is in order.
pub const SMART: u32 = 64;
/// Everything about the Mac itself, without its processes.
pub const MAC: u32 = SENSORS | GPU | DISKS | DEVICES | BATTERY | SMART;
/// What each app takes of the graphics chip, the network and the battery. Only with `PROCS`.
pub const APPS_GPU: u32 = 128;
pub const APPS_NET: u32 = 256;
pub const APPS_WATTS: u32 = 512;
/// Only temperatures and total power out of `SENSORS`, which costs less.
pub const HEAT: u32 = 1024;

/// Read now and then while nobody looks, so that a graph has a past when it is opened.
pub const PAST: u32 = GPU | BATTERY | HEAT;
const PAST_EVERY: Duration = Duration::from_secs(20);
/// A graph goes on over a time without readings that is no longer than this.
const PAST_GAP: i64 = 50;

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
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
    /// Bytes since Owl started.
    pub received_here: u64,
    pub sent_here: u64,
}

/// One physical disk, or a disk image.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Drive {
    pub id: u64,
    /// The volumes on it.
    pub volumes: Vec<PathBuf>,
    /// Bytes per second.
    pub read: u64,
    pub write: u64,
    /// What the disk says about itself. None: it does not say.
    pub healthy: Option<bool>,
}

/// Bytes per second.
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq)]
pub struct Traffic {
    pub down: u64,
    pub up: u64,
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
    /// Percent of the graphics chip.
    pub gpu: f64,
    pub net: Traffic,
    /// An estimate: what its processor time took, and its share of what the graphics chip took.
    pub watts: f64,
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
    pub gpu: f64,
    pub net: Traffic,
    pub watts: f64,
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
    pub usb: Vec<String>,
    pub drives: Vec<Drive>,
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
    /// What was asked for. A reading that is missing although it was is one this Mac does not have.
    #[serde(skip)]
    pub asked: u32,
    /// The power of the parts of the chip is known from the second reading on.
    #[serde(skip)]
    pub watts_soon: bool,
    /// The connected devices have been read at least once.
    #[serde(skip)]
    pub devices_ok: bool,
    /// What processes do is known from the second reading on. The first only has their memory.
    #[serde(skip)]
    pub groups_ok: bool,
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
    energy_nj: u64,
    disk: u64,
    at: Instant,
}

/// A reading that takes long. It is made in a thread of its own, so nothing waits for it.
struct Slow<T> {
    at: Option<Instant>,
    last: Option<T>,
    coming: Option<mpsc::Receiver<T>>,
}

impl<T> Default for Slow<T> {
    fn default() -> Self {
        Self {
            at: None,
            last: None,
            coming: None,
        }
    }
}

impl<T: Clone + Send + 'static> Slow<T> {
    /// The latest answer, which is asked for again after `secs`. None: there is none yet.
    fn get(&mut self, secs: u64, wait: bool, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        if stale(self.at, secs) && self.coming.is_none() {
            let (tx, rx) = mpsc::channel();
            let r = std::thread::Builder::new()
                .name("slow reading".into())
                .spawn(move || {
                    let _ = tx.send(objc2::rc::autoreleasepool(|_| f()));
                });
            self.at = Some(Instant::now());
            self.coming = r.is_ok().then_some(rx);
        }
        if let Some(rx) = &self.coming {
            let answer = if wait {
                rx.recv().ok()
            } else {
                match rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => return self.last.clone(),
                    r => r.ok(),
                }
            };
            self.coming = None;
            if answer.is_some() {
                self.last = answer;
            }
        }
        self.last.clone()
    }
}

struct Known {
    start: u64,
    name: String,
    path: Option<PathBuf>,
    app: Option<PathBuf>,
    uid: u32,
}

type Carried = HashMap<i32, (u64, u64)>;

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
    /// The drives behind the volumes, found again whenever the volumes are.
    drives: Vec<(u64, Vec<PathBuf>)>,
    mounts: i32,
    smart: Slow<HashMap<PathBuf, bool>>,
    health: Slow<Option<i64>>,
    devices: Slow<(Vec<bluetooth::Device>, Vec<String>)>,
    /// Slow readings come when they are ready. Otherwise the first sample already has them.
    pub patient: bool,
    /// What each interface had carried when Owl started.
    net_base: HashMap<String, (u64, u64)>,
    gpu_time: Option<(Instant, usage::GpuMap)>,
    /// Bytes received and sent by each process, and when that was.
    net_apps: Option<(Instant, Carried)>,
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
    /// How often `ps` was asked since processes are wanted.
    ps_turns: u32,
    top_stream: Option<proc::TopStream>,
    top_at: Option<Instant>,
}

fn stale(t: Option<Instant>, secs: u64) -> bool {
    t.is_none_or(|t| t.elapsed() >= Duration::from_secs(secs))
}

#[derive(Default)]
struct DiskTracker {
    prev: HashMap<u64, (u64, u64)>,
    /// Bytes per second of each drive.
    each: HashMap<u64, (u64, u64)>,
}

impl DiskTracker {
    fn update(&mut self, current: Option<HashMap<u64, (u64, u64)>>, dt: f64) -> Option<(u64, u64)> {
        let Some(cur) = current else {
            self.prev.clear();
            self.each.clear();
            return None;
        };
        let dt = dt.max(0.05);
        let rate = |b: u64| (b as f64 / dt) as u64;
        self.each.clear();
        let (mut r, mut w) = (0u64, 0u64);
        for (id, &(cr, cw)) in &cur {
            if let Some(&(pr, pw)) = self.prev.get(id)
                && cr >= pr
                && cw >= pw
            {
                r += cr - pr;
                w += cw - pw;
                self.each.insert(*id, (rate(cr - pr), rate(cw - pw)));
            }
        }
        self.prev = cur;
        Some((rate(r), rate(w)))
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

/// The drives that hold these volumes. A volume that spans two drives belongs to both.
fn drives_of(volumes: &[crate::disk::Volume]) -> Vec<(u64, Vec<PathBuf>)> {
    let mut v: Vec<(u64, Vec<PathBuf>)> = Vec::new();
    for p in volumes.iter().map(|v| &v.path) {
        let above = fsutil::mounted_from(p)
            .and_then(|n| iokit::media(&n))
            .map(|m| m.above("IOBlockStorageDriver"))
            .unwrap_or_default();
        for id in above.iter().filter_map(iokit::Service::entry_id) {
            match v.iter_mut().find(|d| d.0 == id) {
                Some(d) if d.1.contains(p) => {}
                Some(d) => d.1.push(p.clone()),
                None => v.push((id, vec![p.clone()])),
            }
        }
    }
    v
}

/// Which volumes are on a disk that says it is in order, or that it is failing.
fn smart(volumes: Vec<PathBuf>) -> HashMap<PathBuf, bool> {
    volumes
        .into_iter()
        .filter_map(|p| {
            let o = crate::run::tool(
                "/usr/sbin/diskutil",
                &["info", "-plist", &p.to_string_lossy()],
            );
            Some((p, smart_answer(&o.out)?))
        })
        .collect()
}

fn smart_answer(plist: &str) -> Option<bool> {
    let v = plist::Value::from_reader_xml(plist.as_bytes()).ok()?;
    match v.as_dictionary()?.get("SMARTStatus")?.as_string()? {
        "Verified" => Some(true),
        "Failing" => Some(false),
        _ => None,
    }
}

/// Bytes each process has moved over the network: "name.pid,in,out,".
fn net_of_processes() -> HashMap<i32, (u64, u64)> {
    let o = crate::run::tool(
        "/usr/bin/nettop",
        &["-P", "-x", "-n", "-L", "1", "-J", "bytes_in,bytes_out"],
    );
    parse_nettop(&o.out)
}

fn parse_nettop(text: &str) -> HashMap<i32, (u64, u64)> {
    text.lines()
        .filter_map(|l| {
            // The name may hold commas, so it is read from the end.
            let mut f = l.trim_end_matches(',').rsplitn(3, ',');
            let (up, down, who) = (f.next()?, f.next()?, f.next()?);
            let pid = who.rsplit_once('.')?.1.parse().ok()?;
            Some((pid, (down.parse().ok()?, up.parse().ok()?)))
        })
        .collect()
}

/// Percent of one core used between two readings of a counter in nanoseconds.
fn share(before: u64, now: u64, dt: f64) -> f64 {
    now.saturating_sub(before) as f64 / (dt.max(0.05) * 1e7)
}

impl Sampler {
    pub fn new(env: &Env) -> Self {
        let mut disk = DiskTracker::default();
        let _ = disk.update(disk_counters(), 1.0);
        let net: HashMap<String, (u64, u64)> = host::traffic()
            .into_iter()
            .map(|t| (t.name, (t.received, t.sent)))
            .collect();
        Self {
            env: env.clone(),
            last: Instant::now(),
            ticks: host::cpu_ticks(),
            kinds: host::core_kinds(),
            net_base: net.clone(),
            net,
            labels: HashMap::new(),
            addresses: (None, HashMap::new()),
            disk,
            volumes: (None, vec![]),
            drives: vec![],
            mounts: 0,
            smart: Slow::default(),
            health: Slow::default(),
            devices: Slow::default(),
            patient: false,
            gpu_time: None,
            net_apps: None,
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
            ps_turns: 0,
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
            asked: want,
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
                // An adapter that came later, or that began to count anew, starts from nothing.
                let base = self.net_base.entry(n.name.clone()).or_default();
                if n.received < base.0 || n.sent < base.1 {
                    *base = (0, 0);
                }
                s.net.push(Net {
                    received_here: n.received - base.0,
                    sent_here: n.sent - base.1,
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
            let mounts = fsutil::mounts();
            if stale(self.volumes.0, 20) || self.mounts != mounts {
                self.mounts = mounts;
                self.volumes = (Some(Instant::now()), crate::disk::volumes(&self.env));
                self.drives = if self.env.live {
                    drives_of(&self.volumes.1)
                } else {
                    vec![]
                };
            }
            s.volumes.clone_from(&self.volumes.1);
            let healthy = if want & SMART != 0 && self.env.live {
                let all = s.volumes.iter().map(|v| v.path.clone()).collect();
                self.smart.get(600, !self.patient, move || smart(all))
            } else {
                self.smart.last.clone()
            }
            .unwrap_or_default();
            s.drives = self
                .drives
                .iter()
                .map(|(id, volumes)| {
                    let (read, write) = self.disk.each.get(id).copied().unwrap_or_default();
                    Drive {
                        id: *id,
                        healthy: volumes.iter().find_map(|v| healthy.get(v).copied()),
                        volumes: volumes.clone(),
                        read,
                        write,
                    }
                })
                .collect();
        }
        if want & BATTERY != 0 {
            s.battery = battery::read();
            if let Some(b) = &mut s.battery {
                b.health = if want & SENSORS != 0 {
                    self.health.get(3600, !self.patient, battery::health)
                } else {
                    self.health.last
                }
                .flatten();
            }
        }
        if want & DEVICES != 0 && self.env.live {
            let d = self
                .devices
                .get(60, !self.patient, || (bluetooth::devices(), usb::devices()));
            s.devices_ok = d.is_some();
            (s.bluetooth, s.usb) = d.unwrap_or_default();
        }
        if want & (SENSORS | HEAT) != 0 {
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
                let fans = if want & SENSORS != 0 {
                    c.fans_checked()
                } else {
                    Some(vec![])
                };
                match fans {
                    Some(fans) => {
                        s.fans_ok = want & SENSORS != 0;
                        s.fans = fans;
                    }
                    None => {
                        // Drop SMC connection on read error so a transient failure can reconnect.
                        self.smc = None;
                        self.smc_retry = Some(Instant::now());
                    }
                }
            }
        }
        if want & SENSORS != 0 {
            if self.energy.is_none() && stale(self.energy_retry, 30) {
                self.energy = power::Energy::open();
                self.energy_retry = Some(Instant::now());
            }
            s.watts = self.energy.as_mut().and_then(|e| e.read(s.system_watts));
            s.watts_soon = s.watts.is_none() && self.energy.is_some();
        }
        if want & PROCS != 0 {
            s.groups_ok = !self.seen.is_empty();
            s.groups = self.processes(want, s.watts.map_or(0.0, |w| w.gpu));
        } else if !self.known.is_empty() || self.top_stream.is_some() {
            self.gpu_time = None;
            self.net_apps = None;
            self.known = HashMap::new();
            self.seen = HashMap::new();
            self.others = (None, HashMap::new());
            self.other_cpu = HashMap::new();
            self.ps_prev = (None, HashMap::new());
            self.ps_turns = 0;
            self.top_stream = None;
            self.top_at = None;
        }
        s
    }

    /// Percent of the graphics chip that each process took since the last call.
    fn gpu_shares(&mut self) -> HashMap<i32, f64> {
        let Some(now) = usage::gpu_usage() else {
            return HashMap::new();
        };
        let t = Instant::now();
        let mut v = HashMap::new();
        if let Some((t0, old)) = &self.gpu_time {
            let dt = t.duration_since(*t0).as_secs_f64();
            for (k, ns) in &now {
                // One that was not there before has nothing to compare with.
                if let Some(o) = old.get(k) {
                    *v.entry(k.0).or_default() += share(*o, *ns, dt).min(100.0);
                }
            }
        }
        self.gpu_time = Some((t, now));
        v
    }

    fn net_rates(&mut self) -> HashMap<i32, Traffic> {
        let now = net_of_processes();
        let t = Instant::now();
        let mut v = HashMap::new();
        if let Some((t0, old)) = &self.net_apps {
            let dt = t.duration_since(*t0).as_secs_f64().max(0.05);
            let rate = |a: u64, b: u64| (b.saturating_sub(a) as f64 / dt) as u64;
            for (pid, (down, up)) in &now {
                let o = old.get(pid).copied().unwrap_or((*down, *up));
                let r = Traffic {
                    down: rate(o.0, *down),
                    up: rate(o.1, *up),
                };
                v.insert(*pid, r);
            }
        }
        self.net_apps = Some((t, now));
        v
    }

    fn processes(&mut self, want: u32, gpu_watts: f64) -> Vec<Group> {
        let gpu = if want & (APPS_GPU | APPS_WATTS) != 0 {
            self.gpu_shares()
        } else {
            HashMap::new()
        };
        let net = if want & APPS_NET != 0 {
            self.net_rates()
        } else {
            HashMap::new()
        };
        let gpu_all = gpu.values().sum::<f64>().max(1.0);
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
        // Its first answers follow each other quickly, so that nothing is missing for long.
        let every = Duration::from_millis(match self.ps_turns {
            0 | 1 => 400,
            2 => 2000,
            _ => 6000,
        });
        if self.ps_prev.0.is_none_or(|t| t.elapsed() >= every) {
            self.ps_turns += 1;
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
            let gpu = gpu.get(&pid).copied().unwrap_or_default();
            let net = net.get(&pid).copied().unwrap_or_default();
            let mut watts = gpu / gpu_all * gpu_watts;
            if let Some(u) = (known.uid == me && pid != 0)
                .then(|| usage::rusage_v6(pid))
                .flatten()
            {
                let now = Instant::now();
                let io = u.disk_read + u.disk_write;
                if let Some(o) = self.seen.get(&pid).filter(|o| o.start == start) {
                    let dt = now.duration_since(o.at).as_secs_f64();
                    cpu = share(o.cpu_ns, u.cpu_ns, dt);
                    watts += u.energy_nj.saturating_sub(o.energy_nj) as f64 / 1e9 / dt.max(0.05);
                    disk = (io.saturating_sub(o.disk) as f64 / dt.max(0.05)) as u64;
                }
                mem = u.footprint;
                self.seen.insert(
                    pid,
                    Seen {
                        start,
                        cpu_ns: u.cpu_ns,
                        energy_nj: u.energy_nj,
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
            g.gpu += gpu;
            g.net.down += net.down;
            g.net.up += net.up;
            g.watts += watts;
            g.procs.push(Proc {
                gpu,
                net,
                watts,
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

/// Milliseconds after which the first reading of processes gets one to compare it with.
const SOON: u64 = 500;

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
    "heat_gpu",
    "heat_battery",
];

#[derive(Default)]
pub struct Shared {
    pub now: Snap,
    pub history: HashMap<std::borrow::Cow<'static, str>, VecDeque<(i64, f32)>>,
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
            s.temperatures.gpu,
            s.temperatures.battery,
        ];
        for (k, v) in SERIES.iter().zip(values) {
            self.add((*k).into(), s, v);
        }
        for d in &s.drives {
            self.add(format!("read {}", d.id).into(), s, Some(d.read as f64));
            self.add(format!("write {}", d.id).into(), s, Some(d.write as f64));
        }
        // A disk that is gone leaves nothing behind.
        self.history
            .retain(|k, q| !k.contains(' ') || q.back().is_some_and(|l| s.at - l.0 < 600));
    }

    fn add(&mut self, k: std::borrow::Cow<'static, str>, s: &Snap, v: Option<f64>) {
        let asked = match &*k {
            "gpu" => GPU,
            "temperature" | "power" | "heat_gpu" | "heat_battery" => SENSORS | HEAT,
            "battery" => BATTERY,
            _ => u32::MAX,
        };
        let q = self.history.entry(k).or_default();
        // One NaN marks a time without readings, so graphs do not draw a line across it.
        let v = v.map_or(f32::NAN, |v| v as f32);
        if v.is_nan() {
            let Some(last) = q.back().filter(|l| !l.1.is_nan()) else {
                return;
            };
            // Nobody asked, and the next reading of this kind may still come in time.
            if s.asked & asked == 0 && s.at - last.0 <= PAST_GAP {
                return;
            }
        }
        q.push_back((s.at, v));
        if q.len() > KEEP {
            q.pop_front();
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
    /// Asked for now and then only.
    past: AtomicU32,
    interval_ms: AtomicU32,
    stop: AtomicBool,
    wake: (Mutex<bool>, Condvar),
}

impl Monitor {
    pub fn start(env: &Env, on_tick: impl Fn(&Snap) + Send + 'static) -> Arc<Self> {
        let m = Arc::new(Self {
            data: Mutex::default(),
            want: AtomicU32::new(0),
            past: AtomicU32::new(0),
            interval_ms: AtomicU32::new(3000),
            stop: AtomicBool::new(false),
            wake: Default::default(),
        });
        let (me, env) = (m.clone(), env.clone());
        let r = std::thread::Builder::new()
            .name("monitor".into())
            .spawn(move || {
                let mut s = Sampler::new(&env);
                s.patient = true;
                let mut past = Instant::now();
                std::thread::sleep(Duration::from_millis(250));
                while !me.stop.load(Relaxed) {
                    let mut want = me.want.load(Relaxed);
                    let more = me.past.load(Relaxed) & !want;
                    if more != 0 && past.elapsed() >= PAST_EVERY {
                        past = Instant::now();
                        want |= more;
                    }
                    let snap = objc2::rc::autoreleasepool(|_| s.sample(want));
                    #[cfg(debug_assertions)]
                    let snap = match play::which() {
                        Some(w) => {
                            if let Ok(mut d) = me.data.lock()
                                && d.serial == 0
                            {
                                for n in (1..100).rev() {
                                    d.push(&play::snap(&env, &w, snap.at - 3 * n));
                                }
                            }
                            play::snap(&env, &w, snap.at)
                        }
                        None => snap,
                    };
                    if let Ok(mut d) = me.data.lock() {
                        d.push(&snap);
                        d.now = snap.clone();
                        d.serial += 1;
                    }
                    on_tick(&snap);
                    let mut ms = u64::from(me.interval_ms.load(Relaxed));
                    if want & PROCS != 0 && !snap.groups_ok {
                        ms = ms.min(SOON);
                    }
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
    /// `past` is measured now and then only.
    pub fn set(&self, want: u32, past: u32, interval: Duration) {
        self.past.store(past, Relaxed);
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

    /// Measures at once, because something has just changed.
    pub fn hurry(&self) {
        if let Ok(mut g) = self.wake.0.lock() {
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

/// Tells once when a limit is crossed, and again only after things were fine in between.
#[derive(Default)]
pub struct Alerts {
    since: HashMap<String, i64>,
    last_seen: HashMap<String, i64>,
    told: HashSet<String>,
}

/// Something an alert looks at. One alert can have several, such as one for each disk.
struct Case {
    id: String,
    bad: bool,
    /// Far enough from the limit to tell again next time.
    ok: bool,
    /// Seconds it has to last.
    hold: i64,
    text: String,
    /// A milder case of the same thing. It need not be told once this one is.
    covers: Option<String>,
}

const HOLD: i64 = 60;
/// Long enough to find out who uses it.
const MEMORY_HOLD: i64 = 10;
const MAX_SAMPLE_GAP: i64 = 120;

/// The name of the group with the most of something.
fn first_by(s: &Snap, by: impl Fn(&Group) -> f64, least: f64) -> Option<&Group> {
    s.groups
        .iter()
        .filter(|g| g.name != "kernel_task")
        .max_by(|a, b| by(a).total_cmp(&by(b)))
        .filter(|g| by(g) >= least)
}

/// What an alert looks at, the worst first. None: it could not be read.
fn cases(k: &str, l: f64, s: &Snap) -> Option<Vec<Case>> {
    let one = |bad, ok, hold, text| {
        vec![Case {
            id: k.to_owned(),
            bad,
            ok,
            hold,
            text,
            covers: None,
        }]
    };
    let memory = |what: String| match first_by(s, |g| g.mem as f64, 1.0) {
        Some(g) => format!(
            "{what} Most used by {} ({}).",
            g.name,
            fsutil::human_mem(g.mem)
        ),
        None => what,
    };
    Some(match k {
        "cpu" => {
            if !s.cpu_ok {
                return None;
            }
            let msg = match first_by(s, |g| g.cpu, 1.0) {
                Some(g) => format!(
                    "CPU use has been above {l:.0}% for a minute. Most used by {} ({:.0}% of one core).",
                    g.name, g.cpu
                ),
                None => format!("CPU use has been above {l:.0}% for a minute."),
            };
            one(s.cpu >= l, s.cpu < l - 5.0, HOLD, msg)
        }
        "memory" => {
            if !s.memory_ok || s.memory.total == 0 {
                return None;
            }
            let p = s.mem_percent();
            let msg = memory(format!("Memory use is {p:.0}%."));
            one(p >= l, p < l - 3.0, MEMORY_HOLD, msg)
        }
        "pressure" => {
            use host::Pressure::{Critical, Normal, Unknown, Warning};
            let p = s.memory.pressure;
            if !s.memory_ok || p == Unknown {
                return None;
            }
            let case = |id: &str, bad, text: &str, covers| Case {
                id: id.into(),
                bad,
                ok: p == Normal,
                hold: MEMORY_HOLD,
                text: memory(text.into()),
                covers,
            };
            vec![
                case(
                    "pressure critical",
                    p == Critical,
                    "Memory is very short, and the Mac may become slow.",
                    Some("pressure".into()),
                ),
                case(
                    "pressure",
                    matches!(p, Warning | Critical),
                    "Memory is short.",
                    None,
                ),
            ]
        }
        "disk" => {
            let first = s.disk()?;
            let mut v = vec![];
            for d in s.volumes.iter().filter(|d| !d.quiet) {
                let start = d.path == first.path;
                // The limit is meant for the startup disk. A small one would always be below it.
                let limit = if start {
                    l
                } else {
                    l.min(d.total as f64 / 1e10)
                };
                let gb = d.available as f64 / 1e9;
                let id = if start {
                    k.to_owned()
                } else {
                    format!("{k} {}", d.path.display())
                };
                let left = fsutil::human(d.available);
                let mut case = |id: String, limit: f64, text, covers| {
                    v.push(Case {
                        id,
                        bad: gb < limit,
                        ok: gb > limit + (limit * 0.1).min(1.0),
                        hold: 0,
                        text,
                        covers,
                    });
                };
                case(
                    format!("{id} low"),
                    (limit * 0.2).min(2.0),
                    format!("Only {left} is left on {}.", d.name),
                    Some(id.clone()),
                );
                case(
                    id,
                    limit,
                    format!("{left} is available on {}.", d.name),
                    None,
                );
            }
            v
        }
        "temperature" => {
            let t = s.temperatures.cpu?;
            let most = s.temperatures.cpu_max.unwrap_or(t);
            let mut msg = format!(
                "The CPU has been above {l:.0} °C for a minute. The hottest sensor shows {most:.0} °C."
            );
            if let Some(g) = first_by(s, |g| g.cpu, 10.0) {
                msg += &format!(" Most used by {}.", g.name);
            }
            one(t >= l, t < l - 5.0, HOLD, msg)
        }
        "battery" => {
            let b = s.battery.as_ref()?;
            let p = b.percent as f64;
            one(
                p <= l && !b.plugged,
                b.plugged || p > l + 2.0,
                0,
                format!("The battery is at {}%.", b.percent),
            )
        }
        "battery_hot" => {
            let t = s.battery.as_ref()?.celsius?;
            one(
                t >= l,
                t < l - 3.0,
                HOLD,
                format!("The battery is at {t:.0} °C. Heat makes it age faster."),
            )
        }
        _ => return None,
    })
}

impl Alerts {
    pub fn check(&mut self, set: &crate::settings::Settings, s: &Snap) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for (k, a) in set.alerts.iter().filter(|(_, a)| a.on) {
            let Some(cases) = cases(k, a.limit, s) else {
                // Without a reading nobody knows whether it lasted.
                self.since.retain(|id, _| id.split(' ').next() != Some(k));
                continue;
            };
            for c in cases {
                if self.due(&c, s.at) {
                    self.told.extend(c.covers);
                    out.push((c.id, c.text));
                }
            }
        }
        // Both say the same, and this one says it better.
        if out.iter().any(|o| o.0.starts_with("pressure")) {
            out.retain(|o| o.0 != "memory");
        }
        out
    }

    fn due(&mut self, c: &Case, at: i64) -> bool {
        let gap_too_long = self
            .last_seen
            .insert(c.id.clone(), at)
            .is_some_and(|prev| at - prev > MAX_SAMPLE_GAP || at < prev);
        if c.ok {
            self.since.remove(&c.id);
            self.told.remove(&c.id);
            return false;
        }
        if !c.bad {
            // Dropping below threshold breaks continuous duration, while `told` waits for hysteresis.
            self.since.remove(&c.id);
            return false;
        }
        if gap_too_long {
            self.since.insert(c.id.clone(), at);
        }
        let since = *self.since.entry(c.id.clone()).or_insert(at);
        at - since >= c.hold && self.told.insert(c.id.clone())
    }

    /// What has to be measured for the alerts that are on. Processes are read as soon as one
    /// that names an app may be due.
    pub fn wants(&self, set: &crate::settings::Settings) -> u32 {
        let names_an_app = |id: &str| {
            let k = id.split(' ').next().unwrap_or_default();
            ["cpu", "memory", "pressure", "temperature"].contains(&k)
                && set.alerts.get(k).is_some_and(|a| a.on)
        };
        let near = self
            .since
            .keys()
            .any(|id| names_an_app(id) && !self.told.contains(id));
        let first = if near { PROCS } else { 0 };
        set.alerts
            .iter()
            .filter(|(_, a)| a.on)
            .fold(first, |w, (k, _)| {
                w | match k.as_str() {
                    "disk" => DISKS,
                    "temperature" => HEAT,
                    "battery" | "battery_hot" => BATTERY,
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
        let all = MAC | PROCS | APPS_GPU | APPS_NET | APPS_WATTS;
        s.sample(all);
        std::thread::sleep(Duration::from_millis(300));
        let n = s.sample(all);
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
        let start = n.drives.iter().find(|d| d.volumes.contains(&"/".into()));
        assert!(start.is_some(), "the startup disk is on a drive");
        assert!(n.groups.iter().all(|g| g.watts.is_finite() && g.gpu >= 0.0));
        assert!(n.groups.iter().any(|g| {
            g.procs
                .iter()
                .any(|p| p.pid == std::process::id() as i32 && p.mem > 0)
        }));
    }

    #[test]
    fn what_processes_do_is_known_from_the_second_reading_on() {
        let mut s = Sampler::new(&Env::real());
        let first = s.sample(PROCS);
        assert!(!first.groups_ok && !first.groups.is_empty());
        assert!(first.groups.iter().all(|g| g.cpu == 0.0 && g.disk == 0));
        std::thread::sleep(Duration::from_millis(SOON));
        assert!(s.sample(PROCS).groups_ok);
        // Nobody wanted them for a while, so there is nothing to compare with again.
        s.sample(0);
        assert!(!s.sample(PROCS).groups_ok);
    }

    #[test]
    fn processes_have_their_real_owner() {
        let g = Sampler::new(&Env::real()).processes(PROCS, 0.0);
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
            asked: GPU,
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
    fn readings_made_now_and_then_make_one_line() {
        let mut d = Shared::default();
        let snap = |at, asked, gpu| Snap {
            at,
            asked,
            gpu,
            ..Default::default()
        };
        for (at, asked, g) in [
            (0, GPU, Some(5.0)),
            (3, 0, None),
            (20, GPU, Some(6.0)),
            (23, 0, None),
            // Too long without one.
            (90, 0, None),
            (93, GPU, Some(7.0)),
            // Asked, and there was none.
            (94, GPU, None),
        ] {
            d.push(&snap(at, asked, g));
        }
        let v: Vec<_> = d
            .series("gpu")
            .iter()
            .map(|p| (p.0, p.1.is_nan()))
            .collect();
        assert_eq!(
            v,
            [(0, false), (20, false), (90, true), (93, false), (94, true)]
        );
    }

    #[test]
    fn a_disk_that_is_gone_takes_its_history_along() {
        let mut d = Shared::default();
        let drive = |at, id: Option<u64>| Snap {
            at,
            drives: id
                .map(|id| Drive {
                    id,
                    ..Default::default()
                })
                .into_iter()
                .collect(),
            ..Default::default()
        };
        d.push(&drive(0, Some(7)));
        assert_eq!(d.series("read 7").len(), 1);
        d.push(&drive(700, None));
        assert!(!d.history.contains_key("read 7") && d.history.contains_key("cpu"));
    }

    #[test]
    fn traffic_of_processes_is_read_by_its_number() {
        let v = parse_nettop(
            ",bytes_in,bytes_out,\nmDNSResponder.312,10,20,\nA.b, Inc.77,5,6,\nbad,1,2,\n",
        );
        assert_eq!(v, HashMap::from([(312, (10, 20)), (77, (5, 6))]));
    }

    #[test]
    fn a_disk_speaks_for_itself_or_not_at_all() {
        let p = |w: &str| {
            smart_answer(&format!(
                r#"<?xml version="1.0"?><plist version="1.0"><dict><key>SMARTStatus</key><string>{w}</string></dict></plist>"#
            ))
        };
        assert_eq!(p("Verified"), Some(true));
        assert_eq!(p("Failing"), Some(false));
        assert_eq!(p("Not Supported"), None);
        assert_eq!(smart_answer(""), None);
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

    fn alerts(on: &[&str]) -> Settings {
        let mut set = Settings::default();
        for k in on {
            set.alerts.get_mut(*k).unwrap().on = true;
        }
        set
    }

    fn ids(v: &[(String, String)]) -> Vec<&str> {
        v.iter().map(|x| x.0.as_str()).collect()
    }

    #[test]
    fn short_memory_is_told_as_macos_sees_it_and_again_when_it_gets_worse() {
        use host::Pressure::{Critical, Normal, Unknown, Warning};
        let set = alerts(&["pressure", "memory"]);
        let snap = |at, pressure, used| Snap {
            at,
            memory_ok: true,
            memory: host::Memory {
                total: 100,
                used,
                pressure,
                ..Default::default()
            },
            groups: vec![Group {
                name: "Foo".into(),
                mem: 3 << 30,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut a = Alerts::default();
        assert!(a.check(&set, &snap(0, Warning, 95)).is_empty());
        assert_eq!(a.wants(&set), PROCS);
        let v = a.check(&set, &snap(10, Warning, 95));
        assert_eq!(ids(&v), ["pressure"], "not twice for the same thing");
        assert_eq!(v[0].1, "Memory is short. Most used by Foo (3.0 GB).");
        assert!(a.check(&set, &snap(20, Critical, 95)).is_empty());
        let v = a.check(&set, &snap(30, Critical, 95));
        assert_eq!(ids(&v), ["pressure critical"]);
        assert!(a.check(&set, &snap(40, Warning, 95)).is_empty());
        assert!(a.check(&set, &snap(50, Unknown, 95)).is_empty());
        assert!(a.check(&set, &snap(60, Normal, 10)).is_empty());
        // Critical from the start: one message, not two.
        assert!(a.check(&set, &snap(70, Critical, 10)).is_empty());
        let v = a.check(&set, &snap(80, Critical, 10));
        assert_eq!(ids(&v), ["pressure critical"]);
        assert!(a.check(&set, &snap(90, Critical, 10)).is_empty());
    }

    #[test]
    fn every_disk_is_watched_and_told_again_when_almost_nothing_is_left() {
        let set = alerts(&["disk"]);
        let disk = |path: &str, total: u64, left: f64, quiet| crate::disk::Volume {
            name: path.rsplit('/').next().unwrap().into(),
            path: path.into(),
            total: total * 1_000_000_000,
            available: (left * 1e9) as u64,
            quiet,
            ..Default::default()
        };
        let snap = |at, start: f64, stick: f64| Snap {
            at,
            volumes: vec![
                disk("/", 500, start, false),
                disk("/Volumes/Stick", 16, stick, false),
                disk("/Volumes/Backup", 500, 0.1, true),
            ],
            ..Default::default()
        };
        let mut a = Alerts::default();
        // 5 GB are little on the startup disk, and much on a stick of 16 GB.
        assert!(a.check(&set, &snap(0, 40.0, 5.0)).is_empty());
        let v = a.check(&set, &snap(1, 9.0, 1.5));
        assert_eq!(ids(&v), ["disk", "disk /Volumes/Stick"]);
        assert!(a.check(&set, &snap(2, 8.0, 1.0)).is_empty());
        let v = a.check(&set, &snap(3, 1.9, 0.2));
        assert_eq!(ids(&v), ["disk low", "disk /Volumes/Stick low"]);
        assert!(a.check(&set, &snap(4, 1.0, 0.1)).is_empty());
        assert!(a.check(&set, &snap(5, 40.0, 5.0)).is_empty());
        // Straight to almost nothing: only the worse of the two.
        assert_eq!(ids(&a.check(&set, &snap(6, 1.0, 5.0))), ["disk low"]);
    }

    #[test]
    fn heat_has_to_last() {
        let set = alerts(&["temperature", "battery_hot"]);
        let snap = |at, cpu: f64, battery: f64| Snap {
            at,
            temperatures: hid::Temperatures {
                cpu: Some(cpu),
                cpu_max: Some(cpu + 6.0),
                ..Default::default()
            },
            battery: Some(battery::Battery {
                celsius: Some(battery),
                ..Default::default()
            }),
            groups: vec![Group {
                name: "Foo".into(),
                cpu: 300.0,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut a = Alerts::default();
        assert_eq!(a.wants(&set), HEAT | BATTERY);
        assert!(a.check(&set, &snap(0, 97.0, 46.0)).is_empty());
        assert_eq!(a.wants(&set), HEAT | BATTERY | PROCS);
        // A short pause starts it anew.
        assert!(a.check(&set, &snap(40, 90.0, 44.0)).is_empty());
        assert!(a.check(&set, &snap(50, 97.0, 46.0)).is_empty());
        assert!(a.check(&set, &snap(100, 97.0, 46.0)).is_empty());
        let v = a.check(&set, &snap(110, 97.0, 46.0));
        assert_eq!(ids(&v), ["battery_hot", "temperature"]);
        assert_eq!(
            v[1].1,
            "The CPU has been above 95 °C for a minute. The hottest sensor shows 103 °C. Most used by Foo."
        );
        assert!(a.check(&set, &snap(200, 97.0, 46.0)).is_empty());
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
