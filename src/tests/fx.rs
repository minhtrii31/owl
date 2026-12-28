//! A throwaway fake Mac with apps and their traces.
use crate::env::Env;
use crate::{fdops, fsutil::FileId};
use std::fs;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

pub struct Fx {
    pub env: Env,
    dir: OwnedFd,
    id: FileId,
}

impl Drop for Fx {
    fn drop(&mut self) {
        let ours = || {
            fdops::path_of(&self.dir).as_ref() == Some(&self.env.root)
                && fdops::Spot::exact(&self.env.root).and_then(|p| p.id()).ok() == Some(self.id)
        };
        if !ours() {
            return;
        }
        // No recursive chmod or chflags over links. Repair only individual
        // fixture nodes that still need it, never multiply linked files.
        if fs::remove_dir_all(&self.env.root).is_err() && ours() {
            let mut todo = vec![self.env.root.clone()];
            while let Some(p) = todo.pop() {
                use std::os::unix::fs::MetadataExt;
                if !ours() {
                    return;
                }
                let Ok(m) = fs::symlink_metadata(&p) else {
                    continue;
                };
                if m.is_symlink() || (!m.is_dir() && m.nlink() != 1) {
                    continue;
                }
                for (cmd, args) in [
                    ("/usr/bin/chflags", &["-h", "nouchg"][..]),
                    ("/bin/chmod", &["-h", "u+rwx"]),
                    ("/bin/chmod", &["-hN"]),
                ] {
                    let _ = std::process::Command::new(cmd).args(args).arg(&p).status();
                }
                if m.is_dir()
                    && let Ok(entries) = fs::read_dir(&p)
                {
                    todo.extend(entries.flatten().map(|e| e.path()));
                }
            }
            if ours() {
                let _ = fs::remove_dir_all(&self.env.root);
            }
        }
    }
}

impl Fx {
    pub fn new() -> Self {
        let parent = fdops::open_dir(&std::env::temp_dir()).unwrap();
        let dir = loop {
            // SAFETY: arc4random returns a random integer without arguments.
            let salt = unsafe { libc::arc4random() };
            let name = format!("fx-{}-{salt:08x}", std::process::id());
            match fdops::new_dir(&parent, &name, 0o700) {
                Ok(fd) => break fd,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("cannot create fixture: {e}"),
            }
        };
        let d = fdops::path_of(&dir).unwrap();
        let id = FileId::of(&d).unwrap();
        let env = Env::sandbox(&d);
        for p in [
            "Users/tester/Library",
            "Applications",
            "Library/LaunchDaemons",
            "Library/Application Support",
            "Users/Shared",
            "Users/other/Documents",
            "usr/local/bin",
            "private/etc",
        ] {
            fdops::make_dirs(&env.s(p), 0o700).unwrap();
        }
        Self { env, dir, id }
    }
    pub fn file(&self, p: impl AsRef<Path>, text: &str) -> PathBuf {
        let p = p.as_ref().to_path_buf();
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, text).unwrap();
        p
    }
    /// In home.
    pub fn h(&self, p: &str) -> PathBuf {
        self.file(self.env.h(p), "data")
    }
    /// On the startup disk.
    pub fn s(&self, p: &str) -> PathBuf {
        self.file(self.env.s(p), "data")
    }
    pub fn app(&self, name: &str, id: &str) -> PathBuf {
        let p = self.env.s("Applications").join(format!("{name}.app"));
        let exec = name.rsplit('/').next().unwrap_or(name);
        self.file(p.join("Contents/Info.plist"), &info(exec, id));
        self.file(p.join("Contents/MacOS").join(exec), "#!/bin/sh\n");
        p
    }
    pub fn job(&self, path: PathBuf, label: &str, program: &Path) -> PathBuf {
        self.file(
            path,
            &format!("<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>Label</key><string>{label}</string><key>ProgramArguments</key><array><string>{}</string></array></dict></plist>", program.display()),
        )
    }
}

pub fn info(name: &str, id: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{id}</string><key>CFBundleName</key><string>{name}</string><key>CFBundleExecutable</key><string>{name}</string><key>CFBundleShortVersionString</key><string>1.0</string></dict></plist>"
    )
}

/// Reads every extended attribute (including ResourceFork) on a path without following symlinks.
fn all_xattrs(p: &Path) -> Vec<(String, Vec<u8>)> {
    let Ok(c) = crate::fsutil::cstr(p) else {
        return Vec::new();
    };
    // SAFETY: valid C path and XATTR_NOFOLLOW flag; buffer length comes from listxattr.
    let len = unsafe { libc::listxattr(c.as_ptr(), std::ptr::null_mut(), 0, libc::XATTR_NOFOLLOW) };
    if len <= 0 {
        return Vec::new();
    }
    let mut names = vec![0u8; len as usize];
    // SAFETY: buffer matches length returned above.
    let got = unsafe {
        libc::listxattr(
            c.as_ptr(),
            names.as_mut_ptr().cast(),
            names.len(),
            libc::XATTR_NOFOLLOW,
        )
    };
    if got <= 0 {
        return Vec::new();
    }
    let mut attrs = Vec::new();
    for raw in names[..got as usize]
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
    {
        let Ok(name_s) = std::str::from_utf8(raw) else {
            continue;
        };
        if let Some(val) = crate::fsutil::xattr(p, name_s) {
            attrs.push((name_s.to_owned(), val));
        }
    }
    attrs.sort();
    attrs
}

