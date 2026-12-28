//! What opens below a menu bar item: first whether the Mac is well, then the figures, then who
//! uses the most. Everything that can be seen can be clicked for more.
use super::cards::{Card, Kind};
use super::kit::*;
use super::{app, env, mac};
use crate::fsutil::{human, human_mem};
use crate::health::{self, Glance};
use crate::i18n::tr;
use crate::monitor::{self, Group, Shared, Snap};
use crate::settings::MENU_ITEMS;
use crate::sys::host::{self, Pressure};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

const WIDTH: f64 = 340.0;
const EDGE: f64 = 14.0;
/// Inside a group, and between groups.
const GAP: f64 = 8.0;
const GROUP: f64 = 14.0;
/// From the edge of a plate to what is on it. Lines without a plate keep it, so all symbols stand
/// below each other.
const INSET: f64 = 12.0;
/// Clear room around the glass for its shadow, which the window would cut off at its edges. Above
/// it is only the gap to the menu bar, so that nothing lies over the item.
pub const ROOM: f64 = 32.0;
pub const ABOVE: f64 = 6.0;
/// Apps listed. The number stays the same, so nothing moves while it is read.
const TOP: usize = 3;

define_class!(
    /// A borderless panel that can still take the keyboard.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlPane"]
    pub struct Pane;

    impl Pane {
        #[unsafe(method(canBecomeKeyWindow))]
        fn key(&self) -> bool {
            true
        }

        /// Escape.
        #[unsafe(method(cancelOperation:))]
        fn escape(&self, _s: Option<&AnyObject>) {
            super::menubar::dismiss();
        }

        /// Arrows go from one thing to the next, as in a menu, and Return opens it. Tab does that
        /// only for people who turned on keyboard navigation in macOS.
        #[unsafe(method(keyDown:))]
        fn typed(&self, e: &NSEvent) {
            let way = match e.keyCode() {
                123 => (-1.0, 0.0),
                124 => (1.0, 0.0),
                125 => (0.0, -1.0),
                126 => (0.0, 1.0),
                36 | 76 => {
                    if let Some(b) = self.focus() {
                        // SAFETY: no sender is needed.
                        unsafe { b.performClick(None) };
                    }
                    return;
                }
                // SAFETY: calling the overridden method.
                _ => return unsafe { msg_send![super(self), keyDown: e] },
            };
            self.step(way);
        }

        /// The shortcuts every Mac app has. Owl's menus are away while its window is closed.
        #[unsafe(method(performKeyEquivalent:))]
        fn shortcut(&self, e: &NSEvent) -> objc2::runtime::Bool {
            if self.took(e) {
                return true.into();
            }
            // SAFETY: calling the overridden method.
            unsafe { msg_send![super(self), performKeyEquivalent: e] }
        }
    }
);

impl Pane {
    fn took(&self, e: &NSEvent) -> bool {
        use NSEventModifierFlags as M;
        let with = e.modifierFlags() & (M::Command | M::Shift | M::Option | M::Control);
        if with != M::Command {
            return false;
        }
        match e
            .charactersIgnoringModifiers()
            .map(|c| c.to_string())
            .as_deref()
        {
            Some("w") => super::menubar::dismiss(),
            Some(",") => then(settings),
            Some("q") => then(quit_owl),
            _ => return false,
        }
        true
    }

    fn focus(&self) -> Option<Retained<NSButton>> {
        self.firstResponder()?.downcast::<NSButton>().ok()
    }

