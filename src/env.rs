//! Where things are. Every engine function takes an `Env`, so the whole system
//! can be pointed at a synthetic tree: `Env::sandbox(dir)` behaves like a Mac
//! whose startup disk is `dir`, and never talks to launchd or other services.
use std::ffi::{CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Env {
    pub home: PathBuf,
    /// "/" on a real Mac.
    pub root: PathBuf,
    /// False in a sandbox: no launchctl, no Launch Services, no preferences daemon.
    pub live: bool,
    pub uid: u32,
    pub data: PathBuf,
    /// The Owl app or project folder this binary runs from. Never removable by the ordinary paths.
    pub own: Vec<PathBuf>,
    pub exclusions: Arc<Vec<PathBuf>>,
}

/// Home folder from the user database. `$HOME` can be changed by anything.
pub fn home_of(uid: u32) -> Option<PathBuf> {
    // SAFETY: getpwuid returns a pointer to static storage or null; copied at once.
    unsafe {
        let p = libc::getpwuid(uid);
        if p.is_null() || (*p).pw_dir.is_null() {
            return None;
        }
        let d = PathBuf::from(OsStr::from_bytes(CStr::from_ptr((*p).pw_dir).to_bytes()));
        Some(d.canonicalize().unwrap_or(d))
    }
}

/// The folder marked by `.owl-root` that this binary lives below, if any.
pub fn project_root() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    topmost(&exe, |a| a.join(".owl-root").exists())
}

fn topmost(path: &Path, marked: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    path.ancestors()
        .filter(|a| marked(a))
        .last()
        .map(Path::to_path_buf)
}

/// The `.app` this binary runs from.
pub fn own_app() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    exe.ancestors()
        .find(|a| a.extension().is_some_and(|e| e == "app"))
        .map(Path::to_path_buf)
}

impl Env {
    pub fn current() -> Self {
        match std::env::var_os("OWL_SANDBOX") {
            Some(d) => Self::sandbox(Path::new(&d)),
            None => Self::real(),
        }
    }

    pub fn real() -> Self {
        // SAFETY: getuid never fails.
        let uid = unsafe { libc::getuid() };
        let home = home_of(uid).unwrap_or_else(|| PathBuf::from("/var/empty"));
        let data = match project_root() {
            Some(r) => r.join("data"),
            None => home.join("Library/Application Support/Owl"),
        };
        let own = [
            project_root(),
            own_app(),
            Some(data.clone()),
            Some(Path::new("/").join(crate::helper::VAULT)),
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut e = Self {
            home,
            root: "/".into(),
            live: true,
            uid,
            data,
            own,
            exclusions: Arc::default(),
        };
        e.reload_exclusions();
        e
    }

    /// Opening a sandbox must not initialize user directories or resolve links.
    pub fn sandbox_root(dir: &Path) -> Option<PathBuf> {
        if !dir.is_absolute()
            || dir
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return None;
        }
        let root = crate::fdops::open_dir(dir)
            .ok()
            .and_then(|fd| crate::fdops::path_of(&fd))
            .filter(|p| p.parent().is_some())?;
        for name in [
            "Users",
            "Users/tester",
            "Users/tester/Library",
            "OwlData",
            "OwlData/history",
            "OwlData/trace",
        ] {
            match crate::fdops::open_dir(&root.join(name)) {
                Ok(_) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(_) => return None,
            }
        }
        Some(root)
    }

    /// A fake Mac below `dir`, with the user "tester".
    pub fn sandbox(dir: &Path) -> Self {
        let root = Self::sandbox_root(dir)
            .expect("OWL_SANDBOX must be an existing test directory without links");
        let data = root.join("OwlData");
        let mut e = Self {
            home: root.join("Users/tester"),
            live: false,
            // SAFETY: getuid never fails.
            uid: unsafe { libc::getuid() },
            own: vec![data.clone(), root.join(crate::helper::VAULT)],
            data,
            root,
            exclusions: Arc::default(),
        };
        e.reload_exclusions();
        e
    }

    pub fn reload_exclusions(&mut self) {
        self.exclusions = Arc::new(crate::settings::Settings::load(self).exclusions);
    }

    pub fn excluded(&self, p: &Path) -> bool {
        self.exclusions
            .iter()
            .any(|x| crate::fdops::exclusion_matches(p, x))
    }

    pub fn h(&self, rel: impl AsRef<Path>) -> PathBuf {
        self.home.join(rel)
    }

    /// A path on the startup disk, given without the leading slash.
    pub fn s(&self, rel: impl AsRef<Path>) -> PathBuf {
        self.root.join(rel)
    }

