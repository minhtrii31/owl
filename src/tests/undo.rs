//! The history, undo, locks and cancelling.
use super::fx::Fx;
use crate::fsutil::{self, Ctl, FileId};
use crate::item::Item;
use crate::journal::{self, Ending, Head, Log, Mode, State, Step, UndoState};
use crate::safety::Scope;
use crate::{ops, startup, uninstall};
use std::fs;
use std::os::darwin::fs::MetadataExt as DarwinMeta;
use std::os::unix::fs::PermissionsExt;

fn ctl() -> Ctl {
    Ctl::default()
}

fn measured(f: &Fx, p: &std::path::Path, scope: Scope) -> Item {
    let mut i = Item::new(p.to_path_buf(), "Test", "undo", scope);
    crate::item::measure(&f.env, std::slice::from_mut(&mut i), &ctl());
    i.selected = true;
    i
}

#[test]
fn journal_handles_utf8_tail_mid_corruption_and_intent_recovery() {
    let f = Fx::new();
    let src = f.h("Library/Caches/chosen");
    let id = FileId::of(&src).unwrap();
    let dst = f.env.h(".Trash/chosen 2");
    fs::create_dir_all(dst.parent().unwrap()).unwrap();
    fs::write(f.env.h(".Trash/chosen"), "other").unwrap();

    // Set UF_IMMUTABLE on src before simulating rename into colliding Trash name.
    let c_src = fsutil::cstr(&src).unwrap();
    assert_eq!(
        // SAFETY: valid C string.
        unsafe { libc::chflags(c_src.as_ptr(), libc::UF_IMMUTABLE) },
        0
    );
    let head = Head {
        id: 100,
        title: "t".into(),
        kind: "clean".into(),
        mode: Mode::Recoverable,
        app: None,
    };
    let step = Step::Move {
        from: src.clone(),
        to: f.env.h(".Trash/chosen"),
        id,
        size: 4,
        root: false,
    };
    let mut log = Log::begin(&f.env, &head, &[step]).unwrap();
    log.intent(0, libc::UF_IMMUTABLE, Some(dst.clone()))
        .unwrap();
    // Simulate crash right after unlocking + moving to `chosen 2`, with truncated UTF-8 tail.
    // SAFETY: valid C string.
    assert_eq!(unsafe { libc::chflags(c_src.as_ptr(), 0) }, 0);
    fs::rename(&src, &dst).unwrap();
    let log_path = f.env.data.join("history/100.jsonl");
    let mut raw = fs::read(&log_path).unwrap();
    raw.extend_from_slice(&[0xc3]); // incomplete 2-byte UTF-8 sequence
    fs::write(&log_path, &raw).unwrap();

    let loaded = journal::load(&f.env, 100).expect("truncated UTF-8 tail must not drop operation");
    assert!(loaded.corrupt);
    let recovered = journal::recover(&f.env);
    let op = recovered.iter().find(|o| o.head.id == 100).unwrap();
    assert_eq!(op.records[0].state, State::Done);
    assert_eq!(op.records[0].flags, libc::UF_IMMUTABLE);
    if let Step::Move { to, .. } = &op.records[0].step {
        assert_eq!(to, &dst);
    } else {
        panic!("expected Move step");
    }

    // Corrupt line in the middle marks `corrupt = true`.
    let head2 = Head {
        id: 101,
        title: "t2".into(),
        kind: "clean".into(),
        mode: Mode::Recoverable,
        app: None,
    };
    let root_step = Step::Move {
        from: f.env.s("Library/Caches/gone-root"),
        to: f.env.s("Library/Application Support/Owl Vault/101/0"),
        id: FileId { dev: 1, ino: 99999 },
        size: 10,
        root: true,
    };
    let mut log2 = Log::begin(&f.env, &head2, &[root_step]).unwrap();
    log2.end(Ending::Finished).unwrap();
    drop(log2);
    let path2 = f.env.data.join("history/101.jsonl");
    let mut bytes = fs::read(&path2).unwrap();
    bytes.extend_from_slice(b"{not json\n");
    fs::write(&path2, bytes).unwrap();
    let op2 = journal::load(&f.env, 101).unwrap();
    assert!(op2.corrupt);

    // Root move whose source is absent must NOT be guessed as Done during recover.
    let head3 = Head {
        id: 102,
        title: "t3".into(),
        kind: "clean".into(),
        mode: Mode::Recoverable,
        app: None,
    };
    let root_step3 = Step::Move {
        from: f.env.s("Library/Caches/missing-root"),
        to: f.env.s("Library/Application Support/Owl Vault/102/0"),
        id: FileId { dev: 1, ino: 88888 },
        size: 10,
        root: true,
    };
    let _log3 = Log::begin(&f.env, &head3, &[root_step3]).unwrap();
    let rec3 = journal::recover(&f.env);
    let op3 = rec3.iter().find(|o| o.head.id == 102).unwrap();
    assert!(matches!(op3.records[0].state, State::Failed(_)));

    // Erase whose parent is unreadable must NOT be guessed as Done.
    let locked_parent = f.env.h("Library/Caches/unreadable-parent");
    let gone = f.file(locked_parent.join("x"), "data");
    let gid = FileId::of(&gone).unwrap();
    fs::set_permissions(&locked_parent, fs::Permissions::from_mode(0o0)).unwrap();
    let head4 = Head {
        id: 103,
        title: "t4".into(),
        kind: "clean".into(),
        mode: Mode::Erase,
        app: None,
    };
    let _log4 = Log::begin(
        &f.env,
        &head4,
        &[Step::Erase {
            path: gone,
            id: gid,
            size: 4,
            root: false,
        }],
    )
    .unwrap();
    let rec4 = journal::recover(&f.env);
    fs::set_permissions(&locked_parent, fs::Permissions::from_mode(0o700)).unwrap();
    let op4 = rec4.iter().find(|o| o.head.id == 103).unwrap();
    assert!(matches!(op4.records[0].state, State::Failed(_)));
}

