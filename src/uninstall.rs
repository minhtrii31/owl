//! The complete uninstall: plan, remove, then prove the result.
use crate::env::Env;
use crate::fdops::Spot;
use crate::find;
use crate::fsutil::{self, Ctl};
use crate::identity::{self, Identity, Other};
use crate::item::Item;
use crate::journal::{Mode, Step};
use crate::ops::{self, Report, Work};
use crate::regs::{self, Manual, Reg};
use crate::running::{Running, quit};
use crate::services;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Debug, Serialize)]
pub struct Plan {
    pub identity: Identity,
    pub items: Vec<Item>,
    pub regs: Vec<Reg>,
    /// The places the search for `regs` went by. A later search has to use the same ones.
    #[serde(skip)]
    places: Vec<regs::Known>,
    pub manual: Vec<Manual>,
    /// Places macOS did not let Owl search.
    pub unread: Vec<PathBuf>,
    /// The app's name when any of its processes is running.
    pub running: Vec<String>,
    /// The vendor's own uninstaller, when it should go first.
    pub vendor: Option<PathBuf>,
    pub reset: bool,
}

impl Plan {
    /// The app itself is not going to be removed, and nothing of an app goes without it.
    pub fn stays(&self) -> bool {
        let app = &self.identity.app.path;
        !self.reset
            && fsutil::exists(app)
            && !self.items.iter().any(|i| i.path == *app && i.active())
    }
    pub fn select_nothing(&mut self) {
        self.items.iter_mut().for_each(|i| i.selected = false);
        self.regs.iter_mut().for_each(|r| r.selected = false);
    }
    pub fn total(&self) -> (usize, u64) {
        if self.stays() {
            return (0, 0);
        }
        let (n, s) = crate::item::total(&self.items);
        (n + self.regs.iter().filter(|r| r.selected).count(), s)
    }
    pub fn needs_root(&self) -> bool {
        self.items.iter().any(|i| i.active() && i.root)
    }
    pub fn selected_documents(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.document && i.active())
            .count()
    }
}

fn refuse(env: &Env, app: &Path, id: &str) -> Option<String> {
    if env.own.iter().any(|o| app.starts_with(o))
        || id.eq_ignore_ascii_case(crate::selfremove::BUNDLE_ID)
    {
        return Some("This is Owl. Use Settings > Uninstall Owl, or: owl self-uninstall".into());
    }
    if app.starts_with(env.s("System")) || crate::safety::is_apple(id) || fsutil::sip_protected(app)
    {
        return Some("This app is part of macOS and cannot be removed".into());
    }
    None
}

pub fn plan(env: &Env, app: &Path, ctl: &Ctl) -> Result<Plan, String> {
    plan_many(env, &[app.to_path_buf()], ctl)
        .and_then(|mut v| v.pop().ok_or_else(|| "nothing to remove".into()))
}

/// Plans for several apps leaving together, so they do not count as each other's siblings.
pub fn plan_many(env: &Env, apps: &[PathBuf], ctl: &Ctl) -> Result<Vec<Plan>, String> {
    let mut ids: Vec<Identity> = Vec::new();
    for a in apps {
        let a = identity::bundle_path(a)?;
        if ids.iter().any(|i| i.app.path == a) {
            continue;
        }
        ctl.say(format!("Reading {}", fsutil::name(&a)));
        let id = Identity::of(env, &a)
            .ok_or_else(|| format!("{} is not a complete app", env.pretty(&a)))?;
        if let Some(r) = refuse(env, &a, &id.app.id) {
            return Err(format!("{}: {r}", id.app.name));
        }
        ids.push(id);
    }
    let mut leaving: Vec<PathBuf> = ids.iter().map(|i| i.app.path.clone()).collect();
    let (mut plans, others, unread_apps) = loop {
        let (others, unread_apps) = identity::others_checked(env, &leaving);
        let with: Vec<Identity> = (ids.iter())
            .filter(|i| leaving.contains(&i.app.path))
            .cloned()
            .collect();
        let mut plans: Vec<Plan> = ids
            .iter()
            .map(|id| {
                let mut others = others.clone();
                others.retain(|o| o.path != id.app.path);
                plan_one(env, id.clone(), &others, (&unread_apps, &with), ctl)
            })
            .collect();
        for p in plans.iter_mut().filter(|p| p.stays()) {
            p.select_nothing();
        }
        // An app that may not be removed needs its data, so the others are looked at again.
        let before = leaving.len();
        leaving.retain(|a| !plans.iter().any(|p| p.stays() && p.identity.app.path == *a));
        if leaving.len() == before || plans.len() == 1 || ctl.stopped() {
            break (plans, others, unread_apps);
        }
    };
    if plans.len() > 1 {
        let sure: Vec<PathBuf> = plans
            .iter()
            .flat_map(|p| &p.items)
            .filter(|i| i.active() && i.certainty == crate::item::Certainty::Certain)
            .map(|i| i.path.clone())
            .collect();
        let with: Vec<Identity> = (plans.iter().filter(|p| !p.stays()))
            .map(|p| p.identity.clone())
            .collect();
        for p in plans.iter_mut().filter(|p| !p.stays()) {
            let known = (others.as_slice(), unread_apps.as_slice());
            find::open_for(env, &p.identity, known, &mut p.items, (&sure, &with), ctl);
        }
        hand_over(&mut plans);
    }
    share_out(&mut plans);
    // Apps leaving together may share a developer's folder; that one is looked at afterwards.
    if let [p] = plans.as_mut_slice()
        && unread_apps.is_empty()
    {
        find::whole_vendor_folders(env, &p.identity, &others, &mut p.items, ctl);
    }
    if ctl.stopped() {
        Err("cancelled".into())
    } else {
        Ok(plans)
    }
}

/// What has the bundle id of another app that leaves goes with that app, wherever it was found.
fn hand_over(plans: &mut [Plan]) {
    use crate::item::Certainty::Certain;
    let is = |i: &Item, id: &Identity| {
        let v = find::judge(&fsutil::name(&i.path), id, &[]);
        matches!(v, Some(find::Verdict::Mine(Certain, _)))
    };
    for n in 0..plans.len() {
        for i in std::mem::take(&mut plans[n].items) {
            let owner = (0..plans.len())
                .find(|m| i.active() && !plans[*m].stays() && is(&i, &plans[*m].identity))
                .filter(|_| !is(&i, &plans[n].identity))
                .unwrap_or(n);
            if owner == n || !plans[owner].items.iter().any(|x| x.path == i.path) {
                plans[owner].items.push(i);
            }
        }
    }
}

/// Two apps leaving together may both claim a file. It is removed once, by the one with the better claim.
pub(crate) fn share_out(plans: &mut [Plan]) {
    let claim = |i: &Item| (i.blocked.is_some(), !i.selected, i.certainty);
    let mut best = HashMap::new();
    for (n, i) in plans
        .iter()
        .enumerate()
        .flat_map(|(n, p)| p.items.iter().map(move |i| (n, i)))
    {
        let e = best.entry(i.path.clone()).or_insert((claim(i), n));
        if claim(i) < e.0 {
            *e = (claim(i), n);
        }
    }
    let mut steps: Vec<Step> = Vec::new();
    for (n, p) in plans.iter_mut().enumerate() {
        p.items.retain(|i| best[&i.path].1 == n);
        p.regs.retain(|r| {
            let new = !steps.contains(&r.step);
            if new {
                steps.push(r.step.clone());
            }
            new
        });
    }
}

