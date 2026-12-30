//! Menu bar items. Each opens a panel through the expanded interface API of
//! macOS 27, so it behaves like the system's own items with mouse and keyboard.
use super::app;
use super::cards::Kind;
use super::figures::{self, AWAKE, Drawn, Look, OWL, Part, drawn, kind, parts};
use super::kit::*;
use super::panel::{self, Panel};
use crate::i18n::tr;
use crate::monitor::{Shared, Snap};
use crate::settings::{MENU_ITEMS, Settings};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

struct Item {
    key: String,
    item: Retained<NSStatusItem>,
    link: Retained<Link>,
    /// The readings it shows. Without any it is the owl.
    shows: RefCell<Vec<&'static str>>,
    /// What is drawn now, and how.
    look: RefCell<Option<(Vec<Part>, Look)>>,
}

#[derive(Default)]
pub struct Bar {
    items: Vec<Item>,
    look: Look,
}

#[derive(Default)]
pub struct State {
    key: OnceCell<String>,
    item: OnceCell<objc2::rc::Weak<NSStatusItem>>,
    panel: RefCell<Option<Rc<Panel>>>,
    ending: Cell<bool>,
    /// The figure that was clicked for the open panel, and what the panel shows now.
    from: Cell<Option<&'static str>>,
    about: Cell<Option<Kind>>,
    /// Tells about clicks outside of Owl while the panel is open.
    clicks: RefCell<Option<Retained<AnyObject>>>,
    /// Where each figure stands in the picture, from its left edge.
    spots: RefCell<Vec<(std::ops::Range<f64>, &'static str)>>,
    /// How wide the picture is.
    wide: Cell<f64>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlStatusDelegate"]
    #[ivars = State]
    struct Link;

    unsafe impl NSObjectProtocol for Link {}

    // NSStatusItemExpandedInterfaceDelegate, new in macOS 27 and not yet in objc2-app-kit.
    impl Link {
        #[unsafe(method(statusItem:didBeginExpandedInterfaceSession:))]
        fn begin(&self, item: &NSStatusItem, _session: &AnyObject) {
            self.open(item);
        }

        #[unsafe(method(statusItemDidEndExpandedInterfaceSession:animated:))]
        fn finish(&self, _item: &NSStatusItem, animated: bool) {
            self.close(animated);
        }

    }

    unsafe impl NSWindowDelegate for Link {
        #[unsafe(method(windowDidResignKey:))]
        fn left(&self, _n: &NSNotification) {
            self.cancel();
        }
    }
);

impl Link {
    fn new(key: &str) -> Retained<Self> {
        let t = Self::alloc(mtm()).set_ivars(State {
            key: OnceCell::from(key.to_owned()),
            ..Default::default()
        });
        // SAFETY: plain init of NSObject.
        unsafe { msg_send![super(t), init] }
    }

