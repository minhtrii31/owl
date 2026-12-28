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
    pub fn total(&self) -> (usize, u64) {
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
    let mut ids = Vec::new();
    for a in apps {
        let a = identity::bundle_path(a)?;
        ctl.say(format!("Reading {}", fsutil::name(&a)));
        let id = Identity::of(env, &a)
            .ok_or_else(|| format!("{} is not a complete app", env.pretty(&a)))?;
        if let Some(r) = refuse(env, &a, &id.app.id) {
            return Err(format!("{}: {r}", id.app.name));
        }
        ids.push(id);
    }
    let leaving: Vec<PathBuf> = ids.iter().map(|i| i.app.path.clone()).collect();
    let (others, unread_apps) = identity::others_checked(env, &leaving);
    let mut plans: Vec<Plan> = ids
        .into_iter()
        .map(|id| plan_one(env, id, &others, &unread_apps, ctl))
        .collect();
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

fn plan_one(env: &Env, id: Identity, others: &[Other], unread_apps: &[PathBuf], ctl: &Ctl) -> Plan {
    let found = find::search_with_inventory(env, &id, others, unread_apps, ctl);
    ctl.say("Checking what macOS remembers about the app");
    let folders: Vec<PathBuf> = found
        .items
        .iter()
        .filter(|i| i.blocked.is_none())
        .map(|i| i.path.clone())
        .collect();
    let regs = regs::find(env, &id, others, &folders);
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

#[derive(Clone, Debug, Default, Serialize)]
pub struct Left {
    pub what: String,
    pub why: String,
    pub action: String,
    /// True when only root can read this place, so Full Disk Access does not help.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    /// Closed to every app, so not something the user can change. Listed, but no failure.
    pub root_only: bool,
}

/// What a fresh search found after the removal.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Residue {
    pub left: Vec<Left>,
    /// What could not be checked at all.
    pub unchecked: Vec<Left>,
}

impl Residue {
    pub fn has_non_root_unchecked(&self) -> bool {
        self.unchecked.iter().any(|l| !l.root_only)
    }

    pub fn verdict(&self, name: &str) -> String {
        match (self.left.len(), self.unchecked.len()) {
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

pub fn run(env: &Env, plans: &[Plan], mode: Mode, force: bool, ctl: &Ctl) -> Outcome {
    let mut out = Outcome {
        report: Report::default(),
        residue: vec![],
        still_running: vec![],
    };
    // Hold the operation lock before stopping services or quitting apps.
    let Some(op_lock) = crate::journal::Lock::take(env) else {
        out.report =
            Report::refused("Owl is already removing something. Try again when it is done");
        return out;
    };
    let mut op_lock = Some(op_lock);
    // Any app whose bundle cannot be removed stays installed and keeps protecting shared data.
    let fresh_env = ops::checked_environment(env)
        .map(|(_, e)| e)
        .unwrap_or_else(|_| env.clone());
    let guard = crate::safety::Guard::new(&fresh_env);
    let mut allowed_plans: Vec<&Plan> = Vec::new();
    let mut blocked_apps: Vec<Other> = Vec::new();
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
                blocked_apps.push(Other {
                    path: p.identity.app.path.clone(),
                    name: p.identity.app.name.clone(),
                    id: p.identity.main_id().to_owned(),
                    ids: p.identity.ids.clone(),
                    names: p.identity.names.clone(),
                    team: p.identity.team.clone(),
                    groups: p.identity.groups.clone(),
                });
                continue;
            }
        }
        allowed_plans.push(p);
    }
    if allowed_plans.is_empty() {
        return out;
    }
    let leaving: Vec<PathBuf> = allowed_plans
        .iter()
        .map(|p| p.identity.app.path.clone())
        .collect();
    let mut others = identity::others(env, &leaving);
    others.extend(blocked_apps.iter().cloned());
    // Services are read fresh; a helper may have started or ended since the scan.
    let loaded = services::loaded(env);
    let jobs: Vec<Vec<services::Job>> = allowed_plans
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
    let before = Running::scan(env);
    let mut active: Vec<bool> = Vec::new();
    for (p, j) in allowed_plans.iter().zip(&jobs) {
        ctl.say(format!("Quitting {}", p.identity.app.name));
        let stopped = paused.0.len();
        paused.stop(env, p, j, &loaded);
        // An app may also run programs from its data folder.
        let mut places = vec![p.identity.app.path.clone()];
        places.extend(
            p.items
                .iter()
                .filter(|i| i.active() && !i.document)
                .map(|i| i.path.clone()),
        );
        // Did anything of the app run since the scan? Only then may its files have changed by themselves.
        active.push(
            !p.running.is_empty()
                || paused.0.len() > stopped
                || places.iter().any(|d| !before.pids_in(d).is_empty()),
        );
        let wait = Duration::from_secs(if force { 5 } else { 12 });
        let mut left = quit(env, &places, force, wait);
        if !left.is_empty() {
            // Not stopped at first, because Owl cannot start these again; the app does.
            let inside = registered(p, &loaded);
            if !inside.is_empty() {
                for l in &inside {
                    let _ = services::unload(env, l);
                }
                left = quit(env, &places, force, wait);
            }
        }
        if !left.is_empty() {
            out.still_running.push(p.identity.app.name.clone());
        }
    }
    if !out.still_running.is_empty() {
        let resume_err = paused.resume(env);
        out.report = Report::refused(format!(
            "{} did not quit. It may be asking you to save something",
            out.still_running.join(" and ")
        ));
        out.report.failed.extend(resume_err);
        return out;
    }
    let mut gone: Vec<PathBuf> = Vec::new();
    let mut changed: Vec<&Plan> = Vec::new();
    let mut edited_profiles: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for ((p, jobs), active) in allowed_plans.iter().zip(jobs).zip(active) {
        // Something may have left inside a folder of the app before, or be shared with a blocked app.
        let mut items: Vec<Item> = p
            .items
            .iter()
            .filter(|i| i.active() && !gone.iter().any(|g| i.path.starts_with(g)))
            .filter(|i| {
                if i.path == p.identity.app.path || blocked_apps.is_empty() {
                    return true;
                }
                match find::judge(&fsutil::name(&i.path), &p.identity, &blocked_apps) {
                    Some(find::Verdict::Shared(why)) => {
                        out.report.kept.push(crate::ops::Failure {
                            what: env.pretty(&i.path),
                            why,
                        });
                        false
                    }
                    _ => true,
                }
            })
            .cloned()
            .collect();
        // The app may also have ended a moment before the scan.
        if wait_for_settings(&fresh_env, &p.identity, &items, ctl) || active {
            let app = &p.identity.app.path;
            settle(&fresh_env, app, &mut items, &mut out.report.failed, ctl);
            items.extend(late_settings(&fresh_env, p, &allowed_plans, &others, ctl));
        }
        // Never replace reviewed items with their unreviewed parent directory.
        let lead = !p.reset && items.iter().any(|i| i.path == p.identity.app.path);
        items.sort_by_key(|i| i.path != p.identity.app.path);
        let mut extra: Vec<Step> = Vec::new();
        for j in jobs {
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
        for r in p
            .regs
            .iter()
            .filter(|r| r.selected && (lead || !matches!(r.step, Step::Unregister { .. })))
        {
            // If an earlier plan in this batch edited the same shell profile, re-resolve line indices by content.
            if let Step::Lines { file, lines } = &r.step
                && edited_profiles.contains(file)
                && let Ok(text) = std::fs::read_to_string(file)
            {
                let cur: Vec<&str> = text.split('\n').collect();
                let mut resolved = Vec::new();
                for (_, line) in lines {
                    let hits: Vec<usize> = cur
                        .iter()
                        .enumerate()
                        .filter(|(_, l)| **l == line.as_str())
                        .map(|(i, _)| i)
                        .collect();
                    if hits.len() == 1 {
                        resolved.push((hits[0], line.clone()));
                    } else {
                        resolved.clear();
                        break;
                    }
                }
                if !resolved.is_empty() {
                    resolved.sort_by_key(|(i, _)| *i);
                    extra.push(Step::Lines {
                        file: file.clone(),
                        lines: resolved,
                    });
                    extra_meta.push(r.meta.clone());
                    continue;
                }
            }
            if let Step::Lines { file, .. } = &r.step {
                edited_profiles.insert(file.clone());
            }
            extra.push(r.step.clone());
            extra_meta.push(r.meta.clone());
        }
        let name = &p.identity.app.name;
        let (title, kind) = if p.reset {
            (format!("Reset {name}"), "reset")
        } else {
            (format!("Uninstall {name}"), "uninstall")
        };
        let paths: Vec<PathBuf> = items.iter().map(|i| i.path.clone()).collect();
        let r = if let Some(lock) = op_lock.take() {
            let (r, returned) = ops::execute_locked(
                env,
                Work {
                    title,
                    kind,
                    mode,
                    app: serde_json::to_value(&p.identity).ok(),
                    items,
                    extra,
                    lead,
                    keep_groups: vec![],
                    extra_meta,
                },
                ctl,
                lock,
            );
            op_lock = Some(returned);
            r
        } else {
            ops::execute(
                env,
                Work {
                    title,
                    kind,
                    mode,
                    app: serde_json::to_value(&p.identity).ok(),
                    items,
                    extra,
                    lead,
                    keep_groups: vec![],
                    extra_meta,
                },
                ctl,
            )
        };
        gone.extend(paths.into_iter().filter(|p| !fsutil::exists(p)));
        let stop = r.cancelled;
        if !r.ids.is_empty() {
            changed.push(p);
        }
        out.report.merge(r);
        if stop {
            break;
        }
    }
    tidy(&fresh_env, &guard, &gone, &others);
    drop(op_lock);
    regs::forget_emptied(env, &gone);
    out.report.failed.extend(paused.resume(env));
    // Only now, when no app that leaves can count as one that still needs something.
    for p in changed {
        let app = &p.identity.app;
        ctl.say(format!("Checking what is left of {}", app.name));
        out.residue
            .push((app.name.clone(), verify(env, p, &out.report)));
        if mode == Mode::Erase
            && !p.reset
            && !fsutil::exists(&app.path)
            && let Err(e) = crate::trace::forget(env, &app.id)
        {
            out.report.failed.push(crate::ops::Failure {
                what: format!("Install Trace for {}", app.name),
                why: e,
            });
        }
    }
    out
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

fn advice(why: &str) -> String {
    if why.contains("Full Disk Access") {
        "Allow Full Disk Access for Owl in System Settings > Privacy & Security, then scan again"
    } else if why.contains("App Management") {
        "Allow Owl under App Management, then scan again"
    } else if why.contains("System Integrity") {
        "Leave it. macOS manages it"
    } else if why.contains("is running") {
        "Quit it and try again"
    } else if why.contains("uses") || why.contains("same") || why.contains("installed") {
        "Leave it. Another app needs it"
    } else if why.contains("password") || why.contains("credentials") {
        "Delete it in Finder if you are sure you no longer need it"
    } else {
        "Show it in Finder and decide yourself"
    }
    .into()
}

/// Searches again from scratch, with the identity taken before the removal.
pub fn verify(env: &Env, p: &Plan, rep: &Report) -> Residue {
    let id = &p.identity;
    let ctl = Ctl::default();
    let others = identity::others(env, std::slice::from_ref(&id.app.path));
    let mut r = Residue::default();
    let found = find::search(env, id, &others, &ctl);
    for i in found.items {
        if p.reset && !p.items.iter().any(|x| x.path == i.path) {
            continue;
        }
        let shown = env.pretty(&i.path);
        let old = p.items.iter().find(|x| x.path == i.path);
        let failed = rep.failed.iter().find(|f| f.what == shown);
        let why = if let Some(b) = &i.blocked {
            format!("Kept: {b}")
        } else if let Some(f) = failed {
            format!("Could not be removed: {}", f.why)
        } else if old.is_some_and(|o| !o.selected) {
            if i.document {
                "Kept: it may be your own work".into()
            } else {
                format!("Kept: you did not select it ({})", i.why)
            }
        } else {
            "It was created again after the removal".into()
        };
        let action = if old.is_some_and(|o| !o.selected) && i.blocked.is_none() {
            "Select it and remove it if you do not need it".into()
        } else {
            advice(&why)
        };
        r.left.push(Left {
            what: shown,
            why,
            action,
            root_only: false,
        });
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
        let failed = rep.failed.iter().find(|f| f.what == shown);
        let why = if let Some(b) = &old.blocked {
            format!("Kept: {b}")
        } else if let Some(f) = failed {
            format!("Could not be removed: {}", f.why)
        } else if !old.selected {
            if old.document {
                "Kept: it may be your own work".into()
            } else {
                format!("Kept: you did not select it ({})", old.why)
            }
        } else {
            "It is still there after the removal".into()
        };
        let action = if !old.selected && old.blocked.is_none() {
            "Select it and remove it if you do not need it".into()
        } else {
            advice(&why)
        };
        r.left.push(Left {
            what: shown,
            why,
            action,
            root_only: false,
        });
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
            });
        }
        for g in &p.regs {
            if regs::present_for(env, &g.step, Some(p.identity.main_id())) {
                let f = rep.failed.iter().find(|f| f.what == g.step.describe(env));
                let why = match f {
                    Some(f) => format!("Could not be removed: {}", f.why),
                    None if !g.selected => "Kept: you did not select it".into(),
                    None => "macOS still lists it".into(),
                };
                let action = if matches!(g.step, Step::Keychain { .. }) {
                    // The app is gone, so it cannot be chosen in Owl any more.
                    "Delete it in Keychain Access if you no longer need it"
                } else {
                    "Scan again after the next login"
                };
                r.left.push(Left {
                    what: g.title.clone(),
                    why,
                    action: action.into(),
                    root_only: false,
                });
            } else if !g.selected && matches!(g.step, Step::Lines { .. }) {
                r.left.push(Left {
                    what: g.title.clone(),
                    why: "Kept: you did not select it".into(),
                    action: "Edit the file yourself if the lines are no longer needed".into(),
                    root_only: false,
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
            for p_ls in regs::registered_in_emptied(&places) {
                let what = format!("Launch Services record for {}", env.pretty(&p_ls));
                if !r.left.iter().any(|l| l.what == what) {
                    r.left.push(Left {
                        what,
                        why: "macOS still lists this app bundle or nested app".into(),
                        action: "Run Maintenance > Rebuild Launch Services".into(),
                        root_only: false,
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
                    });
                }
            }
            Err(e) => {
                r.unchecked.push(Left {
                    what: "launchd loaded jobs".into(),
                    why: e,
                    action: "Check running background items with launchctl list".into(),
                    root_only: false,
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
            });
        }
        for m in regs::manual(env, id) {
            r.left.push(Left {
                what: m.what,
                why: m.why,
                action: m.action,
                root_only: false,
            });
        }
        if id.app.path.exists() && !r.left.iter().any(|l| l.what == env.pretty(&id.app.path)) {
            r.left.push(Left {
                what: env.pretty(&id.app.path),
                why: "The app is still there".into(),
                action: "Try again".into(),
                root_only: false,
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
        if u.starts_with(&env.data) || u.starts_with(&vault) {
            continue;
        }
        let is_root = u.starts_with(&root_dir);
        let (why, action) = if is_root {
            (
                "Only the root account can read this folder",
                "Full Disk Access does not help here; check as administrator if needed",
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
    r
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
