//! Optimize: what slows this Mac down, why Owl thinks so, and what helps.
use super::cards;
use super::flow;
use super::kit::*;
use super::screen::{self, Note, Screen};
use super::{Page, app, env};
use crate::fsutil::{self, Ctl};
use crate::health::{self, Facts, Finding, Fix, Go, Level, Outcome, Verdict};
use crate::i18n::tr;
use objc2::rc::Retained;
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// Readings older than this say little about now.
const FRESH: i64 = 600;
/// More choices than these are easier to go through on the page they come from.
const MOST: usize = 8;
const TEXT: f64 = 480.0;

pub struct Health {
    screen: Rc<Screen>,
    col: Retained<NSStackView>,
    text: Retained<NSTextField>,
    again: Retained<NSButton>,
    fix: Retained<NSButton>,
    facts: RefCell<Option<Facts>>,
    /// What can be ticked, and whether it is.
    choices: RefCell<Vec<(Fix, bool)>>,
    at: Cell<i64>,
    me: RefCell<Weak<Self>>,
}

impl Health {
    pub fn new() -> Rc<Self> {
        Rc::new_cyclic(|me: &Weak<Self>| {
            let act = |f: fn(&Self)| {
                let me = me.clone();
                move || {
                    if let Some(p) = me.upgrade() {
                        f(&p);
                    }
                }
            };
            let col = column(&[], 16.0);
            col.setEdgeInsets(NSEdgeInsets {
                top: 18.0,
                left: 20.0,
                bottom: 20.0,
                right: 20.0,
            });
            let text = label("", Style::Body);
            let again = button("Check Again", act(|p| p.check()));
            let fix = button("Optimize", act(|p| p.optimize()));
            prime(&fix);
            let bar = screen::bar(&text, &[&again, &fix]);
            Self {
                screen: Screen::new(None, &scrolling(&col), Some(&bar)),
                col,
                text,
                again,
                fix,
                facts: RefCell::default(),
                choices: RefCell::default(),
                at: Cell::new(0),
                me: RefCell::new(me.clone()),
            }
        })
    }

    fn check(&self) {
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        if self.screen.is_busy() {
            return;
        }
        let ctl = Ctl::default();
        self.screen.work("Checking this Mac", &ctl);
        let e = env();
        spawn_named(
            "optimize",
            move || health::gather(&e, &ctl),
            move |f| me.show(f, None),
        );
    }

    fn optimize(&self) {
        let Some(me) = self.me.borrow().upgrade() else {
            return;
        };
        let fixes: Vec<Fix> = self
            .choices
            .borrow()
            .iter()
            .filter(|c| c.1)
            .map(|c| c.0.clone())
            .collect();
        if fixes.is_empty() || self.screen.is_busy() {
            return;
        }
        let ctl = Ctl::default();
        self.screen.change("Optimizing", Some(&ctl));
        let e = env();
        flow::change(
            move || {
                let o = health::apply(&e, &fixes, &ctl);
                // Measured again, so that the page says what it brought and not what it should.
                (o, health::gather(&e, &ctl))
            },
            move |(o, f)| {
                flow::changed();
                me.show(f, Some(&o));
            },
        );
    }

