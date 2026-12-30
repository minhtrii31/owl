//! New versions of Owl itself: when it looks, what it offers, and how the new one takes over.
use super::kit::*;
use super::{Leaving, app, env, flow};
use crate::fsutil::{self, human};
use crate::i18n::tr;
use crate::selfupdate::{self, After, Release, State, VERSION};
use objc2::rc::{Retained, Weak};
use objc2_app_kit::*;
use std::cell::{Cell, RefCell};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Checking,
    Fetching,
    Installing,
}

#[derive(Default)]
pub struct Updater {
    phase: Cell<Phase>,
    found: RefCell<Option<Release>>,
    /// The new version is on this Mac and only waits for a good moment.
    ready: Cell<bool>,
    /// Installing by itself did not work, so the user is asked instead.
    failed: Cell<bool>,
    /// What Settings shows.
    lines: RefCell<Option<Lines>>,
}

struct Lines {
    status: Weak<NSTextField>,
    next: Weak<NSTextField>,
    check: Weak<NSButton>,
}

/// Starts looking by itself, as often as the settings say.
pub fn start(after: Option<After>, shown: bool) {
    let Some(a) = app() else { return };
    let e = env();
    if !selfupdate::usable(&e) {
        return;
    }
    *a.update.found.borrow_mut() = selfupdate::known(&e);
    refresh();
    later(8.0, look);
    timer(300.0, true, look);
    if let Some(after) = after.filter(|a| !a.quiet) {
        welcome(&after);
    } else if shown && a.settings.borrow().update_check.is_empty() {
        first();
    }
}

fn welcome(after: &After) {
    let title = format!("Owl was updated to {}", after.version);
    if after.known || env().full_disk_access() {
        tell(&title, "Everything you set up is as it was.");
    } else {
        ask(
            &title,
            "macOS takes this version of Owl for a different app, one last time. If you had allowed Full Disk Access, remove Owl from that list and add it again. After that, updates keep it.",
            &["Allow…", "Later"],
            false,
            |i| {
                if i == 0 {
                    super::welcome::show();
                }
            },
        );
    }
}

/// Owl does not go online before the user has agreed to it, once.
fn first() {
    ask(
        "Look for new versions of Owl?",
        &format!(
            "Once a week, Owl would ask {} for its latest version. Nothing about you or your Mac is sent. You can choose another time, or let Owl install new versions by itself, in Settings > Owl.",
            selfupdate::server()
        ),
        &["Every Week", "Never"],
        false,
        |i| {
            if let Some(a) = app() {
                a.change(|s| s.update_check = if i == 0 { "weekly" } else { "never" }.into());
                refresh();
                look();
            }
        },
    );
}

/// As if a new version was found.
#[cfg(debug_assertions)]
pub fn pretend(version: &str) {
    if let Some(a) = app() {
        *a.update.found.borrow_mut() = Some(Release {
            version: version.into(),
            min_macos: "27.0".into(),
            size: 9_000_000,
            sha256: String::new(),
        });
    }
}

/// The version to offer, unless the user does not want that one.
pub fn offered() -> Option<Release> {
    let r = app()?.update.found.borrow().clone()?;
    (r.fits() && State::load(&env()).skipped != r.version).then_some(r)
}

/// Is it time to look, to fetch or to install?
fn look() {
    let Some(a) = app() else { return };
    if a.leaving.get() != Leaving::No || a.update.phase.get() != Phase::Idle {
        return;
    }
    let (s, now) = (a.settings.borrow().clone(), fsutil::now());
    if selfupdate::next(&s, &State::load(&env()), now).is_some_and(|t| t <= now) {
        return check(false);
    }
    if !s.update_install || a.update.failed.get() {
        return;
    }
    let Some(r) = offered() else { return };
    if !a.update.ready.get() {
        fetch(r);
    } else if alone() {
        install(r, true);
    }
}

