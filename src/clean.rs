//! Things that can be cleaned. Every group says what it is and what happens when it goes.
use crate::env::Env;
use crate::fsutil::{self, Ctl, Kind, days_since, name};
use crate::item::{self, Certainty, Item};
use crate::running::Running;
use crate::safety::{Scope, chromium_cache, is_apple};
use rayon::prelude::*;
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize)]
pub struct Group {
    pub key: &'static str,
    pub title: &'static str,
    pub about: &'static str,
    pub symbol: &'static str,
    /// Nothing in it is preselected.
    pub review: bool,
    /// Can only be erased, because it is already in the Trash.
    pub erase_only: bool,
    pub items: Vec<Item>,
    /// Why part of it could not be read.
    pub notice: Option<String>,
}

impl Group {
    pub fn size(&self) -> u64 {
        self.items.iter().map(|i| i.size).sum()
    }
}

/// (path in home, label, what happens, slow to rebuild)
pub const DEV_CACHES: &[(&str, &str, &str, bool)] = &[
    (
        ".npm/_cacache",
        "npm",
        "Packages download again when needed",
        false,
    ),
    (
        ".npm/_logs",
        "npm logs",
        "Only used to look into errors",
        false,
    ),
    (
        ".npm/_npx",
        "npx",
        "Tools download again when needed",
        false,
    ),
    (
        ".yarn/cache",
        "Yarn",
        "Packages download again when needed",
        true,
    ),
    (
        ".bun/install/cache",
        "Bun",
        "Packages download again when needed",
        false,
    ),
    (
        ".pnpm-store",
        "pnpm",
        "Packages download again when needed",
        true,
    ),
    (
        "Library/pnpm/store",
        "pnpm",
        "Packages download again when needed",
        true,
    ),
    (
        ".cargo/registry/cache",
        "Cargo packages",
        "Crates download again when needed",
        false,
    ),
    (
        ".cargo/registry/src",
        "Cargo sources",
        "Unpacked again from the cache",
        false,
    ),
    (
        ".cargo/git/checkouts",
        "Cargo Git checkouts",
        "Checked out again when needed",
        false,
    ),
    (
        ".gradle/caches",
        "Gradle",
        "Dependencies download again when needed",
        true,
    ),
    (
        ".gradle/wrapper/dists",
        "Gradle versions",
        "Gradle downloads again when needed",
        true,
    ),
    (
        ".m2/repository",
        "Maven",
        "Dependencies download again; locally installed artifacts are lost",
        true,
    ),
    (
        ".ivy2/cache",
        "Ivy",
        "Dependencies download again when needed",
        true,
    ),
    (
        "go/pkg/mod/cache/download",
        "Go modules",
        "Modules download again when needed",
        true,
    ),
    (
        ".pub-cache/hosted",
        "Dart and Flutter packages",
        "Packages download again when needed",
        true,
    ),
    (
        ".gem/cache",
        "RubyGems",
        "Gems download again when needed",
        false,
    ),
    (
        ".bundle/cache",
        "Bundler",
        "Gems download again when needed",
        false,
    ),
    (
        ".composer/cache",
        "Composer",
        "Packages download again when needed",
        false,
    ),
    (
        ".nuget/packages",
        "NuGet",
        "Packages download again when needed",
        true,
    ),
    (
        ".cache/pip",
        "pip",
        "Packages download again when needed",
        false,
    ),
    (
        ".cache/uv",
        "uv",
        "Packages download again when needed",
        false,
    ),
    (
        ".cache/pre-commit",
        "pre-commit",
        "Hooks are set up again when needed",
        false,
    ),
    (
        ".cache/yarn",
        "Yarn",
        "Packages download again when needed",
        false,
    ),
    (
        ".cache/node",
        "Node.js",
        "Tools download again when needed",
        false,
    ),
    // Not the whole folder: it also holds the sign-in token.
    (
        ".cache/huggingface/hub",
        "Hugging Face models",
        "Models download again, often several GB",
        true,
    ),
    (
        ".cache/huggingface/datasets",
        "Hugging Face datasets",
        "Datasets download again, often several GB",
        true,
    ),
    (
        ".cache/huggingface/xet",
        "Hugging Face downloads",
        "Parts of models download again when needed",
        true,
    ),
    (
        ".cache/torch",
        "PyTorch models",
        "Models download again, often several GB",
        true,
    ),
    (
        ".cache/puppeteer",
        "Puppeteer browsers",
        "Browsers download again when needed",
        true,
    ),
    (
        ".conda/pkgs",
        "Conda packages",
        "Packages download again when needed",
        true,
    ),
    (
        "Library/Developer/Xcode/DerivedData",
        "Xcode build data",
        "Projects build from scratch next time",
        false,
    ),
    (
        "Library/Developer/Xcode/iOS DeviceSupport",
        "Xcode device support",
        "Copied again from the device when it connects",
        true,
    ),
    (
        "Library/Developer/Xcode/watchOS DeviceSupport",
        "Xcode watch support",
        "Copied again from the device when it connects",
        true,
    ),
    (
        "Library/Developer/CoreSimulator/Caches",
        "iOS Simulator",
        "Rebuilt when a simulator starts",
        false,
    ),
];

