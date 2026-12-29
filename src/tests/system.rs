//! Shell profiles, default apps, the keychain, running programs, and Owl's own files.
use super::fx::Fx;
use crate::fsutil::Ctl;
use crate::identity::Identity;
use crate::journal::{self, Mode, Step};
use crate::sys::keychain;
use crate::{ops, regs, running, selfremove, uninstall};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::time::Duration;

fn ctl() -> Ctl {
    Ctl::default()
}

#[test]
fn shell_profile_boundary_links_and_versioned_undo() {
    let f = Fx::new();
    let app = f.app("Foo", "com.acme.Foo");
    let zshrc = f.h(".zshrc");
    let initial = format!(
        "alias foo='{}/Contents/MacOS/Foo'\nalias other='{}2/bin/other'\nexport KEEP=1\n",
        app.display(),
        app.display()
    );
    fs::write(&zshrc, &initial).unwrap();
    fs::set_permissions(&zshrc, fs::Permissions::from_mode(0o640)).unwrap();

    let id = Identity::of(&f.env, &app).unwrap();
    let found = regs::find(&f.env, &id, &[], &[]);
    let line_reg = found
        .iter()
        .find(|r| matches!(r.step, Step::Lines { .. }))
        .expect("shell profile entry found");
    let Step::Lines { lines, .. } = &line_reg.step else {
        unreachable!();
    };
    assert_eq!(lines.len(), 1, "must not match Foo.app2: {lines:?}");

    let meta = regs::apply_ctx(&f.env, &line_reg.step, Some(id.main_id()), None)
        .unwrap()
        .expect("profile edit returns version metadata");
    let after = fs::read_to_string(&zshrc).unwrap();
    assert!(!after.contains("alias foo="));
    assert!(after.contains("Foo.app2/bin/other"));
    assert!(after.contains("export KEEP=1"));
    assert_eq!(fs::metadata(&zshrc).unwrap().mode() & 0o777, 0o640);

    // Replacing the profile must make undo refuse instead of editing the new file.
    let replacement = "export BRAND_NEW=1\n";
    let tmp = f.env.h(".zshrc.new");
    fs::write(&tmp, replacement).unwrap();
    fs::rename(&tmp, &zshrc).unwrap();
    assert!(regs::undo_ctx(&f.env, &line_reg.step, Some(id.main_id()), Some(&meta)).is_err());
    assert_eq!(fs::read_to_string(&zshrc).unwrap(), replacement);

    // Hard link and linked parent (.config/fish) must be refused.
    let fish_real = f.h("dotfiles/config.fish");
    fs::write(&fish_real, format!("alias foo='{}'\n", app.display())).unwrap();
    let fish_dir = f.env.h(".config/fish");
    fs::create_dir_all(fish_dir.parent().unwrap()).unwrap();
    symlink(fish_real.parent().unwrap(), &fish_dir).unwrap();
    let fish_step = Step::Lines {
        file: fish_dir.join("config.fish"),
        lines: vec![(0, format!("alias foo='{}'", app.display()))],
    };
    assert!(regs::apply_ctx(&f.env, &fish_step, Some(id.main_id()), None).is_err());
    assert!(
        fs::read_to_string(&fish_real)
            .unwrap()
            .contains("alias foo=")
    );

    let hard_copy = f.env.h("Documents/linked-zshrc");
    fs::create_dir_all(hard_copy.parent().unwrap()).unwrap();
    fs::hard_link(&zshrc, &hard_copy).unwrap();
    assert!(regs::apply_ctx(&f.env, &line_reg.step, Some(id.main_id()), None).is_err());
}

