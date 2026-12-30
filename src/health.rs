//! How is this Mac, what is running, and what could suit its user better?
//!
//! Three parts, all about this moment:
//! - The state of the Mac. It is normal, or it says plainly what is wrong and what helps.
//! - What is running: how much it uses, and whether anybody uses it. What the user works with,
//!   and what may be working for the user, is only described.
//! - Settings of macOS that save energy, with what each one costs. They are the user's to change,
//!   so Owl shows them and opens the right page.
//!
//! Left out on purpose:
//! - "Free up RAM": macOS fills memory with files it may need again. Memory in use is not a
//!   problem, memory pressure is.
//! - Clearing caches while there is enough space: apps make them again, and are slower meanwhile.
//! - Trouble that is over: there is nothing to do about it.
//! - A score: a number says nothing about what to do.
use crate::disk::Volume;
use crate::env::Env;
use crate::fsutil::{self, Ctl, count, human, human_mem};
use crate::monitor::{self, Group, Sampler};
use crate::ops::{Failure, Report};
use crate::reports::{self, Event, Habit};
use crate::startup::{self, Entry};
use crate::sys::apps::{self, Open};
use crate::sys::battery::{self, Battery};
use crate::sys::host::{self, Heat, Memory, Pressure};
use crate::sys::{proc, usage};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Enough to see that nothing is busy.
const LOOK: Duration = Duration::from_secs(3);
/// When something is, it is watched on for this long, so that opening a window or loading a page
/// does not look like a busy app.
const WATCH: Duration = Duration::from_secs(7);
/// How far back crashes are counted.
pub const DAYS: i64 = 7;
/// A crash longer ago than this is over.
const RECENT: i64 = 2 * 86_400;

/// Percent of one core. A program that keeps a core busy all by itself.
const BUSY: f64 = 90.0;
/// An app behind the others that uses this much of a core, or of the graphics, is at work.
const WORKING: f64 = 60.0;
const DRAWS: f64 = 30.0;
/// Percent of the whole processor. Above it, the app in front has to wait.
const CROWDED: f64 = 80.0;
/// Bytes per second between memory and disk that are felt as stutter.
const SWAPPING: u64 = 5_000_000;
/// Below this macOS and apps start to fail, whatever the size of the disk.
const DISK_LOW: u64 = 10_000_000_000;
/// An app worth naming when memory is short.
const LARGE_APP: u64 = 500 << 20;
/// An app that was in front this many seconds ago is still in use.
const LATELY: i64 = 600;
/// Bytes per second over the network, and to and from the disk. An app that moves this much is
/// loading or saving something, however little it computes.
const LOADS: u64 = 100_000;
const SAVES: u64 = 1_000_000;
/// More rows than these are easier to read in Processes.
const ROWS: usize = 14;

/// Room for swap, updates and the fast part of the SSD: a tenth of the disk, but at least 25 GB and
/// at most 50 GB. Apple names no figure; this is Owl's own, and the window says so.
pub fn enough_space(total: u64) -> u64 {
    (total / 10).clamp(25_000_000_000, 50_000_000_000)
}

/// What a program is to the user at this moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum Role {
    /// In front, or a moment ago.
    Used,
    Sound,
    /// It asked macOS to keep the Mac awake, as games, players and long tasks do.
    Awake,
    /// Behind other apps, and hard at work.
    Busy,
    /// Open, and nobody used it for these seconds, or never while Owl recorded.
    Idle(Option<i64>),
    /// Open, and nothing was recorded that says when it was used last.
    Open,
    /// The app is closed, but a part of it still runs.
    Closed,
    /// Made to run without a window.
    #[default]
    Quiet,
}

/// One program during the measurement.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Program {
    pub group: Group,
    /// Percent of the graphics processor. Unknown when macOS does not say.
    pub gpu: Option<f64>,
    pub role: Role,
    pub hidden: bool,
    /// Comes with macOS and is not an app the user opens.
    pub system: bool,
    pub translated: bool,
}

/// Everything that is judged. Kept apart from the judging, so that can be tested.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Facts {
    /// When it was measured.
    pub at: i64,
    /// The measurement still goes on; what is missing here is not known yet.
    #[serde(skip)]
    pub partial: bool,
    /// Percent of the whole processor.
    pub cpu: Option<f64>,
    pub memory: Option<Memory>,
    /// Bytes per second between memory and disk.
    pub swapping: u64,
    pub heat: Heat,
    pub uptime: u64,
    pub disk: Option<Volume>,
    pub battery: Option<Battery>,
    /// macOS says that the battery needs service.
    pub worn: Option<bool>,
    pub programs: Vec<Program>,
    pub startup: Vec<Entry>,
    pub events: Vec<Event>,
    pub settings: Vec<Setting>,
    /// What could not be looked at.
    pub unchecked: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Level {
    /// Slows the Mac down now, or soon will.
    Act,
    /// Not as it should be, but nothing suffers from it at once.
    Look,
}

/// Where the user goes on by hand.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Go {
    /// A page of Owl.
    Page(&'static str, &'static str),
    /// A pane of System Settings.
    Settings(&'static str, &'static str),
}