/// Caches that take long to download again: listed, not preselected.
const HEAVY: &[&str] = &[
    "ms-playwright",
    "cypress",
    "puppeteer",
    "jetbrains",
    "huggingface",
    "torch",
    "coursier",
    "electron",
    "homebrew",
    "whisper",
    "ollama",
];

/// The same for folders where a tool also keeps what projects run with.
const IN_USE: &[&str] = &["pypoetry", "org.R-project.R"];

/// Where tools check out Git repositories they fetched, each `*` being one folder.
const CHECKOUTS: &[&str] = &[
    ".cargo/git/checkouts/*/*",
    ".cache/pre-commit/*",
    ".cache/uv/git-v0/checkouts/*/*",
    "Library/Caches/Homebrew/*",
    "Library/Developer/Xcode/DerivedData/*/SourcePackages/checkouts/*",
];

/// Is this in a repository that a tool fetched, and can fetch again? Anywhere else a repository may
/// be the user's work.
pub fn fetched(env: &Env, p: &Path) -> bool {
    let Ok(rel) = p.strip_prefix(&env.home) else {
        return false;
    };
    let parts: Vec<_> = rel.iter().collect();
    CHECKOUTS.iter().any(|c| {
        let want: Vec<_> = c.split('/').collect();
        parts.len() > want.len() && want.iter().zip(&parts).all(|(w, p)| *w == "*" || p == w)
    })
}

pub const KEYS: &[&str] = &[
    "caches",
    "web",
    "dev",
    "brew",
    "heavy",
    "logs",
    "system",
    "installers",
    "partial",
    "broken",
    "mail",
    "devices",
    "orphans",
    "trash",
];

const DAY: i64 = 86_400;

pub const OPEN: &str = "a running process has it open";

fn group(
    key: &'static str,
    title: &'static str,
    symbol: &'static str,
    about: &'static str,
    review: bool,
    items: Vec<Item>,
) -> Group {
    Group {
        key,
        title,
        about,
        symbol,
        review,
        erase_only: false,
        items,
        notice: None,
    }
}

