//! What opens below a menu bar item: the readings, and below them what is the same everywhere: Keep
//! Awake, Open Owl and Quit. Every panel leads to all others.
use super::arrange::Arrange;
use super::board::Board;
use super::cards::Kind;
use super::kit::*;
use super::readings;
use super::{app, env};
use crate::awake;
use crate::health::{self, Glance};
use crate::i18n::tr;
use crate::monitor::{self, Group, Shared, Snap};
use crate::settings::MENU_ITEMS;
use crate::sys::host;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const WIDTH: f64 = 360.0;
const EDGE: f64 = 16.0;
const GAP: f64 = 8.0;
/// What is said above the readings stands in line with their names.
const SIDE: f64 = 8.0;
/// Between the sign of trouble and the title.
const SIGN: f64 = 6.0;
/// Clear room around the glass for its shadow, which the window would cut off at its edges. Above
/// it is only the gap to the menu bar, so that nothing lies over the item.
pub const ROOM: f64 = 32.0;
pub const ABOVE: f64 = 6.0;
/// Between the parts of the top row.
const TOP: f64 = 6.0;
/// At least this much of the readings is always seen, however small the screen.
const LEAST: f64 = 120.0;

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
            // With Option, the group itself moves instead of the choice.
            if e.modifierFlags().contains(NSEventModifierFlags::Option)
                && let Some(t) = self.focus().and_then(|b| b.downcast::<Tap>().ok())
                && let Some(by) = match e.keyCode() { 125 => Some(1), 126 => Some(-1), _ => None }
                && t.shift(by)
            {
                return;
            }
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
            b.scrollRectToVisible(b.bounds());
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
pub fn then(f: impl Fn() + 'static) {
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

type Move = Rc<dyn Fn(i32)>;

#[derive(Default)]
pub struct Touch {
    /// Has a background of its own, not only under the pointer.
    plate: Cell<bool>,
    over: Cell<bool>,
    /// Moves what it stands for up (-1) or down (1).
    moves: RefCell<Option<Move>>,
}

define_class!(
    /// A whole area that acts as one button: it lights up under the pointer and darkens when pressed.
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlTap"]
    #[ivars = Touch]
    pub struct Tap;

    impl Tap {
        /// The space bar presses it, as Return does.
        #[unsafe(method(keyDown:))]
        fn typed(&self, e: &NSEvent) {
            if e.keyCode() == 49 && !e.isARepeat() {
                // SAFETY: no sender is needed.
                unsafe { self.performClick(None) };
            } else {
                // SAFETY: calling the overridden method.
                unsafe { msg_send![super(self), keyDown: e] }
            }
        }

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

    pub fn touched(&self) -> bool {
        self.ivars().over.get() || self.isHighlighted()
    }

    pub fn moves(&self, f: impl Fn(i32) + 'static) {
        *self.ivars().moves.borrow_mut() = Some(Rc::new(f));
    }

    pub fn shift(&self, by: i32) -> bool {
        let f = self.ivars().moves.borrow().clone();
        f.inspect(|f| f(by)).is_some()
    }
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
    /// The sign and the title, for the top row.
    line: Retained<NSStackView>,
    /// What stands below that row: a sentence, and what can be done about it.
    below: Retained<NSStackView>,
    /// How wide the sign and the title may be together.
    room: Cell<f64>,
    icon: Retained<NSImageView>,
    title: Retained<NSTextField>,
    text: Retained<NSTextField>,
    help: Retained<NSButton>,
    quit: Retained<NSButton>,
    acts: Retained<NSStackView>,
    now: Rc<RefCell<Glance>>,
    app: Rc<RefCell<Option<Group>>>,
    quitting: Rc<Cell<bool>>,
    /// The list that puts the groups in order is shown instead of the readings.
    ordering: Cell<bool>,
}

pub struct Panel {
    pub win: Retained<Pane>,
    /// The one reading it is about. None: the whole Mac.
    pub about: Option<Kind>,
    head: Option<Head>,
    board: Rc<Board>,
    foot: Foot,
    /// The readings, or the list that puts them in order.
    card: Retained<NSView>,
    /// Tall enough for the readings, or as tall as the screen allows.
    tall: Retained<NSLayoutConstraint>,
    arrange: RefCell<Option<Arrange>>,
    /// Leaves the list that puts the groups in order.
    done: Retained<NSButton>,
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

impl Head {
    fn new() -> Self {
        let wide = WIDTH - 2.0 * EDGE - 2.0 * SIDE;
        let icon = mark("exclamationmark.triangle.fill", 15.0);
        icon.setContentTintColor(Some(&super::board::warning()));
        // A title that is too long takes a second line, and never the room of the sign.
        icon.setContentCompressionResistancePriority_forOrientation(
            1000.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        icon.setHidden(true);
        let title = para("Checking…", Style::Body, wide);
        title.setFont(Some(&title_font()));
        title.setMaximumNumberOfLines(2);
        yields(&title);
        let text = para(" ", Style::Small, wide);
        faint(&text);
        let now = Rc::new(RefCell::new(Glance::default()));
        let who: Rc<RefCell<Option<Group>>> = Rc::default();
        let quitting = Rc::new(Cell::new(false));
        let n = now.clone();
        let help = button("See What Is Busy", move || {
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
        // The name of an app can be long; the other button stays whole.
        if let Some(c) = quit.cell() {
            c.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        }
        yields(&quit);
        let acts = row(&[&help, &quit], 8.0);
        activate(&[acts.widthAnchor().constraintLessThanOrEqualToConstant(wide)]);
        let line = row(&[&icon, &title], SIGN);
        line.setAlignment(NSLayoutAttribute::FirstBaseline);
        let below = column(&[&text, &acts], 8.0);
        below.setEdgeInsets(NSEdgeInsets {
            top: 0.0,
            left: SIDE,
            bottom: 0.0,
            right: SIDE,
        });
        Self {
            line,
            below,
            room: Cell::new(wide),
            icon,
            title,
            text,
            help,
            quit,
            acts,
            now,
            app: who,
            quitting,
            ordering: Cell::new(false),
        }
    }

    /// The title breaks where its room ends.
    fn say(&self, title: &str, sign: bool) {
        self.icon.setHidden(!sign);
        let sign = if sign {
            self.icon.fittingSize().width + SIGN
        } else {
            0.0
        };
        self.title
            .setPreferredMaxLayoutWidth((self.room.get() - sign).floor());
        set(&self.title, title);
    }

    fn show(&self, d: &Shared) {
        let ordering = self.ordering.get();
        self.below.setHidden(ordering);
        if ordering {
            self.say("Choose and Order", false);
            return;
        }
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
        // The sentence says that all is well. Only trouble needs a sign.
        self.say(&g.title, g.trouble);
        // Nothing to report leaves room for how long the Mac is on.
        if g.calm && d.now.uptime > 0 {
            set(
                &self.text,
                &format!("On for {}", monitor::duration(d.now.uptime)),
            );
        } else {
            set(&self.text, &g.text);
        }
        self.help.setHidden(g.page.is_none());
        let who = g
            .app
            .as_ref()
            .and_then(|n| d.now.groups.iter().find(|x| x.name == *n))
            .cloned();
        self.quit.setHidden(who.is_none());
        self.acts.setHidden(g.page.is_none() && who.is_none());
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

/// A button of the system in the size a panel needs.
fn act(name: &str, sym: &str, f: impl Fn() + 'static) -> Retained<NSButton> {
    let b = button(name, f);
    b.setControlSize(NSControlSize::Large);
    b.setImage(symbol(sym).as_deref());
    b.setImagePosition(NSCellImagePosition::ImageLeading);
    b.setImageHugsTitle(true);
    b
}

/// What people come to do.
fn deeds() -> Retained<NSStackView> {
    let r = row(
        &[
            &act("Clean", "sparkles", page("clean")),
            &act("Optimize", "bolt.heart", page("optimize")),
        ],
        GAP,
    );
    r.setDistribution(NSStackViewDistribution::FillEqually);
    r
}

/// Puts `v` in the middle of `on`.
pub fn centre(v: &NSView, on: &NSView) {
    on.addSubview(v);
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

/// Every panel, in the order of their signs at the top.
const PANELS: &[Option<Kind>] = &[
    None,
    Some(Kind::Cpu),
    Some(Kind::Gpu),
    Some(Kind::Memory),
    Some(Kind::Battery),
    Some(Kind::Network),
    Some(Kind::Disk),
    Some(Kind::Sensors),
];

fn name(k: Option<Kind>) -> &'static str {
    k.map_or("System", Kind::title)
}

/// Titles of panels.
fn title_font() -> Retained<NSFont> {
    // SAFETY: an AppKit constant.
    unsafe { NSFont::systemFontOfSize_weight(15.0, NSFontWeightSemibold) }
}

/// The name of the panel, from which every other one can be reached.
pub fn heading(
    now: Kind,
    all: &[Option<Kind>],
    turn: impl Fn(Option<Kind>) + Clone + 'static,
) -> Retained<Tap> {
    let items: Vec<_> = all
        .iter()
        .map(|k| {
            // The button goes away with this panel, so the menu ends first.
            let (k, turn) = (*k, turn.clone());
            let i = menu_item(name(k), "", move || {
                let turn = turn.clone();
                later(0.0, move || turn(k));
            });
            i.setState(isize::from(k == Some(now)));
            i
        })
        .collect();
    let title = label(name(Some(now)), Style::Title);
    title.setFont(Some(&title_font()));
    // SAFETY: an AppKit constant.
    let look = unsafe {
        NSImageSymbolConfiguration::configurationWithPointSize_weight(10.0, NSFontWeightSemibold)
    };
    let arrow = image_view(
        symbol("chevron.down")
            .and_then(|i| i.imageWithSymbolConfiguration(&look))
            .as_deref(),
    );
    arrow.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
    let b = Tap::new("Panel", false, || {});
    fill(&row(&[&title, &arrow], 5.0), &b, [3.0, 6.0, 3.0, 7.0]);
    menu_button(&b, &menu(&items));
    b.setAccessibilityLabel(Some(&ns(&tr(name(Some(now))))));
    b
}

/// What is needed now and then.
fn more() -> Retained<NSButton> {
    let items = [
        menu_item("Choose and Order", "", || {
            later(0.0, super::menubar::arrange);
        }),
        menu_item("Settings", "", || then(settings)),
    ];
    let b = icon_button("ellipsis.circle", "More", || {});
    b.setBordered(false);
    b.setImage(symbol_sized("ellipsis.circle", 15.0).as_deref());
    menu_button(&b, &menu(&items));
    b
}

// ---- the row of buttons that is always there ----

/// Keep Awake, Open Owl and Quit, in the same place in every panel.
struct Foot {
    view: Retained<NSStackView>,
    main: Retained<NSButton>,
    /// How long it keeps the Mac awake.
    how: Retained<NSButton>,
    note: Retained<NSTextField>,
    /// What its menu shows as chosen.
    chosen: Cell<Option<(u32, bool)>>,
}

/// Keeps the end of a title free.
const REST: &str = "\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}";

impl Foot {
    fn new(kind: Option<Kind>) -> Self {
        let main = act("Keep Awake", "cup.and.saucer", || {
            later(0.0, || {
                if let Some(a) = app() {
                    a.toggle_awake();
                }
            });
        });
        main.setAlignment(NSTextAlignment::Left);
        // One shape for both: the arrow stands in the room the title leaves at its end.
        let how = icon_button("chevron.down", "How Long", || {});
        how.setBordered(false);
        how.setImage(symbol_sized("chevron.down", 10.0).as_deref());
        menu_button(&how, &menu(&[]));
        main.addSubview(&how);
        how.setTranslatesAutoresizingMaskIntoConstraints(false);
        activate(&[
            how.trailingAnchor()
                .constraintEqualToAnchor_constant(&main.trailingAnchor(), -4.0),
            how.topAnchor().constraintEqualToAnchor(&main.topAnchor()),
            how.bottomAnchor()
                .constraintEqualToAnchor(&main.bottomAnchor()),
            how.widthAnchor().constraintEqualToConstant(24.0),
        ]);
        let (open, quit) = (
            act("Open Owl", "macwindow", move || {
                then(move || match (kind, app()) {
                    // Where the same reading goes on.
                    (Some(k), Some(a)) => a.go(place_for(k)),
                    (None, Some(a)) => {
                        a.show();
                    }
                    _ => {}
                });
            }),
            act("Quit", "power", || then(quit_owl)),
        );
        let buttons = row(&[&main, &open, &quit], GAP);
        for (b, p) in [(&*open as &NSView, 1.0), (&quit, 1.0), (&main, 200.0)] {
            b.setContentHuggingPriority_forOrientation(
                p,
                NSLayoutConstraintOrientation::Horizontal,
            );
        }
        width(&buttons, WIDTH - 2.0 * EDGE);
        let note = para(" ", Style::Small, WIDTH - 2.0 * EDGE - 8.0);
        faint(&note);
        note.setHidden(true);
        Self {
            view: column(&[&buttons, &note], 6.0),
            main,
            how,
            note,
            chosen: Cell::new(None),
        }
    }

    fn show(&self) {
        let Some(a) = app() else { return };
        let until = a.awake.borrow().until();
        let words = match until {
            None => "Keep Awake".to_owned(),
            Some(None) => "Awake".into(),
            Some(Some(t)) => format!("Awake {}", awake::left(t, crate::fsutil::now())),
        };
        let title = ns(&format!("{}{REST}", tr(&words)));
        if self.main.title() != title {
            self.main.setTitle(&title);
            let on = until.is_some();
            let sign = if on {
                "cup.and.saucer.fill"
            } else {
                "cup.and.saucer"
            };
            self.main.setImage(symbol(sign).as_deref());
        }
        let now = {
            let s = a.settings.borrow();
            (s.awake_minutes, s.awake_display)
        };
        if self.chosen.replace(Some(now)) != Some(now) {
            // SAFETY: a menu of this thread.
            unsafe { self.how.setMenu(Some(&options())) };
        }
        let state = match until {
            None => tr("Off"),
            Some(None) => tr("Until Switched Off"),
            Some(Some(_)) => tr(&words),
        };
        self.main
            .setAccessibilityLabel(Some(&ns(&format!("{}, {state}", tr("Keep Awake")))));
        let why = a.awake_note.borrow().clone();
        self.note.setHidden(why.is_none());
        if let Some(w) = why {
            set(&self.note, &w);
        }
    }
}

/// How long, whether the display stays on, and what else is good to know.
pub fn options() -> Retained<NSMenu> {
    let m = menu(&[]);
    let Some(a) = app() else { return m };
    let s = a.settings.borrow().clone();
    let check = |i: Retained<NSMenuItem>, on: bool| {
        i.setState(isize::from(on));
        m.addItem(&i);
    };
    for (min, name) in awake::TIMES {
        check(
            menu_item(name, "", move || {
                if let Some(a) = app() {
                    a.keep_awake(*min);
                }
            }),
            s.awake_minutes == *min,
        );
    }
    m.addItem(&separator_item());
    check(
        menu_item("Keep the Display On Too", "", || {
            if let Some(a) = app() {
                a.toggle_awake_display();
            }
        }),
        s.awake_display,
    );
    m.addItem(&separator_item());
    let others = if env().live {
        awake::others()
    } else if cfg!(debug_assertions) {
        let play = std::env::var("OWL_ALSO").unwrap_or_default();
        play.split_terminator(',').map(str::to_owned).collect()
    } else {
        vec![]
    };
    let mut facts = vec!["Closing the lid still puts the Mac to sleep.".to_owned()];
    if !others.is_empty() {
        facts.push(format!("Also kept awake by {}.", others.join(", ")));
    }
    m.addItem(&notes(&facts));
    m
}

/// Text to read at the end of a menu. An entry that is only switched off would look like a button
/// that does not work.
fn notes(facts: &[String]) -> Retained<NSMenuItem> {
    const WIDE: f64 = 220.0;
    const MARGIN: f64 = 14.0;
    let texts: Vec<_> = facts.iter().map(|f| para(f, Style::Small, WIDE)).collect();
    let all: Vec<&NSView> = texts.iter().map(|t| &***t as &NSView).collect();
    let v = NSView::new(mtm());
    fill(&column(&all, 4.0), &v, [3.0, MARGIN, 6.0, MARGIN]);
    v.setFrameSize(v.fittingSize());
    v.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    let i = NSMenuItem::new(mtm());
    i.setView(Some(&v));
    // Not seen, but read aloud.
    let read: Vec<_> = facts.iter().map(|f| tr(f)).collect();
    i.setTitle(&ns(&read.join(" ")));
    i.setEnabled(false);
    i
}

// ---- all of it ----

/// `from`: the open panel that turns to something else and stays where it is.
pub fn build(key: &str, kind: Option<Kind>, from: Option<&Pane>) -> Panel {
    let col = column(&[], GAP);
    col.setEdgeInsets(NSEdgeInsets {
        top: EDGE - 4.0,
        left: EDGE,
        bottom: EDGE,
        right: EDGE,
    });
    width(&col, WIDTH);
    let add = |v: &NSView| {
        col.addArrangedSubview(v);
        stretch(v, &col, EDGE);
    };
    let done = button("Done", || {
        later(0.0, super::menubar::arrange);
    });
    done.setHidden(true);
    done.setContentCompressionResistancePriority_forOrientation(
        1000.0,
        NSLayoutConstraintOrientation::Horizontal,
    );
    let top = row(&[], TOP);
    top.setEdgeInsets(NSEdgeInsets {
        top: 0.0,
        left: SIDE,
        bottom: 0.0,
        right: SIDE - 4.0,
    });
    let mut head = None;
    match kind {
        None => {
            let h = Head::new();
            top.setAlignment(NSLayoutAttribute::Top);
            top.addArrangedSubview(&h.line);
            head = Some(h);
        }
        Some(k) => {
            if from.is_some() {
                let b = icon_button("chevron.backward", "System", || {
                    later(0.0, || super::menubar::turn(None));
                });
                b.setBordered(false);
                top.addArrangedSubview(&b);
            }
            top.addArrangedSubview(&heading(k, PANELS, super::menubar::turn));
        }
    }
    top.addArrangedSubview(&spacer());
    let mut taken = 0.0;
    if let Some(r) = super::update::offered() {
        // With its window closed, Owl has no other place to say so.
        let b = button("Update Owl", || then(super::update::offer_known));
        b.setControlSize(NSControlSize::Small);
        hint(&b, &format!("Update to Owl {}", r.version));
        taken += b.fittingSize().width + TOP;
        top.addArrangedSubview(&b);
    }
    top.addArrangedSubview(&done);
    let dots = more();
    taken += dots.fittingSize().width + TOP;
    top.addArrangedSubview(&dots);
    add(&top);
    if let Some(h) = &head {
        // One more gap lies before the space between the title and the buttons.
        h.room
            .set(WIDTH - 2.0 * EDGE - 2.0 * SIDE + 4.0 - taken - TOP);
        add(&h.below);
        col.setCustomSpacing_afterView(2.0, &top);
    }

    let board = Board::new(kind, true);
    if let Some(l) = app().and_then(|a| {
        let s = a.settings.borrow();
        s.panels.get(readings::key(kind)).cloned()
    }) {
        board.arrange(&l);
    }
    let card = NSView::new(mtm());
    let scroll = scrolling(&card);
    scroll.setAutomaticallyAdjustsContentInsets(false);
    scroll.setAutohidesScrollers(true);
    scroll.setScrollerStyle(NSScrollerStyle::Overlay);
    // What scrolls stays inside the round corners.
    scroll.setWantsLayer(true);
    if let Some(l) = scroll.layer() {
        l.setCornerRadius(12.0);
        l.setMasksToBounds(true);
    }
    let tall = scroll.heightAnchor().constraintEqualToConstant(LEAST);
    tall.setActive(true);
    add(&scroll);
    if kind.is_none() {
        add(&deeds());
    }
    let foot = Foot::new(kind);
    add(&foot.view);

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
    let p = Panel {
        win,
        about: kind,
        head,
        board,
        foot,
        card,
        tall,
        arrange: RefCell::default(),
        done,
    };
    p.fill_card(&p.board.stage);
    p
}

impl Panel {
    #[cfg(debug_assertions)]
    pub fn try_point(&self, part: f64) -> bool {
        self.board.try_point(part)
    }

    pub fn show(&self, d: &Shared) {
        if let Some(h) = &self.head {
            h.show(d);
        }
        if self.arrange.borrow().is_none() {
            self.board.show(d);
        }
        self.foot.show();
    }

    pub fn wants(&self) -> u32 {
        self.board.wants()
    }

    /// Takes as much room as the readings need and `most` allows. The rest scrolls.
    pub fn fit(&self, most: f64) {
        let Some(v) = self.win.contentView() else {
            return;
        };
        v.layoutSubtreeIfNeeded();
        let needs = self.card.fittingSize().height;
        let rest = v.fittingSize().height - self.tall.constant();
        let h = needs.min((most - rest).max(LEAST)).ceil();
        if (self.tall.constant() - h).abs() > 0.5 {
            self.tall.setConstant(h);
        }
    }

    fn fill_card(&self, v: &NSView) {
        for old in &self.card.subviews() {
            old.removeFromSuperview();
        }
        fill(v, &self.card, [0.0; 4]);
    }

    /// Turns to the list that puts the groups in order, or back to the readings.
    pub fn arrange(&self, d: &Shared) {
        let on = self.arrange.borrow().is_none();
        if on {
            let a = Arrange::new(self.about, self.board.clone(), d);
            self.fill_card(&a.view);
            *self.arrange.borrow_mut() = Some(a);
        } else {
            self.arrange.borrow_mut().take();
            self.fill_card(&self.board.stage);
        }
        self.done.setHidden(!on);
        if let Some(h) = &self.head {
            h.ordering.set(on);
            h.show(d);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::battery::Battery;

    #[test]
    fn the_battery_looks_as_full_as_it_is() {
        let s = |percent, charging| Snap {
            battery: Some(Battery {
                percent,
                charging,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(battery_symbol(&s(10, false)), "battery.0percent");
        assert_eq!(battery_symbol(&s(95, false)), "battery.100percent");
        assert_eq!(battery_symbol(&s(10, true)), "battery.100percent.bolt");
    }
}
