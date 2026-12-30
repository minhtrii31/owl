//! Optimize: how this Mac is, what is running, and settings that may suit its user better.
//! What is wrong is named together with what helps; everything else is a suggestion.
use super::cards;
use super::flow;
use super::kit::*;
use super::screen::{self, Note, Screen};
use super::{Page, app, env};
use crate::fsutil::{self, Ctl, count, human};
use crate::health::{self, Facts, Finding, Go, Level, Outcome, Row, Section, Setting, State, Tile};
use crate::i18n::tr;
use crate::monitor;
use crate::startup::{self, Entry};
use crate::sys::apps;
use objc2::rc::Retained;
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};

/// Older readings are renewed when the user comes back to the page. They stay to read meanwhile.
const FRESH: i64 = 120;
/// Readings older than this are not shown again, as after the window was closed for long.
const KEPT: i64 = 1800;
const MARGIN: f64 = 20.0;
const MEASURED: &str = "Measured for a few seconds. Nothing leaves this Mac.";
/// What every row shares, so that all rows line up.
const ICON: f64 = 28.0;
const GAP: f64 = 12.0;

pub struct Health {
    screen: Rc<Screen>,
    col: Retained<NSStackView>,
    /// Whether the user has a result on the page.
    shown: Cell<bool>,
    /// The readings of the settings, by key, to be written anew when the user comes back.
    now: RefCell<Vec<(&'static str, Retained<NSStackView>)>>,
    /// The parts the user opened.
    open: RefCell<BTreeSet<&'static str>>,
    /// The user went to System Settings.
    away: Cell<bool>,
    at: Cell<i64>,
    /// The line at the bottom.
    text: Retained<NSTextField>,
    again: Retained<NSButton>,
    /// What the page shows, and what was removed just before.
    facts: RefCell<Option<Facts>>,
    outcome: RefCell<Option<Outcome>>,
    /// The check that runs now. It goes on when the user looks at another page.
    check: RefCell<Option<Ctl>>,
    /// Counts the checks. What an ended one found is not shown any more.
    turn: Cell<u64>,
    /// Something was changed while the check ran, so it may have read what was there before.
    outdated: Cell<bool>,
    /// Waits for what is known before a check is complete.
    peek: RefCell<Option<Retained<NSTimer>>>,
    me: RefCell<Weak<Self>>,
}

thread_local! {
    /// The last complete result. It outlives the window.
    static LAST: RefCell<Option<Facts>> = const { RefCell::new(None) };
}

impl Health {
    pub fn new() -> Rc<Self> {
        Rc::new_cyclic(|me: &Weak<Self>| {
            let col = column(&[], 10.0);
            col.setEdgeInsets(NSEdgeInsets {
                top: 18.0,
                left: MARGIN,
                bottom: MARGIN,
                right: MARGIN,
            });
            let text = label(MEASURED, Style::Body);
            let m = me.clone();
            let again = button("Check Again", move || {
                if let Some(p) = m.upgrade() {
                    p.refresh();
                }
            });
            let bar = screen::bar(&text, &[&again]);
            Self {
                screen: Screen::new(None, &scrolling(&col), Some(&bar)),
                col,
                shown: Cell::new(false),
                now: RefCell::default(),
                open: RefCell::default(),
                away: Cell::new(false),
                at: Cell::new(0),
                text,
                again,
                facts: RefCell::default(),
                outcome: RefCell::default(),
                check: RefCell::default(),
                turn: Cell::new(0),
                outdated: Cell::new(false),
                peek: RefCell::default(),
                me: RefCell::new(me.clone()),
            }
        })
    }