    /// To the nearest button in this direction. Without one, everything stays as it is.
    fn step(&self, (dx, dy): (f64, f64)) {
        let Some(root) = self.contentView() else {
            return;
        };
        let mut all = vec![];
        buttons(&root, &mut all);
        let at = |b: &NSButton| {
            let r = b.convertRect_toView(b.bounds(), None);
            (
                r.origin.x + r.size.width / 2.0,
                r.origin.y + r.size.height / 2.0,
                r.origin.x,
                r.origin.x + r.size.width,
            )
        };
        let next = match self.focus() {
            None => all.iter().max_by(|a, b| {
                (at(a).1, -at(a).0)
                    .partial_cmp(&(at(b).1, -at(b).0))
                    .unwrap_or(std::cmp::Ordering::Equal)
            }),
            Some(now) => {
                let c = at(&now);
                all.iter()
                    .filter(|b| ***b != *now)
                    .filter_map(|b| {
                        let p = at(b);
                        let ahead = (p.0 - c.0) * dx + (p.1 - c.1) * dy;
                        // Beside: only what shares the row. Above and below: the nearest row counts first.
                        let off = if dx == 0.0 {
                            (c.0.clamp(p.2, p.3) - c.0).abs() * 0.1
                        } else {
                            (p.1 - c.1).abs() * 100.0
                        };
                        (ahead > 2.0 && (dx == 0.0 || (p.1 - c.1).abs() < 14.0))
                            .then_some((ahead + off, b))
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|x| x.1)
            }
        };
        if let Some(b) = next {
            self.makeFirstResponder(Some(b));
        }
    }
}

fn buttons(v: &NSView, out: &mut Vec<Retained<NSButton>>) {
    if v.isHidden() {
        return;
    }
    if let Some(b) = v.downcast_ref::<NSButton>() {
        if b.isEnabled() {
            out.push(retain(b));
        }
        return;
    }
    v.subviews().iter().for_each(|s| buttons(&s, out));
}

/// Closes the panel, then does what was chosen, as a menu does.
fn then(f: impl Fn() + 'static) {
    later(0.0, move || {
        super::menubar::dismiss();
        f();
    });
}

fn settings() {
    if let Some(a) = app() {
        a.preferences();
        // It was opened from the menu bar, so that is what it is about.
        if let Some(p) = a.prefs.borrow().as_ref() {
            p.tabs.setSelectedTabViewItemIndex(1);
        }
    }
}

fn quit_owl() {
    NSApplication::sharedApplication(mtm()).terminate(None);
}

/// Shows the details of one reading, or everything again, without leaving the menu bar.
fn detail(k: Kind) -> impl Fn() + 'static {
    move || {
        later(0.0, move || super::menubar::turn(Some(k)));
    }
}

fn page(id: &'static str) -> impl Fn() + 'static {
    move || {
        then(move || {
            if let Some(a) = app() {
                a.go(id);
            }
        });
    }
}

// ---- something to click ----

#[derive(Default)]
pub struct Touch {
    /// Has a background of its own, not only under the pointer.
    plate: Cell<bool>,
    over: Cell<bool>,
}

define_class!(
    /// A whole area that acts as one button: it lights up under the pointer and darkens when pressed.
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlTap"]
    #[ivars = Touch]
    pub struct Tap;

    impl Tap {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _r: NSRect) {
            let s = self.ivars();
            let alpha = if self.isHighlighted() {
                0.18
            } else if s.over.get() {
                0.11
            } else if s.plate.get() {
                0.055
            } else {
                return;
            };
            NSColor::labelColor().colorWithAlphaComponent(alpha).setFill();
            self.shape().fill();
        }

        #[unsafe(method(mouseEntered:))]
        fn enter(&self, _e: &NSEvent) {
            self.ivars().over.set(true);
            self.redraw();
        }

        #[unsafe(method(mouseExited:))]
        fn exit(&self, _e: &NSEvent) {
            self.ivars().over.set(false);
            self.redraw();
        }

        /// The texts inside are part of the button.
        #[unsafe(method_id(hitTest:))]
        fn hit(&self, p: NSPoint) -> Option<Retained<NSView>> {
            // SAFETY: calling the overridden method.
            let v: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: p] };
            v.map(|_| retain(self).into_super().into_super().into_super())
        }

        #[unsafe(method(drawFocusRingMask))]
        fn ring(&self) {
            self.shape().fill();
        }

        #[unsafe(method(focusRingMaskBounds))]
        fn ring_at(&self) -> NSRect {
            self.bounds()
        }

        #[unsafe(method(intrinsicContentSize))]
        fn natural(&self) -> NSSize {
            // SAFETY: an AppKit constant. What is inside decides.
            let none = unsafe { NSViewNoIntrinsicMetric };
            size(none, none)
        }
    }
);

impl Tap {
    pub fn new(name: &str, plate: bool, f: impl Fn() + 'static) -> Retained<Self> {
        let t = Self::alloc(mtm()).set_ivars(Touch {
            plate: Cell::new(plate),
            ..Default::default()
        });
        // SAFETY: plain init of a view.
        let t: Retained<Self> =
            unsafe { msg_send![super(t), initWithFrame: rect(0.0, 0.0, 100.0, 28.0)] };
        t.setTitle(&ns(""));
        t.setBordered(false);
        t.setAccessibilityIdentifier(Some(&ns(name)));
        // SAFETY: the area belongs to the view, which is its owner and outlives it.
        unsafe {
            let a = NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::ActiveAlways
                    | NSTrackingAreaOptions::InVisibleRect,
                Some(&t),
                None,
            );
            t.addTrackingArea(&a);
        }
        on(&t, f);
        t
    }

    fn redraw(&self) {
        let v: &NSView = self;
        v.setNeedsDisplay(true);
    }

    fn shape(&self) -> Retained<NSBezierPath> {
        let r = if self.ivars().plate.get() { 12.0 } else { 8.0 };
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(self.bounds(), r, r)
    }

    fn touched(&self) -> bool {
        self.ivars().over.get() || self.isHighlighted()
    }
}

