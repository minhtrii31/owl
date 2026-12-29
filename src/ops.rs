//! Carrying out a removal and undoing it.
use crate::elevate::{Refused, Session};
use crate::env::Env;
use crate::fdops::{self, Spot};
use crate::fsutil::{self, Ctl, FileId};
use crate::helper::{Ask, RootItem, RootJob, VAULT};
use crate::item::Item;
use crate::journal::{self, Ending, Head, Lock, Log, Mode, Operation, Step};
use crate::regs;
use crate::running::Running;
use crate::safety::{Guard, Scope};
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize)]
pub struct Failure {
    pub what: String,
    pub why: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    /// The history entries, one per app, for whatever was changed.
    pub ids: Vec<u64>,
    pub done: usize,
    pub bytes: u64,
    pub failed: Vec<Failure>,
    pub kept: Vec<Failure>,
    /// Put back, but not as it was: what is different.
    pub notes: Vec<Failure>,
    pub cancelled: bool,
    /// Some files went to the vault, not to the Trash.
    pub vaulted: bool,
}

impl Report {
    pub fn merge(&mut self, b: Self) {
        self.ids.extend(b.ids);
        self.done += b.done;
        self.bytes += b.bytes;
        self.failed.extend(b.failed);
        self.kept.extend(b.kept);
        self.notes.extend(b.notes);
        self.cancelled |= b.cancelled;
        self.vaulted |= b.vaulted;
    }
    pub fn refused(why: impl Into<String>) -> Self {
        Self {
            failed: vec![Failure {
                what: "Nothing was changed".into(),
                why: why.into(),
            }],
            ..Default::default()
        }
    }
}

pub struct Work {
    pub title: String,
    pub kind: &'static str,
    pub mode: Mode,
    pub app: Option<serde_json::Value>,
    pub items: Vec<Item>,
    /// Registrations and services, in any order.
    pub extra: Vec<Step>,
    /// The first item is an app bundle; when it cannot be removed, its data stays.
    pub lead: bool,
    /// Duplicate sets whose surviving copy must remain verified during execution.
    pub keep_groups: Vec<crate::disk::Dupes>,
    /// Optional per-step metadata aligned with `extra` (such as Keychain persistent refs).
    pub extra_meta: Vec<Option<serde_json::Value>>,
}

/// The Trash on the same volume as `p`, so that moving never has to copy.
pub fn trash_for(env: &Env, p: &Path) -> Result<PathBuf, String> {
    let home = env.h(".Trash");
    if !env.live {
        std::fs::create_dir_all(&home).map_err(|e| e.to_string())?;
        return Ok(home);
    }
    let dev = |q: &Path| FileId::of(q).map(|i| i.dev);
    let target = dev(p).ok_or("it no longer exists")?;
    if dev(&home) == Some(target) {
        return Ok(home);
    }
    let mnt = mount_point(p).ok_or("its disk is not known")?;
    let dir = mnt.join(".Trashes").join(env.uid.to_string());
    fdops::make_dirs(&dir, 0o700)
        .map_err(|_| "its disk has no Trash; use Erase instead".to_owned())?;
    Ok(dir)
}

pub fn mount_point(p: &Path) -> Option<PathBuf> {
    let c = fsutil::cstr(p).ok()?;
    // SAFETY: statfs is plain data filled in by the call.
    unsafe {
        let mut s: libc::statfs = std::mem::zeroed();
        if libc::statfs(c.as_ptr(), &mut s) != 0 {
            return None;
        }
        let m = std::ffi::CStr::from_ptr(s.f_mntonname.as_ptr())
            .to_string_lossy()
            .into_owned();
        Some(PathBuf::from(m))
    }
}

/// A free name in the Trash. `taken` holds names already promised to other items of this operation.
fn trash_name(dir: &Path, name: &str, taken: &mut HashSet<PathBuf>) -> PathBuf {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && e.len() <= 12 => (s.to_owned(), format!(".{e}")),
        _ => (name.to_owned(), String::new()),
    };
    let mut n = 1;
    loop {
        let c = dir.join(if n == 1 {
            name.to_owned()
        } else {
            format!("{stem} {n}{ext}")
        });
        // The Trash is usually on a case-insensitive volume.
        let key = PathBuf::from(c.to_string_lossy().to_lowercase());
        if !fsutil::exists(&c) && taken.insert(key) {
            return c;
        }
        n += 1;
    }
}

