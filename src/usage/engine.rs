//! Turns readings of all processes into figures by app, build and state. It asks for nothing
//! itself, so tests can play back any situation.
use super::classify::{Classification, Classifier};
use super::model::{
    AppDay, BuildKey, BuildKind, DaySummary, HeatContributor, HeatPeriod, MAC_KEY, MacDay, Metrics,
    Observation, RunRecord, States, TimelinePoint,
};
use super::state::{
    AppState, Changed, InputState, MacSnapshot, MarkEntry, PowerSource, Visibility, intern,
    is_resting,
};
use super::store;
use crate::env::Env;
use crate::sys::usage::{Clocks, Rusage};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Seconds after its start during which an app counts as starting up.
const STARTING_SECS: i64 = 10;
/// Length of a step in the graph while an app is busy or in front, and otherwise.
const FINE_STEP: f64 = 15.0;
const COARSE_STEP: f64 = 60.0;
/// First distance between two readings in `AppDay::mem_trend`, and the most it holds.
const TREND_SECS: i64 = 300;
const TREND_LEN: usize = 48;
/// Memory from which on growth is worth following.
const TREND_LEAST: u64 = 30_000_000;
/// A hot period ends once the Mac was this much cooler for this long.
const COOL_BY: f64 = 3.0;
const COOL_SECS: i64 = 60;
/// Use in a run that makes the run worth keeping.
const RUN_LEAST_SECS: f64 = 0.5;
const RUN_LEAST_CPU_NS: u64 = 50_000_000;
/// Processor time after which an app's record is saved with the next changes.
const CHANGED_CPU_NS: u64 = 50_000_000;

/// One process at one moment. `usage` is only known for processes of this user.
#[derive(Clone, Debug)]
pub struct RawProc {
    pub pid: i32,
    pub ppid: i32,
    pub start: (u64, u32),
    pub comm: [u8; 16],
    pub usage: Option<Rusage>,
}

/// What is asked once about a process that is new.
#[derive(Clone, Debug, Default)]
pub struct Program {
    pub exe: Option<PathBuf>,
    /// Program of the process macOS holds responsible, for helpers.
    pub responsible: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
}

/// All readings of one moment.
#[derive(Clone, Default)]
pub struct Snapshot {
    pub at: Clocks,
    pub cores: usize,
    pub procs: Vec<RawProc>,
    /// Processor time of all cores since the last snapshot.
    pub mac_cpu_ns: Option<u64>,
    pub mac_gpu_pct: Option<f64>,
    pub battery_wh: Option<f64>,
    /// Graphics time by process since it was last read, when it was read now.
    pub gpu: Option<HashMap<i32, u64>>,
    /// Processor time since the start of processes of other users, when it was read now.
    pub others: Option<HashMap<i32, u64>>,
    pub mac: Rc<MacSnapshot>,
    pub marks: Rc<Vec<MarkEntry>>,
    /// Owl's own finer states.
    pub own: Vec<&'static str>,
    /// What the user did since the last snapshot.
    pub input: InputState,
    /// macOS said just now that another app came to the front, so the time until now still
    /// belongs to the old state.
    pub at_switch: bool,
}

struct Proc {
    start: (u64, u32),
    comm: [u8; 16],
    ppid: i32,
    app: usize,
    last: Option<Rusage>,
    other_cpu: Option<u64>,
    /// Processor time in one second, as of late.
    rate_ns: f64,
    /// What ended children had used that was already counted, and will show up in the counter
    /// for children once this process collects them.
    counted: u64,
    gone: Vec<Gone>,
}

/// A child that ended: what it used after it was last seen is found in its parent's counter.
struct Gone {
    app: usize,
    most_ns: u64,
    since: i64,
}

/// Figures without distributions, for a run that goes on.
#[derive(Clone, Copy, Default)]
struct Slim {
    secs: f64,
    samples: u32,
    cpu_ns: u64,
    cpu_secs: f64,
    cpu_peak: f64,
    energy_nj: u64,
    full_secs: f64,
    mem_weighted: f64,
    mem_peak: u64,
    read: u64,
    write: u64,
    wakeups: u64,
    gpu_ns: u64,
    gpu_secs: f64,
}

impl Slim {
    fn metrics(&self) -> Metrics {
        Metrics {
            secs: self.secs,
            samples: u64::from(self.samples),
            cpu_secs: self.cpu_secs,
            cpu_total_ns: self.cpu_ns,
            cpu_peak: self.cpu_peak,
            energy_secs: self.full_secs,
            energy_total_nj: self.energy_nj,
            mem_secs: self.full_secs,
            mem_weighted_sum: self.mem_weighted,
            mem_peak: (self.mem_peak > 0).then_some(self.mem_peak),
            io_secs: self.full_secs,
            disk_read_bytes: self.read,
            disk_write_bytes: self.write,
            wakeups_total: self.wakeups,
            gpu_secs: self.gpu_secs,
            gpu_total_ns: self.gpu_ns,
            ..Default::default()
        }
    }

    fn cpu(&mut self, ns: u64, dt: f64) {
        self.cpu_ns += ns;
        self.cpu_secs += dt;
        if dt >= super::model::PEAK_WINDOW_SECS * 0.8 {
            self.cpu_peak = self.cpu_peak.max(ns as f64 / (dt * 1e7));
        }
    }

    fn gpu(&mut self, ns: u64, dt: f64) {
        self.gpu_ns += ns;
        self.gpu_secs += dt;
    }

    fn record(&mut self, o: &Observation) {
        self.secs += o.dt_secs;
        self.samples += 1;
        if let Some(ns) = o.cpu_ns {
            self.cpu(ns, o.dt_secs);
        }
        if let Some(mem) = o.mem_bytes {
            self.full_secs += o.dt_secs;
            self.mem_weighted += mem as f64 * o.dt_secs;
            self.mem_peak = self.mem_peak.max(mem).max(o.mem_peak_bytes.unwrap_or(0));
            self.energy_nj += o.energy_nj.unwrap_or(0);
            self.read += o.disk_read.unwrap_or(0);
            self.write += o.disk_write.unwrap_or(0);
            self.wakeups += o.wakeups.unwrap_or(0);
        }
    }
}

#[derive(Default)]
struct Run {
    started: i64,
    build: BuildKey,
    total: Slim,
    states: Vec<(&'static str, Slim)>,
}

impl Run {
    fn part(&mut self, key: &'static str) -> &mut Slim {
        let i = self.states.iter().position(|s| s.0 == key);
        let i = i.unwrap_or_else(|| {
            self.states.reserve_exact(1);
            self.states.push((key, Slim::default()));
            self.states.len() - 1
        });
        &mut self.states[i].1
    }

