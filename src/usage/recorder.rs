//! Reads the Mac in a thread of its own and hands the readings to the engine.
use super::engine::{Engine, Program, RawProc, Save, Snapshot};
use super::state::{InputState, MacSnapshot, MarkEntry, PowerSource, classify_input};
use super::store;
use crate::env::Env;
use crate::fsutil;
use crate::sys::{battery, hid, proc, usage as sys};
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Between two looks at the processes: usually, while nothing happens, and while the display is
/// off.
const USUAL: Duration = Duration::from_millis(1500);
const QUIET: Duration = Duration::from_secs(2);
const DARK: Duration = Duration::from_secs(10);
/// The user counts as away, and the Mac as quiet, after this long without either doing anything.
const CALM: Duration = Duration::from_secs(30);
/// Changes are saved this often, and all of it now and then.
const SAVE: Duration = Duration::from_secs(60);
const SAVE_ALL: Duration = Duration::from_secs(900);

/// Says when it is time again for something that costs more than the rest.
struct Every(Option<Instant>);

impl Every {
    fn due(&mut self, every: Duration) -> bool {
        // A little early is better than a whole round late.
        let due = self
            .0
            .is_none_or(|t| t.elapsed() + Duration::from_millis(100) >= every);
        if due {
            self.0 = Some(Instant::now());
        }
        due
    }
}

/// The readings of this Mac.
struct Live {
    env: Env,
    me: u32,
    cores: usize,
    hot_c: f64,
    ticks: Vec<(u64, u64)>,
    hid: sys::HidCounters,
    gpu: Option<sys::GpuMap>,
    gpu_pct: Option<f64>,
    battery_wh: Option<f64>,
    sensors: Option<hid::Sensors>,
    mac: Rc<MacSnapshot>,
    marks: Rc<Vec<MarkEntry>>,
    marks_stamp: Option<(u64, u64)>,
    front: Every,
    windows: Every,
    sound: Every,
    graphics: Every,
    others: Every,
    temperature: Every,
    power: Every,
}

impl Live {
    fn new(env: &Env, hot_c: f64) -> Self {
        Self {
            env: env.clone(),
            // SAFETY: getuid cannot fail.
            me: unsafe { libc::getuid() },
            cores: crate::sys::host::number("hw.logicalcpu")
                .unwrap_or(1)
                .max(1) as usize,
            hot_c,
            ticks: crate::sys::host::cpu_ticks(),
            hid: sys::hid_counters(),
            gpu: None,
            gpu_pct: None,
            battery_wh: None,
            sensors: hid::Sensors::open().map(hid::Sensors::only_cpu),
            mac: Rc::default(),
            marks: Rc::default(),
            marks_stamp: None,
            front: Every(None),
            windows: Every(None),
            sound: Every(None),
            graphics: Every(None),
            others: Every(None),
            temperature: Every(None),
            power: Every(None),
        }
    }

    fn input(&mut self) -> InputState {
        let now = sys::hid_counters();
        classify_input(std::mem::replace(&mut self.hid, now), now)
    }

    fn mac_cpu_ns(&mut self, awake: bool) -> Option<u64> {
        let now = crate::sys::host::cpu_ticks();
        let old = std::mem::replace(&mut self.ticks, now);
        if !awake || old.len() != self.ticks.len() || old.is_empty() {
            return None;
        }
        // Hundredths of a second, in counters of 32 bits.
        let busy: u64 = old
            .iter()
            .zip(&self.ticks)
            .map(|(o, n)| u64::from((n.0 as u32).wrapping_sub(o.0 as u32)))
            .sum();
        Some(busy * 10_000_000)
    }

