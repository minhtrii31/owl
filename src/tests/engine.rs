//! Finding, removing, verifying and undoing, on the fake Mac.
use super::fx::{Fx, state};
use crate::elevate::Session;
use crate::find::{self, Verdict};
use crate::fsutil::{self, Ctl, FileId, name};
use crate::helper::{Answer, Ask, Root, RootItem};
use crate::identity::{Identity, Other};
use crate::item::{Certainty, Item};
use crate::journal::{self, Ending, Head, Log, Mode, State, Step};
use crate::safety::Scope;
use crate::uninstall::{self, Plan};
use crate::{clean, disk, ops, purge, selfremove, startup, trace};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

fn ctl() -> Ctl {
    Ctl::default()
}

/// An app with a trace in every kind of place.
fn full(f: &Fx) -> (PathBuf, Vec<PathBuf>) {
    let app = f.app("Foo", "com.acme.Foo");
    f.file(
        app.join("Contents/Library/LoginItems/FooHelper.app/Contents/Info.plist"),
        &super::fx::info("FooHelper", "com.acme.Foo.helper"),
    );
    let id = "com.acme.Foo";
    let mut v: Vec<PathBuf> = [
        "Library/Application Support/com.acme.Foo/db",
        "Library/Caches/com.acme.Foo/c",
        "Library/Caches/com.acme.Foo.helper/c",
        "Library/HTTPStorages/com.acme.Foo/h",
        "Library/WebKit/com.acme.Foo/w",
        "Library/Containers/com.acme.Foo.helper/Data/x",
        "Library/Group Containers/ABCDE12345.com.acme.Foo/x",
        "Library/Application Scripts/com.acme.Foo/x",
        "Library/Saved Application State/com.acme.Foo.savedState/x",
        "Library/Logs/com.acme.Foo/log",
    ]
    .iter()
    .map(|p| f.h(p).parent().unwrap().to_path_buf())
    .collect();
    v.push(f.env.h("Library/Containers/com.acme.Foo.helper"));
    v.retain(|p| !p.ends_with("Data"));
    v.extend([
        f.h("Library/Preferences/com.acme.Foo.plist"),
        f.h("Library/Preferences/ByHost/com.acme.Foo.12345678-1234-1234-1234-123456789ABC.plist"),
        f.h("Library/Cookies/com.acme.Foo.binarycookies"),
    ]);
    v.push(f.job(
        f.env.h("Library/LaunchAgents/com.acme.Foo.agent.plist"),
        "com.acme.Foo.agent",
        &app.join("Contents/MacOS/Foo"),
    ));
    v.push(f.job(
        f.env.s("Library/LaunchDaemons/com.acme.Foo.helper.plist"),
        "com.acme.Foo.helper",
        Path::new("/Library/PrivilegedHelperTools/com.acme.Foo.helper"),
    ));
    v.push(f.s("Library/PrivilegedHelperTools/com.acme.Foo.helper"));
    v.push(
        f.s("private/var/folders/zz/owlsandbox/C/com.acme.Foo/x")
            .parent()
            .unwrap()
            .into(),
    );
    symlink(app.join("Contents/MacOS/Foo"), f.env.s("usr/local/bin/foo")).unwrap();
    v.push(f.env.s("usr/local/bin/foo"));
    // An installer receipt with a file nothing else would find.
    f.file(
        f.env.s("private/var/db/receipts/com.acme.pkg.plist"),
        "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>PackageIdentifier</key><string>com.acme.pkg</string><key>InstallPrefixPath</key><string>/</string></dict></plist>",
    );
    f.file(f.env.s("private/var/db/receipts/com.acme.pkg.bom"), "./Applications\n./Applications/Foo.app\n./Library\n./Library/Fonts\n./Library/Fonts/AcmeSans.ttf\n./usr/local/bin/../../../etc/passwd\n");
    v.push(f.s("Library/Fonts/AcmeSans.ttf"));
    v.push(f.env.s("private/var/db/receipts/com.acme.pkg.plist"));
    v.push(f.env.s("private/var/db/receipts/com.acme.pkg.bom"));
    let _ = id;
    (app, v)
}

fn plan(f: &Fx, app: &Path) -> Plan {
    uninstall::plan(&f.env, app, &ctl()).unwrap()
}

fn find<'a>(p: &'a Plan, path: &Path) -> Option<&'a Item> {
    p.items.iter().find(|i| i.path == path)
}

#[test]
fn finds_everything_with_exact_evidence_preselected() {
    let f = Fx::new();
    let (app, all) = full(&f);
    let p = plan(&f, &app);
    assert_eq!(p.items[0].path, app);
    for t in &all {
        let i = find(&p, t).unwrap_or_else(|| panic!("missed {}", t.display()));
        assert!(
            i.active(),
            "{} not selected: {:?} {}",
            t.display(),
            i.blocked,
            i.why
        );
        assert!(!i.why.is_empty());
    }
    assert!(
        p.items
            .iter()
            .all(|i| all.contains(&i.path) || i.path == app),
        "{:?}",
        p.items
            .iter()
            .map(|i| &i.path)
            .filter(|p| !all.contains(p))
            .collect::<Vec<_>>()
    );
}

#[test]
fn names_alone_are_only_shown() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let weak = f
        .h("Library/Application Support/Foo/x")
        .parent()
        .unwrap()
        .to_path_buf();
    let docs = f
        .h("Documents/Foo/thesis.txt")
        .parent()
        .unwrap()
        .to_path_buf();
    let hidden = f.h(".foo/config").parent().unwrap().to_path_buf();
    f.h("Library/Application Support/Foobar/x");
    f.h("Library/Preferences/com.acme.Foobar.plist");
    let p = plan(&f, &app);
    for w in [&weak, &hidden] {
        assert!(
            find(&p, w).is_some_and(|i| !i.selected && i.certainty != Certainty::Certain),
            "{}",
            w.display()
        );
    }
    assert!(find(&p, &docs).is_some_and(|i| i.document && !i.selected));
    assert!(
        !p.items
            .iter()
            .any(|i| i.path.to_string_lossy().contains("oobar")),
        "a longer name is another app"
    );
}

#[test]
fn siblings_keep_what_they_share() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    f.app("Foo Pro", "com.acme.Foo.pro");
    let theirs = f.h("Library/Preferences/com.acme.Foo.pro.plist");
    let ours = f.h("Library/Preferences/com.acme.Foo.plist");
    let p = plan(&f, &app);
    assert!(find(&p, &ours).is_some_and(Item::active));
    let t = find(&p, &theirs).expect("shown with the reason");
    assert!(t.blocked.as_ref().is_some_and(|b| b.contains("Foo Pro")) && !t.selected);
    // Leaving together, neither protects the other.
    let ps =
        uninstall::plan_many(&f.env, &[app, f.env.s("Applications/Foo Pro.app")], &ctl()).unwrap();
    assert!(
        ps.iter()
            .flat_map(|p| &p.items)
            .any(|i| i.path == theirs && i.active())
    );
    assert_eq!(
        ps.iter()
            .flat_map(|p| &p.items)
            .filter(|i| i.path == theirs)
            .count(),
        1
    );
}

#[test]
fn evidence_rules() {
    let id = Identity {
        ids: vec!["com.acme.foo".into(), "com.acme.foo.helper".into()],
        names: vec!["foo".into()],
        team: Some("ABCDE12345".into()),
        groups: vec!["ABCDE12345.shared".into()],
        ..Default::default()
    };
    let none: [Other; 0] = [];
    let certain = |n: &str| {
        matches!(
            find::judge(n, &id, &none),
            Some(Verdict::Mine(Certainty::Certain, _))
        )
    };
    for n in [
        "com.acme.Foo",
        "com.acme.foo.plist",
        "com.acme.foo.helper.savedState",
        "ABCDE12345.com.acme.foo",
        "group.com.acme.foo",
        "ABCDE12345.shared",
        "com.acme.foo.12345678-1234-1234-1234-123456789ABC.plist",
    ] {
        assert!(certain(n), "{n}");
    }
    assert!(matches!(
        find::judge("ABCDE12345.other", &id, &none),
        Some(Verdict::Mine(Certainty::Likely, _))
    ));
    assert!(matches!(
        find::judge("Foo", &id, &none),
        Some(Verdict::Mine(Certainty::Possible, _))
    ));
    for n in [
        "com.acme.foobar",
        "com.acme",
        "acme",
        "foobar",
        "com.other.foo",
        "com.apple.foo",
    ] {
        assert_eq!(find::judge(n, &id, &none), None, "{n}");
    }
    let sib = [Other {
        name: "Bar".into(),
        id: "com.acme.bar".into(),
        ids: vec!["com.acme.bar".into(), "com.acme.foo.helper".into()],
        team: Some("ABCDE12345".into()),
        groups: vec!["ABCDE12345.shared".into()],
        ..Default::default()
    }];
    for n in [
        "ABCDE12345.shared",
        "ABCDE12345.other",
        "com.acme.foo.helper",
    ] {
        assert!(
            matches!(find::judge(n, &id, &sib), Some(Verdict::Shared(_))),
            "{n}"
        );
    }
    assert!(matches!(
        find::judge("com.acme.foo", &id, &sib),
        Some(Verdict::Mine(Certainty::Certain, _))
    ));
}

#[test]
fn recoverable_uninstall_and_exact_undo() {
    let f = Fx::new();
    let (app, all) = full(&f);
    // Metadata an undo has to bring back.
    let pref = f.env.h("Library/Preferences/com.acme.Foo.plist");
    fs::set_permissions(&pref, fs::Permissions::from_mode(0o640)).unwrap();
    assert!(
        std::process::Command::new("/usr/bin/xattr")
            .args(["-w", "local.owl.test", "kept"])
            .arg(&pref)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        std::process::Command::new("/usr/bin/touch")
            .args(["-t", "202001020304.05"])
            .arg(&pref)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        std::process::Command::new("/bin/chmod")
            .args(["+a", "everyone allow read"])
            .arg(f.env.h("Library/Logs/com.acme.Foo"))
            .status()
            .unwrap()
            .success()
    );
    let real = |f: &Fx| -> Vec<String> {
        state(&f.env.root)
            .into_iter()
            .filter(|l| {
                !l.starts_with("OwlData") && !l.contains("/.Trash") && !l.contains("Owl Vault")
            })
            .collect()
    };
    let before = real(&f);
    let inode = fs::metadata(&pref).unwrap().ino();

    let p = plan(&f, &app);
    let o = uninstall::run(&f.env, &[p], Mode::Recoverable, false, &ctl());
    assert!(o.report.failed.is_empty(), "{:?}", o.report.failed);
    assert!(!app.exists());
    assert!(all.iter().all(|p| !fsutil::exists(p)));
    assert_eq!(
        o.residue[0].1.left.len() + o.residue[0].1.unchecked.len(),
        0,
        "{:?}",
        o.residue
    );
    assert_eq!(o.residue[0].1.verdict("Foo"), "Nothing of Foo is left.");
    // A check that shares no code with Owl.
    let out = std::process::Command::new("/usr/bin/find")
        .arg(&f.env.root)
        .args([
            "-iname",
            "*acme*",
            "-not",
            "-path",
            "*/OwlData/*",
            "-not",
            "-path",
            "*/.Trash/*",
            "-not",
            "-path",
            "*Owl Vault*",
        ])
        .output()
        .unwrap();
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    let u = ops::undo(&f.env, o.report.ids[0], &ctl());
    assert!(u.failed.is_empty(), "{:?}", u.failed);
    let after = real(&f);
    let diff: Vec<_> = before
        .iter()
        .filter(|l| !after.contains(l))
        .chain(after.iter().filter(|l| !before.contains(l)))
        .collect();
    // The Trash and Launch folders themselves may be new.
    assert!(diff.iter().all(|l| l.contains(".Trash")), "{diff:#?}");
    assert_eq!(fs::metadata(&pref).unwrap().ino(), inode);
    assert_eq!(fsutil::xattr(&pref, "local.owl.test").unwrap(), b"kept");
    assert!(!journal::load(&f.env, o.report.ids[0]).unwrap().can_undo());
}

