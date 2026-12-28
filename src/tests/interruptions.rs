//! Apps that write while they quit, the vault, locks, and work that stops midway.
use super::fx::Fx;
use crate::fsutil::{Ctl, FileId, exists, name};
use crate::helper::{Answer, Ask, Root, RootItem, VAULT};
use crate::item::Item;
use crate::journal::{self, Head, Log, Mode, State, Step};
use crate::safety::Scope;
use crate::{ops, selfremove, trace, uninstall};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

fn ctl() -> Ctl {
    Ctl::default()
}

fn version(p: &Path) -> String {
    crate::fdops::Spot::exact(p)
        .and_then(|s| crate::tree::Tree::read(&s, &|| false))
        .unwrap()
        .digest()
}

type Answers = (Vec<(usize, bool, String)>, Result<(), String>);

fn ask(r: &Root, a: Ask) -> Answers {
    let (mut v, mut end) = (vec![], Err("no answer".into()));
    r.handle(a, &mut |x| match x {
        Answer::Item { n, ok, why, .. } => v.push((n, ok, why)),
        Answer::End { ok, why } => end = if ok { Ok(()) } else { Err(why) },
        Answer::Hello { .. } => {}
    });
    (v, end)
}

fn take(r: &Root, batch: u64, p: &Path) -> Answers {
    ask(
        r,
        Ask::Remove {
            batch,
            keep: true,
            jobs: vec![],
            items: vec![RootItem {
                n: 0,
                path: p.into(),
                id: FileId::of(p).unwrap(),
                scope: Scope::Uninstall,
                version: version(p),
            }],
        },
    )
}

fn measured(f: &Fx, p: &Path) -> Item {
    let mut i = Item::new(p.into(), "T", "t", Scope::Clean);
    i.selected = true;
    crate::item::measure(&f.env, std::slice::from_mut(&mut i), &ctl());
    i
}

fn lock(p: &Path, on: bool) {
    let c = crate::fsutil::cstr(p).unwrap();
    let flags = if on { libc::UF_IMMUTABLE } else { 0 };
    // SAFETY: valid C string.
    assert_eq!(unsafe { libc::chflags(c.as_ptr(), flags) }, 0);
}

fn locked(p: &Path) -> bool {
    use std::os::darwin::fs::MetadataExt as D;
    D::st_flags(&fs::symlink_metadata(p).unwrap()) & libc::UF_IMMUTABLE != 0
}

// ---- an app that writes while it quits ----

struct Foo {
    f: Fx,
    app: PathBuf,
    pref: PathBuf,
    data: PathBuf,
    cache: PathBuf,
}

fn foo() -> Foo {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let pref = f.h("Library/Preferences/com.acme.Foo.plist");
    let data = f.h("Library/Application Support/com.acme.Foo/db");
    let cache = f.h("Library/Caches/com.acme.Foo/c");
    let data = data.parent().unwrap().to_path_buf();
    let cache = cache.parent().unwrap().to_path_buf();
    Foo {
        f,
        app,
        pref,
        data,
        cache,
    }
}

impl Foo {
    fn plan(&self, running: bool) -> uninstall::Plan {
        let mut p = uninstall::plan(&self.f.env, &self.app, &ctl()).unwrap();
        for path in [&self.app, &self.pref, &self.data, &self.cache] {
            let i = p.items.iter().find(|i| i.path == *path);
            assert!(i.is_some_and(Item::active), "{path:?}");
        }
        if running {
            p.running = vec!["Foo".into()];
        }
        p
    }
    /// cfprefsd writes a new file and puts it in the place of the old one.
    fn quit(&self) {
        let new = self.f.h("Library/Preferences/com.acme.Foo.plist.new");
        fs::write(&new, "window position").unwrap();
        fs::rename(&new, &self.pref).unwrap();
        self.f.file(self.data.join("db-wal"), "x");
        fs::write(self.data.join("db"), "changed").unwrap();
        fs::remove_dir_all(&self.cache).unwrap();
    }
}