/// Everything is checked again right before acting; the scan may be old.
fn recheck(
    env: &Env,
    guard: &Guard,
    run: &Running,
    stopping: &[PathBuf],
    open: &[PathBuf],
    it: &Item,
) -> Result<FileId, String> {
    if let Some(b) = &it.blocked {
        return Err(b.clone());
    }
    let id = it.id.ok_or("it no longer exists")?;
    match FileId::of(&it.path) {
        None => return Err("it no longer exists".into()),
        Some(now) if now != id => return Err(fdops::CHANGED.into()),
        _ => {}
    }
    guard.check(&it.path, it.scope)?;
    if it.unread {
        return Err(crate::item::UNREAD.into());
    }
    if it.root && !crate::item::for_root(it.scope) {
        return Err(crate::item::NOT_AS_ROOT.into());
    }
    let spot = Spot::exact(&it.path).map_err(|e| e.to_string())?;
    let version = it.tree.as_ref().ok_or(fdops::CHANGED)?;
    version
        .verify(&spot, &|| false)
        .map_err(|e| e.to_string())?;
    if !matches!(it.scope, Scope::Trash | Scope::Uninstall)
        && let Some((at, what)) = match it.scope {
            Scope::Clean => {
                version.precious_besides(|r| crate::clean::fetched(env, &it.path.join(r)))
            }
            _ => version.precious(),
        }
    {
        return Err(format!("it contains {what}: {}", env.pretty(&at)));
    }
    let owner = match it.scope {
        Scope::Clean => run.owner_of(env, &it.path).or_else(|| run.holds(&it.path)),
        Scope::Purge => run.builds(&it.path),
        _ => run.holds_besides(&it.path, stopping),
    };
    match owner {
        Some(a) => Err(format!("{a} is running")),
        None if it.scope == Scope::Clean && crate::sys::proc::any_open(open, &it.path) => {
            Err(crate::clean::OPEN.into())
        }
        None => Ok(id),
    }
}

fn why(env: &Env, p: &Path, e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(libc::EPERM | libc::EACCES) if crate::item::in_container(env, p) => {
            crate::item::NEEDS_FDA.into()
        }
        Some(libc::EPERM)
            if crate::safety::is_app(p) || p.ancestors().any(crate::safety::is_app) =>
        {
            "macOS blocked it. Allow Owl in System Settings > Privacy & Security > App Management"
                .into()
        }
        Some(libc::EPERM) => "macOS does not permit it".into(),
        Some(libc::EACCES) => "you do not have permission".into(),
        Some(libc::ENOSPC) => "the disk is full".into(),
        Some(libc::EROFS) => "the disk is read-only".into(),
        _ => e.to_string(),
    }
}

pub(crate) fn checked_environment(env: &Env) -> Result<(std::fs::File, Env), String> {
    let lock = crate::settings::Settings::lock(env)?;
    let mut fresh = env.clone();
    let settings = crate::settings::Settings::load_checked(env)?;
    std::sync::Arc::make_mut(&mut fresh.exclusions).extend(settings.exclusions);
    Ok((lock, fresh))
}

/// Runs the whole operation. Asks for a password first when anything needs it;
/// if that is refused, nothing at all has been changed.
pub fn execute(env: &Env, w: Work, ctl: &Ctl) -> Report {
    let Some(lock) = Lock::take(env) else {
        return Report::refused("Owl is already removing something. Try again when it is done");
    };
    execute_locked(env, w, ctl, lock).0
}

pub(crate) fn execute_locked(env: &Env, w: Work, ctl: &Ctl, lock: Lock) -> (Report, Lock) {
    let rep = execute_inner(env, w, ctl);
    (rep, lock)
}