/// Something that is not normal.
#[derive(Clone, Debug, Serialize)]
pub struct Finding {
    pub key: &'static str,
    pub level: Level,
    pub symbol: &'static str,
    pub title: String,
    /// What was measured.
    pub proof: String,
    pub advice: String,
    /// Startup items Owl can remove, all of which can be put back.
    pub remove: Vec<Entry>,
    pub go: Option<Go>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum State {
    Normal,
    Trouble,
    Unknown,
}

/// One part of the Mac in a word, with its reading.
#[derive(Clone, Debug, Serialize)]
pub struct Tile {
    pub title: &'static str,
    pub symbol: &'static str,
    pub state: State,
    pub word: &'static str,
    pub reading: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Verdict {
    #[serde(skip)]
    pub partial: bool,
    pub tiles: Vec<Tile>,
    pub findings: Vec<Finding>,
    pub unchecked: Vec<String>,
}

impl Verdict {
    pub fn title(&self) -> String {
        match &*self.findings {
            [] if self.partial => "No trouble found so far".into(),
            [] if self.tiles.iter().any(|t| t.state == State::Unknown) => {
                "Nothing wrong was found, but not everything could be checked".into()
            }
            [] => "Everything is normal".into(),
            [one] => one.title.clone(),
            all => format!("{} not as they should be", count(all.len(), "thing")),
        }
    }
}

/// A program as the page shows it.
#[derive(Clone, Debug, Serialize)]
pub struct Row {
    pub name: String,
    pub app: Option<PathBuf>,
    /// What it is doing, in a few words.
    pub note: String,
    pub cpu: f64,
    pub gpu: Option<f64>,
    /// Its windows can be hidden without stopping it.
    pub hide: bool,
    pub hidden: bool,
    /// Nothing speaks against quitting it.
    pub quit: bool,
    #[serde(skip)]
    pub group: Group,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Section {
    Battery,
    Display,
}

/// A setting of macOS, how it is set now, and what it brings and costs.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Setting {
    pub key: &'static str,
    pub section: Section,
    pub title: &'static str,
    pub about: &'static str,
    /// Empty when it cannot be read. Two when it differs on battery and on the power adapter.
    pub now: Vec<String>,
    pub url: &'static str,
}

// ---- measuring ----

/// Watches the Mac for three seconds, or for ten when something is busy, and reads its settings.
/// Changes nothing.
/// Returns nothing when it was stopped.
pub fn gather(env: &Env, ctl: &Ctl) -> Option<Facts> {
    gather_with(env, ctl, &|_| {})
}

/// The same for someone who waits: `early` gets what is known so far, first without the programs
/// and, when something is busy, once more with them.
pub fn gather_with(env: &Env, ctl: &Ctl, early: &dyn Fn(Facts)) -> Option<Facts> {
    let mut f = Facts {
        at: fsutil::now(),
        ..Default::default()
    };
    ctl.say("Watching what the Mac is doing");
    let mut s = Sampler::new(env);
    let want = monitor::PROCS | monitor::APPS_NET;
    let (mut swapped, mut drawn) = (None, None);
    if env.live {
        // Asking makes macOS start telling; the answer is read again at the end.
        f.heat = host::heat();
        let n = s.sample(want);
        f.memory = n.memory_ok.then_some(n.memory);
        f.uptime = n.uptime;
        swapped = host::swapped();
        drawn = usage::gpu_usage();
    }
    let began = Instant::now();

    // Reading files and settings is done meanwhile, not afterwards.
    let (entries, errors) = startup::list_checked(env);
    f.startup = entries;
    f.unchecked = errors;
    let (events, closed) = reports::recent(env, DAYS);
    f.events = events;
    f.unchecked.extend(
        closed
            .iter()
            .map(|p| format!("could not read {}", env.pretty(p))),
    );
    if ctl.stopped() {
        return None;
    }
    f.disk = crate::disk::volumes(env)
        .into_iter()
        .find(|v| !env.live || v.path == std::path::Path::new("/"));
    if !env.live {
        return Some(f);
    }
    f.battery = battery::read().map(|b| battery::Battery {
        health: battery::health(),
        ..b
    });
    f.worn = f.battery.as_ref().and_then(|_| battery::worn());
    f.settings = read_settings(env);
    f.heat = f.heat.max(host::heat());
    let so_far = |f: &Facts| {
        early(Facts {
            partial: true,
            ..f.clone()
        });
    };
    so_far(&f);
    let wait = |from: Instant, time: Duration| {
        while from.elapsed() < time {
            if ctl.stopped() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        true
    };
    if !wait(began, LOOK) {
        return None;
    }
    let me = std::process::id() as i32;
    let n = s.sample(want);
    let drew = shares(&drawn, began);
    let busy = at_work(&n, drew.as_ref(), me);
    seen(env, &mut f, n, drew.as_ref());
    if busy {
        ctl.say("Something is busy. Watching it a little longer");
        so_far(&f);
        let again = Instant::now();
        drawn = usage::gpu_usage();
        if !wait(again, WATCH) {
            return None;
        }
        let n = s.sample(want);
        seen(env, &mut f, n, shares(&drawn, again).as_ref());
    }
    let secs = began.elapsed().as_secs_f64();
    if let (Some(a), Some(b)) = (swapped, host::swapped()) {
        f.swapping = (b.saturating_sub(a) as f64 / secs) as u64;
    }
    Some(f)
}

/// Writes down what was measured, and what each program is to the user.
fn seen(env: &Env, f: &mut Facts, n: monitor::Snap, drawn: Option<&HashMap<i32, f64>>) {
    let me = std::process::id() as i32;
    f.cpu = n.cpu_ok.then_some(n.cpu);
    f.memory = n.memory_ok.then_some(n.memory);
    f.uptime = n.uptime;
    f.heat = f.heat.max(host::heat());
    let now = Now {
        at: fsutil::now(),
        open: apps::open(),
        front: usage::front_pid(),
        sound: usage::audio_output_pids().unwrap_or_default(),
        // Owl does so only because the user asked for it.
        awake: usage::assertion_pids()
            .unwrap_or_default()
            .into_iter()
            .filter(|p| *p != me)
            .collect(),
        fronts: fronts(env),
        // What starts by itself is meant to run.
        starts: f
            .startup
            .iter()
            .filter(|e| e.enabled)
            .filter_map(|e| e.owner.clone())
            .collect(),
    };
    f.programs = n
        .groups
        .into_iter()
        .filter(|g| !g.procs.iter().any(|p| p.pid == me))
        .map(|g| {
            let gpu = drawn.map(|d| {
                g.procs
                    .iter()
                    .filter_map(|p| d.get(&p.pid))
                    .sum::<f64>()
                    .min(100.0)
            });
            Program {
                role: now.role(&g, gpu),
                hidden: now.main(&g).is_some_and(|o| o.hidden),
                gpu,
                system: is_system(&g) && !called(&g),
                translated: g.app.is_some() && g.procs.iter().any(|p| proc::translated(p.pid)),
                group: g,
            }
        })
        .collect();
}

/// Percent of the graphics chip that each process took since these readings.
fn shares(before: &Option<usage::GpuMap>, at: Instant) -> Option<HashMap<i32, f64>> {
    let (a, b) = (before.as_ref()?, usage::gpu_usage()?);
    let secs = at.elapsed().as_secs_f64();
    let mut v: HashMap<i32, f64> = HashMap::new();
    for (k, ns) in b {
        let spent = ns.saturating_sub(a.get(&k).copied().unwrap_or(ns));
        *v.entry(k.0).or_default() += spent as f64 / secs / 1e7;
    }
    Some(v)
}

/// Is anything so busy that it may have to be named? Owl itself does not count.
fn at_work(s: &monitor::Snap, drawn: Option<&HashMap<i32, f64>>, me: i32) -> bool {
    s.cpu >= WORKING
        || (s.groups.iter())
            .filter(|g| !g.procs.iter().any(|p| p.pid == me))
            .any(|g| {
                let draws = |d: &HashMap<i32, f64>| -> f64 {
                    g.procs.iter().filter_map(|p| d.get(&p.pid)).sum()
                };
                g.cpu >= WORKING || drawn.is_some_and(|d| draws(d) >= DRAWS)
            })
}

/// When each app was last in front, as far as it was recorded.
fn fronts(env: &Env) -> HashMap<PathBuf, i64> {
    use crate::usage::{latest, store};
    let first = store::first_day(fsutil::now(), DAYS as u32);
    let mut v: HashMap<PathBuf, i64> = store::merge_days(store::load_days(env, Some(&first)))
        .1
        .into_iter()
        .filter(|a| a.last_front > 0)
        .filter_map(|a| Some((a.app_path?.into(), a.last_front)))
        .collect();
    // The files are written once a minute. The app used just before Owl is not in them yet.
    for (app, at) in latest::all() {
        let t = v.entry(app).or_default();
        *t = (*t).max(at);
    }
    v
}

/// Tools that came with macOS or Xcode but run because the user, an app or a script called them.
/// What macOS starts for itself lies elsewhere or runs as root.
fn called(g: &Group) -> bool {
    let p = g
        .app
        .as_deref()
        .or_else(|| g.procs.first().and_then(|p| p.path.as_deref()));
    p.is_some_and(|p| {
        ["/usr/bin", "/bin", "/Library/Developer"]
            .iter()
            .any(|d| p.starts_with(d))
    }) && g.procs.iter().all(|p| p.uid != 0)
}

/// Does it compute or draw so much that it may have to be named?
fn hard(g: &Group, gpu: Option<f64>) -> bool {
    g.cpu >= WORKING || gpu.is_some_and(|g| g >= DRAWS)
}

/// Is it loading or saving something?
fn moves(g: &Group) -> bool {
    g.net.down + g.net.up >= LOADS || g.disk >= SAVES
}

/// What macOS says about the open apps at the end of the measurement.
#[derive(Default)]
struct Now {
    at: i64,
    open: Vec<Open>,
    front: Option<i32>,
    sound: HashSet<i32>,
    awake: HashSet<i32>,
    fronts: HashMap<PathBuf, i64>,
    starts: HashSet<PathBuf>,
}

impl Now {
    /// The process of a group that is the app itself, not one of its helpers.
    fn main(&self, g: &Group) -> Option<Open> {
        self.open
            .iter()
            .filter(|o| g.procs.iter().any(|p| p.pid == o.pid))
            .max_by_key(|o| o.regular)
            .copied()
    }

    /// Does Owl know which apps were in front lately? Without that, nothing can be called unused.
    fn recorded(&self) -> bool {
        (self.fronts.values()).any(|t| (self.at - t).abs() < LATELY)
    }

    fn role(&self, g: &Group, gpu: Option<f64>) -> Role {
        let works = hard(g, gpu) || moves(g);
        let any = |v: &HashSet<i32>| g.procs.iter().any(|p| v.contains(&p.pid));
        let Some(app) = &g.app else {
            return Role::Quiet;
        };
        let Some(o) = self.main(g).filter(|o| o.regular) else {
            let own = |d: &str| app.starts_with(d);
            let closed = !works
                && self.main(g).is_none()
                && (own("/Applications") || own("/Users"))
                && !self.starts.contains(app)
                && self.fronts.contains_key(app);
            return if closed { Role::Closed } else { Role::Quiet };
        };
        let ago = self.fronts.get(app).map(|t| (self.at - t).max(0));
        if self.front == Some(o.pid) || ago.is_some_and(|a| a < LATELY) {
            Role::Used
        } else if any(&self.sound) {
            Role::Sound
        } else if any(&self.awake) {
            Role::Awake
        } else if works {
            Role::Busy
        } else if ago.is_some() || self.recorded() {
            Role::Idle(ago)
        } else {
            Role::Open
        }
    }
}

const BATTERY: &str = "x-apple.systempreferences:com.apple.Battery-Settings.extension";
const LOCK: &str = "x-apple.systempreferences:com.apple.Lock-Screen-Settings.extension";
const DISPLAYS: &str = "x-apple.systempreferences:com.apple.Displays-Settings.extension";

/// The settings that save energy, as they are now.
pub fn read_settings(env: &Env) -> Vec<Setting> {
    if !env.live {
        return vec![];
    }
    let saver = ["-currentHost", "read", "com.apple.screensaver", "idleTime"];
    settings(
        &crate::run::tool("/usr/bin/pmset", &["-g", "custom"]).out,
        &crate::run::tool("/usr/bin/defaults", &saver).out,
        battery::read().is_some(),
    )
}

/// The settings that save energy, from what `pmset -g custom` says and the seconds until the
/// screen saver starts.
fn settings(power: &str, saver: &str, laptop: bool) -> Vec<Setting> {
    let read = |part: &str, key: &str| -> Option<u32> {
        power
            .split_once(part)?
            .1
            .lines()
            .skip(1)
            .take_while(|l| l.starts_with(' '))
            .find_map(|l| {
                let mut w = l.split_whitespace();
                (w.next() == Some(key)).then(|| w.next()?.parse().ok())?
            })
    };
    let both = |key: &str, word: &dyn Fn(u32) -> String| -> Vec<String> {
        let on = |part| read(part, key).map(word);
        match (on("Battery Power:"), on("AC Power:")) {
            (Some(a), Some(b)) if a != b => {
                vec![format!("On battery: {a}"), format!("Plugged in: {b}")]
            }
            (a, b) => a.or(b).into_iter().collect(),
        }
    };
    let switch = |n: u32| if n == 0 { "Off" } else { "On" }.to_owned();
    let after = |n: u32| match n {
        0 => "Never".to_owned(),
        n if n % 60 == 0 => format!("After {}", count(n as usize / 60, "hour")),
        n => format!("After {}", count(n as usize, "minute")),
    };
    let saver: Vec<String> = match saver.trim().parse::<u32>() {
        Ok(0) => vec!["Off".into()],
        Ok(n) => vec![after(n.div_ceil(60))],
        Err(_) => vec![],
    };
    let battery = |key, title, about, now| Setting {
        key,
        section: Section::Battery,
        title,
        about,
        now,
        url: BATTERY,
    };
    let display = |key, title, about, now, url| Setting {
        key,
        section: Section::Display,
        title,
        about,
        now,
        url,
    };
    let mut v = vec![battery(
        "lowpower",
        "Low Power Mode",
        if laptop {
            "The battery lasts longer and the Mac stays cooler. Heavy work takes longer."
        } else {
            "The Mac uses less energy and stays cooler. Heavy work takes longer."
        },
        both("lowpowermode", &switch),
    )];
    if laptop {
        v.push(battery(
            "limit",
            "Charge Limit",
            "Suits a Mac that is plugged in most of the day. The battery ages more slowly, but runs out sooner once you unplug.",
            vec![],
        ));
        v.push(battery(
            "charging",
            "Optimized Battery Charging",
            "macOS learns when you usually charge, so the battery spends less time at 100%.",
            vec![],
        ));
    }
    v.push(battery(
        "wake",
        "Wake for network access",
        "Useful when other devices use files or a printer on this Mac.",
        both("womp", &switch),
    ));
    v.push(display(
        "display",
        "Turn the display off when not in use",
        "Saves energy while you are away. Leave it as it is if the display has to stay on.",
        both("displaysleep", &after),
        LOCK,
    ));
    v.push(display(
        "saver",
        "Screen saver",
        "Covers what is on the display while you are away. To save energy, turning the display off helps more.",
        saver,
        LOCK,
    ));
    v.push(display(
        "brightness",
        "Brightness",
        "A brighter display uses more energy. Choose the lowest level that is still comfortable for your eyes.",
        vec![],
        DISPLAYS,
    ));
    if laptop {
        v.push(display(
            "dim",
            "Slightly dim the display on battery",
            "The display gets a little darker when you unplug the Mac.",
            both("lessbright", &switch),
            BATTERY,
        ));
    }
    v
}

/// Apps in /System/Applications are opened and quit like any other. Safari lives elsewhere, since
/// macOS updates it on its own.
pub fn is_system(g: &Group) -> bool {
    let p = g
        .app
        .as_deref()
        .or_else(|| g.procs.first().and_then(|p| p.path.as_deref()));
    p.is_none_or(|p| {
        reports::is_apple(p)
            && !p.starts_with("/System/Applications")
            && !p.starts_with("/System/Cryptexes/App/System/Applications")
    })
}

// ---- at a glance ----

/// How the Mac is doing at this moment, for the menu bar. Says less than `judge`, which watches
/// for ten seconds and reads reports; what it calls trouble has to be trouble there too.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Glance {
    pub trouble: bool,
    /// Nothing at all to say.
    pub calm: bool,
    pub title: String,
    pub text: String,
    /// The page that helps, when no other button of the panel leads there.
    pub page: Option<&'static str>,
    /// The app behind it, when quitting it would help.
    pub app: Option<String>,
}

/// Seconds the whole processor has to be busy. Opening an app is no news.
const LASTING: i64 = 60;

pub fn glance(s: &monitor::Snap, cpu: &[(i64, f32)], heat: Heat) -> Glance {
    let trouble = |title: &str, text: String, page| Glance {
        trouble: true,
        calm: false,
        title: title.into(),
        text,
        page,
        app: None,
    };
    let apps = || {
        s.groups
            .iter()
            .filter(|g| g.app.is_some() && !is_system(g))
            .filter(|g| !g.procs.iter().any(|p| p.pid == std::process::id() as i32))
    };
    if s.memory_ok && matches!(s.memory.pressure, Pressure::Critical | Pressure::Warning) {
        let most = apps()
            .filter(|g| g.mem >= LARGE_APP)
            .max_by_key(|g| g.mem)
            .map(|g| (g.name.clone(), g.mem));
        let mut v = trouble(
            if s.memory.pressure == Pressure::Critical {
                "Memory is short"
            } else {
                "Memory is getting short"
            },
            most.as_ref().map_or_else(
                || "Quit apps you do not need now.".into(),
                |(n, m)| format!("{n} uses the most: {}.", human_mem(*m)),
            ),
            None,
        );
        v.app = most.map(|m| m.0);
        return v;
    }
    if let Some(d) = s.disk().filter(|d| d.total > 0 && d.available < DISK_LOW) {
        return trouble(
            "The disk is almost full",
            format!(
                "Only {} left. macOS and apps need room to work.",
                human(d.available)
            ),
            None,
        );
    }
    if matches!(heat, Heat::Serious | Heat::Critical) {
        return trouble(
            "This Mac is hot",
            "It runs slower to cool down. Give it air, and quit what works hard.".into(),
            Some("processes"),
        );
    }
    let recent: Vec<f64> = cpu
        .iter()
        .filter(|c| s.at - c.0 <= LASTING && !c.1.is_nan())
        .map(|c| f64::from(c.1))
        .collect();
    let whole = cpu.iter().any(|c| s.at - c.0 >= LASTING && !c.1.is_nan());
    if whole
        && recent.len() > 5
        && recent.iter().sum::<f64>() / recent.len() as f64 >= CROWDED
        && s.cpu >= CROWDED
    {
        let most = apps()
            .filter(|g| g.cpu >= BUSY)
            .max_by(|a, b| a.cpu.total_cmp(&b.cpu))
            .map(|g| g.name.clone());
        let mut v = trouble(
            "The processor stays busy",
            most.as_ref().map_or_else(
                || "Fine while something works for you.".into(),
                |n| format!("{n} uses the most. Fine while it works for you."),
            ),
            Some("processes"),
        );
        v.app = most;
        return v;
    }
    // Said only of what was really read.
    let known = s.memory_ok && s.cpu_ok && s.disk().is_some();
    let calm = "Memory, processor and storage have room to spare.";
    let mut v = Glance {
        title: if known {
            "Your Mac is doing well"
        } else {
            "No trouble found so far"
        }
        .into(),
        text: if !known {
            "Some readings are missing."
        } else if s
            .disk()
            .is_some_and(|d| d.available < enough_space(d.total))
        {
            "Storage gets tight, but there is no hurry."
        } else if s.cpu >= CROWDED {
            "The processor has a lot to do right now."
        } else {
            calm
        }
        .into(),
        ..Default::default()
    };
    v.calm = v.text == calm;
    v
}

// ---- judging ----

pub fn judge(f: &Facts) -> Verdict {
    let mut v = Verdict {
        partial: f.partial,
        unchecked: f.unchecked.clone(),
        ..Default::default()
    };
    processor(f, &mut v);
    memory(f, &mut v);
    heat(f, &mut v);
    storage(f, &mut v);
    power(f, &mut v);
    crashes(f, &mut v);
    broken(f, &mut v);
    // Stable: within a level the order above is the order of what is felt most.
    v.findings.sort_by_key(|f| f.level);
    v
}

/// An app the user can quit and open again.
fn can_quit(p: &Program) -> bool {
    p.group.app.is_some() && !p.system
}

fn most(f: &Facts, by: impl Fn(&Program) -> f64) -> Option<&Program> {
    f.programs
        .iter()
        .filter(|p| can_quit(p))
        .max_by(|a, b| by(a).total_cmp(&by(b)))
}

fn tile(title: &'static str, symbol: &'static str, bad: Option<&'static str>, r: String) -> Tile {
    Tile {
        title,
        symbol,
        state: if bad.is_some() {
            State::Trouble
        } else {
            State::Normal
        },
        word: bad.unwrap_or("Normal"),
        reading: r,
    }
}

fn unknown(title: &'static str, symbol: &'static str) -> Tile {
    Tile {
        title,
        symbol,
        state: State::Unknown,
        word: "Not checked",
        reading: String::new(),
    }
}

/// What works the hardest, and what draws the most, macOS included.
fn hardest(f: &Facts) -> Vec<String> {
    let most = |by: &dyn Fn(&Program) -> f64, least: f64| {
        f.programs
            .iter()
            // The kernel takes time on purpose to let a hot chip rest.
            .filter(|p| p.group.name != "kernel_task")
            .map(|p| (&p.group.name, by(p)))
            .filter(|p| p.1 >= least)
            .max_by(|a, b| a.1.total_cmp(&b.1))
    };
    let mut v = Vec::new();
    if let Some((n, c)) = most(&|p| p.group.cpu, WORKING) {
        v.push(format!("{n} works the hardest: {c:.0}% of one core"));
    }
    if let Some((n, g)) = most(&|p| p.gpu.unwrap_or(0.0), DRAWS) {
        v.push(format!("{n} uses the graphics the most: {g:.0}%"));
    }
    v
}

/// The same limit as in the menu bar, so that both say the same.
fn processor(f: &Facts, v: &mut Verdict) {
    const LOOK: (&str, &str) = ("Processor", "cpu");
    let reading = f.cpu.map(|c| format!("{c:.0}% in use"));
    if f.partial || f.cpu.is_none() {
        let t = unknown(LOOK.0, LOOK.1);
        v.tiles.push(Tile {
            word: if f.partial { "Checking…" } else { t.word },
            reading: reading.unwrap_or_default(),
            ..t
        });
        return;
    }
    let reading = reading.unwrap_or_default();
    let busy = f.cpu.is_some_and(|c| c >= CROWDED);
    v.tiles.push(tile(
        LOOK.0,
        LOOK.1,
        busy.then_some("Busy"),
        reading.clone(),
    ));
    if busy {
        let mut proof = vec![reading];
        proof.extend(hardest(f));
        v.findings.push(Finding {
            key: "processor",
            level: Level::Look,
            symbol: LOOK.1,
            title: "The processor has a lot to do right now".into(),
            proof: proof.join("  ·  "),
            advice: "Fine while it works for you, but other apps have to wait. What is running stands below.".into(),
            remove: vec![],
            go: None,
        });
    }
}

fn memory(f: &Facts, v: &mut Verdict) {
    const LOOK: (&str, &str) = ("Memory", "memorychip");
    let Some(m) = f
        .memory
        .as_ref()
        .filter(|m| m.pressure != Pressure::Unknown)
    else {
        v.tiles.push(unknown(LOOK.0, LOOK.1));
        return;
    };
    // macOS counts swapping into the pressure. Without pressure it only fetches back what an app
    // that was not used for long needs again.
    let tight = m.pressure == Pressure::Warning;
    let short = m.pressure == Pressure::Critical || tight && f.swapping >= SWAPPING;
    let bad = if short {
        Some("Short")
    } else {
        tight.then_some("Getting short")
    };
    v.tiles.push(tile(
        LOOK.0,
        LOOK.1,
        bad,
        format!("{} of {} in use", human_mem(m.used), human_mem(m.total)),
    ));
    if bad.is_none() {
        return;
    }
    let mut proof = vec![format!("{} moved to the disk", human_mem(m.swap_used))];
    if let Some(p) = most(f, |p| p.group.mem as f64).filter(|p| p.group.mem >= LARGE_APP) {
        proof.push(format!(
            "{} uses the most: {}",
            p.group.name,
            human_mem(p.group.mem)
        ));
    }
    v.findings.push(Finding {
        key: "memory",
        level: if short { Level::Act } else { Level::Look },
        symbol: LOOK.1,
        title: if short {
            "Memory is short, so apps wait for the disk".into()
        } else {
            "Memory is getting short".into()
        },
        proof: proof.join("  ·  "),
        advice: if f.uptime > 7 * 86_400 && m.swap_used > m.total / 4 {
            "Closing tabs, or apps you do not need right now, gives memory back. This Mac has also been on for more than a week; a restart empties what has piled up.".into()
        } else {
            "Closing tabs, or apps you do not need right now, gives memory back. What is open stands below.".into()
        },
        remove: vec![],
        go: None,
    });
}

fn heat(f: &Facts, v: &mut Verdict) {
    const LOOK: (&str, &str) = ("Heat", "thermometer.medium");
    if f.heat == Heat::Unknown {
        v.tiles.push(unknown(LOOK.0, LOOK.1));
        return;
    }
    let hot = f.heat >= Heat::Serious;
    v.tiles.push(tile(
        LOOK.0,
        LOOK.1,
        hot.then_some("Too hot"),
        if hot {
            "Slowed down by heat"
        } else {
            "Not slowed down by heat"
        }
        .into(),
    ));
    if !hot {
        return;
    }
    let mut proof = vec![
        if f.heat == Heat::Critical {
            "macOS reports the highest heat level"
        } else {
            "macOS reports a high heat level"
        }
        .to_owned(),
    ];
    proof.extend(hardest(f));
    v.findings.push(Finding {
        key: "heat",
        level: Level::Act,
        symbol: "thermometer.high",
        title: "This Mac is hot, so macOS slows it down".into(),
        proof: proof.join("  ·  "),
        advice: "Put it on a hard surface, keep the vents free and out of the sun. It runs at full speed again once it has cooled down.".into(),
        remove: vec![],
        go: None,
    });
}

fn storage(f: &Facts, v: &mut Verdict) {
    const LOOK: (&str, &str) = ("Disk", "internaldrive");
    let Some(d) = &f.disk else {
        v.tiles.push(unknown(LOOK.0, LOOK.1));
        return;
    };
    let want = enough_space(d.total);
    let low = d.available < DISK_LOW;
    let bad = if low {
        Some("Almost full")
    } else {
        (d.available < want).then_some("Filling up")
    };
    v.tiles.push(tile(
        LOOK.0,
        LOOK.1,
        bad,
        format!("{} available", human(d.available)),
    ));
    let proof = format!(
        "{} available of {}  ·  {} free now",
        human(d.available),
        human(d.total),
        human(d.free)
    );
    if bad.is_some() {
        v.findings.push(Finding {
            key: "storage",
            level: if low { Level::Act } else { Level::Look },
            symbol: LOOK.1,
            title: if low {
                "The startup disk is almost full".into()
            } else {
                "The startup disk is filling up".into()
            },
            proof,
            advice: format!(
                "macOS needs room for memory it moves to the disk and for updates, and the SSD writes slower when full. Keep at least {} available.",
                human(want)
            ),
            remove: vec![],
            go: Some(Go::Page("Clean Up", "clean")),
        });
    } else if d.free < DISK_LOW {
        // macOS promises this space but frees it only when asked, which can take long.
        v.findings.push(Finding {
            key: "purgeable",
            level: Level::Look,
            symbol: LOOK.1,
            title: "Most of the available space is not free yet".into(),
            proof,
            advice: "macOS still has to delete snapshots and caches to make this room, and that can take a while or fail. If a copy or an update says the disk is full, delete the local snapshots.".into(),
            remove: vec![],
            go: Some(Go::Page("Show Maintenance", "maintenance")),
        });
    }
}

fn power(f: &Facts, v: &mut Verdict) {
    const LOOK: (&str, &str) = ("Battery", "battery.100percent");
    // A Mac without a battery has nothing to say here.
    let Some(b) = &f.battery else { return };
    let reading = b
        .health
        .map(|h| format!("{h}% of its capacity when new"))
        .unwrap_or_default();
    let Some(worn) = f.worn else {
        v.tiles.push(Tile {
            reading,
            ..unknown(LOOK.0, LOOK.1)
        });
        return;
    };
    v.tiles.push(tile(
        LOOK.0,
        LOOK.1,
        worn.then_some("Needs service"),
        reading.clone(),
    ));
    if worn {
        v.findings.push(Finding {
            key: "battery",
            level: Level::Look,
            symbol: "battery.25percent",
            title: "macOS says the battery needs service".into(),
            proof: reading,
            advice: "You can go on using the Mac, but it runs for a shorter time on battery. Apple or an authorized service provider can check it.".into(),
            remove: vec![],
            go: Some(Go::Settings("Open Settings", BATTERY)),
        });
    }
}

/// Startup items whose program is gone. macOS goes on trying to start them.
fn broken(f: &Facts, v: &mut Verdict) {
    let own = crate::env::own_app();
    let broken: Vec<&Entry> = f
        .startup
        .iter()
        .filter(|e| {
            !e.label.starts_with("com.apple.")
                && (own.is_none() || e.owner != own)
                && e.enabled
                && e.broken.is_some()
        })
        .collect();
    if broken.is_empty() {
        return;
    }
    let mut names: Vec<String> = broken.iter().map(|e| e.name.clone()).collect();
    names.sort();
    names.dedup();
    // An app that opens at login may only be on a disk that is not connected.
    let remove: Vec<Entry> = broken
        .iter()
        .filter(|e| e.kind != startup::Kind::LoginItem)
        .map(|e| (*e).clone())
        .collect();
    v.findings.push(Finding {
        key: "broken",
        level: Level::Look,
        symbol: "bolt.slash",
        title: format!("{} without a program", count(broken.len(), "startup item")),
        proof: names.join(", "),
        advice: if remove.is_empty() {
            "The app was deleted, or is on a disk that is not connected. If you no longer need it, remove the item under Startup."
        } else if remove.len() < broken.len() {
            "macOS still tries to start them, although their app is gone. If you remove them, you can undo it in History. Apps that open at login stay, as they may be on a disk that is not connected."
        } else {
            "macOS still tries to start them, although their app is gone. If you remove them, you can undo it in History."
        }
        .into(),
        remove,
        go: Some(Go::Page("Show Startup", "startup")),
    });
}

fn crashes(f: &Facts, v: &mut Verdict) {
    use reports::Kind;
    let all = reports::habits(&f.events);
    let days = count(DAYS as usize, "day");
    let times = |n: usize| match n {
        1 => format!("macOS recorded it once in the last {days}"),
        n => format!("macOS recorded it {n} times in the last {days}"),
    };
    let now = |h: &&Habit| f.at - h.last < RECENT;
    if let Some(h) = all.iter().filter(now).find(|h| h.kind == Kind::Panic) {
        v.findings.push(Finding {
            key: "panic",
            level: Level::Act,
            symbol: "exclamationmark.octagon",
            title: "macOS crashed and restarted".into(),
            proof: format!("{}  ·  Last on {}", times(h.times), fsutil::date(h.last)),
            advice: "Mostly a driver, an accessory or damaged files. Check the startup disk, update macOS, and leave out accessories you added lately to see if it stops.".into(),
            remove: vec![],
            go: Some(Go::Page("Show Maintenance", "maintenance")),
        });
    }
    // Once can happen to any app. What comes back is a fault, and an update may bring the cure.
    let often = |h: &&Habit| {
        h.installed
            && !h.apple
            && match h.kind {
                Kind::Crash => h.times >= 3,
                Kind::Hang => h.times >= 2,
                _ => false,
            }
    };
    for h in all.iter().filter(now).filter(often).take(3) {
        let crash = h.kind == Kind::Crash;
        v.findings.push(Finding {
            key: if crash { "crashes" } else { "hangs" },
            level: Level::Look,
            symbol: if crash {
                "exclamationmark.triangle"
            } else {
                "hourglass"
            },
            title: if crash {
                format!("{} keeps crashing", h.name)
            } else {
                format!("{} keeps freezing", h.name)
            },
            proof: format!("{}  ·  Last on {}", times(h.times), fsutil::date(h.last)),
            advice: "An update of the app may already fix it.".into(),
            remove: vec![],
            go: Some(Go::Page("Check for Updates", "updates")),
        });
    }
}

// ---- what is running ----

/// What is running apart from macOS itself, in the order it matters to the user, and how many
/// more there are.
pub fn running(f: &Facts) -> (Vec<Row>, usize) {
    let mut v: Vec<(u8, Row)> = Vec::new();
    for p in &f.programs {
        let g = &p.group;
        let hard = hard(g, p.gpu);
        // Python and the like are apps only by the look of their files.
        let app = g
            .app
            .as_ref()
            .filter(|a| !a.starts_with("/Library/Developer"));
        let (rank, note) = match (p.role, app) {
            _ if p.system => continue,
            // Tools come and go by the dozen; only one that works is worth a row.
            (_, None) if !hard => continue,
            (_, None) => (1, "A tool or a service at work".to_owned()),
            (Role::Used, _) => (0, "You are using it".to_owned()),
            (Role::Sound, _) => (1, "Playing sound".to_owned()),
            (Role::Awake, _) => (
                1,
                "Keeps the Mac awake, so it may be working for you".into(),
            ),
            (Role::Busy, _) if hard => {
                (1, "Hard at work behind other windows, maybe for you".into())
            }
            (Role::Busy, _) => (1, "Loading or saving something, maybe for you".into()),
            (Role::Idle(ago), _) => (
                2,
                match ago {
                    Some(s) => format!("Open, last used {} ago", ago_words(s)),
                    None => "Open behind other windows".to_owned(),
                },
            ),
            (Role::Open, _) => (2, "Open behind other windows".to_owned()),
            (Role::Closed, _) => (3, "The app is closed, but a part of it still runs".into()),
            // Never further down, where the list may end before it.
            (Role::Quiet, _) if hard => (1, "Hard at work without a window".to_owned()),
            // What macOS brings along runs for macOS.
            (Role::Quiet, Some(a)) if a.starts_with("/System") => continue,
            (Role::Quiet, _) => (4, "Works without a window".to_owned()),
        };
        let mut note = vec![note, format!("{} of memory", human_mem(g.mem))];
        if p.translated {
            note.push("Made for Intel Macs, so macOS has to translate it".into());
        }
        let open = matches!(
            p.role,
            Role::Sound | Role::Awake | Role::Busy | Role::Idle(_) | Role::Open
        );
        v.push((
            rank,
            Row {
                name: g.name.clone(),
                app: g.app.clone(),
                note: note.join("  ·  "),
                cpu: g.cpu,
                gpu: p.gpu.filter(|g| *g >= 1.0),
                hide: open && g.app.is_some(),
                hidden: p.hidden,
                quit: g.app.is_some() && matches!(p.role, Role::Idle(_) | Role::Closed),
                group: g.clone(),
            },
        ));
    }
    v.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(b.1.cpu.round().total_cmp(&a.1.cpu.round()))
            .then(b.1.group.mem.cmp(&a.1.group.mem))
    });
    let mut v: Vec<Row> = v.into_iter().map(|r| r.1).collect();
    let more = v.len().saturating_sub(ROWS);
    v.truncate(ROWS);
    let own = || {
        (f.programs.iter())
            .filter(|p| p.system && p.group.name != "kernel_task")
            .map(|p| &p.group)
    };
    let all: f64 = own().map(|g| g.cpu).sum();
    if let Some(top) = own()
        .max_by(|a, b| a.cpu.total_cmp(&b.cpu))
        .filter(|_| all >= BUSY)
    {
        let why = if top.name == "WindowServer" {
            "It draws what all apps show"
        } else {
            "Normal after an update or with many new files. If it goes on for hours, a restart can help"
        };
        v.push(Row {
            name: "macOS".into(),
            app: None,
            note: format!("{} uses the most: {:.0}%  ·  {why}", top.name, top.cpu),
            cpu: all,
            gpu: None,
            hide: false,
            hidden: false,
            quit: false,
            group: Group::default(),
        });
    }
    (v, more)
}