    fn snapshot(&mut self, input: InputState, active: bool, switched: bool) -> Snapshot {
        let dark = sys::display_asleep();
        let secs = |s: u64| Duration::from_secs(if dark { s * 10 } else { s });
        let mut mac = Rc::clone(&self.mac);
        let m = Rc::make_mut(&mut mac);
        m.on_console = true;
        m.display_asleep = dark;
        // Owl is told when another app comes to the front; asking now and then is enough.
        if switched || self.front.due(secs(10)) {
            m.front_pid = sys::front_pid();
        }
        if switched || self.windows.due(secs(if active { 3 } else { 6 })) {
            m.visible_pids = sys::visible_pids();
        }
        if self.sound.due(secs(if active { 5 } else { 15 })) {
            m.audio_pids = sys::audio_output_pids().unwrap_or_default();
            // Sound of a helper is sound of its app.
            let apps: Vec<i32> = m.audio_pids.iter().map(|p| proc::responsible(*p)).collect();
            m.audio_pids.extend(apps.into_iter().filter(|p| *p > 0));
            m.awake_pids = sys::assertion_pids().unwrap_or_default();
        }
        let warm = m.temp_c.is_some_and(|t| t >= self.hot_c - 10.0);
        if self.temperature.due(secs(if warm { 10 } else { 30 })) {
            m.temp_c = self.sensors.as_ref().and_then(|s| hid::group(s.read()).cpu);
        }
        if self.power.due(Duration::from_secs(30)) {
            m.power = match battery::read() {
                Some(b) if b.plugged => PowerSource::PluggedIn,
                Some(_) => PowerSource::Battery,
                None => PowerSource::Unknown,
            };
            if self.battery_wh.is_none() {
                self.battery_wh = sys::battery_wh();
            }
        }
        let stamp = store::marks_stamp(&self.env);
        if stamp != self.marks_stamp {
            self.read_marks(stamp);
        }
        self.mac = Rc::clone(&mac);

        let gpu = self
            .graphics
            .due(secs(5))
            .then(|| self.gpu_since())
            .flatten();
        let others = self.others.due(secs(60)).then(proc::ps_times);
        let me = self.me;
        let procs = sys::procs_all()
            .into_iter()
            .map(|r| RawProc {
                pid: r.pid,
                ppid: r.ppid,
                start: (r.start_sec, r.start_usec),
                comm: r.comm,
                usage: (r.uid == me).then(|| sys::rusage_v6(r.pid)).flatten(),
            })
            .collect();
        Snapshot {
            at: sys::clocks(),
            cores: self.cores,
            procs,
            mac_cpu_ns: self.mac_cpu_ns(true),
            mac_gpu_pct: self.gpu_pct,
            battery_wh: self.battery_wh,
            gpu,
            others,
            mac,
            marks: Rc::clone(&self.marks),
            own: super::self_state::snapshot(),
            input,
            at_switch: switched,
        }
    }

    fn read_marks(&mut self, stamp: Option<(u64, u64)>) {
        self.marks_stamp = stamp;
        self.marks = Rc::new(store::read_marks(&self.env));
    }

    /// Graphics time by process since the last call. A client that is new counts from 0.
    fn gpu_since(&mut self) -> Option<HashMap<i32, u64>> {
        let (now, pct) = sys::gpu_snapshot();
        self.gpu_pct = pct;
        let old = std::mem::replace(&mut self.gpu, now)?;
        let mut out = HashMap::new();
        for (client, ns) in self.gpu.as_ref()? {
            let used = ns.saturating_sub(old.get(client).copied().unwrap_or(0));
            *out.entry(client.0).or_insert(0) += used;
        }
        Some(out)
    }
}

pub(super) fn describe(p: &RawProc) -> Program {
    let exe = proc::path(p.pid);
    let has = |what: &str| {
        exe.as_deref()
            .is_some_and(|e| e.to_string_lossy().contains(what))
    };
    let responsible = (has(".xpc/") || has(".appex/"))
        .then(|| proc::responsible(p.pid))
        .filter(|r| *r > 0 && *r != p.pid)
        .and_then(proc::path);
    let compiles = |e: &Path| super::classify::is_compiler_name(&fsutil::name(e), Some(e));
    let cwd = exe
        .as_deref()
        .filter(|e| compiles(e))
        .and_then(|_| proc::cwd(p.pid));
    Program {
        exe,
        responsible,
        cwd,
    }
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    keep_days: AtomicU32,
    /// Another app came to the front.
    switched: Mutex<bool>,
    bell: Condvar,
}

impl Shared {
    /// Waits, and says whether another app came to the front meanwhile.
    fn wait(&self, time: Duration) -> bool {
        let guard = self.switched.lock().unwrap_or_else(|e| e.into_inner());
        let (mut guard, _) = self
            .bell
            .wait_timeout_while(guard, time, |s| !*s && !self.stop.load(Relaxed))
            .unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    }

    fn ring(&self) {
        *self.switched.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.bell.notify_all();
    }
}

