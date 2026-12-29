//! Draws the groups of `readings`: one kind of row, one kind of graph, everywhere the same.
use super::cards::Kind;
use super::chart::{self, Axis, Chart};
use super::kit::*;
use super::panel::{Tap, faint, glyph};
use super::readings::{self, Block, By, Does, Hue, Row, Scale, See, Shape, Tone};
use super::{app, env, mac};
use crate::fsutil::human_mem;
use crate::health;
use crate::i18n::tr;
use crate::monitor::{Group, Shared, Snap};
use crate::settings::Layout;
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

/// From the edge of a row to what is in it. The light under the pointer reaches the edge.
const PAD: f64 = 8.0;
/// The place of an arrow or symbol in front of a name.
const SLOT: f64 = 16.0;
const LINE: f64 = 22.0;
/// The columns of rows with a chart: the name, and the figure behind the chart.
const NAMES: f64 = 84.0;
const FIGURES: f64 = 86.0;
/// Apps in a list. A page has room for a few more.
const MOST: usize = 3;
/// Between groups. Room tells them apart, without a line.
const APART: f64 = 10.0;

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
                NSColor::controlAccentColor().setFill();
            }
            bar((b.width * part).max(b.height));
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

// ---- many readings of one kind ----

/// What the cells of a view show, and how they are arranged.
#[derive(Default)]
pub struct Many {
    cells: RefCell<Vec<readings::Cell>>,
    columns: Cell<usize>,
    /// The height of a line.
    tall: Cell<f64>,
    /// Bars without figures.
    bare: Cell<bool>,
    /// What the hints over the cells say. macOS does not keep them.
    hints: RefCell<Vec<Retained<NSString>>>,
}

/// The height of a figure alone, and of one with a bar below it.
const FIGURE: f64 = 15.0;
const WITH_BAR: f64 = 23.0;
const BAR_ALONE: f64 = 8.0;

define_class!(
    /// Every core or every sensor as a small figure, in columns.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlCells"]
    #[ivars = Many]
    pub struct Cells;

    impl Cells {
        #[unsafe(method(isFlipped))]
        fn flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _r: NSRect) {
            const BAR: f64 = 3.0;
            let bare = self.ivars().bare.get();
            for (n, c) in self.ivars().cells.borrow().iter().enumerate() {
                let r = self.place(n);
                let ink = NSColor::labelColor()
                    .colorWithAlphaComponent(if c.top { 0.85 } else { 0.55 });
                // SAFETY: AppKit constants.
                let font = unsafe {
                    let w = if c.top { NSFontWeightSemibold } else { NSFontWeightRegular };
                    NSFont::monospacedDigitSystemFontOfSize_weight(11.0, w)
                };
                // SAFETY: a font and a colour are the right values for these keys.
                let look = unsafe {
                    NSDictionary::<NSString, objc2::runtime::AnyObject>::from_slices(
                        &[NSFontAttributeName, NSForegroundColorAttributeName],
                        &[&*font, &*ink],
                    )
                };
                if !bare {
                    // SAFETY: only the attributes above.
                    unsafe { ns(&c.value).drawAtPoint_withAttributes(r.origin, Some(&look)) };
                }
                let Some(part) = c.part else { continue };
                let line = |w: f64| {
                    let r = rect(r.origin.x, r.origin.y + if bare { 0.0 } else { 15.0 }, w.max(BAR), BAR);
                    let half = BAR / 2.0;
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, half, half).fill();
                };
                NSColor::labelColor().colorWithAlphaComponent(0.13).setFill();
                line(r.size.width);
                NSColor::controlAccentColor().setFill();
                line(r.size.width * part.clamp(0.0, 1.0));
            }
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            // SAFETY: calling the overridden method.
            let () = unsafe { msg_send![super(self), layout] };
            self.removeAllToolTips();
            let hints: Vec<_> = {
                let cells = self.ivars().cells.borrow();
                cells.iter().map(|c| ns(&c.name)).collect()
            };
            for (n, h) in hints.iter().enumerate() {
                // SAFETY: the string is kept as long as the hint is there.
                unsafe {
                    self.addToolTipRect_owner_userData(self.place(n), h, std::ptr::null_mut())
                };
            }
            *self.ivars().hints.borrow_mut() = hints;
        }
    }
);

