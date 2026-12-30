//! What counts as proof that something belongs to an app or can be made again, and what stays.
use super::fx::Fx;
use crate::fsutil::{self, Ctl};
use crate::identity::{self, Identity};
use crate::item::{Certainty, Item};
use crate::journal::{Mode, Step};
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
    assert!(!find_item(&p2, &owned_file).is_some_and(Item::active));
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

fn record(f: &Fx, app: PathBuf, started: i64, entries: &[(&Path, trace::How)]) {
    record_as(f, "Foo", "com.acme.Foo", app, started, entries);
}

fn record_as(
    f: &Fx,
    name: &str,
    id: &str,
    app: PathBuf,
    started: i64,
    entries: &[(&Path, trace::How)],
) {
    let t = trace::AppTrace {
        id: id.into(),
        name: name.into(),
        app,
        started,
        entries: entries
            .iter()
            .map(|(p, how)| trace::Trace {
                path: p.to_path_buf(),
                how: *how,
                at: fsutil::now(),
                by: name.into(),
                id: fsutil::FileId::of(p),
            })
            .collect(),
    };
    f.file(
        f.env
            .data
            .join(format!("trace/apps/{}.json", id.to_lowercase())),
        &serde_json::to_string(&t).unwrap(),
    );
}

/// Homebrew's record of a cask that installed the app and names these paths as its own.
fn cask(f: &Fx, token: &str, id: &str, zap: &[&str]) {
    f.file(
        f.env.s(format!(
            "opt/homebrew/Caskroom/{token}/.metadata/INSTALL_RECEIPT.json"
        )),
        &serde_json::json!({"uninstall_artifacts": [
            {"uninstall": [{"quit": id, "pkgutil": format!("{id}.pkg")}]},
            {"zap": [{"trash": zap}]}
        ]})
        .to_string(),
    );
}

#[test]
fn files_recorded_by_time_alone_must_fit_the_installation_and_no_other_app() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    f.app("Barista", "com.other.Barista");
    let folder = |p: &str| f.h(p).parent().unwrap().to_path_buf();
    let odd = folder("Library/Application Support/Zebra/x");
    let inside = folder("Library/Application Support/Barista/Default/x");
    let by_id = f.h("Library/Caches/com.other.Barista/Cache.db");
    let timed = [
        (odd.as_path(), trace::How::Timing),
        (inside.as_path(), trace::How::Timing),
        (by_id.as_path(), trace::How::Timing),
    ];

    record(&f, app.clone(), fsutil::now(), &timed);
    let p = plan(&f, &app);
    assert!(find_item(&p, &odd).is_some_and(|i| !i.active()));
    assert!(find_item(&p, &inside).is_none(), "in another app's folder");
    assert!(find_item(&p, &by_id).is_none(), "in another app's folder");

    // The app arrived long before these files did.
    record(&f, f.env.s("Applications/Gone.app"), 1, &timed);
    assert!(find_item(&plan(&f, &app), &odd).is_none());
}

#[test]
fn a_sure_part_of_a_shared_hidden_folder_goes_and_the_rest_stays() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    cask(&f, "foo", "com.acme.Foo", &["~/.suite/foo"]);
    let own = f.h(".suite/foo/state.db");
    let settings = f.h(".suite/settings.json");
    let suite = f.env.h(".suite");
    f.h(".suite/.DS_Store");
    record(
        &f,
        app.clone(),
        fsutil::now(),
        &[(suite.as_path(), trace::How::Observed)],
    );
    let p = plan(&f, &app);
    assert!(find_item(&p, own.parent().unwrap()).is_some_and(Item::active));
    assert!(find_item(&p, &settings).is_some_and(|i| !i.active()));
    assert!(find_item(&p, &suite).is_none(), "nothing is listed twice");
    let o = uninstall::run(&f.env, &[p], Mode::Recoverable, false, &ctl());
    assert!(o.report.failed.is_empty(), "{:?}", o.report.failed);
    assert!(!own.exists() && settings.exists());
    let left = &o.residue[0].1.left;
    assert!(
        left.iter().all(|l| !l.why.contains("created again")),
        "{left:?}"
    );
    assert!(
        left.iter()
            .any(|l| l.what.ends_with("settings.json") && l.action.contains("Finder"))
    );
}

#[test]
fn the_record_of_a_removed_app_goes_and_an_undo_brings_it_back() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let odd = f.h(".odd/x").parent().unwrap().to_path_buf();
    let seen = [(odd.as_path(), trace::How::Observed)];
    record(&f, app.clone(), 7, &seen);
    let run = || {
        let mut p = plan(&f, &app);
        p.items.iter_mut().for_each(|i| i.selected = true);
        uninstall::run(&f.env, &[p], Mode::Recoverable, false, &ctl())
    };

    let o = run();
    assert!(o.report.failed.is_empty(), "{:?}", o.report.failed);
    assert!(!app.exists() && !odd.exists());
    assert!(trace::all(&f.env).is_empty());

    let u = crate::ops::undo(&f.env, o.report.ids[0], &ctl());
    assert!(u.failed.is_empty(), "{:?}", u.failed);
    let t = trace::load(&f.env, "com.acme.Foo").expect("the record is back");
    assert_eq!((t.started, t.entries.len()), (7, 1));
    assert!(find_item(&plan(&f, &app), &odd).is_some());

    // A second copy of the app still needs it.
    let copy = f.env.h("Applications/Foo.app");
    fs::create_dir_all(copy.parent().unwrap()).unwrap();
    assert!(
        std::process::Command::new("/bin/cp")
            .args(["-R".as_ref(), app.as_os_str(), copy.as_os_str()])
            .status()
            .unwrap()
            .success()
    );
    run();
    assert!(!app.exists() && copy.exists());
    assert!(trace::load(&f.env, "com.acme.Foo").is_some());
}

#[test]
fn a_reset_keeps_the_record_of_the_app() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let odd = f.h(".odd/x").parent().unwrap().to_path_buf();
    record(&f, app.clone(), 7, &[(&odd, trace::How::Observed)]);
    let p = uninstall::plan_reset(&f.env, &app, &ctl()).unwrap();
    uninstall::run(&f.env, &[p], Mode::Recoverable, false, &ctl());
    assert!(trace::load(&f.env, "com.acme.Foo").is_some());
}

#[test]
fn a_hidden_folder_emptied_piece_by_piece_goes_too() {
    let f = Fx::new();
    let part = f.h(".suite/foo/state.db").parent().unwrap().to_path_buf();
    f.h(".config/foo/x");
    fs::remove_dir_all(&part).unwrap();
    fs::remove_dir_all(f.env.h(".config/foo")).unwrap();
    let gone = [part, f.env.h(".config/foo")];
    assert_eq!(
        find::emptied(&f.env, &gone, &[]),
        [f.env.h(".suite")],
        "shared places stay"
    );
    f.app("Suite", "com.other.Suite");
    let others = identity::others(&f.env, &[]);
    assert!(find::emptied(&f.env, &gone, &others).is_empty());
}

#[test]
fn nothing_inside_another_apps_folder_is_taken_however_it_was_recorded() {
    use trace::How::{Observed, SameSoftware};
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let other = f.app("Barista", "com.other.Barista");
    let folder = |p: &str| f.h(p).parent().unwrap().to_path_buf();
    let by_name = folder("Library/Application Support/Barista/Default/x");
    let by_id = f.h("Library/Caches/com.other.Barista/Cache.db");
    let seen = folder("Library/Application Support/Beans/Default/x");
    let own = folder("Library/Application Support/Zebra/x");
    record(
        &f,
        app.clone(),
        fsutil::now(),
        &[
            (&by_name, Observed),
            (&by_id, SameSoftware),
            (&seen, Observed),
            (&own, Observed),
        ],
    );
    let beans = f.env.h("Library/Application Support/Beans");
    record_as(
        &f,
        "Barista",
        "com.other.Barista",
        other,
        fsutil::now(),
        &[(&beans, Observed)],
    );
    let p = plan(&f, &app);
    for theirs in [&by_name, &by_id, &seen] {
        let i = find_item(&p, theirs).unwrap();
        assert!(!i.selected && i.blocked.is_some(), "{}", theirs.display());
    }
    assert!(find_item(&p, &own).is_some_and(Item::active));
}

#[test]
fn a_time_hint_in_a_folder_another_app_was_seen_writing_is_dropped() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let other = f.app("Barista", "com.other.Barista");
    let x = f.h("Library/Application Support/Beans/x.db");
    let beans = x.parent().unwrap();
    record(&f, app.clone(), fsutil::now(), &[(&x, trace::How::Timing)]);
    assert!(find_item(&plan(&f, &app), &x).is_some());
    record_as(
        &f,
        "Barista",
        "com.other.Barista",
        other,
        fsutil::now(),
        &[(beans, trace::How::Observed)],
    );
    assert!(find_item(&plan(&f, &app), &x).is_none());
}

#[test]
fn each_part_of_an_opened_folder_is_checked_against_other_apps() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let other = f.app("Barista", "com.other.Barista");
    f.app("Mocha", "com.third.Mocha");
    cask(&f, "foo", "com.acme.Foo", &["~/.suite/foo"]);
    let foo = f.h(".suite/foo/x").parent().unwrap().to_path_buf();
    let seen = f.h(".suite/beans/x").parent().unwrap().to_path_buf();
    let theirs = [
        seen.clone(),
        f.h(".suite/mocha.json"),
        f.h(".suite/com.third.Mocha/x").parent().unwrap().into(),
    ];
    let by_id = f.h(".suite/com.acme.Foo.json");
    let suite = f.env.h(".suite");
    f.h(".suite/.DS_Store");
    let seen_foo = [(suite.as_path(), trace::How::Observed)];
    record(&f, app.clone(), fsutil::now(), &seen_foo);
    record_as(
        &f,
        "Barista",
        "com.other.Barista",
        other.clone(),
        fsutil::now(),
        &[(&seen, trace::How::Observed)],
    );
    let check = |rest_stays: bool| {
        let p = plan(&f, &app);
        assert!(find_item(&p, &foo).is_some_and(Item::active));
        assert!(find_item(&p, &by_id).is_some_and(Item::active));
        for t in &theirs {
            assert!(find_item(&p, t).is_some_and(|i| i.blocked.is_some()));
        }
        assert!(find_item(&p, &suite.join(".DS_Store")).is_none());
        let rest = find_item(&p, &suite.join("rest")).unwrap();
        assert!(!rest.selected);
        assert_eq!(rest.blocked.is_some(), rest_stays);
    };
    f.h(".suite/rest");
    check(true);
    // Both apps were seen writing the folder itself.
    record_as(
        &f,
        "Barista",
        "com.other.Barista",
        other,
        fsutil::now(),
        &[(&suite, trace::How::Observed)],
    );
    check(true);
}

#[test]
fn a_folder_stays_whole_when_its_parts_may_not_go() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    cask(
        &f,
        "foo",
        "com.acme.Foo",
        &["~/.suite/shared/foo", "~/.work/foo"],
    );
    f.h(".suite/shared/foo/x");
    let mine = f.h(".work/foo/x").parent().unwrap().to_path_buf();
    let suite = f.env.h(".suite");
    record(
        &f,
        app.clone(),
        fsutil::now(),
        &[(&suite, trace::How::Observed)],
    );
    let p = plan(&f, &app);
    let whole = find_item(&p, &suite).expect("still listed as one");
    assert!(!whole.selected && whole.blocked.is_none());

    // A part of the user's own repository is not the app's to take.
    assert!(find_item(&p, &mine).is_some_and(Item::active));
    f.h(".work/.git/HEAD");
    assert!(find_item(&plan(&f, &app), &mine).is_some_and(|i| i.blocked.is_some()));
}

