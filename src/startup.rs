//! What starts by itself: login items, launchd jobs and background items inside apps.
use crate::env::Env;
use crate::fsutil::{self, Ctl, name};
use crate::identity::{self, App};
use crate::item::Item;
use crate::journal::{Mode, Step};
use crate::ops::{self, Report, Work};
use crate::safety::Scope;
use crate::services::{self, Job};
use crate::sys::{codesign, loginitems};
use serde::Serialize;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Kind {
    LoginItem,
    /// `~/Library/LaunchAgents`
    Agent,
    /// `/Library/LaunchAgents`
    SharedAgent,
    /// `/Library/LaunchDaemons`
    Daemon,
    /// Registered by an app from inside its bundle.
    InApp,
}

impl Kind {
    pub fn title(self) -> &'static str {
        match self {
            Self::LoginItem => "Opens at login",
            Self::Agent => "Background items for you",
            Self::SharedAgent => "Background items for all users",
            Self::Daemon => "Services that run as administrator",
            Self::InApp => "Background items inside apps",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    pub kind: Kind,
    /// The owning app, or the program's name.
    pub name: String,
    pub label: String,
    pub plist: Option<PathBuf>,
    pub program: Option<PathBuf>,
    pub owner: Option<PathBuf>,
    /// Runs as root, in launchd's system domain.
    pub system: bool,
    pub loaded: bool,
    pub running: bool,
    pub enabled: bool,
    /// What is wrong with it.
    pub broken: Option<String>,
    /// Set when launchd could not be queried for enabled/loaded state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_note: Option<String>,
}

impl Entry {
    pub fn status(&self) -> &'static str {
        if self.broken.is_some() {
            "Broken"
        } else if self.state_note.is_some() {
            "Unknown"
        } else if !self.enabled {
            "Off"
        } else if self.running {
            "Running"
        } else if self.loaded {
            "On"
        } else {
            // Not turned off here, but launchd does not know it: macOS or the app keeps it back.
            "Inactive"
        }
    }
    /// Files inside an app cannot be deleted without breaking it.
    pub fn removable(&self) -> bool {
        self.kind != Kind::InApp
    }
    /// Only the app itself or System Settings can switch a service that runs as administrator
    /// from inside an app.
    pub fn switchable(&self) -> bool {
        !(self.kind == Kind::InApp && self.system)
    }
    pub fn key(&self) -> String {
        format!("{:?}:{}", self.kind, self.label)
    }
}

/// The installed app a job belongs to: by path, by declared id, by label, then by signing team.
fn owner(env: &Env, j: &Job, apps: &[(App, Option<String>)]) -> Option<App> {
    let t = j.targets(env);
    let l = j.label.to_lowercase();
    let by = |f: &dyn Fn(&App) -> bool| {
        apps.iter()
            .map(|a| &a.0)
            .filter(|a| f(a))
            .max_by_key(|a| a.id.len())
            .cloned()
    };
    by(&|a| t.iter().any(|p| p.starts_with(&a.path)))
        .or_else(|| by(&|a| j.associated.contains(&a.id.to_lowercase())))
        .or_else(|| {
            by(&|a| {
                let id = a.id.to_lowercase();
                l == id || l.strip_prefix(&id).is_some_and(|r| r.starts_with('.'))
            })
        })
        .or_else(|| {
            let team = t
                .first()
                .filter(|p| p.is_file())
                .and_then(|p| codesign::read(p))?
                .team?;
            let mut m = apps
                .iter()
                .filter(|a| a.1.as_ref() == Some(&team))
                .map(|a| &a.0);
            // Several apps of one developer: the label's vendor part does not say which.
            let first = m.next().cloned();
            if m.next().is_none() { first } else { None }
        })
}

pub fn list(env: &Env) -> Vec<Entry> {
    list_checked(env).0
}