fn execute_inner(env: &Env, w: Work, ctl: &Ctl) -> Report {
    let mut rep = Report::default();
    let (_settings, fresh) = match checked_environment(env) {
        Ok(v) => v,
        Err(e) => return Report::refused(e),
    };
    let env = &fresh;
    if w.extra
        .iter()
        .any(|s| matches!(s, Step::Move { .. } | Step::Erase { .. }))
    {
        return Report::refused(fdops::CHANGED);
    }
    let (guard, run) = (Guard::new(env), Running::scan(env));
    // The helper stops system services before it takes their files.
    let stopping: Vec<PathBuf> = w
        .extra
        .iter()
        .filter_map(|s| match s {
            Step::Unload {
                plist,
                system: true,
                ..
            } => crate::services::read(plist, true),
            _ => None,
        })
        .filter_map(|j| j.executable(env))
        .collect();
    // The scan may be old, and a program may have opened a cache since.
    let open = if w.items.iter().any(|i| i.scope == Scope::Clean) {
        crate::sys::proc::open_paths()
    } else {
        Vec::new()
    };
    let id = journal::new_id(env);
    let mut steps: Vec<(Step, Scope)> = Vec::new();
    let mut taken = HashSet::new();
    let mut going_paths: HashSet<PathBuf> = w.items.iter().map(|i| i.path.clone()).collect();
    let lead_path = w
        .lead
        .then(|| w.items.first().map(|i| i.path.clone()))
        .flatten();
    for it in &w.items {
        let r = recheck(env, &guard, &run, &stopping, &open, it).and_then(|fid| {
            if !w.keep_groups.is_empty() {
                crate::disk::check_keep_for_path(&w.keep_groups, &it.path, &going_paths, false)?;
            }
            let root = it.root;
            let (path, size) = (it.path.clone(), it.size);
            if w.mode == Mode::Erase || it.scope == Scope::Trash {
                return Ok(Step::Erase {
                    path,
                    id: fid,
                    size,
                    root,
                });
            }
            let to = if root {
                env.s(VAULT)
                    .join(id.to_string())
                    .join(steps.len().to_string())
            } else {
                trash_name(&trash_for(env, &path)?, &fsutil::name(&path), &mut taken)
            };
            Ok(Step::Move {
                from: path,
                to,
                id: fid,
                size,
                root,
            })
        });
        match r {
            Ok(s) => steps.push((s, it.scope)),
            Err(e) => {
                going_paths.remove(&it.path);
                rep.failed.push(Failure {
                    what: env.pretty(&it.path),
                    why: e,
                });
                if lead_path.as_ref() == Some(&it.path) {
                    // Without the app itself, removing its data would only break it.
                    return rep;
                }
            }
        }
    }
    let file_steps = steps.len();
    steps.extend(w.extra.iter().map(|s| (s.clone(), Scope::Uninstall)));
    let mut step_meta: Vec<Option<serde_json::Value>> = vec![None; file_steps];
    step_meta.extend(w.extra_meta.iter().cloned());
    let app_id = w
        .app
        .as_ref()
        .and_then(|v| v.get("app")?.get("id")?.as_str())
        .map(str::to_owned);
    if steps.is_empty() {
        return rep;
    }
    let mut session = None;
    if steps.iter().any(|(s, _)| s.root()) {
        let n = steps.iter().filter(|(s, _)| s.root()).count();
        match Session::open(
            env,
            &format!(
                "Owl needs an administrator to remove {} that belong to the system or all users.",
                fsutil::count(n, "item")
            ),
        ) {
            Ok(s) => session = Some(s),
            Err(Refused::Cancelled) => {
                rep.cancelled = true;
                rep.failed.push(Failure {
                    what: "Nothing was changed".into(),
                    why: Refused::Cancelled.to_string(),
                });
                return rep;
            }
            Err(e) => return Report::refused(e.to_string()),
        }
    }
    let head = Head {
        id,
        title: w.title.clone(),
        kind: w.kind.into(),
        mode: w.mode,
        app: w.app.clone(),
    };
    let plain: Vec<Step> = steps.iter().map(|(s, _)| s.clone()).collect();
    let mut log = match Log::begin(env, &head, &plain) {
        Ok(l) => l,
        Err(e) => {
            return Report::refused(format!(
                "the history could not be written ({}), so undo would be impossible",
                why(env, &env.data, &e)
            ));
        }
    };
    rep.ids = vec![id];
    let lead = lead_path.and_then(|p| plain.iter().position(|s| s.path() == Some(&p)));

    let mut log_error: Option<String> = None;
    let settle = |n: usize,
                  r: Result<u32, String>,
                  to: Option<PathBuf>,
                  log: &mut Log,
                  rep: &mut Report,
                  log_error: &mut Option<String>| {
        let mut ok = r.is_ok();
        match &r {
            Ok(flags) => {
                if let Err(e) = log.done(n, *flags, to) {
                    let msg = format!("completed on disk, but the history could not be saved: {e}");
                    rep.failed.push(Failure {
                        what: plain[n].describe(env),
                        why: msg.clone(),
                    });
                    *log_error = Some(msg);
                    ok = false;
                } else {
                    rep.done += usize::from(plain[n].counts());
                    rep.bytes += plain[n].size();
                    rep.vaulted |= matches!(plain[n], Step::Move { root: true, .. });
                }
            }
            Err(e) => {
                rep.failed.push(Failure {
                    what: plain[n].describe(env),
                    why: e.clone(),
                });
                if let Err(le) = log.fail(n, e) {
                    *log_error = Some(format!("the history could not be updated: {le}"));
                }
            }
        }
        ok
    };

    // 1. While the app is still in place: stop its jobs (only when their plist passed recheck),
    // and remove reversible registrations. Privacy reset is irreversible so it runs only after
    // the app and files have succeeded.
    let before = |s: &Step| match s {
        Step::Unload {
            system: false,
            plist,
            ..
        } => {
            // If this unload is paired with removing a plist file, only stop it when the file passed recheck.
            plist.as_os_str().is_empty()
                || !w.items.iter().any(|i| plist.starts_with(&i.path))
                || plain
                    .iter()
                    .any(|p| p.path().is_some_and(|fp| plist.starts_with(fp)))
        }
        Step::Disable { system: false, .. } | Step::LoginItem { .. } | Step::Unregister { .. } => {
            true
        }
        _ => false,
    };
    let mut pre = Vec::new();
    let mut pre_meta: std::collections::HashMap<usize, serde_json::Value> =
        std::collections::HashMap::new();
    for (n, s) in plain.iter().enumerate().filter(|(_, s)| before(s)) {
        if ctl.stopped() || log_error.is_some() {
            break;
        }
        let meta = step_meta.get(n).and_then(Option::as_ref);
        match regs::apply_ctx_with_env(env, Some(&fresh), s, app_id.as_deref(), meta) {
            Ok(note) => {
                if settle(n, Ok(0), None, &mut log, &mut rep, &mut log_error) {
                    if let Some(m) = note {
                        if let Err(le) = log.note(n, m.clone()) {
                            log_error = Some(format!("the history could not be updated: {le}"));
                            break;
                        }
                        pre_meta.insert(n, m);
                    }
                    pre.push(n);
                }
            }
            Err(e) => {
                settle(n, Err(e), None, &mut log, &mut rep, &mut log_error);
            }
        }
    }

    // 2. Files. The app goes first; if it cannot, everything done so far is put back.
    let mut ok = true;
    let ask = |only: Option<usize>,
               skip: Option<usize>,
               session: &mut Option<Session>,
               log: &mut Log,
               rep: &mut Report,
               log_error: &mut Option<String>|
     -> bool {
        let Some(s) = session else { return true };
        let pick = |n: usize| only.is_none_or(|o| o == n) && skip != Some(n);
        let version = |p: &Path| {
            let item = w.items.iter().find(|i| i.path == p);
            item.and_then(|i| i.tree.as_ref())
                .map_or(String::new(), crate::tree::Tree::digest)
        };
        let items: Vec<RootItem> = steps
            .iter()
            .enumerate()
            .filter(|(n, _)| pick(*n))
            .filter_map(|(n, (s, scope))| match s {
                Step::Move {
                    from,
                    id,
                    root: true,
                    ..
                } => Some(RootItem {
                    n,
                    path: from.clone(),
                    id: *id,
                    scope: *scope,
                    version: version(from),
                }),
                Step::Erase {
                    path,
                    id,
                    root: true,
                    ..
                } => Some(RootItem {
                    n,
                    path: path.clone(),
                    id: *id,
                    scope: *scope,
                    version: version(path),
                }),
                _ => None,
            })
            .collect();
        let jobs: Vec<RootJob> = plain
            .iter()
            .enumerate()
            .filter(|(n, _)| pick(*n))
            .filter_map(|(n, s)| match s {
                Step::Unload {
                    label,
                    plist,
                    system: true,
                    ..
                } => Some(RootJob {
                    n,
                    label: label.clone(),
                    plist: plist.clone(),
                }),
                _ => None,
            })
            .collect();
        if items.is_empty() && jobs.is_empty() {
            return true;
        }
        let mut waiting: HashSet<usize> = items
            .iter()
            .map(|i| i.n)
            .chain(jobs.iter().map(|j| j.n))
            .collect();
        let places: Vec<(usize, PathBuf, FileId)> =
            items.iter().map(|i| (i.n, i.path.clone(), i.id)).collect();
        let mut good = true;
        let r = s.ask(
            Ask::Remove {
                batch: id,
                keep: w.mode == Mode::Recoverable,
                jobs,
                items,
            },
            &mut |n, r| {
                waiting.remove(&n);
                good &= settle(n, r, None, log, rep, log_error);
            },
        );
        if let Err(e) = r {
            good = false;
            for n in waiting {
                // The helper ended before it could answer. What left its place was taken.
                let gone = places
                    .iter()
                    .any(|(m, p, id)| *m == n && FileId::of(p) != Some(*id));
                let r = if gone { Ok(0) } else { Err(e.clone()) };
                settle(n, r, None, log, rep, log_error);
            }
        }
        good
    };
    let act = |n: usize, log: &mut Log, rep: &mut Report, log_error: &mut Option<String>| -> bool {
        ctl.say(plain[n].describe(env));
        let item = plain[n]
            .path()
            .and_then(|p| w.items.iter().find(|i| i.path == p));
        let review = |path: &Path| {
            let i = item.ok_or(fdops::CHANGED)?;
            guard.check(path, i.scope)?;
            if !w.keep_groups.is_empty() {
                crate::disk::check_keep_for_path(&w.keep_groups, path, &going_paths, true)?;
            }
            i.tree.as_ref().ok_or_else(|| fdops::CHANGED.to_string())
        };
        match &plain[n] {
            Step::Move {
                from,
                to,
                id,
                root: false,
                ..
            } => {
                let mut at = to.clone();
                let r = (|| {
                    let a = Spot::exact(from).map_err(|e| why(env, from, &e))?;
                    let st = a.stat().map_err(|e| why(env, from, &e))?;
                    let parent_mode = from
                        .parent()
                        .and_then(|p| std::fs::symlink_metadata(p).ok())
                        .map(|m| {
                            use std::os::unix::fs::PermissionsExt;
                            m.permissions().mode() & 0o777
                        });
                    let mut note = serde_json::json!({
                        "parent_mode": parent_mode,
                        "mtime": st.st_mtime,
                        "mtime_nsec": st.st_mtime_nsec,
                        "size": st.st_size,
                    });
                    if st.st_mode & libc::S_IFMT == libc::S_IFDIR {
                        note["inside"] = serde_json::to_value(review(from)?.mark())
                            .map_err(|e| e.to_string())?;
                    } else if st.st_mode & libc::S_IFMT == libc::S_IFREG
                        && st.st_size <= 64 << 20
                        && let Ok(h) = crate::hash::file(from, None, &|| ctl.stopped())
                    {
                        note["sha256"] = serde_json::Value::String(crate::hash::hex(&h));
                    }
                    log.note(n, note)
                        .map_err(|e| format!("the history could not be written: {e}"))?;
                    loop {
                        if ctl.stopped() {
                            return Err("cancelled".into());
                        }
                        let b = Spot::open(&at).map_err(|e| why(env, from, &e))?;
                        review(from)?
                            .verify(&a, &|| ctl.stopped())
                            .map_err(|e| why(env, from, &e))?;
                        log.intent(n, st.st_flags, Some(at.clone()))
                            .map_err(|e| format!("the history could not be written: {e}"))?;
                        match fdops::move_exact(&a, &b, *id) {
                            Err(e) if e.raw_os_error() == Some(libc::EEXIST) => {
                                at = trash_name(
                                    to.parent().unwrap_or(to),
                                    &fsutil::name(to),
                                    &mut HashSet::from([PathBuf::from(
                                        at.to_string_lossy().to_lowercase(),
                                    )]),
                                );
                            }
                            r => return r.map_err(|e| why(env, from, &e)),
                        }
                    }
                })();
                settle(n, r, (at != *to).then_some(at), log, rep, log_error)
            }
            Step::Erase {
                path,
                id,
                root: false,
                ..
            } => {
                let r = review(path).and_then(|tree| {
                    if tree.id() != *id {
                        return Err(fdops::CHANGED.to_string());
                    }
                    Spot::exact(path)
                        .and_then(|a| tree.erase(&a, &|| ctl.stopped()))
                        .map(|()| 0)
                        .map_err(|e| why(env, path, &e))
                });
                settle(n, r, None, log, rep, log_error)
            }
            _ => true,
        }
    };
    if ctl.stopped() || log_error.is_some() {
        ok = false;
    } else if let Some(n) = lead {
        ok = if plain[n].root() {
            ask(
                Some(n),
                None,
                &mut session,
                &mut log,
                &mut rep,
                &mut log_error,
            )
        } else {
            act(n, &mut log, &mut rep, &mut log_error)
        };
    }
    if !ok {
        for n in pre.iter().rev() {
            match regs::undo_ctx_with_env(
                env,
                Some(&fresh),
                &plain[*n],
                app_id.as_deref(),
                pre_meta.get(n),
            ) {
                Ok(()) => {
                    if let Err(le) = log.undone(*n) {
                        rep.failed.push(Failure {
                            what: plain[*n].describe(env),
                            why: format!("reverted, but history could not be updated: {le}"),
                        });
                    }
                    rep.done = rep.done.saturating_sub(usize::from(plain[*n].counts()));
                }
                Err(e) => {
                    rep.failed.push(Failure {
                        what: plain[*n].describe(env),
                        why: format!("could not restore after failure: {e}"),
                    });
                }
            }
        }
        let reason = if ctl.stopped() {
            "cancelled before this step"
        } else if log_error.is_some() {
            "stopped because the history could not be updated"
        } else {
            "skipped, because the app itself could not be removed"
        };
        for n in (0..plain.len()).filter(|n| !pre.contains(n) && Some(*n) != lead) {
            let _ = log.fail(n, reason);
        }
        rep.cancelled = ctl.stopped();
        if let Err(le) = log.end(if rep.cancelled {
            Ending::Cancelled
        } else {
            Ending::Finished
        }) {
            rep.failed.push(Failure {
                what: "History".into(),
                why: format!("could not finalize history: {le}"),
            });
        }
        return rep;
    }
    if !ctl.stopped() && log_error.is_none() {
        ask(None, lead, &mut session, &mut log, &mut rep, &mut log_error);
    }
    if let Some(s) = &mut session {
        for (n, step) in plain.iter().enumerate() {
            if ctl.stopped() || log_error.is_some() {
                break;
            }
            if let Step::Disable {
                label,
                plist,
                system: true,
                ..
            } = step
            {
                let r = s.ask(
                    Ask::Disable {
                        job: RootJob {
                            n,
                            label: label.clone(),
                            plist: plist.clone(),
                        },
                    },
                    &mut |_, _| {},
                );
                settle(n, r.map(|()| 0), None, &mut log, &mut rep, &mut log_error);
            }
        }
    }
    drop(session);
    for n in (0..plain.len()).filter(|n| Some(*n) != lead) {
        if ctl.stopped() || log_error.is_some() {
            break;
        }
        let file_ok = act(n, &mut log, &mut rep, &mut log_error);
        // If moving a plist failed after unloading its paired job, reload the job.
        if !file_ok && let Some(fp) = plain[n].path() {
            for pn in pre.iter().rev() {
                if let Step::Unload {
                    plist,
                    system: false,
                    was_loaded: true,
                    ..
                } = &plain[*pn]
                    && plist.starts_with(fp)
                {
                    match regs::undo_ctx_with_env(
                        env,
                        Some(&fresh),
                        &plain[*pn],
                        app_id.as_deref(),
                        pre_meta.get(pn),
                    ) {
                        Ok(()) => {
                            if let Err(le) = log.undone(*pn) {
                                rep.failed.push(Failure {
                                    what: plain[*pn].describe(env),
                                    why: format!(
                                        "restarted after file stayed, but history could not be updated: {le}"
                                    ),
                                });
                            }
                        }
                        Err(e) => {
                            rep.failed.push(Failure {
                                what: plain[*pn].describe(env),
                                why: format!("could not restart service after file stayed: {e}"),
                            });
                        }
                    }
                }
            }
        }
    }

    // 3. Preferences and irreversible privacy resets (only after app/files succeeded).
    for (n, s) in plain.iter().enumerate() {
        if ctl.stopped() || log_error.is_some() {
            break;
        }
        if matches!(
            s,
            Step::Pref { .. } | Step::Lines { .. } | Step::Keychain { .. } | Step::Privacy { .. }
        ) {
            let meta = step_meta.get(n).and_then(Option::as_ref);
            match regs::apply_ctx_with_env(env, Some(&fresh), s, app_id.as_deref(), meta) {
                Ok(note) => {
                    if settle(n, Ok(0), None, &mut log, &mut rep, &mut log_error)
                        && let Some(m) = note
                        && let Err(le) = log.note(n, m)
                    {
                        log_error = Some(format!("the history could not be updated: {le}"));
                        break;
                    }
                }
                Err(e) => {
                    settle(n, Err(e), None, &mut log, &mut rep, &mut log_error);
                }
            }
        }
    }
    rep.cancelled = ctl.stopped();
    if (rep.cancelled || log_error.is_some())
        && let Some(op) = journal::load(env, id)
    {
        let why_left = if rep.cancelled {
            "cancelled before this step"
        } else {
            "stopped because the history could not be updated"
        };
        for r in op
            .records
            .iter()
            .filter(|r| r.state == journal::State::Planned)
        {
            let _ = log.fail(r.n, why_left);
        }
    }
    if let Err(le) = log.end(if rep.cancelled {
        Ending::Cancelled
    } else {
        Ending::Finished
    }) {
        rep.failed.push(Failure {
            what: "History".into(),
            why: format!("could not finalize history: {le}"),
        });
    }
    rep
}