#[derive(Default)]
pub struct Level {
    part: Cell<f64>,
    warn: Cell<bool>,
}

define_class!(
    /// A thin bar: how much of it is taken.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlMeter"]
    #[ivars = Level]
    pub struct Meter;

    impl Meter {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _r: NSRect) {
            let b = self.bounds().size;
            let bar = |w: f64| {
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(0.0, 0.0, w, b.height), b.height / 2.0, b.height / 2.0).fill();
            };
            NSColor::labelColor().colorWithAlphaComponent(0.14).setFill();
            bar(b.width);
            if self.ivars().warn.get() {
                NSColor::systemOrangeColor().setFill();
            } else {
                NSColor::controlAccentColor().setFill();
            }
            bar((b.width * self.ivars().part.get().clamp(0.0, 1.0)).max(b.height));
        }
    }
);

fn meter() -> Retained<Meter> {
    let t = Meter::alloc(mtm()).set_ivars(Level::default());
    // SAFETY: plain init of a view.
    let t: Retained<Meter> =
        unsafe { msg_send![super(t), initWithFrame: rect(0.0, 0.0, 100.0, 5.0)] };
    height(&t, 5.0);
    t
}

/// Text on glass. Gray is hard to read there, so it is only a little lighter.
pub fn faint(l: &NSTextField) {
    l.setTextColor(Some(&NSColor::labelColor()));
    // A colour made lighter would no longer follow light and dark.
    l.setAlphaValue(0.8);
}

/// A symbol on glass. It has the colour of the text, as in Control Center: the accent colour would
/// vanish over a wallpaper like it.
pub fn glyph(name: &str, points: f64) -> Retained<NSImageView> {
    let v = mark(name, points);
    v.setContentTintColor(Some(&NSColor::labelColor()));
    v
}

// ---- the parts ----

/// The first thing to see: is anything wrong?
struct Head {
    icon: Retained<NSImageView>,
    title: Retained<NSTextField>,
    text: Retained<NSTextField>,
    help: Retained<NSButton>,
    quit: Retained<NSButton>,
    acts: Retained<NSStackView>,
    now: Rc<RefCell<Glance>>,
    app: Rc<RefCell<Option<Group>>>,
    quitting: Rc<Cell<bool>>,
}

struct Tile {
    kind: Kind,
    tap: Retained<Tap>,
    icon: Retained<NSImageView>,
    value: Retained<NSTextField>,
    text: Retained<NSTextField>,
    meter: Retained<Meter>,
}

/// One line that can be clicked: a reading, or an app.
struct Line {
    tap: Retained<Tap>,
    icon: Retained<NSImageView>,
    name: Retained<NSTextField>,
    value: Retained<NSTextField>,
    /// What the icon shows now, so that it is loaded once.
    shows: RefCell<Option<Option<PathBuf>>>,
}

pub struct Panel {
    pub win: Retained<Pane>,
    /// The one reading it is about. None: everything.
    pub about: Option<Kind>,
    head: Option<Head>,
    tiles: Vec<Tile>,
    cards: Vec<Card>,
    lines: Vec<(Kind, Line)>,
    top: Vec<(Line, Rc<RefCell<Option<Group>>>)>,
    by_memory: bool,
    /// Averages over the last readings: the order must not jump about.
    calm: RefCell<HashMap<String, f64>>,
    order: RefCell<Vec<String>>,
    serial: Cell<u64>,
}

/// One entry of "Using the most".
#[derive(Clone, Debug)]
struct Most {
    key: String,
    name: String,
    icon: Option<PathBuf>,
    value: f64,
    group: Option<Group>,
}