#[test]
fn erase_leaves_no_copies() {
    let f = Fx::new();
    let (app, all) = full(&f);
    let o = uninstall::run(&f.env, &[plan(&f, &app)], Mode::Erase, false, &ctl());
    assert!(o.report.failed.is_empty(), "{:?}", o.report.failed);
    assert!(all.iter().chain([&app]).all(|p| !fsutil::exists(p)));
    assert!(fsutil::list(&f.env.h(".Trash")).is_empty());
    assert!(!ops::has_vault(&f.env));
    let left = std::process::Command::new("/usr/bin/find")
        .arg(&f.env.root)
        .args(["-name", ".owl-*"])
        .output()
        .unwrap();
    assert!(left.stdout.is_empty());
    assert_eq!(ops::undo(&f.env, o.report.ids[0], &ctl()).done, 0);
}

#[test]
fn undo_never_overwrites() {
    let f = Fx::new();
    let p = f.h("Library/Caches/com.acme.Foo");
    let mut i = Item::new(p.clone(), "Cache", "t", Scope::Clean);
    crate::item::measure(&f.env, std::slice::from_mut(&mut i), &ctl());
    i.selected = true;
    let r = ops::remove_items(&f.env, "t", "clean", &[i], Mode::Recoverable, &ctl());
    fs::write(&p, "newer").unwrap();
    let u = ops::undo(&f.env, r.ids[0], &ctl());
    assert_eq!((u.done, u.failed.len()), (0, 1));
    assert_eq!(fs::read_to_string(&p).unwrap(), "newer");
    // Still possible later, once the place is free.
    fs::remove_file(&p).unwrap();
    assert_eq!(ops::undo(&f.env, r.ids[0], &ctl()).done, 1);
    assert_eq!(fs::read_to_string(&p).unwrap(), "data");
}

#[test]
fn verify_is_honest() {
    let f = Fx::new();
    let (app, _) = full(&f);
    let mut p = plan(&f, &app);
    // One item the user keeps, one that comes back, one place that cannot be read.
    let kept = f.env.h("Library/Preferences/com.acme.Foo.plist");
    p.items
        .iter_mut()
        .find(|i| i.path == kept)
        .unwrap()
        .selected = false;
    let closed = f.env.h("Library/Internet Plug-Ins");
    fs::create_dir_all(&closed).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    let o = uninstall::run(&f.env, &[p.clone()], Mode::Recoverable, false, &ctl());
    let r = &o.residue[0].1;
    assert_eq!(r.left.len(), 1, "{r:?}");
    assert!(r.left[0].why.contains("did not select"));
    assert!(
        r.unchecked
            .iter()
            .any(|u| u.what.contains("Internet Plug-Ins")),
        "{r:?}"
    );
    assert!(!r.verdict("Foo").starts_with("Nothing"));
    f.h("Library/Caches/com.acme.Foo/again");
    let r = uninstall::verify(&f.env, &p, &[&p], &o.report);
    assert!(
        r.left.iter().any(|l| l.why.contains("created again")),
        "{r:?}"
    );
}

#[test]
fn reset_keeps_the_app() {
    let f = Fx::new();
    let (app, _) = full(&f);
    let p = uninstall::plan_reset(&f.env, &app, &ctl()).unwrap();
    let o = uninstall::run(&f.env, &[p], Mode::Recoverable, false, &ctl());
    assert!(o.report.failed.is_empty(), "{:?}", o.report.failed);
    assert!(app.exists());
    assert!(!f.env.h("Library/Preferences/com.acme.Foo.plist").exists());
    assert!(
        f.env
            .s("Library/PrivilegedHelperTools/com.acme.Foo.helper")
            .exists()
    );
    assert!(
        f.env
            .h("Library/LaunchAgents/com.acme.Foo.agent.plist")
            .exists()
    );
}

#[test]
fn apple_and_owl_are_refused() {
    let f = Fx::new();
    let a = f.app("Safari", "com.apple.Safari");
    assert!(
        uninstall::plan(&f.env, &a, &ctl())
            .unwrap_err()
            .contains("part of macOS")
    );
    let owl = f.app("Owl", crate::selfremove::BUNDLE_ID);
    assert!(uninstall::plan(&f.env, &owl, &ctl()).is_err());
    let dup = f.app("OwlCopy", crate::selfremove::BUNDLE_ID);
    assert!(uninstall::plan(&f.env, &dup, &ctl()).is_err());
    // An unrelated app that only happens to share the name is still plannable.
    let other = f.app("Owl", "com.other.different");
    assert!(uninstall::plan(&f.env, &other, &ctl()).is_ok());
}

// ---- interruption ----

#[test]
fn a_crash_midway_can_be_undone() {
    let f = Fx::new();
    let (a, b) = (f.h("Library/Caches/a"), f.h("Library/Caches/b"));
    let trash = f.env.h(".Trash");
    fs::create_dir_all(&trash).unwrap();
    let head = Head {
        id: 5,
        title: "t".into(),
        kind: "clean".into(),
        mode: Mode::Recoverable,
        app: None,
    };
    let st = |p: &Path| Step::Move {
        from: p.into(),
        to: trash.join(name(p)),
        id: FileId::of(p).unwrap(),
        size: 1,
        root: false,
    };
    let log = Log::begin(&f.env, &head, &[st(&a), st(&b)]).unwrap();
    // Power is lost after the first file moved but before it was noted, with half a line written.
    fs::rename(&a, trash.join("a")).unwrap();
    drop(log);
    use std::io::Write;
    fs::OpenOptions::new()
        .append(true)
        .open(f.env.data.join("history/5.jsonl"))
        .unwrap()
        .write_all(b"{\"Done\":{\"n\"")
        .unwrap();
    let r = journal::recover(&f.env);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].ending, Some(Ending::Interrupted));
    assert_eq!(r[0].records[0].state, State::Done);
    assert!(matches!(r[0].records[1].state, State::Failed(_)));
    assert!(journal::recover(&f.env).is_empty());
    let u = ops::undo(&f.env, 5, &ctl());
    assert_eq!((u.done, u.failed.len()), (1, 0));
    assert!(a.exists() && b.exists());
}

#[test]
fn a_half_erased_folder_becomes_visible_again() {
    let f = Fx::new();
    let a = f.h("Library/Caches/a/x").parent().unwrap().to_path_buf();
    let id = FileId::of(&a).unwrap();
    let head = Head {
        id: 6,
        title: "t".into(),
        kind: "clean".into(),
        mode: Mode::Erase,
        app: None,
    };
    drop(
        Log::begin(
            &f.env,
            &head,
            &[Step::Erase {
                path: a.clone(),
                id,
                size: 1,
                root: false,
            }],
        )
        .unwrap(),
    );
    fs::rename(&a, f.env.h("Library/Caches/.owl-erase-1-2-3")).unwrap();
    let r = journal::recover(&f.env);
    assert!(matches!(r[0].records[0].state, State::Failed(_)));
    assert!(a.exists());
}

