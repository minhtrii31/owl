//! Removing things: the button that says how much, the questions, and the result.
use super::kit::*;
use super::outline::{Icon, List, Row};
use super::screen::{Note, Screen};
use super::{app, env};
use crate::fsutil::{self, Ctl, human};
use crate::i18n::tr;
use crate::item::Item;
use crate::journal::Mode;
use crate::ops::{self, Failure, Report};
use objc2::rc::Retained;
use objc2_app_kit::*;
use std::rc::Rc;

/// "Remove 14 Items", with "Erase Completely" in the menu next to it. Away while nothing is chosen,
/// so the glass around it is only as wide as what can be done.
pub struct RemoveButton {
    pub view: Retained<NSButton>,
    pub more: Retained<NSPopUpButton>,
    plain: Retained<NSButton>,
}

impl RemoveButton {
    pub fn new(f: impl Fn(Mode) + 'static) -> Self {
        let f = Rc::new(f);
        let (g, h) = (f.clone(), f.clone());
        let view = button("Remove", move || f(Mode::Recoverable));
        let plain = button("Erase", move || h(Mode::Erase));
        prime(&view);
        prime(&plain);
        plain.setHidden(true);
        let more = NSPopUpButton::new(mtm());
        more.setPullsDown(true);
        more.setBorderShape(NSControlBorderShape::Circle);
        // The first entry of a pull-down menu is what the button itself shows.
        let face = menu_item("", "", || {});
        face.setImage(symbol("ellipsis").as_deref());
        let erase = menu_item("Erase Completely…", "", move || g(Mode::Erase));
        more.setMenu(Some(&menu(&[face, erase])));
        if let Some(c) = more
            .cell()
            .and_then(|c| c.downcast::<NSPopUpButtonCell>().ok())
        {
            c.setArrowPosition(NSPopUpArrowPosition::NoArrow);
        }
        more.setImagePosition(NSCellImagePosition::ImageOnly);
        hint(&more, "More ways to remove");
        more.setAccessibilityLabel(Some(&ns(&tr("More ways to remove"))));
        more.setAccessibilityIdentifier(Some(&ns("Remove more")));
        Self { view, more, plain }
    }

    pub fn views(&self) -> [&NSView; 3] {
        [&self.more, &self.view, &self.plain]
    }

    pub fn show(&self, n: usize, bytes: u64, only_erase: bool) {
        let what = match (n, bytes) {
            (0, _) => String::new(),
            (_, 0) => format!(" {}", fsutil::count(n, "Item")),
            _ => format!(" {}, {}", fsutil::count(n, "Item"), human(bytes)),
        };
        retitle(&self.view, &format!("Remove{what}"));
        retitle(&self.plain, &format!("Erase{what}…"));
        self.enable(n > 0, only_erase);
    }

    /// Shows only what can be done now.
    pub fn enable(&self, any: bool, only_erase: bool) {
        let on = [any && !only_erase, any && !only_erase, any && only_erase];
        let all: [Retained<NSView>; 3] = self.views().map(retain);
        self.view.setEnabled(on[0]);
        self.more.setEnabled(on[1]);
        self.plain.setEnabled(on[2]);
        if all.iter().zip(on).any(|(v, on)| v.isHidden() == on) {
            let glass = self.view.window().and_then(|w| w.contentView());
            animate(0.38, move || {
                all.iter().zip(on).for_each(|(v, on)| v.setHidden(!on));
                if let Some(g) = &glass {
                    g.layoutSubtreeIfNeeded();
                }
            });
        }
    }
}

pub fn failures(l: &[Failure]) -> Option<List> {
    problems("Not removed", l)
}

fn problems(title: &str, l: &[Failure]) -> Option<List> {
    (!l.is_empty()).then(|| {
        let v = List::new(title, "", &[], true);
        v.set(
            l.iter()
                .enumerate()
                .map(|(n, f)| Row {
                    icon: Icon::Warn("exclamationmark.triangle".into()),
                    sub: f.why.clone(),
                    ..Row::new(format!("{n}"), f.what.clone())
                })
                .collect(),
        );
        v
    })
}

