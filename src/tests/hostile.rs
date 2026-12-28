//! Hostile input: links, swaps while Owl works, odd names, very deep and very wide trees.
use super::fx::Fx;
use crate::fdops::{self, Spot};
use crate::fsutil::{self, Ctl, FileId};
use crate::item::{self, Item};
use crate::journal::Mode;
use crate::ops;
use crate::safety::Scope;
use std::fs;
use std::os::darwin::fs::MetadataExt as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt, symlink};
use std::path::PathBuf;

fn item(f: &Fx, p: PathBuf, s: Scope) -> Item {
    let mut v = [Item::new(p, "Test", "test", s)];
    item::measure(&f.env, &mut v, &Ctl::default());
    let [mut i] = v;
    i.selected = true;
    i
}

#[test]
fn a_parent_swapped_for_a_link_redirects_nothing() {
    let f = Fx::new();
    let p = f.h("Library/Caches/Foo/inner/file");
    let i = item(&f, p.parent().unwrap().into(), Scope::Clean);
    let precious = f.h("Documents/inner/file");
    fs::rename(f.env.h("Library/Caches/Foo"), f.env.h("Library/Caches/Old")).unwrap();
    symlink(f.env.h("Documents"), f.env.h("Library/Caches/Foo")).unwrap();
    for m in [Mode::Recoverable, Mode::Erase] {
        let r = ops::remove_items(
            &f.env,
            "t",
            "clean",
            std::slice::from_ref(&i),
            m,
            &Ctl::default(),
        );
        assert_eq!((r.done, r.failed.len()), (0, 1), "{r:?}");
    }
    assert!(precious.exists());
}

#[test]
fn a_replaced_file_is_not_removed() {
    let f = Fx::new();
    let p = f.h("Library/Caches/a");
    let i = item(&f, p.clone(), Scope::Clean);
    fs::write(f.env.h("Library/Caches/b"), "new").unwrap();
    fs::rename(f.env.h("Library/Caches/b"), &p).unwrap();
    let r = ops::remove_items(&f.env, "t", "clean", &[i], Mode::Erase, &Ctl::default());
    assert_eq!(r.done, 0);
    assert_eq!(fs::read_to_string(&p).unwrap(), "new");
}

/// Another thread keeps swapping a folder with a link to precious data while Owl erases it.
#[test]
fn a_race_never_reaches_the_link_target() {
    let f = Fx::new();
    let precious = f.h("Documents/keep/file");
    let (a, b) = (
        f.env.h("Library/Caches/victim"),
        f.env.h("Library/Caches/aside"),
    );
    let stop = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = fs::rename(&a, &b);
                let _ = symlink(f.env.h("Documents/keep"), &a);
                let _ = fs::remove_file(&a);
                let _ = fs::rename(&b, &a);
            }
        });
        for n in 0..400 {
            let _ = fs::create_dir_all(a.join("sub"));
            let _ = fs::write(a.join("sub/x"), n.to_string());
            if let (Some(id), Ok(s)) = (FileId::of(&a), Spot::open(&a)) {
                let _ = fdops::erase_exact(&s, id, &|| false);
            }
            assert!(precious.exists());
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    assert_eq!(fs::read_to_string(&precious).unwrap(), "data");
}

#[test]
fn links_inside_a_tree_are_removed_not_followed() {
    let f = Fx::new();
    let precious = f.h("Documents/keep/file");
    let d = f.h("Library/Caches/Foo/x").parent().unwrap().to_path_buf();
    symlink(f.env.h("Documents/keep"), d.join("dir")).unwrap();
    symlink(&precious, d.join("file")).unwrap();
    symlink("/nowhere", d.join("dangling")).unwrap();
    let r = ops::remove_items(
        &f.env,
        "t",
        "clean",
        &[item(&f, d.clone(), Scope::Clean)],
        Mode::Erase,
        &Ctl::default(),
    );
    assert!(r.failed.is_empty(), "{r:?}");
    assert!(!d.exists() && precious.exists());
}

#[test]
fn odd_names_survive_a_round_trip() {
    let f = Fx::new();
    let names = [
        "with space",
        "quote\"'`$(x)",
        "ünïcode 🦉",
        "-rf",
        "e\u{301}",
        "a.b.c.d",
        "%2e%2e",
        "star*?[x]",
    ];
    let items: Vec<Item> = names
        .iter()
        .map(|n| item(&f, f.h(&format!("Library/Caches/{n}")), Scope::Clean))
        .collect();
    let r = ops::remove_items(
        &f.env,
        "t",
        "clean",
        &items,
        Mode::Recoverable,
        &Ctl::default(),
    );
    assert_eq!((r.done, r.failed.len()), (names.len(), 0), "{r:?}");
    let u = ops::undo(&f.env, r.ids[0], &Ctl::default());
    assert!(u.failed.is_empty(), "{u:?}");
    for i in &items {
        assert_eq!(FileId::of(&i.path), i.id, "{}", i.path.display());
    }
    // A control character could forge a line of output, so such a name is refused.
    let bad = f.env.h("Library/Caches/new\nline");
    fs::write(&bad, "").unwrap();
    assert!(item(&f, bad, Scope::Clean).blocked.is_some());
}

