//! Draws the groups of `readings`: one kind of row, one kind of graph, everywhere the same.
use super::cards::Kind;
use super::kit::*;
use super::panel::{Tap, faint, glyph};
use super::readings::{self, Block, By, Does, Hue, Plot, Row, See, Shape, Tone};
use super::{app, env, mac};
use crate::fsutil::{human_mem, now};
use crate::health;
use crate::i18n::tr;
use crate::monitor::{Core, Group, Shared, Snap};
use crate::settings::Layout;
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

/// Seconds shown in a graph.
const SPAN: i64 = 300;
/// From the edge of a row to what is in it. The light under the pointer reaches the edge.
const PAD: f64 = 8.0;
/// The place of an arrow or symbol in front of a name.
const SLOT: f64 = 16.0;
const LINE: f64 = 27.0;
/// Apps that are always listed, and those that a row unfolds.
const LISTED: usize = 5;
const UNFOLDED: usize = 4;

// ---- colours ----

/// A colour that is one in light and another in dark surroundings.
fn dynamic(light: [f64; 3], dark: [f64; 3]) -> Retained<NSColor> {
    let of = |[r, g, b]: [f64; 3]| NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, 1.0);
    let (light, dark) = (of(light), of(dark));
    let pick = block2::RcBlock::new(move |a: std::ptr::NonNull<NSAppearance>| {
        // SAFETY: AppKit passes a live appearance; the names are constants.
        let is_dark = unsafe {
            let names = NSArray::from_slice(&[NSAppearanceNameAqua, NSAppearanceNameDarkAqua]);
            a.as_ref()
                .bestMatchFromAppearancesWithNames(&names)
                .is_some_and(|n| &*n == NSAppearanceNameDarkAqua)
        };
        let c = if is_dark { &dark } else { &light };
        std::ptr::NonNull::from(&**c)
    });
    // SAFETY: the block returns one of the colours it owns.
    unsafe { NSColor::colorWithName_dynamicProvider(None, &pick) }
}

pub fn color(h: Hue) -> Retained<NSColor> {
    match h {
        Hue::Cpu => NSColor::systemBlueColor(),
        Hue::Gpu => NSColor::systemPurpleColor(),
        Hue::Memory => NSColor::systemTealColor(),
        Hue::Battery => NSColor::systemGreenColor(),
        Hue::Power => NSColor::systemIndigoColor(),
        Hue::Storage => NSColor::systemGrayColor(),
        Hue::In => NSColor::systemCyanColor(),
        Hue::Out => NSColor::systemIndigoColor(),
    }
}

/// The colour of a kind for figures: they need more contrast than a graph.
pub fn ink(h: Hue) -> Retained<NSColor> {
    match h {
        Hue::Cpu => dynamic([0.0, 0.33, 0.80], [0.45, 0.72, 1.0]),
        Hue::Gpu => dynamic([0.50, 0.14, 0.68], [0.84, 0.62, 1.0]),
        Hue::Memory => dynamic([0.0, 0.40, 0.45], [0.38, 0.86, 0.88]),
        Hue::Battery => dynamic([0.0, 0.42, 0.14], [0.30, 0.86, 0.45]),
        Hue::Power | Hue::Out => dynamic([0.28, 0.25, 0.72], [0.68, 0.67, 1.0]),
        Hue::Storage => dynamic([0.32, 0.32, 0.35], [0.80, 0.80, 0.82]),
        Hue::In => dynamic([0.0, 0.39, 0.58], [0.45, 0.82, 1.0]),
    }
}

/// The colour of a figure that says something is wrong.
pub fn warning() -> Retained<NSColor> {
    dynamic([0.78, 0.33, 0.0], [1.0, 0.62, 0.18])
}

/// Words need more contrast than a bar does, above all on light glass.
fn tone(t: Tone) -> Retained<NSColor> {
    match t {
        Tone::Good => dynamic([0.0, 0.42, 0.14], [0.30, 0.86, 0.45]),
        Tone::Warn => dynamic([0.62, 0.30, 0.0], [1.0, 0.68, 0.25]),
        Tone::Bad => dynamic([0.74, 0.06, 0.08], [1.0, 0.45, 0.42]),
    }
}

// ---- bar ----

#[derive(Default)]
pub struct Level {
    part: Cell<f64>,
    warn: Cell<bool>,
    hue: Cell<Option<Hue>>,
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
            let s = self.ivars();
            let bar = |w: f64| {
                let r = b.height / 2.0;
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(0.0, 0.0, w, b.height), r, r).fill();
            };
            NSColor::labelColor().colorWithAlphaComponent(0.13).setFill();
            bar(b.width);
            let part = s.part.get().clamp(0.0, 1.0);
            if part <= 0.0 {
                return;
            }
            if s.warn.get() {
                NSColor::systemOrangeColor().setFill();
            } else {
                s.hue.get().map_or_else(NSColor::controlAccentColor, color).setFill();
            }
            bar((b.width * part).max(b.height));
        }
    }
);

fn meter() -> Retained<Meter> {
    let t = Meter::alloc(mtm()).set_ivars(Level::default());
    // SAFETY: plain init of a view.
    let t: Retained<Meter> =
        unsafe { msg_send![super(t), initWithFrame: rect(0.0, 0.0, 100.0, 6.0)] };
    height(&t, 6.0);
    t
}