pub fn confirm_erase(n: usize, bytes: u64, more: &str, go: impl Fn() + 'static) {
    let what = format!("{}, {}", fsutil::count(n, "Item"), human(bytes));
    let text = format!(
        "The files are deleted at once. They do not go to the Trash, and you cannot undo this.{more}"
    );
    ask(
        &format!("Erase {} for good?", fsutil::count(n, "item")),
        &text,
        &[&format!("Erase {what}"), "Cancel"],
        true,
        move |i| {
            if i == 0 {
                go();
            }
        },
    );
}

/// Looks at items once more just before they go. Returns what may go and what may not.
pub type Vet = std::sync::Arc<dyn Fn(Vec<Item>) -> (Vec<Item>, Vec<Failure>) + Send + Sync>;

pub struct Job {
    pub title: String,
    pub kind: &'static str,
    pub items: Vec<Item>,
    pub vet: Option<Vet>,
    pub keep_groups: Vec<crate::disk::Dupes>,
}

/// Removes items picked on a page, asking first when it is final.
pub fn remove(s: &Rc<Screen>, job: Job, mode: Mode, after: Rc<dyn Fn()>) {
    let (n, bytes) = crate::item::total(&job.items);
    if n == 0 {
        return;
    }
    let s = s.clone();
    let job = Rc::new(job);
    let go = move || {
        let ctl = Ctl::default();
        s.change(
            &format!(
                "{} {}",
                if mode == Mode::Erase {
                    "Erasing"
                } else {
                    "Removing"
                },
                fsutil::count(n, "item")
            ),
            Some(&ctl),
        );
        let (e, items, title, kind, vet, keep_groups) = (
            env(),
            job.items.clone(),
            job.title.clone(),
            job.kind,
            job.vet.clone(),
            job.keep_groups.clone(),
        );
        let (s, after) = (s.clone(), after.clone());
        change(
            move || {
                let (items, bad) =
                    vet.map_or_else(|| (items.clone(), vec![]), |v| v(items.clone()));
                let active: Vec<Item> = items.into_iter().filter(|i| i.active()).collect();
                let mut r = if !active.is_empty() {
                    ops::execute(
                        &e,
                        ops::Work {
                            title,
                            kind,
                            mode,
                            app: None,
                            items: active,
                            extra: vec![],
                            lead: false,
                            keep_groups,
                            extra_meta: vec![],
                        },
                        &ctl,
                    )
                } else {
                    Report::default()
                };
                r.failed.extend(bad);
                r
            },
            move |r| done(&s, &r, mode, after),
        );
    };
    if mode == Mode::Erase {
        confirm_erase(n, bytes, "", go)
    } else {
        go()
    }
}

/// How a result is marked: all went well, or something needs attention.
pub fn sign(well: bool) -> (&'static str, Retained<NSColor>) {
    if well {
        ("checkmark.circle", NSColor::systemGreenColor())
    } else {
        ("exclamationmark.triangle", NSColor::systemOrangeColor())
    }
}

/// What was done, in one line.
pub fn sum(r: &Report, mode: Mode) -> String {
    let verb = if mode == Mode::Erase {
        "Erased"
    } else {
        "Removed"
    };
    format!("{verb} {}", fsutil::items(r.done, r.bytes))
}

pub fn done(s: &Rc<Screen>, r: &Report, mode: Mode, after: Rc<dyn Fn()>) {
    changed();
    crate::log::ended(r);
    let (well, title) = match (r.done, r.failed.is_empty()) {
        (0, true) => (true, "Nothing was changed".into()),
        (0, false) => (false, "Nothing was removed".to_owned()),
        (_, ok) => (ok, sum(r, mode)),
    };
    let mut text = String::new();
    if r.cancelled {
        text = "You stopped before everything was done.".into();
    } else if !r.failed.is_empty() {
        text = format!(
            "{} could not be removed.",
            fsutil::count(r.failed.len(), "item")
        );
    } else if mode == Mode::Recoverable && r.done > 0 && !r.ids.is_empty() {
        text = if r.bytes == 0 {
            "You can undo this."
        } else if r.vaulted {
            "The space is free once you empty the Trash and delete the protected copies in History. Until then you can undo this."
        } else {
            "The space is free once you empty the Trash. Until then you can undo this."
        }
        .into();
    }
    let a = after.clone();
    let mut buttons = vec![main_button("Done", move || a())];
    if r.done > 0 && mode == Mode::Recoverable && !r.ids.is_empty() {
        let (s, ids) = (s.clone(), r.ids.clone());
        buttons.insert(
            0,
            button("Undo", move || undo(&s, ids.clone(), after.clone())),
        );
    }
    s.note(Note {
        symbol: sign(well).0,
        tint: Some(sign(well).1),
        title: &title,
        text: &text,
        buttons,
        list: failures(&r.failed),
        ..Default::default()
    });
}