    fn open(&self, item: &NSStatusItem) {
        let s = self.ivars();
        let key = s.key.get().map_or("", String::as_str);
        // One figure opens its own panel. Beside the figures, or by keyboard, everything opens.
        let from = self.under_pointer(item);
        let about = kind(key).or_else(|| kind(from?));
        s.from.set(from);
        s.about.set(about);
        let p = Rc::new(panel::build(key, about, None));
        let w = &p.win;
        w.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(self)));
        self.put(&p);
        place(item, &p, false);
        #[cfg(debug_assertions)]
        if std::env::var_os("OWL_PLAY").is_some() {
            // Only a picture is wanted. Whoever uses the Mac meanwhile keeps the keyboard.
            w.orderFrontRegardless();
        } else {
            w.makeKeyAndOrderFront(None);
        }
        #[cfg(not(debug_assertions))]
        w.makeKeyAndOrderFront(None);
        // Nothing is chosen yet: the first arrow key starts at the top.
        w.makeFirstResponder(None);
        self.listen();
        crate::usage::self_state::set_panel_open(true);
        if let Some(a) = app() {
            a.wake_usage();
            on_main(move || {
                if let Some(a) = app() {
                    a.retune();
                }
            });
        }
    }

    /// While the panel is open, macOS does not say when its item is clicked again.
    fn listen(&self) {
        let me = objc2::rc::Weak::from(self);
        let pressed = Cell::new(false);
        let told = block2::RcBlock::new(move |e: std::ptr::NonNull<NSEvent>| {
            let Some(l) = me.load() else { return };
            let Some(i) = l.ivars().item.get().and_then(objc2::rc::Weak::load) else {
                return;
            };
            // SAFETY: AppKit passes a valid event.
            if unsafe { e.as_ref() }.r#type() == NSEventType::LeftMouseDown {
                pressed.set(over(&i));
            } else if pressed.take() && over(&i) {
                // The end of the click that opened the panel is not another click.
                let hit = l.under_pointer(&i);
                // Closing takes this monitor away, so it ends first.
                later(0.0, move || l.again(hit));
            }
        });
        // Like any button, it answers when the mouse button goes up.
        let on = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
            NSEventMask::LeftMouseDown | NSEventMask::LeftMouseUp,
            &told,
        );
        self.deafen();
        *self.ivars().clicks.borrow_mut() = on;
    }

    fn deafen(&self) {
        if let Some(m) = self.ivars().clicks.take() {
            // SAFETY: made by `listen` and removed once.
            unsafe { NSEvent::removeMonitor(&m) };
        }
    }

    /// The item was clicked while its panel is open.
    fn again(&self, hit: Option<&'static str>) {
        let s = self.ivars();
        if s.panel.borrow().is_none() {
            return;
        }
        if closes(hit, s.from.get(), s.about.get()) {
            self.cancel();
        } else {
            s.from.set(hit);
            self.turn(hit.and_then(kind));
        }
    }

    /// The figure below the pointer.
    fn under_pointer(&self, item: &NSStatusItem) -> Option<&'static str> {
        let b = item.button(mtm())?;
        let f = b
            .window()?
            .convertRectToScreen(b.convertRect_toView(b.bounds(), None));
        let at = NSEvent::mouseLocation();
        let inside = (f.origin.y..=f.origin.y + f.size.height).contains(&at.y);
        self.spot(at.x - f.origin.x, f.size.width)
            .filter(|_| inside)
    }

    /// The figure at `x` of a button that is so wide. The picture stands in its middle.
    fn spot(&self, x: f64, button: f64) -> Option<&'static str> {
        let s = self.ivars();
        let x = x - (button - s.wide.get()) / 2.0;
        let spots = s.spots.borrow();
        spots.iter().find(|p| p.0.contains(&x)).map(|p| p.1)
    }

    fn put(&self, p: &Rc<Panel>) {
        *self.ivars().panel.borrow_mut() = Some(p.clone());
        if let Some(a) = app()
            && let Ok(d) = a.monitor.data.lock()
        {
            p.show(&d);
        }
    }

    /// The open panel goes to one reading, or back to all of them.
    fn turn(&self, to: Option<Kind>) {
        let s = self.ivars();
        let Some(old) = s.panel.borrow().clone() else {
            return;
        };
        let key = s.key.get().map_or("", String::as_str);
        s.about.set(to);
        let p = Rc::new(panel::build(key, to, Some(&old.win)));
        self.put(&p);
        if let Some(i) = s.item.get().and_then(objc2::rc::Weak::load) {
            place(&i, &p, true);
        }
        p.win.makeFirstResponder(None);
        on_main(|| {
            if let Some(a) = app() {
                a.retune();
            }
        });
    }

    fn close(&self, animated: bool) {
        self.deafen();
        let p = self.ivars().panel.borrow_mut().take();
        self.ivars().ending.set(false);
        if let Some(p) = p {
            p.win.setDelegate(None);
            if !animated || NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
            {
                p.win.setAnimationBehavior(NSWindowAnimationBehavior::None);
            }
            p.win.orderOut(None);
        }
        crate::usage::self_state::set_panel_open(false);
        on_main(|| {
            if let Some(a) = app() {
                a.wake_usage();
                a.retune();
            }
        });
    }

    /// The user turned to something else: tell the menu bar, which then calls `finish`.
    fn cancel(&self) {
        if self.ivars().panel.borrow().is_none() || self.ivars().ending.replace(true) {
            return;
        }
        let Some(i) = self.ivars().item.get().and_then(objc2::rc::Weak::load) else {
            return;
        };
        // SAFETY: `expandedInterfaceSession` and `cancel` are public API of macOS 27.
        unsafe {
            let s: Option<Retained<AnyObject>> = msg_send![&*i, expandedInterfaceSession];
            match s {
                Some(s) => {
                    let () = msg_send![&*s, cancel];
                }
                None => self.close(true),
            }
        }
    }
}

