//! Maintenance that still has a real effect on macOS 27.
//!
//! Left out after research: "repair permissions" (gone since System Integrity
//! Protection), "free up RAM" (macOS refills it at once and gets slower),
//! periodic scripts (removed from macOS) and swap deletion (needs a restart anyway).
use crate::elevate::Session;
use crate::env::Env;
use crate::fsutil::{self, Ctl};
use crate::helper::{Ask, Task as Root};
use crate::run::{tool, tool_in};
use crate::safety::{Guard, Scope};
use serde::Serialize;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Task {
    Dns,
    Spotlight,
    LaunchServices,
    QuickLook,
    Icons,
    VerifyDisk,
    Snapshots,
}

pub struct About {
    pub task: Task,
    pub key: &'static str,
    pub title: &'static str,
    pub when: &'static str,
    pub effect: &'static str,
    pub button: &'static str,
    pub symbol: &'static str,
    pub root: bool,
}

pub const TASKS: &[About] = &[
    About {
        task: Task::Dns,
        key: "dns",
        title: "Flush the DNS cache",
        when: "A website moved or does not load, but works on other devices.",
        effect: "Addresses are looked up again. Nothing is lost.",
        button: "Flush",
        symbol: "network",
        root: true,
    },
    About {
        task: Task::Spotlight,
        key: "spotlight",
        title: "Rebuild the Spotlight index",
        when: "Search misses files that exist.",
        effect: "Search is incomplete and the Mac may feel slower until indexing ends, often an hour or more.",
        button: "Rebuild",
        symbol: "magnifyingglass",
        root: true,
    },
    About {
        task: Task::LaunchServices,
        key: "launchservices",
        title: "Rebuild the Launch Services database",
        when: "\"Open With\" shows duplicates or apps that are gone.",
        effect: "Installed apps are registered again. Your default apps stay.",
        button: "Rebuild",
        symbol: "square.stack.3d.up",
        root: false,
    },
    About {
        task: Task::QuickLook,
        key: "quicklook",
        title: "Reset Quick Look previews",
        when: "Previews or thumbnails are wrong or missing.",
        effect: "Thumbnails are drawn again as you browse.",
        button: "Reset",
        symbol: "eye",
        root: false,
    },
    About {
        task: Task::Icons,
        key: "icons",
        title: "Refresh app icons",
        when: "The Dock or Finder shows old or blank icons.",
        effect: "Your icon cache is rebuilt and the Dock restarts.",
        button: "Refresh",
        symbol: "app.dashed",
        root: false,
    },
    About {
        task: Task::VerifyDisk,
        key: "disk",
        title: "Check the startup disk",
        when: "Files are damaged or the Mac restarts unexpectedly.",
        effect: "Only reads. The Mac may respond slowly until the check is done.",
        button: "Check",
        symbol: "stethoscope",
        root: false,
    },
    About {
        task: Task::Snapshots,
        key: "snapshots",
        title: "Delete local Time Machine snapshots",
        when: "Deleted files do not free up space.",
        effect: "You can no longer go back to these hourly states. Backups on other disks stay.",
        button: "Delete",
        symbol: "clock.arrow.circlepath",
        root: true,
    },
];

pub fn about(t: Task) -> &'static About {
    TASKS.iter().find(|a| a.task == t).unwrap_or(&TASKS[0])
}