#[test]
fn lshandlers_keeps_other_app_role_and_does_not_overwrite_on_undo() {
    let f = Fx::new();
    let foo = f.app("Foo", "com.acme.foo");
    let _keep = f.app("Keep", "com.other.keep");
    let prefs = f
        .env
        .h("Library/Preferences/com.apple.LaunchServices/com.apple.launchservices.secure.plist");
    fs::create_dir_all(prefs.parent().unwrap()).unwrap();
    let mut entry = plist::Dictionary::new();
    entry.insert("LSHandlerContentType".into(), "public.plain-text".into());
    entry.insert("LSHandlerRoleEditor".into(), "com.acme.foo".into());
    entry.insert("LSHandlerRoleViewer".into(), "com.other.keep".into());
    let mut root = plist::Dictionary::new();
    root.insert(
        "LSHandlers".into(),
        plist::Value::Array(vec![plist::Value::Dictionary(entry)]),
    );
    plist::Value::Dictionary(root)
        .to_file_binary(&prefs)
        .unwrap();

    let id = Identity::of(&f.env, &foo).unwrap();
    let found = regs::find(&f.env, &id, &[], &[]);
    let reg = found
        .iter()
        .find(|r| matches!(&r.step, Step::Pref { key, .. } if key == "LSHandlers"))
        .expect("handler found");
    let note = regs::apply_ctx(&f.env, &reg.step, Some("com.acme.foo"), None)
        .unwrap()
        .expect("role metadata returned");

    let cur = plist::Value::from_file(&prefs).unwrap();
    let arr = cur.as_dictionary().unwrap()["LSHandlers"]
        .as_array()
        .unwrap();
    assert_eq!(arr.len(), 1);
    let d = arr[0].as_dictionary().unwrap();
    assert!(!d.contains_key("LSHandlerRoleEditor"));
    assert_eq!(
        d.get("LSHandlerRoleViewer").and_then(|v| v.as_string()),
        Some("com.other.keep")
    );
    assert!(!regs::present_for(
        &f.env,
        &reg.step,
        Some("com.acme.foo"),
        &regs::Bundles::default()
    ));

    // Restoring when the slot is free brings back only Foo's role.
    regs::undo_ctx(&f.env, &reg.step, Some("com.acme.foo"), Some(&note)).unwrap();
    let restored = plist::Value::from_file(&prefs).unwrap();
    let d2 = restored.as_dictionary().unwrap()["LSHandlers"]
        .as_array()
        .unwrap()[0]
        .as_dictionary()
        .unwrap();
    assert_eq!(
        d2.get("LSHandlerRoleEditor").and_then(|v| v.as_string()),
        Some("com.acme.foo")
    );
    assert_eq!(
        d2.get("LSHandlerRoleViewer").and_then(|v| v.as_string()),
        Some("com.other.keep")
    );

    // If a new editor was chosen after removal, undo must not overwrite it.
    let note2 = regs::apply_ctx(&f.env, &reg.step, Some("com.acme.foo"), None)
        .unwrap()
        .unwrap();
    let mut modified = plist::Value::from_file(&prefs).unwrap();
    modified
        .as_dictionary_mut()
        .unwrap()
        .get_mut("LSHandlers")
        .unwrap()
        .as_array_mut()
        .unwrap()[0]
        .as_dictionary_mut()
        .unwrap()
        .insert("LSHandlerRoleEditor".into(), "com.new.editor".into());
    modified.to_file_binary(&prefs).unwrap();
    regs::undo_ctx(&f.env, &reg.step, Some("com.acme.foo"), Some(&note2)).unwrap();
    let after = plist::Value::from_file(&prefs).unwrap();
    assert_eq!(
        after.as_dictionary().unwrap()["LSHandlers"]
            .as_array()
            .unwrap()[0]
            .as_dictionary()
            .unwrap()
            .get("LSHandlerRoleEditor")
            .and_then(|v| v.as_string()),
        Some("com.new.editor")
    );
    let _ = uninstall::plan(&f.env, &foo, &ctl()).unwrap();
}

#[test]
fn keychain_requires_unique_persistent_reference_and_full_identity() {
    let base = keychain::KeyItem {
        service: "example.com".into(),
        account: "alice".into(),
        label: "Example".into(),
        internet: true,
        port: Some(443),
        protocol: "htps".into(),
        path: "/a".into(),
        persistent_ref: None,
    };
    let other_port = keychain::KeyItem {
        port: Some(8443),
        ..base.clone()
    };
    let other_path = keychain::KeyItem {
        path: "/b".into(),
        ..base.clone()
    };
    assert!(keychain::matches_identity(&base, &base));
    assert!(!keychain::matches_identity(&base, &other_port));
    assert!(!keychain::matches_identity(&base, &other_path));
    assert!(keychain::delete(&base).is_err());

    let step = Step::Keychain {
        service: "example.com".into(),
        account: "alice".into(),
        internet: true,
    };
    let f = Fx::new();
    let mut env = f.env.clone();
    env.live = true;
    // Never calls Security.framework because missing persistent_ref is rejected before FFI.
    assert!(regs::apply_ctx(&env, &step, None, None).is_err());
}