    /// Measures. A result on the page stays there to read until the new one is complete. Without
    /// one, the page shows every part as soon as it is known.
    fn check(&self) {
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        if self.check.borrow().is_some() || self.screen.is_busy() {
            return;
        }
        let ctl = Ctl::default();
        let turn = self.turn.get() + 1;
        self.turn.set(turn);
        self.outdated.set(false);
        *self.check.borrow_mut() = Some(ctl.clone());
        self.again.setEnabled(false);
        let known: Arc<Mutex<Option<Facts>>> = Arc::default();
        if self.shown.get() && self.screen.is_ready() {
            set(&self.text, "Checking again");
        } else {
            self.screen.work("Checking this Mac", &ctl);
            let (p, known) = (self.me.borrow().clone(), known.clone());
            let t = timer(0.05, true, move || {
                let f = known.lock().ok().and_then(|mut f| f.take());
                if let (Some(p), Some(f)) = (p.upgrade(), f) {
                    p.show(Some(f));
                }
            });
            *self.peek.borrow_mut() = Some(t);
        }
        let e = env();
        let started = spawn_named(
            "optimize",
            move || {
                measure(&e, &ctl, &|f| {
                    if let Ok(mut k) = known.lock() {
                        *k = Some(f);
                    }
                })
            },
            move |f| {
                if me.turn.get() == turn {
                    me.end();
                    me.show(f);
                    if me.outdated.take() {
                        me.stale();
                    }
                }
            },
        );
        if !started {
            self.end();
            if !self.shown.get() {
                self.show(None);
            }
        }
    }

    /// Ends the check that runs, if there is one.
    fn end(&self) {
        self.turn.set(self.turn.get() + 1);
        if let Some(t) = self.peek.take() {
            t.invalidate();
        }
        if let Some(c) = self.check.take() {
            c.stop();
        }
        self.again.setEnabled(true);
        set(&self.text, MEASURED);
    }

    /// Removes startup items whose program is gone.
    fn remove(&self, items: Vec<Entry>) {
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        if self.screen.is_busy() {
            return;
        }
        self.end();
        let ctl = Ctl::default();
        self.screen.change("Removing", Some(&ctl));
        let e = env();
        flow::change(
            move || {
                let o = health::apply(&e, &items, &ctl);
                (o, startup::list_checked(&e).0)
            },
            move |(o, all)| {
                flow::changed();
                *me.outcome.borrow_mut() = Some(o);
                me.restart(all);
            },
        );
    }

    /// Only what starts by itself has changed, so nothing else has to be measured for it.
    fn restart(&self, all: Vec<Entry>) {
        let f = self.facts.borrow().clone();
        let Some(f) = f else { return self.check() };
        let more = f.partial;
        self.show(Some(Facts { startup: all, ..f }));
        if more {
            self.check();
        }
    }