/// Who uses the most. Parts of macOS count as one, or are left out: nobody can do anything about
/// "WindowServer". CPU is given as a share of the whole Mac, like the figure above it.
fn most(s: &Snap, by_memory: bool, with_system: bool) -> Vec<Most> {
    let cores = s.cores.len().max(1) as f64;
    let value = |g: &Group| {
        if by_memory {
            g.mem as f64
        } else {
            g.cpu / cores
        }
    };
    let (own, system): (Vec<&Group>, Vec<&Group>) =
        s.groups.iter().partition(|g| !health::is_system(g));
    let mut v: Vec<Most> = own
        .into_iter()
        .map(|g| Most {
            key: g
                .app
                .as_ref()
                .map_or_else(|| g.name.clone(), |a| a.display().to_string()),
            name: g.name.clone(),
            icon: g.app.clone(),
            value: value(g),
            group: Some(g.clone()),
        })
        .collect();
    if with_system && !system.is_empty() {
        v.push(Most {
            key: "macOS".into(),
            name: "macOS".into(),
            icon: None,
            value: system.into_iter().map(value).sum(),
            group: None,
        });
    }
    v
}

/// A reading in words: the figure, what it means, how full the bar is, and whether to warn.
fn tile(k: Kind, s: &Snap) -> Option<(String, String, f64, bool)> {
    Some(match k {
        Kind::Cpu if s.cpu_ok => (
            format!("{:.0}%", s.cpu),
            if s.cpu < 30.0 {
                "Little to do"
            } else if s.cpu < 80.0 {
                "At work"
            } else {
                "Very busy"
            }
            .into(),
            s.cpu / 100.0,
            false,
        ),
        Kind::Memory if s.memory_ok => {
            let m = &s.memory;
            (
                format!("{:.0}%", s.mem_percent()),
                format!("{} of {}", human_mem(m.used), human_mem(m.total)),
                s.mem_percent() / 100.0,
                matches!(m.pressure, Pressure::Warning | Pressure::Critical),
            )
        }
        Kind::Disk => {
            let d = s.disk().filter(|d| d.total > 0)?;
            (
                human(d.available),
                format!("free of {}", human(d.total)),
                1.0 - d.available.min(d.total) as f64 / d.total as f64,
                d.available < 10_000_000_000,
            )
        }
        Kind::Battery => {
            let b = s.battery.as_ref()?;
            let time = |m: Option<i64>| m.map(|m| monitor::duration(m as u64 * 60));
            (
                format!("{}%", b.percent),
                match (
                    b.charging,
                    b.plugged,
                    time(b.minutes_to_full),
                    time(b.minutes_left),
                ) {
                    (true, _, Some(t), _) => format!("Full in {t}"),
                    (true, _, None, _) => "Charging".into(),
                    (_, true, _, _) => "Power adapter".into(),
                    (_, _, _, Some(t)) => format!("{t} left"),
                    _ => "On battery".into(),
                },
                b.percent as f64 / 100.0,
                b.percent <= 15 && !b.plugged,
            )
        }
        Kind::Sensors => {
            let t = s.temperatures.cpu?;
            (format!("{t:.0} °C"), "Processor".into(), t / 110.0, false)
        }
        _ => return None,
    })
}

/// The battery as full as it is.
pub fn battery_symbol(s: &Snap) -> &'static str {
    match &s.battery {
        Some(b) if b.charging => "battery.100percent.bolt",
        Some(b) => match b.percent {
            88.. => "battery.100percent",
            63..=87 => "battery.75percent",
            38..=62 => "battery.50percent",
            13..=37 => "battery.25percent",
            _ => "battery.0percent",
        },
        None => Kind::Battery.symbol(),
    }
}

fn place_for(k: Kind) -> &'static str {
    match k {
        Kind::Cpu | Kind::Memory => "processes",
        Kind::Disk => "disk",
        _ => "monitor",
    }
}

impl Line {
    fn new(id: &str, symbol: &str, f: impl Fn() + 'static) -> Self {
        let tap = Tap::new(id, false, f);
        let icon = glyph(symbol, 13.0);
        width(&icon, 18.0);
        let (name, value) = (label("", Style::Body), label("", Style::Body));
        value.setFont(Some(&digits(12.0)));
        yields(&name);
        let sp = spacer();
        let r = row(&[&icon, &name, &sp, &value], 8.0);
        fill(&r, &tap, [0.0, INSET, 0.0, INSET]);
        height(&tap, 28.0);
        Self {
            tap,
            icon,
            name,
            value,
            shows: RefCell::default(),
        }
    }
}