impl Cells {
    fn new(cells: &[readings::Cell], columns: usize, bare: bool) -> Retained<Self> {
        let t = Self::alloc(mtm()).set_ivars(Many {
            columns: Cell::new(columns.max(1)),
            bare: Cell::new(bare),
            ..Default::default()
        });
        // SAFETY: plain init of a view.
        let t: Retained<Self> =
            unsafe { msg_send![super(t), initWithFrame: rect(0.0, 0.0, 150.0, 20.0)] };
        let tall = if bare {
            BAR_ALONE
        } else if cells.iter().any(|c| c.part.is_some()) {
            WITH_BAR
        } else {
            FIGURE
        };
        t.ivars().tall.set(tall);
        // The last line needs no room below it.
        let lines = cells.len().div_ceil(columns.max(1)) as f64;
        height(&t, lines * tall - if tall == FIGURE { 1.0 } else { 5.0 });
        t.setAccessibilityElement(true);
        // SAFETY: an AppKit constant.
        t.setAccessibilityRole(Some(unsafe { NSAccessibilityStaticTextRole }));
        t.show(cells);
        t
    }

    fn place(&self, n: usize) -> NSRect {
        const GAP: f64 = 10.0;
        let s = self.ivars();
        let per = s.columns.get();
        let b = self.bounds().size;
        let w = (b.width + GAP) / per as f64;
        let h = s.tall.get();
        rect((n % per) as f64 * w, (n / per) as f64 * h, w - GAP, h)
    }

    fn show(&self, cells: &[readings::Cell]) {
        if *self.ivars().cells.borrow() == cells {
            return;
        }
        let say: Vec<_> = cells
            .iter()
            .map(|c| format!("{} {}", c.name, c.value))
            .collect();
        // SAFETY: a string is a valid value.
        unsafe { self.setAccessibilityValue(Some(&ns(&say.join(", ")))) };
        *self.ivars().cells.borrow_mut() = cells.to_vec();
        self.setNeedsDisplay(true);
    }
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
                value.setFont(Some(&digits(13.0)));
                yields(&name);
                let r = row(&[&icon, &name, &spacer(), &value], 7.0);
                fill(&r, &tap, [0.0, inset, 0.0, PAD]);
                height(&tap, 22.0);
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
    cells: usize,
    /// The cells have bars, as cores do.
    bars: bool,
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
    graph: Option<Retained<Chart>>,
    /// What the chart keeps free to its right.
    end: f64,
    strip: bool,
    /// Name and figure stand at the top of a card.
    heads: bool,
    cells: Option<Retained<Cells>>,
    /// The cells stand inside of the row, not below it.
    inside: bool,
    list: Vec<(Retained<NSTextField>, Retained<NSTextField>)>,
    /// Speaks for the whole row.
    face: View,
}

/// Which line of a chart with two a figure belongs to: the filled one or the thin one.
fn swatch(h: Hue) -> Retained<NSImageView> {
    let first = h != Hue::Out;
    let v = image_view(symbol_sized(if first { "circle.fill" } else { "circle" }, 7.0).as_deref());
    v.setContentTintColor(Some(&*if first {
        NSColor::controlAccentColor()
    } else {
        NSColor::labelColor()
    }));
    v
}

/// The disk whose activity is shown. The groups of a page share it.
pub type Chosen = Rc<RefCell<Option<PathBuf>>>;

pub struct Board {
    /// Everything, and what follows the pointer around it.
    pub stage: Retained<chart::Stage>,
    view: Retained<NSStackView>,
    axes: RefCell<Vec<Retained<Axis>>>,
    /// The moment under the pointer.
    at: Cell<Option<i64>>,
    kind: Option<Kind>,
    panel: bool,
    /// On a page every group has a box of its own. This is the one shown here.
    only: Option<&'static str>,
    /// Its figure stands at the top of the page.
    leads: bool,
    /// The figure a card is about. It stands beside the name of the card.
    pub headline: Retained<NSTextField>,
    /// What is said about that figure, in front of it.
    pub aside: Retained<NSTextField>,
    /// The groups as they are built now.
    built: RefCell<Vec<Built>>,
    rows: RefCell<HashMap<String, Shown>>,
    lists: RefCell<Vec<Ranking>>,
    last: RefCell<Vec<Block>>,
    open: RefCell<HashSet<String>>,
    disk: Chosen,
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
        cells: r.cells.len(),
        bars: r.cells.iter().any(|c| c.part.is_some()),
        does: match r.does {
            Does::Nothing => 0,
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
        Self::made(kind, panel, None, false, Rc::default())
    }

