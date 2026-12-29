//! Menu bar items. Each opens a panel through the expanded interface API of
//! macOS 27, so it behaves like the system's own items with mouse and keyboard.
use super::app;
use super::cards::Kind;
use super::kit::*;
use super::panel::{self, Panel};
use crate::fsutil::human;
use crate::i18n::tr;
use crate::monitor::{self, Shared};
use crate::settings::MENU_ITEMS;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

fn kind(key: &str) -> Option<Kind> {
    Some(match key {
        "cpu" => Kind::Cpu,
        "gpu" => Kind::Gpu,
        "memory" => Kind::Memory,
        "disk" => Kind::Disk,
        "network" => Kind::Network,
        "temperature" => Kind::Sensors,
        "battery" => Kind::Battery,
        _ => return None,
    })
}

struct Item {
    key: String,
    item: Retained<NSStatusItem>,
    link: Retained<Link>,
    /// The readings it shows. None: the owl.
    shows: RefCell<Vec<&'static str>>,
    /// What is drawn now.
    look: RefCell<Option<Vec<Part>>>,
}

#[derive(Default)]
pub struct Bar {
    items: Vec<Item>,
}

#[derive(Default)]
pub struct State {
    key: OnceCell<String>,
    item: OnceCell<objc2::rc::Weak<NSStatusItem>>,
    panel: RefCell<Option<Rc<Panel>>>,
    ending: Cell<bool>,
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
        let p = Rc::new(panel::build(key, kind(key), None));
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
        crate::usage::self_state::set_panel_open(true);
        if let Some(a) = app() {
            a.wake_usage();
            on_main(move || {
                if let Some(a) = app() {
                    a.retune();
                }
            });
            let _ = a;
        }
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

/// Between a symbol and its figure, and between one reading and the next. The second is clearly
/// wider, so that it is plain what belongs together, and both are the same everywhere.
const NEAR: f64 = 4.0;
const APART: f64 = 11.0;
const TALL: f64 = 22.0;

/// One reading in the menu bar.
#[derive(Clone, Debug, PartialEq)]
struct Part {
    symbol: &'static str,
    /// None, one line, or two small ones, each with a sign in front.
    lines: Vec<(&'static str, String)>,
}

/// Stands there while the Mac is kept awake.
const AWAKE: &str = "eye.fill";

/// The items to show and the readings in each. The owl stands there only when nothing else does:
/// next to figures it says nothing.
fn plan(chosen: &[String], split: bool) -> Vec<(String, Vec<&'static str>)> {
    let readings: Vec<&'static str> = MENU_ITEMS
        .iter()
        .map(|m| m.0)
        .filter(|k| kind(k).is_some() && chosen.iter().any(|c| c == k))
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

fn parts(keys: &[&'static str], s: &monitor::Snap) -> Vec<Part> {
    keys.iter()
        .filter_map(|key| {
            let k = kind(key)?;
            let lines = if *key == "network" {
                vec![("↑", tr(&rate(s.up))), ("↓", tr(&rate(s.down)))]
            } else {
                let t = title(key, s);
                vec![("", if t.is_empty() { "–".into() } else { tr(&t) })]
            };
            Some(Part {
                symbol: match k {
                    Kind::Battery => panel::battery_symbol(s),
                    // The arrows say it already.
                    Kind::Network => "",
                    _ => k.symbol(),
                },
                lines,
            })
        })
        .collect()
}

/// Draws readings side by side. A figure gets the room of two digits and stands at its right edge,
/// so the gaps stay equal and neither they nor the icons beside them move while figures change.
fn drawn(parts: &[Part]) -> Retained<NSImage> {
    // SAFETY: a font is the right value for this key.
    let font = |n: f64| unsafe {
        NSDictionary::<NSString, AnyObject>::from_slices(&[NSFontAttributeName], &[&*digits(n)])
    };
    let (big, small) = (font(12.0), font(9.0));
    // SAFETY: only strings and the fonts above are used.
    let wide = |t: &str, f: &NSDictionary<NSString, AnyObject>| unsafe {
        ns(t).sizeWithAttributes(Some(f))
    };
    let mut pictures = vec![];
    let mut texts = vec![];
    let mut x = 0.0;
    for (n, p) in parts.iter().enumerate() {
        if n > 0 {
            x += APART;
        }
        let sign = match p.symbol {
            "owl" => owl(),
            // Only a mark beside the rest.
            AWAKE => symbol_sized(AWAKE, 10.0),
            s => symbol_sized(s, 13.0),
        };
        if let Some(i) = sign {
            let z = i.size();
            pictures.push((i, rect(x, (TALL - z.height) / 2.0, z.width, z.height)));
            x += z.width;
            if !p.lines.is_empty() {
                x += NEAR;
            }
        }
        if let [(_, t)] = &p.lines[..] {
            let z = wide(t, &big);
            let room = z.width.max(wide(&two_digits(t), &big).width);
            texts.push((
                ns(t),
                NSPoint::new(x + room - z.width, ((TALL - z.height) / 2.0).round()),
                big.clone(),
            ));
            x += room;
        } else if !p.lines.is_empty() {
            let room = wide("888 KB/s", &small).width.ceil();
            let sign = wide("↓", &small).width + 2.0;
            for (n, (s, t)) in p.lines.iter().enumerate() {
                let y = TALL - 11.0 * (n as f64 + 1.0);
                let w = wide(t, &small).width;
                texts.push((ns(s), NSPoint::new(x, y), small.clone()));
                texts.push((ns(t), NSPoint::new(x + sign + room - w, y), small.clone()));
            }
            x += sign + room;
        }
    }
    let draw = block2::RcBlock::new(move |_r: NSRect| {
        for (i, r) in &pictures {
            i.drawInRect(*r);
        }
        for (t, p, f) in &texts {
            // SAFETY: the attributes hold only a font.
            unsafe { t.drawAtPoint_withAttributes(*p, Some(f)) };
        }
        true.into()
    });
    let i = NSImage::imageWithSize_flipped_drawingHandler(size(x.ceil(), TALL), false, &draw);
    i.setTemplate(true);
    i
}

/// "5%" → "88%". Longer figures keep their own width.
fn two_digits(t: &str) -> String {
    let n = t.chars().take_while(char::is_ascii_digit).count();
    if n == 1 { format!("8{t}") } else { t.into() }
}

fn owl() -> Option<Retained<NSImage>> {
    let i = NSImage::initWithData(
        <NSImage as AnyThread>::alloc(),
        &NSData::with_bytes(&crate::icon::menu_png(44, 1.0)),
    )?;
    i.setSize(size(20.0, 20.0));
    i.setTemplate(true);
    Some(i)
}

fn short(b: u64) -> String {
    human(b).replace(" bytes", " B").replace(' ', "\u{2009}")
}

/// "1.4 MB/s", never wider than its place.
fn rate(b: u64) -> String {
    match b {
        0..1_000_000 => format!("{} KB/s", b / 1000),
        1_000_000..9_950_000 => format!("{:.1} MB/s", b as f64 / 1e6),
        9_950_000..1_000_000_000 => format!("{} MB/s", b / 1_000_000),
        _ => format!("{:.1} GB/s", b as f64 / 1e9),
    }
}

/// What has to be measured for a figure in the menu bar.
fn figure_wants(key: &str) -> u32 {
    match key {
        "gpu" => monitor::GPU,
        "disk" => monitor::DISKS,
        "temperature" => monitor::HEAT,
        "battery" => monitor::BATTERY,
        _ => 0,
    }
}

/// What stands in the menu bar.
fn title(key: &str, s: &monitor::Snap) -> String {
    match key {
        "cpu" if s.cpu_ok => format!("{:.0}%", s.cpu),
        "gpu" => s.gpu.map(|g| format!("{g:.0}%")).unwrap_or_default(),
        "memory" if s.memory_ok => format!("{:.0}%", s.mem_percent()),
        "disk" => s.disk().map(|d| short(d.available)).unwrap_or_default(),
        "temperature" => s
            .temperatures
            .cpu
            .map(|t| format!("{t:.0}°"))
            .unwrap_or_default(),
        "battery" => s
            .battery
            .as_ref()
            .map(|b| format!("{}%", b.percent))
            .unwrap_or_default(),
        _ => String::new(),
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
            let w = i.shows.borrow().iter().fold(w, |w, k| w | figure_wants(k));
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
    pub fn sync(&mut self, chosen: &[String], split: bool) {
        let bar = NSStatusBar::systemStatusBar();
        let plan = plan(chosen, split);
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

    fn draw(&self, s: &monitor::Snap) {
        let awake = app().is_some_and(|a| a.awake.borrow().until().is_some());
        for (n, i) in self.items.iter().enumerate() {
            let mut now = parts(&i.shows.borrow(), s);
            if awake && n == 0 {
                if now.is_empty() {
                    now.push(Part {
                        symbol: "owl",
                        lines: vec![],
                    });
                }
                now.push(Part {
                    symbol: AWAKE,
                    lines: vec![],
                });
            }
            let Some(b) = i.item.button(mtm()) else {
                continue;
            };
            if i.look.borrow().as_ref() == Some(&now) {
                continue;
            }
            b.setImage(
                if now.is_empty() {
                    owl()
                } else {
                    Some(drawn(&now))
                }
                .as_deref(),
            );
            let mut text: Vec<_> = now
                .iter()
                .flat_map(|p| &p.lines)
                .map(|l| format!("{}{}", l.0, l.1))
                .collect();
            if awake && n == 0 {
                text.push(tr("Keep Awake"));
            }
            // SAFETY: a string is a valid value.
            unsafe { b.setAccessibilityValue(Some(&ns(&text.join(", ")))) };
            *i.look.borrow_mut() = Some(now);
        }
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
    fn one_item_holds_every_reading() {
        let all = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        assert!(plan(&[], false).is_empty());
        assert_eq!(plan(&all(&["owl"]), false), [("owl".into(), vec![])]);
        assert_eq!(plan(&all(&["owl"]), true), [("owl".into(), vec![])]);
        let v = all(&["memory", "owl", "cpu"]);
        assert_eq!(plan(&v, false), [("owl".into(), vec!["cpu", "memory"])]);
        let split = plan(&v, true);
        assert_eq!(split.len(), 2, "no owl beside figures");
        assert_eq!(split[0], ("cpu".into(), vec!["cpu"]));
    }

    #[test]
    fn rates_never_outgrow_their_place() {
        for (b, t) in [
            (0, "0 KB/s"),
            (999_999, "999 KB/s"),
            (1_400_000, "1.4 MB/s"),
            (9_949_999, "9.9 MB/s"),
            (999_999_999, "999 MB/s"),
            (2_500_000_000, "2.5 GB/s"),
        ] {
            assert_eq!(rate(b), t);
            assert!(t.len() <= "888 KB/s".len());
        }
    }

    #[test]
    fn one_digit_keeps_the_room_of_two() {
        assert_eq!(two_digits("5%"), "85%");
        assert_eq!(two_digits("42%"), "42%");
        assert_eq!(two_digits("100%"), "100%");
        assert_eq!(two_digits("–"), "–");
    }
}
