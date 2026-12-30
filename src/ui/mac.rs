//! Pages about the running Mac: Overview, Processes, Startup, Maintenance, Updates and History.
use super::cards::{self, Card};
use super::detail::Detail;
use super::flow::{self, RemoveButton};
use super::kit::*;
use super::outline::{Icon, List, Row, col};
use super::screen::{self, FRESH, Note, Screen};
use super::{Page, app, env};
use crate::fsutil::{self, Ctl, human, human_mem};
use crate::i18n::tr;
use crate::identity::App;
use crate::journal::{self, Mode, Operation, State, Step};
use crate::monitor::{self, Group, Snap};
use crate::settings::Settings;
use crate::startup::{self, Entry, Kind};
use crate::updates::{self, Candidate, Source, Update};
use crate::{maintenance, ops};
use objc2::rc::Retained;
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::Instant;

type Me<T> = Rc<RefCell<Weak<T>>>;

/// A click handler for a page that does not exist yet when its buttons are made.
fn act<T: 'static>(me: &Me<T>, f: impl Fn(Rc<T>) + 'static) -> impl Fn() + 'static {
    let me = me.clone();
    move || {
        let p = me.borrow().upgrade();
        if let Some(p) = p {
            f(p);
        }
    }
}

// ---- Overview ----

pub struct Overview {
    view: View,
    grid: Retained<cards::Grid>,
    cards: Vec<Card>,
    /// All cards.
    all: View,
    /// The page that was opened with a card.
    detail: RefCell<Option<Rc<Detail>>>,
    /// Says that macOS does not show Owl in the menu bar.
    unseen: View,
    /// Readings in a row at which it was not there. A new item takes a moment to appear.
    missed: Cell<u32>,
    /// The user has read it. It comes back the next time Owl opens.
    read: Cell<bool>,
}

impl Overview {
    pub fn new() -> Rc<Self> {
        let me: Me<Self> = Rc::default();
        let cards: Vec<Card> = cards::ALL
            .iter()
            .map(|k| Card::new(*k, act_with(&me, |p, k| p.open(k))))
            .collect();
        let grid = cards::grid(cards.iter().map(|c| &*c.view), false);
        let view = NSView::new(mtm());
        let plate = cards::plate(false);
        let words = super::prefs::unseen(560.0);
        let close = icon_button("xmark", "Hide This Notice", act(&me, |p| p.dismiss()));
        close.setBordered(false);
        words.addArrangedSubview(&close);
        fill(&words, &plate, [9.0, 14.0, 9.0, 12.0]);
        let unseen = NSView::new(mtm());
        // In line with the cards below.
        fill(&plate, &unseen, [12.0, 20.0, 0.0, 20.0]);
        unseen.setHidden(true);
        let all = column(&[&unseen, &grid], 0.0);
        stretch(&unseen, &all, 0.0);
        stretch(&grid, &all, 0.0);
        let scroll = super::board::up(&scrolling(&all));
        fill(&scroll, &view, [0.0; 4]);
        let p = Rc::new(Self {
            view,
            grid,
            cards,
            all: scroll,
            detail: RefCell::default(),
            unseen,
            missed: Cell::new(0),
            read: Cell::new(false),
        });
        *me.borrow_mut() = Rc::downgrade(&p);
        p
    }

    /// Turns to everything about one kind.
    fn open(self: Rc<Self>, k: cards::Kind) {
        let Some(a) = app() else { return };
        let me = Rc::downgrade(&self);
        let turn = move |to| match (me.upgrade(), to) {
            (Some(p), Some(k)) => p.open(k),
            (Some(p), None) => p.back(),
            _ => {}
        };
        let all: Vec<_> = (self.cards.iter())
            .filter(|c| c.opens())
            .map(|c| Some(c.kind))
            .collect();
        let d = Rc::new(Detail::new(k, &all, turn));
        if let Ok(now) = a.monitor.data.lock() {
            d.show(&now);
        }
        fill(&d.view, &self.view, [0.0; 4]);
        appear(&d.view);
        self.all.setHidden(true);
        if let Some(old) = self.detail.replace(Some(d)) {
            old.view.removeFromSuperview();
        }
        // The apps are read only while someone looks.
        a.retune();
    }

    /// Back to all cards, which are where they were.
    fn back(&self) {
        let Some(d) = self.detail.take() else { return };
        d.view.removeFromSuperview();
        self.all.setHidden(false);
        if let Some(a) = app() {
            a.redraw();
        }
    }

    fn dismiss(&self) {
        self.read.set(true);
        self.unseen.setHidden(true);
    }
}

impl Page for Overview {
    fn view(&self) -> View {
        self.view.clone()
    }
    fn refreshes(&self) -> bool {
        false
    }
    fn wants(&self) -> u32 {
        match &*self.detail.borrow() {
            Some(d) => d.wants(),
            None => self.cards.iter().fold(0, |w, c| w | c.wants()),
        }
    }
    fn hidden(&self) {
        self.back();
    }
    fn again(&self) {
        self.back();
    }
    fn tick(&self, d: &monitor::Shared) {
        let open = self.detail.borrow().clone();
        if let Some(o) = open {
            return o.show(d);
        }
        // Every card has to take the new reading.
        let moved = self.cards.iter().filter(|c| c.show(d)).count();
        if moved > 0 {
            self.grid.setNeedsLayout(true);
        }
        // Without a menu bar, such as in full screen, there is nothing to find out.
        let gone = NSMenu::menuBarVisible(mtm())
            && app().is_some_and(|a| {
                !a.settings.borrow().menu_items.is_empty() && !a.bar.borrow().seen()
            });
        self.missed
            .set(if gone { self.missed.get() + 1 } else { 0 });
        self.unseen
            .setHidden(self.read.get() || self.missed.get() < 5);
    }
}

// ---- Processes ----

#[derive(Clone, Copy, PartialEq, Eq)]
enum Range {
    Now,
    /// So many days, including today.
    Days(u32),
}

const RANGES: [(&str, Range); 3] = [
    ("Now", Range::Now),
    ("Today", Range::Days(1)),
    ("7 Days", Range::Days(7)),
];

pub struct Processes {
    screen: Rc<Screen>,
    tabs: Retained<NSSegmentedControl>,
    /// What runs now.
    list: List,
    /// What was recorded: the whole Mac above its apps.
    recorded: Retained<NSStackView>,
    mac: RefCell<Option<View>>,
    apps: List,
    text: Retained<NSTextField>,
    quit: Retained<NSButton>,
    force: Retained<NSButton>,
    groups: RefCell<Vec<Group>>,
    /// The list has the use of each app, not only its memory.
    filled: Cell<bool>,
    /// Apps that were asked to quit and are still there.
    ending: RefCell<Vec<String>>,
    range: Cell<Range>,
    /// The app whose page is open.
    open: RefCell<Option<String>>,
    me: Me<Self>,
}

