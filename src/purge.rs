//! Build output of projects. Listed only with proof that it can be made again.
use crate::env::Env;
use crate::fsutil::{self, Ctl, Entry, Kind, days_since, name};
use crate::item::{self, Item};
use crate::running::Running;
use crate::safety::Scope;
use rayon::prelude::*;
use std::path::{Path, PathBuf};

const SKIP: &[&str] = &[
    "Library",
    "Applications",
    "Music",
    "Movies",
    "Pictures",
    "Public",
];

struct Rule {
    dir: &'static str,
    /// Any of these next to the folder; `*.ext` matches by extension.
    beside: &'static [&'static str],
    /// Any of these inside the folder, when given.
    inside: &'static [&'static str],
    how: &'static str,
}

const fn r(
    dir: &'static str,
    beside: &'static [&'static str],
    inside: &'static [&'static str],
    how: &'static str,
) -> Rule {
    Rule {
        dir,
        beside,
        inside,
        how,
    }
}

const RULES: &[Rule] = &[
    r(
        "node_modules",
        &["package.json"],
        &[],
        "npm, yarn or pnpm installs it again",
    ),
    r(
        "target",
        &["Cargo.toml"],
        &["CACHEDIR.TAG", ".rustc_info.json"],
        "cargo build makes it again",
    ),
    r("target", &["pom.xml"], &[], "mvn package makes it again"),
    r("target", &["build.sbt"], &[], "sbt compile makes it again"),
    r(
        ".venv",
        &[
            "requirements.txt",
            "pyproject.toml",
            "Pipfile",
            "uv.lock",
            "poetry.lock",
            "setup.py",
        ],
        &["pyvenv.cfg"],
        "Python packages install again",
    ),
    r(
        "venv",
        &[
            "requirements.txt",
            "pyproject.toml",
            "Pipfile",
            "uv.lock",
            "poetry.lock",
            "setup.py",
        ],
        &["pyvenv.cfg"],
        "Python packages install again",
    ),
    r(
        ".tox",
        &["tox.ini", "pyproject.toml", "setup.cfg"],
        &[],
        "tox makes it again",
    ),
    r(".nox", &["noxfile.py"], &[], "nox makes it again"),
    r(
        ".pytest_cache",
        &[],
        &["CACHEDIR.TAG"],
        "pytest makes it again",
    ),
    r(".mypy_cache", &[], &["CACHEDIR.TAG"], "mypy makes it again"),
    r(".ruff_cache", &[], &["CACHEDIR.TAG"], "ruff makes it again"),
    r("__pycache__", &[], &["*.pyc"], "Python makes it again"),
    r(".next", &["package.json"], &[], "next build makes it again"),
    r(".nuxt", &["package.json"], &[], "nuxt build makes it again"),
    r(
        ".svelte-kit",
        &["package.json"],
        &[],
        "svelte-kit makes it again",
    ),
    r(
        ".turbo",
        &["package.json", "turbo.json"],
        &[],
        "turbo makes it again",
    ),
    r(
        ".parcel-cache",
        &["package.json"],
        &[],
        "parcel makes it again",
    ),
    r(
        ".angular",
        &["angular.json"],
        &[],
        "ng build makes it again",
    ),
    r(".expo", &["package.json"], &[], "expo makes it again"),
    r(
        "Pods",
        &["Podfile.lock"],
        &["Manifest.lock"],
        "pod install brings it back",
    ),
    r(
        "Carthage",
        &["Cartfile.resolved"],
        &["Build"],
        "carthage bootstrap brings it back",
    ),
    r(
        ".build",
        &["Package.swift"],
        &[],
        "swift build makes it again",
    ),
    r(
        "DerivedData",
        &["*.xcodeproj", "*.xcworkspace", "Package.swift"],
        &[],
        "Xcode makes it again",
    ),
    r(
        "build",
        &[
            "build.gradle",
            "build.gradle.kts",
            "settings.gradle",
            "settings.gradle.kts",
        ],
        &[
            "classes",
            "libs",
            "generated",
            "intermediates",
            "outputs",
            "tmp",
            "reports",
            "test-results",
            "resources",
            "kotlin",
        ],
        "Gradle makes it again",
    ),
    r(
        ".gradle",
        &[
            "build.gradle",
            "build.gradle.kts",
            "settings.gradle",
            "settings.gradle.kts",
        ],
        &[],
        "Gradle makes it again",
    ),
    r(
        "build",
        &["pubspec.yaml"],
        &[
            "app",
            "ios",
            "macos",
            "web",
            "linux",
            "windows",
            "flutter_assets",
            "native_assets",
        ],
        "flutter build makes it again",
    ),
    r(
        ".dart_tool",
        &["pubspec.yaml"],
        &[],
        "flutter pub get makes it again",
    ),
    r(
        "build",
        &["CMakeLists.txt"],
        &["CMakeCache.txt"],
        "cmake makes it again",
    ),
    r(
        "build",
        &["*.xcodeproj"],
        &["XCBuildData"],
        "Xcode makes it again",
    ),
    r(
        "obj",
        &["*.csproj", "*.fsproj", "*.vbproj"],
        &["project.assets.json"],
        "dotnet build makes it again",
    ),
    r("_build", &["mix.exs"], &[], "mix compile makes it again"),
    r("deps", &["mix.lock"], &[], "mix deps.get brings it back"),
    r(
        "vendor",
        &["composer.lock"],
        &["autoload.php"],
        "composer install brings it back",
    ),
    r(
        ".terraform",
        &["*.tf"],
        &["providers"],
        "terraform init brings it back",
    ),
    r("zig-cache", &["build.zig"], &[], "zig build makes it again"),
    r(
        ".zig-cache",
        &["build.zig"],
        &[],
        "zig build makes it again",
    ),
    r(
        ".stack-work",
        &["stack.yaml"],
        &[],
        "stack build makes it again",
    ),
    r(
        "dist-newstyle",
        &["cabal.project", "*.cabal"],
        &[],
        "cabal build makes it again",
    ),
    r("elm-stuff", &["elm.json"], &[], "elm make makes it again"),
];

