//! What is running, background processes included, so nothing in use is touched.
use crate::env::Env;
use crate::fsutil::name;
use crate::identity::{info_plist, tokens};
use crate::safety::chromium_cache;
use crate::sys::proc;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Default, Clone, Debug)]
pub struct Running {
    /// Lower-case bundle id to display name.
    apps: HashMap<String, String>,
    /// Words from app and process names to display name.
    words: HashMap<String, String>,
    pub bundles: HashSet<PathBuf>,
    pub procs: Vec<(i32, PathBuf)>,
    /// Folders the user's programs work in, shells included, with the program's name.
    cwds: Vec<(PathBuf, String)>,
    programs: Vec<Program>,
}

/// An app with everything that runs inside it, or a program outside of any app.
#[derive(Clone, Debug)]
struct Program {
    place: PathBuf,
    name: String,
    /// Lower-case bundle ids, those of helpers included.
    ids: Vec<String>,
}

impl Program {
    /// How closely a folder's name points to this program. Less is closer.
    fn fits(&self, dir: &str) -> Option<u8> {
        let n = crate::find::stem(dir);
        let below = |a: &str, b: &str| a.strip_prefix(b).is_some_and(|r| r.starts_with('.'));
        if self.ids.contains(&n) {
            return Some(0);
        }
        if self.ids.iter().any(|i| below(&n, i) || below(i, &n)) {
            return Some(1);
        }
        if n.matches('.').count() >= 2 {
            return None;
        }
        if self.name == dir {
            return Some(2);
        }
        let own: Vec<String> = self.ids.iter().flat_map(|i| tokens(i)).collect();
        (self.called(dir) || words(&n).any(|w| own.contains(&w))).then_some(3)
    }

    /// Does the folder share a word with the name people know?
    fn called(&self, dir: &str) -> bool {
        let own = tokens(&self.name);
        self.name == dir || words(dir).any(|w| own.contains(&w))
    }
}

/// The words of a name that say something about its owner.
fn words(s: &str) -> impl Iterator<Item = String> {
    tokens(s)
        .into_iter()
        .filter(|w| w.len() >= 3 && !COMMON.contains(&w.as_str()))
}

/// Too common to identify an owner.
const COMMON: &[&str] = &[
    "com",
    "org",
    "net",
    "io",
    "app",
    "helper",
    "agent",
    "client",
    "desktop",
    "mac",
    "macos",
    "apple",
    "the",
    "service",
    "daemon",
    "extension",
    "inc",
    "llc",
    "renderer",
    "gpu",
    "plugin",
    "login",
    "launcher",
    "updater",
    "framework",
];

impl Running {
    pub fn scan(env: &Env) -> Self {
        let mut r = Self {
            cwds: proc::pids()
                .into_iter()
                .filter(|p| *p != std::process::id() as i32)
                .filter_map(|p| Some((proc::cwd(p)?, name(&proc::path(p)?))))
                .filter(|(d, _)| d != Path::new("/"))
                .collect(),
            ..Self::default()
        };
        if !env.live {
            // A sandbox has no processes of its own unless they really run from inside it.
            for pid in proc::pids() {
                if let Some(p) = proc::path(pid)
                    && p.starts_with(&env.root)
                {
                    r.see(pid, p);
                }
            }
            return r;
        }
        for pid in proc::pids() {
            let Some(exe) = proc::path(pid) else { continue };
            if [
                "/System",
                "/usr/libexec",
                "/usr/sbin",
                "/usr/bin",
                "/sbin",
                "/bin",
            ]
            .iter()
            .any(|d| exe.starts_with(d))
            {
                continue;
            }
            r.see(pid, exe);
        }
        r
    }

    fn see(&mut self, pid: i32, exe: PathBuf) {
        // Outermost first; everything is reported under the outermost app's name.
        let mut chain: Vec<&Path> = exe
            .ancestors()
            .filter(|a| crate::safety::is_app(a))
            .collect();
        chain.reverse();
        let outer = chain
            .first()
            .and_then(|a| a.file_stem())
            .map(|s| s.to_string_lossy().into_owned());
        let place = chain.first().map_or(exe.as_path(), |a| *a);
        let at = self.programs.iter().position(|p| p.place == place);
        let at = at.unwrap_or_else(|| {
            self.programs.push(Program {
                place: place.to_path_buf(),
                name: outer.clone().unwrap_or_else(|| name(&exe)),
                ids: vec![],
            });
            self.programs.len() - 1
        });
        for a in &chain {
            if self.bundles.insert(a.to_path_buf())
                && let Some(d) = info_plist(a)
                && let Some(id) = d.get("CFBundleIdentifier").and_then(|v| v.as_string())
            {
                self.programs[at].ids.push(id.to_lowercase());
                self.add(id, outer.as_deref().unwrap_or(id));
            }
        }
        if chain.is_empty() {
            let n = name(&exe).to_lowercase();
            self.words.entry(n.clone()).or_insert(n);
        }
        self.procs.push((pid, exe));
    }

