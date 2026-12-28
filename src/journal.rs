//! History. One append-only file per operation in `data/history`.
//!
//! The whole plan is written and synced before the first change, then each
//! outcome is appended. After a crash the plan plus what is really on disk says
//! exactly how far the operation got, so it can be undone or finished.
use crate::env::Env;
use crate::fsutil::{self, FileId};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    /// User files to the Trash, root-owned files to the vault.
    Recoverable,
    /// Gone for good.
    Erase,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Step {
    Move {
        from: PathBuf,
        to: PathBuf,
        id: FileId,
        size: u64,
        root: bool,
    },
    Erase {
        path: PathBuf,
        id: FileId,
        size: u64,
        root: bool,
    },
    /// Stop a launchd job. `system` jobs need the helper.
    Unload {
        label: String,
        plist: PathBuf,
        system: bool,
        was_loaded: bool,
    },
    LoginItem {
        path: PathBuf,
        name: String,
    },
    /// Take an app out of Launch Services.
    Unregister {
        app: PathBuf,
    },
    /// Reset privacy permissions. macOS offers no way to put them back.
    Privacy {
        bundle: String,
    },
    /// Entries removed from an array in a preference domain, as XML property lists.
    Pref {
        domain: String,
        key: String,
        entries: Vec<(usize, String)>,
    },
    /// Lines removed from a text file.
    Lines {
        file: PathBuf,
        lines: Vec<(usize, String)>,
    },
    /// A keychain item. Its secret is never read, so it cannot be put back.
    Keychain {
        service: String,
        account: String,
        internet: bool,
    },
    /// A label turned off with `launchctl disable`.
    Disable {
        label: String,
        plist: PathBuf,
        system: bool,
        was_loaded: bool,
    },
}

impl Step {
    /// Whether it is an item of its own for the user. Stopping a service is part of removing its file.
    pub fn counts(&self) -> bool {
        !matches!(self, Self::Unload { .. })
    }