pub fn scan(env: &Env, ctl: &Ctl) -> Vec<Group> {
    let run = Running::scan(env);
    let fda = env.full_disk_access();
    let lib = env.h("Library");
    let mut groups: Vec<Group> = Vec::new();
    let children = |d: &Path, what: &str, why: &str| -> Vec<Item> {
        fsutil::read_dir(d)
            .unwrap_or_default()
            .into_iter()
            .filter(|e| {
                let n = e.name.to_string_lossy();
                !is_apple(&n) && !n.starts_with('.')
            })
            .map(|e| Item::new(d.join(e.name), what, why, Scope::Clean))
            .collect()
    };

    ctl.say("Looking at app caches");
    let (heavy, mut caches): (Vec<_>, Vec<_>) =
        children(&lib.join("Caches"), "Cache", "The app recreates it")
            .into_iter()
            .map(|mut i| {
                if IN_USE.contains(&i.label.as_str()) {
                    i.why = "Projects may need their packages installed again".into();
                }
                i
            })
            .partition(|i| {
                IN_USE.contains(&i.label.as_str())
                    || HEAVY.iter().any(|h| i.label.to_lowercase().contains(h))
            });
    if fda {
        for c in fsutil::list(&lib.join("Containers"))
            .into_iter()
            .filter(|c| !is_apple(&name(c)))
        {
            caches.extend(
                children(
                    &c.join("Data/Library/Caches"),
                    "Cache",
                    "The app recreates it",
                )
                .into_iter()
                .map(|i| {
                    let l = format!("{} / {}", name(&c), i.label);
                    i.label(l)
                }),
            );
        }
        for c in fsutil::list(&lib.join("Group Containers"))
            .into_iter()
            .filter(|c| !is_apple(&name(c)))
        {
            caches.extend(
                children(&c.join("Library/Caches"), "Cache", "The app recreates it")
                    .into_iter()
                    .map(|i| {
                        let l = format!("{} / {}", name(&c), i.label);
                        i.label(l)
                    }),
            );
        }
    }
    let (plugins, apps) = (
        crate::plugins::installed(env),
        crate::identity::others(env, &[]),
    );
    for i in &mut caches {
        // "container / folder" for sandboxed apps: either name may tell whose it is.
        let mut names = i.label.split(" / ");
        if let Some(why) = names.find_map(|n| crate::plugins::keeps(n, &plugins, &apps)) {
            i.why = why;
            i.by_hand = true;
        }
    }
    let mut g = group(
        "caches",
        "App caches",
        "shippingbox",
        "Temporary files. Apps create them again, so the next launch may be slower.",
        false,
        caches,
    );
    if !fda {
        g.notice = Some(
            "Caches of sandboxed apps are not included, because Owl has no Full Disk Access."
                .into(),
        );
    }
    groups.push(g);

    ctl.say("Looking at browser caches");
    let mut web = Vec::new();
    chromium(env, &lib.join("Application Support"), 0, &mut web);
    groups.push(group(
        "web",
        "Browser and Electron caches",
        "globe",
        "Web and graphics caches, and crash reports. Cookies, passwords, history and sign-ins stay.",
        false,
        web,
    ));

    let dev = |slow: bool| -> Vec<Item> {
        DEV_CACHES
            .iter()
            .filter(|d| d.3 == slow)
            .map(|(d, l, why, _)| {
                Item::new(env.h(d), "Developer cache", *why, Scope::Clean).label(*l)
            })
            .filter(|i| i.id.is_some())
            .collect()
    };
    groups.push(group(
        "dev",
        "Developer caches",
        "hammer",
        "Downloaded packages and build data. Tools fetch or build them again when needed.",
        false,
        dev(false),
    ));
    let kept = crate::brew::kept(env);
    let old: Vec<Item> = kept
        .iter()
        .filter_map(|k| {
            let why = format!("Homebrew also keeps version {}", k.newer.as_ref()?);
            Some(
                Item::new(k.file.clone(), "Homebrew download", why, Scope::Clean)
                    .label(format!("{} {}", k.package, k.version)),
            )
        })
        .collect();
    let base = lib.join("Caches/Homebrew");
    let mut slow = Vec::new();
    for i in heavy {
        // A folder and a file in it must not be in the list both.
        if old.is_empty() || i.path != base {
            slow.push(i);
            continue;
        }
        for p in fsutil::list(&base) {
            let n = name(&p);
            if n == "downloads" {
                let rest = fsutil::list(&p);
                slow.extend(
                    (rest.into_iter())
                        .filter(|f| !old.iter().any(|o| o.path == *f))
                        .map(|f| {
                            let k = kept.iter().find(|k| k.file == f);
                            let l = k.map_or_else(
                                || format!("Homebrew / {}", name(&f)),
                                |k| format!("{} {}", k.package, k.version),
                            );
                            let mut i = Item::new(
                                f,
                                "Homebrew download",
                                "The newest one, or its version is not clear",
                                Scope::Clean,
                            )
                            .label(l);
                            i.by_hand = true;
                            i
                        }),
                );
            } else if n != "Cask" && !p.is_symlink() {
                slow.push(
                    Item::new(p, "Cache", "Homebrew recreates it", Scope::Clean)
                        .label(format!("Homebrew / {n}")),
                );
            }
        }
    }
    slow.extend(dev(true));
    groups.push(group(
        "brew",
        "Older Homebrew downloads",
        "clock.arrow.circlepath",
        "Installers Homebrew no longer needs. The newest one of every package stays.",
        false,
        old,
    ));
    groups.push(group(
        "heavy",
        "Large downloads",
        "arrow.down.circle",
        "Caches that are safe to remove but take long to download again.",
        true,
        slow,
    ));

    ctl.say("Looking at logs");
    let mut logs: Vec<Item> =
        children(&lib.join("Logs"), "Logs", "Only used to look into problems");
    logs.extend(old_reports(&lib.join("Logs/DiagnosticReports")));
    groups.push(group("logs", "Logs and crash reports", "doc.text", "Records apps write for troubleshooting. Crash reports are listed once they are a week old.", false, logs));

    let mut sys = children(
        &env.s("Library/Caches"),
        "Cache for all users",
        "Apps recreate it",
    );
    sys.extend(children(
        &env.s("Library/Logs"),
        "Logs for all users",
        "Only used to look into problems",
    ));
    groups.push(group(
        "system",
        "Caches and logs for all users",
        "person.2",
        "The same kinds of files, shared by all users. May need an administrator password.",
        true,
        sys,
    ));

    ctl.say("Looking at downloads");
    let downloads = env.h("Downloads");
    let list = fsutil::read_dir(&downloads);
    let blocked_downloads = list.as_ref().is_err_and(fsutil::is_denied);
    let files: Vec<PathBuf> = list
        .unwrap_or_default()
        .into_iter()
        .map(|e| downloads.join(e.name))
        .collect();
    let installer = |p: &Path| {
        matches!(
            fsutil::ext(p).as_str(),
            "dmg" | "pkg" | "mpkg" | "xip" | "iso"
        )
    };
    // A download may keep the date its maker gave it, so the day it came here counts too.
    let old = files
        .iter()
        .filter(|p| installer(p))
        .map(|p| {
            let came = fsutil::added(p).unwrap_or(0).max(fsutil::mtime(p));
            (p, days_since(came))
        })
        .filter(|(_, days)| *days >= 14)
        .map(|(p, days)| {
            Item::new(
                p.clone(),
                "Installer",
                format!("In Downloads for {}", fsutil::count(days as usize, "day")),
                Scope::Clean,
            )
        })
        .collect();
    let mut g = group(
        "installers",
        "Old installers",
        "opticaldiscdrive",
        "Disk images and packages that have been in Downloads for two weeks.",
        true,
        old,
    );
    if blocked_downloads {
        g.notice = Some("macOS did not let Owl read Downloads. Allow it in System Settings > Privacy & Security > Files & Folders.".into());
    }
    groups.push(g);
    let partial = files
        .iter()
        .filter_map(|p| {
            let ext = fsutil::ext(p);
            if !matches!(
                ext.as_str(),
                "crdownload" | "part" | "partial" | "download" | "opdownload" | "aria2"
            ) {
                return None;
            }
            let meta = std::fs::symlink_metadata(p).ok()?;
            let safari_bundle = ext == "download"
                && meta.is_dir()
                && plist::Value::from_file(p.join("Info.plist"))
                    .ok()
                    .and_then(|v| v.into_dictionary())
                    .is_some_and(|d| {
                        d.contains_key("DownloadEntryURL")
                            || d.contains_key("DownloadEntryProgressBytesSoFar")
                    });
            if !meta.is_file() && !safari_bundle {
                return None;
            }
            let added = fsutil::added(p);
            let came = added.unwrap_or_else(fsutil::now).max(newest(p));
            if fsutil::now() - came <= DAY {
                return None;
            }
            if !crate::sys::proc::holding(p).is_empty() {
                return None;
            }
            let strong = matches!(ext.as_str(), "crdownload" | "opdownload")
                || safari_bundle
                || (ext == "aria2" && p.with_extension("").is_file());
            let (why, needs_review) = if strong && added.is_some() {
                ("Stopped more than a day ago", false)
            } else {
                (
                    "Only its extension looks like an incomplete download; review before removing",
                    true,
                )
            };
            let mut item = Item::new(p.clone(), "Incomplete download", why, Scope::Clean);
            if needs_review {
                item.document = true;
            }
            Some(item)
        })
        .collect();
    groups.push(group(
        "partial",
        "Incomplete downloads",
        "arrow.down.to.line.compact",
        "Downloads that never finished and have not changed for a day.",
        false,
        partial,
    ));
    let mut broken: Vec<Item> = files
        .iter()
        .filter_map(|p| {
            damaged(p).map(|w| Item::new(p.clone(), "Broken download", w, Scope::Clean))
        })
        .collect();
    broken.extend(broken_preferences(env));
    groups.push(group(
        "broken",
        "Broken files",
        "exclamationmark.triangle",
        "Downloads that are cut short, and preference files that no app can read.",
        true,
        broken,
    ));

    ctl.say("Looking at mail and message copies");
    let (mail, notice) = messages(env, fda);
    let mut g = group(
        "mail",
        "Mail and chat downloads",
        "envelope",
        "Local attachment copies and cached chat media. Review carefully: local edits or items deleted from the server cannot be downloaded again.",
        true,
        mail,
    );
    g.notice = notice;
    groups.push(g);

    let (dev, notice) = devices(env, fda);
    let mut g = group(
        "devices",
        "iPhone and iPad backups and firmware",
        "iphone",
        "A backup cannot be made again once the device is gone. Firmware can be downloaded again.",
        true,
        dev,
    );
    g.notice = notice;
    groups.push(g);

    ctl.say("Looking for data of removed apps");
    let found = crate::find::leftovers(env, ctl);
    let notice = found.notice(env);
    let mut g = group(
        "orphans",
        "Data of removed apps",
        "questionmark.folder",
        "Files whose app is no longer installed. They may hold settings or licenses.",
        true,
        found.items,
    );
    g.notice = notice;
    groups.push(g);

    ctl.say("Looking at the Trash");
    let (trash, notice) = trash(env);
    let mut g = group(
        "trash",
        "Trash",
        "trash",
        "Everything in the Trash on all disks. This cannot be undone, and Owl can then put nothing back.",
        true,
        trash,
    );
    g.erase_only = true;
    g.notice = notice;
    groups.push(g);

    // Each file is listed once. "Broken" says more than "old installer"; otherwise the first group keeps it.
    // What lies inside the data of a removed app goes with that, or it would count twice.
    let paths = |key: &str| -> HashSet<PathBuf> {
        groups
            .iter()
            .filter(|g| g.key == key)
            .flat_map(|g| &g.items)
            .filter(|i| i.blocked.is_none())
            .map(|i| i.path.clone())
            .collect()
    };
    let (bad, gone) = (paths("broken"), paths("orphans"));
    let mut seen = HashSet::new();
    for g in &mut groups {
        let own = g.key == "broken";
        g.items.retain(|i| {
            (own || !bad.contains(&i.path))
                && !i.path.ancestors().skip(1).any(|a| gone.contains(a))
                && seen.insert(i.path.clone())
        });
    }

    let open = crate::sys::proc::open_paths();
    groups.par_iter_mut().for_each(|g| {
        judge(env, &run, &open, g.review, &mut g.items, ctl);
        // Trivial entries only add noise, except where being there is the point.
        g.items.retain(|i| {
            i.size >= 4096
                || matches!(g.key, "broken" | "trash" | "orphans" | "devices")
                || i.unread
        });
        g.items.sort_by_key(|i| std::cmp::Reverse(i.size));
    });
    groups.retain(|g| !g.items.is_empty() || g.notice.is_some());
    groups
}