// ---- graph ----

#[derive(Default)]
pub struct Drawn(RefCell<Option<Plot>>);

define_class!(
    /// The last minutes of a reading. A dashed line marks the top of the scale and says what it is.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlGraph"]
    #[ivars = Drawn]
    pub struct Graph;

    impl Graph {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _r: NSRect) {
            if let Some(p) = &*self.ivars().0.borrow() {
                self.paint(p);
            }
        }
    }
);

fn peak(p: &Plot) -> f64 {
    p.lines
        .iter()
        .flat_map(|l| &l.1)
        .map(|v| f64::from(v.1))
        .fold(0.0, f64::max)
}

impl Graph {
    fn new(name: &str) -> Retained<Self> {
        let t = Self::alloc(mtm()).set_ivars(Drawn::default());
        // SAFETY: plain init of a view.
        let t: Retained<Self> =
            unsafe { msg_send![super(t), initWithFrame: rect(0.0, 0.0, 200.0, 40.0)] };
        // The oldest line begins a little before the edge.
        t.setClipsToBounds(true);
        height(&t, 40.0);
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

    fn paint(&self, p: &Plot) {
        let b = self.bounds().size;
        let (top, text) = p.scale.top(peak(p));
        // SAFETY: a font and a colour are the right values for these keys.
        let look = unsafe {
            NSDictionary::<NSString, objc2::runtime::AnyObject>::from_slices(
                &[NSFontAttributeName, NSForegroundColorAttributeName],
                &[&*digits(9.0), &*NSColor::secondaryLabelColor()],
            )
        };
        let text = ns(&tr(&text));
        // SAFETY: only the attributes above.
        let z = unsafe { text.sizeWithAttributes(Some(&look)) };
        // The label stands in line with the figures above it, and the dashes run up to it.
        let ceiling = (b.height - z.height / 2.0).floor() - 0.5;
        // SAFETY: as above.
        unsafe {
            text.drawAtPoint_withAttributes(
                NSPoint::new(b.width - z.width, b.height - z.height),
                Some(&look),
            );
        }
        let level = |y: f64, to: f64, dashed: bool| {
            let l = NSBezierPath::new();
            l.moveToPoint(NSPoint::new(0.0, y));
            l.lineToPoint(NSPoint::new(to, y));
            if dashed {
                let d = [2.0, 3.0];
                // SAFETY: two lengths, as said.
                unsafe { l.setLineDash_count_phase(d.as_ptr(), 2, 0.0) };
            }
            l.stroke();
        };
        NSColor::tertiaryLabelColor().setStroke();
        level(ceiling, b.width - z.width - 4.0, true);
        level(0.5, b.width, false);
        let t = now();
        let x = |at: i64| b.width * (1.0 - (t - at) as f64 / SPAN as f64);
        let y = |v: f32| (f64::from(v) / top).clamp(0.0, 1.0) * (ceiling - 2.0) + 1.5;
        for (n, (hue, l)) in p.lines.iter().enumerate() {
            let c = color(*hue);
            // A gap ends one line and starts another.
            for l in l.split(|p| p.1.is_nan()) {
                // One reading before the edge, so that the line comes from outside.
                let from = l.iter().rposition(|p| t - p.0 > SPAN).unwrap_or(0);
                let v: Vec<NSPoint> = l[from.min(l.len())..]
                    .iter()
                    .map(|p| NSPoint::new(x(p.0), y(p.1)))
                    .collect();
                let (Some(first), Some(last)) = (v.first(), v.last()) else {
                    continue;
                };
                let path = NSBezierPath::new();
                path.moveToPoint(*first);
                v[1..].iter().for_each(|q| path.lineToPoint(*q));
                // The second line is told apart without colour too: it is dashed and not filled.
                if n == 0 {
                    let fill: Retained<NSBezierPath> = path.copy();
                    fill.lineToPoint(NSPoint::new(last.x, 0.0));
                    fill.lineToPoint(NSPoint::new(first.x, 0.0));
                    fill.closePath();
                    c.colorWithAlphaComponent(0.18).setFill();
                    fill.fill();
                } else {
                    let d = [4.0, 2.0];
                    // SAFETY: two lengths, as said.
                    unsafe { path.setLineDash_count_phase(d.as_ptr(), 2, 0.0) };
                }
                c.setStroke();
                path.setLineWidth(1.5);
                path.setLineJoinStyle(NSLineJoinStyle::Round);
                path.stroke();
            }
        }
    }

    fn show(&self, p: &Plot) {
        let last = |l: &[(i64, f32)]| l.last().filter(|v| !v.1.is_nan()).map(|v| f64::from(v.1));
        let now: Vec<String> = p
            .lines
            .iter()
            .filter_map(|l| last(&l.1))
            .map(|v| p.scale.say(v))
            .collect();
        let say = if now.is_empty() {
            tr("No readings yet")
        } else {
            format!(
                "{}, {}",
                now.join(", "),
                tr(&format!("highest {}", p.scale.say(peak(p))))
            )
        };
        // SAFETY: a string is a valid value.
        unsafe { self.setAccessibilityValue(Some(&ns(&say))) };
        *self.ivars().0.borrow_mut() = Some(p.clone());
        self.setNeedsDisplay(true);
    }
}

define_class!(
    /// One bar per core. Those that save power are lighter.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlBars"]
    #[ivars = RefCell<Vec<Core>>]
    pub struct Bars;

    impl Bars {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _r: NSRect) {
            let c = self.ivars().borrow();
            let b = self.bounds().size;
            let gap = if c.len() > 16 { 2.0 } else { 4.0 };
            let w = ((b.width + gap) / c.len().max(1) as f64 - gap).max(2.0);
            let shape = |x: f64, h: f64| {
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(x, 0.0, w, h), 2.0, 2.0).fill();
            };
            for (n, c) in c.iter().enumerate() {
                let x = n as f64 * (w + gap);
                NSColor::labelColor().colorWithAlphaComponent(0.13).setFill();
                shape(x, b.height);
                color(Hue::Cpu).colorWithAlphaComponent(if c.kind.starts_with('E') { 0.55 } else { 1.0 }).setFill();
                shape(x, (b.height * c.percent / 100.0).max(1.5));
            }
        }
    }
);

