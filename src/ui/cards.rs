//! Readings as cards with a history graph, used in the Overview page and in the menu bar panels.
use super::kit::*;
use crate::fsutil::{human, human_mem, now};
use crate::i18n::tr;
use crate::monitor::{self, Shared, Snap};
use crate::sys::host::Pressure;
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, RefCell};

const LOAD: &str = "Load, 1, 5 and 15 min";

/// Seconds shown in a graph.
const SPAN: i64 = 300;

#[derive(Default)]
pub struct Lines {
    data: RefCell<Vec<Vec<(i64, f32)>>>,
    /// Fixed top of the scale, or 0 to fit the highest value.
    top: Cell<f64>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlGraph"]
    #[ivars = Lines]
    pub struct Graph;

    impl Graph {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _r: NSRect) {
            let b = self.bounds().size;
            let s = self.ivars();
            let data = s.data.borrow();
            let peak = data.iter().flatten().map(|v| f64::from(v.1)).fold(0.0, f64::max);
            let top = if s.top.get() > 0.0 { s.top.get() } else { (peak * 1.15).max(1.0) };
            // The scale: nothing at the bottom, half way, the top.
            NSColor::quaternaryLabelColor().setStroke();
            for k in 0..=2 {
                let y = (f64::from(k) / 2.0 * (b.height - 1.0)).round() + 0.5;
                NSBezierPath::strokeLineFromPoint_toPoint(NSPoint::new(0.0, y), NSPoint::new(b.width, y));
            }
            let t = now();
            for (n, l) in data.iter().enumerate() {
                let x = |at: i64| b.width * (1.0 - (t - at) as f64 / SPAN as f64);
                let y = |v: f32| (f64::from(v) / top).clamp(0.0, 1.0) * (b.height - 3.0) + 1.0;
                // What comes in has the accent colour, what goes out is gray.
                let c = if n == 0 { NSColor::controlAccentColor() } else { NSColor::secondaryLabelColor() };
                // A gap ends one line and starts another.
                for l in l.split(|p| p.1.is_nan()) {
                    let v: Vec<NSPoint> = l.iter().filter(|p| t - p.0 <= SPAN).map(|p| NSPoint::new(x(p.0), y(p.1))).collect();
                    let (Some(first), Some(last)) = (v.first(), v.last()) else { continue };
                    let p = NSBezierPath::new();
                    p.moveToPoint(*first);
                    v[1..].iter().for_each(|q| p.lineToPoint(*q));
                    let fill: Retained<NSBezierPath> = p.copy();
                    fill.lineToPoint(NSPoint::new(last.x, 0.0));
                    fill.lineToPoint(NSPoint::new(first.x, 0.0));
                    fill.closePath();
                    c.colorWithAlphaComponent(0.15).setFill();
                    fill.fill();
                    c.setStroke();
                    p.setLineWidth(1.5);
                    p.setLineJoinStyle(NSLineJoinStyle::Round);
                    p.stroke();
                }
            }
        }
    }
);

impl Graph {
    pub fn new(name: &str, top: f64) -> Retained<Self> {
        let t = Self::alloc(mtm()).set_ivars(Lines {
            top: Cell::new(top),
            ..Default::default()
        });
        // SAFETY: plain init of a view.
        let t: Retained<Self> =
            unsafe { msg_send![super(t), initWithFrame: rect(0.0, 0.0, 200.0, 56.0)] };
        t.setAccessibilityElement(true);
        // SAFETY: an AppKit constant.
        t.setAccessibilityRole(Some(unsafe { NSAccessibilityImageRole }));
        t.setAccessibilityLabel(Some(&ns(&format!(
            "{}, {}",
            tr(name),
            tr("last five minutes")
        ))));
        t
    }
    pub fn show(&self, d: Vec<Vec<(i64, f32)>>) {
        *self.ivars().data.borrow_mut() = d;
        self.setNeedsDisplay(true);
    }
}

define_class!(
    /// One bar per core.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlBars"]
    #[ivars = RefCell<Vec<monitor::Core>>]
    pub struct Bars;

    impl Bars {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _r: NSRect) {
            let c = self.ivars().borrow();
            let b = self.bounds().size;
            let gap = 3.0;
            let w = ((b.width + gap) / c.len().max(1) as f64 - gap).clamp(2.0, 48.0);
            for (n, c) in c.iter().enumerate() {
                let x = n as f64 * (w + gap);
                NSColor::quaternaryLabelColor().setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(x, 0.0, w, b.height), 2.0, 2.0).fill();
                NSColor::controlAccentColor().colorWithAlphaComponent(if c.kind.starts_with('E') { 0.55 } else { 1.0 }).setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(x, 0.0, w, (b.height * c.percent / 100.0).max(1.5)), 2.0, 2.0).fill();
            }
        }
    }
);

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlCard"]
    #[ivars = Cell<bool>]
    pub struct Plate;

    impl Plate {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _r: NSRect) {
            if self.ivars().get() {
                return;
            }
            let b = self.bounds().size;
            let p = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(0.5, 0.5, b.width - 1.0, b.height - 1.0), 12.0, 12.0);
            NSColor::quaternarySystemFillColor().setFill();
            p.fill();
            if NSWorkspace::sharedWorkspace().accessibilityDisplayShouldIncreaseContrast() {
                NSColor::labelColor().setStroke();
                p.stroke();
            }
        }
    }
);