/// What is running, in one line.
pub fn summary(rows: &[Row], more: usize) -> String {
    let apps = rows.iter().filter(|r| r.app.is_some()).count() + more;
    let mut v = vec![format!("{} running", count(apps, "app"))];
    v.push(
        match rows
            .iter()
            .max_by(|a, b| a.cpu.total_cmp(&b.cpu))
            .filter(|r| r.cpu >= WORKING)
        {
            Some(r) => format!("{} works the hardest: {:.0}% of one core", r.name, r.cpu),
            None => "None works hard".into(),
        },
    );
    let idle = rows.iter().filter(|r| r.quit).count();
    if idle > 0 {
        v.push(format!("{} not in use", count(idle, "app")));
    }
    v.join("  ·  ")
}

fn ago_words(s: i64) -> String {
    let s = s.max(60) as usize;
    if s < 3600 {
        count(s / 60, "minute")
    } else if s < 86_400 {
        count(s / 3600, "hour")
    } else {
        count(s / 86_400, "day")
    }
}

/// How many programs of other developers start by themselves.
pub fn starting(f: &Facts) -> usize {
    let own = crate::env::own_app();
    f.startup
        .iter()
        .filter(|e| !e.label.starts_with("com.apple.") && (own.is_none() || e.owner != own))
        .filter(|e| e.enabled && e.broken.is_none())
        .count()
}