#[test]
fn undo_state_skips_emptied_ops_and_checks_trash_integrity_and_parent_mode() {
    let f = Fx::new();
    let old_file = f.h("Library/Caches/old");
    let old_item = measured(&f, &old_file, Scope::Clean);
    let r_old = ops::remove_items(
        &f.env,
        "old",
        "clean",
        &[old_item],
        Mode::Recoverable,
        &ctl(),
    );
    assert_eq!(r_old.done, 1);

    let private_dir = f.env.h("Library/Caches/private");
    fs::create_dir_all(&private_dir).unwrap();
    fs::set_permissions(&private_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let new_file = f.file(private_dir.join("new"), "original");
    let new_item = measured(&f, &new_file, Scope::Clean);
    let r_new = ops::remove_items(
        &f.env,
        "new",
        "clean",
        &[new_item],
        Mode::Recoverable,
        &ctl(),
    );
    assert_eq!(r_new.done, 1);

    // Mutate the Trash copy of `new`; undo must refuse to restore tampered content.
    let op_new = journal::load(&f.env, r_new.ids[0]).unwrap();
    let Step::Move { to: trash_new, .. } = &op_new.records[0].step else {
        panic!("expected move");
    };
    fs::write(trash_new, "tampered").unwrap();
    let u = ops::undo(&f.env, r_new.ids[0], &ctl());
    assert_eq!(u.done, 0);
    assert!(!u.failed.is_empty());

    // Delete `new`'s Trash copy; undo_state becomes None and latest_undoable picks `old`.
    fs::remove_file(trash_new).unwrap();
    assert_eq!(op_new.undo_state(&f.env), UndoState::None);
    assert_eq!(ops::latest_undoable(&f.env).unwrap().head.id, r_old.ids[0]);

    // Recreate missing 0700 parent with 0700 (not 0755).
    let dir2 = f.env.h("Library/Caches/mode700");
    fs::create_dir_all(&dir2).unwrap();
    fs::set_permissions(&dir2, fs::Permissions::from_mode(0o700)).unwrap();
    let f2 = f.file(dir2.join("secret"), "ok");
    let i2 = measured(&f, &f2, Scope::Clean);
    let r2 = ops::remove_items(&f.env, "m700", "clean", &[i2], Mode::Recoverable, &ctl());
    fs::remove_dir(&dir2).unwrap();
    let u2 = ops::undo(&f.env, r2.ids[0], &ctl());
    assert_eq!(u2.done, 1);
    assert_eq!(fs::metadata(&dir2).unwrap().st_mode() & 0o777, 0o700);
}

#[test]
fn locked_hard_link_is_not_unlocked_and_nothing_is_erased_by_half() {
    let f = Fx::new();
    let keep = f.h("Documents/locked-original");
    let cache = f.env.h("Library/Caches/hardlink-copy");
    fs::create_dir_all(cache.parent().unwrap()).unwrap();
    fs::hard_link(&keep, &cache).unwrap();
    let ck = fsutil::cstr(&keep).unwrap();
    // SAFETY: valid C string.
    assert_eq!(unsafe { libc::chflags(ck.as_ptr(), libc::UF_IMMUTABLE) }, 0);
    let item = measured(&f, &cache, Scope::Clean);
    let r = ops::remove_items(&f.env, "hl", "clean", &[item], Mode::Erase, &ctl());
    assert_eq!(r.done, 0);
    assert!(!r.failed.is_empty());
    assert_eq!(
        fs::symlink_metadata(&keep).unwrap().st_flags() & libc::UF_IMMUTABLE,
        libc::UF_IMMUTABLE,
        "surviving hard link must keep UF_IMMUTABLE"
    );
    // Clean up UF_IMMUTABLE so Fx drop succeeds.
    // SAFETY: valid C string.
    assert_eq!(unsafe { libc::chflags(ck.as_ptr(), 0) }, 0);

    // Nothing goes when something inside must stay: directory contains `a` and `b`, where `b` is locked with a hard link outside.
    let tree = f.env.h("Library/Caches/partial-tree");
    let a = f.file(tree.join("a"), "1");
    let b = f.file(tree.join("b"), "2");
    let outside = f.env.h("Documents/outside-b");
    fs::hard_link(&b, &outside).unwrap();
    let cb = fsutil::cstr(&b).unwrap();
    // SAFETY: valid C string.
    assert_eq!(unsafe { libc::chflags(cb.as_ptr(), libc::UF_IMMUTABLE) }, 0);
    let t_item = measured(&f, &tree, Scope::Clean);
    let rt = ops::remove_items(&f.env, "pt", "clean", &[t_item], Mode::Erase, &ctl());
    assert_eq!(rt.done, 0);
    assert!(!rt.failed.is_empty());
    let op = journal::load(&f.env, rt.ids[0]).unwrap();
    assert_eq!(op.records[0].outcome().0, "Kept");
    assert!(a.exists() && b.exists());
    // SAFETY: valid C string.
    assert_eq!(unsafe { libc::chflags(cb.as_ptr(), 0) }, 0);
}

#[test]
fn cancel_stops_lead_app_and_undo_reports_cancelled() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let app_item = measured(&f, &app, Scope::Uninstall);
    let stop = ctl();
    stop.stop();
    let r = ops::execute(
        &f.env,
        ops::Work {
            title: "Uninstall Foo".into(),
            kind: "uninstall",
            mode: Mode::Recoverable,
            app: None,
            items: vec![app_item],
            extra: vec![],
            lead: true,
            keep_groups: vec![],
            extra_meta: vec![],
        },
        &stop,
    );
    assert!(r.cancelled && r.done == 0);
    assert!(app.exists());

    let p = f.h("Library/Caches/undo-cancel");
    let i = measured(&f, &p, Scope::Clean);
    let rm = ops::remove_items(&f.env, "c", "clean", &[i], Mode::Recoverable, &ctl());
    assert_eq!(rm.done, 1);
    let u_stop = ctl();
    u_stop.stop();
    let u = ops::undo(&f.env, rm.ids[0], &u_stop);
    assert!(u.cancelled && u.done == 0);
    assert!(!p.exists());
}

