//! Installed apps and everything that identifies one: bundle ids of the app and
//! of what is nested in it, team, app groups, receipts and Homebrew cask.
use crate::env::Env;
use crate::fsutil::{self, name};
use crate::safety::{is_app, is_apple};
use crate::sys::codesign;
use crate::{brew, receipts};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct App {
    pub path: PathBuf,
    pub name: String,
    pub id: String,
    pub version: String,
    pub size: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Identity {
    pub app: App,
    /// Lower-case bundle ids: the app first, then nested helpers and extensions.
    pub ids: Vec<String>,
    /// Lower-case names the app may use for folders.
    pub names: Vec<String>,
    /// Executable names, as they appear in crash reports.
    pub execs: Vec<String>,
    pub team: Option<String>,
    pub groups: Vec<String>,
    pub receipts: Vec<String>,
    pub cask: Option<brew::Cask>,
    pub system_extensions: Vec<String>,
    /// Endpoint security, VPN or driver product.
    pub security_product: bool,
    pub uninstaller: Option<PathBuf>,
    pub provenance: Option<u64>,
    /// The data folder name an Electron app declares in its package file.
    #[serde(default)]
    pub data_name: Option<String>,
    /// The folder in Caches where the updater of an Electron app keeps downloads.
    #[serde(default)]
    pub updater_cache: Option<String>,
}

/// A value from the settings file electron-builder puts into the bundle.
pub fn updater_setting<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let v = text
        .lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))?;
    Some(v.trim().trim_matches(['"', '\''])).filter(|v| !v.is_empty())
}

/// What the updater of an Electron app goes by.
pub fn updater_settings(p: &Path) -> Option<String> {
    let f = p.join("Contents/Resources/app-update.yml");
    if !std::fs::symlink_metadata(&f).is_ok_and(|m| m.is_file() && m.len() < 64 << 10) {
        return None;
    }
    std::fs::read_to_string(f).ok()
}

pub fn updater_cache(p: &Path) -> Option<String> {
    let text = updater_settings(p)?;
    let v = updater_setting(&text, "updaterCacheDirName")?;
    (v.len() >= 3 && !v.starts_with('.') && !v.contains('/')).then(|| v.to_owned())
}

/// `productName` or `name` from an Electron app's package.json, packed or not.
fn electron_name(p: &Path) -> Option<String> {
    use std::os::unix::fs::FileExt;
    if !p
        .join("Contents/Frameworks/Electron Framework.framework")
        .exists()
    {
        return None;
    }
    let res = p.join("Contents/Resources");
    let json = std::fs::read(res.join("app/package.json"))
        .ok()
        .or_else(|| {
            // An asar archive: four little-endian lengths, a JSON index, then the files.
            let f = std::fs::File::open(res.join("app.asar")).ok()?;
            let file_len = f.metadata().ok().filter(|m| m.is_file())?.len();
            let mut h = [0u8; 16];
            f.read_exact_at(&mut h, 0).ok()?;
            let at = |i: usize| u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]) as u64;
            let (head, len) = (at(4), at(12));
            if len >= 64 << 20 || 16u64.checked_add(len).is_none_or(|end| end > file_len) {
                return None;
            }
            let data_start = 8u64.checked_add(head)?;
            if data_start > file_len {
                return None;
            }
            let mut index = vec![0u8; len as usize];
            f.read_exact_at(&mut index, 16).ok()?;
            let index: serde_json::Value = serde_json::from_slice(&index).ok()?;
            let e = &index["files"]["package.json"];
            let size = e["size"].as_u64().filter(|n| *n < 4 << 20)?;
            let rel = e["offset"].as_str()?.parse::<u64>().ok()?;
            let offset = data_start.checked_add(rel)?;
            if offset.checked_add(size).is_none_or(|end| end > file_len) {
                return None;
            }
            let mut out = vec![0u8; size as usize];
            f.read_exact_at(&mut out, offset).ok()?;
            Some(out)
        })?;
    let v: serde_json::Value = serde_json::from_slice(&json).ok()?;
    ["productName", "name"]
        .iter()
        .find_map(|k| v[*k].as_str())
        .filter(|n| n.len() >= 3 && !n.contains('/'))
        .map(str::to_owned)
}