    /// One group of what the panel about this kind says. `leads`: the one the page is about.
    pub fn section(kind: Kind, only: &'static str, leads: bool, disk: &Chosen) -> Rc<Self> {
        Self::made(Some(kind), true, Some(only), leads, disk.clone())
    }

    fn made(
        kind: Option<Kind>,
        panel: bool,
        only: Option<&'static str>,
        leads: bool,
        disk: Chosen,
    ) -> Rc<Self> {
        Rc::new_cyclic(|me: &Weak<Self>| {
            let view = column(&[], 0.0);
            let m = me.clone();
            let stage = chart::stage(&view, move |p| {
                if let Some(b) = m.upgrade() {
                    b.point(p);
                }
            });
            Self {
                stage,
                view,
                axes: RefCell::default(),
                at: Cell::new(None),
                kind,
                panel,
                only,
                leads,
                headline: label("", Style::Body),
                aside: label("", Style::Small),
                built: RefCell::default(),
                rows: RefCell::default(),
                lists: RefCell::default(),
                last: RefCell::default(),
                open: RefCell::default(),
                disk: disk.clone(),
                layout: RefCell::default(),
                me: me.clone(),
            }
        })
    }

    /// Points at a moment, from 0 for the oldest to 1 for now.
    #[cfg(debug_assertions)]
    pub fn try_point(&self, part: f64) -> bool {
        let to = self.rows.borrow().values().find_map(|r| {
            let g = r.graph.as_ref()?;
            let b = g.bounds().size;
            Some(g.convertPoint_toView(NSPoint::new(b.width * part, b.height / 2.0), None))
        });
        self.point(to);
        self.at.get().is_some()
    }

    /// The pointer is at a place in the window: every reading is shown as it was at that moment.
    fn point(&self, p: Option<NSPoint>) {
        let rows = self.rows.borrow();
        let at = p.and_then(|p| {
            rows.values().find_map(|r| {
                let g = r.graph.as_ref()?;
                // A strip answers over its whole height, a large chart where it is.
                let over: &NSView = if r.strip { &r.face } else { g };
                let inside = over.convertPoint_fromView(p, None);
                (0.0..=over.bounds().size.height)
                    .contains(&inside.y)
                    .then(|| g.moment(p))?
            })
        });
        if self.at.replace(at) == at {
            return;
        }
        for r in self.last.borrow().iter().flat_map(|b| &b.rows) {
            if let Some(v) = rows.get(&r.id) {
                v.point(r, at);
            }
        }
        for a in self.axes.borrow().iter() {
            a.point(at);
        }
    }

    pub fn arrange(&self, l: &Layout) {
        self.layout.borrow_mut().clone_from(l);
    }

