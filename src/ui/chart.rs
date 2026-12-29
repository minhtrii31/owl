//! The last five minutes of a reading. All charts of a panel share one time axis, so what happened at
//! the same moment stands in one line, and pointing at a moment shows every reading as it was then.
use super::board::warning;
use super::kit::*;
use super::readings::{Plot, Scale};
use crate::fsutil::now;
use crate::i18n::tr;
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, OnceCell, RefCell};

/// Seconds shown.
pub const SPAN: i64 = 300;
/// Room for the mark of the newest reading.
const DOT: f64 = 3.0;
/// The figures of the scale, to the right of a large chart.
const SCALE: f64 = 34.0;

/// Everyone knows where a percentage ends.
fn says_scale(p: &Plot) -> bool {
    p.scale != Scale::Percent
}

/// What a large chart keeps free to its right.
pub fn beside(p: &Plot) -> f64 {
    if says_scale(p) { SCALE } else { DOT }
}

/// The reading at a moment, between the two beside it. None in a gap and outside of what is known.
pub fn reading_at(l: &[(i64, f32)], t: i64) -> Option<f64> {
    let after = l.partition_point(|p| p.0 < t);
    let b = l.get(after)?;
    if b.0 == t {
        return (!b.1.is_nan()).then(|| f64::from(b.1));
    }
    let a = l.get(after.checked_sub(1)?)?;
    let k = (t - a.0) as f64 / (b.0 - a.0) as f64;
    let v = f64::from(a.1) + f64::from(b.1 - a.1) * k;
    v.is_finite().then_some(v)
}

/// A smooth line through every point that never goes above or below its neighbours: a curve must not
/// show a peak that was not there.
fn smooth(v: &[NSPoint]) -> Retained<NSBezierPath> {
    let path = NSBezierPath::new();
    let Some(first) = v.first() else {
        return path;
    };
    path.moveToPoint(*first);
    let slope: Vec<f64> = v
        .windows(2)
        .map(|w| (w[1].y - w[0].y) / (w[1].x - w[0].x).max(1e-6))
        .collect();
    let at = |i: usize| match (i.checked_sub(1).and_then(|n| slope.get(n)), slope.get(i)) {
        (Some(a), Some(b)) if a * b > 0.0 => 2.0 * a * b / (a + b),
        (Some(_), Some(_)) => 0.0,
        (Some(s), None) | (None, Some(s)) => *s,
        (None, None) => 0.0,
    };
    for (i, w) in v.windows(2).enumerate() {
        let third = (w[1].x - w[0].x) / 3.0;
        path.curveToPoint_controlPoint1_controlPoint2(
            w[1],
            NSPoint::new(w[0].x + third, w[0].y + at(i) * third),
            NSPoint::new(w[1].x - third, w[1].y - at(i + 1) * third),
        );
    }
    path
}

#[derive(Default)]
pub struct State {
    plot: RefCell<Option<Plot>>,
    /// With a scale and lines behind it.
    large: Cell<bool>,
    warn: Cell<bool>,
    /// The moment under the pointer.
    at: Cell<Option<i64>>,
    dot: OnceCell<Retained<Dot>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlChart"]
    #[ivars = State]
    pub struct Chart;

    impl Chart {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _r: NSRect) {
            if let Some(p) = &*self.ivars().plot.borrow() {
                self.paint(p);
            }
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            // SAFETY: calling the overridden method.
            let () = unsafe { msg_send![super(self), layout] };
            self.mark(false);
        }
    }
);

define_class!(
    /// Where the line is now, or was at the moment under the pointer.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlChartDot"]
    #[ivars = Cell<bool>]
    pub struct Dot;

    impl Dot {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _r: NSRect) {
            ink(self.ivars().get()).setFill();
            NSBezierPath::bezierPathWithOvalInRect(self.bounds()).fill();
        }
    }
);

/// The accent colour the user chose for their Mac. Orange only says that something is wrong.
fn ink(warn: bool) -> Retained<NSColor> {
    if warn {
        warning()
    } else {
        NSColor::controlAccentColor()
    }
}

fn peak(p: &Plot) -> f64 {
    p.lines
        .iter()
        .flat_map(|l| &l.1)
        .map(|v| f64::from(v.1))
        .fold(0.0, f64::max)
}