pub fn tokens(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn info_plist(p: &Path) -> Option<plist::Dictionary> {
    // iOS apps keep the real bundle inside Wrapper.
    let wrapped = p.join("WrappedBundle");
    [
        p.join("Contents/Info.plist"),
        p.join("Info.plist"),
        p.join("Resources/Info.plist"),
        wrapped.join("Info.plist"),
    ]
    .iter()
    .filter(|f| f.is_file())
    .find_map(|f| plist::Value::from_file(f).ok())
    .and_then(plist::Value::into_dictionary)
}

fn text(d: &plist::Dictionary, k: &str) -> String {
    d.get(k)
        .and_then(|v| v.as_string())
        .unwrap_or_default()
        .to_owned()
}

pub fn is_app_bundle(p: &Path) -> bool {
    app_at(p).is_some()
}

/// Name, id and version, without measuring size. Only accepts a real `.app` bundle with an executable.
pub fn app_at(p: &Path) -> Option<App> {
    if !is_app(p) || !fsutil::is_real_dir(p) {
        return None;
    }
    let d = info_plist(p)?;
    let id = text(&d, "CFBundleIdentifier");
    if id.is_empty() {
        return None;
    }
    let pkg = text(&d, "CFBundlePackageType");
    if !pkg.is_empty() && pkg != "APPL" {
        return None;
    }
    let exec = text(&d, "CFBundleExecutable");
    // Some, such as League of Legends, name a program deeper inside. Outside is never right.
    let inside = |c| matches!(c, std::path::Component::Normal(_));
    if exec.is_empty() || !Path::new(&exec).components().all(inside) {
        return None;
    }
    let has_exec = [
        p.join("Contents/MacOS").join(&exec),
        p.join("Contents").join(&exec),
        p.join("WrappedBundle").join(&exec),
        p.join(&exec),
    ]
    .iter()
    .any(|f| std::fs::symlink_metadata(f).is_ok_and(|m| m.is_file()));
    if !has_exec {
        return None;
    }
    let version = [
        text(&d, "CFBundleShortVersionString"),
        text(&d, "CFBundleVersion"),
    ]
    .into_iter()
    .find(|v| !v.is_empty());
    Some(App {
        name: p
            .file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        path: p.into(),
        id,
        version: version.unwrap_or_default(),
        size: 0,
    })
}

fn apps_below(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(l) = fsutil::read_dir(dir) else { return };
    for e in l {
        let p = dir.join(&e.name);
        if is_app(&p) {
            if e.kind == fsutil::Kind::Dir {
                out.push(p);
            }
        } else if e.kind == fsutil::Kind::Dir && depth > 0 {
            apps_below(&p, depth - 1, out);
        }
    }
}

/// Every app bundle on this Mac Owl can learn about, Apple's own included.
/// Spotlight adds apps kept in unusual places, so a sibling there still counts.
pub fn bundles(env: &Env) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for (d, depth) in [
        (env.s("Applications"), 3),
        (env.h("Applications"), 3),
        (env.s("Library/Input Methods"), 0),
        (env.h("Library/Input Methods"), 0),
    ] {
        apps_below(&d, depth, &mut v);
    }
    if env.live {
        let o = crate::run::tool(
            "/usr/bin/mdfind",
            &["kMDItemContentType == 'com.apple.application-bundle'"],
        );
        v.extend(o.out.lines().map(PathBuf::from).filter(|p| {
            let s = p.to_string_lossy();
            !p.starts_with("/System")
                && !p.starts_with("/Library/Developer")
                && !p.starts_with("/Library/Apple")
                && !s.contains("/.Trash")
                && !s.contains("/Backups.backupdb/")
                && !s.contains(".app/")
                // Copies and helpers that installed apps keep for themselves.
                && !s.contains("/Library/")
                && p.is_dir()
                // An app on a disk image that is still open is not installed.
                && !(p.starts_with("/Volumes") && fsutil::read_only(p))
        }));
    }
    let mut seen = HashSet::new();
    v.retain(|p| seen.insert(p.clone()));
    v
}