impl Processes {
    pub fn new() -> Rc<Self> {
        let list = List::new(
            "Running apps and processes",
            "Name",
            &[
                col("CPU", 70.0, true),
                col("Memory", 80.0, true),
                col("Disk", 90.0, true),
                col("Processes", 84.0, true),
            ],
            false,
        );
        list.sort(1, false);
        list.live();
        let apps = super::usage::list();
        let recorded = column(&[&apps.scroll], 10.0);
        stretch(&apps.scroll, &recorded, 0.0);
        recorded.setHidden(true);

        let names: Vec<_> = RANGES.iter().map(|r| ns(&tr(r.0))).collect();
        // SAFETY: the action is set below by `on`.
        let tabs = unsafe {
            NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                &NSArray::from_retained_slice(&names),
                NSSegmentSwitchTracking::SelectOne,
                None,
                None,
                mtm(),
            )
        };
        tabs.setSelectedSegment(0);
        tabs.setBorderShape(NSControlBorderShape::Capsule);
        tabs.setAccessibilityLabel(Some(&ns(&tr("Time"))));
        tabs.setAccessibilityIdentifier(Some(&ns("Time")));
        let head = screen::head(&[&tabs, &spacer()]);
        // The tabs stay where they are when the list below them changes.
        activate(&[
            tabs.topAnchor()
                .constraintEqualToAnchor_constant(&head.topAnchor(), 6.0),
            tabs.bottomAnchor()
                .constraintEqualToAnchor_constant(&head.bottomAnchor(), -10.0),
        ]);
        let body = NSView::new(mtm());
        fill(&list.scroll, &body, [0.0; 4]);
        fill(&recorded, &body, [0.0; 4]);

        let me = Me::<Self>::default();
        let quit = button("Quit", act(&me, |p| p.end(false)));
        let force = button("Force Quit…", act(&me, |p| p.end(true)));
        let text = label("", Style::Body);
        let bar = screen::bar(&text, &[&force, &quit]);
        let p = Rc::new(Self {
            screen: Screen::new(Some(&head), &body, Some(&bar)),
            tabs,
            list,
            recorded,
            mac: RefCell::default(),
            apps,
            text,
            quit,
            force,
            groups: RefCell::default(),
            filled: Cell::new(false),
            ending: RefCell::default(),
            range: Cell::new(Range::Now),
            open: RefCell::default(),
            me: me.clone(),
        });
        *me.borrow_mut() = Rc::downgrade(&p);
        on(
            &p.tabs,
            act(&me, |p| {
                let i = p.tabs.selectedSegment().max(0) as usize;
                p.turn_to(RANGES.get(i).map_or(Range::Now, |r| r.1));
            }),
        );
        p.list.on_select(act_with(&me, |p, _| p.enable()));
        for l in [&p.list, &p.apps] {
            l.on_open(act_with(&me, |p, k: String| p.show_row(&k)));
            let m = me.clone();
            l.on_menu(move |r| {
                let (k, m) = (r.key.clone(), m.clone());
                vec![menu_item("Show Usage", "", move || {
                    if let Some(p) = m.borrow().upgrade() {
                        p.show_row(&k);
                    }
                })]
            });
        }
        p.enable();
        p
    }

    /// Closes the page of an app.
    fn close_app(&self) {
        self.open.take();
        self.screen.ready();
        self.retune();
    }

    /// What is on the page decides what is measured, and whether looking again means anything.
    fn retune(&self) {
        if let Some(a) = app() {
            a.retune();
            if let Some(m) = &*a.main.borrow() {
                m.retool();
            }
        }
    }

    fn turn_to(&self, to: Range) {
        self.range.set(to);
        self.open.take();
        self.screen.ready();
        let now = to == Range::Now;
        self.list.scroll.setHidden(!now);
        self.recorded.setHidden(now);
        self.enable();
        if !now {
            self.load();
        }
        self.retune();
    }

    fn load(&self) {
        let (Some(me), Range::Days(days)) = (self.me.borrow().upgrade(), self.range.get()) else {
            return;
        };
        spawn_named(
            "usage",
            move || super::usage::load(days),
            move |p| {
                if me.range.get() != Range::Days(days) {
                    return;
                }
                let on = app().is_none_or(|a| a.settings.borrow().usage_tracking);
                let card = NSView::new(mtm());
                fill(
                    &super::usage::summary(&p, on),
                    &card,
                    [2.0, 20.0, 0.0, 20.0],
                );
                if let Some(old) = me.mac.replace(Some(card.clone())) {
                    old.removeFromSuperview();
                }
                me.recorded.insertArrangedSubview_atIndex(&card, 0);
                stretch(&card, &me.recorded, 0.0);
                let rows = super::usage::rows(&p.report);
                set(
                    &me.text,
                    &(fsutil::count(rows.len(), "app")
                        + "  ·  Recorded on this Mac, and never leaves it"),
                );
                me.apps.set(rows);
            },
        );
    }

    /// Opens the page of the app in this row.
    fn show_row(&self, k: &str) {
        if self.range.get() != Range::Now {
            return self.show(k.to_owned());
        }
        let found = {
            let g = self.groups.borrow();
            let pid = k.strip_prefix("pid ").and_then(|p| p.parse::<i32>().ok());
            g.iter()
                .find(|g| key(g) == k || g.procs.iter().any(|p| Some(p.pid) == pid))
                .and_then(usage_key)
        };
        match found {
            Some(k) => self.show(k),
            None => unknown(),
        }
    }

    fn show(&self, k: String) {
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        let days = match self.range.get() {
            Range::Now => 1,
            Range::Days(n) => n,
        };
        self.open.replace(Some(k.clone()));
        spawn_named(
            "usage",
            move || (super::usage::load_app(&k, days), k),
            move |(d, k)| {
                // Something else was opened meanwhile.
                if me.open.borrow().as_ref() != Some(&k) {
                    return;
                }
                let Some(d) = d else {
                    me.open.take();
                    me.screen.ready();
                    unknown();
                    return;
                };
                let back = act(&me.me, |p| p.close_app());
                me.screen.page(super::usage::page(&d, back));
                me.retune();
            },
        );
    }

    fn chosen(&self) -> Option<Group> {
        let r = self.list.selected().into_iter().next()?;
        let g = self.groups.borrow();
        if let Some(pid) = r
            .key
            .strip_prefix("pid ")
            .and_then(|p| p.parse::<i32>().ok())
        {
            let (g, p) = g
                .iter()
                .find_map(|g| Some((g, g.procs.iter().find(|p| p.pid == pid)?)))?;
            // One process of an app is ended on its own, not the whole app.
            return Some(Group {
                name: format!("{} ({})", p.name, g.name),
                app: None,
                procs: vec![p.clone()],
                ..Default::default()
            });
        }
        g.iter().find(|g| key(g) == r.key).cloned()
    }

    fn enable(&self) {
        let row = self.list.selected().into_iter().next();
        let on = self.range.get() == Range::Now && row.is_some() && self.chosen().is_some();
        for b in [&self.quit, &self.force] {
            b.setEnabled(on);
            b.setHidden(!on);
        }
        // An app may ask its user something first. Until then it can still be forced.
        let ending = row.is_some_and(|r| self.ending.borrow().contains(&r.key));
        retitle(&self.quit, if ending { "Quitting…" } else { "Quit" });
        self.quit.setEnabled(on && !ending);
    }

    fn end(&self, force: bool) {
        let (Some(g), Some(row), Some(me)) = (
            self.chosen(),
            self.list.selected().into_iter().next(),
            self.me.borrow().upgrade(),
        ) else {
            return;
        };
        let go = move |g: Group| {
            let (e, name, me, k) = (env(), g.name.clone(), me.clone(), row.key.clone());
            me.ending.borrow_mut().push(k.clone());
            me.enable();
            spawn(
                move || monitor::end(&e, &g, force),
                move |r| {
                    let mut all = me.ending.borrow_mut();
                    if let Some(n) = all.iter().position(|x| *x == k) {
                        all.remove(n);
                    }
                    drop(all);
                    me.enable();
                    if let Some(a) = app() {
                        a.monitor.hurry();
                    }
                    if let Err(w) = r {
                        tell(&format!("{name} did not quit"), &format!("{w}."));
                    }
                },
            );
        };
        if force {
            ask(
                &format!("Force {} to quit?", g.name),
                "It ends at once. Unsaved changes are lost.",
                &["Force Quit", "Cancel"],
                true,
                move |i| {
                    if i == 0 {
                        go(g.clone());
                    }
                },
            );
        } else {
            go(g);
        }
    }
}

