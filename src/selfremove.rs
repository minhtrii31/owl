//! Owl removes itself as cleanly as anything else.
use crate::env::Env;
use crate::fdops::{self, Spot};
use crate::fsutil::{self, FileId};
use crate::ops;
use crate::safety::{Guard, Scope};
use crate::uninstall::{Left, Residue};
use serde::Serialize;
use std::path::PathBuf;

/// A build for testing self-removal uses another identifier, so that the real one keeps its permissions.
pub const BUNDLE_ID: &str = match option_env!("OWL_BUNDLE_ID") {
    Some(s) => s,
    None => "local.owl.app",
};

#[derive(Clone, Debug, Serialize)]
pub struct Plan {
    pub paths: Vec<PathBuf>,
    pub vault: bool,
    /// Operations that can still be undone and would no longer be.
    pub undoable: usize,
    pub login_item: bool,
}

/// Every place Owl or macOS on its behalf keeps something.
pub fn traces(env: &Env) -> Vec<PathBuf> {
    traces_checked(env).0
}

pub fn traces_checked(env: &Env) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut unread = Vec::new();
    let mut v = vec![env.data.clone()];
    for d in [
        "Application Support",
        "Caches",
        "HTTPStorages",
        "WebKit",
        "Logs",
        "Containers",
        "Application Scripts",
    ] {
        v.push(env.h("Library").join(d).join(BUNDLE_ID));
    }
    v.push(
        env.h("Library/HTTPStorages")
            .join(format!("{BUNDLE_ID}.binarycookies")),
    );
    let app_support_owl = env.h("Library/Application Support/Owl");
    if app_support_owl == env.data
        || [
            "settings.json",
            ".settings-initialized",
            "history",
            "trace",
            "usage",
        ]
        .iter()
        .any(|m| app_support_owl.join(m).exists())
    {
        v.push(app_support_owl);
    }
    v.push(
        env.h("Library/Preferences")
            .join(format!("{BUNDLE_ID}.plist")),
    );
    v.push(
        env.h("Library/Saved Application State")
            .join(format!("{BUNDLE_ID}.savedState")),
    );
    if let Some(f) = env.var_folder() {
        v.extend(["C", "T"].map(|d| f.join(d).join(BUNDLE_ID)));
        v.push(f.join("T").join(format!("{BUNDLE_ID}.savedState")));
    }
    let byhost = env.h("Library/Preferences/ByHost");
    let byhost_prefix = format!("{BUNDLE_ID}.");
    match fsutil::read_dir(&byhost) {
        Ok(list) => {
            for e in list {
                let name = e.name.to_string_lossy();
                if name
                    .strip_prefix(&byhost_prefix)
                    .and_then(|s| s.strip_suffix(".plist"))
                    .is_some_and(is_uuid)
                {
                    v.push(byhost.join(e.name));
                }
            }
        }
        Err(e) if fsutil::is_denied(&e) => unread.push(byhost),
        Err(_) => {}
    }
    let crash = env.h("Library/Application Support/CrashReporter");
    match fsutil::read_dir(&crash) {
        Ok(list) => {
            for e in list {
                if is_crash_reporter_file(&e.name.to_string_lossy()) {
                    v.push(crash.join(e.name));
                }
            }
        }
        Err(e) if fsutil::is_denied(&e) => unread.push(crash),
        Err(_) => {}
    }
    for dir in [
        env.h("Library/Logs/DiagnosticReports"),
        env.h("Library/Logs/DiagnosticReports/Retired"),
        env.s("Library/Logs/DiagnosticReports"),
        env.s("Library/Logs/DiagnosticReports/Retired"),
    ] {
        match fsutil::read_dir(&dir) {
            Ok(list) => {
                for e in list {
                    let n = e.name.to_string_lossy().into_owned();
                    // macOS writes "owl-2026-…ips" for a crash and "owl_2026-…diag" for a report.
                    let ours = ["owl-", "Owl-", "owl_", "Owl_"]
                        .iter()
                        .any(|s| n.starts_with(s))
                        && matches!(
                            fsutil::ext(std::path::Path::new(&n)).as_str(),
                            "ips" | "diag" | "crash"
                        );
                    if ours
                        && std::fs::read_to_string(dir.join(&n))
                            .is_ok_and(|t| t.contains(BUNDLE_ID))
                    {
                        v.push(dir.join(n));
                    }
                }
            }
            Err(e) if fsutil::is_denied(&e) => unread.push(dir),
            Err(_) => {}
        }
    }
    if env.live {
        v.extend(crate::env::own_app());
    } else {
        v.push(env.s("Applications/Owl.app"));
    }
    let mut seen = std::collections::HashSet::new();
    v.retain(|p| seen.insert(p.clone()));
    unread.sort();
    unread.dedup();
    (v, unread)
}

pub fn plan(env: &Env) -> Plan {
    Plan {
        paths: traces(env)
            .into_iter()
            .filter(|p| fsutil::exists(p))
            .collect(),
        vault: ops::has_vault(env),
        undoable: crate::journal::all(env)
            .iter()
            .filter(|o| {
                matches!(
                    o.undo_state(env),
                    crate::journal::UndoState::Full
                        | crate::journal::UndoState::Partial
                        | crate::journal::UndoState::Unknown
                )
            })
            .count(),
        login_item: env.live && crate::sys::loginitem_self::enabled(env),
    }
}

