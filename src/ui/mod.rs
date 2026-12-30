//! The app. Everything here runs on the main thread; work happens in `kit::spawn`.
mod apps;
mod arrange;
mod board;
mod cards;
mod chart;
mod detail;
mod disk;
#[cfg(debug_assertions)]
mod drive;
mod figures;
mod flow;
mod guard;
mod health;
pub(crate) mod items;
mod kit;
mod mac;
mod menubar;
mod outline;
mod panel;
mod prefs;
mod readings;
mod regular;
mod report;
mod screen;
mod sorter;
mod touchbar;
mod update;
mod usage;
mod welcome;
mod window;

use crate::awake::{self, Awake, Ended};
use crate::env::Env;
use crate::i18n;
use crate::monitor::{Alerts, Monitor, Shared};
use crate::settings::Settings;
use crate::sys::fsevents::Watcher;
use crate::usage::gaps::What;
use kit::*;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// One page of the main window.
pub trait Page {
    fn view(&self) -> View;
    fn shown(&self) {}
    fn hidden(&self) {}
    fn refresh(&self) {}
    /// Its line in the sidebar was pressed while it is shown.
    fn again(&self) {}
    /// The user came back to Owl from another app.
    fn returned(&self) {}
    /// Whether looking again means anything. Live pages are always up to date.
    fn refreshes(&self) -> bool {
        true
    }
    /// Files changed elsewhere; look again when shown next.
    fn stale(&self) {}
    fn search(&self, _q: &str) {}
    /// Files of the selected rows, for Quick Look and Finder.
    fn paths(&self) -> Vec<PathBuf> {
        vec![]
    }
    /// Readings it needs while visible.
    fn wants(&self) -> u32 {
        0
    }
    fn tick(&self, _d: &Shared) {}
    /// The window closes: let go of big data.
    fn close(&self) {}
}

/// Is Owl removing itself? Then it must not write anything any more.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Leaving {
    No,
    Now,
    Gone,
}

pub struct App {
    env: RefCell<Env>,
    pub settings: RefCell<Settings>,
    pub monitor: Arc<Monitor>,
    alerts: RefCell<Alerts>,
    pub awake: RefCell<Awake>,
    /// Why Keep Awake is off, when Owl switched it off or could not switch it on.
    pub awake_note: RefCell<Option<String>>,
    pub main: RefCell<Option<Rc<window::Main>>>,
    prefs: RefCell<Option<Rc<prefs::Prefs>>>,
    bar: RefCell<menubar::Bar>,
    follower: RefCell<Option<Watcher>>,
    recorder: RefCell<Option<crate::usage::Recorder>>,
    guard: guard::Keeper,
    leaving: Cell<Leaving>,
    update: update::Updater,
}

thread_local! {
    static APP: OnceCell<Rc<App>> = const { OnceCell::new() };
}

pub fn app() -> Option<Rc<App>> {
    APP.with(|a| a.get().cloned())
}

pub fn env() -> Env {
    app().map_or_else(Env::current, |a| a.env.borrow().clone())
}

