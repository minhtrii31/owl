//! Boxes for the pages of the window, and the readings of the Overview page as cards.
use super::board::Board;
use super::kit::*;
use super::readings;
use crate::i18n::tr;
use crate::monitor::Shared;
use objc2::rc::Retained;
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Default)]
pub struct Face {
    glass: Cell<bool>,
    press: RefCell<Option<Rc<dyn Fn()>>>,
    over: Cell<bool>,
    down: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlCard"]
    #[ivars = Face]
    pub struct Plate;

    impl Plate {
        /// All of the box can be pressed, except for the controls inside of it.
        #[unsafe(method_id(hitTest:))]
        fn hit(&self, p: NSPoint) -> Option<Retained<NSView>> {
            // SAFETY: calling the overridden method.
            let v: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: p] };
            let mine = self.ivars().press.borrow().is_some();
            v.map(|v| match v.downcast_ref::<NSButton>() {
                None if mine => retain(self).into_super(),
                _ => v,
            })
        }

        #[unsafe(method(mouseDown:))]
        fn down(&self, e: &NSEvent) {
            if self.ivars().press.borrow().is_none() {
                // SAFETY: calling the overridden method.
                return unsafe { msg_send![super(self), mouseDown: e] };
            }
            self.ivars().down.set(true);
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(mouseUp:))]
        fn up(&self, e: &NSEvent) {
            if !self.ivars().down.replace(false) {
                return;
            }
            self.setNeedsDisplay(true);
            let p = self.convertPoint_fromView(e.locationInWindow(), None);
            let b = self.bounds().size;
            let inside = (0.0..=b.width).contains(&p.x) && (0.0..=b.height).contains(&p.y);
            let f = self.ivars().press.borrow().clone();
            if let Some(f) = f.filter(|_| inside) {
                f();
            }
        }

        #[unsafe(method(mouseEntered:))]
        fn enter(&self, _e: &NSEvent) {
            self.ivars().over.set(true);
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(mouseExited:))]
        fn exit(&self, _e: &NSEvent) {
            self.ivars().over.set(false);
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _r: NSRect) {
            let b = self.bounds().size;
            let p = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(0.5, 0.5, b.width - 1.0, b.height - 1.0), 12.0, 12.0);
            let s = self.ivars();
            if s.glass.get() {
                NSColor::labelColor().colorWithAlphaComponent(0.055).setFill();
            } else {
                NSColor::quaternarySystemFillColor().setFill();
            }
            p.fill();
            if s.press.borrow().is_some() && (s.over.get() || s.down.get()) {
                let dark = if s.down.get() { 0.07 } else { 0.03 };
                NSColor::labelColor().colorWithAlphaComponent(dark).setFill();
                p.fill();
            }
            if NSWorkspace::sharedWorkspace().accessibilityDisplayShouldIncreaseContrast() {
                NSColor::labelColor().setStroke();
                p.stroke();
            }
        }
    }
);

/// A rounded background, lighter on the glass of a panel.
pub fn plate(glass: bool) -> Retained<Plate> {
    let t = Plate::alloc(mtm()).set_ivars(Face {
        glass: Cell::new(glass),
        ..Default::default()
    });
    // SAFETY: plain init of a view.
    unsafe { msg_send![super(t), initWithFrame: rect(0.0, 0.0, 280.0, 200.0)] }
}

impl Plate {
    /// What a press anywhere on the box does. None: it is only a background.
    fn on_press(&self, f: Option<Rc<dyn Fn()>>) {
        *self.ivars().press.borrow_mut() = f;
    }

    /// Lights up under the pointer.
    fn watch(&self) {
        // SAFETY: the area belongs to the view, which is its owner and outlives it.
        unsafe {
            let a = NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::ActiveInKeyWindow
                    | NSTrackingAreaOptions::InVisibleRect,
                Some(self),
                None,
            );
            self.addTrackingArea(&a);
        }
    }
}

/// How full a disk is, in percent.
pub fn fullness() -> Retained<NSLevelIndicator> {
    let l = NSLevelIndicator::new(mtm());
    l.setLevelIndicatorStyle(NSLevelIndicatorStyle::ContinuousCapacity);
    l.setEditable(false);
    l.setMaxValue(100.0);
    // Fuller is worse: macOS turns the bar yellow and red by itself.
    l.setWarningValue(90.0);
    l.setCriticalValue(96.0);
    l.setFillColor(Some(&NSColor::controlAccentColor()));
    l.setAccessibilityLabel(Some(&ns(&tr("Used space"))));
    l
}

