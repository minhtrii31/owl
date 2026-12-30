//! Disk: a map and a list of the same folder, kept up to date while they are open.
use super::cards;
use super::flow::{self, Job, RemoveButton};
use super::kit::*;
use super::outline::{Icon, List, Row, col};
use super::screen::{self, Note, Screen};
use super::{Page, env};
use crate::disk::{self, Node, Tree};
use crate::fsutil::{self, Ctl, human};
use crate::i18n::tr;
use crate::item::Item;
use crate::journal::Mode;
use crate::safety::Scope;
use crate::sys::fsevents::{self, Event, HISTORY_DONE, MUST_SCAN, Watcher};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

/// A scan goes on for so many seconds after the user left the page.
const AWAY: f64 = 20.0;

// ---- the map ----

#[derive(Clone, Debug)]
pub struct Tile {
    pub at: NSRect,
    pub name: String,
    pub size: u64,
    /// Relative to the folder shown. Empty for "small files".
    pub path: PathBuf,
    pub dir: bool,
    pub denied: bool,
    /// Which of the biggest entries it belongs to; decides the colour.
    pub hue: usize,
    pub level: u8,
    /// Its contents are drawn inside, below a line with its name.
    pub nested: bool,
}

/// Squarified treemap: rectangles proportional to size, as close to squares as possible.
pub fn squarify(sizes: &[f64], area: NSRect) -> Vec<NSRect> {
    let total: f64 = sizes.iter().sum();
    let mut out = Vec::with_capacity(sizes.len());
    if total <= 0.0 || area.size.width <= 0.0 || area.size.height <= 0.0 {
        return vec![rect(area.origin.x, area.origin.y, 0.0, 0.0); sizes.len()];
    }
    let scale = area.size.width * area.size.height / total;
    let (mut x, mut y, mut w, mut h) = (
        area.origin.x,
        area.origin.y,
        area.size.width,
        area.size.height,
    );
    let mut i = 0;
    while i < sizes.len() {
        let side = w.min(h).max(1e-6);
        let worst = |sum: f64, lo: f64, hi: f64| {
            let s2 = sum * sum;
            (side * side * hi / s2).max(s2 / (side * side * lo.max(1e-9)))
        };
        let (mut sum, mut lo, mut hi, mut n) = (0.0, f64::MAX, 0.0f64, 0);
        while i + n < sizes.len() {
            let a = sizes[i + n] * scale;
            if a <= 0.0 {
                break;
            }
            let (s, l, g) = (sum + a, lo.min(a), hi.max(a));
            if n > 0 && worst(s, l, g) > worst(sum, lo, hi) {
                break;
            }
            (sum, lo, hi) = (s, l, g);
            n += 1;
        }
        if n == 0 {
            out.resize(sizes.len(), rect(x, y, 0.0, 0.0));
            break;
        }
        let thick = sum / side;
        let mut at = 0.0;
        for s in &sizes[i..i + n] {
            let len = s * scale / thick.max(1e-9);
            out.push(if w >= h {
                rect(x, y + at, thick, len)
            } else {
                rect(x + at, y, len, thick)
            });
            at += len;
        }
        if w >= h {
            x += thick;
            w = (w - thick).max(0.0);
        } else {
            y += thick;
            h = (h - thick).max(0.0);
        }
        i += n;
    }
    out
}

const HEADER: f64 = 22.0;

fn tiles(node: &Node, area: NSRect) -> Vec<Tile> {
    let mut out = Vec::new();
    fn go(
        node: &Node,
        area: NSRect,
        base: &Path,
        level: u8,
        hue: Option<usize>,
        out: &mut Vec<Tile>,
    ) {
        // Slivers say nothing; what is left out shows as the plain ground of its folder.
        let min = 9.0;
        let mut sizes: Vec<f64> = node.kids.iter().map(|k| k.size as f64).collect();
        sizes.push(node.small.1 as f64);
        for (n, r) in squarify(&sizes, area).into_iter().enumerate() {
            if r.size.width < min || r.size.height < min {
                continue;
            }
            let hue = hue.unwrap_or(n);
            let Some(k) = node.kids.get(n) else {
                out.push(Tile {
                    at: r,
                    name: fsutil::count(node.small.0 as usize, "small file"),
                    size: node.small.1,
                    path: PathBuf::new(),
                    dir: false,
                    denied: false,
                    hue: usize::MAX,
                    level,
                    nested: false,
                });
                continue;
            };
            let path = base.join(&k.name);
            let nested = k.dir
                && !k.kids.is_empty()
                && level < 1
                && r.size.width > 60.0
                && r.size.height > HEADER + 24.0;
            out.push(Tile {
                at: r,
                name: k.name.to_string_lossy().into_owned(),
                size: k.size,
                path: path.clone(),
                dir: k.dir,
                denied: k.denied,
                hue,
                level,
                nested,
            });
            if nested {
                let inner = rect(
                    r.origin.x + 4.0,
                    r.origin.y + HEADER,
                    r.size.width - 8.0,
                    r.size.height - HEADER - 4.0,
                );
                go(k, inner, &path, level + 1, Some(hue), out);
            }
        }
    }
    go(node, area, Path::new(""), 0, None, &mut out);
    out
}

#[derive(Default)]
pub struct MapState {
    tiles: RefCell<Vec<Tile>>,
    node: RefCell<Option<Node>>,
    chosen: RefCell<Option<PathBuf>>,
    laid: Cell<(f64, f64)>,
    /// Under the pointer.
    over: RefCell<Option<PathBuf>>,
    pick: Slot<dyn Fn(PathBuf)>,
    open: Slot<dyn Fn(PathBuf)>,
    up: Slot<dyn Fn()>,
    menu: Slot<dyn Fn(PathBuf) -> Option<Retained<NSMenu>>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlMap"]
    #[ivars = MapState]
    pub struct Map;