/// Reads extended ACL text via POSIX.1e / macOS acl_get_link_np when present.
fn acl_text(p: &Path) -> Option<String> {
    unsafe extern "C" {
        fn acl_get_link_np(path: *const libc::c_char, kind: libc::c_int) -> *mut libc::c_void;
        fn acl_to_text(acl: *mut libc::c_void, len: *mut libc::ssize_t) -> *mut libc::c_char;
        fn acl_free(obj: *mut libc::c_void) -> libc::c_int;
    }
    const ACL_TYPE_EXTENDED: libc::c_int = 0x00000100;
    let c = crate::fsutil::cstr(p).ok()?;
    // SAFETY: valid C path; both returned handles are released via acl_free.
    unsafe {
        let acl = acl_get_link_np(c.as_ptr(), ACL_TYPE_EXTENDED);
        if acl.is_null() {
            return None;
        }
        let mut len = 0;
        let txt = acl_to_text(acl, &mut len);
        let out =
            (!txt.is_null()).then(|| std::ffi::CStr::from_ptr(txt).to_string_lossy().into_owned());
        if !txt.is_null() {
            acl_free(txt.cast());
        }
        acl_free(acl);
        out
    }
}

/// Everything about a tree that an undo must bring back: paths, kind, mode, owner, times, flags, ACL, all xattrs, contents.
pub fn state(root: &Path) -> Vec<String> {
    use std::os::darwin::fs::MetadataExt as D;
    use std::os::unix::fs::MetadataExt;
    let mut v = Vec::new();
    let mut todo = vec![root.to_path_buf()];
    while let Some(p) = todo.pop() {
        let Ok(m) = fs::symlink_metadata(&p) else {
            continue;
        };
        let body = if m.is_symlink() {
            fs::read_link(&p).unwrap().display().to_string()
        } else if m.is_file() {
            format!("{:?}", crate::hash::file(&p, None, &|| false).ok())
        } else {
            String::new()
        };
        // Folder times change when their contents are moved, so only files and links are compared by time.
        let t = if m.is_dir() {
            0
        } else {
            m.mtime_nsec() + m.mtime() * 1_000_000_000
        };
        let birth = D::st_birthtime(&m) * 1_000_000_000 + D::st_birthtime_nsec(&m);
        let xattrs = all_xattrs(&p);
        let acl = acl_text(&p);
        v.push(format!(
            "{} {:o} {} {} {t} {birth} {} {acl:?} {xattrs:?} {body}",
            p.strip_prefix(root).unwrap().display(),
            m.mode(),
            m.uid(),
            m.gid(),
            D::st_flags(&m)
        ));
        if m.is_dir() {
            for e in fs::read_dir(&p).expect("state must fail loudly on unreadable directories") {
                todo.push(e.expect("state directory entry error").path());
            }
        }
    }
    v.sort();
    v
}

#[test]
fn replaced_fixture_is_not_ours_to_clean() {
    let outer = Fx::new();
    let first = Fx::new();
    let root = first.env.root.clone();
    fs::rename(&root, outer.env.s("moved")).unwrap();
    fs::create_dir(&root).unwrap();
    let witness = outer.file(root.join("existing"), "keep");
    drop(first);
    let kept = fs::read_to_string(&witness);
    if root.exists() {
        fs::rename(&root, outer.env.s("replacement")).unwrap();
    }
    assert_eq!(kept.unwrap(), "keep");
}
#[test]
fn sandbox_does_not_initialize_through_a_link() {
    let f = Fx::new();
    let other = f.env.s("other");
    fs::create_dir(&other).unwrap();
    let link = f.env.s("alias");
    std::os::unix::fs::symlink(&other, &link).unwrap();
    let _ = std::panic::catch_unwind(|| Env::sandbox(&link));
    assert_eq!(fs::read_dir(other).unwrap().count(), 0);
}

#[test]
fn fixture_roots_are_exclusive() {
    let roots = (0..4)
        .map(|_| std::thread::spawn(Fx::new))
        .collect::<Vec<_>>();
    let held = roots
        .into_iter()
        .map(|r| r.join().unwrap())
        .collect::<Vec<_>>();
    let ids = held
        .iter()
        .map(|f| f.id)
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(ids.len(), held.len());
    let root = &held[0].env.root;
    let other = &held[1].env.root;
    std::os::unix::fs::symlink(other, root.join("OwlData")).unwrap();
    for bad in [
        root.as_path(),
        Path::new("/"),
        Path::new(""),
        Path::new("."),
    ] {
        assert!(Env::sandbox_root(bad).is_none());
    }
    assert_eq!(Env::sandbox_root(other).as_ref(), Some(other));
}
