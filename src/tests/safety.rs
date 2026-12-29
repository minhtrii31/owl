use super::*;
use crate::tests::fx::Fx;
use std::os::unix::fs::symlink;

const ALL: [Scope; 5] = [
    Scope::Clean,
    Scope::Uninstall,
    Scope::Purge,
    Scope::Manual,
    Scope::Trash,
];

fn refused(f: &Fx, p: &Path) {
    let g = Guard::new(&f.env);
    for s in ALL {
        assert!(g.check(p, s).is_err(), "{s:?} allowed {}", p.display());
    }
}

#[test]
fn every_protected_tree_is_refused() {
    let f = Fx::new();
    for t in PROTECTED_TREES {
        let inside = f.h(&format!("{t}/x/file"));
        refused(&f, &inside);
        refused(&f, &f.env.h(t));
        refused(&f, inside.parent().unwrap());
    }
    for d in PROTECTED_DOTFILES
        .iter()
        .filter(|d| !PROTECTED_TREES.contains(d))
    {
        if !f.env.h(d).exists() {
            f.h(d);
        }
        refused(&f, &f.env.h(d));
    }
}

#[test]
fn case_does_not_dodge_a_rule() {
    let f = Fx::new();
    f.h(".ssh/id_ed25519");
    f.h("Library/Keychains/login.keychain-db");
    for p in [
        ".SSH/id_ed25519",
        ".Ssh",
        "library/KEYCHAINS",
        "LIBRARY/Keychains/login.keychain-db",
    ] {
        refused(&f, &f.env.h(p));
    }
}

#[test]
fn system_and_other_users_are_refused() {
    let f = Fx::new();
    for p in [
        "System/Library/x",
        "bin/ls",
        "sbin/x",
        "usr/bin/x",
        "usr/lib/x",
        "usr/libexec/x",
        "private/etc/hosts",
        "private/var/db/x",
        "Library/Apple/x/y",
        "Users/other/Documents/x",
        "Users/other/Library/Caches/com.foo.bar/x",
        "Library/LaunchDaemons/com.apple.x.plist",
        "Library/Caches/com.apple.x/y",
        "Library/Extensions/com.apple.x",
        "private/var/folders/zz",
        "Library/Keychains/System.keychain",
        "opt/homebrew/Library/Homebrew/x",
        "Library/Application Support/com.apple.TCC/TCC.db",
    ] {
        refused(&f, &f.s(p));
    }
    for d in [
        "",
        "Applications",
        "Library",
        "Library/Application Support",
        "Library/LaunchDaemons",
        "Library/Caches",
        "Library/Preferences",
        "Users",
        "Users/other",
        "Users/Shared",
        "usr/local",
        "usr/local/bin",
        "private",
        "private/etc",
        "Applications/Utilities",
    ] {
        let _ = fs::create_dir_all(f.env.s(d));
        refused(&f, &f.env.s(d));
    }
    refused(&f, &f.env.home);
    refused(&f, &f.env.h("Library"));
    refused(&f, Path::new("/"));
    refused(&f, Path::new("/usr/bin/true"));
    refused(&f, Path::new("/etc/hosts"));
}

#[test]
fn shared_places_are_never_taken_whole() {
    let f = Fx::new();
    for p in places::HOME {
        let _ = fs::create_dir_all(f.env.h(p.dir));
        refused(&f, &f.env.h(p.dir));
    }
    for p in places::SYSTEM {
        let _ = fs::create_dir_all(f.env.s(p.dir));
        refused(&f, &f.env.s(p.dir));
    }
}

#[test]
fn precious_things_stay_wherever_they_are() {
    let f = Fx::new();
    for p in [
        "code/app/.git/HEAD",
        "Pictures/Photos Library.photoslibrary/x",
        "Music/Music/Media.musiclibrary/x",
        "Downloads/vault.kdbx",
        "Desktop/x.keychain-db",
        "Library/Application Support/1Password/data",
        "Library/Application Support/Bitwarden/data.json",
        "Library/Containers/com.agilebits.onepassword7/Data/x",
        "Library/Group Containers/2BUA8C4S2C.com.1password/x",
        "Library/Application Support/KeePassXC/x",
        ".1password/x",
    ] {
        refused(&f, &f.h(p));
    }
    refused(&f, &f.env.h("Library/Application Support/1Password"));
}