    unsafe impl NSObjectProtocol for Map {}

    impl Map {
        #[unsafe(method(isFlipped))]
        fn flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn first(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _r: NSRect) {
            self.lay();
            let s = self.ivars();
            let dark = is_dark(self);
            let more = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldIncreaseContrast();
            let (chosen, over) = (s.chosen.borrow(), s.over.borrow());
            for t in s.tiles.borrow().iter() {
                let r = {
                    // Folders stand further apart than what is inside them.
                    let g = if t.level == 0 { 2.0 } else { 1.0 };
                    rect(t.at.origin.x + g, t.at.origin.y + g, (t.at.size.width - 2.0 * g).max(1.0), (t.at.size.height - 2.0 * g).max(1.0))
                };
                let radius = (r.size.width.min(r.size.height) / 5.0).min(if t.level == 0 { 8.0 } else { 5.0 });
                let p = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, radius, radius);
                let base = hue(t.hue);
                let a = match (t.level, t.nested) {
                    (0, true) => 0.10,
                    (0, false) => 0.22,
                    _ => 0.16,
                } + if dark { 0.08 } else { 0.0 }
                    + if over.as_deref() == Some(&*t.path) { 0.10 } else { 0.0 };
                base.colorWithAlphaComponent(a).setFill();
                p.fill();
                if more {
                    NSColor::labelColor().setStroke();
                    p.stroke();
                }
                if chosen.as_deref() == Some(&*t.path) && !t.path.as_os_str().is_empty() {
                    NSColor::controlAccentColor().setStroke();
                    p.setLineWidth(2.0);
                    p.stroke();
                }
                if r.size.width > 52.0 && r.size.height > 20.0 {
                    let one = t.nested || r.size.height < 38.0;
                    let second = if t.denied { tr("No access") } else { tr(&human(t.size)) };
                    let at = rect(r.origin.x + 7.0, r.origin.y + 4.0, r.size.width - 12.0, if one { 15.0 } else { r.size.height - 6.0 });
                    write(&t.name, &second, at, t.nested, one);
                }
            }
            if self.window().and_then(|w| w.firstResponder()).is_some_and(|f| std::ptr::eq(Retained::as_ptr(&f).cast::<u8>(), std::ptr::from_ref(self).cast())) {
                NSColor::keyboardFocusIndicatorColor().setStroke();
                let b = self.bounds();
                let p = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(1.5, 1.5, b.size.width - 3.0, b.size.height - 3.0), 6.0, 6.0);
                p.setLineWidth(3.0);
                p.stroke();
            }
        }

        #[unsafe(method(mouseDown:))]
        fn down(&self, e: &NSEvent) {
            if let Some(w) = self.window() {
                w.makeFirstResponder(Some(self));
            }
            let Some(t) = self.hit(e) else { return };
            if t.path.as_os_str().is_empty() {
                return;
            }
            // A click selects the outermost entry; a double click opens it.
            let top: PathBuf = t.path.components().take(1).collect();
            if e.clickCount() >= 2 {
                call(&self.ivars().open, if t.dir { t.path } else { top });
            } else {
                call(&self.ivars().pick, t.path);
            }
        }

        #[unsafe(method(updateTrackingAreas))]
        fn track(&self) {
            // SAFETY: calling the overridden method; the owner is this view, which outlives its areas.
            unsafe {
                let () = msg_send![super(self), updateTrackingAreas];
                for a in self.trackingAreas().iter() {
                    self.removeTrackingArea(&a);
                }
                let a = NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    self.bounds(),
                    NSTrackingAreaOptions::MouseMoved | NSTrackingAreaOptions::MouseEnteredAndExited | NSTrackingAreaOptions::ActiveInKeyWindow | NSTrackingAreaOptions::InVisibleRect,
                    Some(self),
                    None,
                );
                self.addTrackingArea(&a);
            }
        }

        #[unsafe(method(mouseMoved:))]
        fn moved(&self, e: &NSEvent) {
            self.point(self.hit(e).map(|t| t.path));
        }

        #[unsafe(method(mouseExited:))]
        fn left(&self, _e: &NSEvent) {
            self.point(None);
        }

        #[unsafe(method_id(menuForEvent:))]
        fn menu_for(&self, e: &NSEvent) -> Option<Retained<NSMenu>> {
            self.menu_at(e)
        }

        #[unsafe(method(keyDown:))]
        fn key(&self, e: &NSEvent) {
            let k = e.charactersIgnoringModifiers().map(|s| s.to_string()).unwrap_or_default();
            let c = k.chars().next().map_or(0, u32::from);
            match c {
                0xF700..=0xF703 => self.step(c),
                0x20 => super::quick_look(),
                0x0D => {
                    let p = self.ivars().chosen.borrow().clone();
                    if let Some(p) = p {
                        call(&self.ivars().open, p);
                    }
                }
                0x1B | 0x7F => {
                    let f = self.ivars().up.borrow().clone();
                    if let Some(f) = f {
                        f();
                    }
                }
                // SAFETY: calling the overridden method.
                _ => unsafe { msg_send![super(self), keyDown: e] },
            }
        }

        #[unsafe(method_id(view:stringForToolTip:point:userData:))]
        fn tip(&self, _v: &NSView, _tag: NSToolTipTag, at: NSPoint, _d: *mut std::ffi::c_void) -> Retained<NSString> {
            let t = self.at(at);
            ns(&t.map(|t| if t.denied { format!("{}\n{}", t.name, tr("macOS does not let Owl look inside")) } else { format!("{}\n{}", if t.path.as_os_str().is_empty() { t.name.clone() } else { t.path.display().to_string() }, tr(&human(t.size))) }).unwrap_or_default())
        }

        #[unsafe(method(isAccessibilityElement))]
        fn ax(&self) -> bool {
            true
        }

        #[unsafe(method_id(accessibilityRole))]
        fn role(&self) -> Retained<NSString> {
            // SAFETY: an AppKit constant.
            retain(unsafe { NSAccessibilityGroupRole })
        }

        #[unsafe(method_id(accessibilityLabel))]
        fn ax_label(&self) -> Retained<NSString> {
            ns(&tr("Map of the folder. The list next to it has the same entries."))
        }

        #[unsafe(method_id(accessibilityValue))]
        fn ax_value(&self) -> Option<Retained<AnyObject>> {
            self.told()
        }

        #[unsafe(method(becomeFirstResponder))]
        fn focus(&self) -> bool {
            self.setNeedsDisplay(true);
            true
        }

        #[unsafe(method(resignFirstResponder))]
        fn blur(&self) -> bool {
            self.setNeedsDisplay(true);
            true
        }
    }
);