    fn show(&self, f: Option<Facts>, o: Option<&Outcome>) {
        let Some(f) = f else {
            let me = self.me.borrow().clone();
            let title = match o {
                Some(o) if o.done > 0 => "Stopped before everything was done",
                _ => "The check was stopped",
            };
            self.screen.note(Note {
                symbol: "bolt.heart",
                title,
                text: "Checking takes about ten seconds and changes nothing.",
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
        for s in self.col.arrangedSubviews().iter() {
            s.removeFromSuperview();
        }
        self.choices.borrow_mut().clear();
        if let Some(o) = o {
            let before = self.facts.borrow();
            let gain = before
                .as_ref()
                .map(|b| health::compare(b, &f))
                .unwrap_or_default();
            self.add(&self.result(o, &gain));
        }
        self.head(&v);
        if !v.findings.is_empty() {
            let rows: Vec<_> = v.findings.iter().map(|f| self.finding(f)).collect();
            self.add(&cards::grouped(&rows));
        }
        if !v.fine.is_empty() {
            self.caption("In good order");
            let rows: Vec<_> = v
                .fine
                .iter()
                .map(|f| {
                    let icon = image_view(symbol_sized("checkmark.circle", 15.0).as_deref());
                    icon.setContentTintColor(Some(&NSColor::systemGreenColor()));
                    width(&icon, 24.0);
                    let name = label(f.title, Style::Body);
                    width(&name, 110.0);
                    row(
                        &[
                            &icon,
                            &name,
                            &para(&f.reading, Style::Small, TEXT),
                            &spacer(),
                        ],
                        8.0,
                    )
                })
                .collect();
            self.add(&cards::grouped(&rows));
        }
        if !v.unchecked.is_empty() {
            self.caption("Not checked");
            for u in &v.unchecked {
                let t = para(&fsutil::sentence(u), Style::Small, TEXT + 120.0);
                self.col.addArrangedSubview(&t);
            }
        }
        let t = para(
            "Owl does not empty memory or clear caches as a routine: macOS and your apps would only fill them again, and be slower meanwhile.",
            Style::Small,
            TEXT + 120.0,
        );
        self.col.addArrangedSubview(&t);
        self.at.set(f.at);
        *self.facts.borrow_mut() = Some(f);
        set(
            &self.text,
            "Measured for 10 seconds. Nothing leaves this Mac.",
        );
        self.enable();
        self.screen.ready();
        announce(&v.title());
    }

    fn add(&self, v: &NSView) {
        self.col.addArrangedSubview(v);
        stretch(v, &self.col, 20.0);
    }

    fn caption(&self, s: &str) {
        self.col.addArrangedSubview(&label(s, Style::Head));
    }

    fn head(&self, v: &Verdict) {
        let bad = v.findings.iter().any(|f| f.level == Level::Act);
        let icon = if v.open() > 0 && !bad {
            mark("lightbulb", 30.0)
        } else {
            let (name, tint) = flow::sign(!bad);
            let i = image_view(symbol_sized(name, 30.0).as_deref());
            i.setContentTintColor(Some(&tint));
            i
        };
        let title = label(&v.title(), Style::Title);
        let sub = para(
            if v.open() == 0 {
                "There is nothing to do, and Owl leaves alone what works. If this Mac is slow only now and then, check again at that moment."
            } else {
                "What you feel most comes first. Tick what you want done; nothing happens before you click Optimize."
            },
            Style::Small,
            TEXT + 60.0,
        );
        let words = column(&[&title, &sub], 3.0);
        self.add(&row(&[&icon, &words, &spacer()], 14.0));
    }

    fn finding(&self, f: &Finding) -> Retained<NSStackView> {
        let icon = image_view(symbol_sized(f.symbol, 20.0).as_deref());
        let tint = match f.level {
            Level::Act => NSColor::systemOrangeColor(),
            Level::Look => NSColor::controlAccentColor(),
            Level::Wait => NSColor::secondaryLabelColor(),
        };
        icon.setContentTintColor(Some(&tint));
        width(&icon, 32.0);
        let proof = para(&f.proof, Style::Small, TEXT);
        proof.setTextColor(Some(&NSColor::labelColor()));
        let words = column(
            &[
                &para_head(&f.title),
                &proof,
                &para(&f.advice, Style::Small, TEXT),
            ],
            3.0,
        );
        // What is chosen from the start is always shown: nothing is done that cannot be seen.
        let (shown, more): (Vec<_>, Vec<_>) = f
            .choices
            .iter()
            .enumerate()
            .partition(|(n, c)| *n < MOST || c.on);
        for (_, c) in shown {
            let n = self.choices.borrow().len();
            self.choices.borrow_mut().push((c.fix.clone(), c.on));
            let me = self.me.borrow().clone();
            let tick = checkbox(&c.what, c.on, move |on| {
                if let Some(p) = me.upgrade() {
                    if let Some(c) = p.choices.borrow_mut().get_mut(n) {
                        c.1 = on;
                    }
                    p.enable();
                }
            });
            let detail = label(&c.detail, Style::Small);
            detail.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
            yields(&detail);
            words.addArrangedSubview(&row(&[&tick, &detail], 8.0));
        }
        if !more.is_empty() {
            let t = format!(
                "{} on the page itself",
                fsutil::count(more.len(), "more item")
            );
            words.addArrangedSubview(&label(&t, Style::Small));
        }
        let all = row(&[&icon, &words, &spacer()], 12.0);
        all.setAlignment(NSLayoutAttribute::Top);
        if let Some(g) = f.go.clone() {
            let me = self.me.borrow().clone();
            // The user goes there to change something, so what is shown here is over.
            let old = move || {
                if let Some(p) = me.upgrade() {
                    p.at.set(0);
                }
            };
            let b = match g {
                Go::Page(name, page) => button(name, move || {
                    old();
                    if let Some(a) = app() {
                        a.go(page);
                    }
                }),
                Go::Settings(name, url) => button(name, move || {
                    old();
                    open_url(url);
                }),
                Go::Usage(name, key) => button(name, move || super::mac::show_usage(&key)),
            };
            b.setAccessibilityIdentifier(Some(&ns(&format!("go {}", f.key))));
            all.addArrangedSubview(&b);
        }
        all
    }

    /// What was done and what it brought.
    fn result(&self, o: &Outcome, gain: &[String]) -> Retained<cards::Plate> {
        let (name, tint) = flow::sign(o.failed.is_empty());
        let icon = image_view(symbol_sized(name, 20.0).as_deref());
        icon.setContentTintColor(Some(&tint));
        width(&icon, 32.0);
        let title = if o.done == 0 {
            "Nothing was changed".to_owned()
        } else {
            format!("{} done", fsutil::count(o.done, "change"))
        };
        let words = column(&[&para_head(&title)], 3.0);
        if o.done > 0 {
            for g in gain {
                words.addArrangedSubview(&para(g, Style::Small, TEXT));
            }
        }
        for x in &o.failed {
            let t = para("", Style::Small, TEXT);
            set_name(
                &t,
                &format!("{}: {}", x.what, tr(&fsutil::sentence(&x.why))),
            );
            words.addArrangedSubview(&t);
        }
        let all = row(&[&icon, &words, &spacer()], 12.0);
        all.setAlignment(NSLayoutAttribute::Top);
        if !o.ids.is_empty() {
            let (me, ids) = (self.me.borrow().clone(), o.ids.clone());
            all.addArrangedSubview(&button("Undo", move || {
                if let Some(p) = me.upgrade() {
                    let me = p.me.borrow().clone();
                    flow::undo(
                        &p.screen,
                        ids.clone(),
                        Rc::new(move || {
                            if let Some(p) = me.upgrade() {
                                p.screen.ready();
                                p.check();
                            }
                        }),
                    );
                }
            }));
        }
        cards::grouped(&[all])
    }

    fn enable(&self) {
        let c = self.choices.borrow();
        let on: Vec<&Fix> = c.iter().filter(|c| c.1).map(|c| &c.0).collect();
        // An app that is ticked in two places is quit once.
        let n = (0..on.len())
            .filter(|n| !on[..*n].iter().any(|o| o.same(on[*n])))
            .count();
        self.fix.setHidden(c.is_empty());
        self.fix.setEnabled(n > 0);
        retitle(
            &self.fix,
            &if n == 0 {
                "Optimize".to_owned()
            } else {
                format!("Optimize {}", fsutil::count(n, "Item"))
            },
        );
        self.again.setHidden(false);
    }
}

/// A heading that wraps, since names of apps can be long.
fn para_head(s: &str) -> Retained<NSTextField> {
    let t = para(s, Style::Head, TEXT);
    t.setTextColor(Some(&NSColor::labelColor()));
    t
}

impl Page for Health {
    fn view(&self) -> View {
        self.screen.view.clone()
    }
    fn shown(&self) {
        // A result stays until the user leaves it; an old one says nothing about now.
        let old = self.facts.borrow().is_none() || fsutil::now() - self.at.get() > FRESH;
        if old && self.screen.is_ready() {
            self.check();
        }
    }
    fn refresh(&self) {
        self.check();
    }
    fn stale(&self) {
        self.at.set(0);
    }
    fn close(&self) {
        if !self.screen.is_changing() {
            self.screen.cancel();
        }
    }
}