    fn add(&mut self, id: &str, name: &str) {
        self.apps
            .entry(id.to_lowercase())
            .or_insert_with(|| name.into());
        for w in words(id).chain(words(name)) {
            self.words.entry(w).or_insert_with(|| name.into());
        }
    }

    #[cfg(test)]
    pub fn fake(a: &[(&str, &str)]) -> Self {
        let mut r = Self::default();
        a.iter().for_each(|(i, n)| r.add(i, n));
        r
    }

    /// The running app that seems to own a folder of this name. Errs on the side of "in use".
    pub fn owner(&self, dir: &str) -> Option<&str> {
        // App groups are named after the app, with "group." or the developer's team id before it.
        let n = crate::find::stem(dir);
        for (id, name) in &self.apps {
            if n == *id
                || n.strip_prefix(id.as_str())
                    .is_some_and(|r| r.starts_with('.'))
                || id.strip_prefix(&n).is_some_and(|r| r.starts_with('.'))
            {
                return Some(name);
            }
        }
        if n.matches('.').count() >= 2 {
            return None; // looks like a bundle id and was compared exactly above
        }
        tokens(&n)
            .iter()
            .find_map(|t| self.words.get(t))
            .map(String::as_str)
    }

    /// Looks at the first two path components below `Library/<kind>/`.
    pub fn owner_of(&self, env: &Env, p: &Path) -> Option<String> {
        folders(env, p)
            .iter()
            .find_map(|c| self.owner(c))
            .map(str::to_owned)
    }

    /// The one app whose quitting would let go of this. None when several programs could own it,
    /// or when the owner is not an app from an Applications folder, which people open and quit.
    pub fn app_to_quit(&self, env: &Env, p: &Path) -> Option<&Path> {
        let (dir, fits) = folders(env, p).into_iter().find_map(|c| {
            let v: Vec<(u8, &Program)> = self
                .programs
                .iter()
                .filter_map(|a| Some((a.fits(&c)?, a)))
                .collect();
            (!v.is_empty()).then_some((c, v))
        })?;
        let closest = fits.iter().map(|f| f.0).min()?;
        let mut v = fits.into_iter().filter(|f| f.0 == closest).map(|f| f.1);
        let (Some(app), None) = (v.next(), v.next()) else {
            return None;
        };
        let opened = crate::safety::is_app(&app.place)
            && [env.s("Applications"), env.h("Applications")]
                .iter()
                .any(|d| app.place.starts_with(d));
        // A word that is only in the bundle id is often the maker's, who may have other apps.
        let sure = closest < 3 || app.called(&dir);
        let other = |e: &Path| e.starts_with(p) && !e.starts_with(&app.place);
        (opened && sure && !self.procs.iter().any(|(_, e)| other(e))).then_some(&app.place)
    }

    /// The program that uses a project whose build output this is, so taking it would get in the way.
    pub fn builds(&self, out: &Path) -> Option<String> {
        let project = out.parent()?;
        self.holds(out).or_else(|| {
            self.cwds
                .iter()
                .find(|(d, _)| d.starts_with(project))
                .map(|(_, n)| n.clone())
        })
    }

    /// Is something running from inside this path?
    pub fn holds(&self, p: &Path) -> Option<String> {
        self.holds_besides(p, &[])
    }

    /// The same, leaving out system services about to be stopped. `stopping` are their programs;
    /// what a service started from the same bundle ends with it.
    pub fn holds_besides(&self, p: &Path, stopping: &[PathBuf]) -> Option<String> {
        let ends = stopping.iter().any(|s| s.starts_with(p));
        self.procs
            .iter()
            .find(|(pid, e)| e.starts_with(p) && !(ends && !proc::mine(*pid)))
            .map(|(_, e)| {
                e.ancestors()
                    .filter(|a| crate::safety::is_app(a))
                    .last()
                    .and_then(Path::file_stem)
                    .map_or_else(|| name(e), |s| s.to_string_lossy().into_owned())
            })
    }