fn call(f: &Slot<dyn Fn(PathBuf)>, p: PathBuf) {
    let f = f.borrow().clone();
    if let Some(f) = f {
        f(p);
    }
}

pub fn is_dark(v: &NSView) -> bool {
    // SAFETY: AppKit constants.
    let names = unsafe { NSArray::from_slice(&[NSAppearanceNameAqua, NSAppearanceNameDarkAqua]) };
    v.effectiveAppearance()
        .bestMatchFromAppearancesWithNames(&names)
        .is_some_and(|n| n.to_string().contains("Dark"))
}

fn hue(n: usize) -> Retained<NSColor> {
    match n {
        0 => NSColor::systemBlueColor(),
        1 => NSColor::systemTealColor(),
        2 => NSColor::systemIndigoColor(),
        3 => NSColor::systemOrangeColor(),
        4 => NSColor::systemGreenColor(),
        5 => NSColor::systemPinkColor(),
        6 => NSColor::systemPurpleColor(),
        7 => NSColor::systemBrownColor(),
        8 => NSColor::systemMintColor(),
        9 => NSColor::systemYellowColor(),
        _ => NSColor::systemGrayColor(),
    }
}

/// The name, and the size in a quieter colour beside or below it.
fn write(name: &str, size: &str, at: NSRect, strong: bool, one: bool) {
    let p = NSMutableParagraphStyle::new();
    p.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    let part = |s: &str, weight: f64, c: Retained<NSColor>| {
        // SAFETY: attribute names with the value types they are documented to take.
        unsafe {
            let f = NSFont::monospacedDigitSystemFontOfSize_weight(11.0, weight);
            let a = NSDictionary::<NSAttributedStringKey, AnyObject>::from_retained_objects(
                &[
                    NSFontAttributeName,
                    NSForegroundColorAttributeName,
                    NSParagraphStyleAttributeName,
                ],
                &[
                    Retained::cast_unchecked::<AnyObject>(f),
                    Retained::cast_unchecked::<AnyObject>(c),
                    Retained::cast_unchecked::<AnyObject>(p.clone()),
                ],
            );
            NSAttributedString::initWithString_attributes(
                NSAttributedString::alloc(),
                &ns(s),
                Some(&a),
            )
        }
    };
    // SAFETY: AppKit constants.
    let (bold, plain) = unsafe { (NSFontWeightSemibold, NSFontWeightRegular) };
    let a = part(
        name,
        if strong { bold } else { plain },
        NSColor::labelColor(),
    );
    let b = part(size, plain, NSColor::secondaryLabelColor());
    if one {
        // The size gives way first: the list beside the map has it too.
        let (w, n) = (at.size.width, b.size().width.ceil());
        let full = a.size().width.ceil();
        let fits = full + n + 8.0 <= w;
        a.drawInRect(rect(at.origin.x, at.origin.y, w, at.size.height));
        if fits {
            b.drawInRect(rect(
                at.origin.x + full + 6.0,
                at.origin.y,
                n + 1.0,
                at.size.height,
            ));
        }
    } else {
        a.drawInRect(rect(at.origin.x, at.origin.y, at.size.width, 15.0));
        b.drawInRect(rect(at.origin.x, at.origin.y + 14.0, at.size.width, 15.0));
    }
}

impl Map {
    fn new() -> Retained<Self> {
        let t = Self::alloc(mtm()).set_ivars(MapState::default());
        // SAFETY: plain init of a view.
        let t: Retained<Self> =
            unsafe { msg_send![super(t), initWithFrame: rect(0.0, 0.0, 400.0, 300.0)] };
        t.setAccessibilityIdentifier(Some(&ns("Map")));
        t
    }

    fn menu_at(&self, e: &NSEvent) -> Option<Retained<NSMenu>> {
        let t = self.hit(e).filter(|t| !t.path.as_os_str().is_empty())?;
        call(&self.ivars().pick, t.path.clone());
        let f = self.ivars().menu.borrow().clone()?;
        f(t.path)
    }

    fn told(&self) -> Option<Retained<AnyObject>> {
        let c = self.ivars().chosen.borrow().clone()?;
        let t = self
            .ivars()
            .tiles
            .borrow()
            .iter()
            .find(|t| t.path == c)
            .map(|t| format!("{}, {}", t.name, tr(&human(t.size))))?;
        Some(Retained::into_super(Retained::into_super(ns(&t))))
    }

