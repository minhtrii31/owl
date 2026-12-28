//! Why is this Mac slow or unstable, and what helps?
//!
//! A finding needs three things: it was measured just now or recorded by macOS, the user can feel
//! it, and there is something to do about it. Everything else is listed as fine, with its reading.
//!
//! Left out on purpose:
//! - "Free up RAM": macOS fills memory with files it may need again. Memory in use is not a
//!   problem, memory pressure is.
//! - Clearing caches while there is enough space: apps make them again, and are slower meanwhile.
//! - CPU use as such: macOS runs background work on the efficiency cores, where it does not
//!   compete with the app in front. Only time on the fast cores counts for the user's own programs,
//!   and only when it goes on for the whole measurement.
//! - Swap as such, for the same reason: macOS's memory pressure already takes it into account.
//! - A score: a number says nothing about what to do.
use crate::disk::Volume;
use crate::env::Env;
use crate::fsutil::{self, Ctl, count, human, human_mem};
use crate::monitor::{self, Group, Sampler};
use crate::ops::{Failure, Report};
use crate::reports::{self, Event, Habit};
use crate::startup::{self, Entry};
use crate::sys::host::{self, Heat, Memory, Pressure};
use crate::sys::proc;
use serde::Serialize;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Long enough that opening a window or loading a page does not look like a busy app.
const WATCH: Duration = Duration::from_secs(10);
/// How far back reports count. Older trouble may be fixed by an update already.
pub const DAYS: i64 = 7;

/// How often the fast cores are read meanwhile.
const SLICE: Duration = Duration::from_secs(2);
/// Percent of one core. A program that keeps a fast core busy all by itself.
const BUSY: f64 = 90.0;
/// It must not drop below this in any slice: loading a page is no trouble, a stuck app never rests.
const STEADY: f64 = 60.0;
/// Percent of all fast cores together. Above it, the app in front has to wait.
const CROWDED: f64 = 80.0;
/// The window server draws everything; above this windows start to stutter.
const DRAWING: f64 = 60.0;
/// Bytes per second between memory and disk that are felt as stutter.
const SWAPPING: u64 = 5_000_000;
/// Below this macOS and apps start to fail, whatever the size of the disk.
const DISK_LOW: u64 = 10_000_000_000;
/// An app worth quitting to get memory back.
const LARGE_APP: u64 = 500 << 20;
/// Background programs together, in memory or in number, that a new Mac would not have.
const BACKGROUND_MEM: u64 = 1 << 30;
const BACKGROUND_COUNT: usize = 8;

/// Room for swap, updates and the fast part of the SSD: a tenth of the disk, but at least 25 GB and
/// at most 50 GB. Apple names no figure; this is Owl's own, and the window says so.
pub fn enough_space(total: u64) -> u64 {
    (total / 10).clamp(25_000_000_000, 50_000_000_000)
}

/// One program during the measurement.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Program {
    pub group: Group,
    /// Percent of one core on the fast cores. Unknown for programs of other users.
    pub fast: Option<f64>,
    /// The same in the quietest part of the measurement.
    pub steady: f64,
    /// Comes with macOS and is not an app the user opens.
    pub system: bool,
    pub translated: bool,
}

/// Everything that is judged. Kept apart from the judging, so that can be tested.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Facts {
    /// When it was measured.
    pub at: i64,
    pub cpu: Option<f64>,
    /// How busy the fast cores were, in percent, and how many there are.
    pub fast: Option<f64>,
    pub fast_cores: usize,
    pub memory: Option<Memory>,
    /// Bytes per second between memory and disk.
    pub swapping: u64,
    pub heat: Heat,
    pub low_power: bool,
    pub uptime: u64,
    pub disk: Option<Volume>,
    pub programs: Vec<Program>,
    pub startup: Vec<Entry>,
    /// Memory of the programs that `startup` runs, by `Entry::key`.
    pub startup_mem: HashMap<String, u64>,
    pub events: Vec<Event>,
    #[serde(default)]
    pub usage_findings: Vec<crate::usage::Finding>,
    /// What could not be looked at.
    pub unchecked: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Level {
    /// Slows the Mac down now, or soon will.
    Act,
    /// Costs something; whether it is worth it is up to the user.
    Look,
    /// Passes by itself.
    Wait,
}

/// Something Owl can do itself.
#[derive(Clone, Debug, Serialize)]
pub enum Fix {
    Quit(Group),
    TurnOff(Entry),
    Remove(Entry),
}