/// Measures the items, and says which may go and which go by themselves.
fn judge(env: &Env, run: &Running, open: &[PathBuf], review: bool, items: &mut [Item], ctl: &Ctl) {
    item::measure(env, items, ctl);
    for i in items {
        let certain = !review && !i.document && !i.by_hand;
        i.waits = None;
        if i.scope == Scope::Clean
            && i.blocked.is_none()
            && let Some(a) = run.owner_of(env, &i.path).or_else(|| run.holds(&i.path))
        {
            let app = run.app_to_quit(env, &i.path);
            let a = app.map_or(a, fsutil::app_name);
            i.blocked = Some(format!("{a} is running"));
            i.waits = app.filter(|_| certain).map(Path::to_path_buf);
        }
        if i.scope == Scope::Clean
            && i.blocked.is_none()
            && crate::sys::proc::any_open(open, &i.path)
        {
            i.blocked = Some(OPEN.into());
        }
        i.selected = certain && i.blocked.is_none();
    }
}

/// Less than this is not worth quitting an app for.
const WORTH: u64 = 50_000_000;

/// Open apps that keep something from being cleaned, and how much, the largest first.
pub fn waiting<'a>(items: impl Iterator<Item = &'a Item>) -> Vec<(PathBuf, u64)> {
    let mut v: Vec<(PathBuf, u64)> = vec![];
    let own = crate::env::own_app();
    for i in items {
        let Some(a) = i.waits.as_ref().filter(|a| own.as_ref() != Some(a)) else {
            continue;
        };
        match v.iter_mut().find(|(p, _)| p == a) {
            Some((_, n)) => *n += i.size,
            None => v.push((a.clone(), i.size)),
        }
    }
    v.retain(|(_, n)| *n >= WORTH);
    v.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    v
}