/// A rounded background, or none inside a menu bar panel, which has its own.
pub fn plate(bare: bool) -> Retained<Plate> {
    let t = Plate::alloc(mtm()).set_ivars(Cell::new(bare));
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
            Self::Battery => "Battery",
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
    fn series(self) -> &'static [&'static str] {
        match self {
            Self::Cpu => &["cpu"],
            Self::Gpu => &["gpu"],
            Self::Memory => &["memory"],
            Self::Disk => &["read", "write"],
            Self::Network => &["down", "up"],
            Self::Sensors => &["temperature"],
            Self::Battery => &["battery"],
            Self::Mac => &["power"],
        }
    }
    /// Top of the graph's scale, or 0 to fit what is measured.
    fn top(self) -> f64 {
        match self {
            Self::Cpu | Self::Gpu | Self::Memory | Self::Battery => 100.0,
            Self::Sensors => 110.0,
            Self::Disk | Self::Network | Self::Mac => 0.0,
        }
    }
    /// What the sampler has to measure for it.
    pub fn wants(self) -> u32 {
        match self {
            Self::Gpu => monitor::GPU,
            Self::Disk => monitor::DISKS,
            Self::Sensors => monitor::SENSORS,
            Self::Battery => monitor::BATTERY,
            Self::Mac => monitor::SENSORS | monitor::BLUETOOTH,
            _ => 0,
        }
    }

    /// The big figure and the lines below. None hides the card: this Mac has no such part.
    pub fn facts(self, s: &Snap) -> Option<(String, Vec<(String, String)>)> {
        let line = |a: &str, b: String| (a.to_owned(), b);
        let rate = |b: u64| format!("{}/s", human(b));
        Some(match self {
            Self::Cpu => {
                let mut v: Vec<_> = s
                    .kinds()
                    .into_iter()
                    .map(|(k, n, p)| (format!("{n} {k} cores"), format!("{p:.0}%")))
                    .collect();
                v.push(line(LOAD, s.load.map(|l| format!("{l:.2}")).join("  ")));
                (format!("{:.0}%", s.cpu), v)
            }
            Self::Gpu => {
                let mut v = vec![];
                v.extend(s.gpu_memory.map(|m| line("Memory in use", human_mem(m))));
                v.extend(s.watts.map(|w| line("Power", format!("{:.1} W", w.gpu))));
                v.extend(
                    s.watts
                        .map(|w| line("Neural Engine power", format!("{:.1} W", w.ane))),
                );
                (format!("{:.0}%", s.gpu?), v)
            }
            Self::Memory => {
                let m = &s.memory;
                let p = match m.pressure {
                    Pressure::Normal => "Normal",
                    Pressure::Warning => "High",
                    Pressure::Critical => "Critical",
                    Pressure::Unknown => "Unknown",
                };
                (
                    format!("{} of {}", human_mem(m.used), human_mem(m.total)),
                    vec![
                        line("Pressure", p.into()),
                        line("App memory", human_mem(m.app)),
                        line("Wired", human_mem(m.wired)),
                        line("Compressed", human_mem(m.compressed)),
                        line("Cached files", human_mem(m.cached)),
                        line("Swap used", human_mem(m.swap_used)),
                    ],
                )
            }
            Self::Disk => {
                let mut v = vec![
                    line("Reading", rate(s.disk_read)),
                    line("Writing", rate(s.disk_write)),
                ];
                for d in &s.volumes {
                    v.push((
                        d.name.clone(),
                        format!("{} of {}", human(d.available), human(d.total)),
                    ));
                    if d.purgeable() > 0 {
                        v.push(line("Purgeable, included above", human(d.purgeable())));
                    }
                }
                (
                    s.disk()
                        .map(|d| format!("{} available", human(d.available)))
                        .unwrap_or_default(),
                    v,
                )
            }
            Self::Network => {
                let mut v = vec![];
                for n in &s.net {
                    v.push((
                        format!("{} ({})", n.label, n.name),
                        n.address.clone().unwrap_or_default(),
                    ));
                    v.push(line(
                        "Received and sent since startup",
                        format!("{}, {}", human(n.received), human(n.sent)),
                    ));
                }
                (format!("↓ {}   ↑ {}", rate(s.down), rate(s.up)), v)
            }
            Self::Sensors => {
                let t = &s.temperatures;
                let mut v = vec![];
                for (k, x) in [
                    ("CPU", t.cpu),
                    ("GPU", t.gpu),
                    ("Battery", t.battery),
                    ("Storage", t.storage),
                ] {
                    v.extend(x.map(|x| line(k, format!("{x:.0} °C"))));
                    // macOS switches it and its sensors off while there is nothing to draw.
                    if k == "GPU" && x.is_none() && t.all.iter().any(|(n, _)| n.starts_with("GPU"))
                    {
                        v.push(line(k, "Asleep".into()));
                    }
                }
                for (n, f) in s.fans.iter().enumerate() {
                    let k = if s.fans.len() == 1 {
                        "Fan".to_owned()
                    } else {
                        format!("Fan {}", n + 1)
                    };
                    v.push((
                        k,
                        if f.rpm < 1.0 {
                            "Off".into()
                        } else {
                            format!("{:.0} rpm", f.rpm)
                        },
                    ));
                }
                if v.is_empty() && s.system_watts.is_none() {
                    return None;
                }
                let first = t
                    .cpu
                    .map(|c| format!("{c:.0} °C"))
                    .or(s.system_watts.map(|w| format!("{w:.1} W")))
                    .unwrap_or_else(|| "No reading".into());
                (first, v)
            }
            Self::Battery => {
                let b = s.battery.as_ref()?;
                let mut v = vec![line(
                    "State",
                    if b.charging {
                        "Charging"
                    } else if b.plugged {
                        "On power adapter"
                    } else {
                        "On battery"
                    }
                    .into(),
                )];
                v.extend(
                    b.minutes_left
                        .map(|m| line("Time left", monitor::duration(m as u64 * 60))),
                );
                v.extend(
                    b.minutes_to_full
                        .map(|m| line("Full in", monitor::duration(m as u64 * 60))),
                );
                v.extend(b.health.map(|h| line("Maximum capacity", format!("{h}%"))));
                v.extend(b.cycles.map(|c| line("Cycle count", c.to_string())));
                v.extend(b.watts.map(|w| {
                    line(
                        "Power",
                        format!("{:.1} W {}", w.abs(), if w < 0.0 { "out" } else { "in" }),
                    )
                }));
                v.extend(b.celsius.map(|c| line("Temperature", format!("{c:.0} °C"))));
                (format!("{}%", b.percent), v)
            }
            Self::Mac => {
                let mut v = vec![line("On for", monitor::duration(s.uptime))];
                v.extend(
                    s.watts
                        .and_then(|w| w.cpu)
                        .map(|w| line("CPU power", format!("{w:.1} W"))),
                );
                for b in s.bluetooth.iter().filter(|b| !b.levels.is_empty()) {
                    v.push((
                        b.name.clone(),
                        b.levels
                            .iter()
                            .map(|(k, p)| {
                                if k == "Battery" {
                                    format!("{p}%")
                                } else {
                                    format!("{k} {p}%")
                                }
                            })
                            .collect::<Vec<_>>()
                            .join("  "),
                    ));
                }
                (
                    s.system_watts
                        .map_or_else(|| "On".into(), |w| format!("{w:.1} W in use")),
                    v,
                )
            }
        })
    }
}