#[test]
fn cloud_folders_stay() {
    let f = Fx::new();
    for p in [
        "Dropbox/x/y",
        "Dropbox (Work)/a/b",
        "OneDrive - Company/a/b",
        "Google Drive/a/b",
        "Library/CloudStorage/GoogleDrive-a/b/c",
        "Library/Mobile Documents/com~apple~CloudDocs/a",
    ] {
        refused(&f, &f.h(p));
    }
    // Desktop & Documents in iCloud
    let g = Guard::new(&f.env);
    let docs_file = f.h("Documents/Foo/x");
    let desk_file = f.h("Desktop/Bar/x");
    let finder_plist = f.env.h("Library/Preferences/com.apple.finder.plist");
    assert!(g.check(&docs_file, Scope::Manual).is_ok());
    assert!(g.check(&desk_file, Scope::Manual).is_ok());
    fs::create_dir_all(
        f.env
            .h("Library/Mobile Documents/com~apple~CloudDocs/Documents"),
    )
    .unwrap();
    fs::create_dir_all(
        f.env
            .h("Library/Mobile Documents/com~apple~CloudDocs/Desktop"),
    )
    .unwrap();

    // Unreadable/missing Finder preference keeps protecting both folders.
    assert!(g.check(&docs_file, Scope::Manual).is_err());
    assert!(g.check(&desk_file, Scope::Manual).is_err());

    // Corrupt Finder preference still protects both folders.
    fs::create_dir_all(finder_plist.parent().unwrap()).unwrap();
    fs::write(&finder_plist, b"not a plist").unwrap();
    assert!(g.check(&docs_file, Scope::Manual).is_err());
    assert!(g.check(&desk_file, Scope::Manual).is_err());

    // Explicitly enabled (bool true and integer 1) protects both folders.
    let mut dict = plist::Dictionary::new();
    dict.insert("FXICloudDriveDesktop".into(), plist::Value::Boolean(true));
    dict.insert(
        "FXICloudDriveDocuments".into(),
        plist::Value::Integer(1.into()),
    );
    plist::Value::Dictionary(dict)
        .to_file_binary(&finder_plist)
        .unwrap();
    assert!(g.check(&desk_file, Scope::Manual).is_err());
    assert!(g.check(&docs_file, Scope::Manual).is_err());

    // Explicitly disabled (bool false for Desktop, integer 0 for Documents) allows removal.
    let mut dict = plist::Dictionary::new();
    dict.insert("FXICloudDriveDesktop".into(), plist::Value::Boolean(false));
    dict.insert(
        "FXICloudDriveDocuments".into(),
        plist::Value::Integer(0.into()),
    );
    plist::Value::Dictionary(dict)
        .to_file_binary(&finder_plist)
        .unwrap();
    assert!(g.check(&desk_file, Scope::Manual).is_ok());
    assert!(g.check(&docs_file, Scope::Manual).is_ok());

    // Mixed state: Desktop off, Documents on.
    let mut dict = plist::Dictionary::new();
    dict.insert("FXICloudDriveDesktop".into(), plist::Value::Boolean(false));
    dict.insert("FXICloudDriveDocuments".into(), plist::Value::Boolean(true));
    plist::Value::Dictionary(dict)
        .to_file_binary(&finder_plist)
        .unwrap();
    assert!(g.check(&desk_file, Scope::Manual).is_ok());
    assert!(g.check(&docs_file, Scope::Manual).is_err());

    // Wrong plist type (string "0") is treated as unreadable and stays protected.
    let mut dict = plist::Dictionary::new();
    dict.insert(
        "FXICloudDriveDesktop".into(),
        plist::Value::String("0".into()),
    );
    plist::Value::Dictionary(dict)
        .to_file_binary(&finder_plist)
        .unwrap();
    assert!(g.check(&desk_file, Scope::Manual).is_err());

    // Symlinked Finder preference is ignored and stays protected.
    let target = f.h("fake-finder.plist");
    let mut dict = plist::Dictionary::new();
    dict.insert("FXICloudDriveDesktop".into(), plist::Value::Boolean(false));
    plist::Value::Dictionary(dict)
        .to_file_binary(&target)
        .unwrap();
    fs::remove_file(&finder_plist).unwrap();
    symlink(&target, &finder_plist).unwrap();
    assert!(g.check(&desk_file, Scope::Manual).is_err());

    // Unexpected owner on the user's Finder plist is ignored when expected_uid is enforced.
    assert_eq!(
        read_plist_bool(&target, "FXICloudDriveDesktop", Some(f.env.uid)),
        Ok(Some(false))
    );
    assert_eq!(
        read_plist_bool(
            &target,
            "FXICloudDriveDesktop",
            Some(f.env.uid.wrapping_add(1))
        ),
        Err(())
    );

    // Enabled setting protects even if the CloudDocs folder itself is absent.
    fs::remove_dir_all(
        f.env
            .h("Library/Mobile Documents/com~apple~CloudDocs/Desktop"),
    )
    .unwrap();
    fs::remove_file(&finder_plist).unwrap();
    let mut dict = plist::Dictionary::new();
    dict.insert("FXICloudDriveDesktop".into(), plist::Value::Boolean(true));
    plist::Value::Dictionary(dict)
        .to_file_binary(&finder_plist)
        .unwrap();
    assert!(g.check(&desk_file, Scope::Manual).is_err());
}