pub fn is_artifact_name(n: &str) -> bool {
    RULES.iter().any(|r| r.dir == n)
}

fn has(names: &[String], pats: &[&str]) -> bool {
    pats.iter()
        .any(|p| names.iter().any(|n| crate::brew::glob(p, n)))
}

/// How the folder can be made again, or None without proof.
fn proof(n: &str, p: &Path, beside: &[String]) -> Option<&'static str> {
    let mut inside: Option<Vec<String>> = None;
    RULES
        .iter()
        .filter(|r| r.dir == n && (r.beside.is_empty() || has(beside, r.beside)))
        .find(|r| {
            r.inside.is_empty()
                || has(
                    inside.get_or_insert_with(|| fsutil::list(p).iter().map(|q| name(q)).collect()),
                    r.inside,
                )
        })
        .map(|r| r.how)
}

fn names(list: &[Entry]) -> Vec<String> {
    list.iter()
        .map(|e| e.name.to_string_lossy().into_owned())
        .collect()
}

struct Hit {
    path: PathBuf,
    how: &'static str,
}

fn walk_checked(
    dir: &Path,
    depth: usize,
    ctl: &Ctl,
    unread: &std::sync::Mutex<Vec<PathBuf>>,
) -> Vec<Hit> {
    if ctl.stopped() {
        return Vec::new();
    }
    let list = match fsutil::read_dir(dir) {
        Ok(l) => l,
        Err(e) => {
            if fsutil::is_denied(&e)
                && let Ok(mut u) = unread.lock()
            {
                u.push(dir.to_path_buf());
            }
            return Vec::new();
        }
    };
    ctl.seen
        .fetch_add(list.len() as u64, std::sync::atomic::Ordering::Relaxed);
    let names = names(&list);
    list.par_iter()
        .zip(&names)
        .filter(|(e, _)| e.kind == Kind::Dir)
        .flat_map_iter(|(e, n)| {
            let p = dir.join(&e.name);
            if e.flags & fsutil::SF_DATALESS != 0 {
                if let Ok(mut u) = unread.lock() {
                    u.push(p);
                }
                return vec![];
            }
            if is_artifact_name(n)
                && let Some(how) = proof(n, &p, &names)
            {
                return vec![Hit { path: p, how }];
            }
            if depth == 0
                || n.starts_with('.')
                || n == "node_modules"
                || fsutil::precious_name(n).is_some()
                || crate::safety::is_app(&p)
            {
                return vec![];
            }
            walk_checked(&p, depth - 1, ctl, unread)
        })
        .collect()
}