    fn record(&self, key: &str, ended: i64, ongoing: bool) -> RunRecord {
        let mut states = States::default();
        for (k, m) in self.states.iter().filter(|s| !s.0.starts_with('~')) {
            *states.at(k) = m.metrics();
        }
        RunRecord {
            app_key: key.into(),
            build: self.build.clone(),
            started_at: self.started,
            ended_at: ended,
            ongoing,
            metrics: self.total.metrics(),
            states,
        }
    }
}

/// The state over a longer time, for figures that are read less often than the others.
#[derive(Clone, Copy, Default)]
struct Span {
    from: AppState,
    changed: Changed,
}

/// The step of the graph that is being filled.
#[derive(Clone, Copy, Default)]
struct Step {
    at: i64,
    secs: f64,
    cpu_ns: u64,
    gpu_ns: u64,
    gpu_secs: f64,
    label: &'static str,
    /// How much longer `label` lasted than all others.
    lead: f64,
}

/// What all processes of an app did since the last snapshot.
#[derive(Clone, Copy, Default)]
struct Tick {
    readable: bool,
    cpu_ns: u64,
    /// Of processes of other users, over the time since they were last read.
    other_ns: Option<u64>,
    pcpu_ns: u64,
    energy_nj: u64,
    mem: u64,
    mem_peak: u64,
    read: u64,
    write: u64,
    wakeups: u64,
    billed: u64,
    serviced: u64,
    front: bool,
    visible: bool,
    audio: bool,
    awake: bool,
    mark: Option<&'static str>,
}

struct App {
    day: AppDay,
    build: BuildKey,
    /// Processes that run now.
    procs: u32,
    readable: u32,
    /// Not known before the first look at a run.
    state: Option<AppState>,
    run: Run,
    tick: Tick,
    step: Step,
    gpu_span: Span,
    others_span: Span,
    gpu_pct: f64,
    /// Processor time in one second, as of late.
    rate_ns: f64,
    /// When the run that began since the last snapshot did so.
    born: Option<f64>,
    mem: u64,
    trend_secs: i64,
    /// Energy, graphics and processor time during the present hot period.
    heat: (u64, u64, u64),
    unsaved_ns: u64,
    changed: bool,
    /// A run ended that is not saved yet.
    ended: bool,
    /// When such a run was last saved at once, and how long the next one waits.
    told: (i64, i64),
}

struct Hot {
    started: i64,
    last: i64,
    peak: f64,
}

/// Which records are saved.
#[derive(Clone, Copy, PartialEq)]
pub enum Save {
    /// Those of apps with a run that just ended, for whoever waits for it.
    Ended,
    Changed,
    All,
}

pub struct Engine {
    classifier: Classifier,
    own_pid: i32,
    hot_c: f64,
    now: i64,
    clocks: Option<Clocks>,
    procs: HashMap<i32, Proc>,
    apps: Vec<App>,
    by_key: HashMap<Rc<str>, usize>,
    day: String,
    n: u64,
    mac: MacDay,
    mac_step: (Step, f64),
    temp_c: Option<f64>,
    hot: Option<Hot>,
    own: Vec<&'static str>,
    input_since_gpu: (Option<InputState>, f64),
    input_since_others: (Option<InputState>, f64),
    points: Vec<(String, TimelinePoint)>,
    runs: Vec<RunRecord>,
    keys: Vec<&'static str>,
    skipped: bool,
}

fn joined(a: Option<InputState>, b: InputState) -> Option<InputState> {
    Some(a.map_or(b, |a| a.and(b)))
}

impl Engine {
    /// The app that was in front at the last reading, and when that was.
    pub fn in_front(&self) -> impl Iterator<Item = (&Path, i64)> {
        self.apps
            .iter()
            .filter(|a| a.day.last_front == self.now)
            .filter_map(|a| Some((Path::new(a.day.app_path.as_ref()?), a.day.last_front)))
    }

    pub fn new(own_pid: i32, own_app: Option<PathBuf>, hot_c: f64) -> Self {
        Self {
            classifier: Classifier::new(own_pid, own_app),
            own_pid,
            hot_c,
            now: 0,
            clocks: None,
            procs: HashMap::new(),
            apps: Vec::new(),
            by_key: HashMap::new(),
            day: String::new(),
            n: 0,
            mac: MacDay::default(),
            mac_step: Default::default(),
            temp_c: None,
            hot: None,
            own: Vec::new(),
            input_since_gpu: (None, 0.0),
            input_since_others: (None, 0.0),
            points: Vec::new(),
            runs: Vec::new(),
            keys: Vec::new(),
            skipped: false,
        }
    }

    /// Goes on with what was recorded earlier today.
    pub fn resume(&mut self, n: u64, day: DaySummary) {
        self.n = n;
        self.day = day.day;
        self.mac = day.mac;
        self.by_key.clear();
        self.apps.clear();
        self.procs.clear();
        for (_, a) in day.apps {
            self.add_app(a);
        }
    }

    pub fn day(&self) -> &str {
        &self.day
    }

    /// The time since the last snapshot is not counted: the Mac slept or another user had it.
    pub fn skip(&mut self) {
        self.skipped = true;
    }

    fn add_app(&mut self, day: AppDay) -> usize {
        let i = self.apps.len();
        self.by_key.insert(day.key.as_str().into(), i);
        if self.apps.len() == self.apps.capacity() {
            self.apps.reserve_exact(64);
        }
        self.apps.push(App {
            day,
            build: BuildKey::default(),
            procs: 0,
            readable: 0,
            state: None,
            run: Run::default(),
            tick: Tick::default(),
            step: Step::default(),
            gpu_span: Span::default(),
            others_span: Span::default(),
            gpu_pct: 0.0,
            rate_ns: 0.0,
            born: None,
            mem: 0,
            trend_secs: TREND_SECS,
            heat: (0, 0, 0),
            unsaved_ns: 0,
            changed: false,
            ended: false,
            told: (0, 0),
        });
        i
    }

    fn app(&mut self, c: Classification) -> usize {
        if let Some(&i) = self.by_key.get(c.app_key.as_str()) {
            let d = &mut self.apps[i].day;
            d.exe_path = d
                .exe_path
                .take()
                .or(c.exe_path.map(|p| p.display().to_string()));
            self.apps[i].build = c.build;
            return i;
        }
        let show = |p: Option<PathBuf>| p.map(|p| p.display().to_string());
        let i = self.add_app(AppDay {
            key: c.app_key,
            name: c.name,
            // The path of an app says enough without that of its program.
            exe_path: if c.app_path.is_some() {
                None
            } else {
                show(c.exe_path)
            },
            app_path: show(c.app_path),
            project_root: show(c.project_root),
            kind: c.kind,
            apple: c.apple,
            is_owl: c.is_owl,
            first_seen: self.now,
            last_seen: self.now,
            ..Default::default()
        });
        self.apps[i].build = c.build;
        i
    }

    /// The entry for programs that `parent` started and that were too short to be seen.
    fn short_programs(&mut self, parent: usize) -> usize {
        let d = &self.apps[parent].day;
        if d.kind.is_compiling() || d.is_owl {
            return parent;
        }
        let key = format!("{}#short", d.key);
        if let Some(&i) = self.by_key.get(key.as_str()) {
            return i;
        }
        let day = AppDay {
            key,
            name: format!("{} (short programs)", d.name),
            project_root: d.project_root.clone(),
            kind: BuildKind::Standalone,
            first_seen: self.now,
            last_seen: self.now,
            ..Default::default()
        };
        self.add_app(day)
    }

    /// Counts what happened since the last snapshot. Says whether anything was busy.
    pub fn ingest(&mut self, s: &Snapshot, describe: &mut dyn FnMut(&RawProc) -> Program) -> bool {
        let now = s.at.wall_secs as i64;
        self.now = now;
        let last = self.clocks.replace(s.at);
        let dt = last.map_or(0.0, |l| {
            s.at.awake_ns.saturating_sub(l.awake_ns) as f64 / 1e9
        });
        let slept = last.is_some_and(|l| {
            let awake = s.at.awake_ns as i128 - l.awake_ns as i128;
            let passed = s.at.continuous_ns as i128 - l.continuous_ns as i128;
            awake < 0 || passed - awake > 1_500_000_000
        });
        let count = last.is_some() && !slept && !self.skipped && dt > 0.0;
        self.skipped = false;
        let dt = if count { dt } else { 0.0 };
        self.temperature(s.mac.temp_c);

        // Processes that ended since. Their parents know what they used until then.
        let alive: HashMap<i32, &RawProc> = s.procs.iter().map(|p| (p.pid, p)).collect();
        let mut ended: Vec<i32> = self
            .procs
            .iter()
            .filter(|(pid, p)| alive.get(pid).is_none_or(|r| r.start != p.start))
            .map(|(pid, _)| *pid)
            .collect();
        // Children first, so that what they used reaches the parent of a parent that ended too.
        ended.sort_by_cached_key(|pid| std::cmp::Reverse(self.depth(*pid)));
        for pid in ended {
            self.ended(pid, dt);
        }

        for r in &s.procs {
            self.process(r, s, last.is_some() && count, dt, describe);
        }
        if let Some(others) = &s.others {
            for (pid, p) in &mut self.procs {
                if p.last.is_some() {
                    continue;
                }
                let Some(&cpu) = others.get(pid) else {
                    continue;
                };
                if let Some(before) = p.other_cpu.replace(cpu) {
                    let t = &mut self.apps[p.app].tick;
                    t.other_ns = Some(t.other_ns.unwrap_or(0) + cpu.saturating_sub(before));
                }
            }
        }

        let own_changed = self.own != s.own;
        let busy = self.count(s, dt, own_changed);
        if count {
            self.count_mac(s, dt);
        }
        if own_changed {
            self.own.clone_from(&s.own);
        }
        busy
    }

