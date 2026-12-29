//! Traces outside an app's usual folders, and open files in Clean.
use super::fx::Fx;
use crate::fsutil::{self, Ctl};
use crate::item::Certainty;
use crate::journal::Mode;
use crate::uninstall::{self, Plan};
use crate::{clean, ops};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

const MAC: &str = "26C61769-88B2-5465-AD2A-38C2F7F12533";

fn ctl() -> Ctl {
    Ctl::default()
}

fn plan(f: &Fx, app: &Path) -> Plan {
    uninstall::plan(&f.env, app, &ctl()).unwrap()
}

fn chosen(p: &Plan, at: &Path) -> bool {
    p.items.iter().any(|i| i.path == at && i.active())
}

fn listed(p: &Plan, at: &Path) -> bool {
    p.items.iter().any(|i| i.path == at)
}

fn run(f: &Fx, p: Plan, mode: Mode) -> uninstall::Outcome {
    uninstall::run(&f.env, &[p], mode, false, &ctl())
}

#[test]
fn a_vendor_folder_with_only_this_app_goes_and_comes_back_whole() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let vendor = f.env.h("Library/Application Support/Acme Software");
    f.file(vendor.join("com.acme.Foo/data"), "x");
    f.file(vendor.join(".DS_Store"), "finder");
    fs::create_dir(vendor.join("com.acme.shared")).unwrap();
    fs::set_permissions(&vendor, fs::Permissions::from_mode(0o750)).unwrap();
    let before = super::fx::state(&vendor);
    let p = plan(&f, &app);
    assert!(chosen(&p, &vendor), "{:?}", p.items);
    assert!(!listed(&p, &vendor.join("com.acme.Foo")));
    let out = run(&f, p, Mode::Recoverable);
    assert!(!vendor.exists(), "{:?}", out.report);
    assert!(out.residue[0].1.left.is_empty(), "{:?}", out.residue);
    let r = ops::undo(&f.env, out.report.ids[0], &ctl());
    assert!(r.failed.is_empty(), "{r:?}");
    assert_eq!(super::fx::state(&vendor), before);
}

#[test]
fn a_vendor_folder_with_anything_else_stays() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let own = f.h("Library/Application Support/Acme/com.acme.Foo/data");
    let other = f.h("Library/Application Support/Acme/licence.key");
    // A folder that merely has a file named .DS_Store as a folder holds data too.
    let own2 = f.h("Library/Caches/Acme/com.acme.Foo/data");
    let odd = f.h("Library/Caches/Acme/.DS_Store/personal");
    // Not this developer's folder.
    let own3 = f.h("Library/Logs/Somebody/com.acme.Foo/data");
    let p = plan(&f, &app);
    for x in [&own, &own2, &own3] {
        assert!(chosen(&p, x.parent().unwrap()), "{x:?}");
        assert!(!listed(&p, x.parent().unwrap().parent().unwrap()), "{x:?}");
    }
    let out = run(&f, p, Mode::Erase);
    assert!(other.exists() && odd.exists(), "{:?}", out.report);
    assert!(!own.exists() && !own2.exists() && !own3.exists());
}

#[test]
fn a_vendor_folder_stays_while_a_sibling_is_installed() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    f.app("Bar", "com.acme.Bar");
    let own = f.h("Library/Application Support/Acme/com.acme.Foo/data");
    let vendor = f.env.h("Library/Application Support/Acme");
    let p = plan(&f, &app);
    assert!(chosen(&p, own.parent().unwrap()));
    assert!(!listed(&p, &vendor));
}

#[test]
fn a_vendor_folder_changed_after_the_preview_is_kept() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    f.h("Library/Application Support/Acme/com.acme.Foo/data");
    let vendor = f.env.h("Library/Application Support/Acme");
    let p = plan(&f, &app);
    assert!(chosen(&p, &vendor));
    let late = f.file(vendor.join("someone-else"), "mine");
    let out = run(&f, p, Mode::Erase);
    assert!(late.exists());
    assert!(!out.residue[0].1.left.is_empty(), "{:?}", out.residue);
}