#[test]
fn apps_that_leave_together_share_a_folder_and_the_report_tells_the_truth() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let bar = f.app("Barista", "com.other.Barista");
    cask(&f, "foo", "com.acme.Foo", &["~/.suite/foo"]);
    cask(&f, "barista", "com.other.Barista", &["~/.suite/barista"]);
    let parts = [".suite/foo/x", ".suite/barista/x"].map(|p| f.h(p));
    let rest = f.h(".suite/settings.json");
    let suite = f.env.h(".suite");
    let seen = [(suite.as_path(), trace::How::Observed)];
    let now = fsutil::now();
    record(&f, foo.clone(), now, &seen);
    record_as(&f, "Barista", "com.other.Barista", bar.clone(), now, &seen);
    let plans = uninstall::plan_many(&f.env, &[foo, bar], &ctl()).unwrap();
    let all: Vec<&Item> = plans.iter().flat_map(|p| &p.items).collect();
    for (n, i) in all.iter().enumerate() {
        assert!(
            !all.iter()
                .enumerate()
                .any(|(m, x)| m != n && x.path.starts_with(&i.path)),
            "{} is listed twice",
            i.path.display()
        );
    }
    assert!(all.iter().any(|i| i.path == rest && i.blocked.is_none()));
    let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    assert!(o.report.failed.is_empty(), "{:?}", o.report.failed);
    assert!(parts.iter().all(|p| !p.exists()) && rest.exists());
    let left: Vec<_> = o.residue.iter().flat_map(|(_, r)| &r.left).collect();
    let about: Vec<_> = left.iter().filter(|l| l.what.contains(".suite")).collect();
    assert_eq!(about.len(), 1, "{about:?}");
    assert!(about[0].what.ends_with("settings.json") && about[0].why.contains("did not select"));
}

#[test]
fn what_came_after_the_scan_is_not_called_created_again() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    cask(&f, "foo", "com.acme.Foo", &["~/.suite/foo"]);
    let own = f.h(".suite/foo/x");
    let suite = f.env.h(".suite");
    f.h(".suite/settings.json");
    record(
        &f,
        app.clone(),
        fsutil::now(),
        &[(&suite, trace::How::Observed)],
    );
    let p = plan(&f, &app);
    f.h(".suite/other-app-log");
    let o = uninstall::run(
        &f.env,
        std::slice::from_ref(&p),
        Mode::Recoverable,
        false,
        &ctl(),
    );
    assert!(!own.exists());
    let why = |r: &uninstall::Residue, end: &str| {
        let l = r.left.iter().find(|l| l.what.ends_with(end));
        l.map(|l| l.why.clone()).unwrap_or_default()
    };
    let r = &o.residue[0].1;
    assert_eq!(why(r, "other-app-log"), "It came after the scan");
    assert_eq!(why(r, "/.suite"), "");
    // What was removed and is there again is called just that.
    f.app("Foo", "com.acme.Foo");
    cask(&f, "foo", "com.acme.Foo", &["~/.suite/foo"]);
    f.h(".suite/foo/x");
    let r = uninstall::verify(&f.env, &p, &[&p], &ops::Report::default());
    assert!(!why(&r, "/.suite/foo").contains("after the scan"));
    assert!(!why(&r, "/.suite/foo").is_empty());
}

fn saw(f: &Fx, name: &str, id: &str, app: &Path, entries: &[(&Path, trace::How)]) {
    record_as(f, name, id, app.into(), fsutil::now(), entries);
}

#[test]
fn a_sure_item_stays_when_another_app_was_seen_writing_it() {
    use trace::How::{Observed, Timing};
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let other = f.app("Barista", "com.other.Barista");
    cask(&f, "foo", "com.acme.Foo", &["~/.suite/foo"]);
    let part = f.h(".suite/foo/x").parent().unwrap().to_path_buf();
    let cache = f.h("Library/Caches/com.acme.Foo/deep/x");
    let caches = f.env.h("Library/Caches/com.acme.Foo");
    let selected = |p: &Path| find_item(&plan(&f, &app), p).is_some_and(Item::active);
    assert!(selected(&part) && selected(&caches));
    let see = |entries: &[(&Path, trace::How)]| {
        saw(&f, "Barista", "com.other.Barista", &other, entries);
    };
    see(&[(&part, Timing), (&cache, Timing)]);
    assert!(selected(&part) && selected(&caches), "time is no claim");
    see(&[(&f.env.h(".suite"), Observed)]);
    assert!(
        selected(&part),
        "a shared folder may hold a part of its own"
    );
    see(&[(&part, Observed), (&cache, Observed)]);
    assert!(!selected(&part) && !selected(&caches));
}

#[test]
fn folders_under_any_spelling_of_another_apps_name_are_its_own() {
    use trace::How::Observed;
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    f.app("Cold Brew", "com.other.Brew");
    let beans = f.app("Barista", "com.other.Barista");
    fs::create_dir_all(beans.join("Contents/Frameworks/Electron Framework.framework")).unwrap();
    f.file(
        beans.join("Contents/Resources/app/package.json"),
        r#"{"name":"beans-desktop"}"#,
    );
    let names = [
        "cold-brew",
        "ColdBrew",
        "Cold Brew",
        "cold_brew",
        "cold.brew",
        "beans-desktop",
    ];
    let theirs = names.map(|n| {
        let x = f.h(&format!("Library/Application Support/{n}/Default/x"));
        x.parent().unwrap().to_path_buf()
    });
    let entries: Vec<_> = theirs.iter().map(|p| (p.as_path(), Observed)).collect();
    record(&f, app.clone(), fsutil::now(), &entries);
    let p = plan(&f, &app);
    for t in &theirs {
        assert!(
            find_item(&p, t).is_some_and(|i| i.blocked.is_some()),
            "{}",
            t.display()
        );
    }
}

#[test]
fn a_record_named_by_the_exact_bundle_id_is_sure() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let dir = f.env.h("Library/Unusual");
    let exact = f.file(dir.join("com.acme.Foo.data"), "x");
    let loose = f.file(dir.join("foo helper"), "x");
    let named = trace::How::Named;
    record(
        &f,
        app.clone(),
        fsutil::now(),
        &[(&exact, named), (&loose, named)],
    );
    let id = Identity::of(&f.env, &app).unwrap();
    let items = trace::evidence(&f.env, &id, &[]);
    let sure = |p: &Path| items.iter().find(|i| i.path == p).unwrap().certainty;
    assert_eq!(sure(&exact), Certainty::Certain);
    assert_eq!(sure(&loose), Certainty::Likely);
}

#[test]
fn parts_of_a_folder_that_may_go_are_blocked_one_by_one() {
    use trace::How::{Observed, Timing};
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let other = f.app("Barista", "com.other.Barista");
    f.app("Mocha", "com.third.Mocha");
    f.app("Latte", "com.third.Latte");
    cask(&f, "foo", "com.acme.Foo", &["~/.foo/foo"]);
    f.h(".foo/foo/x");
    let [mocha, latte, by_id, seen, timed, rest] = [
        ".foo/mocha.json",
        ".foo/latte",
        ".foo/com.third.Latte",
        ".foo/seen",
        ".foo/timed",
        ".foo/rest",
    ]
    .map(|p| f.h(p));
    saw(
        &f,
        "Barista",
        "com.other.Barista",
        &other,
        &[(&seen, Observed), (&timed, Timing)],
    );
    let p = plan(&f, &app);
    assert!(find_item(&p, &f.env.h(".foo/foo")).is_some_and(Item::active));
    for t in [&mocha, &latte, &by_id, &seen, &timed] {
        assert!(
            find_item(&p, t).is_some_and(|i| i.blocked.is_some()),
            "{}",
            t.display()
        );
    }
    let i = find_item(&p, &rest).unwrap();
    assert!(!i.selected && i.blocked.is_none());
    assert!(
        i.why.starts_with("in a folder listed for this reason: "),
        "the reason is about the folder: {}",
        i.why
    );
}

#[test]
fn a_recorded_folder_with_a_repository_is_not_opened() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    cask(&f, "foo", "com.acme.Foo", &["~/.work/foo"]);
    f.h(".work/foo/x");
    f.h(".work/.git/HEAD");
    let work = f.env.h(".work");
    record(
        &f,
        app.clone(),
        fsutil::now(),
        &[(&work, trace::How::Observed)],
    );
    let p = plan(&f, &app);
    assert!(find_item(&p, &work).is_some_and(|i| !i.selected));
    assert!(
        !p.items
            .iter()
            .any(|i| i.path.starts_with(&work) && i.path != work)
    );
}

#[test]
fn a_time_hint_fits_the_arrival_of_the_app_or_the_start_of_its_record() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let odd = f.h("Library/Application Support/Zebra/x");
    record(&f, app.clone(), 1, &[(&odd, trace::How::Timing)]);
    assert!(find_item(&plan(&f, &app), &odd).is_some());
    // An update has replaced the app since; the record still knows when it first came.
    let gone = f.env.s("Applications/Gone.app");
    record(&f, gone, fsutil::now(), &[(&odd, trace::How::Timing)]);
    assert!(find_item(&plan(&f, &app), &odd).is_some());
}

#[test]
fn a_part_only_the_second_leaving_app_is_sure_of_goes_with_it() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let bar = f.app("Barista", "com.other.Barista");
    cask(&f, "barista", "com.other.Barista", &["~/.suite/barista"]);
    let part = f.h(".suite/barista/x").parent().unwrap().to_path_buf();
    let rest = f.h(".suite/rest");
    let suite = f.env.h(".suite");
    // Only the first app was seen writing the folder, so only its plan lists it.
    record(
        &f,
        foo.clone(),
        fsutil::now(),
        &[(&suite, trace::How::Observed)],
    );
    let plans = uninstall::plan_many(&f.env, &[foo, bar], &ctl()).unwrap();
    assert!(find_item(&plans[0], &suite).is_none(), "opened");
    assert!(find_item(&plans[0], &rest).is_some());
    assert!(find_item(&plans[0], &part).is_none());
    assert!(find_item(&plans[1], &part).is_some_and(Item::active));
}

#[test]
fn the_report_tells_new_kept_and_failed_things_apart() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let bar = f.app("Barista", "com.other.Barista");
    f.h(".suite/rest");
    let suite = f.env.h(".suite");
    let seen = [(suite.as_path(), trace::How::Observed)];
    record(&f, foo.clone(), fsutil::now(), &seen);
    saw(&f, "Barista", "com.other.Barista", &bar, &seen);
    let support = f.h("Library/Application Support/com.acme.Foo/x");
    let said = |r: &uninstall::Residue, end: &str| -> Vec<(String, String)> {
        r.left
            .iter()
            .filter(|l| l.what.ends_with(end))
            .map(|l| (l.why.clone(), l.action.clone()))
            .collect()
    };
    let check = |p: &uninstall::Plan| uninstall::verify(&f.env, p, &[p], &ops::Report::default());

    // Kept for another app that has gone by the time of the report.
    let p = plan(&f, &foo);
    assert!(find_item(&p, &suite).is_some_and(|i| i.blocked.is_some()));
    let bar_away = f.env.root.join("away");
    fs::rename(&bar, &bar_away).unwrap();
    let why = said(&check(&p), "/.suite");
    assert_eq!(why.len(), 1);
    assert_eq!(why[0].0, "Kept: Barista uses it too");

    // Still the same folder, a new one in its place, and one nobody had seen.
    let end = "/com.acme.Foo";
    let foo_away = f.env.root.join("away too");
    fs::rename(&foo, &foo_away).unwrap();
    assert!(said(&check(&p), end)[0].0.contains("still there"));
    let dir = support.parent().unwrap();
    fs::rename(dir, f.env.root.join("old")).unwrap();
    assert!(said(&check(&p), end).is_empty());
    f.h("Library/Application Support/com.acme.Foo/x");
    assert!(said(&check(&p), end)[0].0.contains("created again"));
    f.h("Library/Logs/com.acme.Foo.new/x");
    assert_eq!(said(&check(&p), "Foo.new")[0].0, "It came after the scan");

    // What the other app's plan lists is said there, once.
    fs::rename(&foo_away, &foo).unwrap();
    fs::rename(&bar_away, &bar).unwrap();
    let plans = uninstall::plan_many(&f.env, &[foo.clone(), bar.clone()], &ctl()).unwrap();
    fs::rename(&foo, &foo_away).unwrap();
    fs::rename(&bar, &bar_away).unwrap();
    let all: Vec<&uninstall::Plan> = plans.iter().collect();
    let lines: Vec<_> = plans
        .iter()
        .flat_map(|p| {
            said(
                &uninstall::verify(&f.env, p, &all, &ops::Report::default()),
                "/.suite",
            )
        })
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");

    // After a reset the app is still there to choose things for.
    fs::rename(&foo_away, &foo).unwrap();
    fs::remove_dir_all(f.env.data.join("trace")).unwrap();
    let odd = f.h(".foo/x").parent().unwrap().to_path_buf();
    let p = uninstall::plan_reset(&f.env, &foo, &ctl()).unwrap();
    assert!(find_item(&p, &odd).is_some_and(|i| !i.selected));
    assert!(said(&check(&p), "/.foo")[0].1.starts_with("Select it"));
}