#[test]
fn links_and_strange_paths_are_refused() {
    let f = Fx::new();
    let g = Guard::new(&f.env);
    f.h("Library/Keychains/k");
    fs::create_dir_all(f.env.h("Library/Caches")).unwrap();
    symlink(f.env.h("Library/Keychains"), f.env.h("Library/Caches/evil")).unwrap();
    assert!(
        g.check(&f.env.h("Library/Caches/evil/k"), Scope::Clean)
            .is_err()
    );
    // The link itself may go; only the link is removed.
    assert!(
        g.check(&f.env.h("Library/Caches/evil"), Scope::Clean)
            .is_ok()
    );
    f.h("Library/Caches/a/b");
    for p in [
        "Library/Caches/../Keychains/k",
        "Library/Caches/./a",
        "Library/Caches//a",
        "Library/Caches/a/",
        "Library/Caches/a\n",
        "Library/Caches/missing",
    ] {
        assert!(
            g.check(
                &PathBuf::from(format!("{}/{p}", f.env.home.display())),
                Scope::Clean
            )
            .is_err(),
            "{p}"
        );
    }
    assert!(
        g.check(Path::new("Library/Caches/a"), Scope::Clean)
            .is_err()
    );
}

#[test]
fn scopes_allow_what_they_are_for() {
    let f = Fx::new();
    let g = Guard::new(&f.env);
    let yes = |p: PathBuf, s: Scope| assert_eq!(g.check(&p, s), Ok(()), "{} {s:?}", p.display());
    yes(f.h("Library/Caches/com.foo.bar"), Scope::Clean);
    yes(f.h("Library/Logs/Foo/x.log"), Scope::Clean);
    yes(
        f.h("Library/Application Support/Foo/Code Cache/x")
            .parent()
            .unwrap()
            .into(),
        Scope::Clean,
    );
    yes(
        f.h(".npm/_cacache/x").parent().unwrap().into(),
        Scope::Clean,
    );
    yes(
        f.s("private/var/folders/zz/owlsandbox/C/com.apple.iconservices"),
        Scope::Clean,
    );
    yes(
        f.h("Library/Application Support/Foo/x")
            .parent()
            .unwrap()
            .into(),
        Scope::Uninstall,
    );
    yes(
        f.h("Library/Preferences/com.foo.bar.plist"),
        Scope::Uninstall,
    );
    yes(
        f.h("Library/Containers/com.foo.bar/x")
            .parent()
            .unwrap()
            .into(),
        Scope::Uninstall,
    );
    yes(f.app("Foo", "com.foo.bar"), Scope::Uninstall);
    yes(
        f.s("Library/LaunchDaemons/com.foo.bar.plist"),
        Scope::Uninstall,
    );
    yes(
        f.s("Library/PrivilegedHelperTools/com.foo.bar"),
        Scope::Uninstall,
    );
    yes(
        f.h("Library/Spotlight/Foo.mdimporter/x")
            .parent()
            .unwrap()
            .into(),
        Scope::Uninstall,
    );
    yes(
        f.h("Library/Preferences/ByHost/com.foo.bar.12345678-1234-1234-1234-123456789ABC.plist"),
        Scope::Uninstall,
    );
    yes(
        f.s("private/var/db/receipts/com.foo.bar.plist"),
        Scope::Uninstall,
    );
    yes(
        f.h("code/app/node_modules/x").parent().unwrap().into(),
        Scope::Purge,
    );
    yes(f.h("Movies/big.mov"), Scope::Manual);
    yes(f.h(".Trash/x"), Scope::Trash);
    // Data that holds more than a cache is not cleaned.
    for p in [
        "Library/Application Support/Foo/IndexedDB/x",
        "Library/Application Support/Foo/Local Storage/x",
        "Documents/x",
        ".cargo/bin/x",
    ] {
        assert!(g.check(&f.h(p), Scope::Clean).is_err(), "{p}");
        assert!(
            g.check(f.env.h(p).parent().unwrap(), Scope::Clean).is_err(),
            "{p}"
        );
    }
    assert!(g.check(&f.h("Movies/other.mov"), Scope::Trash).is_err());
    assert!(
        g.check(
            &f.s("private/var/folders/zz/owlsandbox/C/com.apple.other"),
            Scope::Clean
        )
        .is_err()
    );
}