/// Is the pointer over the item?
fn over(item: &NSStatusItem) -> bool {
    let at = NSEvent::mouseLocation();
    let f = item
        .button(mtm())
        .and_then(|b| b.window())
        .map(|w| w.frame());
    f.is_some_and(|f| {
        (f.origin.x..=f.origin.x + f.size.width).contains(&at.x)
            && (f.origin.y..=f.origin.y + f.size.height).contains(&at.y)
    })
}

/// Does a click on `hit` close the panel that was opened `from` a figure and shows `about` now?
/// A click on another figure turns to that one instead.
fn closes(hit: Option<&str>, from: Option<&str>, about: Option<Kind>) -> bool {
    hit.is_none() || hit == from || hit.and_then(kind) == about
}

/// Right below the item, inside the screen it is on. The upper edge stays where it is when there is
/// more or less to say.
fn place(item: &NSStatusItem, p: &Panel, moves: bool) {
    let w = &p.win;
    let Some(v) = w.contentView() else { return };
    let Some(b) = item.button(mtm()).and_then(|b| b.window()) else {
        p.fit(LOW);
        return w.setContentSize(v.fittingSize());
    };
    let at = b.frame();
    let area = b
        .screen()
        .or_else(|| NSScreen::mainScreen(mtm()))
        .map_or(at, |s| s.visibleFrame());
    let most = at.origin.y - area.origin.y + panel::ROOM - 8.0;
    #[cfg(debug_assertions)]
    let most = std::env::var("OWL_TALL")
        .ok()
        .and_then(|t| t.parse().ok())
        .unwrap_or(most);
    p.fit(most);
    v.layoutSubtreeIfNeeded();
    let f = v.fittingSize();
    if moves && (w.frame().size.height - f.height).abs() < 0.5 {
        return;
    }
    let x = (at.origin.x + at.size.width / 2.0 - f.width / 2.0)
        .min(area.origin.x + area.size.width - f.width - 8.0 + panel::ROOM)
        .max(area.origin.x + 8.0 - panel::ROOM);
    // The window starts right at the menu bar: the gap below it is part of the window.
    let to = rect(x, at.origin.y - f.height, f.width, f.height);
    w.setFrame_display_animate(to, true, moves && !still());
}

/// Whether an item at this place stands in the menu bar of a screen. One without a place keeps its
/// window in a corner at the bottom.
fn placed(f: NSRect) -> bool {
    NSScreen::screens(mtm()).iter().any(|s| {
        let s = s.frame();
        let (x, y) = (
            f.origin.x + f.size.width / 2.0,
            f.origin.y + f.size.height / 2.0,
        );
        let top = s.origin.y + s.size.height;
        f.size.width > 0.0
            && (s.origin.x..s.origin.x + s.size.width).contains(&x)
            // Above the screen while the menu bar hides itself.
            && (top - 60.0..top + 60.0).contains(&y)
    })
}

/// As tall as a panel gets when its screen is not known.
const LOW: f64 = 700.0;

/// See `Link::turn`.
pub fn turn(to: Option<Kind>) {
    if let Some(l) = open_link() {
        l.turn(to);
    }
}

fn open_link() -> Option<Retained<Link>> {
    let a = app()?;
    let bar = a.bar.borrow();
    bar.items
        .iter()
        .find(|i| i.link.ivars().panel.borrow().is_some())
        .map(|i| i.link.clone())
}

/// The pointer is at a moment of the charts in the open panel.
#[cfg(debug_assertions)]
pub fn try_point(part: f64) -> bool {
    open_link()
        .and_then(|l| l.ivars().panel.borrow().clone())
        .is_some_and(|p| p.try_point(part))
}

/// The open panel turns to the list of its groups, or back.
pub fn arrange() {
    let Some(p) = open_link().and_then(|l| l.ivars().panel.borrow().clone()) else {
        return;
    };
    if let Some(a) = app() {
        if let Ok(d) = a.monitor.data.lock() {
            p.arrange(&d);
        }
        a.redraw();
    }
}