/// Apps the user can uninstall, sorted by name.
pub fn installed(env: &Env) -> Vec<App> {
    let mut v: Vec<App> = bundles(env)
        .par_iter()
        .filter(|p| {
            p.starts_with(env.s("Applications"))
                || p.starts_with(env.h("Applications"))
                || !env.own.iter().any(|o| p.starts_with(o))
        })
        .filter(|p| !fsutil::sip_protected(p))
        .filter_map(|p| app_at(p))
        .filter(|a| {
            !is_apple(&a.id)
                && !a
                    .path
                    .components()
                    .any(|c| c.as_os_str() == "Build" || c.as_os_str() == "DerivedData")
        })
        .collect();
    v.sort_by_key(|a| a.name.to_lowercase());
    v
}

pub fn with_sizes(mut v: Vec<App>) -> Vec<App> {
    v.par_iter_mut()
        .for_each(|a| a.size = fsutil::size(&a.path));
    v
}

/// Verify every path component without redirecting a removal to a link target.
pub(crate) fn bundle_path(p: &Path) -> Result<PathBuf, String> {
    if p.components().any(|c| c == std::path::Component::ParentDir) {
        return Err("its path is not valid".into());
    }
    let absolute = std::path::absolute(p).map_err(|e| e.to_string())?;
    let dir = crate::fdops::open_dir(&absolute).map_err(|e| format!("{}: {e}", p.display()))?;
    crate::fdops::path_of(&dir).ok_or_else(|| "its path is spelled differently on disk".into())
}

pub fn find_app(env: &Env, q: &str) -> Result<App, String> {
    let p = Path::new(q);
    let explicit_path = p.is_absolute() || q.contains('/') || q.starts_with('.');
    if explicit_path {
        let p = bundle_path(p)?;
        return app_at(&p).ok_or_else(|| format!("{q} is not an app"));
    }
    let l = q.to_lowercase();
    let l = l.strip_suffix(".app").unwrap_or(&l);
    let mut hit: Vec<App> = installed(env)
        .into_iter()
        .filter(|a| a.name.to_lowercase() == l || a.id.to_lowercase() == q.to_lowercase())
        .collect();
    if is_app(p)
        && p.exists()
        && let Ok(bp) = bundle_path(p)
        && let Some(local) = app_at(&bp)
        && !hit.iter().any(|a| a.path == local.path)
    {
        hit.push(local);
    }
    match hit.as_slice() {
        [a] => Ok(a.clone()),
        [] => Err(format!("No app is called \"{q}\". See: owl apps")),
        _ => Err(format!(
            "{} apps match \"{q}\". Give the full path of one:\n{}",
            hit.len(),
            hit.iter()
                .map(|a| format!("  {}", a.path.display()))
                .collect::<Vec<_>>()
                .join("\n")
        )),
    }
}

/// Ids of widely shared components. Many unrelated apps embed these.
const GENERIC: &[&str] = &[
    "org.sparkle-project",
    "com.github.electron",
    "com.electron",
    "com.github.squirrel",
    "org.chromium",
    "org.cef",
    "io.sentry",
    "com.crashlytics",
    "com.google.crashpad",
    "com.microsoft.appcenter",
    "org.qt-project",
    "org.python",
    "net.java",
    "com.oracle.java",
    "com.adobe.pepperflashplayer",
    "org.webrtc",
    "com.yourcompany",
    "com.apple",
    "com.example",
];

pub fn generic_id(id: &str) -> bool {
    let l = id.to_lowercase();
    l.matches('.').count() < 1
        || GENERIC
            .iter()
            .any(|g| l == *g || l.strip_prefix(g).is_some_and(|r| r.starts_with('.')))
}

const NESTED: &[&str] = &[
    "app",
    "appex",
    "xpc",
    "systemextension",
    "dext",
    "kext",
    "bundle",
    "plugin",
    "prefpane",
    "qlgenerator",
    "mdimporter",
    "saver",
    "driver",
    "component",
    "service",
    "framework",
];

/// Bundles inside a bundle that are programs of their own.
fn nested(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 || out.len() > 400 {
        return;
    }
    for e in fsutil::read_dir(dir).unwrap_or_default() {
        if e.kind != fsutil::Kind::Dir {
            continue;
        }
        let p = dir.join(&e.name);
        let x = fsutil::ext(&p);
        if NESTED.contains(&x.as_str()) && x != "framework" {
            out.push(p.clone());
        }
        if x != "lproj" {
            nested(&p, depth - 1, out);
        }
    }
}

