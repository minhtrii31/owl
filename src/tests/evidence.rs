//! What counts as proof that something belongs to an app or can be made again, and what stays.
use super::fx::Fx;
use crate::fsutil::{self, Ctl};
use crate::identity::{self, Identity};
use crate::item::{Certainty, Item};
use crate::journal::Mode;
use crate::{brew, clean, disk, find, ops, purge, trace, uninstall};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn ctl() -> Ctl {
    Ctl::default()
}

fn plan(f: &Fx, app: &Path) -> uninstall::Plan {
    uninstall::plan(&f.env, app, &ctl()).unwrap()
}

fn find_item<'a>(p: &'a uninstall::Plan, path: &Path) -> Option<&'a Item> {
    p.items.iter().find(|i| i.path == path)
}

fn touch_old(p: &Path, ts: &str) {
    let s = Command::new("/usr/bin/touch")
        .args(["-t", ts])
        .arg(p)
        .status()
        .unwrap();
    assert!(s.success());
}

fn set_xattr(p: &Path, name: &str, data: &[u8]) {
    let c_p = fsutil::cstr(p).unwrap();
    let c_n = fsutil::cstr(name).unwrap();
    // SAFETY: valid C strings and buffer slice.
    let r = unsafe {
        libc::setxattr(
            c_p.as_ptr(),
            c_n.as_ptr(),
            data.as_ptr().cast(),
            data.len(),
            0,
            0,
        )
    };
    assert_eq!(r, 0, "{}", std::io::Error::last_os_error());
}

#[test]
fn clean_blocks_precious_nested_data_and_git_checkouts() {
    let f = Fx::new();
    let big = "x".repeat(20_000);
    let photos = f.file(
        f.env
            .h("Library/Caches/Images/Photos.photoslibrary/database"),
        &big,
    );
    let vault = f.file(f.env.h("Library/Logs/NonProd/one.kdbx"), &big);
    let git = f.file(f.env.h(".cargo/git/checkouts/A/.git/HEAD"), &big);
    let normal = f.file(f.env.h("Library/Caches/com.acme.Clean/cache.bin"), &big);

    let groups = clean::scan(&f.env, &ctl());
    let items: Vec<Item> = groups.into_iter().flat_map(|g| g.items).collect();
    for bad in [
        f.env.h("Library/Caches/Images"),
        f.env.h("Library/Logs/NonProd"),
        f.env.h(".cargo/git/checkouts"),
    ] {
        let i = items
            .iter()
            .find(|i| i.path == bad)
            .expect("precious cache listed");
        assert!(
            !i.active() && i.blocked.is_some(),
            "should block {}: {i:?}",
            bad.display()
        );
    }
    let ok = items
        .iter()
        .find(|i| i.path == normal.parent().unwrap())
        .expect("normal cache listed");
    assert!(ok.active());
    ops::remove_items(&f.env, "Clean", "clean", &items, Mode::Erase, &ctl());
    assert!(photos.exists() && vault.exists() && git.exists());
    assert!(!normal.exists());
}

#[test]
fn browser_cache_requires_real_chromium_profile() {
    let f = Fx::new();
    let big = "x".repeat(20_000);
    // Weak unrelated app with Preferences + Cache and self-proving Crashpad.
    f.file(
        f.env.h("Library/Application Support/Notes/Preferences"),
        "not json",
    );
    let notes_cache = f
        .file(f.env.h("Library/Application Support/Notes/Cache/c"), &big)
        .parent()
        .unwrap()
        .to_path_buf();
    let lone_crash = f
        .file(f.env.h("Library/Application Support/Tool/Crashpad/c"), &big)
        .parent()
        .unwrap()
        .to_path_buf();
    // Valid Chromium profile with Local State.
    f.file(
        f.env.h("Library/Application Support/MyBrowser/Local State"),
        "{}",
    );
    let real_cache = f
        .file(
            f.env
                .h("Library/Application Support/MyBrowser/Code Cache/c"),
            &big,
        )
        .parent()
        .unwrap()
        .to_path_buf();
    // Valid Chromium profile with two independent markers (without Local State).
    f.file(
        f.env
            .h("Library/Application Support/AltBrowser/Preferences"),
        "{}",
    );
    f.file(
        f.env.h("Library/Application Support/AltBrowser/History"),
        "db",
    );
    let alt_cache = f
        .file(
            f.env.h("Library/Application Support/AltBrowser/GPUCache/c"),
            &big,
        )
        .parent()
        .unwrap()
        .to_path_buf();

    let groups = clean::scan(&f.env, &ctl());
    let web: Vec<&Item> = groups
        .iter()
        .filter(|g| g.key == "web")
        .flat_map(|g| &g.items)
        .collect();
    assert!(!web.iter().any(|i| i.path == notes_cache));
    assert!(!web.iter().any(|i| i.path == lone_crash));
    assert!(web.iter().any(|i| i.path == real_cache && i.active()));
    assert!(web.iter().any(|i| i.path == alt_cache && i.active()));
}

