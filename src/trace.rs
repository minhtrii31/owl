//! Install Trace: watching what an installation, and later the app, creates.
//!
//! A snapshot of the relevant locations is taken before an installation and
//! compared afterwards. While following is on, file system events are matched
//! to the process that has the file open for writing. What cannot be tied to one app by
//! something stronger than timing is kept as a hint for review, not as proof.
use crate::env::Env;
use crate::find::{Verdict, claimed, claims, copy, judge, named_inside, shared_folder};
use crate::fsutil::{self, FileId, Kind, name};
use crate::identity::{self, Identity, Other};
use crate::item::{Certainty, Item};
use crate::places::{self, HOME, SYSTEM};
use crate::safety::{Guard, Scope, is_app, is_apple};
use crate::sys::{fsevents, proc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum How {
    /// A process of the app was writing the file when it was new.
    Observed,
    /// Its name or contents identify the app.
    Named,
    /// Created by the same software, according to the id macOS stamps on files.
    SameSoftware,
    /// It appeared while the app was being installed; nothing else ties it to the app.
    Timing,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Trace {
    pub path: PathBuf,
    pub how: How,
    pub at: i64,
    pub by: String,
    #[serde(default)]
    pub id: Option<FileId>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AppTrace {
    pub id: String,
    pub name: String,
    pub app: PathBuf,
    pub started: i64,
    pub entries: Vec<Trace>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub at: i64,
    /// Everything present at trackable depth.
    pub seen: BTreeSet<PathBuf>,
    pub apps: BTreeMap<PathBuf, String>,
}

fn dir(env: &Env) -> PathBuf {
    env.data.join("trace")
}

fn write<T: Serialize>(p: &Path, v: &T) -> Result<(), String> {
    crate::settings::storage::replace(p, &serde_json::to_vec(v).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())
}

fn read<T: for<'a> Deserialize<'a>>(p: &Path) -> Option<T> {
    serde_json::from_slice(&crate::settings::storage::read(p).ok()?).ok()
}

/// The folders whose children are tracked, with depth.
pub fn roots(env: &Env) -> Vec<(PathBuf, u8)> {
    let mut v: Vec<(PathBuf, u8)> = HOME
        .iter()
        .map(|p| (env.h(p.dir), p.depth))
        .chain(SYSTEM.iter().map(|p| (env.s(p.dir), p.depth)))
        .collect();
    v.extend([
        (env.home.clone(), 1),
        (env.h("Library"), 1),
        (env.s("Library"), 1),
    ]);
    if let Some(f) = env.var_folder() {
        v.extend(["C", "T", "0"].map(|d| (f.join(d), 1)));
    }
    v
}

/// Everything at trackable depth right now.
fn present(env: &Env) -> BTreeSet<PathBuf> {
    present_in(&roots(env))
}

fn present_in(roots: &[(PathBuf, u8)]) -> BTreeSet<PathBuf> {
    let mut seen = BTreeSet::new();
    for (base, depth) in roots {
        let depth = *depth;
        for e in fsutil::read_dir(base).unwrap_or_default() {
            let p = base.join(&e.name);
            if depth == 2 && e.kind == Kind::Dir && !is_apple(&e.name.to_string_lossy()) {
                seen.extend(fsutil::list(&p));
            }
            seen.insert(p);
        }
    }
    seen
}

fn snapshot(env: &Env) -> Snapshot {
    let mut s = Snapshot {
        at: fsutil::now(),
        seen: present(env),
        ..Default::default()
    };
    for b in identity::bundles(env) {
        if let Some(a) = identity::app_at(&b) {
            s.apps.insert(b, a.id);
        }
    }
    s
}

/// Records the state before an installation.
pub fn begin(env: &Env) -> Result<Snapshot, String> {
    if pending(env).is_some() {
        return Err("An installation is already being recorded. Finish or cancel it first".into());
    }
    let s = snapshot(env);
    write(&dir(env).join("before.json"), &s)?;
    Ok(s)
}

pub fn pending(env: &Env) -> Option<Snapshot> {
    read(&dir(env).join("before.json"))
}

pub fn cancel(env: &Env) -> Result<(), String> {
    let p = dir(env).join("before.json");
    match std::fs::remove_file(&p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("could not discard recording: {e}")),
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Diff {
    pub apps: Vec<AppTrace>,
    /// New files that could not be tied to a newly installed app.
    pub unclaimed: Vec<PathBuf>,
}

/// Compares with the state before and files new items under the apps that arrived.
/// While none has arrived the recording goes on.
pub fn finish(env: &Env) -> Result<Diff, String> {
    let before =
        pending(env).ok_or("No installation is being recorded. Start with: owl trace start")?;
    let after = snapshot(env);
    let new_apps: Vec<PathBuf> = after
        .apps
        .iter()
        .filter(|(p, id)| before.apps.get(*p) != Some(id) && !is_apple(id))
        .map(|(p, _)| p.clone())
        .collect();
    let mut fresh: Vec<PathBuf> = after
        .seen
        .iter()
        .filter(|p| !before.seen.contains(*p) && !new_apps.contains(p) && !is_app_folder(env, p))
        .cloned()
        .collect();
    // A new folder stands for everything inside it, unless it is a place many apps share.
    let shared = roots(env);
    fresh.retain(|p| !shared.iter().any(|(r, _)| r.starts_with(p)));
    fresh.sort();
    fresh.dedup_by(|b, a| b.starts_with(&*a));
    let d = attribute(env, &new_apps, &fresh, before.at);
    for t in &d.apps {
        merge(env, t)?;
    }
    if !d.apps.is_empty() {
        cancel(env)?;
    }
    Ok(d)
}

/// Can something at trackable depth in this place have changed when anything in `p` may have?
fn affects((base, depth): &(PathBuf, u8), p: &Path) -> bool {
    base.starts_with(p)
        || (p.strip_prefix(base)).is_ok_and(|r| r.components().count() <= usize::from(*depth))
}

/// The folders in home where something is tracked, besides the hidden ones.
fn tracked_in_home() -> HashSet<&'static OsStr> {
    (HOME.iter().map(|p| p.dir))
        .chain(["Library", "Applications"])
        .filter_map(|d| Path::new(d).iter().next())
        .collect()
}

fn is_app_folder(env: &Env, p: &Path) -> bool {
    p.starts_with(env.s("Applications")) || p.starts_with(env.h("Applications"))
}

fn trackable(env: &Env, p: &Path) -> bool {
    let n = name(p);
    !is_apple(&n) && !n.starts_with(".owl-") && Guard::new(env).check(p, Scope::Uninstall).is_ok()
}

fn attribute(env: &Env, new_apps: &[PathBuf], fresh: &[PathBuf], since: i64) -> Diff {
    let ids: Vec<Identity> = new_apps
        .iter()
        .filter_map(|p| Identity::of(env, p))
        .collect();
    let others = identity::others(env, new_apps);
    let mut apps: Vec<AppTrace> = ids
        .iter()
        .map(|i| AppTrace {
            id: i.app.id.clone(),
            name: i.app.name.clone(),
            app: i.app.path.clone(),
            started: since,
            entries: vec![],
        })
        .collect();
    let marks: Vec<Option<u64>> = ids
        .iter()
        .map(|i| crate::find::provenance(env, i, &others).map(|p| p.0))
        .collect();
    let mut unclaimed = Vec::new();
    let fresh: Vec<&Path> = fresh
        .iter()
        .map(PathBuf::as_path)
        .filter(|p| trackable(env, p))
        .collect();
    let writers = writers(&fresh);
    for p in fresh {
        let n = name(p);
        let mut best: Option<(usize, How, String)> = None;
        for (k, id) in ids.iter().enumerate() {
            let how = match judge(&n, id, &others) {
                Some(Verdict::Shared(_)) => None,
                Some(Verdict::Mine(Certainty::Certain, w)) => Some((How::Named, w)),
                v => {
                    let writer = writers.get(p).filter(|w| w.starts_with(&id.app.path));
                    let same = marks[k].is_some() && fsutil::provenance(p) == marks[k];
                    match (writer, same, v) {
                        (Some(w), ..) => Some((How::Observed, name(w))),
                        (_, true, _) => Some((How::SameSoftware, "macOS provenance id".into())),
                        (_, _, Some(Verdict::Mine(_, w))) => Some((How::Named, w)),
                        // With exactly one new app, timing at least says who to ask about.
                        _ if ids.len() == 1 && !others.iter().any(|o| claims(&n, o)) => {
                            Some((How::Timing, "appeared during the installation".into()))
                        }
                        _ => None,
                    }
                }
            };
            if let Some((h, by)) = how
                && best.as_ref().is_none_or(|b| h < b.1)
            {
                best = Some((k, h, by));
            }
        }
        match best {
            Some((k, how, by)) => apps[k].entries.push(Trace {
                path: p.into(),
                how,
                at: fsutil::now(),
                by,
                id: FileId::of(p),
            }),
            None => unclaimed.push(p.into()),
        }
    }
    Diff { apps, unclaimed }
}

/// The app whose process is writing a file right now, for each file where exactly one does.
fn writers(files: &[&Path]) -> HashMap<PathBuf, PathBuf> {
    if files.is_empty() {
        return HashMap::new();
    }
    #[cfg(test)]
    QUESTIONS.with(|q| q.set(q.get() + 1));
    let mut apps: HashMap<i32, Option<PathBuf>> = HashMap::new();
    let mut found: HashMap<PathBuf, BTreeSet<PathBuf>> = HashMap::new();
    for (i, pid) in proc::writing(files) {
        if pid == std::process::id() as i32 {
            continue;
        }
        let app = apps.entry(pid).or_insert_with(|| {
            let e = proc::path(pid)?;
            e.ancestors()
                .filter(|a| is_app(a))
                .last()
                .map(Path::to_path_buf)
        });
        if let Some(a) = app {
            found.entry(files[i].into()).or_default().insert(a.clone());
        }
    }
    found
        .into_iter()
        .filter(|(_, apps)| apps.len() == 1)
        .filter_map(|(p, mut apps)| apps.pop_first().map(|a| (p, a)))
        .collect()
}

#[cfg(test)]
thread_local! {
    /// How often this thread has asked every process for its files.
    pub static QUESTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn file(env: &Env, id: &str) -> PathBuf {
    let safe: String = id
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir(env)
        .join("apps")
        .join(format!("{}.json", safe.to_lowercase()))
}

pub fn load(env: &Env, id: &str) -> Option<AppTrace> {
    read(&file(env, id))
}

pub fn all(env: &Env) -> Vec<AppTrace> {
    let mut v: Vec<AppTrace> = fsutil::list(&dir(env).join("apps"))
        .iter()
        .filter(|p| fsutil::ext(p) == "json")
        .filter_map(|p| read(p))
        .collect();
    v.sort_by_key(|t| std::cmp::Reverse(t.started));
    v
}

pub fn forget(env: &Env, id: &str) -> Result<(), String> {
    let p = file(env, id);
    match std::fs::remove_file(&p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("could not remove trace record: {e}")),
    }
}

/// The record in the form the history of an uninstall keeps, for an undo.
pub fn saved(env: &Env, id: &str) -> Option<serde_json::Value> {
    serde_json::to_value(load(env, id)?).ok()
}

/// Brings back a record from the history, if its app is there again.
pub fn put_back(env: &Env, saved: &serde_json::Value) -> Result<(), String> {
    let t: AppTrace = serde_json::from_value(saved.clone()).map_err(|e| e.to_string())?;
    if fsutil::exists(&t.app) {
        merge(env, &t)?;
    }
    Ok(())
}

fn merge(env: &Env, t: &AppTrace) -> Result<(), String> {
    let old = load(env, &t.id);
    let mut changed = old.as_ref().is_none_or(|o| o.app != t.app);
    let mut cur = old.unwrap_or_else(|| AppTrace {
        entries: vec![],
        ..t.clone()
    });
    cur.app.clone_from(&t.app);
    for e in &t.entries {
        match cur.entries.iter_mut().find(|x| x.path == e.path) {
            Some(x) if e.how < x.how => *x = e.clone(),
            Some(_) => continue,
            None => cur.entries.push(e.clone()),
        }
        changed = true;
    }
    if changed {
        write(&file(env, &t.id), &cur)?;
    }
    Ok(())
}

/// Records of the other apps that stay, also where an app was moved or renamed since. An app that
/// leaves together with this one is no rival.
pub fn rivals(env: &Env, id: &Identity, others: &[Other]) -> Vec<AppTrace> {
    let mut here: Option<Vec<PathBuf>> = None;
    all(env)
        .into_iter()
        .filter(|r| !r.id.eq_ignore_ascii_case(&id.app.id))
        .filter(|r| {
            (others.iter()).any(|o| o.path == r.app || o.id.eq_ignore_ascii_case(&r.id))
                || fsutil::exists(&r.app)
                    && !here
                        .get_or_insert_with(|| identity::bundles(env))
                        .contains(&r.app)
        })
        .collect()
}

/// Another app was seen writing this or something inside it, which a sure sign of this app's
/// ownership does not outweigh.
pub fn rival_inside(p: &Path, rivals: &[AppTrace]) -> Option<String> {
    rivals
        .iter()
        .find(|r| {
            r.entries
                .iter()
                .any(|x| x.how != How::Timing && x.path.starts_with(p))
        })
        .map(|r| format!("{} uses it too", r.name))
}

/// Why this is not only the app's: another app was seen writing it, around it or inside it. That it
/// appeared while another app was being installed counts only against a claim that is no better.
pub fn rival(p: &Path, rivals: &[AppTrace], timed: bool) -> Option<String> {
    rivals
        .iter()
        .find(|r| {
            r.entries.iter().any(|x| {
                timed && x.path == p
                    || x.how != How::Timing && (p.starts_with(&x.path) || x.path.starts_with(p))
            })
        })
        .map(|r| format!("{} uses it too", r.name))
}

/// What this app is known to have written, by more than the time.
pub fn written(env: &Env, id: &Identity) -> Vec<PathBuf> {
    let entries = load(env, &id.app.id).map(|t| t.entries).unwrap_or_default();
    (entries.into_iter())
        .filter(|e| e.how != How::Timing)
        .map(|e| e.path)
        .collect()
}

/// What this app was seen writing, as far as that is still what lies there.
pub fn seen(env: &Env, id: &Identity) -> Vec<PathBuf> {
    let entries = load(env, &id.app.id).map(|t| t.entries).unwrap_or_default();
    (entries.into_iter())
        .filter(|e| e.how == How::Observed && proven(env, e, id))
        .map(|e| e.path)
        .collect()
}

/// What was recorded for this app, as uninstall items.
pub fn evidence(env: &Env, id: &Identity, others: &[Other]) -> Vec<Item> {
    let Some(t) = load(env, &id.app.id) else {
        return Vec::new();
    };
    let rivals = rivals(env, id, others);
    let arrivals = [fsutil::added(&t.app), Some(t.started)];
    t.entries
        .iter()
        .filter(|e| fsutil::exists(&e.path))
        .filter(|e| e.how != How::Timing || came_with(&e.path, &arrivals))
        .filter_map(|e| {
            let (c, why) = match e.how {
                How::Observed => (
                    if proven(env, e, id) {
                        Certainty::Certain
                    } else {
                        Certainty::Likely
                    },
                    format!("Install Trace saw {} write it", e.by),
                ),
                How::Named => (
                    match judge(&name(&e.path), id, others) {
                        Some(Verdict::Mine(Certainty::Certain, _)) => Certainty::Certain,
                        _ => Certainty::Likely,
                    },
                    format!("recorded by Install Trace: {}", e.by),
                ),
                How::SameSoftware => (
                    Certainty::Likely,
                    "Install Trace: created by the same software as the app".into(),
                ),
                How::Timing => (
                    Certainty::Possible,
                    "Install Trace: appeared while the app was being installed".into(),
                ),
            };
            let what = places::kind(env, &e.path).unwrap_or("Recorded file");
            let mut i = Item::new(e.path.clone(), what, why, Scope::Uninstall).sure(c);
            let verdict = judge(&name(&e.path), id, others);
            let unnamed = verdict.is_none();
            i.blocked = match verdict {
                Some(Verdict::Shared(w)) => Some(w),
                Some(Verdict::Mine(Certainty::Certain, _)) => rival_inside(&e.path, &rivals),
                // A folder with another app's name holds that app's files, whoever wrote them.
                _ => rival(&e.path, &rivals, e.how == How::Timing)
                    .or_else(|| claimed(env, &e.path, others))
                    .or_else(|| shared_folder(&e.path, id, others))
                    .or_else(|| named_inside(&e.path, others).filter(|_| unnamed))
                    .or_else(|| copy(id, others)),
            };
            i.selected = c == Certainty::Certain && i.blocked.is_none();
            i.by_hand = e.how == How::Timing;
            // Time alone says nothing about a file that is known to be another app's.
            (e.how != How::Timing || i.blocked.is_none()).then_some(i)
        })
        .collect()
}

/// Did this arrive around the time the app did? Records may hold files that came much later.
fn came_with(p: &Path, arrivals: &[Option<i64>]) -> bool {
    fsutil::added(p).is_some_and(|a| {
        arrivals
            .iter()
            .flatten()
            .any(|t| a.abs_diff(*t) <= INSTALL_WINDOW as u64)
    })
}

/// Is having been seen writing this enough to remove it with the app?
fn proven(env: &Env, e: &Trace, _id: &Identity) -> bool {
    if e.at <= 0 || e.id.is_none() || FileId::of(&e.path) != e.id {
        return false;
    }
    // Something else may have been put in its place since; missing arrival time is not proof.
    let Some(t) = fsutil::added(&e.path) else {
        return false;
    };
    let same = t <= e.at + 60;
    // Settings of command-line tools outlive the app that happened to run the tool.
    let tool = e.path.starts_with(&env.home) && !e.path.starts_with(env.h("Library"));
    same && !tool
}

/// Follows new files while the feature is on.
pub struct Follower {
    env: Env,
    roots: Vec<(PathBuf, u8)>,
    in_home: HashSet<&'static OsStr>,
    state: Mutex<Follow>,
}

struct Follow {
    /// What was there before, or has been dealt with.
    known: BTreeSet<PathBuf>,
    apps: HashMap<PathBuf, Option<(String, String)>>,
    /// Filed under an app by time alone. Its writer may still show up.
    timed: HashSet<PathBuf>,
    /// New items whose writer was asked for.
    asked: HashMap<PathBuf, Asked>,
    /// Apps that arrived, with the time.
    recent: Vec<(PathBuf, i64)>,
    event: u64,
    saved: Instant,
    dirty: bool,
    /// Was Owl's data folder there? When it goes, Owl was removed, and nothing may be written again.
    home: bool,
}

/// When the writer of a new item was first asked for, and when it may be asked for again.
struct Asked {
    first: i64,
    next: i64,
}

impl Asked {
    fn new(now: i64) -> Self {
        Self {
            first: now,
            next: now,
        }
    }

    /// Is it time to ask? The longer an item stays without a known writer, the longer the
    /// pauses, so a file that changes all the time is not asked about all the time.
    fn due(&mut self, now: i64) -> bool {
        let due = now >= self.next;
        if due {
            self.next = now + (now - self.first).max(2);
        }
        due
    }
}

/// Files that appear this many seconds after an app may belong to its installation.
const INSTALL_WINDOW: i64 = 600;
/// How often the progress is saved. After a crash, events since then are simply seen again.
const SAVE: Duration = Duration::from_secs(60);

fn known_file(env: &Env) -> PathBuf {
    dir(env).join("known.json")
}

fn event_file(env: &Env) -> PathBuf {
    dir(env).join("event.json")
}

impl Follow {
    fn removed(&self, env: &Env) -> bool {
        self.home && !fsutil::exists(&env.data)
    }

    fn save(&mut self, env: &Env) -> Result<(), String> {
        if self.removed(env) {
            return Ok(());
        }
        // What is known goes first: an event seen twice does no harm, one never seen would.
        if self.dirty {
            write(&known_file(env), &self.known)?;
            self.dirty = false;
        }
        write(&event_file(env), &self.event)?;
        self.home = true;
        self.saved = Instant::now();
        Ok(())
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        if let Ok(s) = self.state.get_mut() {
            let _ = s.save(&self.env);
        }
    }
}

impl Follower {
    pub fn new(env: &Env) -> Self {
        let past = read(&known_file(env)).zip(read(&event_file(env)));
        let (known, event) = past.unwrap_or_else(|| (present(env), fsevents::now()));
        Self {
            env: env.clone(),
            roots: roots(env),
            in_home: tracked_in_home(),
            state: Mutex::new(Follow {
                known,
                apps: HashMap::new(),
                timed: HashSet::new(),
                asked: HashMap::new(),
                recent: vec![],
                event,
                saved: Instant::now(),
                dirty: true,
                home: fsutil::exists(&env.data),
            }),
        }
    }

    /// Starts watching. Events from while Owl was not running are replayed.
    pub fn watch(self: std::sync::Arc<Self>) -> Option<fsevents::Watcher> {
        let env = self.env.clone();
        let since = self.state.lock().ok()?.event;
        let dirs = [
            env.home.clone(),
            env.s("Library"),
            env.s("Applications"),
            env.s("usr/local"),
            env.s("opt"),
            env.s("Users/Shared"),
            env.s("private/etc"),
        ];
        let dirs: Vec<&Path> = dirs
            .iter()
            .filter(|d| d.is_dir())
            .map(PathBuf::as_path)
            .collect();
        fsevents::Watcher::new(&dirs, Some(since), 2.0, false, move |ev| self.see(ev))
    }

    /// Projects, documents and the like change a lot, and nothing in them is tracked.
    pub fn matters(&self, p: &Path) -> bool {
        let Ok(rel) = p.strip_prefix(&self.env.home) else {
            return true;
        };
        (rel.iter().next())
            .is_none_or(|n| n.as_bytes().starts_with(b".") || self.in_home.contains(n))
    }

    pub fn see(&self, ev: Vec<fsevents::Event>) {
        let Ok(mut st) = self.state.lock() else {
            return;
        };
        let st = &mut *st;
        let env = &self.env;
        if st.removed(env) {
            return;
        }
        let mut new_apps = vec![];
        // What happened, by the new item it happened in.
        let mut news: BTreeMap<PathBuf, Vec<&Path>> = BTreeMap::new();
        // The places to look at again, because macOS dropped events there.
        let mut again: BTreeSet<usize> = BTreeSet::new();
        let mut persist_ok = true;
        let prev_event = st.event;
        for e in &ev {
            st.event = st.event.max(e.id);
            if !self.matters(&e.path) {
                continue;
            }
            let missed = e.flags & fsevents::MUST_SCAN != 0;
            if missed {
                let hit = |i: &usize| affects(&self.roots[*i], &e.path);
                again.extend((0..self.roots.len()).filter(hit));
            }
            let moved = e.flags & (fsevents::REMOVED | fsevents::RENAMED) != 0;
            let made = e.flags & (fsevents::CREATED | fsevents::RENAMED) != 0;
            if !moved && !made && !missed && e.flags & fsevents::MODIFIED == 0 {
                continue;
            }
            if let Some(a) = e.path.ancestors().filter(|a| is_app(a)).last()
                && is_app_folder(env, a)
            {
                if e.path == a && made && a.exists() {
                    let app = (
                        a.to_path_buf(),
                        fsutil::added(a).unwrap_or_else(fsutil::now),
                    );
                    if !st.recent.contains(&app) {
                        st.recent.retain(|(p, _)| p != a);
                        st.recent.push(app.clone());
                        new_apps.push(app);
                    }
                }
                continue;
            }
            let Some(root) = item_root(env, &self.roots, &e.path) else {
                continue;
            };
            if !fsutil::exists(&root) {
                // Gone. If it comes back, someone made it again.
                if moved && e.path == root {
                    st.timed.remove(&root);
                    st.dirty |= st.known.remove(&root);
                }
            } else if !st.known.contains(&root) {
                news.entry(root).or_default().push(&e.path);
            }
        }
        let now = fsutil::now();
        let again: Vec<_> = again.iter().map(|i| self.roots[*i].clone()).collect();
        let there = present_in(&again);
        if !again.is_empty() {
            // What is on the disk tells what went and what came.
            let mut places: HashMap<&Path, u8> = HashMap::new();
            for (base, depth) in &again {
                let d = places.entry(base).or_default();
                *d = (*d).max(*depth);
            }
            let within = |p: &Path| {
                (1..=2u8)
                    .zip(p.ancestors().skip(1))
                    .any(|(n, a)| places.get(a).is_some_and(|d| n <= *d))
            };
            let gone: Vec<PathBuf> = (st.known.difference(&there))
                .filter(|p| within(p))
                .cloned()
                .collect();
            for p in gone {
                st.timed.remove(&p);
                st.known.remove(&p);
                st.dirty = true;
            }
            for p in there.iter().filter(|p| !st.known.contains(*p)) {
                if is_app_folder(env, p) || item_root(env, &self.roots, p).as_ref() != Some(p) {
                    continue;
                }
                let paths = news.entry(p.clone()).or_default();
                // Whoever writes an older file now need not be the one that made it.
                if fsutil::added(p).is_some_and(|t| now - t < INSTALL_WINDOW) {
                    paths.push(p);
                }
            }
        }
        // Who is writing? Only the files themselves can tell, and the latest most likely.
        st.asked.retain(|_, a| now - a.first < INSTALL_WINDOW);
        let mut files: Vec<&Path> = vec![];
        for (root, paths) in &news {
            let some = paths.iter().rev().filter(|p| p.is_file()).take(8);
            let some: Vec<&Path> = some.copied().collect();
            if !some.is_empty()
                && st
                    .asked
                    .entry(root.clone())
                    .or_insert_with(|| Asked::new(now))
                    .due(now)
            {
                files.extend(some);
            }
        }
        let writers = writers(&files);
        // New files without a known writer, under the apps that had just arrived.
        let mut arrived: BTreeMap<Vec<PathBuf>, Vec<PathBuf>> = BTreeMap::new();
        for (root, paths) in news {
            let by = paths.iter().rev().filter_map(|p| writers.get(*p));
            let by = by.cloned().find_map(|app| {
                let id = st
                    .apps
                    .entry(app.clone())
                    .or_insert_with(|| identity::app_at(&app).map(|a| (a.id, a.name)))
                    .clone();
                id.filter(|(i, _)| !is_apple(i)).map(|(i, n)| (i, n, app))
            });
            let at = fsutil::added(&root).unwrap_or_else(fsutil::now);
            if let Some((id, name, app)) = by {
                if trackable(env, &root)
                    && let Err(e) = observed(env, &root, id, name, app)
                {
                    eprintln!("Install Trace could not save observation: {e}");
                    persist_ok = false;
                    continue;
                }
            } else {
                // Otherwise only an installation at that time makes the file interesting.
                let near: Vec<PathBuf> = st
                    .recent
                    .iter()
                    .filter(|(_, t)| (t - 60..t + INSTALL_WINDOW).contains(&at))
                    .map(|(p, _)| p.clone())
                    .collect();
                if !near.is_empty() && st.timed.insert(root.clone()) {
                    arrived.entry(near).or_default().push(root.clone());
                }
                if now - at < INSTALL_WINDOW {
                    continue; // its writer or its app may still show up
                }
            }
            st.timed.remove(&root);
            st.known.insert(root);
            st.dirty = true;
        }
        // Installers often write other files before the app itself.
        for (app, t) in new_apps {
            let near = |p: &PathBuf| {
                fsutil::added(p).is_some_and(|a| (t - INSTALL_WINDOW..t + 60).contains(&a))
                    && !is_app_folder(env, p)
                    && !self.roots.iter().any(|(r, _)| r.starts_with(p))
                    && !st.timed.contains(p)
                    // A new folder stands for everything inside it.
                    && !p.parent().is_some_and(|d| {
                        (st.known.contains(d) || st.timed.contains(d)) && !settled(d)
                    })
            };
            let mut early: Vec<PathBuf> = present(env)
                .difference(&st.known)
                .filter(|p| near(p))
                .cloned()
                .collect();
            early.dedup_by(|b, a| b.starts_with(&*a));
            st.timed.extend(early.iter().cloned());
            arrived.entry(vec![app]).or_default().extend(early);
        }
        for (apps, files) in arrived {
            for t in attribute(env, &apps, &files, fsutil::now())
                .apps
                .iter()
                .filter(|t| !t.entries.is_empty())
            {
                if let Err(e) = merge(env, t) {
                    eprintln!("Install Trace could not save record: {e}");
                    persist_ok = false;
                }
            }
        }
        if !persist_ok {
            st.event = prev_event;
            return;
        }
        if st.saved.elapsed() > SAVE
            && let Err(e) = st.save(env)
        {
            eprintln!("Install Trace could not save state: {e}");
            st.event = prev_event;
        }
    }
}

/// Notes who wrote something new. Guesses by time about it are no longer needed.
fn observed(env: &Env, p: &Path, id: String, by: String, app: PathBuf) -> Result<(), String> {
    for mut t in all(env) {
        let n = t.entries.len();
        t.entries.retain(|e| e.path != p || e.how != How::Timing);
        if t.entries.is_empty() {
            forget(env, &t.id)?;
        } else if t.entries.len() < n {
            write(&file(env, &t.id), &t)?;
        }
    }
    let at = fsutil::now();
    let t = AppTrace {
        id,
        name: by.clone(),
        app,
        started: at,
        entries: vec![Trace {
            path: p.into(),
            how: How::Observed,
            at,
            by,
            id: FileId::of(p),
        }],
    };
    merge(env, &t)
}

/// Has this folder been there for a while, so that new things in it count by themselves?
fn settled(p: &Path) -> bool {
    fsutil::added(p).is_none_or(|t| fsutil::now() - t > 3600)
}

/// The highest item at trackable depth that contains `p`.
fn item_root(env: &Env, roots: &[(PathBuf, u8)], p: &Path) -> Option<PathBuf> {
    let mut best: Option<(usize, PathBuf)> = None;
    for (base, depth) in roots {
        let Ok(r) = p.strip_prefix(base) else {
            continue;
        };
        let mut c = r.components();
        let Some(first) = c.next() else { continue };
        if *base == env.home && !first.as_os_str().to_string_lossy().starts_with('.') {
            continue;
        }
        let one = base.join(first);
        // A vendor folder that already existed is not new; look one level deeper.
        let cand = if *depth == 2 && fsutil::is_real_dir(&one) && settled(&one) {
            c.next().map(|s| one.join(s)).unwrap_or(one)
        } else {
            one
        };
        // The innermost place says most precisely what the item is.
        let n = base.components().count();
        if best.as_ref().is_none_or(|(b, _)| n > *b) {
            best = Some((n, cand));
        }
    }
    best.map(|(_, p)| p)
}

/// Forgets what changed up to now, used when following is turned on.
pub fn start_following(env: &Env) {
    let _ = write(&event_file(env), &fsevents::now());
    let _ = write(&known_file(env), &present(env));
}

#[cfg(test)]
mod write_tests {
    use super::*;
    use crate::tests::fx::Fx;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn pauses_between_questions_grow() {
        let mut a = Asked::new(1000);
        let asked: Vec<i64> = (0..INSTALL_WINDOW)
            .step_by(2)
            .filter(|s| a.due(1000 + s))
            .collect();
        assert_eq!(asked[..4], [0, 2, 4, 8]);
        assert!(asked.len() <= 11, "{asked:?}");
    }

    #[test]
    fn trace_temp_never_overwrites_a_document() {
        let f = Fx::new();
        let keep = f.h("Documents/keep");
        let path = file(&f.env, "com.acme.foo");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(&keep, path.with_extension("tmp")).unwrap();
        write(&path, &42u64).unwrap();
        assert_eq!(fs::read(&keep).unwrap(), b"data");
        assert_eq!(read::<u64>(&path), Some(42));
        let link = f.env.data.join("linked");
        symlink(&f.env.home, &link).unwrap();
        assert!(write(&link.join("extra/before.json"), &42u64).is_err());
        assert!(!f.env.h("extra").exists());
    }
}