/// Looks again at what waited for an app that has quit since. What is gone is left out.
pub fn again(env: &Env, items: Vec<Item>, ctl: &Ctl) -> Vec<Item> {
    let mut v: Vec<Item> = items
        .into_iter()
        .filter_map(|i| {
            Some(Item {
                id: Some(crate::fsutil::FileId::of(&i.path)?),
                blocked: None,
                ..i
            })
        })
        .collect();
    let open = crate::sys::proc::open_paths();
    judge(env, &Running::scan(env), &open, false, &mut v, ctl);
    v
}

fn newest(p: &Path) -> i64 {
    fsutil::probe(p, &Ctl::default()).newest
}

fn old_reports(d: &Path) -> Vec<Item> {
    fsutil::read_dir(d)
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.kind == Kind::File && days_since(e.mtime) >= 7)
        .map(|e| {
            let n = days_since(e.mtime);
            Item::new(
                d.join(e.name),
                "Crash report",
                format!("Written {} ago", fsutil::count(n as usize, "day")),
                Scope::Clean,
            )
        })
        .collect()
}

/// Cache folders of Chromium and Electron profiles, only where the profile is recognized.
fn chromium(env: &Env, dir: &Path, depth: usize, out: &mut Vec<Item>) {
    let kids: Vec<PathBuf> = fsutil::read_dir(dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.kind == Kind::Dir)
        .map(|e| dir.join(e.name))
        .collect();
    let json_obj = |p: &Path| {
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() <= 8 << 20)
            && std::fs::read(p)
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .is_some_and(|v| v.is_object())
    };
    let has_local_state = depth > 0
        && (json_obj(&dir.join("Local State"))
            || (depth > 1
                && dir
                    .parent()
                    .is_some_and(|p| json_obj(&p.join("Local State")))));
    for k in kids {
        let n = name(&k);
        if is_apple(&n) {
            continue;
        }
        if chromium_cache(&n) {
            let markers = [
                "Preferences",
                "Cookies",
                "History",
                "Bookmarks",
                "Local Storage",
                "IndexedDB",
                "Web Data",
                "Login Data",
                "Network Persistent State",
            ]
            .iter()
            .filter(|m| **m != n.as_str())
            .filter(|m| {
                let p = dir.join(m);
                if **m == "Preferences" {
                    json_obj(&p)
                } else {
                    p.exists()
                }
            })
            .count();
            // Never let Crashpad or a lone Preferences file qualify an unrelated app's folder.
            if has_local_state || markers >= 2 {
                let base = env.h("Library/Application Support");
                let label = k.strip_prefix(base).unwrap_or(&k).display().to_string();
                let (what, why) = if n == "Crashpad" {
                    ("Crash reports", "Only used to look into problems")
                } else {
                    ("Web cache", "Loaded again from the web when needed")
                };
                out.push(Item::new(k, what, why, Scope::Clean).label(label));
            }
        } else if depth < 3 {
            chromium(env, &k, depth + 1, out);
        }
    }
}