// ---- doing something about it ----

#[derive(Clone, Debug, Default, Serialize)]
pub struct Outcome {
    pub done: usize,
    pub failed: Vec<Failure>,
    /// Entries in the history that can be undone.
    pub ids: Vec<u64>,
}

/// Removes startup items whose program is gone.
pub fn apply(env: &Env, items: &[Entry], ctl: &Ctl) -> Outcome {
    let mut o = Outcome::default();
    for e in items {
        if ctl.stopped() {
            break;
        }
        ctl.say(format!("Removing {}", e.name));
        let r: Report = startup::remove(env, e, crate::journal::Mode::Recoverable);
        if r.cancelled && r.failed.is_empty() {
            o.failed.push(Failure {
                what: e.name.clone(),
                why: "it was cancelled".into(),
            });
        } else if r.failed.is_empty() {
            o.done += 1;
        }
        o.failed.extend(r.failed.into_iter().map(|x| Failure {
            what: e.name.clone(),
            why: x.why,
        }));
        o.ids.extend(r.ids);
    }
    o
}

/// Made-up Macs for tests and previews: one in good order, one with every kind of trouble.
#[cfg(any(test, debug_assertions))]
pub mod sample {
    use super::*;
    use crate::reports::Kind;

    pub fn program(name: &str, role: Role, cpu: f64, gpu: f64, mem: u64) -> Program {
        Program {
            group: Group {
                name: name.into(),
                app: Some(format!("/Applications/{name}.app").into()),
                cpu,
                mem,
                ..Default::default()
            },
            gpu: Some(gpu),
            role,
            ..Default::default()
        }
    }