    fn lay(&self) {
        let s = self.ivars();
        let b = self.bounds().size;
        if s.laid.get() == (b.width, b.height) {
            return;
        }
        s.laid.set((b.width, b.height));
        let area = rect(
            18.0,
            4.0,
            (b.width - 30.0).max(0.0),
            (b.height - 16.0).max(0.0),
        );
        *s.tiles.borrow_mut() = s
            .node
            .borrow()
            .as_ref()
            .map(|n| tiles(n, area))
            .unwrap_or_default();
        self.removeAllToolTips();
        // SAFETY: the owner is this view, which implements the tool tip method and outlives its rectangles.
        unsafe { self.addToolTipRect_owner_userData(self.bounds(), self, std::ptr::null_mut()) };
    }

    fn at(&self, p: NSPoint) -> Option<Tile> {
        self.ivars()
            .tiles
            .borrow()
            .iter()
            .rfind(|t| {
                p.x >= t.at.origin.x
                    && p.y >= t.at.origin.y
                    && p.x < t.at.origin.x + t.at.size.width
                    && p.y < t.at.origin.y + t.at.size.height
            })
            .cloned()
    }

    fn hit(&self, e: &NSEvent) -> Option<Tile> {
        self.at(self.convertPoint_fromView(e.locationInWindow(), None))
    }

    fn point(&self, p: Option<PathBuf>) {
        let p = p.filter(|p| !p.as_os_str().is_empty());
        if *self.ivars().over.borrow() != p {
            *self.ivars().over.borrow_mut() = p;
            self.setNeedsDisplay(true);
        }
    }

    fn show(&self, n: Node) {
        *self.ivars().node.borrow_mut() = Some(n);
        self.ivars().laid.set((0.0, 0.0));
        self.setNeedsDisplay(true);
    }

    fn choose(&self, p: Option<PathBuf>) {
        *self.ivars().chosen.borrow_mut() = p;
        self.setNeedsDisplay(true);
    }

    /// Moves to the nearest top-level tile in the direction of an arrow key.
    fn step(&self, key: u32) {
        self.lay();
        let s = self.ivars();
        let next = {
            let all = s.tiles.borrow();
            let top: Vec<&Tile> = all
                .iter()
                .filter(|t| t.level == 0 && !t.path.as_os_str().is_empty())
                .collect();
            let now = s
                .chosen
                .borrow()
                .as_ref()
                .and_then(|c| top.iter().find(|t| c.starts_with(&t.path)).copied());
            let mid = |t: &Tile| {
                (
                    t.at.origin.x + t.at.size.width / 2.0,
                    t.at.origin.y + t.at.size.height / 2.0,
                )
            };
            match now {
                None => top.first().map(|t| t.path.clone()),
                Some(c) => {
                    let (x, y) = mid(c);
                    top.iter()
                        .filter_map(|t| {
                            let (a, b) = (mid(t).0 - x, mid(t).1 - y);
                            let (along, across) = match key {
                                0xF700 => (-b, a),
                                0xF701 => (b, a),
                                0xF702 => (-a, b),
                                _ => (a, b),
                            };
                            (along > 1.0).then_some((along + 2.0 * across.abs(), t))
                        })
                        .min_by(|a, b| a.0.total_cmp(&b.0))
                        .map(|t| t.1.path.clone())
                }
            }
        };
        if let Some(p) = next {
            call(&s.pick, p);
        }
    }
}

// ---- the page ----

pub struct Disk {
    screen: Rc<Screen>,
    map: Retained<Map>,
    list: List,
    path: Retained<NSStackView>,
    up: Retained<NSButton>,
    text: Retained<NSTextField>,
    remove: RemoveButton,
    tree: RefCell<Option<Arc<Mutex<Tree>>>>,
    here: RefCell<PathBuf>,
    root: RefCell<PathBuf>,
    /// Something was to be drawn while the tree was held.
    missed: Cell<bool>,
    /// The disks of the last time, so that the first page never waits for one that is slow.
    disks: RefCell<Vec<disk::Volume>>,
    /// Grows with everything that is shown, so that a late answer does not replace it.
    turn: Cell<u64>,
    query: RefCell<String>,
    /// The scan that runs now.
    ctl: RefCell<Option<Ctl>>,
    /// Where a scan ended because the user was away for long. It starts again when they come back.
    wanted: RefCell<Option<PathBuf>>,
    away: RefCell<Option<Retained<NSTimer>>>,
    watch: RefCell<Option<Watcher>>,
    me: RefCell<std::rc::Weak<Self>>,
}