    /// How many of the processes above this one are known.
    fn depth(&self, mut pid: i32) -> usize {
        (0..64)
            .take_while(|_| {
                self.procs.get(&pid).is_some_and(|p| {
                    pid = p.ppid;
                    self.procs.contains_key(&pid)
                })
            })
            .count()
    }

    fn ended(&mut self, pid: i32, dt: f64) {
        let Some(p) = self.procs.remove(&pid) else {
            return;
        };
        let a = &mut self.apps[p.app];
        a.procs = a.procs.saturating_sub(1);
        if p.last.is_some() {
            a.readable = a.readable.saturating_sub(1);
        }
        let Some(parent) = self.procs.get_mut(&p.ppid) else {
            return;
        };
        // What its own children used and it did not collect before the last look comes along.
        parent.counted += p.counted;
        parent.gone.extend(p.gone);
        parent.counted += match p.last {
            Some(u) => u.cpu_ns + u.child_cpu_ns,
            None => p.other_cpu.unwrap_or(0),
        };
        if p.last.is_some() {
            parent.gone.push(Gone {
                app: p.app,
                most_ns: (p.rate_ns.max(1e9) * 1.5 * dt.max(1.0)) as u64,
                since: self.now,
            });
        }
    }

    fn process(
        &mut self,
        r: &RawProc,
        s: &Snapshot,
        count: bool,
        dt: f64,
        describe: &mut dyn FnMut(&RawProc) -> Program,
    ) {
        // A process that started another program keeps its number and counters.
        let known = self.procs.get(&r.pid).map(|p| p.comm == r.comm);
        if known != Some(true) {
            let before = self.procs.remove(&r.pid);
            if let Some(b) = &before {
                let a = &mut self.apps[b.app];
                a.procs = a.procs.saturating_sub(1);
                a.readable = a.readable.saturating_sub(u32::from(b.last.is_some()));
            }
            let app = self.whose(r, describe);
            let a = &mut self.apps[app];
            if a.procs == 0 {
                a.begin_run(
                    if before.is_some() {
                        self.now
                    } else {
                        r.start.0 as i64
                    },
                    self.now,
                );
                a.born = (count && before.is_none())
                    .then(|| r.start.0 as f64 + f64::from(r.start.1) / 1e6);
            } else if a.run.total.samples == 0 && before.is_none() {
                a.run.started = a.run.started.min(r.start.0 as i64);
                a.day.run_started = a.run.started;
            }
            a.procs += 1;
            a.readable += u32::from(r.usage.is_some());
            // One that is new started after the last snapshot, so all it used is new too.
            let from = match &before {
                Some(b) => b.last,
                None if count => r.usage.map(|_| Rusage::default()),
                None => r.usage,
            };
            self.procs.insert(
                r.pid,
                Proc {
                    start: r.start,
                    comm: r.comm,
                    ppid: r.ppid,
                    app,
                    last: from,
                    other_cpu: None,
                    rate_ns: 0.0,
                    counted: before.as_ref().map_or(0, |b| b.counted),
                    gone: before.map_or_else(Vec::new, |b| b.gone),
                },
            );
        }
        let Some(p) = self.procs.get_mut(&r.pid) else {
            return;
        };
        p.ppid = r.ppid;
        let app = p.app;
        let mac = &s.mac;
        let t = &mut self.apps[app].tick;
        t.front |= mac.front_pid == Some(r.pid);
        t.visible |= mac.visible_pids.contains(&r.pid);
        t.audio |= mac.audio_pids.contains(&r.pid);
        t.awake |= mac.awake_pids.contains(&r.pid);
        if t.mark.is_none() && !s.marks.is_empty() {
            t.mark = s
                .marks
                .iter()
                .find(|m| m.pid == r.pid && (m.start_sec == 0 || m.start_sec == r.start.0))
                .map(|m| intern(&format!("mark:{}", m.state)));
        }

        let Some(u) = r.usage else { return };
        t.readable = true;
        t.mem += u.footprint;
        t.mem_peak += u.max_footprint;
        if p.last.is_none() {
            self.apps[app].readable += 1;
        }
        let t = &mut self.apps[app].tick;
        let old = p.last.replace(u).unwrap_or(u);
        // A counter that went back started again; nothing is known about the time in between.
        if !count || u.cpu_ns < old.cpu_ns {
            p.counted = 0;
            p.gone.clear();
            return;
        }
        let cpu = u.cpu_ns - old.cpu_ns;
        p.rate_ns = cpu as f64 / dt;
        t.cpu_ns += cpu;
        t.pcpu_ns += u.pcpu_ns.saturating_sub(old.pcpu_ns);
        t.energy_nj += u.energy_nj.saturating_sub(old.energy_nj);
        t.wakeups += u.wakeups.saturating_sub(old.wakeups);
        t.read += u.disk_read.saturating_sub(old.disk_read);
        t.write += u.disk_write.saturating_sub(old.disk_write);
        t.billed += u.billed_sys_ns.saturating_sub(old.billed_sys_ns);
        t.serviced += u.serviced_sys_ns.saturating_sub(old.serviced_sys_ns);

        // Children it collected: first what was counted while they ran, then their last moments,
        // and the rest is from children nobody saw.
        let children = u.child_cpu_ns.saturating_sub(old.child_cpu_ns);
        let seen = children.min(p.counted);
        p.counted -= seen;
        let mut rest = children - seen;
        let mut late = Vec::new();
        if rest > 0 {
            for g in p.gone.drain(..) {
                let ns = rest.min(g.most_ns);
                rest -= ns;
                late.push((g.app, ns));
            }
        }
        // Some are never collected by the parent they had.
        p.gone.retain(|g| self.now - g.since < 10);
        if p.gone.is_empty() && children == 0 {
            p.counted = 0;
        }
        for (i, ns) in late {
            self.apps[i].tick.cpu_ns += ns;
            self.mac.child_recovered_cpu_ns += ns;
        }
        // Nobody saw them, so they ran since the last look, and no longer than all cores can.
        rest = rest.min((s.cores.max(1) as f64 * dt * 1e9) as u64);
        if rest > 0 {
            let i = self.short_programs(app);
            self.apps[i].tick.cpu_ns += rest;
            self.mac.child_recovered_cpu_ns += rest;
        }
    }

    fn whose(&mut self, r: &RawProc, describe: &mut dyn FnMut(&RawProc) -> Program) -> usize {
        let owl = self.own_pid;
        // What Owl starts counts as Owl, except the guard, which is listed on its own.
        if r.ppid == owl
            && r.pid != owl
            && crate::sys::usage::comm_name(&r.comm) != "owl-guard"
            && let Some(p) = self.procs.get(&owl)
        {
            return p.app;
        }
        let d = describe(r);
        let c = self.classifier.classify(
            r.pid,
            d.exe.as_deref(),
            &crate::sys::usage::comm_name(&r.comm),
            d.responsible.as_deref(),
            d.cwd.as_deref(),
        );
        self.app(c)
    }

