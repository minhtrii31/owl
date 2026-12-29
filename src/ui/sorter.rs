//! A list whose lines are shown or hidden, and dragged into an order.
use super::kit::*;
use super::panel::{Tap, centre, glyph};
use crate::i18n::tr;
use objc2::rc::Retained;
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

const LINE: f64 = 32.0;

type Drag = Rc<dyn Fn(f64, bool)>;

define_class!(
    /// The handle a line is dragged by.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlGrip"]
    #[ivars = RefCell<Option<Drag>>]
    pub struct Grip;

    impl Grip {
        #[unsafe(method(mouseDown:))]
        fn down(&self, _e: &NSEvent) {}

        #[unsafe(method(mouseDragged:))]
        fn dragged(&self, e: &NSEvent) {
            self.tell(e, false);
        }

        #[unsafe(method(mouseUp:))]
        fn up(&self, e: &NSEvent) {
            self.tell(e, true);
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn first(&self, _e: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(resetCursorRects))]
        fn cursor(&self) {
            self.addCursorRect_cursor(self.bounds(), &NSCursor::openHandCursor());
        }
    }
);

impl Grip {
    fn new() -> Retained<Self> {
        let t = Self::alloc(mtm()).set_ivars(RefCell::default());
        // SAFETY: plain init of a view.
        unsafe { msg_send![super(t), initWithFrame: rect(0.0, 0.0, 30.0, LINE)] }
    }

    fn tell(&self, e: &NSEvent, done: bool) {
        let f = self.ivars().borrow().clone();
        if let Some(f) = f {
            f(e.locationInWindow().y, done);
        }
    }
}

struct Entry {
    id: &'static str,
    name: &'static str,
    on: bool,
    line: Retained<NSStackView>,
    tap: Retained<Tap>,
    check: Retained<NSImageView>,
}

/// One line: its id, its name, and whether it is shown.
pub type Line = (&'static str, &'static str, bool);

type Told = Box<dyn Fn(&[Line])>;

pub struct Sorter {
    pub view: Retained<NSStackView>,
    entries: RefCell<Vec<Entry>>,
    /// Called with every line in its new order, whenever one was moved, shown or hidden.
    told: Told,
    me: Weak<Self>,
}

impl Sorter {
    pub fn new(lines: &[Line], told: impl Fn(&[Line]) + 'static) -> Rc<Self> {
        let s = Rc::new_cyclic(|me| Self {
            view: column(&[], 0.0),
            entries: RefCell::default(),
            told: Box::new(told),
            me: me.clone(),
        });
        s.fill(lines);
        s
    }

    /// Shows other lines.
    pub fn fill(&self, lines: &[Line]) {
        for v in &self.view.arrangedSubviews() {
            v.removeFromSuperview();
        }
        let entries: Vec<_> = lines.iter().map(|l| self.entry(*l)).collect();
        for e in &entries {
            self.view.addArrangedSubview(&e.line);
            stretch(&e.line, &self.view, 0.0);
        }
        *self.entries.borrow_mut() = entries;
    }

    fn with(&self, f: impl Fn(&Self) + 'static) -> impl Fn() + 'static {
        let me = self.me.clone();
        move || {
            if let Some(s) = me.upgrade() {
                f(&s);
            }
        }
    }

    fn entry(&self, (id, name, on): Line) -> Entry {
        let tap = Tap::new(
            &format!("group {id}"),
            false,
            self.with(move |s| s.flip(id)),
        );
        let check = glyph("checkmark.circle", 14.0);
        width(&check, 18.0);
        let r = row(&[&check, &label(name, Style::Body), &spacer()], 8.0);
        fill(&r, &tap, [0.0, 6.0, 0.0, 6.0]);
        let me = self.me.clone();
        tap.moves(move |by| {
            if let Some(s) = me.upgrade() {
                s.shift(id, by);
                s.tell();
            }
        });
        // VoiceOver offers these beside showing and hiding.
        let acts: Vec<_> = [("Move Up", -1), ("Move Down", 1)]
            .into_iter()
            .map(|(n, by)| {
                let go = self.with(move |s| {
                    s.shift(id, by);
                    s.tell();
                });
                let f = block2::RcBlock::new(move || {
                    go();
                    true.into()
                });
                NSAccessibilityCustomAction::initWithName_handler(
                    NSAccessibilityCustomAction::alloc(),
                    &ns(&tr(n)),
                    Some(&f),
                )
            })
            .collect();
        tap.setAccessibilityCustomActions(Some(&NSArray::from_retained_slice(&acts)));
        let grip = Grip::new();
        let lines = glyph("line.3.horizontal", 12.0);
        lines.setAlphaValue(0.6);
        centre(&lines, &grip);
        width(&grip, 30.0);
        height(&grip, LINE);
        let me = self.me.clone();
        *grip.ivars().borrow_mut() = Some(Rc::new(move |y, done| {
            if let Some(s) = me.upgrade() {
                s.drag(id, y);
                if done {
                    s.tell();
                }
            }
        }));
        height(&tap, LINE);
        let e = Entry {
            id,
            name,
            on,
            line: row(&[&tap, &grip], 0.0),
            tap,
            check,
        };
        e.mark();
        e
    }

    fn tell(&self) {
        let now: Vec<Line> = self
            .entries
            .borrow()
            .iter()
            .map(|e| (e.id, e.name, e.on))
            .collect();
        (self.told)(&now);
    }

    fn flip(&self, id: &'static str) {
        if let Some(e) = self.entries.borrow_mut().iter_mut().find(|e| e.id == id) {
            e.on = !e.on;
            e.mark();
        }
        self.tell();
    }

    /// The pointer is at this height of the window: the line goes there.
    fn drag(&self, id: &'static str, y: f64) {
        let at = self
            .view
            .convertPoint_fromView(NSPoint::new(0.0, y), None)
            .y;
        let (now, last) = {
            let e = self.entries.borrow();
            let Some(n) = e.iter().position(|e| e.id == id) else {
                return;
            };
            (n as i32, e.len() as i32 - 1)
        };
        let from_top = if self.view.isFlipped() {
            at
        } else {
            self.view.bounds().size.height - at
        };
        let to = ((from_top / LINE).floor() as i32).clamp(0, last);
        self.shift(id, to - now);
    }

    fn shift(&self, id: &'static str, by: i32) {
        let mut all = self.entries.borrow_mut();
        for _ in 0..by.abs() {
            let Some(n) = all.iter().position(|e| e.id == id) else {
                return;
            };
            let other = n as i32 + by.signum();
            if other < 0 || other as usize >= all.len() {
                return;
            }
            // The neighbour changes sides. The line that is held stays, or it would lose the pointer.
            let other = other as usize;
            let line = all[other].line.clone();
            line.removeFromSuperview();
            self.view.insertArrangedSubview_atIndex(&line, n as isize);
            stretch(&line, &self.view, 0.0);
            all.swap(n, other);
        }
    }
}

impl Entry {
    fn mark(&self) {
        let s = if self.on {
            "checkmark.circle.fill"
        } else {
            "circle"
        };
        self.check.setImage(symbol_sized(s, 14.0).as_deref());
        self.tap.setAccessibilityLabel(Some(&ns(&format!(
            "{}, {}",
            tr(self.name),
            tr(if self.on { "Shown" } else { "Hidden" })
        ))));
    }
}