/// Newest change below a folder of sources, build output and hidden folders left out.
fn newest(dir: &Path, ctl: &Ctl) -> i64 {
    if ctl.stopped() {
        return fsutil::now();
    }
    let list = fsutil::read_dir(dir).unwrap_or_default();
    let names = names(&list);
    list.par_iter()
        .zip(&names)
        .filter(|(_, n)| *n != ".DS_Store")
        .map(|(e, n)| {
            if e.kind != Kind::Dir {
                return e.mtime;
            }
            let p = dir.join(&e.name);
            if n.starts_with('.')
                || e.flags & fsutil::SF_DATALESS != 0
                || fsutil::precious_name(n).is_some()
                || proof(n, &p, &names).is_some()
            {
                return 0;
            }
            e.mtime.max(newest(&p, ctl))
        })
        .max()
        .unwrap_or(0)
}

/// When somebody last worked on the project: changed a source, used Git, or changed anything inside the output.
fn last_used(env: &Env, out: &Path, output_newest: i64, ctl: &Ctl) -> i64 {
    let project = out.parent().unwrap_or(out);
    let git = project
        .ancestors()
        .take_while(|a| **a != env.home)
        .map(|a| a.join(".git"))
        .find(|g| fsutil::exists(g))
        .map_or(0, |g| {
            fsutil::mtime(&g.join("index")).max(fsutil::mtime(&g.join("HEAD")))
        });
    newest(project, ctl).max(git).max(output_newest)
}

fn contains_tfstate(dir: &Path, depth: usize) -> bool {
    if depth == 0 {
        return true;
    }
    let Ok(list) = fsutil::read_dir(dir) else {
        return true;
    };
    list.iter().any(|e| {
        let n = e.name.to_string_lossy().to_lowercase();
        n == "terraform.tfstate"
            || n.ends_with(".tfstate")
            || n.contains(".tfstate.")
            || (e.kind == Kind::Dir && contains_tfstate(&dir.join(&e.name), depth - 1))
    })
}

pub fn scan(env: &Env, root: Option<PathBuf>, ctl: &Ctl) -> Vec<Item> {
    scan_checked(env, root, ctl).0
}

pub fn scan_checked(env: &Env, root: Option<PathBuf>, ctl: &Ctl) -> (Vec<Item>, Vec<PathBuf>) {
    let unread = std::sync::Mutex::new(Vec::new());
    let hits: Vec<Hit> = match root {
        Some(r) if crate::fdops::open_dir(&r).is_ok() => walk_checked(&r, 8, ctl, &unread),
        Some(r) => {
            if let Ok(mut u) = unread.lock() {
                u.push(r);
            }
            vec![]
        }
        None => match fsutil::read_dir(&env.home) {
            Ok(list) => list
                .into_par_iter()
                .filter(|e| e.kind == Kind::Dir)
                .map(|e| e.name.to_string_lossy().into_owned())
                .filter(|n| !n.starts_with('.') && !SKIP.contains(&n.as_str()))
                .flat_map_iter(|n| walk_checked(&env.h(n), 7, ctl, &unread))
                .collect(),
            Err(e) => {
                if fsutil::is_denied(&e)
                    && let Ok(mut u) = unread.lock()
                {
                    u.push(env.home.clone());
                }
                vec![]
            }
        },
    };
    let mut v: Vec<Item> = hits
        .iter()
        .map(|h| {
            Item::new(h.path.clone(), "Build output", h.how, Scope::Purge)
                .label(env.pretty(&h.path))
        })
        .collect();
    item::measure(env, &mut v, ctl);
    v.retain(|i| i.size > 1_000_000 || i.unread);
    let run = Running::scan(env);
    v.par_iter_mut().for_each(|i| {
        let days = days_since(last_used(env, &i.path, i.newest, ctl));
        i.why = match days {
            0 => format!("{}; used today", i.why),
            n => format!(
                "{}; last used {} ago",
                i.why,
                fsutil::count(n as usize, "day")
            ),
        };
        if i.blocked.is_none() && name(&i.path) == ".terraform" && contains_tfstate(&i.path, 6) {
            i.blocked = Some("it contains Terraform state".into());
        }
        if i.blocked.is_none() {
            i.blocked = run
                .builds(&i.path)
                .map(|n| format!("{n} is working in this project"));
        }
        i.selected = days >= 14 && i.blocked.is_none();
    });
    v.sort_by_key(|i| std::cmp::Reverse(i.size));
    let mut u = unread.into_inner().unwrap_or_default();
    u.sort();
    u.dedup();
    (v, u)
}