#[test]
fn what_an_app_writes_while_quitting_goes_with_it() {
    for mode in [Mode::Recoverable, Mode::Erase] {
        let t = foo();
        let p = t.plan(true);
        t.quit();
        let r = uninstall::run(&t.f.env, &[p], mode, false, &ctl());
        assert!(r.report.failed.is_empty(), "{:?}", r.report.failed);
        assert!(!t.app.exists() && !t.pref.exists() && !t.data.exists());
        assert!(r.residue.iter().all(|(_, r)| r.left.is_empty()));
        if mode == Mode::Recoverable {
            let u = ops::undo(&t.f.env, r.report.ids[0], &ctl());
            assert!(u.failed.is_empty(), "{u:?}");
            assert_eq!(fs::read(&t.pref).unwrap(), b"window position");
            assert_eq!(fs::read(t.data.join("db")).unwrap(), b"changed");
            assert!(t.data.join("db-wal").exists() && t.app.exists());
        }
    }
}

#[test]
fn an_app_that_did_not_run_gets_no_second_look() {
    let t = foo();
    let p = t.plan(false);
    t.quit();
    let r = uninstall::run(&t.f.env, &[p], Mode::Erase, false, &ctl());
    assert!(t.pref.exists() && t.data.join("db").exists());
    assert_eq!(r.report.failed.len(), 3, "{:?}", r.report.failed);
}

#[test]
fn a_second_look_still_protects_what_is_not_the_apps() {
    // Something precious arrived in the folder.
    let t = foo();
    let p = t.plan(true);
    let vault = t.f.file(t.data.join("nested/secret.kdbx"), "mine");
    let r = uninstall::run(&t.f.env, &[p], Mode::Erase, false, &ctl());
    assert!(vault.exists() && !t.app.exists());
    assert!(
        r.report
            .failed
            .iter()
            .any(|f| f.why.contains("secret.kdbx")),
        "{:?}",
        r.report.failed
    );
    // So did a checkout, which nobody has agreed to lose.
    let t = foo();
    let p = t.plan(true);
    let git = t.f.file(t.data.join("work/.git/HEAD"), "ref");
    uninstall::run(&t.f.env, &[p], Mode::Erase, false, &ctl());
    assert!(git.exists() && !t.app.exists());
    // Another folder, or a link, stands in the place of the reviewed one.
    for link in [false, true] {
        let t = foo();
        let p = t.plan(true);
        fs::rename(&t.data, t.f.env.h("aside")).unwrap();
        let mine = t.f.h("Documents/work/mine");
        if link {
            std::os::unix::fs::symlink(mine.parent().unwrap(), &t.data).unwrap();
        } else {
            fs::rename(mine.parent().unwrap(), &t.data).unwrap();
        }
        uninstall::run(&t.f.env, &[p], Mode::Erase, false, &ctl());
        assert!(t.data.join("mine").exists() && !t.app.exists(), "{link}");
    }
    // The app itself must be the one that was reviewed; otherwise nothing goes.
    let t = foo();
    let p = t.plan(true);
    t.f.file(t.app.join("Contents/new"), "x");
    uninstall::run(&t.f.env, &[p], Mode::Erase, false, &ctl());
    assert!(t.app.exists() && t.pref.exists() && t.data.exists());
    // The user's own files keep the strict rule.
    let t = foo();
    let mut p = t.plan(true);
    let i = p.items.iter_mut().find(|i| i.path == t.data).unwrap();
    i.document = true;
    t.quit();
    uninstall::run(&t.f.env, &[p], Mode::Erase, false, &ctl());
    assert!(t.data.join("db").exists() && !t.pref.exists());
}