#[test]
fn cancel_and_failures_leave_a_true_history() {
    let f = Fx::new();
    let mut items: Vec<Item> = (0..5)
        .map(|n| {
            let mut i = Item::new(
                f.h(&format!("Library/Caches/{n}")),
                "Cache",
                "t",
                Scope::Clean,
            );
            i.selected = true;
            i
        })
        .collect();
    crate::item::measure(&f.env, &mut items, &ctl());
    items.iter_mut().for_each(|i| i.selected = true);
    let c = ctl();
    c.stop();
    let r = ops::remove_items(&f.env, "t", "clean", &items, Mode::Recoverable, &c);
    assert!(r.cancelled && r.done == 0);
    assert!(items.iter().all(|i| i.path.exists()));
    let op = journal::load(&f.env, r.ids[0]).unwrap();
    assert_eq!(op.ending, Some(Ending::Cancelled));
    assert!(
        op.records
            .iter()
            .all(|r| matches!(r.state, State::Failed(_)))
    );
    // When the history cannot be written, nothing may be removed.
    fs::set_permissions(
        f.env.data.join("history"),
        fs::Permissions::from_mode(0o500),
    )
    .unwrap();
    let r = ops::remove_items(&f.env, "t", "clean", &items, Mode::Recoverable, &ctl());
    assert_eq!(r.done, 0);
    assert!(items.iter().all(|i| i.path.exists()));
    fs::set_permissions(
        f.env.data.join("history"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    // Only one operation at a time.
    let lock = journal::Lock::take(&f.env).unwrap();
    assert_eq!(
        ops::remove_items(&f.env, "t", "clean", &items, Mode::Recoverable, &ctl()).done,
        0
    );
    drop(lock);
    assert_eq!(
        ops::remove_items(&f.env, "t", "clean", &items, Mode::Recoverable, &ctl()).done,
        5
    );
}

// ---- the privileged helper ----

type Answers = (Vec<(usize, bool, String)>, Result<(), String>);

fn ask(r: &Root, a: Ask) -> Answers {
    let (mut v, mut end) = (vec![], Err("none".into()));
    r.handle(a, &mut |x| match x {
        Answer::Item { n, ok, why, .. } => v.push((n, ok, why)),
        Answer::End { ok, why } => end = if ok { Ok(()) } else { Err(why) },
        Answer::Hello { .. } => {}
    });
    (v, end)
}

#[test]
fn an_app_may_name_a_program_deeper_inside_but_not_outside() {
    let f = Fx::new();
    let app = f.app("Game", "com.game.app");
    let info = app.join("Contents/Info.plist");
    let deep = f.file(
        app.join("Contents/LoL/Client.app/Contents/MacOS/Client"),
        "x",
    );
    let set = |exec: &str| {
        let mut d = plist::Value::from_file(&info).unwrap();
        d.as_dictionary_mut()
            .unwrap()
            .insert("CFBundleExecutable".into(), exec.into());
        d.to_file_xml(&info).unwrap();
    };
    set("LoL/Client.app/Contents/MacOS/Client");
    assert!(deep.exists() && crate::identity::app_at(&app).is_some());
    let (others, unread) = crate::identity::others_checked(&f.env, &[]);
    assert!(others.iter().any(|o| o.id == "com.game.app") && unread.is_empty());
    f.s("outside");
    for bad in ["../../../../outside", "/bin/ls", "..", ""] {
        set(bad);
        assert!(crate::identity::app_at(&app).is_none(), "{bad}");
    }
}

/// What the app sends along: everything it saw in there.
fn version(p: &Path) -> String {
    crate::fdops::Spot::exact(p)
        .and_then(|s| crate::tree::Tree::read(&s, &|| false))
        .map_or(String::new(), |t| t.digest())
}

#[test]
fn the_helper_takes_only_the_version_that_was_approved() {
    type Change = fn(&Path);
    let changes: [(&str, Change); 5] = [
        ("content", |d| fs::write(d.join("sub/x"), "DATA").unwrap()),
        ("a new file", |d| {
            fs::write(d.join("sub/new"), "mine").unwrap()
        }),
        ("a missing file", |d| {
            fs::remove_file(d.join("sub/x")).unwrap()
        }),
        ("another name", |d| {
            fs::rename(d.join("sub/x"), d.join("sub/y")).unwrap()
        }),
        ("permissions", |d| {
            fs::set_permissions(d.join("sub/x"), fs::Permissions::from_mode(0o600)).unwrap()
        }),
    ];
    for (name, change) in changes {
        for keep in [true, false] {
            let f = Fx::new();
            let d = f.env.s("Library/Application Support/com.acme.Foo");
            f.file(d.join("sub/x"), "data");
            let item = RootItem {
                n: 0,
                path: d.clone(),
                id: FileId::of(&d).unwrap(),
                scope: Scope::Uninstall,
                version: version(&d),
            };
            change(&d);
            let after = version(&d);
            let r = Root::new(f.env.clone());
            let go = |items| Ask::Remove {
                batch: 1,
                keep,
                jobs: vec![],
                items,
            };
            let (v, e) = ask(&r, go(vec![item.clone()]));
            assert!(e.is_ok() && !v[0].1, "{name}: {v:?} {e:?}");
            assert_eq!(version(&d), after, "{name}: it must stay as it is");
            // A refusal leaves no vault that would claim to hold something.
            assert!(!f.env.s(crate::helper::VAULT).exists(), "{name}");
            // What was looked at again goes, and comes back whole.
            let item = RootItem {
                version: after,
                ..item
            };
            let (v, e) = ask(&r, go(vec![item]));
            assert!(e.is_ok() && v[0].1 && !d.exists(), "{name}: {v:?} {e:?}");
            if keep {
                assert!(ask(&r, Ask::Restore { batch: 1 }).1.is_ok());
                assert!(d.join("sub").exists(), "{name}");
            }
        }
    }
}

#[test]
fn a_system_service_is_left_alone_when_its_file_stays() {
    let f = Fx::new();
    let plist = f.job(
        f.env.s("Library/LaunchDaemons/com.acme.x.plist"),
        "com.acme.x",
        Path::new("/x"),
    );
    let item = |version| RootItem {
        n: 0,
        path: plist.clone(),
        id: FileId::of(&plist).unwrap(),
        scope: Scope::Uninstall,
        version,
    };
    let job = crate::helper::RootJob {
        n: 1,
        label: "com.acme.x".into(),
        plist: plist.clone(),
    };
    let go = |items| Ask::Remove {
        batch: 1,
        keep: true,
        jobs: vec![job.clone()],
        items,
    };
    let r = Root::new(f.env.clone());
    let (v, _) = ask(&r, go(vec![item("another version".into())]));
    assert!(v.len() == 2 && v.iter().all(|x| !x.1), "{v:?}");
    assert!(plist.exists() && !f.env.s(crate::helper::VAULT).exists());
    let (v, _) = ask(&r, go(vec![item(version(&plist))]));
    assert!(v.len() == 2 && v.iter().all(|x| x.1), "{v:?}");
    assert!(!plist.exists());
    let (v, e) = ask(&r, Ask::Restore { batch: 1 });
    assert!(
        e.is_ok() && v.iter().all(|x| x.1) && plist.exists(),
        "{v:?}"
    );
}

#[test]
fn the_helper_trusts_nobody() {
    let f = Fx::new();
    let r = Root::new(f.env.clone());
    let it = |n, p: &Path, scope| RootItem {
        n,
        path: p.into(),
        id: FileId::of(p).unwrap_or(FileId { dev: 1, ino: 1 }),
        scope,
        version: version(p),
    };
    let good = f.s("Library/PrivilegedHelperTools/com.acme.Foo");
    let sys = f.s("System/Library/x");
    let other = f.s("Users/other/Documents/x");
    let etc = f.s("private/etc/hosts");
    let movie = f.h("Movies/x.mov");
    let mut wrong = it(5, &good, Scope::Uninstall);
    wrong.id.ino += 1;
    symlink(
        f.env.s("private/etc"),
        f.env.s("Library/PrivilegedHelperTools/link"),
    )
    .unwrap();
    let through = f.env.s("Library/PrivilegedHelperTools/link/hosts");
    let secrets = f.s("Library/Application Support/com.acme.Foo/team.kdbx");
    let items = vec![
        it(7, secrets.parent().unwrap(), Scope::Uninstall),
        it(0, &sys, Scope::Uninstall),
        it(1, &other, Scope::Uninstall),
        it(2, &etc, Scope::Uninstall),
        it(3, &movie, Scope::Manual),
        it(4, &through, Scope::Uninstall),
        wrong,
        it(6, &good, Scope::Own),
    ];
    for keep in [true, false] {
        let (v, _) = ask(
            &r,
            Ask::Remove {
                batch: 9,
                keep,
                jobs: vec![],
                items: items.clone(),
            },
        );
        assert_eq!(v.len(), 8);
        assert!(v.iter().all(|x| !x.1), "{v:?}");
    }
    for p in [&good, &sys, &other, &etc, &movie, &secrets] {
        assert!(p.exists());
    }
    // A job whose label does not match its file cannot be used to stop another service.
    let j = f.job(
        f.env.s("Library/LaunchDaemons/com.acme.x.plist"),
        "com.acme.x",
        Path::new("/x"),
    );
    for label in ["com.apple.logd", "com.acme.y"] {
        let (_, end) = ask(
            &r,
            Ask::Disable {
                job: crate::helper::RootJob {
                    n: 0,
                    label: label.into(),
                    plist: j.clone(),
                },
            },
        );
        assert!(end.is_err());
    }
}

/// Someone controls the connection to the helper and tries to get a file of theirs "restored"
/// into a place only root can write.
#[test]
fn the_vault_cannot_be_tricked() {
    let f = Fx::new();
    let (good, mine) = (
        f.s("Library/PrivilegedHelperTools/com.acme.Foo"),
        f.h("Library/Caches/com.evil.x/payload"),
    );
    let (good_id, mine_id) = (FileId::of(&good).unwrap(), FileId::of(&mine).unwrap());
    let one = |batch, n, p: &Path, id| Ask::Remove {
        batch,
        keep: true,
        jobs: vec![],
        items: vec![RootItem {
            n,
            path: p.into(),
            id,
            scope: Scope::Uninstall,
            version: version(p),
        }],
    };
    let r = Root::new(f.env.clone());
    // Their file enters the vault, then the index is to say it came from the protected place.
    let parent = mine.parent().unwrap();
    let parent_id = FileId::of(parent).unwrap();
    assert!(ask(&r, one(1, 0, parent, parent_id)).0[0].1);
    for n in [0, 1] {
        assert!(!ask(&r, one(1, n, &good, parent_id)).0[0].1);
        assert!(!ask(&r, one(1, n, &good, mine_id)).0[0].1);
    }
    assert!(!ask(&r, one(1, 0, &good, good_id)).0[0].1, "a used number");
    let index = f.env.s(crate::helper::VAULT).join("1/index.jsonl");
    assert_eq!(fs::read_to_string(&index).unwrap().lines().count(), 1);
    // Another session cannot add to it.
    let later = Root::new(f.env.clone());
    assert!(ask(&later, one(1, 5, &good, good_id)).1.is_err());
    assert!(good.exists());

    // A vault that others could have written to is not believed, nor deleted.
    let vault = f.env.s(crate::helper::VAULT);
    let mode = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
    for p in [vault.clone(), vault.join("1"), index.clone()] {
        let was = fs::metadata(&p).unwrap().mode() & 0o777;
        mode(&p, was | 0o020);
        assert!(ask(&r, Ask::Restore { batch: 1 }).1.is_err(), "{p:?}");
        mode(&p, was);
    }
    mode(&vault, 0o770);
    assert!(ask(&r, Ask::DropVault { batches: None }).1.is_err() && vault.exists());
    mode(&vault, 0o700);
    // Nor is a link in its place.
    let aside = f.env.s("Library/Application Support/Aside");
    fs::rename(&vault, &aside).unwrap();
    symlink(&aside, &vault).unwrap();
    assert!(ask(&r, Ask::Restore { batch: 1 }).1.is_err());
    assert!(ask(&later, one(2, 0, &good, good_id)).1.is_err());
    assert!(ask(&r, Ask::DropVault { batches: None }).1.is_err() && aside.exists());
    fs::remove_file(&vault).unwrap();
    fs::rename(&aside, &vault).unwrap();
    // Untouched, it still works.
    assert!(ask(&r, Ask::Restore { batch: 1 }).1.is_ok());
    assert!(mine.exists() && !vault.exists());
}

#[test]
fn the_vault_restores_from_its_own_index() {
    let f = Fx::new();
    let p = f.s("Library/PrivilegedHelperTools/com.acme.Foo");
    let id = FileId::of(&p).unwrap();
    let r = Root::new(f.env.clone());
    let (v, e) = ask(
        &r,
        Ask::Remove {
            batch: 7,
            keep: true,
            jobs: vec![],
            items: vec![RootItem {
                n: 3,
                path: p.clone(),
                id,
                scope: Scope::Uninstall,
                version: version(&p),
            }],
        },
    );
    assert!(e.is_ok() && v[0].1, "{v:?}");
    assert!(!p.exists());
    let vault = f.env.s(crate::helper::VAULT);
    assert_eq!(fs::metadata(&vault).unwrap().mode() & 0o777, 0o700);
    assert!(ask(&r, Ask::Restore { batch: 8 }).1.is_err());
    let (v, e) = ask(&r, Ask::Restore { batch: 7 });
    assert!(e.is_ok() && v[0].1, "{v:?}");
    assert_eq!(FileId::of(&p), Some(id));
    assert!(!vault.join("7").exists());
    let mut s = Session::open(&f.env, "t").unwrap();
    assert!(
        s.ask(Ask::DropVault { batches: None }, &mut |_, _| {})
            .is_ok()
    );
    assert!(!vault.exists());
}

// ---- the other features ----

#[test]
fn trace_ties_files_to_the_app_that_arrived() {
    let f = Fx::new();
    f.app("Old", "com.old.app");
    f.h("Library/Application Support/Before/x");
    trace::begin(&f.env).unwrap();
    let app = f.app("Foo", "com.acme.Foo");
    let named = f
        .h("Library/Application Support/com.acme.Foo/x")
        .parent()
        .unwrap()
        .to_path_buf();
    let odd = f
        .h("Library/Application Support/Zebra/x")
        .parent()
        .unwrap()
        .to_path_buf();
    let theirs = f
        .h("Library/Caches/com.old.app/x")
        .parent()
        .unwrap()
        .to_path_buf();
    let d = trace::finish(&f.env).unwrap();
    assert_eq!(d.apps.len(), 1);
    let has = |p: &Path| {
        d.apps[0]
            .entries
            .iter()
            .find(|e| e.path == p)
            .map(|e| e.how)
    };
    assert_eq!(has(&named), Some(trace::How::Named));
    assert_eq!(has(&odd), Some(trace::How::Timing));
    assert_eq!(
        has(&theirs),
        None,
        "another app's file must not be blamed on the new one"
    );
    assert!(d.unclaimed.contains(&theirs));
    let p = plan(&f, &app);
    let i = find(&p, &odd).expect("recorded evidence is used");
    assert!(
        !i.selected && i.why.contains("Install Trace"),
        "timing is a hint, not proof"
    );
    assert!(find(&p, &theirs).is_none());
    assert!(trace::finish(&f.env).is_err());
}

#[test]
fn clean_skips_what_is_in_use_or_not_a_cache() {
    let f = Fx::new();
    let big = "x".repeat(20_000);
    let cache = f
        .file(f.env.h("Library/Caches/com.acme.Foo/c"), &big)
        .parent()
        .unwrap()
        .to_path_buf();
    let busy_file = f.file(f.env.h("Library/Caches/com.acme.Busy/open.dat"), &big);
    let busy_cache = busy_file.parent().unwrap().to_path_buf();
    let mut holder = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            "exec 3<\"$1\"; sleep 5",
            "_",
            &busy_file.to_string_lossy(),
        ])
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(120));
    f.file(f.env.h("Library/Caches/com.apple.x/c"), &big);
    f.file(f.env.h("Library/Application Support/Foo/Local State"), "{}");
    let web = f
        .file(
            f.env.h("Library/Application Support/Foo/Code Cache/c"),
            &big,
        )
        .parent()
        .unwrap()
        .to_path_buf();
    f.file(f.env.h("Library/Application Support/Foo/IndexedDB/c"), &big);
    f.file(f.env.h("Library/Application Support/Plain/Cache/c"), &big);
    let bad = f.file(
        f.env.h("Library/Preferences/com.acme.bad.plist"),
        "not a plist",
    );
    f.file(
        f.env.h("Library/Preferences/com.acme.good.plist"),
        &super::fx::info("a", "b"),
    );
    let g = clean::scan(&f.env, &ctl());
    let all: Vec<&Item> = g
        .iter()
        .filter(|g| g.key != "orphans")
        .flat_map(|g| &g.items)
        .collect();
    let on = |p: &Path| all.iter().find(|i| i.path == p).map(|i| i.selected);
    assert_eq!(on(&cache), Some(true));
    assert_eq!(on(&web), Some(true));
    assert_eq!(on(&bad), Some(false));
    let busy_item = all.iter().find(|i| i.path == busy_cache);
    assert!(
        busy_item.is_none_or(|i| !i.selected),
        "open cache must not stay preselected: {busy_item:?}"
    );
    let _ = holder.kill();
    let _ = holder.wait();
    assert!(!all.iter().any(|i| {
        let s = i.path.to_string_lossy();
        s.contains("com.apple")
            || s.contains("IndexedDB")
            || s.contains("Plain")
            || s.contains("good")
    }));
}