#[test]
fn a_folder_that_could_not_go_is_reported_once_and_not_as_created_again() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    f.h("Library/Application Support/Acme/Foo/x");
    f.h("Library/Application Support/Acme/com.acme.Foo/x");
    let p = plan(&f, &app);
    let acme = f.env.h("Library/Application Support/Acme");
    let mut p = p;
    p.items.retain(|i| !i.path.starts_with(&acme));
    let mut whole = Item::new(
        acme.clone(),
        "App data",
        "x",
        crate::safety::Scope::Uninstall,
    );
    whole.selected = true;
    p.items.push(whole);
    let rep = ops::Report {
        failed: vec![ops::Failure {
            what: f.env.pretty(&acme),
            why: "Permission denied".into(),
        }],
        ..Default::default()
    };
    let r = uninstall::verify(&f.env, &p, &[&p], &rep);
    let about: Vec<_> = r.left.iter().filter(|l| l.what.contains("/Acme")).collect();
    assert_eq!(about.len(), 1, "{about:?}");
    assert!(about[0].why.contains("Permission denied"));
}

/// Two apps, and data of the first that the second was seen writing or that has its name.
fn entangled(f: &Fx, second: &str) -> (PathBuf, PathBuf, Vec<PathBuf>, PathBuf) {
    use trace::How::Observed;
    let foo = f.app("Foo", "com.acme.Foo");
    let bar = f.app(second, "com.other.Barista");
    cask(f, "foo", "com.acme.Foo", &["~/.suite/foo"]);
    let dir = |p: &str| f.h(p).parent().unwrap().to_path_buf();
    let zebra = dir("Library/Application Support/Zebra/x");
    let part = dir(".suite/foo/x");
    let named = dir("Library/Application Support/Barista/Default/x");
    let own = dir("Library/Caches/com.acme.Foo/x");
    record(
        f,
        foo.clone(),
        fsutil::now(),
        &[(&zebra, Observed), (&named, Observed)],
    );
    saw(
        f,
        "Barista",
        "com.other.Barista",
        &bar,
        &[(&zebra, Observed), (&part, Observed)],
    );
    (foo, bar, vec![zebra, part, named], own)
}

#[test]
fn an_app_that_may_not_go_keeps_its_data_from_the_apps_that_do() {
    let mut f = Fx::new();
    let (foo, bar, theirs, own) = entangled(&f, "Barista");
    let settings = serde_json::json!({ "exclusions": [bar] }).to_string();
    f.file(f.env.data.join("settings.json"), &settings);
    f.env.reload_exclusions();
    let plans = uninstall::plan_many(&f.env, &[foo.clone(), bar.clone()], &ctl()).unwrap();
    for t in &theirs {
        let of_foo = find_item(&plans[0], t);
        assert!(!of_foo.is_some_and(Item::active), "{}", t.display());
    }
    assert!(find_item(&plans[0], &own).is_some_and(Item::active));
    assert!(!plans[0].stays() && plans[1].stays());
    assert_eq!(plans[1].total(), (0, 0));
    assert!(plans[1].regs.iter().all(|r| !r.selected));
    let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    assert!(!foo.exists() && bar.exists() && !own.exists());
    assert!(theirs.iter().all(|t| t.exists()));
    let left = &o.residue[0].1.left;
    assert!(left.iter().all(|l| l.why == "Kept: Barista uses it too"));
}

#[test]
fn an_app_that_was_unticked_keeps_its_data_from_the_apps_that_go() {
    let f = Fx::new();
    let (foo, bar, theirs, own) = entangled(&f, "Barista");
    let mut plans = uninstall::plan_many(&f.env, &[foo.clone(), bar.clone()], &ctl()).unwrap();
    for t in &theirs[..2] {
        assert!(
            plans
                .iter()
                .any(|p| find_item(p, t).is_some_and(Item::active)),
            "both leave: {}",
            t.display()
        );
    }
    let app = plans[1].items.iter_mut().find(|i| i.path == bar).unwrap();
    app.selected = false;
    assert_eq!(plans[1].total(), (0, 0));
    uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    assert!(!foo.exists() && bar.exists() && !own.exists());
    assert!(theirs.iter().all(|t| t.exists()));
}

#[test]
fn an_app_that_could_not_be_removed_keeps_its_data_in_either_order() {
    for swap in [false, true] {
        let f = Fx::new();
        let (foo, bar, theirs, own) = entangled(&f, "Locked/Barista");
        let mut apps = vec![foo.clone(), bar.clone()];
        if swap {
            apps.reverse();
        }
        let plans = uninstall::plan_many(&f.env, &apps, &ctl()).unwrap();
        let locked = bar.parent().unwrap();
        fs::set_permissions(locked, fs::Permissions::from_mode(0o555)).unwrap();
        let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
        fs::set_permissions(locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!foo.exists() && bar.exists() && !own.exists());
        for t in &theirs {
            assert!(t.exists(), "{swap} {}", t.display());
            let shown = f.env.pretty(t);
            let lines = (o.residue.iter())
                .flat_map(|(_, r)| &r.left)
                .filter(|l| l.what == shown);
            assert_eq!(lines.count(), 1, "said once: {shown}");
        }
    }
}

#[test]
fn what_two_leaving_apps_used_goes_after_both_and_comes_back() {
    let f = Fx::new();
    let (foo, bar, theirs, own) = entangled(&f, "Barista");
    let plans = uninstall::plan_many(&f.env, &[foo.clone(), bar.clone()], &ctl()).unwrap();
    let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    assert!(!foo.exists() && !bar.exists() && !own.exists());
    assert!(theirs.iter().all(|t| !t.exists()));
    assert!(o.report.kept.is_empty() && o.report.failed.is_empty());
    assert!(o.residue.iter().all(|(_, r)| r.left.is_empty()));
    for id in o.report.ids.iter().rev() {
        assert!(ops::undo(&f.env, *id, &ctl()).failed.is_empty());
    }
    assert!(theirs.iter().all(|t| t.exists()) && foo.exists() && bar.exists() && own.exists());
}

#[test]
fn a_recorded_folder_with_a_folder_named_after_another_app_stays() {
    let f = Fx::new();
    let app = f.app("Brew", "com.tree.Brew");
    f.app("Brew Nightly", "com.tree.Brew.nightly");
    let dir = f.env.h("Library/Application Support/TreeSoftware");
    let theirs = f.h("Library/Application Support/TreeSoftware/Brew-Nightly/x");
    f.h("Library/Application Support/TreeSoftware/Brew/x");
    let seen = [(dir.as_path(), trace::How::Observed)];
    saw(&f, "Brew", "com.tree.Brew", &app, &seen);
    let p = plan(&f, &app);
    assert!(!(p.items.iter()).any(|i| i.selected && theirs.starts_with(&i.path)));
    assert!(find_item(&p, &dir).is_some_and(|i| i.blocked.is_some()));
    let r = uninstall::verify(&f.env, &p, &[&p], &ops::Report::default());
    let l = (r.left.iter())
        .find(|l| l.what == f.env.pretty(&dir))
        .unwrap();
    assert!(l.why.ends_with("keeps files there too") && l.action.starts_with("Leave it"));
}

#[test]
fn a_second_copy_of_the_app_keeps_recorded_and_listed_data() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let zebra = f.h("Library/Application Support/Zebra");
    let rc = f.h(".foorc");
    // Installed without a package.
    f.file(
        f.env
            .s("opt/homebrew/Caskroom/foo/.metadata/INSTALL_RECEIPT.json"),
        r#"{"uninstall_artifacts":[{"uninstall":[{"quit":"com.acme.Foo"}]},{"zap":[{"trash":["~/.foorc"]}]}]}"#,
    );
    let version = f.env.s("opt/homebrew/Caskroom/foo/1.0");
    fs::create_dir_all(&version).unwrap();
    std::os::unix::fs::symlink(&app, version.join("Foo.app")).unwrap();
    record(
        &f,
        app.clone(),
        fsutil::now(),
        &[(&zebra, trace::How::Observed)],
    );
    let stays = |p: &Path| find_item(&plan(&f, &app), p).is_some_and(|i| i.blocked.is_some());
    assert!(!stays(&zebra) && !stays(&rc));
    assert!(find_item(&plan(&f, &app), &rc).is_some());
    let copy = f.env.h("Applications/Foo Old.app");
    f.file(
        copy.join("Contents/Info.plist"),
        &super::fx::info("Foo", "com.acme.Foo"),
    );
    f.file(copy.join("Contents/MacOS/Foo"), "#!/bin/sh\n");
    assert!(stays(&zebra) && stays(&rc) && !stays(&app));
}

#[test]
fn an_unreadable_app_casts_doubt_on_parts_of_an_opened_folder_too() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    cask(&f, "foo", "com.acme.Foo", &["~/.suite/foo"]);
    let foo = f.h(".suite/foo/x").parent().unwrap().to_path_buf();
    let pro = f.h(".suite/com.acme.Foo.pro");
    let suite = f.env.h(".suite");
    let seen = [(suite.as_path(), trace::How::Observed)];
    record(&f, app.clone(), fsutil::now(), &seen);
    let closed = f.env.s("Applications/Vendor");
    fs::create_dir_all(&closed).unwrap();
    let active = |p: &Path| find_item(&plan(&f, &app), p).is_some_and(Item::active);
    assert!(active(&pro));
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    let (pro_active, foo_active) = (active(&pro), active(&foo));
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!pro_active && foo_active);
}

#[test]
fn a_folder_named_by_bundle_id_is_opened_when_another_app_wrote_in_it() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let other = f.app("Barista", "com.other.Barista");
    let base = "Library/Application Support/com.acme.Foo";
    let [db, beans, rest] =
        ["com.acme.Foo.db", "beans", "rest"].map(|n| f.h(&format!("{base}/{n}")));
    let seen = [(beans.as_path(), trace::How::Observed)];
    saw(&f, "Barista", "com.other.Barista", &other, &seen);
    let p = plan(&f, &app);
    assert!(find_item(&p, &db).is_some_and(Item::active));
    assert!(find_item(&p, &beans).is_some_and(|i| i.blocked.is_some()));
    let rest = find_item(&p, &rest).unwrap();
    assert!(!rest.selected && rest.blocked.is_none());
}

#[test]
fn a_folder_of_another_app_is_not_opened_for_a_file_with_this_apps_name() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    f.app("Barista", "com.other.Barista");
    let theirs = f.h(".barista/com.acme.Foo.json");
    let dir = theirs.parent().unwrap();
    record(
        &f,
        app.clone(),
        fsutil::now(),
        &[(dir, trace::How::Observed)],
    );
    let p = plan(&f, &app);
    assert!(find_item(&p, dir).is_some_and(|i| i.blocked.is_some()));
    assert!(find_item(&p, &theirs).is_none());
}

#[test]
fn a_part_with_the_longer_bundle_id_of_another_app_stays() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    f.app("Foo Pro", "com.acme.Foo.pro");
    cask(&f, "foo", "com.acme.Foo", &["~/.suite/foo"]);
    f.h(".suite/foo/x");
    let pro = f.h(".suite/com.acme.Foo.pro.json");
    record(
        &f,
        app.clone(),
        fsutil::now(),
        &[(&f.env.h(".suite"), trace::How::Observed)],
    );
    assert!(find_item(&plan(&f, &app), &pro).is_some_and(|i| i.blocked.is_some()));
}

#[test]
fn a_folder_opened_for_two_leaving_apps_still_holds_back_a_third() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let bar = f.app("Barista", "com.other.Barista");
    let third = f.app("Mocha", "com.third.Mocha");
    cask(&f, "barista", "com.other.Barista", &["~/.foo/barista"]);
    f.h(".foo/barista/x");
    let mixed = f.h(".foo/mixed/deep/com.third.Mocha/x");
    let written = f.h(".foo/written/deep");
    // It has the first app's name, so only the parts of the third are held back.
    let rest = f.h(".foo/rest");
    let folder = f.env.h(".foo");
    let seen = [(folder.as_path(), trace::How::Observed)];
    record(&f, foo.clone(), fsutil::now(), &seen);
    let seen = [(written.as_path(), trace::How::Observed)];
    saw(&f, "Mocha", "com.third.Mocha", &third, &seen);
    let plans = uninstall::plan_many(&f.env, &[foo, bar], &ctl()).unwrap();
    for t in [&mixed, &written] {
        let i = (plans[0].items.iter())
            .find(|i| t.starts_with(&i.path))
            .unwrap();
        assert!(i.blocked.is_some(), "{}", i.path.display());
    }
    assert!(find_item(&plans[0], &rest).is_some_and(|i| i.blocked.is_none()));
}