    pub fn pids_in(&self, bundle: &Path) -> Vec<i32> {
        self.procs
            .iter()
            .filter(|(_, e)| e.starts_with(bundle))
            .map(|(p, _)| *p)
            .collect()
    }
}

/// The names in a path that can say whose it is.
fn folders(env: &Env, p: &Path) -> Vec<String> {
    let rel = p
        .strip_prefix(&env.home)
        .or_else(|_| p.strip_prefix(&env.root))
        .unwrap_or(p);
    // A download is named after an app without being in use by it.
    if rel.starts_with("Downloads") {
        return vec![];
    }
    let parts: Vec<_> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let start = parts
        .iter()
        .position(|c| c == "Library")
        .map_or(0, |i| i + 2);
    parts
        .into_iter()
        .skip(start)
        .take(2)
        // "Code Cache" does not belong to an app called Code.
        .filter(|c| !chromium_cache(c))
        .collect()
}

/// Asks everything running from these places to quit the normal way, or ends it when `force` is set by the user's explicit choice.
/// Returns the processes still alive after the wait. Those of other users, such as system
/// services, are not Owl's to end and are not counted.
pub fn quit(env: &Env, places: &[PathBuf], force: bool, wait: Duration) -> Vec<i32> {
    let list = || {
        let inside =
            |p: &i32| proc::path(*p).is_some_and(|e| places.iter().any(|d| e.starts_with(d)));
        proc::pids().into_iter().filter(inside).collect()
    };
    end(env, &list, force, wait)
}

/// The same for processes the user picked. One that macOS starts again right away, such as the
/// Dock, counts as ended. Both path and start time are rechecked to guard against PID reuse.
pub fn quit_these(
    env: &Env,
    picked: &[(i32, Option<PathBuf>)],
    force: bool,
    wait: Duration,
) -> Vec<i32> {
    let upgraded: Vec<_> = picked.iter().map(|(pid, p)| (*pid, p.clone(), 0)).collect();
    quit_these_checked(env, &upgraded, force, wait)
}

pub fn quit_these_checked(
    env: &Env,
    picked: &[(i32, Option<PathBuf>, u64)],
    force: bool,
    wait: Duration,
) -> Vec<i32> {
    // The number may have been given to another program since the list was made.
    let same = |(pid, path, start): &&(i32, Option<PathBuf>, u64)| {
        proc::path(*pid) == *path
            && (*start == 0 || proc::info(*pid).is_some_and(|i| i.start == *start))
    };
    let list = || picked.iter().filter(same).map(|p| p.0).collect();
    end(env, &list, force, wait)
}

