//! A page with groups of things that can be removed: Clean, Leftovers,
//! Projects, Large Files and Duplicates differ only in what they list.
use super::flow::{self, Job, RemoveButton, Vet};
use super::kit::*;
use super::outline::{Check, Icon, List, Row, RowMenu, col};
use super::screen::{self, FRESH, Note, Screen};
use super::{Page, env};
use crate::disk::Dupes;
use crate::env::Env;
use crate::fsutil::{self, Ctl, human};
use crate::i18n::tr;
use crate::item::{self, Item};
use crate::journal::Mode;
use objc2::rc::Retained;
use objc2_app_kit::*;
use objc2_foundation::NSTimer;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What takes longer to find is looked for again less often.
const SLOW: Duration = Duration::from_secs(60);

/// A scan goes on for so many seconds after the user left it.
const AWAY: f64 = 20.0;

#[derive(Clone, Default)]
pub struct Group {
    pub title: String,
    pub about: String,
    pub symbol: String,
    pub items: Vec<Item>,
    pub erase_only: bool,
    pub open: bool,
    /// The title is in Owl's own words, not the name of a file.
    pub words: bool,
    /// The duplicates it lists.
    set: Option<Dupes>,
}

impl Group {
    /// Names it in the list, also when others before it come or go.
    fn key(&self) -> String {
        // Files can have the same name; the one that stays is another in every set.
        let more = if self.words { "" } else { &self.about };
        format!("group {}\n{more}", self.title)
    }
}

pub type Scan = Arc<dyn Fn(&Env, &Ctl) -> Vec<Group> + Send + Sync>;