    /// What the first group is called. None: there is nothing to show.
    pub fn name(&self) -> Option<&'static str> {
        self.last.borrow().first().map(|b| b.name)
    }

    /// Whether the place for the time is the last thing in it.
    pub fn timed(&self) -> bool {
        let last = self.view.arrangedSubviews().lastObject();
        let axes = self.axes.borrow();
        last.is_some_and(|v| axes.iter().any(|a| a.isDescendantOf(&v)))
    }

    /// Its first row has the same name, so that a title would say it twice.
    pub fn named(&self) -> bool {
        let last = self.last.borrow();
        let b = last.first();
        b.is_some_and(|b| b.rows.first().is_some_and(|r| tr(&r.name) == tr(b.name)))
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
        let lists = self.lists.borrow();
        lists
            .iter()
            .fold(readings::wants(self.kind, self.panel), |w, l| {
                w | l.by.wants()
            })
    }

    /// Shows a reading. True when it was built anew, so its height may differ.
    pub fn show(&self, d: &Shared) -> bool {
        let mut all = self.all(d);
        let hidden = self.layout.borrow().hidden.clone();
        all.retain(|b| match self.only {
            Some(id) => b.id == id,
            None => !hidden.iter().any(|h| h == b.id),
        });
        if self.leads {
            // It has the whole width, and its figure stands above it.
            for r in all.iter_mut().flat_map(|b| &mut b.rows) {
                if r.shape == Shape::Strip {
                    r.shape = Shape::Big;
                }
                if let Some(p) = r.plot.as_mut().filter(|p| p.scale == Scale::Percent) {
                    p.scale = Scale::Share;
                }
                if r.shape == Shape::Big && r.note.is_empty() {
                    r.note.clone_from(&r.name);
                }
            }
        }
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
                v.fill_in(r);
                if self.at.get().is_some() {
                    v.point(r, self.at.get());
                }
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
        self.axes.take();
        set_name(&self.headline, "");
        set_name(&self.aside, "");
        let mut rows = HashMap::new();
        let mut lists = vec![];
        let strip = |r: &Row| r.shape == Shape::Strip;
        // Once is enough: a large chart has a place for the time below it.
        let large = |r: &Row| r.plot.is_some() && !strip(r) && r.shape != Shape::Half;
        let timed = all.iter().flat_map(|b| &b.rows).any(large);
        let last = all
            .iter()
            .flat_map(|b| &b.rows)
            .rfind(|r| strip(r))
            .filter(|_| !timed)
            .map(|r| r.id.clone());
        for (n, (b, w)) in all.iter().zip(want).enumerate() {
            let begins = b.rows.first().is_some_and(strip);
            // Charts one after the other stand together.
            let goes_on = n > 0 && begins && all[n - 1].rows.last().is_some_and(strip);
            if n > 0
                && !goes_on
                && let Some(v) = self.view.arrangedSubviews().lastObject()
            {
                // The room for the moment under the pointer is enough.
                let timed = self
                    .axes
                    .borrow()
                    .last()
                    .is_some_and(|a| a.isDescendantOf(&v));
                let gap = if timed { 0.0 } else { APART };
                self.view.setCustomSpacing_afterView(gap, &v);
            }
            if b.titled && self.only.is_none() {
                let t = label(b.name, Style::Small);
                // SAFETY: an AppKit constant.
                let f = unsafe { NSFont::systemFontOfSize_weight(11.0, NSFontWeightSemibold) };
                t.setFont(Some(&f));
                faint(&t);
                let r = row(&[&t], 0.0);
                height(&r, 18.0);
                self.add(&r, PAD);
            }
            let mut k = 0;
            while k < b.rows.len() {
                let shape = b.rows[k].shape;
                let pair = matches!(shape, Shape::Half | Shape::Pair)
                    && b.rows.get(k + 1).is_some_and(|r| r.shape == shape);
                let these = &b.rows[k..k + 1 + usize::from(pair)];
                let made: Vec<Shown> = these
                    .iter()
                    .zip(&w.3[k..])
                    .map(|(r, w)| self.make(r, w))
                    .collect();
                let faces: Vec<&NSView> = made.iter().map(|m| &*m.face).collect();
                if self.heads(shape) {
                    // The card shows its figure.
                } else if let [one] = faces[..] {
                    self.add(one, 0.0);
                } else {
                    let two = row(&faces, 0.0);
                    two.setDistribution(NSStackViewDistribution::FillEqually);
                    // One may be taller, with more cores.
                    two.setAlignment(NSLayoutAttribute::Top);
                    self.add(&two, 0.0);
                }
                for m in &made {
                    self.below(m);
                }
                if these.iter().any(|r| last.as_ref() == Some(&r.id)) {
                    self.time();
                }
                for (r, m) in these.iter().zip(made) {
                    rows.insert(r.id.clone(), m);
                }
                k += these.len();
            }
            if let Some(by) = b.apps {
                let most = if self.only.is_some() { MOST + 2 } else { MOST };
                let l = Ranking::new(by, most, PAD);
                self.add(&l.view, 0.0);
                lists.push(l);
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

    /// A place for the time below the last row with a chart.
    fn time(&self) {
        let a = chart::axis();
        let r = row(&[&spacer_of(NAMES), &a, &spacer_of(FIGURES)], 0.0);
        self.add(&r, PAD);
        self.axes.borrow_mut().push(a);
    }

    /// What belongs to a row and stands under it: the cells, the graph, the list.
    fn below(&self, m: &Shown) {
        if let Some(c) = m.cells.as_ref().filter(|_| !m.inside) {
            let c = self.add(c, PAD);
            self.view.setCustomSpacing_afterView(7.0, &c);
        }
        if let Some(b) = m.meter.as_ref().filter(|_| m.heads && m.graph.is_none()) {
            self.add(b, PAD);
        }
        if let Some(g) = m.graph.as_ref().filter(|_| !m.strip) {
            self.add(g, PAD);
            if self.panel {
                let a = chart::axis();
                let r = row(&[&a, &spacer_of(m.end)], 0.0);
                self.add(&r, PAD);
                self.axes.borrow_mut().push(a);
            }
        }
        for (a, b) in &m.list {
            let r = row(&[&spacer_of(SLOT), a, &spacer(), b], 7.0);
            height(&r, 19.0);
            self.add(&r, PAD);
        }
    }

    /// Such a row is the headline of a card, not a line of its own.
    fn heads(&self, s: Shape) -> bool {
        s == Shape::Big && (!self.panel || self.leads)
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
            Some(Does::List(_)) => {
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
        let name = label("", Style::Body);
        let heads = self.heads(r.shape);
        let note = if heads {
            self.aside.clone()
        } else {
            label("", Style::Small)
        };
        let value = if heads {
            self.headline.clone()
        } else {
            label("", Style::Body)
        };
        value.setAlignment(NSTextAlignment::Right);
        let word = label("", Style::Body);
        let dot = image_view(None);
        yields(&name);
        yields(&note);
        faint(&note);
        value.setFont(Some(&*match r.shape {
            Shape::Big if heads || self.only.is_some() => figure(17.0),
            Shape::Big => figure(26.0),
            Shape::Half | Shape::Strip => figure(15.0),
            _ => digits(13.0),
        }));
        if r.shape == Shape::Small {
            faint(&name);
        }
        let bar = w.bar.then(meter);

        // In front: an arrow that unfolds, the mark of the chosen disk, or a symbol.
        let folds = matches!(r.does, Does::List(_));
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
        } else if matches!(r.shape, Shape::Half | Shape::Pair | Shape::Strip) {
            None
        } else if let Some(s) = sign(&r.id).filter(|_| matches!(self.kind, None | Some(Kind::Mac)))
        {
            let i = glyph(s, 12.0);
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
        let strip = r.shape == Shape::Strip;
        let half = matches!(r.shape, Shape::Half | Shape::Pair);
        let words = column(&[&name], 0.0);
        if w.note && !strip && !heads {
            words.addArrangedSubview(&note);
        }
        let cells = (w.cells > 0).then(|| {
            Cells::new(
                &r.cells,
                if half {
                    4
                } else if w.bars {
                    8
                } else {
                    10
                },
                r.bare,
            )
        });
        let graph = w.plot.then(|| match (strip, self.panel) {
            (true, _) => Chart::new(&r.name, false, 28.0),
            (_, true) if self.leads => Chart::new(&r.name, true, 130.0),
            (_, true) => Chart::new(&r.name, true, 64.0),
            // On a card.
            _ => Chart::new(&r.name, false, 44.0),
        });
        let inner: View = match r.shape {
            _ if heads => NSView::new(mtm()),
            Shape::Strip => {
                width(&words, NAMES);
                width(&value, FIGURES);
                // What is said about the figure stands below it, so that the lines stay close.
                let figures = column(&[&value], 0.0);
                if w.note {
                    value.setFont(Some(&figure(13.0)));
                    note.setAlignment(NSTextAlignment::Right);
                    width(&note, FIGURES);
                    figures.addArrangedSubview(&note);
                }
                let l = row(&[&words], 0.0);
                if let Some(g) = &graph {
                    l.addArrangedSubview(g);
                }
                l.addArrangedSubview(&figures);
                up(&l)
            }
            Shape::Pair => {
                name.setFont(Some(&font(Style::Small)));
                faint(&name);
                value.setFont(Some(&figure(13.0)));
                let top = row(&[], 4.0);
                if let Some(h) = r.hue.filter(|h| matches!(h, Hue::In | Hue::Out)) {
                    top.addArrangedSubview(&swatch(h));
                }
                top.addArrangedSubview(&name);
                if w.note {
                    let room = spacer();
                    top.addArrangedSubview(&value);
                    top.addArrangedSubview(&room);
                    top.addArrangedSubview(&note);
                    // Half a panel is narrow: no more room than the texts need.
                    top.setCustomSpacing_afterView(0.0, &room);
                } else {
                    top.addArrangedSubview(&spacer());
                    top.addArrangedSubview(&value);
                }
                let c = column(&[&top], 4.0);
                stretch(&top, &c, 0.0);
                let below = [bar.as_ref().map(|b| up(b)), cells.as_ref().map(|v| up(v))];
                for v in below.iter().flatten() {
                    c.addArrangedSubview(v);
                    stretch(v, &c, 0.0);
                }
                up(&c)
            }
            Shape::Half => {
                let top = row(&[], 5.0);
                if let Some(h) = r.hue.filter(|h| matches!(h, Hue::In | Hue::Out)) {
                    top.addArrangedSubview(&swatch(h));
                }
                name.setFont(Some(&font(Style::Small)));
                faint(&name);
                top.addArrangedSubview(&name);
                let c = column(&[&top, &value], 1.0);
                if w.note {
                    c.addArrangedSubview(&note);
                }
                let below = [bar.as_ref().map(|b| up(b)), cells.as_ref().map(|v| up(v))];
                for v in below.iter().flatten() {
                    if let Some(l) = c.arrangedSubviews().lastObject() {
                        c.setCustomSpacing_afterView(6.0, &l);
                    }
                    c.addArrangedSubview(v);
                    stretch(v, &c, 0.0);
                }
                up(&c)
            }
            Shape::Big => {
                let top = row(&[&words, &state, &spacer(), &value], 8.0);
                let c = column(&[&top], 5.0);
                stretch(&top, &c, 0.0);
                // Its chart says it already.
                if let Some(b) = bar.as_ref().filter(|_| !w.plot) {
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
                if w.note {
                    value.setFont(Some(&figure(13.0)));
                    top.addArrangedSubview(&note);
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
                let l = row(&[], 7.0);
                if front.is_some() {
                    l.addArrangedSubview(&slot);
                }
                l.addArrangedSubview(&name);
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
                    let n = row(&[], 7.0);
                    if front.is_some() {
                        n.addArrangedSubview(&spacer_of(SLOT));
                    }
                    n.addArrangedSubview(&note);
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
            Shape::Big | Shape::Half | Shape::Pair => 0.0,
            Shape::Strip => 30.0,
            Shape::Wide if w.bar => 32.0,
            Shape::Wide => LINE,
            Shape::Small => 19.0,
            // The note stands right below the name.
            Shape::Line if w.note => 0.0,
            Shape::Line => LINE,
        };
        let above = if tall == 0.0 { 2.0 } else { 0.0 };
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
                    a.setFont(Some(&digits(13.0)));
                    b.setFont(Some(&digits(13.0)));
                    yields(&a);
                    faint(&b);
                    (a, b)
                })
                .collect(),
            _ => vec![],
        };
        Shown {
            name,
            note,
            value,
            dot,
            word,
            meter: bar,
            graph,
            end: r.plot.as_ref().map_or(0.0, chart::beside),
            strip,
            heads,
            cells,
            inside: half,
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

/// The symbol in front of a row about the Mac as a whole. Everywhere else the names stand in line.
fn sign(id: &str) -> Option<&'static str> {
    Some(match id {
        "on" => "clock",
        "devices" => "cable.connector",
        _ if id.starts_with("fan ") => "fan",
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
    /// The figure as it was at a moment, or as it is now.
    fn point(&self, r: &Row, at: Option<i64>) {
        let Some(g) = &self.graph else { return };
        g.point(at);
        // What is said about the present does not hold for the past.
        let both = r.id == "network";
        self.note
            .setAlphaValue(if at.is_some() && !both { 0.3 } else { 0.8 });
        let Some(t) = at else {
            set_name(&self.value, &tr(&r.value));
            set_name(&self.note, &tr(&r.note));
            return;
        };
        let was: Vec<String> = g.readings(t).iter().map(|v| tr(v)).collect();
        match (&was[..], both) {
            ([down, up], true) => {
                set_name(&self.value, &format!("↓ {down}"));
                set_name(&self.note, &format!("↑ {up}"));
            }
            ([one], _) => set_name(&self.value, one),
            _ => {}
        }
    }

    fn fill_in(&self, r: &Row) {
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
        if let (Some(m), Some(p)) = (&self.meter, r.bar) {
            let s = m.ivars();
            if s.part.replace(p) != p || s.warn.replace(r.warn) != r.warn {
                m.setNeedsDisplay(true);
            }
        }
        if let (Some(g), Some(p)) = (&self.graph, &r.plot) {
            g.show(p, r.warn);
        }
        if let Some(c) = &self.cells {
            c.show(&r.cells);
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