#[test]
fn partial_downloads_do_not_take_folders_or_newly_arrived_part_files() {
    let f = Fx::new();
    let big = "x".repeat(20_000);
    let proj = f.file(f.env.h("Downloads/Projects.part/plan.md"), &big);
    touch_old(&proj, "202001010000");
    touch_old(proj.parent().unwrap(), "202001010000");
    let archived = f.file(f.env.h("Downloads/archived.part"), &big);
    touch_old(&archived, "202001010000");

    let groups = clean::scan(&f.env, &ctl());
    let partial: Vec<&Item> = groups
        .iter()
        .filter(|g| g.key == "partial")
        .flat_map(|g| &g.items)
        .collect();
    assert!(
        !partial
            .iter()
            .any(|i| i.path == proj.parent().unwrap() && i.active())
    );
    assert!(!partial.iter().any(|i| i.path == archived && i.active()));
}

#[test]
fn projects_ignore_empty_gradle_block_tfstate_and_use_recursive_mtime() {
    let f = Fx::new();
    let big = "x".repeat(1_200_000);
    // Empty build.gradle next to build/original.mp4.
    f.file(f.env.h("code/app/build.gradle"), "");
    let orig = f.file(f.env.h("code/app/build/original.mp4"), &big);
    touch_old(&f.env.h("code/app"), "202001010000");
    touch_old(&orig, "202001010000");
    // Terraform directory containing state.
    f.file(f.env.h("code/tf/main.tf"), "");
    f.file(f.env.h("code/tf/.terraform/providers/p"), &big);
    f.file(
        f.env.h("code/tf/.terraform/terraform.tfstate"),
        r#"{"version":4}"#,
    );
    // node_modules whose deep child was modified today.
    f.file(f.env.h("code/js/package.json"), "{}");
    let deep = f.file(f.env.h("code/js/node_modules/component/lib.bin"), &big);
    let s = Command::new("/usr/bin/find")
        .arg(f.env.h("code/js"))
        .args(["-exec", "/usr/bin/touch", "-t", "202001010000", "{}", "+"])
        .status()
        .unwrap();
    assert!(s.success());
    fs::write(&deep, format!("{big}!")).unwrap();

    let v = purge::scan(&f.env, None, &ctl());
    assert!(!v.iter().any(|i| i.path == f.env.h("code/app/build")));
    let tf = v
        .iter()
        .find(|i| i.path == f.env.h("code/tf/.terraform"))
        .expect("terraform listed as blocked");
    assert!(!tf.active() && tf.blocked.as_deref().unwrap_or("").contains("state"));
    let js = v
        .iter()
        .find(|i| i.path == f.env.h("code/js/node_modules"))
        .expect("js listed");
    assert!(!js.selected && js.why.contains("today"), "{js:?}");
}

#[test]
fn duplicates_compare_resource_forks_and_custom_xattrs() {
    let f = Fx::new();
    let d = f.env.h("Documents/dups");
    let body = "z".repeat(1_200_000);
    let a = f.file(d.join("a.bin"), &body);
    let b = f.file(d.join("b.bin"), &body);
    set_xattr(&a, "com.apple.ResourceFork", b"fork-one");
    set_xattr(&b, "com.apple.ResourceFork", b"fork-two");
    assert!(disk::duplicates(&f.env, std::slice::from_ref(&d), 1_000_000, &ctl()).is_empty());

    // Identical resource forks match.
    set_xattr(&b, "com.apple.ResourceFork", b"fork-one");
    let found = disk::duplicates(&f.env, std::slice::from_ref(&d), 1_000_000, &ctl());
    assert_eq!(found.len(), 1);

    // Differing custom xattr warns and unselects.
    set_xattr(&b, "local.owl.unique", b"extra");
    let items = disk::duplicate_items(&f.env, &found[0]);
    assert_eq!(items.len(), 1);
    assert!(!items[0].selected && items[0].why.contains("extended attributes"));
}

