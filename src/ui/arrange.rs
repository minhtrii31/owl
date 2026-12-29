//! The list in which the groups of a panel are shown, hidden and put in order.
use super::board::Board;
use super::cards::Kind;
use super::kit::*;
use super::panel::{Tap, faint, glyph, then};
use super::{app, readings};
use crate::i18n::tr;
use crate::monitor::Shared;
use crate::settings::Layout;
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
    line: Retained<NSStackView>,
    tap: Retained<Tap>,
    check: Retained<NSImageView>,
}

pub struct Arrange {
    pub view: Retained<NSStackView>,
    list: Retained<NSStackView>,
    entries: RefCell<Vec<Entry>>,
    kind: Option<Kind>,
    board: Rc<Board>,
    names: Vec<(&'static str, &'static str)>,
}

impl Arrange {
    pub fn new(kind: Option<Kind>, board: Rc<Board>, d: &Shared) -> Rc<Self> {
        let names = board.all(d).iter().map(|b| (b.id, b.name)).collect();
        let me = Rc::new_cyclic(|me: &Weak<Self>| {
            let list = column(&[], 0.0);
            let about = para(
                "Drag to change the order, or press Option with an arrow key.",
                Style::Small,
                280.0,
            );
            faint(&about);
            let m = me.clone();
            let back = button("Back to Default", move || {
                if let Some(a) = m.upgrade() {
                    a.reset();
                }
            });
            let hide = button("Hide from Menu Bar…", || {
                let Some(k) = super::menubar::open_key() else {
                    return;
                };
                then(move || {
                    if let Some(a) = app() {
                        a.hide_item(&k);
                    }
                });
            });
            let foot = row(&[&back, &spacer(), &hide], 8.0);
            let view = column(&[&about, &list, &foot], 6.0);
            view.setEdgeInsets(NSEdgeInsets {
                top: 4.0,
                left: 8.0,
                bottom: 4.0,
                right: 8.0,
            });
            stretch(&list, &view, 8.0);
            stretch(&foot, &view, 8.0);
            Self {
                view,
                list,
                entries: RefCell::default(),
                kind,
                board,
                names,
            }
        });
        me.build(&me.ids());
        me
    }

    fn layout(&self) -> Layout {
        app()
            .and_then(|a| {
                let s = a.settings.borrow();
                s.panels.get(readings::key(self.kind)).cloned()
            })
            .unwrap_or_default()
    }