#[test]
fn a_checkout_the_user_chose_is_still_chosen_after_the_app_quit() {
    let t = foo();
    t.f.file(t.data.join("work/.git/HEAD"), "ref");
    let mut p = uninstall::plan(&t.f.env, &t.app, &ctl()).unwrap();
    p.running = vec!["Foo".into()];
    let i = p.items.iter_mut().find(|i| i.path == t.data).unwrap();
    assert!(!i.selected && i.blocked.is_none());
    i.selected = true;
    t.quit();
    let r = uninstall::run(&t.f.env, &[p], Mode::Recoverable, false, &ctl());
    assert!(!t.data.exists(), "{:?}", r.report.failed);
}

#[test]
fn settings_written_for_the_first_time_at_quitting_go_too() {
    let late = |other: Option<&str>, running: bool| {
        let f = Fx::new();
        let app = f.app("Foo", "com.acme.Foo");
        if let Some(id) = other {
            f.app("Second", id);
        }
        let mut p = uninstall::plan(&f.env, &app, &ctl()).unwrap();
        if running {
            p.running = vec!["Foo".into()];
        }
        let own = f.h("Library/Preferences/com.acme.Foo.plist");
        let near = f.h("Library/Preferences/com.acme.Foo.extra.plist");
        let r = uninstall::run(&f.env, &[p], Mode::Recoverable, false, &ctl());
        assert!(!app.exists() && near.exists(), "{:?}", r.report.failed);
        let gone = !own.exists();
        if gone {
            assert!(ops::undo(&f.env, r.report.ids[0], &ctl()).failed.is_empty());
            assert!(own.exists() && app.exists());
        }
        gone
    };
    assert!(late(None, true));
    // Not when nothing of the app ran, and not when a copy with the same id stays.
    assert!(!late(None, false));
    assert!(!late(Some("com.acme.Foo"), true));

    // What the user left unticked stays that way.
    let t = foo();
    let mut p = t.plan(true);
    let i = p.items.iter_mut().find(|i| i.path == t.pref).unwrap();
    i.selected = false;
    t.quit();
    uninstall::run(&t.f.env, &[p], Mode::Recoverable, false, &ctl());
    assert!(t.pref.exists() && !t.data.exists() && !t.app.exists());
}

// ---- the vault ----

fn root_move(f: &Fx, id: u64, p: &Path) {
    let head = Head {
        id,
        title: "t".into(),
        kind: "uninstall".into(),
        mode: Mode::Recoverable,
        app: None,
    };
    let step = Step::Move {
        from: p.into(),
        to: f.env.s(VAULT).join(format!("{id}/0")),
        id: FileId::of(p).unwrap(),
        size: 4,
        root: true,
    };
    drop(Log::begin(&f.env, &head, &[step]).unwrap());
}

#[test]
fn a_vault_copy_survives_an_interruption() {
    let f = Fx::new();
    let p = f.s("Library/PrivilegedHelperTools/com.acme.Foo");
    root_move(&f, 7, &p);
    let r = Root::new(f.env.clone());
    assert_eq!(take(&r, 7, &p).1, Ok(()));
    assert!(!p.exists());
    // Owl ended before it heard the answer.
    let o = &journal::recover(&f.env)[0];
    assert!(
        matches!(o.records[0].state, State::Failed(_)),
        "not a guess"
    );
    assert!(o.can_undo() && o.needs_root() && !o.unsettled());
    assert!(ops::forget(&f.env, 7).is_err() && journal::load(&f.env, 7).is_some());
    let u = ops::undo(&f.env, 7, &ctl());
    assert!(u.failed.is_empty() && u.done == 1, "{u:?}");
    assert_eq!(fs::read(&p).unwrap(), b"data");
    assert!(!exists(&f.env.s(VAULT)));
    let o = journal::load(&f.env, 7).unwrap();
    assert!(o.records[0].state == State::Undone && !o.can_undo());
}