#[test]
fn duplicates_keep_durable_copy_and_reverify_survivor_at_execution() {
    let f = Fx::new();
    let body = "q".repeat(1_200_000);
    let cache = f.file(f.env.h("Library/Caches/pip/object"), &body);
    let user = f.file(f.env.h("Downloads/my-original.bin"), &body);
    let groups = disk::duplicates(
        &f.env,
        &[f.env.h("Library/Caches"), f.env.h("Downloads")],
        1_000_000,
        &ctl(),
    );
    assert_eq!(groups.len(), 1);
    assert_eq!(
        groups[0].files[0].path, user,
        "durable user copy must stay instead of cache"
    );
    let items = disk::duplicate_items(&f.env, &groups[0]);
    assert_eq!(items[0].path, cache);
    assert!(items[0].active());

    // Remove the kept copy after vet; execute must still refuse to remove the last copy.
    let (vetted, bad) = disk::vet(&f.env, &groups, items);
    assert!(bad.is_empty());
    fs::remove_file(&user).unwrap();
    let r = ops::execute(
        &f.env,
        ops::Work {
            title: "Remove duplicates".into(),
            kind: "duplicates",
            mode: Mode::Erase,
            app: None,
            items: vetted,
            extra: vec![],
            lead: false,
            keep_groups: groups,
            extra_meta: vec![],
        },
        &ctl(),
    );
    assert_eq!(r.done, 0);
    assert!(!r.failed.is_empty());
    assert!(cache.exists());
}

#[test]
fn project_folder_is_not_an_app_and_bundle_id_ending_in_app_is_found() {
    let f = Fx::new();
    let proj = f.file(
        f.env.h("Documents/ClientProject/Info.plist"),
        &super::fx::info("ClientProject", "com.client.project"),
    );
    let dir = proj.parent().unwrap();
    assert!(identity::app_at(dir).is_none());
    assert!(uninstall::plan(&f.env, dir, &ctl()).is_err());

    let app = f.app("DotApp", "com.acme.app");
    assert_eq!(
        identity::find_app(&f.env, "com.acme.app").unwrap().path,
        app
    );
}

#[test]
fn generic_id_unreadable_sibling_and_main_id_with_helper() {
    let f = Fx::new();
    // Short generic id "bin" must not preselect Scripts/bin or bin.tool.
    let runner = f.app("Runner", "bin");
    let script = f.h("Library/Scripts/bin");
    let tool = f.h("Library/Application Support/bin.tool");
    let p = plan(&f, &runner);
    assert!(find_item(&p, &script).is_none_or(|i| !i.active()));
    assert!(find_item(&p, &tool).is_none_or(|i| !i.active()));

    // Main id com.example.Foo must remain main_id even when a helper exists.
    let ex = f.app("Example", "com.example.Foo");
    let helper = ex.join("Contents/Helpers/Helper.app");
    f.file(
        helper.join("Contents/Info.plist"),
        &super::fx::info("Helper", "com.foo.test"),
    );
    f.file(helper.join("Contents/MacOS/Helper"), "#!/bin/sh\n");
    let ex_id = Identity::of(&f.env, &ex).unwrap();
    assert_eq!(ex_id.main_id(), "com.example.foo");

    // Unreadable sibling app downgrades prefix matches.
    let foo = f.app("Foo", "com.acme.Foo");
    let pro = f.app("Foo Pro", "com.acme.Foo.pro");
    let pro_plist = pro.join("Contents/Info.plist");
    let pro_data = f.h("Library/Preferences/com.acme.Foo.pro.plist");
    fs::set_permissions(&pro_plist, fs::Permissions::from_mode(0o0)).unwrap();
    let p = plan(&f, &foo);
    fs::set_permissions(&pro_plist, fs::Permissions::from_mode(0o644)).unwrap();
    let item = find_item(&p, &pro_data).expect("listed");
    assert!(!item.active() && item.certainty == Certainty::Possible);
    assert!(p.unread.contains(&pro));
}