impl Disk {
    pub fn new() -> Rc<Self> {
        let map = Map::new();
        let list = List::new(
            "Contents of the folder",
            "Name",
            &[col("Files", 64.0, true), col("Size", 76.0, true)],
            true,
        );
        let split = NSSplitView::new(mtm());
        split.setVertical(true);
        split.setDividerStyle(NSSplitViewDividerStyle::Thin);
        split.addArrangedSubview(&map);
        split.addArrangedSubview(&list.scroll);
        activate(&[
            map.widthAnchor()
                .constraintGreaterThanOrEqualToConstant(300.0),
            list.scroll
                .widthAnchor()
                .constraintGreaterThanOrEqualToConstant(360.0),
        ]);
        let w = list.scroll.widthAnchor().constraintEqualToConstant(390.0);
        w.setPriority(251.0);
        activate(&[w]);
        split.setHoldingPriority_forSubviewAtIndex(260.0, 1);
        let slot: Rc<RefCell<std::rc::Weak<Self>>> = Rc::default();
        let act = |f: fn(&Rc<Self>)| {
            let s = slot.clone();
            move || {
                let p = s.borrow().upgrade();
                if let Some(p) = p {
                    f(&p);
                }
            }
        };
        let up = icon_button("chevron.up", "Enclosing Folder", act(|p| p.go_up()));
        let path = row(&[], 2.0);
        yields(&path);
        path.setClippingResistancePriority_forOrientation(
            200.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let sp = spacer();
        let about = icon_button("info.circle", "About This Space", act(|p| p.explain()));
        let other = button("Look Elsewhere…", act(|p| p.start()));
        let head = screen::head(&[&up, &path, &sp, &about, &other]);
        let text = label("", Style::Body);
        let s = slot.clone();
        let remove = RemoveButton::new(move |m| {
            let p = s.borrow().upgrade();
            if let Some(p) = p {
                p.delete(m);
            }
        });
        let bar = screen::bar(&text, &remove.views());
        let screen = Screen::new(Some(&head), &split, Some(&bar));
        let p = Rc::new(Self {
            screen,
            map,
            list,
            path,
            up,
            text,
            remove,
            tree: RefCell::default(),
            here: RefCell::default(),
            root: RefCell::default(),
            missed: Cell::new(false),
            disks: RefCell::default(),
            turn: Cell::new(0),
            query: RefCell::default(),
            ctl: RefCell::default(),
            wanted: RefCell::default(),
            away: RefCell::default(),
            watch: RefCell::default(),
            me: RefCell::default(),
        });
        *slot.borrow_mut() = Rc::downgrade(&p);
        *p.me.borrow_mut() = Rc::downgrade(&p);
        let w = Rc::downgrade(&p);
        *p.map.ivars().pick.borrow_mut() = Some(Rc::new(move |t: PathBuf| {
            if let Some(p) = w.upgrade() {
                let top: PathBuf = t.components().take(1).collect();
                if !p.list.select(&t.to_string_lossy()) {
                    p.list.select(&top.to_string_lossy());
                }
                p.map.choose(Some(t));
                p.count();
            }
        }));
        let w = Rc::downgrade(&p);
        let open = Rc::new(move |t: PathBuf| {
            if let Some(p) = w.upgrade() {
                p.enter(&t);
            }
        });
        *p.map.ivars().open.borrow_mut() = Some(open.clone());
        p.list.on_open(move |k| open(PathBuf::from(k)));
        *p.map.ivars().up.borrow_mut() = Some(Rc::new(act(|p| p.go_up())));
        let w = Rc::downgrade(&p);
        *p.map.ivars().menu.borrow_mut() = Some(Rc::new(move |t| {
            let p = w.upgrade()?;
            Some(menu(&super::path_menu(vec![p.full(&t)?])))
        }));
        let w = Rc::downgrade(&p);
        p.list.on_select(move |k| {
            if let Some(p) = w.upgrade() {
                p.map.choose(k.into_iter().next().map(PathBuf::from));
                p.count();
            }
        });
        p
    }

    fn full(&self, rel: &Path) -> Option<PathBuf> {
        let root = self.root()?;
        Some(root.join(&*self.here.borrow()).join(rel))
    }

    /// What is looked at. Kept next to the tree: that one may be held for a while by a refresh in
    /// the background, and the window must not wait for it.
    fn root(&self) -> Option<PathBuf> {
        self.tree.borrow().as_ref()?;
        Some(self.root.borrow().clone())
    }

    /// Asks what to look at.
    fn start(&self) {
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        self.stop();
        let turn = self.turn.get();
        self.offer(&me);
        let e = env();
        spawn(
            move || disk::volumes(&e),
            move |v| {
                if me.turn.get() == turn && *me.disks.borrow() != v {
                    *me.disks.borrow_mut() = v;
                    me.offer(&me);
                }
            },
        );
    }

    /// The first page, with the disks known so far.
    fn offer(&self, me: &Rc<Self>) {
        let e = env();
        let place = |icon: &NSImage, name: &str, sub: &str, used: Option<f64>, b: &NSButton| {
            let icon = image_view(Some(icon));
            let t = label("", Style::Head);
            set_name(&t, name);
            let words = column(&[&t, &label(sub, Style::Small)], 2.0);
            let sp = spacer();
            let r = row(&[&icon, &words, &sp], 12.0);
            if let Some(u) = used {
                let l = cards::fullness();
                l.setDoubleValue(u);
                width(&l, 160.0);
                r.addArrangedSubview(&l);
            }
            r.addArrangedSubview(b);
            b.setAccessibilityLabel(Some(&ns(&format!("{}: {name}", b.title()))));
            r
        };
        let look = |p: PathBuf| {
            let m = me.clone();
            button("Look Inside", move || m.scan(p.clone()))
        };
        let mut rows = vec![place(
            &file_icon(&e.home, 32.0),
            &tr("Home folder"),
            "Where your files and most app data are",
            None,
            &look(e.home.clone()),
        )];
        for v in self.disks.borrow().iter() {
            rows.push(place(
                &file_icon(&v.path, 32.0),
                &v.name,
                &format!("{} available of {}", human(v.available), human(v.total)),
                (v.total > 0)
                    .then(|| 100.0 * (1.0 - v.available.min(v.total) as f64 / v.total as f64)),
                &look(v.path.clone()),
            ));
        }
        let m = me.clone();
        let pick = button("Choose Folder…", move || {
            let m = m.clone();
            choose(
                "Look Inside",
                "Choose a folder or disk.",
                false,
                false,
                move |v| {
                    if let Some(d) = v.into_iter().next() {
                        m.scan(d);
                    }
                },
            );
        });
        // SAFETY: an AppKit constant.
        let folder = NSImage::imageNamed(unsafe { NSImageNameFolder })
            .unwrap_or_else(|| file_icon(&e.home, 32.0));
        folder.setSize(size(32.0, 32.0));
        rows.push(place(
            &folder,
            &tr("Another folder"),
            "Any folder on this Mac or on a connected disk",
            None,
            &pick,
        ));
        let intro = para(
            "See what takes up space. Owl only reads. Nothing is removed until you choose it.",
            Style::Small,
            620.0,
        );
        let col = column(&[&intro], 14.0);
        col.setEdgeInsets(NSEdgeInsets {
            top: 18.0,
            left: 20.0,
            bottom: 20.0,
            right: 20.0,
        });
        let p = cards::grouped(&rows);
        col.addArrangedSubview(&p);
        stretch(&p, &col, 20.0);
        self.screen.page(Retained::into_super(scrolling(&col)));
    }

    pub fn scan(&self, root: PathBuf) {
        let known = self.root().is_some_and(|r| r == root) && self.watch.borrow().is_some();
        if known {
            // It was kept up to date all the time.
            self.stop();
            *self.here.borrow_mut() = PathBuf::new();
            self.screen.ready();
            self.draw();
            return;
        }
        self.look(root, false);
    }

    /// Reads a folder. With `stays` the one that is shown can be used until the new picture is there.
    fn look(&self, root: PathBuf, stays: bool) {
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        self.stop();
        let turn = self.turn.get();
        let ctl = Ctl::default();
        *self.ctl.borrow_mut() = Some(ctl.clone());
        let e = env();
        if stays {
            set(&self.text, "Checking again");
        } else {
            self.screen
                .work(&format!("Looking inside {}", e.pretty(&root)), &ctl);
        }
        *self.wanted.borrow_mut() = (!stays).then(|| root.clone());
        let c = ctl.clone();
        spawn(
            move || {
                // What changes while Owl reads is read once more.
                let since = fsevents::now();
                disk::scan(&e, &root, &c)
                    .map(|t| (t, since))
                    .map_err(|e| e.to_string())
            },
            move |r| {
                if me.turn.get() != turn {
                    return;
                }
                me.ctl.take();
                me.wanted.take();
                if ctl.stopped() {
                    me.start();
                    return;
                }
                match r {
                    Ok((t, since)) => {
                        me.follow(&t.root, since);
                        me.root.borrow_mut().clone_from(&t.root);
                        if !stays {
                            *me.here.borrow_mut() = PathBuf::new();
                        }
                        let old = me.tree.borrow_mut().replace(Arc::new(Mutex::new(t)));
                        // The picture of a whole disk takes a moment to let go of.
                        std::thread::spawn(move || drop(old));
                        if !stays {
                            me.screen.ready();
                        }
                        me.draw();
                    }
                    Err(why) => {
                        let m = me.clone();
                        me.screen.note(Note {
                            symbol: "hand.raised",
                            title: "This folder cannot be read",
                            text: &why,
                            buttons: vec![button("Look Elsewhere…", move || m.start())],
                            ..Default::default()
                        });
                    }
                }
            },
        );
    }

    /// Ends the scan. What it found is not shown any more.
    fn stop(&self) {
        if let Some(t) = self.away.take() {
            t.invalidate();
        }
        if let Some(c) = self.ctl.take() {
            c.stop();
        }
        self.wanted.take();
        self.turn.set(self.turn.get() + 1);
    }

    /// Ends a scan that nobody waits for any more.
    fn leave(&self) {
        if self.ctl.borrow().is_none() {
            return;
        }
        let wanted = self.wanted.borrow().clone();
        self.stop();
        if wanted.is_some() {
            self.screen.ready();
        }
        *self.wanted.borrow_mut() = wanted;
        self.missed.set(true);
    }

    /// Keeps the picture current while files change.
    fn follow(&self, root: &Path, since: u64) {
        let w = Watcher::new(&[root], Some(since), 1.5, true, |mut ev| {
            ev.retain(|e| e.flags & HISTORY_DONE == 0);
            if ev.is_empty() {
                return;
            }
            on_main(move || {
                if let Some(a) = super::app() {
                    a.disk_changed(ev);
                }
            });
        });
        *self.watch.borrow_mut() = w;
    }

    pub fn changed(&self, ev: Vec<Event>) {
        let (Some(me), Some(t)) = (self.me.borrow().upgrade(), self.tree.borrow().clone()) else {
            return;
        };
        let same = t.clone();
        spawn(
            move || {
                t.lock().is_ok_and(|mut t| {
                    // Too much happened to report it one by one, so all below may have changed.
                    for e in ev.iter().filter(|e| e.flags & MUST_SCAN != 0) {
                        t.distrust(&e.path);
                    }
                    let mut dirs: Vec<PathBuf> = ev.into_iter().map(|e| e.path).collect();
                    dirs.sort();
                    dirs.dedup();
                    t.refresh(&dirs, &Ctl::default())
                })
            },
            move |any| {
                if (any || me.missed.get())
                    && me
                        .tree
                        .borrow()
                        .as_ref()
                        .is_some_and(|t| Arc::ptr_eq(t, &same))
                {
                    me.draw();
                }
            },
        );
    }

    fn draw(&self) {
        let Some(t) = self.tree.borrow().clone() else {
            return;
        };
        // Nobody sees it. It is drawn when the page is shown.
        if self.screen.view.window().is_none() {
            self.missed.set(true);
            return;
        }
        // A refresh in the background holds the tree for a moment; it draws again when it ends.
        let Ok(t) = t.try_lock() else {
            self.missed.set(true);
            return;
        };
        self.missed.set(false);
        let e = env();
        let here = self.here.borrow().clone();
        let Some(node) = t.node.at(&here) else {
            drop(t);
            let up = here.parent().map(Path::to_path_buf).unwrap_or_default();
            *self.here.borrow_mut() = up;
            return self.draw();
        };
        let dir = t.root.join(&here);
        let q = self.query.borrow().trim().to_lowercase();
        let mut rows = Vec::new();
        if q.is_empty() {
            rows.extend(
                node.kids
                    .iter()
                    .take(2000)
                    .map(|k| entry(&dir, Path::new(&k.name), k)),
            );
            if node.small.0 > 0 {
                rows.push(Row {
                    icon: Icon::Plain("ellipsis.circle".into()),
                    fixed: true,
                    cols: vec![fsutil::whole(node.small.0 as usize), human(node.small.1)],
                    order: vec![0.0, f64::from(node.small.0), node.small.1 as f64],
                    words: true,
                    ..Row::new("", "Small files")
                });
            }
        } else {
            fn seek(n: &Node, at: &Path, q: &str, dir: &Path, out: &mut Vec<Row>) {
                for k in &n.kids {
                    if out.len() >= 500 {
                        return;
                    }
                    let p = at.join(&k.name);
                    if k.name.to_string_lossy().to_lowercase().contains(q) {
                        let mut r = entry(dir, &p, k);
                        r.sub = at.display().to_string();
                        out.push(r);
                    }
                    seek(k, &p, q, dir, out);
                }
            }
            seek(node, Path::new(""), &q, &dir, &mut rows);
            rows.sort_by(|a, b| b.order[2].total_cmp(&a.order[2]));
        }
        self.list.set(rows);
        // The map only needs a few levels, not the whole disk.
        fn shallow(n: &Node, depth: u8) -> Node {
            Node {
                kids: if depth == 0 {
                    vec![]
                } else {
                    n.kids
                        .iter()
                        .take(200)
                        .map(|k| shallow(k, depth - 1))
                        .collect()
                },
                name: n.name.clone(),
                ..*n
            }
        }
        self.map.show(shallow(node, 3));
        self.up.setEnabled(!here.as_os_str().is_empty());
        self.crumbs(&t.root, &here, &e);
        let hidden = node.denied_below();
        let mut s = format!(
            "{} in {}",
            human(node.size),
            fsutil::count(node.files as usize, "file")
        );
        if hidden > 0 {
            s += &format!(
                "  ·  {} could not be read",
                fsutil::count(hidden as usize, "folder")
            );
        }
        if self.ctl.borrow().is_some() {
            s = "Checking again".into();
        }
        set(&self.text, &s);
        drop(t);
        self.count();
    }

    fn crumbs(&self, root: &Path, here: &Path, e: &crate::env::Env) {
        for v in self.path.arrangedSubviews().iter() {
            v.removeFromSuperview();
        }
        let mut at = PathBuf::new();
        let first = if root == e.home {
            "Home".into()
        } else if root == Path::new("/") {
            "Startup disk".into()
        } else {
            fsutil::name(root)
        };
        for (n, c) in std::iter::once(first)
            .chain(
                here.components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned()),
            )
            .enumerate()
        {
            if n > 0 {
                at.push(&c);
                let i = image_view(symbol_sized("chevron.right", 9.0).as_deref());
                i.setContentTintColor(Some(&NSColor::tertiaryLabelColor()));
                self.path.addArrangedSubview(&i);
            }
            let (me, to) = (self.me.borrow().clone(), at.clone());
            let b = button(&c, move || {
                if let Some(p) = me.upgrade() {
                    *p.here.borrow_mut() = to.clone();
                    p.draw();
                }
            });
            b.setBordered(false);
            b.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
            yields(&b);
            if at == here {
                b.setFont(Some(&font(Style::Head)));
            }
            self.path.addArrangedSubview(&b);
        }
    }