impl Tile {
    fn new(kind: Kind) -> Self {
        let tap = Tap::new(&format!("tile {}", kind.title()), true, detail(kind));
        let icon = glyph(kind.symbol(), 12.0);
        width(&icon, 18.0);
        let name = label(
            if kind == Kind::Disk {
                "Storage"
            } else {
                kind.title()
            },
            Style::Small,
        );
        faint(&name);
        let (value, text) = (label("–", Style::Body), label(" ", Style::Small));
        value.setFont(Some(&display(17.0)));
        faint(&text);
        [&value, &text].into_iter().for_each(|l| yields(l));
        let meter = meter();
        let sp = spacer();
        let top = row(&[&icon, &name, &sp], 5.0);
        let col = column(&[&top, &value, &meter, &text], 5.0);
        stretch(&meter, &col, 0.0);
        stretch(&top, &col, 0.0);
        fill(&col, &tap, [10.0, INSET, 10.0, INSET]);
        width(&tap, (WIDTH - 2.0 * EDGE - GAP) / 2.0);
        Self {
            kind,
            tap,
            icon,
            value,
            text,
            meter,
        }
    }

    fn show(&self, s: &Snap) {
        let Some((value, text, part, warn)) = tile(self.kind, s) else {
            return;
        };
        set(&self.value, &value);
        set(&self.text, &text);
        self.meter.ivars().part.set(part);
        self.meter.ivars().warn.set(warn);
        self.meter.setNeedsDisplay(true);
        if self.kind == Kind::Battery {
            self.icon
                .setImage(symbol_sized(battery_symbol(s), 12.0).as_deref());
        }
        self.tap.setAccessibilityLabel(Some(&ns(&format!(
            "{}, {}, {}",
            tr(self.kind.title()),
            tr(&value),
            tr(&text)
        ))));
    }
}

impl Head {
    fn new() -> (Self, Retained<NSStackView>) {
        let icon = image_view(None);
        width(&icon, 28.0);
        let title = label("Checking…", Style::Head);
        let text = para(" ", Style::Small, WIDTH - 2.0 * EDGE - 46.0);
        faint(&text);
        let now = Rc::new(RefCell::new(Glance::default()));
        let who: Rc<RefCell<Option<Group>>> = Rc::default();
        let quitting = Rc::new(Cell::new(false));
        let n = now.clone();
        let help = button("Show What Helps", move || {
            if let Some(p) = n.borrow().page {
                page(p)();
            }
        });
        let (w, q) = (who.clone(), quitting.clone());
        let quit = button("Quit App", move || {
            let Some(g) = w.borrow().clone() else { return };
            if q.replace(true) {
                return;
            }
            let (e, name, q) = (env(), g.name.clone(), q.clone());
            spawn(
                move || monitor::end(&e, &g, false),
                move |r| {
                    q.set(false);
                    if let Err(w) = r {
                        super::menubar::dismiss();
                        tell(&format!("{name} did not quit"), &format!("{w}."));
                    }
                },
            );
        });
        let acts = row(&[&quit, &help], 8.0);
        let words = column(&[&title, &text, &acts], 2.0);
        words.setCustomSpacing_afterView(8.0, &text);
        let all = row(&[&icon, &words], 10.0);
        all.setAlignment(NSLayoutAttribute::Top);
        (
            Self {
                icon,
                title,
                text,
                help,
                quit,
                acts,
                now,
                app: who,
                quitting,
            },
            all,
        )
    }

    fn show(&self, d: &Shared) {
        // Disk and temperature are read only while someone looks; the first answer takes a moment.
        let g = if d.now.disk().is_none() {
            Glance {
                title: "Checking…".into(),
                text: " ".into(),
                ..Default::default()
            }
        } else {
            health::glance(&d.now, &d.series("cpu"), host::heat())
        };
        let (sym, tint) = if g.trouble {
            (
                "exclamationmark.triangle.fill",
                NSColor::systemOrangeColor(),
            )
        } else if d.now.disk().is_none() {
            ("ellipsis.circle", NSColor::secondaryLabelColor())
        } else {
            ("checkmark.circle.fill", NSColor::systemGreenColor())
        };
        self.icon.setImage(symbol_sized(sym, 24.0).as_deref());
        self.icon.setContentTintColor(Some(&tint));
        set(&self.title, &g.title);
        set(&self.text, &g.text);
        self.acts.setHidden(!g.trouble);
        self.help.setHidden(g.page.is_none());
        let who = g
            .app
            .as_ref()
            .and_then(|n| d.now.groups.iter().find(|x| x.name == *n))
            .cloned();
        self.quit.setHidden(who.is_none());
        if let Some(w) = &who {
            let going = self.quitting.get();
            self.quit.setEnabled(!going);
            retitle(
                &self.quit,
                &if going {
                    format!("Quitting {}", w.name)
                } else {
                    format!("Quit {}", w.name)
                },
            );
        }
        *self.app.borrow_mut() = who;
        *self.now.borrow_mut() = g;
    }
}