    pub fn entry(name: &str, kind: startup::Kind) -> Entry {
        Entry {
            kind,
            name: name.into(),
            label: format!("org.{name}"),
            plist: Some(format!("/Library/LaunchAgents/org.{name}.plist").into()),
            program: Some(format!("/opt/{name}").into()),
            owner: None,
            system: false,
            loaded: true,
            running: true,
            enabled: true,
            broken: None,
            state_note: None,
        }
    }

    pub fn event(kind: Kind, name: &str, at: i64) -> Event {
        Event {
            kind,
            name: name.into(),
            apple: false,
            app: true,
            installed: true,
            at,
            writes_mb: None,
        }
    }

    const POWER: &str = "Battery Power:\n lowpowermode 1\n displaysleep 5\n womp 0\n lessbright 1\nAC Power:\n lowpowermode 0\n displaysleep 0\n womp 1\n";

    pub fn well() -> Facts {
        const MB: u64 = 1 << 20;
        Facts {
            at: fsutil::now(),
            cpu: Some(46.0),
            memory: Some(Memory {
                total: 16 << 30,
                used: 11 << 30,
                swap_used: 1 << 30,
                pressure: Pressure::Normal,
                ..Default::default()
            }),
            heat: Heat::Nominal,
            uptime: 3600,
            disk: Some(Volume {
                name: "Macintosh HD".into(),
                path: "/".into(),
                total: 500_000_000_000,
                free: 190_000_000_000,
                available: 212_000_000_000,
                removable: false,
                quiet: false,
                snapshots: vec![],
            }),
            battery: Some(Battery {
                percent: 80,
                charging: false,
                plugged: false,
                cycles: Some(120),
                health: Some(94),
                minutes_left: None,
                minutes_to_full: None,
                watts: None,
                celsius: None,
                adapter_watts: None,
                adapter_now: None,
            }),
            worn: Some(false),
            programs: vec![
                program("Pixel Forge", Role::Used, 214.0, 46.0, 2900 * MB),
                program("Tidal Radio", Role::Sound, 3.0, 0.0, 310 * MB),
                program("Render Barn", Role::Busy, 388.0, 0.0, 1800 * MB),
                program(
                    "Paper Trail",
                    Role::Idle(Some(3 * 3600)),
                    9.0,
                    0.0,
                    814 * MB,
                ),
                program(
                    "Chatterbox",
                    Role::Idle(Some(2 * 86_400)),
                    0.4,
                    0.0,
                    620 * MB,
                ),
                program("Old Atlas", Role::Closed, 0.0, 0.0, 96 * MB),
                program("Menu Weather", Role::Quiet, 0.1, 0.0, 44 * MB),
            ],
            startup: vec![entry("Menu Weather", startup::Kind::Agent)],
            settings: settings(POWER, "1200\n", true),
            ..Default::default()
        }
    }