    fn ids(&self) -> Vec<&'static str> {
        self.names.iter().map(|n| n.0).collect()
    }

    fn build(self: &Rc<Self>, ids: &[&'static str]) {
        for v in &self.list.arrangedSubviews() {
            v.removeFromSuperview();
        }
        let hidden = self.layout().hidden;
        let mut entries = vec![];
        for id in ids {
            let name = self.names.iter().find(|n| n.0 == *id).map_or("", |n| n.1);
            let me = Rc::downgrade(self);
            let k = *id;
            let tap = Tap::new(&format!("group {id}"), false, move || {
                if let Some(a) = me.upgrade() {
                    a.flip(k);
                }
            });
            let check = glyph("checkmark.circle", 14.0);
            width(&check, 18.0);
            let text = label(name, Style::Body);
            let r = row(&[&check, &text, &spacer()], 8.0);
            fill(&r, &tap, [0.0, 6.0, 0.0, 6.0]);
            let me = Rc::downgrade(self);
            tap.moves(move |by| {
                if let Some(a) = me.upgrade() {
                    a.shift(k, by);
                    a.save();
                }
            });
            // VoiceOver offers these beside showing and hiding.
            let acts: Vec<_> = [("Move Up", -1), ("Move Down", 1)]
                .into_iter()
                .map(|(n, by)| {
                    let me = Rc::downgrade(self);
                    let f = block2::RcBlock::new(move || {
                        if let Some(a) = me.upgrade() {
                            a.shift(k, by);
                            a.save();
                        }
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
            super::panel::centre(&lines, &grip);
            width(&grip, 30.0);
            height(&grip, LINE);
            let me = Rc::downgrade(self);
            *grip.ivars().borrow_mut() = Some(Rc::new(move |y, done| {
                if let Some(a) = me.upgrade() {
                    a.drag(k, y);
                    if done {
                        a.save();
                    }
                }
            }));
            height(&tap, LINE);
            let line = row(&[&tap, &grip], 0.0);
            self.list.addArrangedSubview(&line);
            stretch(&line, &self.list, 0.0);
            let e = Entry {
                id: k,
                line,
                tap,
                check,
            };
            e.mark(!hidden.iter().any(|h| h == k), name);
            entries.push(e);
        }
        *self.entries.borrow_mut() = entries;
    }

    fn reset(self: &Rc<Self>) {
        self.keep(Layout::default());
        if let Some(a) = app()
            && let Ok(d) = a.monitor.data.lock()
        {
            let ids: Vec<_> = self.board.all(&d).iter().map(|b| b.id).collect();
            self.build(&ids);
        }
    }

    /// Shows or hides a group.
    fn flip(&self, id: &'static str) {
        let mut l = self.layout();
        let shown = l.hidden.iter().any(|h| h == id);
        if shown {
            l.hidden.retain(|h| h != id);
        } else {
            l.hidden.push(id.into());
        }
        self.keep(l);
        let name = self.names.iter().find(|n| n.0 == id).map_or("", |n| n.1);
        if let Some(e) = self.entries.borrow().iter().find(|e| e.id == id) {
            e.mark(shown, name);
        }
    }

    /// The pointer is at this height of the window: the group goes there.
    fn drag(&self, id: &'static str, y: f64) {
        let at = self
            .list
            .convertPoint_fromView(NSPoint::new(0.0, y), None)
            .y;
        let (now, last) = {
            let e = self.entries.borrow();
            let Some(n) = e.iter().position(|e| e.id == id) else {
                return;
            };
            (n as i32, e.len() as i32 - 1)
        };
        let from_top = if self.list.isFlipped() {
            at
        } else {
            self.list.bounds().size.height - at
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
            self.list.insertArrangedSubview_atIndex(&line, n as isize);
            stretch(&line, &self.list, 0.0);
            all.swap(n, other);
        }
    }

    fn save(&self) {
        let mut l = self.layout();
        let now: Vec<&str> = self.entries.borrow().iter().map(|e| e.id).collect();
        l.order = merged(&now, &l.order);
        self.keep(l);
    }

    fn keep(&self, l: Layout) {
        self.board.arrange(&l);
        let key = readings::key(self.kind);
        if let Some(a) = app() {
            a.change(move |s| {
                if l == Layout::default() {
                    s.panels.remove(key);
                } else {
                    s.panels.insert(key.into(), l);
                }
            });
        }
    }
}

/// The new order, and behind it what is only absent now, such as the battery of another Mac.
fn merged(now: &[&str], old: &[String]) -> Vec<String> {
    let gone = old.iter().filter(|o| !now.contains(&o.as_str())).cloned();
    now.iter().map(|n| (*n).to_owned()).chain(gone).collect()
}

impl Entry {
    fn mark(&self, on: bool, name: &str) {
        let s = if on {
            "checkmark.circle.fill"
        } else {
            "circle"
        };
        self.check.setImage(symbol_sized(s, 14.0).as_deref());
        self.tap.setAccessibilityLabel(Some(&ns(&format!(
            "{}, {}",
            tr(name),
            tr(if on { "Shown" } else { "Hidden" })
        ))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_that_is_absent_keeps_its_wish() {
        let old = ["b", "x", "a"].map(str::to_owned);
        assert_eq!(merged(&["a", "b"], &old), ["a", "b", "x"]);
    }
}
