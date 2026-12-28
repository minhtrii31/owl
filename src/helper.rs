//! What runs as root. Deliberately small.
//!
//! It accepts a short list of request types, never a command. It trusts neither
//! the caller nor the paths: every item passes the safety gate again here, must
//! be the version the user approved down to the last file inside, and is moved
//! through descriptors that refuse symlinks. Restoring uses only the vault's own root-owned index.
use crate::env::Env;
use crate::fdops::{self, Spot};
use crate::fsutil::{FileId, name, precious_name};
use crate::run;
use crate::safety::{Guard, Scope};
use crate::tree::Tree;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, Read, Write};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

pub const VERSION: u32 = 2;
const INDEX: &str = "index.jsonl";
pub const VAULT: &str = "Library/Application Support/Owl Vault";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RootItem {
    pub n: usize,
    pub path: PathBuf,
    pub id: FileId,
    pub scope: Scope,
    /// `Tree::digest` of what the user approved.
    pub version: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RootJob {
    pub n: usize,
    pub label: String,
    pub plist: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Task {
    FlushDns,
    RebuildSpotlight,
    ThinSnapshots,
    RestartTouchBar,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Ask {
    /// Stop jobs, then move items into the vault (`keep`) or erase them.
    Remove {
        batch: u64,
        keep: bool,
        jobs: Vec<RootJob>,
        items: Vec<RootItem>,
    },
    Restore {
        batch: u64,
    },
    /// Permanently delete vault batches, or the whole vault.
    DropVault {
        batches: Option<Vec<u64>>,
    },
    Disable {
        job: RootJob,
    },
    Enable {
        job: RootJob,
    },
    Task {
        task: Task,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Answer {
    Hello {
        version: u32,
    },
    Item {
        n: usize,
        ok: bool,
        why: String,
        flags: u32,
    },
    End {
        ok: bool,
        why: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Kept {
    n: usize,
    from: PathBuf,
    id: FileId,
    flags: u32,
    job: Option<RootJob>,
    /// Was the job running? Older indexes do not say, and started every one of them.
    #[serde(default = "yes")]
    loaded: bool,
    /// The folder it was in, which may be gone when it comes back. Older indexes do not say.
    #[serde(default)]
    parent: Option<fdops::Owner>,
}

fn yes() -> bool {
    true
}

/// A vault folder this process made: its descriptor, its index and the numbers used in it.
struct Batch {
    dir: OwnedFd,
    index: fs::File,
    used: HashSet<usize>,
}

impl Batch {
    fn note(&mut self, k: &Kept) -> Result<(), String> {
        if !self.used.insert(k.n) {
            return Err("the request names it twice".into());
        }
        let mut b = serde_json::to_vec(k).map_err(|e| e.to_string())?;
        b.push(b'\n');
        self.index
            .write_all(&b)
            .and_then(|()| self.index.sync_all())
            .map_err(|e| format!("cannot write the vault index: {e}"))
    }
}

pub struct Root {
    pub env: Env,
    guard: Guard,
    batches: RefCell<HashMap<u64, Batch>>,
}

impl Root {
    pub fn new(env: Env) -> Self {
        let guard = Guard::new(&env);
        Self {
            env,
            guard,
            batches: RefCell::default(),
        }
    }

    fn vault(&self) -> PathBuf {
        self.env.s(VAULT)
    }

    fn batch_dir(&self, b: u64) -> PathBuf {
        self.vault().join(b.to_string())
    }

    pub fn handle(&self, ask: Ask, say: &mut dyn FnMut(Answer)) {
        let r = match ask {
            Ask::Remove {
                batch,
                keep,
                jobs,
                items,
            } => self.remove(batch, keep, &jobs, &items, say),
            Ask::Restore { batch } => self.restore(batch, say),
            Ask::DropVault { batches } => self.drop_vault(batches),
            Ask::Disable { job } => self.switch(&job, false),
            Ask::Enable { job } => self.switch(&job, true),
            Ask::Task { task } => self.task(task),
        };
        say(match r {
            Ok(()) => Answer::End {
                ok: true,
                why: String::new(),
            },
            Err(why) => Answer::End { ok: false, why },
        });
    }

    /// The job file must be a third-party daemon whose own label is the one named.
    fn check_job(&self, j: &RootJob) -> Result<(), String> {
        let place = [
            self.env.s("Library/LaunchDaemons"),
            self.env.s("Library/LaunchAgents"),
        ];
        if !j
            .plist
            .parent()
            .is_some_and(|p| place.iter().any(|x| x == p))
        {
            return Err("it is not in a launchd folder".into());
        }
        self.guard.check(&j.plist, Scope::Uninstall)?;
        let label = plist::Value::from_file(&j.plist).ok().and_then(|v| {
            v.as_dictionary()?
                .get("Label")?
                .as_string()
                .map(str::to_owned)
        });
        if label.as_deref() != Some(j.label.as_str()) || crate::safety::is_apple(&j.label) {
            return Err("its label does not match its file".into());
        }
        Ok(())
    }

    fn launchctl(&self, args: &[&str]) -> Result<(), String> {
        if !self.env.live {
            return Ok(());
        }
        let o = run::tool("/bin/launchctl", args);
        // 3: no such process, 113: not found, 36/37: already in progress or done.
        if o.ok() || matches!(o.code, 3 | 36 | 37 | 113) {
            Ok(())
        } else {
            Err(o.reason())
        }
    }

    fn start(&self, j: &RootJob) -> Result<(), String> {
        self.launchctl(&["bootstrap", "system", &j.plist.to_string_lossy()])
            .or_else(|e| {
                // A job that is loaded already gives a general error.
                if crate::services::system_loaded(&self.env, &j.label) {
                    Ok(())
                } else {
                    Err(e)
                }
            })
    }

    fn remove(
        &self,
        batch: u64,
        keep: bool,
        jobs: &[RootJob],
        items: &[RootItem],
        say: &mut dyn FnMut(Answer),
    ) -> Result<(), String> {
        let mut open = self.batches.borrow_mut();
        let mut kept = if keep {
            Some(match open.entry(batch) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => e.insert(self.new_batch(batch)?),
            })
        } else {
            None
        };
        let mut stopped = Vec::new();
        for j in jobs {
            let r = self.check_job(j).and_then(|()| {
                let id = FileId::of(&j.plist).ok_or("it no longer exists")?;
                let loaded = crate::services::system_loaded(&self.env, &j.label);
                if let Some(b) = &mut kept {
                    b.note(&Kept {
                        n: j.n,
                        from: j.plist.clone(),
                        id,
                        flags: 0,
                        job: Some(j.clone()),
                        loaded,
                        parent: None,
                    })?;
                }
                self.launchctl(&["bootout", &format!("system/{}", j.label)])?;
                Ok((id, loaded))
            });
            stopped.push((j, r));
        }
        let mut any = false;
        for it in items {
            let r = self.take(it, kept.as_deref_mut());
            any |= r.is_ok();
            let (ok, why, flags) = match r {
                Ok(f) => (true, String::new(), f),
                Err(e) => (false, e, 0),
            };
            say(Answer::Item {
                n: it.n,
                ok,
                why,
                flags,
            });
        }
        // A service whose file could not go keeps running, as before.
        for (j, r) in stopped {
            let r = r.and_then(|(id, loaded)| {
                let stays = items.iter().any(|i| j.plist.starts_with(&i.path))
                    && FileId::of(&j.plist) == Some(id);
                if !stays {
                    return Ok(());
                }
                if loaded {
                    self.start(j).map_err(|e| {
                        format!("its file stayed, and it could not be started again: {e}")
                    })?;
                }
                Err("its file stayed, so it was left as it was".into())
            });
            any |= r.is_ok();
            say(Answer::Item {
                n: j.n,
                ok: r.is_ok(),
                why: r.err().unwrap_or_default(),
                flags: 0,
            });
        }
        // Nothing was taken, so nothing needs keeping. A file that could not be moved back does.
        let empty = !any
            && kept.is_some_and(|b| {
                fdops::names(&b.dir)
                    .is_ok_and(|v| v.iter().all(|n| n.to_bytes() == INDEX.as_bytes()))
            });
        if empty {
            open.remove(&batch);
            self.drop_vault(Some(vec![batch]))?;
        }
        Ok(())
    }

    /// Moves one item into the vault, or erases it, if it is still exactly what was approved.
    fn take(&self, it: &RootItem, kept: Option<&mut Batch>) -> Result<u32, String> {
        if !matches!(it.scope, Scope::Uninstall | Scope::Clean) {
            return Err("this action does not run as administrator".into());
        }
        self.guard.check(&it.path, it.scope)?;
        let from = Spot::exact(&it.path).map_err(|e| e.to_string())?;
        // Read here, as root: the caller's word for what is inside is not enough.
        let tree = Tree::read(&from, &|| false).map_err(|e| e.to_string())?;
        if tree.id() != it.id || tree.digest() != it.version {
            return Err(fdops::CHANGED.into());
        }
        if let Some(what) = precious_name(&name(&it.path)).or(tree.precious().map(|p| p.1))
            && (it.scope == Scope::Clean || what != "a Git repository")
        {
            return Err(format!("it contains {what}"));
        }
        let Some(b) = kept else {
            return tree
                .erase(&from, &|| false)
                .map(|()| 0)
                .map_err(|e| e.to_string());
        };
        let to = Spot::inside(&b.dir, &it.n.to_string()).map_err(|e| e.to_string())?;
        // The index is believed when restoring, so nothing false may enter it. The entry comes
        // before the move: a crash after it can still be undone.
        b.note(&Kept {
            n: it.n,
            from: it.path.clone(),
            id: it.id,
            flags: from.stat().map(|s| s.st_flags).unwrap_or(0),
            job: None,
            loaded: false,
            parent: fdops::Owner::of(&from.dir).ok(),
        })?;
        let flags = fdops::move_exact(&from, &to, it.id).map_err(|e| match e.raw_os_error() {
            Some(libc::EXDEV) => "it is on another disk, which the vault cannot hold".into(),
            _ => e.to_string(),
        })?;
        // In the vault nobody else can reach it any more, so this look is the final one.
        if let Err(e) = tree.moved_to(&to) {
            return Err(match fdops::move_exact(&to, &from, it.id) {
                Ok(_) => {
                    fdops::relock(&from, it.id, flags);
                    e.to_string()
                }
                Err(back) => format!("{e}. It is in the vault and could not go back: {back}"),
            });
        }
        Ok(flags)
    }

    /// The vault, which must belong to root and be closed to everyone else. Administrators may
    /// rename things next to it, so this is verified on the open folder, every time.
    fn open_vault(&self) -> Result<OwnedFd, String> {
        let v =
            fdops::open_dir(&self.vault()).map_err(|e| format!("cannot open the vault: {e}"))?;
        if fdops::private(&v) {
            Ok(v)
        } else {
            Err("the vault folder has an unexpected owner or permissions".into())
        }
    }

    fn new_batch(&self, batch: u64) -> Result<Batch, String> {
        let e = |e: std::io::Error| format!("cannot open the vault: {e}");
        fdops::make_dirs(&self.vault(), 0o700).map_err(e)?;
        // Fails when the folder exists, so an earlier operation cannot be added to.
        let dir = fdops::new_dir(&self.open_vault()?, &batch.to_string(), 0o700).map_err(e)?;
        let index = fdops::sub_file(&dir, INDEX, true).map_err(e)?;
        Ok(Batch {
            dir,
            index,
            used: HashSet::new(),
        })
    }

    fn kept(&self, batch: u64) -> Result<(OwnedFd, Vec<Kept>), String> {
        const GONE: &str = "the vault no longer holds this operation";
        let dir = fdops::sub_dir(&self.open_vault()?, &batch.to_string()).map_err(|_| GONE)?;
        let mut f = fdops::sub_file(&dir, INDEX, false).map_err(|_| GONE)?;
        if !fdops::private(&dir) || !fdops::private(&f) {
            return Err("the vault index has an unexpected owner or permissions".into());
        }
        let mut t = String::new();
        f.read_to_string(&mut t).map_err(|e| e.to_string())?;
        let v: Vec<Kept> = t
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        if v.is_empty() {
            return Err(GONE.into());
        }
        Ok((dir, v))
    }

    fn restore(&self, batch: u64, say: &mut dyn FnMut(Answer)) -> Result<(), String> {
        let (dir, kept) = self.kept(batch)?;
        let mut left = 0;
        for k in kept.iter().filter(|k| k.job.is_none()).rev() {
            let r = (|| -> Result<(), String> {
                if FileId::of(&k.from) == Some(k.id) {
                    return Ok(()); // it never left
                }
                self.guard
                    .check_path(&k.from, Scope::Uninstall, false)
                    .or_else(|_| self.guard.check_path(&k.from, Scope::Clean, false))?;
                let from = Spot::inside(&dir, &k.n.to_string()).map_err(|e| e.to_string())?;
                // Owl removes a developer's folder once it is empty.
                if let Some(p) = k.from.parent() {
                    fdops::remake(p, k.parent)
                        .map_err(|e| format!("its folder could not be made again: {e}"))?;
                }
                let to = Spot::open(&k.from).map_err(|e| e.to_string())?;
                fdops::move_exact(&from, &to, k.id).map_err(|e| {
                    if e.raw_os_error() == Some(libc::EEXIST) {
                        "something new is in its place".into()
                    } else {
                        e.to_string()
                    }
                })?;
                fdops::relock(&to, k.id, k.flags);
                Ok(())
            })();
            left += usize::from(r.is_err());
            say(Answer::Item {
                n: k.n,
                ok: r.is_ok(),
                why: r.err().unwrap_or_default(),
                flags: 0,
            });
        }
        for (j, loaded) in kept
            .iter()
            .filter_map(|k| Some((k.job.as_ref()?, k.loaded)))
        {
            let r = self
                .check_job(j)
                .and_then(|()| if loaded { self.start(j) } else { Ok(()) });
            say(Answer::Item {
                n: j.n,
                ok: r.is_ok(),
                why: r.err().unwrap_or_default(),
                flags: 0,
            });
        }
        if left == 0 {
            self.drop_vault(Some(vec![batch]))
        } else {
            Ok(())
        }
    }

    fn drop_vault(&self, batches: Option<Vec<u64>>) -> Result<(), String> {
        let targets = match batches {
            Some(b) => b.into_iter().map(|b| self.batch_dir(b)).collect(),
            None => vec![self.vault()],
        };
        if FileId::of(&self.vault()).is_none() {
            return Ok(());
        }
        self.open_vault()?;
        for t in targets {
            let Some(id) = FileId::of(&t) else { continue };
            let s = Spot::exact(&t).map_err(|e| e.to_string())?;
            fdops::erase_exact(&s, id, &|| false).map_err(|e| format!("{}: {e}", name(&t)))?;
        }
        // Leaves no empty vault behind. This fails, as it should, while anything is in it.
        let _ = fs::remove_dir(self.vault());
        Ok(())
    }

    fn switch(&self, j: &RootJob, on: bool) -> Result<(), String> {
        self.check_job(j)?;
        let t = format!("system/{}", j.label);
        if on {
            self.launchctl(&["enable", &t])?;
            self.start(j)
        } else {
            self.launchctl(&["disable", &t])?;
            self.launchctl(&["bootout", &t])
        }
    }

    fn task(&self, t: Task) -> Result<(), String> {
        if !self.env.live {
            return Ok(());
        }
        let steps: &[(&str, &[&str])] = match t {
            Task::FlushDns => &[
                ("/usr/bin/dscacheutil", &["-flushcache"]),
                ("/usr/bin/killall", &["-HUP", "mDNSResponder"]),
            ],
            // The user's files are on the data volume, which has an index of its own.
            Task::RebuildSpotlight => &[(
                "/usr/bin/mdutil",
                &["-E", "/", crate::maintenance::DATA_VOLUME],
            )],
            Task::ThinSnapshots => &[(
                "/usr/bin/tmutil",
                &["thinlocalsnapshots", "/", "999999999999", "4"],
            )],
            // launchd starts both again at once.
            Task::RestartTouchBar => &[("/usr/bin/killall", &["TouchBarServer", "ControlStrip"])],
        };
        for (tool, args) in steps {
            let o = run::tool_in(tool, args, None, std::time::Duration::from_secs(300));
            if !o.ok() {
                return Err(o.reason());
            }
        }
        Ok(())
    }
}

/// The user who asked. Root learns this from the kernel or sudo, not from the request.
fn caller() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: getuid never fails.
    let real = unsafe { libc::getuid() };
    if real != 0 {
        return Some(real);
    }
    std::env::var("SUDO_UID")
        .ok()
        .and_then(|s| s.parse().ok())
        .or_else(|| fs::metadata("/dev/console").ok().map(|m| m.uid()))
        .filter(|u| *u >= 500)
}

pub fn main() -> i32 {
    // SAFETY: getuid family never fails.
    if unsafe { libc::geteuid() } != 0 {
        eprintln!(
            "owl-helper is started by Owl after you enter an administrator password. It does nothing on its own."
        );
        return 2;
    }
    let Some(uid) = caller() else { return 3 };
    let Some(home) = crate::env::home_of(uid) else {
        return 3;
    };
    // Become root completely, so tools started from here behave.
    // SAFETY: allowed for effective uid 0.
    unsafe {
        if libc::setgid(0) != 0 || libc::setuid(0) != 0 {
            return 3;
        }
        libc::umask(0o077);
    }
    let env = Env {
        home,
        root: Path::new("/").into(),
        live: true,
        uid,
        data: PathBuf::from("/private/var/root/.owl-none"),
        own: vec![Path::new("/").join(VAULT)],
        exclusions: Default::default(),
    };
    let root = Root::new(env);
    let out = std::io::stdout();
    let mut say = |a: Answer| {
        let mut o = out.lock();
        let _ = serde_json::to_writer(&mut o, &a);
        let _ = o.write_all(b"\n");
        let _ = o.flush();
    };
    say(Answer::Hello { version: VERSION });
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        match serde_json::from_str::<Ask>(&line) {
            Ok(a) => root.handle(a, &mut say),
            Err(e) => say(Answer::End {
                ok: false,
                why: format!("request not understood: {e}"),
            }),
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// scripts/fixture.py writes this by hand.
    #[test]
    fn understands_the_request_of_the_test_script() {
        let a = r#"{"Remove": {"batch": 1, "keep": true, "jobs": [], "items": [{"n": 0, "path": "/x",
            "id": {"dev": 1, "ino": 2}, "scope": "Uninstall", "version": "00"}]}}"#;
        assert!(matches!(
            serde_json::from_str(a),
            Ok(Ask::Remove { keep: true, items, .. }) if items[0].id.ino == 2
        ));
        // An older app that sends no version gets nothing done.
        assert!(serde_json::from_str::<Ask>(&a.replace(r#", "version": "00""#, "")).is_err());
    }
}