    fn enter(&self, rel: &Path) {
        if rel.as_os_str().is_empty() {
            return;
        }
        let to = self.here.borrow().join(rel);
        let known = self.tree.borrow().as_ref().and_then(|t| {
            let t = t.try_lock().ok()?;
            Some(t.node.at(&to).is_some_and(|n| n.dir))
        });
        // While the tree is being read again, the disk itself answers.
        let dir = known.unwrap_or_else(|| self.full(rel).is_some_and(|p| fsutil::is_real_dir(&p)));
        if dir {
            *self.here.borrow_mut() = to;
            self.draw();
        } else {
            super::quick_look();
        }
    }

    fn go_up(&self) {
        let up = self.here.borrow().parent().map(Path::to_path_buf);
        if let Some(p) = up {
            let from = self
                .here
                .borrow()
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
            *self.here.borrow_mut() = p;
            self.draw();
            if let Some(f) = from {
                self.list.select(&f);
            }
        }
    }

    fn count(&self) {
        let s = self.list.selected();
        let bytes = s
            .iter()
            .filter(|r| r.path.is_some())
            .map(|r| r.order.get(2).copied().unwrap_or(0.0) as u64)
            .sum();
        self.remove
            .show(s.iter().filter(|r| r.path.is_some()).count(), bytes, false);
    }