#[test]
fn every_developer_cache_can_go_and_sign_ins_stay() {
    let f = Fx::new();
    let g = crate::safety::Guard::new(&f.env);
    for (d, ..) in clean::DEV_CACHES {
        f.h(&format!("{d}/x"));
        assert_eq!(g.check(&f.env.h(d), Scope::Clean), Ok(()), "{d}");
    }
    let token = f.h(".cache/huggingface/token");
    assert!(
        clean::DEV_CACHES
            .iter()
            .all(|(d, ..)| !token.starts_with(f.env.h(d)))
    );
}

#[test]
fn repositories_a_tool_fetched_go_and_others_stay() {
    let f = Fx::new();
    let big = "x".repeat(20_000);
    let data = "Library/Developer/Xcode/DerivedData";
    let fetched = [
        ".cargo/git/checkouts/kit-1a2b/3c4d/.git/HEAD",
        ".cargo/git/checkouts/kit-1a2b/3c4d/sub/module/.git",
        ".cache/pre-commit/repo1/.git/HEAD",
        &format!("{data}/App-x/SourcePackages/checkouts/Kit/.git/HEAD"),
    ];
    for p in fetched {
        f.file(f.env.h(p), &big);
    }
    f.file(f.env.h("Library/Caches/Work/repo/.git/HEAD"), &big);
    let scan = || -> Vec<Item> {
        clean::scan(&f.env, &ctl())
            .into_iter()
            .flat_map(|g| g.items)
            .collect()
    };
    let on = |v: &[Item], p: &str| v.iter().find(|i| i.path == f.env.h(p)).unwrap().active();
    let v = scan();
    for p in [".cargo/git/checkouts", ".cache/pre-commit", data] {
        assert!(on(&v, p), "{p}");
    }
    assert!(!on(&v, "Library/Caches/Work"));
    // One that lies elsewhere in the same folder, or a password database, keeps all of it.
    f.file(f.env.h(format!("{data}/mine/.git/HEAD")), &big);
    f.file(f.env.h(".cache/pre-commit/repo1/a.kdbx"), &big);
    let v2 = scan();
    assert!(!on(&v2, data) && !on(&v2, ".cache/pre-commit"));
    let r = ops::remove_items(&f.env, "Clean", "clean", &v, Mode::Recoverable, &ctl());
    assert_eq!(r.done, 1, "{r:?}");
    assert!(!f.env.h(".cargo/git/checkouts").exists());
    assert!(f.env.h(data).exists() && f.env.h(".cache/pre-commit").exists());
    assert!(f.env.h("Library/Caches/Work/repo/.git/HEAD").exists());
}

#[test]
fn what_projects_run_with_and_device_backups_wait_for_the_user() {
    let f = Fx::new();
    let big = "x".repeat(20_000);
    f.file(f.env.h("Library/Caches/pypoetry/virtualenvs/a/x"), &big);
    f.file(f.env.h("Library/Caches/org.R-project.R/R/renv/x"), &big);
    let backup = "Library/Application Support/MobileSync/Backup/1";
    f.file(f.env.h(format!("{backup}/Manifest.db")), &big);
    let mut v: Vec<Item> = (clean::scan(&f.env, &ctl()).into_iter())
        .flat_map(|g| g.items)
        .collect();
    assert!(v.iter().all(|i| !i.selected));
    v.iter_mut().for_each(|i| i.select_with_all(true));
    let on = |p: &str| v.iter().find(|i| i.path == f.env.h(p)).unwrap().selected;
    assert!(on("Library/Caches/pypoetry") && on("Library/Caches/org.R-project.R"));
    assert!(!on(backup));
}

/// An audio plug-in, which has no program of its own.
fn plugin(f: &Fx, path: &str, id: &str) {
    let name = name(Path::new(path));
    f.file(
        f.env.s(path).join("Contents/Info.plist"),
        &super::fx::info(name.split('.').next().unwrap(), id),
    );
}

#[test]
fn caches_that_may_hold_a_license_wait_for_the_user() {
    let f = Fx::new();
    let big = "x".repeat(20_000);
    f.app("Mixer", "com.tonesmith.Mixer");
    let audio = "Library/Audio/Plug-Ins";
    plugin(
        &f,
        &format!("{audio}/Components/Warmth.component"),
        "com.tonesmith.audio.Warmth",
    );
    plugin(
        &f,
        &format!("{audio}/VST3/Oakline/Room.vst3"),
        "com.oakline.Room",
    );
    plugin(
        &f,
        &format!("Users/tester/{audio}/CLAP/Drift.clap"),
        "org.driftworks.Drift",
    );
    plugin(
        &f,
        "Library/Application Support/Avid/Audio/Plug-Ins/Glue.aaxplugin",
        "com.gluehouse.Glue",
    );
    let cache = |n: &str| {
        f.file(f.env.h(format!("Library/Caches/{n}/data")), &big);
        f.env.h(format!("Library/Caches/{n}"))
    };
    let held = [
        "com.tonesmith.audio.Warmth",
        "com.tonesmith.licensing",
        "com.oakline.Room.helper",
        "Oakline",
        "org.driftworks.Drift",
        "Glue",
        "com.paceap.eden",
        "com.spotify.client",
    ]
    .map(cache);
    let plain = [
        "com.tonesmith.Mixer",
        "com.acme.Reader",
        "com.oaklines.Store",
        "Some Tool",
    ]
    .map(cache);
    let mut v: Vec<Item> = (clean::scan(&f.env, &ctl()).into_iter())
        .flat_map(|g| g.items)
        .collect();
    let at = |v: &[Item], p: &Path| v.iter().find(|i| i.path == p).unwrap().clone();
    for p in &held {
        let i = at(&v, p);
        assert!(!i.selected && i.blocked.is_none(), "{p:?}");
        assert!(i.why.contains(" may keep "), "{p:?}: {}", i.why);
    }
    for p in &plain {
        assert!(at(&v, p).active(), "{p:?}");
    }
    // Choosing everything does not choose them either, and what is not chosen stays.
    v.iter_mut().for_each(|i| i.select_with_all(true));
    ops::remove_items(&f.env, "Clean", "clean", &v, Mode::Recoverable, &ctl());
    assert!(held.iter().all(|p| p.join("data").exists()));
    assert!(!plain.iter().any(|p| p.exists()));
}

#[test]
fn data_of_installed_plugins_is_not_left_over() {
    let f = Fx::new();
    let room = "Library/Audio/Plug-Ins/VST3/Oakline/Room.vst3";
    plugin(&f, room, "com.oakline.Room");
    let used = [
        f.h("Library/Preferences/com.oakline.Room.plist"),
        f.h("Library/Application Support/com.oakline.licenses/key")
            .parent()
            .unwrap()
            .to_path_buf(),
    ];
    let gone = f.h("Library/Preferences/com.quietmill.Echo.plist");
    let listed = || find::leftovers(&f.env, &ctl()).items;
    let v = listed();
    let has = |v: &[Item], p: &Path| v.iter().any(|i| i.path == p);
    assert!(used.iter().all(|p| !has(&v, p)) && has(&v, &gone));
    // Once the plug-in is gone, so is the reason to keep quiet about its data.
    fs::remove_dir_all(f.env.s(room)).unwrap();
    let v = listed();
    assert!(used.iter().all(|p| has(&v, p)) && has(&v, &gone));
}

#[test]
fn chromium_caches_with_the_newer_names_are_found() {
    let f = Fx::new();
    let big = "x".repeat(20_000);
    let nova = "Library/Application Support/Nova";
    f.file(f.env.h(format!("{nova}/Local State")), "{}");
    for n in ["Cache.noindex", "Code Cache.noindex", "IndexedDB.noindex"] {
        f.file(f.env.h(format!("{nova}/{n}/x")), &big);
    }
    let v: Vec<Item> = (clean::scan(&f.env, &ctl()).into_iter())
        .flat_map(|g| g.items)
        .collect();
    ops::remove_items(&f.env, "Clean", "clean", &v, Mode::Recoverable, &ctl());
    let there = |n: &str| f.env.h(format!("{nova}/{n}")).exists();
    assert!(!there("Cache.noindex") && !there("Code Cache.noindex"));
    assert!(there("IndexedDB.noindex") && there("Local State"));
}

#[test]
fn clean_counts_nothing_twice_and_dates_downloads_by_arrival() {
    let f = Fx::new();
    let big = "x".repeat(20_000);
    let gone = f.env.h("Library/Application Support/com.gone.editor");
    f.file(gone.join("Local State"), "{}");
    f.file(gone.join("Cache/c"), &big);
    let pkg = f.file(f.env.h("Downloads/new.pkg"), &format!("xar!{big}"));
    let old = std::process::Command::new("/usr/bin/touch")
        .args(["-t", "202001010000"])
        .arg(&pkg)
        .status();
    assert!(old.unwrap().success());
    let all: Vec<Item> = clean::scan(&f.env, &ctl())
        .into_iter()
        .flat_map(|g| g.items)
        .collect();
    assert_eq!(all.iter().filter(|i| i.path.starts_with(&gone)).count(), 1);
    assert!(
        !all.iter().any(|i| i.path == pkg),
        "it only arrived today, whatever date it carries"
    );
}

#[test]
fn projects_in_use_are_not_preselected() {
    let f = Fx::new();
    let big = "x".repeat(2_000_000);
    for n in ["idle", "edited", "built", "git/sub"] {
        f.file(f.env.h(format!("code/{n}/package.json")), "{}");
        f.file(f.env.h(format!("code/{n}/node_modules/a/b")), &big);
        f.file(f.env.h(format!("code/{n}/src/a/b/c.js")), "");
    }
    f.file(f.env.h("code/git/.git/index"), "");
    f.file(f.env.h("code/git/.git/HEAD"), "");
    let touch = |p: PathBuf, t: &str| {
        let s = std::process::Command::new("/usr/bin/find")
            .arg(p)
            .args(["-exec", "/usr/bin/touch", "-t", t, "{}", "+"])
            .status();
        assert!(s.unwrap().success());
    };
    touch(f.env.h("code"), "202001010000");
    fs::write(f.env.h("code/edited/src/a/b/c.js"), "new").unwrap();
    f.file(f.env.h("code/built/node_modules/new"), "");
    fs::write(f.env.h("code/git/.git/index"), "new").unwrap();
    let v = purge::scan(&f.env, None, &ctl());
    assert_eq!(v.len(), 4);
    let on: Vec<_> = v.iter().filter(|i| i.selected).map(|i| &i.path).collect();
    assert_eq!(on, [&f.env.h("code/idle/node_modules")]);
}

#[test]
fn projects_need_proof() {
    let f = Fx::new();
    let big = "x".repeat(2_000_000);
    f.file(f.env.h("code/js/package.json"), "{}");
    let yes = f
        .file(f.env.h("code/js/node_modules/a"), &big)
        .parent()
        .unwrap()
        .to_path_buf();
    f.file(f.env.h("code/rs/Cargo.toml"), "");
    f.file(f.env.h("code/rs/target/CACHEDIR.TAG"), &big);
    f.file(f.env.h("code/notes/target/plan.txt"), &big);
    f.file(f.env.h("code/build/important"), &big);
    f.file(f.env.h("code/node_modules/x"), &big);
    let v = purge::scan(&f.env, None, &ctl());
    let p: Vec<_> = v.iter().map(|i| i.path.clone()).collect();
    assert_eq!(p.len(), 2, "{p:?}");
    assert!(p.contains(&yes) && p.contains(&f.env.h("code/rs/target")));
    assert!(
        v.iter().all(|i| !i.selected),
        "projects used today are not preselected"
    );
}