fn bars() -> Retained<Bars> {
    let b = Bars::alloc(mtm()).set_ivars(RefCell::default());
    // SAFETY: plain init of a view.
    let b: Retained<Bars> =
        unsafe { msg_send![super(b), initWithFrame: rect(0.0, 0.0, 200.0, 26.0)] };
    height(&b, 26.0);
    b.setAccessibilityElement(true);
    // SAFETY: an AppKit constant.
    b.setAccessibilityRole(Some(unsafe { NSAccessibilityImageRole }));
    b.setAccessibilityLabel(Some(&ns(&tr("Use of each core"))));
    b
}

// ---- who uses the most ----

/// One entry of a list of apps.
#[derive(Clone, Debug)]
struct Most {
    key: String,
    name: String,
    icon: Option<PathBuf>,
    value: f64,
    /// For traffic: what came in and what went out.
    net: (u64, u64),
    group: Option<Group>,
}

/// Who uses the most. Parts of macOS count as one: nobody can do anything about "WindowServer".
/// CPU is given as a share of the whole Mac, like the figure above it.
fn most(s: &Snap, by: By) -> Vec<Most> {
    let cores = s.cores.len().max(1) as f64;
    let value = |g: &Group| match by {
        By::Cpu => g.cpu / cores,
        By::Memory => g.mem as f64,
        By::Gpu => g.gpu,
        By::Power => g.watts,
        By::Net => (g.net.down + g.net.up) as f64,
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
            net: (g.net.down, g.net.up),
            group: Some(g.clone()),
        })
        .collect();
    // What the processes of macOS take from the battery cannot be read.
    if by != By::Power && !system.is_empty() {
        v.push(Most {
            key: "macOS".into(),
            name: "macOS".into(),
            icon: None,
            value: system.iter().map(|g| value(g)).sum(),
            net: system
                .iter()
                .fold((0, 0), |n, g| (n.0 + g.net.down, n.1 + g.net.up)),
            group: None,
        });
    }
    v
}

/// One line that can be clicked: an app.
struct Line {
    tap: Retained<Tap>,
    icon: Retained<NSImageView>,
    name: Retained<NSTextField>,
    value: Retained<NSTextField>,
    /// What the icon shows now, so that it is loaded once.
    shows: RefCell<Option<Option<PathBuf>>>,
    group: Rc<RefCell<Option<Group>>>,
}

/// The apps that use the most of one thing.
struct Ranking {
    by: By,
    view: Retained<NSStackView>,
    lines: Vec<Line>,
    /// Averages over the last readings: the order must not jump about.
    calm: RefCell<HashMap<String, f64>>,
    order: RefCell<Vec<String>>,
    serial: Cell<u64>,
    /// Readings seen. The first has nothing to compare with.
    seen: Cell<u32>,
}

impl Ranking {
    fn new(by: By, count: usize, inset: f64) -> Self {
        let view = column(&[], 0.0);
        let lines: Vec<Line> = (0..count)
            .map(|n| {
                let group: Rc<RefCell<Option<Group>>> = Rc::default();
                let g = group.clone();
                let tap = Tap::new(&format!("app {n} {by:?}"), false, move || {
                    let g = g.borrow().clone();
                    super::panel::then(move || match (&g, app()) {
                        (Some(g), _) => mac::show_app_usage(g),
                        (None, Some(a)) => a.go("processes"),
                        _ => {}
                    });
                });
                let icon = image_view(None);
                width(&icon, 18.0);
                let (name, value) = (label("", Style::Body), label("", Style::Body));
                value.setFont(Some(&digits(12.0)));
                yields(&name);
                let r = row(&[&icon, &name, &spacer(), &value], 7.0);
                fill(&r, &tap, [0.0, inset, 0.0, PAD]);
                height(&tap, 25.0);
                view.addArrangedSubview(&tap);
                stretch(&tap, &view, 0.0);
                Line {
                    tap,
                    icon,
                    name,
                    value,
                    shows: RefCell::default(),
                    group,
                }
            })
            .collect();
        Self {
            by,
            view,
            lines,
            calm: RefCell::default(),
            order: RefCell::default(),
            serial: Cell::new(u64::MAX),
            seen: Cell::new(0),
        }
    }