#[test]
fn electron_name_only_promotes_application_support_and_handles_corrupt_asar() {
    let f = Fx::new();
    let app = f.app("CodeApp", "com.acme.CodeApp");
    fs::create_dir_all(app.join("Contents/Frameworks/Electron Framework.framework")).unwrap();
    f.file(
        app.join("Contents/Resources/app/package.json"),
        r#"{"productName":"Code"}"#,
    );
    let support = f
        .h("Library/Application Support/Code/settings")
        .parent()
        .unwrap()
        .to_path_buf();
    let shared = f
        .s("Users/Shared/Code/projects/draft")
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let font = f.h("Library/Fonts/Code");
    let script = f.h("Library/Scripts/Code");
    let bin = f.h("bin/code");
    let p = plan(&f, &app);
    assert!(find_item(&p, &support).is_some_and(Item::active));
    for other in [shared, font, script, bin] {
        assert!(
            find_item(&p, &other).is_none_or(|i| !i.active()),
            "must not auto-select {}",
            other.display()
        );
    }

    // Corrupt ASAR with u64::MAX offset must not panic.
    let broken = f.app("Broken", "com.acme.Broken");
    fs::create_dir_all(broken.join("Contents/Frameworks/Electron Framework.framework")).unwrap();
    let index = r#"{"files":{"package.json":{"size":10,"offset":"18446744073709551615"}}}"#;
    let n = index.len() as u32;
    let mut asar: Vec<u8> = [4, n + 8, n + 4, n]
        .iter()
        .flat_map(|x: &u32| x.to_le_bytes())
        .collect();
    asar.extend(index.bytes());
    fs::create_dir_all(broken.join("Contents/Resources")).unwrap();
    fs::write(broken.join("Contents/Resources/app.asar"), asar).unwrap();
    assert!(Identity::of(&f.env, &broken).unwrap().data_name.is_none());
}

#[test]
fn shared_child_blocks_parent_and_blocked_app_keeps_shared_data() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let _keeper = f.app("Keeper", "com.acme.Bar");
    let nested = f.h("Library/Application Support/com.acme.Foo/com.acme.Bar/secret");
    let parent = f.env.h("Library/Application Support/com.acme.Foo");
    let p = plan(&f, &foo);
    let item = find_item(&p, &parent).expect("parent listed");
    assert!(!item.active() && item.blocked.is_some());
    assert!(nested.exists());

    // Excluding Foo.app stops removal of Foo's data.
    let solo = f.app("Solo", "com.solo.App");
    let solo_data = f.h("Library/Preferences/com.solo.App.plist");
    crate::settings::Settings::update(&f.env, |s| s.exclusions.push(solo.clone())).unwrap();
    let solo_plan = plan(&f, &solo);
    let out = uninstall::run(&f.env, &[solo_plan], Mode::Erase, false, &ctl());
    assert!(solo.exists() && solo_data.exists());
    assert!(!out.report.kept.is_empty());
}

#[test]
fn receipts_do_not_claim_shared_directories_or_unread_boms() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let r = f.env.s("private/var/db/receipts");
    let shared_other = f.s("Users/Shared/Studio/other");
    let shared_user = f.s("Users/Shared/Studio/user-added");
    let owned_file = f.s("Users/Shared/Studio/foo-only");
    f.file(
        r.join("com.acme.Foo.plist"),
        r#"<?xml version="1.0"?><plist version="1.0"><dict><key>PackageIdentifier</key><string>com.acme.Foo</string><key>InstallPrefixPath</key><string>/</string></dict></plist>"#,
    );
    f.file(
        r.join("com.acme.Foo.bom"),
        "./Applications/Foo.app\n./Users/Shared/Studio\n./Users/Shared/Studio/foo-only\n",
    );
    f.file(
        r.join("com.other.Pkg.plist"),
        r#"<?xml version="1.0"?><plist version="1.0"><dict><key>PackageIdentifier</key><string>com.other.Pkg</string><key>InstallPrefixPath</key><string>/</string></dict></plist>"#,
    );
    f.file(r.join("com.other.Pkg.bom"), "./Users/Shared/Studio/other\n");
    let p = plan(&f, &foo);
    assert!(find_item(&p, &f.env.s("Users/Shared/Studio")).is_none());
    assert!(find_item(&p, &shared_other).is_none());
    assert!(find_item(&p, &shared_user).is_none());
    assert!(find_item(&p, &owned_file).is_some_and(Item::active));

    // Unreadable foreign BOM holds back receipt-owned files.
    fs::set_permissions(r.join("com.other.Pkg.bom"), fs::Permissions::from_mode(0o0)).unwrap();
    let p2 = plan(&f, &foo);
    fs::set_permissions(
        r.join("com.other.Pkg.bom"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    assert!(find_item(&p2, &owned_file).is_none());
    assert!(!p2.unread.is_empty());
}

#[test]
fn brew_cask_exact_id_suite_sharing_and_ruby_zap_parsing() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let cask_rb = f.file(
        f.env.s("opt/homebrew/Caskroom/foo/.metadata/1.0/tap/Casks/foo.rb"),
        "cask \"foo\" do\n  zap trash: [\n    \"~/Library/Application Support/com.acme.Foobar\",\n  ],\n  rmdir: \"~/Library/Application Support/SharedParent\"\n\n  caveats \"~/Library/Application Support/com.acme.Foo\"\nend\n",
    );
    assert!(cask_rb.exists());
    let casks = brew::casks(&f.env);
    let foo_app = identity::app_at(&foo).unwrap();
    assert!(brew::cask_of(&casks, &foo, &foo_app).is_none());
    assert!(casks[0].rmdir.iter().any(|p| p.contains("SharedParent")));
    assert!(
        !casks[0]
            .zap
            .iter()
            .any(|p| p.contains("SharedParent") || p.contains("com.acme.Foo\""))
    );
}