#[test]
fn disk_tree_follows_changes() {
    let f = Fx::new();
    let d = f.env.h("data");
    f.file(d.join("a/big"), &"x".repeat(100_000));
    f.file(d.join("a/small"), "x");
    f.file(d.join("b/c/big2"), &"x".repeat(50_000));
    let mut t = disk::scan(&f.env, &d, &ctl()).unwrap();
    assert_eq!(t.node.files, 3);
    assert_eq!(t.node.size, fsutil::size(&d));
    assert_eq!(t.node.at(Path::new("b/c/big2")).unwrap().files, 1);
    f.file(d.join("b/c/new"), &"x".repeat(200_000));
    f.file(d.join("n/e/w"), &"x".repeat(200_000));
    fs::remove_file(d.join("a/big")).unwrap();
    assert!(t.refresh(
        &[d.join("b/c/new"), d.join("n/e/w"), d.join("a/big")],
        &ctl()
    ));
    assert_eq!(t.node.size, fsutil::size(&d));
    assert!(t.node.at(Path::new("a/big")).is_none());
    assert_eq!(disk::search(&f.env, &d, "BIG", 10, &ctl()).len(), 1);

    // A file with two names counts once, also after its folders are read again.
    fs::create_dir_all(d.join("l")).unwrap();
    fs::hard_link(d.join("n/e/w"), d.join("l/again")).unwrap();
    for _ in 0..2 {
        t.refresh(&[d.join("l/again"), d.join("n/e/w")], &ctl());
        assert_eq!(t.node.size, fsutil::size(&d));
    }
    fs::remove_file(d.join("n/e/w")).unwrap();
    t.refresh(&[d.join("n/e/w"), d.join("l")], &ctl());
    assert_eq!(t.node.size, fsutil::size(&d));

    // Another folder under a known name is read again.
    f.file(d.join("new/c/other"), &"x".repeat(900_000));
    fs::remove_dir_all(d.join("b")).unwrap();
    fs::rename(d.join("new"), d.join("b")).unwrap();
    t.refresh(&[d.join("b"), d.join("new")], &ctl());
    assert_eq!(t.node.size, fsutil::size(&d));

    // A change below that nobody reported is found once the folder is not trusted.
    f.file(d.join("b/c/more"), &"x".repeat(300_000));
    t.refresh(std::slice::from_ref(&d), &ctl());
    assert_ne!(t.node.size, fsutil::size(&d));
    t.distrust(&d);
    t.refresh(std::slice::from_ref(&d), &ctl());
    assert_eq!(t.node.size, fsutil::size(&d));
    assert_eq!(disk::large(&f.env, &d, 150_000, 0, &ctl()).len(), 3);
}

#[test]
fn duplicates_know_clones_and_links_and_keep_one() {
    let f = Fx::new();
    let d = f.env.h("dup");
    let body = "abc".repeat(100_000);
    let a = f.file(d.join("a.txt"), &body);
    let b = f.file(d.join("a copy.txt"), &body);
    fs::hard_link(&a, d.join("hard.txt")).unwrap();
    let clone = d.join("z clone.txt");
    let (x, y) = (fsutil::cstr(&a).unwrap(), fsutil::cstr(&clone).unwrap());
    // SAFETY: valid C strings.
    assert_eq!(unsafe { libc::clonefile(x.as_ptr(), y.as_ptr(), 0) }, 0);
    let mut other = body.clone();
    other.pop();
    other.push('!');
    f.file(d.join("same size.txt"), &other);
    let v = disk::duplicates(&f.env, std::slice::from_ref(&d), 1, &ctl());
    assert_eq!(v.len(), 1);
    let g = &v[0];
    assert_eq!(g.files.len(), 3, "hard links are one file: {g:?}");
    assert_eq!(g.files.iter().filter(|c| c.clone).count(), 1, "{g:?}");
    let items = disk::duplicate_items(&f.env, g);
    assert_eq!(items.len(), 2);
    assert_eq!(items.iter().filter(|i| i.selected).count(), 1);
    assert!(items.iter().all(|i| i.selected == (i.size > 0)));

    // Another copy may stay instead. Clones of each other then go together and count once.
    let mut g = g.clone();
    assert!(g.keep(&b) && g.files[0].path == b && !g.keep(&d));
    let items = disk::duplicate_items(&f.env, &g);
    assert!(items.iter().all(|i| i.selected));
    assert_eq!(items.iter().filter(|i| i.size > 0).count(), 1);

    let sets = std::slice::from_ref(&g);
    let vet = |v: &[Item]| {
        let (ok, bad) = disk::vet(&f.env, sets, v.to_vec());
        (ok.len(), bad.len())
    };
    assert_eq!(vet(&items), (2, 0));
    let mut all = items.clone();
    all.push(Item::new(b.clone(), "", "", Scope::Manual));
    all[2].selected = true;
    assert_eq!(vet(&all), (0, 3), "one copy has to stay");
    fs::write(&a, "changed").unwrap();
    assert_eq!(vet(&items), (1, 1), "what is no copy any more stays");
    fs::write(&b, "changed").unwrap();
    assert_eq!(vet(&items), (0, 2), "the copy that would stay has changed");
}

#[test]
fn a_clone_that_was_changed_is_no_duplicate_whatever_it_shares() {
    use std::os::unix::fs::FileExt;
    let f = Fx::new();
    let d = f.env.h("dup");
    let a = f.file(d.join("a.bin"), &"abc".repeat(100_000));
    let clone = |n: &str| {
        let to = d.join(n);
        let (x, y) = (fsutil::cstr(&a).unwrap(), fsutil::cstr(&to).unwrap());
        // SAFETY: valid C strings.
        assert_eq!(unsafe { libc::clonefile(x.as_ptr(), y.as_ptr(), 0) }, 0);
        to
    };
    let find = || disk::duplicates(&f.env, std::slice::from_ref(&d), 1, &ctl());
    let names = |g: &disk::Dupes| {
        let mut v: Vec<_> = g.files.iter().map(|c| fsutil::name(&c.path)).collect();
        v.sort();
        v
    };
    let (b, c) = (clone("b.bin"), clone("c.bin"));
    let change = |p: &Path, at: u64| {
        let file = fs::OpenOptions::new().write(true).open(p).unwrap();
        file.write_at(b"!", at).unwrap();
    };
    // Small ones are told apart and can be removed too.
    for n in ["one.txt", "two.txt"] {
        f.file(f.env.h("small").join(n), "a few words");
    }
    let small = disk::duplicates(&f.env, &[f.env.h("small")], 1, &ctl());
    let items = disk::duplicate_items(&f.env, &small[0]);
    assert_eq!(disk::vet(&f.env, &small, items).0.len(), 1);
    // Far behind what the first, short look compares.
    change(&c, 250_000);
    let v = find();
    assert_eq!(v.len(), 1);
    assert_eq!(names(&v[0]), ["a.bin", "b.bin"]);

    // What changes after the comparison stays, although it shares almost everything.
    let g = &v[0];
    let mut item = Item::new(b.clone(), "", "", Scope::Manual);
    item.selected = true;
    let vet = || disk::vet(&f.env, std::slice::from_ref(g), vec![item.clone()]);
    assert_eq!(vet().0.len(), 1);
    let going = std::collections::HashSet::from([b.clone()]);
    let check = || disk::check_keep_for_path(std::slice::from_ref(g), &b, &going, true);
    assert!(check().is_ok());
    change(&b, 250_001);
    assert!(
        check().is_err(),
        "it was read a moment ago, but not like this"
    );
    assert!(vet().0.is_empty());

    // What is in no set was never compared, so nothing says that a copy of it stays.
    let mut alone = Item::new(c.clone(), "", "", Scope::Manual);
    alone.selected = true;
    let (ok, bad) = disk::vet(&f.env, std::slice::from_ref(g), vec![alone]);
    assert!(ok.is_empty() && bad.len() == 1);
    let going = std::collections::HashSet::from([c.clone()]);
    assert!(disk::check_keep_for_path(std::slice::from_ref(g), &c, &going, true).is_err());

    // A copy that is gone is no longer listed, and one alone is no duplicate.
    assert!(g.remaining().is_some());
    fs::remove_file(&a).unwrap();
    assert!(g.remaining().is_none());
}

#[test]
fn duplicates_a_program_may_need_are_not_preselected() {
    let f = Fx::new();
    let big = "x".repeat(200_000);
    f.file(f.env.h("a.bin"), &big);
    let copy = f.file(f.env.h("z.bin"), &big);
    f.file(f.env.h("code/.tools/lib.bin"), &big);
    f.file(f.env.h("code/target/lib.bin"), &big);
    let mut v = disk::duplicates(&f.env, std::slice::from_ref(&f.env.home), 1, &ctl());
    assert!(v[0].keep(&f.env.h("a.bin")));
    let items = disk::duplicate_items(&f.env, &v[0]);
    assert_eq!(items.len(), 3);
    let on: Vec<_> = items
        .iter()
        .filter(|i| i.selected)
        .map(|i| &i.path)
        .collect();
    assert_eq!(on, [&copy]);
}

#[test]
fn empty_files_and_parts_of_documents_are_no_duplicates() {
    let f = Fx::new();
    let d = f.env.h("work");
    let big = "x".repeat(200_000);
    f.file(d.join("a/__init__.py"), "");
    f.file(d.join("b/__init__.py"), "");
    f.file(d.join("clip.mov"), &big);
    f.file(d.join("Film.imovielibrary/Media/clip.mov"), &big);
    assert!(disk::duplicates(&f.env, std::slice::from_ref(&d), 0, &ctl()).is_empty());
    let v = disk::large(&f.env, &d, 150_000, 0, &ctl());
    let p: Vec<_> = v.iter().map(|b| fsutil::name(&b.path)).collect();
    assert_eq!(
        p,
        ["Film.imovielibrary", "clip.mov"],
        "a document is one file"
    );
}

#[test]
fn startup_items_are_traced_and_broken_ones_marked() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let ok = f.job(
        f.env.h("Library/LaunchAgents/com.acme.Foo.agent.plist"),
        "com.acme.Foo.agent",
        &app.join("Contents/MacOS/Foo"),
    );
    f.job(
        f.env.s("Library/LaunchDaemons/org.gone.plist"),
        "org.gone.d",
        Path::new("/usr/local/bin/gone"),
    );
    f.job(
        f.env.h("Library/LaunchAgents/org.away.plist"),
        "org.away.d",
        Path::new("/Volumes/Stick/run"),
    );
    let v = startup::list(&f.env);
    let e = |l: &str| v.iter().find(|e| e.label == l).unwrap();
    assert_eq!(
        e("com.acme.Foo.agent").owner.as_deref(),
        Some(app.as_path())
    );
    assert!(e("com.acme.Foo.agent").broken.is_none());
    assert!(e("org.gone.d").broken.is_some());
    assert!(
        e("org.away.d").broken.is_none(),
        "its disk is only not connected"
    );
    let r = startup::remove(&f.env, e("com.acme.Foo.agent"), Mode::Recoverable);
    assert!(r.failed.is_empty() && !ok.exists(), "{r:?}");
    assert!(ops::undo(&f.env, r.ids[0], &ctl()).failed.is_empty() && ok.exists());
    let r = startup::remove(&f.env, e("org.gone.d"), Mode::Recoverable);
    assert!(r.failed.is_empty(), "{r:?}");
}

#[test]
fn an_empty_job_is_nothing_and_a_damaged_one_is_reported() {
    let f = Fx::new();
    let d = f.env.h("Library/LaunchAgents");
    f.file(
        d.join("org.empty.plist"),
        "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict/></plist>",
    );
    let bad = f.file(d.join("org.bad.plist"), "<plist");
    let (jobs, unread) = crate::services::jobs_checked(&f.env);
    assert!(jobs.is_empty());
    assert_eq!(unread, [bad]);
}