/// The item whose panel is open.
pub fn open_key() -> Option<String> {
    open_link()?.ivars().key.get().cloned()
}

/// Closes whatever panel is open.
pub fn dismiss() {
    if let Some(a) = app() {
        let bar = a.bar.borrow();
        bar.items.iter().for_each(|i| i.link.cancel());
    }
}

/// The items to show and the readings in each. The owl stands there only when nothing else does:
/// next to figures it says nothing.
fn plan(chosen: &[String], split: bool) -> Vec<(String, Vec<&'static str>)> {
    // In the order they were chosen.
    let readings: Vec<&'static str> = chosen
        .iter()
        .filter_map(|c| MENU_ITEMS.iter().map(|m| m.0).find(|m| m == c && *m != OWL))
        .collect();
    if chosen.is_empty() {
        vec![]
    } else if split && !readings.is_empty() {
        readings
            .into_iter()
            .map(|k| (k.to_owned(), vec![k]))
            .collect()
    } else {
        vec![("owl".into(), readings)]
    }
}

impl Bar {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn open(&self) -> bool {
        self.items
            .iter()
            .any(|i| i.link.ivars().panel.borrow().is_some())
    }

    pub fn wants(&self) -> u32 {
        self.items.iter().fold(0, |w, i| {
            let open = i.link.ivars().panel.borrow().clone();
            // Only the figures in the menu bar are measured while the panel is closed.
            let w = i
                .shows
                .borrow()
                .iter()
                .fold(w, |w, k| w | figures::wants(k));
            open.map_or(w, |p| w | p.wants())
        })
    }

    /// Takes every item away.
    pub fn clear(self) {
        for i in self.items {
            i.link.close(false);
            NSStatusBar::systemStatusBar().removeStatusItem(&i.item);
        }
    }

    /// Adds and removes items to match the settings.
    pub fn sync(&mut self, s: &Settings) {
        let bar = NSStatusBar::systemStatusBar();
        let plan = plan(&s.menu_items, s.menu_split);
        self.look = Look::of(s);
        self.items.retain(|i| {
            let keep = plan.iter().any(|p| p.0 == i.key);
            if !keep {
                i.link.cancel();
                bar.removeStatusItem(&i.item);
            }
            keep
        });
        for (k, readings) in &plan {
            if let Some(i) = self.items.iter().find(|i| i.key == *k) {
                if *i.shows.borrow() != *readings {
                    i.shows.borrow_mut().clone_from(readings);
                    i.look.take();
                }
                continue;
            }
            let name = MENU_ITEMS.iter().find(|m| m.0 == k).map_or("Owl", |m| m.1);
            let item = bar.statusItemWithLength(NSVariableStatusItemLength);
            if let Some(b) = item.button(mtm()) {
                b.setImagePosition(NSCellImagePosition::ImageOnly);
                b.setToolTip(Some(&ns(&if k == "owl" { "Owl".into() } else { tr(name) })));
                b.setAccessibilityLabel(Some(&ns(&tr(name))));
            }
            // macOS remembers the position of each item under this name.
            item.setAutosaveName(Some(&ns(&format!("Owl {k}"))));
            let link = Link::new(k);
            let _ = link.ivars().item.set(objc2::rc::Weak::from_retained(&item));
            // SAFETY: public API of macOS 27; the delegate is weak and kept by this struct.
            unsafe { msg_send![&*item, setExpandedInterfaceDelegate: &*link] }
            self.items.push(Item {
                key: k.clone(),
                item,
                link,
                shows: RefCell::new(readings.clone()),
                look: RefCell::default(),
            });
        }
        if let Some(a) = app()
            && let Ok(d) = a.monitor.data.lock()
        {
            self.draw(&d.now);
        }
    }

