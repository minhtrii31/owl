//! The panel for the Touch Bar: a fixed brightness, and help when the bar is black or stuck.
use super::kit::*;
use super::prefs::{field, switch};
use super::{app, env, flow};
use crate::guard::{Effect, Say};
use crate::settings::Settings;
use crate::{guardian, maintenance};
use objc2::MainThreadOnly;
use objc2::rc::{Retained, Weak};
use objc2_app_kit::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const TIMES: &[u32] = &[10, 20, 30, 40, 50];
const WIDTH: f64 = 468.0;

/// What changes while the panel is open.
struct Open {
    on: Weak<NSSwitch>,
    slider: Weak<NSSlider>,
    percent: Weak<NSTextField>,
    idle: Weak<NSPopUpButton>,
    effect: Weak<NSPopUpButton>,
    preview: Weak<NSButton>,
    state: Weak<NSTextField>,
    /// The level under the finger, before it is saved.
    level: Cell<u32>,
    moved: Cell<u64>,
}

thread_local! {
    static OPEN: RefCell<Option<Rc<Open>>> = const { RefCell::new(None) };
    /// The row in Maintenance, away on Macs without a Touch Bar.
    static ROW: RefCell<Option<Weak<NSView>>> = const { RefCell::new(None) };
}

fn settings() -> Settings {
    app()
        .map(|a| a.settings.borrow().clone())
        .unwrap_or_default()
}

fn change(f: impl FnOnce(&mut Settings)) {
    if let Some(a) = app() {
        a.change(f);
    }
    refresh();
}

/// The row that opens the panel.
pub fn row_in(v: &NSView) {
    ROW.set(Some(Weak::new(v)));
    refresh();
}

/// Shows the current state wherever it is visible. True when the panel is open.
pub fn refresh() -> bool {
    let Some(a) = app() else { return false };
    let usable = a.guard.usable.get();
    ROW.with_borrow(|r| {
        if let Some(v) = r.as_ref().and_then(Weak::load) {
            v.setHidden(!usable);
        }
    });
    let Some(o) = OPEN.with_borrow(Clone::clone) else {
        return false;
    };
    let Some(on) = o.on.load().filter(|s| s.window().is_some()) else {
        OPEN.set(None);
        return false;
    };
    let s = settings();
    on.setState(if s.touch_bar {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
    if let Some(l) = o.slider.load() {
        l.setIntegerValue(s.touch_bar_level.min(100) as isize);
        l.setEnabled(s.touch_bar);
    }
    if let Some(p) = o.percent.load() {
        set_name(&p, &format!("{}%", s.touch_bar_level.min(100)));
    }
    if let Some(p) = o.idle.load() {
        p.selectItemAtIndex(time_index(&s) as isize);
        p.setEnabled(s.touch_bar);
    }
    if let Some(p) = o.effect.load() {
        p.selectItemAtIndex(effect_index(&s) as isize);
        p.setEnabled(s.touch_bar);
    }
    if let Some(p) = o.preview.load() {
        p.setEnabled(s.touch_bar_level > 0);
    }
    if let Some(l) = o.state.load() {
        let text = if a.guard.busy.get() {
            "Another copy of Owl controls the Touch Bar right now."
        } else {
            guardian::WHY
                .iter()
                .find(|w| w.0 == s.touch_bar_stopped)
                .map_or("", |w| w.1)
        };
        set(&l, text);
        l.setHidden(text.is_empty());
    }
    true
}

fn time_index(s: &Settings) -> usize {
    TIMES
        .iter()
        .position(|t| *t >= s.touch_bar_off_after)
        .unwrap_or(TIMES.len() - 1)
}

fn effect_index(s: &Settings) -> usize {
    let now = Effect::of(&s.touch_bar_effect);
    Effect::ALL.iter().position(|e| e.1 == now).unwrap_or(1)
}

/// The bar follows the finger at once. What was chosen is saved when it rests.
fn slide(level: u32) {
    let (Some(a), Some(o)) = (app(), OPEN.with_borrow(Clone::clone)) else {
        return;
    };
    if o.level.replace(level) == level {
        return;
    }
    if let Some(p) = o.percent.load() {
        set_name(&p, &format!("{level}%"));
    }
    a.guard.say(&Say::Set(crate::guard::Wish {
        level,
        ..settings().touch_bar_wish()
    }));
    let turn = o.moved.get() + 1;
    o.moved.set(turn);
    later(0.4, move || {
        if o.moved.get() == turn {
            save_level();
        }
    });
}

fn save_level() {
    let Some(o) = OPEN.with_borrow(Clone::clone) else {
        return;
    };
    let level = o.level.get();
    if settings().touch_bar_level != level {
        change(|s| s.touch_bar_level = level);
    }
}

fn close(win: &Weak<NSWindow>) {
    save_level();
    OPEN.set(None);
    if let Some(w) = win.load()
        && let Some(p) = w.sheetParent()
    {
        p.endSheet(&w);
    }
}

pub fn open() {
    let Some(parent) = app().and_then(|a| a.front_window()) else {
        return;
    };
    let s = settings();
    // SAFETY: the designated initializer of NSWindow.
    let win = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm()),
            rect(0.0, 0.0, 520.0, 400.0),
            NSWindowStyleMask::Titled,
            NSBackingStoreType::Buffered,
            true,
        )
    };
    // SAFETY: held until the sheet ends.
    unsafe { win.setReleasedWhenClosed(false) };
    let me = Weak::from_retained(&win);

    let on = switch("Fixed Brightness", s.touch_bar, |on, _| {
        change(|s| {
            s.touch_bar = on;
            s.touch_bar_stopped.clear();
        });
    });
    let level = slider(0.0, 100.0, "Brightness", |v| slide(v.round() as u32));
    width(&level, 190.0);
    let percent = label("", Style::Body);
    percent.setFont(Some(&digits(13.0)));
    percent.setAlignment(NSTextAlignment::Right);
    width(&percent, 44.0);
    let idle = popup(
        &TIMES
            .iter()
            .map(|t| format!("After {t} seconds"))
            .collect::<Vec<_>>()
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        time_index(&s),
        "Off When Idle",
        |i| change(|s| s.touch_bar_off_after = TIMES[i.min(TIMES.len() - 1)]),
    );
    let effect = popup(
        &["At once", "Softly", "Fade out"],
        effect_index(&s),
        "When Switching Off",
        |i| change(|s| s.touch_bar_effect = Effect::ALL[i.min(2)].0.into()),
    );
    let preview = button("Preview", || {
        if let Some(a) = app() {
            a.guard.say(&Say::Preview);
        }
    });
    let state = para("", Style::Small, WIDTH);
    state.setTextColor(Some(&NSColor::systemOrangeColor()));
    let w = me.clone();
    let restart = button("Restart…", move || {
        close(&w);
        relight();
    });
    let back = button("Back to macOS Default", || {
        let d = Settings::default();
        change(|s| {
            s.touch_bar = d.touch_bar;
            s.touch_bar_level = d.touch_bar_level;
            s.touch_bar_off_after = d.touch_bar_off_after;
            s.touch_bar_effect = d.touch_bar_effect;
            s.touch_bar_stopped.clear();
        });
        if let Some(o) = OPEN.with_borrow(Clone::clone) {
            o.level.set(d.touch_bar_level);
        }
    });
    let done = main_button("Done", move || close(&me));

    let title = label("Touch Bar", Style::Title);
    let about = para(
        "For MacBook Pro with Touch Bar. macOS dims the bar before it switches it off, and has no setting for this.",
        Style::Small,
        WIDTH,
    );
    let advice = para(
        "60% or more is suggested if the bar flickers. Brighter wears the bar and uses the battery faster, and may be glaring in the dark. At 0% the bar is off, with the volume and brightness keys on it.",
        Style::Small,
        WIDTH,
    );
    let bottom = row(&[&back, &spacer(), &done], 8.0);
    width(&bottom, WIDTH);
    let col = column(
        &[
            &title,
            &about,
            &state,
            &line(),
            &field(
                "Fixed Brightness",
                "The bar stays at this brightness or is off. It is never dimmed.",
                &on,
            ),
            &field("Brightness", "", &row(&[&level, &percent], 8.0)),
            &advice,
            &field("Off When Idle", "", &idle),
            &field(
                "When Switching Off",
                "It is always lit again at once.",
                &row(&[&preview, &effect], 8.0),
            ),
            &line(),
            &field(
                "Restart Touch Bar",
                "Try this when the bar is black or stuck. It does not always help.",
                &restart,
            ),
            &line(),
            &bottom,
        ],
        12.0,
    );
    let v = NSView::new(mtm());
    fill(&col, &v, [24.0, 26.0, 22.0, 26.0]);
    win.setContentView(Some(&v));
    OPEN.set(Some(Rc::new(Open {
        on: Weak::from_retained(&on),
        slider: Weak::from_retained(&level),
        percent: Weak::from_retained(&percent),
        idle: Weak::from_retained(&idle),
        effect: Weak::from_retained(&effect),
        preview: Weak::from_retained(&preview),
        state: Weak::from_retained(&state),
        level: Cell::new(s.touch_bar_level),
        moved: Cell::new(0),
    })));
    refresh();
    v.layoutSubtreeIfNeeded();
    win.setContentSize(v.fittingSize());
    win.setPreventsApplicationTerminationWhenModal(false);
    parent.beginSheet_completionHandler(&win, None);
}