#[test]
fn apps_leaving_together_leave_no_empty_folder() {
    let f = Fx::new();
    f.app("Acme/Foo", "com.acme.Foo");
    f.app("Acme/Bar", "com.acme.Bar");
    let apps = ["Foo", "Bar"].map(|n| f.env.s("Applications/Acme").join(format!("{n}.app")));
    f.h("Library/Application Support/Acme/com.acme.Foo/a");
    f.h("Library/Application Support/Acme/com.acme.Bar/b");
    let folders = [
        f.env.s("Applications/Acme"),
        f.env.h("Library/Application Support/Acme"),
    ];
    let plans = uninstall::plan_many(&f.env, &apps, &ctl()).unwrap();
    let out = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    for d in &folders {
        assert!(!d.exists(), "{d:?} {:?}", out.report);
    }
    for id in out.report.ids.iter().rev() {
        let r = ops::undo(&f.env, *id, &ctl());
        assert!(r.failed.is_empty(), "{r:?}");
    }
    assert!(apps.iter().all(|a| a.exists()));
    assert!(folders[1].join("com.acme.Foo/a").exists());
    assert!(folders[1].join("com.acme.Bar/b").exists());
}

#[test]
fn an_empty_folder_owl_cannot_remove_is_reported() {
    let f = Fx::new();
    f.app("Acme/Foo", "com.acme.Foo");
    let app = f.env.s("Applications/Acme/Foo.app");
    let mut p = plan(&f, &app);
    // As if the parent could not be written to: the app is gone, its folder is still there.
    p.items.retain(|i| i.path == app);
    fs::remove_dir_all(&app).unwrap();
    let r = uninstall::verify(&f.env, &p, &[&p], &ops::Report::default());
    let folder = f.env.pretty(app.parent().unwrap());
    assert!(r.left.iter().any(|l| l.what == folder), "{:?}", r.left);
}

#[test]
fn crash_records_belong_to_the_program_they_name() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    f.app("Bar", "org.bar.Bar");
    let at = |n: &str| {
        f.h(&format!(
            "Library/Application Support/CrashReporter/{n}_{MAC}.plist"
        ))
    };
    let (own, bar, all, longer) = (at("Foo"), at("Bar"), at("Intervals"), at("Foo Fighter"));
    let p = plan(&f, &app);
    assert!(chosen(&p, &own), "{:?}", p.items);
    assert!([&bar, &all, &longer].iter().all(|x| !listed(&p, x)));
    let out = run(&f, p, Mode::Erase);
    assert!(!own.exists() && bar.exists() && all.exists() && longer.exists());
    assert!(out.residue[0].1.left.is_empty(), "{:?}", out.residue);
}

#[test]
fn text_reports_say_which_app_they_are_about() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let at = |n: &str, id: &str| {
        f.file(
            f.env.s("Library/Logs/DiagnosticReports").join(n),
            &format!("Date/Time: now\n\nCommand:    Foo\nIdentifier:       {id}\nVersion: 1\n"),
        )
    };
    let own = at("Foo_2026-12-27-212029_Mac.diag", "com.acme.Foo");
    let other = at("Foo_2026-12-27-212030_Mac.diag", "org.other.Foo");
    let unsure = at("Foo_2026-12-27-212031_Mac.diag", "Foo");
    let p = plan(&f, &app);
    assert!(chosen(&p, &own), "{:?}", p.items);
    assert!(!listed(&p, &other));
    assert!(listed(&p, &unsure) && !chosen(&p, &unsure));
}

/// A cask `token` that installed `app`, with its download in Homebrew's cache.
fn cask(f: &Fx, token: &str, app: &Path, file: &str) -> (PathBuf, PathBuf) {
    let room = f.env.s("opt/homebrew/Caskroom").join(token).join("1.0");
    fs::create_dir_all(&room).unwrap();
    symlink(app, room.join(fsutil::name(app))).unwrap();
    let cache = f.env.h("Library/Caches/Homebrew");
    let target = f.file(cache.join("downloads").join(file), "dmg");
    fs::create_dir_all(cache.join("Cask")).unwrap();
    let link = cache.join("Cask").join(format!("{token}--1.0.dmg"));
    symlink(Path::new("../downloads").join(file), &link).unwrap();
    (link, target)
}

#[test]
fn homebrew_downloads_of_the_cask_go_and_others_stay() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let bar = f.app("Bar", "org.bar.Bar");
    let (link, file) = cask(&f, "foo", &app, "aa--Foo.dmg");
    let (link2, file2) = cask(&f, "foo-beta", &bar, "bb--Foo.dmg");
    // A link of the same name that leads elsewhere is not followed.
    let secret = f.h("Documents/secret");
    let bad = f.env.h("Library/Caches/Homebrew/Cask/foo--2.0.dmg");
    symlink(&secret, &bad).unwrap();
    let p = plan(&f, &app);
    assert!(chosen(&p, &link) && chosen(&p, &file), "{:?}", p.items);
    assert!(
        [&link2, &file2, &secret, &bad]
            .iter()
            .all(|x| !listed(&p, x))
    );
    let out = run(&f, p, Mode::Recoverable);
    assert!(!fsutil::exists(&link) && !file.exists(), "{:?}", out.report);
    assert!(fsutil::exists(&link2) && file2.exists() && secret.exists());
    let r = ops::undo(&f.env, out.report.ids[0], &ctl());
    assert!(
        r.failed.is_empty() && link.exists() && file.exists(),
        "{r:?}"
    );
}