fn end(env: &Env, list: &dyn Fn() -> Vec<i32>, force: bool, wait: Duration) -> Vec<i32> {
    // Never send a signal to a real PID, including one observed under the fake root.
    if !env.live {
        return list();
    }
    let mut asked = HashSet::new();
    let t = Instant::now();
    loop {
        let mut left = list();
        left.retain(|p| proc::mine(*p) && proc::alive(*p));
        if left.is_empty() || t.elapsed() > wait {
            return left;
        }
        for pid in &left {
            // A helper ends with the process that started it; it is asked only once that one is gone.
            let child = proc::info(*pid).is_none_or(|i| left.contains(&i.ppid));
            if asked.contains(pid) || (child && !force) {
                continue;
            }
            asked.insert(*pid);
            // Helpers without a user interface have no "Quit"; they get the usual polite signal.
            if !ask_app(*pid, force) {
                let _ = proc::signal(*pid, if force { libc::SIGKILL } else { libc::SIGTERM });
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Asks other copies of the program that is running this code to quit.
pub fn quit_others(env: &Env, bundle: &Path, wait: Duration) -> Vec<i32> {
    let others = || {
        let mut v = Running::scan(env).pids_in(bundle);
        v.retain(|p| *p != std::process::id() as i32);
        v
    };
    if !env.live {
        return others();
    }
    for p in others() {
        if !ask_app(p, false) {
            let _ = proc::signal(p, libc::SIGTERM);
        }
    }
    let t = Instant::now();
    loop {
        let left = others();
        if left.is_empty() || t.elapsed() > wait {
            return left;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn ask_app(pid: i32, force: bool) -> bool {
    use objc2_app_kit::NSRunningApplication;
    objc2::rc::autoreleasepool(|_| {
        NSRunningApplication::runningApplicationWithProcessIdentifier(pid).is_some_and(|a| {
            if force {
                a.forceTerminate()
            } else {
                a.terminate()
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finds_owner_conservatively() {
        let r = Running::fake(&[
            ("com.google.Chrome", "Google Chrome"),
            ("com.hnc.Discord", "Discord"),
        ]);
        for n in [
            "Google",
            "com.google.Chrome",
            "com.hnc.Discord.ShipIt",
            "discord",
        ] {
            assert!(r.owner(n).is_some(), "{n}");
        }
        assert!(r.owner("com.spotify.client").is_none());
        for n in [
            "group.com.hnc.Discord.shared",
            "6N38VWS5BX.com.hnc.Discord",
            "6N38VWS5BX.group.com.hnc.Discord",
        ] {
            assert!(r.owner(n).is_some(), "{n}");
        }
        assert!(r.owner("Homebrew").is_none());
        let f = crate::tests::fx::Fx::new();
        let e = f.env.clone();
        let code = Running::fake(&[("com.microsoft.VSCode", "Visual Studio Code")]);
        let lib = e.h("Library/Application Support");
        assert!(
            code.owner_of(&e, &lib.join("Riot Client/Code Cache"))
                .is_none()
        );
        assert!(code.owner_of(&e, &lib.join("Code/Code Cache")).is_some());
        assert!(
            r.owner_of(&e, &e.h("Downloads/Google Chrome.dmg"))
                .is_none()
        );
    }

    #[test]
    fn only_the_app_that_surely_owns_a_file_is_offered_to_quit() {
        let f = crate::tests::fx::Fx::new();
        let e = f.env.clone();
        let lib = |p: &str| e.h("Library").join(p);
        let app = f.app("Quill", "com.acme.quilldesktop");
        // The app keeps a program of its own with nearly the same name among its data.
        let tool = lib("Application Support/Quill/tools/quill.app");
        std::fs::create_dir_all(tool.parent().unwrap()).unwrap();
        std::fs::rename(f.app("quill tool", "com.acme.quill-tool"), &tool).unwrap();
        let (app_exe, tool_exe) = (
            app.join("Contents/MacOS/Quill"),
            tool.join("Contents/MacOS/quill"),
        );
        let cache = lib("Application Support/Quill/Cache.noindex");
        // Whichever is seen first.
        for order in [[&app_exe, &tool_exe], [&tool_exe, &app_exe]] {
            let mut r = Running::default();
            for (i, x) in order.into_iter().enumerate() {
                r.see(i as i32 + 1, x.clone());
            }
            for p in [&cache, &lib("Caches/com.acme.quilldesktop.ShipIt")] {
                assert_eq!(r.app_to_quit(&e, p), Some(app.as_path()), "{p:?}");
            }
            // Could be either's, is the other one's, or holds a running program: stays, no offer.
            for p in ["Caches/quill-cli", "Caches/com.acme.quill-tool"] {
                assert!(r.owner_of(&e, &lib(p)).is_some(), "{p}");
                assert_eq!(r.app_to_quit(&e, &lib(p)), None, "{p}");
            }
            assert_eq!(
                r.app_to_quit(&e, &lib("Application Support/Quill/tools")),
                None
            );
        }
        // Alone, the program among the data is still not offered.
        let mut r = Running::default();
        r.see(1, tool_exe);
        assert!(r.owner_of(&e, &cache).is_some());
        assert_eq!(r.app_to_quit(&e, &cache), None);

        // Two apps of one maker share a folder with the maker's name.
        let maps = f.app("Orbit Maps", "com.orbit.maps");
        let notes = f.app("Notes Plus", "com.orbit.notes");
        let shared = lib("Caches/Orbit");
        let mut r = Running::default();
        r.see(1, maps.join("Contents/MacOS/Orbit Maps"));
        assert_eq!(r.app_to_quit(&e, &shared), Some(maps.as_path()));
        r.see(2, notes.join("Contents/MacOS/Notes Plus"));
        assert_eq!(r.app_to_quit(&e, &shared), None);
        let mut r = Running::default();
        r.see(1, notes.join("Contents/MacOS/Notes Plus"));
        assert!(r.owner_of(&e, &shared).is_some());
        assert_eq!(r.app_to_quit(&e, &shared), None);
    }
}
