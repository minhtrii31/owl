//! End-to-end CLI checks against an exclusively created synthetic Mac.
use owl::env::Env;
use owl::fdops;
use owl::fsutil::FileId;
use owl::journal::{Head, Log, Mode, Step};
use std::fs;
use std::os::fd::OwnedFd;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Mac {
    env: Env,
    dir: OwnedFd,
}
impl Mac {
    fn new() -> Self {
        let tmp = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp");
        let fd = fdops::open_dir(&tmp).unwrap();
        // SAFETY: arc4random takes no arguments and returns a random integer.
        let name = format!("cli-{:08x}", unsafe { libc::arc4random() });
        let dir = fdops::new_dir(&fd, &name, 0o700).unwrap();
        let env = Env::sandbox(&fdops::path_of(&dir).unwrap());
        fs::create_dir_all(env.h("Downloads/work")).unwrap();
        fs::create_dir_all(env.h("Library")).unwrap();
        Self { env, dir }
    }
    fn file(&self, p: PathBuf) -> PathBuf {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, "original").unwrap();
        p
    }
    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_owl"));
        cmd.env("OWL_SANDBOX", &self.env.root)
            .current_dir(self.env.h("Downloads/work"));
        cmd
    }
}
impl Drop for Mac {
    fn drop(&mut self) {
        assert_eq!(fdops::path_of(&self.dir).as_ref(), Some(&self.env.root));
        fs::remove_dir_all(&self.env.root).unwrap();
    }
}

#[test]
fn clean_preview_preserves_language_temps_and_link_targets() {
    let m = Mac::new();
    let env = &m.env;
    let old = m.file(env.data.join("tmp/lang-20123456-temp/personal"));
    let original = m.file(env.h("Downloads/work/Resources/de.lproj/strings"));
    fs::write(&original, vec![5u8; 1_500_000]).unwrap();
    let app = env.s("Applications/Test.app");
    fs::create_dir_all(&app).unwrap();
    symlink(env.h("Downloads/work"), app.join("Contents")).unwrap();
    for args in [vec!["clean", "--json"], vec!["clean", "caches", "--json"]] {
        let r = m.command().args(args).output().unwrap();
        assert!(r.status.success(), "{:?}", r);
        assert_eq!(fs::read(&original).unwrap(), vec![5u8; 1_500_000]);
        assert_eq!(fs::read(&old).unwrap(), b"original");
        assert!(!String::from_utf8_lossy(&r.stdout).contains("languages"));
    }
}

#[test]
fn viewing_does_not_recover_or_create_locks() {
    let m = Mac::new();
    let env = &m.env;
    let a = m.file(env.h("Library/Caches/.owl-erase-1-2-3"));
    let path = env.h("Library/Caches/wanted");
    let h = Head {
        id: 9,
        title: "interrupted".into(),
        kind: "clean".into(),
        mode: Mode::Erase,
        app: None,
    };
    drop(
        Log::begin(
            env,
            &h,
            &[Step::Erase {
                path: path.clone(),
                id: FileId::of(&a).unwrap(),
                size: 8,
                root: false,
            }],
        )
        .unwrap(),
    );
    let history = env.data.join("history/9.jsonl");
    let before = fs::read(&history).unwrap();
    for cmd in ["history", "apps", "clean", "settings"] {
        let r = m.command().args([cmd, "--json"]).output().unwrap();
        assert!(r.status.success());
        assert!(a.exists() && !path.exists() && !env.data.join("lock").exists());
        assert_eq!(fs::read(&history).unwrap(), before);
    }

    let result = m
        .command()
        .args(["history", "recover", "--yes"])
        .output()
        .unwrap();
    assert!(result.status.success());
    assert_eq!(fs::read(path).unwrap(), b"original");
    assert!(!a.exists());
}