/// The history says what happened to each kind of step, and lets go of entries nothing can undo.
#[test]
fn history_tells_turning_off_from_removing() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let run = app.join("Contents/MacOS/Foo");
    f.job(
        f.env.h("Library/LaunchAgents/com.acme.Foo.a.plist"),
        "com.acme.Foo.a",
        &run,
    );
    f.job(
        f.env.s("Library/LaunchDaemons/com.acme.Foo.d.plist"),
        "com.acme.Foo.d",
        &run,
    );
    let v = startup::list(&f.env);
    let e = |l: &str| v.iter().find(|e| e.label == l).unwrap();
    assert!(e("com.acme.Foo.d").system && !e("com.acme.Foo.a").system);

    let off = startup::disable(&f.env, e("com.acme.Foo.a"));
    let op = journal::load(&f.env, off.ids[0]).unwrap();
    assert_eq!(op.status(), "1 turned off");
    assert_eq!(op.records[0].outcome(), ("Turned off", None));
    assert!(ops::undo(&f.env, off.ids[0], &ctl()).failed.is_empty());
    let op = journal::load(&f.env, off.ids[0]).unwrap();
    assert_eq!(op.records[0].outcome(), ("Turned on again", None));

    // A system file, whose copy is in the vault.
    let plist = f.env.s("Library/LaunchDaemons/com.acme.Foo.d.plist");
    let copy = f.s("Library/Application Support/Owl Vault/7/0");
    let vault = copy.parent().and_then(Path::parent).unwrap();
    fs::set_permissions(vault, fs::Permissions::from_mode(0o700)).unwrap();
    let head = journal::Head {
        id: 7,
        title: "Remove Foo".into(),
        kind: "startup".into(),
        mode: Mode::Recoverable,
        app: None,
    };
    let step = journal::Step::Move {
        id: fsutil::FileId::of(&copy).unwrap(),
        from: plist,
        to: copy.clone(),
        size: 4,
        root: true,
    };
    let mut log = journal::Log::begin(&f.env, &head, &[step]).unwrap();
    log.done(0, 0, None).unwrap();
    log.end(journal::Ending::Finished).unwrap();
    let op = journal::load(&f.env, 7).unwrap();
    assert_eq!((op.emptied(true), op.emptied(false)), (0, 1));
    assert!(
        ops::forget(&f.env, 7).is_err(),
        "its copy is still in the vault"
    );
    fs::remove_dir_all(vault).unwrap();
    ops::forget(&f.env, 7).unwrap();
    // A service that was only turned off never had a copy.
    let f = Fx::new();
    f.job(
        f.env.s("Library/LaunchDaemons/org.acme.plist"),
        "org.acme.d",
        Path::new("/bin/sleep"),
    );
    let v = startup::list(&f.env);
    let r = startup::disable(&f.env, &v[0]);
    assert!(r.failed.is_empty(), "{r:?}");
    ops::forget(&f.env, r.ids[0]).unwrap();
}

#[test]
fn a_service_inside_an_app_is_left_to_the_app() {
    let f = Fx::new();
    let e = startup::Entry {
        kind: startup::Kind::InApp,
        name: "Foo".into(),
        label: "com.acme.Foo.d".into(),
        plist: None,
        program: None,
        owner: None,
        system: true,
        loaded: true,
        running: false,
        enabled: true,
        broken: None,
        state_note: None,
    };
    assert!(!e.switchable() && !e.removable());
    assert!(!startup::disable(&f.env, &e).failed.is_empty());
    assert!(startup::enable(&f.env, &e).is_err());
    let off = startup::Entry { loaded: false, ..e };
    assert_eq!(off.status(), "Inactive");
}

#[test]
fn owl_removes_itself_and_only_itself() {
    let f = Fx::new();
    let foreign = f.h("Library/Preferences/com.acme.Foo.plist");
    let decoy = f.h("Library/Preferences/local.owl.app.extra.plist");
    f.app("Owl", selfremove::BUNDLE_ID);
    f.file(f.env.data.join("settings.json"), r#"{"exclusions":[]}"#);
    f.h("Library/Preferences/local.owl.app.plist");
    f.h("Library/Caches/local.owl.app/x");
    f.h("Library/Saved Application State/local.owl.app.savedState/x");
    let kept = f.s("Library/Application Support/Owl Vault/1/0");
    let vault = kept.parent().and_then(Path::parent).unwrap();
    fs::set_permissions(vault, fs::Permissions::from_mode(0o700)).unwrap();
    let r = selfremove::run(&f.env).unwrap();
    assert!(r.left.is_empty(), "{r:?}");
    let left = std::process::Command::new("/usr/bin/find")
        .arg(&f.env.root)
        .args(["-iname", "*owl*", "-mindepth", "1"])
        .output()
        .unwrap();
    assert!(left.status.success(), "{left:?}");
    let remaining: Vec<String> = String::from_utf8_lossy(&left.stdout)
        .lines()
        .filter(|l| !l.ends_with("owlsandbox") && Path::new(l) != decoy.as_path())
        .map(str::to_owned)
        .collect();
    assert!(remaining.is_empty(), "{remaining:?}");
    assert!(foreign.exists());
    assert!(decoy.exists());
}

/// Mistakes that only showed up on a real Mac.
#[test]
fn lessons_from_real_apps() {
    let f = Fx::new();
    // Google/Chrome spells out com.google.Chrome, even though other apps leave browser connections inside.
    let chrome = f.app("Google Chrome", "com.google.Chrome");
    f.h("Library/Application Support/Google/Chrome/NativeMessagingHosts/other.json");
    let profile = f.env.h("Library/Application Support/Google/Chrome");
    // With something else of Google there, only Chrome's part is taken.
    let drive = f.h("Library/Application Support/Google/DriveFS/x");
    let p = plan(&f, &chrome);
    assert!(
        find(&p, &profile).is_some_and(Item::active),
        "{:?}",
        find(&p, &profile)
    );
    fs::remove_dir_all(drive.parent().unwrap()).unwrap();
    let p = plan(&f, &chrome);
    assert!(find(&p, profile.parent().unwrap()).is_some_and(Item::active));

    // A bundle id may end in ".app" without being an app.
    let tool = f.app("Tool", "local.tool.app");
    let cache = f
        .s("private/var/folders/zz/owlsandbox/C/local.tool.app/x")
        .parent()
        .unwrap()
        .to_path_buf();
    assert!(find(&plan(&f, &tool), &cache).is_some_and(Item::active));

    // Electron names its data folder in package.json, inside an archive.
    let app = f.app("Chatter", "com.hnc.Talk");
    fs::create_dir_all(app.join("Contents/Frameworks/Electron Framework.framework")).unwrap();
    let body = br#"{"name":"chatter-desktop"}"#;
    let index = format!(
        r#"{{"files":{{"package.json":{{"size":{},"offset":"0"}}}}}}"#,
        body.len()
    );
    let n = index.len() as u32;
    let mut asar: Vec<u8> = [4, n + 8, n + 4, n]
        .iter()
        .flat_map(|x: &u32| x.to_le_bytes())
        .collect();
    asar.extend(index.bytes());
    asar.extend(body);
    fs::create_dir_all(app.join("Contents/Resources")).unwrap();
    fs::write(app.join("Contents/Resources/app.asar"), asar).unwrap();
    let data = f
        .h("Library/Application Support/chatter-desktop/db")
        .parent()
        .unwrap()
        .to_path_buf();
    assert!(find(&plan(&f, &app), &data).is_some_and(Item::active));

    // Homebrew's receipt plus the app's name is proof; a shared parent it may tidy up is not.
    let app = f.app("Mixer", "io.mix.main");
    f.file(
        f.env.s("opt/homebrew/Caskroom/mixer/.metadata/INSTALL_RECEIPT.json"),
        r#"{"uninstall_artifacts":[{"uninstall":[{"quit":"io.mix.main","pkgutil":"io.mix.pkg"}]},{"zap":[{"trash":["~/Library/Application Support/Mixer","~/Library/Application Support/MixShared"],"rmdir":"~/Library/Application Support/Vendor"}]}]}"#,
    );
    let own = f
        .h("Library/Application Support/Mixer/x")
        .parent()
        .unwrap()
        .to_path_buf();
    let extra = f
        .h("Library/Application Support/MixShared/x")
        .parent()
        .unwrap()
        .to_path_buf();
    let vendor = f
        .h("Library/Application Support/Vendor/x")
        .parent()
        .unwrap()
        .to_path_buf();
    let p = plan(&f, &app);
    assert!(find(&p, &own).is_some_and(Item::active));
    assert!(find(&p, &extra).is_some_and(|i| !i.selected && i.certainty == Certainty::Likely));
    assert!(find(&p, &vendor).is_none());

    // A background item whose program still runs is not a leftover.
    let tool = f.s("Users/Shared/Games/Client.app/Contents/MacOS/x");
    let live = f.job(
        f.env.h("Library/LaunchAgents/com.riot.client.check.plist"),
        "com.riot.client.check",
        &tool,
    );
    let dead = f.job(
        f.env.h("Library/LaunchAgents/com.gone.agent.plist"),
        "com.gone.agent",
        Path::new("/nowhere/x"),
    );
    let l = find::leftovers(&f.env, &ctl()).items;
    assert!(!l.iter().any(|i| i.path == live) && l.iter().any(|i| i.path == dead));
}

#[test]
fn a_package_shared_with_an_installed_app_stays() {
    let f = Fx::new();
    let word = f.app("Word", "com.acme.Word");
    let excel = f.app("Excel", "com.acme.Excel");
    let r = f.env.s("private/var/db/receipts");
    let plist = f.file(
        r.join("com.acme.suite.plist"),
        "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>PackageIdentifier</key><string>com.acme.suite</string><key>InstallPrefixPath</key><string>/</string></dict></plist>",
    );
    f.file(
        r.join("com.acme.suite.bom"),
        "./Applications\n./Applications/Word.app\n./Applications/Excel.app\n",
    );
    let p = plan(&f, &word);
    assert!(find(&p, &word).is_some_and(Item::active));
    assert!(find(&p, &excel).is_none(), "the other app is not touched");
    assert!(find(&p, &plist).is_none_or(|i| !i.active()));
    // Together, everything goes.
    let both = uninstall::plan_many(&f.env, &[word, excel.clone()], &ctl()).unwrap();
    let active = |p: &Path| {
        both.iter()
            .filter(|x| find(x, p).is_some_and(Item::active))
            .count()
    };
    assert_eq!((active(&excel), active(&plist)), (1, 1));
}

#[test]
fn a_second_copy_keeps_the_data() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let copy = f.app("Old/Foo", "com.acme.Foo");
    let data = f.h("Library/Preferences/com.acme.Foo.plist");
    let p = plan(&f, &app);
    let i = find(&p, &data).expect("it is shown");
    let why = i.blocked.as_deref().unwrap_or_default();
    assert!(why.contains(&*copy.to_string_lossy()), "{why}");
}

#[test]
fn the_better_claim_wins_when_apps_leave_together() {
    let f = Fx::new();
    let data = f.h("Library/Preferences/com.acme.Foo.plist");
    let foo = plan(&f, &f.app("Foo", "com.acme.Foo"));
    let mut bar = plan(&f, &f.app("Bar", "com.other.Bar"));
    let mut weak = find(&foo, &data).unwrap().clone();
    weak.certainty = Certainty::Possible;
    weak.selected = false;
    bar.items.push(weak);
    let mut both = [bar, foo];
    uninstall::share_out(&mut both);
    assert!(find(&both[0], &data).is_none());
    assert!(find(&both[1], &data).is_some_and(Item::active));
}

#[test]
fn a_recording_waits_for_its_app() {
    let f = Fx::new();
    trace::begin(&f.env).unwrap();
    assert!(trace::begin(&f.env).is_err(), "the first one is not lost");
    let early = f.h("Library/Caches/zebra/x").parent().unwrap().to_owned();
    assert!(trace::finish(&f.env).unwrap().apps.is_empty());
    f.app("Foo", "com.acme.Foo");
    let d = trace::finish(&f.env).unwrap();
    assert!(d.apps[0].entries.iter().any(|e| e.path == early));
    assert!(trace::pending(&f.env).is_none());
}

