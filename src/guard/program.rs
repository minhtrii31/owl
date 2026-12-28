//! The program itself: waits for Owl, the panel and the clock, and does what the rules say.
use super::notes::{self, How, Note};
use super::rules::{Beat, HUNG, Pulse, Rules};
use super::{Hello, Say, Sign, Tell};
use crate::sys::touchbar::{TouchBar, moment};
use objc2::rc::autoreleasepool;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::Duration;

/// Gives the bar back when another guard could not, says whether it is lit, and ends.
pub const GIVE_BACK: &str = "--give-back";

enum Event {
    Say(Say),
    /// The pipe from Owl ended.
    End,
    /// Owl is gone, whatever became of the pipe.
    Gone,
    /// macOS asks the guard to end.
    Asked,
    Panel,
}

fn listen(to: Sender<Event>) {
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        // A line nobody understands is from another version and changes nothing.
        if let Ok(s) = serde_json::from_str(&line)
            && to.send(Event::Say(s)).is_err()
        {
            return;
        }
    }
    let _ = to.send(Event::End);
}

/// Waits for the end of the parent and for a signal to end.
fn watch(parent: i32, to: Sender<Event>) {
    // SAFETY: plain system calls; the two arrays have the lengths that are passed.
    unsafe {
        let q = libc::kqueue();
        let event = |ident: usize, filter: i16, fflags: u32| libc::kevent {
            ident,
            filter,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let want = [
            event(parent as usize, libc::EVFILT_PROC, libc::NOTE_EXIT),
            event(libc::SIGTERM as usize, libc::EVFILT_SIGNAL, 0),
        ];
        for w in &want {
            let r = libc::kevent(q, w, 1, std::ptr::null_mut(), 0, std::ptr::null());
            // It may have ended before anybody watched.
            if r < 0 && w.filter == libc::EVFILT_PROC {
                let _ = to.send(Event::Gone);
            }
        }
        loop {
            let mut got = event(0, 0, 0);
            if libc::kevent(q, std::ptr::null(), 0, &mut got, 1, std::ptr::null()) != 1 {
                continue;
            }
            let e = if got.filter == libc::EVFILT_PROC {
                Event::Gone
            } else {
                Event::Asked
            };
            if to.send(e).is_err() {
                return;
            }
        }
    }
}

fn tell(t: Tell) {
    let mut line = serde_json::to_vec(&t).unwrap_or_default();
    line.push(b'\n');
    let mut o = std::io::stdout().lock();
    let _ = o.write_all(&line).and_then(|()| o.flush());
}

/// Room on the stack that the work here needs, with a reserve.
const STACK: usize = 256 << 10;

fn thread(f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().stack_size(STACK).spawn(f);
}

/// How the guard ends.
enum End {
    /// Owl said goodbye, or macOS asked.
    Quiet,
    Note(How),
}

pub fn main() -> i32 {
    // Whoever ends it, the bar goes back first.
    for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGPIPE] {
        // SAFETY: ignoring a signal is always allowed; kqueue still sees it.
        unsafe { libc::signal(s, libc::SIG_IGN) };
    }
    let folder = match std::env::args_os().nth(1) {
        Some(a) if a == GIVE_BACK => {
            let Some(mut bar) = autoreleasepool(|_| TouchBar::find()) else {
                tell(Tell::Usable(false));
                return 0;
            };
            tell(Tell::Usable(true));
            bar.recover();
            return 0;
        }
        Some(a) if a.as_encoded_bytes().starts_with(b"/") => PathBuf::from(a),
        _ => {
            eprintln!("owl-guard is started by Owl. It does nothing on its own.");
            return 2;
        }
    };
    let (to, events) = channel();
    // SAFETY: getppid never fails.
    let parent = unsafe { libc::getppid() };
    let (a, b) = (to.clone(), to.clone());
    thread(move || listen(a));
    thread(move || watch(parent, b));

    let mut bar = autoreleasepool(|_| TouchBar::find());
    if let Some(bar) = &mut bar {
        bar.follow(move || {
            let _ = to.send(Event::Panel);
        });
        autoreleasepool(|_| bar.recover());
    }
    tell(Tell::Usable(bar.is_some()));

    let mut rules = Rules::new(moment());
    let mut pulse = Pulse::new(moment().awake);
    let (mut who, mut last) = (Hello::default(), Sign::default());
    let mut said_goodbye = false;
    let mut gone_at = None;
    let end = loop {
        let mut said = Vec::new();
        let now = moment();
        let mut wait = match &mut bar {
            Some(b) => autoreleasepool(|_| rules.step(now, b, &mut said)),
            None => f64::INFINITY,
        };
        said.into_iter().for_each(tell);
        match pulse.step(now.awake) {
            Beat::Wait(s) => wait = wait.min(s),
            Beat::Ask => {
                tell(Tell::Ask);
                wait = wait.min(1.0);
            }
            Beat::Hung => break End::Note(How::Hang),
        }
        if let Some(t) = gone_at {
            if now.awake >= t {
                break End::Note(How::Unknown);
            }
            wait = wait.min(t - now.awake);
        }
        let wait = Duration::from_secs_f64(wait.clamp(0.0, 3600.0));
        match events.recv_timeout(wait) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(Event::Panel) => rules.panel(),
            Ok(Event::Say(s)) => match s {
                Say::Hello(h) => who = h,
                Say::Alive(s) => {
                    pulse.alive();
                    last = s;
                }
                Say::Set(w) => rules.set(w),
                Say::Here(h) => rules.here(h),
                Say::Preview => rules.preview(),
                Say::Relight => rules.relight(),
                Say::Bye => said_goodbye = true,
            },
            // What Owl wrote last may still be on its way.
            Ok(Event::Gone) => gone_at = Some(now.awake + 0.2),
            Ok(Event::Asked) => break End::Quiet,
            Ok(Event::End) if said_goodbye => break End::Quiet,
            Ok(Event::End) | Err(RecvTimeoutError::Disconnected) => {
                break End::Note(How::Unknown);
            }
        }
    };

    rules.leave();
    let mut leave = || -> f64 {
        let Some(b) = &mut bar else { return 0.0 };
        let wait = autoreleasepool(|_| rules.step(moment(), b, &mut Vec::new()));
        if rules.free() { 0.0 } else { wait }
    };
    let mut wait = leave();
    if let End::Note(how) = end {
        let at = notes::now() - if how == How::Hang { HUNG as i64 } else { 0 };
        let _ = notes::add(&folder, &Note::new(at, how, &who, last));
        if how == How::Hang {
            tell(Tell::Hung);
        }
    }
    // Only right after the Mac woke up.
    while wait > 0.0 {
        std::thread::sleep(Duration::from_secs_f64(wait.min(10.0)));
        wait = leave();
    }
    0
}