#[test]
fn invalid_removal_names_stop_the_whole_request() {
    for args in [
        vec![""],
        vec!["draft", ""],
        vec!["."],
        vec!["./"],
        vec!["..."],
        vec!["./../work/."],
        vec!["draft", "--exclude", ""],
    ] {
        let m = Mac::new();
        let draft = m.file(m.env.h("Downloads/work/draft"));
        let r = m
            .command()
            .args(["disk", "remove", "--yes", "--erase"])
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(r.status.code(), Some(2), "{args:?} {r:?}");
        assert_eq!(fs::read(&draft).unwrap(), b"original");
    }
}

#[test]
fn remove_never_resolves_a_parent_link_and_can_remove_the_link_itself() {
    let m = Mac::new();
    let work = m.env.h("Downloads/work");
    let link = work.join("alias");
    let one = m.file(work.join("real/draft"));
    let two = m.file(work.join("other/draft"));
    for target in [work.join("real"), PathBuf::from("other")] {
        symlink(target, &link).unwrap();
        let r = m
            .command()
            .args(["disk", "remove", "alias/draft", "--erase", "--yes"])
            .output()
            .unwrap();
        assert!(!r.status.success(), "{r:?}");
        assert_eq!(fs::read(&one).unwrap(), b"original");
        assert_eq!(fs::read(&two).unwrap(), b"original");
        assert!(link.is_symlink());
        let r = m
            .command()
            .args(["disk", "remove", "./alias", "--erase", "--yes"])
            .output()
            .unwrap();
        assert!(r.status.success(), "{r:?}");
        assert!(!link.is_symlink());
        assert_eq!(fs::read(&one).unwrap(), b"original");
        assert_eq!(fs::read(&two).unwrap(), b"original");
    }
}

