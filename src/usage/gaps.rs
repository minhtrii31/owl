//! Why nothing was recorded for a while: Owl was not open, ended unexpectedly, recording was off,
//! or the Mac was asleep. Owl writes down when it opens and quits; owl-guard adds what Owl cannot.
use super::analysis::span;
use super::store;
use crate::env::Env;
use crate::fsutil;
use crate::guard::notes::{self, How, Note};
use crate::settings::storage;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::path::PathBuf;

/// In the folder of the recorded usage, so that it is deleted with it.
pub const FILE: &str = "events.log";
const NOTES_KEPT: usize = 20;
/// Shorter ones, such as during an update, are not worth a line.
const SHORTEST: i64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum What {
    Open,
    Quit,
    Sleep,
    Wake,
    /// Recording was switched off, or on.
    Off,
    On,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub at: i64,
    pub what: What,
    pub pid: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    NotOpen,
    Ended,
    Hung,
    Asleep,
    Off,
}

impl Why {
    pub fn label(self) -> &'static str {
        match self {
            Self::NotOpen => "Owl was not open",
            Self::Ended => "Owl ended unexpectedly",
            Self::Hung => "Owl stopped responding",
            Self::Asleep => "The Mac was asleep",
            Self::Off => "Recording was switched off",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Gap {
    pub from: i64,
    /// None: it goes on.
    pub to: Option<i64>,
    pub why: Why,
}

impl Gap {
    /// One line, with moments written by `when`.
    pub fn line(&self, when: impl Fn(i64) -> String) -> String {
        let time = match self.to {
            Some(to) => format!(
                "{}  ·  For {}",
                when(self.from),
                span((to - self.from) as f64)
            ),
            None => format!("Since {}", when(self.from)),
        };
        format!("{}  ·  {time}", self.why.label())
    }
}

fn lines<T: for<'a> Deserialize<'a>>(bytes: &[u8]) -> Vec<T> {
    bytes
        .split(|b| *b == b'\n')
        .filter_map(|l| serde_json::from_slice(l).ok())
        .collect()
}

fn read<T: for<'a> Deserialize<'a>>(dir: &File, name: &str) -> Vec<T> {
    fsutil::cstr(name)
        .and_then(|n| storage::read_in(dir, &n))
        .map(|b| lines(&b))
        .unwrap_or_default()
}

fn text<T: Serialize>(all: &[T]) -> Vec<u8> {
    let mut out = Vec::new();
    for x in all {
        if let Ok(mut l) = serde_json::to_vec(x) {
            out.append(&mut l);
            out.push(b'\n');
        }
    }
    out
}

fn replace<T: Serialize>(dir: &File, name: &str, all: &[T]) {
    let _ = fsutil::cstr(name).and_then(|n| storage::replace_in(dir, &n, &text(all)));
}

fn lock(env: &Env, create: bool) -> Option<File> {
    let dir = storage::directory(&store::usage_dir(env), create).ok()?;
    dir.lock().ok()?;
    Some(dir)
}

pub fn note_event(env: &Env, what: What, at: i64) {
    let e = Event {
        at,
        what,
        pid: std::process::id() as i32,
    };
    if let Some(dir) = lock(env, true)
        && let Ok(n) = fsutil::cstr(FILE)
    {
        let _ = storage::append_in(&dir, &n, &text(&[e]));
    }
}

/// The notes, the oldest first.
pub fn endings(env: &Env) -> Vec<Note> {
    let mut v: Vec<Note> = storage::directory(&store::usage_dir(env), false)
        .map(|d| read(&d, notes::FILE))
        .unwrap_or_default();
    v.sort_by_key(|n| n.at);
    v
}

/// How the last run ended, unless it quit. The note of the guard, or one made up from what is known.
fn unexpected(events: &[Event], notes: &[Note], last_seen: Option<i64>) -> Option<Note> {
    let last = events.last()?;
    if last.what == What::Quit {
        return None;
    }
    if let Some(n) = notes
        .iter()
        .rfind(|n| n.pid == last.pid && n.at >= last.at - 60 && n.lasted.is_none())
    {
        return Some(n.clone());
    }
    let opened = events
        .iter()
        .rfind(|e| e.what == What::Open)
        .map_or(last.at, |e| e.at);
    let at = last_seen.unwrap_or(0).max(last.at);
    Some(Note {
        at,
        pid: last.pid,
        ran_secs: at - opened,
        ..Default::default()
    })
}

/// Owl has opened: says how it ended the last time if that was unexpected, and tidies up.
/// `alive` tells whether another copy with that process number still uses the same folder.
pub fn opened(env: &Env, recording: bool, alive: impl Fn(i32) -> bool) -> Option<Note> {
    let now = fsutil::now();
    let mut found = None;
    let before = lock(env, true).map(|dir| {
        let v: Vec<Event> = read(&dir, FILE);
        v
    })?;
    let running = before
        .last()
        .is_some_and(|e| e.what != What::Quit && alive(e.pid));
    if !running {
        // The end of the graph is the last moment Owl was certainly there.
        let first = store::day_key(now - 86_400);
        let seen = before
            .last()
            .filter(|e| e.what != What::Quit)
            .and_then(|_| {
                store::load_detail(env, Some(&first), |k| k == super::model::MAC_KEY)
                    .1
                    .last()
                    .map(|p| p.1.at + p.1.dt_secs as i64)
            });
        found = unexpected(&before, &endings(env), seen);
    }
    let dir = lock(env, true)?;
    let mut all = read::<Note>(&dir, notes::FILE);
    let known = all.len();
    if let Some(n) = &mut found {
        if n.how == How::Unknown && report_of(env, n).is_some() {
            n.how = How::Crash;
        }
        match all.iter_mut().find(|x| x.at == n.at && x.pid == n.pid) {
            Some(x) => *x = n.clone(),
            None => all.push(n.clone()),
        }
    }
    if found.is_some() || known > NOTES_KEPT {
        all.sort_by_key(|n| n.at);
        let cut = all.len().saturating_sub(NOTES_KEPT);
        replace(&dir, notes::FILE, &all[cut..]);
    }
    // As long as days can be kept.
    let old = before.partition_point(|e| e.at < now - 366 * 86_400);
    if old > 0 {
        replace(&dir, FILE, &before[old..]);
    }
    drop(dir);
    note_event(env, What::Open, now);
    if !recording {
        note_event(env, What::Off, now);
    }
    found
}

/// Owl answers again after the guard took it for hanging: the note says how long that was.
pub fn recovered(env: &Env, pid: i32, now: i64) {
    let Some(dir) = lock(env, false) else { return };
    let mut all = read::<Note>(&dir, notes::FILE);
    if let Some(n) = all
        .iter_mut()
        .rfind(|n| n.pid == pid && n.how == How::Hang && n.lasted.is_none())
    {
        n.lasted = Some((now - n.at).max(0));
        replace(&dir, notes::FILE, &all);
    }
}

/// The crash report macOS wrote for this ending.
pub fn report_of(env: &Env, n: &Note) -> Option<PathBuf> {
    if n.pid <= 0 {
        return None;
    }
    let dir = env.h("Library/Logs/DiagnosticReports");
    let mut v: Vec<(i64, PathBuf)> = fsutil::read_dir(&dir)
        .ok()?
        .into_iter()
        .filter(|e| {
            let name = e.name.to_string_lossy();
            name.starts_with("owl-") && !name.starts_with("owl-guard") && name.ends_with(".ips")
        })
        .filter_map(|e| {
            use std::os::unix::fs::MetadataExt;
            let p = dir.join(e.name);
            let written = std::fs::symlink_metadata(&p).ok()?.mtime();
            Some(((written - n.at).abs(), p))
        })
        // macOS takes a moment to write it.
        .filter(|(far, _)| *far < 600)
        .collect();
    v.sort();
    let pid = format!("\"pid\" : {},", n.pid);
    v.into_iter()
        .map(|x| x.1)
        .find(|p| std::fs::read_to_string(p).is_ok_and(|t| t.contains(&pid)))
}

fn between(events: &[Event], notes: &[Note], from: i64) -> Vec<Gap> {
    let mut out: Vec<Gap> = Vec::new();
    let mut add = |from: i64, to: Option<i64>, why: Why| out.push(Gap { from, to, why });
    let (mut closed, mut asleep, mut off) = (None, None, None);
    // When Owl was last heard of, while it is open.
    let mut open: Option<i64> = None;
    let ending = |after: i64, before: i64| {
        notes
            .iter()
            .rfind(|n| n.lasted.is_none() && n.at >= after - 60 && n.at <= before)
    };
    let fault = |n: Option<&Note>, last: i64| match n {
        Some(n) if n.how == How::Hang => (n.at, Why::Hung),
        Some(n) => (n.at, Why::Ended),
        None => (last, Why::Ended),
    };
    for e in events {
        match e.what {
            What::Open => {
                if let Some(last) = open {
                    let (at, why) = fault(ending(last, e.at), last);
                    add(at, Some(e.at), why);
                } else if let Some(c) = closed {
                    add(c, Some(e.at), Why::NotOpen);
                }
                (closed, asleep, off) = (None, None, None);
            }
            What::Quit => {
                if let Some(o) = off.take() {
                    add(o, Some(e.at), Why::Off);
                }
                closed = Some(e.at);
                asleep = None;
            }
            What::Sleep => asleep = Some(e.at),
            What::Wake => {
                if let Some(a) = asleep.take()
                    && off.is_none()
                {
                    add(a, Some(e.at), Why::Asleep);
                }
            }
            What::Off => off = Some(e.at),
            What::On => {
                if let Some(o) = off.take() {
                    add(o, Some(e.at), Why::Off);
                }
            }
        }
        open = (e.what != What::Quit).then_some(e.at);
    }
    if let Some(n) = open.and_then(|last| ending(last, i64::MAX)) {
        let (at, why) = fault(Some(n), n.at);
        add(at, None, why);
    } else if let Some(c) = closed {
        add(c, None, Why::NotOpen);
    } else if let Some(o) = off {
        add(o, None, Why::Off);
    }
    for n in notes {
        if let Some(l) = n.lasted {
            add(n.at, Some(n.at + l), Why::Hung);
        }
    }
    out.retain(|g| {
        let fault = matches!(g.why, Why::Ended | Why::Hung);
        g.to.is_none_or(|t| t > from && (fault || t - g.from >= SHORTEST))
    });
    out.sort_by_key(|g| g.from);
    out
}

/// The start of a period of days that ends today.
pub fn start_of(days: u32) -> i64 {
    let now = fsutil::now();
    // SAFETY: both structs are plain data, and the calls only write into them.
    let midnight = unsafe {
        let mut t: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut t);
        (t.tm_hour, t.tm_min, t.tm_sec) = (0, 0, 0);
        t.tm_mday -= days.saturating_sub(1) as i32;
        t.tm_isdst = -1;
        libc::mktime(&mut t)
    };
    if midnight > 0 { midnight } else { now }
}

/// The gaps that reach into the time after `from`, the oldest first.
pub fn since(env: &Env, from: i64) -> Vec<Gap> {
    let events: Vec<Event> = storage::directory(&store::usage_dir(env), false)
        .map(|d| read(&d, FILE))
        .unwrap_or_default();
    between(&events, &endings(env), from)
}

/// What is known about an ending, for the user.
pub fn story(n: &Note, when: impl Fn(i64) -> String) -> Vec<String> {
    let mut v = vec![when(n.at)];
    v.push(
        match n.how {
            How::Crash => "Owl crashed.",
            How::Hang => "Owl stopped responding.",
            How::Unknown => {
                "How it ended is not known: it was forced to quit, macOS ended it, or the Mac lost power."
            }
        }
        .into(),
    );
    if n.ran_secs > 0 {
        v.push(format!("It had been open for {}.", span(n.ran_secs as f64)));
    }
    for w in &n.sign.work {
        v.push(super::state::state_label(w));
    }
    if let Some(c) = n.sign.cpu {
        v.push(format!("CPU {}", super::analysis::pct(c)));
    }
    if let Some(m) = n.sign.memory {
        v.push(format!("Memory {}", fsutil::human_mem(m)));
    }
    if !n.owl.is_empty() {
        v.push(format!("Owl {}, macOS {}", n.owl, n.macos));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fx::Fx;
    use What::{Off, On, Open, Quit, Sleep, Wake};

    fn events(v: &[(i64, What)]) -> Vec<Event> {
        v.iter()
            .map(|(at, what)| Event {
                at: *at,
                what: *what,
                pid: 7,
            })
            .collect()
    }

    fn note(at: i64, how: How, lasted: Option<i64>) -> Note {
        Note {
            at,
            how,
            pid: 7,
            lasted,
            ..Default::default()
        }
    }

    fn all(e: &[(i64, What)], n: &[Note], from: i64) -> Vec<(i64, Option<i64>, Why)> {
        between(&events(e), n, from)
            .iter()
            .map(|g| (g.from, g.to, g.why))
            .collect()
    }

    #[test]
    fn every_gap_has_its_reason() {
        let e = [
            (1000, Open),
            (2000, Sleep),
            (3000, Wake),
            (4000, Quit),
            (5000, Open),
            // An update.
            (6000, Quit),
            (6005, Open),
            (7000, Off),
            (7200, Sleep),
            (7800, Wake),
            (8000, On),
            // It crashed at 9000 and hung at 10900.
            (10_000, Open),
            (12_000, Open),
            // Without a guard only the last word of Owl is known.
            (12_500, Wake),
            (13_000, Open),
        ];
        let n = [
            note(9000, How::Unknown, None),
            note(10_500, How::Hang, Some(45)),
            note(10_900, How::Hang, None),
        ];
        assert_eq!(
            all(&e, &n, 0),
            [
                (2000, Some(3000), Why::Asleep),
                (4000, Some(5000), Why::NotOpen),
                (7000, Some(8000), Why::Off),
                (9000, Some(10_000), Why::Ended),
                (10_500, Some(10_545), Why::Hung),
                (10_900, Some(12_000), Why::Hung),
                (12_500, Some(13_000), Why::Ended),
            ]
        );
        // Only what reaches into the time that is shown.
        assert_eq!(all(&e, &n, 11_000).len(), 2);
    }

    #[test]
    fn a_gap_may_go_on() {
        assert_eq!(
            all(&[(1000, Open), (2000, Quit)], &[], 0),
            [(2000, None, Why::NotOpen)]
        );
        assert_eq!(
            all(&[(1000, Open), (1000, Off)], &[], 0),
            [(1000, None, Why::Off)]
        );
        assert_eq!(
            all(&[(1000, Open)], &[note(3000, How::Crash, None)], 0),
            [(3000, None, Why::Ended)]
        );
        assert!(all(&[(1000, Open)], &[], 0).is_empty());
        assert!(all(&[], &[], 0).is_empty());
    }

    #[test]
    fn only_an_unexpected_end_is_told_and_once() {
        let f = Fx::new();
        let nobody = |_: i32| false;
        assert_eq!(opened(&f.env, true, nobody), None);
        note_event(&f.env, Quit, fsutil::now());
        assert_eq!(opened(&f.env, true, nobody), None);
        // Another copy with the same folder is still open.
        assert_eq!(opened(&f.env, true, |_| true), None);
        // Gone together with its guard.
        let n = opened(&f.env, true, nobody).unwrap();
        assert_eq!((n.how, endings(&f.env).len()), (How::Unknown, 1));
        // With a note of the guard.
        let me = std::process::id() as i32;
        let mut theirs = note(fsutil::now(), How::Hang, None);
        theirs.pid = me;
        let dir = store::usage_dir(&f.env);
        notes::add(&dir, &theirs).unwrap();
        assert_eq!(opened(&f.env, false, nobody).unwrap().how, How::Hang);
        note_event(&f.env, Quit, fsutil::now());
        assert_eq!(opened(&f.env, false, nobody), None);

        recovered(&f.env, me, theirs.at + 99);
        assert!(endings(&f.env).iter().any(|n| n.lasted == Some(99)));
        for i in 0..40 {
            notes::add(&dir, &note(i, How::Crash, None)).unwrap();
        }
        opened(&f.env, true, nobody);
        assert_eq!(endings(&f.env).len(), NOTES_KEPT);

        store::delete_all(&f.env).unwrap();
        assert!(endings(&f.env).is_empty() && since(&f.env, 0).is_empty());
    }

    #[test]
    fn a_crash_report_belongs_to_its_process() {
        let f = Fx::new();
        let at = fsutil::now();
        let p = f.h("Library/Logs/DiagnosticReports/owl-2026-12-29-101500.ips");
        std::fs::write(&p, "{\"app_name\":\"owl\"}\n{\n  \"pid\" : 7,\n}").unwrap();
        assert_eq!(report_of(&f.env, &note(at, How::Unknown, None)), Some(p));
        let mut other = note(at, How::Unknown, None);
        other.pid = 8;
        assert_eq!(report_of(&f.env, &other), None);
        assert_eq!(
            report_of(&f.env, &note(at - 5000, How::Unknown, None)),
            None
        );
    }

    #[test]
    fn notes_go_only_into_a_private_file() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let f = Fx::new();
        let keep = f.h("Documents/keep");
        let dir = store::usage_dir(&f.env);
        storage::directory(&dir, true).unwrap();
        symlink(&keep, dir.join(notes::FILE)).unwrap();
        assert!(notes::add(&dir, &Note::default()).is_err());
        assert_eq!(std::fs::read(&keep).unwrap(), b"data");
        std::fs::remove_file(dir.join(notes::FILE)).unwrap();
        notes::add(&dir, &Note::default()).unwrap();
        let mode = std::fs::metadata(dir.join(notes::FILE))
            .unwrap()
            .permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(notes::add(&dir, &Note::default()).is_err());
    }
}