/// Puts everything of an operation back. Never overwrites something new at the old place.
pub fn undo(env: &Env, id: u64, ctl: &Ctl) -> Report {
    let Some(_lock) = Lock::take(env) else {
        return Report::refused("Owl is already changing something. Try again when it is done");
    };
    let Some(op) = journal::load(env, id) else {
        return Report::refused("no such operation in the history");
    };
    if op.records.is_empty() && !op.kept.is_empty() {
        return Report {
            kept: op
                .kept
                .iter()
                .map(|(what, why)| Failure {
                    what: what.clone(),
                    why: why.clone(),
                })
                .collect(),
            ..Default::default()
        };
    }
    if !op.can_undo() {
        return Report::refused(if op.head.mode == Mode::Erase {
            "it was erased for good"
        } else {
            "nothing is left to put back"
        });
    }
    let mut session = None;
    if op.needs_root() {
        match Session::open(
            env,
            "Owl needs an administrator to put back items that belong to the system or all users.",
        ) {
            Ok(s) => session = Some(s),
            Err(e) => {
                return Report {
                    cancelled: e == Refused::Cancelled,
                    ..Report::refused(e.to_string())
                };
            }
        }
    }
    let mut log = match Log::reopen(env, id) {
        Ok(l) => l,
        Err(e) => return Report::refused(e.to_string()),
    };
    let mut rep = Report {
        ids: vec![id],
        ..Default::default()
    };
    let done: Vec<_> = op.returnable().cloned().collect();
    let mut notes = Vec::new();
    let mut emptied = Vec::new();
    let mut log_error: Option<String> = None;
    let mut settle = |n: usize, r: Result<(), String>, log_error: &mut Option<String>| {
        let Some(rec) = done.iter().find(|d| d.n == n) else {
            return;
        };
        match r {
            Ok(()) => {
                if let Err(e) = log.undone(n) {
                    let msg = format!("restored on disk, but the history could not be saved: {e}");
                    rep.failed.push(Failure {
                        what: rec.step.describe(env),
                        why: msg.clone(),
                    });
                    *log_error = Some(msg);
                } else {
                    rep.done += usize::from(rec.step.counts());
                    rep.bytes += rec.step.size();
                }
            }
            Err(e) => rep.failed.push(Failure {
                what: rec.step.describe(env),
                why: e,
            }),
        }
    };
    if let Some(s) = &mut session {
        for d in &done {
            if ctl.stopped() || log_error.is_some() {
                break;
            }
            if let Step::Disable {
                label,
                plist,
                system: true,
                ..
            } = &d.step
            {
                let r = s.ask(
                    Ask::Enable {
                        job: RootJob {
                            n: d.n,
                            label: label.clone(),
                            plist: plist.clone(),
                        },
                    },
                    &mut |_, _| {},
                );
                settle(d.n, r, &mut log_error);
            }
        }
    }
    for d in done.iter().rev() {
        if ctl.stopped() || log_error.is_some() {
            break;
        }
        if let Step::Move {
            from,
            to,
            id,
            root: false,
            ..
        } = &d.step
        {
            ctl.say(env.pretty(from));
            let r = restore(env, from, to, *id, d.flags, d.meta.as_ref()).map(|note| {
                notes.extend(note.into_iter().map(|why| Failure {
                    what: env.pretty(from),
                    why,
                }));
            });
            if r.is_ok() {
                emptied.push(to.clone());
            }
            settle(d.n, r, &mut log_error);
        }
    }
    if op.head.app.is_some() {
        regs::forget_emptied(env, &emptied);
    }
    // After the user's files, because services from the vault may refer to them.
    let in_vault = |s: &Step| s.root() && s.undoable() && !matches!(s, Step::Disable { .. });
    if !ctl.stopped()
        && log_error.is_none()
        && let Some(s) = session
            .as_mut()
            .filter(|_| done.iter().any(|d| in_vault(&d.step)))
    {
        let mut seen = HashSet::new();
        let r = s.ask(Ask::Restore { batch: id }, &mut |n, r| {
            seen.insert(n);
            settle(n, r.map(|_| ()), &mut log_error);
        });
        // The helper answers for everything the vault holds.
        let why = r
            .err()
            .unwrap_or_else(|| "the vault does not hold it".into());
        for d in done
            .iter()
            .filter(|d| in_vault(&d.step) && !seen.contains(&d.n))
        {
            settle(d.n, Err(why.clone()), &mut log_error);
        }
    }
    drop(session);
    let app_id = op
        .head
        .app
        .as_ref()
        .and_then(|v| v.get("app")?.get("id")?.as_str())
        .map(str::to_owned);
    for pass in [false, true] {
        // Launch Services must know the app again before jobs and login items refer to it.
        for d in &done {
            if ctl.stopped() || log_error.is_some() {
                break;
            }
            let late = matches!(
                d.step,
                Step::Unload { .. } | Step::Disable { .. } | Step::LoginItem { .. }
            );
            if matches!(d.step, Step::Move { .. } | Step::Erase { .. })
                || late != pass
                || d.step.root()
            {
                continue;
            }
            if d.step.undoable() {
                settle(
                    d.n,
                    regs::undo_ctx(env, &d.step, app_id.as_deref(), d.meta.as_ref()),
                    &mut log_error,
                );
            }
        }
    }
    if let Some(t) = op.head.app.as_ref().and_then(|v| v.get("trace"))
        && let Err(why) = crate::trace::put_back(env, t)
    {
        rep.failed.push(Failure {
            what: "Install Trace".into(),
            why,
        });
    }
    rep.cancelled = ctl.stopped();
    rep.notes = notes;
    rep
}