    /// Books what every app did to its build, its states, its run and its graph.
    fn count(&mut self, s: &Snapshot, dt: f64, own_changed: bool) -> bool {
        let now = self.now;
        let display_off = s.mac.display_asleep;
        let battery = s.mac.power == PowerSource::Battery;
        let hot = self.hot.is_some();
        let mut gpu: HashMap<usize, u64> = HashMap::new();
        if let Some(g) = &s.gpu {
            for (pid, ns) in g {
                if let Some(p) = self.procs.get(pid) {
                    *gpu.entry(p.app).or_default() += ns;
                }
            }
        }
        for since in [&mut self.input_since_gpu, &mut self.input_since_others] {
            *since = (joined(since.0, s.input), since.1 + dt);
        }
        let (gpu_input, gpu_dt) = self.input_since_gpu;
        let (others_input, others_dt) = self.input_since_others;

        let mut busy = false;
        let mut keys = std::mem::take(&mut self.keys);
        for (i, a) in self.apps.iter_mut().enumerate() {
            let t = std::mem::take(&mut a.tick);
            if a.procs == 0 && t.cpu_ns == 0 && a.run.started == 0 {
                continue;
            }
            // The time an app ran during this interval, when it began or ended in it.
            let dt = match a.born.take() {
                Some(at) => (s.at.wall_secs - at).clamp(0.01, dt.max(0.01)),
                None if a.procs == 0 && a.rate_ns > 0.0 => dt.min(t.cpu_ns as f64 / a.rate_ns),
                None => dt,
            };
            let state = AppState {
                visibility: if a.procs == 0 {
                    a.state.unwrap_or_default().visibility
                } else if now - a.run.started < STARTING_SECS {
                    Visibility::Starting
                } else if t.front {
                    Visibility::Front
                } else if t.visible {
                    Visibility::Visible
                } else {
                    Visibility::Hidden
                },
                audio: t.audio,
                keeping_awake: t.awake,
                display_off,
                battery,
                hot,
                mark: t.mark,
            };
            let own: &[&'static str] = if a.day.is_owl { &self.own } else { &[] };
            let from = a.state.unwrap_or(state);
            let mut changed = Changed::between(&from, &state, a.day.is_owl && own_changed);
            if s.at_switch {
                changed.at_switch();
            }
            if a.state.replace(state).is_none() {
                a.gpu_span.from = state;
                a.others_span.from = state;
            }
            a.gpu_span.changed.add(changed);
            a.others_span.changed.add(changed);

            if t.readable {
                a.mem = t.mem;
            }
            if dt > 0.0 {
                a.day.last_seen = now;
                if t.front {
                    a.day.last_front = now;
                }
                a.day.partial |= a.procs > a.readable;
                let full = t.readable;
                let o = Observation {
                    dt_secs: dt,
                    cpu_ns: full.then_some(t.cpu_ns),
                    pcpu_ns: full.then_some(t.pcpu_ns),
                    gpu_ns: None,
                    energy_nj: full.then_some(t.energy_nj),
                    mem_bytes: full.then_some(t.mem),
                    // Of several processes the peaks need not have been at the same time.
                    mem_peak_bytes: (a.readable == 1 && full).then_some(t.mem_peak),
                    disk_read: full.then_some(t.read),
                    disk_write: full.then_some(t.write),
                    wakeups: full.then_some(t.wakeups),
                    billed_sys_ns: t.billed,
                    serviced_sys_ns: t.serviced,
                };
                // Single runs of what belongs to macOS are not looked at.
                let kept = a.day.kind != BuildKind::System;
                let b = a.day.build(&a.build, now);
                let b = &mut a.day.builds[b];
                b.last_seen = now;
                from.keys(changed, Some(s.input), own, &mut keys);
                let cpu_pct = t.cpu_ns as f64 / (dt * 1e7);
                if full && is_resting(cpu_pct, a.gpu_pct, (t.read + t.write) as f64 / dt) {
                    keys.push("app:resting");
                }
                b.total.record(&o);
                a.run.total.record(&o);
                for k in &keys {
                    b.states.at(k).record(&o);
                    if kept {
                        a.run.part(k).record(&o);
                    }
                }
                if !full && t.cpu_ns > 0 {
                    // Found in the counters of a parent.
                    b.total.cpu(t.cpu_ns, dt);
                    a.run.total.cpu(t.cpu_ns, dt);
                }
                if let Some(ns) = t.other_ns {
                    if full {
                        b.total.cpu_total_ns += ns;
                        a.run.total.cpu_ns += ns;
                    } else if others_dt > 0.0 {
                        b.total.cpu(ns, others_dt);
                        a.run.total.cpu(ns, others_dt);
                        let sp = a.others_span;
                        sp.from.keys(sp.changed, others_input, own, &mut keys);
                        for k in &keys {
                            b.states.at(k).cpu(ns, others_dt);
                            if kept {
                                a.run.part(k).cpu(ns, others_dt);
                            }
                        }
                    }
                }
                if s.gpu.is_some() && gpu_dt > 0.0 && a.procs > 0 {
                    let ns = gpu.get(&i).copied().unwrap_or(0);
                    a.gpu_pct = ns as f64 / (gpu_dt * 1e7);
                    b.total.gpu(ns, gpu_dt);
                    a.run.total.gpu(ns, gpu_dt);
                    let sp = a.gpu_span;
                    sp.from.keys(sp.changed, gpu_input, own, &mut keys);
                    for k in &keys {
                        b.states.at(k).gpu(ns, gpu_dt);
                        if kept {
                            a.run.part(k).gpu(ns, gpu_dt);
                        }
                    }
                    a.step.gpu_ns += ns;
                    a.step.gpu_secs += gpu_dt;
                    if hot {
                        a.heat.1 += ns;
                    }
                }
                let used = t.cpu_ns + t.other_ns.unwrap_or(0);
                if hot {
                    a.heat.0 += t.energy_nj;
                    a.heat.2 += used;
                }
                a.rate_ns = t.cpu_ns as f64 / dt;
                self.mac.attributed_cpu_ns += used;
                self.mac.energy_total_nj += t.energy_nj;
                a.unsaved_ns += used;
                a.changed |= a.unsaved_ns >= CHANGED_CPU_NS || changed.of_the_app();
                busy |= cpu_pct >= 3.0;
                a.remember_memory(now);
                if let Some(p) = a.graph(now, dt, used, t.other_ns.is_some(), self.temp_c) {
                    self.points.push((a.day.key.clone(), p));
                }
            }
            if s.gpu.is_some() {
                a.gpu_span = Span {
                    from: state,
                    ..Default::default()
                };
            }
            if s.others.is_some() {
                a.others_span = Span {
                    from: state,
                    ..Default::default()
                };
            }
            if a.procs == 0
                && let Some(r) = a.end_run(now)
            {
                self.runs.push(r);
            }
        }
        self.keys = keys;
        if s.gpu.is_some() {
            self.input_since_gpu = (None, 0.0);
        }
        if s.others.is_some() {
            self.input_since_others = (None, 0.0);
        }
        busy
    }

    fn count_mac(&mut self, s: &Snapshot, dt: f64) {
        let m = &mut self.mac;
        m.secs += dt;
        m.samples += 1;
        m.cores = s.cores;
        let cpu = s.mac_cpu_ns.unwrap_or(0);
        m.cpu_total_ns += cpu;
        if let Some(g) = s.mac_gpu_pct {
            m.gpu_pct_secs += g * dt;
            m.gpu_secs += dt;
        }
        m.battery_wh = s.battery_wh.or(m.battery_wh);
        let (step, gpu) = &mut self.mac_step;
        if step.secs == 0.0 {
            step.at = self.now;
        }
        step.secs += dt;
        step.cpu_ns += cpu;
        *gpu = s.mac_gpu_pct.unwrap_or(*gpu);
        if step.secs >= COARSE_STEP {
            self.points.push((
                MAC_KEY.into(),
                TimelinePoint {
                    at: step.at,
                    dt_secs: step.secs,
                    cpu_pct: step.cpu_ns as f64 / (step.secs * 1e7 * s.cores.max(1) as f64),
                    gpu_pct: Some(*gpu),
                    mem_bytes: None,
                    temp_c: self.temp_c,
                    state: if self.hot.is_some() {
                        "mac:hot"
                    } else if s.mac.display_asleep {
                        "mac:display_off"
                    } else {
                        "mac:display_on"
                    },
                },
            ));
            self.mac_step = Default::default();
        }
    }

    // Heat.

    fn temperature(&mut self, temp: Option<f64>) {
        self.temp_c = temp;
        let Some(t) = temp else { return };
        self.mac.temp_max_c = Some(self.mac.temp_max_c.map_or(t, |m| m.max(t)));
        match &mut self.hot {
            None if t >= self.hot_c => {
                self.hot = Some(Hot {
                    started: self.now,
                    last: self.now,
                    peak: t,
                });
                self.apps.iter_mut().for_each(|a| a.heat = (0, 0, 0));
            }
            Some(h) if t >= self.hot_c - COOL_BY => {
                h.last = self.now;
                h.peak = h.peak.max(t);
            }
            Some(h) if self.now - h.last >= COOL_SECS => self.end_heat(),
            _ => {}
        }
    }

    fn end_heat(&mut self) {
        let Some(h) = self.hot.take() else { return };
        let secs = (h.last - h.started).max(1) as f64;
        let mut all: Vec<(u64, HeatContributor)> = self
            .apps
            .iter()
            .filter(|a| a.heat != (0, 0, 0))
            .map(|a| {
                let (energy, gpu, cpu) = a.heat;
                let c = HeatContributor {
                    key: a.day.key.clone(),
                    name: a.day.name.clone(),
                    kind: a.day.kind,
                    energy_mj: (energy > 0).then_some(energy as f64 / 1e6),
                    gpu_ms: (gpu > 0).then_some(gpu as f64 / 1e6),
                    cpu_percent_of_core: (cpu > 0).then_some(cpu as f64 / (secs * 1e7)),
                    system_companion: a.day.kind == BuildKind::System && a.readable == 0,
                };
                // Energy is not known for all, so they are put in order by the time they worked.
                (cpu + gpu, c)
            })
            .collect();
        all.sort_by_key(|x| std::cmp::Reverse(x.0));
        let (companions, top): (Vec<_>, Vec<_>) = all
            .into_iter()
            .map(|x| x.1)
            .partition(|c| c.system_companion);
        let first = |v: Vec<HeatContributor>| v.into_iter().take(5).collect();
        self.mac.hot_periods.push(HeatPeriod {
            started_at: h.started,
            ended_at: h.last,
            peak_c: h.peak,
            threshold_c: self.hot_c,
            top: first(top),
            companions: first(companions),
        });
    }

    // Saving.

    /// A run just ended that somebody may be waiting for.
    pub fn has_news(&self) -> bool {
        self.apps.iter().any(|a| a.is_news(self.now))
    }

    /// Saves the records that changed, or all of them. What could not be saved stays for later.
    pub fn save(&mut self, env: &Env, what: Save) {
        let (now, all) = (self.now, what == Save::All);
        let wanted = |a: &App| match what {
            Save::Ended => a.is_news(now),
            Save::Changed => a.changed,
            Save::All => true,
        };
        self.n += 1;
        for a in &mut self.apps {
            let kept = a.procs > 0 && a.day.kind != BuildKind::System && wanted(a);
            a.day.run = kept.then(|| Box::new(a.run.record(&a.day.key, self.now, true)));
        }
        let day = &self.day;
        let apps: Vec<&AppDay> = self
            .apps
            .iter()
            .filter(|a| wanted(a) && !a.day.builds.is_empty())
            .map(|a| &a.day)
            .collect();
        let saved = if all {
            store::save_day(env, day, self.n, &self.mac, &apps)
        } else {
            store::save_changes(env, day, self.n, &self.mac, &apps)
        };
        if saved.is_ok() {
            for a in &mut self.apps {
                a.day.run = None;
                if wanted(a) {
                    a.changed = false;
                    a.unsaved_ns = 0;
                    if what == Save::Ended {
                        // A program that starts again and again is saved less and less often.
                        let soon = now - a.told.0 < 120;
                        a.told = (now, if soon { (a.told.1 * 2).clamp(2, 60) } else { 0 });
                    }
                    a.ended = false;
                }
            }
        }
        let points = if what == Save::Ended {
            &[][..]
        } else {
            &self.points
        };
        if store::save_detail(env, day, points, &self.runs).is_ok() || self.points.len() > 5_000 {
            if what != Save::Ended {
                self.points = Vec::new();
            }
            self.runs = Vec::new();
        }
    }

    /// Begins the record of another day. Runs go on.
    pub fn new_day(&mut self, n: u64, day: DaySummary) {
        let old = std::mem::take(&mut self.apps);
        let running: HashSet<usize> = self.procs.values().map(|p| p.app).collect();
        let mut place: HashMap<usize, usize> = HashMap::new();
        self.by_key.clear();
        self.n = n;
        self.day = day.day;
        self.mac = day.mac;
        for (_, a) in day.apps {
            self.add_app(a);
        }
        for (i, mut a) in old.into_iter().enumerate() {
            if !running.contains(&i) {
                continue;
            }
            let to = match self.by_key.get(a.day.key.as_str()) {
                Some(&to) => {
                    a.day = std::mem::take(&mut self.apps[to].day);
                    to
                }
                None => self.add_app(AppDay::default()),
            };
            if !a.day.builds.is_empty() && !self.by_key.contains_key(a.day.key.as_str()) {
                a.day.builds = Vec::new();
                a.day.heavy_windows = Vec::new();
                a.day.first_seen = self.now;
            }
            self.by_key.insert(a.day.key.as_str().into(), to);
            a.changed = true;
            self.apps[to] = a;
            place.insert(i, to);
        }
        self.by_key.remove("");
        for p in self.procs.values_mut() {
            p.app = place.get(&p.app).copied().unwrap_or(p.app);
            p.gone.clear();
        }
    }

    /// Ends what is still open, before Owl quits.
    pub fn finish(&mut self) {
        self.end_heat();
        for a in &mut self.apps {
            if let Some(p) = a.close_step(self.temp_c) {
                self.points.push((a.day.key.clone(), p));
            }
        }
        // Other apps go on without Owl, but its own run is over.
        if let Some(p) = self.procs.get(&self.own_pid) {
            let a = &mut self.apps[p.app];
            self.runs.extend(a.end_run(self.now));
            a.procs = 0;
        }
    }

    #[cfg(test)]
    pub fn app_day(&self, key: &str) -> AppDay {
        let mut a = self.apps[self.by_key[key]].day.clone();
        a.sum();
        a
    }

    #[cfg(test)]
    pub fn keys(&self) -> Vec<String> {
        self.by_key.keys().map(|k| k.to_string()).collect()
    }

    #[cfg(test)]
    pub fn mac(&self) -> &MacDay {
        &self.mac
    }

    #[cfg(test)]
    pub fn ended_runs(&self) -> &[RunRecord] {
        &self.runs
    }

    #[cfg(test)]
    pub fn graph(&self) -> &[(String, TimelinePoint)] {
        &self.points
    }
}

impl App {
    fn is_news(&self, now: i64) -> bool {
        self.ended && now >= self.told.0 + self.told.1
    }