/// Rows in one box with lines between them, as in System Settings.
pub fn grouped(rows: &[Retained<NSStackView>]) -> Retained<Plate> {
    boxed(&lined(rows))
}

/// A box around something, with the margins every box has.
pub fn boxed(v: &NSView) -> Retained<Plate> {
    let p = plate(false);
    fill(v, &p, [14.0, 14.0, 14.0, 14.0]);
    p
}

/// Rows with lines between them.
pub fn lined(rows: &[Retained<NSStackView>]) -> Retained<NSStackView> {
    let group = column(&[], 12.0);
    for r in rows {
        if !group.arrangedSubviews().is_empty() {
            let l = line();
            group.addArrangedSubview(&l);
            stretch(&l, &group, 0.0);
        }
        group.addArrangedSubview(r);
        stretch(r, &group, 0.0);
    }
    group
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Cpu,
    Gpu,
    Memory,
    Disk,
    Network,
    Sensors,
    Battery,
    Mac,
}

const MORE: &str = "Show Details";
/// Above and below what is on a card.
const MARGIN: f64 = 12.0;

pub const ALL: &[Kind] = &[
    Kind::Cpu,
    Kind::Memory,
    Kind::Gpu,
    Kind::Disk,
    Kind::Network,
    Kind::Sensors,
    Kind::Battery,
    Kind::Mac,
];

impl Kind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Gpu => "GPU",
            Self::Memory => "Memory",
            Self::Disk => "Disk",
            Self::Network => "Network",
            Self::Sensors => "Temperature",
            Self::Battery => "Power",
            Self::Mac => "This Mac",
        }
    }
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Gpu => "square.3.layers.3d",
            Self::Memory => "memorychip",
            Self::Disk => "internaldrive",
            Self::Network => "network",
            Self::Sensors => "thermometer.medium",
            Self::Battery => "battery.75percent",
            Self::Mac => "desktopcomputer",
        }
    }
}

/// A box in a grid. The grid may make it taller than what it holds.
pub fn hold(col: &NSView) -> Retained<Plate> {
    let view = plate(false);
    view.addSubview(col);
    activate(&[
        col.topAnchor()
            .constraintEqualToAnchor_constant(&view.topAnchor(), MARGIN),
        col.leadingAnchor()
            .constraintEqualToAnchor_constant(&view.leadingAnchor(), 16.0),
        col.trailingAnchor()
            .constraintEqualToAnchor_constant(&view.trailingAnchor(), -16.0),
        col.bottomAnchor()
            .constraintLessThanOrEqualToAnchor_constant(&view.bottomAnchor(), -MARGIN),
    ]);
    view
}

/// One kind of reading in a box of the Overview page.
pub struct Card {
    pub view: Retained<Plate>,
    board: Rc<Board>,
    icon: Retained<NSImageView>,
    pub kind: Kind,
    /// Opens the details. Away when there are none.
    all: Retained<NSButton>,
    press: Rc<dyn Fn()>,
}

impl Card {
    /// `open` turns to everything about this kind.
    pub fn new(kind: Kind, open: impl Fn(Kind) + 'static) -> Self {
        let icon = mark(kind.symbol(), 14.0);
        let title = label(kind.title(), Style::Head);
        let board = Board::new(Some(kind), false);
        let press: Rc<dyn Fn()> = Rc::new(move || open(kind));
        let f = press.clone();
        // For the keyboard and VoiceOver. The pointer can press all of the card.
        let all = icon_button("chevron.right", MORE, move || f());
        all.setImage(symbol_sized("chevron.right", 10.0).as_deref());
        all.setContentTintColor(Some(&NSColor::tertiaryLabelColor()));
        all.setBordered(false);
        all.setAccessibilityIdentifier(Some(&ns(&format!("more {}", kind.title()))));
        all.setAccessibilityLabel(Some(&ns(&format!("{}, {}", tr(MORE), tr(kind.title())))));
        let top = row(
            &[
                &icon,
                &title,
                &spacer(),
                &board.aside,
                &board.headline,
                &all,
            ],
            7.0,
        );
        // As tall with a figure as without one.
        height(&top, 24.0);
        let col = column(&[&top, &board.stage], 6.0);
        stretch(&top, &col, 0.0);
        stretch(&board.stage, &col, 0.0);
        let view = hold(&col);
        view.watch();
        Self {
            view,
            board,
            icon,
            kind,
            all,
            press,
        }
    }