    fn say(&self, m: &Most) -> String {
        match self.by {
            By::Cpu | By::Gpu => format!("{:.1}%", m.value),
            By::Memory => human_mem(m.value as u64),
            By::Power => format!("{:.1} W", m.value),
            By::Net => format!(
                "↓ {}  ↑ {}",
                readings::rate(m.net.0),
                readings::rate(m.net.1)
            ),
        }
    }

    fn clear(l: &Line) {
        l.tap.setEnabled(false);
        set_name(&l.name, " ");
        set_name(&l.value, " ");
        l.icon.setImage(None);
        l.shows.take();
        l.group.take();
    }

    fn show(&self, d: &Shared) {
        let s = &d.now;
        if self.serial.replace(d.serial) == d.serial {
            return;
        }
        let asked = s.asked & self.by.wants() == self.by.wants();
        if asked {
            self.seen.set(self.seen.get() + 1);
        }
        let mut v = most(s, self.by);
        // What is less than the last digit is nothing.
        let least = match self.by {
            By::Cpu | By::Gpu | By::Power => 0.05,
            By::Memory | By::Net => 1.0,
        };
        let mut calm = self.calm.borrow_mut();
        for m in &mut v {
            m.value = calm.get(&m.key).map_or(m.value, |o| (o + m.value) / 2.0);
        }
        if asked {
            *calm = v.iter().map(|m| (m.key.clone(), m.value)).collect();
        }
        v.retain(|m| m.value >= least);
        if v.is_empty() {
            self.lines.iter().for_each(Self::clear);
            self.order.borrow_mut().clear();
            let l = &self.lines[0];
            let first = !asked || self.seen.get() < 3;
            set(
                &l.name,
                if first {
                    "Measuring…"
                } else {
                    "Nothing right now"
                },
            );
            return;
        }
        let mut order = self.order.borrow_mut();
        // Nothing moves away from under the pointer.
        let held = self.lines.iter().any(|l| l.tap.touched());
        if !held || order.is_empty() {
            v.sort_by(|a, b| b.value.total_cmp(&a.value));
            *order = v
                .iter()
                .take(self.lines.len())
                .map(|m| m.key.clone())
                .collect();
        }
        for (n, l) in self.lines.iter().enumerate() {
            let m = order.get(n).and_then(|k| v.iter().find(|m| m.key == *k));
            let Some(m) = m else {
                // It has ended. Its line stays empty until the pointer is elsewhere.
                Self::clear(l);
                continue;
            };
            l.tap.setEnabled(true);
            let value = tr(&self.say(m));
            set_name(&l.name, &m.name);
            set_name(&l.value, &value);
            l.tap
                .setAccessibilityLabel(Some(&ns(&format!("{}, {value}", m.name))));
            if l.shows.borrow().as_ref() != Some(&m.icon) {
                l.icon.setImage(
                    match &m.icon {
                        Some(p) => Some(file_icon(p, 18.0)),
                        None if m.group.is_none() => symbol_sized("desktopcomputer", 13.0),
                        None => symbol_sized("terminal", 13.0),
                    }
                    .as_deref(),
                );
                l.icon.setContentTintColor(Some(&NSColor::labelColor()));
                *l.shows.borrow_mut() = Some(m.icon.clone());
            }
            l.group.borrow_mut().clone_from(&m.group);
        }
    }
}

// ---- a row ----