#[test]
fn following_ties_files_to_an_installation() {
    use crate::sys::fsevents::{CREATED, Event, REMOVED};
    let f = Fx::new();
    let old = f.h("Library/Application Support/Before/x");
    trace::start_following(&f.env);
    let event = |p: &Path, flags| Event {
        path: p.into(),
        flags,
        id: 7,
    };
    let entries = || {
        trace::load(&f.env, "com.acme.Foo").map_or(vec![], |t| {
            t.entries.into_iter().map(|e| e.path).collect::<Vec<_>>()
        })
    };
    // All of this happens while Owl is not running, one file even before the app is there.
    let early = f.h("Library/Caches/zebra/x");
    let app = f.app("Foo", "com.acme.Foo");
    let late = f.h("Library/Logs/quagga/x");
    trace::Follower::new(&f.env).see(vec![
        event(&early, CREATED),
        event(&app, CREATED),
        event(&late, CREATED),
        event(&old, CREATED),
    ]);
    let mut want = [early.parent().unwrap(), late.parent().unwrap()].map(Path::to_owned);
    want.sort();
    let mut got = entries();
    got.sort();
    assert_eq!(got, want, "what was there before is not the app's");

    // Something known that goes and comes back is new again; an app that is only replaced leaves no record.
    let t = trace::Follower::new(&f.env);
    let folder = old.parent().unwrap();
    fs::remove_dir_all(folder).unwrap();
    t.see(vec![event(folder, REMOVED)]);
    f.h("Library/Application Support/Before/x");
    let bar = f.app("Bar", "com.other.Bar");
    t.see(vec![event(&bar, CREATED), event(folder, CREATED)]);
    let bar = trace::load(&f.env, "com.other.Bar").unwrap();
    assert!(bar.entries.iter().any(|e| e.path == folder));
}

#[test]
fn following_does_not_keep_asking_who_writes() {
    use crate::sys::fsevents::{CREATED, Event, MODIFIED, MUST_SCAN};
    let f = Fx::new();
    trace::start_following(&f.env);
    let t = trace::Follower::new(&f.env);
    let event = |p: &Path, flags| Event {
        path: p.into(),
        flags,
        id: 7,
    };
    let asked = || trace::QUESTIONS.with(std::cell::Cell::get);
    // Many new files that change all the time, written by nobody Owl can see.
    let busy: Vec<_> = (0..20)
        .map(|i| f.h(&format!("Library/Caches/busy{i}/x")))
        .collect();
    let before = asked();
    for _ in 0..200 {
        t.see(busy.iter().map(|p| event(p, CREATED | MODIFIED)).collect());
    }
    let n = asked() - before;
    assert!((1..=5).contains(&n), "{n} questions");

    // The same when macOS keeps saying that it dropped events, with an app that just arrived.
    let app = f.app("Foo", "com.acme.Foo");
    let missed = f.h("Library/Preferences/quagga.plist");
    t.see(vec![event(&app, CREATED)]);
    let record = f.env.data.join("trace/apps/com.acme.foo.json");
    let before = asked();
    t.see(vec![event(&f.env.home, MUST_SCAN)]);
    let id = crate::fsutil::FileId::of(&record).expect("the app has a record");
    for _ in 0..200 {
        t.see(vec![event(&f.env.home, MUST_SCAN)]);
    }
    let n = asked() - before;
    assert!((1..=5).contains(&n), "{n} questions");
    assert_eq!(
        crate::fsutil::FileId::of(&record),
        Some(id),
        "written again"
    );
    let found = trace::load(&f.env, "com.acme.Foo").unwrap().entries;
    assert!(found.iter().any(|e| e.path == missed), "{found:?}");
}

#[test]
fn dropped_events_are_made_up_for_only_where_they_were() {
    use crate::sys::fsevents::{Event, MUST_SCAN};
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let kept = f.h("Library/Preferences/old.plist");
    trace::start_following(&f.env);
    let t = trace::Follower::new(&f.env);
    let missed = |p: &Path| {
        t.see(vec![Event {
            path: p.into(),
            flags: MUST_SCAN,
            id: 7,
        }]);
    };
    t.see(vec![Event {
        path: app,
        flags: crate::sys::fsevents::CREATED,
        id: 7,
    }]);
    let new = f.h("Library/Preferences/quagga.plist");
    let deep = f.h("Library/Caches/Vendor/part/deep/er/x");
    let found = |p: &Path| {
        trace::load(&f.env, "com.acme.Foo").is_some_and(|t| t.entries.iter().any(|e| e.path == p))
    };
    // Nothing is tracked in there, or at that depth of another place.
    f.h("Projects/a/b/c");
    missed(&f.env.h("Projects/a"));
    missed(&f.env.h("Projects"));
    missed(&f.env.h("Library/Logs"));
    assert!(!found(&new));
    missed(&f.env.h("Library/Preferences"));
    assert!(found(&new) && !found(&kept));
    // Below what is tracked, it still says that the folder around it is there.
    missed(deep.parent().unwrap());
    assert!(found(&f.env.h("Library/Caches/Vendor")));
    // What went in one place is forgotten, and noticed when it comes back.
    let logs = f.h("Library/Logs/Other/x");
    let logs = logs.parent().unwrap();
    missed(&f.env.h("Library/Logs"));
    fs::remove_dir_all(logs).unwrap();
    missed(&f.env.home);
    f.h("Library/Logs/Other/x");
    missed(&f.env.root);
    assert!(found(logs));
    // Also one level deeper, where places are tracked that way.
    let part = f.env.h("Library/Application Support/Vendor/Part");
    let next = f.h("Library/Application Support/Vendor/Next/x");
    let next = next.parent().unwrap();
    fs::create_dir_all(&part).unwrap();
    trace::start_following(&f.env);
    let known = || fs::read_to_string(f.env.data.join("trace/known.json")).unwrap();
    assert!(known().contains(part.to_str().unwrap()));
    fs::remove_dir_all(&part).unwrap();
    let t = trace::Follower::new(&f.env);
    t.see(vec![Event {
        path: f.env.home.clone(),
        flags: MUST_SCAN,
        id: 7,
    }]);
    drop(t);
    assert!(!known().contains(part.to_str().unwrap()));
    assert!(known().contains(next.to_str().unwrap()));
}

#[test]
fn following_ignores_projects_but_no_tracked_place() {
    let f = Fx::new();
    let t = trace::Follower::new(&f.env);
    for (place, _) in trace::roots(&f.env) {
        // Of what is directly in home, only hidden items are tracked.
        let name = if place == f.env.home { ".x" } else { "x" };
        assert!(t.matters(&place.join(name)), "{place:?}");
    }
    for p in ["", ".foo", ".config/foo/x", "Applications/Foo.app"] {
        assert!(t.matters(&f.env.h(p)), "{p}");
    }
    for p in ["Projects/a/b", "Documents/x.txt", "Downloads/Foo.app"] {
        assert!(!t.matters(&f.env.h(p)), "{p}");
    }
}

#[test]
fn following_sees_which_app_writes() {
    use crate::sys::fsevents::{CREATED, Event, MODIFIED, MUST_SCAN};
    for flags in [CREATED | MODIFIED, MUST_SCAN] {
        let f = Fx::new();
        trace::start_following(&f.env);
        let t = trace::Follower::new(&f.env);
        let app = f.app("Foo", "com.acme.Foo");
        let exe = app.join("Contents/MacOS/Foo");
        fs::copy("/bin/sleep", &exe).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        let new = f.h("Library/Preferences/quagga.plist");
        let mut child = std::process::Command::new(&exe)
            .arg("30")
            .stdout(fs::File::create(&new).unwrap())
            .spawn()
            .unwrap();
        t.see(vec![Event {
            path: new.clone(),
            flags,
            id: 7,
        }]);
        child.kill().unwrap();
        child.wait().unwrap();
        let found = trace::load(&f.env, "com.acme.Foo")
            .expect("a record")
            .entries;
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((&found[0].path, found[0].how), (&new, trace::How::Observed));
    }
}

#[test]
fn a_recorded_folder_other_apps_use_stays() {
    let f = Fx::new();
    trace::begin(&f.env).unwrap();
    let app = f.app("Foo", "com.acme.Foo");
    let shared = f
        .h("Library/Application Support/Acme/x")
        .parent()
        .unwrap()
        .to_owned();
    trace::finish(&f.env).unwrap();
    f.app("Bar", "com.acme.Bar");
    let record = f.env.data.join("trace/apps/com.acme.foo.json");
    let mut t = trace::load(&f.env, "com.acme.Foo").expect("a record");
    assert_eq!(t.entries.len(), 1, "{t:?}");
    assert_eq!(t.entries[0].path, shared);
    let mut planned = |how| {
        // Not every Mac marks which software created a file, so the record says it here.
        t.entries[0].how = how;
        fs::write(&record, serde_json::to_vec(&t).unwrap()).unwrap();
        plan(&f, &app)
    };
    // Time alone is no reason to list what another app may use.
    assert!(find(&planned(trace::How::Timing), &shared).is_none());
    let p = planned(trace::How::SameSoftware);
    let item = find(&p, &shared).expect("recorded shared folder must appear in plan");
    assert!(item.blocked.is_some(), "{item:?}");
    assert!(!item.selected);
    let _ = uninstall::run(&f.env, &[p], Mode::Erase, false, &ctl());
    assert!(!app.exists() && shared.exists());
}

#[test]
fn item_estimate_deduplicates_hard_links_across_selection() {
    let f = Fx::new();
    let body = "h".repeat(100_000);
    let a = f.file(f.env.h("Library/Caches/one/a.bin"), &body);
    let b = f.env.h("Library/Caches/two/b.bin");
    fs::create_dir_all(b.parent().unwrap()).unwrap();
    fs::hard_link(&a, &b).unwrap();
    let mut items = vec![
        Item::new(a.clone(), "Cache", "test", Scope::Clean),
        Item::new(b.clone(), "Cache", "test", Scope::Clean),
    ];
    crate::item::measure(&f.env, &mut items, &ctl());
    for i in &mut items {
        i.selected = true;
    }
    let est = crate::item::estimate(&items);
    assert_eq!(est.count, 2);
    assert!(est.estimate);
    assert_eq!(est.bytes, items[0].size);
}