#[test]
fn the_advice_about_kept_settings_can_be_followed() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let line = format!("export FOO=\"{}/Contents/MacOS\"\n", app.display());
    f.file(f.env.h(".zshrc"), &line);
    let p = plan(&f, &app);
    let o = uninstall::run(&f.env, &[p], Mode::Recoverable, false, &ctl());
    let left = &o.residue[0].1.left;
    assert_eq!(left.len(), 1);
    assert!(left[0].action.starts_with("Edit the file yourself"));
}

#[test]
fn permissions_stay_when_the_other_copy_of_the_app_does() {
    for swap in [false, true] {
        let f = Fx::new();
        let first = f.app("Foo", "com.acme.Foo");
        let second = f.app("Old/Foo", "com.acme.Foo");
        let cache = f.h("Library/Caches/com.acme.Foo/x");
        let mut apps = vec![first.clone(), second.clone()];
        if swap {
            apps.reverse();
        }
        let plans = uninstall::plan_many(&f.env, &apps, &ctl()).unwrap();
        let shared: Vec<&str> = (plans.iter().flat_map(|p| &p.regs))
            .filter(|r| r.selected && r.title.starts_with("Privacy permissions"))
            .map(|r| r.title.as_str())
            .collect();
        assert_eq!(shared.len(), 1);
        let locked = second.parent().unwrap();
        fs::set_permissions(locked, fs::Permissions::from_mode(0o555)).unwrap();
        let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
        fs::set_permissions(locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!first.exists() && second.exists() && cache.exists());
        assert_eq!(o.report.ids.len(), 2);
        let entries = crate::journal::all(&f.env);
        let reset = |r: &crate::journal::Record| matches!(r.step, Step::Privacy { .. });
        assert!(!entries.iter().flat_map(|e| e.done()).any(reset), "{swap}");
    }
}

/// Homebrew's record of a cask that is a plain app, without a package.
fn plain_cask(f: &Fx, token: &str, id: &str, app: &Path, zap: &[&str]) {
    f.file(
        f.env.s(format!(
            "opt/homebrew/Caskroom/{token}/.metadata/INSTALL_RECEIPT.json"
        )),
        &serde_json::json!({"uninstall_artifacts": [
            {"uninstall": [{"quit": id}]},
            {"zap": [{"trash": zap}]}
        ]})
        .to_string(),
    );
    let version = f.env.s(format!("opt/homebrew/Caskroom/{token}/1.0"));
    fs::create_dir_all(&version).unwrap();
    std::os::unix::fs::symlink(app, version.join(app.file_name().unwrap())).unwrap();
}

#[test]
fn what_homebrew_lists_stays_when_it_has_another_apps_name() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    f.app("Barista", "com.other.Barista");
    let zap = [
        "~/Library/Application Support/Barista",
        "~/Library/Logs/Barista.log",
        "~/Library/Caches/Barista/shared",
        "~/Library/Application Support/Zebra",
    ];
    plain_cask(&f, "foo", "com.acme.Foo", &app, &zap);
    f.h("Library/Application Support/Barista/x");
    f.h("Library/Logs/Barista.log");
    f.h("Library/Caches/Barista/shared/x");
    f.h("Library/Application Support/Zebra/x");
    let p = plan(&f, &app);
    for theirs in &zap[..3] {
        let i = find_item(&p, &f.env.h(&theirs[2..])).unwrap();
        assert_eq!(i.blocked.as_deref(), Some("Barista uses it too"));
    }
    let own = find_item(&p, &f.env.h(&zap[3][2..])).unwrap();
    assert!(own.blocked.is_none());
}

#[test]
fn an_app_that_was_moved_keeps_what_it_was_seen_writing() {
    use trace::How::Observed;
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let other = f.app("Barista", "com.other.Barista");
    let zebra = f.h("Library/Application Support/Zebra/x");
    let zebra = zebra.parent().unwrap();
    record(&f, app.clone(), fsutil::now(), &[(zebra, Observed)]);
    saw(
        &f,
        "Barista",
        "com.other.Barista",
        &other,
        &[(zebra, Observed)],
    );
    let stays = || find_item(&plan(&f, &app), zebra).is_some_and(|i| i.blocked.is_some());
    assert!(stays());
    let moved = f.env.s("Applications/Coffee/Barista 2.app");
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::rename(&other, &moved).unwrap();
    assert!(stays());
    fs::remove_dir_all(&moved).unwrap();
    assert!(!stays(), "an app that is gone needs nothing");
}

#[test]
fn accented_names_are_the_same_however_they_are_written() {
    let (one, two) = ("Caf\u{e9} Noir", "Cafe\u{301} Noir");
    assert_eq!(fsutil::composed(two), one);
    for (app_name, folder) in [(one, two), (two, one)] {
        let f = Fx::new();
        let app = f.app(app_name, "com.acme.Noir");
        let foo = f.app("Foo", "com.acme.Foo");
        let dir = f.h(&format!("Library/Application Support/{folder}/x"));
        let dir = dir.parent().unwrap();
        assert!(find_item(&plan(&f, &app), dir).is_some());
        record(
            &f,
            foo.clone(),
            fsutil::now(),
            &[(dir, trace::How::Observed)],
        );
        let p = plan(&f, &foo);
        assert!(find_item(&p, dir).is_some_and(|i| i.blocked.is_some()));
    }
}

#[test]
fn a_recorded_file_named_after_another_app_stays() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    f.app("Barista", "com.other.Barista");
    f.app("Logs", "com.third.Logs"); // the name of a place says nothing
    let theirs = ["Library/Logs/Barista.log", "Library/Caches/Barista.json"].map(|p| f.h(p));
    let own = f.h("Library/Logs/zebra.log");
    let seen: Vec<(&Path, trace::How)> = (theirs.iter())
        .chain([&own])
        .map(|p| (p.as_path(), trace::How::Observed))
        .collect();
    record(&f, app.clone(), fsutil::now(), &seen);
    let p = plan(&f, &app);
    for t in &theirs {
        assert!(find_item(&p, t).is_some_and(|i| i.blocked.is_some()));
    }
    assert!(find_item(&p, &own).is_some_and(Item::active));
}

#[test]
fn a_folder_that_is_not_selected_is_opened_for_what_has_the_apps_id() {
    let mut f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let own = f.h(".suite/com.acme.Foo.json");
    let rest = f.h(".suite/rest");
    let suite = f.env.h(".suite");
    let seen = [(suite.as_path(), trace::How::Observed)];
    record(&f, app.clone(), fsutil::now(), &seen);
    let p = plan(&f, &app);
    assert!(find_item(&p, &own).is_some_and(Item::active));
    assert!(find_item(&p, &rest).is_some_and(|i| !i.selected && i.blocked.is_none()));

    // Nothing is gained by opening it when that one thing may not go.
    let settings = serde_json::json!({ "exclusions": [own] }).to_string();
    f.file(f.env.data.join("settings.json"), &settings);
    f.env.reload_exclusions();
    let p = plan(&f, &app);
    assert!(find_item(&p, &rest).is_none() && find_item(&p, &own).is_none());
    assert!(find_item(&p, &suite).is_some_and(|i| !i.active()));
}

#[test]
fn an_app_named_twice_is_planned_once() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let cache = f.h("Library/Caches/com.acme.Foo/x");
    let twice = [app.clone(), app.clone()];
    let plans = uninstall::plan_many(&f.env, &twice, &ctl()).unwrap();
    assert_eq!(plans.len(), 1);
    assert!(find_item(&plans[0], cache.parent().unwrap()).is_some_and(Item::active));
}

#[test]
fn the_report_says_that_an_app_that_did_not_go_keeps_its_own_data() {
    use trace::How::Observed;
    let f = Fx::new();
    let foo = f.app("Locked/Foo", "com.acme.Foo");
    let bar = f.app("Barista", "com.other.Barista");
    let cache = f.h("Library/Caches/com.acme.Foo/x");
    let cache = cache.parent().unwrap();
    let zebra = f.h("Library/Application Support/Zebra/x");
    let zebra = zebra.parent().unwrap();
    record(&f, foo.clone(), fsutil::now(), &[(zebra, Observed)]);
    saw(
        &f,
        "Barista",
        "com.other.Barista",
        &bar,
        &[(zebra, Observed)],
    );
    let plans = uninstall::plan_many(&f.env, &[foo.clone(), bar.clone()], &ctl()).unwrap();
    let locked = foo.parent().unwrap();
    fs::set_permissions(locked, fs::Permissions::from_mode(0o555)).unwrap();
    let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    fs::set_permissions(locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(foo.exists() && !bar.exists() && cache.exists() && zebra.exists());
    let (name, of_foo) = &o.residue[0];
    assert_eq!(name, "Foo");
    let about = |p: &Path| {
        let shown = f.env.pretty(p);
        let l = of_foo.left.iter().find(|l| l.what == shown).unwrap();
        (l.why.clone(), l.action.clone())
    };
    assert!(about(&foo).0.starts_with("Could not be removed"));
    for own in [cache, zebra] {
        let expected = ("Kept: Foo is still installed".into(), "Try again".into());
        assert_eq!(about(own), expected);
    }
    let remembered = (of_foo.left.iter()).filter(|l| l.what.starts_with("Privacy"));
    assert!(remembered.into_iter().all(|l| l.why.contains("Foo is")));
}

#[test]
fn a_folder_listed_piece_by_piece_is_not_named_again_as_a_whole() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let bar = f.app("Barista", "com.other.Barista");
    cask(&f, "foo", "com.acme.Foo", &["~/.suite/foo"]);
    f.h(".suite/foo/x");
    let rest = f.h(".suite/rest");
    let suite = f.env.h(".suite");
    let seen = [(suite.as_path(), trace::How::Observed)];
    record(&f, foo.clone(), fsutil::now(), &seen);
    saw(&f, "Barista", "com.other.Barista", &bar, &seen);
    let of_foo = plan(&f, &foo);
    assert!(find_item(&of_foo, &rest).is_some_and(|i| i.blocked.is_some()));
    // The other app is still there and lists the whole folder.
    let mut of_bar = plan(&f, &bar);
    of_bar.items.retain(|i| !i.path.starts_with(&suite));
    of_bar.items.push(Item::new(
        suite.clone(),
        "App data",
        "x",
        crate::safety::Scope::Uninstall,
    ));
    fs::remove_dir_all(&foo).unwrap();
    fs::remove_dir_all(f.env.h(".suite/foo")).unwrap();
    let rep = ops::Report::default();
    let r = uninstall::verify(&f.env, &of_foo, &[&of_foo, &of_bar], &rep);
    let lines: Vec<&str> = (r.left.iter())
        .filter(|l| l.what.contains(".suite"))
        .map(|l| l.what.as_str())
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].ends_with("/rest"));
}

#[test]
fn the_numbers_leave_out_what_an_unticked_app_needs() {
    let f = Fx::new();
    let (foo, bar, theirs, own) = entangled(&f, "Barista");
    let apps = [foo.clone(), bar.clone()];
    let mut plans = uninstall::plan_many(&f.env, &apps, &ctl()).unwrap();
    let as_planned = serde_json::to_string(&plans).unwrap();
    uninstall::hold_back(&f.env, &mut plans, &ctl());
    assert_eq!(serde_json::to_string(&plans).unwrap(), as_planned);

    let app = plans[1].items.iter_mut().find(|i| i.path == bar).unwrap();
    app.selected = false;
    uninstall::hold_back(&f.env, &mut plans, &ctl());
    let why = |p: &Path| find_item(&plans[0], p).map(|i| (i.selected, i.blocked.as_deref()));
    for t in &theirs[..2] {
        assert_eq!(why(t), Some((false, Some("Barista uses it too"))));
    }
    assert_eq!(why(&own), Some((true, None)));
    let (count, _) = plans[0].total();
    let files = plans[0].items.iter().filter(|i| i.active()).count();
    let regs = plans[0].regs.iter().filter(|r| r.selected).count();
    assert_eq!(count, files + regs);
    let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    assert_eq!(o.report.done, count);
    assert!(theirs.iter().all(|t| t.exists()) && bar.exists() && !foo.exists());
}