/// Everything about Owl itself, in one place that is always there: with its window closed, Owl has
/// neither menus nor an icon in the Dock.
fn more(key: &str) -> Retained<NSButton> {
    let key = key.to_owned();
    let at: Rc<RefCell<objc2::rc::Weak<NSButton>>> = Rc::default();
    let a = at.clone();
    let b = icon_button("ellipsis", "More", move || {
        let Some(b) = a.borrow().load() else { return };
        let k = key.clone();
        let m = menu(&[]);
        if let Some(r) = super::update::offered() {
            m.addItem(&menu_item(
                &format!("Update to Owl {}", r.version),
                "",
                || then(super::update::offer_known),
            ));
            m.addItem(&separator_item());
        }
        for i in [
            menu_item("Settings…", ",", || then(settings)),
            menu_item("Hide from Menu Bar…", "", move || {
                let k = k.clone();
                then(move || {
                    if let Some(a) = app() {
                        a.hide_item(&k);
                    }
                });
            }),
            separator_item(),
            menu_item("Quit Owl", "q", || then(quit_owl)),
        ] {
            m.addItem(&i);
        }
        m.popUpMenuPositioningItem_atLocation_inView(
            None,
            NSPoint::new(0.0, b.bounds().size.height + 6.0),
            Some(&b),
        );
    });
    *at.borrow_mut() = objc2::rc::Weak::from_retained(&b);
    b
}

/// What people come to do. They stand in the same two columns as the figures.
fn deeds() -> Retained<NSStackView> {
    let one = |id: &'static str, name: &str, sym: &str| {
        let tap = Tap::new(name, true, page(id));
        let (icon, text) = (glyph(sym, 14.0), label(name, Style::Body));
        let r = row(&[&icon, &text], 7.0);
        tap.addSubview(&r);
        centre(&r, &tap);
        height(&tap, 40.0);
        width(&tap, (WIDTH - 2.0 * EDGE - GAP) / 2.0);
        tap.setAccessibilityLabel(Some(&ns(&tr(name))));
        tap
    };
    let (a, b) = (
        one("clean", "Clean", "sparkles"),
        one("optimize", "Optimize", "bolt.heart"),
    );
    row(&[&a, &b], GAP)
}

fn centre(v: &NSView, on: &NSView) {
    v.setTranslatesAutoresizingMaskIntoConstraints(false);
    for c in [
        v.centerXAnchor()
            .constraintEqualToAnchor(&on.centerXAnchor()),
        v.centerYAnchor()
            .constraintEqualToAnchor(&on.centerYAnchor()),
    ] {
        c.setActive(true);
    }
}

fn window(key: &str) -> Retained<Pane> {
    let win = Pane::alloc(mtm()).set_ivars(());
    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    // SAFETY: the designated initializer of NSWindow.
    let win: Retained<Pane> = unsafe {
        msg_send![super(win), initWithContentRect: rect(0.0, 0.0, WIDTH, 200.0), styleMask: style, backing: NSBackingStoreType::Buffered, defer: true]
    };
    // SAFETY: held by Rust, so AppKit must not release it on close.
    unsafe { win.setReleasedWhenClosed(false) };
    win.setLevel(NSPopUpMenuWindowLevel);
    win.setOpaque(false);
    win.setBackgroundColor(Some(&NSColor::clearColor()));
    // The glass brings its own shadow. The one of the window would outline its square corners.
    win.setHasShadow(false);
    win.setHidesOnDeactivate(false);
    win.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Transient,
    );
    win.setTitle(&ns(&tr(MENU_ITEMS
        .iter()
        .find(|m| m.0 == key)
        .map_or("Owl", |m| m.1))));
    win
}