    fn begin_run(&mut self, started: i64, now: i64) {
        self.run = Run {
            started: started.max(1),
            build: self.build.clone(),
            ..Default::default()
        };
        if self.day.run_started != self.run.started {
            self.day.run_started = self.run.started;
            self.day.mem_trend.clear();
        }
        self.trend_secs = TREND_SECS;
        self.step = Step::default();
        (self.gpu_pct, self.rate_ns) = (0.0, 0.0);
        self.state = None;
        if self.day.first_seen == 0 {
            self.day.first_seen = now;
        }
    }

    fn end_run(&mut self, now: i64) -> Option<RunRecord> {
        if self.run.started == 0 {
            return None;
        }
        let run = std::mem::take(&mut self.run);
        self.changed = true;
        self.ended = true;
        self.mem = 0;
        let i = self.day.build(&run.build, now);
        let b = &mut self.day.builds[i];
        b.runs += 1;
        if run.total.secs >= 1.0 {
            for (k, m) in run
                .states
                .iter()
                .filter(|s| s.1.secs >= 1.0 && !s.0.starts_with('~'))
            {
                b.run_stats.at(k).push(&m.metrics());
            }
        }
        let worth = run.total.secs >= RUN_LEAST_SECS || run.total.cpu_ns >= RUN_LEAST_CPU_NS;
        (worth && self.day.kind != BuildKind::System).then(|| run.record(&self.day.key, now, false))
    }