/// Nobody is looking at Owl, and it is not at work.
fn alone() -> bool {
    app().is_some_and(|a| {
        a.main.borrow().is_none()
            && a.prefs.borrow().is_none()
            && !a.bar.borrow().open()
            && !flow::busy()
    })
}

/// Asks the server. Without `asked` only a new version is worth a word.
pub fn check(asked: bool) {
    let Some(a) = app() else { return };
    if a.update.phase.get() != Phase::Idle {
        return;
    }
    a.update.phase.set(Phase::Checking);
    refresh();
    let e = env();
    let started = spawn(
        move || selfupdate::check(&e),
        move |r| {
            let Some(a) = app() else { return };
            a.update.phase.set(Phase::Idle);
            a.update.failed.set(false);
            if let Ok(r) = &r {
                let same = *a.update.found.borrow() == *r;
                a.update.ready.set(a.update.ready.get() && same);
                a.update.found.borrow_mut().clone_from(r);
            }
            refresh();
            match r {
                Ok(Some(r)) if asked && !r.fits() => tell(
                    &format!("Owl {} is available", r.version),
                    &format!("It needs macOS {} or later.", r.min_macos),
                ),
                Ok(Some(r)) if asked => offer(r),
                Ok(Some(r)) => {
                    let by_itself = a.settings.borrow().update_install;
                    if by_itself {
                        look();
                    } else if offered().is_some() && a.main.borrow().is_none() && env().live {
                        crate::sys::notify::send(
                            "Owl",
                            &tr(&format!("Owl {} is available", r.version)),
                        );
                    }
                }
                Ok(None) if asked => tell(
                    "Owl is up to date",
                    &format!("Owl {VERSION} is the latest version."),
                ),
                Err(e) if asked => tell("Owl could not look for a new version", &e),
                _ => {}
            }
        },
    );
    if !started {
        a.update.phase.set(Phase::Idle);
        refresh();
    }
}

/// Offers what is known already.
pub fn offer_known() {
    if let Some(r) = offered() {
        offer(r);
    }
}

fn offer(r: Release) {
    NSApplication::sharedApplication(mtm()).activate();
    let mut text = format!(
        "You have Owl {VERSION}. The new version is {} and comes from {}. Owl checks its signature, replaces this copy and opens again.",
        human(r.size),
        selfupdate::server()
    );
    if env().full_disk_access() && !selfupdate::keeps_access() {
        text += "\n\nAfterwards you have to allow Full Disk Access again, since macOS takes each version for a different app.";
    }
    ask(
        &format!("Owl {} is available", r.version),
        &text,
        &["Update and Restart", "Skip This Version", "Later"],
        false,
        move |i| match i {
            0 => install(r.clone(), false),
            1 => {
                if let Err(e) = selfupdate::skip(&env(), &r.version) {
                    tell("The setting was not saved", &e);
                }
                refresh();
            }
            _ => {}
        },
    );
}

fn fetch(r: Release) {
    let Some(a) = app() else { return };
    let e = env();
    // No download for a copy that cannot be replaced anyway.
    if selfupdate::place(&e).is_err() {
        a.update.failed.set(true);
        return;
    }
    a.update.phase.set(Phase::Fetching);
    refresh();
    let started = spawn(
        move || selfupdate::download(&e, &r).is_ok(),
        |ok| {
            let Some(a) = app() else { return };
            a.update.phase.set(Phase::Idle);
            a.update.ready.set(ok);
            a.update.failed.set(!ok);
            refresh();
            if ok {
                look();
            }
        },
    );
    if !started {
        a.update.phase.set(Phase::Idle);
        a.update.failed.set(true);
        refresh();
    }
}

