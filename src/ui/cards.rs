//! Boxes for the pages of the window, and the readings of the Overview page as cards.
use super::board::Board;
use super::kit::*;
use super::readings;
use crate::i18n::tr;
use crate::monitor::Shared;
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::Cell;
use std::rc::Rc;

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlCard"]
    #[ivars = Cell<bool>]
    pub struct Plate;

    impl Plate {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _r: NSRect) {
            let b = self.bounds().size;
            let p = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(0.5, 0.5, b.width - 1.0, b.height - 1.0), 12.0, 12.0);
            if self.ivars().get() {
                NSColor::labelColor().colorWithAlphaComponent(0.055).setFill();
            } else {
                NSColor::quaternarySystemFillColor().setFill();
            }
            p.fill();
            if NSWorkspace::sharedWorkspace().accessibilityDisplayShouldIncreaseContrast() {
                NSColor::labelColor().setStroke();
                p.stroke();
            }
        }
    }
);

/// A rounded background, lighter on the glass of a panel.
pub fn plate(glass: bool) -> Retained<Plate> {
    let t = Plate::alloc(mtm()).set_ivars(Cell::new(glass));
    // SAFETY: plain init of a view.
    unsafe { msg_send![super(t), initWithFrame: rect(0.0, 0.0, 280.0, 200.0)] }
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

/// One kind of reading in a box of the Overview page.
pub struct Card {
    pub view: Retained<Plate>,
    board: Rc<Board>,
    icon: Retained<NSImageView>,
    kind: Kind,
}

impl Card {
    pub fn new(kind: Kind) -> Self {
        let view = plate(false);
        let icon = mark(kind.symbol(), 14.0);
        let title = label(kind.title(), Style::Head);
        let top = row(&[&icon, &title, &spacer()], 6.0);
        let board = Board::new(Some(kind), false);
        let col = column(&[&top, &board.stage], 8.0);
        stretch(&top, &col, 0.0);
        stretch(&board.stage, &col, 0.0);
        view.addSubview(&col);
        const M: f64 = 16.0;
        activate(&[
            col.topAnchor()
                .constraintEqualToAnchor_constant(&view.topAnchor(), M),
            col.leadingAnchor()
                .constraintEqualToAnchor_constant(&view.leadingAnchor(), M),
            col.trailingAnchor()
                .constraintEqualToAnchor_constant(&view.trailingAnchor(), -M),
            col.bottomAnchor()
                .constraintLessThanOrEqualToAnchor_constant(&view.bottomAnchor(), -M),
        ]);
        Self {
            view,
            board,
            icon,
            kind,
        }
    }

    /// Shows a reading. True when the card needs another height, or is no longer of use.
    pub fn show(&self, d: &Shared) -> bool {
        if self.kind == Kind::Battery {
            let s = super::panel::battery_symbol(&d.now);
            self.icon.setImage(symbol_sized(s, 14.0).as_deref());
        }
        let changed = self.board.show(d);
        let hide = self.board.is_empty();
        let moved = self.view.isHidden() != hide;
        self.view.setHidden(hide);
        changed || moved
    }

    pub fn wants(&self) -> u32 {
        readings::wants(Some(self.kind), false)
    }
}

define_class!(
    /// As many columns of equal cards as fit.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlGrid"]
    #[ivars = Cell<f64>]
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
            let mut y = 12.0;
            // Every row is as tall as its tallest card.
            for r in all.chunks(per as usize) {
                let tall = r
                    .iter()
                    .filter_map(|v| v.subviews().firstObject())
                    .map(|c| c.fittingSize().height + 32.0)
                    .fold(120.0, f64::max)
                    .ceil();
                for (n, v) in r.iter().enumerate() {
                    v.setFrame(rect(20.0 + n as f64 * (each + GAP), y, each, tall));
                }
                y += tall + GAP;
            }
            let h = y - GAP + 20.0;
            if (self.ivars().get() - h).abs() > 0.5 {
                self.ivars().set(h);
                self.invalidateIntrinsicContentSize();
            }
        }

        #[unsafe(method(intrinsicContentSize))]
        fn natural(&self) -> NSSize {
            // SAFETY: an AppKit constant.
            size(unsafe { NSViewNoIntrinsicMetric }, self.ivars().get())
        }
    }
);

pub fn grid(cards: &[Card]) -> Retained<Grid> {
    let t = Grid::alloc(mtm()).set_ivars(Cell::new(600.0));
    // SAFETY: plain init of a view.
    let t: Retained<Grid> =
        unsafe { msg_send![super(t), initWithFrame: rect(0.0, 0.0, 700.0, 600.0)] };
    cards.iter().for_each(|c| t.addSubview(&c.view));
    t
}