#[test]
fn a_download_two_casks_share_stays() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let bar = f.app("Bar", "org.bar.Bar");
    let (link, file) = cask(&f, "foo", &app, "aa--Suite.dmg");
    cask(&f, "bar", &bar, "aa--Suite.dmg");
    let p = plan(&f, &app);
    assert!(chosen(&p, &link) && !listed(&p, &file));
}

#[test]
fn updater_downloads_and_logs_of_electron_apps_are_found() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let res = app.join("Contents/Resources");
    f.file(
        res.join("app-update.yml"),
        "provider: s3\nupdaterCacheDirName: '@acmefoo-updater'\n",
    );
    f.file(
        res.join("app/package.json"),
        r#"{"name":"acme-foo-desktop"}"#,
    );
    fs::create_dir_all(app.join("Contents/Frameworks/Electron Framework.framework")).unwrap();
    let own = f.h("Library/Caches/@acmefoo-updater/pending/x.zip");
    let logs = f.h("Library/Logs/acme-foo-desktop/main.log");
    let other = f.h("Library/Caches/bar-updater/pending/x.zip");
    let p = plan(&f, &app);
    assert!(
        chosen(&p, &f.env.h("Library/Caches/@acmefoo-updater")),
        "{:?}",
        p.items
    );
    assert!(chosen(&p, logs.parent().unwrap()));
    assert!(!listed(&p, &f.env.h("Library/Caches/bar-updater")));

    // Another app with the same updater folder keeps it.
    let bar = f.app("Bar", "org.bar.Bar");
    f.file(
        bar.join("Contents/Resources/app-update.yml"),
        "updaterCacheDirName: \"@acmefoo-updater\"\n",
    );
    let p = plan(&f, &app);
    assert!(!chosen(&p, &f.env.h("Library/Caches/@acmefoo-updater")));
    assert!(own.exists() && other.exists());
}

#[test]
fn an_updater_folder_name_never_leads_elsewhere() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    for bad in ["../Preferences", "..", "", "/", "a/b"] {
        f.file(
            app.join("Contents/Resources/app-update.yml"),
            &format!("updaterCacheDirName: {bad}\n"),
        );
        assert_eq!(crate::identity::updater_cache(&app), None, "{bad}");
    }
}

#[test]
fn hidden_names_with_the_bundle_id_are_found() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    f.app("Food", "com.acme.Food");
    let own = f.h("Library/Application Support/.com.acme.Foo.a1b2c3/x");
    let other = f.h("Library/Application Support/.com.acme.Food.a1b2c3/x");
    let p = plan(&f, &app);
    assert!(chosen(&p, own.parent().unwrap()), "{:?}", p.items);
    assert!(!listed(&p, other.parent().unwrap()));
}

#[test]
fn a_name_alone_is_still_not_enough() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let dir = f
        .h("Library/Application Support/Foo/x")
        .parent()
        .unwrap()
        .to_path_buf();
    let p = plan(&f, &app);
    let i = p.items.iter().find(|i| i.path == dir).unwrap();
    assert!(!i.selected && i.certainty != Certainty::Certain, "{i:?}");
}

#[test]
fn clean_leaves_a_cache_with_an_open_file_however_deep_and_full() {
    let f = Fx::new();
    let dir = f.env.h("Library/Caches/org.demo.busy");
    // More files than the old check looked at.
    for n in 0..200 {
        f.file(dir.join(format!("a{n}")), "0123456789");
    }
    let held = f.file(dir.join("z/deep/er/held"), &"x".repeat(9000));
    let free = f.file(f.env.h("Library/Caches/org.demo.free/x"), &"x".repeat(9000));
    let open = fs::File::open(&held).unwrap();
    let find = |g: &[clean::Group], p: &Path| {
        g.iter()
            .flat_map(|g| &g.items)
            .find(|i| i.path == p)
            .unwrap()
            .clone()
    };
    let g = clean::scan(&f.env, &ctl());
    let busy = find(&g, &dir);
    assert_eq!(busy.blocked.as_deref(), Some(clean::OPEN));
    assert!(find(&g, free.parent().unwrap()).active());

    drop(open);
    let g = clean::scan(&f.env, &ctl());
    let calm = find(&g, &dir);
    assert!(calm.active(), "{calm:?}");
    // Opened between the scan and the removal.
    let _open = fs::File::open(&held).unwrap();
    let r = ops::remove_items(&f.env, "test", "clean", &[calm], Mode::Erase, &ctl());
    assert!(
        held.exists() && r.failed.iter().any(|x| x.why == clean::OPEN),
        "{r:?}"
    );
}