    fn show(&self, f: Option<Facts>) {
        let Some(f) = f else {
            let me = self.me.borrow().clone();
            self.screen.note(Note {
                symbol: "bolt.heart",
                title: "The check was stopped",
                text: "Checking takes a few seconds and changes nothing.",
                buttons: vec![main_button("Check", move || {
                    if let Some(p) = me.upgrade() {
                        p.check();
                    }
                })],
                ..Default::default()
            });
            return;
        };
        let v = health::judge(&f);
        self.now.borrow_mut().clear();
        for s in self.col.arrangedSubviews().iter() {
            s.removeFromSuperview();
        }
        if let Some(o) = &*self.outcome.borrow() {
            self.add(&cards::grouped(&[self.result(o)]), 18.0);
        }
        self.head(&v);
        self.add(&tiles(&v.tiles), 22.0);
        if !v.findings.is_empty() {
            let rows: Vec<_> = v.findings.iter().map(|f| self.finding(f)).collect();
            self.add(&cards::grouped(&rows), 22.0);
        }

        let (rows, more) = health::running(&f);
        if !rows.is_empty() {
            let sum = health::summary(&rows, more);
            let mut rows: Vec<_> = rows.into_iter().map(running).collect();
            if more > 0 {
                rows.push(line_up(
                    None,
                    &format!("{} running", count(more, "more app")),
                    "They use little, and are all in Processes.",
                    Some(&[]),
                    &[&self.go(&Go::Page("Show Processes", "processes"), "processes")],
                ));
            }
            self.fold("square.stack.3d.up", "Running now", &sum, &rows);
        } else if f.partial {
            // Keeps the place, so that nothing below it moves when the list is there.
            let r = line_up(
                Some(&mark("square.stack.3d.up", 18.0)),
                "Running now",
                "Measuring for a few seconds",
                None,
                &[],
            );
            self.add(&cards::boxed(&r), 10.0);
        }

        let laptop = f.battery.is_some();
        for (part, symbol, title) in [
            (
                Section::Battery,
                if laptop {
                    "battery.100percent"
                } else {
                    "powerplug"
                },
                if laptop { "Battery" } else { "Energy" },
            ),
            (Section::Display, "display", "Display"),
        ] {
            let all: Vec<_> = f.settings.iter().filter(|x| x.section == part).collect();
            if !all.is_empty() {
                let names: Vec<_> = all.iter().map(|s| s.title).collect();
                let rows: Vec<_> = all.iter().map(|x| self.setting(x)).collect();
                self.fold(symbol, title, &names.join("  ·  "), &rows);
            }
        }

        let room = f
            .disk
            .as_ref()
            .map(|d| format!("{} available", human(d.available)));
        let starts = count(health::starting(&f), "program");
        let mut sum: Vec<String> = room.iter().cloned().collect();
        sum.push(format!("Starting by themselves: {starts}"));
        let page = |name, page| self.go(&Go::Page(name, page), page);
        self.fold(
            "internaldrive",
            "Disk and startup",
            &sum.join("  ·  "),
            &[
                line_up(
                    Some(&mark("chart.pie", 18.0)),
                    "What takes up space",
                    "See which folders and files are the largest.",
                    Some(&room.into_iter().collect::<Vec<_>>()),
                    &[&page("Show Disk", "disk")],
                ),
                line_up(
                    Some(&mark("sparkles", 18.0)),
                    "Caches, logs and other files that can go",
                    "Clearing them makes room, but does not make the Mac faster. Nothing goes before you choose it.",
                    Some(&[]),
                    &[&page("Show Clean", "clean")],
                ),
                line_up(
                    Some(&mark("power", 18.0)),
                    "What starts by itself",
                    "You can turn off what does not have to run all the time.",
                    Some(&[starts]),
                    &[&page("Show Startup", "startup")],
                ),
            ],
        );

        if !v.unchecked.is_empty() {
            let all: Vec<_> = v.unchecked.iter().map(|u| fsutil::sentence(u)).collect();
            let icon = image_view(symbol_sized("questionmark.circle", 18.0).as_deref());
            icon.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
            let r = line_up(Some(&icon), "Not checked", &all.join("\n"), None, &[]);
            self.add(&cards::boxed(&r), 10.0);
        }
        self.at.set(f.at);
        self.shown.set(true);
        self.screen.ready();
        if f.partial {
            set(&self.text, "Still measuring what is running");
        } else {
            LAST.set(Some(f.clone()));
            if self.screen.view.window().is_some() {
                announce(&v.title());
            }
        }
        *self.facts.borrow_mut() = Some(f);
    }

    /// Adds something as wide as the page, with room below it.
    fn add(&self, v: &NSView, below: f64) {
        self.col.addArrangedSubview(v);
        stretch(v, &self.col, MARGIN);
        self.col.setCustomSpacing_afterView(below, v);
    }