#[test]
fn uninstall_refuses_bundle_links_in_both_planners() {
    use std::os::unix::fs::PermissionsExt;
    let m = Mac::new();
    let app = m.env.s("Applications/Foo.app");
    let bin = m.file(app.join("Contents/MacOS/Foo"));
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(app.join("Contents/Info.plist"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>com.acme.Foo</string><key>CFBundlePackageType</key><string>APPL</string><key>CFBundleExecutable</key><string>Foo</string></dict></plist>"#).unwrap();
    let work = m.env.h("Downloads/work");
    symlink(&app, work.join("Alias.app")).unwrap();
    symlink(app.parent().unwrap(), work.join("alias")).unwrap();
    let ctl = owl::fsutil::Ctl::default();
    assert!(owl::uninstall::plan(&m.env, &app, &ctl).is_ok());
    for key in ["Alias.app", "alias/Foo.app"] {
        let r = m
            .command()
            .args(["uninstall", key, "--yes", "--erase"])
            .output()
            .unwrap();
        assert!(!r.status.success(), "{key} {r:?}");
        assert_eq!(fs::read(&bin).unwrap(), b"original");
        assert!(owl::uninstall::plan(&m.env, &work.join(key), &ctl).is_err());
    }
}

#[test]
fn exclusion_uses_the_on_disk_name_and_protects_each_component() {
    let m = Mac::new();
    let work = m.env.h("Downloads/work");
    for (stored, alias, sub) in [
        ("Keep.txt", "keep.txt", ""),
        ("Ché.txt", "Che\u{301}.txt", ""),
        ("Folder", "folder", "child"),
        ("Nếst/Ché", "nếst/Che\u{301}", "child"),
    ] {
        let actual = work.join(stored);
        let file = m.file(if sub.is_empty() {
            actual.clone()
        } else {
            actual.join(sub)
        });
        let named = work.join(alias);
        let add = |p: &Path| {
            m.command()
                .args(["exclude", "add"])
                .arg(p)
                .output()
                .unwrap()
        };
        let r = add(&named);
        if named.exists() {
            assert!(r.status.success(), "{r:?}");
        } else {
            // On a case-sensitive volume these are different names.
            assert!(!r.status.success());
            let other = m.file(named.clone());
            assert!(add(&named).status.success());
            assert!(add(&actual).status.success());
            assert_eq!(fs::read(other).unwrap(), b"original");
        }
        let stored_names = owl::settings::Settings::load(&m.env).exclusions;
        assert!(
            stored_names.contains(&actual),
            "{actual:?} {stored_names:?}"
        );
        for p in [&file, &actual] {
            let r = m
                .command()
                .args(["disk", "remove", "--yes", "--erase"])
                .arg(p)
                .output()
                .unwrap();
            assert!(!r.status.success(), "{r:?}");
            assert_eq!(fs::read(&file).unwrap(), b"original");
        }
    }
    let ok = m.file(work.join("unrelated"));
    assert!(
        m.command()
            .args(["disk", "remove", "unrelated", "--erase", "--yes"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!ok.exists());
}

#[test]
fn legacy_exclusions_and_linked_parents_cannot_bypass_the_guard() {
    let m = Mac::new();
    let work = m.env.h("Downloads/work");
    let child = m.file(work.join("Keep/draft"));
    symlink("Keep", work.join("alias")).unwrap();
    let r = m
        .command()
        .args(["exclude", "add", "alias/draft"])
        .output()
        .unwrap();
    assert!(!r.status.success(), "{r:?}");
    let alternate = work.join("keep");
    let legacy = if alternate.exists() {
        alternate
    } else {
        work.join("Keep")
    };
    owl::settings::Settings::update(&m.env, |s| s.exclusions = vec![legacy]).unwrap();
    let env = Env::sandbox(&m.env.root);
    assert!(env.excluded(&child));
    let r = m
        .command()
        .args(["disk", "remove", "Keep/draft", "--yes", "--erase"])
        .output()
        .unwrap();
    assert!(!r.status.success(), "{r:?}");
    assert_eq!(fs::read(&child).unwrap(), b"original");
}

#[test]
fn invalid_utf8_arguments_never_alias_or_panic() {
    use std::os::unix::ffi::OsStrExt;
    let m = Mac::new();
    let replacement = m.file(m.env.h("Downloads/work/�"));
    let original = m.file(m.env.h("Downloads/work/original"));
    for arg in [b"\xff", b"\xfe"] {
        let arg = std::ffi::OsStr::from_bytes(arg);
        for args in [
            vec!["--version"],
            vec!["disk", "remove", "--yes", "--erase", "original"],
        ] {
            let r = m.command().args(args).arg(arg).output().unwrap();
            assert_eq!(r.status.code(), Some(2), "{r:?}");
            assert_eq!(fs::read(&replacement).unwrap(), b"original");
            assert_eq!(fs::read(&original).unwrap(), b"original");
        }
    }
}

#[test]
fn exclusions_recheck_identity_at_different_depths() {
    let m = Mac::new();
    let original = m.file(m.env.h("Downloads/work/saved/draft"));
    let alias = m.env.h("Downloads/work/alias");
    fs::hard_link(&original, &alias).unwrap();
    owl::settings::Settings::update(&m.env, |s| s.exclusions.push(original.clone())).unwrap();
    let r = m
        .command()
        .args(["disk", "remove", "alias", "--erase", "--yes"])
        .output()
        .unwrap();
    assert!(!r.status.success(), "{r:?}");
    for p in [original, alias] {
        assert_eq!(fs::read(p).unwrap(), b"original");
    }
}

#[test]
fn clean_orphans_and_mail_do_not_auto_remove_unverified_items() {
    let m = Mac::new();
    let draft = m.file(
        m.env
            .h("Library/Application Support/project.notes.backup/draft.txt"),
    );
    let r = m
        .command()
        .args(["clean", "orphans", "--yes"])
        .output()
        .unwrap();
    assert!(draft.is_file(), "{r:?}");

    let mail = m.file(
        m.env
            .h("Library/Containers/com.apple.mail/Data/Library/Mail Downloads/one/edited.txt"),
    );
    let r2 = m
        .command()
        .args(["clean", "mail", "--yes"])
        .output()
        .unwrap();
    assert!(mail.is_file(), "{r2:?}");
}

#[test]
fn duplicates_preview_json_validates_selection_and_reports_vet_failures() {
    let m = Mac::new();
    let body = "d".repeat(1_200_000);
    let a = m.env.h("Documents/a.bin");
    let b = m.env.h("Documents/b.bin");
    fs::create_dir_all(a.parent().unwrap()).unwrap();
    fs::write(&a, &body).unwrap();
    fs::write(&b, &body).unwrap();
    let r = m
        .command()
        .args([
            "disk",
            "duplicates",
            &m.env.h("Documents").to_string_lossy(),
            "--json",
            "--exclude",
            "nonexistent.bin",
        ])
        .output()
        .unwrap();
    assert_eq!(r.status.code(), Some(2), "{r:?}");
}

#[test]
fn update_settings_are_checked_and_a_sandbox_never_goes_online() {
    let m = Mac::new();
    let set = |k: &str, v: &str| {
        let r = m.command().args(["settings", k, v]).output().unwrap();
        r.status.code().unwrap()
    };
    assert_eq!(set("update.check", "daily"), 0);
    assert_eq!(set("update.hour", "9"), 0);
    assert_eq!(set("update.install", "on"), 0);
    for (k, v) in [
        ("update.check", "sometimes"),
        ("update.hour", "24"),
        ("update.hour", "x"),
        ("update.install", "yes"),
    ] {
        assert_eq!(set(k, v), 2, "{k} {v}");
    }
    let s = owl::settings::Settings::load(&m.env);
    assert_eq!(
        (s.update_check.as_str(), s.update_hour, s.update_install),
        ("daily", Some(9), true)
    );
    assert_eq!(set("update.hour", "any"), 0);
    assert_eq!(owl::settings::Settings::load(&m.env).update_hour, None);

    let r = m
        .command()
        .args(["self-update", "--yes", "--json"])
        .output()
        .unwrap();
    assert_eq!(r.status.code(), Some(1));
    let v: serde_json::Value = serde_json::from_slice(&r.stdout).unwrap();
    assert!(v["error"].is_string());
}

#[test]
fn self_uninstall_requires_erase_when_undoable_history_exists() {
    let m = Mac::new();
    let victim = m.file(m.env.h("Library/Caches/com.test.temp"));
    let r = m
        .command()
        .args(["disk", "remove", "--yes"])
        .arg(&victim)
        .output()
        .unwrap();
    assert!(r.status.success(), "{r:?}");

    let preview = m
        .command()
        .args(["self-uninstall", "--yes", "--json"])
        .output()
        .unwrap();
    assert_eq!(preview.status.code(), Some(2), "{preview:?}");
    let v: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert!(v["error"].as_str().is_some());
    assert!(m.env.data.exists());
}

#[test]
fn reset_with_unreadable_folder_returns_exit_3() {
    use std::os::unix::fs::PermissionsExt;
    let m = Mac::new();
    let app = m.env.s("Applications/ResetMe.app");
    fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
    fs::write(
        app.join("Contents/Info.plist"),
        r#"<?xml version="1.0"?><plist version="1.0"><dict><key>CFBundleName</key><string>ResetMe</string><key>CFBundleIdentifier</key><string>com.acme.ResetMe</string><key>CFBundleExecutable</key><string>ResetMe</string></dict></plist>"#,
    )
    .unwrap();
    fs::write(app.join("Contents/MacOS/ResetMe"), "#!/bin/sh\n").unwrap();
    let cache = m.file(m.env.h("Library/Caches/com.acme.ResetMe/cache.dat"));
    let locked = m.env.h("Library/Application Support/Random");
    fs::create_dir_all(locked.join("com.acme.ResetMe")).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o0)).unwrap();

    let r = m
        .command()
        .args(["reset", "ResetMe", "--yes", "--json"])
        .output()
        .unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(r.status.code(), Some(3), "{r:?}");
    assert!(!cache.exists());
    let v: serde_json::Value = serde_json::from_slice(&r.stdout).unwrap();
    assert!(
        v["residue"][0][1]["unchecked"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["what"].as_str().unwrap_or("").contains("Random"))
    );
}

#[test]
fn disk_remove_reports_missing_alongside_valid_and_exits_nonzero() {
    let m = Mac::new();
    let ok = m.file(m.env.h("Downloads/work/ok.txt"));
    let missing = m.env.h("Downloads/work/missing.txt");
    let r = m
        .command()
        .args(["disk", "remove", "--yes", "--json"])
        .arg(&ok)
        .arg(&missing)
        .output()
        .unwrap();
    assert_eq!(r.status.code(), Some(1), "{r:?}");
    assert!(!ok.exists());
    let v: serde_json::Value = serde_json::from_slice(&r.stdout).unwrap();
    assert_eq!(v["report"]["done"], 1);
    assert_eq!(v["not_found"].as_array().unwrap().len(), 1);
}

#[test]
fn history_missing_id_json_returns_exit_5_with_json_error() {
    let m = Mac::new();
    let r = m
        .command()
        .args(["history", "9999", "--json"])
        .output()
        .unwrap();
    assert_eq!(r.status.code(), Some(5), "{r:?}");
    let v: serde_json::Value = serde_json::from_slice(&r.stdout).unwrap();
    assert!(v["error"].as_str().is_some());
}

#[test]
fn disk_and_projects_exit_3_on_unreadable_subdir() {
    use std::os::unix::fs::PermissionsExt;
    let m = Mac::new();
    let code_dir = m.env.h("code");
    let secret = code_dir.join("secret");
    fs::create_dir_all(&secret).unwrap();
    fs::write(secret.join("big.bin"), "x".repeat(1_200_000)).unwrap();
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o0)).unwrap();

    let r1 = m
        .command()
        .args(["disk", "large", "--json", "--min", "100000"])
        .arg(&code_dir)
        .output()
        .unwrap();
    let r2 = m
        .command()
        .args(["disk", "search", "big.bin", "--json"])
        .arg(&code_dir)
        .output()
        .unwrap();
    let r3 = m
        .command()
        .args(["projects", "--json"])
        .arg(&code_dir)
        .output()
        .unwrap();
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o700)).unwrap();

    for r in [r1, r2, r3] {
        assert_eq!(r.status.code(), Some(3), "{r:?}");
        let v: serde_json::Value = serde_json::from_slice(&r.stdout).unwrap();
        assert!(!v["unread"].as_array().unwrap().is_empty(), "{v}");
    }
}