#[test]
fn forget_and_uninstall_respect_lock_and_privacy_runs_after_files() {
    let f = Fx::new();
    let p = f.h("Library/Caches/keep-log");
    let i = measured(&f, &p, Scope::Clean);
    let r = ops::remove_items(&f.env, "c", "clean", &[i], Mode::Recoverable, &ctl());
    let lock = journal::Lock::take(&f.env).unwrap();
    assert!(journal::forget(&f.env, r.ids[0]).is_err());
    assert!(ops::forget(&f.env, r.ids[0]).is_err());
    assert!(ops::drop_vault(&f.env, None).is_err());

    let app = f.app("Bar", "com.acme.Bar");
    let plan = uninstall::plan(&f.env, &app, &ctl()).unwrap();
    let out = uninstall::run(&f.env, &[plan], Mode::Recoverable, false, &ctl());
    assert_eq!(out.report.done, 0);
    assert!(app.exists());
    drop(lock);
    assert!(ops::forget(&f.env, r.ids[0]).is_ok());

    // Blocked plist must not run paired Step::Unload.
    let plist = f.file(
        f.env.h("Library/LaunchAgents/com.acme.blocked.plist"),
        r#"<?xml version="1.0"?><plist version="1.0"><dict><key>Label</key><string>com.acme.blocked</string><key>ProgramArguments</key><array><string>/usr/bin/true</string></array></dict></plist>"#,
    );
    crate::settings::Settings::update(&f.env, |s| s.exclusions.push(plist.clone())).unwrap();
    let entry = startup::Entry {
        kind: startup::Kind::Agent,
        name: "Blocked".into(),
        label: "com.acme.blocked".into(),
        plist: Some(plist.clone()),
        program: Some("/usr/bin/true".into()),
        system: false,
        loaded: true,
        enabled: true,
        broken: None,
        owner: None,
        running: false,
        state_note: None,
    };
    let sr = startup::remove(&f.env, &entry, Mode::Recoverable);
    assert_eq!(sr.done, 0);
    assert!(plist.exists());

    // Login item without a target path must refuse instead of deleting outside history.
    let orphan_login = startup::Entry {
        kind: startup::Kind::LoginItem,
        name: "Mystery".into(),
        label: "Mystery".into(),
        plist: None,
        program: None,
        system: false,
        loaded: false,
        enabled: true,
        broken: Some("missing app".into()),
        owner: None,
        running: false,
        state_note: None,
    };
    let lr = startup::remove(&f.env, &orphan_login, Mode::Recoverable);
    assert_eq!(lr.done, 0);
    assert!(!lr.failed.is_empty());
}