/// What is different about a folder in the Trash since it was moved there.
fn changed_inside(to: &Path, meta: Option<&serde_json::Value>) -> Vec<String> {
    // Older records did not remember this.
    let Some(mark) = meta
        .and_then(|m| m.get("inside"))
        .and_then(|m| serde_json::from_value(m.clone()).ok())
    else {
        return vec![];
    };
    let Ok(now) = Spot::exact(to).and_then(|s| crate::tree::Tree::read(&s, &|| false)) else {
        return vec!["Owl could not check whether it changed in the Trash".into()];
    };
    let (changed, gone) = now.since(&mark);
    let mut say = Vec::new();
    if let Some(first) = changed.first() {
        say.push(match changed.len() - 1 {
            0 => format!("{} changed in the Trash", first.display()),
            n => format!(
                "{} and {} changed in the Trash",
                first.display(),
                fsutil::count(n, "other file")
            ),
        });
    }
    if gone > 0 {
        say.push(format!(
            "{} deleted or replaced in the Trash",
            fsutil::count(gone, "item")
        ));
    }
    say
}

/// Puts one item back. Returns what is different about it now, if anything.
fn restore(
    env: &Env,
    from: &Path,
    to: &Path,
    id: FileId,
    flags: u32,
    meta: Option<&serde_json::Value>,
) -> Result<Vec<String>, String> {
    if !journal::local_path(env, from) || !journal::local_path(env, to) {
        return Err("The history refers to a path outside this Mac".into());
    }
    if FileId::of(from) == Some(id) {
        return Ok(vec![]);
    }
    if FileId::of(to) != Some(id) {
        return Err("it is no longer in the Trash".into());
    }
    let note = if fsutil::is_real_dir(to) {
        // The size of a folder says how many names it has, not whether the user's files changed.
        changed_inside(to, meta)
    } else {
        vec![]
    };
    if let Some(m) = meta.filter(|_| !fsutil::is_real_dir(to)) {
        if let Some(want_sha) = m.get("sha256").and_then(|v| v.as_str()) {
            let now_sha = crate::hash::file(to, None, &|| false)
                .map(|h| crate::hash::hex(&h))
                .map_err(|e| format!("could not verify the copy in the Trash: {e}"))?;
            if now_sha != want_sha {
                return Err("the copy in the Trash was modified after removal".into());
            }
        } else if let Some(want_size) = m.get("size").and_then(|v| v.as_i64()) {
            let now_size = std::fs::symlink_metadata(to)
                .map_err(|e| e.to_string())?
                .len() as i64;
            if now_size != want_size {
                return Err("the copy in the Trash was modified after removal".into());
            }
        }
    }
    if let Some(p) = from.parent() {
        let mode = meta
            .and_then(|m| m.get("parent_mode"))
            .and_then(|v| v.as_u64())
            .map_or(0o700, |v| (v & 0o777) as u16);
        fdops::make_dirs(p, mode).map_err(|e| why(env, p, &e))?;
    }
    let (a, b) = (
        Spot::open(to).map_err(|e| e.to_string())?,
        Spot::open(from).map_err(|e| e.to_string())?,
    );
    fdops::move_exact(&a, &b, id).map_err(|e| {
        if e.raw_os_error() == Some(libc::EEXIST) {
            "something new is in its place, so it stays in the Trash".into()
        } else {
            why(env, from, &e)
        }
    })?;
    fdops::relock_checked(&b, id, flags)
        .map_err(|e| format!("restored, but could not restore lock flags: {e}"))?;
    Ok(note)
}