    pub fn ill() -> Facts {
        let mut f = well();
        f.swapping = 20_000_000;
        f.cpu = Some(97.0);
        f.uptime = 9 * 86_400;
        f.heat = Heat::Critical;
        f.worn = Some(true);
        if let Some(m) = &mut f.memory {
            m.pressure = Pressure::Critical;
            m.swap_used = 8 << 30;
            m.used = 15 << 30;
        }
        if let Some(b) = &mut f.battery {
            b.health = Some(71);
        }
        if let Some(d) = &mut f.disk {
            (d.free, d.available) = (2_000_000_000, 5_000_000_000);
        }
        f.startup.push(Entry {
            broken: Some("gone".into()),
            ..entry("Lost Helper", startup::Kind::Agent)
        });
        f.events = vec![event(Kind::Panic, "", f.at - 60)];
        for n in 0..3 {
            f.events
                .push(event(Kind::Crash, "Paper Trail", f.at - 100 - n));
            f.events
                .push(event(Kind::Hang, "Chatterbox", f.at - 200 - n));
        }
        f.programs.push(Program {
            system: true,
            ..program("mds_stores", Role::Quiet, 150.0, 0.0, 1 << 30)
        });
        f.programs.push(Program {
            translated: true,
            ..program("Old Scanner", Role::Awake, 1.0, 0.0, 1 << 27)
        });
        let mut tool = program("encode", Role::Quiet, 99.0, 0.0, 1 << 27);
        tool.group.app = None;
        f.programs.push(tool);
        f.unchecked = vec!["could not read /Library/Logs/DiagnosticReports".into()];
        f
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::sample::{entry, event, ill, program, well};
    use super::*;
    use crate::reports::Kind as K;
    use crate::startup::Kind;
    use crate::tests::fx::Fx;

    fn keys(f: &Facts) -> Vec<&'static str> {
        judge(f).findings.iter().map(|f| f.key).collect()
    }

    fn row(f: &Facts, name: &str) -> Row {
        running(f)
            .0
            .into_iter()
            .find(|r| r.name == name)
            .unwrap_or_else(|| panic!("{name} is not listed"))
    }

    #[test]
    fn a_healthy_mac_is_left_alone() {
        // Memory that is nearly all in use and some swap are normal.
        let mut f = well();
        f.memory.as_mut().unwrap().used = 15 << 30;
        let v = judge(&f);
        assert!(v.findings.is_empty(), "{:?}", v.findings);
        assert_eq!(v.title(), "Everything is normal");
        let t: Vec<_> = v.tiles.iter().map(|t| (t.title, t.word)).collect();
        assert_eq!(
            t,
            [
                ("Processor", "Normal"),
                ("Memory", "Normal"),
                ("Heat", "Normal"),
                ("Disk", "Normal"),
                ("Battery", "Normal")
            ]
        );
    }

    #[test]
    fn what_was_not_read_is_not_called_normal() {
        let mut f = well();
        (f.memory, f.disk, f.worn, f.heat) = (None, None, None, Heat::Unknown);
        f.cpu = None;
        let v = judge(&f);
        assert!(v.tiles.iter().all(|t| t.state == State::Unknown));
        assert!(v.title().contains("not everything could be checked"));
        f.battery = None;
        assert_eq!(judge(&f).tiles.len(), 4, "a Mac without a battery");
    }

    #[test]
    fn trouble_is_called_by_its_name() {
        let mut f = well();
        f.disk.as_mut().unwrap().available = 8_000_000_000;
        let v = judge(&f);
        assert_eq!(v.title(), "The startup disk is almost full");
        assert_eq!(v.tiles[3].word, "Almost full");
        let v = judge(&ill());
        assert_eq!(v.findings[0].key, "memory", "what is felt most");
        assert!(v.findings[0].proof.contains("Pixel Forge uses the most"));
        assert!(v.findings.is_sorted_by_key(|f| f.level));
        assert!(v.tiles.iter().all(|t| t.state == State::Trouble));
        let mut k = keys(&ill());
        k.sort_unstable();
        assert_eq!(
            k,
            [
                "battery",
                "broken",
                "crashes",
                "hangs",
                "heat",
                "memory",
                "panic",
                "processor",
                "storage"
            ]
        );
    }

    #[test]
    fn hard_work_is_no_trouble() {
        let mut f = well();
        for p in &mut f.programs {
            p.group.cpu = 700.0;
        }
        assert!(keys(&f).is_empty());
    }

    #[test]
    fn what_the_user_works_with_is_not_offered_to_be_quit() {
        let mut f = well();
        f.programs.extend([
            program("Castle Game", Role::Awake, 120.0, 40.0, 1 << 30),
            Program {
                system: true,
                ..program("Finder", Role::Idle(None), 1.0, 0.0, 1 << 28)
            },
        ]);
        for (name, hide, quit) in [
            ("Castle Game", true, false),
            ("Pixel Forge", false, false),
            ("Tidal Radio", true, false),
            ("Render Barn", true, false),
            ("Paper Trail", true, true),
            ("Old Atlas", false, true),
            ("Menu Weather", false, false),
        ] {
            let r = row(&f, name);
            assert_eq!((r.hide, r.quit), (hide, quit), "{name}");
        }
        assert!(!running(&f).0.iter().any(|r| r.name == "Finder"));
    }

    #[test]
    fn rows_come_in_the_order_they_matter() {
        let names: Vec<String> = running(&well()).0.into_iter().map(|r| r.name).collect();
        assert_eq!(
            names,
            [
                "Pixel Forge",
                "Render Barn",
                "Tidal Radio",
                "Paper Trail",
                "Chatterbox",
                "Old Atlas",
                "Menu Weather"
            ]
        );
        let mut f = well();
        for n in 0..30 {
            f.programs
                .push(program(&format!("Tray{n}"), Role::Quiet, 0.0, 0.0, 1 << 20));
        }
        let (v, more) = running(&f);
        assert_eq!((v.len(), more), (ROWS, 37 - ROWS));
    }