    fn delete(&self, mode: Mode) {
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        // What it has read already may be wrong once something is removed.
        if self.ctl.borrow().is_some() {
            self.stop();
            self.draw();
        }
        let e = env();
        let mut v: Vec<Item> = self
            .list
            .paths()
            .into_iter()
            .map(|p| Item::new(p, "File", "you chose it", Scope::Manual))
            .collect();
        spawn(
            move || {
                crate::item::measure(&e, &mut v, &Ctl::default());
                v.iter_mut().for_each(|i| i.selected = i.blocked.is_none());
                crate::item::outermost(&mut v);
                v
            },
            move |v| {
                // Counted here: the selection may have changed while Owl was looking.
                let count = v.len();
                let kept: Vec<String> = v
                    .iter()
                    .filter_map(|i| {
                        i.blocked
                            .as_ref()
                            .map(|b| format!("{}: {b}", fsutil::name(&i.path)))
                    })
                    .collect();
                let m = me.clone();
                let go = move || {
                    let n = m.clone();
                    let after = Rc::new(move || {
                        n.screen.ready();
                        n.reread();
                    });
                    flow::remove(
                        &m.screen,
                        Job {
                            title: "Remove files".into(),
                            kind: "disk",
                            items: v.clone(),
                            vet: None,
                            keep_groups: vec![],
                        },
                        mode,
                        after,
                    );
                };
                if kept.is_empty() {
                    go();
                } else {
                    let all = kept.len() == count;
                    let title = if all {
                        "Owl does not remove this"
                    } else {
                        "Some of this stays"
                    };
                    let buttons: &[&str] = if all {
                        &["OK"]
                    } else {
                        &["Remove the Rest", "Cancel"]
                    };
                    ask(title, &kept.join("\n"), buttons, false, move |i| {
                        if !all && i == 0 {
                            go();
                        }
                    });
                }
            },
        );
    }