    /// Path relative to the startup disk, for matching against the rule tables.
    pub fn rel<'a>(&self, p: &'a Path) -> Option<&'a Path> {
        p.strip_prefix(&self.root).ok()
    }

    /// The per-user folder that holds `C` (caches) and `T` (temporary files).
    pub fn var_folder(&self) -> Option<PathBuf> {
        if !self.live {
            return Some(self.s("private/var/folders/zz/owlsandbox"));
        }
        let mut b = [0u8; 1024];
        // SAFETY: the buffer and its length match.
        let n = unsafe {
            libc::confstr(
                libc::_CS_DARWIN_USER_CACHE_DIR,
                b.as_mut_ptr().cast(),
                b.len(),
            )
        };
        if n == 0 || n > b.len() {
            return None;
        }
        let p = PathBuf::from(OsStr::from_bytes(&b[..n - 1]))
            .canonicalize()
            .ok()?;
        p.parent().map(Path::to_path_buf)
    }

    /// Shorter form for display.
    pub fn pretty(&self, p: &Path) -> String {
        if let Ok(r) = p.strip_prefix(&self.home) {
            return if r.as_os_str().is_empty() {
                "~".into()
            } else {
                format!("~/{}", r.display())
            };
        }
        match self.rel(p) {
            Some(r) if !self.live => format!("/{}", r.display()),
            _ => p.display().to_string(),
        }
    }

    /// Whether this process may read other apps' data. Trying these never prompts.
    pub fn full_disk_access(&self) -> bool {
        !self.live || probe_full_disk_access(&self.root, &self.home)
    }

    pub fn helper(&self) -> Option<PathBuf> {
        next_to_owl("owl-helper")
    }

    /// The program that holds the Touch Bar and notices when Owl crashes or hangs.
    pub fn guard(&self) -> Option<PathBuf> {
        next_to_owl("owl-guard")
    }
}

/// A program that comes with Owl.
fn next_to_owl(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let dir = exe.parent()?;
    [
        dir.join("../Helpers").join(name),
        dir.join(name),
        dir.join("..").join(name),
    ]
    .into_iter()
    .find_map(|p| p.canonicalize().ok())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    Allowed,
    Denied,
    Missing,
}

fn probe_file(p: &Path) -> Access {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(p)
    {
        Ok(mut f) => {
            let mut b = [0u8; 1];
            match f.read(&mut b) {
                Ok(_) => Access::Allowed,
                Err(e) if crate::fsutil::is_denied(&e) => Access::Denied,
                Err(_) => Access::Missing,
            }
        }
        Err(e) if crate::fsutil::is_denied(&e) => Access::Denied,
        Err(_) => Access::Missing,
    }
}

fn probe_dir(p: &Path) -> Access {
    match crate::fsutil::read_dir(p) {
        Ok(_) => Access::Allowed,
        Err(e) if crate::fsutil::is_denied(&e) => Access::Denied,
        Err(_) => Access::Missing,
    }
}

fn probe_full_disk_access(root: &Path, home: &Path) -> bool {
    // On macOS 27.3.1 the user's TCC.db moved into ProtectedSystem.
    // These locations still require Full Disk Access and never show a prompt.
    let probes = [
        (
            root.join("Library/Application Support/com.apple.TCC/TCC.db"),
            false,
        ),
        (home.join("Library/Safari"), true),
        (home.join("Library/Mail"), true),
        (
            home.join("Library/Application Support/com.apple.TCC/TCC.db"),
            false,
        ),
    ];
    for (path, is_dir) in probes {
        let access = if is_dir {
            probe_dir(&path)
        } else {
            probe_file(&path)
        };
        if access == Access::Allowed {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct ModeGuard(PathBuf, u32);
    impl Drop for ModeGuard {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(self.1));
        }
    }

    #[test]
    fn marked_folders_are_found_from_below() {
        let exe = Path::new("/a/b/c/owl");
        let of = |marked: &[&str]| topmost(exe, |a| marked.iter().any(|m| a == Path::new(m)));
        assert_eq!(of(&["/a/b"]), Some("/a/b".into()));
        assert_eq!(of(&["/a/b", "/a/b/c"]), Some("/a/b".into()));
        assert_eq!(of(&["/x"]), None);
    }

    #[test]
    fn full_disk_access_distinguishes_missing_denied_and_allowed() {
        let f = crate::tests::fx::Fx::new();
        let (root, home) = (&f.env.root, &f.env.home);

        // Missing everywhere is never mistaken for allowed.
        assert!(!probe_full_disk_access(root, home));

        // Readable system TCC.db suffices even when the user TCC.db is absent.
        let sys_tcc = f.s("Library/Application Support/com.apple.TCC/TCC.db");
        assert!(probe_full_disk_access(root, home));

        // Denied system TCC.db with nothing else readable reports false.
        let _sys_guard = ModeGuard(sys_tcc.clone(), 0o644);
        std::fs::set_permissions(&sys_tcc, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(probe_file(&sys_tcc), Access::Denied);
        assert_eq!(
            probe_file(&home.join("Library/Application Support/com.apple.TCC/TCC.db")),
            Access::Missing
        );
        assert!(!probe_full_disk_access(root, home));

        // Denied Safari directory stays false; readable Safari directory falls back to true.
        let safari = home.join("Library/Safari");
        std::fs::create_dir_all(&safari).unwrap();
        let _safari_guard = ModeGuard(safari.clone(), 0o755);
        std::fs::set_permissions(&safari, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(probe_dir(&safari), Access::Denied);
        assert!(!probe_full_disk_access(root, home));

        std::fs::set_permissions(&safari, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(probe_dir(&safari), Access::Allowed);
        assert!(probe_full_disk_access(root, home));
    }

    #[test]
    fn full_disk_access_does_not_follow_symlinks() {
        let f = crate::tests::fx::Fx::new();
        let real = f.s("readable");
        let link = f.env.s("Library/Application Support/com.apple.TCC/TCC.db");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(probe_file(&link), Access::Missing);
        assert!(!probe_full_disk_access(&f.env.root, &f.env.home));
    }
}