pub struct Spec {
    /// Name of the operation in the history.
    pub title: &'static str,
    pub kind: &'static str,
    pub busy: &'static str,
    /// Symbol, title and text when nothing was found.
    pub none: (&'static str, &'static str, &'static str),
    pub vet: Option<Vet>,
    /// After this time the page looks again when the user comes back to it.
    pub fresh: Duration,
    /// The duplicates the page shows. A removal is checked against them.
    sets: Sets,
}

type Sets = Arc<Mutex<Vec<Dupes>>>;

pub struct Items {
    pub screen: Rc<Screen>,
    pub list: List,
    spec: Spec,
    pub scan: RefCell<Option<Scan>>,
    groups: RefCell<Vec<Group>>,
    text: Retained<NSTextField>,
    remove: RemoveButton,
    /// Quits the app that keeps the most from being cleaned; with more of them, a menu.
    quit: Retained<NSButton>,
    apps: Retained<NSPopUpButton>,
    /// Apps that did not quit, or that the user left open. They are not offered again.
    left: RefCell<Vec<PathBuf>>,
    /// Counts the scans. What an earlier one found is not shown any more.
    turn: Cell<u64>,
    me: RefCell<std::rc::Weak<Self>>,
    /// Adds to the context menu.
    pub extra: Slot<RowMenu>,
    /// Lists what is left of what was found, where a whole scan would take long.
    rest: RefCell<Option<Scan>>,
    /// Shown instead of scanning when there is no `scan` yet.
    pub start: Slot<dyn Fn()>,
    calm: Calm,
}

/// The page renews itself, and what it shows stays there meanwhile.
#[derive(Default)]
struct Calm {
    /// The scan that runs now.
    ctl: RefCell<Option<Ctl>>,
    /// When the last one ended, unless something has changed since.
    at: Cell<Option<Instant>>,
    /// The page says that there is nothing.
    none: Cell<bool>,
    /// The page says that the user stopped the scan.
    halted: Cell<bool>,
    /// What the user selected or deselected by hand.
    ticks: RefCell<HashMap<PathBuf, bool>>,
    /// Says how far the scan is while the list stays.
    says: RefCell<Option<Retained<NSTimer>>>,
    /// Ends the scan when nobody comes back.
    away: RefCell<Option<Retained<NSTimer>>>,
}

impl Calm {
    fn quiet(&self) {
        if let Some(t) = self.says.take() {
            t.invalidate();
        }
    }
}

pub fn title_of(e: &Env, i: &Item) -> (String, String) {
    let p = e.pretty(&i.path);
    if i.label == fsutil::name(&i.path) || i.label == p {
        (p, String::new())
    } else {
        (i.label.clone(), format!("  ·  {p}"))
    }
}

pub fn item_row(e: &Env, i: &Item, key: String) -> Row {
    let (title, at) = title_of(e, i);
    let why = match &i.blocked {
        Some(b) => format!("Stays: {b}"),
        None => fsutil::sentence(&i.why),
    };
    Row {
        sub: format!("{why}{at}"),
        icon: Icon::File(i.path.clone()),
        check: Some(if i.active() { Check::On } else { Check::Off }),
        fixed: i.blocked.is_some(),
        cols: vec![i.what.clone(), i.size_text()],
        order: vec![0.0, 0.0, i.size as f64],
        path: Some(i.path.clone()),
        // A label of its own describes the item; otherwise the title is where it is.
        words: !at.is_empty(),
        ..Row::new(key, title)
    }
}

/// State of a group's checkbox.
pub fn group_check(i: &[Item]) -> Check {
    let on = i.iter().filter(|i| i.active()).count();
    let can = (i
        .iter()
        .filter(|i| i.active() || i.blocked.is_none() && !i.by_hand))
    .count();
    if on == 0 {
        Check::Off
    } else if on == can {
        Check::On
    } else {
        Check::Mixed
    }
}

fn gone(p: &std::path::Path) -> bool {
    let there = std::fs::symlink_metadata(p);
    there.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// Things in the Trash and things on their way there are separate operations.
fn only(g: &mut [Group], erase: bool) {
    g.iter_mut()
        .filter(|g| g.erase_only != erase)
        .flat_map(|g| &mut g.items)
        .for_each(|i| i.selected = false);
}

impl Items {
    pub fn new(name: &str, spec: Spec, head: Option<&NSView>) -> Rc<Self> {
        let list = List::new(
            name,
            "Name",
            &[col("Kind", 170.0, false), col("Size", 80.0, true)],
            true,
        );
        let text = label("", Style::Body);
        let slot: Rc<RefCell<std::rc::Weak<Self>>> = Rc::default();
        let s = slot.clone();
        let remove = RemoveButton::new(move |m| {
            if let Some(p) = s.borrow().upgrade() {
                p.go(m);
            }
        });
        let s = slot.clone();
        let quit = button("Quit", move || {
            if let Some(p) = s.borrow().upgrade()
                && let Some((a, _)) = p.offers().into_iter().next()
            {
                p.quit_app(a);
            }
        });
        let apps = NSPopUpButton::new(mtm());
        apps.setPullsDown(true);
        apps.setBorderShape(NSControlBorderShape::Capsule);
        quit.setHidden(true);
        apps.setHidden(true);
        let mut controls: Vec<&NSView> = vec![&quit, &apps];
        controls.extend(remove.views());
        let bar = screen::bar(&text, &controls);
        let screen = Screen::new(head, &list.scroll, Some(&bar));
        screen.keep_head.set(head.is_some());
        let p = Rc::new(Self {
            screen,
            list,
            spec,
            scan: RefCell::default(),
            groups: RefCell::default(),
            text,
            remove,
            quit,
            apps,
            left: RefCell::default(),
            turn: Cell::new(0),
            me: RefCell::default(),
            extra: RefCell::default(),
            rest: RefCell::default(),
            start: RefCell::default(),
            calm: Calm::default(),
        });
        *slot.borrow_mut() = Rc::downgrade(&p);
        *p.me.borrow_mut() = Rc::downgrade(&p);
        let w = Rc::downgrade(&p);
        p.list.on_check(move |k, on| {
            if let Some(p) = w.upgrade() {
                p.check(&k, on);
            }
        });
        let w = Rc::downgrade(&p);
        p.list.on_menu(move |r| {
            w.upgrade()
                .and_then(|p| p.extra.borrow().clone())
                .map(|f| f(r))
                .unwrap_or_default()
        });
        p
    }

    fn rc(&self) -> Option<Rc<Self>> {
        self.me.borrow().upgrade()
    }

    /// Looks again. A list stays there meanwhile.
    pub fn rescan(&self) {
        self.renew(false);
    }

    /// Looks somewhere else, so what the page shows has nothing to do with it.
    fn begin(&self) {
        self.groups.borrow_mut().clear();
        self.renew(false);
    }

    /// What the page says stays there too if nobody asked (`quiet`).
    fn renew(&self, quiet: bool) {
        let Some(me) = self.rc() else { return };
        let calm = &self.calm;
        // Not in one line: the first scan of a page sets `scan`, which may not be borrowed then.
        let scan = self.scan.borrow().clone();
        let Some(scan) = scan else {
            let start = self.start.borrow().clone();
            if let Some(f) = start {
                f();
            }
            return;
        };
        self.stop();
        let turn = self.turn.get();
        let ctl = Ctl::default();
        *calm.ctl.borrow_mut() = Some(ctl.clone());
        let list = self.screen.is_ready() && !self.groups.borrow().is_empty();
        let stays = list || quiet && calm.none.get();
        let rest = self.rest.borrow().clone().filter(|_| quiet && stays);
        let whole = rest.is_none();
        let scan = rest.unwrap_or(scan);
        if list {
            set(&self.text, "Checking again");
            let (w, c) = (self.me.borrow().clone(), ctl.clone());
            let t = timer(0.5, true, move || {
                let note = c.note.lock().map(|n| tr(&n)).unwrap_or_default();
                if let Some(p) = w.upgrade().filter(|_| !note.is_empty()) {
                    set_name(&p.text, &format!("{}  ·  {note}", tr("Checking again")));
                }
            });
            *calm.says.borrow_mut() = Some(t);
        } else if !stays {
            calm.none.set(false);
            self.screen.look(self.spec.busy, Some(&ctl));
        }
        let (e, c) = (env(), ctl.clone());
        spawn(
            move || scan(&e, &c),
            move |mut g| {
                if me.turn.get() != turn {
                    return;
                }
                me.calm.ctl.take();
                me.calm.quiet();
                if me.held() {
                    return;
                }
                me.calm.at.set(Some(Instant::now()));
                me.pick_again(&mut g);
                if whole {
                    me.know(&mut g);
                }
                // What is said already is not said again.
                let same =
                    stays && !list && g.iter().all(|g| g.items.is_empty() && g.about.is_empty());
                if !same {
                    me.found(g, ctl.stopped());
                }
            },
        );
    }

    /// Selects what the user selected before, and nothing they deselected.
    fn pick_again(&self, g: &mut [Group]) {
        let mut ticks = self.calm.ticks.borrow_mut();
        let mut seen = HashMap::new();
        for i in g.iter_mut().flat_map(|g| &mut g.items) {
            if let Some(on) = ticks.remove(&i.path) {
                i.selected = on && i.blocked.is_none();
                seen.insert(i.path.clone(), on);
            }
        }
        *ticks = seen;
        drop(ticks);
        // What is new may be selected by itself, but never together with the Trash.
        if g.iter()
            .any(|g| g.erase_only && g.items.iter().any(Item::active))
        {
            only(g, true);
        }
    }

    /// From now on a removal is checked against these sets.
    fn know(&self, g: &mut [Group]) {
        if let Ok(mut s) = self.spec.sets.lock() {
            *s = g.iter_mut().filter_map(|g| g.set.take()).collect();
        }
    }

    /// After a removal or its undo: what is gone leaves the list at once, and the rest is looked at
    /// again while it can be read.
    fn settle(&self) {
        let Some(me) = self.rc() else { return };
        self.stop();
        let turn = self.turn.get();
        let rest = self.rest.borrow().clone();
        let whole = rest.is_none();
        let (e, mut g) = (env(), self.groups.borrow().clone());
        spawn(
            move || match rest {
                Some(rest) => rest(&e, &Ctl::default()),
                None => {
                    g.retain_mut(|g| {
                        let any = !g.items.is_empty();
                        g.items.retain(|i| !gone(&i.path));
                        !any || !g.items.is_empty()
                    });
                    g
                }
            },
            move |mut g| {
                if me.turn.get() != turn {
                    return;
                }
                me.pick_again(&mut g);
                me.show(g);
                if whole {
                    me.renew(true);
                } else {
                    me.calm.at.set(Some(Instant::now()));
                }
            },
        );
    }

    /// A removal goes on, or its result can be read, or the user stopped the scan. That stays until
    /// the user is done with it.
    fn held(&self) -> bool {
        let none = self.calm.none.get();
        self.screen.is_changing() || !(self.screen.is_ready() || self.screen.is_busy() || none)
    }

    /// Is there a scan that has not ended?
    fn looks(&self) -> bool {
        self.calm.ctl.borrow().is_some()
    }

    /// Ends the scan. What it found is not shown any more.
    fn stop(&self) {
        let calm = &self.calm;
        if let Some(t) = calm.away.take() {
            t.invalidate();
        }
        calm.quiet();
        if let Some(c) = calm.ctl.take() {
            c.stop();
            calm.at.set(None);
        }
        calm.halted.set(false);
        self.turn.set(self.turn.get() + 1);
    }

    /// Looks again quietly if what the page shows is no longer new.
    fn wake(&self) {
        let calm = &self.calm;
        if let Some(t) = calm.away.take() {
            t.invalidate();
        }
        let old = calm.at.get().is_none_or(|t| t.elapsed() > self.spec.fresh);
        if old && !self.looks() && !self.held() {
            self.renew(true);
        }
    }

    /// Ends a scan that nobody waits for any more. It starts again when the page is shown.
    fn leave(&self) {
        if self.looks() {
            self.stop();
            if self.screen.is_busy() && !self.screen.is_changing() {
                self.screen.ready();
            }
        }
    }

    fn found(&self, g: Vec<Group>, stopped: bool) {
        if stopped && g.iter().all(|g| g.items.is_empty()) {
            self.calm.halted.set(true);
            let me = self.rc();
            let again = button("Look Again", move || {
                if let Some(m) = &me {
                    m.rescan();
                }
            });
            self.screen.note(Note {
                symbol: "pause.circle",
                title: "Stopped",
                buttons: vec![again],
                ..Default::default()
            });
            return;
        }
        self.show(g);
    }

    pub fn show(&self, g: Vec<Group>) {
        let any = g.iter().any(|g| !g.items.is_empty() || !g.about.is_empty());
        *self.groups.borrow_mut() = g;
        self.calm.none.set(!any);
        if !any {
            let (symbol, title, text) = self.spec.none;
            let me = self.rc();
            let again = button("Look Again", move || {
                if let Some(m) = &me {
                    m.rescan();
                }
            });
            self.screen.note(Note {
                symbol,
                title,
                text,
                buttons: vec![again],
                ..Default::default()
            });
            return;
        }
        self.screen.ready();
        self.draw();
    }

    /// Exchanges the group that lists this file, and leaves what is selected elsewhere as it is.
    fn replace(&self, path: &std::path::Path, new: Group) {
        {
            let mut all = self.groups.borrow_mut();
            let Some(old) = all
                .iter_mut()
                .find(|g| g.items.iter().any(|i| i.path == path))
            else {
                return;
            };
            *old = new;
        }
        self.draw();
    }

    fn draw(&self) {
        let e = env();
        let g = self.groups.borrow();
        let one = g.len() == 1 && g[0].title.is_empty();
        let mut rows = Vec::new();
        for g in g.iter() {
            let key = g.key();
            let kids: Vec<Row> = g
                .items
                .iter()
                .map(|i| item_row(&e, i, format!("{key}\n{}", i.path.display())))
                .collect();
            if one {
                rows = kids;
                break;
            }
            let bytes: u64 = g.items.iter().map(|i| i.size).sum();
            let none = g.items.iter().all(|i| i.blocked.is_some());
            rows.push(Row {
                sub: g.about.clone(),
                icon: Icon::Symbol(g.symbol.clone()),
                check: Some(group_check(&g.items)),
                fixed: none,
                strong: true,
                words: g.words,
                open: g.open,
                cols: vec![
                    if g.items.is_empty() {
                        String::new()
                    } else {
                        fsutil::count(g.items.len(), "item")
                    },
                    if g.items.is_empty() {
                        "–".into()
                    } else {
                        human(bytes)
                    },
                ],
                order: vec![0.0, g.items.len() as f64, bytes as f64],
                kids,
                ..Row::new(key, g.title.clone())
            });
        }
        self.list.set(rows);
        let all: Vec<&Item> = g.iter().flat_map(|g| &g.items).collect();
        let bytes: u64 = all.iter().map(|i| i.size).sum();
        set(&self.text, &fsutil::items(all.len(), bytes));
        let on: Vec<&Item> = all.into_iter().filter(|i| i.active()).collect();
        let chosen: u64 = on.iter().map(|i| i.size).sum();
        // The Trash itself can only be erased; it is never mixed with things that can be moved there.
        let only = g
            .iter()
            .any(|g| g.erase_only && g.items.iter().any(Item::active));
        self.remove.show(on.len(), chosen, only);
        drop(g);
        if self.looks() {
            set(&self.text, "Checking again");
        }
        self.offer();
    }

    /// Open apps that could quit so that more can be cleaned.
    fn offers(&self) -> Vec<(PathBuf, u64)> {
        let left = self.left.borrow();
        let g = self.groups.borrow();
        let mut v = crate::clean::waiting(g.iter().flat_map(|g| &g.items));
        v.retain(|(a, _)| !left.contains(a));
        v
    }

    fn offer(&self) {
        let v = self.offers();
        self.quit.setHidden(v.len() != 1);
        self.apps.setHidden(v.len() < 2);
        let words = |a: &PathBuf, n: u64| {
            format!("Quit {} to Clean {} More", fsutil::app_name(a), human(n))
        };
        match &v[..] {
            [] => {}
            [(a, n)] => retitle(&self.quit, &words(a, *n)),
            all => {
                let sum = all.iter().map(|a| a.1).sum();
                // The first entry of a pull-down menu is what the button itself shows.
                let face = format!("Quit Apps to Clean {} More", human(sum));
                let mut items = vec![menu_item(&face, "", || {})];
                for (a, n) in all {
                    let (me, app) = (self.me.borrow().clone(), a.clone());
                    items.push(menu_item(&words(a, *n), "", move || {
                        if let Some(p) = me.upgrade() {
                            p.quit_app(app.clone());
                        }
                    }));
                }
                self.apps.setMenu(Some(&menu(&items)));
            }
        }
    }

    /// Asks an app to quit, as its own menu does. If it stays, so does what it uses.
    fn quit_app(&self, app: PathBuf) {
        let Some(me) = self.rc() else { return };
        self.quit.setEnabled(false);
        self.apps.setEnabled(false);
        let items: Vec<Item> = self
            .groups
            .borrow()
            .iter()
            .flat_map(|g| &g.items)
            .filter(|i| i.waits.as_ref() == Some(&app))
            .cloned()
            .collect();
        let (e, a) = (env(), app.clone());
        let started = spawn(
            move || {
                let wait = std::time::Duration::from_secs(15);
                let open = crate::running::quit(&e, &[a], false, wait);
                open.is_empty()
                    .then(|| crate::clean::again(&e, items, &Ctl::default()))
            },
            move |new| {
                me.quit.setEnabled(true);
                me.apps.setEnabled(true);
                let Some(new) = new else {
                    me.left.borrow_mut().push(app.clone());
                    me.offer();
                    tell(
                        &format!("{} is still open", fsutil::app_name(&app)),
                        "Its files stay as they are. Everything else can be cleaned.",
                    );
                    return;
                };
                for g in me.groups.borrow_mut().iter_mut() {
                    g.items.retain_mut(|i| {
                        if i.waits.as_ref() != Some(&app) {
                            return true;
                        }
                        let Some(n) = new.iter().find(|n| n.path == i.path) else {
                            return false;
                        };
                        *i = n.clone();
                        true
                    });
                }
                if me.looks() {
                    // That scan may have seen the app while it was open.
                    me.renew(true);
                }
                me.draw();
            },
        );
        if !started {
            self.quit.setEnabled(true);
            self.apps.setEnabled(true);
        }
    }

    fn check(&self, key: &str, on: bool) {
        {
            let mut g = self.groups.borrow_mut();
            let before: Vec<bool> = (g.iter().flat_map(|g| &g.items))
                .map(|i| i.selected)
                .collect();
            let mut erase = None;
            for g in g.iter_mut() {
                let name = g.key();
                let Some(p) = key.strip_prefix(&name) else {
                    continue;
                };
                if p.is_empty() {
                    g.items
                        .iter_mut()
                        // What asks for a look of its own is not picked with all the others.
                        .filter(|i| i.blocked.is_none() && !(on && i.by_hand))
                        .for_each(|i| i.selected = on);
                } else if let Some(i) = (p.strip_prefix('\n'))
                    .and_then(|p| (g.items.iter_mut()).find(|i| i.path.to_string_lossy() == p))
                {
                    i.selected = on && i.blocked.is_none();
                } else {
                    continue;
                }
                erase = Some(g.erase_only);
                break;
            }
            if on && let Some(e) = erase {
                only(&mut g, e);
            }
            let changed = (g.iter().flat_map(|g| &g.items))
                .zip(before)
                .filter(|(i, b)| i.selected != *b)
                .map(|(i, _)| (i.path.clone(), i.selected));
            self.calm.ticks.borrow_mut().extend(changed);
        }
        self.draw();
    }

    fn go(&self, mode: Mode) {
        let Some(me) = self.rc() else { return };
        // The list must not change any more while the user is asked about it.
        if self.looks() {
            self.stop();
            self.draw();
        }
        // Cleaning without them is the answer to the offer.
        let open = self.offers().into_iter().map(|a| a.0);
        self.left.borrow_mut().extend(open);
        let items: Vec<Item> = self
            .groups
            .borrow()
            .iter()
            .flat_map(|g| g.items.iter().filter(|i| i.active()).cloned())
            .collect();
        let job = Job {
            title: self.spec.title.into(),
            kind: self.spec.kind,
            items,
            vet: self.spec.vet.clone(),
            keep_groups: self.spec.sets.lock().map(|s| s.clone()).unwrap_or_default(),
        };
        let after = move || me.settle();
        flow::remove(&self.screen, job, mode, Rc::new(after));
    }
}

impl Page for Items {
    fn view(&self) -> View {
        self.screen.view.clone()
    }
    fn shown(&self) {
        self.wake();
    }
    fn returned(&self) {
        self.wake();
    }
    fn hidden(&self) {
        if self.looks() {
            let me = self.me.borrow().clone();
            let t = later(AWAY, move || {
                if let Some(p) = me.upgrade() {
                    p.leave();
                }
            });
            *self.calm.away.borrow_mut() = Some(t);
        }
    }
    fn close(&self) {
        self.leave();
    }
    fn refresh(&self) {
        // The result of a removal and its Undo stay until the user is done with them.
        let done = self.held() && !self.calm.halted.get();
        if !self.screen.is_busy() && !done {
            self.rescan();
        }
    }
    fn stale(&self) {
        // What a scan has seen so far may be wrong by now.
        self.leave();
        self.calm.at.set(None);
    }
    fn search(&self, q: &str) {
        self.list.filter(q);
    }
    fn paths(&self) -> Vec<PathBuf> {
        self.list.paths()
    }
}

// ---- the pages ----

pub fn clean() -> Rc<Items> {
    let p = Items::new(
        "Things to clean",
        Spec {
            title: "Clean up",
            kind: "clean",
            busy: "Looking for files you can do without",
            none: (
                "checkmark.circle",
                "Nothing to clean",
                "Caches and logs will come back as you use your apps.",
            ),
            vet: None,
            fresh: FRESH,
            sets: Sets::default(),
        },
        None,
    );
    *p.scan.borrow_mut() = Some(Arc::new(|e, c| {
        crate::clean::scan(e, c)
            .into_iter()
            .filter(|g| !g.items.is_empty() || g.notice.is_some())
            .map(|g| Group {
                title: g.title.into(),
                about: g.notice.map_or_else(
                    || g.about.to_owned(),
                    |n| {
                        if g.items.is_empty() {
                            n
                        } else {
                            format!("{} {n}", g.about)
                        }
                    },
                ),
                symbol: g.symbol.into(),
                items: g.items,
                erase_only: g.erase_only,
                words: true,
                ..Default::default()
            })
            .collect()
    }));
    p
}

fn plain(items: Vec<Item>) -> Vec<Group> {
    vec![Group {
        items,
        ..Default::default()
    }]
}

/// A plain list, or a group that also says which places are not in it.
pub(crate) fn listed(e: &Env, title: &str, items: Vec<Item>, unread: &[PathBuf]) -> Vec<Group> {
    let Some(n) = crate::find::incomplete(e, unread) else {
        return plain(items);
    };
    vec![Group {
        title: title.into(),
        about: if items.is_empty() {
            format!("Nothing found. {n}")
        } else {
            n
        },
        symbol: "questionmark.folder".into(),
        items,
        open: true,
        words: true,
        ..Default::default()
    }]
}

pub fn leftovers() -> Rc<Items> {
    let p = Items::new(
        "Leftovers of removed apps",
        Spec {
            title: "Remove leftovers",
            kind: "leftovers",
            busy: "Looking for data of apps that are gone",
            none: (
                "checkmark.circle",
                "No leftovers",
                "Owl found no data that clearly belongs to an app that is gone.",
            ),
            vet: None,
            fresh: FRESH,
            sets: Sets::default(),
        },
        None,
    );
    *p.scan.borrow_mut() = Some(Arc::new(|e, c| {
        let f = crate::find::leftovers(e, c);
        let Some(n) = f.notice(e) else {
            return plain(f.items);
        };
        vec![Group {
            title: "Data of removed apps".into(),
            about: if f.items.is_empty() {
                format!("Nothing found. {n}")
            } else {
                n
            },
            symbol: "questionmark.folder".into(),
            items: f.items,
            open: true,
            words: true,
            ..Default::default()
        }]
    }));
    p
}

/// A folder the user can change, shown in the header.
struct Folder {
    text: Retained<NSTextField>,
    path: Rc<RefCell<Option<PathBuf>>>,
}

fn folder_head(
    first: &str,
    more: &[&NSView],
    changed: impl Fn() + 'static,
) -> (Retained<NSStackView>, Folder) {
    let text = label(first, Style::Body);
    text.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    yields(&text);
    let path: Rc<RefCell<Option<PathBuf>>> = Rc::default();
    let (t, p, changed) = (text.clone(), path.clone(), Rc::new(changed));
    let pick = button("Choose Folder…", move || {
        let (t, p, changed) = (t.clone(), p.clone(), changed.clone());
        choose(
            "Look Here",
            "Choose a folder to look in.",
            false,
            false,
            move |v| {
                if let Some(d) = v.into_iter().next() {
                    set_name(&t, &env().pretty(&d));
                    *p.borrow_mut() = Some(d);
                    changed();
                }
            },
        );
    });
    let icon = image_view(symbol("folder").as_deref());
    let s = spacer();
    let mut v: Vec<&NSView> = vec![&icon, &text, &pick, &s];
    v.extend(more);
    (screen::head(&v), Folder { text, path })
}

pub fn projects() -> Rc<Items> {
    let up: Rc<Slot<dyn Fn()>> = Rc::default();
    let u = up.clone();
    let (head, folder) = folder_head("Your home folder", &[], move || {
        if let Some(f) = &*u.borrow() {
            f();
        }
    });
    let p = Items::new(
        "Project build files",
        Spec {
            title: "Clean projects",
            kind: "projects",
            busy: "Looking for build files",
            none: (
                "hammer",
                "No build files",
                "Owl lists folders such as node_modules or target only when the project can make them again.",
            ),
            vet: None,
            fresh: SLOW,
            sets: Sets::default(),
        },
        Some(&head),
    );
    let scan = |d: Option<PathBuf>| -> Scan {
        Arc::new(move |e, c| {
            let (v, unread) = crate::purge::scan_checked(e, d.clone(), c);
            listed(e, "Project build files", v, &unread)
        })
    };
    *p.scan.borrow_mut() = Some(scan(None));
    let w = Rc::downgrade(&p);
    *up.borrow_mut() = Some(Rc::new(move || {
        if let Some(p) = w.upgrade() {
            *p.scan.borrow_mut() = Some(scan(folder.path.borrow().clone()));
            p.begin();
        }
    }));
    p
}

pub fn large() -> Rc<Items> {
    const SIZES: &[(&str, u64)] = &[
        ("Over 50 MB", 50_000_000),
        ("Over 100 MB", 100_000_000),
        ("Over 500 MB", 500_000_000),
        ("Over 1 GB", 1_000_000_000),
        ("Over 5 GB", 5_000_000_000),
    ];
    const AGES: &[(&str, i64)] = &[
        ("Used at any time", 0),
        ("Not used for a month", 30),
        ("Not used for 6 months", 180),
        ("Not used for a year", 365),
    ];
    let picked: Rc<Cell<(usize, usize)>> = Rc::new(Cell::new((1, 0)));
    let run: Rc<Slot<dyn Fn()>> = Rc::default();
    let call = |r: &Rc<Slot<dyn Fn()>>| {
        let r = r.clone();
        move || {
            let f = r.borrow().clone();
            if let Some(f) = f {
                f();
            }
        }
    };
    let (c, q) = (call(&run), picked.clone());
    let size = popup(
        &SIZES.iter().map(|s| s.0).collect::<Vec<_>>(),
        1,
        "Size",
        move |i| {
            q.set((i, q.get().1));
            c();
        },
    );
    let (c, q) = (call(&run), picked.clone());
    let age = popup(
        &AGES.iter().map(|s| s.0).collect::<Vec<_>>(),
        0,
        "Last used",
        move |i| {
            q.set((q.get().0, i));
            c();
        },
    );
    let place: Rc<Slot<dyn Fn()>> = Rc::default();
    let (head, folder) = folder_head("Your home folder", &[&size, &age], call(&place));
    let p = Items::new(
        "Large files",
        Spec {
            title: "Remove large files",
            kind: "disk",
            busy: "Looking for large files",
            none: (
                "doc",
                "No files this large",
                "Try a smaller size or another folder.",
            ),
            vet: None,
            fresh: SLOW,
            sets: Sets::default(),
        },
        Some(&head),
    );
    let w = Rc::downgrade(&p);
    let set = move || {
        let Some(p) = w.upgrade() else { return };
        let (s, a) = picked.get();
        let (min, days, dir) = (SIZES[s].1, AGES[a].1, folder.path.borrow().clone());
        *p.scan.borrow_mut() = Some(Arc::new(move |e, c| {
            let d = dir.clone().unwrap_or_else(|| e.home.clone());
            let (v, unread) = crate::disk::large_checked(e, &d, min, days, c);
            let mut items: Vec<Item> = v
                .into_iter()
                .take(2000)
                .map(|f| {
                    let why = f.about();
                    let mut i = Item::new(f.path, "File", why, crate::safety::Scope::Manual);
                    i.size = f.size;
                    i
                })
                .collect();
            item::measure(e, &mut items, c);
            listed(e, "Large files", items, &unread)
        }));
    };
    let set = Rc::new(set);
    let after = |f: fn(&Items)| -> Rc<dyn Fn()> {
        let (w, set) = (Rc::downgrade(&p), set.clone());
        Rc::new(move || {
            set();
            if let Some(p) = w.upgrade() {
                f(&p);
            }
        })
    };
    let go = after(Items::rescan);
    *place.borrow_mut() = Some(after(Items::begin));
    *run.borrow_mut() = Some(go.clone());
    *p.start.borrow_mut() = Some(go);
    p
}

pub fn duplicates() -> Rc<Items> {
    use crate::disk;
    let found = Sets::default();
    let run: Rc<Slot<dyn Fn()>> = Rc::default();
    let r = run.clone();
    let (head, folder) = folder_head("No folder chosen", &[], move || {
        let f = r.borrow().clone();
        if let Some(f) = f {
            f();
        }
    });
    let f = found.clone();
    let vet: Vet = Arc::new(move |items| {
        let sets = f.lock().map(|d| d.clone()).unwrap_or_default();
        disk::vet(&env(), &sets, items)
    });
    let p = Items::new(
        "Duplicate files",
        Spec {
            title: "Remove duplicates",
            kind: "duplicates",
            busy: "Comparing files",
            none: (
                "doc.on.doc",
                "No duplicates",
                "No two files of 1 MB or more in this folder have the same content.",
            ),
            vet: Some(vet),
            fresh: FRESH,
            sets: found.clone(),
        },
        Some(&head),
    );
    let (w, fnd) = (Rc::downgrade(&p), found.clone());
    let (path, text) = (folder.path.clone(), folder.text.clone());
    let go: Rc<dyn Fn()> = Rc::new(move || {
        let (Some(p), Some(d)) = (w.upgrade(), path.borrow().clone()) else {
            return;
        };
        let fnd = fnd.clone();
        *p.scan.borrow_mut() = Some(Arc::new(move |e, c| {
            let (mut v, unread) =
                disk::duplicates_checked(e, std::slice::from_ref(&d), 1_000_000, c);
            v.truncate(2000);
            // The copies that stay are the same as before, also where the user chose them.
            let before: HashMap<String, PathBuf> = fnd.lock().map_or_else(
                |_| HashMap::new(),
                |f| {
                    (f.iter()
                        .map(|d| (d.digest.clone(), d.files[0].path.clone())))
                    .collect()
                },
            );
            for d in &mut v {
                if let Some(p) = before.get(&d.digest) {
                    d.keep(p);
                }
            }
            let mut g: Vec<Group> = v.iter().map(|d| copies(e, d)).collect();
            if !unread.is_empty() {
                g.extend(listed(e, "Places not compared", vec![], &unread));
            }
            g
        }));
        p.begin();
    });
    *run.borrow_mut() = Some(go.clone());
    // The other files need not be read again. The sets stay whole, as an undo brings files back.
    let fnd = found.clone();
    *p.rest.borrow_mut() = Some(Arc::new(move |e, _| {
        let all = fnd.lock().map(|d| d.clone()).unwrap_or_default();
        (all.iter().filter_map(Dupes::remaining))
            .map(|d| copies(e, &d))
            .collect()
    }));
    let w = Rc::downgrade(&p);
    *p.start.borrow_mut() = Some(Rc::new(move || {
        let Some(p) = w.upgrade() else { return };
        let (path, text, go) = (folder.path.clone(), text.clone(), go.clone());
        let home = main_button("Compare Home Folder", move || {
            set(&text, "Your home folder");
            *path.borrow_mut() = Some(env().home);
            go();
        });
        p.screen.note(Note {
            symbol: "doc.on.doc",
            title: "Find files you have twice",
            text: "Owl compares the full content, not just names. One copy of each file always stays. Files that share storage are marked, because removing them frees no space.",
            buttons: vec![home],
            ..Default::default() });
    }));
    let (w, fnd) = (Rc::downgrade(&p), found);
    *p.extra.borrow_mut() = Some(Rc::new(move |r| {
        let Some(path) = r.path.clone() else {
            return vec![];
        };
        let (fnd, w) = (fnd.clone(), w.clone());
        vec![menu_item("Keep This Copy Instead", "", move || {
            let set = fnd.lock().ok().and_then(|mut f| {
                let d = f.iter_mut().find_map(|d| d.keep(&path).then_some(d))?;
                Some(copies(&env(), d))
            });
            if let (Some(p), Some(g)) = (w.upgrade(), set) {
                p.replace(&path, g);
            }
        })]
    }));
    p
}

/// One set of duplicates as a group: the copy that stays in its title, the others in it.
fn copies(e: &Env, d: &crate::disk::Dupes) -> Group {
    Group {
        title: fsutil::name(&d.files[0].path),
        about: format!("Stays: {}", e.pretty(&d.files[0].path)),
        symbol: "doc.on.doc".into(),
        items: crate::disk::duplicate_items(e, d),
        erase_only: false,
        open: true,
        words: false,
        set: Some(d.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::safety::Scope;

    fn group(title: &str, about: &str, words: bool, erase_only: bool) -> Group {
        let mut i = Item::new(format!("/x/{title}").into(), "File", "", Scope::Manual);
        i.selected = true;
        Group {
            title: title.into(),
            about: about.into(),
            items: vec![i],
            erase_only,
            words,
            ..Default::default()
        }
    }

    #[test]
    fn groups_keep_their_names_when_others_come_or_go() {
        // What is said about a group of Owl's own changes; two sets can have files of one name.
        let (a, b) = (
            group("Logs", "x", true, false),
            group("Logs", "y", true, false),
        );
        assert_eq!(a.key(), b.key());
        let (a, b) = (
            group("a.mov", "x", false, false),
            group("a.mov", "y", false, false),
        );
        assert_ne!(a.key(), b.key());
    }

    #[test]
    fn the_trash_is_never_selected_with_other_things() {
        let on = |g: &[Group]| g.iter().map(|g| g.items[0].selected).collect::<Vec<_>>();
        let new = || {
            [
                group("Logs", "", true, false),
                group("Trash", "", true, true),
            ]
        };
        let mut g = new();
        only(&mut g, true);
        assert_eq!(on(&g), [false, true]);
        let mut g = new();
        only(&mut g, false);
        assert_eq!(on(&g), [true, false]);
    }

    #[test]
    fn only_what_is_not_there_is_gone() {
        let f = crate::tests::fx::Fx::new();
        let p = f.file(f.env.h("a"), "a");
        let link = f.env.h("link");
        std::os::unix::fs::symlink(f.env.h("nowhere"), &link).unwrap();
        assert!(!gone(&p) && !gone(&link) && gone(&f.env.h("b")));
    }
}
