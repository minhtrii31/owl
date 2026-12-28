//! Classifies every process into its app, project folder, build kind, and build identity.
//! Only general classes (macOS itself, compilers/build tools, and Owl) are distinguished;
//! no app gets special rules by name or bundle id.
use super::model::{BuildKey, BuildKind};
use crate::fsutil;
use crate::identity;
use crate::reports;
use crate::sys::usage as sys_usage;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// General class of compilers, linkers, and build orchestrators.
const COMPILERS: &[&str] = &[
    "rustc",
    "cargo",
    "cc",
    "clang",
    "clang++",
    "gcc",
    "g++",
    "ld",
    "ld64",
    "lld",
    "ld.lld",
    "ld64.lld",
    "rust-lld",
    "swiftc",
    "swift-frontend",
    "swift-driver",
    "swift-build",
    "swift-package",
    "xcodebuild",
    "ninja",
    "make",
    "cmake",
    "ar",
    "libtool",
    "codesign",
    "dsymutil",
    "strip",
    "actool",
    "ibtool",
    "momc",
    "metal",
    "metallib",
    "esbuild",
    "tsc",
    "swc",
    "javac",
    "kotlinc",
];

const PROJECT_MARKERS: &[&str] = &[
    "Cargo.toml",
    "Package.swift",
    "go.mod",
    "pyproject.toml",
    "setup.py",
    "package.json",
    "Makefile",
    "CMakeLists.txt",
    "build.gradle",
    "build.gradle.kts",
    "pom.xml",
    "Gemfile",
    "mix.exs",
    "composer.json",
    ".git",
    ".owl-root",
];