    #[test]
    fn one_line_says_what_is_running() {
        let (mut v, _) = running(&well());
        assert_eq!(
            summary(&v, 2),
            "9 apps running  ·  Render Barn works the hardest: 388% of one core  ·  3 apps not in use"
        );
        v.retain(|r| r.cpu < 1.0 && !r.quit);
        assert_eq!(summary(&v, 0), "1 app running  ·  None works hard");
    }

    #[test]
    fn tells_a_used_app_from_a_forgotten_one() {
        let app = PathBuf::from("/Applications/Foo.app");
        let g = Group {
            name: "Foo".into(),
            app: Some(app.clone()),
            procs: [7, 8]
                .map(|pid| monitor::Proc {
                    pid,
                    ..Default::default()
                })
                .into(),
            ..Default::default()
        };
        let mut n = Now {
            at: 100_000,
            open: vec![
                Open {
                    pid: 8,
                    ..Default::default()
                },
                Open {
                    pid: 7,
                    regular: true,
                    hidden: true,
                },
            ],
            ..Default::default()
        };
        assert_eq!(n.main(&g).map(|o| o.pid), Some(7), "not its helper");
        assert_eq!(n.role(&g, None), Role::Open, "nothing was recorded");
        let other = PathBuf::from("/Applications/Bar.app");
        n.fronts.insert(other, 99_990);
        assert_eq!(n.role(&g, None), Role::Idle(None), "only others were used");
        n.fronts.insert(app.clone(), 100_000 - 7200);
        assert_eq!(n.role(&g, None), Role::Idle(Some(7200)));
        assert_eq!(n.role(&g, Some(50.0)), Role::Busy);
        let mut loads = g.clone();
        loads.net.down = 3_000_000;
        assert_eq!(n.role(&loads, None), Role::Busy, "a download");
        loads.net.down = 500;
        assert_eq!(n.role(&loads, None), Role::Idle(Some(7200)));
        n.awake.insert(7);
        assert_eq!(n.role(&g, None), Role::Awake);
        n.sound.insert(8);
        assert_eq!(n.role(&g, None), Role::Sound, "a helper plays it");
        n.front = Some(7);
        assert_eq!(n.role(&g, None), Role::Used);
        n.front = None;
        n.fronts.insert(app.clone(), 99_900);
        assert_eq!(n.role(&g, None), Role::Used, "a moment ago");
        // The app is gone, a helper stayed.
        n.open.clear();
        loads.disk = 9_000_000;
        assert_eq!(n.role(&loads, None), Role::Quiet, "it still saves");
        assert_eq!(n.role(&g, None), Role::Closed);
        n.starts.insert(app.clone());
        assert_eq!(n.role(&g, None), Role::Quiet, "it is meant to run");
        n.starts.clear();
        n.fronts.clear();
        assert_eq!(n.role(&g, None), Role::Quiet, "nobody opened it");
    }

    #[test]
    fn settings_say_how_they_are_set() {
        let p = "Battery Power:\n Sleep On Power Button 1\n lowpowermode         1\n displaysleep         2\n womp                 0\n lessbright           1\nAC Power:\n lowpowermode         0\n displaysleep         120\n womp                 0\n";
        let now = |v: &[Setting], k: &str| v.iter().find(|s| s.key == k).unwrap().now.clone();
        let v = settings(p, "300\n", true);
        assert_eq!(now(&v, "lowpower"), ["On battery: On", "Plugged in: Off"]);
        assert_eq!(
            now(&v, "display"),
            ["On battery: After 2 minutes", "Plugged in: After 2 hours"]
        );
        assert_eq!(now(&v, "wake"), ["Off"], "the same for both is said once");
        assert_eq!(now(&v, "dim"), ["On"]);
        assert_eq!(now(&v, "saver"), ["After 5 minutes"]);
        assert!(now(&v, "limit").is_empty(), "nothing is guessed");
        let v = settings("AC Power:\n displaysleep 0\n", "", false);
        assert_eq!(now(&v, "display"), ["Never"]);
        assert!(now(&v, "saver").is_empty() && !v.iter().any(|s| s.key == "limit"));
    }

    #[test]
    fn space_that_is_enough_depends_on_the_disk() {
        assert_eq!(enough_space(256_000_000_000), 25_600_000_000);
        assert_eq!(enough_space(128_000_000_000), 25_000_000_000);
        assert_eq!(enough_space(4_000_000_000_000), 50_000_000_000);
    }

    #[test]
    fn trouble_that_is_over_is_not_brought_up_again() {
        let mut f = well();
        let crash = |ago: i64| event(K::Crash, "Paper Trail", f.at - ago);
        let (two, old) = (
            vec![crash(1), crash(2)],
            vec![crash(3 * 86_400), crash(4 * 86_400), crash(5 * 86_400)],
        );
        f.events = two.clone();
        assert!(keys(&f).is_empty(), "twice is no habit");
        f.events = old.clone();
        assert!(keys(&f).is_empty(), "it stopped");
        f.events = [two, old].concat();
        assert_eq!(keys(&f), ["crashes"]);
        // Nothing can be done about what is gone, and heavy use alone is no fault.
        f.events.iter_mut().for_each(|e| e.installed = false);
        f.events
            .extend((0..9).map(|_| event(K::DiskWrites, "tool", f.at)));
        f.events.push(event(K::Memory, "", f.at));
        assert!(keys(&f).is_empty());
    }

    #[test]
    fn removes_a_broken_item_and_can_put_it_back() {
        let f = Fx::new();
        let p = f.job(
            f.env.h("Library/LaunchAgents/org.gone.plist"),
            "org.gone",
            std::path::Path::new("/usr/local/bin/gone"),
        );
        let ctl = Ctl::default();
        let find = || judge(&gather(&f.env, &ctl).unwrap()).findings;
        let v = find();
        let b = v.iter().find(|f| f.key == "broken").unwrap();
        let o = apply(&f.env, &b.remove, &ctl);
        assert!(o.failed.is_empty() && o.done == 1 && !p.exists(), "{o:?}");
        assert!(find().is_empty());
        crate::ops::undo(&f.env, o.ids[0], &ctl);
        assert!(p.exists());
    }

    #[test]
    fn an_app_on_a_disk_that_is_away_is_not_removed() {
        let mut f = well();
        f.startup = vec![Entry {
            broken: Some("gone".into()),
            ..entry("Stick", Kind::LoginItem)
        }];
        let v = judge(&f).findings.remove(0);
        assert!(v.remove.is_empty() && !v.advice.contains("undo"));
        let lost = |kind| Entry {
            broken: Some("gone".into()),
            ..entry("Lost", kind)
        };
        f.startup.push(lost(Kind::Agent));
        let v = judge(&f).findings.remove(0);
        assert!(v.remove.len() == 1 && v.advice.contains("Apps that open at login stay"));
    }

    #[test]
    fn what_works_hard_is_listed_however_long_the_list_is() {
        let mut f = well();
        for n in 0..ROWS {
            let open = program(&format!("Open{n}"), Role::Idle(Some(9000)), 0.0, 0.0, 1);
            f.programs.push(open);
        }
        f.programs
            .push(program("Runaway", Role::Quiet, 390.0, 0.0, 1 << 30));
        let (rows, more) = running(&f);
        assert!(more > 0);
        let r = rows.iter().find(|r| r.name == "Runaway").unwrap();
        assert!(r.note.starts_with("Hard at work without a window") && !r.quit);
        assert!(summary(&rows, more).contains("Runaway works the hardest"));
    }

    #[test]
    fn an_app_nobody_knows_about_is_not_called_unused() {
        let mut f = well();
        f.programs = vec![program("Editor", Role::Open, 0.0, 0.0, 1 << 30)];
        let (rows, more) = running(&f);
        assert!(rows[0].hide && !rows[0].quit);
        assert!(!summary(&rows, more).contains("not in use"));
    }