    pub fn describe(&self, env: &Env) -> String {
        match self {
            Self::Move { from, .. } => env.pretty(from),
            Self::Erase { path, .. } => env.pretty(path),
            Self::Unload { label, .. } => format!("Background item {label}"),
            Self::Disable { label, .. } => format!("Background item {label}"),
            Self::LoginItem { name, .. } => format!("Login item {name}"),
            Self::Unregister { app } => format!("Launch Services record of {}", fsutil::name(app)),
            Self::Privacy { bundle } => format!("Privacy permissions of {bundle}"),
            Self::Pref {
                domain,
                key,
                entries,
            } => match domain.as_str() {
                "com.apple.dock" => "Dock icon".into(),
                "com.apple.LaunchServices/com.apple.launchservices.secure" => {
                    format!(
                        "{} for opening files or links",
                        fsutil::count(entries.len(), "default app setting")
                    )
                }
                _ => format!("{key} in {domain}"),
            },
            Self::Lines { file, lines } => format!(
                "{} in {}",
                fsutil::count(lines.len(), "line"),
                env.pretty(file)
            ),
            Self::Keychain { service, .. } => format!("Keychain item {service}"),
        }
    }
    pub fn size(&self) -> u64 {
        match self {
            Self::Move { size, .. } | Self::Erase { size, .. } => *size,
            _ => 0,
        }
    }
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Move { from, .. } => Some(from),
            Self::Erase { path, .. } => Some(path),
            Self::Lines { file, .. } => Some(file),
            _ => None,
        }
    }
    pub fn undoable(&self) -> bool {
        !matches!(
            self,
            Self::Erase { .. } | Self::Privacy { .. } | Self::Keychain { .. }
        )
    }
    pub fn root(&self) -> bool {
        match self {
            Self::Move { root, .. } | Self::Erase { root, .. } => *root,
            Self::Unload { system, .. } | Self::Disable { system, .. } => *system,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Head {
    pub id: u64,
    pub title: String,
    pub kind: String,
    pub mode: Mode,
    /// Identity of the app this was about, to explain or verify later.
    pub app: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Line {
    Kept {
        what: String,
        why: String,
    },
    Head(Head),
    Plan {
        n: usize,
        step: Step,
    },
    Done {
        n: usize,
        flags: u32,
        to: Option<PathBuf>,
    },
    Intent {
        n: usize,
        flags: u32,
        to: Option<PathBuf>,
    },
    Note {
        n: usize,
        meta: serde_json::Value,
    },
    Fail {
        n: usize,
        why: String,
    },
    Undone {
        n: usize,
    },
    End {
        state: Ending,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Ending {
    Finished,
    Cancelled,
    /// Owl or the Mac stopped midway; found on the next start.
    Interrupted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum State {
    Planned,
    Done,
    Failed(String),
    Undone,
}

#[derive(Clone, Debug, Serialize)]
pub struct Record {
    pub n: usize,
    pub step: Step,
    pub state: State,
    /// Lock flags to put back on undo.
    pub flags: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<serde_json::Value>,
    #[serde(skip)]
    pub intent: Option<(u32, Option<PathBuf>)>,
}

/// Only root may look into the vault, so Owl itself cannot tell. The helper can, on undo.
const IN_DOUBT: &str = "interrupted; unknown whether it moved to the vault";

impl Record {
    /// Did Owl stop before it learned whether the vault holds this?
    pub fn in_doubt(&self) -> bool {
        matches!(self.step, Step::Move { root: true, .. })
            && matches!(&self.state, State::Failed(w) if w == IN_DOUBT)
    }
    /// What became of this step, and why if it did not work.
    pub fn outcome(&self) -> (&'static str, Option<&str>) {
        let job = matches!(self.step, Step::Unload { .. } | Step::Disable { .. });
        match (&self.state, &self.step) {
            (State::Done, Step::Disable { .. }) => ("Turned off", None),
            (State::Done, Step::Unload { .. }) => ("Stopped", None),
            (State::Done, Step::Erase { .. }) => ("Erased", None),
            (State::Done, _) => ("Removed", None),
            (State::Undone, Step::Disable { .. }) => ("Turned on again", None),
            (State::Undone, Step::Unload { .. }) => ("Started again", None),
            (State::Undone, _) => ("Put back", None),
            (State::Failed(w), _) if w.starts_with("partially erased") => {
                ("Partially erased", Some(w))
            }
            (State::Failed(w), _) => (if job { "Not changed" } else { "Kept" }, Some(w)),
            (State::Planned, _) => ("Not started", None),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum UndoState {
    Full,
    Partial,
    None,
    Unknown,
}

#[derive(Clone, Debug, Serialize)]
pub struct Operation {
    #[serde(flatten)]
    pub head: Head,
    pub records: Vec<Record>,
    pub ending: Option<Ending>,
    pub kept: Vec<(String, String)>,
    #[serde(default)]
    pub corrupt: bool,
}

impl Operation {
    pub fn done(&self) -> impl Iterator<Item = &Record> {
        self.records.iter().filter(|r| r.state == State::Done)
    }
    /// What an undo tries to put back.
    pub fn returnable(&self) -> impl Iterator<Item = &Record> {
        self.records
            .iter()
            .filter(|r| r.step.undoable() && (r.state == State::Done || r.in_doubt()))
    }
    /// Did it stop before every step had an outcome?
    pub fn unsettled(&self) -> bool {
        self.ending.is_none() || self.records.iter().any(|r| r.state == State::Planned)
    }
    pub fn size(&self) -> u64 {
        self.done().map(|r| r.step.size()).sum()
    }
    pub fn can_undo(&self) -> bool {
        // After an erase, only registrations could come back, for files that are gone.
        !self.done().any(|r| matches!(r.step, Step::Erase { .. }))
            && self.returnable().next().is_some()
    }
    /// Checks on disk whether recovery copies still exist (Trash, vault, or already restored).
    pub fn undo_state(&self, env: &Env) -> UndoState {
        if !self.can_undo() {
            return UndoState::None;
        }
        let (mut avail, mut missing, mut unknown) = (0usize, 0usize, 0usize);
        for r in self.returnable() {
            match &r.step {
                Step::Move { root: true, .. } => {
                    let vault = env.s(crate::helper::VAULT);
                    let batch = vault.join(self.head.id.to_string());
                    match fs::read_dir(&vault) {
                        Ok(_) => {
                            if batch.exists() {
                                avail += 1;
                            } else {
                                missing += 1;
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => missing += 1,
                        Err(_) => unknown += 1,
                    }
                }
                Step::Move { from, to, id, .. } => {
                    let check_parent = |p: &Path| {
                        p.parent()
                            .map(fs::metadata)
                            .transpose()
                            .map(|_| ())
                            .is_err_and(|e| e.kind() != io::ErrorKind::NotFound)
                    };
                    if FileId::of(to) == Some(*id) {
                        avail += 1;
                    } else if FileId::of(from) == Some(*id) {
                        missing += 1;
                    } else if check_parent(to) || check_parent(from) {
                        unknown += 1;
                    } else {
                        missing += 1;
                    }
                }
                _ => avail += 1,
            }
        }
        match (avail, missing, unknown) {
            (0, _, u) if u > 0 => UndoState::Unknown,
            (0, _, 0) => UndoState::None,
            (_, 0, 0) => UndoState::Full,
            _ => UndoState::Partial,
        }
    }
    pub fn needs_root(&self) -> bool {
        self.returnable().any(|r| r.step.root())
    }
    /// Removed files whose copy is gone from the Trash, or from the vault when there is none any more.
    pub fn emptied(&self, vault: bool) -> usize {
        self.done()
            .filter(|r| match &r.step {
                Step::Move { root: true, .. } => !vault,
                Step::Move { to, id, .. } => FileId::of(to) != Some(*id),
                _ => false,
            })
            .count()
    }
    pub fn status(&self) -> String {
        let switch = |r: &&Record| matches!(r.step, Step::Disable { .. });
        let off = self.done().filter(switch).count();
        let (done, undone) = (
            self.done().filter(|r| r.step.counts()).count() - off,
            self.records
                .iter()
                .filter(|r| r.state == State::Undone && r.step.counts())
                .count(),
        );
        let failed = self
            .records
            .iter()
            .filter(|r| matches!(r.state, State::Failed(_)))
            .count()
            + self.kept.len();
        let mut v = Vec::new();
        if off > 0 {
            v.push(format!("{off} turned off"));
        }
        if undone > 0 && done > 0 && !self.can_undo() {
            v.push(format!("{done} cannot be put back"));
        } else if done > 0 {
            v.push(if self.head.mode == Mode::Erase {
                format!("{done} erased")
            } else {
                format!("{done} removed")
            });
        }
        if undone > 0 {
            v.push(format!("{undone} put back"));
        }
        if failed > 0 {
            v.push(if self.records.iter().all(|r| switch(&r)) {
                format!("{failed} not turned off")
            } else {
                format!("{failed} not removed")
            });
        }
        match self.ending {
            Some(Ending::Cancelled) => v.push("cancelled".into()),
            Some(Ending::Interrupted) => v.push("interrupted".into()),
            _ => {}
        }
        if self.corrupt {
            v.push("history damaged".into());
        }
        if v.is_empty() {
            "nothing changed".into()
        } else {
            v.join(", ")
        }
    }
}

fn dir(env: &Env) -> PathBuf {
    env.data.join("history")
}

fn file(env: &Env, id: u64) -> PathBuf {
    dir(env).join(format!("{id}.jsonl"))
}

pub struct Log {
    f: File,
}

impl Log {
    /// Writes the complete plan and makes sure it reached the disk. When this fails, nothing may be changed.
    pub fn begin(env: &Env, head: &Head, steps: &[Step]) -> io::Result<Self> {
        let d = crate::settings::storage::directory(&dir(env), true)?;
        let name = fsutil::cstr(format!("{}.jsonl", head.id))?;
        let f = crate::settings::storage::open_in(
            &d,
            &name,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_APPEND,
        )?;
        let mut l = Self { f };
        let mut b = serde_json::to_vec(&Line::Head(head.clone()))?;
        for (n, step) in steps.iter().enumerate() {
            b.push(b'\n');
            serde_json::to_writer(
                &mut b,
                &Line::Plan {
                    n,
                    step: step.clone(),
                },
            )?;
        }
        b.push(b'\n');
        let r =
            l.f.write_all(&b)
                .and_then(|()| {
                    // SAFETY: plain fcntl on an owned descriptor. F_FULLFSYNC also flushes the drive's cache.
                    if unsafe { libc::fcntl(l.f.as_raw_fd(), libc::F_FULLFSYNC) } == 0 {
                        Ok(())
                    } else {
                        l.f.sync_all()
                    }
                })
                .and_then(|()| d.sync_all());
        if let Err(e) = r {
            // SAFETY: directory descriptor and name remain valid for unlinkat.
            unsafe { libc::unlinkat(d.as_raw_fd(), name.as_ptr(), 0) };
            return Err(e);
        }
        Ok(l)
    }

    pub fn reopen(env: &Env, id: u64) -> io::Result<Self> {
        let d = crate::settings::storage::directory(&dir(env), false)?;
        let name = fsutil::cstr(format!("{id}.jsonl"))?;
        let mut f = crate::settings::storage::open_in(&d, &name, libc::O_RDWR | libc::O_APPEND)?;
        // A crash may have cut the last line short. Such a piece says nothing and would count as
        // damage for good, so it goes; a line that only lacks its end is completed.
        let mut b = Vec::new();
        f.read_to_end(&mut b)?;
        let end = b.iter().rposition(|c| *c == b'\n').map_or(0, |i| i + 1);
        if end > 0 && end < b.len() {
            if serde_json::from_slice::<Line>(&b[end..]).is_ok() {
                f.write_all(b"\n")?;
            } else {
                f.set_len(end as u64)?;
            }
        }
        Ok(Self { f })
    }

    fn put(&mut self, l: &Line) -> io::Result<()> {
        let mut b = serde_json::to_vec(l)?;
        b.push(b'\n');
        self.f.write_all(&b)?;
        self.f.sync_data()
    }
    pub fn kept(&mut self, what: &str, why: &str) -> io::Result<()> {
        self.put(&Line::Kept {
            what: what.into(),
            why: why.into(),
        })
    }
    pub fn intent(&mut self, n: usize, flags: u32, to: Option<PathBuf>) -> io::Result<()> {
        self.put(&Line::Intent { n, flags, to })
    }
    pub fn done(&mut self, n: usize, flags: u32, to: Option<PathBuf>) -> io::Result<()> {
        self.put(&Line::Done { n, flags, to })
    }
    pub fn note(&mut self, n: usize, meta: serde_json::Value) -> io::Result<()> {
        self.put(&Line::Note { n, meta })
    }
    pub fn fail(&mut self, n: usize, why: &str) -> io::Result<()> {
        self.put(&Line::Fail { n, why: why.into() })
    }
    pub fn undone(&mut self, n: usize) -> io::Result<()> {
        self.put(&Line::Undone { n })
    }
    pub fn end(&mut self, state: Ending) -> io::Result<()> {
        self.put(&Line::End { state })?;
        self.f.sync_data()
    }
}

pub fn new_id(env: &Env) -> u64 {
    let mut id = fsutil::now_ms();
    while file(env, id).exists() {
        id += 1;
    }
    id
}

fn parse_bytes(bytes: &[u8]) -> Option<Operation> {
    let mut op: Option<Operation> = None;
    let complete_end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let has_tail = complete_end < bytes.len();
    for raw in bytes[..complete_end].split(|b| *b == b'\n') {
        if raw.is_empty() {
            continue;
        }
        let Ok(line_str) = std::str::from_utf8(raw) else {
            if let Some(o) = op.as_mut() {
                o.corrupt = true;
            }
            continue;
        };
        let Ok(l) = serde_json::from_str::<Line>(line_str) else {
            if let Some(o) = op.as_mut() {
                o.corrupt = true;
            }
            continue;
        };
        if let Line::Head(head) = l {
            op = Some(Operation {
                head,
                records: Vec::new(),
                ending: None,
                kept: vec![],
                corrupt: false,
            });
            continue;
        }
        let o = op.as_mut()?;
        let at = |n: usize, o: &mut Operation, f: &dyn Fn(&mut Record)| {
            if let Some(r) = o.records.iter_mut().find(|r| r.n == n) {
                f(r);
            }
        };
        match l {
            Line::Head(_) => {}
            Line::Kept { what, why } => o.kept.push((what, why)),
            Line::Plan { n, step } => o.records.push(Record {
                n,
                step,
                state: State::Planned,
                flags: 0,
                meta: None,
                intent: None,
            }),
            Line::Intent { n, flags, to } => at(n, o, &|r| {
                r.intent = Some((flags, to.clone()));
                if let (Step::Move { to: dst, .. }, Some(t)) = (&mut r.step, &to) {
                    dst.clone_from(t);
                }
            }),
            Line::Note { n, meta } => {
                if let Some(r) = o.records.iter_mut().find(|r| r.n == n) {
                    r.meta = Some(meta);
                }
            }
            Line::Done { n, flags, to: real } => at(n, o, &|r| {
                r.state = State::Done;
                r.flags = flags;
                if let (Step::Move { to, .. }, Some(t)) = (&mut r.step, &real) {
                    to.clone_from(t);
                }
            }),
            Line::Fail { n, why } => at(n, o, &|r| r.state = State::Failed(why.clone())),
            Line::Undone { n } => at(n, o, &|r| r.state = State::Undone),
            Line::End { state } => o.ending = Some(state),
        }
    }
    if has_tail && let Some(o) = op.as_mut() {
        o.corrupt = true;
    }
    op
}

pub fn load(env: &Env, id: u64) -> Option<Operation> {
    parse_bytes(&fs::read(file(env, id)).ok()?)
}

/// All operations, newest first.
pub fn all(env: &Env) -> Vec<Operation> {
    let mut v: Vec<Operation> = fsutil::list(&dir(env))
        .into_iter()
        .filter(|p| fsutil::ext(p) == "jsonl")
        .filter_map(|p| parse_bytes(&fs::read(p).ok()?))
        .collect();
    v.sort_by_key(|o| std::cmp::Reverse(o.head.id));
    v
}

pub(crate) fn forget_unlocked(env: &Env, id: u64) -> io::Result<()> {
    fs::remove_file(file(env, id))
}

pub fn forget(env: &Env, id: u64) -> io::Result<()> {
    let Some(_lock) = Lock::take(env) else {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Owl is already changing something. Try again when it is done",
        ));
    };
    forget_unlocked(env, id)
}

/// History may have been copied in from another Mac or another sandbox.
pub(crate) fn local_path(env: &Env, p: &Path) -> bool {
    env.rel(p).is_some_and(|rel| {
        !rel.as_os_str().is_empty()
            && rel
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
    })
}

/// Settles operations that never finished, by looking at what is on disk.
pub fn recover(env: &Env) -> Vec<Operation> {
    let mut found = Vec::new();
    let _lock = match Lock::take(env) {
        Some(l) => l,
        None => return found, // another Owl process is working right now
    };
    for op in all(env).into_iter().filter(Operation::unsettled) {
        let Ok(mut log) = Log::reopen(env, op.head.id) else {
            continue;
        };
        for r in op.records.iter().filter(|r| r.state == State::Planned) {
            let _ = match &r.step {
                Step::Move {
                    from, to, id, root, ..
                } => {
                    let (flags, real_to) = r
                        .intent
                        .as_ref()
                        .map(|(f, p)| (*f, p.clone().unwrap_or_else(|| to.clone())))
                        .unwrap_or((0, to.clone()));
                    let unreadable = |p: &Path| {
                        p.parent()
                            .map(fs::read_dir)
                            .transpose()
                            .is_err_and(|e| e.kind() != io::ErrorKind::NotFound)
                    };
                    if FileId::of(from) == Some(*id) {
                        log.fail(r.n, "interrupted before it was removed")
                    } else if !root && FileId::of(&real_to) == Some(*id) {
                        log.done(r.n, flags, Some(real_to))
                    } else if *root {
                        log.fail(r.n, IN_DOUBT)
                    } else if unreadable(from) || unreadable(&real_to) {
                        log.fail(r.n, "interrupted; could not verify the Trash copy")
                    } else {
                        log.fail(r.n, "interrupted; unknown whether it is in the Trash")
                    }
                }
                Step::Erase { path, .. } if !local_path(env, path) => {
                    log.fail(r.n, crate::sys::HOST_DISABLED)
                }
                Step::Erase { path, id, .. } => {
                    let parent_unreadable = path
                        .parent()
                        .map(fs::read_dir)
                        .transpose()
                        .is_err_and(|e| e.kind() != io::ErrorKind::NotFound);
                    if parent_unreadable {
                        log.fail(r.n, "interrupted; could not verify after interruption")
                    } else {
                        // The eraser first renames its target aside. Put a half-erased one back in view.
                        let aside = path
                            .parent()
                            .map(fsutil::list)
                            .unwrap_or_default()
                            .into_iter()
                            .find(|p| {
                                fsutil::name(p).starts_with(".owl-erase-")
                                    && FileId::of(p) == Some(*id)
                            });
                        if let Some(a) = &aside
                            && FileId::of(path).is_none()
                            && let (Ok(f), Ok(t)) =
                                (crate::fdops::Spot::open(a), crate::fdops::Spot::open(path))
                        {
                            let _ = crate::fdops::move_exact(&f, &t, *id);
                        }
                        if aside.is_some() || FileId::of(path) == Some(*id) {
                            log.fail(
                                r.n,
                                "partially erased: interrupted before it was completely erased",
                            )
                        } else {
                            log.fail(
                                r.n,
                                "interrupted; target is absent and could not be verified",
                            )
                        }
                    }
                }
                _ => log.fail(r.n, "interrupted; not known whether it was done"),
            };
        }
        if op.ending.is_none() {
            let _ = log.end(Ending::Interrupted);
        }
        found.extend(load(env, op.head.id));
    }
    found
}

/// Only one Owl process may change things at a time. Released when dropped, or by the kernel after a crash.
pub struct Lock(#[allow(dead_code)] File);

impl Lock {
    pub fn take(env: &Env) -> Option<Self> {
        let d = crate::settings::storage::directory(&env.data, true).ok()?;
        let f =
            crate::settings::storage::open_in(&d, c"lock", libc::O_WRONLY | libc::O_CREAT).ok()?;
        // A process started at this very moment may hold a copy of the descriptor for an instant.
        for _ in 0..20 {
            if f.try_lock().is_ok() {
                return Some(Self(f));
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        None
    }
}