/// Moves a data folder to the Trash and returns where it is now.
fn trashed_folder(f: &Fx, dir: &std::path::Path) -> (u64, std::path::PathBuf) {
    let i = measured(f, dir, Scope::Clean);
    let r = ops::remove_items(&f.env, "t", "clean", &[i], Mode::Recoverable, &ctl());
    assert!(r.done == 1 && r.failed.is_empty(), "{r:?}");
    let op = journal::load(&f.env, r.ids[0]).unwrap();
    let Step::Move { to, .. } = &op.records[0].step else {
        panic!("expected move");
    };
    (r.ids[0], to.clone())
}

#[test]
fn a_folder_comes_back_even_when_the_finder_wrote_into_it() {
    let f = Fx::new();
    let dir = f.env.h("Library/Caches/folder");
    let data = f.file(dir.join("sub/data"), "original");
    // Nothing touched it: nothing to say.
    let (id, _) = trashed_folder(&f, &dir);
    let u = ops::undo(&f.env, id, &ctl());
    assert!(
        u.done == 1 && u.failed.is_empty() && u.notes.is_empty(),
        "{u:?}"
    );
    // Opening the folder in the Trash leaves a .DS_Store. That changes no file of the user.
    let (id, trash) = trashed_folder(&f, &dir);
    fs::write(trash.join(".DS_Store"), "x").unwrap();
    fs::write(trash.join("sub/.DS_Store"), "x").unwrap();
    let u = ops::undo(&f.env, id, &ctl());
    assert!(
        u.done == 1 && u.failed.is_empty() && u.notes.is_empty(),
        "{u:?}"
    );
    assert_eq!(fs::read(&data).unwrap(), b"original");
}

#[test]
fn undo_says_which_files_changed_inside_a_trashed_folder() {
    type Change = fn(&std::path::Path);
    let changes: [(&str, Change); 4] = [
        ("same size", |t| {
            fs::write(t.join("sub/data"), "ORIGINAL").unwrap()
        }),
        ("saved as a new file", |t| {
            fs::write(t.join("sub/new"), "x").unwrap();
            fs::rename(t.join("sub/new"), t.join("sub/data")).unwrap();
        }),
        ("deleted", |t| fs::remove_file(t.join("sub/data")).unwrap()),
        ("permissions", |t| {
            fs::set_permissions(t.join("sub/data"), fs::Permissions::from_mode(0o600)).unwrap()
        }),
    ];
    for (name, change) in changes {
        let f = Fx::new();
        let dir = f.env.h("Library/Caches/folder");
        let data = f.file(dir.join("sub/data"), "original");
        let other = f.file(dir.join("other"), "untouched");
        fs::set_permissions(&data, fs::Permissions::from_mode(0o644)).unwrap();
        let (id, trash) = trashed_folder(&f, &dir);
        change(&trash);
        let u = ops::undo(&f.env, id, &ctl());
        assert!(u.done == 1 && u.failed.is_empty(), "{name}: {u:?}");
        assert_eq!(u.notes.len(), 1, "{name}: {u:?}");
        assert!(!u.notes[0].why.contains("other"), "{name}: {u:?}");
        assert_eq!(fs::read(&other).unwrap(), b"untouched");
    }
}