    fn draw(&self, s: &Snap) {
        let awake = app().is_some_and(|a| a.awake.borrow().until().is_some());
        for (n, i) in self.items.iter().enumerate() {
            let mut now = parts(&i.shows.borrow(), s, self.look);
            if awake && n == 0 {
                if now.is_empty() {
                    now.push(Part::mark(OWL));
                }
                now.push(Part::mark(AWAKE));
            }
            let Some(b) = i.item.button(mtm()) else {
                continue;
            };
            if i.look
                .borrow()
                .as_ref()
                .is_some_and(|l| l.0 == now && l.1 == self.look)
            {
                continue;
            }
            let Drawn { image, spots } = if now.is_empty() {
                drawn(&[Part::mark(OWL)], self.look)
            } else {
                drawn(&now, self.look)
            };
            b.setImage(Some(&image));
            i.link.ivars().wide.set(image.size().width);
            *i.link.ivars().spots.borrow_mut() = spots;
            // SAFETY: a string is a valid value.
            unsafe { b.setAccessibilityValue(Some(&ns(&figures::spoken(&now)))) };
            *i.look.borrow_mut() = Some((now, self.look));
        }
    }

    /// Whether macOS shows every item. It leaves out what does not fit beside the menus, and what is
    /// switched off in System Settings.
    pub fn seen(&self) -> bool {
        self.items.iter().all(|i| {
            let w = i.item.button(mtm()).and_then(|b| b.window());
            i.item.isVisible() && w.is_some_and(|w| placed(w.frame()))
        })
    }

    pub fn tick(&self, d: &Shared) {
        self.draw(&d.now);
        for i in &self.items {
            let p = i.link.ivars().panel.borrow().clone();
            if let Some(p) = p {
                p.show(d);
                place(&i.item, &p, true);
            }
        }
    }

    /// For the test driver: the same calls the menu bar makes.
    #[cfg(debug_assertions)]
    pub fn try_open(&self, key: &str) -> Option<Retained<NSWindow>> {
        let i = self.items.iter().find(|i| i.key == key)?;
        i.link.open(&i.item);
        let p = i.link.ivars().panel.borrow();
        p.as_ref()
            .map(|p| Retained::into_super(Retained::into_super(p.win.clone())))
    }
    /// Opens the first item as if the pointer was on a figure, or beside all of them.
    #[cfg(debug_assertions)]
    pub fn try_figure(&self, key: &str) -> Option<()> {
        let i = self.items.first()?;
        let wide = i.item.button(mtm())?.bounds().size.width;
        let s = i.link.ivars();
        let edge = (wide - s.wide.get()) / 2.0;
        let x = s
            .spots
            .borrow()
            .iter()
            .find(|p| p.1 == key)
            .map_or(0.5, |p| edge + (p.0.start + p.0.end) / 2.0);
        let hit = i.link.spot(x, wide);
        println!("figure {key}: {hit:?} of {:?}", s.spots.borrow());
        i.link.open(&i.item);
        i.link.turn(hit.and_then(kind));
        Some(())
    }
    #[cfg(debug_assertions)]
    pub fn try_close(&self) {
        self.items.iter().for_each(|i| i.link.close(false));
    }
    #[cfg(debug_assertions)]
    pub fn buttons(&self) -> Vec<(String, Retained<NSStatusItem>)> {
        self.items
            .iter()
            .map(|i| (i.key.clone(), i.item.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_click_closes_and_another_figure_turns() {
        let (cpu, ram) = (Some("cpu"), Some("memory"));
        assert!(closes(cpu, cpu, Some(Kind::Cpu)));
        assert!(!closes(ram, cpu, Some(Kind::Cpu)));
        // The panel was turned to another reading by its title.
        assert!(closes(cpu, cpu, Some(Kind::Memory)));
        assert!(closes(ram, cpu, Some(Kind::Memory)));
        // The owl, the room beside a figure, or a panel opened by keyboard.
        assert!(closes(None, None, None));
        assert!(closes(None, cpu, Some(Kind::Cpu)));
        assert!(!closes(cpu, None, None));
    }

    #[test]
    fn one_item_holds_every_reading() {
        let all = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        assert!(plan(&[], false).is_empty());
        assert_eq!(plan(&all(&["owl"]), false), [("owl".into(), vec![])]);
        assert_eq!(plan(&all(&["owl"]), true), [("owl".into(), vec![])]);
        let v = all(&["memory", "owl", "cpu"]);
        assert_eq!(
            plan(&v, false),
            [("owl".into(), vec!["memory", "cpu"])],
            "in this order"
        );
        let split = plan(&v, true);
        assert_eq!(split.len(), 2, "no owl beside figures");
        assert_eq!(split[1], ("cpu".into(), vec!["cpu"]));
    }
}