pub fn undo(s: &Rc<Screen>, ids: Vec<u64>, after: Rc<dyn Fn()>) {
    let ctl = Ctl::default();
    s.change("Putting everything back", Some(&ctl));
    let (e, s) = (env(), s.clone());
    change(
        move || {
            let mut all = ops::Report::default();
            // The latest first, the way it was done in reverse.
            for id in ids.into_iter().rev() {
                all.merge(ops::undo(&e, id, &ctl));
                if all.cancelled {
                    break;
                }
            }
            all
        },
        move |r| {
            changed();
            let title = if r.done == 0 {
                "Nothing was put back".into()
            } else {
                format!("Put back {}", fsutil::items(r.done, r.bytes))
            };
            let text = if !r.failed.is_empty() {
                format!(
                    "{} could not be put back.",
                    fsutil::count(r.failed.len(), "item")
                )
            } else if !r.notes.is_empty() {
                "Something changed while it was in the Trash.".into()
            } else {
                String::new()
            };
            let (symbol, tint) = sign(r.failed.is_empty() && r.notes.is_empty());
            let shown: Vec<Failure> = r.failed.iter().chain(&r.notes).cloned().collect();
            let a = after.clone();
            s.note(Note {
                symbol,
                tint: Some(tint),
                title: &title,
                text: &text,
                buttons: vec![main_button("Done", move || a())],
                list: problems("Check these", &shown),
                ..Default::default()
            });
        },
    );
}

thread_local! {
    static BUSY: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Is something being removed or put back? Then Owl must not quit.
pub fn busy() -> bool {
    BUSY.get() > 0
}

/// Keeps Owl from quitting while files are changed, until the work is done or `let_go` is called.
#[derive(Clone, Default)]
pub struct Hold(Rc<std::cell::Cell<bool>>);

impl Hold {
    pub fn take(&self) {
        if !self.0.replace(true) {
            BUSY.set(BUSY.get() + 1);
        }
    }

    fn end(&self) -> bool {
        let held = self.0.replace(false);
        if held {
            BUSY.set(BUSY.get().saturating_sub(1));
        }
        held
    }

    /// Nothing is changed any more, though the work goes on.
    pub fn let_go(&self) {
        // The windows may have been closed while it worked.
        if self.end()
            && let Some(a) = app()
        {
            a.finished();
        }
    }
}

/// Runs work that changes files. Owl does not quit before it is done.
pub fn change<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + 'static,
) {
    change_held(&Hold::default(), work, done);
}

/// The same for work that only looks at the end, which nothing has to wait for.
pub fn change_held<T: Send + 'static>(
    hold: &Hold,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + 'static,
) {
    hold.take();
    let h = hold.clone();
    // A crash of the task is caught here, so the count is always right.
    let started = spawn(
        move || std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).ok(),
        move |r| {
            h.end();
            match r {
                Some(r) => done(r),
                None => {
                    // The page waits for an answer that will not come, so the window starts over.
                    if let Some(a) = app() {
                        a.start_over();
                    }
                    fail(
                        "Owl ran into a problem",
                        "The task stopped before it finished. History shows what it had already changed.",
                    );
                }
            }
            // The windows may have been closed while it worked.
            if let Some(a) = app() {
                a.finished();
            }
        },
    );
    if !started {
        hold.end();
    }
}

/// Other pages may show something that is gone or back now.
pub fn changed() {
    if let Some(a) = app() {
        a.files_changed();
    }
}