/// The same for a group: its id, whether its name stands above it, its list of apps, its rows.
type Built = (&'static str, bool, Option<By>, Vec<Build>);

/// What decides how a row is built. While it stays the same, only texts and bars change.
#[derive(Clone, Debug, PartialEq)]
struct Build {
    id: String,
    shape: Shape,
    note: bool,
    word: bool,
    bar: bool,
    plot: bool,
    cores: bool,
    does: u8,
    open: bool,
    picked: bool,
    eject: bool,
    list: usize,
}

struct Shown {
    name: Retained<NSTextField>,
    note: Retained<NSTextField>,
    value: Retained<NSTextField>,
    dot: Retained<NSImageView>,
    word: Retained<NSTextField>,
    meter: Option<Retained<Meter>>,
    graph: Option<Retained<Graph>>,
    bars: Option<Retained<Bars>>,
    apps: Option<Ranking>,
    list: Vec<(Retained<NSTextField>, Retained<NSTextField>)>,
    /// Speaks for the whole row.
    face: View,
    front: Option<Retained<NSImageView>>,
}

/// A small sign in the colour of a line in the graph: a dot, or a ring for the dashed one.
fn swatch(h: Hue) -> Retained<NSImageView> {
    let v = image_view(
        symbol_sized(
            if h == Hue::Out {
                "circle"
            } else {
                "circle.fill"
            },
            7.0,
        )
        .as_deref(),
    );
    v.setContentTintColor(Some(&color(h)));
    v
}

pub struct Board {
    pub view: Retained<NSStackView>,
    kind: Option<Kind>,
    panel: bool,
    /// The groups as they are built now.
    built: RefCell<Vec<Built>>,
    rows: RefCell<HashMap<String, Shown>>,
    lists: RefCell<Vec<Ranking>>,
    last: RefCell<Vec<Block>>,
    open: RefCell<HashSet<String>>,
    disk: RefCell<Option<PathBuf>>,
    layout: RefCell<Layout>,
    me: Weak<Board>,
}

fn build(r: &Row, open: bool) -> Build {
    Build {
        id: r.id.clone(),
        shape: r.shape,
        note: !r.note.is_empty(),
        word: r.word.is_some(),
        bar: r.bar.is_some(),
        plot: r.plot.is_some(),
        cores: !r.cores.is_empty(),
        does: match r.does {
            Does::Nothing => 0,
            Does::Apps(_) => 1,
            Does::List(_) => 2,
            Does::Go(_) => 3,
            Does::Pick(_) => 4,
        },
        open,
        picked: r.picked,
        eject: r.eject.is_some(),
        list: match &r.does {
            Does::List(v) if open => v.len(),
            _ => 0,
        },
    }
}

impl Board {
    pub fn new(kind: Option<Kind>, panel: bool) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            view: column(&[], 0.0),
            kind,
            panel,
            built: RefCell::default(),
            rows: RefCell::default(),
            lists: RefCell::default(),
            last: RefCell::default(),
            open: RefCell::default(),
            disk: RefCell::default(),
            layout: RefCell::default(),
            me: me.clone(),
        })
    }

    pub fn arrange(&self, l: &Layout) {
        self.layout.borrow_mut().clone_from(l);
    }

    pub fn is_empty(&self) -> bool {
        self.last.borrow().is_empty()
    }

    /// Every group of this Mac in the user's order, those that are hidden among them.
    pub fn all(&self, d: &Shared) -> Vec<Block> {
        let see = See {
            panel: self.panel,
            disk: self.disk.borrow().clone(),
        };
        readings::ordered(readings::blocks(self.kind, d, &see), &self.layout.borrow())
    }

    pub fn wants(&self) -> u32 {
        // Lists of apps are read only while they are open.
        let lists = self.lists.borrow();
        let rows = self.rows.borrow();
        let shown = rows.values().filter_map(|r| r.apps.as_ref());
        shown
            .chain(lists.iter())
            .fold(readings::wants(self.kind, self.panel), |w, l| {
                w | l.by.wants()
            })
    }

    /// Shows a reading. True when it was built anew, so its height may differ.
    pub fn show(&self, d: &Shared) -> bool {
        let mut all = self.all(d);
        let hidden = self.layout.borrow().hidden.clone();
        all.retain(|b| !hidden.iter().any(|h| h == b.id));
        let open = self.open.borrow();
        let want: Vec<_> = all
            .iter()
            .map(|b| {
                let rows = b
                    .rows
                    .iter()
                    .map(|r| build(r, open.contains(&r.id)))
                    .collect();
                (b.id, b.titled, b.apps, rows)
            })
            .collect();
        drop(open);
        let anew = *self.built.borrow() != want;
        if anew {
            self.rebuild(&all, &want);
            *self.built.borrow_mut() = want;
        }
        for r in all.iter().flat_map(|b| &b.rows) {
            if let Some(v) = self.rows.borrow().get(&r.id) {
                v.fill_in(r, d);
            }
        }
        self.lists.borrow().iter().for_each(|l| l.show(d));
        *self.last.borrow_mut() = all;
        anew
    }

    fn rebuild(&self, all: &[Block], want: &[Built]) {
        // The keyboard stays where it was.
        let focus = self.view.window().and_then(|w| {
            let b = w.firstResponder()?.downcast::<NSButton>().ok()?;
            b.isDescendantOf(&self.view)
                .then(|| NSAccessibility::accessibilityIdentifier(&*b))?
        });
        for v in &self.view.arrangedSubviews() {
            v.removeFromSuperview();
        }
        let mut rows = HashMap::new();
        let mut lists = vec![];
        for (n, (b, w)) in all.iter().zip(want).enumerate() {
            if n > 0 {
                let l = line();
                let l = self.add(&l, PAD);
                self.view.setCustomSpacing_afterView(5.0, &l);
            }
            if b.titled {
                let t = label(b.name, Style::Small);
                // SAFETY: an AppKit constant.
                let f = unsafe { NSFont::systemFontOfSize_weight(11.0, NSFontWeightSemibold) };
                t.setFont(Some(&f));
                faint(&t);
                let r = row(&[&t], 0.0);
                height(&r, 20.0);
                self.add(&r, PAD);
            }
            let mut k = 0;
            while k < b.rows.len() {
                let pair = b.rows[k].shape == Shape::Half
                    && b.rows.get(k + 1).is_some_and(|r| r.shape == Shape::Half);
                let these = &b.rows[k..k + 1 + usize::from(pair)];
                let made: Vec<Shown> = these
                    .iter()
                    .zip(&w.3[k..])
                    .map(|(r, w)| self.make(r, w))
                    .collect();
                let faces: Vec<&NSView> = made.iter().map(|m| &*m.face).collect();
                if let [one] = faces[..] {
                    self.add(one, 0.0);
                } else {
                    let two = row(&faces, 0.0);
                    two.setDistribution(NSStackViewDistribution::FillEqually);
                    self.add(&two, 0.0);
                }
                for m in &made {
                    self.below(m);
                }
                for (r, m) in these.iter().zip(made) {
                    rows.insert(r.id.clone(), m);
                }
                k += these.len();
            }
            if let Some(by) = b.apps {
                let l = Ranking::new(by, LISTED, PAD);
                self.add(&l.view, 0.0);
                lists.push(l);
            }
            if let Some(v) = self.view.arrangedSubviews().lastObject() {
                self.view.setCustomSpacing_afterView(6.0, &v);
            }
        }
        *self.rows.borrow_mut() = rows;
        *self.lists.borrow_mut() = lists;
        if let (Some(id), Some(w)) = (focus, self.view.window())
            && let Some(b) = find(&self.view, &id)
        {
            w.makeFirstResponder(Some(&b));
        }
    }

    fn add(&self, v: &NSView, margin: f64) -> Retained<NSView> {
        if margin > 0.0 {
            let r = column(&[v], 0.0);
            stretch(v, &r, 0.0);
            let all = NSView::new(mtm());
            fill(&r, &all, [0.0, margin, 0.0, margin]);
            self.view.addArrangedSubview(&all);
            stretch(&all, &self.view, 0.0);
            all
        } else {
            self.view.addArrangedSubview(v);
            stretch(v, &self.view, 0.0);
            retain(v)
        }
    }

    /// What belongs to a row and stands under it: the cores, the graph, the apps, the list.
    fn below(&self, m: &Shown) {
        if let Some(b) = &m.bars {
            self.add(b, PAD);
        }
        if let Some(g) = &m.graph {
            self.add(g, PAD);
        }
        if let Some(a) = &m.apps {
            self.add(&a.view, 0.0);
        }
        for (a, b) in &m.list {
            let r = row(&[&spacer_of(SLOT), a, &spacer(), b], 7.0);
            height(&r, 21.0);
            self.add(&r, PAD);
        }
    }

    /// The row was pressed.
    fn act(&self, id: &str) {
        let does = self
            .last
            .borrow()
            .iter()
            .flat_map(|b| &b.rows)
            .find(|r| r.id == id)
            .map(|r| r.does.clone());
        match does {
            Some(Does::Apps(_) | Does::List(_)) => {
                let mut o = self.open.borrow_mut();
                if !o.remove(id) {
                    o.insert(id.to_owned());
                }
            }
            Some(Does::Pick(p)) => *self.disk.borrow_mut() = Some(p),
            Some(Does::Go(k)) => return super::menubar::turn(Some(k)),
            _ => return,
        }
        if let Some(a) = app() {
            a.redraw();
        }
    }

    fn make(&self, r: &Row, w: &Build) -> Shown {
        let big = r.shape == Shape::Big;
        let name = label("", Style::Body);
        let note = label("", Style::Small);
        let value = label("", Style::Body);
        value.setAlignment(NSTextAlignment::Right);
        let word = label("", Style::Body);
        let dot = image_view(None);
        yields(&name);
        yields(&note);
        faint(&note);
        value.setFont(Some(&display(match r.shape {
            Shape::Big => 26.0,
            Shape::Half => 16.0,
            Shape::Line => 13.0,
            _ => 12.0,
        })));
        if matches!(r.shape, Shape::Small | Shape::Wide) {
            value.setFont(Some(&digits(12.0)));
        }
        if r.shape == Shape::Small {
            name.setFont(Some(&digits(12.0)));
            faint(&name);
        }
        let bar = w.bar.then(meter);
        if let Some(b) = &bar {
            b.ivars().hue.set(r.hue);
        }

        // In front: an arrow that unfolds, the mark of the chosen disk, or a symbol.
        let folds = matches!(r.does, Does::Apps(_) | Does::List(_));
        let front: Option<Retained<NSImageView>> = if folds {
            let a = glyph(
                if w.open {
                    "chevron.down"
                } else {
                    "chevron.right"
                },
                9.0,
            );
            a.setAlphaValue(0.7);
            Some(a)
        } else if matches!(r.does, Does::Pick(_)) {
            Some(glyph(
                if r.picked {
                    "circle.inset.filled"
                } else {
                    "circle"
                },
                11.0,
            ))
        } else if r.shape == Shape::Half {
            None
        } else if let Some(s) = sign(&r.id) {
            let i = glyph(s, 12.0);
            if let Some(h) = r.hue.or_else(|| hue_of(&r.id)) {
                i.setContentTintColor(Some(&color(h)));
            }
            Some(i)
        } else {
            None
        };
        let slot = NSView::new(mtm());
        width(&slot, SLOT);
        if let Some(f) = &front {
            super::panel::centre(f, &slot);
        }

        let state = row(&[&dot, &word], 4.0);
        state.setHidden(!w.word);
        let words = column(&[&name], 0.0);
        if w.note {
            words.addArrangedSubview(&note);
        }
        let inner: View = match r.shape {
            Shape::Half => {
                let top = row(&[], 5.0);
                if let Some(h) = r.hue {
                    top.addArrangedSubview(&swatch(h));
                }
                name.setFont(Some(&font(Style::Small)));
                faint(&name);
                top.addArrangedSubview(&name);
                up(&column(&[&top, &value], 1.0))
            }
            Shape::Big => {
                let top = row(&[&words, &state, &spacer(), &value], 8.0);
                let c = column(&[&top], 5.0);
                stretch(&top, &c, 0.0);
                if let Some(b) = &bar {
                    c.addArrangedSubview(b);
                    stretch(b, &c, 0.0);
                }
                up(&c)
            }
            Shape::Wide => {
                let top = row(&[], 7.0);
                if front.is_some() {
                    top.addArrangedSubview(&slot);
                }
                for v in [&*name as &NSView, &spacer(), &value] {
                    top.addArrangedSubview(v);
                }
                if let Some(p) = &r.eject {
                    top.addArrangedSubview(&eject(p.clone(), &r.name));
                }
                let c = column(&[&top], 5.0);
                stretch(&top, &c, 0.0);
                if let Some(b) = &bar {
                    c.addArrangedSubview(b);
                    stretch(b, &c, 0.0);
                }
                up(&c)
            }
            Shape::Line | Shape::Small => {
                let l = row(&[&slot, &name], 7.0);
                match &bar {
                    Some(b) => {
                        width(&name, 74.0);
                        activate(&[value
                            .widthAnchor()
                            .constraintGreaterThanOrEqualToConstant(76.0)]);
                        l.addArrangedSubview(b);
                    }
                    None => {
                        l.addArrangedSubview(&spacer());
                        l.addArrangedSubview(&state);
                    }
                }
                l.addArrangedSubview(&value);
                if w.note {
                    // Below the name and as wide as the row, so it is read whole.
                    let n = row(&[&spacer_of(SLOT), &note], 7.0);
                    let c = column(&[&l, &n], 0.0);
                    stretch(&l, &c, 0.0);
                    stretch(&n, &c, 0.0);
                    up(&c)
                } else {
                    up(&l)
                }
            }
        };
        let tall = match r.shape {
            Shape::Big => 0.0,
            Shape::Half => 42.0,
            Shape::Wide => 36.0,
            Shape::Small => 21.0,
            Shape::Line if w.note => 39.0,
            Shape::Line => LINE,
        };
        let above = if big { 2.0 } else { 0.0 };
        let face: View = if r.does == Does::Nothing {
            let v = NSView::new(mtm());
            fill(&inner, &v, [above, PAD, above, PAD]);
            v.setAccessibilityElement(true);
            // SAFETY: an AppKit constant.
            v.setAccessibilityRole(Some(unsafe { NSAccessibilityStaticTextRole }));
            v
        } else {
            let (me, id) = (self.me.clone(), r.id.clone());
            let t = Tap::new(&format!("row {}", r.id), false, move || {
                let (me, id) = (me.clone(), id.clone());
                // The button goes away while the board is built anew.
                later(0.0, move || {
                    if let Some(b) = me.upgrade() {
                        b.act(&id);
                    }
                });
            });
            fill(&inner, &t, [above, PAD, above, PAD]);
            if folds {
                t.setAccessibilityExpanded(w.open);
                t.setAccessibilityHelp(Some(&ns(&tr(if w.open {
                    "Hides the list below"
                } else {
                    "Shows a list below"
                }))));
            }
            Retained::into_super(Retained::into_super(Retained::into_super(t)))
        };
        if tall > 0.0 {
            height(&face, tall);
        }
        let list = match &r.does {
            Does::List(v) if w.open => v
                .iter()
                .map(|_| {
                    let (a, b) = (label("", Style::Body), label("", Style::Body));
                    a.setFont(Some(&digits(12.0)));
                    b.setFont(Some(&digits(12.0)));
                    yields(&a);
                    faint(&b);
                    (a, b)
                })
                .collect(),
            _ => vec![],
        };
        Shown {
            front,
            name,
            note,
            value,
            dot,
            word,
            meter: bar,
            graph: w.plot.then(|| Graph::new(&r.name)),
            bars: w.cores.then(bars),
            apps: match r.does {
                Does::Apps(by) if w.open => Some(Ranking::new(by, UNFOLDED, PAD + SLOT + 7.0)),
                _ => None,
            },
            list,
            face,
        }
    }
}