/// Like `act`, for handlers that also get a value.
fn act_with<T: 'static, V: 'static>(
    me: &Me<T>,
    f: impl Fn(Rc<T>, V) + 'static,
) -> impl Fn(V) + 'static {
    let me = me.clone();
    move |v| {
        let p = me.borrow().upgrade();
        if let Some(p) = p {
            f(p, v);
        }
    }
}

thread_local! {
    /// The app whose page is to be opened once Processes is in front.
    static WANTED: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Opens the page of an app.
pub fn show_usage(key: &str) {
    WANTED.set(Some(key.into()));
    if let Some(a) = app() {
        a.go("processes");
    }
}

pub fn show_app_usage(g: &Group) {
    match (usage_key(g), app()) {
        (Some(k), _) => show_usage(&k),
        (None, Some(a)) => a.go("processes"),
        _ => {}
    }
}

/// What recorded usage calls the app that these processes belong to.
fn usage_key(g: &Group) -> Option<String> {
    let bin = || {
        g.procs
            .first()?
            .path
            .as_ref()
            .map(|p| format!("bin:{}", p.display()))
    };
    g.app
        .as_ref()
        .map(|a| format!("app:{}", a.display()))
        .or_else(bin)
}

fn unknown() {
    tell(
        "Nothing is known about this one yet",
        "It belongs to macOS or another user, and nothing was recorded so far.",
    );
}

fn key(g: &Group) -> String {
    g.app.as_ref().map_or_else(
        || {
            // Programs of the same name in two places are two rows.
            let p = g.procs.first();
            let at = p.and_then(|p| p.path.as_deref()).map(|p| p.display());
            format!(
                "{} {} {}",
                g.name,
                p.map_or(0, |p| p.uid),
                at.map(|p| p.to_string()).unwrap_or_default()
            )
        },
        |a| a.display().to_string(),
    )
}

impl Page for Processes {
    fn view(&self) -> View {
        self.screen.view.clone()
    }
    fn shown(&self) {
        match WANTED.take() {
            Some(k) => self.show(k),
            None => self.refresh(),
        }
    }
    fn refresh(&self) {
        let open = self.open.borrow().clone();
        match open {
            Some(k) => self.show(k),
            None => self.load(),
        }
    }
    fn again(&self) {
        if self.open.borrow().is_some() {
            self.close_app();
        }
    }
    fn refreshes(&self) -> bool {
        self.range.get() != Range::Now || self.open.borrow().is_some()
    }
    fn wants(&self) -> u32 {
        if self.range.get() == Range::Now && self.open.borrow().is_none() {
            monitor::PROCS
        } else {
            0
        }
    }
    fn tick(&self, d: &monitor::Shared) {
        if let Some(k) = WANTED.take() {
            return self.show(k);
        }
        if self.wants() == 0 {
            return;
        }
        let s: &Snap = &d.now;
        // The first reading does not know yet what each one does. What is here already stays until
        // the next one, which comes at once.
        if s.groups.is_empty() || (!s.groups_ok && self.filled.get()) {
            return;
        }
        self.filled.set(s.groups_ok);
        let rate = |b: u64| {
            if b == 0 {
                "–".into()
            } else {
                format!("{}/s", human(b))
            }
        };
        let share = |c: f64| {
            if s.groups_ok {
                format!("{c:.1}%")
            } else {
                "–".into()
            }
        };
        let size = |m: u64| if m == 0 { "–".into() } else { human_mem(m) };
        // Rows that say the same do not change places.
        let said = |c: f64| (c * 10.0).round();
        let mut groups: Vec<&Group> = s.groups.iter().collect();
        if s.groups_ok {
            groups.sort_by_cached_key(|g| (g.name.to_lowercase(), key(g)));
        }
        let rows = groups
            .into_iter()
            .map(|g| {
                let kid = |p: &monitor::Proc| Row {
                    cols: vec![
                        share(p.cpu),
                        size(p.mem),
                        rate(p.disk),
                        format!("PID {}", p.pid),
                    ],
                    order: vec![
                        0.0,
                        said(p.cpu),
                        p.mem as f64,
                        p.disk as f64,
                        f64::from(p.pid),
                    ],
                    path: p.path.clone(),
                    ..Row::new(format!("pid {}", p.pid), p.name.clone())
                };
                Row {
                    icon: g
                        .app
                        .clone()
                        .map_or_else(|| Icon::Symbol("terminal".into()), Icon::File),
                    cols: vec![
                        share(g.cpu),
                        size(g.mem),
                        rate(g.disk),
                        g.procs.len().to_string(),
                    ],
                    order: vec![
                        0.0,
                        said(g.cpu),
                        g.mem as f64,
                        g.disk as f64,
                        g.procs.len() as f64,
                    ],
                    path: g
                        .app
                        .clone()
                        .or_else(|| g.procs.first().and_then(|p| p.path.clone())),
                    kids: if g.procs.len() > 1 {
                        g.procs.iter().map(kid).collect()
                    } else {
                        vec![]
                    },
                    ..Row::new(key(g), g.name.clone())
                }
            })
            .collect();
        *self.groups.borrow_mut() = s.groups.clone();
        self.list.set(rows);
        let n: usize = s.groups.iter().map(|g| g.procs.len()).sum();
        set(
            &self.text,
            &format!(
                "CPU {:.0}%  ·  Memory {} of {}  ·  {}",
                s.cpu,
                human_mem(s.memory.used),
                human_mem(s.memory.total),
                fsutil::count(n, "process")
            ),
        );
        self.enable();
    }
    fn search(&self, q: &str) {
        // The field stays as it is when the time changes.
        self.list.filter(q);
        self.apps.filter(q);
    }
    fn paths(&self) -> Vec<PathBuf> {
        if self.range.get() == Range::Now {
            self.list.paths()
        } else {
            self.apps.paths()
        }
    }
}

// ---- Startup ----

pub struct Startup {
    screen: Rc<Screen>,
    list: List,
    text: Retained<NSTextField>,
    toggle: Retained<NSButton>,
    remove: RemoveButton,
    all: RefCell<Vec<Entry>>,
    /// Counts the times the items were read.
    turn: Cell<u64>,
    /// When they were read last, unless something has changed since.
    at: Cell<Option<Instant>>,
    /// An item is being switched.
    flipping: Cell<bool>,
    /// The page says that there are none.
    said: Cell<bool>,
    me: Me<Self>,
}

impl Startup {
    pub fn new() -> Rc<Self> {
        let list = List::new(
            "Items that start by themselves",
            "Name",
            &[col("Status", 120.0, false)],
            false,
        );
        let me = Me::<Self>::default();
        let toggle = button("Turn Off", act(&me, |p| p.flip()));
        let m = me.clone();
        let remove = RemoveButton::new(move |mode| {
            let p = m.borrow().upgrade();
            if let Some(p) = p {
                p.delete(mode);
            }
        });
        let text = label("", Style::Body);
        let [a, b, c] = remove.views();
        let bar = screen::bar(&text, &[&toggle, a, b, c]);
        let screen = Screen::new(None, &list.scroll, Some(&bar));
        let p = Rc::new(Self {
            screen,
            list,
            text,
            toggle,
            remove,
            all: RefCell::default(),
            turn: Cell::new(0),
            at: Cell::new(None),
            flipping: Cell::new(false),
            said: Cell::new(false),
            me: me.clone(),
        });
        *me.borrow_mut() = Rc::downgrade(&p);
        p.list.on_select(act_with(&me, |p, _| p.enable()));
        p.enable();
        p
    }

    fn load(&self) {
        let Some(me) = self
            .me
            .borrow()
            .upgrade()
            .filter(|_| !self.screen.is_changing())
        else {
            return;
        };
        let turn = self.turn.get() + 1;
        self.turn.set(turn);
        self.at.set(Some(Instant::now()));
        if self.screen.is_ready() && self.all.borrow().is_empty() {
            self.screen.look("Reading login and background items", None);
        }
        let e = env();
        spawn(
            move || startup::list(&e),
            move |v| {
                // Something was changed or read again meanwhile.
                if me.turn.get() == turn && !me.screen.is_changing() {
                    *me.all.borrow_mut() = v;
                    me.draw();
                }
            },
        );
    }

    /// Reads them again if that was some time ago, or something has changed. The result of a
    /// removal stays until the user is done with it.
    fn wake(&self) {
        let free = self.screen.is_ready() || self.all.borrow().is_empty();
        if free && !self.flipping.get() && self.at.get().is_none_or(|t| t.elapsed() > FRESH) {
            self.load();
        }
    }

    fn draw(&self) {
        let all = self.all.borrow();
        if all.is_empty() {
            // What is said already is not said again.
            if !self.said.replace(true) {
                self.screen.note(Note {
                    symbol: "power",
                    title: "Nothing starts by itself",
                    text: "Apps you add to your login items and background programs show up here.",
                    buttons: vec![],
                    ..Default::default()
                });
            }
            return;
        }
        self.said.set(false);
        self.screen.ready();
        let e = env();
        let mut rows: Vec<Row> = Vec::new();
        for x in all.iter() {
            let t = x.kind.title();
            if rows.last().is_none_or(|r| r.title != t) {
                rows.push(Row {
                    strong: true,
                    words: true,
                    open: true,
                    icon: Icon::Symbol("power".into()),
                    ..Row::new(t, t)
                });
            }
            let sub = match (&x.broken, &x.owner) {
                (Some(b), _) => b.clone(),
                (_, Some(_)) => x.label.clone(),
                _ => format!(
                    "{}{}",
                    x.label,
                    x.program
                        .as_ref()
                        .map(|p| format!("  ·  {}", e.pretty(p)))
                        .unwrap_or_default()
                ),
            };
            let icon = match (&x.broken, &x.owner) {
                (Some(_), _) => Icon::Warn("exclamationmark.triangle".into()),
                (_, Some(o)) => Icon::File(o.clone()),
                _ => Icon::Symbol("gearshape".into()),
            };
            if let Some(r) = rows.last_mut() {
                r.kids.push(Row {
                    sub,
                    icon,
                    cols: vec![x.status().into()],
                    path: x.plist.clone().or(x.program.clone()),
                    ..Row::new(x.key(), x.name.clone())
                });
            }
        }
        let bad = all.iter().filter(|x| x.broken.is_some()).count();
        self.list.set(rows);
        set(
            &self.text,
            &if bad > 0 {
                format!("{}, {bad} broken", fsutil::count(all.len(), "item"))
            } else {
                fsutil::count(all.len(), "item")
            },
        );
        drop(all);
        self.enable();
    }

    fn chosen(&self) -> Option<Entry> {
        let k = self.list.selected().into_iter().next()?.key;
        self.all.borrow().iter().find(|e| e.key() == k).cloned()
    }

    fn enable(&self) {
        let c = self.chosen();
        let on = c.as_ref().is_none_or(|c| c.enabled);
        retitle(&self.toggle, if on { "Turn Off" } else { "Turn On" });
        let idle = !self.flipping.get();
        self.toggle
            .setEnabled(idle && c.as_ref().is_some_and(Entry::switchable));
        // Says why a button is off.
        let tip = c.as_ref().filter(|c| !c.switchable()).map(|_| {
            ns(&tr(
                "Its app or System Settings > General > Login Items can switch it",
            ))
        });
        self.toggle.setToolTip(tip.as_deref());
        self.toggle.setHidden(c.is_none());
        self.remove.enable(c.is_some_and(|c| c.removable()), false);
        if !idle {
            self.remove.view.setEnabled(false);
        }
    }

    fn flip(&self) {
        let (Some(c), Some(me)) = (self.chosen(), self.me.borrow().upgrade()) else {
            return;
        };
        if c.kind == Kind::LoginItem {
            // macOS knows no login item that is off: it is on the list or not.
            return self.delete(Mode::Recoverable);
        }
        self.flipping.set(true);
        self.enable();
        let e = env();
        let name = c.name.clone();
        flow::change(
            move || {
                if c.enabled {
                    startup::disable(&e, &c)
                        .failed
                        .first()
                        .map_or(Ok(()), |f| Err(f.why.clone()))
                } else {
                    startup::enable(&e, &c)
                }
            },
            move |r| {
                me.flipping.set(false);
                me.enable();
                flow::changed();
                me.load();
                if let Err(w) = r {
                    tell(&format!("{name} was not changed"), &format!("{w}."));
                }
            },
        );
    }

    fn delete(&self, mode: Mode) {
        let (Some(c), Some(me)) = (self.chosen(), self.me.borrow().upgrade()) else {
            return;
        };
        let go = move |c: Entry| {
            let (e, me) = (env(), me.clone());
            // What is being read now is out of date.
            me.turn.set(me.turn.get() + 1);
            me.screen.change(&format!("Removing {}", c.name), None);
            let s = me.screen.clone();
            flow::change(
                move || startup::remove(&e, &c, mode),
                move |r| flow::done(&s, &r, mode, Rc::new(move || me.load())),
            );
        };
        let login = c.kind == Kind::LoginItem;
        let mode = if login { Mode::Recoverable } else { mode };
        let root = c.plist.as_deref().is_some_and(crate::safety::needs_root);
        let text = if login && c.program.is_none() {
            "It is taken off the list of apps that open at login. You cannot undo this."
        } else if login {
            "It no longer opens at login. The app itself stays. You can undo this in History."
        } else if mode == Mode::Erase {
            "It is stopped and its file is deleted at once. You cannot undo this."
        } else if root {
            "It is stopped and its file goes to a protected folder. An administrator password is needed. You can undo this in History."
        } else {
            "It is stopped and its file goes to the Trash. You can undo this in History."
        };
        ask(
            &format!("Remove {}?", c.name),
            text,
            &[
                if mode == Mode::Erase {
                    "Erase"
                } else {
                    "Remove"
                },
                "Cancel",
            ],
            mode == Mode::Erase,
            move |i| {
                if i == 0 {
                    go(c.clone());
                }
            },
        );
    }
}

impl Page for Startup {
    fn view(&self) -> View {
        self.screen.view.clone()
    }
    fn shown(&self) {
        self.wake();
    }
    fn returned(&self) {
        self.wake();
    }
    fn refresh(&self) {
        if !self.flipping.get() {
            self.load();
        }
    }
    fn stale(&self) {
        self.at.set(None);
    }
    fn search(&self, q: &str) {
        self.list.filter(q);
    }
    fn paths(&self) -> Vec<PathBuf> {
        self.list.paths()
    }
}

// ---- Maintenance ----

/// What a task does now, or what came of it.
enum Turn {
    Since(Instant),
    Said(String),
}

thread_local! {
    /// By the key of the task. A task goes on when the window is closed.
    static TURNS: RefCell<HashMap<&'static str, Turn>> = RefCell::default();
    static TASKS: RefCell<Weak<Maintenance>> = const { RefCell::new(Weak::new()) };
}

/// Runs a task and shows how it goes on the page, if there is one.
fn run_task(t: &'static maintenance::About) {
    let show = || {
        if let Some(p) = TASKS.with_borrow(Weak::upgrade) {
            p.paint();
        }
    };
    TURNS.with_borrow_mut(|v| v.insert(t.key, Turn::Since(Instant::now())));
    let e = env();
    let work = move || {
        let run = || maintenance::run(&e, t.task, &Ctl::default());
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
            .unwrap_or_else(|_| Err("the task stopped before it finished".into()))
    };
    let done = move |o: Result<String, String>| {
        let text = match o {
            Ok(t) => t,
            Err(w) => format!("{} {}.", tr("This did not work."), tr(&w)),
        };
        announce(&text);
        TURNS.with_borrow_mut(|v| v.insert(t.key, Turn::Said(text)));
        show();
    };
    if t.task == maintenance::Task::VerifyDisk {
        // It only reads and can take minutes, so Owl may quit meanwhile.
        spawn(work, done);
    } else {
        flow::change(work, done);
    }
    show();
}

/// The parts of the row of a task that change.
struct Line {
    key: &'static str,
    button: Retained<NSButton>,
    spin: Retained<NSProgressIndicator>,
    result: Retained<NSTextField>,
}

pub struct Maintenance {
    view: View,
    lines: Vec<Line>,
    /// Counts the seconds while something runs.
    clock: RefCell<Option<Retained<NSTimer>>>,
}

impl Maintenance {
    fn paint(&self) {
        let mut any = false;
        TURNS.with_borrow(|v| {
            for l in &self.lines {
                let now = v.get(l.key);
                let text = match now {
                    Some(Turn::Since(t)) => {
                        any = true;
                        // Most are over before anyone wonders.
                        let secs = t.elapsed().as_secs();
                        (secs >= 3).then(|| match secs / 60 {
                            0 => format!("Working for {secs} s"),
                            m => format!("Working for {m} min {} s", secs % 60),
                        })
                    }
                    Some(Turn::Said(s)) => Some(s.clone()),
                    None => None,
                };
                let busy = matches!(now, Some(Turn::Since(_)));
                if l.button.isEnabled() == busy {
                    l.button.setEnabled(!busy);
                    // SAFETY: no sender is needed.
                    unsafe {
                        if busy {
                            l.spin.startAnimation(None);
                        } else {
                            l.spin.stopAnimation(None);
                        }
                    }
                }
                l.result.setHidden(text.is_none());
                set(&l.result, &text.unwrap_or_default());
            }
        });
        let mut clock = self.clock.borrow_mut();
        if any && clock.is_none() {
            *clock = Some(timer(1.0, true, || {
                if let Some(p) = TASKS.with_borrow(Weak::upgrade) {
                    p.paint();
                }
            }));
        } else if !any && let Some(t) = clock.take() {
            t.invalidate();
        }
    }

    pub fn new() -> Rc<Self> {
        let intro = para(
            "These tasks still have a real effect on this version of macOS. None of them is needed regularly. Use one when you see the problem it is for.",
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
        let mut rows = Vec::new();
        let mut lines = Vec::new();
        for t in maintenance::TASKS {
            let icon = mark(t.symbol, 20.0);
            width(&icon, 32.0);
            let name = label(t.title, Style::Head);
            let result = para("", Style::Small, 460.0);
            result.setHidden(true);
            result.setTextColor(Some(&NSColor::labelColor()));
            let when = para(t.when, Style::Small, 460.0);
            let effect = para(
                &format!(
                    "{}{}",
                    t.effect,
                    if t.root {
                        " Needs an administrator."
                    } else {
                        ""
                    }
                ),
                Style::Small,
                460.0,
            );
            let words = column(&[&name, &when, &effect, &result], 3.0);
            let spin = NSProgressIndicator::new(mtm());
            spin.setStyle(NSProgressIndicatorStyle::Spinning);
            spin.setControlSize(NSControlSize::Small);
            spin.setDisplayedWhenStopped(false);
            let btn = button(t.button, || {});
            on(&btn, move || {
                if t.key == "snapshots" || t.key == "spotlight" {
                    ask(
                        &format!("{}?", tr(t.title)),
                        t.effect,
                        &[t.button, "Cancel"],
                        t.key == "snapshots",
                        move |i| {
                            if i == 0 {
                                run_task(t);
                            }
                        },
                    );
                } else {
                    run_task(t);
                }
            });
            btn.setAccessibilityLabel(Some(&ns(&format!("{}: {}", tr(t.button), tr(t.title)))));
            btn.setAccessibilityIdentifier(Some(&ns(&format!("task {}", t.key))));
            let sp = spacer();
            let r = row(&[&icon, &words, &sp, &spin, &btn], 12.0);
            rows.push(r);
            lines.push(Line {
                key: t.key,
                button: btn,
                spin,
                result,
            });
        }
        let p = cards::grouped(&rows);
        col.addArrangedSubview(&p);
        stretch(&p, &col, 20.0);
        let bar = cards::grouped(&[super::touchbar::entry()]);
        col.addArrangedSubview(&bar);
        stretch(&bar, &col, 20.0);
        super::touchbar::row_in(&bar);
        let scroll = scrolling(&col);
        let view = NSView::new(mtm());
        fill(&scroll, &view, [0.0; 4]);
        let p = Rc::new(Self {
            view,
            lines,
            clock: RefCell::default(),
        });
        TASKS.set(Rc::downgrade(&p));
        p.paint();
        p
    }
}

impl Page for Maintenance {
    fn view(&self) -> View {
        self.view.clone()
    }
    fn refreshes(&self) -> bool {
        false
    }
    fn close(&self) {
        if let Some(t) = self.clock.take() {
            t.invalidate();
        }
        // What was said has been read. What still runs is there when the window opens again.
        TURNS.with_borrow_mut(|v| v.retain(|_, t| matches!(t, Turn::Since(_))));
    }
}

// ---- Updates ----

fn settings() -> Settings {
    app()
        .map(|a| a.settings.borrow().clone())
        .unwrap_or_default()
}

const UNKNOWN: &str = "Unknown";
const SKIPPED: &str = "Skipped";

pub struct Updates {
    screen: Rc<Screen>,
    list: List,
    text: Retained<NSTextField>,
    install: Retained<NSButton>,
    /// Asks for the versions, once it says which servers that contacts.
    ask: Retained<NSButton>,
    /// Hides a version or an app, or brings it back.
    skip: Retained<NSButton>,
    can: RefCell<Vec<Candidate>>,
    found: RefCell<Vec<Update>>,
    /// Counts the times the apps were read.
    turn: Cell<u64>,
    /// When they were read last, unless something has changed since.
    at: Cell<Option<Instant>>,
    /// The check that runs now.
    asking: RefCell<Option<Ctl>>,
    spin: Retained<NSProgressIndicator>,
    me: Me<Self>,
}

impl Updates {
    pub fn new() -> Rc<Self> {
        let list = List::new(
            "Apps and their updates",
            "App",
            &[
                col("Installed", 120.0, false),
                col("Available", 160.0, false),
            ],
            false,
        );
        let me = Me::<Self>::default();
        let install = button("Update", act(&me, |p| p.go()));
        let text = label("", Style::Body);
        let ask = button("Check Now", act(&me, |p| p.check()));
        let skip = button("Skip", act(&me, |p| p.skip()));
        let about = icon_button(
            "info.circle",
            "What is contacted",
            act(&me, |p| p.explain()),
        );
        let spin = spinner();
        spin.setHidden(true);
        let bar = screen::bar(&text, &[&spin, &about, &ask, &skip, &install]);
        let screen = Screen::new(None, &list.scroll, Some(&bar));
        let p = Rc::new(Self {
            screen,
            list,
            text,
            install,
            ask,
            skip,
            can: RefCell::default(),
            found: RefCell::default(),
            turn: Cell::new(0),
            at: Cell::new(None),
            asking: RefCell::default(),
            spin,
            me: me.clone(),
        });
        *me.borrow_mut() = Rc::downgrade(&p);
        p.list.on_select(act_with(&me, |p, _| p.enable()));
        p
    }

    /// Reads which apps there are. What is known about them stays on the page.
    fn start(&self) {
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        if self.screen.is_changing() {
            return;
        }
        let turn = self.turn.get() + 1;
        self.turn.set(turn);
        self.at.set(Some(Instant::now()));
        if self.screen.is_ready() && self.can.borrow().is_empty() {
            self.screen.look("Reading which apps can be checked", None);
        }
        let e = env();
        spawn(
            move || updates::candidates(&e),
            move |c| {
                if me.turn.get() == turn && !me.screen.is_changing() {
                    me.offer(c);
                }
            },
        );
    }

    /// Reads them again if that was some time ago, or something has changed.
    fn wake(&self) {
        if self.at.get().is_none_or(|t| t.elapsed() > FRESH) {
            self.start();
        }
    }

    fn offer(&self, c: Vec<Candidate>) {
        let found = updates::renewed(self.found.take(), &self.can.borrow(), &c);
        *self.found.borrow_mut() = found;
        let none = c.is_empty();
        *self.can.borrow_mut() = c;
        if none {
            // What is said already is not said again.
            if self.screen.is_ready() || self.screen.is_busy() {
                self.screen.note(Note {
                    symbol: "arrow.down.app",
                    title: "No apps to check",
                    text: "The apps of macOS are updated together with macOS.",
                    ..Default::default()
                });
            }
            return;
        }
        if !self.screen.is_ready() {
            self.screen.ready();
        }
        self.draw();
    }

    /// Every app that is not skipped.
    fn wanted(&self) -> Vec<Candidate> {
        let set = settings();
        let can = self.can.borrow();
        can.iter()
            .filter(|c| !updates::skipped(&set, &c.app, None))
            .cloned()
            .collect()
    }

    /// Names every server and what it learns.
    fn explain(&self) {
        let c = self.wanted();
        let hosts = updates::hosts(&c);
        let mut text = "Owl looks for updates of apps only when you ask. Nothing about you or your Mac is sent. If you check now, Owl contacts:".to_owned();
        for h in &hosts {
            let of: Vec<&Candidate> = c
                .iter()
                .filter(|c| c.source.host().as_deref() == Some(h))
                .collect();
            let names = of.iter().map(|c| c.app.name.as_str()).collect::<Vec<_>>();
            let learns = match of.first().map(|c| &c.source) {
                Some(Source::Homebrew(_) | Source::Catalog(_)) => {
                    "Sends Homebrew's whole list, which Owl compares on this Mac. It does not learn which apps you have.".to_owned()
                }
                Some(Source::AppStore) => {
                    format!("Learns the region of this Mac and that these apps are asked about: {}", names.join(", "))
                }
                _ => format!("Learns that someone asks about: {}", names.join(", ")),
            };
            text += &format!("\n\n{h}\n{}", tr(&learns));
        }
        tell("What is contacted", &text);
    }

    fn check(&self) {
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        // While it asks, the button says Cancel.
        if let Some(c) = &*self.asking.borrow() {
            c.stop();
            self.ask.setEnabled(false);
            set(&self.text, "Stopping");
            return;
        }
        let c = self.wanted();
        if c.is_empty() {
            return;
        }
        let ctl = Ctl::default();
        *self.asking.borrow_mut() = Some(ctl.clone());
        let e = env();
        let started = spawn(
            move || {
                let u = updates::check(&e, &c, &ctl);
                (u, c, ctl.stopped())
            },
            move |(u, c, stopped)| {
                me.asking.take();
                if !stopped {
                    // The apps may have been read again meanwhile.
                    let u = updates::renewed(u, &c, &me.can.borrow());
                    *me.found.borrow_mut() = u;
                }
                me.draw();
            },
        );
        if !started {
            self.asking.take();
        }
        self.draw();
        if started {
            announce("Asking for the latest versions");
        }
    }

    /// The bar while the servers are asked. The list can be used meanwhile.
    fn progress(&self) {
        let asking = self.asking.borrow();
        self.spin.setHidden(asking.is_none());
        let Some(c) = &*asking else { return };
        let stops = c.stopped();
        set(
            &self.text,
            if stops {
                "Stopping"
            } else {
                "Asking for the latest versions"
            },
        );
        retitle(&self.ask, "Cancel");
        self.ask.setEnabled(!stops);
        self.ask.setKeyEquivalent(&ns("\u{1b}"));
        self.ask.setBezelColor(None);
    }

    fn row(c: &App, sub: String, available: &str) -> Row {
        Row {
            icon: Icon::File(c.path.clone()),
            sub,
            cols: vec![c.version.clone(), tr(available)],
            raw: true,
            order: vec![],
            path: Some(c.path.clone()),
            ..Row::new(c.path.to_string_lossy(), c.name.clone())
        }
    }

    /// The apps that can be checked, before anything was asked.
    fn waiting(&self) {
        let c = self.wanted();
        let can = |c: &&Candidate| c.source.host().is_some();
        let mut rows: Vec<Row> = c
            .iter()
            .filter(can)
            .chain(c.iter().filter(|c| !can(c)))
            .map(|c| {
                let v = if can(&c) { "Not checked" } else { UNKNOWN };
                Self::row(&c.app, c.source.about(), v)
            })
            .collect();
        rows.extend(self.left_out());
        self.list.set(rows);
        let hosts = updates::hosts(&c);
        set(
            &self.text,
            &match &hosts[..] {
                [] => "No server to ask".into(),
                [one] => format!("Checking contacts {one}"),
                all => format!("Checking contacts {}", fsutil::count(all.len(), "server")),
            },
        );
        retitle(&self.ask, "Check Now");
        self.ask.setEnabled(!hosts.is_empty());
        self.ask.setKeyEquivalent(&ns("\r"));
        prime(&self.ask);
        self.enable();
        self.progress();
    }

    /// The apps the user does not want to hear about, at the end of the list.
    fn left_out(&self) -> Vec<Row> {
        let set = settings();
        self.can
            .borrow()
            .iter()
            .filter(|c| updates::skipped(&set, &c.app, None))
            .map(|c| Self::row(&c.app, "You chose not to check this app".into(), SKIPPED))
            .collect()
    }

    fn draw(&self) {
        if self.found.borrow().is_empty() {
            return self.waiting();
        }
        retitle(&self.ask, "Check Again");
        self.ask.setEnabled(true);
        self.ask.setKeyEquivalent(&ns(""));
        self.ask.setBezelColor(None);
        let set_now = settings();
        let f = self.found.borrow();
        let gone = |u: &&Update| updates::skipped(&set_now, &u.app, None);
        let later = |u: &&Update| {
            u.newer.is_some() && updates::skipped(&set_now, &u.app, u.newer.as_deref())
        };
        let shown = || f.iter().filter(|u| !gone(u));
        let new = || shown().filter(|u| u.newer.is_some() && !later(u));
        let mut rows: Vec<Row> = new()
            .chain(shown().filter(|u| u.newer.is_none() || later(u)))
            .map(|u| {
                let sub = match &u.error {
                    Some(e) => format!("Could not be checked: {e}"),
                    None => u.source.about(),
                };
                let v = match (&u.newer, &u.error, &u.source) {
                    (Some(v), ..) if later(&u) => format!("{v}, skipped"),
                    (Some(v), ..) => v.clone(),
                    (_, Some(_), _) => "Not checked".into(),
                    (.., Source::Unknown(_)) => UNKNOWN.into(),
                    _ => "Up to date".into(),
                };
                Self::row(&u.app, sub, &v)
            })
            .collect();
        // Apps that came or changed after the check.
        let more: Vec<Candidate> = (self.wanted().into_iter())
            .filter(|c| f.iter().all(|u| u.app.path != c.app.path))
            .collect();
        let can = |c: &Candidate| c.source.host().is_some();
        rows.extend(more.iter().map(|c| {
            let v = if can(c) { "Not checked" } else { UNKNOWN };
            Self::row(&c.app, c.source.about(), v)
        }));
        rows.extend(self.left_out());
        self.list.set(rows);
        let n = new().count();
        let bad = shown().filter(|u| u.error.is_some()).count();
        let dark = shown()
            .filter(|u| matches!(u.source, Source::Unknown(_)))
            .count()
            + more.iter().filter(|c| !can(c)).count();
        let open = more.iter().filter(|c| can(c)).count();
        let mut t = match n {
            0 if bad + dark + open == 0 => "Everything is up to date".into(),
            0 => "No updates found".into(),
            n => format!("{} available", fsutil::count(n, "update")),
        };
        if bad > 0 {
            t += &format!("  ·  {} could not be checked", fsutil::count(bad, "app"));
        }
        if open > 0 {
            t += &format!("  ·  {} not checked", fsutil::count(open, "app"));
        }
        if dark > 0 {
            t += &format!("  ·  {} without a source", fsutil::count(dark, "app"));
        }
        set(&self.text, &t);
        drop(f);
        self.enable();
        self.progress();
    }

    fn chosen(&self) -> Option<Update> {
        let k = self.list.selected().into_iter().next()?.key;
        self.found
            .borrow()
            .iter()
            .find(|u| u.app.path.to_string_lossy() == k && u.newer.is_some())
            .cloned()
    }

    /// The app that is selected, also when nothing is known about it.
    fn app(&self) -> Option<App> {
        let k = self.list.selected().into_iter().next()?.key;
        let can = self.can.borrow();
        can.iter()
            .find(|c| c.app.path.to_string_lossy() == k)
            .map(|c| c.app.clone())
    }

    fn enable(&self) {
        let set = settings();
        let (c, a) = (self.chosen(), self.app());
        let out = a
            .as_ref()
            .is_some_and(|a| set.skipped_updates.contains_key(&a.id));
        let new = c.as_ref().filter(|_| !out);
        self.install.setEnabled(new.is_some());
        self.install.setHidden(new.is_none());
        retitle(
            &self.install,
            match new.map(|c| &c.source) {
                Some(Source::Sparkle(_) | Source::Electron(_)) => "Open App to Update",
                Some(Source::AppStore) => "Open App Store",
                Some(Source::Catalog(_)) => "Open Website",
                _ => "Update",
            },
        );
        if new.is_some_and(|c| {
            c.page.is_none() && matches!(c.source, Source::AppStore | Source::Catalog(_))
        }) {
            self.install.setHidden(true);
        }
        self.skip.setHidden(a.is_none());
        retitle(&self.skip, if out { "Show Again" } else { "Skip…" });
    }

    fn skip(&self) {
        let (Some(a), Some(me)) = (self.app(), self.me.borrow().upgrade()) else {
            return;
        };
        let save = move |v: Option<String>| {
            let id = a.id.clone();
            if let Some(a) = app() {
                a.change(|s| {
                    match v {
                        Some(v) => s.skipped_updates.insert(id, v),
                        None => s.skipped_updates.remove(&id),
                    };
                });
            }
            me.draw();
        };
        let name = self.app().map(|a| (a.name, a.id)).unwrap_or_default();
        if settings().skipped_updates.contains_key(&name.1) {
            return save(None);
        }
        let version = self.chosen().and_then(|u| u.newer);
        let mut buttons = vec!["Never Check This App", "Cancel"];
        if version.is_some() {
            buttons.insert(0, "Skip This Version");
        }
        let n = buttons.len();
        ask(
            &format!("Skip updates of {}?", name.0),
            "It stays in this list, where you can choose Show Again.",
            &buttons,
            false,
            move |i| match (version.clone(), n - i.min(n)) {
                (Some(v), 3) => save(Some(v)),
                (_, 2) => save(Some(updates::ALWAYS.into())),
                _ => {}
            },
        );
    }

    fn go(&self) {
        let (Some(u), Some(me)) = (self.chosen(), self.me.borrow().upgrade()) else {
            return;
        };
        let v = u.newer.clone().unwrap_or_default();
        let text = match &u.source {
            Source::Homebrew(_) => format!(
                "Homebrew downloads version {v} and replaces the app. Quit {} first.",
                u.app.name
            ),
            Source::Sparkle(_) | Source::Electron(_) => format!(
                "Owl opens {}, which installs version {v} with its own updater.",
                u.app.name
            ),
            // Only a page opens, which needs no question.
            _ => {
                let e = env();
                let mut u = u.clone();
                spawn(
                    move || updates::install(&e, &mut u),
                    |r| {
                        if let Err(w) = r {
                            tell("The page did not open", &w);
                        }
                    },
                );
                return;
            }
        };
        ask(
            &format!("Update {}?", u.app.name),
            &text,
            &["Update", "Cancel"],
            false,
            move |i| {
                if i != 0 {
                    return;
                }
                let (e, mut u, me) = (env(), u.clone(), me.clone());
                me.screen.change(&format!("Updating {}", u.app.name), None);
                super::flow::change(
                    move || (updates::install(&e, &mut u), u),
                    move |(r, u)| {
                        me.screen.ready();
                        for f in me.found.borrow_mut().iter_mut() {
                            if f.app.path == u.app.path {
                                *f = u.clone();
                            }
                        }
                        super::flow::changed();
                        match r {
                            Ok(s) => tell("Done", &s),
                            Err(w) => tell("The update did not work", &w),
                        }
                        me.draw();
                        me.start();
                    },
                );
            },
        );
    }
}

impl Page for Updates {
    fn view(&self) -> View {
        self.screen.view.clone()
    }
    fn shown(&self) {
        self.wake();
    }
    fn returned(&self) {
        self.wake();
    }
    fn stale(&self) {
        self.at.set(None);
    }
    fn close(&self) {
        if let Some(c) = &*self.asking.borrow() {
            c.stop();
        }
    }
    fn refresh(&self) {
        self.start();
    }
    fn search(&self, q: &str) {
        self.list.filter(q);
    }
    fn paths(&self) -> Vec<PathBuf> {
        self.list.paths()
    }
}

// ---- History ----

pub struct History {
    screen: Rc<Screen>,
    list: List,
    text: Retained<NSTextField>,
    undo: Retained<NSButton>,
    vault: Retained<NSButton>,
    /// Each with the number of files that can no longer be put back.
    all: RefCell<Vec<(Operation, usize)>>,
    /// The result of an undo is on screen and stays until the user is done with it.
    hold: Cell<bool>,
    /// The page says that there is nothing.
    said: Cell<bool>,
    me: Me<Self>,
}

impl History {
    pub fn new() -> Rc<Self> {
        let list = List::new(
            "What Owl did",
            "Operation",
            &[
                col("Result", 230.0, false),
                col("Size", 80.0, true),
                col("When", 160.0, false),
            ],
            false,
        );
        let me = Me::<Self>::default();
        let undo = button("Undo", act(&me, |p| p.go()));
        let vault = button("Delete Protected Copies…", act(&me, |p| p.empty()));
        hint(
            &vault,
            "System files Owl removed are kept in a protected folder so you can undo",
        );
        let text = label("", Style::Body);
        let bar = screen::bar(&text, &[&vault, &undo]);
        let screen = Screen::new(None, &list.scroll, Some(&bar));
        let p = Rc::new(Self {
            screen,
            list,
            text,
            undo,
            vault,
            all: RefCell::default(),
            hold: Cell::new(false),
            said: Cell::new(false),
            me: me.clone(),
        });
        *me.borrow_mut() = Rc::downgrade(&p);
        p.list.on_select(act_with(&me, |p, _| p.enable()));
        let m = me.clone();
        p.list.on_menu(move |r| {
            let (Some(p), Some(id)) = (m.borrow().upgrade(), r.key.parse::<u64>().ok()) else {
                return vec![];
            };
            vec![menu_item("Remove from History…", "", move || {
                let p = p.clone();
                ask(
                    "Remove this entry from the history?",
                    "You can then no longer undo it with Owl. Files in the Trash stay there.",
                    &["Remove Entry", "Cancel"],
                    true,
                    move |i| {
                        if i == 0 {
                            if let Err(e) = ops::forget(&env(), id) {
                                tell("The entry was not removed", &e.to_string());
                            }
                            p.load();
                        }
                    },
                );
            })]
        });
        p
    }

    pub fn load(&self) {
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        let e = env();
        spawn(
            move || {
                let vault = ops::has_vault(&e);
                let all = journal::all(&e).into_iter().map(|o| {
                    let gone = o.emptied(vault);
                    (o, gone)
                });
                (all.collect(), vault)
            },
            move |(v, vault)| {
                *me.all.borrow_mut() = v;
                me.vault.setHidden(!vault);
                me.draw();
            },
        );
    }

    fn draw(&self) {
        if self.screen.is_busy() || self.hold.get() {
            return;
        }
        let all = self.all.borrow();
        if all.is_empty() {
            // What is said already is not said again.
            if self.said.replace(true) {
                return;
            }
            self.screen.note(Note { symbol: "clock.arrow.circlepath", title: "Nothing has been removed yet", text: "Everything Owl removes is listed here, and you can put it back while the files still exist.", buttons: vec![], ..Default::default() });
            return;
        }
        self.said.set(false);
        self.screen.ready();
        let e = env();
        let rows = all
            .iter()
            .map(|(o, gone)| {
                let sub = if o.done().any(|r| matches!(r.step, Step::Erase { .. })) {
                    "Erased for good".into()
                } else if !o.can_undo() {
                    String::new()
                } else if *gone > 0 {
                    format!("{} can no longer be put back", fsutil::count(*gone, "item"))
                } else {
                    "Can be undone".into()
                };
                Row {
                    sub,
                    icon: Icon::Symbol(
                        match o.head.kind.as_str() {
                            "uninstall" => "xmark.app",
                            "reset" => "arrow.counterclockwise",
                            "clean" => "sparkles",
                            "projects" => "hammer",
                            "duplicates" => "doc.on.doc",
                            "startup" => "power",
                            _ => "trash",
                        }
                        .into(),
                    ),
                    cols: vec![
                        o.status()
                            .split(", ")
                            .map(tr)
                            .collect::<Vec<_>>()
                            .join(", "),
                        if o.size() > 0 {
                            human(o.size())
                        } else {
                            "–".into()
                        },
                        when(o.head.id as i64 / 1000),
                    ],
                    order: vec![0.0, 0.0, o.size() as f64, o.head.id as f64],
                    kids: o
                        .records
                        .iter()
                        .map(|r| {
                            let icon = match &r.state {
                                State::Done => Icon::Plain("minus.circle".into()),
                                State::Undone => Icon::Plain("arrow.uturn.backward.circle".into()),
                                State::Failed(_) => Icon::Warn("exclamationmark.triangle".into()),
                                State::Planned => Icon::Plain("circle.dashed".into()),
                            };
                            let state = match r.outcome() {
                                (s, Some(why)) => format!("{}: {}", tr(s), tr(why)),
                                (s, None) => s.to_owned(),
                            };
                            Row {
                                icon,
                                words: true,
                                cols: vec![
                                    state,
                                    if r.step.size() > 0 {
                                        human(r.step.size())
                                    } else {
                                        String::new()
                                    },
                                ],
                                order: vec![0.0, 0.0, r.step.size() as f64, o.head.id as f64],
                                ..Row::new(format!("{}/{}", o.head.id, r.n), r.step.describe(&e))
                            }
                        })
                        .collect(),
                    words: true,
                    ..Row::new(o.head.id.to_string(), o.head.title.clone())
                }
            })
            .collect();
        self.list.set(rows);
        set(&self.text, &fsutil::count(all.len(), "operation"));
        drop(all);
        self.enable();
    }

    /// The selected operation and how many of its items can still be put back.
    fn chosen(&self) -> Option<(Operation, usize)> {
        let k = self.list.selected().into_iter().next()?.key;
        let id: u64 = k.split('/').next()?.parse().ok()?;
        let all = self.all.borrow();
        let (o, gone) = all.iter().find(|(o, _)| o.head.id == id && o.can_undo())?;
        let n = o
            .returnable()
            .filter(|r| r.step.counts())
            .count()
            .saturating_sub(*gone);
        (n > 0).then(|| (o.clone(), n))
    }

    fn enable(&self) {
        let c = self.chosen();
        self.undo.setEnabled(c.is_some());
        self.undo.setHidden(c.is_none());
        retitle(
            &self.undo,
            &c.map_or_else(
                || "Undo".into(),
                |(o, n)| {
                    if o.returnable()
                        .all(|r| matches!(r.step, Step::Disable { .. }))
                    {
                        "Turn On Again".into()
                    } else {
                        format!("Put Back {}", fsutil::count(n, "Item"))
                    }
                },
            ),
        );
    }

    fn go(&self) {
        let (Some((o, _)), Some(me)) = (self.chosen(), self.me.borrow().upgrade()) else {
            return;
        };
        self.hold.set(true);
        flow::undo(
            &self.screen,
            vec![o.head.id],
            Rc::new(move || {
                me.hold.set(false);
                me.screen.ready();
                me.load();
            }),
        );
    }

    fn empty(&self) {
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        let text = "They are the system files Owl removed. Afterwards those files cannot be put back. An administrator password is needed.";
        ask(
            "Delete the protected copies for good?",
            text,
            &["Delete Copies", "Cancel"],
            true,
            move |i| {
                if i == 0 {
                    let (e, me) = (env(), me.clone());
                    flow::change(
                        move || ops::drop_vault(&e, None),
                        move |r| {
                            me.load();
                            if let Err(w) = r {
                                tell("The copies were not deleted", &w);
                            }
                        },
                    );
                }
            },
        );
    }
}

impl Page for History {
    fn view(&self) -> View {
        self.screen.view.clone()
    }
    fn shown(&self) {
        self.load();
    }
    /// The Trash may have been emptied meanwhile.
    fn returned(&self) {
        self.load();
    }
    fn refresh(&self) {
        self.load();
    }
    fn stale(&self) {
        if app().is_some_and(|a| a.showing("history")) {
            self.load();
        }
    }
    fn search(&self, q: &str) {
        self.list.filter(q);
    }
}