#[test]
fn a_shared_background_item_is_stopped_with_the_last_app_that_needs_it() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let bar = f.app("Barista", "com.other.Barista");
    let agent = f.job(
        f.env.h("Library/LaunchAgents/com.acme.Foo.sync.plist"),
        "com.acme.Foo.sync",
        Path::new("/usr/bin/true"),
    );
    let seen = [(agent.as_path(), trace::How::Observed)];
    saw(&f, "Barista", "com.other.Barista", &bar, &seen);
    let plans = uninstall::plan_many(&f.env, &[foo, bar], &ctl()).unwrap();
    assert!(find_item(&plans[0], &agent).is_some_and(Item::active));
    let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    assert!(!agent.exists() && o.report.failed.is_empty());
    let stops = |title: &str| {
        let all = crate::journal::all(&f.env);
        let e = all.iter().find(|e| e.head.title == title).unwrap();
        (e.done())
            .filter(|r| matches!(&r.step, Step::Unload { plist, .. } if *plist == agent))
            .count()
    };
    assert_eq!((stops("Uninstall Foo"), stops("Uninstall Barista")), (0, 1));
}

#[test]
fn an_uninstall_that_was_cancelled_changes_nothing() {
    let f = Fx::new();
    let (foo, bar, theirs, own) = entangled(&f, "Barista");
    let apps = [foo.clone(), bar.clone()];
    let plans = uninstall::plan_many(&f.env, &apps, &ctl()).unwrap();
    let stopped = ctl();
    stopped.stop();
    let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &stopped);
    assert!(o.report.cancelled && o.report.ids.is_empty() && o.residue.is_empty());
    assert!(foo.exists() && bar.exists() && own.exists() && theirs.iter().all(|t| t.exists()));
}

#[test]
fn that_something_appeared_with_another_app_does_not_outweigh_better_signs() {
    use trace::How::{Observed, Timing};
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let other = f.app("Barista", "com.other.Barista");
    let own = f.h(".suite/com.acme.Foo.json");
    let rest = f.h(".suite/rest");
    let log = f.h("Library/Logs/zebra.log");
    let odd = f.h("Library/Logs/odd.log");
    let suite = f.env.h(".suite");
    let seen = [
        (suite.as_path(), Observed),
        (&log, Observed),
        (&odd, Timing),
    ];
    record(&f, app.clone(), fsutil::now(), &seen);
    assert!(find_item(&plan(&f, &app), &odd).is_some());
    let timed = [&rest, &log, &odd].map(|p| (p.as_path(), Timing));
    saw(&f, "Barista", "com.other.Barista", &other, &timed);
    let p = plan(&f, &app);
    assert!(find_item(&p, &own).is_some_and(Item::active));
    assert!(find_item(&p, &log).is_some_and(Item::active));
    assert!(find_item(&p, &rest).is_some_and(|i| !i.selected && i.blocked.is_none()));
    assert!(find_item(&p, &odd).is_none(), "either app's");
}

#[test]
fn a_folder_with_the_apps_name_that_the_app_writes_in_goes_whole() {
    use trace::How::{Observed, SameSoftware, Timing};
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let db = f.h("Library/Application Support/Foo/db");
    let folder = db.parent().unwrap();
    f.h("Library/Application Support/Foo/rest");
    let tool = f.h(".foo/db");
    let selected = || find_item(&plan(&f, &app), folder).is_some_and(Item::active);
    for how in [Timing, SameSoftware] {
        record(&f, app.clone(), fsutil::now(), &[(&db, how)]);
        assert!(!selected());
    }
    let seen = [(db.as_path(), Observed), (&tool, Observed)];
    record(&f, app.clone(), fsutil::now(), &seen);
    assert!(selected());
    let p = plan(&f, &app);
    assert!(find_item(&p, &f.env.h(".foo")).is_some_and(|i| !i.selected));

    // Another app that writes there as well has a say, and so does one of the same name.
    let other = f.app("Barista", "com.other.Barista");
    let theirs = f.h("Library/Application Support/Foo/beans");
    saw(
        &f,
        "Barista",
        "com.other.Barista",
        &other,
        &[(&theirs, Observed)],
    );
    let p = plan(&f, &app);
    assert!(find_item(&p, folder).is_none());
    assert!(find_item(&p, &theirs).is_some_and(|i| i.blocked.is_some()));
    fs::remove_dir_all(&other).unwrap();
    assert!(selected());
    let inside = f.h("Library/Application Support/Foo/Mocha/x");
    let mocha = f.app("Mocha", "com.third.Mocha");
    assert!(!find_item(&plan(&f, &app), folder).is_some_and(Item::active) && inside.exists());
    fs::remove_dir_all(&mocha).unwrap();
    f.app("Old/Foo", "com.third.Foo");
    assert!(!selected());
}

#[test]
fn permissions_an_unticked_copy_needs_are_said_to_be_kept_for_it() {
    let f = Fx::new();
    let first = f.app("Foo", "com.acme.Foo");
    let second = f.app("Old/Foo", "com.acme.Foo");
    f.h("Library/Caches/com.acme.Foo/x");
    let apps = [first.clone(), second.clone()];
    let mut plans = uninstall::plan_many(&f.env, &apps, &ctl()).unwrap();
    let app = (plans[1].items.iter_mut()).find(|i| i.path == second);
    app.unwrap().selected = false;
    uninstall::hold_back(&f.env, &mut plans, &ctl());
    let of_first = |p: &uninstall::Plan| {
        let r = (p.regs.iter()).find(|r| r.title.starts_with("Privacy permissions"));
        r.map(|r| (r.selected, r.blocked.clone())).unwrap()
    };
    let expected = (false, Some("Foo uses it too".to_owned()));
    assert_eq!(of_first(&plans[0]), expected);
    let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    assert!(!first.exists() && second.exists());
    assert_eq!(o.report.done, plans[0].total().0);
}

#[test]
fn a_list_of_homebrew_and_writing_there_are_enough_only_for_a_lone_app() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let zap = "Library/Application Support/Zebra";
    plain_cask(
        &f,
        "foo",
        "com.acme.Foo",
        &app,
        &["~/Library/Application Support/Zebra"],
    );
    let db = f.h(&format!("{zap}/db"));
    let rest = f.h(&format!("{zap}/rest"));
    let seen = [(db.as_path(), trace::How::Observed)];
    record(&f, app.clone(), fsutil::now(), &seen);
    assert!(find_item(&plan(&f, &app), &f.env.h(zap)).is_some_and(Item::active));
    f.app("Two", "com.acme.Two");
    let p = plan(&f, &app);
    assert!(find_item(&p, &db).is_some_and(Item::active));
    assert!(find_item(&p, &rest).is_some_and(|i| !i.selected));
}

#[test]
fn the_report_says_why_settings_and_documents_are_still_there() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let line = format!("export FOO=\"{}/Contents/MacOS\"\n", app.display());
    f.file(f.env.h(".zshrc"), &line);
    let work = f.h("Documents/Foo/letter.txt");
    let mut p = plan(&f, &app);
    let n = (p.regs.iter()).position(|r| matches!(r.step, Step::Lines { .. }));
    let n = n.unwrap();
    let title = p.regs[n].title.clone();
    let shown = p.regs[n].step.describe(&f.env);
    let said = |p: &uninstall::Plan, rep: &ops::Report, what: &str| {
        let left = uninstall::verify(&f.env, p, &[p], rep).left;
        let l = left.into_iter().find(|l| l.what == what).unwrap();
        (l.why, l.action)
    };
    let nothing = ops::Report::default();
    let own = |r: &(String, String)| r.0 == "Kept: Foo is still installed";
    p.regs[n].selected = true;
    assert!(own(&said(&p, &nothing, &title)));
    p.regs[n].selected = false;
    let why = said(&p, &nothing, &title).0;
    assert!(why.starts_with("Kept: you did not select it (refers to the app: export FOO="));

    fs::remove_dir_all(&app).unwrap();
    p.regs[n].selected = true;
    let note = |what: &str, why: &str| {
        vec![ops::Failure {
            what: what.into(),
            why: why.into(),
        }]
    };
    let kept = ops::Report {
        kept: note(&title, "Barista uses it too"),
        ..Default::default()
    };
    let failed = ops::Report {
        failed: note(&shown, "it is locked"),
        ..Default::default()
    };
    assert_eq!(said(&p, &nothing, &title).0, "macOS still lists it");
    let (why, action) = said(&p, &kept, &title);
    assert_eq!(why, "Kept: Barista uses it too");
    assert!(action.starts_with("Leave it"));
    assert_eq!(
        said(&p, &failed, &title).0,
        "Could not be removed: it is locked"
    );
    p.regs[n].selected = false;
    p.regs[n].blocked = Some("Barista uses it too".into());
    assert_eq!(said(&p, &nothing, &title).0, "Kept: Barista uses it too");

    let folder = f.env.pretty(work.parent().unwrap());
    let (why, action) = said(&p, &nothing, &folder);
    assert_eq!(why, "Kept: it may be your own work");
    assert!(action.starts_with("Delete it in Finder"));
}

/// Two apps with a hidden folder each and a profile that names both.
fn profiled(f: &Fx, text: &str) -> (PathBuf, PathBuf, PathBuf) {
    let foo = f.app("Foo", "com.acme.Foo");
    let bar = f.app("Barista", "com.other.Barista");
    f.h(".foo/bin/x");
    f.h(".barista/bin/x");
    let zshrc = f.file(f.env.h(".zshrc"), text);
    (foo, bar, zshrc)
}

fn select_lines(p: &mut uninstall::Plan) {
    for r in &mut p.regs {
        r.selected |= matches!(r.step, Step::Lines { .. }) && r.blocked.is_none();
    }
}

#[test]
fn lines_of_a_shell_profile_come_back_with_every_undo() {
    let text = "export A=1\n# foo\nexport PATH=\"$HOME/.foo/bin:$PATH\"\nexport B=2\n\
                alias foo=~/.foo/bin/x\nexport PATH=\"$HOME/.barista/bin:$PATH\"\n";
    let f = Fx::new();
    let (foo, bar, zshrc) = profiled(&f, text);
    let mut plans = uninstall::plan_many(&f.env, &[foo, bar], &ctl()).unwrap();
    plans.iter_mut().for_each(select_lines);
    let said = |p: &uninstall::Plan| {
        let r = p.regs.iter().find(|r| r.title.contains("zshrc")).unwrap();
        (r.title.clone(), r.why.clone())
    };
    let (title, why) = said(&plans[0]);
    assert_eq!(title, "3 lines in ~/.zshrc");
    assert!(why.contains("# foo") && why.contains("$PATH") && why.contains("alias foo"));
    let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    assert!(o.report.failed.is_empty(), "{:?}", o.report.failed);
    assert_eq!(
        fs::read_to_string(&zshrc).unwrap(),
        "export A=1\nexport B=2\n"
    );
    for id in o.report.ids.iter().rev() {
        let r = ops::undo(&f.env, *id, &ctl());
        assert!(r.failed.is_empty(), "{:?}", r.failed);
    }
    assert_eq!(fs::read_to_string(&zshrc).unwrap(), text);
}

#[test]
fn a_line_that_something_else_needs_too_stands_alone() {
    let text = "export PATH=\"$HOME/.foo/bin:$HOME/.barista/bin:$PATH\"\n\
                export PATH=\"${HOME}/.foo/bin:$HOME/tools:$PATH\"\n\
                [ -s ~/.foo/env ] && . ~/.foo/env 2>/dev/null\n\
                alias both='~/.foo/bin/x /Applications/Other.app/y'\n";
    let f = Fx::new();
    let (foo, bar, zshrc) = profiled(&f, text);
    let mut p = plan(&f, &foo);
    let used = Some("Barista uses it too".to_owned());
    assert_eq!(
        line_entries(&p),
        [
            (vec![0], Certainty::Possible, used),
            (vec![1], Certainty::Possible, None),
            (vec![3], Certainty::Possible, None),
            (vec![2], Certainty::Likely, None),
        ]
    );
    // With the other app gone too, nobody is known to need the first one.
    let both = uninstall::plan_many(&f.env, &[foo, bar], &ctl()).unwrap();
    assert!(line_entries(&both[0]).iter().all(|l| l.2.is_none()));

    // Chosen by hand they go in one edit. What an installed app uses stays even then.
    for r in &mut p.regs {
        r.selected |= matches!(r.step, Step::Lines { .. });
    }
    let o = uninstall::run(&f.env, &[p], Mode::Recoverable, false, &ctl());
    assert!(o.report.failed.is_empty(), "{:?}", o.report.failed);
    let first = text.lines().next().unwrap();
    assert_eq!(fs::read_to_string(&zshrc).unwrap(), format!("{first}\n"));
    let kept = (o.residue[0].1.left.iter()).find(|l| l.what.contains("zshrc"));
    assert_eq!(kept.unwrap().why, "Kept: Barista uses it too");
    assert!(ops::undo(&f.env, o.report.ids[0], &ctl()).failed.is_empty());
    assert_eq!(fs::read_to_string(&zshrc).unwrap(), text);
}