pub fn list_checked(env: &Env) -> (Vec<Entry>, Vec<String>) {
    let mut errors = Vec::new();
    let apps: Vec<(App, Option<String>)> = identity::installed(env)
        .into_iter()
        .map(|a| (codesign::read(&a.path).and_then(|s| s.team), a))
        .map(|(t, a)| (a, t))
        .collect();
    let (loaded, loaded_err) = match services::loaded_checked(env) {
        Ok(m) => (m, None),
        Err(e) => {
            errors.push(e.clone());
            (std::collections::HashMap::new(), Some(e))
        }
    };
    let (off, off_err) = match services::disabled_checked(env, false) {
        Ok(s) => (s, None),
        Err(e) => {
            errors.push(e.clone());
            (std::collections::HashSet::new(), Some(e))
        }
    };
    let (system_off, sys_off_err) = match services::disabled_checked(env, true) {
        Ok(s) => (s, None),
        Err(e) => {
            errors.push(e.clone());
            (std::collections::HashSet::new(), Some(e))
        }
    };
    // Loaded and running, in the domain the job belongs to.
    let state = |label: &str, system: bool| {
        let running = if system {
            services::system_state(env, label)
        } else {
            loaded.get(label).map(Option::is_some)
        };
        (running.is_some(), running == Some(true))
    };
    let state_note_for = |system: bool| -> Option<String> {
        if system {
            sys_off_err.clone()
        } else {
            loaded_err.clone().or_else(|| off_err.clone())
        }
    };
    let turned_off =
        |label: &str, system: bool| if system { &system_off } else { &off }.contains(label);
    let mut v = Vec::new();
    if env.live {
        match loginitems::list_checked() {
            Ok(list) => {
                for l in list {
                    let gone = l.path.as_ref().is_none_or(|p| !p.exists());
                    v.push(Entry {
                        kind: Kind::LoginItem,
                        label: l
                            .path
                            .as_ref()
                            .map_or_else(|| l.name.clone(), |p| p.display().to_string()),
                        name: l.name,
                        plist: None,
                        program: l.path.clone(),
                        owner: l.path.filter(|p| crate::safety::is_app(p)),
                        system: false,
                        loaded: true,
                        running: false,
                        enabled: true,
                        broken: gone.then(|| {
                            "The app it opens was deleted or is on a disk that is not connected"
                                .into()
                        }),
                        state_note: None,
                    });
                }
            }
            Err(e) => errors.push(e),
        }
    }
    let (jobs, unread_jobs) = services::jobs_checked(env);
    for u in unread_jobs {
        errors.push(format!("could not read {}", env.pretty(&u)));
    }
    for j in jobs {
        let kind = match (j.system, j.plist.starts_with(env.h("Library"))) {
            (true, _) => Kind::Daemon,
            (_, true) => Kind::Agent,
            _ => Kind::SharedAgent,
        };
        let app = owner(env, &j, &apps);
        let (on, running) = state(&j.label, j.system);
        let program = j.targets(env).into_iter().next();
        let broken = j.broken(env).then(|| {
            format!(
                "The program it starts no longer exists: {}",
                program.as_ref().map(|p| env.pretty(p)).unwrap_or_default()
            )
        });
        v.push(Entry {
            kind,
            name: app.as_ref().map_or_else(
                || {
                    program
                        .as_deref()
                        .map(name)
                        .unwrap_or_else(|| j.label.clone())
                },
                |a| a.name.clone(),
            ),
            owner: app.map(|a| a.path),
            enabled: !turned_off(&j.label, j.system),
            system: j.system,
            loaded: on,
            running,
            program,
            broken,
            state_note: state_note_for(j.system),
            plist: Some(j.plist),
            label: j.label,
        });
    }
    for (a, _) in &apps {
        let lib = a.path.join("Contents/Library");
        let mut inside: Vec<(String, PathBuf, bool)> = Vec::new();
        for (d, system) in [("LaunchAgents", false), ("LaunchDaemons", true)] {
            inside.extend(
                fsutil::list(&lib.join(d))
                    .into_iter()
                    .filter(|p| fsutil::ext(p) == "plist")
                    .map(|p| (services::plist_label(&p), p, system)),
            );
        }
        for p in fsutil::list(&lib.join("LoginItems")) {
            inside.extend(identity::app_at(&p).map(|x| (x.id, p, false)));
        }
        for (label, p, system) in inside {
            let (on, running) = state(&label, system);
            let turned_off = turned_off(&label, system);
            // An item the app ships but never registered does nothing.
            if on || turned_off {
                v.push(Entry {
                    kind: Kind::InApp,
                    name: a.name.clone(),
                    label,
                    plist: Some(p),
                    program: None,
                    owner: Some(a.path.clone()),
                    system,
                    loaded: on,
                    running,
                    enabled: !turned_off,
                    broken: None,
                    state_note: state_note_for(system),
                });
            }
        }
    }
    v.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    (v, errors)
}