const BUILD_DIR_NAMES: &[&str] = &[
    ".local",
    "target",
    ".build",
    "build",
    "dist",
    "out",
    "DerivedData",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Classification {
    pub app_key: String,
    pub name: String,
    pub app_path: Option<PathBuf>,
    pub exe_path: Option<PathBuf>,
    pub project_root: Option<PathBuf>,
    pub kind: BuildKind,
    pub apple: bool,
    pub is_owl: bool,
    pub build: BuildKey,
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct FileStamp {
    path: PathBuf,
    size: u64,
    mtime_secs: i64,
    mtime_nanos: u32,
}

#[derive(Default)]
pub struct Classifier {
    exe_ids: HashMap<FileStamp, String>,
    /// Version and program of an app, as long as its `Info.plist` stays the same.
    bundles: HashMap<PathBuf, (Option<FileStamp>, String, Option<PathBuf>)>,
    projects: HashMap<PathBuf, Option<PathBuf>>,
    own_app: Option<PathBuf>,
    own_pid: i32,
}

impl Classifier {
    pub fn new(own_pid: i32, own_app: Option<PathBuf>) -> Self {
        Self {
            own_pid,
            own_app,
            ..Default::default()
        }
    }

    pub fn classify(
        &mut self,
        pid: i32,
        exe_path: Option<&Path>,
        comm: &str,
        responsible_exe: Option<&Path>,
        cwd: Option<&Path>,
    ) -> Classification {
        if pid == 0 {
            return Classification {
                app_key: "sys:kernel_task".into(),
                name: "kernel_task".into(),
                app_path: None,
                exe_path: None,
                project_root: None,
                kind: BuildKind::System,
                apple: true,
                is_owl: false,
                build: BuildKey::default(),
            };
        }

        let base_name = exe_path
            .map(fsutil::name)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| {
                if comm.is_empty() {
                    format!("process {pid}")
                } else {
                    comm.to_owned()
                }
            });

        let apple = exe_path.is_some_and(reports::is_apple);
        let is_compiler = is_compiler_name(&base_name, exe_path);

        // Compiling is tracked apart from the target app, and grouped under its project when known.
        if is_compiler {
            let proj = cwd
                .and_then(|d| self.project_root_from_cwd(d))
                .or_else(|| exe_path.and_then(|p| self.project_root_for(p)));
            let (app_key, name) = match &proj {
                Some(r) => {
                    let pname = fsutil::name(r);
                    (
                        format!("project:{}#compiling", r.display()),
                        format!("{pname} (compiling)"),
                    )
                }
                None => (
                    format!("compile:{base_name}"),
                    format!("{base_name} (compiling)"),
                ),
            };
            return Classification {
                app_key,
                name,
                app_path: None,
                exe_path: exe_path.map(Path::to_path_buf),
                project_root: proj,
                kind: BuildKind::Compiling,
                apple,
                is_owl: false,
                build: BuildKey::default(),
            };
        }

        // Check outermost `.app`, falling back to macOS responsible app for XPC/appex helpers.
        // The guard is listed on its own, so that everybody can see what it uses.
        let guard = exe_path.is_some_and(|p| p.ends_with("Contents/Helpers/owl-guard"));
        let bundle = exe_path.filter(|_| !guard).and_then(outer_app).or_else(|| {
            let is_helper = exe_path.is_some_and(|p| {
                let s = p.to_string_lossy();
                s.contains(".xpc/") || s.contains(".appex/")
            });
            if is_helper {
                responsible_exe.and_then(outer_app)
            } else {
                None
            }
        });

        let is_owl = pid == self.own_pid
            || bundle
                .as_ref()
                .zip(self.own_app.as_ref())
                .is_some_and(|(a, b)| a == b)
            || (!apple
                && base_name.eq_ignore_ascii_case("owl")
                && bundle
                    .as_ref()
                    .and_then(|b| identity::info_plist(b))
                    .and_then(|d| {
                        d.get("CFBundleIdentifier")
                            .and_then(|v| v.as_string())
                            .map(|id| id == crate::selfremove::BUNDLE_ID)
                    })
                    .unwrap_or(false));

        if let Some(app_path) = bundle {
            let proj = self.project_root_for(&app_path);
            let profile = detect_build_profile(&app_path);
            let kind = match (&proj, profile) {
                (Some(_), Some(p)) => p,
                (Some(_), None) => BuildKind::AppBundle,
                (None, _) if is_apple_system_bundle(&app_path) => BuildKind::System,
                (None, _) => BuildKind::Installed,
            };
            let base = app_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| base_name.clone());
            let (app_key, name) = match &proj {
                Some(r) => match kind {
                    BuildKind::Debug => (
                        format!("project:{}#debug:{}", r.display(), app_path.display()),
                        format!("{base} (debug)"),
                    ),
                    BuildKind::Release => (
                        format!("project:{}#release:{}", r.display(), app_path.display()),
                        format!("{base} (release)"),
                    ),
                    _ => (
                        format!("project:{}#app:{}", r.display(), app_path.display()),
                        base,
                    ),
                },
                None => (format!("app:{}", app_path.display()), base),
            };
            // The program of the app itself, so that its helpers count as the same build.
            let (version, main) = self.bundle(&app_path);
            let exe_id = main.and_then(|p| self.exe_id(&p)).unwrap_or_default();
            return Classification {
                app_key,
                name,
                app_path: Some(app_path),
                exe_path: exe_path.map(Path::to_path_buf),
                project_root: proj,
                kind,
                apple: kind == BuildKind::System,
                is_owl,
                build: BuildKey { version, exe_id },
            };
        }

        // System extension display name when available.
        let disp_name = exe_path
            .and_then(system_extension_name)
            .unwrap_or_else(|| base_name.clone());

        // Standalone program: check if it runs from inside a project folder.
        let proj = exe_path.and_then(|p| self.project_root_for(p));
        let exe_id = exe_path.and_then(|p| self.exe_id(p)).unwrap_or_default();
        if let Some(root) = proj {
            let kind = exe_path
                .and_then(detect_build_profile)
                .unwrap_or(BuildKind::Standalone);
            let tag = match kind {
                BuildKind::Debug => "debug",
                BuildKind::Release => "release",
                _ => "bin",
            };
            let name = match kind {
                BuildKind::Debug => format!("{disp_name} (debug)"),
                BuildKind::Release => format!("{disp_name} (release)"),
                _ => disp_name.clone(),
            };
            return Classification {
                app_key: format!("project:{}#{tag}:{disp_name}", root.display()),
                name,
                app_path: None,
                exe_path: exe_path.map(Path::to_path_buf),
                project_root: Some(root),
                kind,
                apple: false,
                is_owl,
                build: BuildKey {
                    version: String::new(),
                    exe_id,
                },
            };
        }

        let kind = if apple {
            BuildKind::System
        } else {
            BuildKind::Standalone
        };
        let key_path = exe_path
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| disp_name.clone());
        Classification {
            app_key: format!("bin:{key_path}"),
            name: disp_name,
            app_path: None,
            exe_path: exe_path.map(Path::to_path_buf),
            project_root: None,
            kind,
            apple,
            is_owl,
            build: BuildKey {
                version: String::new(),
                exe_id,
            },
        }
    }

    pub fn project_root_for(&mut self, path: &Path) -> Option<PathBuf> {
        let dir = if path.is_dir() {
            path.to_path_buf()
        } else {
            path.parent()?.to_path_buf()
        };
        if let Some(cached) = self.projects.get(&dir) {
            return cached.clone();
        }
        let found = find_project_root(&dir, false);
        self.projects.insert(dir, found.clone());
        found
    }

    pub fn project_root_from_cwd(&mut self, cwd: &Path) -> Option<PathBuf> {
        find_project_root(cwd, true)
    }

    fn exe_id(&mut self, path: &Path) -> Option<String> {
        let stamp = FileStamp::of(path)?;
        if let Some(id) = self.exe_ids.get(&stamp) {
            return Some(id.clone());
        }
        let id = sys_usage::exe_build_id(path)?;
        if self.exe_ids.len() > 2048 {
            self.exe_ids.clear();
        }
        self.exe_ids.insert(stamp, id.clone());
        Some(id)
    }

    fn bundle(&mut self, app: &Path) -> (String, Option<PathBuf>) {
        let stamp = FileStamp::of(&app.join("Contents/Info.plist"));
        if let Some((s, version, exe)) = self.bundles.get(app)
            && *s == stamp
        {
            return (version.clone(), exe.clone());
        }
        let info = identity::info_plist(app);
        let value = |key: &str| {
            info.as_ref()
                .and_then(|d| d.get(key)?.as_string())
                .unwrap_or_default()
        };
        let (short, build) = (
            value("CFBundleShortVersionString"),
            value("CFBundleVersion"),
        );
        let version = match (short.is_empty(), build.is_empty()) {
            (false, false) if short != build => format!("{short} ({build})"),
            (false, _) => short.to_owned(),
            _ => build.to_owned(),
        };
        let exe = Some(value("CFBundleExecutable"))
            .filter(|e| !e.is_empty())
            .map(|e| app.join("Contents/MacOS").join(e));
        self.bundles
            .insert(app.into(), (stamp, version.clone(), exe.clone()));
        (version, exe)
    }
}