type Look = Retained<NSDictionary<NSString, objc2::runtime::AnyObject>>;

pub fn caption() -> Look {
    // SAFETY: a font and a colour are the right values for these keys.
    unsafe {
        NSDictionary::from_slices(
            &[NSFontAttributeName, NSForegroundColorAttributeName],
            &[&*digits(10.0), &*NSColor::secondaryLabelColor()],
        )
    }
}

impl Chart {
    pub fn new(name: &str, large: bool) -> Retained<Self> {
        let t = Self::alloc(mtm()).set_ivars(State {
            large: Cell::new(large),
            ..Default::default()
        });
        // SAFETY: plain init of a view.
        let t: Retained<Self> =
            unsafe { msg_send![super(t), initWithFrame: rect(0.0, 0.0, 120.0, 30.0)] };
        height(&t, if large { 84.0 } else { 32.0 });
        let dot = Dot::alloc(mtm()).set_ivars(Cell::new(false));
        // SAFETY: plain init of a view.
        let dot: Retained<Dot> =
            unsafe { msg_send![super(dot), initWithFrame: rect(0.0, 0.0, 2.0 * DOT, 2.0 * DOT)] };
        dot.setHidden(true);
        t.addSubview(&dot);
        let _ = t.ivars().dot.set(dot);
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

    /// Where the lines are drawn.
    fn area(&self) -> NSRect {
        let b = self.bounds().size;
        let s = self.ivars();
        let plot = s.plot.borrow();
        let right = plot.as_ref().filter(|_| s.large.get()).map_or(DOT, beside);
        rect(0.0, DOT, b.width - right, b.height - 2.0 * DOT)
    }

    fn x(&self, t: i64) -> f64 {
        let a = self.area().size.width;
        a * (1.0 - (now() - t) as f64 / SPAN as f64)
    }

    /// The moment at a place, given in the window. None beside the chart; above and below it is
    /// the caller's to know.
    pub fn moment(&self, p: NSPoint) -> Option<i64> {
        let x = self.convertPoint_fromView(p, None).x;
        let w = self.area().size.width;
        (0.0..=w + DOT)
            .contains(&x)
            .then(|| now() - ((1.0 - (x / w).min(1.0)) * SPAN as f64).round() as i64)
    }

    /// The readings at a moment, in the order of the lines.
    pub fn readings(&self, t: i64) -> Vec<String> {
        let p = self.ivars().plot.borrow();
        let Some(p) = &*p else { return vec![] };
        p.lines
            .iter()
            .map(|l| reading_at(&l.1, t).map_or_else(|| "–".into(), |v| p.scale.say(v)))
            .collect()
    }

    pub fn point(&self, at: Option<i64>) {
        if self.ivars().at.replace(at) != at {
            self.setNeedsDisplay(true);
            self.mark(false);
        }
    }

    pub fn show(&self, p: &Plot, warn: bool) {
        let s = self.ivars();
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
        let first = s.plot.borrow().is_none();
        *s.plot.borrow_mut() = Some(p.clone());
        s.warn.set(warn);
        self.setNeedsDisplay(true);
        self.mark(!first);
    }

    fn y(&self, v: f64, top: f64) -> f64 {
        let a = self.area();
        a.origin.y + (v / top).clamp(0.0, 1.0) * a.size.height
    }

    /// Puts the dot on the line. It glides to a new reading; everything else stands still.
    fn mark(&self, glide: bool) {
        let s = self.ivars();
        let (p, Some(dot)) = (s.plot.borrow(), s.dot.get()) else {
            return;
        };
        let place = p.as_ref().and_then(|p| {
            let l = &p.lines.first()?.1;
            let (t, v) = match s.at.get() {
                Some(t) => (t, reading_at(l, t)?),
                None => l
                    .last()
                    .filter(|v| !v.1.is_nan() && now() - v.0 < 60)
                    .map(|v| (v.0, f64::from(v.1)))?,
            };
            Some(NSPoint::new(
                self.x(t).clamp(0.0, self.area().size.width) - DOT,
                self.y(v, p.scale.top(peak(p)).0) - DOT,
            ))
        });
        let was = dot.isHidden();
        dot.setHidden(place.is_none());
        dot.ivars().set(s.warn.get());
        dot.setNeedsDisplay(true);
        let Some(to) = place else { return };
        if glide && !was && !still() {
            let d = dot.clone();
            animate(0.35, move || {
                // SAFETY: the proxy of a view answers like the view.
                unsafe {
                    let a: Retained<Dot> = msg_send![&*d, animator];
                    a.setFrameOrigin(to);
                }
            });
        } else {
            dot.setFrameOrigin(to);
        }
    }

    fn paint(&self, p: &Plot) {
        let s = self.ivars();
        let b = self.bounds().size;
        let area = self.area();
        let (top, text) = p.scale.top(peak(p));
        let thin = |from: NSPoint, to: NSPoint| {
            let l = NSBezierPath::new();
            l.moveToPoint(from);
            l.lineToPoint(to);
            l.setLineWidth(1.0);
            l.stroke();
        };
        let low = area.origin.y;
        if s.large.get() && says_scale(p) {
            // Only how high the scale goes. More lines would compete with the one that matters.
            let look = caption();
            let t = ns(&tr(&text));
            // SAFETY: only the attributes above.
            unsafe {
                let z = t.sizeWithAttributes(Some(&look));
                t.drawAtPoint_withAttributes(
                    NSPoint::new(b.width - z.width, b.height - z.height),
                    Some(&look),
                );
            }
        }
        if let Some(t) = s.at.get() {
            NSColor::labelColor()
                .colorWithAlphaComponent(0.35)
                .setStroke();
            let x = self.x(t).round() + 0.5;
            thin(NSPoint::new(x, 0.0), NSPoint::new(x, b.height));
        }
        let Some(g) = NSGraphicsContext::currentContext() else {
            return;
        };
        let cg = g.CGContext();
        objc2_core_graphics::CGContext::save_g_state(Some(&cg));
        NSBezierPath::clipRect(rect(0.0, 0.0, area.size.width + DOT, b.height));
        // SAFETY: no extra information is given.
        unsafe {
            objc2_core_graphics::CGContext::begin_transparency_layer(Some(&cg), None);
        }
        for (n, (_, l)) in p.lines.iter().enumerate().rev() {
            for l in l.split(|p| p.1.is_nan()) {
                // One reading before the edge, so that the line comes from outside.
                let from = l
                    .iter()
                    .rposition(|p| now() - p.0 > SPAN)
                    .unwrap_or(0)
                    .min(l.len());
                let v: Vec<NSPoint> = l[from..]
                    .iter()
                    .map(|p| NSPoint::new(self.x(p.0), self.y(f64::from(p.1), top)))
                    .collect();
                let (Some(first), Some(last)) = (v.first(), v.last()) else {
                    continue;
                };
                let path = smooth(&v);
                if n == 0 {
                    let c = ink(s.warn.get());
                    let under: Retained<NSBezierPath> = path.copy();
                    under.lineToPoint(NSPoint::new(last.x, low));
                    under.lineToPoint(NSPoint::new(first.x, low));
                    under.closePath();
                    let fade = NSGradient::initWithStartingColor_endingColor(
                        <NSGradient as objc2::AnyThread>::alloc(),
                        &c.colorWithAlphaComponent(0.02),
                        &c.colorWithAlphaComponent(0.34),
                    );
                    if let Some(f) = fade {
                        f.drawInBezierPath_angle(&under, 90.0);
                    }
                    c.setStroke();
                    path.setLineWidth(1.5);
                } else {
                    // The second line is told apart without colour too: thinner and not filled.
                    NSColor::labelColor()
                        .colorWithAlphaComponent(0.55)
                        .setStroke();
                    path.setLineWidth(1.0);
                }
                path.setLineJoinStyle(NSLineJoinStyle::Round);
                path.setLineCapStyle(NSLineCapStyle::Round);
                path.stroke();
            }
        }
        // What is longer ago steps back.
        g.setCompositingOperation(NSCompositingOperation::DestinationIn);
        let black = NSColor::blackColor();
        if let Some(f) = NSGradient::initWithStartingColor_endingColor(
            <NSGradient as objc2::AnyThread>::alloc(),
            &black.colorWithAlphaComponent(0.25),
            &black,
        ) {
            f.drawInRect_angle(rect(0.0, 0.0, area.size.width + DOT, b.height), 0.0);
        }
        objc2_core_graphics::CGContext::end_transparency_layer(Some(&cg));
        objc2_core_graphics::CGContext::restore_g_state(Some(&cg));
    }
}

/// "2 minutes 10 seconds ago".
pub fn ago(secs: i64) -> String {
    match (secs / 60, secs % 60) {
        (0, s) if s < 3 => "Now".into(),
        (0, s) => format!("{s} seconds ago"),
        (m, s) => format!("{m}:{s:02} minutes ago"),
    }
}

define_class!(
    /// The time below charts that stand one under the other.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlTimeAxis"]
    #[ivars = Cell<Option<i64>>]
    pub struct Axis;

    impl Axis {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _r: NSRect) {
            let w = self.bounds().size.width;
            let look = caption();
            let write = |t: &str, x: f64| {
                let t = ns(&tr(t));
                // SAFETY: only the attributes of `caption`.
                unsafe {
                    let z = t.sizeWithAttributes(Some(&look));
                    let x = (x * w - z.width * x).clamp(0.0, (w - z.width).max(0.0));
                    t.drawAtPoint_withAttributes(NSPoint::new(x, 1.0), Some(&look));
                }
            };
            match self.ivars().get() {
                Some(t) => {
                    let back = now() - t;
                    write(&ago(back), 1.0 - back as f64 / SPAN as f64);
                }
                None => {
                    write("5 minutes ago", 0.0);
                    write("Now", 1.0);
                }
            }
        }
    }
);

