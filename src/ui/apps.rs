//! Uninstaller: the installed apps on the left, everything that belongs to the
//! chosen ones on the right.
use super::flow::{self, RemoveButton};
use super::items::{group_check, item_row};
use super::kit::*;
use super::outline::{Check, Icon, List, Row, col};
use super::screen::{self, Note, Screen};
use super::{Page, app, env};
use crate::fsutil::{self, Ctl, human};
use crate::i18n::tr;
use crate::identity::{self, App};
use crate::item::Item;
use crate::journal::Mode;
use crate::uninstall::{self, Left, Outcome, Plan};
use objc2::rc::Retained;
use objc2::{MainThreadOnly, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

pub struct Apps {
    view: View,
    list: List,
    apps: RefCell<Vec<App>>,
    sizes: RefCell<HashMap<PathBuf, u64>>,
    fresh: Cell<bool>,
    wait: RefCell<Option<Retained<NSTimer>>>,
    pub pane: Rc<Pane>,
    me: RefCell<std::rc::Weak<Self>>,
}

pub struct Pane {
    pub screen: Rc<Screen>,
    pub list: List,
    icon: Retained<NSImageView>,
    name: Retained<NSTextField>,
    about: Retained<NSTextField>,
    pick: Retained<NSSegmentedControl>,
    vendor: Retained<NSStackView>,
    vendor_text: Retained<NSTextField>,
    /// What to know before removing: apps that will quit, items that stay.
    facts: Retained<NSTextField>,
    text: Retained<NSTextField>,
    remove: RemoveButton,
    paths: RefCell<Vec<PathBuf>>,
    pub plans: RefCell<Vec<Plan>>,
    serial: Cell<u64>,
    /// Told when apps were removed or put back.
    after: Slot<dyn Fn()>,
    me: RefCell<std::rc::Weak<Self>>,
}

impl Apps {
    pub fn new() -> Rc<Self> {
        let list = List::new("Installed apps", "Apps", &[col("Size", 70.0, true)], true);
        let pane = Pane::new();
        let split = NSSplitView::new(mtm());
        split.setVertical(true);
        split.setDividerStyle(NSSplitViewDividerStyle::Thin);
        let left = NSView::new(mtm());
        fill(&list.scroll, &left, [0.0; 4]);
        split.addArrangedSubview(&left);
        split.addArrangedSubview(&pane.screen.view);
        activate(&[
            left.widthAnchor()
                .constraintGreaterThanOrEqualToConstant(270.0),
            pane.screen
                .view
                .widthAnchor()
                .constraintGreaterThanOrEqualToConstant(420.0),
        ]);
        split.setHoldingPriority_forSubviewAtIndex(260.0, 0);
        split.setPosition_ofDividerAtIndex(290.0, 0);
        let w = left.widthAnchor().constraintEqualToConstant(290.0);
        w.setPriority(251.0);
        activate(&[w]);
        let p = Rc::new(Self {
            view: Retained::into_super(split),
            list,
            apps: RefCell::default(),
            sizes: RefCell::default(),
            fresh: Cell::new(false),
            wait: RefCell::default(),
            pane,
            me: RefCell::default(),
        });
        *p.me.borrow_mut() = Rc::downgrade(&p);
        let w = Rc::downgrade(&p);
        p.list.on_select(move |k| {
            let Some(p) = w.upgrade() else { return };
            // Moving through the list with the arrow keys should not start a search for every app passed.
            if let Some(t) = p.wait.borrow_mut().take() {
                t.invalidate();
            }
            let pane = p.pane.clone();
            // The result of a removal must be seen first; "Done" then opens what is chosen here.
            if pane.screen.is_changing() {
                return;
            }
            let k: Vec<PathBuf> = k.into_iter().map(PathBuf::from).collect();
            if k == *pane.paths.borrow() {
                return;
            }
            let t = later(0.25, move || pane.open(k.clone()));
            *p.wait.borrow_mut() = Some(t);
        });
        let w = Rc::downgrade(&p);
        *p.pane.after.borrow_mut() = Some(Rc::new(move || {
            if let Some(p) = w.upgrade() {
                // The choice may have changed while the page was busy.
                let mut v: Vec<PathBuf> = p
                    .list
                    .selected()
                    .iter()
                    .map(|r| r.key.clone().into())
                    .collect();
                v.retain(|a| fsutil::exists(a));
                p.pane.open(v);
                p.load();
            }
        }));
        p.pane.open(vec![]);
        p
    }

    fn load(&self) {
        self.fresh.set(true);
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        let e = env();
        spawn(
            move || identity::installed(&e),
            move |v| {
                *me.apps.borrow_mut() = v.clone();
                me.draw();
                let known = me.sizes.borrow().clone();
                spawn(
                    move || {
                        v.into_iter()
                            .filter(|a| !known.contains_key(&a.path))
                            .map(|a| (a.path.clone(), fsutil::size(&a.path)))
                            .collect::<Vec<_>>()
                    },
                    move |s| {
                        me.sizes.borrow_mut().extend(s);
                        me.draw();
                    },
                );
            },
        );
    }

    fn draw(&self) {
        let sizes = self.sizes.borrow();
        self.list.set(
            self.apps
                .borrow()
                .iter()
                .map(|a| {
                    let s = sizes.get(&a.path).copied();
                    Row {
                        sub: if a.version.is_empty() {
                            a.id.clone()
                        } else {
                            format!("Version {}", a.version)
                        },
                        icon: Icon::File(a.path.clone()),
                        cols: vec![s.map_or_else(|| "…".into(), human)],
                        order: vec![0.0, s.unwrap_or(0) as f64],
                        path: Some(a.path.clone()),
                        ..Row::new(a.path.to_string_lossy(), a.name.clone())
                    }
                })
                .collect(),
        );
    }

    /// Shows what belongs to apps that were dropped or opened with Owl.
    pub fn show(&self, v: Vec<PathBuf>) {
        if v.len() == 1 && self.list.select(&v[0].to_string_lossy()) {
            return;
        }
        self.pane.open(v);
    }
}

impl Page for Apps {
    fn view(&self) -> View {
        self.view.clone()
    }
    fn shown(&self) {
        if !self.fresh.get() {
            self.load();
        }
    }
    fn refresh(&self) {
        self.sizes.borrow_mut().clear();
        self.load();
        let p = self.pane.paths.borrow().clone();
        if !self.pane.screen.is_busy() {
            self.pane.paths.borrow_mut().clear();
            self.pane.open(p);
        }
    }
    fn stale(&self) {
        self.fresh.set(false);
    }
    fn search(&self, q: &str) {
        self.list.filter(q);
    }
    fn paths(&self) -> Vec<PathBuf> {
        let v = self.pane.list.paths();
        if v.is_empty() { self.list.paths() } else { v }
    }
}

impl Pane {
    fn new() -> Rc<Self> {
        let list = List::new(
            "What belongs to the app",
            "Name",
            &[col("Kind", 160.0, false), col("Size", 76.0, true)],
            true,
        );
        let icon = image_view(None);
        width(&icon, 64.0);
        height(&icon, 64.0);
        let (name, about) = (label("", Style::Title), label("", Style::Small));
        name.setFont(Some(&display(20.0)));
        about.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        yields(&name);
        yields(&about);
        let slot: Rc<RefCell<std::rc::Weak<Self>>> = Rc::default();
        let titles = NSArray::from_retained_slice(&[ns(&tr("Uninstall")), ns(&tr("Reset"))]);
        // SAFETY: target and action are set by `on`.
        let pick = unsafe {
            NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                &titles,
                NSSegmentSwitchTracking::SelectOne,
                None,
                None,
                mtm(),
            )
        };
        pick.setSelectedSegment(0);
        pick.setBorderShape(NSControlBorderShape::Capsule);
        // SAFETY: new in macOS 27 and not yet in objc2-app-kit; 2 is the role "value selection".
        unsafe {
            if msg_send![&*pick, respondsToSelector: objc2::sel!(setRole:)] {
                let () = msg_send![&*pick, setRole: 2isize];
            }
        }
        for (n, t) in [
            "Remove the app and everything that belongs to it",
            "Clear the app's data and settings, but keep the app",
        ]
        .iter()
        .enumerate()
        {
            pick.setToolTip_forSegment(Some(&ns(&tr(t))), n as isize);
        }
        pick.setAccessibilityLabel(Some(&ns(&tr("What to do with the app"))));
        let s = slot.clone();
        on(&pick, move || {
            if let Some(p) = s.borrow().upgrade() {
                p.scan();
            }
        });
        let names = column(&[&name, &about], 2.0);
        let sp = spacer();
        let title = row(&[&icon, &names, &sp, &pick], 14.0);
        let vendor_text = para("", Style::Small, 420.0);
        let s = slot.clone();
        let open = button("Open Its Uninstaller", move || {
            if env().live
                && let Some(p) = s.borrow().upgrade()
                && let Some(v) = p.plans.borrow().first().and_then(|p| p.vendor.clone())
            {
                NSWorkspace::sharedWorkspace()
                    .openURL(&NSURL::fileURLWithPath(&ns(&v.to_string_lossy())));
            }
        });
        let warn = image_view(symbol("exclamationmark.triangle").as_deref());
        warn.setContentTintColor(Some(&NSColor::systemOrangeColor()));
        let vendor = row(&[&warn, &vendor_text, &open], 10.0);
        let facts = label("", Style::Small);
        yields(&facts);
        let head = column(&[&title, &vendor, &facts], 10.0);
        head.setEdgeInsets(NSEdgeInsets {
            top: 8.0,
            left: 22.0,
            bottom: 12.0,
            right: 22.0,
        });
        stretch(&title, &head, 22.0);
        let text = label("", Style::Body);
        let s = slot.clone();
        let remove = RemoveButton::new(move |m| {
            if let Some(p) = s.borrow().upgrade() {
                p.go(m);
            }
        });
        let bar = screen::bar(&text, &remove.views());
        let screen = Screen::new(Some(&head), &list.scroll, Some(&bar));
        let p = Rc::new(Self {
            screen,
            list,
            icon,
            name,
            about,
            pick,
            vendor,
            vendor_text,
            facts,
            text,
            remove,
            paths: RefCell::default(),
            plans: RefCell::default(),
            serial: Cell::new(0),
            after: RefCell::default(),
            me: RefCell::default(),
        });
        *slot.borrow_mut() = Rc::downgrade(&p);
        *p.me.borrow_mut() = Rc::downgrade(&p);
        let w = Rc::downgrade(&p);
        p.list.on_check(move |k, on| {
            if let Some(p) = w.upgrade() {
                p.check(&k, on);
            }
        });
        p
    }

    pub fn open(&self, paths: Vec<PathBuf>) {
        if self.screen.is_changing() {
            return;
        }
        self.screen.cancel();
        if *self.paths.borrow() != paths {
            // A choice made for one app must not carry over to the next.
            self.pick.setSelectedSegment(0);
        }
        *self.paths.borrow_mut() = paths;
        self.scan();
    }

    fn reset(&self) -> bool {
        self.pick.selectedSegment() == 1
    }

    fn scan(&self) {
        self.serial.set(self.serial.get() + 1);
        self.screen.cancel();
        let paths = self.paths.borrow().clone();
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        if paths.is_empty() {
            self.plans.borrow_mut().clear();
            self.screen.note(Note {
                symbol: "xmark.app",
                title: "Choose an app",
                text: "Owl then shows everything that belongs to it. You can also drop an app anywhere on this window. Select several to remove them together.",
                buttons: vec![],
                ..Default::default() });
            return;
        }
        let ctl = Ctl::default();
        let what = if paths.len() == 1 {
            fsutil::name(&paths[0]).trim_end_matches(".app").to_owned()
        } else {
            fsutil::count(paths.len(), "app")
        };
        self.screen.work(
            &format!("Looking for everything that belongs to {what}"),
            &ctl,
        );
        let (e, reset, n, c) = (env(), self.reset(), self.serial.get(), ctl.clone());
        spawn(
            move || {
                if reset {
                    paths
                        .iter()
                        .map(|p| uninstall::plan_reset(&e, p, &c))
                        .collect::<Result<Vec<_>, _>>()
                } else {
                    uninstall::plan_many(&e, &paths, &c)
                }
            },
            move |r| {
                if me.serial.get() != n {
                    return;
                }
                match r {
                    Ok(p) => {
                        *me.plans.borrow_mut() = p;
                        me.screen.ready();
                        me.draw();
                    }
                    Err(why) => {
                        let m = me.clone();
                        let again = button("Look Again", move || m.scan());
                        let (symbol, title, text) = if ctl.stopped() {
                            ("pause.circle", "Stopped", "")
                        } else {
                            ("hand.raised", "This app cannot be removed", why.as_str())
                        };
                        me.screen.note(Note {
                            symbol,
                            title,
                            text,
                            buttons: vec![again],
                            ..Default::default()
                        });
                    }
                }
            },
        );
    }

    fn draw(&self) {
        let e = env();
        let plans = self.plans.borrow();
        let Some(first) = plans.first() else { return };
        let one = plans.len() == 1;
        let a = &first.identity.app;
        self.icon.setImage(Some(&*file_icon(&a.path, 64.0)));
        if one {
            set_name(&self.name, &a.name);
            set(&self.about, &format!("Version {}  ·  {}", a.version, a.id));
        } else {
            set(&self.name, &fsutil::count(plans.len(), "app"));
            set_name(
                &self.about,
                &plans
                    .iter()
                    .map(|p| p.identity.app.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        }
        let vendor = first.vendor.is_some() && one;
        self.vendor.setHidden(!vendor);
        if vendor {
            set(
                &self.vendor_text,
                &format!(
                    "{} installs system components. Run its own uninstaller first, then come back: Owl removes what it leaves.",
                    a.name
                ),
            );
        }
        let mut rows = Vec::new();
        for (n, p) in plans.iter().enumerate() {
            let named = |title: &str| {
                if one {
                    tr(title)
                } else {
                    format!("{}: {}", p.identity.app.name, tr(title))
                }
            };
            let mut section = |key: &str,
                               title: &str,
                               sym: &str,
                               sub: String,
                               check: Option<Check>,
                               size: Option<u64>,
                               kids: Vec<Row>,
                               open: bool| {
                if kids.is_empty() {
                    return;
                }
                rows.push(Row {
                    sub,
                    icon: Icon::Symbol(sym.into()),
                    check,
                    strong: true,
                    open,
                    cols: vec![
                        fsutil::count(kids.len(), "item"),
                        size.map(human).unwrap_or_default(),
                    ],
                    order: vec![0.0, kids.len() as f64, size.unwrap_or(0) as f64],
                    kids,
                    ..Row::new(format!("{n}/{key}"), named(title))
                });
            };
            let split = |doc: bool| -> Vec<&Item> {
                p.items.iter().filter(|i| i.document == doc).collect()
            };
            let files = split(false);
            let owned: Vec<Item> = files.iter().map(|i| (*i).clone()).collect();
            section(
                "files",
                if p.reset {
                    "Data and settings"
                } else {
                    "App and files"
                },
                "folder",
                String::new(),
                Some(group_check(&owned)),
                Some(files.iter().map(|i| i.size).sum()),
                files
                    .iter()
                    .map(|i| item_row(&e, i, format!("{n}/i{}", i.path.display())))
                    .collect(),
                true,
            );
            let regs: Vec<Row> = p
                .regs
                .iter()
                .enumerate()
                .map(|(k, r)| Row {
                    sub: match (&r.blocked, &r.note) {
                        (Some(b), _) => two(&fsutil::sentence(&r.why), &format!("Stays: {b}")),
                        (_, Some(t)) => two(&fsutil::sentence(&r.why), t),
                        _ => fsutil::sentence(&r.why),
                    },
                    words: true,
                    icon: Icon::Symbol(
                        if r.is_keychain() {
                            "key"
                        } else {
                            "list.bullet.rectangle"
                        }
                        .into(),
                    ),
                    check: Some(if r.selected { Check::On } else { Check::Off }),
                    ..Row::new(format!("{n}/r{k}"), r.title.clone())
                })
                .collect();
            let on = p.regs.iter().filter(|r| r.selected).count();
            let state = if on == 0 {
                Check::Off
            } else if on == p.regs.len() {
                Check::On
            } else {
                Check::Mixed
            };
            section(
                "regs",
                "What macOS remembers",
                "gearshape",
                String::new(),
                Some(state),
                None,
                regs,
                true,
            );
            let docs = split(true);
            section(
                "docs",
                "Your documents",
                "doc",
                "These may hold your own work, so Owl never selects them".into(),
                None,
                Some(docs.iter().map(|i| i.size).sum()),
                docs.iter()
                    .map(|i| item_row(&e, i, format!("{n}/i{}", i.path.display())))
                    .collect(),
                true,
            );
            let info = |k: &str, l: Vec<(String, String)>| {
                l.into_iter()
                    .enumerate()
                    .map(|(x, (t, s))| Row {
                        sub: s,
                        icon: Icon::Warn("person.crop.circle.badge.exclamationmark".into()),
                        words: true,
                        ..Row::new(format!("{n}/{k}{x}"), t)
                    })
                    .collect::<Vec<_>>()
            };
            section(
                "manual",
                "Only you can remove",
                "person",
                String::new(),
                None,
                None,
                info(
                    "m",
                    p.manual
                        .iter()
                        .map(|m| (m.what.clone(), two(&m.why, &m.action)))
                        .collect(),
                ),
                true,
            );
            section(
                "unread",
                "Could not be checked",
                "eye.slash",
                "Allow Full Disk Access to include these places".into(),
                None,
                None,
                info(
                    "u",
                    p.unread
                        .iter()
                        .map(|u| (e.pretty(u), "macOS did not let Owl look there".into()))
                        .collect(),
                ),
                false,
            );
        }
        self.list.set(rows);
        let (k, b) = plans
            .iter()
            .map(Plan::total)
            .fold((0, 0), |x, y| (x.0 + y.0, x.1 + y.1));
        self.remove.show(k, b, false);
        set(
            &self.text,
            &fsutil::items(
                plans.iter().map(|p| p.items.len()).sum(),
                plans.iter().flat_map(|p| &p.items).map(|i| i.size).sum(),
            ),
        );
        let mut t: Vec<String> = Vec::new();
        for p in plans.iter().filter(|p| p.stays()) {
            let name = &p.identity.app.name;
            t.push(format!("{name} stays, so nothing of it is removed"));
        }
        let run: Vec<&str> = plans
            .iter()
            .filter(|p| !p.stays())
            .flat_map(|p| p.running.iter().map(String::as_str))
            .collect();
        if !run.is_empty() {
            t.push(format!("{} will quit first", run.join(", ")));
        }
        if plans.iter().any(Plan::needs_root) {
            t.push("needs an administrator".into());
        }
        let blocked = plans
            .iter()
            .flat_map(|p| &p.items)
            .filter(|i| i.blocked.is_some())
            .count();
        if blocked > 0 {
            t.push(format!(
                "{} {}",
                fsutil::count(blocked, "item"),
                if blocked == 1 { "stays" } else { "stay" }
            ));
        }
        let weak = plans
            .iter()
            .flat_map(|p| &p.items)
            .filter(|i| {
                i.blocked.is_none()
                    && !i.selected
                    && !i.document
                    && i.certainty != crate::item::Certainty::Certain
            })
            .count();
        if weak > 0 {
            t.push(format!(
                "{} not selected because the evidence is weaker",
                fsutil::count(weak, "item")
            ));
        }
        self.facts.setHidden(t.is_empty());
        set(&self.facts, &t.join("  ·  "));
        self.facts.setToolTip(Some(&self.facts.stringValue()));
    }

    fn check(&self, key: &str, on: bool) {
        let mut plans = self.plans.borrow_mut();
        if let Some((n, k)) = key.split_once('/')
            && let Some(p) = n.parse::<usize>().ok().and_then(|n| plans.get_mut(n))
        {
            if k == "files" {
                p.items.iter_mut().for_each(|i| i.select_with_all(on));
            } else if k == "regs" {
                // Keychain items hold secrets and cannot come back, so each is chosen by hand.
                p.regs
                    .iter_mut()
                    .filter(|r| !on || !r.is_keychain())
                    .for_each(|r| r.selected = on && r.blocked.is_none());
            } else if let Some(x) = k.strip_prefix('r').and_then(|x| x.parse::<usize>().ok()) {
                if let Some(r) = p.regs.get_mut(x) {
                    r.selected = on && r.blocked.is_none();
                }
            } else if let Some(x) = k.strip_prefix('i')
                && let Some(i) = p.items.iter_mut().find(|i| i.path.to_string_lossy() == x)
            {
                i.selected = on && i.blocked.is_none();
            }
        }
        drop(plans);
        self.draw();
    }

    fn go(&self, mode: Mode) {
        let mut plans = self.plans.borrow().clone();
        if !plans.iter().any(Plan::stays) || plans.iter().all(Plan::stays) {
            return self.confirm(plans, mode);
        }
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        let ctl = Ctl::default();
        self.screen.work("Checking what the apps share", &ctl);
        let (e, n, c) = (env(), self.serial.get(), ctl.clone());
        spawn(
            move || {
                uninstall::hold_back(&e, &mut plans, &c);
                plans
            },
            move |plans| {
                if me.serial.get() != n {
                    return;
                }
                me.screen.ready();
                if !ctl.stopped() {
                    me.confirm(plans, mode);
                }
            },
        );
    }

    fn confirm(&self, plans: Vec<Plan>, mode: Mode) {
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        let going = || plans.iter().filter(|p| !p.stays());
        let (n, bytes) = plans
            .iter()
            .map(Plan::total)
            .fold((0, 0), |x, y| (x.0 + y.0, x.1 + y.1));
        if n == 0 {
            return;
        }
        let names = going()
            .map(|p| p.identity.app.name.clone())
            .collect::<Vec<_>>()
            .join(", ");
        let mut more = String::new();
        let run: Vec<&str> = going()
            .flat_map(|p| p.running.iter().map(String::as_str))
            .collect();
        if !run.is_empty() {
            more += &format!(
                "\n\n{} will be asked to quit. Save your work there first.",
                run.join(", ")
            );
        }
        let docs: usize = going().map(Plan::selected_documents).sum();
        if docs > 0 {
            more += &format!(
                "\n\nYour selection includes {} of your own documents.",
                fsutil::count(docs, "folder")
            );
        }
        let lost = going()
            .flat_map(|p| &p.regs)
            .filter(|r| r.selected && !r.step.undoable())
            .count();
        if lost > 0 && mode == Mode::Recoverable {
            more += "\n\nPrivacy permissions and keychain items cannot be put back.";
        }
        let keys = going()
            .flat_map(|p| &p.regs)
            .filter(|r| !r.selected && r.is_keychain())
            .count();
        if keys > 0 {
            more += &format!(
                "\n\n{} will stay, because a password in it could not be put back. Select it in the list to delete it too.",
                fsutil::count(keys, "keychain item")
            );
        }
        // What stays only for want of this permission is best known before, not after.
        let closed = !env().full_disk_access();
        if closed {
            more += "\n\nOwl has no Full Disk Access, so some data of the app may stay. Allow it first for a complete removal.";
        }
        if mode == Mode::Erase {
            flow::confirm_erase(n, bytes, &more, move || me.run(plans.clone(), mode, false));
            return;
        }
        let reset = plans.iter().any(|p| p.reset);
        let title = if reset {
            format!("Reset {names}?")
        } else {
            format!("Uninstall {names}?")
        };
        let text = format!(
            "{}, {}. Files go to the Trash, those that need an administrator to a protected folder. You can undo this in History.{more}",
            fsutil::count(n, "item"),
            human(bytes)
        );
        let mut buttons = vec![if reset { "Reset" } else { "Uninstall" }];
        if closed {
            buttons.push("Allow Full Disk Access…");
        }
        buttons.push("Cancel");
        ask(&title, &text, &buttons, false, move |i| match i {
            0 => me.run(plans.clone(), mode, false),
            1 if closed => super::welcome::show(),
            _ => {}
        });
    }

    fn run(&self, plans: Vec<Plan>, mode: Mode, force: bool) {
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        let ctl = Ctl::default();
        self.screen.change("Removing", Some(&ctl));
        self.serial.set(self.serial.get() + 1);
        let (e, p) = (env(), plans.clone());
        flow::change(
            move || uninstall::run(&e, &p, mode, force, &ctl),
            move |o| me.finished(plans, mode, o),
        );
    }

    fn finished(&self, plans: Vec<Plan>, mode: Mode, o: Outcome) {
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        if !o.still_running.is_empty() {
            self.screen.ready();
            let who = o.still_running.join(" and ");
            let text = "It may be asking you to save something. If you force it to quit, unsaved changes are lost. Nothing has been removed yet.";
            ask(
                &format!("{who} did not quit"),
                text,
                &["Force Quit and Remove", "Cancel"],
                true,
                move |i| {
                    if i == 0 {
                        me.run(plans.clone(), mode, true);
                    }
                },
            );
            return;
        }
        let after = self
            .after
            .borrow()
            .clone()
            .unwrap_or_else(|| Rc::new(|| {}));
        if o.residue.is_empty() || plans.iter().any(|p| p.reset) {
            flow::done(&self.screen, &o.report, mode, after);
            return;
        }
        flow::changed();
        let r = &o.report;
        let clean = o
            .residue
            .iter()
            .all(|(_, r)| r.left.is_empty() && !r.has_non_root_unchecked());
        let gone = o.residue.iter().all(|(_, r)| r.left.is_empty());
        let title = o
            .residue
            .iter()
            .map(|(n, r)| {
                let mut r = r.clone();
                if !r.left.is_empty() {
                    // The list says it. Nobody can do anything about it.
                    r.unchecked.retain(|l| !l.root_only);
                }
                tr(&r.verdict(n))
            })
            .collect::<Vec<_>>()
            .join(" ");
        let mut text = vec![format!(
            "{} {}, {}.",
            if mode == Mode::Erase {
                "Erased"
            } else {
                "Removed"
            },
            fsutil::count(r.done, "item"),
            human(r.bytes)
        )];
        if gone {
            text.push("Owl searched again from scratch to check.".into());
        }
        let left = || o.residue.iter().flat_map(|(_, r)| &r.left);
        if left().any(|l| l.place().is_some()) {
            text.push("The buttons take you to where you can finish the rest.".into());
        }
        if left().any(Left::is_open) {
            text.push("Delete a file only when you are sure you no longer need it.".into());
        }
        let text = text.iter().map(|t| tr(t)).collect::<Vec<_>>().join(" ");
        let many = o.residue.len() > 1;
        let (mut rows, mut closed) = (Vec::new(), Vec::<Row>::new());
        for (n, (app, r)) in o.residue.iter().enumerate() {
            for (x, l) in r.left.iter().chain(&r.unchecked).enumerate() {
                let name = if many {
                    format!("{app}: {}", tr(&l.what))
                } else {
                    l.what.clone()
                };
                let row = left_row(format!("{n}/{x}"), name, l);
                let to = if l.root_only { &mut closed } else { &mut rows };
                to.push(Row {
                    words: !many,
                    ..row
                });
            }
        }
        if !closed.is_empty() {
            let names: Vec<String> = closed.iter().map(|r| tr(&r.title)).collect();
            let tips: Vec<String> = (closed.iter().zip(&names))
                .map(|(r, n)| format!("{n}\n{}", r.tip))
                .collect();
            rows.push(Row {
                sub: format!(
                    "{} {}",
                    tr("There is nothing for you to do."),
                    names.join(", ")
                ),
                tip: tips.join("\n\n"),
                wrap: true,
                icon: Icon::Plain("eye.slash".into()),
                words: true,
                ..Row::new(
                    "closed",
                    format!(
                        "{} that no app can check",
                        fsutil::count(closed.len(), "place")
                    ),
                )
            });
        }
        let list = (!rows.is_empty()).then(|| {
            let l = List::new("What is left", "", &[], true);
            l.set(rows);
            l
        });
        let a = after.clone();
        let mut buttons = vec![main_button("Done", move || a())];
        if !clean && !env().full_disk_access() && app().is_some() {
            buttons.insert(0, button("Allow Full Disk Access…", super::welcome::show));
        }
        if mode == Mode::Recoverable && !r.ids.is_empty() {
            let (s, ids) = (self.screen.clone(), r.ids.clone());
            buttons.insert(
                0,
                button("Undo", move || flow::undo(&s, ids.clone(), after.clone())),
            );
        }
        self.screen.note(Note {
            symbol: if gone {
                "checkmark.circle"
            } else {
                "exclamationmark.triangle"
            },
            tint: Some(if gone {
                NSColor::systemGreenColor()
            } else {
                NSColor::systemOrangeColor()
            }),
            title: &title,
            text: &text,
            buttons,
            list,
        });
    }
}

/// Something that is left. The row says only what matters for the next step, and the rest when the
/// pointer is on it.
fn left_row(key: String, name: String, l: &Left) -> Row {
    let all = format!("{}.\n{}.", tr(l.why.trim_end_matches('.')), tr(&l.action));
    let place = l.place();
    Row {
        sub: if l.root_only {
            all.clone()
        } else if place.is_some() {
            l.action.clone()
        } else if l.is_open() {
            l.why.clone()
        } else {
            all.clone()
        },
        tip: all,
        wrap: true,
        icon: match (&place, &l.path) {
            _ if l.root_only => Icon::Plain("eye.slash".into()),
            (Some((symbol, ..)), _) => Icon::Symbol((*symbol).into()),
            (None, Some(p)) => Icon::File(p.clone()),
            (None, None) => Icon::Warn("exclamationmark.triangle".into()),
        },
        go: place.map(|(_, title, url)| (title, url)),
        path: l.path.clone(),
        reveal: l.is_open(),
        ..Row::new(key, name)
    }
}

/// Two sentences in a row, each translated on its own.
fn two(a: &str, b: &str) -> String {
    format!("{}. {}", tr(a), tr(b))
}

// ---- Install Trace ----

pub struct Trace {
    screen: Rc<Screen>,
    list: List,
    switch: Retained<NSSwitch>,
    state: Retained<NSTextField>,
    start: Retained<NSButton>,
    cancel: Retained<NSButton>,
    me: RefCell<std::rc::Weak<Self>>,
}

impl Trace {
    pub fn new() -> Rc<Self> {
        let list = List::new(
            "Recorded apps",
            "Name",
            &[col("Evidence", 300.0, false)],
            true,
        );
        let slot: Rc<RefCell<std::rc::Weak<Self>>> = Rc::default();
        // SAFETY: plain creation.
        let switch: Retained<NSSwitch> = unsafe { msg_send![NSSwitch::alloc(mtm()), init] };
        switch.setAccessibilityLabel(Some(&ns(&tr("Follow new files all the time"))));
        let s = slot.clone();
        on(&switch, move || {
            if let Some(t) = s.borrow().upgrade() {
                let on = t.switch.state() == NSControlStateValueOn;
                if let Some(a) = app() {
                    a.follow(on);
                }
                t.draw();
            }
        });
        let a = label("Follow new files all the time", Style::Head);
        let b = para(
            "While Owl is open it notes which app creates which file, and catches up on what happened in between.",
            Style::Small,
            640.0,
        );
        let words = column(&[&a, &b], 2.0);
        let sp = spacer();
        let first = row(&[&words, &sp, &switch], 12.0);
        let (s, c) = (slot.clone(), slot.clone());
        let start = button("Record an Installation", move || {
            if let Some(t) = s.borrow().upgrade() {
                t.step();
            }
        });
        let cancel = button("Discard Recording", move || {
            if let Err(e) = crate::trace::cancel(&env()) {
                tell("The recording was not discarded", &e);
            }
            if let Some(t) = c.borrow().upgrade() {
                t.draw();
            }
        });
        let state = label("", Style::Small);
        yields(&state);
        let sp = spacer();
        let second = row(&[&state, &sp, &cancel, &start], 10.0);
        let head = column(&[&first, &second], 14.0);
        head.setEdgeInsets(NSEdgeInsets {
            top: 14.0,
            left: 20.0,
            bottom: 14.0,
            right: 20.0,
        });
        stretch(&first, &head, 20.0);
        stretch(&second, &head, 20.0);
        let screen = Screen::new(Some(&head), &list.scroll, None);
        let p = Rc::new(Self {
            screen,
            list,
            switch,
            state,
            start,
            cancel,
            me: RefCell::default(),
        });
        *slot.borrow_mut() = Rc::downgrade(&p);
        *p.me.borrow_mut() = Rc::downgrade(&p);
        let w = Rc::downgrade(&p);
        p.list.on_menu(move |r| {
            let Some(id) = r.key.strip_prefix("app ").map(str::to_owned) else {
                return vec![];
            };
            let w = w.clone();
            vec![menu_item("Forget This Record", "", move || {
                if let Err(e) = crate::trace::forget(&env(), &id) {
                    tell("The record was kept", &e);
                }
                if let Some(t) = w.upgrade() {
                    t.draw();
                }
            })]
        });
        p
    }

    fn step(&self) {
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        let e = env();
        if crate::trace::pending(&e).is_none() {
            self.screen.wait("Recording what is on the Mac now");
            spawn(
                move || crate::trace::begin(&e).map(|_| ()),
                move |r| {
                    me.screen.ready();
                    me.draw();
                    if let Err(w) = r {
                        tell("The recording did not start", &w);
                    }
                },
            );
            return;
        }
        self.screen.wait("Comparing with the state before");
        spawn(
            move || crate::trace::finish(&e),
            move |r| {
                me.screen.ready();
                me.draw();
                match r {
                    Ok(d) if d.apps.is_empty() => tell(
                        "No new app was found",
                        "The recording goes on. Install the app into the Applications folder, then finish.",
                    ),
                    Ok(d) => {
                        let n = d.apps.iter().map(|a| a.entries.len()).sum::<usize>();
                        let names = d
                            .apps
                            .iter()
                            .map(|a| a.name.clone())
                            .collect::<Vec<_>>()
                            .join(", ");
                        let left = if d.unclaimed.is_empty() {
                            String::new()
                        } else {
                            format!(
                                " {} also appeared, but nothing ties them to the app.",
                                fsutil::count(d.unclaimed.len(), "other item")
                            )
                        };
                        tell(
                            &format!("Recorded {names}"),
                            &format!(
                                "{} belong to it.{left} The uninstaller uses this record.",
                                fsutil::count(n, "item")
                            ),
                        );
                    }
                    Err(w) => tell("The comparison failed", &w),
                }
            },
        );
    }

    fn draw(&self) {
        let e = env();
        let on = crate::settings::Settings::load(&e).trace;
        self.switch.setState(if on {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        let p = crate::trace::pending(&e);
        retitle(
            &self.start,
            if p.is_some() {
                "Finish Recording"
            } else {
                "Record an Installation"
            },
        );
        self.cancel.setHidden(p.is_none());
        set(
            &self.state,
            &p.map_or_else(
                || {
                    "Or record a single installation: start, install the app, open it once, finish."
                        .into()
                },
                |s| {
                    format!(
                        "Recording. Install the app now, open it once, then finish. Started: {}.",
                        when(s.at)
                    )
                },
            ),
        );
        let rows: Vec<Row> = crate::trace::all(&e)
            .into_iter()
            .map(|a| Row {
                sub: a.id.clone(),
                icon: if fsutil::exists(&a.app) {
                    Icon::File(a.app.clone())
                } else {
                    Icon::Symbol("app.dashed".into())
                },
                cols: vec![fsutil::count(a.entries.len(), "item")],
                open: true,
                kids: a
                    .entries
                    .iter()
                    .map(|t| {
                        use crate::trace::How;
                        let how = match t.how {
                            How::Observed => format!("Written by {}", t.by),
                            How::Named => "Named after the app".into(),
                            How::SameSoftware => "Created by the same software".into(),
                            How::Timing => "Appeared during the installation".into(),
                        };
                        Row {
                            icon: Icon::Plain("doc".into()),
                            cols: vec![how],
                            path: Some(t.path.clone()),
                            ..Row::new(format!("{}{}", a.id, t.path.display()), e.pretty(&t.path))
                        }
                    })
                    .collect(),
                ..Row::new(format!("app {}", a.id), a.name.clone())
            })
            .collect();
        if rows.is_empty() {
            self.list.set(vec![Row {
                icon: Icon::Symbol("record.circle".into()),
                sub: "Records let the uninstaller find files that no name or id gives away.".into(),
                words: true,
                ..Row::new("none", "Nothing recorded yet")
            }]);
        } else {
            self.list.set(rows);
        }
    }
}

impl Page for Trace {
    fn view(&self) -> View {
        self.screen.view.clone()
    }
    fn shown(&self) {
        if !self.screen.is_busy() {
            self.draw();
        }
    }
    fn refresh(&self) {
        self.shown();
    }
    fn search(&self, q: &str) {
        self.list.filter(q);
    }
    fn paths(&self) -> Vec<PathBuf> {
        self.list.paths()
    }
}