/// Deletes the record of an operation. Files in the Trash stay there, but Owl can no longer put them back.
pub fn forget(env: &Env, id: u64) -> Result<(), String> {
    let Some(_lock) = Lock::take(env) else {
        return Err("Owl is already changing something. Try again when it is done".into());
    };
    let op = journal::load(env, id).ok_or("there is no such operation")?;
    let copies = |r: &journal::Record| {
        matches!(r.step, Step::Move { root: true, .. })
            && (matches!(r.state, journal::State::Done | journal::State::Planned) || r.in_doubt())
    };
    if op.records.iter().any(copies) && has_vault(env) {
        // Without the record nothing would know whose copies those are.
        return Err("it still has protected copies of system files. Delete those first".into());
    }
    journal::forget_unlocked(env, id).map_err(|e| e.to_string())
}

/// Deletes the vault copies of old operations, or all of them.
pub fn drop_vault(env: &Env, batches: Option<Vec<u64>>) -> Result<(), String> {
    let Some(lock) = Lock::take(env) else {
        return Err("Owl is already changing something. Try again when it is done".into());
    };
    drop_vault_locked(env, batches, &lock)
}

pub(crate) fn drop_vault_locked(
    env: &Env,
    batches: Option<Vec<u64>>,
    _lock: &Lock,
) -> Result<(), String> {
    let mut s = Session::open(
        env,
        "Owl needs an administrator to delete its protected copies.",
    )
    .map_err(|e| e.to_string())?;
    s.ask(Ask::DropVault { batches }, &mut |_, _| {})
}

