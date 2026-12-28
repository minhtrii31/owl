//! Installer packages: which ones installed an app, and which files they list.
use crate::env::Env;
use crate::find;
use crate::fsutil;
use crate::identity::{Identity, Other};
use crate::run::tool;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn dir(env: &Env) -> PathBuf {
    env.s("private/var/db/receipts")
}

#[derive(Clone, Debug)]
pub struct Receipt {
    pub id: String,
    pub plist: PathBuf,
    pub prefix: PathBuf,
}

pub fn all(env: &Env) -> Vec<Receipt> {
    fsutil::list(&dir(env))
        .into_iter()
        .filter(|p| fsutil::ext(p) == "plist" && fsutil::name(p) != "InstallHistory.plist")
        .filter_map(|p| {
            let v = plist::Value::from_file(&p).ok()?;
            let d = v.as_dictionary()?;
            let id = d.get("PackageIdentifier")?.as_string()?.to_owned();
            let pre = d
                .get("InstallPrefixPath")
                .and_then(|v| v.as_string())
                .unwrap_or("/");
            Some(Receipt {
                id,
                plist: p,
                prefix: env.s(pre.trim_start_matches('/')),
            })
        })
        .filter(|r| !r.id.starts_with("com.apple."))
        .collect()
}

/// Paths a receipt lists, from its bill of materials. In a sandbox the list is a
/// text file next to the plist, because `lsbom` cannot read a made-up one.
fn files(env: &Env, r: &Receipt) -> Result<Arc<Vec<PathBuf>>, String> {
    let bom = r.plist.with_extension("bom");
    read(env, r, &bom).map(Arc::new)
}

fn read(env: &Env, r: &Receipt, bom: &Path) -> Result<Vec<PathBuf>, String> {
    let text = if env.live {
        let o = tool("/usr/bin/lsbom", &["-s", &bom.to_string_lossy()]);
        if !o.ok() {
            return Err(format!("could not read {}: {}", bom.display(), o.reason()));
        }
        o.out
    } else {
        std::fs::read_to_string(bom)
            .map_err(|e| format!("could not read {}: {e}", bom.display()))?
    };
    Ok(text
        .lines()
        .map(|l| l.strip_prefix("./").unwrap_or(l))
        .filter(|l| !l.is_empty() && *l != "." && !l.split('/').any(|c| c == ".."))
        .map(|l| resolve(env, &r.prefix.join(l)))
        .collect())
}

/// Receipts say "etc" or "var"; on disk those are links into /private.
fn resolve(env: &Env, p: &Path) -> PathBuf {
    for d in ["etc", "var", "tmp"] {
        if let Ok(r) = p.strip_prefix(env.s(d)) {
            return env.s("private").join(d).join(r);
        }
    }
    p.to_path_buf()
}

/// Receipts whose package installed this app bundle.
pub fn for_app(env: &Env, app: &Path) -> Vec<String> {
    all(env)
        .iter()
        .filter(|r| {
            let Ok(f) = files(env, r) else {
                return false;
            };
            f.iter().any(|p| p == app) || (r.prefix == app && !f.is_empty())
        })
        .map(|r| r.id.clone())
        .collect()
}

/// Another installed app that came with the same package.
pub fn also_installed<'a>(env: &Env, id: &str, others: &'a [Other]) -> Option<&'a Other> {
    let r = all(env).into_iter().find(|r| r.id == id)?;
    let f = files(env, &r).ok()?;
    others.iter().find(|o| f.contains(&o.path))
}

/// Individual files the app's receipts list exclusively (never whole directories that may hold
/// other apps' files or files added later). Also returns unreadable receipt notices.
pub fn owned(
    env: &Env,
    app: &Identity,
    others: &[Other],
) -> (Vec<(PathBuf, String)>, Vec<PathBuf>) {
    let ids = &app.receipts;
    let all = all(env);
    let mut foreign: HashSet<PathBuf> = HashSet::new();
    let mut unread = Vec::new();
    for r in all.iter().filter(|r| !ids.contains(&r.id)) {
        match files(env, r) {
            Ok(list) => foreign.extend(list.iter().cloned()),
            Err(_) => unread.push(r.plist.with_extension("bom")),
        }
    }
    let mut out: Vec<(PathBuf, String)> = Vec::new();
    let guard = crate::safety::Guard::new(env);
    let foreign_incomplete = !unread.is_empty();
    for r in all.iter().filter(|r| ids.contains(&r.id)) {
        let Ok(list) = files(env, r) else {
            unread.push(r.plist.with_extension("bom"));
            continue;
        };
        if foreign_incomplete {
            continue;
        }
        let mut f = list.to_vec();
        f.sort();
        for p in f {
            if out.iter().any(|(o, _)| o == &p || p.starts_with(o))
                || foreign.iter().any(|x| x == &p || x.starts_with(&p))
                || !fsutil::exists(&p)
                || fsutil::is_real_dir(&p)
                || others
                    .iter()
                    .any(|o| p.starts_with(&o.path) || o.path.starts_with(&p))
                || find::shared_folder(&p, app, others).is_some()
            {
                continue;
            }
            if others.iter().any(|o| find::claims(&fsutil::name(&p), o)) {
                continue;
            }
            if guard.check(&p, crate::safety::Scope::Uninstall).is_ok() {
                out.push((p, r.id.clone()));
            }
        }
    }
    (out, unread)
}