#[test]
fn self_remove_matches_exact_byhost_and_respects_lock_and_exclusions() {
    let f = Fx::new();
    let ours = f.h(&format!(
        "Library/Preferences/ByHost/{}.26C61769-88B2-5465-AD2A-38C2F7F12533.plist",
        selfremove::BUNDLE_ID
    ));
    let prefix_other = f.h(&format!(
        "Library/Preferences/ByHost/{}.Other.1234.plist",
        selfremove::BUNDLE_ID
    ));
    let kept_cache = f.h(&format!("Library/Caches/{}/keep", selfremove::BUNDLE_ID));
    let found = selfremove::traces(&f.env);
    assert!(found.contains(&ours));
    assert!(!found.contains(&prefix_other));

    crate::settings::Settings::update(&f.env, |s| s.exclusions.push(kept_cache.clone())).unwrap();
    let lock = journal::Lock::take(&f.env).unwrap();
    assert!(selfremove::run(&f.env).is_err());
    drop(lock);
    let _ = selfremove::run(&f.env).unwrap();
    assert!(prefix_other.exists());
    assert!(kept_cache.exists());
    assert!(!ours.exists());
}

#[test]
fn quit_checks_start_time_and_does_not_signal_reused_pid() {
    let f = Fx::new();
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("5")
        .spawn()
        .unwrap();
    let pid = child.id() as i32;
    let path = crate::sys::proc::path(pid);
    let mut env = f.env.clone();
    env.live = true;
    // Mismatched start time must prevent signaling the process.
    let left = running::quit_these_checked(
        &env,
        &[(pid, path, u64::MAX)],
        true,
        Duration::from_millis(200),
    );
    assert!(left.is_empty());
    assert!(
        child.try_wait().unwrap().is_none(),
        "process with mismatched start time must stay alive"
    );
    child.kill().unwrap();
    child.wait().unwrap();
    let _ = (Mode::Recoverable, ops::Report::default());
}

#[test]
fn keychain_accounts_are_matched_by_the_whole_name_of_one_app() {
    let f = Fx::new();
    let foo = f.app("Foobar", "com.acme.Foobar");
    let id = Identity::of(&f.env, &foo).unwrap();
    let own = |a: &str| {
        regs::account_of(
            a,
            &id,
            &crate::identity::others(&f.env, std::slice::from_ref(&foo)),
        )
    };
    assert!(own("foobar-unified") && own("Foobar_login"));
    assert!(!own("foobars-login") && !own("someone") && !own("foobar"));
    f.app("Foobar-Pro", "com.other.pro");
    assert!(own("foobar-unified") && !own("foobar-pro-login"));
}

#[test]
fn a_keychain_item_known_by_its_account_is_only_shown() {
    use crate::item::Certainty;
    let f = Fx::new();
    let foo = f.app("Foobar", "com.acme.Foobar");
    let id = Identity::of(&f.env, &foo).unwrap();
    let entry = |service: &str, account: &str| {
        let k = keychain::KeyItem {
            service: service.into(),
            account: account.into(),
            ..Default::default()
        };
        regs::keychain_item(k, &id, &[]).map(|r| (r.certainty, r.selected))
    };
    assert_eq!(
        entry("shared", "foobar-login"),
        Some((Certainty::Possible, false))
    );
    assert_eq!(
        entry("com.acme.Foobar", "me"),
        Some((Certainty::Certain, false))
    );
    assert_eq!(
        entry("Foobar Safe Storage", "Foobar"),
        Some((Certainty::Likely, false))
    );
    assert_eq!(entry("shared", "me"), None);
    assert_eq!(entry("com.apple.account", "foobar-login"), None);
    f.app("Helper", "com.acme.Foobar.helper");
    let others = crate::identity::others(&f.env, std::slice::from_ref(&foo));
    let theirs = keychain::KeyItem {
        service: "com.acme.Foobar.helper".into(),
        ..Default::default()
    };
    assert!(regs::keychain_item(theirs.clone(), &id, &[]).is_some());
    assert!(regs::keychain_item(theirs, &id, &others).is_none());
}