/// First without a password: often it is enough that the bar is lit once.
fn relight() {
    let Some(a) = app() else { return };
    a.guard.relight(|lit| {
        ask(
            "Does the Touch Bar work again?",
            if lit {
                "Owl lit it and gave it back to macOS. If it is still black or stuck, Owl can restart the two parts of macOS that run it. Needs an administrator."
            } else {
                "Owl could not light it. It can restart the two parts of macOS that run it. Needs an administrator."
            },
            &["Restart Its Services", "Close"],
            false,
            |i| {
                if i == 0 {
                    restart();
                }
            },
        );
    });
}

fn restart() {
    let e = env();
    flow::change(
        move || maintenance::restart_touch_bar(&e),
        |r| match r {
            Ok(()) => tell(
                "The Touch Bar was restarted",
                "If it is still black or stuck, let the Mac sleep for about a minute and open it again. If that does not help either, restart the Mac.",
            ),
            Err(w) => tell("The Touch Bar was not restarted", &w),
        },
    );
}

/// The icon, the words and the button for the page Maintenance.
pub fn entry() -> Retained<NSStackView> {
    let icon = mark("rectangle.and.hand.point.up.left", 20.0);
    width(&icon, 32.0);
    let words = column(
        &[
            &label("Touch Bar", Style::Head),
            &para(
                "For MacBook Pro with Touch Bar: the bar flickers when it is dimmed, or it is black or stuck.",
                Style::Small,
                460.0,
            ),
            &para(
                "Keeps the bar at a brightness you choose, or restarts it.",
                Style::Small,
                460.0,
            ),
        ],
        3.0,
    );
    let b = button("Open…", open);
    b.setAccessibilityIdentifier(Some(&ns("touch bar")));
    row(&[&icon, &words, &spacer(), &b], 12.0)
}