#[test]
fn very_deep_trees_are_erased() {
    fsutil::allow_many_open_files();
    let f = Fx::new();
    let top = f.env.h("Library/Caches/deep");
    fs::create_dir_all(&top).unwrap();
    // Longer than PATH_MAX, so built step by step through descriptors.
    let mut d = fdops::open_dir(&top).unwrap();
    for _ in 0..1500 {
        use std::os::fd::{AsRawFd, FromRawFd};
        // SAFETY: valid descriptors and C strings.
        unsafe {
            assert_eq!(libc::mkdirat(d.as_raw_fd(), c"dddddd".as_ptr(), 0o755), 0);
            let n = libc::openat(
                d.as_raw_fd(),
                c"dddddd".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY,
            );
            assert!(n >= 0);
            d = std::os::fd::OwnedFd::from_raw_fd(n);
        }
    }
    drop(d);
    let i = item(&f, top.clone(), Scope::Clean);
    let r = ops::remove_items(&f.env, "t", "clean", &[i], Mode::Erase, &Ctl::default());
    assert!(r.failed.is_empty() && !top.exists(), "{r:?}");
}

#[test]
fn wide_trees_are_measured_and_erased() {
    let f = Fx::new();
    let top = f.env.h("Library/Caches/wide");
    for d in 0..40 {
        let d = top.join(d.to_string());
        fs::create_dir_all(&d).unwrap();
        for n in 0..500 {
            fs::write(d.join(n.to_string()), "x").unwrap();
        }
    }
    let p = fsutil::probe(&top, &Ctl::default());
    assert_eq!((p.files, p.denied), (20_000, 0));
    assert_eq!(p.size, 20_000 * 4096);
    let r = ops::remove_items(
        &f.env,
        "t",
        "clean",
        &[item(&f, top.clone(), Scope::Clean)],
        Mode::Erase,
        &Ctl::default(),
    );
    assert!(r.failed.is_empty() && !top.exists());
}

#[test]
fn locked_and_unreadable_files() {
    let f = Fx::new();
    let d = f
        .h("Library/Caches/locked/x")
        .parent()
        .unwrap()
        .to_path_buf();
    let run = |a: &[&str]| {
        assert!(
            std::process::Command::new(a[0])
                .args(&a[1..])
                .arg(&d)
                .status()
                .unwrap()
                .success()
        )
    };
    run(&["/usr/bin/chflags", "uchg"]);
    let before = super::fx::state(&d);
    let i = item(&f, d.clone(), Scope::Clean);
    let r = ops::remove_items(
        &f.env,
        "t",
        "clean",
        std::slice::from_ref(&i),
        Mode::Recoverable,
        &Ctl::default(),
    );
    assert!(r.failed.is_empty(), "{r:?}");
    assert!(
        ops::undo(&f.env, r.ids[0], &Ctl::default())
            .failed
            .is_empty()
    );
    assert_eq!(super::fx::state(&d), before, "the lock must be back");

    // What Owl could not look into stays, with its lock and its permissions as they were.
    run(&["/usr/bin/chflags", "nouchg"]);
    let closed = d.join("closed");
    fs::create_dir(&closed).unwrap();
    fs::write(closed.join("y"), "mine").unwrap();
    let mode = |m| fs::set_permissions(&closed, fs::Permissions::from_mode(m)).unwrap();
    mode(0o000);
    run(&["/usr/bin/chflags", "uchg"]);
    let i = item(&f, d.clone(), Scope::Clean);
    assert!(i.unread && i.blocked.is_some());
    for m in [Mode::Recoverable, Mode::Erase] {
        let i = std::slice::from_ref(&i);
        let r = ops::remove_items(&f.env, "t", "clean", i, m, &Ctl::default());
        assert_eq!(r.done, 0, "{r:?}");
        assert_eq!(fs::metadata(&closed).unwrap().mode() & 0o777, 0);
        assert_ne!(fs::metadata(&d).unwrap().st_flags() & libc::UF_IMMUTABLE, 0);
    }
    run(&["/usr/bin/chflags", "nouchg"]);
    mode(0o700);
    assert_eq!(fs::read(closed.join("y")).unwrap(), b"mine");

    // Readable again, it goes, lock or not.
    run(&["/usr/bin/chflags", "uchg"]);
    let i = item(&f, d.clone(), Scope::Clean);
    let r = ops::remove_items(&f.env, "t", "clean", &[i], Mode::Erase, &Ctl::default());
    assert!(r.failed.is_empty() && !d.exists(), "{r:?}");
}

#[test]
fn hard_links_count_once() {
    let f = Fx::new();
    let a = f.file(f.env.h("Library/Caches/h/a"), &"x".repeat(100_000));
    fs::hard_link(&a, f.env.h("Library/Caches/h/b")).unwrap();
    let one = fsutil::size(&a);
    assert_eq!(fsutil::size(a.parent().unwrap()), one);
}