/// Entries for files, the same in every list and on the map.
pub fn path_menu(paths: Vec<PathBuf>) -> Vec<Retained<NSMenuItem>> {
    let (a, b, c) = (paths.clone(), paths.clone(), paths);
    vec![
        with_symbol(menu_item("Quick Look", "", quick_look), "eye"),
        with_symbol(
            menu_item("Show in Finder", "", move || {
                a.iter().take(10).for_each(|p| reveal(p))
            }),
            "folder",
        ),
        with_symbol(
            menu_item("Copy Path", "", move || {
                copy_text(
                    &b.iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            }),
            "doc.on.doc",
        ),
        separator_item(),
        with_symbol(
            menu_item("Always Keep This", "", move || {
                if let Some(a) = app() {
                    a.add_exclusions(&c);
                    flow::changed();
                    if let Some(m) = &*a.main.borrow() {
                        m.refresh();
                    }
                }
            }),
            "lock",
        ),
    ]
}

pub fn quick_look() {
    if let Some(m) = app().and_then(|a| a.main.borrow().clone()) {
        m.quick_look();
    }
}

impl App {
    /// The window a question belongs to.
    pub fn front_window(&self) -> Option<Retained<NSWindow>> {
        let k = NSApplication::sharedApplication(mtm())
            .keyWindow()
            .filter(|w| !w.isKindOfClass(objc2::class!(NSPanel)));
        // Without a key window Owl is not in front; the question still belongs to one of its windows.
        let w = k
            .or_else(|| self.main.borrow().as_ref().map(|m| m.window()))
            .or_else(|| self.prefs.borrow().as_ref().map(|p| p.window()))?;
        // A sheet asks its own questions.
        w.isVisible().then(|| w.sheetParent().unwrap_or(w))
    }

    fn add_exclusions(&self, paths: &[PathBuf]) {
        let paths = paths
            .iter()
            .map(|p| crate::fdops::stored_path(p))
            .collect::<Result<Vec<_>, _>>();
        match paths {
            Ok(paths) => self.change(|s| {
                for p in paths {
                    if !s.exclusions.contains(&p) {
                        s.exclusions.push(p);
                    }
                }
            }),
            Err(e) => fail("The setting was not saved", &e.to_string()),
        }
    }

    pub fn change(&self, f: impl FnOnce(&mut Settings)) {
        if self.leaving.get() != Leaving::No {
            return;
        }
        match Settings::update(&self.env.borrow(), f) {
            Ok(s) => {
                let old = self.settings.replace(s);
                self.changed(&old);
            }
            Err(e) => fail("The setting was not saved", &e),
        }
        self.env.borrow_mut().reload_exclusions();
        self.apply();
    }

    fn changed(&self, old: &Settings) {
        let (recorded, records, bar) = {
            let s = self.settings.borrow();
            let same = old.touch_bar_wish() == s.touch_bar_wish();
            (old.usage_tracking, s.usage_tracking, !same)
        };
        if recorded != records {
            self.note(if records { What::On } else { What::Off });
        }
        if bar {
            self.guard.sync();
        }
    }

    /// Writes down what explains a gap in the recorded usage.
    fn note(&self, what: What) {
        let e = self.env.borrow();
        if e.live && self.leaving.get() == Leaving::No {
            crate::usage::gaps::note_event(&e, what, crate::fsutil::now());
        }
    }

    /// Brings menu bar, appearance and sampling in line with the settings.
    pub fn apply(&self) {
        let s = self.settings.borrow().clone();
        // SAFETY: AppKit constants.
        let look = unsafe {
            match s.appearance.as_str() {
                "light" => NSAppearance::appearanceNamed(NSAppearanceNameAqua),
                "dark" => NSAppearance::appearanceNamed(NSAppearanceNameDarkAqua),
                _ => None,
            }
        };
        NSApplication::sharedApplication(mtm()).setAppearance(look.as_deref());
        self.bar.borrow_mut().sync(&s);
        self.sync_usage();
        self.retune();
    }

    /// Starts or stops background usage recording to match settings (never records host inside a sandbox).
    pub fn sync_usage(&self) {
        let e = self.env.borrow().clone();
        let want =
            e.live && self.leaving.get() == Leaving::No && self.settings.borrow().usage_tracking;
        let has = self.recorder.borrow().is_some();
        let days = self.settings.borrow().usage_days;
        if want && !has {
            *self.recorder.borrow_mut() = Some(crate::usage::Recorder::start(
                e,
                days,
                crate::usage::model::DEFAULT_HOT_C,
            ));
        } else if !want && has {
            *self.recorder.borrow_mut() = None;
        } else if let Some(r) = self.recorder.borrow().as_ref() {
            r.set_retention_days(days);
        }
    }

    pub fn wake_usage(&self) {
        if let Some(r) = self.recorder.borrow().as_ref() {
            r.wake();
        }
    }

    /// Measures only what is visible or watched, and only as often as useful.
    pub fn retune(&self) {
        let s = self.settings.borrow();
        let bar = self.bar.borrow();
        let page = self
            .main
            .borrow()
            .as_ref()
            .filter(|m| m.visible())
            .and_then(|m| m.page())
            .map_or(0, |p| p.wants());
        let looking = page != 0 || bar.open();
        let awake = self.awake.borrow().until().is_some();
        let mut want = page | bar.wants() | self.alerts.borrow().wants(&s);
        if awake && s.awake_battery > 0 {
            want |= crate::monitor::BATTERY;
        }
        let every = if looking {
            Duration::from_secs(if want & crate::monitor::PROCS != 0 {
                2
            } else {
                1
            })
        } else if bar.is_empty() && !awake && !s.alerts.values().any(|a| a.on) {
            Duration::from_secs(120)
        } else {
            Duration::from_secs(u64::from(s.background_interval.clamp(2, 60)))
        };
        // Whoever can open a panel finds its graphs filled.
        let past = if bar.is_empty() {
            0
        } else {
            crate::monitor::PAST
        };
        self.monitor.set(want, past, every);
    }

    /// Shows the last readings again after something on screen changed, and measures what it needs.
    pub fn redraw(&self) {
        if let Ok(d) = self.monitor.data.lock() {
            self.show_readings(&d);
        }
        self.retune();
    }

    fn show_readings(&self, d: &Shared) {
        if let Some(p) = self
            .main
            .borrow()
            .as_ref()
            .filter(|m| m.visible())
            .and_then(|m| m.page())
        {
            p.tick(d);
        }
        self.bar.borrow().tick(d);
    }

    // ---- keep awake ----

    /// One press: on for as long as the last time, or off.
    pub fn toggle_awake(&self) {
        if self.awake.borrow().until().is_some() {
            self.awake.borrow_mut().stop();
            self.awake_note.take();
            self.redraw();
        } else {
            let minutes = self.settings.borrow().awake_minutes;
            self.keep_awake(minutes);
        }
    }

    /// Keeps the Mac awake for so many minutes. 0: until it is switched off.
    pub fn keep_awake(&self, minutes: u32) {
        let now = crate::fsutil::now();
        self.hold_awake((minutes > 0).then(|| now + i64::from(minutes) * 60));
        if self.awake.borrow().until().is_some()
            && self.env.borrow().live
            && self.settings.borrow().awake_battery > 0
            && crate::sys::battery::read().is_some()
        {
            // Only a low battery ends it early, and then the user should learn of it.
            crate::sys::notify::request(|_| {});
        }
        if self.settings.borrow().awake_minutes != minutes {
            self.change(|s| s.awake_minutes = minutes);
            self.show_awake_wishes();
        }
        self.redraw();
    }

    /// Settings may be open while a panel changes what it shows.
    fn show_awake_wishes(&self) {
        if let Some(p) = self.prefs.borrow().as_ref() {
            p.show_awake(&self.settings.borrow());
        }
    }

    pub fn toggle_awake_display(&self) {
        // Read first: the settings must be free again when they are changed.
        let on = self.settings.borrow().awake_display;
        self.awake_with_display(!on);
    }

    /// Goes on after an update of Owl. 0: until it is switched off.
    fn resume_awake(&self, until: i64) {
        if until == 0 || until > crate::fsutil::now() {
            self.hold_awake((until > 0).then_some(until));
            self.redraw();
        }
    }

    /// Whether the display stays on too. Counts at once.
    pub fn awake_with_display(&self, on: bool) {
        self.change(|s| s.awake_display = on);
        self.show_awake_wishes();
        let until = self.awake.borrow().until();
        if let Some(until) = until {
            self.hold_awake(until);
        }
        self.redraw();
    }

    fn hold_awake(&self, until: Option<i64>) {
        let (display, limit) = {
            let s = self.settings.borrow();
            (s.awake_display, s.awake_battery)
        };
        let now = crate::fsutil::now();
        if awake::too_low(crate::sys::battery::read().as_ref(), limit) {
            self.awake.borrow_mut().stop();
            let low = format!("{limit}%");
            *self.awake_note.borrow_mut() = Some(format!(
                "The battery is below {low}, so the Mac may sleep. Connect it to power first."
            ));
            return;
        }
        let on = self.awake.borrow_mut().start(until, display, now);
        *self.awake_note.borrow_mut() =
            (!on).then(|| "macOS did not allow Owl to keep the Mac awake.".into());
        if let Some(u) = until.filter(|_| on) {
            // Off on time, also when the next reading is far away.
            later((u - now).max(0) as f64 + 0.5, || {
                if let Some(a) = app() {
                    a.watch_awake();
                }
            });
        }
    }

    /// Switches Keep Awake off when it is time or the battery is low.
    fn watch_awake(&self) {
        let limit = self.settings.borrow().awake_battery;
        let b = self.monitor.now().battery;
        let ended = self
            .awake
            .borrow_mut()
            .check(crate::fsutil::now(), b.as_ref(), limit);
        match ended {
            None => return,
            Some(Ended::Time) => {}
            Some(Ended::Battery) => {
                let low = format!("{limit}%");
                let t = format!("The battery is below {low}, so the Mac may sleep again.");
                if self.env.borrow().live {
                    crate::sys::notify::send("Owl", &i18n::tr(&t));
                }
                *self.awake_note.borrow_mut() = Some(t);
            }
        }
        self.redraw();
    }

    /// Owl is about to remove itself: nothing may be written from here on.
    pub fn leave(&self) {
        self.awake.borrow_mut().stop();
        self.leaving.set(Leaving::Now);
        *self.follower.borrow_mut() = None;
        *self.recorder.borrow_mut() = None;
        self.guard.stop();
    }

    /// It was not removed after all, so everything goes on.
    pub fn stay(&self) {
        self.leaving.set(Leaving::No);
        self.watch_new_files();
        self.sync_usage();
        self.guard.resume();
    }

    /// Its files are gone. Only the result is still shown; quitting now saves nothing.
    pub fn gone(&self) {
        self.leaving.set(Leaving::Gone);
        self.monitor.stop();
        *self.recorder.borrow_mut() = None;
        let m = self.main.borrow_mut().take();
        if let Some(m) = m {
            m.window().orderOut(None);
            m.release();
        }
    }

    fn tick(&self) {
        if self.leaving.get() != Leaving::No {
            return;
        }
        let told = {
            let Ok(d) = self.monitor.data.lock() else {
                return;
            };
            self.show_readings(&d);
            self.alerts
                .borrow_mut()
                .check(&self.settings.borrow(), &d.now)
        };
        for (_, t) in told.into_iter().filter(|_| self.env.borrow().live) {
            crate::sys::notify::send("Owl", &i18n::tr(&t));
        }
        self.watch_awake();
        // An alert that may be due needs more readings.
        self.retune();
        // The window was closed while something was still being removed.
        let idle = self.main.borrow().as_ref().is_some_and(|m| m.closed());
        if idle {
            self.closed();
        }
    }

    pub fn show(&self) -> Rc<window::Main> {
        let a = NSApplication::sharedApplication(mtm());
        a.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        let old = self.main.borrow().clone();
        let m = old.unwrap_or_else(|| {
            let m = window::Main::new();
            *self.main.borrow_mut() = Some(m.clone());
            m
        });
        m.front();
        a.activate();
        self.retune();
        m
    }

    /// Speaks another language from now on: the menus, the window, the settings and the menu bar.
    pub fn respeak(&self) {
        if flow::busy() {
            tell(
                "The language changes the next time Owl opens",
                "Owl is still removing or putting back files.",
            );
            return;
        }
        speak(&self.settings.borrow().language);
        NSApplication::sharedApplication(mtm()).setMainMenu(Some(&main_menu()));
        let old = std::mem::take(&mut *self.bar.borrow_mut());
        old.clear();
        self.apply();
        if self.main.borrow().is_some() {
            self.start_over();
        }
        let p = self.prefs.borrow_mut().take();
        if let Some(p) = p {
            p.leave();
        }
        self.preferences();
    }

    /// Builds the window again.
    pub fn start_over(&self) {
        let m = self.main.borrow_mut().take();
        if let Some(m) = m {
            m.save();
            m.window().orderOut(None);
            m.release();
        }
        self.show();
    }

    pub fn go(&self, page: &str) {
        self.show().go(page);
    }

    pub fn showing(&self, page: &str) -> bool {
        self.main
            .borrow()
            .as_ref()
            .is_some_and(|m| m.visible() && m.now() == page)
    }

    /// Takes an item out of the menu bar, and says how it comes back before it is gone.
    pub fn hide_item(&self, key: &str) {
        let s = self.settings.borrow().clone();
        // The item with everything takes all readings with it.
        let left: Vec<String> = s
            .menu_items
            .iter()
            .filter(|k| key != "owl" && *k != key && *k != "owl")
            .cloned()
            .collect();
        let last = left.is_empty();
        let ends = last
            && self.main.borrow().is_none()
            && self.prefs.borrow().is_none()
            && !s.works_unseen();
        NSApplication::sharedApplication(mtm()).activate();
        ask(
            "Hide this item from the menu bar?",
            if ends {
                "Owl then quits, since nothing of it is left to see. Open Owl again to bring the item back under Settings > Menu Bar."
            } else {
                "You can bring it back under Settings > Menu Bar."
            },
            &["Hide", "Cancel"],
            false,
            move |i| {
                if let Some(a) = app().filter(|_| i == 0) {
                    a.change(|s| s.menu_items.clone_from(&left));
                    if ends {
                        quit_unless_shown();
                    }
                }
            },
        );
    }

    /// The main window closed.
    fn closed(&self) {
        let busy = flow::busy();
        if !busy {
            let m = self.main.borrow_mut().take();
            if let Some(m) = m {
                m.release();
            }
        }
        let s = self.settings.borrow();
        let stays = !s.menu_items.is_empty() || s.works_unseen();
        let a = NSApplication::sharedApplication(mtm());
        if !stays && !busy {
            quit_unless_shown();
        } else if self.prefs.borrow().is_none() {
            a.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        }
        drop(s);
        self.retune();
        // Hands memory that is no longer needed back to macOS.
        later(1.0, || {
            // SAFETY: a plain libmalloc call; null means all zones.
            unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
        });
    }

    /// Something that changed files is done. When its windows were closed meanwhile, nothing else
    /// would notice that Owl has no reason to stay.
    fn finished(&self) {
        let shown = self.main.borrow().as_ref().is_some_and(|m| !m.closed());
        if !shown
            && !flow::busy()
            && self.prefs.borrow().is_none()
            && self.leaving.get() == Leaving::No
        {
            self.closed();
        }
    }

    /// Opens Settings at the pane with this name.
    pub fn preferences_at(&self, pane: &str) {
        self.preferences();
        if let Some(p) = self.prefs.borrow().as_ref() {
            p.select(pane);
        }
    }

    pub fn preferences(&self) {
        let a = NSApplication::sharedApplication(mtm());
        a.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        let old = self.prefs.borrow().clone();
        let p = old.unwrap_or_else(|| {
            let p = prefs::Prefs::new();
            *self.prefs.borrow_mut() = Some(p.clone());
            p
        });
        p.front();
        a.activate();
    }

    fn prefs_closed(&self) {
        self.prefs.borrow_mut().take();
        if self.main.borrow().is_none() && !self.settings.borrow().menu_items.is_empty() {
            NSApplication::sharedApplication(mtm())
                .setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        }
    }

    pub fn follow(&self, on: bool) {
        let e = self.env.borrow().clone();
        if on && !self.settings.borrow().trace {
            crate::trace::start_following(&e);
        }
        self.change(|s| s.trace = on);
        self.watch_new_files();
    }

    fn watch_new_files(&self) {
        *self.follower.borrow_mut() = None;
        if !self.settings.borrow().trace || self.leaving.get() != Leaving::No {
            return;
        }
        let e = self.env.borrow().clone();
        spawn(
            move || Arc::new(crate::trace::Follower::new(&e)).watch(),
            |w| {
                if let Some(a) = app()
                    && a.leaving.get() == Leaving::No
                {
                    *a.follower.borrow_mut() = w;
                }
            },
        );
    }

    pub fn files_changed(&self) {
        if let Some(m) = &*self.main.borrow() {
            m.stale();
        }
    }

    pub fn disk_changed(&self, ev: Vec<crate::sys::fsevents::Event>) {
        let d = self.main.borrow().as_ref().and_then(|m| m.disk());
        if let Some(d) = d {
            d.changed(ev);
        }
    }

    /// Apps dropped on the window or the Dock icon.
    pub fn open_apps(&self, v: Vec<PathBuf>) {
        let v: Vec<PathBuf> = v.into_iter().filter(|p| crate::safety::is_app(p)).collect();
        if v.is_empty() {
            tell(
                "Only apps can be dropped here",
                "Drop an app to see everything that belongs to it.",
            );
            return;
        }
        let m = self.show();
        m.go("apps");
        m.show_apps(v);
    }
}

/// Ends Owl in a moment, unless a window has opened or work has begun by then.
fn quit_unless_shown() {
    later(0.1, || {
        let shown = app().is_some_and(|a| a.main.borrow().is_some());
        if !shown && !flow::busy() {
            NSApplication::sharedApplication(mtm()).terminate(None);
        }
    });
}

unsafe extern "C" {
    fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlDelegate"]
    #[ivars = ()]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn ready(&self, _n: &NSNotification) {
            start();
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopen(&self, _a: &NSApplication, _visible: bool) -> bool {
            if let Some(a) = app() {
                a.show();
            }
            false
        }

        #[unsafe(method(applicationDidBecomeActive:))]
        fn returned(&self, _n: &NSNotification) {
            if let Some(a) = app()
                && let Some(m) = &*a.main.borrow()
            {
                m.returned();
            }
        }

        #[unsafe(method(application:openURLs:))]
        fn open(&self, _a: &NSApplication, urls: &NSArray<NSURL>) {
            let v: Vec<PathBuf> = urls
                .iter()
                .filter_map(|u| u.path())
                .map(|p| p.to_string().into())
                .collect();
            on_main(move || {
                if let Some(a) = app() {
                    a.open_apps(v);
                }
            });
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn may_quit(&self, _a: &NSApplication) -> NSApplicationTerminateReply {
            if flow::busy() {
                if let Some(a) = app() {
                    // Shows where the work was started.
                    let only_settings = a.main.borrow().is_none() && a.prefs.borrow().is_some();
                    if only_settings {
                        a.preferences();
                    } else {
                        a.show();
                    }
                }
                tell(
                    "Owl is still working",
                    "Cancel the task or wait until it is finished, then quit.",
                );
                return NSApplicationTerminateReply::TerminateCancel;
            }
            NSApplicationTerminateReply::TerminateNow
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn quitting(&self, _n: &NSNotification) {
            if let Some(a) = app() {
                if a.leaving.get() == Leaving::Gone {
                    // Leaves without saving anything, as the Close button does.
                    std::process::exit(0);
                }
                if let Some(m) = &*a.main.borrow() {
                    m.save();
                }
                a.awake.borrow_mut().stop();
                a.monitor.stop();
                // Saves how far it has followed and flushes recorded usage.
                *a.follower.borrow_mut() = None;
                *a.recorder.borrow_mut() = None;
                a.guard.stop();
                a.note(What::Quit);
                update::quitting();
            }
        }

        #[unsafe(method(applicationSupportsSecureRestorableState:))]
        fn secure(&self, _a: &NSApplication) -> bool {
            true
        }
    }
);

/// macOS says in the launch event whether it opened the app at login.
fn opened_at_login() -> bool {
    const PROPERTY: u32 = u32::from_be_bytes(*b"prdt");
    const LOGIN: u32 = u32::from_be_bytes(*b"lgit");
    let e = NSAppleEventManager::sharedAppleEventManager().currentAppleEvent();
    // SAFETY: a getter that takes a four-character code; the crate hides it behind another framework.
    let d: Option<Retained<NSAppleEventDescriptor>> =
        e.and_then(|e| unsafe { msg_send![&*e, paramDescriptorForKeyword: PROPERTY] });
    d.is_some_and(|d| d.enumCodeValue() == LOGIN)
}

fn start() {
    let e = Env::current();
    let after = crate::selfupdate::arrived(&e);
    let s = Settings::load(&e);
    let monitor = Monitor::start(&e, |_| {
        on_main(|| {
            if let Some(a) = app() {
                a.tick();
            }
        });
    });
    let a = Rc::new(App {
        env: RefCell::new(e.clone()),
        settings: RefCell::new(s.clone()),
        monitor,
        alerts: RefCell::default(),
        awake: RefCell::default(),
        awake_note: RefCell::default(),
        main: RefCell::default(),
        prefs: RefCell::default(),
        bar: RefCell::default(),
        follower: RefCell::default(),
        recorder: RefCell::default(),
        guard: Default::default(),
        leaving: Cell::new(Leaving::No),
        update: Default::default(),
    });
    APP.with(|c| c.set(a.clone())).ok();
    NSApplication::sharedApplication(mtm()).setMainMenu(Some(&main_menu()));
    a.apply();
    a.watch_new_files();
    install_workspace_triggers();
    let quiet = opened_at_login() || after.as_ref().is_some_and(|a| a.quiet);
    if quiet && !s.menu_items.is_empty() {
        NSApplication::sharedApplication(mtm())
            .setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    } else {
        a.show();
        if !s.welcomed {
            welcome::first();
        }
    }
    if let Some(until) = after.as_ref().and_then(|a| a.awake) {
        a.resume_awake(until);
    }
    update::start(after, !quiet && s.welcomed);
    regular::start();
    spawn(
        move || crate::journal::all(&e).into_iter().find(|o| o.unsettled()),
        |v| {
            // An interrupted removal asks its own question, which says the same.
            let asked = v.is_some();
            guard::start(move |ended| {
                if let Some(n) = ended.filter(|_| !asked) {
                    guard::mention(n);
                }
            });
            if let Some(o) = v {
                let text = "Check interrupted operations and reveal partially erased files? Review the results in History.";
                ask(
                    &format!("\"{}\" was interrupted", o.head.title),
                    text,
                    &["Check History", "Later"],
                    false,
                    |i| {
                        if i == 0 {
                            let e = env();
                            spawn(
                                move || crate::journal::recover(&e),
                                |_| {
                                    if let Some(a) = app() {
                                        a.go("history");
                                    }
                                },
                            );
                        }
                    },
                );
            }
        },
    );
    #[cfg(debug_assertions)]
    drive::start();
}

fn submenu(bar: &NSMenu, title: &str, items: &[Retained<NSMenuItem>]) -> Retained<NSMenu> {
    let m = NSMenu::initWithTitle(NSMenu::alloc(mtm()), &ns(&i18n::tr(title)));
    items.iter().for_each(|i| m.addItem(i));
    let i = NSMenuItem::new(mtm());
    i.setTitle(&ns(&i18n::tr(title)));
    i.setSubmenu(Some(&m));
    bar.addItem(&i);
    m
}

fn on_window(f: impl Fn(&Rc<window::Main>) + 'static) -> impl Fn() + 'static {
    move || {
        let m = app().and_then(|a| a.main.borrow().clone());
        if let Some(m) = m {
            f(&m);
        }
    }
}

fn if_window(f: impl Fn(&Rc<window::Main>) -> bool + 'static) -> Option<Box<dyn Fn() -> bool>> {
    Some(Box::new(move || {
        app()
            .and_then(|a| a.main.borrow().clone())
            .is_some_and(|m| m.visible() && f(&m))
    }))
}

fn main_menu() -> Retained<NSMenu> {
    let a = NSApplication::sharedApplication(mtm());
    let bar = NSMenu::new(mtm());
    let sep = separator_item;
    let services = NSMenu::new(mtm());
    let si = NSMenuItem::new(mtm());
    si.setTitle(&ns(&i18n::tr("Services")));
    si.setSubmenu(Some(&services));
    a.setServicesMenu(Some(&services));
    let alt = |i: Retained<NSMenuItem>, m: NSEventModifierFlags| {
        i.setKeyEquivalentModifierMask(m);
        i
    };
    use NSEventModifierFlags as M;
    submenu(
        &bar,
        "Owl",
        &[
            standard_item("About Owl", sel!(orderFrontStandardAboutPanel:), ""),
            item_if(
                "Check for Updates…",
                "",
                || update::check(true),
                Some(Box::new(|| crate::selfupdate::usable(&env()))),
            ),
            sep(),
            menu_item("Settings…", ",", || {
                if let Some(a) = app() {
                    a.preferences();
                }
            }),
            sep(),
            si,
            sep(),
            standard_item("Hide Owl", sel!(hide:), "h"),
            alt(
                standard_item("Hide Others", sel!(hideOtherApplications:), "h"),
                M::Command | M::Option,
            ),
            standard_item("Show All", sel!(unhideAllApplications:), ""),
            sep(),
            standard_item("Quit Owl", sel!(terminate:), "q"),
        ],
    );
    submenu(
        &bar,
        "File",
        &[
            menu_item("Uninstall App…", "o", || {
                if let Some(a) = app() {
                    a.show();
                }
                choose(
                    "Choose",
                    "Choose an app to see everything that belongs to it.",
                    true,
                    true,
                    |v| {
                        if let Some(a) = app() {
                            a.open_apps(v);
                        }
                    },
                );
            }),
            sep(),
            item_if(
                "Quick Look",
                "y",
                quick_look,
                if_window(|m| !m.paths().is_empty()),
            ),
            item_if(
                "Show in Finder",
                "\r",
                on_window(|m| m.paths().iter().take(10).for_each(|p| reveal(p))),
                if_window(|m| !m.paths().is_empty()),
            ),
            sep(),
            standard_item("Close Window", sel!(performClose:), "w"),
        ],
    );
    submenu(
        &bar,
        "Edit",
        &[
            standard_item("Undo", sel!(undo:), "z"),
            alt(
                standard_item("Redo", sel!(redo:), "z"),
                M::Command | M::Shift,
            ),
            sep(),
            standard_item("Cut", sel!(cut:), "x"),
            standard_item("Copy", sel!(copy:), "c"),
            standard_item("Paste", sel!(paste:), "v"),
            standard_item("Select All", sel!(selectAll:), "a"),
            sep(),
            item_if("Find…", "f", on_window(|m| m.find()), if_window(|_| true)),
        ],
    );
    let mut view: Vec<Retained<NSMenuItem>> = window::PAGES
        .iter()
        .enumerate()
        .map(|(n, p)| {
            let id = p.id;
            let key = if n < 9 {
                (n + 1).to_string()
            } else {
                String::new()
            };
            with_symbol(
                menu_item(p.title, &key, move || {
                    if let Some(a) = app() {
                        a.go(id);
                    }
                }),
                p.symbol,
            )
        })
        .collect();
    view.extend([
        sep(),
        item_if(
            "Look Again",
            "r",
            on_window(|m| m.refresh()),
            if_window(|m| m.refreshes()),
        ),
        alt(
            standard_item("Show or Hide Sidebar", sel!(toggleSidebar:), "s"),
            M::Command | M::Control,
        ),
        alt(
            standard_item("Enter Full Screen", sel!(toggleFullScreen:), "f"),
            M::Command | M::Control,
        ),
    ]);
    submenu(&bar, "View", &view);
    let w = submenu(
        &bar,
        "Window",
        &[
            standard_item("Minimize", sel!(performMiniaturize:), "m"),
            standard_item("Zoom", sel!(performZoom:), ""),
            sep(),
            alt(
                menu_item("Owl", "0", || {
                    if let Some(a) = app() {
                        a.show();
                    }
                }),
                M::Command,
            ),
            sep(),
            standard_item("Bring All to Front", sel!(arrangeInFront:), ""),
        ],
    );
    a.setWindowsMenu(Some(&w));
    let h = submenu(
        &bar,
        "Help",
        &[
            menu_item("How Owl Keeps Your Files Safe", "", welcome::safety),
            menu_item("Allow Full Disk Access…", "", welcome::show),
            sep(),
            menu_item("Report a Problem…", "", report::problem),
            menu_item("Suggest an Idea…", "", report::idea),
        ],
    );
    a.setHelpMenu(Some(&h));
    bar
}

/// Takes the language from the setting, or from macOS.
fn speak(setting: &str) {
    let mac: Vec<String> = NSLocale::preferredLanguages()
        .iter()
        .map(|l| l.to_string())
        .collect();
    let l = i18n::pick(setting, &mac);
    i18n::set(l);
    i18n::share(l);
}

/// Panels that belong to macOS follow Owl's language. Like an argument of the program, this is in
/// force for this run only and is never written anywhere.
fn own_look(language: &str) {
    if language == "system" {
        return;
    }
    let d = NSUserDefaults::standardUserDefaults();
    // SAFETY: a Foundation constant.
    let name = unsafe { NSArgumentDomain };
    let all = NSMutableDictionary::<NSString, AnyObject>::new();
    all.addEntriesFromDictionary(&d.volatileDomainForName(name));
    let l = NSArray::from_retained_slice(&[ns(if i18n::is_vi() { "vi" } else { "en" })]);
    all.insert(&*ns("AppleLanguages"), l.as_ref());
    // SAFETY: a dictionary of property list values.
    unsafe { d.setVolatileDomain_forName(&all, name) };
}

pub fn run() -> u8 {
    let Some(m) = objc2::MainThreadMarker::new() else {
        return 1;
    };
    // Owl restores its own window. Without this macOS would keep a second copy in ~/Library and,
    // after a crash, ask whether to use it. These defaults live in memory only.
    let yes: Retained<AnyObject> = Retained::into_super(Retained::into_super(
        Retained::into_super(NSNumber::new_bool(true)),
    ));
    let no: Retained<AnyObject> = Retained::into_super(Retained::into_super(Retained::into_super(
        NSNumber::new_bool(false),
    )));
    let d = NSDictionary::from_retained_objects(
        &[
            &*ns("ApplePersistenceIgnoreState"),
            &*ns("NSQuitAlwaysKeepsWindows"),
        ],
        &[yes, no],
    );
    // SAFETY: a dictionary of strings and numbers, as documented.
    unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&d) };
    let e = Env::current();
    crate::log::start(&e.data);
    let first = Settings::load(&e);
    speak(&first.language);
    own_look(&first.language);
    let a = NSApplication::sharedApplication(m);
    let d = Delegate::alloc(m).set_ivars(());
    // SAFETY: plain init of NSObject; the delegate lives until the app ends.
    let d: Retained<Delegate> = unsafe { msg_send![super(d), init] };
    a.setDelegate(Some(ProtocolObject::from_ref(&*d)));
    let _: &AnyObject = &d;
    a.run();
    0
}

/// Readings are taken at the moment another app comes to the front or the Mac sleeps, so that
/// use is counted for the right state.
fn install_workspace_triggers() {
    let ws = NSWorkspace::sharedWorkspace();
    let nc = ws.notificationCenter();
    let names = [
        "NSWorkspaceDidActivateApplicationNotification",
        "NSWorkspaceDidHideApplicationNotification",
        "NSWorkspaceDidUnhideApplicationNotification",
        "NSWorkspaceDidLaunchApplicationNotification",
        "NSWorkspaceDidTerminateApplicationNotification",
        "NSWorkspaceScreensDidSleepNotification",
        "NSWorkspaceScreensDidWakeNotification",
        "NSWorkspaceWillSleepNotification",
        "NSWorkspaceDidWakeNotification",
        "NSWorkspaceSessionDidResignActiveNotification",
        "NSWorkspaceSessionDidBecomeActiveNotification",
    ];
    let block = block2::RcBlock::new(|n: std::ptr::NonNull<NSNotification>| {
        // SAFETY: a live notification for the time of the call.
        let name = unsafe { n.as_ref() }.name().to_string();
        if let Some(a) = app() {
            // At once: the Mac may sleep before anything that waits its turn.
            match name.trim_start_matches("NSWorkspace") {
                "WillSleepNotification" => a.note(What::Sleep),
                "DidWakeNotification" => {
                    a.note(What::Wake);
                    // Its time may have run out while the Mac slept.
                    a.watch_awake();
                }
                "SessionDidResignActiveNotification" => a.guard.set_here(false),
                "SessionDidBecomeActiveNotification" => a.guard.set_here(true),
                _ => (),
            }
        }
        on_main(|| {
            if let Some(a) = app() {
                a.wake_usage();
            }
        });
    });
    for name in names {
        // SAFETY: block handles notifications on main queue; observer token lives for app lifetime.
        let tok = unsafe {
            nc.addObserverForName_object_queue_usingBlock(
                Some(&ns(name)),
                None,
                Some(&NSOperationQueue::mainQueue()),
                &block,
            )
        };
        std::mem::forget(tok);
    }
}