fn plan_one(
    env: &Env,
    id: Identity,
    others: &[Other],
    known: (&[PathBuf], &[Identity]),
    ctl: &Ctl,
) -> Plan {
    let found = find::search_with_inventory(env, &id, others, known, ctl);
    ctl.say("Checking what macOS remembers about the app");
    let places: Vec<regs::Known> = found
        .items
        .iter()
        .filter(|i| i.blocked.is_none() && !i.document)
        .map(|i| regs::Known {
            path: i.path.clone(),
            sure: !i.by_hand,
        })
        .collect();
    let regs = regs::find(env, &id, others, &places);
    let run = Running::scan(env);
    let running = if run.pids_in(&id.app.path).is_empty() {
        vec![]
    } else {
        vec![id.app.name.clone()]
    };
    let vendor = id
        .uninstaller
        .clone()
        .filter(|_| id.security_product || id.receipts.len() > 1);
    let mut manual = regs::manual(env, &id);
    if env.live && regs::notifications(env, &id).is_none() {
        manual.push(Manual {
            what: "Notification settings, if it has any".into(),
            why: "Best done first, while the app is still in that list".into(),
            action: regs::NOTIFICATIONS.into(),
        });
    }
    Plan {
        manual,
        items: found.items,
        regs,
        places,
        unread: found.unread,
        running,
        vendor,
        reset: false,
        identity: id,
    }
}

/// Clears the app's data but keeps the app and what makes it work.
pub fn plan_reset(env: &Env, app: &Path, ctl: &Ctl) -> Result<Plan, String> {
    let mut p = plan(env, app, ctl)?;
    const DATA: &[&str] = &[
        "App data",
        "Cache",
        "Preferences",
        "Preferences for this Mac",
        "Synced preferences",
        "Sandbox container",
        "Shared app group container",
        "Saved window state",
        "Web storage",
        "Cookies",
        "Logs",
        "Crash report",
        "Temporary files",
        "Recent documents list",
        "Settings",
        "Hidden folder in home",
        "Autosaved document",
    ];
    p.items.retain(|i| {
        i.path.starts_with(&env.home) && DATA.contains(&i.what.as_str())
            || env.var_folder().is_some_and(|v| i.path.starts_with(v))
    });
    for i in &mut p.items {
        if i.what == "Autosaved document" || find::is_document_path(env, &i.path) {
            i.document = true;
            i.selected = false;
        }
    }
    p.regs.clear();
    p.manual.clear();
    p.vendor = None;
    p.reset = true;
    Ok(p)
}

/// What the user selected or deselected by hand. It holds when the same apps are looked at again.
#[derive(Clone, Debug, Default)]
pub struct Picks(HashMap<(PathBuf, String), bool>);

impl Picks {
    /// Every item and entry of a plan by a name that a later plan uses as well.
    fn all(p: &mut Plan) -> Vec<(String, &mut bool, bool)> {
        let items = (p.items.iter_mut()).map(|i| {
            let name = i.path.to_string_lossy().into_owned();
            (name, &mut i.selected, i.blocked.is_some())
        });
        let regs = (p.regs.iter_mut()).map(|r| {
            let name = serde_json::to_string(&r.step).unwrap_or_default();
            (name, &mut r.selected, r.blocked.is_some())
        });
        items.chain(regs).collect()
    }