#[test]
fn the_rest_of_a_developers_folder_is_shown_when_no_other_app_of_theirs_stays() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let own = f.h("Library/Application Support/Acme/Foo/x");
    let rest = f.h("Library/Application Support/Acme/license.db");
    f.app("Barista", "com.other.Barista");
    let theirs = f.h("Library/Application Support/Acme/Barista/x");
    let theirs = theirs.parent().unwrap();
    let p = plan(&f, &foo);
    assert!(find_item(&p, own.parent().unwrap()).is_some());
    assert!(find_item(&p, &rest).is_some_and(|i| !i.selected && i.blocked.is_none()));
    assert!(find_item(&p, theirs).is_some_and(|i| i.blocked.is_some()));
    let o = uninstall::run(&f.env, &[p], Mode::Recoverable, false, &ctl());
    let shown = f.env.pretty(&rest);
    assert!(rest.exists() && o.residue[0].1.left.iter().any(|l| l.what == shown));

    let foo = f.app("Foo", "com.acme.Foo");
    let two = f.app("Two", "com.acme.Two");
    assert!(find_item(&plan(&f, &foo), &rest).is_none());
    let both = uninstall::plan_many(&f.env, &[foo, two], &ctl()).unwrap();
    assert!(find_item(&both[0], &rest).is_some_and(|i| !i.selected));
}

#[test]
fn a_file_with_the_id_of_an_app_that_leaves_too_goes_from_a_shared_folder() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let bar = f.app("Barista", "com.other.Barista");
    let third = f.app("Mocha", "com.third.Mocha");
    let [a, b, c, rest] = ["com.acme.Foo", "com.other.Barista", "com.third.Mocha", "x"]
        .map(|n| f.h(&format!(".shared/{n}.json")));
    let shared = f.env.h(".shared");
    let seen = [(shared.as_path(), trace::How::Observed)];
    record(&f, foo.clone(), fsutil::now(), &seen);
    saw(&f, "Barista", "com.other.Barista", &bar, &seen);
    // The third stays: its file does.
    let plans = uninstall::plan_many(&f.env, &[foo.clone(), bar.clone()], &ctl()).unwrap();
    assert!((plans.iter()).all(|p| !find_item(p, &c).is_some_and(Item::active)));
    let plans = uninstall::plan_many(&f.env, &[foo, bar, third], &ctl()).unwrap();
    let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    assert!(![a, b, c].iter().any(|p| p.exists()) && rest.exists());
    assert_eq!(
        o.residue.iter().map(|(_, r)| r.left.len()).sum::<usize>(),
        1
    );
    // It is named once, but the other app that used the folder says so.
    let count = |(n, r): &(String, uninstall::Residue)| r.verdict(n).starts_with("What is left");
    assert_eq!(o.residue.iter().filter(|r| count(r)).count(), 1);
}

#[test]
fn what_is_listed_for_another_app_still_counts_in_the_verdict() {
    for swap in [false, true] {
        let f = Fx::new();
        let (foo, bar, theirs, _) = entangled(&f, "Locked/Barista");
        let mut apps = vec![foo, bar.clone()];
        if swap {
            apps.reverse();
        }
        let plans = uninstall::plan_many(&f.env, &apps, &ctl()).unwrap();
        let locked = bar.parent().unwrap();
        fs::set_permissions(locked, fs::Permissions::from_mode(0o555)).unwrap();
        let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
        fs::set_permissions(locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(theirs.iter().all(|t| t.exists()));
        let (name, r) = (o.residue.iter()).find(|(n, _)| n == "Foo").unwrap();
        assert!(
            !r.verdict(name).starts_with("Nothing"),
            "{swap}: {}",
            r.verdict(name)
        );
    }
}

#[test]
fn a_folder_that_could_not_be_read_says_what_helps() {
    use std::io::Error;
    let closed = |n| find::closed(&Error::from_raw_os_error(n));
    assert_eq!(closed(libc::EPERM), crate::item::NEEDS_FDA);
    assert!(closed(libc::EACCES).contains("could not inspect"));

    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let dir = f.h("Library/Application Support/com.acme.Foo/inner/x");
    let inner = dir.parent().unwrap();
    fs::set_permissions(inner, fs::Permissions::from_mode(0o000)).unwrap();
    let p = plan(&f, &app);
    let o = uninstall::run(&f.env, &[p], Mode::Recoverable, false, &ctl());
    fs::set_permissions(inner, fs::Permissions::from_mode(0o755)).unwrap();
    let l = (o.residue[0].1.left.iter()).find(|l| l.what.ends_with("com.acme.Foo"));
    assert_eq!(l.unwrap().action, "Check access and scan again");

    // A folder that is left is not said to be unchecked as well.
    let app = f.app("Two", "com.acme.Two");
    let dir = f.h("Library/Application Support/Acme/x");
    let dir = dir.parent().unwrap();
    let two = [(dir, trace::How::Observed)];
    saw(&f, "Two", "com.acme.Two", &app, &two);
    fs::set_permissions(dir, fs::Permissions::from_mode(0o000)).unwrap();
    let p = plan(&f, &app);
    let o = uninstall::run(
        &f.env,
        std::slice::from_ref(&p),
        Mode::Recoverable,
        false,
        &ctl(),
    );
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
    let r = &o.residue[0].1;
    let shown = f.env.pretty(dir);
    assert!(p.unread.iter().any(|u| u == dir) && r.left.iter().any(|l| l.what == shown));
    assert!(!r.unchecked.iter().any(|l| l.what == shown));

    let mut items = p.items;
    items[0].blocked = Some(crate::item::NEEDS_FDA.into());
    assert_eq!(find::kept_from_owl(&items), [items[0].path.clone()]);
}

#[test]
fn what_a_cancelled_uninstall_left_can_be_tried_again() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let cache = f.h("Library/Caches/com.acme.Foo/x");
    let p = plan(&f, &app);
    fs::remove_dir_all(&app).unwrap();
    let rep = ops::Report {
        cancelled: true,
        ..Default::default()
    };
    let r = uninstall::verify(&f.env, &p, &[&p], &rep);
    let shown = f.env.pretty(cache.parent().unwrap());
    let l = r.left.iter().find(|l| l.what == shown).unwrap();
    assert_eq!(l.why, "Kept: you stopped before it was removed");
    assert_eq!(l.action, "Try again");
}

#[test]
fn the_name_an_app_has_in_the_language_of_the_user_counts() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let own = f.h("Library/Application Support/Acme/Trò Chơi/x");
    let own = own.parent().unwrap();
    f.app("Two", "com.acme.Two");
    f.file(
        app.join("Contents/Resources/vi.lproj/InfoPlist.strings"),
        "\"CFBundleDisplayName\" = \"Trò Chơi\";\n",
    );
    f.file(
        app.join("Contents/Resources/fr.lproj/InfoPlist.strings"),
        "\"CFBundleName\" = \"Jeu Simple\";\n",
    );
    assert!(find_item(&plan(&f, &app), own).is_none());
    f.file(
        f.env.h("Library/Preferences/.GlobalPreferences.plist"),
        "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>AppleLanguages</key><array><string>vi-VN</string></array></dict></plist>",
    );
    assert!(find_item(&plan(&f, &app), own).is_some_and(|i| i.certainty == Certainty::Likely));
    let names = Identity::of(&f.env, &app).unwrap().names;
    assert!(!names.contains(&"jeu simple".to_owned()));
}

#[test]
fn permissions_two_copies_share_go_once_with_the_last_one() {
    let f = Fx::new();
    let first = f.app("Foo", "com.acme.Foo");
    let second = f.app("Old/Foo", "com.acme.Foo");
    let plans = uninstall::plan_many(&f.env, &[first, second], &ctl()).unwrap();
    let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    assert!(o.report.kept.is_empty(), "{:?}", o.report.kept);
    let entries = crate::journal::all(&f.env);
    let of = |id: u64| {
        let e = entries.iter().find(|e| e.head.id == id).unwrap();
        (e.records.iter())
            .filter(|r| matches!(r.step, Step::Privacy { .. }))
            .count()
    };
    assert_eq!((of(o.report.ids[0]), of(o.report.ids[1])), (0, 1));
}

#[test]
fn a_repository_is_not_opened_for_what_lies_in_it() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let own = f.h("Library/Application Support/Zebra/com.acme.Foo.json");
    let zebra = own.parent().unwrap();
    let seen = [(zebra, trace::How::SameSoftware)];
    record(&f, app.clone(), fsutil::now(), &seen);
    assert!(find_item(&plan(&f, &app), &own).is_some_and(Item::active));
    f.h("Library/Application Support/Zebra/.git/HEAD");
    let p = plan(&f, &app);
    assert!(find_item(&p, &own).is_none());
    assert!(find_item(&p, zebra).is_some_and(|i| !i.active()));
}

#[test]
fn an_app_outside_the_usual_places_keeps_what_it_was_seen_writing() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let zebra = f.h("Library/Application Support/Zebra/x");
    let zebra = zebra.parent().unwrap();
    let away = f.env.h("Games/Barista.app");
    f.file(
        away.join("Contents/Info.plist"),
        &super::fx::info("Barista", "com.other.Barista"),
    );
    let seen = [(zebra, trace::How::Observed)];
    record(&f, app.clone(), fsutil::now(), &seen);
    saw(&f, "Barista", "com.other.Barista", &away, &seen);
    let stays = || find_item(&plan(&f, &app), zebra).is_some_and(|i| i.blocked.is_some());
    assert!(stays());
    fs::remove_dir_all(&away).unwrap();
    assert!(!stays());
}

#[test]
fn a_product_folder_and_a_crash_report_are_told_by_the_name() {
    let f = Fx::new();
    let app = f.app("Caf\u{e9}", "com.acme.Bean");
    f.app("Two", "com.acme.Two");
    let report = f.file(
        f.env
            .h("Library/Logs/DiagnosticReports/Cafe\u{301}-2026-01-01.ips"),
        "{\"bundleID\":\"com.acme.Bean\"}\n{}",
    );
    let product = f.h("Library/Application Support/Acme/Bean/x");
    let product = product.parent().unwrap();
    let p = plan(&f, &app);
    assert!(find_item(&p, &report).is_some_and(Item::active));
    assert!(find_item(&p, product).is_some_and(Item::active));
    f.app("Bean", "com.other.Bean");
    assert!(find_item(&plan(&f, &app), product).is_some_and(|i| i.blocked.is_some()));
}

#[test]
fn an_empty_folder_of_an_app_that_did_not_go_stays() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let bar = f.app("Locked/Barista", "com.other.Barista");
    let own = f.h("Library/Application Support/Barista/com.acme.Foo/x");
    let folder = own.ancestors().nth(2).unwrap();
    let plans = uninstall::plan_many(&f.env, &[bar.clone(), foo.clone()], &ctl()).unwrap();
    let locked = bar.parent().unwrap();
    fs::set_permissions(locked, fs::Permissions::from_mode(0o555)).unwrap();
    uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    fs::set_permissions(locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!foo.exists() && bar.exists() && !own.exists() && folder.exists());
}

#[test]
fn what_a_search_no_longer_lists_is_not_held_back_for_others() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let bar = f.app("Barista", "com.other.Barista");
    let rc = f.h(".oddrc");
    let seen = [(rc.as_path(), trace::How::Observed)];
    record(&f, foo.clone(), fsutil::now(), &seen);
    let apps = [foo.clone(), bar.clone()];
    let mut plans = uninstall::plan_many(&f.env, &apps, &ctl()).unwrap();
    plans[0]
        .items
        .iter_mut()
        .find(|i| i.path == rc)
        .unwrap()
        .selected = true;
    let app = plans[1].items.iter_mut().find(|i| i.path == bar).unwrap();
    app.selected = false;
    fs::remove_dir_all(f.env.data.join("trace")).unwrap();
    uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    assert!(!foo.exists() && bar.exists() && !rc.exists());
}

#[test]
fn an_unreadable_app_casts_doubt_on_files_of_the_other_apps_that_leave() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let bar = f.app("Barista", "com.other.Barista");
    f.h(".suite/com.acme.Foo.json");
    let pro = f.h(".suite/com.other.Barista.pro");
    let suite = f.env.h(".suite");
    let seen = [(suite.as_path(), trace::How::Observed)];
    record(&f, foo.clone(), fsutil::now(), &seen);
    let closed = f.env.s("Applications/Vendor");
    fs::create_dir_all(&closed).unwrap();
    let active = || {
        let plans = uninstall::plan_many(&f.env, &[foo.clone(), bar.clone()], &ctl()).unwrap();
        (plans.iter()).any(|p| find_item(p, &pro).is_some_and(Item::active))
    };
    assert!(active());
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    let still = active();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!still);
}