    /// Shows a reading. True when the card needs another height, or is no longer of use.
    pub fn show(&self, d: &Shared) -> bool {
        if self.kind == Kind::Battery {
            let s = super::panel::battery_symbol(&d.now);
            self.icon.setImage(symbol_sized(s, 14.0).as_deref());
        }
        let changed = self.board.show(d);
        // The card has room for a few devices.
        let more = self.kind != Kind::Mac || readings::more_devices(&d.now);
        self.all.setHidden(!more);
        self.view.on_press(more.then(|| self.press.clone()));
        let hide = self.board.is_empty();
        let moved = self.view.isHidden() != hide;
        self.view.setHidden(hide);
        changed || moved
    }

    /// Whether there is more to say than fits on it.
    pub fn opens(&self) -> bool {
        !self.view.isHidden() && !self.all.isHidden()
    }

    pub fn wants(&self) -> u32 {
        readings::wants(Some(self.kind), false)
    }
}

#[derive(Default)]
pub struct Laid {
    tall: Cell<f64>,
    /// Every card is as tall as what it holds and goes where there is room first. Otherwise the
    /// cards of a row are equally tall.
    loose: Cell<bool>,
}

define_class!(
    /// As many columns of cards as fit.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlGrid"]
    #[ivars = Laid]
    pub struct Grid;

    impl Grid {
        #[unsafe(method(isFlipped))]
        fn flipped(&self) -> bool {
            true
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            // SAFETY: calling the overridden method.
            let () = unsafe { msg_send![super(self), layout] };
            const GAP: f64 = 14.0;
            let w = self.bounds().size.width - 40.0;
            let per = ((w + GAP) / (300.0 + GAP)).floor().max(1.0);
            let each = (w - GAP * (per - 1.0)) / per;
            let all: Vec<_> = self.subviews().iter().filter(|v| !v.isHidden()).collect();
            let own = |v: &NSView| {
                let c = v.subviews().firstObject();
                c.map_or(0.0, |c| (c.fittingSize().height + 2.0 * MARGIN).ceil())
            };
            // Where the next card of each column begins.
            let mut y: Vec<f64> = vec![12.0; per as usize];
            let loose = self.ivars().loose.get();
            for r in all.chunks(if loose { 1 } else { y.len() }) {
                let tall = r.iter().map(|v| own(v)).fold(0.0, f64::max);
                for (n, v) in r.iter().enumerate() {
                    let n = if loose {
                        (0..y.len()).min_by(|a, b| y[*a].total_cmp(&y[*b])).unwrap_or(n)
                    } else {
                        n
                    };
                    v.setFrame(rect(20.0 + n as f64 * (each + GAP), y[n], each, tall));
                    y[n] += tall + GAP;
                }
            }
            if loose {
                // The columns end together when there is not much missing.
                const MUCH: f64 = 64.0;
                let low = y.iter().copied().fold(0.0, f64::max);
                for (n, y) in y.iter_mut().enumerate() {
                    let x = 20.0 + n as f64 * (each + GAP);
                    let last = all.iter().rfind(|v| (v.frame().origin.x - x).abs() < 1.0);
                    if let Some(v) = last.filter(|_| low - *y < MUCH) {
                        let mut f = v.frame();
                        f.size.height += low - *y;
                        v.setFrame(f);
                        *y = low;
                    }
                }
            }
            let h = y.iter().copied().fold(0.0, f64::max) - GAP + 20.0;
            if (self.ivars().tall.get() - h).abs() > 0.5 {
                self.ivars().tall.set(h);
                self.invalidateIntrinsicContentSize();
            }
        }

        #[unsafe(method(intrinsicContentSize))]
        fn natural(&self) -> NSSize {
            // SAFETY: an AppKit constant.
            size(unsafe { NSViewNoIntrinsicMetric }, self.ivars().tall.get())
        }
    }
);

pub fn grid<'a>(cards: impl Iterator<Item = &'a Plate>, loose: bool) -> Retained<Grid> {
    let t = Grid::alloc(mtm()).set_ivars(Laid {
        tall: Cell::new(600.0),
        loose: Cell::new(loose),
    });
    // SAFETY: plain init of a view.
    let t: Retained<Grid> =
        unsafe { msg_send![super(t), initWithFrame: rect(0.0, 0.0, 700.0, 600.0)] };
    cards.for_each(|c| t.addSubview(c));
    t
}