#[test]
fn leftovers_say_what_was_not_searched() {
    let f = Fx::new();
    let dead = f.h("Library/Preferences/com.gone.App.plist");
    let caches = f.h("Library/Caches/com.gone.App/x");
    let caches = caches.parent().unwrap().parent().unwrap();
    fs::set_permissions(caches, fs::Permissions::from_mode(0o0)).unwrap();
    let l = find::leftovers(&f.env, &ctl());
    fs::set_permissions(caches, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(l.items.iter().any(|i| i.path == dead && !i.selected));
    assert_eq!(l.unread, [caches]);
    assert!(l.notice(&f.env).unwrap().contains("Library/Caches"));
}

#[test]
fn sandbox_does_not_restore_another_tree() {
    let outside = Fx::new();
    let inside = Fx::new();
    let profile = outside.h(".config/fish/config.fish");
    fs::create_dir_all(inside.env.h(".config")).unwrap();
    symlink(profile.parent().unwrap(), inside.env.h(".config/fish")).unwrap();
    let step = journal::Step::Lines {
        file: inside.env.h(".config/fish/config.fish"),
        lines: vec![(0, "another profile\n".into())],
    };
    let result = crate::regs::undo(&inside.env, &step);
    assert_eq!(fs::read(&profile).unwrap(), b"data");
    assert!(result.is_err());
}

#[test]
fn sandbox_history_cannot_move_another_trees_files() {
    let outside = Fx::new();
    let inside = Fx::new();
    let copy = outside.h(".Trash/data");
    let source = outside.env.h("data");
    let h = Head {
        id: 1,
        title: "Copied history".into(),
        kind: "disk".into(),
        mode: Mode::Recoverable,
        app: None,
    };
    let step = Step::Move {
        id: FileId::of(&copy).unwrap(),
        from: source.clone(),
        to: copy.clone(),
        size: 4,
        root: false,
    };
    let mut log = Log::begin(&inside.env, &h, &[step]).unwrap();
    log.done(0, 0, None).unwrap();
    log.end(Ending::Finished).unwrap();
    drop(log);
    let r = ops::undo(&inside.env, 1, &ctl());
    assert!(copy.exists() && !source.exists());
    assert_eq!(fs::read(copy).unwrap(), b"data");
    assert!(!r.failed.is_empty());
}

fn reviewed(f: &Fx, path: &Path, scope: Scope) -> Item {
    let mut i = Item::new(path.into(), "Test", "Reviewed", scope);
    i.selected = true;
    crate::item::measure(&f.env, std::slice::from_mut(&mut i), &ctl());
    i
}

#[test]
fn same_inode_changes_and_nested_additions_require_review() {
    for mode in [Mode::Recoverable, Mode::Erase] {
        for tree in [true, false] {
            let f = Fx::new();
            let p = f.h("Downloads/tree/nested/a");
            let root = if tree {
                f.env.h("Downloads/tree")
            } else {
                p.clone()
            };
            let i = reviewed(&f, &root, Scope::Manual);
            assert!(i.active());
            let changed = if tree {
                f.h("Downloads/tree/nested/secret.kdbx")
            } else {
                fs::write(&p, "edit").unwrap();
                p.clone()
            };
            let r = ops::remove_items(&f.env, "test", "disk", &[i], mode, &ctl());
            assert!(
                changed.is_file() && r.done == 0 && !r.failed.is_empty(),
                "{r:?}"
            );
            if tree {
                fs::remove_file(changed).unwrap();
            }
            let i = reviewed(&f, &root, Scope::Manual);
            let r = ops::remove_items(&f.env, "test", "disk", &[i], mode, &ctl());
            assert!(!root.exists() && r.done == 1, "{r:?}");
        }
    }
}

#[test]
fn vendor_directory_never_replaces_a_reviewed_bundle() {
    let f = Fx::new();
    let a = f.app("Foo", "com.acme.Foo");
    let vendor = f.env.s("Applications/Acme");
    fs::create_dir(&vendor).unwrap();
    let app = vendor.join("Foo.app");
    fs::rename(&a, &app).unwrap();
    let data = f.h("Library/Caches/com.acme.Foo/user");
    let ds = f.file(vendor.join(".DS_Store/personal"), "mine");
    let p = plan(&f, &app);
    fs::rename(&app, &a).unwrap();
    let replacement = f.file(app.join("user"), "mine");
    let result = uninstall::run(&f.env, &[p], Mode::Erase, false, &ctl());
    assert!(
        replacement.exists() && ds.exists() && data.exists(),
        "{:?}",
        result.report
    );
    fs::rename(&app, f.env.s("replacement")).unwrap();
    fs::rename(&a, &app).unwrap();
    let p = plan(&f, &app);
    let result = uninstall::run(&f.env, &[p], Mode::Erase, false, &ctl());
    assert!(
        !app.exists() && ds.exists() && !data.exists(),
        "{:?}",
        result.report
    );
}

#[test]
fn unread_subtree_stays_closed() {
    let f = Fx::new();
    let personal = f.h("Downloads/tree/closed/secret.kdbx");
    let closed = personal.parent().unwrap();
    fs::set_permissions(closed, fs::Permissions::from_mode(0o0)).unwrap();
    let i = reviewed(&f, &f.env.h("Downloads/tree"), Scope::Manual);
    let result = ops::remove_items(
        &f.env,
        "test",
        "disk",
        std::slice::from_ref(&i),
        Mode::Erase,
        &ctl(),
    );
    assert!(
        i.unread && !i.active() && i.blocked.is_some() && closed.exists(),
        "{result:?} {i:?}"
    );
    assert_eq!(fs::metadata(closed).unwrap().mode() & 0o777, 0);
    fs::set_permissions(closed, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(fs::read(personal).unwrap(), b"data");
}

#[test]
fn invalid_settings_or_new_exclusion_stop_old_work() {
    let f = Fx::new();
    let p = f.h("Downloads/keep");
    let i = reviewed(&f, &p, Scope::Manual);
    let settings = f.env.data.join("settings.json");
    for text in [
        "{".to_string(),
        serde_json::json!({"exclusions":[p]}).to_string(),
    ] {
        f.file(&settings, &text);
        let r = ops::remove_items(
            &f.env,
            "test",
            "disk",
            std::slice::from_ref(&i),
            Mode::Erase,
            &ctl(),
        );
        assert!(p.exists() && !r.failed.is_empty(), "{r:?}");
    }
}

#[test]
fn linked_history_and_lock_are_not_written() {
    let f = Fx::new();
    let outside = f.h("Documents/file");
    let log = f.env.data.join("history/1.jsonl");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    symlink(&outside, &log).unwrap();
    assert!(Log::reopen(&f.env, 1).is_err());
    fs::remove_file(&log).unwrap();
    fs::hard_link(&outside, &log).unwrap();
    assert!(Log::reopen(&f.env, 1).is_err());
    symlink(&outside, f.env.data.join("lock")).unwrap();
    assert!(journal::Lock::take(&f.env).is_none());
    assert_eq!(fs::read(&outside).unwrap(), b"data");
}
#[test]
fn old_settings_cannot_authorize_a_profile_edit_or_self_removal() {
    let f = Fx::new();
    let profile = f.h(".zshrc");
    let own = f.h("Library/Caches/local.owl.app/user");
    crate::settings::Settings::update(&f.env, |s| {
        s.exclusions.extend([profile.clone(), own.clone()])
    })
    .unwrap();
    let step = Step::Lines {
        file: profile.clone(),
        lines: vec![(0, "data".into())],
    };
    let _ = crate::regs::apply(&f.env, &step);
    let _ = selfremove::run(&f.env);
    assert_eq!(fs::read(&profile).unwrap(), b"data");
    assert_eq!(fs::read(&own).unwrap(), b"data");
}

/// A download as Homebrew keeps it: the file, and a link that says what it is.
fn download(f: &Fx, link: &str, file: &str) -> PathBuf {
    let base = f.env.h("Library/Caches/Homebrew");
    let p = f.file(base.join("downloads").join(file), &"x".repeat(20_000));
    let link = base.join(link);
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    let up = if link.parent() == Some(&base) {
        "downloads"
    } else {
        "../downloads"
    };
    std::os::unix::fs::symlink(Path::new(up).join(file), &link).unwrap();
    p
}

#[test]
fn older_homebrew_downloads_go_and_the_newest_stays() {
    let f = Fx::new();
    let d = |l: &str, p: &str| download(&f, l, p);
    let old = [
        d("Cask/foo--1.9.dmg", "a1--Foo.dmg"),
        d("Cask/foo--1.10-beta1.dmg", "a2--Foo.dmg"),
        d(
            "jq--1.7.1.arm64_tahoe.bottle.tar.gz",
            "b1--jq--1.7.1.arm64_tahoe.bottle.tar.gz",
        ),
        d("jq_bottle_manifest--1.7.1", "b2--jq.manifest.json"),
    ];
    let stays = [
        d("Cask/foo--1.10.dmg", "a3--Foo.dmg"),
        d(
            "jq--1.7.1_1.arm64_tahoe.bottle.1.tar.gz",
            "b3--jq--1.7.1_1.arm64_tahoe.bottle.1.tar.gz",
        ),
        d("jq_bottle_manifest--1.7.1_1", "b4--jq.manifest.json"),
        // The only one, and a part of a package that has versions of its own.
        d("Cask/only--1.0.dmg", "c1--Only.dmg"),
        d("jq--docs--1.0.tar.gz", "c2--docs.tar.gz"),
        // Not to be compared: one bad version speaks for none of the package.
        d("Cask/bar--1.0.dmg", "d1--Bar.dmg"),
        d("Cask/bar--2.0.dmg", "d2--Bar.dmg"),
        d("Cask/bar--latest.dmg", "d3--Bar.dmg"),
        d("Cask/baz--2.1.dmg", "d4--Baz.dmg"),
        d("Cask/baz--2026.12.dmg", "d5--Baz.dmg"),
        // Named by an old and by a new link.
        d("Cask/two--1.0.dmg", "e1--Two.dmg"),
        d("Cask/two--2.0.dmg", "e2--Two.dmg"),
        // No link names it.
        f.h("Library/Caches/Homebrew/downloads/z--lost.dmg"),
    ];
    let base = f.env.h("Library/Caches/Homebrew");
    std::os::unix::fs::symlink("../downloads/e1--Two.dmg", base.join("Cask/other--3.0.dmg"))
        .unwrap();
    f.file(base.join("api/list.json"), &"x".repeat(20_000));
    let mut v: Vec<Item> = clean::scan(&f.env, &ctl())
        .into_iter()
        .flat_map(|g| g.items)
        .collect();
    // No folder is listed together with something in it.
    for a in &v {
        assert!(
            !v.iter()
                .any(|b| a.path != b.path && b.path.starts_with(&a.path)),
            "{}",
            a.path.display()
        );
    }
    let on = |v: &[Item], p: &Path| v.iter().any(|i| i.path == p && i.active());
    for p in &old {
        assert!(on(&v, p), "{}", p.display());
    }
    // Also not when everything is chosen at once.
    v.iter_mut().for_each(|i| i.select_with_all(true));
    for p in &stays {
        assert!(!on(&v, p), "{}", p.display());
    }
    let r = ops::remove_items(&f.env, "Clean", "clean", &v, Mode::Recoverable, &ctl());
    assert!(r.failed.is_empty(), "{r:?}");
    assert!(old.iter().all(|p| !p.exists()) && stays.iter().all(|p| p.exists()));
    // Once the newest is alone, the folder is one entry again.
    assert!(crate::brew::kept(&f.env).iter().all(|k| k.newer.is_none()));
}

#[test]
fn a_file_waits_for_the_app_that_uses_it_and_goes_after_it() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    // A real process that runs from inside the app.
    let exe = app.join("Contents/MacOS/Foo Helper");
    std::fs::copy("/bin/sleep", &exe).unwrap();
    let signed = std::process::Command::new("/usr/bin/codesign")
        .args(["-s", "-", "-f"])
        .arg(&exe)
        .output()
        .unwrap();
    assert!(signed.status.success(), "{signed:?}");
    let mut p = std::process::Command::new(&exe).arg("30").spawn().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(200));
    let big = std::fs::File::create({
        let d = f.env.h("Library/Caches/com.acme.Foo");
        std::fs::create_dir_all(&d).unwrap();
        d.join("c")
    })
    .unwrap();
    std::io::Write::write_all(&mut (&big), &vec![1; 60_000_000]).unwrap();
    drop(big);
    f.file(
        f.env.h("Library/Caches/com.acme.Bar/c"),
        &"x".repeat(20_000),
    );
    let all: Vec<Item> = clean::scan(&f.env, &ctl())
        .into_iter()
        .flat_map(|g| g.items)
        .collect();
    let v = clean::waiting(all.iter());
    assert!(
        v.len() == 1 && v[0].0 == app && v[0].1 >= 60_000_000,
        "{v:?}"
    );
    let mine: Vec<Item> = all.into_iter().filter(|i| i.waits.is_some()).collect();
    assert!(mine.len() == 1 && !mine[0].active());
    // Still open: nothing changes.
    assert!(!clean::again(&f.env, mine.clone(), &ctl())[0].active());
    p.kill().unwrap();
    p.wait().unwrap();
    let now = clean::again(&f.env, mine, &ctl());
    assert!(now[0].active() && now[0].waits.is_none(), "{now:?}");
    let r = ops::remove_items(&f.env, "Clean", "clean", &now, Mode::Recoverable, &ctl());
    assert_eq!(r.done, 1, "{r:?}");
}