/// Why a downloaded file cannot be complete, judged by the marks its format ends or begins with.
fn damaged(p: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let m = std::fs::symlink_metadata(p).ok()?;
    if !m.is_file()
        || fsutil::flags(p) & fsutil::SF_DATALESS != 0
        || fsutil::now() - fsutil::mtime(p) < DAY
    {
        return None;
    }
    let x = fsutil::ext(p);
    if !matches!(x.as_str(), "dmg" | "zip" | "pkg" | "xip") {
        return None;
    }
    if m.len() == 0 {
        return Some("It is empty".into());
    }
    let mut f = std::fs::File::open(p).ok()?;
    let mut head = [0u8; 4];
    f.read_exact(&mut head).ok()?;
    let tail_len = m.len().min(66_000);
    f.seek(SeekFrom::End(-(tail_len as i64))).ok()?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail).ok()?;
    let has = |sig: &[u8]| tail.windows(sig.len()).any(|w| w == sig);
    let bad = match x.as_str() {
        // UDIF images end with a "koly" block; raw images have an Apple partition or file system instead.
        "dmg" => !has(b"koly") && !has(b"cdsaencr") && !raw_image(p),
        "zip" => &head == b"PK\x03\x04" && !has(b"PK\x05\x06"),
        _ => {
            return (&head != b"xar!")
                .then(|| "It is not an installer, so it cannot be opened".into());
        }
    };
    bad.then(|| "The end of the file is missing, so it cannot be opened".into())
}

