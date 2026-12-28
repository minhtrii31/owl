//! Keeps owl-guard running while Owl is open, and says what it found.
use super::kit::*;
use super::{Leaving, app, env, touchbar};
use crate::fsutil;
use crate::guard::notes::{How, Note};
use crate::guard::rules::Crashes;
use crate::guard::{Hello, Say, Sign, Tell, Trouble};
use crate::guardian::{self, Guard, Heard};
use crate::usage::{gaps, self_state};
use std::cell::{Cell, RefCell};
use std::time::Instant;

/// How long Owl has to run normally before the guard starts again.
const NORMAL: f64 = 60.0;
/// The guard asks for a sign of life more often than this.
const SILENT: f64 = 60.0;

type Answer = Box<dyn FnOnce(bool)>;

pub struct Keeper {
    guard: RefCell<Option<Guard>>,
    /// Counts the guards, so that the last words of one are not taken for the next one's.
    turn: Cell<u64>,
    crashes: RefCell<Crashes>,
    gave_up: Cell<bool>,
    hung: Cell<bool>,
    began: Instant,
    started: i64,
    heard: Cell<Instant>,
    /// Processor time of Owl at the last sign of life.
    cpu: Cell<Option<(Instant, u64)>>,
    here: Cell<bool>,
    pub usable: Cell<bool>,
    pub busy: Cell<bool>,
    /// Waits for the answer to `Say::Relight`.
    relit: RefCell<Option<Answer>>,
    /// The unexpected end the user has not looked at yet.
    ending: RefCell<Option<Note>>,
}

impl Default for Keeper {
    fn default() -> Self {
        Self {
            guard: RefCell::default(),
            turn: Cell::default(),
            crashes: RefCell::default(),
            gave_up: Cell::default(),
            hung: Cell::default(),
            began: Instant::now(),
            started: fsutil::now(),
            heard: Cell::new(Instant::now()),
            cpu: Cell::default(),
            here: Cell::new(true),
            usable: Cell::default(),
            busy: Cell::default(),
            relit: RefCell::default(),
            ending: RefCell::default(),
        }
    }
}

/// Once Owl has loaded. `then` gets the way Owl ended the last time, if that was unexpected.
pub fn start(then: impl FnOnce(Option<Note>) + 'static) {
    let (Some(a), e) = (app(), env()) else { return };
    if !e.live {
        return then(None);
    }
    a.guard
        .here
        .set(crate::sys::usage::session_state().on_console);
    let recording = a.settings.borrow().usage_tracking;
    spawn(
        move || {
            let me = std::process::id() as i32;
            let owl = |p: i32| {
                p != me
                    && crate::sys::proc::path(p)
                        .is_some_and(|p| p.file_name().is_some_and(|n| n == "owl"))
            };
            let ended = gaps::opened(&e, recording, owl);
            if ended.is_some() {
                // Both may be gone. The guard itself comes only when Owl runs normally.
                let _ = guardian::give_back(&e);
            }
            ended
        },
        |ended| {
            if ended.is_some() {
                later(NORMAL, run);
            } else {
                run();
            }
            timer(SILENT, true, || {
                if let Some(a) = app()
                    && a.guard.heard.get().elapsed().as_secs_f64() > SILENT
                    && let Some(g) = &*a.guard.guard.borrow()
                {
                    g.kill();
                }
            });
            then(ended);
        },
    );
}

fn run() {
    let Some(a) = app() else { return };
    let k = &a.guard;
    if k.guard.borrow().is_some() || k.gave_up.get() || a.leaving.get() != Leaving::No {
        return;
    }
    let turn = k.turn.get() + 1;
    k.turn.set(turn);
    k.heard.set(Instant::now());
    let hello = Hello {
        pid: std::process::id() as i32,
        started: k.started,
        owl: crate::selfupdate::VERSION.into(),
        macos: crate::sys::host::text("kern.osproductversion").unwrap_or_default(),
    };
    let wish = a.settings.borrow().touch_bar_wish();
    let g = Guard::start(&env(), hello, wish, k.here.get(), move |h| {
        // An open dialog must not look like an Owl that hangs.
        on_main_always(move || {
            if let Some(a) = app().filter(|a| a.guard.turn.get() == turn) {
                a.guard.heard(h);
            }
        });
    });
    if let Ok(g) = g {
        *k.guard.borrow_mut() = Some(g);
    }
}

impl Keeper {
    pub fn say(&self, s: &Say) -> bool {
        let g = self.guard.borrow();
        g.iter().for_each(|g| g.say(s));
        g.is_some()
    }

    fn sign(&self) -> Sign {
        let now = Instant::now();
        let r = crate::sys::usage::rusage_v6(std::process::id() as i32);
        let cpu = r.map(|r| {
            let (then, had) = self.cpu.get().unwrap_or((self.began, 0));
            self.cpu.set(Some((now, r.cpu_ns)));
            let secs = now.duration_since(then).as_secs_f64().max(0.1);
            (r.cpu_ns.saturating_sub(had) as f64 / 1e7 / secs * 10.0).round() / 10.0
        });
        Sign {
            work: self_state::snapshot().iter().map(|s| (*s).into()).collect(),
            cpu,
            memory: r.map(|r| r.footprint),
        }
    }