#[test]
fn documents_and_autosave_are_never_preselected_in_uninstall_or_reset() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let doc = f.h("Documents/Foo/thesis.docx");
    let doc_dir = doc.parent().unwrap().to_path_buf();
    let autosave = f.h("Library/Autosave Information/com.acme.Foo/unsaved-draft");
    let autosave_dir = autosave.parent().unwrap().to_path_buf();
    f.file(
        f.env.s("opt/homebrew/Caskroom/foo/.metadata/INSTALL_RECEIPT.json"),
        r#"{"uninstall_artifacts":[{"uninstall":[{"quit":"com.acme.Foo","pkgutil":"com.acme.pkg"}]},{"zap":[{"trash":["~/Documents/Foo"]}]}]}"#,
    );
    let p = plan(&f, &foo);
    let d = find_item(&p, &doc_dir).expect("Documents/Foo listed");
    assert!(d.document && !d.selected && !d.active());
    let reset = uninstall::plan_reset(&f.env, &foo, &ctl()).unwrap();
    let a = find_item(&reset, &autosave_dir).expect("autosave listed");
    assert!(a.document && !a.selected && !a.active());
}

#[test]
fn services_distinguish_arguments_conflicts_and_associated_helpers() {
    let f = Fx::new();
    let alpha = f.app("Alpha", "com.acme.alpha");
    let backup = f.app("Backup", "com.other.backup");
    let helper = f.s("Library/PrivilegedHelperTools/com.acme.helperd");
    let arg_data = f.h("Library/Application Support/Alpha/data");
    // 1. Service exclusively owned by Alpha running a differently named privileged helper.
    let helper_plist = f.file(
        f.env.s("Library/LaunchDaemons/com.acme.helperd.plist"),
        &format!(
            r#"<?xml version="1.0"?><plist version="1.0"><dict><key>Label</key><string>com.acme.helperd</string><key>AssociatedBundleIdentifiers</key><array><string>com.acme.alpha</string></array><key>ProgramArguments</key><array><string>{}</string></array></dict></plist>"#,
            helper.display()
        ),
    );
    // 2. Backup service passing Alpha.app and data folder as arguments.
    let arg_plist = f.file(
        f.env.h("Library/LaunchAgents/com.other.backup.plist"),
        &format!(
            r#"<?xml version="1.0"?><plist version="1.0"><dict><key>Label</key><string>com.other.backup</string><key>ProgramArguments</key><array><string>{}</string><string>{}</string><string>{}</string></array></dict></plist>"#,
            backup.join("Contents/MacOS/Backup").display(),
            alpha.display(),
            arg_data.parent().unwrap().display()
        ),
    );
    // 3. Service declaring both owners.
    let both_plist = f.file(
        f.env.h("Library/LaunchAgents/com.shared.both.plist"),
        r#"<?xml version="1.0"?><plist version="1.0"><dict><key>Label</key><string>com.shared.both</string><key>AssociatedBundleIdentifiers</key><array><string>com.acme.alpha</string><string>com.other.backup</string></array><key>ProgramArguments</key><array><string>/usr/bin/true</string></array></dict></plist>"#,
    );
    // 4. Service carrying Alpha prefix but executing Backup.app.
    let hijack_plist = f.file(
        f.env.h("Library/LaunchAgents/com.acme.alpha.sync.plist"),
        &format!(
            r#"<?xml version="1.0"?><plist version="1.0"><dict><key>Label</key><string>com.acme.alpha.sync</string><key>ProgramArguments</key><array><string>{}</string></array></dict></plist>"#,
            backup.join("Contents/MacOS/Backup").display()
        ),
    );

    let p = plan(&f, &alpha);
    assert!(find_item(&p, &helper_plist).is_some_and(Item::active));
    assert!(
        find_item(&p, &helper).is_some_and(Item::active),
        "the helper must be listed and selected: {:?}",
        p.items
    );
    assert!(find_item(&p, &arg_plist).is_none());
    assert!(find_item(&p, &both_plist).is_some_and(|i| !i.active() && i.blocked.is_some()));
    assert!(find_item(&p, &hijack_plist).is_some_and(|i| !i.active() && i.blocked.is_some()));
    assert!(
        find_item(&p, arg_data.parent().unwrap())
            .is_none_or(|i| !i.active() && i.what != "Background program")
    );

    // If another service also runs the same helper, keep the helper and explain why.
    f.file(
        f.env.s("Library/LaunchDaemons/com.other.shared.plist"),
        &format!(
            r#"<?xml version="1.0"?><plist version="1.0"><dict><key>Label</key><string>com.other.shared</string><key>ProgramArguments</key><array><string>{}</string></array></dict></plist>"#,
            helper.display()
        ),
    );
    let p2 = plan(&f, &alpha);
    assert!(find_item(&p2, &helper).is_some_and(|i| !i.active() && i.blocked.is_some()));
}

