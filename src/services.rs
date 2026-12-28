//! launchd jobs: reading their files, their state, and which app each belongs to.
use crate::env::Env;
use crate::fsutil::{self, name};
use crate::run::tool;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize)]
pub struct Job {
    pub label: String,
    pub plist: PathBuf,
    pub program: Option<PathBuf>,
    pub args: Vec<String>,
    /// Bundle ids the job says it belongs to.
    pub associated: Vec<String>,
    pub system: bool,
    pub run_at_load: bool,
    pub keep_alive: bool,
}

pub fn read(p: &Path, system: bool) -> Option<Job> {
    let v = plist::Value::from_file(p).ok()?;
    let d = v.as_dictionary()?;
    let args: Vec<String> = d
        .get("ProgramArguments")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_string().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let program = d
        .get("Program")
        .and_then(|v| v.as_string())
        .map(str::to_owned)
        .or_else(|| args.first().cloned())
        .map(PathBuf::from);
    let associated = match d.get("AssociatedBundleIdentifiers") {
        Some(plist::Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_string().map(str::to_lowercase))
            .collect(),
        Some(plist::Value::String(s)) => vec![s.to_lowercase()],
        _ => vec![],
    };
    Some(Job {
        label: d.get("Label")?.as_string()?.to_owned(),
        plist: p.into(),
        program,
        args,
        associated,
        system,
        run_at_load: d
            .get("RunAtLoad")
            .and_then(plist::Value::as_boolean)
            .unwrap_or(false),
        keep_alive: d
            .get("KeepAlive")
            .is_some_and(|v| v.as_boolean() != Some(false)),
    })
}

fn empty(p: &Path) -> bool {
    plist::Value::from_file(p)
        .ok()
        .and_then(|v| v.as_dictionary().map(plist::Dictionary::is_empty))
        .unwrap_or(false)
}

/// Third-party jobs in the three launchd folders, plus folders/plists that could not be read.
pub fn jobs_checked(env: &Env) -> (Vec<Job>, Vec<PathBuf>) {
    let mut out = Vec::new();
    let mut unread = Vec::new();
    for (d, sys) in [
        (env.h("Library/LaunchAgents"), false),
        (env.s("Library/LaunchAgents"), false),
        (env.s("Library/LaunchDaemons"), true),
    ] {
        let entries = match fsutil::read_dir(&d) {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                unread.push(d);
                continue;
            }
        };
        for e in entries {
            let p = d.join(e.name);
            if fsutil::ext(&p) != "plist" {
                continue;
            }
            match read(&p, sys) {
                Some(j) if !crate::safety::is_apple(&j.label) => out.push(j),
                Some(_) => {}
                // Some updaters leave an empty list in place of a job they gave up. It starts nothing.
                None if empty(&p) => {}
                None => unread.push(p),
            }
        }
    }
    (out, unread)
}

/// Third-party jobs in the three launchd folders.
pub fn jobs(env: &Env) -> Vec<Job> {
    jobs_checked(env).0
}

impl Job {
    fn translate(&self, env: &Env, p: PathBuf) -> PathBuf {
        if env.live || p.starts_with(&env.root) {
            p
        } else {
            env.s(p.strip_prefix("/").unwrap_or(&p))
        }
    }
    /// Only the executable this job actually launches, never its arguments.
    pub fn executable(&self, env: &Env) -> Option<PathBuf> {
        self.program
            .clone()
            .filter(|p| p.is_absolute())
            .map(|p| self.translate(env, p))
    }
    /// The files this job runs or passes along, translated into the environment's root.
    pub fn targets(&self, env: &Env) -> Vec<PathBuf> {
        self.program
            .iter()
            .cloned()
            .chain(
                self.args
                    .iter()
                    .skip(1)
                    .filter(|a| a.starts_with('/'))
                    .map(PathBuf::from),
            )
            .map(|p| self.translate(env, p))
            .collect()
    }
    /// The program is missing, so launchd can only fail to start it.
    pub fn broken(&self, env: &Env) -> bool {
        // A program on a disk that is not connected is not broken.
        let away = |p: &Path| {
            p.strip_prefix(env.s("Volumes")).is_ok_and(|r| {
                r.components()
                    .next()
                    .is_some_and(|v| !env.s("Volumes").join(v).exists())
            })
        };
        self.executable(env).is_some_and(|p| {
            !away(&p)
                && std::fs::metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        })
    }
    /// Does it execute a program inside this app? Arguments that merely mention the app do not count.
    pub fn runs(&self, env: &Env, app: &Path) -> bool {
        self.executable(env).is_some_and(|t| t.starts_with(app))
    }
    fn domain(&self, env: &Env) -> String {
        if self.system {
            "system".into()
        } else {
            format!("gui/{}", env.uid)
        }
    }
    pub fn target(&self, env: &Env) -> String {
        format!("{}/{}", self.domain(env), self.label)
    }
}