    fn reread(&self) {
        if let Some(d) = self.root().map(|r| r.join(&*self.here.borrow())) {
            self.changed(vec![Event {
                path: d,
                flags: 0,
                id: 0,
            }]);
        }
    }

    fn explain(&self) {
        let e = env();
        let root = self.root().unwrap_or_else(|| e.home.clone());
        spawn(move || disk::volumes(&e), move |v| tell_space(&root, &v));
    }
}

/// What "available" means, for the disk that holds this folder.
fn tell_space(root: &Path, v: &[disk::Volume]) {
    let Some(v) = v
        .iter()
        .filter(|v| root.starts_with(&v.path))
        .max_by_key(|v| v.path.components().count())
        .or(v.first())
    else {
        return;
    };
    let snaps = if v.snapshots.is_empty() {
        "There are no local Time Machine snapshots right now.".to_owned()
    } else {
        format!(
            "macOS keeps {} of this disk. Files you delete stay in them until they expire, usually within a day. You can delete them under Maintenance.",
            fsutil::count(v.snapshots.len(), "local snapshot")
        )
    };
    tell(
        &format!("{} available on {}", human(v.available), v.name),
        &format!(
            "{} is free right now. Another {} is purgeable: caches, snapshots and iCloud files that macOS deletes by itself when space is needed. It counts as available, so you do not have to clean it up.\n\n{snaps}\n\nFiles that share storage are counted in each place, so folders can add up to more than the disk uses.",
            human(v.free),
            human(v.purgeable())
        ),
    );
}

fn entry(dir: &Path, rel: &Path, k: &Node) -> Row {
    let p = dir.join(rel);
    Row {
        icon: if k.denied {
            Icon::Plain("lock".into())
        } else {
            Icon::File(p.clone())
        },
        cols: vec![
            if k.dir && !k.denied {
                fsutil::whole(k.files as usize)
            } else {
                String::new()
            },
            if k.denied {
                "No access".into()
            } else {
                human(k.size)
            },
        ],
        order: vec![0.0, k.files as f64, k.size as f64],
        path: Some(p),
        ..Row::new(
            rel.to_string_lossy(),
            if rel.components().count() > 1 {
                fsutil::name(rel)
            } else {
                k.name.to_string_lossy().into_owned()
            },
        )
    }
}

impl Page for Disk {
    fn view(&self) -> View {
        self.screen.view.clone()
    }
    fn shown(&self) {
        if let Some(t) = self.away.take() {
            t.invalidate();
        }
        if self.ctl.borrow().is_none() {
            let wanted = self.wanted.take();
            if let Some(r) = wanted {
                return self.look(r, false);
            }
            if self.tree.borrow().is_none() {
                return self.start();
            }
        }
        if self.missed.get() {
            self.draw();
        }
    }
    fn refresh(&self) {
        match self.root() {
            Some(r) if self.screen.is_ready() => self.look(r, true),
            _ => {}
        }
    }
    fn hidden(&self) {
        if self.ctl.borrow().is_some() {
            let me = self.me.borrow().clone();
            let t = later(AWAY, move || {
                if let Some(p) = me.upgrade() {
                    p.leave();
                }
            });
            *self.away.borrow_mut() = Some(t);
        }
    }
    fn search(&self, q: &str) {
        let old = self.query.replace(q.to_owned());
        if old != q && self.screen.is_ready() {
            self.draw();
        }
    }
    fn paths(&self) -> Vec<PathBuf> {
        self.list.paths()
    }
    fn close(&self) {
        // A tree of a whole disk is the one big thing in memory; it is read again when needed.
        self.stop();
        *self.watch.borrow_mut() = None;
        *self.tree.borrow_mut() = None;
        self.list.set(vec![]);
        self.map.show(Node::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tiles_fill_the_area_without_overlap() {
        let area = rect(0.0, 0.0, 600.0, 400.0);
        let sizes = [600.0, 300.0, 200.0, 100.0, 50.0, 25.0, 5.0, 0.0];
        let r = squarify(&sizes, area);
        assert_eq!(r.len(), sizes.len());
        let total: f64 = sizes.iter().sum();
        for (s, r) in sizes.iter().zip(&r) {
            let want = s / total * 240_000.0;
            assert!((r.size.width * r.size.height - want).abs() < 1.0);
            assert!(
                r.origin.x >= -0.01
                    && r.origin.x + r.size.width <= 600.01
                    && r.origin.y + r.size.height <= 400.01
            );
        }
        for (i, a) in r.iter().enumerate() {
            for b in &r[i + 1..] {
                let w = (a.origin.x + a.size.width).min(b.origin.x + b.size.width)
                    - a.origin.x.max(b.origin.x);
                let h = (a.origin.y + a.size.height).min(b.origin.y + b.size.height)
                    - a.origin.y.max(b.origin.y);
                assert!(w <= 0.01 || h <= 0.01);
            }
        }
        assert_eq!(squarify(&[0.0, 0.0], area).len(), 2);
        assert!(squarify(&[], area).is_empty());
    }
}