/// The numbers of the lines each entry takes, and which app keeps them.
fn line_entries(p: &uninstall::Plan) -> Vec<(Vec<usize>, Certainty, Option<String>)> {
    (p.regs.iter())
        .filter_map(|r| match &r.step {
            Step::Lines { lines, .. } => Some((
                lines.iter().map(|l| l.0).collect(),
                r.certainty,
                r.blocked.clone(),
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn a_line_is_kept_for_the_very_app_whose_path_it_has() {
    let f = Fx::new();
    let mocha = f.app("Big Mocha", "com.third.Mocha");
    f.app("Big Latte", "com.third.Latte");
    let gone = mocha.with_file_name("Big Tea.app");
    let text = format!(
        "export PATH=\"$HOME/.foo/bin:$HOME/.foo-extra/bin:$PATH\"\n\
         alias a='~/.foo/bin/x \"{}/Contents/MacOS/x\"'\n\
         alias b='~/.foo/bin/x \"{}/Contents/MacOS/x\"'\n",
        mocha.display(),
        gone.display()
    );
    let (foo, _, _) = profiled(&f, &text);
    let used = Some("Big Mocha uses it too".to_owned());
    assert_eq!(
        line_entries(&plan(&f, &foo)),
        [
            (vec![0], Certainty::Possible, None),
            (vec![1], Certainty::Possible, used),
            (vec![2], Certainty::Possible, None),
        ]
    );
}

#[test]
fn a_line_inside_a_longer_command_stands_alone() {
    let text = "if [ -f ~/.foo/env ]; then\n  . ~/.foo/env\nfi\n\
                if [ -f ~/.foo/env ]; then . ~/.foo/env; fi\n\
                foo() {\n  ~/.foo/bin/x\n}\n\
                x \\\n  ~/.foo/bin/x\n\
                # if foo is there: ~/.foo/env\nalias foo=~/.foo/bin/x\n";
    let f = Fx::new();
    let (foo, _, _) = profiled(&f, text);
    assert_eq!(
        line_entries(&plan(&f, &foo)),
        [
            (vec![0], Certainty::Possible, None),
            (vec![1], Certainty::Possible, None),
            (vec![5], Certainty::Possible, None),
            (vec![8], Certainty::Possible, None),
            (vec![3, 9, 10], Certainty::Possible, None),
        ]
    );
}

#[test]
fn a_shared_line_you_choose_stays_when_the_other_app_could_not_go() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let bar = f.app("Locked/Barista", "com.other.Barista");
    f.h(".foo/bin/x");
    f.h(".barista/bin/x");
    let text = "export PATH=\"$HOME/.foo/bin:$HOME/.barista/bin:$PATH\"\n";
    let zshrc = f.file(f.env.h(".zshrc"), text);
    let mut plans = uninstall::plan_many(&f.env, &[foo.clone(), bar.clone()], &ctl()).unwrap();
    plans.iter_mut().for_each(select_lines);
    let locked = bar.parent().unwrap();
    fs::set_permissions(locked, fs::Permissions::from_mode(0o555)).unwrap();
    uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    fs::set_permissions(locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!foo.exists() && bar.exists());
    assert_eq!(fs::read_to_string(&zshrc).unwrap(), text);
}

#[test]
fn an_app_is_not_called_gone_when_what_it_left_is_listed_for_another() {
    for locked in [false, true] {
        let f = Fx::new();
        let bar = f.app("Locked/Barista", "com.other.Barista");
        let foo = f.app("Foo", "com.acme.Foo");
        let zebra = f.h("Library/Application Support/Zebra/x");
        let zebra = zebra.parent().unwrap();
        let seen = [(zebra, trace::How::Observed)];
        record(&f, foo.clone(), fsutil::now(), &seen);
        saw(&f, "Barista", "com.other.Barista", &bar, &seen);
        let mut plans = uninstall::plan_many(&f.env, &[bar.clone(), foo], &ctl()).unwrap();
        let i = plans[0].items.iter_mut().find(|i| i.path == zebra).unwrap();
        i.selected = false;
        let folder = bar.parent().unwrap();
        let mode = if locked { 0o555 } else { 0o755 };
        fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
        let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
        if locked {
            fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(zebra.exists() && bar.exists() == locked);
        let (name, r) = &o.residue[1];
        assert!(name == "Foo" && r.left.is_empty(), "{:?}", r.left);
        assert_eq!(
            r.verdict(name),
            "What is left of Foo is listed with the other apps."
        );
    }
}

#[test]
fn all_does_not_take_what_only_a_guess_ties_to_the_app() {
    let f = Fx::new();
    let app = f.app("Orbit", "com.nova.Orbit");
    let names = [
        "Library/Logs/Orbit.log",
        "Library/Application Support/Orbit.db",
        "Library/Application Support/orbit-extra/x",
        ".cache/orbit-runtimes/x",
        ".orbitrc",
        ".orbit.json",
    ];
    let mut files: Vec<PathBuf> = names.iter().map(|n| f.h(n)).collect();
    for k in [2, 3] {
        files[k].pop();
    }
    let other = f.h("Library/Logs/Orbital.log");
    let folder = f.h("Library/Application Support/Orbit/x");
    let mut p = plan(&f, &app);
    p.items.iter_mut().for_each(|i| i.select_with_all(true));
    for x in &files {
        let i = find_item(&p, x).unwrap_or_else(|| panic!("{} is not listed", x.display()));
        assert!(i.by_hand && !i.selected && i.blocked.is_none(), "{i:?}");
    }
    assert!(find_item(&p, &other).is_none());
    assert!(find_item(&p, folder.parent().unwrap()).is_some_and(Item::active));

    // What another installed app may have named is not even listed.
    f.app("Orbit Extra", "com.other.Extra");
    assert!(find_item(&plan(&f, &app), &files[2]).is_none());
}

#[test]
fn a_folder_every_app_uses_is_not_opened_for_an_app_with_its_name() {
    let f = Fx::new();
    let app = f.app("Local", "com.acme.Local");
    let own = f.h(".local/share/com.acme.Local/x");
    let history = f.h(".local/share/fish/fish_history");
    let state = f.h(".local/state/other/x");
    let mut p = plan(&f, &app);
    p.items.iter_mut().for_each(|i| i.select_with_all(true));
    assert!(find_item(&p, own.parent().unwrap()).is_some_and(Item::active));
    for x in [&history, &state] {
        assert!(!p.items.iter().any(|i| x.starts_with(&i.path)));
    }
}

#[test]
fn a_crash_report_of_another_program_is_not_listed_by_its_time() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let dir = "Library/Logs/DiagnosticReports";
    let other = f.h(&format!("{dir}/helperd_2026-01-01.cpu_resource.diag"));
    let own = f.h(&format!("{dir}/Foo_2026-01-01.cpu_resource.diag"));
    let seen = [
        (other.as_path(), trace::How::Timing),
        (own.as_path(), trace::How::Timing),
    ];
    record(&f, app.clone(), fsutil::now(), &seen);
    let p = plan(&f, &app);
    assert!(find_item(&p, &other).is_none() && find_item(&p, &own).is_some());
}

#[test]
fn what_the_shell_reads_as_one_command_is_not_taken_apart() {
    let alone = [
        "load() {\n  . ~/.foo/env\n}",
        "load(){\n. ~/.foo/env\n}",
        "(\n. ~/.foo/env\n)",
        "command -v foo &&\n. ~/.foo/env",
        "true |\n~/.foo/bin/x",
        "export PATH=\"$HOME/.foo/bin:$PATH\"; export EDITOR=vim",
        ". ~/.foo/env; eval \"$(starship init bash)\"",
        ". ~/.foo/env && echo hello",
        "cat <<EOF\n~/.foo/env\nEOF",
        "X=\"one\n~/.foo/env\"",
        "for f in ~/.foo/*.sh\ndo\n:\ndone",
        "if true; then\necho fi\n. ~/.foo/env\nfi",
    ];
    let together = [
        "[ -s ~/.foo/env ] && . ~/.foo/env 2>&1",
        "export PATH=\"$HOME/.foo/bin:$PATH\"; export PATH # it's Foo",
        "if [ -f ~/.foo/env ]; then . ~/.foo/env; fi",
        "alias foo='~/.foo/bin/x; ~/.foo/bin/y'",
        "echo done # don't\n. ~/.foo/env",
    ];
    let shown = |text: &str| {
        let f = Fx::new();
        let (foo, _, _) = profiled(&f, &format!("{text}\nexport LAST=1\n"));
        let p = plan(&f, &foo);
        let lines = p
            .regs
            .iter()
            .filter(|r| matches!(r.step, Step::Lines { .. }));
        lines.map(|r| r.why.clone()).collect::<Vec<_>>()
    };
    for t in alone {
        let v = shown(t);
        assert!(!v.is_empty(), "{t}");
        assert!(
            !v.iter().any(|w| w.starts_with("refers to the app: ")),
            "{t}: {v:?}"
        );
    }
    for t in together {
        let v = shown(t);
        assert!(
            v.len() == 1 && v[0].starts_with("refers to the app: "),
            "{t}: {v:?}"
        );
    }
}

#[test]
fn lines_are_found_when_their_hidden_folder_is_looked_into() {
    let f = Fx::new();
    let app = f.app("Alpha", "com.acme.Alpha");
    f.h(".acme/com.acme.Alpha.json");
    let env = f.h(".acme/env");
    let own = f.h("Library/Application Support/Alpha Tools/bin/x");
    let text = ". ~/.acme/env\nalias x=~/Library/Application\\ Support/Alpha\\ Tools/bin/x\n";
    let zshrc = f.file(f.env.h(".zshrc"), text);
    let seen = [
        (f.env.h(".acme"), trace::How::Observed),
        (
            own.ancestors().nth(2).unwrap().to_path_buf(),
            trace::How::Observed,
        ),
    ];
    let seen: Vec<_> = seen.iter().map(|(p, h)| (p.as_path(), *h)).collect();
    saw(&f, "Alpha", "com.acme.Alpha", &app, &seen);
    let p = plan(&f, &app);
    assert!(find_item(&p, &env).is_some_and(|i| i.by_hand && !i.selected));
    assert_eq!(
        line_entries(&p),
        [
            (vec![0], Certainty::Possible, None),
            (vec![1], Certainty::Likely, None),
        ]
    );
    let o = uninstall::run(&f.env, &[p], Mode::Recoverable, false, &ctl());
    let left: Vec<&str> = o.residue[0]
        .1
        .left
        .iter()
        .map(|l| l.what.as_str())
        .collect();
    assert!(left.contains(&"Line 1 in ~/.zshrc") && left.contains(&"Line 2 in ~/.zshrc"));
    assert_eq!(fs::read_to_string(zshrc).unwrap(), text);
}

#[test]
fn a_line_that_is_there_twice_goes_for_each_app() {
    let text = ". ~/.foo/env\nA=1\n. ~/.barista/env\n. ~/.foo/env\nB=2\n. ~/.barista/env\n";
    let f = Fx::new();
    let (foo, bar, zshrc) = profiled(&f, text);
    let mut plans = uninstall::plan_many(&f.env, &[foo, bar], &ctl()).unwrap();
    plans.iter_mut().for_each(select_lines);
    let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    assert!(o.report.failed.is_empty(), "{:?}", o.report.failed);
    assert_eq!(fs::read_to_string(&zshrc).unwrap(), "A=1\nB=2\n");
    for id in o.report.ids.iter().rev() {
        assert!(ops::undo(&f.env, *id, &ctl()).failed.is_empty());
    }
    assert_eq!(fs::read_to_string(&zshrc).unwrap(), text);
}

#[test]
fn what_an_app_that_stayed_may_need_is_not_to_be_deleted_by_hand() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    let two = f.app("Locked/Two", "com.acme.Two");
    f.h("Library/Application Support/Acme/Foo/x");
    let rest = f.h("Library/Application Support/Acme/shared.db");
    let plans = uninstall::plan_many(&f.env, &[foo.clone(), two.clone()], &ctl()).unwrap();
    let locked = two.parent().unwrap();
    fs::set_permissions(locked, fs::Permissions::from_mode(0o555)).unwrap();
    let o = uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    fs::set_permissions(locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!foo.exists() && two.exists() && rest.exists());
    let shown = f.env.pretty(&rest);
    let mut left = o.residue.iter().flat_map(|(_, r)| &r.left);
    let l = left.find(|l| l.what == shown).unwrap();
    assert!(l.why.contains("Two is still installed"), "{l:?}");
    assert_eq!(l.action, "Leave it. Another app needs it");
}

#[test]
fn a_fish_profile_is_read_the_way_fish_does() {
    let text = "if test -e x\n  . ~/.foo/env\nelse if test -e y\n  echo\nend\n. ~/.foo/env\n\
                switch x\ncase y\n  . ~/.foo/env\nend\n. ~/.foo/env\n";
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.Foo");
    f.h(".foo/env");
    f.file(f.env.h(".config/fish/config.fish"), text);
    assert_eq!(
        line_entries(&plan(&f, &foo)),
        [
            (vec![1], Certainty::Possible, None),
            (vec![8], Certainty::Possible, None),
            (vec![5, 10], Certainty::Likely, None),
        ]
    );
}

#[test]
fn a_program_the_bundle_id_names_counts_as_a_name_too() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Nova");
    let cache = f.h(".cache/nova-runtimes/x");
    let cache = cache.parent().unwrap();
    assert!(find_item(&plan(&f, &app), cache).is_none());
    let program = app.join("Contents/MacOS/nova");
    fs::write(&program, "").unwrap();
    f.file(
        app.join("Contents/Helpers/Nova.app/Contents/Info.plist"),
        &super::fx::info("nova", "com.acme.Nova.cli"),
    );
    assert!(find_item(&plan(&f, &app), cache).is_some_and(|i| i.by_hand));
    // An app with such a name is an app and no data.
    let second = f.env.h("Library/Input Methods/Foo Beta.app/x");
    f.file(second.clone(), "x");
    let second = second.parent().unwrap();
    assert!(find_item(&plan(&f, &app), second).is_none());
}

#[test]
fn files_named_after_a_program_and_sounds_are_shown_but_never_selected() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Nova");
    let folder = f.h(".nova/history");
    let folder = folder.parent().unwrap();
    let sound = f.h("Library/Sounds/nova-alert.wav");
    let named = f.h("Library/Sounds/Foo.aiff");
    let by_id = f.h("Library/Sounds/com.acme.Nova.done.wav");
    let stays = [
        f.h("Library/Sounds/Novation.wav"),
        f.h("Library/Sounds/My song.wav"),
        f.h(".novarc.d/x"),
        f.h("code/site/.nova/x"),
        f.s("opt/homebrew/.nova/x"),
        f.s("opt/.nova/x"),
    ];
    // Without a program of that name, the bundle id alone says too little.
    assert!(find_item(&plan(&f, &app), folder).is_none());
    fs::write(app.join("Contents/MacOS/nova"), "").unwrap();
    f.file(
        app.join("Contents/Helpers/Nova.app/Contents/Info.plist"),
        &super::fx::info("nova", "com.acme.Nova.cli"),
    );
    let mut p = plan(&f, &app);
    for all in [false, true] {
        if all {
            p.items.iter_mut().for_each(|i| i.select_with_all(true));
        }
        for x in [folder, &sound, &named, &by_id] {
            let i = find_item(&p, x).unwrap_or_else(|| panic!("{} is not listed", x.display()));
            assert!(i.by_hand && !i.selected && i.blocked.is_none(), "{i:?}");
        }
    }
    for x in &stays {
        assert!(
            !p.items.iter().any(|i| x.starts_with(&i.path)),
            "{} is not the app's",
            x.display()
        );
    }
    // Sounds nobody claims are the user's own, not left over.
    let left = find::leftovers(&f.env, &ctl());
    assert!(
        !left
            .items
            .iter()
            .any(|i| i.path.starts_with(f.env.h("Library/Sounds")))
    );

    // Chosen by hand it goes, and what was only shown stays.
    let i = p.items.iter_mut().find(|i| i.path == sound).unwrap();
    i.selected = true;
    let o = uninstall::run(&f.env, &[p], Mode::Recoverable, false, &ctl());
    assert!(o.report.failed.is_empty(), "{:?}", o.report.failed);
    assert!(!app.exists() && !sound.exists() && folder.exists() && named.exists());

    // Another app with that name may be the one that made it.
    let app = f.app("Foo", "com.acme.Nova");
    fs::write(app.join("Contents/MacOS/nova"), "").unwrap();
    f.app("Nova", "com.other.Nova");
    assert!(find_item(&plan(&f, &app), folder).is_none());
}

#[test]
fn a_line_that_is_left_is_told_from_one_with_the_same_words_that_went() {
    let text = "true &&\n. ~/.foo/env\nA=1\n. ~/.foo/env\n. ~/.foo/env; . ~/.barista/env\n";
    let f = Fx::new();
    let (foo, _, zshrc) = profiled(&f, text);
    let mut p = plan(&f, &foo);
    for r in &mut p.regs {
        r.selected |= r.title.starts_with("Line 4");
    }
    let o = uninstall::run(&f.env, &[p], Mode::Recoverable, false, &ctl());
    let left: Vec<_> = (o.residue[0]
        .1
        .left
        .iter()
        .filter(|l| l.what.starts_with("Line")))
    .map(|l| (l.what.as_str(), l.why.as_str(), l.action.as_str()))
    .collect();
    assert_eq!(
        left,
        [
            (
                "Line 2 in ~/.zshrc",
                "Kept: you did not select it (refers to the app inside a longer command: . ~/.foo/env)",
                "Edit the file yourself if the lines are no longer needed"
            ),
            (
                "Line 5 in ~/.zshrc",
                "Kept: Barista uses it too",
                "Leave it. Another app needs it"
            ),
        ]
    );
    let now = fs::read_to_string(&zshrc).unwrap();
    assert_eq!(now, text.replacen("A=1\n. ~/.foo/env\n", "A=1\n", 1));
}

#[test]
fn what_only_the_user_can_judge_can_be_shown_in_finder() {
    let text = "true &&\n. ~/.foo/env\n. ~/.foo/env; . ~/.barista/env\n";
    let f = Fx::new();
    let (foo, _, zshrc) = profiled(&f, text);
    let log = f.h("Library/Logs/Foo.log");
    let o = uninstall::run(&f.env, &[plan(&f, &foo)], Mode::Recoverable, false, &ctl());
    let left = &o.residue[0].1.left;
    let of = |what: &str| left.iter().find(|l| l.what == what).unwrap();
    let l = of("~/Library/Logs/Foo.log");
    assert!(l.is_open() && l.path.as_ref() == Some(&log));
    let l = of("Line 2 in ~/.zshrc");
    assert!(l.is_open() && l.path.as_ref() == Some(&zshrc));
    // Another app needs this one, so nobody is asked to look at it.
    let l = of("Line 3 in ~/.zshrc");
    assert!(!l.is_open() && l.path.is_some());
}

#[test]
fn all_leaves_what_only_came_at_the_same_time() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let zebra = f.h("Library/Application Support/Zebra/x");
    let zebra = zebra.parent().unwrap();
    record(
        &f,
        app.clone(),
        fsutil::now(),
        &[(zebra, trace::How::Timing)],
    );
    let mut p = plan(&f, &app);
    p.items.iter_mut().for_each(|i| i.select_with_all(true));
    assert!(find_item(&p, zebra).is_some_and(|i| !i.selected && i.blocked.is_none()));
}