    fn remember_memory(&mut self, now: i64) {
        let trend = &mut self.day.mem_trend;
        if self.mem < TREND_LEAST
            || trend
                .last()
                .is_some_and(|l| (0..self.trend_secs).contains(&(now - l.0)))
        {
            return;
        }
        if trend.len() >= TREND_LEN {
            let mut i = 0;
            trend.retain(|_| {
                i += 1;
                i % 2 == 1
            });
            self.trend_secs *= 2;
        }
        trend.push((now, self.mem));
    }

    fn graph(
        &mut self,
        now: i64,
        dt: f64,
        cpu_ns: u64,
        others_read: bool,
        temp: Option<f64>,
    ) -> Option<TimelinePoint> {
        let state = self.state.unwrap_or_default();
        let label = state.label();
        let st = &mut self.step;
        if st.secs == 0.0 {
            st.at = now - dt.round() as i64;
        }
        st.secs += dt;
        st.cpu_ns += cpu_ns;
        if st.label == label {
            st.lead += dt;
        } else if st.lead > dt {
            st.lead -= dt;
        } else {
            (st.label, st.lead) = (label, dt);
        }
        let fine = st.cpu_ns as f64 / (st.secs * 1e7) >= 3.0
            || matches!(state.visibility, Visibility::Front | Visibility::Starting)
            || state.mark.is_some();
        let full = if self.readable == 0 && self.procs > 0 {
            others_read
        } else {
            st.secs >= if fine { FINE_STEP } else { COARSE_STEP }
        };
        full.then(|| self.close_step(temp)).flatten()
    }