pub struct Card {
    pub kind: Kind,
    pub view: Retained<Plate>,
    value: Retained<NSTextField>,
    graph: Retained<Graph>,
    bars: Option<Retained<Bars>>,
    /// How full the disk is.
    level: Option<Retained<NSLevelIndicator>>,
    col: Retained<NSStackView>,
    tall: Cell<f64>,
    icon: Retained<NSImageView>,
    bare: bool,
    lines: Vec<(
        Retained<NSStackView>,
        Retained<NSTextField>,
        Retained<NSTextField>,
    )>,
}

impl Card {
    /// Puts something in front of the title, in the same line.
    pub fn lead(&self, v: &NSView) {
        if let Some(r) = self
            .col
            .arrangedSubviews()
            .firstObject()
            .and_then(|r| r.downcast::<NSStackView>().ok())
        {
            r.insertArrangedSubview_atIndex(v, 0);
        }
    }

    pub fn new(kind: Kind, bare: bool) -> Self {
        let view = plate(bare);
        let icon = if bare {
            super::panel::glyph(kind.symbol(), 14.0)
        } else {
            mark(kind.symbol(), 14.0)
        };
        let t = label(kind.title(), Style::Head);
        let sp = spacer();
        let value = label("", Style::Body);
        value.setFont(Some(&display(if kind == Kind::Network && bare {
            15.0
        } else {
            20.0
        })));
        yields(&value);
        let top = row(&[&icon, &t, &sp], 6.0);
        let graph = Graph::new(kind.title(), kind.top());
        height(&graph, 44.0);
        let col = column(&[&top, &value, &graph], 8.0);
        col.setCustomSpacing_afterView(4.0, &top);
        height(&value, 26.0);
        stretch(&top, &col, 0.0);
        stretch(&value, &col, 0.0);
        stretch(&graph, &col, 0.0);
        let bars = (kind == Kind::Cpu).then(|| {
            let b = Bars::alloc(mtm()).set_ivars(RefCell::default());
            // SAFETY: plain init of a view.
            let b: Retained<Bars> =
                unsafe { msg_send![super(b), initWithFrame: rect(0.0, 0.0, 200.0, 26.0)] };
            height(&b, 26.0);
            b.setAccessibilityElement(true);
            b.setAccessibilityLabel(Some(&ns(&tr("Use of each core"))));
            col.addArrangedSubview(&b);
            stretch(&b, &col, 0.0);
            b
        });
        let level = (kind == Kind::Disk).then(|| {
            let l = fullness();
            col.insertArrangedSubview_atIndex(&l, 2);
            stretch(&l, &col, 0.0);
            l
        });
        let lines = (0..if bare { 10 } else { 6 })
            .map(|_| {
                let (a, b) = (label("", Style::Small), label("", Style::Small));
                b.setFont(Some(&digits(11.0)));
                b.setTextColor(Some(&NSColor::labelColor()));
                b.setAlignment(NSTextAlignment::Right);
                yields(&a);
                if bare {
                    // Gray text is hard to read on glass.
                    super::panel::faint(&a);
                }
                let sp = spacer();
                let r = row(&[&a, &sp, &b], 6.0);
                r.setHidden(true);
                col.addArrangedSubview(&r);
                stretch(&r, &col, 0.0);
                col.setCustomSpacing_afterView(3.0, &r);
                (r, a, b)
            })
            .collect();
        let m = if bare { 12.0 } else { 16.0 };
        view.addSubview(&col);
        activate(&[
            col.topAnchor()
                .constraintEqualToAnchor_constant(&view.topAnchor(), m),
            col.leadingAnchor()
                .constraintEqualToAnchor_constant(&view.leadingAnchor(), m),
            col.trailingAnchor()
                .constraintEqualToAnchor_constant(&view.trailingAnchor(), -m),
            if bare {
                col.bottomAnchor()
                    .constraintEqualToAnchor_constant(&view.bottomAnchor(), -m)
            } else {
                col.bottomAnchor()
                    .constraintLessThanOrEqualToAnchor_constant(&view.bottomAnchor(), -m)
            },
        ]);
        Self {
            kind,
            view,
            value,
            graph,
            bars,
            level,
            col,
            tall: Cell::new(0.0),
            icon,
            bare,
            lines,
        }
    }