#[test]
fn exclusions_and_owl_itself_stay() {
    let mut f = Fx::new();
    let p = f.h("Library/Caches/com.foo.bar/x");
    assert!(Guard::new(&f.env).check(&p, Scope::Clean).is_ok());
    f.env.exclusions = Arc::new(vec![f.env.h("Library/Caches/com.foo.bar")]);
    refused(&f, &p);
    refused(&f, p.parent().unwrap());
    // Nor a folder that contains an excluded one.
    f.env.exclusions = Arc::new(vec![p.clone()]);
    refused(&f, p.parent().unwrap());
    refused(&f, &f.file(f.env.data.join("history/1.jsonl"), "x"));
    refused(&f, &f.s("Library/Application Support/Owl Vault/1/0"));
    refused(&f, &f.env.s("Library/Application Support/Owl Vault"));
}

#[test]
fn own_scope_reaches_only_owl() {
    let f = Fx::new();
    let g = Guard::own(&f.env);
    let ours = f.h("Library/Preferences/local.owl.app.plist");
    assert!(g.check(&ours, Scope::Own).is_ok());
    assert!(Guard::new(&f.env).check(&ours, Scope::Own).is_err());
    for p in [
        "Library/Preferences/com.foo.bar.plist",
        "Documents/x",
        "Library/Caches/x",
    ] {
        assert!(g.check(&f.h(p), Scope::Own).is_err(), "{p}");
    }
}