#[test]
fn old_trace_without_id_cannot_prove_ownership_of_reused_folder() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let reused = f
        .h("Library/Application Support/NewOwner/data")
        .parent()
        .unwrap()
        .to_path_buf();
    let old = trace::AppTrace {
        id: "com.acme.Foo".into(),
        name: "Foo".into(),
        app: app.clone(),
        started: 1,
        entries: vec![trace::Trace {
            path: reused.clone(),
            how: trace::How::Observed,
            at: 1,
            by: "Foo".into(),
            id: None,
        }],
    };
    let path = f.env.data.join("trace/apps/com.acme.foo.json");
    f.file(path, &serde_json::to_string(&old).unwrap());
    let p = plan(&f, &app);
    let i = find_item(&p, &reused).expect("old trace entry listed");
    assert!(!i.active() && i.certainty == Certainty::Likely);
}

#[test]
fn leftovers_treat_dotted_personal_folder_as_possible_and_mail_telegram_strictly() {
    let f = Fx::new();
    let personal = f
        .h("Library/Application Support/project.notes.backup/draft.txt")
        .parent()
        .unwrap()
        .to_path_buf();
    let l = find::leftovers(&f.env, &ctl());
    let i = l
        .items
        .iter()
        .find(|i| i.path == personal)
        .expect("listed for review");
    assert_eq!(i.certainty, Certainty::Possible);
    assert!(!i.selected);

    // Mail and Telegram strict container matching + honest warnings.
    f.app("Telegram", "ru.keepcoder.Telegram");
    let big = "x".repeat(20_000);
    let mail = f.file(
        f.env
            .h("Library/Containers/com.apple.mail/Data/Library/Mail Downloads/one/edited.txt"),
        &big,
    );
    let good_tg = f.file(
        f.env
            .h("Library/Group Containers/6N38VWS5BX.ru.keepcoder.Telegram/stable/account-1/postbox/media/m"),
        &big,
    );
    let bad_tg = f.file(
        f.env
            .h("Library/Group Containers/X9ZXYZ.ru.keepcoder.Telegram.Other/stable/account-1/postbox/media/m"),
        &big,
    );
    let groups = clean::scan(&f.env, &ctl());
    let mail_group = groups.iter().find(|g| g.key == "mail").unwrap();
    assert!(
        !mail_group
            .items
            .iter()
            .any(|i| i.path == bad_tg.parent().unwrap())
    );
    if f.env.full_disk_access() {
        assert!(
            mail_group
                .items
                .iter()
                .any(|i| { i.path == mail.parent().unwrap() && i.document && !i.active() })
        );
        assert!(
            mail_group
                .items
                .iter()
                .any(|i| i.path == good_tg.parent().unwrap() && i.document && !i.active())
        );
    }
    let _ = PathBuf::from(&mail);
}