/// Removes everything, the app last, and reports what is left.
pub fn run(env: &Env) -> Result<Residue, String> {
    if env.live
        && let Some(a) = crate::env::own_app()
        && !crate::running::quit_others(env, &a, std::time::Duration::from_secs(8)).is_empty()
    {
        return Err("Owl is still open. Quit it first".into());
    }
    // Whatever may refuse comes before the first change, so that a refusal leaves Owl complete.
    let Some(lock) = crate::journal::Lock::take(env) else {
        return Err("Owl is already removing something. Try again when it is done".into());
    };
    let (_settings_lock, fresh) = ops::checked_environment(env)?;
    let guard = Guard::own(&fresh);
    let p = plan(env);
    // The password is the last of these.
    if p.vault {
        ops::drop_vault_locked(env, None, &lock)?;
    }
    let mut res = Residue::default();
    if env.live {
        if let Err(e) = crate::sys::loginitem_self::set(env, false) {
            res.left.push(Left {
                what: "Login item".into(),
                why: e,
                action: "Remove Owl in System Settings > General > Login Items".into(),
                root_only: false,
                path: None,
            });
        }
        let tcc = crate::run::tool("/usr/bin/tccutil", &["reset", "All", BUNDLE_ID]);
        if !tcc.ok() && !tcc.err.contains("-10814") && !tcc.out.contains("-10814") {
            res.left.push(Left {
                what: "Privacy permissions".into(),
                why: tcc.reason(),
                action: "Remove Owl in System Settings > Privacy & Security".into(),
                root_only: false,
                path: None,
            });
        }
        let defs = crate::run::tool("/usr/bin/defaults", &["delete", BUNDLE_ID]);
        if !defs.ok() && !defs.err.contains("not found") {
            res.left.push(Left {
                what: "Preferences defaults".into(),
                why: defs.reason(),
                action: "Remove Owl's preferences manually".into(),
                root_only: false,
                path: None,
            });
        }
        if let Some(a) = crate::env::own_app() {
            let ls = crate::run::tool(crate::regs::LSREGISTER, &["-u", &a.to_string_lossy()]);
            if !ls.ok() && !ls.out.contains("-10814") && !ls.err.contains("-10814") {
                res.left.push(Left {
                    what: "Launch Services record".into(),
                    why: ls.reason(),
                    action: "Restart or rebuild Launch Services".into(),
                    root_only: false,
                    path: None,
                });
            }
        }
    }
    for path in p.paths {
        let r = (|| -> Result<(), String> {
            let Some(id) = FileId::of(&path) else {
                return Ok(());
            };
            guard.check(&path, Scope::Own)?;
            let s = Spot::exact(&path).map_err(|e| e.to_string())?;
            fdops::erase_exact(&s, id, &|| false).map_err(|e| e.to_string())
        })();
        if let Err(why) = r {
            res.left.push(Left {
                what: env.pretty(&path),
                why,
                action: "Move it to the Trash in Finder".into(),
                root_only: false,
                path: None,
            });
        }
    }
    let (after_traces, unread) = traces_checked(env);
    for p in after_traces.into_iter().filter(|p| fsutil::exists(p)) {
        let what = env.pretty(&p);
        if !res.left.iter().any(|l| l.what == what) {
            res.left.push(Left {
                what,
                why: "macOS created it again".into(),
                action: "Move it to the Trash in Finder".into(),
                root_only: false,
                path: None,
            });
        }
    }
    for u in unread {
        res.unchecked.push(Left {
            what: env.pretty(&u),
            why: "macOS did not let Owl look there".into(),
            action: "Check this folder manually".into(),
            root_only: false,
            path: None,
        });
    }
    if ops::has_vault(env) {
        res.left.push(Left {
            what: env.pretty(&env.s(crate::helper::VAULT)),
            why: "the vault could not be deleted".into(),
            action: "Run owl self-uninstall again".into(),
            root_only: false,
            path: None,
        });
    }
    Ok(res)
}

fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

fn is_crash_reporter_file(name: &str) -> bool {
    name.strip_prefix("owl_")
        .and_then(|s| s.strip_suffix(".plist"))
        .is_some_and(is_uuid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_only_strict_crash_reporter_plist_names() {
        assert!(is_crash_reporter_file(
            "owl_26C61769-88B2-5465-AD2A-38C2F7F12533.plist"
        ));
        assert!(is_crash_reporter_file(
            "owl_26c61769-88b2-5465-ad2a-38c2f7f12533.plist"
        ));
        for other in [
            "owl.plist",
            "owl_not-a-uuid.plist",
            "owl_26C61769-88B2-5465-AD2A-38C2F7F12533.plist.bak",
            "owl_extra_26C61769-88B2-5465-AD2A-38C2F7F12533.plist",
            "owlet_26C61769-88B2-5465-AD2A-38C2F7F12533.plist",
            "Owl_26C61769-88B2-5465-AD2A-38C2F7F12533.plist",
            "owl_26C61769-88B2-5465-AD2A-38C2F7F1253G.plist",
            "owl_26C6176988B2-5465-AD2A-38C2F7F12533.plist",
            "Intervals_26C61769-88B2-5465-AD2A-38C2F7F12533.plist",
        ] {
            assert!(!is_crash_reporter_file(other), "{other}");
        }
    }

    #[test]
    fn traces_includes_only_matching_crash_reporter_file() {
        let f = crate::tests::fx::Fx::new();
        let hit = f.h("Library/Application Support/CrashReporter/owl_26C61769-88B2-5465-AD2A-38C2F7F12533.plist");
        let miss = f.h("Library/Application Support/CrashReporter/owlet_26C61769-88B2-5465-AD2A-38C2F7F12533.plist");
        let found = traces(&f.env);
        assert!(found.contains(&hit));
        assert!(!found.contains(&miss));
    }
}