/// Labels of the launchd jobs shipped inside the app and of helpers it installs with SMJobBless.
fn services_of(p: &Path, info: &plist::Dictionary) -> Vec<String> {
    let mut v: Vec<String> = ["LaunchAgents", "LaunchDaemons"]
        .iter()
        .flat_map(|d| fsutil::list(&p.join("Contents/Library").join(d)))
        .filter_map(|f| {
            plist::Value::from_file(&f)
                .ok()?
                .as_dictionary()?
                .get("Label")?
                .as_string()
                .map(str::to_lowercase)
        })
        .collect();
    if let Some(h) = info
        .get("SMPrivilegedExecutables")
        .and_then(|v| v.as_dictionary())
    {
        v.extend(h.keys().map(|k| k.to_lowercase()));
    }
    v
}

/// How deep `nested` looks. The same for the app that goes and for those that stay, or
/// something of theirs could pass as its own.
const DEPTH: usize = 7;

impl Identity {
    pub fn of(env: &Env, p: &Path) -> Option<Self> {
        let app = app_at(p)?;
        let d = info_plist(p)?;
        let sig = codesign::read(p).unwrap_or_default();
        let vendor: String = app
            .id
            .to_lowercase()
            .split('.')
            .take(2)
            .collect::<Vec<_>>()
            .join(".");
        let mut ids = vec![app.id.to_lowercase()];
        let exec = text(&d, "CFBundleExecutable");
        let mut execs = vec![exec.rsplit('/').next().unwrap_or_default().to_owned()];
        let (mut groups, mut sysext, mut sec) = (
            BTreeSet::from_iter(sig.groups),
            Vec::new(),
            sig.security_product,
        );
        let mut inner = Vec::new();
        nested(&p.join("Contents"), DEPTH, &mut inner);
        for b in inner {
            let Some(n) = info_plist(&b) else { continue };
            let id = text(&n, "CFBundleIdentifier").to_lowercase();
            let x = fsutil::ext(&b);
            let s = codesign::read(&b);
            // A nested program counts when it shares the vendor prefix or the signing team.
            let same_team = sig.team.is_some() && s.as_ref().is_some_and(|s| s.team == sig.team);
            if id.is_empty()
                || generic_id(&id)
                || !(same_team || id.starts_with(&format!("{vendor}.")))
            {
                continue;
            }
            if x == "systemextension" || x == "dext" {
                sysext.push(id.clone());
                sec = true;
            }
            if let Some(s) = s {
                groups.extend(s.groups);
                sec |= s.security_product;
            }
            if x == "bundle" && !same_team {
                continue;
            }
            execs.push(text(&n, "CFBundleExecutable"));
            ids.push(id);
        }
        ids.extend(services_of(p, &d));
        let main = app.id.to_lowercase();
        let mut seen = HashSet::new();
        ids.retain(|i| seen.insert(i.clone()) && (i == &main || !generic_id(i)));
        if ids.first().map(String::as_str) != Some(main.as_str()) {
            ids.retain(|i| i != &main);
            ids.insert(0, main);
        }
        let mut names: Vec<String> = [
            app.name.clone(),
            text(&d, "CFBundleName"),
            text(&d, "CFBundleDisplayName"),
            text(&d, "CrProductDirName"),
        ]
        .into_iter()
        .chain(execs.first().cloned()) // the app's own; nested ones follow
        .chain(localized_names(env, p))
        .map(|n| n.trim().to_lowercase())
        .filter(|n| {
            n.len() >= 3
                && !matches!(
                    n.as_str(),
                    "app"
                        | "electron"
                        | "launcher"
                        | "applet"
                        | "helper"
                        | "java"
                        | "python"
                        | "main"
                        | "client"
                        | "desktop"
                )
        })
        .collect();
        names.sort();
        names.dedup();
        execs.retain(|e| e.len() >= 3);
        execs.sort();
        execs.dedup();
        let cask = brew::cask_of(&brew::casks(env), p, &app);
        let mut receipts = receipts::for_app(env, p);
        // A package may install only what the app needs, so its own list does not name the app.
        if let Some(c) = &cask {
            receipts.extend(
                receipts::all(env)
                    .into_iter()
                    .map(|r| r.id)
                    .filter(|r| c.pkgs.contains(r)),
            );
            receipts.sort();
            receipts.dedup();
        }
        sec |= !sysext.is_empty();
        Some(Self {
            uninstaller: uninstaller(p, &app.name),
            provenance: fsutil::provenance(p),
            data_name: electron_name(p),
            updater_cache: updater_cache(p),
            app,
            ids,
            names,
            execs,
            team: sig.team,
            groups: groups.into_iter().filter(|g| !is_apple(g)).collect(),
            receipts,
            cask,
            system_extensions: sysext,
            security_product: sec,
        })
    }