#[test]
fn maintenance_snapshots_and_icons_require_erase_flag() {
    let m = Mac::new();
    for task in ["snapshots", "icons"] {
        let r = m
            .command()
            .args(["maintenance", task, "--yes", "--json"])
            .output()
            .unwrap();
        assert_eq!(r.status.code(), Some(2), "{task}: {r:?}");
        let v: serde_json::Value = serde_json::from_slice(&r.stdout).unwrap();
        assert!(v["error"].as_str().is_some());
    }
}

#[test]
fn status_watch_exits_on_first_sigint() {
    let m = Mac::new();
    let mut child = m
        .command()
        .args(["status", "--watch", "--json"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    // SAFETY: sending SIGINT to our own spawned child test process.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "status --watch did not exit on first SIGINT"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(130));
}

#[test]
fn usage_cli_scopes_json_compares_marks_deletes_and_persists_settings() {
    use owl::usage::{
        AppDay, BuildKey, BuildKind, MacDay, Metrics, RunRecord, model::Observation, store,
    };
    let m = Mac::new();
    let now = owl::fsutil::now();
    let today = store::day_key(now);
    let proj = m.env.h("Projects/SampleTool");
    fs::create_dir_all(&proj).unwrap();
    let proj = proj.canonicalize().unwrap();
    let used = |cpu: u64| {
        let mut m = Metrics::default();
        for _ in 0..60 {
            m.record(&Observation {
                dt_secs: 1.0,
                cpu_ns: Some(cpu * 10_000_000),
                mem_bytes: Some(80_000_000),
                mem_peak_bytes: Some(90_000_000),
                energy_nj: Some(1_000_000),
                ..Default::default()
            });
        }
        m
    };
    let build = |id: &str| BuildKey {
        version: "1.0".into(),
        exe_id: id.into(),
    };
    let mut alpha = AppDay {
        key: "app:/Applications/Alpha.app".into(),
        name: "Alpha".into(),
        app_path: Some("/Applications/Alpha.app".into()),
        kind: BuildKind::Installed,
        first_seen: now - 7200,
        last_seen: now,
        ..Default::default()
    };
    for (id, at, cpu) in [("aaaa1111", now - 7200, 10), ("cccc3333", now - 60, 30)] {
        let i = alpha.build(&build(id), at);
        alpha.builds[i].last_seen = at + 60;
        alpha.builds[i].total = used(cpu);
        *alpha.builds[i].states.at("app:front") = used(cpu);
    }
    let mut tool = AppDay {
        key: format!("proj:{}:debug", proj.display()),
        name: "SampleTool".into(),
        exe_path: Some(proj.join("target/debug/sample").display().to_string()),
        project_root: Some(proj.display().to_string()),
        kind: BuildKind::Debug,
        first_seen: now - 60,
        last_seen: now,
        ..Default::default()
    };
    let i = tool.build(&build("eeee5555"), now);
    tool.builds[i].total = used(5);
    let mac = MacDay {
        secs: 120.0,
        samples: 60,
        cores: 8,
        ..Default::default()
    };
    store::save_day(&m.env, &today, 1, &mac, &[&alpha, &tool]).unwrap();
    let run = RunRecord {
        app_key: alpha.key.clone(),
        build: build("cccc3333"),
        started_at: now - 60,
        ended_at: now,
        ongoing: false,
        metrics: used(30),
        states: Default::default(),
    };
    store::save_detail(&m.env, &today, &[], &[run]).unwrap();

    // Default list omits whole-Mac totals without --all.
    let list = m.command().args(["usage", "--json"]).output().unwrap();
    assert_eq!(list.status.code(), Some(0));
    let v: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert!(v.get("mac").is_none());
    assert_eq!(v["apps"].as_array().unwrap().len(), 2);

    // --all includes whole-Mac totals.
    let all = m
        .command()
        .args(["usage", "--all", "--json"])
        .output()
        .unwrap();
    assert_eq!(all.status.code(), Some(0));
    let va: serde_json::Value = serde_json::from_slice(&all.stdout).unwrap();
    assert!(va.get("mac").is_some());

    // Single app returns only that app, with units in names, absent values as null, and --compare works.
    let one = m
        .command()
        .args(["usage", "Alpha", "--compare", "--json"])
        .output()
        .unwrap();
    assert_eq!(one.status.code(), Some(0), "{one:?}");
    let vo: serde_json::Value = serde_json::from_slice(&one.stdout).unwrap();
    assert_eq!(vo["name"], "Alpha");
    assert!(vo.get("mac").is_none());
    assert!(vo.get("apps").is_none());
    assert!(vo["metrics"]["cpu_percent_of_core"].as_f64().is_some());
    assert!(vo["metrics"]["gpu_percent"].is_null());
    assert!(vo["comparison"].is_object());
    let worse = &vo["comparison"]["states"][0]["diffs"][0];
    assert_eq!(
        (&worse["metric"], &worse["verdict"]),
        (&"cpu".into(), &"worse".into())
    );
    assert!((vo["metrics"]["cpu_percent_of_core"].as_f64().unwrap() - 20.0).abs() < 0.1);

    // One run, and a time that only that run is in, give its figures and no others.
    for args in [["--run", "last"], ["--since", "30m"]] {
        let out = m
            .command()
            .args(["usage", "alpha", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let cpu = v["metrics"]["cpu_percent_of_core"].as_f64().unwrap();
        assert!((cpu - 30.0).abs() < 0.1, "{args:?} {cpu}");
        assert_eq!(v["metrics"]["duration_secs"], 60.0);
    }

    // --path filters to that project folder.
    let by_path = m
        .command()
        .args(["usage", "--path"])
        .arg(&proj)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(by_path.status.code(), Some(0));
    let vp: serde_json::Value = serde_json::from_slice(&by_path.stdout).unwrap();
    assert_eq!(vp["apps"].as_array().unwrap().len(), 1);
    assert_eq!(vp["apps"][0]["name"], "SampleTool");

    // Unknown app returns exit code 5.
    let miss = m
        .command()
        .args(["usage", "DoesNotExistApp", "--json"])
        .output()
        .unwrap();
    assert_eq!(miss.status.code(), Some(5));

    // Mark validation & end on our own PID.
    let me = std::process::id().to_string();
    let bad = m
        .command()
        .args(["usage", "mark", "--pid", &me, "bad state!!"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
    let ok = m
        .command()
        .args(["usage", "mark", "--pid", &me, "playing", "--json"])
        .output()
        .unwrap();
    assert_eq!(ok.status.code(), Some(0));
    let end = m
        .command()
        .args(["usage", "mark", "--pid", &me, "--end", "--json"])
        .output()
        .unwrap();
    assert_eq!(end.status.code(), Some(0));

    // Settings usage off persists across reads.
    let off = m
        .command()
        .args(["settings", "usage", "off"])
        .output()
        .unwrap();
    assert_eq!(off.status.code(), Some(0));
    let days = m
        .command()
        .args(["settings", "usage.days", "14"])
        .output()
        .unwrap();
    assert_eq!(days.status.code(), Some(0));
    let get = m.command().args(["settings", "--json"]).output().unwrap();
    let gs: serde_json::Value = serde_json::from_slice(&get.stdout).unwrap();
    assert_eq!(gs["usage_tracking"], false);
    assert_eq!(gs["usage_days"], 14);

    // Delete preview keeps data; --yes wipes it.
    let prev = m
        .command()
        .args(["usage", "delete", "--json"])
        .output()
        .unwrap();
    assert_eq!(prev.status.code(), Some(0));
    assert!(!store::load_days(&m.env, None).is_empty());
    let del = m
        .command()
        .args(["usage", "delete", "--yes", "--json"])
        .output()
        .unwrap();
    assert_eq!(del.status.code(), Some(0));
    assert!(store::load_days(&m.env, None).is_empty());
}

#[test]
fn an_uninstall_leaves_an_app_that_was_excluded_and_says_when_one_failed() {
    use std::os::unix::fs::PermissionsExt;
    let m = Mac::new();
    let env = &m.env;
    let app = |name: &str, at: &str| {
        let a = env.s(format!("Applications/{at}{name}.app"));
        fs::create_dir_all(a.join("Contents/MacOS")).unwrap();
        fs::write(
            a.join("Contents/Info.plist"),
            format!(
                "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>\
                 <key>CFBundleIdentifier</key><string>com.acme.{name}</string>\
                 <key>CFBundleName</key><string>{name}</string>\
                 <key>CFBundleExecutable</key><string>{name}</string></dict></plist>"
            ),
        )
        .unwrap();
        fs::write(a.join(format!("Contents/MacOS/{name}")), "#!/bin/sh\n").unwrap();
        a
    };
    let foo = app("Foo", "");
    let cache = m.file(env.h("Library/Caches/com.acme.Foo/x"));
    let out = |args: &[&str]| m.command().args(args).output().unwrap();
    let exclude = ["uninstall", "Foo", "--all", "--json", "--exclude"];
    let r = out(&[&exclude[..], &[foo.to_str().unwrap()]].concat());
    let v: serde_json::Value = serde_json::from_slice(&r.stdout).unwrap();
    let list = |k: &str| v["plans"][0][k].as_array().unwrap().clone();
    let all = [list("items"), list("regs")].concat();
    assert!(all.len() > 2 && all.iter().all(|i| i["selected"] == false));

    // Whatever the order, an app that could not go is a failure.
    app("Bar", "");
    let stuck = app("Two", "Locked/");
    let folder = stuck.parent().unwrap();
    fs::set_permissions(folder, fs::Permissions::from_mode(0o555)).unwrap();
    let codes = [
        out(&["uninstall", "Two", "Foo", "--yes"]).status.code(),
        out(&["uninstall", "Bar", "Two", "--yes"]).status.code(),
    ];
    fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(codes, [Some(1), Some(1)]);
    assert!(!foo.exists() && !cache.exists() && stuck.exists());
}