#[test]
fn a_line_goes_from_its_place_when_the_app_before_it_could_not() {
    let f = Fx::new();
    let foo = f.app("Locked/Foo", "com.acme.Foo");
    let bar = f.app("Barista", "com.other.Barista");
    f.h(".foo/env");
    f.h(".barista/env");
    let zshrc = f.file(f.env.h(".zshrc"), ". ~/.foo/env\nA=1\n. ~/.barista/env\n");
    let mut plans = uninstall::plan_many(&f.env, &[foo.clone(), bar], &ctl()).unwrap();
    plans.iter_mut().for_each(select_lines);
    let locked = foo.parent().unwrap();
    fs::set_permissions(locked, fs::Permissions::from_mode(0o555)).unwrap();
    uninstall::run(&f.env, &plans, Mode::Recoverable, false, &ctl());
    fs::set_permissions(locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(foo.exists());
    assert_eq!(fs::read_to_string(&zshrc).unwrap(), ". ~/.foo/env\nA=1\n");
}

#[test]
fn the_result_is_told_before_the_check_and_once() {
    use std::cell::RefCell;
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let data = f.h("Library/Application Support/com.acme.Foo/x");
    let p = plan(&f, &app);
    let seen = RefCell::new(vec![]);
    let told = |r: &ops::Report| {
        seen.borrow_mut()
            .push((r.done, app.exists(), data.exists()))
    };
    let after = uninstall::After {
        told: &told,
        skip: &ctl(),
    };
    let mode = Mode::Recoverable;
    let o = uninstall::run_telling(&f.env, &[p], mode, false, &ctl(), &after);
    assert_eq!(*seen.borrow(), [(o.report.done, false, false)]);
    assert_eq!(o.residue.len(), 1);
}

#[test]
fn a_check_that_was_skipped_says_nothing_and_still_ends_the_record() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let data = f.h("Library/Application Support/Zebra/x");
    let dir = data.parent().unwrap();
    let found = [(dir, trace::How::Observed)];
    record(&f, app.clone(), fsutil::now(), &found);
    assert_eq!(trace::all(&f.env).len(), 1);
    let p = plan(&f, &app);
    let skip = ctl();
    skip.stop();
    let after = uninstall::After {
        told: &|_| {},
        skip: &skip,
    };
    let mode = Mode::Recoverable;
    let o = uninstall::run_telling(&f.env, &[p], mode, false, &ctl(), &after);
    assert!(!app.exists() && o.report.failed.is_empty());
    assert!(o.residue.is_empty() && trace::all(&f.env).is_empty());
}

#[test]
fn a_selection_by_hand_holds_when_the_app_is_looked_at_again() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let cache = f.h("Library/Caches/com.acme.Foo/x");
    let cache = cache.parent().unwrap();
    let data = f.h("Library/Application Support/com.acme.Foo/x");
    let data = data.parent().unwrap();
    let mut plans = vec![plan(&f, &app)];
    let on = |p: &uninstall::Plan, at: &Path| find_item(p, at).is_some_and(|i| i.selected);
    assert!(on(&plans[0], cache) && on(&plans[0], data));
    let mut picks = uninstall::Picks::default();
    picks.change(&mut plans, |p| {
        let i = p[0].items.iter_mut().find(|i| i.path == cache);
        i.unwrap().selected = false;
    });
    let mut again = vec![plan(&f, &app)];
    picks.apply(&mut again);
    assert!(!on(&again[0], cache) && on(&again[0], data));
    // Selected by hand once more, but by now it has to stay.
    picks.change(&mut again, |p| {
        let i = p[0].items.iter_mut().find(|i| i.path == cache);
        i.unwrap().selected = true;
    });
    let mut last = vec![plan(&f, &app)];
    let i = last[0].items.iter_mut().find(|i| i.path == cache).unwrap();
    (i.selected, i.blocked) = (false, Some("another app uses it".into()));
    picks.apply(&mut last);
    assert!(!on(&last[0], cache));
}

#[test]
fn results_of_a_check_hold_until_the_app_changes() {
    use crate::updates::{Candidate, Source, Update, renewed};
    let f = Fx::new();
    let of = |name: &str, version: &str| {
        let path = f.app(name, &format!("com.acme.{name}"));
        let mut app = identity::app_at(&path).unwrap();
        app.version = version.into();
        Candidate {
            app,
            build: version.into(),
            record: None,
            source: Source::Unknown("no source".into()),
        }
    };
    let found = |c: &Candidate, newer: Option<&str>| Update {
        app: c.app.clone(),
        source: c.source.clone(),
        newer: newer.map(Into::into),
        error: None,
        page: None,
    };
    let old = [
        of("Same", "1"),
        of("New", "1"),
        of("Other", "1"),
        of("Gone", "1"),
    ];
    let all = old.iter().map(|c| found(c, Some("2"))).collect();
    let now = [
        of("Same", "1"),
        of("New", "2"),
        of("Other", "3"),
        of("Added", "1"),
    ];
    let r = renewed(all, &old, &now);
    let r: Vec<_> = (r.iter())
        .map(|u| (&*u.app.name, &*u.app.version, u.newer.as_deref()))
        .collect();
    assert_eq!(r, [("Same", "1", Some("2")), ("New", "2", None)]);
}
