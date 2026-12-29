//! What could not be read or done is reported.
use super::fx::Fx;
use crate::fsutil::Ctl;
use crate::journal::{Mode, Step};
use crate::sys::sqlite;
use crate::{disk, purge, regs, selfremove, trace, uninstall};
use std::fs;
use std::os::unix::fs::PermissionsExt;

fn ctl() -> Ctl {
    Ctl::default()
}

#[test]
fn verify_reports_unreadable_non_vendor_parent_and_separates_root_only() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let random = f.env.h("Library/Application Support/Random");
    let inside = f.file(random.join("com.acme.Foo/work"), "data");
    fs::set_permissions(&random, fs::Permissions::from_mode(0o0)).unwrap();
    let p = uninstall::plan(&f.env, &app, &ctl()).unwrap();
    let out = uninstall::run(&f.env, &[p], Mode::Recoverable, false, &ctl());
    fs::set_permissions(&random, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(inside.exists());
    let r = &out.residue[0].1;
    assert!(
        r.unchecked
            .iter()
            .any(|l| l.what.contains("Random") && !l.root_only),
        "{r:?}"
    );
    assert!(r.has_non_root_unchecked());

    // Root-only folder is reported with root_only = true and does NOT cause non-root unchecked.
    let mut root_plan =
        uninstall::plan(&f.env, &f.app("RootApp", "com.acme.RootApp"), &ctl()).unwrap();
    root_plan.unread.push(f.env.s("private/var/root/Library"));
    let root_dir = f.env.s("private/var/root/Library/Preferences");
    fs::create_dir_all(&root_dir).unwrap();
    fs::set_permissions(&root_dir, fs::Permissions::from_mode(0o0)).unwrap();
    let res = uninstall::verify(
        &f.env,
        &root_plan,
        &[&root_plan],
        &crate::ops::Report::default(),
    );
    fs::set_permissions(&root_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let entry = res
        .unchecked
        .iter()
        .find(|l| l.what.contains("private/var/root"))
        .expect("root-only folder must still be listed");
    assert!(entry.root_only);
    assert!(!entry.action.contains("Allow Full Disk Access"));
    assert!(
        !res.unchecked
            .iter()
            .any(|l| l.what.contains(&f.env.data.display().to_string()))
    );
}

#[test]
fn verify_keeps_tracking_bom_files_after_receipt_is_deleted() {
    let f = Fx::new();
    let app = f.app("BomApp", "com.acme.BomApp");
    let stray = f.s("Users/Shared/stray.txt");
    let rdir = f.env.s("private/var/db/receipts");
    f.file(
        rdir.join("com.acme.BomApp.plist"),
        r#"<?xml version="1.0"?><plist version="1.0"><dict><key>PackageIdentifier</key><string>com.acme.BomApp</string><key>InstallPrefixPath</key><string>/</string></dict></plist>"#,
    );
    f.file(
        rdir.join("com.acme.BomApp.bom"),
        "./Applications/BomApp.app\n./Users/Shared/stray.txt\n",
    );
    let mut p = uninstall::plan(&f.env, &app, &ctl()).unwrap();
    if let Some(i) = p.items.iter_mut().find(|i| i.path == stray) {
        i.selected = false;
    } else {
        panic!("stray.txt must be found from BOM");
    }
    let out = uninstall::run(&f.env, &[p], Mode::Erase, false, &ctl());
    assert!(stray.exists());
    let res = &out.residue[0].1;
    assert!(
        res.left.iter().any(|l| l.what.contains("stray.txt")),
        "deleted receipt must not hide kept file: {res:?}"
    );
}

#[test]
fn nested_apps_get_launch_services_unregister_steps() {
    let f = Fx::new();
    let app = f.app("Main", "com.acme.Main");
    let child = app.join("Contents/Library/LoginItems/Helper.app");
    f.file(
        child.join("Contents/Info.plist"),
        &super::fx::info("Helper", "com.acme.Main.helper"),
    );
    f.file(child.join("Contents/MacOS/Helper"), "#!/bin/sh\n");
    let nested = regs::nested_apps(&app);
    assert_eq!(nested, vec![child.clone()]);
    let id = crate::identity::Identity::of(&f.env, &app).unwrap();
    let found = regs::find(&f.env, &id, &[], &[]);
    assert!(
        found
            .iter()
            .any(|r| matches!(&r.step, Step::Unregister { app: a } if a == &child))
    );
}

#[test]
fn sqlite_returns_none_on_step_error_after_first_row() {
    let f = Fx::new();
    let db = f.env.h("Library/Application Support/test.sqlite");
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let ok = std::process::Command::new("/usr/bin/sqlite3")
        .arg(&db)
        .arg("CREATE TABLE t(x INT); INSERT INTO t VALUES(1);")
        .status()
        .unwrap();
    assert!(ok.success());
    assert_eq!(
        sqlite::query(&db, "SELECT x FROM t"),
        Some(vec![vec!["1".into()]])
    );
    assert_eq!(
        sqlite::query(&db, "SELECT 1 UNION ALL SELECT abs(-9223372036854775808)"),
        None
    );
}

#[test]
fn disk_and_projects_report_unreadable_directories() {
    let f = Fx::new();
    let secret = f.env.h("code/secret");
    let big = "x".repeat(1_200_000);
    f.file(secret.join("a.bin"), &big);
    f.file(secret.join("b.bin"), &big);
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o0)).unwrap();

    let (_, u_large) = disk::large_checked(&f.env, &f.env.h("code"), 1_000_000, 0, &ctl());
    let (_, u_dup) = disk::duplicates_checked(
        &f.env,
        std::slice::from_ref(&f.env.h("code")),
        1_000_000,
        &ctl(),
    );
    let (_, u_search) = disk::search_checked(&f.env, &f.env.h("code"), "a.bin", 10, &ctl());
    let (_, u_proj) = purge::scan_checked(&f.env, Some(f.env.h("code")), &ctl());
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o700)).unwrap();

    assert!(u_large.contains(&secret));
    assert!(u_dup.contains(&secret));
    assert!(u_search.contains(&secret));
    assert!(u_proj.contains(&secret));
}