pub fn axis() -> Retained<Axis> {
    let a = Axis::alloc(mtm()).set_ivars(Cell::new(None));
    // SAFETY: plain init of a view.
    let a: Retained<Axis> =
        unsafe { msg_send![super(a), initWithFrame: rect(0.0, 0.0, 120.0, 14.0)] };
    height(&a, 14.0);
    a
}

impl Axis {
    pub fn point(&self, at: Option<i64>) {
        if self.ivars().replace(at) != at {
            self.setNeedsDisplay(true);
        }
    }
}

type Told = Box<dyn Fn(Option<NSPoint>)>;

define_class!(
    /// Tells where the pointer is while it moves over what is inside.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlChartStage"]
    #[ivars = Told]
    pub struct Stage;

    impl Stage {
        #[unsafe(method(mouseMoved:))]
        fn moved(&self, e: &NSEvent) {
            self.ivars()(Some(e.locationInWindow()));
        }

        #[unsafe(method(mouseExited:))]
        fn left(&self, _e: &NSEvent) {
            self.ivars()(None);
        }
    }
);

pub fn stage(inside: &NSView, told: impl Fn(Option<NSPoint>) + 'static) -> Retained<Stage> {
    let s = Stage::alloc(mtm()).set_ivars(Box::new(told) as Told);
    // SAFETY: plain init of a view.
    let s: Retained<Stage> =
        unsafe { msg_send![super(s), initWithFrame: rect(0.0, 0.0, 200.0, 200.0)] };
    fill(inside, &s, [0.0; 4]);
    // SAFETY: the area belongs to the view, which is its owner and outlives it.
    unsafe {
        let a = NSTrackingArea::initWithRect_options_owner_userInfo(
            <NSTrackingArea as objc2::AnyThread>::alloc(),
            NSRect::ZERO,
            NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::MouseMoved
                | NSTrackingAreaOptions::ActiveAlways
                | NSTrackingAreaOptions::InVisibleRect,
            Some(&s),
            None,
        );
        s.addTrackingArea(&a);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moment_has_the_reading_it_had() {
        let l = [(10, 2.0), (20, 6.0), (23, f32::NAN), (30, 1.0)];
        assert_eq!(reading_at(&l, 10), Some(2.0));
        assert_eq!(reading_at(&l, 15), Some(4.0), "between two readings");
        assert_eq!(reading_at(&l, 22), None, "in a gap");
        assert_eq!(reading_at(&l, 9), None, "before the first");
        assert_eq!(reading_at(&l, 31), None, "after the last");
        assert_eq!(reading_at(&[], 5), None);
    }

    #[test]
    fn time_is_said_as_people_do() {
        assert_eq!(ago(1), "Now");
        assert_eq!(ago(40), "40 seconds ago");
        assert_eq!(ago(130), "2:10 minutes ago");
    }
}