    /// One line about a part of the page. The rest of it opens below when the line is pressed, and
    /// is as the user left it after another check.
    fn fold(&self, symbol: &str, title: &'static str, about: &str, rows: &[Retained<NSStackView>]) {
        let arrow = image_view(None);
        width(&arrow, 16.0);
        let head = line_up(Some(&mark(symbol, 18.0)), title, about, None, &[]);
        head.addArrangedSubview(&arrow);
        // The entries stand below the title, one step in, and quieter than it.
        let titles: Vec<String> = rows.iter().filter_map(|r| subdue(r)).collect();
        let entries = NSView::new(mtm());
        fill(&cards::lined(rows), &entries, [0.0, ICON + GAP, 0.0, 0.0]);
        let rest = column(&[], 12.0);
        for v in [&*line() as &NSView, &entries] {
            rest.addArrangedSubview(v);
            stretch(v, &rest, 0.0);
        }
        // A line that only names the entries has nothing to add once they are there.
        let summary = part_of(&head, 1).filter(|_| {
            tr(about)
                .split("  ·  ")
                .all(|t| titles.iter().any(|x| x == t))
        });
        let all = column(&[&head, &rest], 12.0);
        stretch(&head, &all, 0.0);
        stretch(&rest, &all, 0.0);
        let set = {
            let rest = rest.clone();
            move |b: &NSButton, open: bool| {
                rest.setHidden(!open);
                if let Some(s) = &summary {
                    s.setHidden(open);
                }
                arrow.setContentTintColor(Some(&*if open {
                    NSColor::controlAccentColor()
                } else {
                    NSColor::secondaryLabelColor()
                }));
                let name = if open { "chevron.up" } else { "chevron.down" };
                arrow.setImage(symbol_sized(name, 12.0).as_deref());
                b.setAccessibilityExpanded(open);
                hint(b, if open { "Show less" } else { "Show more" });
            }
        };
        // All of the line can be pressed, not only the arrow.
        let own: Rc<RefCell<Option<objc2::rc::Weak<NSButton>>>> = Rc::default();
        let (me, this, change) = (self.me.borrow().clone(), own.clone(), set.clone());
        let b = button("", move || {
            let (Some(p), Some(b)) = (
                me.upgrade(),
                this.borrow().as_ref().and_then(objc2::rc::Weak::load),
            ) else {
                return;
            };
            let open = {
                let mut all = p.open.borrow_mut();
                let open = !all.remove(title);
                if open {
                    all.insert(title);
                }
                open
            };
            change(&b, open);
        });
        *own.borrow_mut() = Some(objc2::rc::Weak::from_retained(&b));
        b.setTransparent(true);
        b.setAccessibilityLabel(Some(&ns(&format!("{}, {}", tr(title), tr(about)))));
        b.setAccessibilityIdentifier(Some(&ns(&format!("fold {title}"))));
        fill(&b, &head, [0.0; 4]);
        set(&b, self.open.borrow().contains(title));
        self.add(&cards::boxed(&all), 10.0);
    }

    fn head(&self, v: &health::Verdict) {
        let bad = v.findings.iter().any(|f| f.level == Level::Act);
        let icon = if !v.findings.is_empty() && !bad {
            mark("lightbulb", 28.0)
        } else if v.partial && !bad {
            mark("bolt.heart", 28.0)
        } else {
            let (name, tint) = flow::sign(!bad);
            let i = image_view(symbol_sized(name, 28.0).as_deref());
            i.setContentTintColor(Some(&tint));
            i
        };
        let sub = if v.partial {
            "Still measuring what is running. You can read the rest already."
        } else if v.findings.is_empty() {
            "Press a line to see more. Change only what suits you."
        } else {
            "What helps stands right below. The rest is only a suggestion."
        };
        let words = column(
            &[&label(&v.title(), Style::Title), &label(sub, Style::Small)],
            3.0,
        );
        self.add(&row(&[&icon, &words, &spacer()], 14.0), 14.0);
    }

    fn finding(&self, f: &Finding) -> Retained<NSStackView> {
        let icon = image_view(symbol_sized(f.symbol, 18.0).as_deref());
        let tint = match f.level {
            Level::Act => NSColor::systemOrangeColor(),
            Level::Look => NSColor::controlAccentColor(),
        };
        icon.setContentTintColor(Some(&tint));
        let mut controls = Vec::new();
        if !f.remove.is_empty() {
            let (me, items) = (self.me.borrow().clone(), f.remove.clone());
            let b = button("Remove", move || {
                if let Some(p) = me.upgrade() {
                    p.remove(items.clone());
                }
            });
            b.setAccessibilityIdentifier(Some(&ns(&format!("remove {}", f.key))));
            controls.push(b);
        } else if let Some(g) = &f.go {
            controls.push(self.go(g, f.key));
        }
        let controls: Vec<&NSView> = controls.iter().map(|b| &***b as &NSView).collect();
        let words = format!("{}\n{}", f.proof, f.advice);
        line_up(Some(&icon), &f.title, &words, None, &controls)
    }