impl FileStamp {
    fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        let at = meta
            .modified()
            .ok()?
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()?;
        Some(Self {
            path: path.into(),
            size: meta.len(),
            mtime_secs: at.as_secs() as i64,
            mtime_nanos: at.subsec_nanos(),
        })
    }
}

pub fn outer_app(p: &Path) -> Option<PathBuf> {
    p.ancestors()
        .filter(|a| crate::safety::is_app(a))
        .last()
        .map(Path::to_path_buf)
}

fn system_extension_name(p: &Path) -> Option<String> {
    let ext = p
        .ancestors()
        .find(|a| a.extension().is_some_and(|e| e == "systemextension"))?;
    let d = identity::info_plist(ext)?;
    d.get("CFBundleDisplayName")
        .and_then(|v| v.as_string())
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
}

fn is_apple_system_bundle(p: &Path) -> bool {
    reports::is_apple(p)
        && !p.starts_with("/System/Applications")
        && !p.starts_with("/System/Cryptexes/App/System/Applications")
}

pub fn is_compiler_name(base: &str, path: Option<&Path>) -> bool {
    let lower = base.to_ascii_lowercase();
    if COMPILERS.contains(&lower.as_str()) {
        return true;
    }
    // Go toolchain compiler/linker binaries live under .../pkg/tool/...
    if matches!(lower.as_str(), "compile" | "link" | "asm" | "cgo")
        && path.is_some_and(|p| p.to_string_lossy().contains("/pkg/tool/"))
    {
        return true;
    }
    false
}

/// Detects whether a path inside a project represents a debug or release build.
pub fn detect_build_profile(path: &Path) -> Option<BuildKind> {
    let parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    if parts
        .iter()
        .any(|p| p == "debug" || p == "debug-app.noindex")
    {
        return Some(BuildKind::Debug);
    }
    if parts
        .iter()
        .any(|p| p == "release" || p == "dist" || p == "release-app.noindex")
    {
        return Some(BuildKind::Release);
    }
    None
}

fn is_stop_dir(p: &Path) -> bool {
    matches!(
        p.to_str(),
        Some(
            "/" | "/Users"
                | "/Applications"
                | "/System"
                | "/Library"
                | "/usr"
                | "/opt"
                | "/private"
                | "/var"
                | "/tmp"
                | "/bin"
                | "/sbin"
        )
    ) || (p.parent() == Some(Path::new("/Users")))
}

fn has_direct_marker(dir: &Path) -> bool {
    for m in PROJECT_MARKERS {
        if dir.join(m).exists() {
            return true;
        }
    }
    std::fs::read_dir(dir).ok().is_some_and(|it| {
        it.flatten().any(|e| {
            let n = e.file_name();
            let s = n.to_string_lossy();
            s.ends_with(".xcodeproj") || s.ends_with(".xcworkspace")
        })
    })
}

fn has_child_project_marker(dir: &Path) -> bool {
    for sub in ["app", "src", "packages", "frontend", "backend"] {
        let d = dir.join(sub);
        if d.is_dir() && has_direct_marker(&d) {
            return true;
        }
    }
    false
}