/// `from`: the open panel that turns to something else and stays where it is.
pub fn build(key: &str, kind: Option<Kind>, from: Option<&Pane>) -> Panel {
    let col = column(&[], GAP);
    col.setEdgeInsets(NSEdgeInsets {
        top: EDGE,
        left: EDGE,
        bottom: EDGE - 2.0,
        right: EDGE,
    });
    width(&col, WIDTH);
    let add = |v: &NSView| {
        col.addArrangedSubview(v);
        stretch(v, &col, EDGE);
    };
    let (mut head, mut tiles, mut cards, mut lines) = (None, vec![], vec![], vec![]);
    let by_memory = kind == Some(Kind::Memory);
    let mut listed = 0;
    if let Some(k) = kind {
        let c = Card::new(k, true);
        if key == "owl" {
            c.lead(&icon_button("chevron.backward", "Back", || {
                later(0.0, || super::menubar::turn(None));
            }));
        }
        add(&c.view);
        cards.push(c);
        if matches!(k, Kind::Cpu | Kind::Memory) {
            listed = 5;
        }
    } else {
        let (h, v) = Head::new();
        add(&v);
        col.setCustomSpacing_afterView(GROUP, &v);
        head = Some(h);
        // A Mac without a battery shows its temperature there.
        let portable = crate::sys::battery::read(false).is_some();
        let last = if portable {
            Kind::Battery
        } else {
            Kind::Sensors
        };
        tiles = [Kind::Cpu, Kind::Memory, Kind::Disk, last]
            .into_iter()
            .map(Tile::new)
            .collect();
        for two in tiles.chunks(2) {
            let r = row(&[&two[0].tap, &two[1].tap], GAP);
            add(&r);
        }
        listed = TOP;
        add(&deeds());
        for k in [Kind::Gpu, Kind::Network, Kind::Sensors] {
            if k != last {
                let l = Line::new(k.title(), k.symbol(), detail(k));
                set(&l.name, k.title());
                set(&l.value, "–");
                lines.push((k, l));
            }
        }
    }
    let mut top = vec![];
    if listed > 0 {
        let t = label(
            if by_memory {
                "Using the most memory"
            } else {
                "Using the most CPU"
            },
            Style::Small,
        );
        faint(&t);
        let sp = spacer();
        let r = row(&[&t, &sp], 0.0);
        r.setEdgeInsets(NSEdgeInsets {
            top: GROUP - GAP,
            left: INSET,
            bottom: 0.0,
            right: 0.0,
        });
        add(&r);
        col.setCustomSpacing_afterView(4.0, &r);
        for n in 0..listed {
            let g: Rc<RefCell<Option<Group>>> = Rc::default();
            let o = g.clone();
            let l = Line::new(&format!("app {n}"), "app.dashed", move || {
                let g = o.borrow().clone();
                then(move || match (&g, app()) {
                    (Some(g), _) => mac::show_app_usage(g),
                    (None, Some(a)) => a.go("processes"),
                    _ => {}
                });
            });
            add(&l.tap);
            col.setCustomSpacing_afterView(0.0, &l.tap);
            top.push((l, g));
        }
    }
    if !lines.is_empty() {
        let s = line();
        add(&s);
        col.setCustomSpacing_afterView(4.0, &s);
        if let Some((l, _)) = top.last() {
            col.setCustomSpacing_afterView(4.0, &l.tap);
        }
        for (_, l) in &lines {
            add(&l.tap);
            col.setCustomSpacing_afterView(0.0, &l.tap);
        }
    }
    if let Some(l) = col.arrangedSubviews().lastObject() {
        col.setCustomSpacing_afterView(GROUP, &l);
    }
    if kind.is_some() {
        add(&deeds());
    }
    let open = button("Open Owl", move || {
        then(move || match (kind, app()) {
            // Where the same reading goes on.
            (Some(k), Some(a)) => a.go(place_for(k)),
            (None, Some(a)) => {
                a.show();
            }
            _ => {}
        });
    });
    let sp = spacer();
    add(&row(&[&more(key), &sp, &open], GAP));

    let win = from.map_or_else(|| window(key), retain);
    let glass = NSGlassEffectView::new(mtm());
    glass.setCornerRadius(EDGE + 12.0);
    // No tint: a colour over it turns the glass into a flat white or black plate. The regular style
    // keeps text readable over any wallpaper by itself.
    glass.setStyle(NSGlassEffectViewStyle::Regular);
    glass.setContentView(Some(&col));
    let all = NSView::new(mtm());
    fill(&glass, &all, [ABOVE, ROOM, ROOM, ROOM]);
    win.setContentView(Some(&all));
    Panel {
        win,
        about: kind,
        head,
        tiles,
        cards,
        lines,
        top,
        by_memory,
        calm: RefCell::default(),
        order: RefCell::default(),
        serial: Cell::new(u64::MAX),
    }
}

impl Panel {
    pub fn show(&self, d: &Shared) {
        if let Some(h) = &self.head {
            h.show(d);
        }
        for t in &self.tiles {
            t.show(&d.now);
        }
        for c in &self.cards {
            c.show(d);
        }
        for (k, l) in &self.lines {
            if let Some((v, _)) = k.facts(&d.now) {
                set(&l.value, &v);
            }
        }
        if !self.top.is_empty() && self.serial.replace(d.serial) != d.serial {
            self.rank(&d.now);
        }
    }