    pub fn main_id(&self) -> &str {
        self.ids.first().map_or("", String::as_str)
    }

    pub fn vendor(&self) -> String {
        vendor(self.main_id())
    }
}

pub fn vendor(id: &str) -> String {
    id.to_lowercase()
        .split('.')
        .take(2)
        .collect::<Vec<_>>()
        .join(".")
}

/// The app's names in the languages of the user. Some apps call their folders like that.
fn localized_names(env: &Env, p: &Path) -> Vec<String> {
    let global = env.h("Library/Preferences/.GlobalPreferences.plist");
    let languages = plist::Value::from_file(global)
        .ok()
        .and_then(|v| v.into_dictionary()?.remove("AppleLanguages")?.into_array())
        .unwrap_or_default();
    let mut names = Vec::new();
    for l in languages.iter().filter_map(plist::Value::as_string).take(3) {
        let base = l.split('-').next().unwrap_or(l);
        for d in [l, &l.replace('-', "_"), base] {
            let f = p.join(format!("Contents/Resources/{d}.lproj/InfoPlist.strings"));
            names.extend(strings(&f, &["CFBundleName", "CFBundleDisplayName"]));
        }
    }
    names
}

/// Values of a `.strings` file, which comes in several formats that Foundation reads.
fn strings(f: &Path, keys: &[&str]) -> Vec<String> {
    use objc2::{rc::Retained, runtime::AnyObject};
    use objc2_foundation::{NSDictionary, NSString, NSURL};
    let Some(path) = f.to_str().filter(|_| f.is_file()) else {
        return Vec::new();
    };
    objc2::rc::autoreleasepool(|_| {
        let u = NSURL::fileURLWithPath(&NSString::from_str(path));
        // SAFETY: the values are only used after a check of their class.
        let d: Option<Retained<NSDictionary<NSString, AnyObject>>> =
            unsafe { NSDictionary::dictionaryWithContentsOfURL_error(&u) }.ok();
        (keys.iter())
            .filter_map(|k| d.as_ref()?.objectForKey(&*NSString::from_str(k)))
            .filter_map(|v| Some(v.downcast::<NSString>().ok()?.to_string()))
            .collect()
    })
}

/// The vendor's own uninstaller, inside the bundle or next to it.
fn uninstaller(p: &Path, app: &str) -> Option<PathBuf> {
    let hit = |q: &Path, need_name: bool| {
        let n = name(q).to_lowercase();
        n.contains("uninstall")
            && matches!(fsutil::ext(q).as_str(), "app" | "pkg" | "command" | "tool")
            && (!need_name || tokens(app).first().is_some_and(|t| n.contains(t.as_str())))
    };
    for d in [
        "Contents/Resources",
        "Contents/MacOS",
        "Contents/Helpers",
        "Contents/Applications",
        "Contents/Library",
    ] {
        if let Some(u) = fsutil::list(&p.join(d)).into_iter().find(|q| hit(q, false)) {
            return Some(u);
        }
    }
    let parent = p.parent()?;
    fsutil::list(parent)
        .into_iter()
        .find(|q| q != p && hit(q, true))
}

/// The cheap version of an identity, for telling apart who owns what.
#[derive(Clone, Debug, Default)]
pub struct Other {
    pub path: PathBuf,
    pub name: String,
    pub id: String,
    pub ids: Vec<String>,
    pub names: Vec<String>,
    pub team: Option<String>,
    pub groups: Vec<String>,
}

/// All installed apps except those being removed.
pub fn others(env: &Env, leaving: &[PathBuf]) -> Vec<Other> {
    others_checked(env, leaving).0
}