/// Runs a task and returns a sentence with the result.
pub fn run(env: &Env, t: Task, ctl: &Ctl) -> Result<String, String> {
    if !env.live {
        return Err(crate::sys::HOST_DISABLED.into());
    }
    let root = |task: Root, why: &str| -> Result<(), String> {
        Session::open(env, &format!("Owl needs an administrator to {why}."))
            .map_err(|e| e.to_string())?
            .ask(Ask::Task { task }, &mut |_, _| {})
    };
    let ok = |o: crate::run::Out| if o.ok() { Ok(()) } else { Err(o.reason()) };
    ctl.say(about(t).title);
    match t {
        Task::Dns => root(Root::FlushDns, "flush the DNS cache")
            .map(|()| "The DNS cache was flushed.".into()),
        Task::Spotlight => root(Root::RebuildSpotlight, "rebuild the Spotlight index")
            .map(|()| "Indexing has started. Search is complete again when it ends.".into()),
        Task::Snapshots => {
            let before = crate::disk::snapshots_checked()?;
            if before.is_empty() && env.live {
                return Ok("There are no local snapshots.".into());
            }
            root(Root::ThinSnapshots, "delete local snapshots")?;
            let after = crate::disk::snapshots_checked()?;
            let before_set: std::collections::BTreeSet<&str> =
                before.iter().map(String::as_str).collect();
            let after_set: std::collections::BTreeSet<&str> =
                after.iter().map(String::as_str).collect();
            let deleted = before_set.difference(&after_set).count();
            let left = after_set.len();
            Ok(format!(
                "{} deleted, {left} left.",
                fsutil::count(deleted, "snapshot")
            ))
        }
        Task::LaunchServices => {
            ok(tool_in(
                crate::regs::LSREGISTER,
                &["-gc"],
                None,
                Duration::from_secs(300),
            ))?;
            ok(tool_in(
                crate::regs::LSREGISTER,
                &["-r", "-f", "-apps", "system,local,user"],
                None,
                Duration::from_secs(300),
            ))?;
            Ok("The database was rebuilt.".into())
        }
        Task::QuickLook => {
            ok(tool("/usr/bin/qlmanage", &["-r", "cache"]))?;
            ok(tool("/usr/bin/qlmanage", &["-r"]))?;
            Ok("Previews and thumbnails will be drawn again.".into())
        }
        Task::Icons => {
            let c = env
                .var_folder()
                .ok_or("the cache folder is not known")?
                .join("C");
            let guard = Guard::new(env);
            for n in ICON_CACHES {
                let p = c.join(n);
                if let Some(id) = fsutil::FileId::of(&p) {
                    guard.check(&p, Scope::Clean)?;
                    let s = crate::fdops::Spot::exact(&p).map_err(|e| e.to_string())?;
                    crate::fdops::erase_exact(&s, id, &|| false).map_err(|e| e.to_string())?;
                }
            }
            // launchd starts both again at once.
            tool("/usr/bin/killall", &["iconservicesagent"]);
            ok(tool("/usr/bin/killall", &["Dock"]))?;
            Ok("Icons are being drawn again.".into())
        }
        Task::VerifyDisk => {
            // macOS itself and the user's files are on two volumes that belong together.
            for v in ["/", DATA_VOLUME] {
                verdict(&tool_in(
                    "/usr/sbin/diskutil",
                    &["verifyVolume", v],
                    None,
                    Duration::from_secs(1800),
                ))?;
            }
            Ok("No problems were found.".into())
        }
    }
}

/// Restarts the two parts of macOS that run the Touch Bar.
pub fn restart_touch_bar(env: &Env) -> Result<(), String> {
    if !env.live {
        return Err(crate::sys::HOST_DISABLED.into());
    }
    Session::open(env, "Owl needs an administrator to restart the Touch Bar.")
        .map_err(|e| e.to_string())?
        .ask(
            Ask::Task {
                task: Root::RestartTouchBar,
            },
            &mut |_, _| {},
        )
}

/// Where the user's files, apps and settings are. The volume at "/" holds only macOS.
pub const DATA_VOLUME: &str = "/System/Volumes/Data";

/// Tells damage apart from a check that could not run.
fn verdict(o: &crate::run::Out) -> Result<(), String> {
    if o.ok() {
        return Ok(());
    }
    let all = || o.out.lines().chain(o.err.lines()).map(str::trim);
    let damaged = all().any(|l| {
        l.strip_prefix("File system check exit code is ")
            .is_some_and(|c| c != "0")
    });
    if damaged {
        let what = all()
            .find(|l| l.starts_with("error:"))
            .map(|l| format!(" ({l})"))
            .unwrap_or_default();
        Err(format!(
            "Problems were found{what}. Start from Recovery, open Disk Utility and run First Aid"
        ))
    } else {
        Err(format!("The disk could not be checked: {}", o.reason()))
    }
}

/// Icon caches of the current user. The only Apple folders Owl ever clears, each recreated at once.
pub const ICON_CACHES: &[&str] = &["com.apple.dock.iconcache", "com.apple.iconservices"];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::Out;

    #[test]
    fn a_check_that_did_not_run_is_not_damage() {
        let o = |code, out: &str, err: &str| Out {
            code,
            out: out.into(),
            err: err.into(),
        };
        assert!(verdict(&o(0, "File system check exit code is 0", "")).is_ok());
        let bad = "Started\nerror: btn: invalid key order\nFile system check exit code is 8";
        let e = verdict(&o(1, bad, "")).unwrap_err();
        assert!(e.starts_with("Problems were found (error: btn"), "{e}");
        let e = verdict(&o(-1, "", "it did not finish in 1800 seconds")).unwrap_err();
        assert!(e.starts_with("The disk could not be checked"), "{e}");
    }
}