pub fn up(v: &NSView) -> View {
    retain(v)
}

fn spacer_of(w: f64) -> View {
    let v = NSView::new(mtm());
    width(&v, w);
    v
}

fn find(v: &NSView, id: &NSString) -> Option<Retained<NSButton>> {
    if let Some(b) = v.downcast_ref::<NSButton>() {
        return NSAccessibility::accessibilityIdentifier(b)
            .is_some_and(|i| *i == *id)
            .then(|| retain(b));
    }
    v.subviews().iter().find_map(|s| find(&s, id))
}

/// The symbol in front of a row, by what it is about.
fn sign(id: &str) -> Option<&'static str> {
    Some(match id {
        "storage" => "internaldrive",
        "battery" | "current" => "battery.75percent",
        "on" => "clock",
        "devices" => "cable.connector",
        "heat cpu" => "cpu",
        "heat gpu" => "square.3.layers.3d",
        "heat battery" => "thermometer.medium",
        "heat storage" => "internaldrive",
        "whole" | "gpu power" => "bolt",
        "ane power" => "brain",
        "gpu memory" => "memorychip",
        "adapter" => "powerplug",
        "health" => "heart",
        "cores" => "square.grid.2x2",
        "pressure" => "gauge.with.dots.needle.33percent",
        "purgeable" => "sparkles",
        "smart" => "stethoscope",
        "here" => "clock",
        "boot" => "power",
        _ if id.starts_with("fan ") => "fan",
        _ if id.starts_with("link ") => "network",
        _ if id.starts_with("device ") => {
            let k = id.split(' ').nth(1).unwrap_or_default().to_lowercase();
            [
                ("mouse", "magicmouse"),
                ("trackpad", "rectangle.and.hand.point.up.left"),
                ("keyboard", "keyboard"),
                ("head", "headphones"),
                ("game", "gamecontroller"),
                ("speaker", "hifispeaker"),
            ]
            .iter()
            .find(|(n, _)| k.contains(n))
            .map_or("dot.radiowaves.left.and.right", |(_, s)| *s)
        }
        _ => return None,
    })
}