    fn heard(&self, h: Heard) {
        self.heard.set(Instant::now());
        match h {
            Heard::Tell(Tell::Ask) => {
                self.say(&Say::Alive(self.sign()));
            }
            Heard::Tell(Tell::Usable(u)) => {
                self.usable.set(u);
                touchbar::refresh();
            }
            Heard::Tell(Tell::Busy(b)) => {
                self.busy.set(b);
                touchbar::refresh();
            }
            Heard::Tell(Tell::Stopped(t)) => switch_off(match t {
                Trouble::Contested => "contested",
                Trouble::Refused => "refused",
            }),
            Heard::Tell(Tell::Relit(lit)) => {
                let f = self.relit.borrow_mut().take();
                if let Some(f) = f {
                    f(lit);
                }
            }
            Heard::Tell(Tell::Hung) => {
                // Hearing this at all means that it is over.
                self.hung.set(true);
                let e = env();
                spawn(
                    move || gaps::recovered(&e, std::process::id() as i32, fsutil::now()),
                    |()| {},
                );
            }
            Heard::Ended { well } => {
                *self.guard.borrow_mut() = None;
                self.busy.set(false);
                self.relit.borrow_mut().take();
                if self.hung.take() || well {
                    later(NORMAL, run);
                    return;
                }
                let e = env();
                let again = self
                    .crashes
                    .borrow_mut()
                    .again(self.began.elapsed().as_secs_f64());
                self.gave_up.set(!again);
                spawn(
                    move || {
                        let _ = guardian::give_back(&e);
                    },
                    move |()| {
                        if again {
                            later(2.0, run);
                        } else if app().is_some_and(|a| a.settings.borrow().touch_bar) {
                            switch_off("crashed");
                        }
                    },
                );
            }
        }
    }

    /// The settings changed.
    pub fn sync(&self) {
        let Some(a) = app() else { return };
        let wish = a.settings.borrow().touch_bar_wish();
        // Switched on again after it was given up.
        if wish.on && self.gave_up.replace(false) {
            self.crashes.borrow_mut().forget();
            run();
        }
        self.say(&Say::Set(wish));
    }

    /// The user's session went to the front or left it.
    pub fn set_here(&self, here: bool) {
        self.here.set(here);
        self.say(&Say::Here(here));
    }

    /// Lights the Touch Bar once and gives it to macOS. `done` gets whether it is lit then.
    pub fn relight(&self, done: impl FnOnce(bool) + 'static) {
        *self.relit.borrow_mut() = Some(Box::new(done));
        if !self.say(&Say::Relight) {
            let f = self.relit.borrow_mut().take();
            if let Some(f) = f {
                f(false);
            }
        }
    }

    /// Ends the guard, which gives the Touch Bar back.
    pub fn stop(&self) {
        self.turn.set(self.turn.get() + 1);
        self.busy.set(false);
        let g = self.guard.borrow_mut().take();
        if let Some(g) = g {
            g.stop();
        }
    }

    pub fn resume(&self) {
        run();
    }

    pub fn ended(&self) -> bool {
        self.ending.borrow().is_some()
    }
}

/// The fixed brightness could not go on, and the user should know why.
fn switch_off(why: &'static str) {
    let Some(a) = app() else { return };
    a.change(|s| {
        s.touch_bar = false;
        s.touch_bar_stopped = why.into();
    });
    let text = guardian::WHY
        .iter()
        .find(|w| w.0 == why)
        .map_or("", |w| w.1);
    if touchbar::refresh() {
        // The panel is open and shows it.
    } else if a.main.borrow().as_ref().is_some_and(|m| m.visible()) {
        tell("The Touch Bar is back with macOS", text);
    } else {
        crate::sys::notify::send("Owl", &crate::i18n::tr(text));
    }
}

/// Puts a quiet line into the sidebar.
pub fn mention(n: Note) {
    let Some(a) = app() else { return };
    *a.guard.ending.borrow_mut() = Some(n);
    if let Some(m) = &*a.main.borrow() {
        m.mention(true);
    }
}

/// What is known about the unexpected end.
pub fn explain() {
    let Some(a) = app() else { return };
    let n = a.guard.ending.borrow_mut().take();
    if let Some(m) = &*a.main.borrow() {
        m.mention(false);
    }
    if let Some(n) = n {
        details(&n);
    }
}

pub fn details(n: &Note) {
    let report = gaps::report_of(&env(), n);
    let mut n = n.clone();
    // The report may have come after Owl was opened again.
    if n.how == How::Unknown && report.is_some() {
        n.how = How::Crash;
    }
    let text = gaps::story(&n, when).join("\n");
    let title = if n.how == How::Hang {
        "Owl stopped responding"
    } else {
        "Owl ended unexpectedly"
    };
    match report {
        Some(p) => ask(
            title,
            &text,
            &["Show Crash Report", "Close"],
            false,
            move |i| {
                if i == 0 {
                    reveal(&p);
                }
            },
        ),
        None => tell(title, &text),
    }
}