    /// Makes a change to the selection and remembers what it did.
    pub fn change(&mut self, plans: &mut [Plan], change: impl FnOnce(&mut [Plan])) {
        let now = |plans: &mut [Plan]| -> Vec<((PathBuf, String), bool)> {
            (plans.iter_mut())
                .flat_map(|p| {
                    let app = p.identity.app.path.clone();
                    let all = Self::all(p).into_iter();
                    all.map(move |(k, on, _)| ((app.clone(), k), *on))
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        let before = now(plans);
        change(plans);
        let after = now(plans).into_iter().zip(before);
        self.0.extend(after.filter(|(a, b)| a != b).map(|(a, _)| a));
    }

    /// Selects in new plans what was selected by hand in earlier ones. What has to stay by now
    /// stays, and an app that cannot go keeps everything.
    pub fn apply(&self, plans: &mut [Plan]) {
        for p in plans.iter_mut().filter(|p| !p.stays()) {
            let app = p.identity.app.path.clone();
            for (k, on, blocked) in Self::all(p) {
                if let Some(want) = self.0.get(&(app.clone(), k)) {
                    *on = *want && !blocked;
                }
            }
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Left {
    pub what: String,
    pub why: String,
    pub action: String,
    /// True when only root can read this place, so Full Disk Access does not help.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    /// Closed to every app, so not something the user can change. Listed, but no failure.
    pub root_only: bool,
    /// Where to look at it in Finder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
}

impl Left {
    /// The place where the user can do what `action` says: a symbol, what a button calls it, and
    /// its address.
    pub fn place(&self) -> Option<(&'static str, &'static str, &'static str)> {
        [
            (
                "Keychain Access",
                "key.fill",
                "Open Keychain Access",
                "file:///System/Library/CoreServices/Applications/Keychain%20Access.app",
            ),
            (
                "System Settings > Notifications",
                "bell.badge.fill",
                "Open Settings",
                "x-apple.systempreferences:com.apple.Notifications-Settings.extension",
            ),
            (
                "Login Items & Extensions",
                "power",
                "Open Settings",
                "x-apple.systempreferences:com.apple.LoginItems-Settings.extension",
            ),
            (
                "System Settings > Privacy & Security",
                "hand.raised.fill",
                "Open Settings",
                "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension",
            ),
        ]
        .into_iter()
        .find(|(words, ..)| self.action.contains(words))
        .map(|(_, symbol, name, url)| (symbol, name, url))
    }

    /// May the user decide about it, or does something else need it?
    pub fn is_open(&self) -> bool {
        self.path.is_some() && !self.action.starts_with("Leave it")
    }
}

/// What a fresh search found after the removal.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Residue {
    pub left: Vec<Left>,
    /// What could not be checked at all.
    pub unchecked: Vec<Left>,
    /// How much more is left that another app of the same removal lists.
    #[serde(skip)]
    pub elsewhere: usize,
}

impl Residue {
    pub fn has_non_root_unchecked(&self) -> bool {
        self.unchecked.iter().any(|l| !l.root_only)
    }

    pub fn verdict(&self, name: &str) -> String {
        match (self.left.len(), self.unchecked.len()) {
            (0, _) if self.elsewhere > 0 => {
                format!("What is left of {name} is listed with the other apps.")
            }
            (0, 0) => format!("Nothing of {name} is left."),
            (0, n) => format!(
                "Owl found nothing left of {name}, but could not check {}.",
                fsutil::count(n, "place")
            ),
            (n, 0) => format!(
                "{} of {name} {} left.",
                fsutil::count(n, "item"),
                if n == 1 { "is" } else { "are" }
            ),
            (n, u) => format!(
                "{} of {name} {} left, and Owl could not check {}.",
                fsutil::count(n, "item"),
                if n == 1 { "is" } else { "are" },
                fsutil::count(u, "place")
            ),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Outcome {
    pub report: Report,
    /// Per app: name and residue. Empty when nothing was changed.
    pub residue: Vec<(String, Residue)>,
    /// Apps that did not quit. The user may choose to force them.
    pub still_running: Vec<String>,
}

/// Background items of this user that were stopped so that the app can quit.
#[derive(Default)]
struct Paused(Vec<services::Job>);

impl Paused {
    /// launchd starts some items again as soon as they end, so they are stopped before anything is
    /// asked to quit.
    fn stop(
        &mut self,
        env: &Env,
        p: &Plan,
        jobs: &[services::Job],
        loaded: &HashMap<String, Option<i32>>,
    ) {
        for j in jobs {
            let going = p
                .items
                .iter()
                .any(|i| i.active() && j.plist.starts_with(&i.path));
            if !j.system
                && loaded.contains_key(&j.label)
                && (going || j.runs(env, &p.identity.app.path))
                && services::unload(env, &j.label).is_ok()
            {
                self.0.push(j.clone());
            }
        }
    }

    /// Starts those again whose file is still there: after a reset, or when nothing was removed.
    fn resume(self, env: &Env) -> Vec<crate::ops::Failure> {
        let mut errors = Vec::new();
        for j in self.0 {
            if fsutil::exists(&j.plist)
                && !j.broken(env)
                && let Err(e) = services::load(env, &j.plist)
            {
                errors.push(crate::ops::Failure {
                    what: j.label,
                    why: format!("could not restart service: {e}"),
                });
            }
        }
        errors
    }
}

/// Jobs the app registered from inside its bundle with SMAppService. They have no file in LaunchAgents.
fn registered(p: &Plan, loaded: &HashMap<String, Option<i32>>) -> Vec<String> {
    let ids = &p.identity.ids;
    let has = |k: &&String| ids.iter().any(|i| k.eq_ignore_ascii_case(i));
    loaded.keys().filter(has).cloned().collect()
}

/// An app writes its settings and data while it quits, so what the scan saw is out of date by then.
/// Without another look all of that would be refused, and the app would go but leave its data.
/// Only what the scan had chosen is looked at: the same folder, or a file at the same place, since
/// macOS replaces a settings file as a whole. It passes every check again. The app itself and the
/// user's own files must still be exactly what was reviewed. Returns whether anything was new.
fn look_again(
    env: &Env,
    app: &Path,
    items: &mut Vec<Item>,
    failed: &mut Vec<ops::Failure>,
    ctl: &Ctl,
) -> bool {
    let mut any = false;
    items.retain_mut(|i| {
        if i.path == app || i.document || !i.active() || ctl.stopped() {
            return true;
        }
        let Some(old) = i.tree.clone() else {
            return true;
        };
        let now = match Spot::exact(&i.path) {
            Ok(s) if old.verify(&s, &|| ctl.stopped()).is_ok() => return true,
            Ok(s) => s.stat(),
            Err(e) => Err(e),
        };
        let now = match now {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                any = true;
                return false; // the app cleared it away itself
            }
            Err(_) => return true,
        };
        if !old.same_place(&now, i.root) {
            return true;
        }
        let mut new = Item {
            id: Some(crate::fdops::id_of(&now)),
            ..i.clone()
        };
        crate::item::measure(env, std::slice::from_mut(&mut new), ctl);
        if ctl.stopped() || new.root != i.root {
            return true;
        }
        any = true;
        if new.blocked.is_none() && !new.selected {
            match (old.precious(), new.tree.as_ref().and_then(|t| t.precious())) {
                // The user saw this and chose it all the same.
                (Some(a), Some(b)) if a == b => {
                    new.selected = true;
                    new.why.clone_from(&i.why);
                }
                (_, Some((at, what))) => {
                    new.blocked = Some(format!("it contains {what}: {}", env.pretty(&at)));
                }
                _ => new.blocked = Some(crate::fdops::CHANGED.into()),
            }
        }
        if let Some(why) = new.blocked {
            failed.push(ops::Failure {
                what: env.pretty(&i.path),
                why,
            });
            return false;
        }
        *i = new;
        true
    });
    any
}

/// macOS writes settings a moment after the app has ended, so Owl looks until nothing changes.
fn settle(env: &Env, app: &Path, items: &mut Vec<Item>, failed: &mut Vec<ops::Failure>, ctl: &Ctl) {
    for n in 0..if env.live { 8 } else { 1 } {
        if env.live {
            std::thread::sleep(Duration::from_millis(250));
        }
        if !look_again(env, app, items, failed, ctl) && n > 0 || ctl.stopped() {
            break;
        }
    }
}

/// Where macOS keeps the settings of the app and of the programs inside it.
fn settings_files(env: &Env, id: &Identity) -> Vec<PathBuf> {
    let dir = env.h("Library/Preferences");
    id.ids
        .iter()
        .chain([&id.app.id])
        .map(|i| dir.join(format!("{i}.plist")))
        .collect()
}

/// An app that was just opened for the first time has no settings file yet when Owl looks; it comes
/// when the app quits. Nobody could review it, but it holds nothing but what the app wrote since.
/// Only a file with the exact bundle id counts, and only when no other app may need it.
fn late_settings(env: &Env, p: &Plan, plans: &[&Plan], others: &[Other], ctl: &Ctl) -> Vec<Item> {
    let known = |f: &Path| {
        let mut all = plans.iter().flat_map(|p| &p.items);
        all.any(|i| {
            f.starts_with(&i.path)
                || fsutil::name(&i.path).eq_ignore_ascii_case(&fsutil::name(f))
                    && i.path.parent() == f.parent()
        })
    };
    // The name as it is on disk, which may differ in case from the bundle id.
    let there = fsutil::list(&env.h("Library/Preferences"));
    let own: Vec<String> = settings_files(env, &p.identity)
        .iter()
        .map(|f| fsutil::name(f).to_lowercase())
        .collect();
    let mut v: Vec<Item> = there
        .into_iter()
        .filter(|f| own.contains(&fsutil::name(f).to_lowercase()) && f.is_file() && !known(f))
        .filter_map(|f| {
            let find::Verdict::Mine(crate::item::Certainty::Certain, why) =
                find::judge(&fsutil::name(&f), &p.identity, others)?
            else {
                return None;
            };
            let mut i = Item::new(f, "Preferences", why, crate::safety::Scope::Uninstall);
            i.selected = true;
            Some(i)
        })
        .collect();
    crate::item::measure(env, &mut v, ctl);
    v.retain(Item::active);
    v
}

/// Waits until macOS has written the settings it still holds for apps that have ended; written
/// later, they would come back after the removal. Returns whether there were any.
fn wait_for_settings(env: &Env, id: &Identity, items: &[Item], ctl: &Ctl) -> bool {
    if !env.live {
        return false;
    }
    let name = &id.app.name;
    let own = settings_files(env, id);
    let dirs = ["Library/Preferences", "Library/Preferences/ByHost"].map(|d| env.h(d));
    let files: Vec<&Path> = items
        .iter()
        .map(|i| i.path.as_path())
        .filter(|p| fsutil::ext(p) == "plist" && dirs.iter().any(|d| p.parent() == Some(d)))
        .chain(own.iter().map(PathBuf::as_path))
        .collect();
    let waiting = || files.iter().any(|p| crate::sys::prefs::unsaved(p));
    if !waiting() {
        return false;
    }
    ctl.say(format!("Waiting for macOS to save the settings of {name}"));
    // It takes up to ten seconds. A file macOS may not write would never match.
    let t = std::time::Instant::now();
    while !ctl.stopped() && t.elapsed() < Duration::from_secs(12) && waiting() {
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

fn uses(app: &str) -> String {
    format!("{app} uses it too")
}

/// What may only go once other apps are gone, although it is listed for an app that leaves.
struct Needed {
    apps: Vec<Other>,
    /// An item, the app that needs it, and why.
    items: Vec<(PathBuf, usize, String)>,
    /// The same for what macOS remembers.
    steps: Vec<(Step, usize, String)>,
}

impl Needed {
    /// The first apps are those of the plans, in their order. Then come those that stay. When
    /// `ctl` was stopped, the answer is not complete.
    fn find(env: &Env, plans: &[&Plan], others: &[Other], staying: Vec<Other>, ctl: &Ctl) -> Self {
        let mut apps: Vec<Other> = plans
            .iter()
            .map(|p| Identity::light(&p.identity.app.path).unwrap_or_default())
            .collect();
        apps.extend(staying);
        let mut items = Vec::new();
        let mut steps = Vec::new();
        for (n, p) in plans.iter().enumerate() {
            let rivals: Vec<usize> = (0..apps.len())
                .filter(|m| *m != n && !apps[*m].id.is_empty())
                .collect();
            if p.reset || rivals.is_empty() {
                continue;
            }
            ctl.say("Checking what the apps share");
            let chosen: Vec<Item> = p.items.iter().filter(|i| i.active()).cloned().collect();
            let there = |more: &[usize]| {
                let mut v = others.to_vec();
                v.retain(|o| !apps.iter().any(|a| a.path == o.path));
                v.extend(more.iter().map(|m| apps[*m].clone()));
                v
            };
            let name = &p.identity.app.name;
            let free = |more: &[usize]| -> Vec<Step> {
                let v = regs::find(env, &p.identity, &there(more), &p.places);
                (v.into_iter().filter(|r| r.blocked.is_none()))
                    .map(|r| r.step)
                    .collect()
            };
            let (all, none) = (free(&rivals), free(&[]));
            let lost = |with: &[Step]| -> Vec<Step> {
                p.regs
                    .iter()
                    .filter(|r| r.selected && none.contains(&r.step) && !with.contains(&r.step))
                    .map(|r| r.step.clone())
                    .collect()
            };
            let needed = lost(&all);
            if !needed.is_empty() {
                for m in &rivals {
                    let why = uses(&apps[*m].name);
                    steps.extend(lost(&free(&[*m])).into_iter().map(|s| (s, *m, why.clone())));
                }
                let why = uses(name);
                steps.extend(needed.into_iter().map(|s| (s, n, why.clone())));
            }
            let with = |more: &[usize]| find::held(env, &p.identity, &there(more), &chosen, ctl);
            // Only what is held back with all of them there is looked at for each.
            let mut open = with(&rivals);
            if open.is_empty() {
                continue;
            }
            // What the search does not list even without them says nothing about them.
            let alone = with(&[]);
            open.retain(|(path, _)| !alone.iter().any(|(a, _)| a == path));
            // The app it is listed for needs it as well, should that one stay after all.
            items.extend((open.iter()).map(|(path, _)| (path.clone(), n, uses(name))));
            for m in rivals {
                let held = with(&[m]);
                items.extend(
                    held.into_iter()
                        .filter(|(path, _)| open.iter().any(|(o, _)| o == path))
                        .map(|(path, why)| (path, m, why)),
                );
            }
        }
        Self { apps, items, steps }
    }

    /// The last app other than `n` that is still there and needs this, and why.
    fn by<T: PartialEq>(
        &self,
        what: &T,
        list: &[(T, usize, String)],
        n: usize,
    ) -> Option<(usize, String)> {
        list.iter()
            .filter(|(x, m, _)| x == what && *m != n && fsutil::exists(&self.apps[*m].path))
            .max_by_key(|(_, m, _)| *m)
            .map(|(_, m, why)| (*m, why.clone()))
    }
}

/// Which lines this removal already took out of shell profiles, by the places they had in the scan.
#[derive(Default)]
struct Profiles(std::collections::HashMap<PathBuf, Vec<usize>>);

impl Profiles {
    /// Where these lines are now, without those that are gone.
    fn moved(&self, file: &Path, lines: Vec<(usize, String)>) -> Vec<(usize, String)> {
        let Some(gone) = self.0.get(file) else {
            return lines;
        };
        lines
            .into_iter()
            .filter(|(n, _)| !gone.contains(n))
            .map(|(n, l)| (n - gone.iter().filter(|g| **g < n).count(), l))
            .collect()
    }

    /// Remembers what an uninstall took out.
    fn learn(&mut self, regs: &[Reg], failed: &[crate::ops::Failure], env: &Env) {
        for r in regs {
            if let Step::Lines { file, lines } = &r.step
                && !failed.iter().any(|f| f.what == r.step.describe(env))
            {
                let gone = self.0.entry(file.clone()).or_default();
                let new: Vec<usize> = (lines.iter().map(|l| l.0))
                    .filter(|n| !gone.contains(n))
                    .collect();
                gone.extend(new);
            }
        }
    }
}

/// Lines of one file go in one edit: each names the places its lines had before.
fn one_edit_each(regs: &mut Vec<Reg>) {
    let mut done: Vec<Reg> = Vec::new();
    for r in regs.drain(..) {
        if let Step::Lines { file, lines } = &r.step
            && let Some(Step::Lines { lines: all, .. }) = (done.iter_mut().map(|d| &mut d.step))
                .find(|s| matches!(s, Step::Lines { file: f, .. } if f == file))
        {
            all.extend(lines.iter().cloned());
            all.sort_by_key(|(n, _)| *n);
            all.dedup();
        } else {
            done.push(r);
        }
    }
    *regs = done;
}

/// The installed apps, of which `staying` are known to stay although a plan lists them.
fn installed(env: &Env, leaving: &[&Plan], staying: &[Other]) -> Vec<Other> {
    let leaving: Vec<PathBuf> = (leaving.iter())
        .map(|p| p.identity.app.path.clone())
        .collect();
    let mut others = identity::others(env, &leaving);
    others.retain(|o| !staying.iter().any(|s| s.path == o.path));
    others.extend(staying.iter().cloned());
    others
}

/// Marks what the apps that go share with those that stay after all. `run` keeps it anyway;
/// this lets the numbers and the list say so before.
pub fn hold_back(env: &Env, plans: &mut [Plan], ctl: &Ctl) {
    let (stay, go): (Vec<&Plan>, Vec<&Plan>) = plans.iter().partition(|p| p.stays());
    if stay.is_empty() || go.is_empty() {
        return;
    }
    let staying: Vec<Other> = (stay.iter())
        .filter_map(|p| Identity::light(&p.identity.app.path))
        .collect();
    let others = installed(env, &go, &staying);
    let first = go.len();
    let needed = Needed::find(env, &go, &others, staying, ctl);
    for p in plans.iter_mut().filter(|p| !p.stays()) {
        for i in p.items.iter_mut().filter(|i| i.active()) {
            let mut held = needed.items.iter().filter(|(_, m, _)| *m >= first);
            if let Some((_, _, why)) = held.find(|(path, _, _)| *path == i.path) {
                i.blocked = Some(why.clone());
                i.selected = false;
            }
        }
        for r in p.regs.iter_mut().filter(|r| r.selected) {
            let mut held = needed.steps.iter().filter(|(_, m, _)| *m >= first);
            if let Some((_, _, why)) = held.find(|(step, _, _)| *step == r.step) {
                r.blocked = Some(why.clone());
                r.selected = false;
            }
        }
    }
}

/// Quits the apps and what they started. For each: was anything of it running since the scan?
/// Only then may its files have changed by themselves. None when it did not quit.
fn quit_all(
    env: &Env,
    plans: &[&Plan],
    jobs: &[Vec<services::Job>],
    loaded: &HashMap<String, Option<i32>>,
    paused: &mut Paused,
    force: bool,
    ctl: &Ctl,
) -> Vec<Option<bool>> {
    let before = Running::scan(env);
    let one = |(p, j): (&&Plan, &Vec<services::Job>)| {
        ctl.say(format!("Quitting {}", p.identity.app.name));
        let stopped = paused.0.len();
        paused.stop(env, p, j, loaded);
        // An app may also run programs from its data folder.
        let mut places = vec![p.identity.app.path.clone()];
        places.extend(
            p.items
                .iter()
                .filter(|i| i.active() && !i.document)
                .map(|i| i.path.clone()),
        );
        let ran = !p.running.is_empty()
            || paused.0.len() > stopped
            || places.iter().any(|d| !before.pids_in(d).is_empty());
        let wait = Duration::from_secs(if force { 5 } else { 12 });
        let mut left = quit(env, &places, force, wait);
        if !left.is_empty() {
            // Not stopped at first, because Owl cannot start these again; the app does.
            let inside = registered(p, loaded);
            if !inside.is_empty() {
                for l in &inside {
                    let _ = services::unload(env, l);
                }
                left = quit(env, &places, force, wait);
            }
        }
        left.is_empty().then_some(ran)
    };
    plans.iter().zip(jobs).map(one).collect()
}

pub fn run(env: &Env, plans: &[Plan], mode: Mode, force: bool, ctl: &Ctl) -> Outcome {
    let after = After {
        told: &|_| {},
        skip: &Ctl::default(),
    };
    run_telling(env, plans, mode, force, ctl, &after)
}

/// What happens once everything is removed and only the check for what is left remains.
pub struct After<'a> {
    /// Gets the result before the check, which can take a while. Not called when nothing was changed.
    pub told: &'a dyn Fn(&Report),
    /// Ends the check. The removal itself is not affected.
    pub skip: &'a Ctl,
}

pub fn run_telling(
    env: &Env,
    plans: &[Plan],
    mode: Mode,
    force: bool,
    ctl: &Ctl,
    after: &After,
) -> Outcome {
    let mut out = Outcome {
        report: Report::default(),
        residue: vec![],
        still_running: vec![],
    };
    // Hold the operation lock before stopping services or quitting apps.
    let Some(mut op_lock) = crate::journal::Lock::take(env) else {
        out.report =
            Report::refused("Owl is already removing something. Try again when it is done");
        return out;
    };
    // Any app whose bundle cannot be removed stays installed and keeps protecting shared data.
    let fresh_env = ops::checked_environment(env)
        .map(|(_, e)| e)
        .unwrap_or_else(|_| env.clone());
    let guard = crate::safety::Guard::new(&fresh_env);
    let mut allowed_plans: Vec<&Plan> = Vec::new();
    let mut staying: Vec<Other> = Vec::new();
    for p in plans {
        if !p.reset && fsutil::exists(&p.identity.app.path) {
            let app_item = p.items.iter().find(|i| i.path == p.identity.app.path);
            let reason = match app_item {
                None => Some("the app itself is not selected for removal".to_owned()),
                Some(i) if !i.active() => Some(
                    i.blocked
                        .clone()
                        .unwrap_or_else(|| "the app itself is not selected for removal".into()),
                ),
                Some(i) => guard.check(&i.path, i.scope).err(),
            };
            if let Some(why) = reason {
                out.report.kept.push(crate::ops::Failure {
                    what: env.pretty(&p.identity.app.path),
                    why,
                });
                staying.extend(Identity::light(&p.identity.app.path));
                continue;
            }
        }
        allowed_plans.push(p);
    }
    if allowed_plans.is_empty() {
        return out;
    }
    let mut others = installed(env, &allowed_plans, &staying);
    // Services are read fresh; a helper may have started or ended since the scan.
    let loaded = services::loaded(env);
    let mut jobs: Vec<Vec<services::Job>> = allowed_plans
        .iter()
        .map(|p| {
            services::of_app_checked(env, &p.identity, &others)
                .into_iter()
                .filter_map(|(j, claim)| match claim {
                    services::JobClaim::Mine(_) => Some(j),
                    services::JobClaim::Shared(_) => None,
                })
                .collect()
        })
        .collect();
    let mut paused = Paused::default();
    let active = quit_all(env, &allowed_plans, &jobs, &loaded, &mut paused, force, ctl);
    let still = active
        .iter()
        .zip(&allowed_plans)
        .filter(|(a, _)| a.is_none());
    out.still_running = still.map(|(_, p)| p.identity.app.name.clone()).collect();
    if !out.still_running.is_empty() {
        let resume_err = paused.resume(env);
        out.report = Report::refused(format!(
            "{} did not quit. It may be asking you to save something",
            out.still_running.join(" and ")
        ));
        out.report.failed.extend(resume_err);
        return out;
    }
    let needed = Needed::find(env, &allowed_plans, &others, staying, ctl);
    if ctl.stopped() {
        out.report.cancelled = true;
        out.report.failed.extend(paused.resume(env));
        return out;
    }
    let mut waiting: Vec<Vec<Item>> = vec![Vec::new(); allowed_plans.len()];
    let mut waiting_regs: Vec<Vec<Reg>> = vec![Vec::new(); allowed_plans.len()];
    let mut gone: Vec<PathBuf> = Vec::new();
    let mut changed: Vec<&Plan> = Vec::new();
    let mut profiles = Profiles::default();
    for (n, (p, active)) in allowed_plans
        .iter()
        .zip(active.into_iter().flatten())
        .enumerate()
    {
        // Something may have left inside a folder of the app before.
        let mut items: Vec<Item> = (p.items.iter())
            .filter(|i| i.active() && !gone.iter().any(|g| i.path.starts_with(g)))
            .cloned()
            .collect();
        // The app may also have ended a moment before the scan.
        if wait_for_settings(&fresh_env, &p.identity, &items, ctl) || active {
            let app = &p.identity.app.path;
            settle(&fresh_env, app, &mut items, &mut out.report.failed, ctl);
            items.extend(late_settings(&fresh_env, p, &allowed_plans, &others, ctl));
        }
        // What an app needs that is still there goes after that app, or not at all.
        let ready = std::mem::take(&mut waiting[n]);
        items.extend(
            ready
                .into_iter()
                .filter(|i| !gone.iter().any(|g| i.path.starts_with(g))),
        );
        items.retain(|i| match needed.by(&i.path, &needed.items, n) {
            None => true,
            Some((m, _)) if m > n && m < waiting.len() => {
                let with: Vec<_> = (jobs[n].iter())
                    .filter(|j| j.plist.starts_with(&i.path))
                    .cloned()
                    .collect();
                jobs[m].extend(with);
                waiting[m].push(i.clone());
                false
            }
            Some((_, why)) => {
                out.report.kept.push(crate::ops::Failure {
                    what: env.pretty(&i.path),
                    why,
                });
                false
            }
        });
        // Never replace reviewed items with their unreviewed parent directory.
        let lead = !p.reset && items.iter().any(|i| i.path == p.identity.app.path);
        items.sort_by_key(|i| i.path != p.identity.app.path);
        let mut extra: Vec<Step> = Vec::new();
        for j in std::mem::take(&mut jobs[n]) {
            if items.iter().any(|i| j.plist.starts_with(&i.path)) {
                let was_loaded = if j.system {
                    services::system_loaded(env, &j.label)
                } else {
                    loaded.contains_key(&j.label)
                };
                extra.push(Step::Unload {
                    label: j.label,
                    plist: j.plist,
                    system: j.system,
                    was_loaded,
                });
            }
        }
        if lead {
            for label in registered(p, &loaded) {
                if !extra
                    .iter()
                    .any(|s| matches!(s, Step::Unload { label: l, .. } if *l == label))
                {
                    extra.push(Step::Unload {
                        label,
                        plist: PathBuf::new(),
                        system: false,
                        was_loaded: false,
                    });
                }
            }
        }
        let mut extra_meta: Vec<Option<serde_json::Value>> = vec![None; extra.len()];
        let mut chosen: Vec<Reg> = (p.regs.iter())
            .filter(|r| r.selected && r.blocked.is_none())
            .filter(|r| lead || !matches!(r.step, Step::Unregister { .. }))
            .cloned()
            .collect();
        chosen.append(&mut waiting_regs[n]);
        chosen.retain(|r| match needed.by(&r.step, &needed.steps, n) {
            None => true,
            Some((m, _)) if m > n && m < waiting_regs.len() => {
                waiting_regs[m].push(r.clone());
                false
            }
            Some((_, why)) => {
                out.report.kept.push(crate::ops::Failure {
                    what: r.title.clone(),
                    why,
                });
                false
            }
        });
        one_edit_each(&mut chosen);
        let edits = chosen.clone();
        for r in chosen {
            let step = match r.step {
                Step::Lines { file, lines } => {
                    let lines = profiles.moved(&file, lines);
                    if lines.is_empty() {
                        continue;
                    }
                    Step::Lines { file, lines }
                }
                s => s,
            };
            extra.push(step);
            extra_meta.push(r.meta);
        }
        let name = &p.identity.app.name;
        let (title, kind) = if p.reset {
            (format!("Reset {name}"), "reset")
        } else {
            (format!("Uninstall {name}"), "uninstall")
        };
        let paths: Vec<PathBuf> = items.iter().map(|i| i.path.clone()).collect();
        let mut about = serde_json::to_value(&p.identity).ok();
        if !p.reset
            && mode == Mode::Recoverable
            && let Some(about) = about.as_mut().and_then(|v| v.as_object_mut())
            && let Some(t) = crate::trace::saved(env, &p.identity.app.id)
        {
            about.insert("trace".into(), t);
        }
        let work = Work {
            title,
            kind,
            mode,
            app: about,
            items,
            extra,
            lead,
            keep_groups: vec![],
            extra_meta,
        };
        let (r, returned) = ops::execute_locked(env, work, ctl, op_lock);
        op_lock = returned;
        gone.extend(paths.into_iter().filter(|p| !fsutil::exists(p)));
        let stop = r.cancelled;
        if !r.ids.is_empty() {
            changed.push(p);
            if !lead || !fsutil::exists(&p.identity.app.path) {
                profiles.learn(&edits, &r.failed, env);
            }
        }
        out.report.merge(r);
        if !p.reset && fsutil::exists(&p.identity.app.path) {
            others.extend(Identity::light(&p.identity.app.path));
        }
        if stop {
            break;
        }
    }
    tidy(&fresh_env, &guard, &gone, &others);
    drop(op_lock);
    out.report.failed.extend(paused.resume(env));
    if !changed.is_empty() {
        (after.told)(&out.report);
    }
    let listed = regs::forget_emptied(env, &gone);
    // Only now, when no app that leaves can count as one that still needs something.
    check_residue(env, plans, &changed, &listed, &mut out, (ctl, after.skip));
    out
}

/// Searches once more for what is left of each app, and says every place only once.
fn check_residue(
    env: &Env,
    plans: &[Plan],
    changed: &[&Plan],
    listed: &regs::Bundles,
    out: &mut Outcome,
    (ctl, skip): (&Ctl, &Ctl),
) {
    let reviewed: Vec<&Plan> = plans.iter().collect();
    for p in changed {
        let app = &p.identity.app;
        ctl.say(format!("Checking what is left of {}", app.name));
        let left = (!skip.stopped())
            .then(|| verify_with(env, p, &reviewed, &out.report, listed, skip))
            // Half a check would say that less is left than there is.
            .filter(|_| !skip.stopped());
        // What two apps used is said once.
        let said = |l: &Left| {
            l.what.contains('/')
                && out
                    .residue
                    .iter()
                    .any(|(_, r)| r.left.iter().any(|x| x.what == l.what))
        };
        if let Some(mut left) = left {
            let all = left.left.len();
            left.left.retain(|l| !said(l));
            left.elsewhere += all - left.left.len();
            out.residue.push((app.name.clone(), left));
        }
        // The history keeps the record for an undo. Another copy of the app still needs it.
        let copy = || {
            identity::others(env, std::slice::from_ref(&app.path))
                .iter()
                .any(|o| o.id.eq_ignore_ascii_case(&app.id))
        };
        if !p.reset
            && !fsutil::exists(&app.path)
            && !copy()
            && let Err(e) = crate::trace::forget(env, &app.id)
        {
            out.report.failed.push(crate::ops::Failure {
                what: format!("Install Trace for {}", app.name),
                why: e,
            });
        }
    }
}

/// Removes developers' folders that are empty now. Only `rmdir`, so nothing can be lost, and an
/// undo makes the folder again.
fn tidy(env: &Env, guard: &crate::safety::Guard, gone: &[PathBuf], others: &[Other]) {
    for p in find::emptied(env, gone, others) {
        if guard.check(&p, crate::safety::Scope::Uninstall).is_err() {
            continue;
        }
        // The Finder's note about how the folder looks. Without it `rmdir` succeeds.
        let _ = std::fs::remove_file(p.join(".DS_Store"));
        let _ = std::fs::remove_dir(&p);
    }
}

/// How to find and delete a keychain item by hand.
fn in_keychain(service: &str, account: &str) -> String {
    let with = if account.is_empty() {
        String::new()
    } else {
        format!(" with the account \"{account}\"")
    };
    format!("In Keychain Access, search for \"{service}\" and delete the item{with}")
}

const LATE: &str = "It came after the scan";
const EDIT_LINES: &str = "Edit the file yourself if the lines are no longer needed";

/// Something chosen for removal is there: the same as before, or a new one in its place?
fn still_there(old: &Item) -> &'static str {
    if old.id.is_some() && crate::fsutil::FileId::of(&old.path) == old.id {
        "It is still there after the removal"
    } else {
        "It was created again after the removal"
    }
}

fn advice(why: &str) -> String {
    if why.contains("Full Disk Access") {
        "Allow Full Disk Access for Owl in System Settings > Privacy & Security, then scan again"
    } else if why.contains("App Management") {
        "Allow Owl under App Management, then scan again"
    } else if why.contains("could not inspect") {
        "Check access and scan again"
    } else if why.contains("you stopped") {
        "Try again"
    } else if why.contains("System Integrity") {
        "Leave it. macOS manages it"
    } else if why.contains("is running") {
        "Quit it and try again"
    } else if ["uses", "same", "installed", "keeps files"]
        .iter()
        .any(|w| why.contains(w))
    {
        "Leave it. Another app needs it"
    } else if why.contains("password") || why.contains("credentials") {
        "Delete it in Finder if you are sure you no longer need it"
    } else {
        "Show it in Finder and decide yourself"
    }
    .into()
}

/// Why something of an app that was to go is still there, and what to do about it. `now` is what a
/// search says about it, `old` what the plan said.
fn left_over(env: &Env, p: &Plan, now: &Item, old: Option<&Item>, rep: &Report) -> Left {
    let what = env.pretty(&now.path);
    let app = &p.identity.app;
    // Its own data stays with an app that could not be removed.
    let stuck = !p.reset && now.path != app.path && fsutil::exists(&app.path);
    let failed = rep.failed.iter().find(|f| f.what == what);
    let kept = rep.kept.iter().find(|k| k.what == what);
    let own = || Left {
        what: what.clone(),
        why: format!("Kept: {} is still installed", app.name),
        action: "Try again".into(),
        root_only: false,
        path: None,
    };
    let why = if let Some(b) = &now.blocked {
        format!("Kept: {b}")
    } else if let Some(f) = failed {
        format!("Could not be removed: {}", f.why)
    } else if let Some(b) = old.and_then(|o| o.blocked.as_ref()) {
        format!("Kept: {b}")
    } else if let Some(k) = kept {
        if stuck && k.why == uses(&app.name) {
            return own();
        }
        format!("Kept: {}", k.why)
    } else if old.is_some_and(|o| !o.selected) {
        if now.document {
            "Kept: it may be your own work".into()
        } else {
            format!("Kept: you did not select it ({})", now.why)
        }
    } else if stuck && old.is_some() {
        return own();
    } else if rep.cancelled && old.is_some() {
        "Kept: you stopped before it was removed".into()
    } else {
        old.map_or(LATE, still_there).into()
    };
    let action = if old.is_none_or(|o| o.selected) || now.blocked.is_some() {
        advice(&why)
    } else if p.reset || fsutil::exists(&app.path) {
        "Select it and remove it if you do not need it".into()
    } else {
        // Once the app is gone, it cannot be chosen in Owl any more.
        "Delete it in Finder if you are sure you no longer need it".into()
    };
    Left {
        what,
        why,
        action,
        root_only: false,
        path: None,
    }
}

/// What lies in a folder and was in no plan. Folders that hold planned items are looked into.
fn unplanned(dir: &Path, planned: &[&Item]) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for c in fsutil::list(dir) {
        if fsutil::name(&c) == ".DS_Store" || planned.iter().any(|i| i.path == c) {
            continue;
        }
        if planned.iter().any(|i| i.path.starts_with(&c)) {
            v.extend(unplanned(&c, planned));
        } else {
            v.push(c);
        }
    }
    v
}

/// Searches again from scratch, with the identity taken before the removal. `all` are the plans
/// that were carried out together, this one among them.
pub fn verify(env: &Env, p: &Plan, all: &[&Plan], rep: &Report) -> Residue {
    verify_with(env, p, all, rep, &regs::Bundles::default(), &Ctl::default())
}

/// The same with a list of bundles that was read after the removal.
fn verify_with(
    env: &Env,
    p: &Plan,
    all: &[&Plan],
    rep: &Report,
    listed: &regs::Bundles,
    ctl: &Ctl,
) -> Residue {
    let id = &p.identity;
    let others = identity::others(env, std::slice::from_ref(&id.app.path));
    let mut r = Residue::default();
    let found = find::search(env, id, &others, ctl);
    let planned: Vec<&Item> = all.iter().flat_map(|p| &p.items).collect();
    for i in found.items {
        if p.reset && !p.items.iter().any(|x| x.path == i.path) {
            continue;
        }
        let own = p.items.iter().any(|x| x.path == i.path);
        if !own && planned.iter().any(|x| i.path.starts_with(&x.path)) {
            // Said about that item, below or under the other app, unless that app is still there.
            let holder = all.iter().find(|q| {
                !std::ptr::eq(**q, p)
                    && !q.reset
                    && fsutil::exists(&q.identity.app.path)
                    && q.items.iter().any(|x| i.path.starts_with(&x.path))
            });
            // Where this plan lists what is inside, that is said one by one below.
            let opened = p.items.iter().any(|x| x.path.starts_with(&i.path));
            if let Some(q) = holder.filter(|_| !opened) {
                let why = match &i.blocked {
                    Some(b) => format!("Kept: {b}"),
                    None => format!("Kept: {} is still installed", q.identity.app.name),
                };
                r.left.push(Left {
                    what: env.pretty(&i.path),
                    action: advice(&why),
                    why,
                    root_only: false,
                    path: None,
                });
            } else if !opened {
                r.elsewhere += 1;
            }
            continue;
        }
        if !own && planned.iter().any(|x| x.path.starts_with(&i.path)) {
            // Its contents were listed in its place, and are looked at one by one below.
            let listed = |x: &&&Item| x.path.starts_with(&i.path) && fsutil::exists(&x.path);
            r.elsewhere += planned.iter().filter(listed).count();
            for c in unplanned(&i.path, &planned) {
                r.left.push(Left {
                    what: env.pretty(&c),
                    why: LATE.into(),
                    action: advice(LATE),
                    root_only: false,
                    path: None,
                });
            }
            continue;
        }
        let old = p.items.iter().find(|x| x.path == i.path);
        r.left.push(left_over(env, p, &i, old, rep));
    }
    // Keep checking every path from the original plan, even if its receipt/cask/trace was just removed.
    for old in &p.items {
        if !fsutil::exists(&old.path) {
            continue;
        }
        let shown = env.pretty(&old.path);
        if r.left.iter().any(|l| l.what == shown) {
            continue;
        }
        // What this app was the last to need may still be of use to one that had to go with it.
        let stays = all
            .iter()
            .find(|q| !std::ptr::eq(**q, p) && !q.reset && fsutil::exists(&q.identity.app.path));
        let mut left = left_over(env, p, old, Some(old), rep);
        if let Some(q) = stays.filter(|_| !old.selected && !old.document && !p.reset) {
            let why = format!(
                "Kept: you did not select it, and {} is still installed",
                q.identity.app.name
            );
            left.action = advice(&why);
            left.why = why;
        }
        r.left.push(left);
    }
    if !p.reset {
        let gone: Vec<PathBuf> = p
            .items
            .iter()
            .filter(|i| i.active())
            .map(|i| i.path.clone())
            .collect();
        for d in find::emptied(env, &gone, &others) {
            r.left.push(Left {
                what: env.pretty(&d),
                why: "The folder is empty now, but Owl may not remove it".into(),
                action: "Delete it in Finder".into(),
                root_only: false,
                path: None,
            });
        }
        let app_stays = fsutil::exists(&id.app.path);
        for g in &p.regs {
            if regs::present_for(env, &g.step, Some(p.identity.main_id()), listed) {
                let kept = rep.kept.iter().find(|k| k.what == g.title);
                let f = rep.failed.iter().find(|f| f.what == g.step.describe(env));
                if g.selected && g.blocked.is_none() && !lines_there(p, &g.step) {
                    continue;
                }
                let own = kept.is_none_or(|k| k.why == uses(&id.app.name));
                if g.selected && f.is_none() && own && app_stays {
                    r.left.push(Left {
                        what: g.title.clone(),
                        why: format!("Kept: {} is still installed", id.app.name),
                        action: "Try again".into(),
                        root_only: false,
                        path: None,
                    });
                    continue;
                }
                if let Some(k) = kept {
                    let why = format!("Kept: {}", k.why);
                    r.left.push(Left {
                        what: g.title.clone(),
                        action: advice(&why),
                        why,
                        root_only: false,
                        path: None,
                    });
                    continue;
                }
                let why = match f {
                    Some(f) => format!("Could not be removed: {}", f.why),
                    None if let Some(b) = &g.blocked => format!("Kept: {b}"),
                    None if !g.selected && matches!(g.step, Step::Lines { .. }) => {
                        format!("Kept: you did not select it ({})", g.why)
                    }
                    None if !g.selected => "Kept: you did not select it".into(),
                    None => "macOS still lists it".into(),
                };
                // The app is gone, so nothing can be chosen in Owl any more.
                let by_hand;
                let action = match &g.step {
                    Step::Keychain {
                        service, account, ..
                    } => {
                        let how = in_keychain(service, account);
                        by_hand = if g.selected {
                            how
                        } else {
                            format!("If you no longer need it: {how}")
                        };
                        &by_hand
                    }
                    _ if g.selected => "Scan again after the next login",
                    Step::Lines { .. } => EDIT_LINES,
                    Step::Privacy { .. } => "Remove it in System Settings > Privacy & Security",
                    Step::LoginItem { .. } => regs::LOGIN_ITEMS,
                    Step::Unregister { .. } => {
                        "Run Maintenance > Rebuild the Launch Services database"
                    }
                    _ => "Leave it, or change it in the Dock or in Finder",
                };
                r.left.push(Left {
                    what: g.title.clone(),
                    why,
                    action: match &g.blocked {
                        Some(b) => advice(b),
                        None => action.into(),
                    },
                    root_only: false,
                    path: None,
                });
            }
        }
        // The copy in the Trash is listed for as long as it lies there. That is no leftover.
        if env.live {
            let mut places: Vec<PathBuf> = p
                .items
                .iter()
                .filter(|i| i.active())
                .map(|i| i.path.clone())
                .collect();
            places.push(id.app.path.clone());
            for p_ls in listed.in_emptied(&places) {
                let what = format!("Launch Services record for {}", env.pretty(&p_ls));
                if !r.left.iter().any(|l| l.what == what) {
                    r.left.push(Left {
                        what,
                        why: "macOS still lists this app bundle or nested app".into(),
                        action: "Run Maintenance > Rebuild the Launch Services database".into(),
                        root_only: false,
                        path: None,
                    });
                }
            }
        }
        for f in &rep.failed {
            if f.what.starts_with("Privacy permissions") {
                r.left.push(Left {
                    what: f.what.clone(),
                    why: f.why.clone(),
                    action: "Remove it in System Settings > Privacy & Security".into(),
                    root_only: false,
                    path: None,
                });
            }
        }
        match services::loaded_checked(env) {
            Ok(loaded) => {
                for l in registered(p, &loaded) {
                    r.left.push(Left {
                        what: format!("Background item {l}"),
                        why: "launchd still has it loaded".into(),
                        action: "Log out and in again".into(),
                        root_only: false,
                        path: None,
                    });
                }
            }
            Err(e) => {
                r.unchecked.push(Left {
                    what: "launchd loaded jobs".into(),
                    why: e,
                    action: "Check running background items with launchctl list".into(),
                    root_only: false,
                    path: None,
                });
            }
        }
        if env.live && regs::notifications(env, id).is_none() {
            r.unchecked.push(Left {
                what: "Notification settings, if it has any".into(),
                why: "Owl could not see whether macOS keeps some".into(),
                action: regs::NOTIFICATIONS.into(),
                // Without Full Disk Access other places count already. With it, Owl cannot do better.
                root_only: true,
                path: None,
            });
        }
        for m in regs::manual(env, id) {
            r.left.push(Left {
                what: m.what,
                why: m.why,
                action: m.action,
                root_only: false,
                path: None,
            });
        }
        if id.app.path.exists() && !r.left.iter().any(|l| l.what == env.pretty(&id.app.path)) {
            r.left.push(Left {
                what: env.pretty(&id.app.path),
                why: "The app is still there".into(),
                action: "Try again".into(),
                root_only: false,
                path: None,
            });
        }
    }
    let root_dir = env.s("private/var/root");
    let vault = env.s(crate::helper::VAULT);
    let mut all_unread = found.unread;
    all_unread.sort();
    all_unread.dedup();
    for u in all_unread {
        // Owl's own data/vault folders are never unchecked residue.
        let listed = r.left.iter().any(|l| l.what == env.pretty(&u));
        if u.starts_with(&env.data) || u.starts_with(&vault) || listed {
            continue;
        }
        let is_root = u.starts_with(&root_dir);
        let (why, action) = if is_root {
            (
                "Only the root account can read this folder",
                "There is nothing for you to do. Only software that ran as root could have left something there",
            )
        } else {
            (
                "macOS did not let Owl look there",
                "Allow Full Disk Access for Owl to check it",
            )
        };
        r.unchecked.push(Left {
            what: env.pretty(&u),
            why: why.into(),
            action: action.into(),
            root_only: is_root,
            path: None,
        });
    }
    let hidden = regs::privacy_unchecked(env);
    if !hidden.is_empty() {
        let reset = p
            .regs
            .iter()
            .any(|g| g.selected && matches!(g.step, Step::Privacy { .. }))
            && !rep.cancelled
            && !rep
                .failed
                .iter()
                .any(|f| f.what.starts_with("Privacy permissions"));
        r.unchecked
            .push(privacy_unseen(env.full_disk_access(), reset));
    }
    for l in &mut r.left {
        l.path = shown_at(env, p, &l.what);
    }
    r
}

/// Are these lines of a shell profile still there? The same words may stand in lines that were
/// not chosen, so it counts them. True for every other step.
fn lines_there(p: &Plan, step: &Step) -> bool {
    let Step::Lines { file, lines } = step else {
        return true;
    };
    let Ok(text) = std::fs::read_to_string(file) else {
        return true;
    };
    let stay = |l: &str| {
        (p.regs.iter())
            .filter(|r| !r.selected || r.blocked.is_some())
            .filter_map(|r| match &r.step {
                Step::Lines { file: f, lines } if f == file => Some(lines),
                _ => None,
            })
            .flatten()
            .filter(|(_, x)| x == l)
            .count()
    };
    (lines.iter()).any(|(_, l)| text.split('\n').filter(|x| x == l).count() > stay(l))
}

/// The file behind what the report names, or the one that holds it.
fn shown_at(env: &Env, p: &Plan, what: &str) -> Option<PathBuf> {
    let path = if let Some(r) = what.strip_prefix("~/") {
        env.h(r)
    } else if let Some(r) = what.strip_prefix('/') {
        env.s(r)
    } else {
        p.regs.iter().find_map(|g| match &g.step {
            Step::Lines { file, .. } if g.title == what => Some(file.clone()),
            _ => None,
        })?
    };
    fsutil::exists(&path).then_some(path)
}

/// macOS 27 keeps the user's privacy permissions where Full Disk Access may not reach. After a
/// reset that macOS confirmed, that is worth a line, but nothing the user could do better.
fn privacy_unseen(fda: bool, reset: bool) -> Left {
    let (why, action) = match (fda, reset) {
        (false, _) => (
            "macOS did not let Owl look there",
            "Allow Full Disk Access for Owl to check it",
        ),
        (true, true) => (
            "macOS confirmed the reset, but lets no app read the list to check it",
            "System Settings > Privacy & Security shows what is allowed",
        ),
        (true, false) => (
            "They were not reset, and macOS lets no app read the list",
            "Remove it in System Settings > Privacy & Security",
        ),
    };
    Left {
        what: "Privacy permissions".into(),
        why: why.into(),
        action: action.into(),
        root_only: fda && reset,
        path: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_user_does_by_hand_has_a_button_to_the_right_place() {
        let button = |action: String| {
            let l = Left {
                action,
                ..Default::default()
            };
            l.place().map(|(.., url)| url)
        };
        let item = in_keychain("orbit", "orbit-user");
        assert!(item.contains("\"orbit\"") && item.contains("\"orbit-user\""));
        assert!(!in_keychain("orbit", "").contains("account"));
        for (action, end) in [
            (item, "Keychain%20Access.app"),
            (
                regs::NOTIFICATIONS.into(),
                "Notifications-Settings.extension",
            ),
            (regs::LOGIN_ITEMS.into(), "LoginItems-Settings.extension"),
            (
                privacy_unseen(true, true).action,
                "PrivacySecurity.extension",
            ),
            (advice("Full Disk Access"), "PrivacySecurity.extension"),
        ] {
            assert!(button(action).is_some_and(|url| url.ends_with(end)));
        }
        assert_eq!(button("Delete it in Finder".into()), None);
    }

    #[test]
    fn unseen_privacy_permissions_count_unless_they_were_reset() {
        for (fda, reset, counts) in [
            (true, true, false),
            (true, false, true),
            (false, true, true),
            (false, false, true),
        ] {
            let r = Residue {
                unchecked: vec![privacy_unseen(fda, reset)],
                ..Default::default()
            };
            assert_eq!(r.has_non_root_unchecked(), counts, "{fda} {reset}");
        }
    }
}