/// Labels loaded for this user right now, distinguishing launchctl errors from an empty list.
pub fn loaded_checked(env: &Env) -> Result<HashMap<String, Option<i32>>, String> {
    if !env.live {
        return Ok(HashMap::new());
    }
    let o = tool("/bin/launchctl", &["list"]);
    if !o.ok() {
        return Err(format!("launchctl list failed: {}", o.reason()));
    }
    Ok(o.out
        .lines()
        .skip(1)
        .filter_map(|l| {
            let mut f = l.split('\t');
            let pid = f.next()?.parse().ok();
            Some((f.nth(1)?.to_owned(), pid))
        })
        .collect())
}

/// Labels loaded for this user right now, with their process id when running.
pub fn loaded(env: &Env) -> HashMap<String, Option<i32>> {
    loaded_checked(env).unwrap_or_default()
}

/// Whether a system job runs right now, or None when it is not loaded.
pub fn system_state(env: &Env, label: &str) -> Option<bool> {
    if !env.live {
        return None;
    }
    let o = tool("/bin/launchctl", &["print", &format!("system/{label}")]);
    o.ok()
        .then(|| o.out.lines().any(|l| l.trim() == "state = running"))
}

pub fn system_loaded(env: &Env, label: &str) -> bool {
    system_state(env, label).is_some()
}

/// Labels turned off with `launchctl disable`, distinguishing launchctl errors from none disabled.
pub fn disabled_checked(env: &Env, system: bool) -> Result<HashSet<String>, String> {
    if !env.live {
        return Ok(HashSet::new());
    }
    let domain = if system {
        "system".into()
    } else {
        format!("gui/{}", env.uid)
    };
    let o = tool("/bin/launchctl", &["print-disabled", &domain]);
    if !o.ok() {
        return Err(format!("launchctl print-disabled failed: {}", o.reason()));
    }
    Ok(o.out
        .lines()
        .filter(|l| l.contains("=> disabled") || l.contains("=> true"))
        .filter_map(|l| l.split('"').nth(1).map(str::to_owned))
        .collect())
}

/// Labels turned off with `launchctl disable`, for the system or for the user.
pub fn disabled(env: &Env, system: bool) -> HashSet<String> {
    disabled_checked(env, system).unwrap_or_default()
}

fn ok(o: &crate::run::Out) -> Result<(), String> {
    if o.ok() { Ok(()) } else { Err(o.reason()) }
}

pub fn unload(env: &Env, label: &str) -> Result<(), String> {
    if !env.live {
        return Ok(());
    }
    let o = tool(
        "/bin/launchctl",
        &["bootout", &format!("gui/{}/{label}", env.uid)],
    );
    if o.ok() || (matches!(o.code, 3 | 36 | 113) && !loaded(env).contains_key(label)) {
        Ok(())
    } else {
        Err(o.reason())
    }
}

pub fn load(env: &Env, plist: &Path) -> Result<(), String> {
    if !env.live {
        return Ok(());
    }
    let o = tool(
        "/bin/launchctl",
        &[
            "bootstrap",
            &format!("gui/{}", env.uid),
            &plist.to_string_lossy(),
        ],
    );
    // A job that is loaded already gives a general error, so launchd is asked again.
    let there = || read(plist, false).is_some_and(|j| loaded(env).contains_key(&j.label));
    if o.ok() || there() {
        Ok(())
    } else {
        Err(o.reason())
    }
}