fn hue_of(id: &str) -> Option<Hue> {
    Some(match id {
        "whole" | "adapter" | "gpu power" => Hue::Power,
        "current" | "health" | "heat battery" => Hue::Battery,
        _ => return None,
    })
}

/// Ejects a disk as the Finder does, and says when it is in use.
fn eject(p: PathBuf, name: &str) -> Retained<NSButton> {
    let name = name.to_owned();
    let label = format!("Eject {name}");
    let me: Rc<RefCell<objc2::rc::Weak<NSButton>>> = Rc::default();
    let at = me.clone();
    let b = icon_button("eject.fill", &label, move || {
        let (e, p, name) = (env(), p.clone(), name.clone());
        let b = at.borrow().load();
        if let Some(b) = &b {
            b.setEnabled(false);
        }
        spawn(
            move || crate::disk::eject(&e, &p),
            move |r| {
                if let Some(b) = &b {
                    b.setEnabled(true);
                }
                if let Err(w) = r {
                    super::menubar::dismiss();
                    tell(&format!("{name} was not ejected"), &format!("{w}."));
                }
            },
        );
    });
    b.setBordered(false);
    *me.borrow_mut() = objc2::rc::Weak::from_retained(&b);
    b
}

impl Shown {
    fn fill_in(&self, r: &Row, d: &Shared) {
        let name = if r.own_name {
            r.name.clone()
        } else {
            tr(&r.name)
        };
        let (note, value) = (tr(&r.note), tr(&r.value));
        set_name(&self.name, &name);
        set_name(&self.note, &note);
        set_name(&self.value, &value);
        self.value.setHidden(value.is_empty());
        let mut say = vec![name];
        if let Some((t, w)) = &r.word {
            let w = tr(w);
            set_name(&self.word, &w);
            let c = tone(*t);
            self.word.setTextColor(Some(&c));
            // The sign differs too, not only its colour.
            let s = match t {
                Tone::Good => "checkmark.circle.fill",
                Tone::Warn => "exclamationmark.triangle.fill",
                Tone::Bad => "exclamationmark.octagon.fill",
            };
            self.dot.setImage(symbol_sized(s, 11.0).as_deref());
            self.dot.setContentTintColor(Some(&c));
            say.push(w);
        }
        say.extend([value, note].into_iter().filter(|t| !t.is_empty()));
        let say = ns(&say.join(", "));
        if self.face.downcast_ref::<NSButton>().is_some() {
            self.face.setAccessibilityLabel(Some(&say));
        } else {
            // SAFETY: a string is a valid value.
            unsafe { self.face.setAccessibilityValue(Some(&say)) };
        }
        if let (Some(f), "battery") = (&self.front, r.id.as_str()) {
            f.setImage(symbol_sized(super::panel::battery_symbol(&d.now), 12.0).as_deref());
            let c = if r.warn {
                NSColor::systemOrangeColor()
            } else {
                color(Hue::Battery)
            };
            f.setContentTintColor(Some(&c));
        }
        if let (Some(m), Some(p)) = (&self.meter, r.bar) {
            let s = m.ivars();
            if s.part.replace(p) != p || s.warn.replace(r.warn) != r.warn {
                m.setNeedsDisplay(true);
            }
        }
        if let (Some(g), Some(p)) = (&self.graph, &r.plot) {
            g.show(p);
        }
        if let Some(b) = &self.bars {
            let each = r
                .cores
                .iter()
                .map(|c| format!("{:.0}%", c.percent))
                .collect::<Vec<_>>()
                .join(", ");
            // SAFETY: a string is a valid value.
            unsafe { b.setAccessibilityValue(Some(&ns(&each))) };
            b.ivars().replace(r.cores.clone());
            b.setNeedsDisplay(true);
        }
        if let Some(a) = &self.apps {
            a.show(d);
        }
        if let Does::List(v) = &r.does {
            for ((a, b), (name, about)) in self.list.iter().zip(v) {
                set_name(a, name);
                set(b, about);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor;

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
        let v: Vec<_> = most(&s, By::Cpu)
            .into_iter()
            .map(|m| (m.name, m.value))
            .collect();
        assert_eq!(v, [("Foo".into(), 50.0), ("macOS".into(), 20.0)]);
        assert_eq!(most(&s, By::Memory)[1].value, (2_u64 << 30) as f64);
        assert_eq!(most(&s, By::Power).len(), 1, "only what can be read");
    }
}