    /// Ends a step of the graph. Steps in which nothing happened are left out.
    fn close_step(&mut self, temp_c: Option<f64>) -> Option<TimelinePoint> {
        let st = std::mem::take(&mut self.step);
        if st.secs <= 0.0 {
            return None;
        }
        let cpu_pct = st.cpu_ns as f64 / (st.secs * 1e7);
        let gpu_pct = (st.gpu_secs > 0.0).then_some(st.gpu_ns as f64 / (st.gpu_secs * 1e7));
        if cpu_pct >= 25.0 {
            self.day
                .heavy((st.at, st.at + st.secs.round() as i64, cpu_pct));
        }
        let quiet = matches!(st.label, "app:hidden" | "app:visible" | "mac:display_off");
        if quiet && cpu_pct < 0.5 && gpu_pct.unwrap_or(0.0) < 0.5 {
            return None;
        }
        Some(TimelinePoint {
            at: st.at,
            dt_secs: st.secs,
            cpu_pct,
            gpu_pct,
            mem_bytes: (self.mem > 0).then_some(self.mem),
            temp_c,
            state: st.label,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    const T0: i64 = 1_800_000_000;

    /// A made-up Mac whose clock and processes are moved by hand.
    struct Play {
        eng: Engine,
        s: Snapshot,
        paths: HashMap<i32, &'static str>,
    }

    impl Play {
        fn new() -> Self {
            let mut eng = Engine::new(10, Some("/Applications/Owl.app".into()), 80.0);
            eng.resume(
                1,
                DaySummary {
                    day: "2027-01-15".into(),
                    ..Default::default()
                },
            );
            let mut p = Self {
                eng,
                s: Snapshot {
                    cores: 8,
                    at: Clocks {
                        wall_secs: T0 as f64,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                paths: HashMap::new(),
            };
            p.mac(|m| m.on_console = true);
            p
        }

        fn mac(&mut self, f: impl Fn(&mut MacSnapshot)) {
            f(Rc::make_mut(&mut self.s.mac));
        }

        /// A process that has run for a while, unless `new`.
        fn run(&mut self, pid: i32, ppid: i32, path: &'static str, new: bool) {
            self.paths.insert(pid, path);
            let mut comm = [0; 16];
            let name = path.rsplit('/').next().unwrap().as_bytes();
            let n = name.len().min(15);
            comm[..n].copy_from_slice(&name[..n]);
            let start = self.s.at.wall_secs as u64 - if new { 0 } else { 1000 };
            self.s.procs.push(RawProc {
                pid,
                ppid,
                start: (start, 0),
                comm,
                usage: Some(Rusage {
                    footprint: 50_000_000,
                    ..Default::default()
                }),
            });
        }

        fn at(&mut self, pid: i32) -> &mut Rusage {
            let p = self.s.procs.iter_mut().find(|p| p.pid == pid).unwrap();
            p.usage.as_mut().unwrap()
        }

        fn end(&mut self, pid: i32) {
            self.s.procs.retain(|p| p.pid != pid);
        }

        fn look(&mut self) {
            let paths = &self.paths;
            self.eng.ingest(&self.s, &mut |p| Program {
                exe: paths.get(&p.pid).map(Into::into),
                ..Default::default()
            });
            self.s.at_switch = false;
        }

        /// Time goes on, and each process uses its share of a core meanwhile.
        fn step(&mut self, secs: f64, cpu: &[(i32, f64)]) {
            self.clock(secs, secs);
            for (pid, pct) in cpu {
                self.at(*pid).cpu_ns += (pct * secs * 1e7) as u64;
            }
            self.look();
        }

        fn clock(&mut self, awake: f64, passed: f64) {
            let c = &mut self.s.at;
            c.wall_secs += passed;
            c.awake_ns += (awake * 1e9) as u64;
            c.continuous_ns += (passed * 1e9) as u64;
        }

        fn app(&self, name: &str) -> AppDay {
            let k = self.eng.keys().into_iter().find(|k| k.ends_with(name));
            self.eng
                .app_day(&k.unwrap_or_else(|| panic!("{name} in {:?}", self.eng.keys())))
        }
    }

    const PAINT: &str = "/Applications/Paint.app/Contents/MacOS/Paint";
    const NOTES: &str = "/Applications/Notebook.app/Contents/MacOS/Notebook";

    fn close(a: Option<f64>, b: f64) {
        let v = a.unwrap_or(f64::NAN);
        assert!((v - b).abs() <= b.abs() * 0.02 + 0.01, "{v} instead of {b}");
    }

    #[test]
    fn use_is_counted_for_the_state_it_happened_in() {
        let mut p = Play::new();
        p.run(100, 1, PAINT, false);
        p.run(200, 1, NOTES, false);
        p.mac(|m| m.front_pid = Some(100));
        p.look();
        for _ in 0..20 {
            p.step(1.0, &[(100, 40.0), (200, 1.0)]);
        }
        // Told at the moment of the switch: the second before belongs to the app that was in front.
        p.mac(|m| m.front_pid = Some(200));
        p.s.at_switch = true;
        p.step(0.4, &[(100, 40.0), (200, 1.0)]);
        for _ in 0..20 {
            p.step(1.0, &[(100, 2.0), (200, 10.0)]);
        }
        let a = p.app("Paint.app");
        let b = p.app("Notebook.app");
        assert_eq!(b.last_front, b.last_seen, "in front to the end");
        let front: Vec<_> = p.eng.in_front().map(|a| a.0.to_owned()).collect();
        assert_eq!(front, [Path::new("/Applications/Notebook.app")]);
        assert_eq!(b.last_front - a.last_front, 20, "until the switch");
        close(a.states.get("app:front").unwrap().cpu_avg(), 40.0);
        close(Some(a.states.get("app:front").unwrap().secs), 20.4);
        close(a.states.get("app:hidden").unwrap().cpu_avg(), 2.0);
        close(
            p.app("Notebook.app")
                .states
                .get("app:front")
                .unwrap()
                .cpu_avg(),
            10.0,
        );

        // Noticed late: a second that saw both states belongs to neither, but to the app.
        p.mac(|m| m.front_pid = Some(100));
        p.step(1.0, &[(100, 90.0)]);
        let a = p.app("Paint.app");
        close(a.states.get("app:front").unwrap().cpu_avg(), 40.0);
        close(a.states.get("app:hidden").unwrap().cpu_avg(), 2.0);
        close(Some(a.total.secs), 41.4);
        close(a.total.cpu_max(), 90.0);
    }

    #[test]
    fn an_ended_run_is_saved_at_once_and_repeated_ones_less_and_less_often() {
        const TOOL: &str = "/usr/local/bin/tool";
        let f = crate::tests::fx::Fx::new();
        let mut p = Play::new();
        p.run(200, 1, NOTES, false);
        p.look();
        let mut saves = Vec::new();
        for n in 0..100 {
            p.run(300 + n, 1, TOOL, true);
            p.step(1.0, &[(200, 50.0), (300 + n, 50.0)]);
            assert!(!p.eng.has_news() || n > 0);
            p.end(300 + n);
            p.step(1.0, &[(200, 50.0)]);
            if p.eng.has_news() {
                p.eng.save(&f.env, Save::Ended);
                saves.push(n);
            }
        }
        assert_eq!(saves[0], 0);
        assert!(saves.len() <= 10, "{saves:?}");
        let (_, d) = store::resume_day(&f.env, "2027-01-15");
        let names: Vec<&str> = d.apps.values().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["tool"]);
        p.eng.save(&f.env, Save::Changed);
        let (_, d) = store::resume_day(&f.env, "2027-01-15");
        let runs = d.apps.values().find(|a| a.name == "tool").unwrap().runs();
        assert_eq!(runs, 100);
    }

    #[test]
    fn each_kind_of_state_stands_for_itself() {
        let mut p = Play::new();
        p.run(100, 1, PAINT, false);
        p.look();
        p.s.input = InputState::Still;
        for _ in 0..10 {
            p.step(1.0, &[(100, 1.0)]);
        }
        p.mac(|m| m.audio_pids = [100].into());
        for _ in 0..11 {
            p.step(1.0, &[(100, 9.0)]);
        }
        p.mac(|m| {
            m.audio_pids.clear();
            m.power = PowerSource::Battery;
            m.display_asleep = true;
        });
        for _ in 0..11 {
            p.step(1.0, &[(100, 3.0)]);
        }
        let a = p.app("Paint.app");
        let of = |k: &str| a.states.get(k).unwrap_or_else(|| panic!("{k}")).clone();
        close(of("app:audio").cpu_avg(), 9.0);
        close(Some(of("app:audio").secs), 10.0);
        close(of("mac:display_off").cpu_avg(), 3.0);
        close(of("mac:battery").cpu_avg(), 3.0);
        close(Some(of("app:no_audio").secs), 20.0);
        close(Some(of("user:still").secs), 21.0);
        assert!(a.states.iter().all(|s| !s.0.starts_with('~')));
    }

    #[test]
    fn a_number_used_again_is_another_process() {
        let mut p = Play::new();
        p.run(100, 1, PAINT, false);
        p.at(100).cpu_ns = 5_000 * MS;
        p.look();
        p.step(1.0, &[(100, 10.0)]);
        p.end(100);
        p.clock(1.0, 1.0);
        p.run(100, 1, NOTES, true);
        p.at(100).cpu_ns = 200 * MS;
        p.look();
        p.step(1.0, &[(100, 5.0)]);
        assert_eq!(p.app("Paint.app").total.cpu_total_ns, 100 * MS);
        assert_eq!(p.app("Notebook.app").total.cpu_total_ns, 250 * MS);
        assert_eq!(p.app("Paint.app").runs(), 1);
        assert_eq!(p.app("Notebook.app").runs(), 0);
    }

    #[test]
    fn sleep_a_changed_clock_and_counters_that_restart_add_nothing() {
        let mut p = Play::new();
        p.run(100, 1, PAINT, false);
        p.look();
        p.step(1.0, &[(100, 10.0)]);
        // Eight hours of sleep.
        p.clock(2.0, 28_800.0);
        p.at(100).cpu_ns += 300 * MS;
        p.look();
        p.step(1.0, &[(100, 10.0)]);
        // The clock is set back by an hour; the time that passed stays right.
        p.s.at.wall_secs -= 3600.0;
        p.step(1.0, &[(100, 10.0)]);
        p.at(100).cpu_ns = 0;
        p.step(1.0, &[]);
        p.eng.skip();
        p.step(50.0, &[(100, 100.0)]);
        p.step(1.0, &[(100, 10.0)]);
        let t = p.app("Paint.app").total;
        assert_eq!(t.cpu_total_ns, 400 * MS);
        close(Some(t.secs), 5.0);
        close(t.cpu_max(), 10.0);
    }

    #[test]
    fn helpers_belong_to_their_app() {
        let mut p = Play::new();
        p.run(100, 1, PAINT, false);
        p.run(
            101,
            100,
            "/Applications/Paint.app/Contents/Frameworks/Paint Helper.app/Contents/MacOS/Paint Helper",
            false,
        );
        p.mac(|m| m.front_pid = Some(100));
        p.look();
        p.step(1.0, &[(100, 10.0), (101, 30.0)]);
        let a = p.app("Paint.app");
        assert_eq!(p.eng.keys().len(), 1);
        close(a.states.get("app:front").unwrap().cpu_avg(), 40.0);
        assert_eq!(a.total.mem_last, Some(100_000_000));
        assert_eq!(a.builds.len(), 1);
    }

    #[test]
    fn programs_that_end_between_two_looks_are_counted_once() {
        let mut p = Play::new();
        p.run(100, 1, "/opt/tools/runner", false);
        p.look();
        p.step(1.0, &[(100, 1.0)]);
        p.run(300, 100, "/opt/tools/worker", true);
        p.step(1.0, &[(300, 80.0)]);
        p.step(1.0, &[(300, 80.0)]);
        // It worked for half a second more, then its parent collected it, together with one of
        // 700 ms that nobody saw.
        p.end(300);
        p.at(100).child_cpu_ns = (1600 + 400 + 1300) * MS;
        p.step(1.0, &[]);
        p.step(1.0, &[]);
        let ns = |n: &str| p.app(n).total.cpu_total_ns / MS;
        assert_eq!(ns("worker"), 1600 + 1500);
        assert_eq!(ns("runner#short"), 200);
        assert_eq!(ns("runner"), 10);
        let all: u64 = p
            .eng
            .keys()
            .iter()
            .map(|k| p.eng.app_day(k).total.cpu_total_ns)
            .sum();
        assert_eq!(p.eng.mac().attributed_cpu_ns, all);
        assert_eq!(all / MS, 10 + 3300);
        assert_eq!(p.app("worker").runs(), 1);
        assert_eq!(p.eng.ended_runs().len(), 1);
    }

    #[test]
    fn a_script_and_its_programs_that_end_together_are_counted_once() {
        // The numbers of processes start again after a while, so a child can have a lower one.
        for (script, tool, part) in [(300, 301, 302), (303, 302, 301)] {
            let mut p = Play::new();
            p.run(100, 1, "/opt/tools/shell", false);
            p.look();
            p.run(script, 100, "/opt/tools/script", true);
            p.run(tool, script, "/opt/tools/tool", true);
            p.run(part, tool, "/opt/tools/part", true);
            for _ in 0..60 {
                p.step(1.0, &[(script, 1.0), (tool, 400.0), (part, 300.0)]);
            }
            let used = 60 * (10 + 4000 + 3000) * MS;
            for pid in [script, tool, part] {
                p.end(pid);
            }
            p.at(100).child_cpu_ns = used + 90 * MS;
            p.step(1.0, &[]);
            p.step(1.0, &[]);
            assert_eq!(p.eng.mac().attributed_cpu_ns, used + 90 * MS);
            assert!(!p.eng.keys().iter().any(|k| k.contains("#short")));
        }
    }

    #[test]
    fn no_more_is_counted_for_unseen_programs_than_the_mac_can_do() {
        let mut p = Play::new();
        p.run(100, 1, "/opt/tools/shell", false);
        p.look();
        p.step(1.0, &[]);
        p.at(100).child_cpu_ns = 900_000 * MS;
        p.step(1.0, &[]);
        assert_eq!(p.app("shell#short").total.cpu_total_ns, 8_000 * MS);
    }

    #[test]
    fn a_child_that_was_never_collected_does_not_hide_a_later_one() {
        let mut p = Play::new();
        p.run(100, 1, "/opt/tools/runner", false);
        p.look();
        p.run(300, 100, "/opt/tools/worker", true);
        p.step(1.0, &[(300, 50.0)]);
        p.end(300);
        for _ in 0..20 {
            p.step(1.0, &[]);
        }
        p.at(100).child_cpu_ns = 400 * MS;
        p.step(1.0, &[]);
        assert_eq!(p.app("runner#short").total.cpu_total_ns, 400 * MS);
        assert_eq!(p.app("worker").total.cpu_total_ns, 500 * MS);
    }

    #[test]
    fn processes_of_others_are_known_only_in_part() {
        let mut p = Play::new();
        p.run(400, 1, "/usr/libexec/sampled", false);
        p.s.procs[0].usage = None;
        p.s.others = Some([(400, 7_000 * MS)].into());
        p.look();
        for i in 1..=60 {
            p.s.others = (i == 60).then(|| [(400, 10_000 * MS)].into());
            p.step(1.0, &[]);
        }
        let a = p.app("sampled");
        assert!(a.partial);
        close(a.total.cpu_avg(), 5.0);
        close(Some(a.total.cpu_secs), 60.0);
        close(a.states.get("app:hidden").unwrap().cpu_avg(), 5.0);
        assert_eq!((a.total.mem_last, a.total.energy_mj()), (None, None));
        assert_eq!(a.kind, BuildKind::System);
    }

    #[test]
    fn graphics_time_goes_to_the_state_of_the_whole_time() {
        let mut p = Play::new();
        p.run(100, 1, PAINT, false);
        p.mac(|m| m.front_pid = Some(100));
        p.look();
        let mut five = |front: Option<i32>, ms: u64| {
            p.mac(|m| m.front_pid = front);
            for i in 1..=5 {
                p.s.gpu = (i == 5).then(|| [(100, ms * MS)].into());
                p.step(1.0, &[]);
            }
        };
        five(Some(100), 1000);
        five(Some(100), 1000);
        five(None, 500); // both states
        five(None, 50);
        let a = p.app("Paint.app");
        close(a.states.get("app:front").unwrap().gpu_avg(), 20.0);
        close(a.states.get("app:hidden").unwrap().gpu_avg(), 1.0);
        close(a.total.gpu_avg(), 12.75);
    }

    #[test]
    fn marks_of_an_app_become_states() {
        let mut p = Play::new();
        p.run(100, 1, PAINT, false);
        p.look();
        let mark = |state: &str, start| MarkEntry {
            pid: 100,
            start_sec: start,
            state: state.into(),
            updated_at: T0,
        };
        p.s.marks = Rc::new(vec![mark("export", T0 as u64 - 1000)]);
        for _ in 0..11 {
            p.step(1.0, &[(100, 70.0)]);
        }
        // One of a process that had this number before.
        p.s.marks = Rc::new(vec![mark("old", 5)]);
        for _ in 0..3 {
            p.step(1.0, &[(100, 1.0)]);
        }
        let a = p.app("Paint.app");
        close(a.states.get("mark:export").unwrap().cpu_avg(), 70.0);
        close(Some(a.states.get("mark:export").unwrap().secs), 10.0);
        assert!(a.states.get("mark:old").is_none());
        assert!(p.eng.graph().iter().all(|g| g.1.state != "mark:old"));
    }

    #[test]
    fn heat_names_what_worked_and_what_rose_with_it() {
        let mut p = Play::new();
        p.run(100, 1, PAINT, false);
        p.run(400, 1, "/usr/libexec/sampled", false);
        p.s.procs[1].usage = None;
        p.look();
        let mut cpu = 0;
        let mut go = |temp: f64, secs: usize, pct: f64| {
            p.mac(|m| m.temp_c = Some(temp));
            for _ in 0..secs {
                cpu += 300 * MS;
                p.s.others = Some([(400, cpu)].into());
                p.step(1.0, &[(100, pct)]);
            }
        };
        go(60.0, 5, 1.0);
        go(85.0, 100, 250.0);
        go(78.5, 20, 100.0); // still the same period
        go(91.0, 30, 250.0);
        go(60.0, 70, 1.0);
        let hot = &p.eng.mac().hot_periods;
        assert_eq!(hot.len(), 1);
        assert_eq!(
            (hot[0].peak_c, hot[0].top[0].name.as_str()),
            (91.0, "Paint")
        );
        assert_eq!(hot[0].companions.len(), 1);
        assert!((149..=151).contains(&hot[0].secs()), "{}", hot[0].secs());
    }

    #[test]
    fn a_run_goes_on_into_the_next_day() {
        let mut p = Play::new();
        p.run(100, 1, PAINT, false);
        p.look();
        p.step(1.0, &[(100, 10.0)]);
        p.eng.new_day(
            1,
            DaySummary {
                day: "2027-01-16".into(),
                ..Default::default()
            },
        );
        p.step(1.0, &[(100, 30.0)]);
        let a = p.app("Paint.app");
        assert_eq!(a.total.cpu_total_ns, 300 * MS);
        p.end(100);
        p.step(1.0, &[]);
        assert_eq!(p.eng.ended_runs()[0].metrics.cpu_total_ns, 400 * MS);
        assert_eq!(p.app("Paint.app").runs(), 1);
    }

    #[test]
    fn owl_books_what_it_starts_to_itself() {
        let mut p = Play::new();
        p.run(10, 1, "/Applications/Owl.app/Contents/MacOS/Owl", false);
        p.s.own = vec!["owl:window_closed"];
        p.look();
        p.run(11, 10, "/bin/ps", true);
        p.step(1.0, &[(11, 5.0)]);
        p.end(11);
        p.at(10).child_cpu_ns += 60 * MS;
        p.step(1.0, &[(10, 1.0)]);
        assert_eq!(p.eng.keys().len(), 1);
        let a = p.app("Owl.app");
        assert_eq!(a.total.cpu_total_ns, 70 * MS);
        assert!(a.states.get("owl:window_closed").is_some());
    }

    #[test]
    fn the_run_of_owl_ends_when_it_quits_and_others_go_on() {
        let f = crate::tests::fx::Fx::new();
        let mut p = Play::new();
        p.run(10, 1, "/Applications/Owl.app/Contents/MacOS/Owl", false);
        p.run(100, 1, PAINT, false);
        p.look();
        for _ in 0..20 {
            p.step(1.0, &[(10, 5.0), (100, 10.0)]);
        }
        p.eng.finish();
        p.eng.save(&f.env, Save::All);
        let (_, d) = store::resume_day(&f.env, "2027-01-15");
        let of = |end: &str| d.apps.values().find(|a| a.key.ends_with(end)).unwrap();
        assert!(of("Owl.app").run.is_none());
        assert_eq!(of("Owl.app").runs(), 1);
        assert!(of("Paint.app").run.as_ref().unwrap().ongoing);
        let (runs, _) = store::load_detail(&f.env, None, |_| true);
        assert_eq!(runs.len(), 1);
        assert!(!runs[0].ongoing && runs[0].app_key.ends_with("Owl.app"));
        assert_eq!(runs[0].ended_at, T0 + 20);
    }

    #[test]
    fn the_guard_is_listed_on_its_own() {
        let mut p = Play::new();
        p.run(10, 1, "/Applications/Owl.app/Contents/MacOS/Owl", false);
        p.look();
        p.run(
            11,
            10,
            "/Applications/Owl.app/Contents/Helpers/owl-guard",
            true,
        );
        p.step(1.0, &[(10, 7.0), (11, 5.0)]);
        assert_eq!(p.app("Owl.app").total.cpu_total_ns, 70 * MS);
        assert_eq!(p.app("owl-guard").total.cpu_total_ns, 50 * MS);
    }

    #[test]
    fn a_long_day_stays_small() {
        let mut p = Play::new();
        p.run(100, 1, PAINT, false);
        p.look();
        for i in 0..6000 {
            p.at(100).footprint = 100_000_000 + i * 1000;
            p.step(10.0, &[(100, 0.1)]);
        }
        let a = p.app("Paint.app");
        assert!(a.mem_trend.len() <= TREND_LEN);
        // Nothing but the start is worth a step in the graph.
        assert!(p.eng.graph().iter().filter(|g| g.0 != MAC_KEY).count() < 5);
    }
}