    fn setting(&self, s: &Setting) -> Retained<NSStackView> {
        let r = line_up(
            Some(&mark(
                match s.key {
                    "lowpower" => "leaf",
                    "limit" => "battery.75percent",
                    "charging" => "bolt",
                    "wake" => "network",
                    "display" => "moon",
                    "saver" => "photo",
                    "brightness" => "sun.max",
                    _ => "sun.min",
                },
                18.0,
            )),
            s.title,
            s.about,
            Some(&s.now),
            &[&self.go(&Go::Settings("Open Settings", s.url), s.key)],
        );
        if let Some(c) = r
            .arrangedSubviews()
            .iter()
            .nth(2)
            .and_then(|v| v.downcast::<NSStackView>().ok())
        {
            self.now.borrow_mut().push((s.key, c));
        }
        r
    }

    fn go(&self, g: &Go, id: &str) -> Retained<NSButton> {
        let me = self.me.borrow().clone();
        let b = match *g {
            Go::Page(name, page) => button(name, move || {
                // The user goes there to change something, so what is shown here is over.
                if let Some(p) = me.upgrade() {
                    p.at.set(0);
                }
                if let Some(a) = app() {
                    a.go(page);
                }
            }),
            Go::Settings(name, url) => {
                let me = self.me.borrow().clone();
                button(name, move || {
                    if let Some(p) = me.upgrade() {
                        p.away.set(true);
                    }
                    open_url(url);
                })
            }
        };
        small(&b, 114.0);
        b.setAccessibilityIdentifier(Some(&ns(&format!("go {id}"))));
        b
    }