fn raw_image(p: &Path) -> bool {
    use std::io::Read;
    let mut b = vec![0u8; 2048];
    std::fs::File::open(p)
        .and_then(|mut f| f.read_exact(&mut b))
        .is_ok()
        && (b[510..512] == [0x55, 0xaa]
            || &b[..2] == b"ER"
            || &b[32..36] == b"NXSB"
            || matches!(&b[1024..1026], b"H+" | b"HX")
            || b.starts_with(b"encrcdsa"))
}

fn broken_preferences(env: &Env) -> Vec<Item> {
    fsutil::read_dir(&env.h("Library/Preferences"))
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.kind == Kind::File && !is_apple(&e.name.to_string_lossy()))
        .map(|e| env.h("Library/Preferences").join(e.name))
        .filter(|p| fsutil::ext(p) == "plist")
        .filter(|p| {
            std::fs::read(p)
                .is_ok_and(|b| plist::Value::from_reader(std::io::Cursor::new(&b)).is_err())
        })
        .filter(|p| {
            !env.live || !crate::run::tool("/usr/bin/plutil", &["-lint", &p.to_string_lossy()]).ok()
        })
        .map(|p| {
            Item::new(
                p,
                "Broken preferences",
                "Not a readable preference file",
                Scope::Clean,
            )
            .sure(Certainty::Certain)
        })
        .collect()
}

fn is_telegram_container(n: &str) -> bool {
    n == "ru.keepcoder.Telegram"
        || n.split_once('.').is_some_and(|(t, rest)| {
            t.len() == 10
                && t.chars().all(|c| c.is_ascii_alphanumeric())
                && t.chars().any(|c| c.is_ascii_digit())
                && rest == "ru.keepcoder.Telegram"
        })
}

