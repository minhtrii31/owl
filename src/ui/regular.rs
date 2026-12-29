//! Scheduled cleaning while Owl is open.
use super::kit::*;
use super::{Leaving, app, env, flow};
use crate::fsutil::{self, Ctl, human};
use crate::i18n::tr;
use crate::ops::Report;
use crate::schedule::{self, State};
use crate::settings::Settings;
use objc2::rc::{Retained, Weak};
use objc2_app_kit::NSTextField;
use std::cell::RefCell;

thread_local! {
    /// The line in Settings, while it is there.
    static LINE: RefCell<Weak<NSTextField>> = RefCell::default();
}

pub fn start() {
    // Not in the first moments, when macOS and the user are busy opening things.
    later(120.0, look);
    timer(300.0, true, look);
}

/// Cleans when it is time and nothing speaks against it.
pub fn look() {
    let Some(a) = app() else { return };
    // The list on the page Clean would change under the user's hands.
    if a.leaving.get() != Leaving::No || flow::busy() || a.showing("clean") {
        return;
    }
    let e = env();
    if !schedule::due(&e, fsutil::now()) {
        return;
    }
    flow::change(move || schedule::run(&e, &Ctl::default()), done);
}

fn done(r: Option<Report>) {
    refresh();
    if let Some(r) = &r {
        crate::log::ended(r);
    }
    let Some(r) = r.filter(|r| r.done > 0) else {
        return;
    };
    flow::changed();
    if env().live {
        let what = fsutil::count(r.done, "item");
        let text = format!(
            "Scheduled cleaning moved {what} ({}) to the Trash. History can put them back.",
            human(r.bytes)
        );
        crate::sys::notify::send("Owl", &tr(&text));
    }
}

/// The line about the last and the next time.
pub fn line() -> Retained<NSTextField> {
    let l = label("", Style::Small);
    LINE.with(|w| *w.borrow_mut() = Weak::from_retained(&l));
    refresh();
    l
}

pub fn refresh() {
    let Some(l) = LINE.with(|w| w.borrow().load()) else {
        return;
    };
    let (e, now) = (env(), fsutil::now());
    let (s, st) = (Settings::load(&e), State::load(&e));
    let next = schedule::next(&s, &st, now).map(|t| format!("Next time: {}", when(t.max(now))));
    let last = st.last.map(|l| {
        if l.items == 0 {
            format!("Last time: {}, nothing to clean", when(l.at))
        } else {
            format!("Last time: {}, {}", when(l.at), human(l.bytes))
        }
    });
    let v: Vec<String> = [last, next].into_iter().flatten().map(|t| tr(&t)).collect();
    l.setHidden(v.is_empty());
    set(&l, &v.join("  ·  "));
}