#[test]
fn launch_services_records_in_emptied_data_folders_are_recognized() {
    let out = "\
path:   /Users/me/Library/Application Support/discord/app-1/Discord.app (0x10)\n\
path:   /Users/me/Library/Application Support/discord2/Discord.app (0x20)\n";
    assert_eq!(
        crate::regs::parse_lsregister_paths(
            out,
            Path::new("/Users/me/Library/Application Support/discord")
        ),
        vec![PathBuf::from(
            "/Users/me/Library/Application Support/discord/app-1/Discord.app"
        )]
    );
}

#[test]
fn window_lists_name_the_places_they_could_not_read() {
    let f = Fx::new();
    f.h("work/open/x");
    let shut = f.h("work/shut/x").parent().unwrap().to_path_buf();
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
    let (v, unread) = crate::purge::scan_checked(&f.env, Some(f.env.h("work")), &Ctl::default());
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o700)).unwrap();
    let g = crate::ui::items::listed(&f.env, "Project build files", v, &unread);
    assert_eq!(g.len(), 1);
    assert!(g[0].about.contains("~/work/shut"), "{}", g[0].about);
    crate::i18n::set(crate::i18n::Lang::Vi);
    let vi = crate::i18n::tr(&g[0].about);
    crate::i18n::set(crate::i18n::Lang::En);
    assert!(!vi.contains("Owl could not"), "{vi}");
    assert!(
        crate::ui::items::listed(&f.env, "Large files", vec![], &[])[0]
            .about
            .is_empty()
    );
}

#[test]
fn a_mark_of_macos_names_an_app_only_when_nothing_else_has_it() {
    use crate::find::whose;
    let other = |v: &str, m| (v.to_owned(), m);
    let me = "com.acme";
    // Learned from its own data, and nobody else has it.
    assert_eq!(
        whose(Some(7), Some(1), me, &[other("com.b", Some(1))]),
        Some((7, true))
    );
    // The bundle only carries what installed it, so this never selects anything by itself.
    assert_eq!(whose(None, Some(1), me, &[]), Some((1, false)));
    assert_eq!(whose(Some(1), Some(1), me, &[]), Some((1, false)));
    // Another app of the developer has it: no proof. Another developer: useless.
    assert_eq!(
        whose(Some(7), None, me, &[other(me, Some(7))]),
        Some((7, false))
    );
    assert_eq!(
        whose(
            Some(7),
            None,
            me,
            &[other(me, Some(7)), other("com.b", Some(7))]
        ),
        None
    );
    assert_eq!(whose(None, None, me, &[other("com.b", None)]), None);
}

#[test]
fn notification_settings_are_named_and_never_touched() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.foo");
    let id = crate::identity::Identity::of(&f.env, &app).unwrap();
    let look = || crate::regs::notifications(&f.env, &id);
    assert_eq!(look(), None);
    let list = |b: &str| {
        format!(
            "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>apps</key><array><dict><key>bundle-id</key><string>{b}</string></dict></array></dict></plist>"
        )
    };
    let p = f.env.h("Library/Group Containers/group.com.apple.usernoted/Library/Preferences/group.com.apple.usernoted.plist");
    f.file(&p, &list("com.acme.foobar"));
    assert_eq!(look(), Some(false));
    f.file(&p, &list("com.acme.Foo"));
    assert_eq!(look(), Some(true));
    let before = fs::read(&p).unwrap();
    let plan = uninstall::plan(&f.env, &app, &Ctl::default()).unwrap();
    assert!(
        plan.manual
            .iter()
            .any(|m| m.what == "Notification settings")
    );
    let o = uninstall::run(&f.env, &[plan], Mode::Recoverable, false, &Ctl::default());
    assert!(
        o.residue[0]
            .1
            .left
            .iter()
            .any(|l| l.what == "Notification settings")
    );
    assert_eq!(fs::read(&p).unwrap(), before);
    fs::set_permissions(&p, fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(look(), None);
}