/// `by_itself`: nobody asked for it just now, so nothing may appear.
fn install(r: Release, by_itself: bool) {
    let Some(a) = app() else { return };
    if a.update.phase.get() != Phase::Idle || flow::busy() {
        if !by_itself {
            tell(
                "Owl is still working",
                "Wait until it is finished, then try again.",
            );
        }
        return;
    }
    a.update.phase.set(Phase::Installing);
    refresh();
    let e = env();
    flow::change(
        move || selfupdate::install(&e, &r, by_itself),
        move |done| {
            let Some(a) = app() else { return };
            a.update.phase.set(Phase::Idle);
            a.update.ready.set(false);
            let failed = match done {
                Ok(at) => match selfupdate::reopen(&at) {
                    Ok(()) => {
                        let until = a.awake.borrow().until();
                        if let Some(until) = until {
                            selfupdate::stay_awake(&env(), until.unwrap_or(0));
                        }
                        return NSApplication::sharedApplication(mtm()).terminate(None);
                    }
                    Err(_) => "The new version is in place. Quit Owl and open it again.".to_owned(),
                },
                Err(e) => e,
            };
            a.update.failed.set(true);
            refresh();
            if !by_itself {
                fail("Owl was not updated", &failed);
            }
        },
    );
}

/// Owl ends now: the moment for a version that is here already.
pub fn quitting() {
    let Some(a) = app() else { return };
    let wanted = a.settings.borrow().update_install && a.update.ready.replace(false);
    if !wanted || a.leaving.get() != Leaving::No || flow::busy() {
        return;
    }
    if let Some(r) = offered() {
        for w in NSApplication::sharedApplication(mtm()).windows().iter() {
            w.orderOut(None);
        }
        // Without success this version simply opens again next time.
        let _ = selfupdate::install(&env(), &r, false);
    }
}

/// Shows the current state wherever it is visible.
pub fn refresh() {
    let Some(a) = app() else { return };
    let phase = a.update.phase.get();
    let new = offered();
    if let Some(m) = &*a.main.borrow() {
        m.offer(
            new.as_ref().map(|r| r.version.as_str()),
            phase != Phase::Idle,
        );
    }
    let lines = a.update.lines.borrow();
    let Some(l) = &*lines else { return };
    let st = State::load(&env());
    if let Some(s) = l.status.load() {
        set(
            &s,
            &match (phase, &new) {
                (Phase::Checking, _) => "Checking…".to_owned(),
                (Phase::Fetching, _) => "Downloading the new version".into(),
                (Phase::Installing, _) => "Installing the new version".into(),
                (_, Some(r)) if a.update.ready.get() => {
                    format!("Owl {} is installed when you quit Owl.", r.version)
                }
                (_, Some(r)) => format!("Owl {} is available", r.version),
                _ if st.checked == 0 => "Owl has not looked for a new version yet.".into(),
                _ => format!("Last checked: {}", when(st.checked)),
            },
        );
    }
    if let Some(n) = l.next.load() {
        let now = fsutil::now();
        set(
            &n,
            &selfupdate::next(&a.settings.borrow(), &st, now).map_or_else(
                || "Owl looks only when you ask.".into(),
                |t| format!("Next check: {}", when(t.max(now))),
            ),
        );
    }
    if let Some(b) = l.check.load() {
        b.setEnabled(phase == Phase::Idle);
        retitle(
            &b,
            if new.is_some() {
                "Update…"
            } else {
                "Check Now"
            },
        );
    }
}

/// The lines about the state of things in Settings: status, next check and the button.
pub fn lines() -> (
    Retained<NSTextField>,
    Retained<NSTextField>,
    Retained<NSButton>,
) {
    let (status, next) = (label("", Style::Small), label("", Style::Small));
    let check = button("Check Now", || match offered() {
        Some(r) => offer(r),
        None => check(true),
    });
    if let Some(a) = app() {
        *a.update.lines.borrow_mut() = Some(Lines {
            status: Weak::from_retained(&status),
            next: Weak::from_retained(&next),
            check: Weak::from_retained(&check),
        });
    }
    refresh();
    (status, next, check)
}