fn messages(env: &Env, fda: bool) -> (Vec<Item>, Option<String>) {
    let mut v = Vec::new();
    if fda {
        for (d, l) in [
            (
                "Library/Containers/com.apple.mail/Data/Library/Mail Downloads",
                "Opened mail attachments",
            ),
            ("Library/Messages/Caches", "Messages previews"),
        ] {
            for p in fsutil::list(&env.h(d)) {
                let n = name(&p);
                let mut item = Item::new(
                    p,
                    l,
                    "Local copy; may hold edits or attachments no longer on the server",
                    Scope::Clean,
                )
                .label(n);
                item.document = true;
                v.push(item);
            }
        }
        for g in fsutil::list(&env.h("Library/Group Containers"))
            .into_iter()
            .filter(|g| is_telegram_container(&name(g)))
        {
            for a in fsutil::list(&g.join("stable"))
                .into_iter()
                .filter(|a| name(a).starts_with("account-"))
            {
                let m = a.join("postbox/media");
                if fsutil::is_real_dir(&m) {
                    let mut item = Item::new(
                        m,
                        "Telegram media",
                        "Local cache; media removed from the server cannot be downloaded again",
                        Scope::Clean,
                    )
                    .label("Telegram media");
                    item.document = true;
                    v.push(item);
                }
            }
        }
    }
    (
        v,
        (!fda).then(|| "Mail and message copies can only be read with Full Disk Access.".into()),
    )
}

fn devices(env: &Env, fda: bool) -> (Vec<Item>, Option<String>) {
    let mut v = Vec::new();
    for b in fsutil::list(&env.h("Library/Application Support/MobileSync/Backup")) {
        let info = plist::Value::from_file(b.join("Info.plist")).ok();
        let g = |k: &str| {
            info.as_ref()
                .and_then(|i| i.as_dictionary()?.get(k)?.as_string().map(str::to_owned))
        };
        let days = days_since(fsutil::mtime(&b.join("Manifest.db")).max(fsutil::mtime(&b)));
        let n = g("Device Name")
            .or_else(|| g("Display Name"))
            .unwrap_or_else(|| name(&b));
        let mut item = Item::new(
            b,
            "Device backup",
            format!(
                "Last updated {} ago; cannot be recreated without the device",
                fsutil::count(days as usize, "day")
            ),
            Scope::Clean,
        )
        .label(format!("Backup of {n}"));
        item.by_hand = true;
        v.push(item);
    }
    for d in [
        "Library/iTunes/iPhone Software Updates",
        "Library/iTunes/iPad Software Updates",
        "Library/iTunes/iPod Software Updates",
        "Library/Group Containers/K36BKF7T3D.group.com.apple.configurator/Library/Caches/Firmware",
    ] {
        for p in fsutil::list(&env.h(d))
            .into_iter()
            .filter(|p| fsutil::ext(p) == "ipsw")
        {
            v.push(Item::new(
                p,
                "Firmware",
                "Downloads again when you update or restore a device",
                Scope::Clean,
            ));
        }
    }
    (
        v,
        (!fda).then(|| "Device backups can only be read with Full Disk Access.".into()),
    )
}

fn trash(env: &Env) -> (Vec<Item>, Option<String>) {
    let mut v = Vec::new();
    let mut notice = None;
    let mut dirs = vec![env.h(".Trash")];
    dirs.extend(
        fsutil::list(&env.s("Volumes"))
            .into_iter()
            .filter(|p| !p.is_symlink())
            .map(|p| p.join(".Trashes").join(env.uid.to_string())),
    );
    for d in dirs {
        match fsutil::read_dir(&d) {
            Ok(l) => v.extend(l.into_iter().filter(|e| e.name != ".DS_Store").map(|e| Item::new(d.join(e.name), "In the Trash", "You moved it to the Trash", Scope::Trash))),
            Err(e) if fsutil::is_denied(&e) => notice = Some("macOS only lets Owl see the Trash with Full Disk Access. You can still empty it in Finder.".into()),
            Err(_) => {}
        }
    }
    (v, notice)
}