impl Fix {
    pub fn name(&self) -> &str {
        match self {
            Self::Quit(g) => &g.name,
            Self::TurnOff(e) | Self::Remove(e) => &e.name,
        }
    }
    pub fn same(&self, o: &Self) -> bool {
        match (self, o) {
            (Self::Quit(a), Self::Quit(b)) => a.app == b.app && a.name == b.name,
            (Self::TurnOff(a) | Self::Remove(a), Self::TurnOff(b) | Self::Remove(b)) => {
                a.key() == b.key() && a.plist == b.plist
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Choice {
    pub fix: Fix,
    /// What it does, in a few words.
    pub what: String,
    /// The label or reading behind it.
    pub detail: String,
    /// Chosen from the start: it cannot do harm and can be undone.
    pub on: bool,
}

/// Where the user goes on by hand.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Go {
    /// A page of Owl.
    Page(&'static str, &'static str),
    /// A pane of System Settings.
    Settings(&'static str, &'static str),
    /// What was recorded about an app.
    Usage(&'static str, String),
}

#[derive(Clone, Debug, Serialize)]
pub struct Finding {
    pub key: &'static str,
    pub level: Level,
    pub symbol: &'static str,
    pub title: String,
    /// What was measured.
    pub proof: String,
    pub advice: String,
    pub choices: Vec<Choice>,
    pub go: Option<Go>,
}

/// Something that was checked and is all right.
#[derive(Clone, Debug, Serialize)]
pub struct Fine {
    pub title: &'static str,
    pub reading: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Verdict {
    pub findings: Vec<Finding>,
    pub fine: Vec<Fine>,
    pub unchecked: Vec<String>,
}

impl Verdict {
    /// Findings that need the user, not those that pass by themselves.
    pub fn open(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.level != Level::Wait)
            .count()
    }
    pub fn title(&self) -> String {
        if self.findings.iter().any(|f| f.level == Level::Act) {
            "Something makes this Mac slow or unstable".into()
        } else if self.open() > 0 {
            "Some things could run better".into()
        } else {
            "Owl found nothing that slows this Mac down".into()
        }
    }
}

// ---- measuring ----

/// Watches the Mac for ten seconds and reads what macOS recorded. Changes nothing.
/// Returns nothing when it was stopped.
pub fn gather(env: &Env, ctl: &Ctl) -> Option<Facts> {
    let mut f = Facts {
        at: fsutil::now(),
        ..Default::default()
    };
    ctl.say("Watching what the Mac is doing");
    let mut s = Sampler::new(env);
    let mut slices: Vec<Slice> = Vec::new();
    let mut swapped = None;
    if env.live {
        // Asking makes macOS start telling; the answer is read again at the end.
        f.heat = host::heat();
        s.sample(monitor::PROCS);
        slices.push(Slice::take());
        swapped = host::swapped();
    }
    let began = Instant::now();

    // Reading startup items and reports is done meanwhile, not afterwards.
    let (entries, errors) = startup::list_checked(env);
    f.startup = entries;
    f.unchecked = errors;
    let (events, closed) = reports::recent(env, DAYS);
    f.events = events;
    f.usage_findings = crate::usage::analysis::worst_findings(env, DAYS as u32);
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

    loop {
        if ctl.stopped() {
            return None;
        }
        let over = began.elapsed() >= WATCH;
        if over || slices.last().is_none_or(|s| s.at.elapsed() >= SLICE) {
            slices.push(Slice::take());
        }
        if over {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let secs = began.elapsed().as_secs_f64();
    if let (Some(a), Some(b)) = (swapped, host::swapped()) {
        f.swapping = (b.saturating_sub(a) as f64 / secs) as u64;
    }
    let n = s.sample(monitor::PROCS);
    f.cpu = n.cpu_ok.then_some(n.cpu);
    let fast: Vec<f64> = n
        .cores
        .iter()
        .filter(|c| c.kind != "Efficiency")
        .map(|c| c.percent)
        .collect();
    f.fast_cores = fast.len();
    f.fast = (n.cpu_ok && !fast.is_empty()).then(|| fast.iter().sum::<f64>() / fast.len() as f64);
    f.memory = n.memory_ok.then_some(n.memory);
    f.uptime = n.uptime;
    f.heat = f.heat.max(host::heat());
    f.low_power = host::low_power();
    let me = std::process::id() as i32;
    f.programs = n
        .groups
        .into_iter()
        .filter(|g| !g.procs.iter().any(|p| p.pid == me))
        .map(|g| {
            let pids: Vec<i32> = g.procs.iter().map(|p| p.pid).collect();
            let r = rates(&slices, &pids);
            Program {
                fast: r.map(|r| r.0),
                steady: r.map_or(0.0, |r| r.1),
                system: is_system(&g),
                translated: g.app.is_some() && g.procs.iter().any(|p| proc::translated(p.pid)),
                group: g,
            }
        })
        .collect();
    for e in &f.startup {
        let Some(path) = &e.program else { continue };
        // A login item is an app the user may have opened anyway; its memory is not the item's.
        if e.kind == startup::Kind::LoginItem {
            continue;
        }
        let mem: u64 = f
            .programs
            .iter()
            .flat_map(|p| &p.group.procs)
            .filter(|p| p.path.as_ref() == Some(path))
            .map(|p| p.mem)
            .sum();
        if mem > 0 {
            f.startup_mem.insert(e.key(), mem);
        }
    }
    Some(f)
}

/// CPU time on the fast cores of every process of this user, at one moment.
struct Slice {
    at: Instant,
    ns: HashMap<i32, u64>,
}

impl Slice {
    fn take() -> Self {
        Self {
            at: Instant::now(),
            ns: proc::pids()
                .into_iter()
                .filter_map(|p| Some((p, proc::fast_ns(p)?)))
                .collect(),
        }
    }
}

/// Use of the fast cores by some processes in percent of one core: over all, and in the quietest
/// slice. Nothing when none of them can be read.
fn rates(v: &[Slice], pids: &[i32]) -> Option<(f64, f64)> {
    let mut known = false;
    let (mut sum, mut least) = (0.0, f64::INFINITY);
    for w in v.windows(2) {
        let spent: u64 = pids
            .iter()
            .filter_map(|p| Some(w[1].ns.get(p)?.saturating_sub(*w[0].ns.get(p)?)))
            .inspect(|_| known = true)
            .sum();
        let secs = w[1].at.duration_since(w[0].at).as_secs_f64();
        sum += spent as f64;
        // What is left at the end can be too short to say anything.
        if secs >= 0.5 {
            least = least.min(spent as f64 / secs / 1e7);
        }
    }
    let all = v
        .last()?
        .at
        .duration_since(v.first()?.at)
        .as_secs_f64()
        .max(0.05);
    let all = sum / all / 1e7;
    known.then_some((all, least.min(all)))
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
    pub title: String,
    pub text: String,
    /// The page that helps.
    pub page: Option<&'static str>,
    /// The app behind it, when quitting it would help.
    pub app: Option<String>,
}

/// Seconds the whole processor has to be busy. Opening an app is no news.
const LASTING: i64 = 60;

pub fn glance(s: &monitor::Snap, cpu: &[(i64, f32)], heat: Heat) -> Glance {
    let trouble = |title: &str, text: String, page| Glance {
        trouble: true,
        title: title.into(),
        text,
        page: Some(page),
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
            "optimize",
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
            "clean",
        );
    }
    if matches!(heat, Heat::Serious | Heat::Critical) {
        return trouble(
            "This Mac is hot and slows itself down",
            "Give it air, and quit what works hard.".into(),
            "optimize",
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
            "The processor has been busy for a while",
            most.as_ref().map_or_else(
                || "Fine while something works for you.".into(),
                |n| format!("{n} uses the most. Fine while it works for you."),
            ),
            "optimize",
        );
        v.app = most;
        return v;
    }
    // Said only of what was really read.
    let known = s.memory_ok && s.cpu_ok && s.disk().is_some();
    Glance {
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
            "Memory, processor and storage have room to spare."
        }
        .into(),
        ..Default::default()
    }
}

// ---- judging ----

pub fn judge(f: &Facts) -> Verdict {
    let mut v = Verdict {
        unchecked: f.unchecked.clone(),
        ..Default::default()
    };
    memory(f, &mut v);
    processor(f, &mut v);
    heat(f, &mut v);
    storage(f, &mut v);
    background(f, &mut v);
    stability(f, &mut v);
    // Stable: within a level the order above is the order of what is felt most.
    v.findings.sort_by_key(|f| f.level);
    v
}

fn quit(p: &Program, detail: String) -> Choice {
    Choice {
        fix: Fix::Quit(p.group.clone()),
        what: format!("Quit {}", p.group.name),
        detail,
        // It may hold unsaved work.
        on: false,
    }
}

/// An app the user can quit and open again.
fn can_quit(p: &Program) -> bool {
    p.group.app.is_some() && !p.system
}

fn memory(f: &Facts, v: &mut Verdict) {
    let Some(m) = &f.memory else {
        v.unchecked.push("memory could not be read".into());
        return;
    };
    let ran_out = f
        .events
        .iter()
        .filter(|e| e.kind == reports::Kind::Memory)
        .count();
    // macOS counts swapping into the pressure. Without pressure it only fetches back what an app
    // that was not used for long needs again.
    let tight = m.pressure == Pressure::Warning;
    let level = if m.pressure == Pressure::Critical || tight && f.swapping >= SWAPPING {
        Level::Act
    } else if tight || ran_out > 0 {
        Level::Look
    } else {
        v.fine.push(Fine {
            title: "Memory",
            reading: format!(
                "Enough: {} of {} in use, no pressure",
                human_mem(m.used),
                human_mem(m.total)
            ),
        });
        return;
    };
    let mut proof = vec![format!(
        "{} of {} in use, {} moved to the disk",
        human_mem(m.used),
        human_mem(m.total),
        human_mem(m.swap_used)
    )];
    if f.swapping >= SWAPPING {
        proof.push(format!("{}/s between memory and disk", human(f.swapping)));
    }
    if ran_out > 0 {
        proof.push(format!(
            "ran out {} in the last {}",
            times(ran_out),
            count(DAYS as usize, "day")
        ));
    }
    let mut large: Vec<&Program> = f
        .programs
        .iter()
        .filter(|p| can_quit(p) && p.group.mem >= LARGE_APP)
        .collect();
    large.sort_by_key(|p| std::cmp::Reverse(p.group.mem));
    let long = f.uptime > 7 * 86_400 && m.swap_used > m.total / 4;
    v.findings.push(Finding {
        key: "memory",
        level,
        symbol: "memorychip",
        title: if level == Level::Act {
            "Memory is short, so apps wait for the disk".into()
        } else if tight {
            "Memory is getting short".into()
        } else {
            "Memory ran out lately, but is enough now".into()
        },
        proof: proof.join("  ·  "),
        advice: if !tight && level == Level::Look {
            "macOS had to end programs to go on. Check again when it is slow: Owl then shows which apps take the most.".into()
        } else if long {
            "Quit apps you do not need now. This Mac has also been on for more than a week; a restart empties what has piled up.".into()
        } else {
            "Quit apps you do not need now. Browsers give memory back when you close tabs.".into()
        },
        choices: large
            .iter()
            .filter(|_| tight || level == Level::Act)
            .take(5)
            .map(|p| quit(p, human_mem(p.group.mem)))
            .collect(),
        go: Some(Go::Page("Show Processes", "processes")),
    });
}

fn times(n: usize) -> String {
    if n == 1 {
        "once".into()
    } else {
        format!("{n} times")
    }
}

fn processor(f: &Facts, v: &mut Verdict) {
    let crowded = f.fast.is_some_and(|p| p >= CROWDED);
    let mut busy: Vec<&Program> = f
        .programs
        .iter()
        .filter(|p| !p.system && p.fast.is_some_and(|f| f >= BUSY) && p.steady >= STEADY)
        .collect();
    let used = |p: &Program| p.fast.unwrap_or(0.0);
    busy.sort_by(|a, b| used(b).total_cmp(&used(a)));
    if let Some(first) = busy.first() {
        v.findings.push(Finding {
            key: "processor",
            level: if crowded { Level::Act } else { Level::Look },
            symbol: "cpu",
            title: if busy.len() == 1 {
                format!("{} keeps the processor busy", first.group.name)
            } else {
                format!("{} keep the processor busy", count(busy.len(), "app"))
            },
            proof: match f.fast {
                Some(p) => format!(
                    "{:.1} of {} fast cores, measured for 10 seconds  ·  Fast cores {p:.0}% busy",
                    busy.iter().map(|p| used(p)).sum::<f64>() / 100.0,
                    f.fast_cores
                ),
                None => String::new(),
            },
            advice: if busy.iter().any(|p| can_quit(p)) {
                "Fine while it works on something for you, such as a video or a build. If not, it is stuck: quit it and open it again.".into()
            } else {
                // A tool, such as a compiler, is not opened again by hand.
                "Fine while it works on something for you, such as a video or a build. If not, it is stuck: quit it in Processes.".into()
            },
            choices: busy
                .iter()
                .filter(|p| can_quit(p))
                .take(5)
                .map(|p| quit(p, format!("{:.0}% of one core", used(p))))
                .collect(),
            go: Some(Go::Page("Show Processes", "processes")),
        });
    }
    // Which cores the programs of other users run on is not readable, so nothing is said about it.
    for p in f
        .programs
        .iter()
        .filter(|p| !p.system && p.fast.is_none() && p.group.cpu >= BUSY)
        .take(3)
    {
        v.findings.push(Finding {
            key: "service",
            level: Level::Look,
            symbol: "gearshape.2",
            title: format!("{} works hard in the background", p.group.name),
            proof: format!("{:.0}% of one core", p.group.cpu),
            advice: "It runs for the whole Mac, so Owl cannot quit it. If it goes on for long, update or uninstall the app it belongs to.".into(),
            choices: vec![],
            go: Some(Go::Page("Show Processes", "processes")),
        });
    }
    let system = |p: &&Program| p.system && p.group.name != "kernel_task";
    if let Some(w) = f
        .programs
        .iter()
        .find(|p| p.group.name == "WindowServer" && p.group.cpu >= DRAWING)
    {
        v.findings.push(Finding {
            key: "drawing",
            level: Level::Look,
            symbol: "macwindow.on.rectangle",
            title: "Drawing windows takes a lot of work".into(),
            proof: format!("WindowServer uses {:.0}% of one core", w.group.cpu),
            advice: "Close windows you do not need. Reduce Transparency in the display settings for accessibility makes every window cheaper to draw.".into(),
            choices: vec![],
            go: Some(Go::Settings("Open Settings", DISPLAY)),
        });
    }
    let mut own: Vec<&Program> = f
        .programs
        .iter()
        .filter(system)
        .filter(|p| p.group.name != "WindowServer" && p.group.cpu >= BUSY)
        .collect();
    own.sort_by(|a, b| b.group.cpu.total_cmp(&a.group.cpu));
    if !own.is_empty() {
        v.findings.push(Finding {
            key: "macos",
            level: Level::Wait,
            symbol: "gearshape.2",
            title: "macOS is working in the background".into(),
            proof: own
                .iter()
                .take(4)
                .map(|p| format!("{} {:.0}%", p.group.name, p.group.cpu))
                .collect::<Vec<_>>()
                .join(", "),
            advice: "Normal after a restart, an update or many new files. Leave the Mac on and plugged in, and it ends by itself. Stopping it only makes it start again.".into(),
            choices: vec![],
            go: None,
        });
    }
    let intel: Vec<&Program> = f.programs.iter().filter(|p| p.translated).collect();
    if !intel.is_empty() {
        v.findings.push(Finding {
            key: "intel",
            level: Level::Look,
            symbol: "arrow.triangle.2.circlepath",
            title: format!("{} made for Intel Macs", count(intel.len(), "app")),
            proof: intel
                .iter()
                .map(|p| p.group.name.clone())
                .collect::<Vec<_>>()
                .join(", "),
            advice: "macOS has to translate it while it runs. A version for Apple silicon is faster and uses less energy; look for one on the developer's website.".into(),
            choices: vec![],
            go: None,
        });
    }
    if busy.is_empty()
        && let (Some(all), Some(fast)) = (f.cpu, f.fast)
    {
        v.fine.push(Fine {
            title: "Processor",
            reading: format!("No app holds it up. Fast cores {fast:.0}% busy, all cores {all:.0}%"),
        });
    }
}

const DISPLAY: &str =
    "x-apple.systempreferences:com.apple.Accessibility-Settings.extension?Seeing_Display";
const BATTERY: &str = "x-apple.systempreferences:com.apple.Battery-Settings.extension";

fn heat(f: &Facts, v: &mut Verdict) {
    if f.heat >= Heat::Serious {
        let mut hot: Vec<&Program> = f
            .programs
            .iter()
            .filter(|p| can_quit(p) && p.group.cpu >= 30.0)
            .collect();
        hot.sort_by(|a, b| b.group.cpu.total_cmp(&a.group.cpu));
        v.findings.push(Finding {
            key: "heat",
            level: Level::Act,
            symbol: "thermometer.high",
            title: "This Mac is hot, so macOS slows it down".into(),
            proof: if f.heat == Heat::Critical {
                "macOS reports the highest heat level".into()
            } else {
                "macOS reports a high heat level".into()
            },
            advice: "Put it on a hard surface, keep the vents free and out of the sun. Quitting what works hardest cools it soonest.".into(),
            choices: hot
                .iter()
                .take(3)
                .map(|p| quit(p, format!("{:.0}% of one core", p.group.cpu)))
                .collect(),
            go: None,
        });
    } else if f.heat != Heat::Unknown {
        v.fine.push(Fine {
            title: "Heat",
            reading: "Not slowed down by heat".into(),
        });
    }
    if f.low_power {
        v.findings.push(Finding {
            key: "lowpower",
            level: Level::Look,
            symbol: "battery.25percent",
            title: "Low Power Mode is on".into(),
            proof: "macOS runs the processor slower to save energy".into(),
            advice: "Good for a long day on battery. For full speed, turn it off or allow it only on battery.".into(),
            choices: vec![],
            go: Some(Go::Settings("Open Settings", BATTERY)),
        });
    }
}

fn storage(f: &Facts, v: &mut Verdict) {
    let Some(d) = &f.disk else {
        v.unchecked
            .push("the startup disk could not be read".into());
        return;
    };
    let want = enough_space(d.total);
    let proof = format!(
        "{} available of {}  ·  {} free now",
        human(d.available),
        human(d.total),
        human(d.free)
    );
    if d.available < want {
        let low = d.available < DISK_LOW;
        v.findings.push(Finding {
            key: "storage",
            level: if low { Level::Act } else { Level::Look },
            symbol: "internaldrive",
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
            choices: vec![],
            go: Some(Go::Page("Clean Up", "clean")),
        });
    } else if d.free < DISK_LOW {
        // macOS promises this space but frees it only when asked, which can take long.
        v.findings.push(Finding {
            key: "purgeable",
            level: Level::Look,
            symbol: "internaldrive",
            title: "Most of the available space is not free yet".into(),
            proof,
            advice: "macOS still has to delete snapshots and caches to make this room, and that can take a while or fail. If a copy or an update says the disk is full, delete the local snapshots.".into(),
            choices: vec![],
            go: Some(Go::Page("Show Maintenance", "maintenance")),
        });
    } else {
        v.fine.push(Fine {
            title: "Storage",
            reading: format!(
                "{} available, more than the {} Owl recommends",
                human(d.available),
                human(want)
            ),
        });
    }
}

fn background(f: &Facts, v: &mut Verdict) {
    let own = crate::env::own_app();
    let theirs = |e: &&Entry| {
        !e.label.starts_with("com.apple.") && (own.is_none() || e.owner != own) && e.enabled
    };
    let all: Vec<&Entry> = f.startup.iter().filter(theirs).collect();
    let (broken, works): (Vec<&Entry>, Vec<&Entry>) =
        all.into_iter().partition(|e| e.broken.is_some());
    if !broken.is_empty() {
        v.findings.push(Finding {
            key: "broken",
            level: Level::Look,
            symbol: "bolt.slash",
            title: format!("{} without a program", count(broken.len(), "startup item")),
            proof: "What they start is not on this Mac, mostly because the app was deleted".into(),
            advice: "macOS tries to start them in vain, some of them again and again. You can undo removing them in History.".into(),
            choices: broken
                .iter()
                // Without a path Owl cannot tell which login item to take off the list.
                .filter(|e| e.kind != startup::Kind::LoginItem || e.program.is_some())
                .map(|e| Choice {
                    fix: Fix::Remove((*e).clone()),
                    what: format!("Remove {}", e.name),
                    // An app that opens at login may only be on a disk that is not connected.
                    detail: match e.kind {
                        startup::Kind::LoginItem => e.broken.clone().unwrap_or_default(),
                        _ => e.label.clone(),
                    },
                    on: e.kind != startup::Kind::LoginItem,
                })
                .collect(),
            go: Some(Go::Page("Show Startup", "startup")),
        });
    }
    let on: Vec<&Entry> = works
        .into_iter()
        .filter(|e| e.loaded || e.running)
        .collect();
    let mem = |e: &Entry| f.startup_mem.get(&e.key()).copied().unwrap_or(0);
    // Two items may start the same program.
    let mut seen = std::collections::HashSet::new();
    let total: u64 = on
        .iter()
        .filter(|e| seen.insert(&e.program))
        .map(|e| mem(e))
        .sum();
    if on.len() >= BACKGROUND_COUNT || total >= BACKGROUND_MEM {
        let mut list: Vec<&Entry> = on.iter().copied().filter(|e| e.switchable()).collect();
        list.sort_by_key(|e| (std::cmp::Reverse(mem(e)), e.name.to_lowercase()));
        v.findings.push(Finding {
            key: "startup",
            level: Level::Look,
            symbol: "power",
            title: format!("{} start by themselves", count(on.len(), "program")),
            proof: if total > 0 {
                format!("They use {} of memory now", human_mem(total))
            } else {
                "A new Mac has none of these".into()
            },
            advice: "Turn off what you do not need all the time; the app still works when you open it. Keep what protects the Mac, syncs files or drives a device.".into(),
            choices: list
                .iter()
                .map(|e| Choice {
                    fix: Fix::TurnOff((*e).clone()),
                    what: format!("Turn off {}", e.name),
                    detail: match mem(e) {
                        0 => e.kind.title().into(),
                        m => human_mem(m),
                    },
                    on: false,
                })
                .collect(),
            go: Some(Go::Page("Show Startup", "startup")),
        });
    } else if broken.is_empty() {
        v.fine.push(Fine {
            title: "Startup",
            reading: match on.len() {
                0 => "Nothing of other developers starts by itself".into(),
                n => format!("Only {} in the startup list", count(n, "program")),
            },
        });
    }
}

fn stability(f: &Facts, v: &mut Verdict) {
    use reports::Kind;
    let all = reports::habits(&f.events);
    let days = count(DAYS as usize, "day");
    let before = v.findings.len();
    if let Some(h) = all.iter().find(|h| h.kind == Kind::Panic) {
        v.findings.push(Finding {
            key: "panic",
            level: Level::Act,
            symbol: "exclamationmark.octagon",
            title: "macOS crashed and restarted".into(),
            proof: format!(
                "{} in the last {days}  ·  Last on {}",
                fsutil::sentence(&times(h.times)),
                fsutil::date(h.last)
            ),
            advice: "Mostly a driver, an accessory or damaged files. Check the startup disk, update macOS, and leave out accessories you added lately to see if it stops.".into(),
            choices: vec![],
            go: Some(Go::Page("Show Maintenance", "maintenance")),
        });
    }
    // Once can happen to any program. What comes back is a fault.
    let often = |h: &&Habit| match h.kind {
        Kind::Crash => h.times >= 3,
        Kind::Hang => h.times >= 2,
        // A single busy day of exporting or building is no habit; repeated days include macOS services.
        Kind::Cpu => h.days >= 3,
        Kind::DiskWrites => h.days >= 2 || h.max_writes_mb.is_some_and(|mb| mb >= 10_000.0),
        Kind::Memory | Kind::Panic => false,
    };
    for h in all.iter().filter(often).take(6) {
        let (key, symbol, title) = match h.kind {
            Kind::Crash => (
                "crashes",
                "exclamationmark.triangle",
                format!("{} keeps crashing", h.name),
            ),
            Kind::Hang => ("hangs", "hourglass", format!("{} keeps freezing", h.name)),
            Kind::DiskWrites => (
                "writes",
                "internaldrive",
                format!("{} writes a lot to the disk", h.name),
            ),
            _ => (
                "overuse",
                "flame",
                format!("{} often uses too much of the processor", h.name),
            ),
        };
        let mut proof = format!(
            "macOS recorded it {} in the last {days}  ·  Last on {}",
            times(h.times),
            fsutil::date(h.last)
        );
        if let Some(mb) = h.max_writes_mb {
            proof += &format!("  ·  Largest report {}", human((mb * 1e6) as u64));
        }
        v.findings.push(Finding {
            key,
            level: Level::Look,
            symbol,
            title,
            proof,
            advice: if h.apple {
                "It is part of macOS. Install the latest macOS update; if it goes on, restart the Mac.".into()
            } else if !h.app {
                "It is not an app but a tool or a service. Update what it belongs to; if you do not know it, look for it in Startup.".into()
            } else {
                "Update it first. If that does not help, reset or uninstall it in Uninstaller.".into()
            },
            choices: vec![],
            go: match (h.apple, h.app) {
                (true, _) => None,
                (_, true) => Some(Go::Page("Check for Updates", "updates")),
                _ => Some(Go::Page("Show Startup", "startup")),
            },
        });
    }
    let steady = v.findings.len() == before;
    let told = |name: &str| all.iter().filter(often).any(|h| h.name == name);
    let new = f.usage_findings.iter().filter(|u| !told(&u.app_name));
    for u in new.take(3) {
        v.findings.push(Finding {
            key: "usage",
            level: match u.severity {
                crate::usage::Impact::High => Level::Act,
                _ => Level::Look,
            },
            symbol: "chart.bar",
            title: u.what.clone(),
            proof: u.why.clone(),
            advice: u.help.clone(),
            choices: vec![],
            go: Some(Go::Usage("Show Usage", u.app_key.clone())),
        });
    }
    if steady {
        v.fine.push(Fine {
            title: "Stability",
            reading: format!("No app crashed or froze again and again in the last {days}"),
        });
    }
}

// ---- doing something about it ----

#[derive(Clone, Debug, Default, Serialize)]
pub struct Outcome {
    pub done: usize,
    pub failed: Vec<Failure>,
    /// Entries in the history that can be undone.
    pub ids: Vec<u64>,
}

/// Carries out what was chosen. Startup items first: an app that is quit must not come back.
pub fn apply(env: &Env, fixes: &[Fix], ctl: &Ctl) -> Outcome {
    let mut o = Outcome::default();
    let mut order: Vec<&Fix> = Vec::new();
    for f in fixes {
        // One app can be the answer to several findings.
        if !order.iter().any(|o| o.same(f)) {
            order.push(f);
        }
    }
    order.sort_by_key(|f| matches!(f, Fix::Quit(_)));
    for f in order {
        if ctl.stopped() {
            break;
        }
        let r: Report = match f {
            Fix::Quit(g) => {
                ctl.say(format!("Quitting {}", g.name));
                match monitor::end(env, g, false) {
                    Ok(()) => o.done += 1,
                    Err(why) => o.failed.push(Failure {
                        what: g.name.clone(),
                        why,
                    }),
                }
                continue;
            }
            Fix::TurnOff(e) => {
                ctl.say(format!("Turning off {}", e.name));
                startup::disable(env, e)
            }
            Fix::Remove(e) => {
                ctl.say(format!("Removing {}", e.name));
                startup::remove(env, e, crate::journal::Mode::Recoverable)
            }
        };
        if r.cancelled && r.failed.is_empty() {
            o.failed.push(Failure {
                what: f.name().to_owned(),
                why: "it was cancelled".into(),
            });
        } else if r.failed.is_empty() {
            o.done += 1;
        }
        o.failed.extend(r.failed.into_iter().map(|x| Failure {
            what: f.name().to_owned(),
            why: x.why,
        }));
        o.ids.extend(r.ids);
    }
    o
}

/// What changed for the better or worse, as measured before and after.
pub fn compare(a: &Facts, b: &Facts) -> Vec<String> {
    let mut v = Vec::new();
    if let (Some(x), Some(y)) = (&a.memory, &b.memory) {
        v.push(format!(
            "Memory in use: {} before, {} now",
            human_mem(x.used),
            human_mem(y.used)
        ));
    }
    if let (Some(x), Some(y)) = (a.fast, b.fast) {
        v.push(format!("Fast cores: {x:.0}% busy before, {y:.0}% now"));
    }
    v
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::reports::Kind as K;
    use crate::startup::Kind;
    use crate::tests::fx::Fx;

    fn program(name: &str, cpu: f64, fast: Option<f64>, mem: u64) -> Program {
        Program {
            group: Group {
                name: name.into(),
                app: Some(format!("/Applications/{name}.app").into()),
                cpu,
                mem,
                ..Default::default()
            },
            fast,
            steady: fast.unwrap_or(0.0),
            ..Default::default()
        }
    }

    fn entry(name: &str, kind: Kind) -> Entry {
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

    /// A Mac with nothing to complain about.
    fn well() -> Facts {
        Facts {
            cpu: Some(20.0),
            fast: Some(10.0),
            fast_cores: 4,
            memory: Some(Memory {
                total: 16 << 30,
                used: 14 << 30,
                swap_used: 2 << 30,
                pressure: Pressure::Normal,
                ..Default::default()
            }),
            heat: Heat::Nominal,
            uptime: 3600,
            disk: Some(Volume {
                name: "Macintosh HD".into(),
                path: "/".into(),
                total: 500_000_000_000,
                free: 90_000_000_000,
                available: 100_000_000_000,
                removable: false,
                snapshots: vec![],
            }),
            ..Default::default()
        }
    }

    fn event(kind: K, name: &str, day: i64) -> Event {
        Event {
            kind,
            name: name.into(),
            apple: false,
            app: name != "Baz",
            at: 1_798_000_000 + day * 86_400,
            writes_mb: None,
        }
    }

    fn keys(f: &Facts) -> Vec<&'static str> {
        judge(f).findings.iter().map(|f| f.key).collect()
    }

    /// A Mac with every kind of trouble, for checking texts.
    pub fn ill() -> Vec<Facts> {
        let mut a = well();
        a.fast = Some(95.0);
        a.swapping = 20_000_000;
        a.uptime = 9 * 86_400;
        a.heat = Heat::Critical;
        a.low_power = true;
        if let Some(m) = &mut a.memory {
            m.pressure = Pressure::Critical;
            m.swap_used = 8 << 30;
        }
        if let Some(d) = &mut a.disk {
            (d.free, d.available) = (2_000_000_000, 5_000_000_000);
        }
        a.programs = vec![
            program("Foo", 210.0, Some(200.0), 3 << 30),
            program("Bar", 120.0, Some(110.0), 1 << 30),
            Program {
                translated: true,
                ..program("Old", 1.0, Some(1.0), 1 << 20)
            },
            Program {
                system: true,
                ..program("WindowServer", 80.0, None, 1 << 30)
            },
            Program {
                system: true,
                ..program("mds_stores", 150.0, None, 1 << 30)
            },
            program("Guard", 130.0, None, 1 << 30),
        ];
        a.startup = (0..9)
            .map(|n| entry(&format!("Agent{n}"), Kind::Agent))
            .collect();
        a.startup_mem.insert(a.startup[0].key(), 300 << 20);
        a.startup.push(Entry {
            broken: Some("gone".into()),
            ..entry("Gone", Kind::Daemon)
        });
        a.events = vec![event(K::Panic, "", 0), event(K::Memory, "", 0)];
        for n in 0..3 {
            for (k, name) in [(K::Crash, "Foo"), (K::Hang, "Bar"), (K::Cpu, "Baz")] {
                a.events.push(event(k, name, n));
            }
        }
        a.unchecked = vec!["could not read /Library/Logs/DiagnosticReports".into()];
        let mut b = well();
        b.programs = vec![program("Foo", 100.0, Some(100.0), 3 << 30)];
        b.heat = Heat::Serious;
        if let Some(m) = &mut b.memory {
            m.pressure = Pressure::Warning;
        }
        if let Some(d) = &mut b.disk {
            (d.free, d.available) = (2_000_000_000, 30_000_000_000);
        }
        b.startup = a.startup[1..9].to_vec();
        b.events = (0..3)
            .map(|n| Event {
                apple: true,
                ..event(K::Crash, "Finder", n)
            })
            .collect();
        let mut c = well();
        if let Some(d) = &mut c.disk {
            d.free = 2_000_000_000;
        }
        c.startup = a.startup[..2].to_vec();
        c.events = vec![event(K::Memory, "", 0)];
        vec![a, b, c, well()]
    }

    #[test]
    fn a_healthy_mac_is_left_alone() {
        // Memory that is nearly all in use and some swap are normal.
        let v = judge(&well());
        assert!(v.findings.is_empty(), "{:?}", v.findings);
        assert_eq!(v.title(), "Owl found nothing that slows this Mac down");
        let fine: Vec<_> = v.fine.iter().map(|f| f.title).collect();
        assert_eq!(
            fine,
            [
                "Memory",
                "Processor",
                "Heat",
                "Storage",
                "Startup",
                "Stability"
            ]
        );
    }

    #[test]
    fn background_work_is_not_a_slow_app() {
        let mut f = well();
        f.programs = vec![program("Indexer", 300.0, Some(5.0), 1 << 30)];
        assert!(keys(&f).is_empty(), "it only uses efficiency cores");
        (f.programs[0].fast, f.programs[0].steady) = (Some(120.0), 110.0);
        assert_eq!(keys(&f), ["processor"]);
        assert_eq!(judge(&f).findings[0].level, Level::Look);
        f.fast = Some(90.0);
        assert_eq!(judge(&f).findings[0].level, Level::Act);
        // Part of macOS: nothing to quit, and it ends by itself.
        f.programs[0].system = true;
        let v = judge(&f);
        assert_eq!((v.findings[0].key, v.open()), ("macos", 0));
        assert!(v.findings[0].choices.is_empty());
    }

    #[test]
    fn nothing_that_may_lose_work_is_chosen_beforehand() {
        for f in ill() {
            for x in judge(&f).findings.iter().flat_map(|f| &f.choices) {
                assert!(!x.on || matches!(x.fix, Fix::Remove(_)), "{x:?}");
            }
        }
        let mut f = well();
        f.startup = vec![Entry {
            broken: Some("gone".into()),
            ..entry("Stick", Kind::LoginItem)
        }];
        assert!(!judge(&f).findings[0].choices[0].on);
    }

    #[test]
    fn what_hurts_most_comes_first() {
        let v = judge(&ill()[0]);
        assert_eq!(v.findings[0].key, "memory");
        assert!(v.findings.is_sorted_by_key(|f| f.level));
        assert_eq!(v.findings.last().unwrap().key, "macos");
        for k in [
            "memory",
            "processor",
            "heat",
            "storage",
            "panic",
            "lowpower",
            "drawing",
            "intel",
            "broken",
            "startup",
            "crashes",
            "hangs",
            "overuse",
            "service",
        ] {
            assert!(v.findings.iter().any(|f| f.key == k), "{k}");
        }
    }

    #[test]
    fn space_that_is_enough_depends_on_the_disk() {
        assert_eq!(enough_space(256_000_000_000), 25_600_000_000);
        assert_eq!(enough_space(128_000_000_000), 25_000_000_000);
        assert_eq!(enough_space(4_000_000_000_000), 50_000_000_000);
    }

    #[test]
    fn one_crash_is_no_habit() {
        let mut f = well();
        f.events = vec![event(K::Crash, "Foo", 0), event(K::Crash, "Foo", 1)];
        assert!(keys(&f).is_empty());
        // A day of exporting videos is no habit either.
        f.events = (0..9).map(|_| event(K::Cpu, "Bar", 0)).collect();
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
        let v = judge(&gather(&f.env, &ctl).unwrap());
        let b = v.findings.iter().find(|f| f.key == "broken").unwrap();
        let fixes: Vec<Fix> = b
            .choices
            .iter()
            .filter(|c| c.on)
            .map(|c| c.fix.clone())
            .collect();
        let o = apply(&f.env, &fixes, &ctl);
        assert!(o.failed.is_empty() && o.done == 1 && !p.exists(), "{o:?}");
        assert!(judge(&gather(&f.env, &ctl).unwrap()).findings.is_empty());
        crate::ops::undo(&f.env, o.ids[0], &ctl);
        assert!(p.exists());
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

    #[test]
    fn loading_a_page_is_not_a_stuck_app() {
        let t = Instant::now();
        let slices = |ms: &[u64]| {
            let mut sum = 0;
            let mut v = vec![Slice {
                at: t,
                ns: [(7, 0)].into(),
            }];
            for (n, x) in ms.iter().enumerate() {
                sum += x * 1_000_000;
                v.push(Slice {
                    at: t + SLICE * (n as u32 + 1),
                    ns: [(7, sum)].into(),
                });
            }
            v
        };
        // Both use 100% of a core on average.
        let (burst, stuck) = (slices(&[5000, 4000, 1000, 0, 0]), slices(&[2000; 5]));
        assert_eq!(rates(&burst, &[7]), Some((100.0, 0.0)));
        assert_eq!(rates(&stuck, &[7, 8]), Some((100.0, 100.0)));
        assert_eq!(rates(&stuck, &[8]), None, "a process that cannot be read");
        let mut f = well();
        f.programs = vec![program("Foo", 100.0, Some(100.0), 1 << 30)];
        assert_eq!(keys(&f), ["processor"]);
        f.programs[0].steady = 0.0;
        assert!(keys(&f).is_empty());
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
        assert_eq!(glance(&d, &cpu, Heat::Nominal).page, Some("clean"));
        assert!(glance(&s, &cpu, Heat::Serious).trouble);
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

    #[test]
    fn a_tool_is_not_opened_again() {
        let mut f = well();
        f.programs = vec![program("Foo", 100.0, Some(100.0), 1 << 30)];
        f.programs[0].group.app = None;
        let x = &judge(&f).findings[0];
        assert!(x.choices.is_empty() && x.advice.ends_with("quit it in Processes."));
    }

    #[test]
    fn memory_that_ran_out_last_week_is_not_short_now() {
        let mut f = well();
        f.events = vec![event(K::Memory, "", 0)];
        f.programs = vec![program("Foo", 1.0, Some(1.0), 3 << 30)];
        let v = judge(&f);
        assert_eq!(
            v.findings[0].title,
            "Memory ran out lately, but is enough now"
        );
        assert!(
            v.findings[0].choices.is_empty(),
            "quitting now helps nobody"
        );
    }

    #[test]
    fn an_app_is_quit_once() {
        let f = Fx::new();
        let g = Group {
            name: "Foo".into(),
            procs: vec![],
            ..Default::default()
        };
        let o = apply(
            &f.env,
            &[Fix::Quit(g.clone()), Fix::Quit(g)],
            &Ctl::default(),
        );
        assert_eq!(o.done + o.failed.len(), 1);
    }

    #[test]
    fn a_disk_that_is_away_is_not_a_deleted_app() {
        let mut f = well();
        f.startup = vec![Entry {
            broken: Some("gone".into()),
            ..entry("Stick", Kind::LoginItem)
        }];
        assert!(!judge(&f).findings[0].title.contains("deleted"));
    }

    #[test]
    fn owl_does_not_put_words_in_the_mouth_of_macos() {
        for x in judge(&well()).fine {
            assert!(!x.reading.contains("macOS needs"), "{}", x.reading);
        }
    }

    /// The window shows all of this, so all of it needs a translation.
    #[test]
    fn every_verdict_speaks_vietnamese() {
        use crate::i18n::{Lang, set, tr};
        let mut all: Vec<String> = Vec::new();
        let mut ill = ill();
        let mut tool = well();
        tool.programs = vec![program("Foo", 100.0, Some(100.0), 1 << 30)];
        tool.programs[0].group.app = None;
        ill.push(tool);
        for f in &ill {
            let v = judge(f);
            all.push(v.title());
            for x in &v.findings {
                // The names of programs of macOS stand alone.
                let proof = (x.key != "macos" && x.key != "intel").then(|| x.proof.clone());
                all.extend(proof);
                all.extend([x.title.clone(), x.advice.clone()]);
                all.extend(x.choices.iter().map(|c| c.what.clone()));
                if let Some(Go::Page(n, _) | Go::Settings(n, _) | Go::Usage(n, _)) = &x.go {
                    all.push((*n).into());
                }
            }
            for x in &v.fine {
                all.extend([x.title.into(), x.reading.clone()]);
            }
            all.extend(v.unchecked.iter().map(|u| fsutil::sentence(u)));
        }
        all.extend(compare(&ill[0], &ill[1]));
        set(Lang::Vi);
        // Every part on its own: one that stayed English would hide between the others.
        let gone: Vec<&str> = all
            .iter()
            .flat_map(|s| s.split("  ·  "))
            .filter(|s| tr(s) == **s)
            .collect();
        let sample = tr(&judge(&ill[0]).findings[0].proof);
        set(Lang::En);
        assert!(gone.is_empty(), "no translation for:\n{}", gone.join("\n"));
        assert_eq!(
            sample,
            "Đang dùng 14,0 GB trên 16,0 GB, 8,0 GB đã chuyển ra ổ đĩa  ·  20,0 MB/s qua lại giữa bộ nhớ và ổ đĩa  ·  Hết bộ nhớ một lần trong 7 ngày qua"
        );
    }

    /// The one number everything about the processor rests on.
    #[test]
    fn background_time_is_not_fast_time() {
        let me = std::process::id() as i32;
        let burn = |qos: libc::qos_class_t| {
            let a = (proc::usage(me).unwrap().cpu_ns, proc::fast_ns(me).unwrap());
            std::thread::spawn(move || {
                // SAFETY: changes only this thread.
                unsafe { libc::pthread_set_qos_class_self_np(qos, 0) };
                let t = Instant::now();
                while t.elapsed() < Duration::from_millis(300) {
                    std::hint::spin_loop();
                }
            })
            .join()
            .unwrap();
            let b = (proc::usage(me).unwrap().cpu_ns, proc::fast_ns(me).unwrap());
            (b.0 - a.0, b.1 - a.1)
        };
        // A virtual Mac does not count the time on fast cores.
        if crate::sys::host::number("kern.hv_vmm_present") == Some(1) {
            return;
        }
        // Other tests run in this process too, so only what must hold with them is checked.
        let (all, fast) = burn(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE);
        assert!(fast > 0 && fast <= all + 50_000_000, "{fast} of {all}");
    }
}