pub fn has_vault(env: &Env) -> bool {
    fsutil::exists(&env.s(VAULT))
}

/// Removes selected items without anything app-specific around it.
pub fn remove_items(
    env: &Env,
    title: &str,
    kind: &'static str,
    items: &[Item],
    mode: Mode,
    ctl: &Ctl,
) -> Report {
    let selected: Vec<_> = items.iter().filter(|i| i.active()).cloned().collect();
    if selected.is_empty() && items.iter().any(|i| i.blocked.is_some()) {
        let Some(_lock) = Lock::take(env) else {
            return Report::refused("Owl is busy");
        };
        let head = Head {
            id: journal::new_id(env),
            title: title.into(),
            kind: kind.into(),
            mode,
            app: None,
        };
        let kept = items
            .iter()
            .filter_map(|i| {
                Some(Failure {
                    what: env.pretty(&i.path),
                    why: i.blocked.clone()?,
                })
            })
            .collect::<Vec<_>>();
        let record = || -> std::io::Result<()> {
            let mut log = Log::begin(env, &head, &[])?;
            for f in &kept {
                log.kept(&f.what, &f.why)?;
            }
            log.end(Ending::Finished)
        };
        return match record() {
            Ok(()) => Report {
                ids: vec![head.id],
                kept,
                ..Default::default()
            },
            Err(e) => Report::refused(e.to_string()),
        };
    }
    execute(
        env,
        Work {
            title: title.into(),
            kind,
            mode,
            app: None,
            items: selected,
            extra: vec![],
            lead: false,
            keep_groups: vec![],
            extra_meta: vec![],
        },
        ctl,
    )
}

pub fn latest_undoable(env: &Env) -> Option<Operation> {
    journal::all(env).into_iter().find(|o| {
        matches!(
            o.undo_state(env),
            // Unknown is the usual answer for the vault, which only root may look into.
            journal::UndoState::Full | journal::UndoState::Partial | journal::UndoState::Unknown
        )
    })
}
