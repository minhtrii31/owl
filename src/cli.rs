//! The command line. Everything the app does, from the same engine.
use crate::env::Env;
use crate::fsutil::{self, Ctl, human, human_mem};
use crate::identity;
use crate::item::{Certainty, Item};
use crate::journal::{self, Mode};
use crate::monitor::{self, Sampler};
use crate::ops::{self, Report};
use crate::settings::{ALERTS, MENU_ITEMS, Settings};
use crate::uninstall::{self, Plan};
use crate::{clean, disk, health, maintenance, purge, selfremove, startup, trace, updates};
use crate::{selfupdate, selfupdate::EVERY};
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

const HELP: &str = "owl: uninstall apps completely, clean up, explore the disk and watch the Mac

USAGE
  owl                          open the app
  owl <command> [options]

UNINSTALL
  apps                         list installed apps
  uninstall <app>...           find everything that belongs to an app, and remove it
  reset <app>                  clear an app's data but keep the app
  leftovers                    data of apps that are no longer installed
  trace start|finish|cancel    record what an installation creates
  trace on|off|list|forget     follow new files all the time, show or delete records

CLEAN UP
  clean [group]...             caches, logs, old installers, Trash and more
  projects [folder]            build output that can be made again

DISK
  disk [folder]                what takes up space
  disk large [folder]          big files  (--min 100MB, --older 180)
  disk duplicates [folder]...  files with the same content
  disk search <text> [folder]  find by name
  disk volumes                 free and purgeable space, snapshots
  disk remove <path>...        remove files you name

OPTIMIZE
  optimize                     what slows this Mac down or makes it unstable, and what helps
                               (--yes removes startup items whose program is gone)

WATCH
  status                       CPU, GPU, memory, disk, network, sensors, battery
  processes                    running apps by CPU use  (--memory to sort by memory)
  quit <app>                   ask an app to quit  (--force to end it)

SYSTEM
  startup                      login items and background items
  startup off|on|remove <item>
  maintenance [task]           maintenance that still has an effect
  updates                      show which apps could be checked, and where
  updates check                contact those servers
  updates install <app>

HISTORY AND SETTINGS
  history [id]                 what Owl did, or one operation in detail
  history recover --yes        reconcile interrupted operations and reveal unfinished erases
  history forget <id>          delete the record of an operation
  undo [id]                    put back the latest operation, or one by id
  vault delete [id]            delete protected copies  (needs --erase)
  exclude [add|remove <path>]  what Owl must never touch
  settings [<key> <value>]     show or change settings
  permissions                  what macOS lets Owl do
  self-update                  look for a newer Owl  (--yes installs it)
  self-uninstall               remove Owl itself

OPTIONS
  --yes             do it. Without it, commands that remove something only show what they would do
  --erase           delete for good instead of moving to the Trash or the vault. Needs --yes too
  --all             also take items Owl is less sure about, or groups that need review
  --include <path>  take this listed item too            (can be repeated)
  --exclude <path>  leave this listed item               (can be repeated)
  --keychain        uninstall: delete the app's keychain items too. That cannot be undone
  --force           force apps to quit
  --json            machine-readable output
  -h, --help        this text
  --version

EXIT CODES
  0  done, or a preview was shown
  1  something failed, or part of it
  2  the command was not understood
  3  removed, but something is left or could not be checked (places closed to every app are listed without causing exit code 3)
  4  not allowed: password not entered, or permission missing
  5  nothing matches";

const FAILED: u8 = 1;
const USAGE: u8 = 2;
const RESIDUE: u8 = 3;
const DENIED: u8 = 4;
const NOTHING: u8 = 5;

#[derive(Default)]
struct Args {
    pos: Vec<String>,
    yes: bool,
    erase: bool,
    all: bool,
    keychain: bool,
    json: bool,
    force: bool,
    memory: bool,
    watch: bool,
    include: Vec<String>,
    exclude: Vec<String>,
    min: Option<u64>,
    older: Option<i64>,
}

fn bytes(s: &str) -> Option<u64> {
    let l = s.trim().to_lowercase();
    let i = l.find(|c: char| c.is_alphabetic()).unwrap_or(l.len());
    let f = match l[i..].trim_end_matches('b') {
        "" => 1.0,
        "k" => 1e3,
        "m" => 1e6,
        "g" => 1e9,
        "t" => 1e12,
        _ => return None,
    };
    let n: f64 = l[..i].trim().parse().ok()?;
    (n.is_finite() && n >= 0.0).then_some((n * f) as u64)
}

fn parse(a: &[String]) -> Result<Args, String> {
    let mut r = Args::default();
    let mut it = a.iter();
    while let Some(x) = it.next() {
        let mut value = |n: &str| it.next().cloned().ok_or(format!("{n} needs a value"));
        match x.as_str() {
            "--yes" | "-y" => r.yes = true,
            "--erase" => r.erase = true,
            "--all" => r.all = true,
            "--keychain" => r.keychain = true,
            "--json" => r.json = true,
            "--force" => r.force = true,
            "--memory" => r.memory = true,
            "--watch" => r.watch = true,
            "--include" => r.include.push(value(x)?),
            "--exclude" => r.exclude.push(value(x)?),
            "--min" => r.min = Some(bytes(&value(x)?).ok_or("--min needs a size such as 100MB")?),
            "--older" => {
                r.older = Some(
                    value(x)?
                        .parse()
                        .map_err(|_| "--older needs a number of days")?,
                )
            }
            "--" => r.pos.extend(it.by_ref().cloned()),
            o if o.starts_with('-') && o.len() > 1 => return Err(format!("unknown option {o}")),
            o => r.pos.push(o.into()),
        }
    }
    Ok(r)
}

impl Args {
    fn mode(&self) -> Mode {
        if self.erase {
            Mode::Erase
        } else {
            Mode::Recoverable
        }
    }
    /// Keep the components the caller typed until no-follow checks. An empty
    /// or dot-only final component must never name the working directory.
    fn path(s: &str) -> Result<PathBuf, String> {
        let leaf = s
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default();
        if s.trim().is_empty()
            || leaf.chars().all(|c| c == '.')
            || std::path::Path::new(s)
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return Err("Give a file or folder name without '..'".into());
        }
        std::path::absolute(s).map_err(|e| e.to_string())
    }
    fn folder(&self, env: &Env, n: usize) -> PathBuf {
        self.pos.get(n).map_or_else(
            || env.home.clone(),
            |s| std::path::absolute(s).unwrap_or_else(|_| PathBuf::from(s)),
        )
    }
    /// Applies --all, --include and --exclude.
    fn choose(&self, items: &mut [Item]) -> Result<(), String> {
        if self.all {
            items.iter_mut().for_each(take);
        }
        self.named(items.iter_mut().collect())
    }
    /// Applies --include and --exclude. A path that is not listed is an error, not something to skip over.
    fn named(&self, mut items: Vec<&mut Item>) -> Result<(), String> {
        for (list, on) in [(&self.include, true), (&self.exclude, false)] {
            for s in list {
                let p = Self::path(s)?;
                let i = items
                    .iter_mut()
                    .find(|i| i.path == p)
                    .ok_or(format!("{s} is not in the list"))?;
                if on && let Some(b) = &i.blocked {
                    return Err(format!("{s} stays: {b}"));
                }
                i.selected = on;
            }
        }
        Ok(())
    }
}

/// Selects an item unless it has to stay or the user made it.
fn take(i: &mut Item) {
    i.selected |= !i.document && i.blocked.is_none();
}

macro_rules! out {
    ($($t:tt)*) => {{ let _ = writeln!(std::io::stdout(), $($t)*); }};
}

fn print_json(v: &impl serde::Serialize) {
    match serde_json::to_string_pretty(v) {
        Ok(s) => out!("{s}"),
        Err(e) => {
            eprintln!("JSON error: {e}");
            out!(
                "{}",
                json!({"error": format!("JSON serialization failed: {e}")})
            );
        }
    }
}

fn usage(e: &str) -> u8 {
    eprintln!("{e}\nSee: owl help");
    USAGE
}

/// Turns Ctrl-C into a cancel, so an operation ends with a complete history.
fn interruptible(ctl: &Ctl) {
    static FLAG: std::sync::OnceLock<std::sync::Arc<std::sync::atomic::AtomicBool>> =
        std::sync::OnceLock::new();
    extern "C" fn on(_: i32) {
        if let Some(f) = FLAG.get()
            && f.swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            // SAFETY: the second Ctrl-C leaves at once; _exit is safe in a signal handler.
            unsafe { libc::_exit(130) };
        }
    }
    let _ = FLAG.set(ctl.cancel.clone());
    // SAFETY: the handler only touches an atomic.
    unsafe { libc::signal(libc::SIGINT, on as extern "C" fn(i32) as libc::sighandler_t) };
}

fn line(env: &Env, i: &Item) {
    let m = if i.blocked.is_some() {
        "-"
    } else if i.selected {
        "x"
    } else {
        " "
    };
    let root = if i.root && i.blocked.is_none() {
        " (administrator)"
    } else {
        ""
    };
    out!("[{m}] {:>9}  {}{root}", i.size_text(), env.pretty(&i.path));
    out!(
        "               {}: {}",
        i.what,
        i.blocked
            .as_ref()
            .map_or_else(|| i.why.clone(), |b| format!("{}. Stays: {b}", i.why))
    );
}