#[test]
fn self_remove_reports_unreadable_diagnostic_folder_and_binarycookies() {
    let f = Fx::new();
    let retired = f.env.h("Library/Logs/DiagnosticReports/Retired");
    f.file(retired.join("owl-123.ips"), selfremove::BUNDLE_ID);
    let cookies = f.h(&format!(
        "Library/HTTPStorages/{}.binarycookies",
        selfremove::BUNDLE_ID
    ));
    let (traces, _) = selfremove::traces_checked(&f.env);
    assert!(traces.contains(&cookies));
    fs::set_permissions(&retired, fs::Permissions::from_mode(0o0)).unwrap();
    let res = selfremove::run(&f.env).unwrap();
    fs::set_permissions(&retired, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        res.unchecked.iter().any(|l| l.what.contains("Retired")),
        "{res:?}"
    );
}

#[test]
fn trace_cancel_and_forget_return_errors_on_readonly_dir() {
    let f = Fx::new();
    trace::begin(&f.env).unwrap();
    let tdir = f.env.data.join("trace");
    fs::set_permissions(&tdir, fs::Permissions::from_mode(0o500)).unwrap();
    assert!(trace::cancel(&f.env).is_err());
    fs::set_permissions(&tdir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(trace::pending(&f.env).is_some());
    trace::cancel(&f.env).unwrap();
    assert!(trace::pending(&f.env).is_none());
}

#[test]
fn multiple_apps_editing_consecutive_shell_lines_both_succeed() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let keep = f.app("Keep", "com.acme.Keep");
    let zshrc = f.h(".zshrc");
    fs::write(
        &zshrc,
        format!(
            "alias foo='{}/Contents/MacOS/Foo'\nalias keep='{}/Contents/MacOS/Keep'\nexport OK=1\n",
            foo.display(),
            keep.display()
        ),
    )
    .unwrap();
    let mut plans = uninstall::plan_many(&f.env, &[foo, keep], &ctl()).unwrap();
    for p in &mut plans {
        for r in &mut p.regs {
            if matches!(r.step, Step::Lines { .. }) {
                r.selected = true;
            }
        }
    }
    let out = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    let text = fs::read_to_string(&zshrc).unwrap();
    assert!(!text.contains("alias foo="), "{text}");
    assert!(!text.contains("alias keep="), "{text}");
    assert!(text.contains("export OK=1"));
    assert!(out.report.failed.is_empty(), "{:?}", out.report.failed);
}

#[test]
fn trace_save_does_not_advance_event_when_known_write_fails() {
    let f = Fx::new();
    let tdir = f.env.data.join("trace");
    fs::create_dir_all(&tdir).unwrap();
    // Create a symlink at known.tmp so write fails or make dir read-only after seeding event.
    let follower = trace::Follower::new(&f.env);
    fs::set_permissions(&tdir, fs::Permissions::from_mode(0o500)).unwrap();
    follower.see(vec![crate::sys::fsevents::Event {
        id: 999,
        path: f.env.h("Library/Application Support/newitem"),
        flags: crate::sys::fsevents::CREATED | crate::sys::fsevents::MUST_SCAN,
    }]);
    drop(follower);
    fs::set_permissions(&tdir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        !tdir.join("event.json").exists(),
        "event checkpoint must not advance when persistence fails"
    );
}