    /// What was removed, with the way back.
    fn result(&self, o: &Outcome) -> Retained<NSStackView> {
        let (name, tint) = flow::sign(o.failed.is_empty());
        let icon = image_view(symbol_sized(name, 18.0).as_deref());
        icon.setContentTintColor(Some(&tint));
        let title = if o.done == 0 {
            "Nothing was changed".to_owned()
        } else {
            format!("{} removed", count(o.done, "startup item"))
        };
        let words: Vec<String> = o
            .failed
            .iter()
            .map(|x| format!("{}: {}", x.what, tr(&fsutil::sentence(&x.why))))
            .collect();
        let undo = (!o.ids.is_empty()).then(|| {
            let (me, ids) = (self.me.borrow().clone(), o.ids.clone());
            button("Undo", move || {
                if let Some(p) = me.upgrade() {
                    let me = p.me.borrow().clone();
                    flow::undo(
                        &p.screen,
                        ids.clone(),
                        Rc::new(move || {
                            let Some(p) = me.upgrade() else { return };
                            p.end();
                            p.outcome.take();
                            let e = env();
                            spawn(
                                move || startup::list_checked(&e).0,
                                move |all| p.restart(all),
                            );
                        }),
                    );
                }
            })
        });
        let undo: Vec<&NSView> = undo.iter().map(|b| &***b as &NSView).collect();
        line_up(Some(&icon), &title, &words.join("\n"), None, &undo)
    }
}

fn measure(e: &crate::env::Env, ctl: &Ctl, early: &dyn Fn(Facts)) -> Option<Facts> {
    // Made-up readings, for looking at the page without this Mac's own.
    #[cfg(debug_assertions)]
    if !e.live {
        let f = match std::env::var("OWL_SAMPLE").as_deref() {
            Ok("well") => Some(health::sample::well()),
            Ok("ill") => Some(health::sample::ill()),
            _ => None,
        };
        if let Some(f) = f {
            // Seconds a check takes, to look at the page meanwhile.
            let slow = std::env::var("OWL_SLOW").ok().and_then(|s| s.parse().ok());
            if let Some(s) = slow {
                early(Facts {
                    partial: true,
                    cpu: None,
                    programs: vec![],
                    ..f.clone()
                });
                std::thread::sleep(std::time::Duration::from_secs_f64(s));
            }
            return (!ctl.stopped()).then_some(f);
        }
    }
    health::gather_with(e, ctl, early)
}

/// Writes the readings of a row, one below the other.
fn tell_now(col: &NSStackView, values: &[String]) {
    for v in col.arrangedSubviews().iter() {
        v.removeFromSuperview();
    }
    for v in values {
        let t = label(v, Style::Small);
        t.setAlignment(NSTextAlignment::Right);
        col.addArrangedSubview(&t);
    }
}

/// One row: icon, name with lines about it, reading, and controls, each in its own column.
/// A list that has no readings at all leaves their column out.
fn line_up(
    icon: Option<&NSImageView>,
    name: &str,
    about: &str,
    values: Option<&[String]>,
    controls: &[&NSView],
) -> Retained<NSStackView> {
    let blank;
    let icon: &NSView = match icon {
        Some(i) => i,
        None => {
            blank = NSView::new(mtm());
            &blank
        }
    };
    width(icon, ICON);
    let words = column(&[], 2.0);
    words.setHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
    let lines = about.split('\n').map(|s| (s, Style::Small));
    for (s, style) in std::iter::once((name, Style::Head)).chain(lines) {
        if s.is_empty() {
            continue;
        }
        let t = para(s, style, 0.0);
        if style == Style::Head {
            t.setTextColor(Some(&NSColor::labelColor()));
        } else {
            t.setAccessibilityIdentifier(Some(&ns("about")));
        }
        t.setContentCompressionResistancePriority_forOrientation(
            1.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        t.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
        words.addArrangedSubview(&t);
        stretch(&t, &words, 0.0);
    }
    let buttons = row(&[], 8.0);
    for c in controls {
        buttons.addArrangedSubview(c);
    }
    buttons
        .setContentHuggingPriority_forOrientation(900.0, NSLayoutConstraintOrientation::Horizontal);
    let all = row(&[icon, &words], GAP);
    all.setDistribution(NSStackViewDistribution::Fill);
    if let Some(values) = values {
        let now = column(&[], 1.0);
        now.setAlignment(NSLayoutAttribute::Trailing);
        tell_now(&now, values);
        now.setHuggingPriority_forOrientation(999.0, NSLayoutConstraintOrientation::Horizontal);
        all.addArrangedSubview(&now);
    }
    // Without controls the readings move up to the edge.
    if !controls.is_empty() {
        all.addArrangedSubview(&buttons);
    }
    all
}

/// One of the lines of words in a row.
fn part_of(r: &NSStackView, n: usize) -> Option<Retained<NSTextField>> {
    let words = r.arrangedSubviews().iter().nth(1)?;
    let words = words.downcast::<NSStackView>().ok()?;
    let t = words.arrangedSubviews().iter().nth(n)?;
    t.downcast::<NSTextField>().ok()
}

/// Makes a row an entry of the group above it, and returns its title.
fn subdue(r: &NSStackView) -> Option<String> {
    let icon = r.arrangedSubviews().firstObject();
    if let Some(i) = icon.and_then(|i| i.downcast::<NSImageView>().ok())
        && i.image().is_some_and(|i| i.isTemplate())
    {
        // SAFETY: an AppKit constant.
        let small = unsafe {
            NSImageSymbolConfiguration::configurationWithPointSize_weight(14.0, NSFontWeightRegular)
        };
        i.setSymbolConfiguration(Some(&small));
        i.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
    }
    let title = part_of(r, 0)?;
    title.setFont(Some(&font(Style::Body)));
    Some(title.stringValue().to_string())
}

/// A button in a list: compact, and as wide as the others of its kind.
fn small(b: &NSButton, least: f64) {
    b.setControlSize(NSControlSize::Small);
    activate(&[b
        .widthAnchor()
        .constraintGreaterThanOrEqualToConstant(least)]);
}

/// The state of the Mac, one box for each part.
fn tiles(v: &[Tile]) -> Retained<NSStackView> {
    let all = row(&[], 10.0);
    all.setDistribution(NSStackViewDistribution::FillEqually);
    all.setAlignment(NSLayoutAttribute::Top);
    // Five of them leave little room for their words in the smallest window.
    let (points, side) = if v.len() > 4 {
        (14.0, 12.0)
    } else {
        (17.0, 14.0)
    };
    for t in v {
        let icon = image_view(symbol_sized(t.symbol, 12.0).as_deref());
        icon.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
        let word = label(t.word, Style::Title);
        // SAFETY: an AppKit constant.
        let bold = unsafe { NSFontWeightSemibold };
        word.setFont(Some(&NSFont::systemFontOfSize_weight(points, bold)));
        let tint = match t.state {
            State::Normal => NSColor::labelColor(),
            State::Trouble => NSColor::systemOrangeColor(),
            State::Unknown => NSColor::secondaryLabelColor(),
        };
        word.setTextColor(Some(&tint));
        let reading = para(&t.reading, Style::Small, 0.0);
        let words = column(
            &[
                &row(&[&icon, &label(t.title, Style::Small)], 5.0),
                &word,
                &reading,
            ],
            3.0,
        );
        for l in [&word, &reading] {
            l.setContentCompressionResistancePriority_forOrientation(
                1.0,
                NSLayoutConstraintOrientation::Horizontal,
            );
            stretch(l, &words, 0.0);
        }
        let p = cards::plate(false);
        fill(&words, &p, [12.0, side, 12.0, side]);
        all.addArrangedSubview(&p);
        if let Some(first) = all.arrangedSubviews().firstObject() {
            activate(&[
                p.widthAnchor()
                    .constraintEqualToAnchor(&first.widthAnchor()),
                p.heightAnchor()
                    .constraintEqualToAnchor(&first.heightAnchor()),
            ]);
        }
    }
    all
}

/// A program that is running. What the user may be waiting for has no button to quit it.
fn running(r: Row) -> Retained<NSStackView> {
    let part = |name: &str, p: f64| {
        if p < 1.0 {
            format!("{name} under 1%")
        } else {
            format!("{name} {p:.0}%")
        }
    };
    let mut now = vec![part("Processor", r.cpu)];
    now.extend(r.gpu.map(|g| part("Graphics", g)));
    let icon = match &r.app {
        Some(a) => image_view(Some(&file_icon(a, ICON))),
        None => mark(
            if r.name == "macOS" {
                "apple.logo"
            } else {
                "terminal"
            },
            18.0,
        ),
    };
    let group = Rc::new(r.group);
    let mut controls = Vec::new();
    // Filled in once the row exists, since its controls write into it.
    let about: Rc<RefCell<Option<Retained<NSTextField>>>> = Rc::default();
    let say = |about: &Rc<RefCell<Option<Retained<NSTextField>>>>| {
        let about = about.clone();
        move |s: &str| {
            if let Some(t) = &*about.borrow() {
                set(t, s);
            }
            announce(s);
        }
    };
    if r.hide {
        let hidden = Rc::new(Cell::new(r.hidden));
        let (g, say) = (group.clone(), Rc::new(say(&about)));
        let me: Rc<RefCell<Option<Retained<NSButton>>>> = Rc::default();
        let own = me.clone();
        let b = button(if r.hidden { "Show" } else { "Hide" }, move || {
            if !env().live {
                return;
            }
            let to = !hidden.get();
            let find = {
                let g = g.clone();
                move || {
                    apps::open()
                        .into_iter()
                        .find(|o| o.regular && g.procs.iter().any(|p| p.pid == o.pid))
                }
            };
            if let Some(o) = find() {
                apps::hide(o.pid, to);
            }
            let (hidden, own, say) = (hidden.clone(), own.clone(), say.clone());
            later(0.5, move || {
                if find().is_none_or(|o| o.hidden != to) {
                    say("macOS did not do it. The app may have quit already");
                    return;
                }
                hidden.set(to);
                if let Some(b) = &*own.borrow() {
                    retitle(b, if to { "Show" } else { "Hide" });
                }
                say(if to {
                    "Hidden. It goes on running, and you find it in the Dock"
                } else {
                    "Its windows are back"
                });
            });
        });
        hint(&b, "Hides its windows. The app goes on running.");
        b.setAccessibilityIdentifier(Some(&ns(&format!("hide {}", r.name))));
        *me.borrow_mut() = Some(b.clone());
        controls.push(b);
    }
    if r.quit {
        let (g, say) = (group.clone(), Rc::new(say(&about)));
        let me: Rc<RefCell<Option<Retained<NSButton>>>> = Rc::default();
        let (own, others) = (me.clone(), controls.clone());
        let b = button("Quit", move || {
            let (e, g, say) = (env(), (*g).clone(), say.clone());
            let all: Vec<_> = own.borrow().iter().cloned().chain(others.clone()).collect();
            all.iter().for_each(|b| b.setEnabled(false));
            say("Asked it to quit…");
            spawn(
                move || monitor::end(&e, &g, false),
                move |r| match r {
                    Ok(()) => {
                        // The buttons and the readings go, and so does their place.
                        // SAFETY: the views that hold the button.
                        let row = all
                            .first()
                            .and_then(|b| unsafe { b.superview()?.superview() });
                        if let Some(r) = row.and_then(|r| r.downcast::<NSStackView>().ok()) {
                            r.arrangedSubviews()
                                .iter()
                                .skip(2)
                                .for_each(|v| v.setHidden(true));
                        }
                        say("It has quit. You can open it again at any time");
                    }
                    Err(why) => {
                        all.iter().for_each(|b| b.setEnabled(true));
                        say(&why);
                    }
                },
            );
        });
        hint(
            &b,
            "Asks the app to quit, as from its own menu. It can still ask you to save.",
        );
        b.setAccessibilityIdentifier(Some(&ns(&format!("quit {}", r.name))));
        *me.borrow_mut() = Some(b.clone());
        controls.push(b);
    }
    for b in &controls {
        small(b, 58.0);
    }
    let shown: Vec<&NSView> = controls.iter().map(|b| &***b as &NSView).collect();
    let all = line_up(Some(&icon), "", &r.note, Some(&now), &shown);
    // The name of an app is shown as it is, never translated.
    if let Some(words) = all
        .arrangedSubviews()
        .iter()
        .nth(1)
        .and_then(|v| v.downcast::<NSStackView>().ok())
    {
        let name = label("", Style::Head);
        set_name(&name, &r.name);
        yields(&name);
        words.insertArrangedSubview_atIndex(&name, 0);
        *about.borrow_mut() = words
            .arrangedSubviews()
            .iter()
            .nth(1)
            .and_then(|v| v.downcast::<NSTextField>().ok());
    }
    all
}

impl Page for Health {
    fn view(&self) -> View {
        self.screen.view.clone()
    }
    fn shown(&self) {
        if self.check.borrow().is_some() || !self.screen.is_ready() {
            return;
        }
        if !self.shown.get() {
            let last = LAST.with_borrow(|l| {
                (l.as_ref())
                    .filter(|l| fsutil::now() - l.at < KEPT)
                    .cloned()
            });
            if let Some(f) = last {
                self.show(Some(f));
            }
        }
        if !self.shown.get() || fsutil::now() - self.at.get() > FRESH {
            self.outcome.take();
            self.check();
        }
    }
    fn returned(&self) {
        if !self.away.replace(false) {
            return;
        }
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        let e = env();
        spawn(
            move || health::read_settings(&e),
            move |v| {
                for (key, col) in &*me.now.borrow() {
                    if let Some(s) = v.iter().find(|s| s.key == *key) {
                        tell_now(col, &s.now);
                    }
                }
            },
        );
    }
    fn refresh(&self) {
        self.outcome.take();
        self.check();
    }
    fn stale(&self) {
        self.at.set(0);
        LAST.take();
        self.outdated.set(self.check.borrow().is_some());
    }
    fn close(&self) {
        self.end();
        if !self.screen.is_changing() {
            self.screen.cancel();
        }
    }
}