/// Finds the enclosing project root for any executable or working directory.
pub fn find_project_root(start: &Path, is_cwd: bool) -> Option<PathBuf> {
    if reports::is_apple(start)
        || start.starts_with("/Applications")
        || start.starts_with("/opt/homebrew")
    {
        return None;
    }
    let mut prev_name: Option<String> = None;
    for (depth, dir) in start.ancestors().enumerate() {
        if depth > 12 || is_stop_dir(dir) {
            break;
        }
        let name = fsutil::name(dir);
        // Never climb out of an Applications folder or a test tmp sandbox into an unrelated repo.
        if name == "Applications"
            || (name == "tmp"
                && dir
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|p| p == "target"))
        {
            return None;
        }
        if has_direct_marker(dir) {
            if dir.components().any(|c| c.as_os_str() == "node_modules") {
                prev_name = Some(name);
                continue;
            }
            return Some(dir.to_path_buf());
        }
        let container_ok = prev_name
            .as_deref()
            .is_some_and(|p| BUILD_DIR_NAMES.contains(&p))
            || (is_cwd
                && depth == 0
                && !matches!(
                    name.as_str(),
                    "Desktop"
                        | "Documents"
                        | "Downloads"
                        | "work"
                        | "code"
                        | "Projects"
                        | "Developer"
                ));
        if container_ok && has_child_project_marker(dir) {
            return Some(dir.to_path_buf());
        }
        prev_name = Some(name);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fx::Fx;

    #[test]
    fn groups_project_debug_release_app_and_compiling_separately() {
        let f = Fx::new();
        let proj = f.env.h("work/demo");
        f.file(proj.join("app/Cargo.toml"), "[package]\nname='demo'\n");
        let dbg_bin = f.file(proj.join(".local/build/debug/Demo"), "bin");
        let rel_bin = f.file(proj.join(".local/build/release/Demo"), "bin");
        let bundle_exe = f.file(proj.join(".local/Demo.app/Contents/MacOS/Demo"), "bin");
        f.file(
            proj.join(".local/Demo.app/Contents/Info.plist"),
            &crate::tests::fx::info("Demo", "com.example.demo"),
        );

        let mut c = Classifier::new(999_999, None);
        let d = c.classify(100, Some(&dbg_bin), "Demo", None, None);
        let r = c.classify(101, Some(&rel_bin), "Demo", None, None);
        let a = c.classify(102, Some(&bundle_exe), "Demo", None, None);
        let comp = c.classify(
            103,
            Some(Path::new("/usr/bin/clang")),
            "clang",
            None,
            Some(&proj),
        );

        assert_eq!(d.project_root.as_deref(), Some(proj.as_path()));
        assert_eq!(d.kind, BuildKind::Debug);
        assert_eq!(r.kind, BuildKind::Release);
        assert_eq!(a.kind, BuildKind::AppBundle);
        assert_eq!(comp.kind, BuildKind::Compiling);
        assert_eq!(comp.project_root.as_deref(), Some(proj.as_path()));
        let keys = [&d.app_key, &r.app_key, &a.app_key, &comp.app_key];
        assert_eq!(
            keys.iter().collect::<std::collections::HashSet<_>>().len(),
            4
        );
    }

    #[test]
    fn installed_app_and_same_version_different_exe_stay_distinct() {
        let f = Fx::new();
        let app = f.app("Sample", "com.example.sample");
        let exe = app.join("Contents/MacOS/Sample");
        std::fs::write(&exe, "build-one-content").unwrap();
        let helper = app.join("Contents/Frameworks/Sample Helper.app/Contents/MacOS/Sample Helper");
        f.file(&helper, "helper");
        let mut c = Classifier::new(999_999, None);
        let h = c.classify(201, Some(&helper), "Sample Helper", None, None);
        let c1 = c.classify(200, Some(&exe), "Sample", None, None);
        assert_eq!(c1.kind, BuildKind::Installed);
        assert!(c1.project_root.is_none());
        assert_eq!((&h.app_key, &h.build), (&c1.app_key, &c1.build));

        let guard = f.file(app.join("Contents/Helpers/owl-guard"), "guard");
        let g = c.classify(202, Some(&guard), "owl-guard", None, None);
        assert_eq!((g.name.as_str(), g.app_path), ("owl-guard", None));

        std::thread::sleep(std::time::Duration::from_millis(10));
        std::fs::write(&exe, "build-two-content-different").unwrap();
        let c2 = c.classify(200, Some(&exe), "Sample", None, None);
        assert_eq!(c1.build.version, c2.build.version);
        assert_ne!(c1.build.exe_id, c2.build.exe_id);
        assert_ne!(c1.build.id(), c2.build.id());
    }
}