    #[test]
    fn a_tool_someone_called_is_not_the_work_of_macos() {
        let g = |path: &str, uid| Group {
            procs: vec![monitor::Proc {
                path: Some(path.into()),
                uid,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(called(&g("/usr/bin/yes", 501)));
        assert!(called(&g(
            "/Library/Developer/CommandLineTools/usr/bin/clang",
            501
        )));
        assert!(!called(&g("/usr/bin/top", 0)));
        assert!(!called(&g("/usr/sbin/cfprefsd", 501)));
        assert!(!called(&g("/usr/libexec/trustd", 501)));
        // Python looks like an app. It is listed like any other tool: only while it works.
        let mut f = well();
        let mut p = program("Python", Role::Quiet, 0.0, 0.0, 1 << 20);
        p.group.app = Some("/Library/Developer/CommandLineTools/Python.app".into());
        f.programs = vec![p];
        assert!(running(&f).0.is_empty());
        f.programs[0].group.cpu = 99.0;
        assert!(row(&f, "Python").note.starts_with("A tool or a service"));
    }

    #[test]
    fn work_of_macos_is_called_by_its_name() {
        let mut f = well();
        let part = |name: &str, cpu| Program {
            system: true,
            ..program(name, Role::Quiet, cpu, 0.0, 1 << 20)
        };
        f.programs = vec![part("mds_stores", 97.0), part("kernel_task", 300.0)];
        f.heat = Heat::Serious;
        let r = row(&f, "macOS");
        assert!(r.note.starts_with("mds_stores uses the most: 97%") && r.cpu < 98.0);
        assert!(!r.note.contains("by itself"));
        let v = judge(&f).findings.remove(0);
        assert!(v.proof.contains("mds_stores works the hardest"), "{v:?}");
        f.programs[0].group.name = "WindowServer".into();
        assert!(row(&f, "macOS").note.contains("what all apps show"));
    }

    #[test]
    fn the_page_and_the_menu_bar_agree_about_the_processor() {
        let (mut s, cpu) = calm();
        let long: Vec<_> = cpu.iter().map(|c| (c.0, 95.0)).collect();
        let mut f = well();
        for busy in [CROWDED - 1.0, CROWDED] {
            s.cpu = busy;
            f.cpu = Some(busy);
            let told = glance(&s, &long, Heat::Nominal).trouble;
            assert_eq!(keys(&f).contains(&"processor"), told, "{busy}");
        }
        assert!(judge(&f).findings[0].proof.contains("Render Barn"));
    }

    #[test]
    fn nothing_is_promised_before_the_measurement_is_over() {
        let mut f = well();
        (f.partial, f.cpu) = (true, None);
        f.programs.clear();
        let v = judge(&f);
        assert_eq!(v.title(), "No trouble found so far");
        assert_eq!(v.tiles[0].word, "Checking…");
        f.cpu = Some(99.0);
        assert!(judge(&f).findings.is_empty(), "a moment says little");
        // Trouble that is certain does not have to wait.
        f.disk.as_mut().unwrap().available = 1_000_000;
        assert_eq!(judge(&f).title(), "The startup disk is almost full");
    }

    #[test]
    fn safari_is_an_app() {
        let at = |p: &str| {
            is_system(&Group {
                app: Some(p.into()),
                ..Default::default()
            })
        };
        assert!(!at("/System/Cryptexes/App/System/Applications/Safari.app"));
        assert!(!at("/System/Applications/Mail.app"));
        assert!(at("/System/Library/CoreServices/Finder.app"));
    }

    #[test]
    fn reading_back_an_app_is_not_a_shortage() {
        let mut f = well();
        // An app that was not used for hours comes back from the disk: 100 MB at once.
        f.swapping = 10_000_000;
        assert!(keys(&f).is_empty(), "macOS reports no pressure");
    }

    fn calm() -> (monitor::Snap, Vec<(i64, f32)>) {
        let s = monitor::Snap {
            at: 1000,
            cpu: 10.0,
            cpu_ok: true,
            memory_ok: true,
            memory: Memory {
                pressure: Pressure::Normal,
                ..Default::default()
            },
            volumes: vec![Volume {
                path: "/".into(),
                total: 500_000_000_000,
                available: 100_000_000_000,
                ..Default::default()
            }],
            ..Default::default()
        };
        (s, (0..100).map(|n| (1000 - n * 3, 10.0)).collect())
    }

    #[test]
    fn a_glance_names_trouble_only_when_there_is_some() {
        let (s, cpu) = calm();
        let g = glance(&s, &cpu, Heat::Nominal);
        assert_eq!((g.trouble, &*g.title), (false, "Your Mac is doing well"));
        // Nothing is claimed about what was not read.
        let mut x = s.clone();
        x.volumes.clear();
        assert_eq!(
            glance(&x, &cpu, Heat::Nominal).title,
            "No trouble found so far"
        );

        let app = |name: &str, path: &str, cpu, mem| Group {
            name: name.into(),
            app: Some(path.into()),
            cpu,
            mem,
            ..Default::default()
        };
        let groups = vec![
            app(
                "Finder",
                "/System/Library/CoreServices/Finder.app",
                300.0,
                9 << 30,
            ),
            app("Foo", "/Applications/Foo.app", 200.0, 3 << 30),
        ];
        let mut m = s.clone();
        m.groups = groups.clone();
        m.memory.pressure = Pressure::Warning;
        let g = glance(&m, &cpu, Heat::Nominal);
        assert_eq!(
            (g.trouble, g.app.as_deref()),
            (true, Some("Foo")),
            "not a part of macOS"
        );
        m.memory.pressure = Pressure::Critical;
        assert_eq!(glance(&m, &cpu, Heat::Nominal).title, "Memory is short");

        let mut d = s.clone();
        d.volumes[0].available = 5_000_000_000;
        let g = glance(&d, &cpu, Heat::Nominal);
        assert!(g.trouble && g.page.is_none(), "Clean is there already");
        let g = glance(&s, &cpu, Heat::Serious);
        assert_eq!((g.trouble, g.page), (true, Some("processes")));
        assert!(!glance(&s, &cpu, Heat::Fair).trouble);

        // A moment of work is no news, a minute of it is.
        let mut b = s.clone();
        b.cpu = 99.0;
        b.groups = groups;
        let g = glance(&b, &cpu, Heat::Nominal);
        assert!(!g.trouble && !g.text.contains("spare"));
        let mut d = s.clone();
        d.volumes[0].available = 20_000_000_000;
        let g = glance(&d, &cpu, Heat::Nominal);
        assert!(!g.trouble && !g.text.contains("spare"));
        let busy: Vec<_> = cpu.iter().map(|c| (c.0, 95.0)).collect();
        let g = glance(&b, &busy, Heat::Nominal);
        assert_eq!((g.trouble, g.app.as_deref()), (true, Some("Foo")));
        assert!(
            !glance(&b, &busy[..6], Heat::Nominal).trouble,
            "Owl just opened"
        );
        assert!(!glance(&s, &busy, Heat::Nominal).trouble, "it is over");
    }

    /// The window shows all of this, so all of it needs a translation.
    #[test]
    fn everything_about_the_mac_speaks_vietnamese() {
        use crate::i18n::{Lang, set, tr};
        let mut all: Vec<String> = Vec::new();
        let mut bad = ill();
        bad.programs
            .push(program("Bare", Role::Idle(None), 0.0, 0.0, 1 << 20));
        let mut tight = well();
        tight.memory.as_mut().unwrap().pressure = Pressure::Warning;
        tight.heat = Heat::Serious;
        tight.disk.as_mut().unwrap().available = 30_000_000_000;
        let mut later = well();
        later.disk.as_mut().unwrap().free = 2_000_000_000;
        let mut blind = well();
        (blind.memory, blind.settings) =
            (None, settings("AC Power:\n displaysleep 5\n", "0", false));
        let mut soon = well();
        (soon.partial, soon.cpu) = (true, None);
        let mut other = well();
        for (name, cpu, role) in [
            ("WindowServer", 95.0, Role::Quiet),
            ("Hidden Miner", 95.0, Role::Quiet),
            ("Fetcher", 1.0, Role::Busy),
        ] {
            other.programs.push(Program {
                system: name == "WindowServer",
                ..program(name, role, cpu, 0.0, 1 << 20)
            });
        }
        let lost = |kind| Entry {
            broken: Some("gone".into()),
            ..entry("Lost", kind)
        };
        other.startup = vec![lost(Kind::LoginItem)];
        tight.startup = vec![lost(Kind::LoginItem), lost(Kind::Agent)];
        for f in [&bad, &tight, &later, &blind, &soon, &other, &well()] {
            let v = judge(f);
            all.push(v.title());
            for t in &v.tiles {
                all.extend([t.title.into(), t.word.into(), t.reading.clone()]);
            }
            for x in &v.findings {
                all.extend([x.title.clone(), x.advice.clone()]);
                // Names stand alone.
                all.extend((x.key != "broken").then(|| x.proof.clone()));
                if let Some(Go::Page(n, _) | Go::Settings(n, _)) = &x.go {
                    all.push((*n).into());
                }
            }
            let (rows, more) = running(f);
            all.push(summary(&rows, more));
            all.extend(rows.into_iter().map(|r| r.note));
            for s in &f.settings {
                all.extend([s.title.into(), s.about.into()]);
                all.extend(s.now.clone());
            }
            all.extend(v.unchecked.iter().map(|u| fsutil::sentence(u)));
        }
        set(Lang::Vi);
        // Every part on its own: one that stayed English would hide between the others.
        let mut gone: Vec<&str> = all
            .iter()
            .flat_map(|s| s.split("  ·  "))
            .filter(|s| !s.is_empty() && tr(s) == **s)
            .collect();
        let sample = tr(&row(&well(), "Paper Trail").note);
        set(Lang::En);
        gone.dedup();
        assert!(gone.is_empty(), "no translation for:\n{}", gone.join("\n"));
        assert_eq!(
            sample,
            "Đang mở, dùng lần cuối 3 giờ trước  ·  814 MB bộ nhớ"
        );
    }
}