/// All installed apps except those being removed, plus unreadable bundles or folders.
pub fn others_checked(env: &Env, leaving: &[PathBuf]) -> (Vec<Other>, Vec<PathBuf>) {
    let mut unread = Vec::new();
    let mut found = Vec::new();
    for (d, depth) in [
        (env.s("Applications"), 3),
        (env.h("Applications"), 3),
        (env.s("Library/Input Methods"), 0),
        (env.h("Library/Input Methods"), 0),
    ] {
        scan_bundles(&d, depth, &mut found, &mut unread);
    }
    if env.live {
        for p in bundles(env) {
            if !found.contains(&p) {
                found.push(p);
            }
        }
    }
    found.sort();
    found.dedup();
    let mut out = Vec::new();
    for p in found {
        if leaving.iter().any(|l| p.starts_with(l)) {
            continue;
        }
        match Identity::light(&p) {
            Some(o) => out.push(o),
            None => {
                // An unreadable app bundle must keep sibling prefix matches unverified.
                if is_app(&p) && fsutil::is_real_dir(&p) {
                    unread.push(p);
                }
            }
        }
    }
    unread.sort();
    unread.dedup();
    (out, unread)
}

fn scan_bundles(dir: &Path, depth: usize, out: &mut Vec<PathBuf>, unread: &mut Vec<PathBuf>) {
    let list = match fsutil::read_dir(dir) {
        Ok(l) => l,
        Err(e) => {
            if fsutil::is_denied(&e) {
                unread.push(dir.to_path_buf());
            }
            return;
        }
    };
    for e in list {
        let p = dir.join(&e.name);
        if is_app(&p) {
            if e.kind == fsutil::Kind::Dir {
                out.push(p);
            }
        } else if e.kind == fsutil::Kind::Dir && depth > 0 {
            scan_bundles(&p, depth - 1, out, unread);
        }
    }
}

impl Identity {
    /// The cheap version for an app at this path.
    pub fn light(p: &Path) -> Option<Other> {
        let a = app_at(p)?;
        let d = info_plist(p)?;
        let sig = codesign::read(p).unwrap_or_default();
        let mut inner = Vec::new();
        nested(&p.join("Contents"), DEPTH, &mut inner);
        let mut ids = vec![a.id.to_lowercase()];
        ids.extend(
            inner
                .iter()
                .filter_map(|b| info_plist(b))
                .map(|n| text(&n, "CFBundleIdentifier").to_lowercase())
                .chain(services_of(p, &d))
                .filter(|i| !i.is_empty() && !generic_id(i)),
        );
        let mut names: Vec<String> = [
            a.name.clone(),
            text(&d, "CFBundleName"),
            text(&d, "CFBundleDisplayName"),
            text(&d, "CFBundleExecutable"),
            // Electron names the data folder after this.
            electron_name(p).unwrap_or_default(),
        ]
        .iter()
        .map(|n| n.to_lowercase())
        .filter(|n| n.len() >= 3)
        .collect();
        names.sort();
        names.dedup();
        Some(Other {
            path: a.path,
            name: a.name,
            id: a.id.to_lowercase(),
            ids,
            names,
            team: sig.team,
            groups: sig.groups,
        })
    }
}

impl Other {
    /// The same for a plug-in, which has no program that could be opened.
    pub fn plugin(p: &Path) -> Option<Self> {
        let d = info_plist(p)?;
        let id = text(&d, "CFBundleIdentifier").to_lowercase();
        let sig = codesign::read(p).unwrap_or_default();
        let mut inner = Vec::new();
        nested(&p.join("Contents"), 3, &mut inner);
        let mut ids = vec![id.clone()];
        ids.extend(
            inner
                .iter()
                .filter_map(|b| info_plist(b))
                .map(|n| text(&n, "CFBundleIdentifier").to_lowercase()),
        );
        ids.retain(|i| !i.is_empty() && !generic_id(i));
        let name = p.file_stem()?.to_string_lossy().into_owned();
        let mut names: Vec<String> = [name.clone(), text(&d, "CFBundleName")]
            .iter()
            .map(|n| n.to_lowercase())
            .filter(|n| n.len() >= 3)
            .collect();
        names.sort();
        names.dedup();
        Some(Self {
            path: p.into(),
            name,
            id,
            ids,
            names,
            team: sig.team,
            groups: sig.groups,
        })
    }
}