/// Records as long as it lives.
pub struct Recorder {
    shared: Arc<Shared>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Recorder {
    pub fn start(env: Env, keep_days: u32, hot_c: f64) -> Self {
        let shared = Arc::new(Shared {
            keep_days: AtomicU32::new(keep_days),
            ..Default::default()
        });
        let sh = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("usage".into())
            .spawn(move || {
                crate::sys::usage::run_in_background();
                // Another copy of Owl may be recording into the same folder.
                let lock = loop {
                    if let Some(l) = store::record_lock(&env) {
                        break l;
                    }
                    sh.wait(DARK);
                    if sh.stop.load(Relaxed) {
                        return;
                    }
                };
                record(&env, &sh, hot_c);
                drop(lock);
            })
            .ok();
        Self { shared, worker }
    }

    pub fn set_retention_days(&self, days: u32) {
        self.shared.keep_days.store(days, Relaxed);
    }

    /// Another app came to the front just now.
    pub fn wake(&self) {
        self.shared.ring();
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.shared.stop.store(true, Relaxed);
        self.shared.ring();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

fn record(env: &Env, sh: &Shared, hot_c: f64) {
    let engine = || {
        let mut e = Engine::new(std::process::id() as i32, crate::env::own_app(), hot_c);
        let day = store::day_key(fsutil::now());
        let (n, d) = store::resume_day(env, &day);
        e.resume(n, d);
        e
    };
    let mut eng = engine();
    let mut live = Live::new(env, hot_c);
    let mut deleted = store::deleted_at(env);
    let (mut saved, mut saved_all) = (Instant::now(), Instant::now());
    let mut looked: Option<Instant> = None;
    let mut acted = Instant::now();
    let mut input: Option<InputState> = None;
    let mut dark = false;
    let (mut session, mut here) = (Every(None), true);
    while !sh.stop.load(Relaxed) {
        let calm = acted.elapsed() >= CALM;
        let pause = match (looked, dark, calm) {
            (None, ..) => Duration::ZERO,
            (_, true, _) => DARK,
            (_, _, true) => QUIET,
            _ => USUAL,
        };
        let switched = sh.wait(pause);
        if sh.stop.load(Relaxed) {
            break;
        }
        let now = live.input();
        input = Some(input.map_or(now, |i| i.and(now)));
        // Several apps can come to the front at once; the time between them is too short to tell.
        if switched && looked.is_some_and(|t| t.elapsed() < Duration::from_millis(50)) {
            sh.wait(Duration::from_millis(50));
        }
        looked = Some(Instant::now());
        objc2::rc::autoreleasepool(|_| {
            if switched || session.due(Duration::from_secs(30)) {
                here = sys::session_state().on_console;
            }
            if !here {
                eng.skip();
                live.mac_cpu_ns(false);
                dark = true;
                return;
            }
            let s = live.snapshot(input.take().unwrap_or_default(), !calm, switched);
            dark = s.mac.display_asleep;
            let still = s.input == InputState::Still;
            let busy = eng.ingest(&s, &mut describe);
            for (app, at) in eng.in_front() {
                super::latest::note(app, at);
            }
            if busy || !still || switched {
                acted = Instant::now();
            }
        });

        let time = fsutil::now();
        let day = store::day_key(time);
        if day != eng.day() {
            eng.save(env, Save::All);
            let (n, d) = store::resume_day(env, &day);
            eng.new_day(n, d);
            saved_all = Instant::now();
        }
        let all = saved_all.elapsed() >= SAVE_ALL;
        let what = if all {
            Some(Save::All)
        } else if saved.elapsed() >= SAVE {
            Some(Save::Changed)
        } else {
            eng.has_news().then_some(Save::Ended)
        };
        if let Some(what) = what {
            let now_deleted = store::deleted_at(env);
            if now_deleted != deleted {
                deleted = now_deleted;
                eng = engine();
                super::latest::forget();
            }
            eng.save(env, what);
            if what == Save::Ended {
                continue;
            }
            saved = Instant::now();
            sys::release_malloc_pressure();
            if all {
                saved_all = saved;
                let _ = store::prune(env, sh.keep_days.load(Relaxed), time);
            }
        }
    }
    super::latest::forget();
    eng.finish();
    if store::deleted_at(env) == deleted {
        eng.save(env, Save::All);
        let _ = store::prune(env, sh.keep_days.load(Relaxed), fsutil::now());
    }
}