pub fn enable(env: &Env, label: &str, on: bool) -> Result<(), String> {
    if !env.live {
        return Ok(());
    }
    let o = tool(
        "/bin/launchctl",
        &[
            if on { "enable" } else { "disable" },
            &format!("gui/{}/{label}", env.uid),
        ],
    );
    if ok(&o).is_ok() {
        return Ok(());
    }
    if matches!(o.code, 3 | 36 | 113) && disabled(env, false).contains(label) == !on {
        return Ok(());
    }
    Err(o.reason())
}

#[derive(Clone, Debug)]
pub enum JobClaim {
    Mine(String),
    Shared(String),
}

/// Jobs that belong to an app, separating exclusive ownership from shared or conflicting services.
pub fn of_app_checked(
    env: &Env,
    id: &crate::identity::Identity,
    others: &[crate::identity::Other],
) -> Vec<(Job, JobClaim)> {
    jobs(env)
        .into_iter()
        .filter_map(|j| {
            let l = j.label.to_lowercase();
            let exe = j.executable(env);
            let runs_ours = j.runs(env, &id.app.path);
            let assoc_ours = j.associated.iter().any(|a| id.ids.contains(a));
            let foreign_assoc = j.associated.iter().find(|a| !id.ids.contains(a)).cloned();
            let other_exe = exe.as_ref().and_then(|t| {
                others
                    .iter()
                    .find(|o| t.starts_with(&o.path))
                    .map(|o| o.name.clone())
            });
            let label_matches = id.ids.iter().any(|i| {
                !crate::identity::generic_id(i)
                    && (l == *i
                        || l.strip_prefix(i.as_str())
                            .is_some_and(|r| r.starts_with('.')))
            });
            let cask_matches = id
                .cask
                .as_ref()
                .is_some_and(|c| c.launchctl.iter().any(|p| crate::brew::glob(p, &j.label)));
            if !(runs_ours || assoc_ours || label_matches || cask_matches) {
                return None;
            }
            if let Some(other) = other_exe {
                return Some((
                    j,
                    JobClaim::Shared(format!("it runs a program inside {other}")),
                ));
            }
            if let Some(foreign) = foreign_assoc {
                let who = others
                    .iter()
                    .find(|o| o.ids.contains(&foreign))
                    .map_or(foreign, |o| o.name.clone());
                return Some((
                    j,
                    JobClaim::Shared(format!("it also names {who} as its owner")),
                ));
            }
            if runs_ours {
                return Some((
                    j,
                    JobClaim::Mine("it runs a program inside the app".to_owned()),
                ));
            }
            if let Some(crate::find::Verdict::Shared(w)) = crate::find::judge(&j.label, id, others)
            {
                return Some((j, JobClaim::Shared(w)));
            }
            if assoc_ours {
                return Some((
                    j,
                    JobClaim::Mine("it names the app as its owner".to_owned()),
                ));
            }
            if label_matches {
                return Some((
                    j,
                    JobClaim::Mine(format!(
                        "its label starts with the app's bundle id {}",
                        id.main_id()
                    )),
                ));
            }
            let token = id
                .cask
                .as_ref()
                .map(|c| c.token.clone())
                .unwrap_or_default();
            Some((
                j,
                JobClaim::Mine(format!("Homebrew's record of {token} lists it")),
            ))
        })
        .collect()
}

/// Jobs that belong exclusively to an app (conflicts are excluded).
pub fn of_app(env: &Env, id: &crate::identity::Identity) -> Vec<(Job, String)> {
    let others = crate::identity::others(env, std::slice::from_ref(&id.app.path));
    of_app_checked(env, id, &others)
        .into_iter()
        .filter_map(|(j, claim)| match claim {
            JobClaim::Mine(why) => Some((j, why)),
            JobClaim::Shared(_) => None,
        })
        .collect()
}

pub fn plist_label(p: &Path) -> String {
    read(p, false).map_or_else(|| name(p), |j| j.label)
}