pub fn find(env: &Env, q: &str) -> Result<Entry, String> {
    let l = q.to_lowercase();
    let hit: Vec<Entry> = list(env)
        .into_iter()
        .filter(|e| e.label.to_lowercase() == l || e.name.to_lowercase() == l)
        .collect();
    match hit.as_slice() {
        [e] => Ok(e.clone()),
        [] => Err(format!(
            "Nothing that starts by itself is called \"{q}\". See: owl startup"
        )),
        _ => Err(format!(
            "{} items match \"{q}\". Give the label of one:\n{}",
            hit.len(),
            hit.iter()
                .map(|e| format!("  {}", e.label))
                .collect::<Vec<_>>()
                .join("\n")
        )),
    }
}

const ELSEWHERE: &str = "only its app or System Settings > General > Login Items can switch it";

/// Turns an item off. Everything goes through the history, so it can be undone there.
pub fn disable(env: &Env, e: &Entry) -> Report {
    if !e.switchable() {
        return Report::refused(ELSEWHERE);
    }
    let step = match e.kind {
        Kind::LoginItem => match &e.program {
            Some(p) => Step::LoginItem {
                path: p.clone(),
                name: e.name.clone(),
            },
            None => return Report::refused("its app is gone; remove it instead"),
        },
        _ => Step::Disable {
            label: e.label.clone(),
            plist: e.plist.clone().unwrap_or_default(),
            system: e.system,
            // launchd cannot load an item from inside an app by its file; the app does that.
            was_loaded: e.loaded && e.kind != Kind::InApp,
        },
    };
    ops::execute(
        env,
        Work {
            title: format!("Turn off {}", e.name),
            kind: "startup",
            mode: Mode::Recoverable,
            app: None,
            items: vec![],
            extra: vec![step],
            lead: false,
            keep_groups: vec![],
            extra_meta: vec![Some(serde_json::json!({"was_enabled": e.enabled}))],
        },
        &Ctl::default(),
    )
}

pub fn enable(env: &Env, e: &Entry) -> Result<(), String> {
    let plist = e.plist.clone().ok_or("this item is already on")?;
    if !e.switchable() {
        return Err(ELSEWHERE.into());
    }
    if e.system {
        let mut s = crate::elevate::Session::open(
            env,
            &format!("Owl needs an administrator to turn on {}.", e.name),
        )
        .map_err(|e| e.to_string())?;
        let job = crate::helper::RootJob {
            n: 0,
            label: e.label.clone(),
            plist,
        };
        return s.ask(crate::helper::Ask::Enable { job }, &mut |_, _| {});
    }
    services::enable(env, &e.label, true)?;
    if e.kind == Kind::InApp {
        Ok(())
    } else {
        services::load(env, &plist)
    }
}

/// Stops an item and moves its file to the Trash or the vault. A login item has no file: only
/// the entry goes, and the app stays.
pub fn remove(env: &Env, e: &Entry, mode: Mode) -> Report {
    let mode = if e.kind == Kind::LoginItem {
        Mode::Recoverable
    } else {
        mode
    };
    let mut extra = Vec::new();
    let mut items = Vec::new();
    match e.kind {
        Kind::InApp => {
            return Report::refused(format!(
                "it is part of {}. Turn it off, or uninstall the app",
                e.name
            ));
        }
        Kind::LoginItem => {
            if let Some(p) = &e.program {
                extra.push(Step::LoginItem {
                    path: p.clone(),
                    name: e.name.clone(),
                });
            } else {
                // Without a resolved target path Owl cannot identify one entry or undo its removal.
                return Report::refused(
                    "its target path cannot be verified; remove it in System Settings > General > Login Items (cannot be undone)",
                );
            }
        }
        _ => {
            let Some(p) = &e.plist else {
                return Report::refused("its file is not known");
            };
            let mut i = [Item::new(
                p.clone(),
                "Background item",
                "you chose to remove it",
                Scope::Uninstall,
            )];
            crate::item::measure(env, &mut i, &Ctl::default());
            i[0].selected = true;
            extra.push(Step::Unload {
                label: e.label.clone(),
                plist: p.clone(),
                system: e.system,
                was_loaded: e.loaded,
            });
            items.extend(i);
        }
    }
    ops::execute(
        env,
        Work {
            title: format!(
                "Remove {} {}",
                if e.kind == Kind::LoginItem {
                    "login item"
                } else {
                    "background item"
                },
                e.name
            ),
            kind: "startup",
            mode,
            app: None,
            items,
            extra,
            lead: false,
            keep_groups: vec![],
            extra_meta: vec![],
        },
        &Ctl::default(),
    )
}