#[test]
fn what_the_vault_does_not_hold_is_said_to_be_missing() {
    let f = Fx::new();
    let (p, q) = (
        f.s("Library/PrivilegedHelperTools/com.acme.Foo"),
        f.s("Library/PrivilegedHelperTools/com.acme.Bar"),
    );
    let r = Root::new(f.env.clone());
    // The vault exists, but the file went another way.
    root_move(&f, 7, &p);
    assert_eq!(take(&r, 8, &q).1, Ok(()));
    fs::remove_file(&p).unwrap();
    journal::recover(&f.env);
    let u = ops::undo(&f.env, 7, &ctl());
    assert!(u.done == 0 && u.failed.len() == 1, "{u:?}");
    assert!(ask(&r, Ask::Restore { batch: 8 }).1.is_ok() && q.exists());
}

#[test]
fn an_app_comes_back_into_a_folder_that_was_tidied_away() {
    let f = Fx::new();
    let a = f.app("Foo", "com.acme.Foo");
    let top = f.env.s("Applications/Acme");
    let vendor = top.join("Tools");
    fs::create_dir_all(&vendor).unwrap();
    fs::set_permissions(&vendor, fs::Permissions::from_mode(0o775)).unwrap();
    let app = vendor.join("Foo.app");
    fs::rename(&a, &app).unwrap();
    let before = super::fx::state(&app);
    let r = Root::new(f.env.clone());
    assert_eq!(take(&r, 7, &app).1, Ok(()));
    fs::remove_dir(&vendor).unwrap();
    fs::remove_dir(&top).unwrap();
    let (v, end) = ask(&r, Ask::Restore { batch: 7 });
    assert!(v.iter().all(|x| x.1) && end.is_ok(), "{v:?} {end:?}");
    assert_eq!(super::fx::state(&app), before);
    assert_eq!(fs::metadata(&vendor).unwrap().mode() & 0o777, 0o775);

    // Never through a link that took the place of the folder.
    let app = f.app("Bar", "com.acme.Bar");
    fs::rename(&app, vendor.join("Bar.app")).unwrap();
    let app = vendor.join("Bar.app");
    assert_eq!(take(&r, 9, &app).1, Ok(()));
    fs::rename(&top, f.env.s("moved")).unwrap();
    let target = f.env.h("target");
    fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, &top).unwrap();
    let (v, _) = ask(&r, Ask::Restore { batch: 9 });
    assert!(v.iter().all(|x| !x.1), "{v:?}");
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
}

// ---- Owl itself ----