fn report(env: &Env, r: &Report, erased: bool) -> u8 {
    if r.done > 0 {
        out!(
            "\n{} {}.",
            if erased { "Erased" } else { "Removed" },
            fsutil::items(r.done, r.bytes)
        );
        for id in r.ids.iter().filter(|_| !erased) {
            let undoable = journal::load(env, *id)
                .is_some_and(|op| !matches!(op.undo_state(env), journal::UndoState::None));
            if undoable {
                out!("Undo with: owl undo {id}");
            }
        }
    }
    for f in &r.kept {
        out!("  Kept: {}: {}", f.what, f.why);
    }
    for f in &r.notes {
        out!("  Different: {}: {}", f.what, f.why);
    }
    for f in &r.failed {
        out!("  Failed: {}: {}", f.what, f.why);
    }
    code(r)
}

fn code(r: &Report) -> u8 {
    if r.cancelled {
        DENIED
    } else if !r.kept.is_empty() {
        RESIDUE
    } else if r.failed.is_empty() {
        0
    } else {
        FAILED
    }
}

/// Shows a list and, with --yes, removes what is selected.
fn items(env: &Env, a: &Args, mut v: Vec<Item>, title: &str, kind: &'static str, ctl: &Ctl) -> u8 {
    if let Err(e) = a.choose(&mut v) {
        if a.json {
            print_json(&json!({"error": e}));
            return USAGE;
        }
        return usage(&e);
    }
    if a.yes {
        return carry_out(env, a, &v, title, kind, ctl);
    }
    let t = crate::item::estimate(&v);
    if a.json {
        print_json(&json!({
            "preview": true,
            "selected": t.count,
            "bytes": t.bytes,
            "bytes_estimated": t.estimate,
            "items": v
        }));
    } else if v.is_empty() {
        out!("Nothing found.");
    } else {
        v.iter().for_each(|i| line(env, i));
        preview(t.count, t.bytes, a);
        if t.estimate {
            out!(
                "Note: sizes are estimates; hard links, clones, or Trash moves may free less space immediately."
            );
        }
    }
    0
}

/// Removes what is selected.
fn carry_out(env: &Env, a: &Args, v: &[Item], title: &str, kind: &'static str, ctl: &Ctl) -> u8 {
    if !v.iter().any(Item::active) {
        if a.json {
            print_json(&Report::default())
        } else {
            out!("Nothing is selected.")
        }
        return NOTHING;
    }
    let r = ops::remove_items(env, title, kind, v, a.mode(), ctl);
    if a.json {
        print_json(&r);
        return code(&r);
    }
    report(env, &r, a.erase)
}

/// Opens a folder the user named. The error is the exit code, after saying why.
fn open(d: &std::path::Path, json_out: bool) -> Result<(), u8> {
    crate::fdops::open_dir(d)
        .and_then(|_| fsutil::read_dir(d))
        .map(drop)
        .map_err(|e| {
            if json_out {
                print_json(&json!({"error": format!("{}: {e}", d.display())}));
            } else {
                eprintln!("{}: {e}", d.display());
            }
            if fsutil::is_denied(&e) {
                DENIED
            } else {
                NOTHING
            }
        })
}

fn preview(n: usize, size: u64, a: &Args) {
    let what = if a.erase { "erase for good" } else { "remove" };
    out!("\n[x] selected   [ ] shown only   [-] stays");
    if n == 0 {
        out!("Nothing is selected.");
    } else {
        out!(
            "This would {what} {}, {}. Add --yes to do it.",
            fsutil::count(n, "item"),
            human(size)
        );
    }
}

fn show_plan(env: &Env, p: &Plan) {
    let id = &p.identity;
    out!("{} {} ({})", id.app.name, id.app.version, id.app.id);
    p.items.iter().for_each(|i| line(env, i));
    for r in &p.regs {
        out!(
            "[{}]            {}",
            if r.selected { "x" } else { " " },
            r.title
        );
        out!(
            "               {}{}",
            r.why,
            r.note
                .as_ref()
                .map(|n| format!(". {n}"))
                .unwrap_or_default()
        );
    }
    if !p.running.is_empty() {
        out!(
            "\nRunning now: {}. It will be asked to quit.",
            p.running.join(", ")
        );
    }
    if let Some(v) = &p.vendor {
        out!(
            "\nThis app has its own uninstaller, which should run first because it installs system components:\n  open {:?}\nThen run this command again for what it leaves.",
            v
        );
    }
    for m in &p.manual {
        out!(
            "\nOnly you can remove: {}\n  {}. {}.",
            m.what,
            m.why,
            m.action
        );
    }
    if !p.unread.is_empty() {
        out!(
            "\nmacOS did not let Owl look in {}:",
            fsutil::count(p.unread.len(), "place")
        );
        p.unread.iter().for_each(|u| out!("  {}", env.pretty(u)));
        out!("Allow Full Disk Access for your terminal app to include them. See: owl permissions");
    }
}

fn uninstall_cmd(env: &Env, a: &Args, reset: bool, ctl: &Ctl) -> u8 {
    if a.pos.is_empty() {
        return usage("Which app? See: owl apps");
    }
    let mut apps = Vec::new();
    for q in &a.pos {
        match identity::find_app(env, q) {
            Ok(x) => apps.push(x.path),
            Err(e) => {
                eprintln!("{e}");
                return NOTHING;
            }
        }
    }
    let plans = if reset {
        apps.iter()
            .map(|p| uninstall::plan_reset(env, p, ctl))
            .collect()
    } else {
        uninstall::plan_many(env, &apps, ctl)
    };
    let mut plans = match plans {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return FAILED;
        }
    };
    if plans.len() == 1 {
        if let Err(e) = a.choose(&mut plans[0].items) {
            return usage(&e);
        }
    } else if a.include.is_empty() && a.exclude.is_empty() {
        for p in &mut plans {
            let _ = a.choose(&mut p.items);
        }
    } else {
        return usage("--include and --exclude work with one app at a time");
    }
    if a.all {
        // Keychain items hold secrets and cannot be put back, so --all does not cover them.
        for r in plans.iter_mut().flat_map(|p| &mut p.regs) {
            r.selected |= r.certainty != Certainty::Possible
                && !matches!(r.step, journal::Step::Keychain { .. });
        }
    }
    if a.keychain {
        for r in plans.iter_mut().flat_map(|p| &mut p.regs) {
            r.selected |= matches!(r.step, journal::Step::Keychain { .. });
        }
    }
    if !a.yes {
        if a.json {
            print_json(&json!({"preview": true, "plans": plans}));
        } else {
            for p in &plans {
                show_plan(env, p);
                out!("");
            }
            let (n, s) = plans
                .iter()
                .map(Plan::total)
                .fold((0, 0), |x, y| (x.0 + y.0, x.1 + y.1));
            preview(n, s, a);
        }
        return 0;
    }
    let o = uninstall::run(env, &plans, a.mode(), a.force, ctl);
    if a.json {
        print_json(&o);
    }
    let left = o
        .residue
        .iter()
        .any(|(_, r)| !r.left.is_empty() || r.has_non_root_unchecked());
    let code = if a.json {
        code(&o.report)
    } else {
        report(env, &o.report, a.erase)
    };
    if !a.json {
        if !o.still_running.is_empty() {
            out!(
                "Quit {} yourself, or add --force.",
                o.still_running.join(" and ")
            );
        }
        for (n, r) in &o.residue {
            if reset && r.left.is_empty() && r.unchecked.is_empty() {
                out!("\n{n} was reset.");
                continue;
            }
            out!("\n{}", r.verdict(n));
            for l in &r.left {
                out!("  Left: {}\n    {}. {}.", l.what, l.why, l.action);
            }
            for l in &r.unchecked {
                let tag = if l.root_only {
                    "Not checked (closed to apps)"
                } else {
                    "Not checked"
                };
                out!("  {tag}: {}\n    {}. {}.", l.what, l.why, l.action);
            }
        }
    }
    if o.report.cancelled {
        DENIED
    } else if code != 0 {
        code
    } else if left {
        RESIDUE
    } else {
        0
    }
}

fn status(env: &Env, a: &Args, ctl: &Ctl) -> u8 {
    let mut s = Sampler::new(env);
    let wait_cancel = |total: Duration| -> bool {
        let end = std::time::Instant::now() + total;
        while std::time::Instant::now() < end {
            if ctl.stopped() {
                return true;
            }
            std::thread::sleep(
                end.saturating_duration_since(std::time::Instant::now())
                    .min(Duration::from_millis(25)),
            );
        }
        ctl.stopped()
    };
    let mask = monitor::ALL & !monitor::PROCS;
    s.sample(mask);
    if !a.watch {
        // Take two intervals so CPU power filter can confirm consecutive plausible deltas.
        if wait_cancel(Duration::from_millis(450)) {
            return 130;
        }
        s.sample(mask);
        if wait_cancel(Duration::from_millis(450)) {
            return 130;
        }
        let n = s.sample(mask);
        if a.json {
            print_json(&n);
        } else {
            print_status(&n);
        }
        return 0;
    }
    loop {
        if wait_cancel(Duration::from_secs(1)) {
            return 130;
        }
        let n = s.sample(mask);
        if a.json {
            print_json(&n);
        } else {
            print_status(&n);
        }
        out!("");
    }
}