    /// Did the last reading change how tall the card has to be?
    pub fn grew(&self) -> bool {
        let h = self.col.fittingSize().height;
        self.tall.replace(h) != h
    }

    /// Shows a reading. False when this Mac has no such part.
    pub fn show(&self, d: &Shared) -> bool {
        if self.kind == Kind::Battery {
            let s = super::panel::battery_symbol(&d.now);
            self.icon.setImage(symbol_sized(s, 14.0).as_deref());
        }
        let Some((v, l)) = self.kind.facts(&d.now) else {
            return false;
        };
        set(&self.value, &v);
        // SAFETY: a string is a valid value.
        unsafe { self.graph.setAccessibilityValue(Some(&ns(&tr(&v)))) };
        self.graph
            .show(self.kind.series().iter().map(|k| d.series(k)).collect());
        if let (Some(l), Some(v)) = (&self.level, d.now.disk()) {
            l.setDoubleValue(100.0 - v.available as f64 / v.total.max(1) as f64 * 100.0);
        }
        if let Some(b) = &self.bars {
            let each = ns(&d
                .now
                .cores
                .iter()
                .map(|c| format!("{:.0}%", c.percent))
                .collect::<Vec<_>>()
                .join(", "));
            // SAFETY: a string is a valid value.
            unsafe { b.setAccessibilityValue(Some(&each)) };
            b.ivars().replace(d.now.cores.clone());
            b.setNeedsDisplay(true);
        }
        // What does not fit is counted, not dropped in silence.
        let mut l = l;
        if self.bare {
            // Three figures that only administrators know how to read.
            l.retain(|(k, _)| k != LOAD);
        }
        let room = self.lines.len();
        if l.len() > room {
            let more = format!("{} more", l.len() - room + 1);
            l.truncate(room - 1);
            l.push((more, String::new()));
        }
        for (n, (r, a, b)) in self.lines.iter().enumerate() {
            r.setHidden(n >= l.len());
            if let Some((k, v)) = l.get(n) {
                set(a, k);
                set(b, v);
            }
        }
        true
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