#[test]
fn exclusion_inside_unreadable_folder_does_not_block_unrelated_paths() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fx::new();
    let secret_dir = f.env.h("Library/Safari/Private");
    let excluded = f.h("Library/Safari/Private/Bookmarks.plist");
    let unrelated = f.h("Library/Caches/com.acme.Foo/cache.bin");
    fs::set_permissions(&secret_dir, fs::Permissions::from_mode(0o0)).unwrap();
    assert!(!crate::fdops::exclusion_matches(&unrelated, &excluded));
    assert!(crate::fdops::exclusion_matches(&excluded, &excluded));
    assert!(crate::fdops::exclusion_matches(
        &f.env.h("Library/Safari/Private"),
        &excluded
    ));
    fs::set_permissions(&secret_dir, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn apple_and_its_removable_apps() {
    for n in [
        "com.apple.finder",
        "group.com.apple.notes",
        "com.apple.Safari.plist",
        "systemgroup.com.apple.x",
        "TeamID.com.apple.x",
    ] {
        assert!(is_apple(n), "{n}");
    }
    for n in [
        "com.apple.dt.Xcode",
        "com.apple.dt.Xcode.plist",
        "com.google.Chrome",
        "com.applegate.x",
        "net.apple-fans.x",
    ] {
        assert!(!is_apple(n), "{n}");
    }
}

/// Exercise both the preview gate and the recheck at execution time on an actual tree.
fn remove_in_test(env: &Env, path: &Path, scope: Scope) {
    let mut i = crate::item::Item::new(path.into(), "Test", "chosen for testing", scope);
    let ctl = crate::fsutil::Ctl::default();
    crate::item::measure(env, std::slice::from_mut(&mut i), &ctl);
    i.selected = true;
    crate::ops::remove_items(
        env,
        "Test",
        "disk",
        &[i],
        crate::journal::Mode::Recoverable,
        &ctl,
    );
}

#[test]
fn moved_home_and_other_homes_stay() {
    for project in [false, true] {
        let mut f = Fx::new();
        f.env.home = f.env.s("Volumes/External/People/Me");
        if !project {
            f.env.data = f.env.h("Library/Application Support/Owl");
            f.env.own.push(f.env.data.clone());
        }
        let mine = f.h(".ssh/id_ed25519");
        let peer = f.s("Volumes/External/People/Other/.ssh/id_ed25519");
        let other = f.s("Volumes/Work/Users/Someone/Projects/target/only-copy");
        let backup = f.s("Volumes/Backups/2025-01-01.backup/Data/Users/Someone/notes");
        let ordinary = f.h("Downloads/old");
        remove_in_test(&f.env, &ordinary, Scope::Manual);
        assert!(!ordinary.exists());
        let parent = f.env.home.parent().unwrap();
        for p in [parent, &peer, &other, &backup] {
            remove_in_test(&f.env, p, Scope::Manual);
            assert!(p.exists(), "moved {}", p.display());
            refused(&f, p);
        }
        for p in [&mine, &peer, &other, &backup] {
            assert_eq!(fs::read(p).unwrap(), b"data");
        }
    }
}

#[test]
fn only_current_users_var_folders_are_eligible() {
    let f = Fx::new();
    for n in [
        "C/cache",
        "T/session",
        "X/temporary",
        "0/local",
        "C/com.apple.iconservices",
    ] {
        let mine = f.s(&format!("private/var/folders/zz/owlsandbox/{n}"));
        let theirs = f.s(&format!("private/var/folders/zz/someone-else/{n}"));
        remove_in_test(&f.env, &mine, Scope::Clean);
        assert!(!mine.exists(), "kept {}", mine.display());
        remove_in_test(&f.env, &theirs, Scope::Clean);
        assert_eq!(fs::read(&theirs).as_deref().ok(), Some(b"data".as_slice()));
        refused(&f, &theirs);
    }
}

fn finder_sync(f: &Fx, on: bool) {
    let mut finder = plist::Dictionary::new();
    for k in ["FXICloudDriveDesktop", "FXICloudDriveDocuments"] {
        finder.insert(k.into(), plist::Value::Boolean(on));
    }
    let path = f.env.h("Library/Preferences/com.apple.finder.plist");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    plist::Value::Dictionary(finder)
        .to_file_binary(path)
        .unwrap();
}

#[test]
fn projects_recheck_icloud_after_scan() {
    let f = Fx::new();
    for dir in ["Desktop", "Documents"] {
        f.h(&format!("{dir}/code/Cargo.toml"));
        f.file(
            f.env.h(format!("{dir}/code/target/CACHEDIR.TAG")),
            &"x".repeat(1_100_000),
        );
        fs::create_dir_all(f.env.h(format!(
            "Library/Mobile Documents/com~apple~CloudDocs/{dir}"
        )))
        .unwrap();
    }
    let ctl = crate::fsutil::Ctl::default();
    finder_sync(&f, false);
    let mut scanned = crate::purge::scan(&f.env, None, &ctl);
    assert_eq!(scanned.len(), 2);
    for i in &mut scanned {
        assert!(i.blocked.is_none());
        i.selected = true;
    }
    finder_sync(&f, true);
    crate::ops::remove_items(
        &f.env,
        "Projects",
        "projects",
        &scanned,
        crate::journal::Mode::Recoverable,
        &ctl,
    );
    for i in &scanned {
        assert!(i.path.join("CACHEDIR.TAG").is_file());
        refused(&f, &i.path);
    }
    let fresh = crate::purge::scan(&f.env, None, &ctl);
    assert_eq!(fresh.len(), 2);
    assert!(fresh.iter().all(|i| !i.active() && i.blocked.is_some()));
    finder_sync(&f, false);
    for i in scanned {
        remove_in_test(&f.env, &i.path, Scope::Purge);
        assert!(!i.path.exists());
    }
}

#[test]
fn icloud_missing_is_different_from_unknown() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fx::new();
    let doc = f.h("Documents/notes");
    let desk = f.h("Desktop/notes");
    let mobile = f.env.h("Library/Mobile Documents");
    fs::create_dir_all(mobile.join("com~apple~CloudDocs/Documents")).unwrap();
    fs::set_permissions(&mobile, fs::Permissions::from_mode(0o000)).unwrap();
    remove_in_test(&f.env, &doc, Scope::Manual);
    remove_in_test(&f.env, &desk, Scope::Manual);
    fs::set_permissions(&mobile, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(doc.is_file() && desk.is_file());
    fs::rename(&mobile, f.env.h("Library/old")).unwrap();
    symlink(f.env.h("Library/no-cloud"), &mobile).unwrap();
    refused(&f, &desk);
    fs::remove_file(&mobile).unwrap();
    f.file(
        f.env.h("Library/Preferences/com.apple.finder.plist"),
        "broken",
    );
    refused(&f, &desk);
    finder_sync(&f, false);
    remove_in_test(&f.env, &desk, Scope::Manual);
    assert!(!desk.exists());
    assert_eq!(fs::read(doc).unwrap(), b"data");
}

#[test]
fn projects_do_not_follow_selected_aliases() {
    let f = Fx::new();
    let ctl = crate::fsutil::Ctl::default();
    let code = f.env.h("code");
    f.h("code/package.json");
    let data = f.file(code.join("node_modules/data"), &"x".repeat(1_100_000));
    let link = f.env.h("alias");
    symlink(&code, &link).unwrap();
    assert!(crate::purge::scan(&f.env, Some(link), &ctl).is_empty());
    assert_eq!(crate::purge::scan(&f.env, Some(code), &ctl).len(), 1);
    assert!(data.is_file());
}

#[test]
fn parts_of_a_hidden_folder_may_go_only_where_the_whole_may() {
    let f = Fx::new();
    let g = Guard::new(&f.env);
    let ok = |p: &str| {
        let p = f.h(p);
        g.check(&p, Scope::Uninstall).is_ok()
    };
    assert!(ok(".suite/foo"));
    for p in [
        ".suite/deep/foo",
        ".suite/1password",
        ".ssh/foo",
        ".gnupg/foo",
        ".docker/foo",
        ".aws/foo",
        ".vim/foo",
        ".git/foo",
        ".zsh_sessions/foo",
        "Suite/foo",
    ] {
        assert!(!ok(p), "{p}");
    }
    assert!(g.check(&f.env.h(".suite/foo"), Scope::Clean).is_err());
}