fn print_status(n: &monitor::Snap) {
    if n.cpu_ok {
        let kinds: Vec<String> = n
            .kinds()
            .iter()
            .map(|(k, c, p)| format!("{c} {k} {p:.0}%"))
            .collect();
        out!(
            "CPU          {:.0}%   ({})   load {:.2}",
            n.cpu,
            kinds.join(", "),
            n.load[0]
        );
    } else {
        out!("CPU          unavailable   load {:.2}", n.load[0]);
    }
    if let Some(g) = n.gpu {
        out!("GPU          {g:.0}%");
    }
    let m = &n.memory;
    if n.memory_ok {
        out!(
            "Memory       {} of {} used   pressure {:?}",
            human_mem(m.used),
            human_mem(m.total),
            m.pressure
        );
        out!(
            "             app {}, wired {}, compressed {}, cached {}",
            human_mem(m.app),
            human_mem(m.wired),
            human_mem(m.compressed),
            human_mem(m.cached)
        );
    } else {
        out!("Memory       unavailable");
    }
    out!(
        "Swap         {} of {}",
        human_mem(m.swap_used),
        human_mem(m.swap_total)
    );
    for v in &n.volumes {
        out!(
            "Disk         {}: {} available of {}   ({} free now, {} purgeable)",
            v.name,
            human(v.available),
            human(v.total),
            human(v.free),
            human(v.purgeable())
        );
    }
    if n.disk_io_ok {
        out!(
            "Disk use     read {}/s, write {}/s",
            human(n.disk_read),
            human(n.disk_write)
        );
    } else {
        out!("Disk use     unavailable");
    }
    for i in &n.net {
        out!(
            "Network      {} ({}) down {}/s, up {}/s{}",
            i.label,
            i.name,
            human(i.down),
            human(i.up),
            i.address
                .as_ref()
                .map(|a| format!(", {a}"))
                .unwrap_or_default()
        );
    }
    let t = &n.temperatures;
    let temps: Vec<String> = [
        ("CPU", t.cpu),
        ("GPU", t.gpu),
        ("battery", t.battery),
        ("storage", t.storage),
    ]
    .iter()
    .filter_map(|(k, v)| v.map(|v| format!("{k} {v:.0} °C")))
    .collect();
    if !temps.is_empty() {
        out!("Temperature  {}", temps.join(", "));
    }
    if !n.fans_ok {
        out!("Fans         unavailable");
    } else if n.fans.is_empty() {
        out!("Fans         none");
    }
    for (i, f) in n.fans.iter().enumerate() {
        out!(
            "Fan {}        {:.0} rpm ({:.0} to {:.0})",
            i + 1,
            f.rpm,
            f.min,
            f.max
        );
    }
    if let Some(w) = n.system_watts {
        let parts = n
            .watts
            .map(|w| {
                format!(
                    "   ({}GPU {:.1} W, Neural Engine {:.1} W)",
                    w.cpu
                        .map(|c| format!("CPU {c:.1} W, "))
                        .unwrap_or_else(|| "CPU pending, ".into()),
                    w.gpu,
                    w.ane
                )
            })
            .unwrap_or_default();
        out!("Power        {w:.1} W{parts}");
    }
    if let Some(b) = &n.battery {
        let state = if b.charging {
            "charging"
        } else if b.plugged {
            "on power adapter"
        } else {
            "on battery"
        };
        let more = b
            .minutes_left
            .or(b.minutes_to_full)
            .map(|m| {
                format!(
                    ", {} {}",
                    monitor::duration(m as u64 * 60),
                    if b.charging { "to full" } else { "left" }
                )
            })
            .unwrap_or_default();
        out!("Battery      {}%, {state}{more}", b.percent);
        let mut d = Vec::new();
        d.extend(b.health.map(|h| format!("maximum capacity {h}%")));
        d.extend(b.cycles.map(|c| fsutil::count(c as usize, "cycle")));
        d.extend(b.celsius.map(|c| format!("{c:.0} °C")));
        d.extend(b.watts.map(|w| format!("{w:+.1} W")));
        out!("             {}", d.join(", "));
    }
    for b in n.bluetooth.iter().filter(|b| !b.levels.is_empty()) {
        out!(
            "Bluetooth    {}: {}",
            b.name,
            b.levels
                .iter()
                .map(|(k, v)| format!("{k} {v}%"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    out!("Uptime       {}", monitor::duration(n.uptime));
}

fn groups(env: &Env, wait: Duration) -> Vec<monitor::Group> {
    let mut s = Sampler::new(env);
    s.sample(monitor::PROCS);
    std::thread::sleep(wait);
    s.sample(monitor::PROCS).groups
}

fn processes(env: &Env, a: &Args) -> u8 {
    // The second reading of system processes is taken after two seconds at the earliest.
    let mut g = groups(env, Duration::from_millis(2200));
    if a.memory {
        g.sort_by_key(|g| std::cmp::Reverse(g.mem));
    }
    if a.json {
        print_json(&g);
        return 0;
    }
    out!("   CPU     MEMORY  PROCESSES  NAME");
    for x in g.iter().take(if a.all { usize::MAX } else { 25 }) {
        out!(
            "{:>6.1}%  {:>8}  {:>9}  {}",
            x.cpu,
            human_mem(x.mem),
            x.procs.len(),
            x.name
        );
    }
    0
}

fn quit(env: &Env, a: &Args) -> u8 {
    let Some(q) = a.pos.first() else {
        return usage("Which app?");
    };
    let l = q.to_lowercase();
    let hit: Vec<monitor::Group> = groups(env, Duration::from_millis(100))
        .into_iter()
        .filter(|g| g.name.to_lowercase() == l)
        .collect();
    if hit.is_empty() {
        if a.json {
            print_json(&json!({"error": format!("{q} is not running.")}));
        } else {
            eprintln!("{q} is not running.");
        }
        return NOTHING;
    }
    if hit.len() > 1 {
        let choices: Vec<String> = hit
            .iter()
            .map(|g| {
                g.app
                    .as_ref()
                    .or_else(|| g.procs.first().and_then(|p| p.path.as_ref()))
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| g.name.clone())
            })
            .collect();
        let msg = format!(
            "{} running groups match \"{q}\":\n{}",
            hit.len(),
            choices
                .iter()
                .map(|c| format!("  {c}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        if a.json {
            print_json(&json!({"error": msg, "matches": choices}));
        } else {
            eprintln!("{msg}");
        }
        return 2;
    }
    let g = &hit[0];
    if !a.yes {
        if a.json {
            print_json(&json!({"preview": true, "group": g, "force": a.force}));
        } else {
            out!(
                "This would {} {} ({}). Add --yes to do it.",
                if a.force { "force to quit" } else { "quit" },
                g.name,
                fsutil::count(g.procs.len(), "process")
            );
        }
        return 0;
    }
    match monitor::end(env, g, a.force) {
        Ok(()) => {
            if a.json {
                print_json(&json!({"quit": true, "name": g.name, "force": a.force}));
            } else {
                out!("{} has quit.", g.name);
            }
            0
        }
        Err(e) => {
            if a.json {
                print_json(&json!({"quit": false, "name": g.name, "error": e}));
            } else {
                eprintln!("{e}");
            }
            FAILED
        }
    }
}

fn clean_cmd(env: &Env, a: &Args, ctl: &Ctl) -> u8 {
    if let Some(bad) = a.pos.iter().find(|p| !clean::KEYS.contains(&p.as_str())) {
        return usage(&format!(
            "There is no group {bad}. Groups: {}",
            clean::KEYS.join(", ")
        ));
    }
    let mut g = clean::scan(env, ctl);
    // Naming a group that needs review is the review.
    let named = !a.pos.is_empty();
    g.retain(|x| !named || a.pos.iter().any(|p| p == x.key));
    // Naming a group selects eligible items; unverified orphans and documents require explicit --include.
    for x in g.iter_mut().filter(|x| a.erase || !x.erase_only) {
        if named || a.all {
            let is_orphans = x.key == "orphans";
            for i in &mut x.items {
                if is_orphans && i.certainty == crate::item::Certainty::Possible {
                    continue;
                }
                take(i);
            }
        }
    }
    if let Err(e) = a.named(g.iter_mut().flat_map(|x| &mut x.items).collect()) {
        return usage(&e);
    }
    if !a.erase
        && g.iter()
            .any(|x| x.erase_only && x.items.iter().any(Item::active))
    {
        return usage("what is in the Trash can only be erased. Add --erase");
    }
    if a.yes {
        let v: Vec<Item> = g.into_iter().flat_map(|x| x.items).collect();
        return carry_out(env, a, &v, "Clean up", "clean", ctl);
    }
    if a.json {
        print_json(&json!({"preview": true, "groups": g}));
        return 0;
    }
    for x in &g {
        let note = if x.erase_only {
            "  only with --erase"
        } else if x.review {
            "  review"
        } else {
            ""
        };
        out!("{}  ({}){note}", x.title, human(x.size()));
        out!("  {}", x.about);
        if let Some(n) = &x.notice {
            out!("  Note: {n}");
        }
        let most = if a.all || named { usize::MAX } else { 12 };
        x.items.iter().take(most).for_each(|i| line(env, i));
        if x.items.len() > most {
            out!(
                "      and {} more. See: owl clean {}",
                x.items.len() - most,
                x.key
            );
        }
        out!("");
    }
    let all_items: Vec<&Item> = g.iter().flat_map(|x| &x.items).collect();
    let owned: Vec<Item> = all_items.into_iter().cloned().collect();
    let t = crate::item::estimate(&owned);
    preview(t.count, t.bytes, a);
    if t.estimate {
        out!(
            "Note: sizes are estimates; hard links, clones, or Trash moves may free less space immediately."
        );
    }
    0
}

fn disk_cmd(env: &Env, a: &Args, ctl: &Ctl) -> u8 {
    match a.pos.first().map(String::as_str) {
        Some("volumes") => {
            let v = disk::volumes(env);
            if a.json {
                print_json(&v);
                return 0;
            }
            for x in v {
                out!("{}  {}", x.name, x.path.display());
                out!("  {} available of {}", human(x.available), human(x.total));
                out!(
                    "  {} free now, {} purgeable",
                    human(x.free),
                    human(x.purgeable())
                );
                for s in &x.snapshots {
                    out!("  snapshot {s}");
                }
            }
            out!(
                "\nPurgeable space holds files macOS deletes by itself when space is needed, such as local snapshots, iCloud\nfiles that are also online, and caches. It counts as available, so nothing has to be cleaned up."
            );
            0
        }
        Some("large") => {
            let d = a.folder(env, 1);
            if let Err(c) = open(&d, a.json) {
                return c;
            }
            let (v, unread) = disk::large_checked(
                env,
                &d,
                a.min.unwrap_or(100_000_000),
                a.older.unwrap_or(0),
                ctl,
            );
            if a.json {
                print_json(&json!({"files": v, "unread": unread}));
                return if unread.is_empty() { 0 } else { RESIDUE };
            }
            if v.is_empty() {
                out!("Nothing found.");
            } else {
                for f in v.iter().take(100) {
                    out!("{:>9}  {}", human(f.size), env.pretty(&f.path));
                    out!("           {}", fsutil::sentence(&f.about()));
                }
                if v.len() > 100 {
                    out!(
                        "      and {} more. --json shows all, --min fewer",
                        v.len() - 100
                    );
                }
                out!("\nRemove one with: owl disk remove <path>");
            }
            for u in &unread {
                eprintln!("Not checked: {}", env.pretty(u));
            }
            if unread.is_empty() { 0 } else { RESIDUE }
        }
        Some("duplicates") => {
            let roots: Vec<PathBuf> = (1..a.pos.len().max(2)).map(|n| a.folder(env, n)).collect();
            if let Some(c) = roots.iter().find_map(|r| open(r, a.json).err()) {
                return c;
            }
            let (d, unread) =
                disk::duplicates_checked(env, &roots, a.min.unwrap_or(1_000_000), ctl);
            let mut v: Vec<Item> = d
                .iter()
                .flat_map(|x| disk::duplicate_items(env, x))
                .collect();
            let (title, kind) = ("Remove duplicates", "duplicates");
            if let Err(e) = a.choose(&mut v) {
                if a.json {
                    print_json(&json!({"error": e}));
                    return USAGE;
                }
                return usage(&e);
            }
            if !a.yes {
                if a.json {
                    print_json(
                        &json!({"preview": true, "duplicates": d, "items": v, "unread": unread}),
                    );
                    return if unread.is_empty() { 0 } else { RESIDUE };
                }
                for u in &unread {
                    eprintln!("Not checked: {}", env.pretty(u));
                }
                let rc = items(env, a, v, title, kind, ctl);
                return if rc == 0 && !unread.is_empty() {
                    RESIDUE
                } else {
                    rc
                };
            }
            let (v, bad) = disk::vet(env, &d, v);
            let active: Vec<Item> = v.iter().filter(|i| i.active()).cloned().collect();
            let mut r = ops::execute(
                env,
                ops::Work {
                    title: title.into(),
                    kind,
                    mode: a.mode(),
                    app: None,
                    items: active,
                    extra: vec![],
                    lead: false,
                    keep_groups: d,
                    extra_meta: vec![],
                },
                ctl,
            );
            r.failed.extend(bad);
            if a.json {
                print_json(&json!({"report": r, "unread": unread}));
                let c = code(&r);
                return if c == 0 && !unread.is_empty() {
                    RESIDUE
                } else {
                    c
                };
            }
            for u in &unread {
                eprintln!("Not checked: {}", env.pretty(u));
            }
            let c = report(env, &r, a.erase);
            if c == 0 && !unread.is_empty() {
                RESIDUE
            } else {
                c
            }
        }
        Some("search") => {
            let Some(t) = a.pos.get(1) else {
                return usage("What should be found?");
            };
            const MOST: usize = 500;
            let d = a.folder(env, 2);
            if let Err(c) = open(&d, a.json) {
                return c;
            }
            let (v, unread) = disk::search_checked(env, &d, t, MOST, ctl);
            if v.len() == MOST {
                eprintln!(
                    "Note: only {MOST} matches are shown. Search a smaller folder or for more of the name."
                );
            }
            if a.json {
                print_json(&json!({
                    "matches": v.iter()
                        .map(|(p, d, s)| json!({"path": p, "folder": d, "bytes": s}))
                        .collect::<Vec<_>>(),
                    "unread": unread,
                }));
            } else {
                v.iter().for_each(|(p, d, s)| {
                    out!(
                        "{:>9}  {}{}",
                        human(*s),
                        env.pretty(p),
                        if *d { "/" } else { "" }
                    )
                });
                for u in &unread {
                    eprintln!("Not checked: {}", env.pretty(u));
                }
            }
            if !unread.is_empty() {
                RESIDUE
            } else if v.is_empty() {
                NOTHING
            } else {
                0
            }
        }
        Some("remove") => {
            if a.pos.len() < 2 {
                return usage("Which files?");
            }
            let mut v = Vec::new();
            let mut not_found = Vec::new();
            for name in &a.pos[1..] {
                let path = match Args::path(name) {
                    Ok(p) => p,
                    Err(e) => return usage(&e),
                };
                if std::fs::symlink_metadata(&path).is_err() {
                    not_found.push(env.pretty(&path));
                    continue;
                }
                v.push(Item::new(
                    path,
                    "File",
                    "you named it",
                    crate::safety::Scope::Manual,
                ));
            }
            crate::item::measure(env, &mut v, ctl);
            v.iter_mut().for_each(|i| i.selected = i.blocked.is_none());
            crate::item::outermost(&mut v);
            let blocked: Vec<ops::Failure> = v
                .iter()
                .filter_map(|i| {
                    Some(ops::Failure {
                        what: env.pretty(&i.path),
                        why: i.blocked.clone()?,
                    })
                })
                .collect();
            if !a.yes {
                if a.json {
                    print_json(
                        &json!({"preview": true, "items": v, "not_found": not_found, "kept": blocked}),
                    );
                    return if not_found.is_empty() && blocked.is_empty() {
                        0
                    } else if not_found.len() == a.pos.len() - 1 {
                        NOTHING
                    } else {
                        RESIDUE
                    };
                }
                for m in &not_found {
                    eprintln!("Not found: {m}");
                }
                let rc = items(env, a, v, "Remove files", "disk", ctl);
                return if rc == 0 && (!not_found.is_empty() || !blocked.is_empty()) {
                    RESIDUE
                } else {
                    rc
                };
            }
            let mut r = ops::remove_items(env, "Remove files", "disk", &v, a.mode(), ctl);
            for m in &not_found {
                r.failed.push(ops::Failure {
                    what: m.clone(),
                    why: "not found".into(),
                });
            }
            if a.json {
                print_json(&json!({"report": r, "not_found": not_found, "kept": r.kept}));
                return if !r.failed.is_empty() {
                    FAILED
                } else if !r.kept.is_empty() {
                    RESIDUE
                } else {
                    0
                };
            }
            report(env, &r, a.erase)
        }
        _ => {
            let d = a.folder(env, 0);
            if let Err(c) = open(&d, a.json) {
                return c;
            }
            match disk::scan(env, &d, ctl) {
                Ok(t) => {
                    if a.json {
                        let k: Vec<Value> = t.node.kids.iter().map(|k| json!({"name": k.name.to_string_lossy(), "bytes": k.size, "files": k.files, "folder": k.dir, "unreadable": k.denied_below()})).collect();
                        print_json(
                            &json!({"path": d, "bytes": t.node.size, "files": t.node.files, "items": k}),
                        );
                        return 0;
                    }
                    for k in t.node.kids.iter().take(40) {
                        out!(
                            "{:>9}  {}{}",
                            if k.denied {
                                "unknown".into()
                            } else {
                                human(k.size)
                            },
                            k.name.to_string_lossy(),
                            if k.dir { "/" } else { "" }
                        );
                    }
                    if t.node.small.0 > 0 {
                        out!(
                            "{:>9}  {}",
                            human(t.node.small.1),
                            fsutil::count(t.node.small.0 as usize, "small file")
                        );
                    }
                    out!(
                        "\n{} in {}",
                        human(t.node.size),
                        fsutil::count(t.node.files as usize, "file")
                    );
                    let n = t.node.denied_below();
                    if n > 0 {
                        out!(
                            "{} could not be read, so the real total is higher. See: owl permissions",
                            fsutil::count(n as usize, "folder")
                        );
                    }
                    0
                }
                Err(_) => open(&d, a.json).err().unwrap_or(NOTHING),
            }
        }
    }
}

fn startup_cmd(env: &Env, a: &Args) -> u8 {
    let Some(act) = a.pos.first() else {
        let (v, errors) = startup::list_checked(env);
        if a.json {
            print_json(&json!({"entries": v, "errors": errors}));
            return if errors.is_empty() { 0 } else { RESIDUE };
        }
        if v.is_empty() && errors.is_empty() {
            out!("Nothing starts by itself.");
        }
        let mut last = None;
        for e in &v {
            if last != Some(e.kind) {
                out!(
                    "{}{}",
                    if last.is_some() { "\n" } else { "" },
                    e.kind.title()
                );
                last = Some(e.kind);
            }
            out!("  {:<8} {}   {}", e.status(), e.name, e.label);
            if let Some(b) = &e.broken {
                out!("           {b}");
            }
            if let Some(n) = &e.state_note {
                out!("           State unknown: {n}");
            }
        }
        for err in &errors {
            eprintln!("Not checked: {err}");
        }
        return if errors.is_empty() { 0 } else { RESIDUE };
    };
    let Some(q) = a.pos.get(1) else {
        return usage("Which item? See: owl startup");
    };
    let e = match startup::find(env, q) {
        Ok(e) => e,
        Err(e) => {
            if a.json {
                print_json(&json!({"error": e}));
            } else {
                eprintln!("{e}");
            }
            return NOTHING;
        }
    };
    match act.as_str() {
        "on" => match startup::enable(env, &e) {
            Ok(()) => {
                if a.json {
                    print_json(&json!({"enabled": true, "name": e.name, "label": e.label}));
                } else {
                    out!("{} is on.", e.name);
                }
                0
            }
            Err(w) => {
                if a.json {
                    print_json(&json!({"enabled": false, "name": e.name, "error": w}));
                } else {
                    eprintln!("{w}");
                }
                FAILED
            }
        },
        "off" | "remove" => {
            let login = e.kind == startup::Kind::LoginItem;
            if !a.yes {
                if a.json {
                    print_json(&json!({"preview": true, "action": act, "entry": e}));
                    return 0;
                }
                if login {
                    out!(
                        "This would take {} off the list of apps that open at login. The app stays. Add --yes to do it.",
                        e.name
                    );
                    return 0;
                }
                out!(
                    "This would {} {} ({}). Add --yes to do it.",
                    if act == "off" { "turn off" } else { "remove" },
                    e.name,
                    e.label
                );
                return 0;
            }
            let r = if act == "off" {
                startup::disable(env, &e)
            } else {
                startup::remove(env, &e, a.mode())
            };
            if a.json {
                print_json(&r);
                return code(&r);
            }
            if act == "off" && !login && r.failed.is_empty() && !r.cancelled {
                out!("{} is off.", e.name);
                r.ids.iter().for_each(|i| out!("Undo with: owl undo {i}"));
                return 0;
            }
            report(env, &r, a.erase && !login)
        }
        o => usage(&format!("startup does not know {o}")),
    }
}

fn updates_cmd(env: &Env, a: &Args, ctl: &Ctl) -> u8 {
    let c = updates::candidates(env);
    match a.pos.first().map(String::as_str) {
        None => {
            if a.json {
                print_json(&json!({"hosts": updates::hosts(&c), "apps": c}));
                return 0;
            }
            if c.is_empty() {
                out!("No app has a source of updates that Owl can ask.");
                return 0;
            }
            for x in &c {
                out!(
                    "  {} {}  {}",
                    x.app.name,
                    x.app.version,
                    match &x.source {
                        updates::Source::Homebrew(t) => format!("Homebrew cask {t}"),
                        updates::Source::Sparkle(u) => format!("feed at {}", updates::host(u)),
                    }
                );
            }
            out!(
                "\n\"owl updates check\" would contact: {}",
                updates::hosts(&c).join(", ")
            );
            0
        }
        Some("check" | "install") => {
            let want = a.pos.get(1).map(|s| s.to_lowercase());
            if a.pos[0] == "install" && want.is_none() {
                return usage("Which app?");
            }
            let c: Vec<_> = c
                .into_iter()
                .filter(|x| {
                    want.as_ref().is_none_or(|w| {
                        x.app.name.to_lowercase() == *w || x.app.id.to_lowercase() == *w
                    })
                })
                .collect();
            if c.is_empty() {
                let msg = "No app with a known source of updates matches.";
                if a.json {
                    print_json(&json!({"error": msg}));
                } else {
                    eprintln!("{msg}");
                }
                return NOTHING;
            }
            if !a.json {
                eprintln!("Contacting {}", updates::hosts(&c).join(", "));
            }
            let mut u = updates::check(env, &c, ctl);
            if a.pos[0] == "install" {
                if u.len() > 1 {
                    let msg = "Several apps match. Use the bundle id: owl updates";
                    if a.json {
                        print_json(&json!({"error": msg}));
                    } else {
                        eprintln!("{msg}");
                    }
                    return FAILED;
                }
                let Some(x) = u.first_mut() else {
                    if a.json {
                        print_json(&json!({"error": "cancelled"}));
                    }
                    return FAILED; // stopped
                };
                if let Some(e) = &x.error {
                    if a.json {
                        print_json(&json!({"app": x.app.name, "error": e}));
                    } else {
                        eprintln!("{} could not be checked: {e}", x.app.name);
                    }
                    return FAILED;
                }
                if x.newer.is_none() {
                    if a.json {
                        print_json(
                            &json!({"app": x.app.name, "up_to_date": true, "version": x.app.version}),
                        );
                    } else {
                        out!("{} is up to date.", x.app.name);
                    }
                    return 0;
                }
                let v = x.newer.clone().unwrap_or_default();
                if !a.yes {
                    if a.json {
                        print_json(
                            &json!({"preview": true, "app": x.app.name, "from": x.app.version, "to": v}),
                        );
                    } else {
                        out!(
                            "This would update {} from {} to {v}. Add --yes to do it.",
                            x.app.name,
                            x.app.version
                        );
                    }
                    return 0;
                }
                return match updates::install(env, x) {
                    Ok(s) => {
                        if a.json {
                            print_json(
                                &json!({"installed": true, "app": x.app.name, "version": v, "message": s}),
                            );
                        } else {
                            out!("{s}");
                        }
                        0
                    }
                    Err(e) => {
                        if a.json {
                            print_json(&json!({"installed": false, "app": x.app.name, "error": e}));
                        } else {
                            eprintln!("{e}");
                        }
                        FAILED
                    }
                };
            }
            let code = if u.len() < c.len() || u.iter().any(|x| x.error.is_some()) {
                FAILED
            } else {
                0
            };
            if a.json {
                print_json(&u);
                return code;
            }
            for x in &u {
                match (&x.newer, &x.error) {
                    (Some(v), _) => out!("  {}  {} -> {v}", x.app.name, x.app.version),
                    (_, Some(e)) => out!("  {}  could not be checked: {e}", x.app.name),
                    _ => out!("  {}  up to date ({})", x.app.name, x.app.version),
                }
            }
            code
        }
        Some(o) => usage(&format!("updates does not know {o}")),
    }
}

fn trace_cmd(env: &Env, a: &Args) -> u8 {
    let r = match a.pos.first().map(String::as_str) {
        Some("start") => trace::begin(env).map(|s| {
            if a.json {
                print_json(&json!({"started": true, "seen": s.seen.len()}));
            } else {
                out!(
                    "Recorded {}. Install the app now, open it once, then run: owl trace finish",
                    fsutil::count(s.seen.len(), "item")
                );
            }
        }),
        Some("finish") => trace::finish(env).map(|d| {
            if a.json {
                return print_json(&d);
            }
            for t in &d.apps {
                out!("{} ({})", t.name, t.id);
                t.entries
                    .iter()
                    .for_each(|e| out!("  {}  ({:?}: {})", env.pretty(&e.path), e.how, e.by));
            }
            if d.apps.is_empty() {
                out!(
                    "No new app was installed, so the recording goes on. To discard it: owl trace cancel"
                );
            }
            if !d.unclaimed.is_empty() {
                out!("New, but not tied to an app:");
                d.unclaimed.iter().for_each(|p| out!("  {}", env.pretty(p)));
            }
        }),
        Some("cancel") => trace::cancel(env).map(|()| {
            if a.json {
                print_json(&json!({"cancelled": true}));
            } else {
                out!("Nothing is being recorded.");
            }
        }),
        Some(o @ ("on" | "off")) => {
            let on = o == "on";
            if on && !Settings::load(env).trace {
                trace::start_following(env);
            }
            Settings::update(env, |s| s.trace = on).map(|_| {
                if a.json {
                    print_json(&json!({"trace": on}));
                } else {
                    out!("Install Trace is {o}.{}", if on { " It follows new files while Owl is open, and catches up on what happened in between." } else { "" });
                }
            })
        }
        Some("forget") => match a.pos.get(1) {
            Some(id) if trace::load(env, id).is_some() => trace::forget(env, id).map(|()| {
                if a.json {
                    print_json(&json!({"forgot": id}));
                }
            }),
            _ => Err("No record has this bundle id. See: owl trace list".into()),
        },
        None | Some("list") => {
            let v = trace::all(env);
            if a.json {
                print_json(&v);
            } else {
                out!(
                    "Install Trace is {}.{}",
                    if Settings::load(env).trace {
                        "on"
                    } else {
                        "off"
                    },
                    if trace::pending(env).is_some() {
                        " An installation is being recorded."
                    } else {
                        ""
                    }
                );
                for t in &v {
                    out!("\n{} ({})", t.name, t.id);
                    t.entries
                        .iter()
                        .for_each(|e| out!("  {}  ({:?}: {})", env.pretty(&e.path), e.how, e.by));
                }
            }
            Ok(())
        }
        Some(o) => return usage(&format!("trace does not know {o}")),
    };
    match r {
        Ok(()) => 0,
        Err(e) => {
            if a.json {
                print_json(&json!({"error": e}));
            } else {
                eprintln!("{e}");
            }
            FAILED
        }
    }
}

fn history(env: &Env, a: &Args) -> u8 {
    let v = journal::all(env);
    if a.pos.first().is_some_and(|p| p == "recover") {
        if a.pos.len() != 1 {
            return usage("Use: owl history recover --yes");
        }
        let pending = v.iter().filter(|o| o.unsettled()).count();
        let recovered = if a.yes {
            journal::recover(env)
        } else {
            Vec::new()
        };
        if a.json {
            print_json(&json!({"preview":!a.yes,"pending":pending,"recovered":recovered}));
        } else if !a.yes {
            out!(
                "{pending} interrupted operations. Add --yes to update history and reveal unfinished erases."
            );
        } else {
            out!(
                "Reconciled {} of {pending} interrupted operations.",
                recovered.len()
            );
        }
        return if a.yes && recovered.len() != pending {
            FAILED
        } else {
            0
        };
    }
    if a.pos.first().is_some_and(|p| p == "forget") {
        let Some(o) = a
            .pos
            .get(1)
            .and_then(|i| i.parse().ok())
            .and_then(|i| journal::load(env, i))
        else {
            if a.json {
                print_json(&json!({"error": "Use: owl history forget <id> --yes"}));
                return USAGE;
            }
            return usage("Use: owl history forget <id> --yes");
        };
        if !a.yes {
            if a.json {
                print_json(&json!({"preview": true, "id": o.head.id, "title": o.head.title}));
            } else {
                out!(
                    "This would delete the record of \"{}\". It can then no longer be undone with Owl. Add --yes to do it.",
                    o.head.title
                );
            }
            return 0;
        }
        return match ops::forget(env, o.head.id) {
            Ok(()) => {
                if a.json {
                    print_json(&json!({"forgot": o.head.id}));
                }
                0
            }
            Err(e) => {
                if a.json {
                    print_json(&json!({"error": format!("The record was kept: {e}.")}));
                } else {
                    eprintln!("The record was kept: {e}.");
                }
                FAILED
            }
        };
    }
    if let Some(id) = a.pos.first() {
        let Some(o) = id.parse().ok().and_then(|i| journal::load(env, i)) else {
            if a.json {
                print_json(&json!({"error": format!("There is no operation {id}.")}));
            } else {
                eprintln!("There is no operation {id}.");
            }
            return NOTHING;
        };
        if a.json {
            print_json(&o);
            return 0;
        }
        out!("{}  {}", o.head.title, o.status());
        for (what, why) in &o.kept {
            out!("  Kept: {what}: {why}");
        }
        for r in &o.records {
            let (state, why) = r.outcome();
            out!(
                "  {state:<15}  {}{}",
                r.step.describe(env),
                why.map(|w| format!(": {w}")).unwrap_or_default()
            );
        }
        return 0;
    }
    if a.json {
        print_json(&v);
        return 0;
    }
    if v.is_empty() {
        out!("Nothing has been removed yet.");
    }
    for o in v {
        out!(
            "{}  {}  {}  {}{}",
            o.head.id,
            fsutil::date(o.head.id as i64 / 1000),
            o.head.title,
            o.status(),
            if o.size() > 0 {
                format!(", {}", human(o.size()))
            } else {
                String::new()
            }
        );
    }
    0
}

fn undo(env: &Env, a: &Args, ctl: &Ctl) -> u8 {
    let id = match a.pos.first() {
        Some(s) => s.parse().ok(),
        None => ops::latest_undoable(env).map(|o| o.head.id),
    };
    let Some(id) = id.filter(|i| journal::load(env, *i).is_some()) else {
        if a.json {
            print_json(&json!({"error": "There is nothing to undo."}));
        } else {
            eprintln!("There is nothing to undo.");
        }
        return NOTHING;
    };
    let r = ops::undo(env, id, ctl);
    if a.json {
        print_json(&r);
        return code(&r);
    }
    if r.done > 0 {
        out!("Put back {}.", fsutil::items(r.done, r.bytes));
    }
    report(env, &Report { done: 0, ..r }, false)
}

fn settings(env: &Env, a: &Args) -> u8 {
    let s = match Settings::load_checked(env) {
        Ok(s) => s,
        Err(e) => {
            if a.json {
                print_json(&json!({"error": e}));
            } else {
                eprintln!("{e}");
            }
            return FAILED;
        }
    };
    let (Some(k), v) = (a.pos.first(), a.pos.get(1)) else {
        if a.json {
            print_json(&s);
            return 0;
        }
        out!("appearance    {}   (system, light, dark)", s.appearance);
        out!(
            "menu          {}   (any of {})",
            if s.menu_items.is_empty() {
                "none".into()
            } else {
                s.menu_items.join(",")
            },
            MENU_ITEMS.iter().map(|m| m.0).collect::<Vec<_>>().join(",")
        );
        out!(
            "menu.split    {}   (each reading as an item of its own)",
            if s.menu_split { "on" } else { "off" }
        );
        out!("trace         {}", if s.trace { "on" } else { "off" });
        out!(
            "login         {}",
            if crate::sys::loginitem_self::enabled(env) {
                "on"
            } else {
                "off"
            }
        );
        out!(
            "update.check  {}   ({})",
            if s.update_check.is_empty() {
                "never"
            } else {
                &s.update_check
            },
            EVERY.iter().map(|e| e.0).collect::<Vec<_>>().join(", ")
        );
        out!(
            "update.hour   {}   (0 to 23, or any)",
            s.update_hour.map_or("any".into(), |h| h.to_string())
        );
        out!(
            "update.install {}  (install new versions of Owl without asking)",
            if s.update_install { "on" } else { "off" }
        );
        for (k, t, u, _) in ALERTS {
            if let Some(x) = s.alerts.get(*k) {
                out!(
                    "alert.{k:<12} {}   {t} {} {u}",
                    if x.on { "on " } else { "off" },
                    x.limit
                );
            }
        }
        return 0;
    };
    let Some(v) = v else {
        return usage(&format!("Which value should {k} have?"));
    };
    let flag = match v.as_str() {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    };
    let r = match (k.as_str(), flag) {
        ("appearance", _) if ["system", "light", "dark"].contains(&v.as_str()) => {
            Settings::update(env, |s| s.appearance.clone_from(v)).map(|_| ())
        }
        ("menu", _) => {
            let l: Vec<String> = v
                .split(',')
                .filter(|x| !x.is_empty() && *x != "none")
                .map(str::to_owned)
                .collect();
            if l.iter().any(|x| !MENU_ITEMS.iter().any(|m| m.0 == x)) {
                return usage("Unknown menu bar item");
            }
            Settings::update(env, |s| s.menu_items = l).map(|_| ())
        }
        ("menu.split", Some(on)) => Settings::update(env, |s| s.menu_split = on).map(|_| ()),
        ("trace", Some(on)) => {
            if on && !s.trace {
                trace::start_following(env);
            }
            Settings::update(env, |s| s.trace = on).map(|_| ())
        }
        ("update.check", _) if EVERY.iter().any(|e| e.0 == v) => {
            Settings::update(env, |s| s.update_check.clone_from(v)).map(|_| ())
        }
        ("update.hour", _) if v == "any" || v.parse::<u32>().is_ok_and(|h| h < 24) => {
            Settings::update(env, |s| s.update_hour = v.parse().ok()).map(|_| ())
        }
        ("update.install", Some(on)) => {
            Settings::update(env, |s| s.update_install = on).map(|_| ())
        }
        ("login", Some(on)) => crate::sys::loginitem_self::set(env, on),
        (k, f) => {
            let key = k.strip_prefix("alert.").unwrap_or_default();
            let n = v.parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.0);
            if !s.alerts.contains_key(key) || (f.is_none() && n.is_none()) {
                return usage(&format!("{k} cannot be set to {v}"));
            }
            Settings::update(env, |s| {
                if let Some(x) = s.alerts.get_mut(key) {
                    x.on = f.unwrap_or(true);
                    x.limit = n.unwrap_or(x.limit);
                }
            })
            .map(|_| ())
        }
    };
    match r {
        Ok(()) => {
            if a.json {
                print_json(&json!({"key": k, "value": v}));
            }
            0
        }
        Err(e) => {
            if a.json {
                print_json(&json!({"error": e}));
            } else {
                eprintln!("{e}");
            }
            FAILED
        }
    }
}

fn exclude(env: &Env, a: &Args) -> u8 {
    let r = match (a.pos.first().map(String::as_str), a.pos.get(1)) {
        (None, _) => {
            let v = match Settings::load_checked(env) {
                Ok(s) => s.exclusions,
                Err(e) => {
                    if a.json {
                        print_json(&json!({"error": e}));
                    } else {
                        eprintln!("{e}");
                    }
                    return FAILED;
                }
            };
            if a.json {
                print_json(&v)
            } else {
                v.iter().for_each(|p| out!("{}", env.pretty(p)))
            }
            return 0;
        }
        (Some(action @ ("add" | "remove")), Some(name)) if a.pos.len() == 2 => {
            let path = match Args::path(name) {
                Ok(p) => p,
                Err(e) => return usage(&e),
            };
            let stored = match crate::fdops::stored_path(&path) {
                Ok(p) => p,
                Err(e) if action == "remove" && e.kind() == std::io::ErrorKind::NotFound => {
                    path.clone()
                }
                Err(e) => {
                    if a.json {
                        print_json(&json!({"error": format!("{}: {e}", path.display())}));
                    } else {
                        eprintln!("{}: {e}", path.display());
                    }
                    return if e.kind() == std::io::ErrorKind::NotFound {
                        NOTHING
                    } else {
                        FAILED
                    };
                }
            };
            Settings::update(env, |s| {
                if action == "remove" {
                    s.exclusions.retain(|x| *x != stored && *x != path);
                } else if !s.exclusions.contains(&stored) {
                    s.exclusions.push(stored)
                }
            })
        }
        _ => return usage("Use: owl exclude add <path>, or: owl exclude remove <path>"),
    };
    r.map_or_else(
        |e| {
            if a.json {
                print_json(&json!({"error": e}));
            } else {
                eprintln!("{e}");
            }
            FAILED
        },
        |_| {
            if a.json {
                print_json(&json!({"ok": true}));
            }
            0
        },
    )
}

fn permissions(env: &Env, a: &Args) -> u8 {
    let fda = env.full_disk_access();
    if a.json {
        print_json(&json!({"full_disk_access": fda}));
        return 0;
    }
    if fda {
        out!("Full Disk Access: allowed. Owl can check everything.");
    } else {
        out!(
            "Full Disk Access: not allowed.\nOwl works without it, but cannot look into other apps' containers, Mail, Safari or the Trash, and says so\nwherever that matters. In Terminal the permission belongs to the terminal app, not to Owl.\n\nTo allow it: System Settings > Privacy & Security > Full Disk Access. Then open the terminal app again."
        );
    }
    0
}

fn self_update(env: &Env, a: &Args) -> u8 {
    let fail = |e: &str, rc: u8| {
        if a.json {
            print_json(&json!({"version": selfupdate::VERSION, "error": e}));
        } else {
            eprintln!("{e}");
        }
        rc
    };
    let found = match selfupdate::check(env) {
        Ok(f) => f,
        Err(e) => return fail(&e, FAILED),
    };
    let Some(r) = found else {
        if a.json {
            print_json(&json!({"version": selfupdate::VERSION, "newer": null, "updated": false}));
        } else {
            out!("Owl {} is the latest version.", selfupdate::VERSION);
        }
        return 0;
    };
    if !a.yes {
        if a.json {
            print_json(&json!({"version": selfupdate::VERSION, "newer": r, "updated": false}));
        } else {
            out!(
                "Owl {} is available, you have {}. It needs macOS {} or later. Add --yes to install it.",
                r.version,
                selfupdate::VERSION,
                r.min_macos
            );
        }
        return 0;
    }
    let app = match selfupdate::place(env) {
        Ok(p) => p,
        Err(e) => return fail(&e, DENIED),
    };
    // The app that is open would go on running the old version from a place that is gone.
    let was_open = !crate::running::Running::scan(env)
        .pids_in(&app)
        .iter()
        .all(|p| *p == std::process::id() as i32);
    if was_open && !crate::running::quit_others(env, &app, Duration::from_secs(8)).is_empty() {
        return fail("Owl is still open. Quit it first", FAILED);
    }
    let done = selfupdate::install(env, &r, was_open);
    if was_open {
        // Whatever came of it, the app is there again.
        let _ = selfupdate::reopen(&app);
    }
    match done {
        Ok(_) => {
            if a.json {
                print_json(&json!({"version": r.version, "newer": null, "updated": true}));
            } else {
                out!("Owl is now version {}.", r.version);
            }
            0
        }
        Err(e) => fail(&format!("Owl was not updated: {e}"), FAILED),
    }
}

fn self_uninstall(env: &Env, a: &Args) -> u8 {
    let p = selfremove::plan(env);
    if !a.yes {
        if a.json {
            print_json(&p);
            return 0;
        }
        out!("This would remove Owl and everything it keeps:");
        p.paths.iter().for_each(|x| out!("  {}", env.pretty(x)));
        if p.vault {
            out!("  the vault with recoverable system files (asks for an administrator password)");
        }
        if p.login_item {
            out!("  the login item");
        }
        out!("  Owl's privacy permissions");
        if p.undoable > 0 {
            out!(
                "\n{} can still be undone. That is lost with Owl. Files already in the Trash stay there.",
                fsutil::count(p.undoable, "operation")
            );
        }
        out!(
            "\nAdd --yes{} to do it.",
            if p.vault || p.undoable > 0 {
                " --erase"
            } else {
                ""
            }
        );
        return 0;
    }
    if (p.vault || p.undoable > 0) && !a.erase {
        let msg = format!(
            "Self-uninstall would permanently remove {} and cannot be undone. Add --yes --erase to confirm.",
            match (p.vault, p.undoable) {
                (true, 0) => "Owl's vault".to_owned(),
                (false, n) => format!("undo history for {}", fsutil::count(n, "operation")),
                (true, n) => format!(
                    "Owl's vault and undo history for {}",
                    fsutil::count(n, "operation")
                ),
            }
        );
        if a.json {
            print_json(&json!({"error": msg, "vault": p.vault, "undoable": p.undoable}));
        } else {
            eprintln!("{msg}");
        }
        return 2;
    }
    match selfremove::run(env) {
        Ok(r) if r.left.is_empty() && r.unchecked.is_empty() => {
            if a.json {
                print_json(&json!({"removed": true, "left": r.left, "unchecked": r.unchecked}));
            } else {
                out!("Owl was removed. Nothing is left.");
            }
            0
        }
        Ok(r) => {
            if a.json {
                print_json(
                    &json!({"removed": r.left.is_empty(), "left": r.left, "unchecked": r.unchecked}),
                );
            } else {
                for l in &r.left {
                    out!("Left: {}: {}. {}.", l.what, l.why, l.action);
                }
                for l in &r.unchecked {
                    out!("Not checked: {}: {}. {}.", l.what, l.why, l.action);
                }
            }
            RESIDUE
        }
        Err(e) => {
            if a.json {
                print_json(&json!({"error": e}));
            } else {
                eprintln!("Owl was not removed: {e}");
            }
            DENIED
        }
    }
}

fn optimize(env: &Env, a: &Args, ctl: &Ctl) -> u8 {
    if !a.json {
        eprintln!("Watching this Mac for ten seconds");
    }
    let Some(facts) = health::gather(env, ctl) else {
        return 130;
    };
    let v = health::judge(&facts);
    // Only what is chosen from the start. The rest is for the user to name, one by one.
    let fixes: Vec<health::Fix> = v
        .findings
        .iter()
        .flat_map(|f| &f.choices)
        .filter(|c| c.on)
        .map(|c| c.fix.clone())
        .collect();
    if a.yes {
        if fixes.is_empty() {
            if a.json {
                print_json(&json!({"verdict": v, "outcome": health::Outcome::default()}));
            } else {
                out!("There is nothing Owl can do without your choice. See: owl optimize");
            }
            return NOTHING;
        }
        let o = health::apply(env, &fixes, ctl);
        if a.json {
            print_json(&json!({"verdict": v, "outcome": o}));
        } else {
            out!("{} done", fsutil::count(o.done, "change"));
            o.failed
                .iter()
                .for_each(|x| eprintln!("  {}: {}", x.what, x.why));
            o.ids.iter().for_each(|i| out!("Undo with: owl undo {i}"));
        }
        return if o.failed.is_empty() { 0 } else { FAILED };
    }
    if a.json {
        print_json(&json!({"facts": facts, "verdict": v, "preview": true}));
        return 0;
    }
    out!("{}", v.title());
    for f in &v.findings {
        out!(
            "\n{} {}\n  {}\n  {}",
            match f.level {
                health::Level::Act => "!",
                health::Level::Look => "-",
                health::Level::Wait => "~",
            },
            f.title,
            f.proof,
            f.advice
        );
        for c in &f.choices {
            let how = match &c.fix {
                health::Fix::Quit(g) => format!("owl quit \"{}\" --yes", g.name),
                health::Fix::TurnOff(e) => format!("owl startup off \"{}\" --yes", e.label),
                health::Fix::Remove(e) => format!("owl startup remove \"{}\" --yes", e.label),
            };
            out!("    {} ({}): {how}", c.what, c.detail);
        }
    }
    out!("\nIn good order");
    for f in &v.fine {
        out!("  {:<10} {}", f.title, f.reading);
    }
    for u in &v.unchecked {
        eprintln!("Not checked: {u}");
    }
    if !fixes.is_empty() {
        out!(
            "\nAdd --yes to remove {} whose program is gone. You can undo it.",
            fsutil::count(fixes.len(), "startup item")
        );
    }
    0
}

fn maintenance_cmd(env: &Env, a: &Args, ctl: &Ctl) -> u8 {
    let Some(k) = a.pos.first() else {
        if a.json {
            print_json(&maintenance::TASKS.iter().map(|t| json!({"key": t.key, "title": t.title, "when": t.when, "effect": t.effect, "administrator": t.root})).collect::<Vec<_>>());
            return 0;
        }
        for t in maintenance::TASKS {
            out!(
                "{:<15} {}{}\n                Use when: {}\n                Effect: {}",
                t.key,
                t.title,
                if t.root { " (administrator)" } else { "" },
                t.when,
                t.effect
            );
        }
        out!("\nRun one with: owl maintenance <task> --yes");
        return 0;
    };
    let Some(t) = maintenance::TASKS.iter().find(|t| t.key == k) else {
        return usage(&format!("There is no task {k}. See: owl maintenance"));
    };
    let permanent = matches!(
        t.task,
        maintenance::Task::Snapshots | maintenance::Task::Icons
    );
    if !a.yes {
        if a.json {
            print_json(
                &json!({"preview": true, "task": t.key, "title": t.title, "effect": t.effect, "erase": permanent}),
            );
        } else {
            out!(
                "{}\n{}\nAdd --yes{} to do it.",
                t.title,
                t.effect,
                if permanent { " --erase" } else { "" }
            );
        }
        return 0;
    }
    if permanent && !a.erase {
        let msg = format!(
            "{} deletes data permanently. Add --yes --erase to confirm.",
            t.title
        );
        if a.json {
            print_json(&json!({"error": msg}));
        } else {
            eprintln!("{msg}");
        }
        return USAGE;
    }
    match maintenance::run(env, t.task, ctl) {
        Ok(s) => {
            if a.json {
                print_json(&json!({"task": t.key, "message": s}));
            } else {
                out!("{s}");
            }
            0
        }
        Err(e) => {
            if a.json {
                print_json(&json!({"task": t.key, "error": e}));
            } else {
                eprintln!("{e}");
            }
            FAILED
        }
    }
}

pub fn run(args: &[String]) -> u8 {
    let (cmd, rest) = (args[0].as_str(), &args[1..]);
    if matches!(cmd, "help" | "-h" | "--help") || rest.iter().any(|a| a == "--help" || a == "-h") {
        out!("{HELP}");
        return 0;
    }
    if matches!(cmd, "--version" | "-V" | "version") {
        out!("owl {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }
    let a = match parse(rest) {
        Ok(a) => a,
        Err(e) => return usage(&e),
    };
    if (matches!(cmd, "disk" | "projects" | "uninstall" | "reset" | "exclude")
        && a.pos.iter().any(|s| s.trim().is_empty()))
        || a.include
            .iter()
            .chain(&a.exclude)
            .any(|s| s.trim().is_empty())
    {
        return usage("A name or path cannot be empty");
    }
    if a.erase
        && !a.yes
        && !matches!(
            cmd,
            "uninstall"
                | "reset"
                | "clean"
                | "leftovers"
                | "projects"
                | "disk"
                | "startup"
                | "vault"
        )
    {
        return usage(&format!("--erase does not apply to {cmd}"));
    }
    let env = &Env::current();
    let ctl = &Ctl::default();
    interruptible(ctl);
    match cmd {
        "apps" => {
            let v = identity::with_sizes(identity::installed(env));
            if a.json {
                print_json(&v);
            } else {
                v.iter().for_each(|x| {
                    out!(
                        "{:>9}  {}  {}  ({})",
                        human(x.size),
                        x.name,
                        x.version,
                        x.id
                    )
                });
            }
            0
        }
        "uninstall" => uninstall_cmd(env, &a, false, ctl),
        "reset" => uninstall_cmd(env, &a, true, ctl),
        "leftovers" => {
            let found = crate::find::leftovers(env, ctl);
            if let Some(n) = found.notice(env) {
                eprintln!("Note: {n}");
            }
            items(env, &a, found.items, "Remove leftovers", "leftovers", ctl)
        }
        "clean" => clean_cmd(env, &a, ctl),
        "projects" => {
            let root = a.pos.first().map(|_| a.folder(env, 0));
            if let Some(Err(c)) = root.as_deref().map(|r| open(r, a.json)) {
                return c;
            }
            let (mut v, unread) = purge::scan_checked(env, root, ctl);
            if let Err(e) = a.choose(&mut v) {
                if a.json {
                    print_json(&json!({"error": e}));
                    return USAGE;
                }
                return usage(&e);
            }
            if !a.json {
                for u in &unread {
                    eprintln!("Not checked: {}", env.pretty(u));
                }
            }
            if a.json && !a.yes {
                print_json(&json!({"preview": true, "items": v, "unread": unread}));
                return if unread.is_empty() { 0 } else { RESIDUE };
            }
            if a.json && a.yes {
                if !v.iter().any(Item::active) {
                    print_json(&json!({"report": Report::default(), "unread": unread}));
                    return if unread.is_empty() { NOTHING } else { RESIDUE };
                }
                let r = ops::remove_items(env, "Clean projects", "projects", &v, a.mode(), ctl);
                print_json(&json!({"report": r, "unread": unread}));
                let c = code(&r);
                return if c == 0 && !unread.is_empty() {
                    RESIDUE
                } else {
                    c
                };
            }
            let rc = items(env, &a, v, "Clean projects", "projects", ctl);
            if rc == 0 && !unread.is_empty() {
                RESIDUE
            } else {
                rc
            }
        }
        "disk" => disk_cmd(env, &a, ctl),
        "status" => status(env, &a, ctl),
        "processes" => processes(env, &a),
        "quit" => quit(env, &a),
        "startup" => startup_cmd(env, &a),
        "maintenance" => maintenance_cmd(env, &a, ctl),
        "optimize" => optimize(env, &a, ctl),
        "updates" => updates_cmd(env, &a, ctl),
        "trace" => trace_cmd(env, &a),
        "history" => history(env, &a),
        "undo" => undo(env, &a, ctl),
        "vault" => {
            if a.pos.first().map(String::as_str) != Some("delete") {
                return usage("Use: owl vault delete [id] --erase --yes");
            }
            if !ops::has_vault(env) {
                if a.json {
                    print_json(&json!({"empty": true}));
                } else {
                    out!("The vault is empty.");
                }
                return 0;
            }
            if !(a.yes && a.erase) {
                if a.json {
                    print_json(
                        &json!({"preview": true, "empty": false, "needs": ["--erase", "--yes"]}),
                    );
                } else {
                    out!(
                        "This would delete protected copies for good, so those operations can no longer be undone. Add --erase --yes to do it."
                    );
                }
                return 0;
            }
            let id = a.pos.get(1).map(|s| s.parse::<u64>());
            let b = match id {
                Some(Ok(i)) => Some(vec![i]),
                Some(Err(_)) => return usage("the id is a number from owl history"),
                None => None,
            };
            match ops::drop_vault(env, b) {
                Ok(()) => {
                    if a.json {
                        print_json(&json!({"deleted": true}));
                    }
                    0
                }
                Err(e) => {
                    if a.json {
                        print_json(&json!({"deleted": false, "error": e}));
                    } else {
                        eprintln!("{e}");
                    }
                    DENIED
                }
            }
        }
        "exclude" => exclude(env, &a),
        "settings" => settings(env, &a),
        "permissions" => permissions(env, &a),
        "self-update" => self_update(env, &a),
        "self-uninstall" => self_uninstall(env, &a),
        "make-icon" if a.pos.len() == 1 => {
            match crate::icon::write_iconset(std::path::Path::new(&a.pos[0])) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("{e}");
                    FAILED
                }
            }
        }
        x => usage(&format!("There is no command {x}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn options() {
        let p = |s: &str| parse(&s.split(' ').map(str::to_owned).collect::<Vec<_>>());
        let a = p("Foo --yes --erase --include /a --min 1.5GB").unwrap();
        assert!(a.yes && a.erase && a.include == ["/a"] && a.min == Some(1_500_000_000));
        assert_eq!(p("-- --yes").unwrap().pos, ["--yes"]);
        assert!(!p("-- --yes").unwrap().yes);
        for bad in ["--ye", "--include", "--min x", "--older x"] {
            assert!(p(bad).is_err(), "{bad}");
        }
        assert_eq!(
            (
                bytes("10"),
                bytes("2k"),
                bytes("3 MB"),
                bytes("-1"),
                bytes("x")
            ),
            (Some(10), Some(2000), Some(3_000_000), None, None)
        );
    }
}