#[test]
fn a_refused_self_removal_changes_nothing() {
    let f = Fx::new();
    let app = f.app("Owl", selfremove::BUNDLE_ID);
    let set = f.file(f.env.data.join("settings.json"), "{ damaged");
    let kept = f.s(&format!("{VAULT}/1/0"));
    fs::set_permissions(f.env.s(VAULT), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(selfremove::run(&f.env).is_err());
    assert!(app.exists() && kept.exists());
    fs::write(&set, r#"{"exclusions":[]}"#).unwrap();
    let busy = journal::Lock::take(&f.env).unwrap();
    assert!(selfremove::run(&f.env).is_err());
    assert!(app.exists() && kept.exists());
    drop(busy);
    let r = selfremove::run(&f.env).unwrap();
    assert!(r.left.is_empty(), "{r:?}");
    assert!(!app.exists() && !exists(&f.env.s(VAULT)) && !exists(&f.env.data));
}

#[test]
fn install_trace_writes_nothing_once_owl_is_gone() {
    let f = Fx::new();
    f.app("Owl", selfremove::BUNDLE_ID);
    f.file(f.env.data.join("settings.json"), r#"{"exclusions":[]}"#);
    trace::start_following(&f.env);
    let t = trace::Follower::new(&f.env);
    assert!(selfremove::run(&f.env).unwrap().left.is_empty());
    let new = f.h("Library/Application Support/com.acme.Foo/x");
    t.see(vec![crate::sys::fsevents::Event {
        path: new,
        flags: crate::sys::fsevents::CREATED,
        id: 9,
    }]);
    drop(t);
    assert!(!exists(&f.env.data));
}

// ---- locks and history ----

#[test]
fn locked_folders_inside_are_erased_too() {
    let f = Fx::new();
    let d = f.h("Library/Caches/lk/sub/deep/x");
    let deep = d.parent().unwrap();
    let sub = deep.parent().unwrap();
    let top = sub.parent().unwrap().to_path_buf();
    lock(&d, true);
    lock(deep, true);
    lock(sub, true);
    let i = measured(&f, &top);
    let r = ops::remove_items(&f.env, "t", "clean", &[i], Mode::Erase, &ctl());
    assert!(r.failed.is_empty() && r.done == 1, "{r:?}");
    assert!(!top.exists());
}

#[test]
fn a_lock_that_cannot_be_taken_off_stops_before_the_first_change() {
    let f = Fx::new();
    let a = f.h("Library/Caches/lk/a");
    let top = a.parent().unwrap().to_path_buf();
    let sub = f
        .h("Library/Caches/lk/sub/x")
        .parent()
        .unwrap()
        .to_path_buf();
    // The other name of this file is outside, and its lock must stay.
    let out = f.h("Documents/linked");
    fs::hard_link(&out, sub.join("y")).unwrap();
    lock(&out, true);
    lock(&sub, true);
    let before = super::fx::state(&top);
    let i = measured(&f, &top);
    let r = ops::remove_items(&f.env, "t", "clean", &[i], Mode::Erase, &ctl());
    assert!(r.done == 0 && r.failed.len() == 1, "{r:?}");
    assert!(!r.failed[0].why.starts_with("partially"), "{r:?}");
    assert_eq!(super::fx::state(&top), before);
    lock(&sub, false);
    lock(&out, false);
}

#[test]
fn locks_return_when_erasing_stops_midway() {
    let f = Fx::new();
    let sub = f
        .h("Library/Caches/lk/sub/x")
        .parent()
        .unwrap()
        .to_path_buf();
    let top = sub.parent().unwrap();
    f.h("Library/Caches/lk/sub/z");
    lock(&sub, true);
    let s = crate::fdops::Spot::exact(top).unwrap();
    let t = crate::tree::Tree::read(&s, &|| false).unwrap();
    // Once the locked folder, which is set aside with the one around it, has lost a file.
    let stop = || {
        crate::fsutil::list(top.parent().unwrap())
            .iter()
            .filter(|p| name(p).starts_with(".owl-erase-"))
            .any(|p| crate::fsutil::list(&p.join("sub")).len() == 1)
    };
    let e = t.erase(&s, &stop).unwrap_err().to_string();
    assert!(e.starts_with("partially erased"), "{e}");
    assert!(sub.exists() && locked(&sub));
    lock(&sub, false);
}

#[test]
fn half_a_line_is_no_damage_once_it_is_recovered() {
    let f = Fx::new();
    let a = f.h("Library/Caches/a");
    let i = measured(&f, &a);
    let r = ops::remove_items(&f.env, "t", "clean", &[i], Mode::Recoverable, &ctl());
    let id = r.ids[0];
    let file = f.env.data.join(format!("history/{id}.jsonl"));
    let whole = fs::read_to_string(&file).unwrap();
    let cut = whole.trim_end().rfind('\n').unwrap() + 1;
    // Half of the last line, then all of it without its end.
    for keep in [cut + 4, whole.trim_end().len()] {
        fs::write(&file, &whole[..keep]).unwrap();
        assert!(journal::load(&f.env, id).unwrap().corrupt);
        assert_eq!(journal::recover(&f.env).len(), 1);
        let o = journal::load(&f.env, id).unwrap();
        assert!(!o.corrupt && o.ending.is_some() && o.can_undo());
    }
    assert!(ops::undo(&f.env, id, &ctl()).failed.is_empty() && a.exists());
    assert_eq!(name(&a), "a");
}