    fn rank(&self, s: &Snap) {
        let mut v = most(s, self.by_memory, self.head.is_none());
        // The first reading has nothing to compare with yet.
        if v.iter().all(|m| m.value <= 0.0) {
            let l = &self.top[0].0;
            set(&l.name, "Measuring…");
            return;
        }
        let mut calm = self.calm.borrow_mut();
        for m in &mut v {
            m.value = calm.get(&m.key).map_or(m.value, |o| (o + m.value) / 2.0);
        }
        *calm = v.iter().map(|m| (m.key.clone(), m.value)).collect();
        let mut order = self.order.borrow_mut();
        // Nothing moves away from under the pointer.
        let held = self.top.iter().any(|(l, _)| l.tap.touched());
        if !held || order.is_empty() {
            v.sort_by(|a, b| b.value.total_cmp(&a.value));
            *order = v
                .iter()
                .take(self.top.len())
                .map(|m| m.key.clone())
                .collect();
        }
        for (n, (l, g)) in self.top.iter().enumerate() {
            let m = order.get(n).and_then(|k| v.iter().find(|m| m.key == *k));
            l.tap.setEnabled(m.is_some());
            let Some(m) = m else {
                // It has ended. Its line stays empty until the pointer is elsewhere.
                set_name(&l.name, " ");
                set_name(&l.value, " ");
                l.icon.setImage(None);
                l.shows.take();
                g.take();
                continue;
            };
            set_name(&l.name, &m.name);
            set(
                &l.value,
                &if self.by_memory {
                    human_mem(m.value as u64)
                } else {
                    format!("{:.1}%", m.value)
                },
            );
            if l.shows.borrow().as_ref() != Some(&m.icon) {
                l.icon.setImage(
                    match &m.icon {
                        Some(p) => Some(file_icon(p, 18.0)),
                        None if m.group.is_none() => symbol_sized("desktopcomputer", 13.0),
                        None => symbol_sized("terminal", 13.0),
                    }
                    .as_deref(),
                );
                *l.shows.borrow_mut() = Some(m.icon.clone());
            }
            g.borrow_mut().clone_from(&m.group);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::Volume;
    use crate::sys::battery::Battery;

    fn group(name: &str, app: &str, cpu: f64) -> Group {
        Group {
            name: name.into(),
            app: Some(app.into()),
            cpu,
            mem: 1 << 30,
            ..Default::default()
        }
    }

    #[test]
    fn shares_add_up_to_the_figure_above() {
        let s = Snap {
            cores: vec![monitor::Core::default(); 8],
            groups: vec![
                group("Foo", "/Applications/Foo.app", 400.0),
                group("Finder", "/System/Library/CoreServices/Finder.app", 80.0),
                group("Dock", "/System/Library/CoreServices/Dock.app", 80.0),
            ],
            ..Default::default()
        };
        let v: Vec<_> = most(&s, false, true)
            .into_iter()
            .map(|m| (m.name, m.value))
            .collect();
        assert_eq!(v, [("Foo".into(), 50.0), ("macOS".into(), 20.0)]);
        assert_eq!(most(&s, false, false).len(), 1, "only what can be quit");
        assert_eq!(most(&s, true, true)[1].value, (2_u64 << 30) as f64);
    }

    #[test]
    fn tiles_say_what_a_figure_means() {
        let mut s = Snap {
            cpu: 12.0,
            cpu_ok: true,
            memory_ok: true,
            volumes: vec![Volume {
                path: "/".into(),
                total: 500_000_000_000,
                available: 5_000_000_000,
                ..Default::default()
            }],
            battery: Some(Battery {
                percent: 10,
                minutes_left: Some(65),
                ..Default::default()
            }),
            ..Default::default()
        };
        s.memory.pressure = Pressure::Normal;
        s.memory.total = 16 << 30;
        // Nearly all in use, and still no trouble.
        s.memory.used = 15 << 30;
        let t = |k, s: &Snap| tile(k, s).unwrap();
        assert_eq!(t(Kind::Cpu, &s).1, "Little to do");
        assert_eq!(
            (&*t(Kind::Memory, &s).0, t(Kind::Memory, &s).3),
            ("94%", false)
        );
        assert!(t(Kind::Disk, &s).3);
        assert_eq!(t(Kind::Battery, &s).1, "1 hour 5 minutes left");
        assert!(t(Kind::Battery, &s).3);
        assert_eq!(battery_symbol(&s), "battery.0percent");
        s.battery.as_mut().unwrap().plugged = true;
        assert!(!t(Kind::Battery, &s).3, "it is being filled");
        s.cpu_ok = false;
        assert!(tile(Kind::Cpu, &s).is_none(), "nothing is made up");
    }
}
