//! What takes up space: a size tree of any folder, large and old files, duplicates, volumes.
use crate::env::Env;
use crate::fsutil::{self, Ctl, FileId, Kind};
use crate::hash;
use crate::item::Item;
use crate::ops::Failure;
use crate::safety::Scope;
use rayon::prelude::*;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::Ordering::Relaxed;

/// Files below this are summed per folder, which keeps the tree of a full disk small.
const SMALL: u64 = 32 * 1024;

#[derive(Clone, Debug, Default)]
pub struct Node {
    pub name: OsString,
    pub size: u64,
    pub files: u64,
    pub dir: bool,
    pub denied: bool,
    /// Tells a folder from another one that took its name.
    pub ino: u64,
    /// Count and size of files too small to list.
    pub small: (u32, u64),
    pub kids: Vec<Node>,
}

impl Node {
    fn sum(&mut self) {
        self.kids.sort_by_key(|k| std::cmp::Reverse(k.size));
        self.size = self.kids.iter().map(|k| k.size).sum::<u64>() + self.small.1;
        self.files = self
            .kids
            .iter()
            .map(|k| if k.dir { k.files } else { 1 })
            .sum::<u64>()
            + u64::from(self.small.0);
    }
    /// The node at a path relative to this one.
    pub fn at(&self, rel: &Path) -> Option<&Node> {
        rel.components()
            .try_fold(self, |n, c| n.kids.iter().find(|k| k.name == c.as_os_str()))
    }
    fn at_mut(&mut self, rel: &Path) -> Option<&mut Node> {
        rel.components().try_fold(self, |n, c| {
            n.kids.iter_mut().find(|k| k.name == c.as_os_str())
        })
    }
    pub fn denied_below(&self) -> u64 {
        u64::from(self.denied) + self.kids.iter().map(Node::denied_below).sum::<u64>()
    }
}

/// Which folders and disks a search covers.
struct Area {
    devs: Vec<u64>,
    skip: Vec<PathBuf>,
    /// Folders that belong to other apps. Without Full Disk Access macOS would ask
    /// the user about each one and then mostly refuse, so they count as unreadable.
    private: Vec<PathBuf>,
    /// Where more such folders may be, recognized by a mark. None with Full Disk Access.
    lib: Option<PathBuf>,
}

impl Area {
    fn new(env: &Env, root: &Path) -> Self {
        let mut a = Self {
            devs: FileId::of(root).map(|i| i.dev).into_iter().collect(),
            skip: vec![],
            private: vec![],
            lib: None,
        };
        if root == Path::new("/") {
            // The startup disk is two volumes joined by firmlinks; count each file once.
            a.devs
                .extend(FileId::of(Path::new("/System/Volumes/Data")).map(|i| i.dev));
            a.skip = ["/System/Volumes", "/Volumes", "/dev"]
                .map(PathBuf::from)
                .into();
        }
        if !env.full_disk_access() {
            // The photo library, Music and TV ask for a permission of their own.
            let media = fsutil::list(&env.h("Pictures"))
                .into_iter()
                .filter(|p| fsutil::precious_name(&fsutil::name(p)).is_some());
            a.private = crate::item::PRIVATE
                .iter()
                .chain(&[".Trash", "Music/Music", "Music/iTunes", "Movies/TV"])
                .map(|d| env.h(d))
                .chain(media)
                .collect();
            a.lib = Some(env.h("Library"));
        }
        a
    }

    fn closed(&self, p: &Path) -> bool {
        self.private.iter().any(|s| s == p)
            || self
                .lib
                .as_ref()
                .is_some_and(|l| p.starts_with(l) && crate::item::guarded(p))
    }

    /// The contents of a folder, without other disks. An error when macOS does not allow it.
    fn list(&self, p: &Path, ctl: &Ctl) -> std::io::Result<Vec<fsutil::Entry>> {
        if ctl.stopped() || self.skip.iter().any(|s| s == p) {
            return Ok(vec![]);
        }
        if self.closed(p) {
            return Err(std::io::Error::from_raw_os_error(libc::EPERM));
        }
        let mut v = match fsutil::read_dir(p) {
            // Deleted while Owl was looking.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
            r => r?,
        };
        ctl.seen.fetch_add(v.len() as u64, Relaxed);
        // Entering a folder that is only online would download it.
        v.retain(|e| {
            self.devs.contains(&e.id.dev)
                && !(e.kind == Kind::Dir && e.flags & fsutil::SF_DATALESS != 0)
        });
        Ok(v)
    }
}

#[derive(Default)]
struct LinkMap {
    /// Under which path each multi-link inode is currently counted.
    owner: HashMap<FileId, PathBuf>,
    /// All known paths referencing each multi-link inode (for reassigning on single-side refresh).
    paths: HashMap<FileId, HashSet<PathBuf>>,
}

type Links = Mutex<LinkMap>;

pub struct Tree {
    pub root: PathBuf,
    pub node: Node,
    area: Area,
    /// Under which of its names each file with several was counted.
    links: Links,
}

pub fn scan(env: &Env, root: &Path, ctl: &Ctl) -> std::io::Result<Tree> {
    fsutil::read_dir(root)?;
    let mut t = Tree {
        root: root.into(),
        node: Node::default(),
        area: Area::new(env, root),
        links: Mutex::default(),
    };
    let name = root.file_name().unwrap_or(root.as_os_str()).to_owned();
    let ino = FileId::of(root).map_or(0, |i| i.ino);
    t.node = dir(&t.area, &t.links, root, name, ino, ctl);
    Ok(t)
}

fn dir(area: &Area, links: &Links, p: &Path, name: OsString, ino: u64, ctl: &Ctl) -> Node {
    let mut n = Node {
        name,
        dir: true,
        ino,
        ..Default::default()
    };
    let dirs = files(area, links, p, &mut n, ctl);
    n.kids.par_extend(
        dirs.into_par_iter()
            .map(|e| dir(area, links, &p.join(&e.name), e.name, e.id.ino, ctl)),
    );
    n.sum();
    n
}

/// Reads the files of one folder into its node and returns the folders in it.
fn files(area: &Area, links: &Links, p: &Path, n: &mut Node, ctl: &Ctl) -> Vec<fsutil::Entry> {
    n.small = (0, 0);
    let list = area.list(p, ctl);
    n.denied = list.is_err();
    let (dirs, files): (Vec<_>, Vec<_>) = list
        .unwrap_or_default()
        .into_iter()
        .partition(|e| e.kind == Kind::Dir);
    for e in files {
        if e.links > 1 && counted_elsewhere(links, e.id, p.join(&e.name)) {
            continue;
        }
        if e.size < SMALL {
            n.small.0 += 1;
            n.small.1 += e.size;
        } else {
            n.kids.push(Node {
                name: e.name,
                size: e.size,
                files: 1,
                ..Default::default()
            });
        }
    }
    dirs
}

/// Is this another name of a file that was already counted and is still there?
fn counted_elsewhere(links: &Links, id: FileId, p: PathBuf) -> bool {
    let Ok(mut l) = links.lock() else {
        return false;
    };
    l.paths.entry(id).or_default().insert(p.clone());
    if l.owner
        .get(&id)
        .is_some_and(|o| *o != p && FileId::of(o) == Some(id))
    {
        return true;
    }
    l.owner.insert(id, p);
    false
}

/// Finds parent folders of surviving hard links whose counted owner disappeared during refresh.
fn orphaned_link_parents(links: &Links, root: &Path) -> Vec<PathBuf> {
    let Ok(mut l) = links.lock() else {
        return Vec::new();
    };
    let mut parents = Vec::new();
    let dead: Vec<FileId> = l
        .owner
        .iter()
        .filter(|(id, p)| FileId::of(p) != Some(**id))
        .map(|(id, _)| *id)
        .collect();
    for id in dead {
        l.owner.remove(&id);
        let Some(all) = l.paths.get_mut(&id) else {
            continue;
        };
        all.retain(|p| FileId::of(p) == Some(id));
        if let Some(survivor) = all.iter().next().cloned() {
            l.owner.insert(id, survivor.clone());
            if let Some(parent) = survivor.parent()
                && parent.starts_with(root)
            {
                parents.push(parent.to_path_buf());
            }
        }
    }
    parents.sort();
    parents.dedup();
    parents
}

impl Tree {
    /// Re-reads changed folders. Only their direct contents are listed again; known subfolders keep their size.
    pub fn refresh(&mut self, changed: &[PathBuf], ctl: &Ctl) -> bool {
        let mut dirty: Vec<PathBuf> = changed
            .iter()
            .filter_map(|p| {
                p.ancestors()
                    .find(|a| {
                        fsutil::is_real_dir(a)
                            && a.strip_prefix(&self.root)
                                .is_ok_and(|r| self.node.at(r).is_some_and(|n| n.dir))
                    })
                    .map(Path::to_path_buf)
            })
            .collect();
        dirty.sort();
        dirty.dedup();
        for p in &dirty {
            if let Ok(rel) = p.strip_prefix(&self.root) {
                let parts: Vec<OsString> =
                    rel.components().map(|c| c.as_os_str().to_owned()).collect();
                update(&self.area, &self.links, &mut self.node, &parts, p, ctl);
            }
        }
        // If a removed/replaced branch owned a hard-linked inode, credit a surviving branch.
        for p in orphaned_link_parents(&self.links, &self.root) {
            if !dirty.contains(&p)
                && let Ok(rel) = p.strip_prefix(&self.root)
                && self.node.at(rel).is_some_and(|n| n.dir)
            {
                let parts: Vec<OsString> =
                    rel.components().map(|c| c.as_os_str().to_owned()).collect();
                update(&self.area, &self.links, &mut self.node, &parts, &p, ctl);
            }
        }
        !dirty.is_empty()
    }

    /// Makes the next `refresh` of this folder read everything below it again.
    pub fn distrust(&mut self, p: &Path) {
        if let Ok(rel) = p.strip_prefix(&self.root)
            && let Some(n) = self.node.at_mut(rel)
        {
            n.kids.iter_mut().for_each(|k| k.ino = 0);
        }
    }
}

fn update(area: &Area, links: &Links, n: &mut Node, parts: &[OsString], full: &Path, ctl: &Ctl) {
    if let Some((first, rest)) = parts.split_first() {
        if let Some(k) = n.kids.iter_mut().find(|k| k.name == *first) {
            update(area, links, k, rest, full, ctl);
        }
    } else {
        let mut old: HashMap<OsString, Node> = n
            .kids
            .drain(..)
            .filter(|k| k.dir)
            .map(|k| (k.name.clone(), k))
            .collect();
        for e in files(area, links, full, n, ctl) {
            let k = old.remove(&e.name).filter(|k| k.ino == e.id.ino);
            n.kids.push(
                k.unwrap_or_else(|| dir(area, links, &full.join(&e.name), e.name, e.id.ino, ctl)),
            );
        }
    }
    n.sum();
}

#[derive(Clone, Debug, Serialize)]
pub struct BigFile {
    pub path: PathBuf,
    pub size: u64,
    /// Last opened or changed, whichever is later.
    pub used: i64,
    /// Under how many names the file exists. Its space is free once all are gone.
    pub links: u32,
}

impl BigFile {
    pub fn about(&self) -> String {
        let used = match fsutil::days_since(self.used) {
            0 => "last used today".to_owned(),
            n => format!("last used {} ago", fsutil::count(n as usize, "day")),
        };
        if self.links > 1 {
            format!(
                "{used}; one of {} names of the same file, so its space is free only when all are gone",
                self.links
            )
        } else {
            used
        }
    }
}

/// Files over `min`, biggest first, along with folders or items that could not be read.
pub fn large(env: &Env, root: &Path, min: u64, older_days: i64, ctl: &Ctl) -> Vec<BigFile> {
    large_checked(env, root, min, older_days, ctl).0
}

pub fn large_checked(
    env: &Env,
    root: &Path,
    min: u64,
    older_days: i64,
    ctl: &Ctl,
) -> (Vec<BigFile>, Vec<PathBuf>) {
    let out = Mutex::new(Vec::new());
    let unread = Mutex::new(Vec::new());
    walk_files_checked(&Area::new(env, root), root, ctl, &unread, &|p, e| {
        let (size, used) = if e.kind == Kind::Dir {
            let i = fsutil::probe(p, ctl);
            if i.denied > 0
                && let Ok(mut u) = unread.lock()
            {
                u.push(p.to_path_buf());
            }
            (i.size, i.newest)
        } else if e.size >= min {
            let used = std::fs::symlink_metadata(p).map_or(e.mtime, |m| m.atime().max(e.mtime));
            (e.size, used)
        } else {
            return;
        };
        if size >= min
            && fsutil::days_since(used) >= older_days
            && let Ok(mut o) = out.lock()
        {
            o.push(BigFile {
                path: p.to_path_buf(),
                size,
                used,
                links: if e.kind == Kind::Dir { 1 } else { e.links },
            });
        }
    });
    let mut v = out.into_inner().unwrap_or_default();
    v.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    let mut u = unread.into_inner().unwrap_or_default();
    u.sort();
    u.dedup();
    (v, u)
}

/// Folders whose files are parts of a program or a library, not files of the user.
fn skip_tree(p: &Path, n: &str) -> bool {
    crate::safety::is_app(p)
        || fsutil::precious_name(n).is_some()
        || matches!(
            n,
            "node_modules" | ".Trash" | "Library" | ".cargo" | ".rustup" | ".owl-root"
        )
        || matches!(
            fsutil::ext(p).as_str(),
            "framework" | "xcframework" | "bundle" | "xcodeproj" | "xcworkspace"
        )
}

/// Calls `f` for every file, and for every folder that Finder shows as one document, recording unreadable paths.
fn walk_files_checked(
    area: &Area,
    dir: &Path,
    ctl: &Ctl,
    unread: &Mutex<Vec<PathBuf>>,
    f: &(dyn Fn(&Path, &fsutil::Entry) + Sync),
) {
    let Ok(list) = area.list(dir, ctl) else {
        if let Ok(mut u) = unread.lock() {
            u.push(dir.to_path_buf());
        }
        return;
    };
    list.par_iter().for_each(|e| {
        let p = dir.join(&e.name);
        if e.flags & fsutil::SF_DATALESS != 0 {
            if let Ok(mut u) = unread.lock() {
                u.push(p);
            }
            return;
        }
        match e.kind {
            Kind::Dir if skip_tree(&p, &e.name.to_string_lossy()) => {}
            Kind::Dir if fsutil::is_package(&p) => f(&p, e),
            Kind::Dir => walk_files_checked(area, &p, ctl, unread, f),
            Kind::File => f(&p, e),
            _ => {}
        }
    });
}

/// Files and folders whose name contains the text, at most `max`.
pub fn search(
    env: &Env,
    root: &Path,
    text: &str,
    max: usize,
    ctl: &Ctl,
) -> Vec<(PathBuf, bool, u64)> {
    search_checked(env, root, text, max, ctl).0
}

pub fn search_checked(
    env: &Env,
    root: &Path,
    text: &str,
    max: usize,
    ctl: &Ctl,
) -> (Vec<(PathBuf, bool, u64)>, Vec<PathBuf>) {
    type Out = Mutex<Vec<(PathBuf, bool, u64)>>;
    fn go(
        area: &Area,
        d: &Path,
        want: &str,
        max: usize,
        out: &Out,
        unread: &Mutex<Vec<PathBuf>>,
        ctl: &Ctl,
    ) {
        if out.lock().is_ok_and(|o| o.len() >= max) {
            return;
        }
        let Ok(list) = area.list(d, ctl) else {
            if let Ok(mut u) = unread.lock() {
                u.push(d.to_path_buf());
            }
            return;
        };
        list.par_iter().for_each(|e| {
            let p = d.join(&e.name);
            if e.name.to_string_lossy().to_lowercase().contains(want)
                && let Ok(mut o) = out.lock()
                && o.len() < max
            {
                o.push((p.clone(), e.kind == Kind::Dir, e.size));
            }
            if e.kind == Kind::Dir {
                go(area, &p, want, max, out, unread, ctl);
            }
        });
    }
    let (area, out, unread) = (Area::new(env, root), Out::default(), Mutex::new(Vec::new()));
    go(&area, root, &text.to_lowercase(), max, &out, &unread, ctl);
    let mut v = out.into_inner().unwrap_or_default();
    v.par_iter_mut()
        .filter(|x| x.1 && !area.closed(&x.0))
        .for_each(|x| x.2 = fsutil::probe(&x.0, ctl).size);
    v.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    let mut u = unread.into_inner().unwrap_or_default();
    u.sort();
    u.dedup();
    (v, u)
}

// ---- duplicates ----

#[derive(Clone, Debug, Serialize)]
pub struct Dupes {
    pub size: u64,
    pub digest: String,
    /// The first one stays.
    pub files: Vec<Copy>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Copy {
    pub path: PathBuf,
    pub mtime: i64,
    pub id: FileId,
    /// Shares its storage with an earlier one in the list, so it takes no space of its own.
    pub clone: bool,
    /// The same for files that share all their data.
    #[serde(skip)]
    storage: Option<u64>,
}

impl Dupes {
    /// Makes this copy the one that stays. False when it is not one of them.
    pub fn keep(&mut self, p: &Path) -> bool {
        let Some(n) = self.files.iter().position(|c| c.path == p) else {
            return false;
        };
        self.files.swap(0, n);
        self.mark_clones();
        true
    }

    fn mark_clones(&mut self) {
        let mut seen = HashSet::new();
        for f in &mut self.files {
            f.clone = f.storage.is_some_and(|s| !seen.insert((f.id.dev, s)));
        }
    }

    /// The same without the copies that are gone, or nothing when no two are left.
    pub fn remaining(&self) -> Option<Self> {
        let mut d = self.clone();
        d.files.retain(|f| FileId::of(&f.path) == Some(f.id));
        d.mark_clones();
        (d.files.len() > 1).then_some(d)
    }

    /// What removing all copies but one would free.
    pub fn waste(&self) -> u64 {
        self.size * self.files.iter().skip(1).filter(|f| !f.clone).count() as u64
    }
}

/// APFS gives files cloned from each other the same clone id while they share all data.
fn clone_id(p: &Path) -> Option<u64> {
    let c = fsutil::cstr(p).ok()?;
    // SAFETY: attrlist and the buffer are plain data; ATTR_CMNEXT_CLONEID is an extended common attribute.
    unsafe {
        let mut al: libc::attrlist = std::mem::zeroed();
        al.bitmapcount = 5;
        al.forkattr = 0x100;
        #[repr(C, packed(4))]
        struct B {
            len: u32,
            id: u64,
        }
        let mut b = B { len: 0, id: 0 };
        let r = libc::getattrlist(
            c.as_ptr(),
            (&raw mut al).cast(),
            (&raw mut b).cast(),
            size_of::<B>(),
            0x20 | 0x1,
        );
        (r == 0 && b.len as usize == size_of::<B>()).then_some(b.id)
    }
}

/// How many files are read completely at a time.
const READERS: usize = 3;

/// Files of one size that share all their data, or one that shares it with none.
struct Body {
    size: u64,
    paths: Vec<PathBuf>,
}

/// Files with exactly the same content. Compared by size, then by a hash of the start, then by a full SHA-256.
pub fn duplicates(env: &Env, roots: &[PathBuf], min: u64, ctl: &Ctl) -> Vec<Dupes> {
    duplicates_checked(env, roots, min, ctl).0
}

pub fn duplicates_checked(
    env: &Env,
    roots: &[PathBuf],
    min: u64,
    ctl: &Ctl,
) -> (Vec<Dupes>, Vec<PathBuf>) {
    // Empty files are all alike, and often there for their name.
    let min = min.max(1);
    let by_size: Mutex<HashMap<u64, Vec<PathBuf>>> = Mutex::default();
    let seen: Mutex<HashSet<FileId>> = Mutex::default();
    let unread: Mutex<Vec<PathBuf>> = Mutex::default();
    for r in roots {
        walk_files_checked(&Area::new(env, r), r, ctl, &unread, &|p, e| {
            // What is inside a document that is a folder belongs to it. Hard links are one file, not copies.
            if e.kind == Kind::Dir
                || e.size < min.min(4096)
                || !seen.lock().is_ok_and(|mut s| s.insert(e.id))
            {
                return;
            }
            let len = std::fs::symlink_metadata(p).map_or(0, |m| m.len());
            if len >= min
                && let Ok(mut b) = by_size.lock()
            {
                b.entry(len).or_default().push(p.to_path_buf());
            }
        });
    }
    ctl.say("Comparing contents");
    // Files that share all their data are read once, however many there are.
    let bodies = |size: u64, paths: Vec<PathBuf>| -> Vec<Body> {
        let mut shared: HashMap<(u64, u64), usize> = HashMap::new();
        let mut v: Vec<Body> = Vec::new();
        for p in paths {
            let of = clone_id(&p).zip(FileId::of(&p)).map(|(c, i)| (i.dev, c));
            // The clone id says nothing about a resource fork, which is content too.
            if let Some(k) = of.filter(|_| !hash::may_have_resource_fork(&p)) {
                if let Some(n) = shared.get(&k) {
                    v[*n].paths.push(p);
                    continue;
                }
                shared.insert(k, v.len());
            }
            v.push(Body {
                size,
                paths: vec![p],
            });
        }
        v
    };
    let split = |v: Vec<Body>, limit: Option<u64>, read: &(dyn Fn(u64) + Sync)| {
        let mut m: HashMap<hash::Digest, Vec<Body>> = HashMap::new();
        let h: Vec<_> = v
            .into_par_iter()
            .filter_map(|b| {
                let stop = || ctl.stopped();
                // Another of them may be readable where the first is not.
                let d = (b.paths.iter()).find_map(|p| {
                    match limit {
                        None => whole(p, &stop, read),
                        _ => hash::file_telling(p, limit, &stop, read),
                    }
                    .ok()
                });
                if d.is_none()
                    && let Ok(mut u) = unread.lock()
                {
                    u.extend(b.paths.iter().cloned());
                }
                Some((d?, b))
            })
            .collect();
        for (d, b) in h {
            m.entry(d).or_default().push(b);
        }
        m
    };
    const START: u64 = 64 * 1024;
    // What begins alike is compared as a whole.
    let alike: Vec<Vec<Body>> = by_size
        .into_inner()
        .unwrap_or_default()
        .into_par_iter()
        .filter(|(_, v)| v.len() > 1)
        .flat_map_iter(|(size, v)| split(bodies(size, v), Some(START), &|_| ()).into_values())
        .filter(|v| v.len() > 1 || v[0].paths.len() > 1)
        .collect();
    let all: u64 = alike.iter().flatten().map(|b| b.size).sum();
    let done = std::sync::atomic::AtomicU64::new(0);
    let read = |n: u64| {
        const STEP: u64 = 32 << 20;
        let now = done.fetch_add(n, std::sync::atomic::Ordering::Relaxed) + n;
        if now / STEP != (now - n) / STEP {
            ctl.say(format!(
                "Compared {} of {}",
                fsutil::human(now.min(all)),
                fsutil::human(all)
            ));
        }
    };
    let paths = |v: Vec<Body>| v.into_iter().flat_map(|b| b.paths).collect::<Vec<_>>();
    let full = || -> Vec<(u64, hash::Digest, Vec<PathBuf>)> {
        alike
            .into_par_iter()
            .flat_map_iter(|v| {
                let size = v[0].size;
                split(v, None, &read)
                    .into_iter()
                    .map(move |(d, v)| (size, d, paths(v)))
            })
            .collect()
    };
    // Reading whole files can take long. With threads of its own it does not hold up the rest of
    // Owl, and it leaves cores to other apps.
    let same = match rayon::ThreadPoolBuilder::new().num_threads(READERS).build() {
        Ok(own) => own.install(full),
        Err(_) => full(),
    };
    let mut out: Vec<Dupes> = same
        .into_par_iter()
        .filter(|(_, _, v)| v.len() > 1)
        .map(|(size, d, mut v)| {
            v.sort_by_cached_key(|p| (copy_rank(env, p), fsutil::mtime(p), p.clone()));
            let files = v
                .into_iter()
                .filter_map(|p| {
                    Some(Copy {
                        mtime: fsutil::mtime(&p),
                        id: FileId::of(&p)?,
                        clone: false,
                        storage: clone_id(&p),
                        path: p,
                    })
                })
                .collect();
            let mut d = Dupes {
                size,
                digest: hash::hex(&d),
                files,
            };
            d.mark_clones();
            d
        })
        .filter(|d| d.files.len() > 1)
        .collect();
    out.sort_by(|a, b| {
        let key = |d: &Dupes| (std::cmp::Reverse(d.waste()), d.files[0].path.clone());
        key(a).cmp(&key(b))
    });
    let mut u = unread.into_inner().unwrap_or_default();
    u.sort();
    u.dedup();
    (out, u)
}

/// Durable user folders rank best; Downloads, hidden/build, and cache/temp/Trash rank worst.
fn location_rank(env: &Env, p: &Path) -> u8 {
    let rel = p.strip_prefix(&env.home).ok();
    if let Some(r) = rel {
        let s = r.to_string_lossy().to_lowercase();
        let first = r
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if matches!(
            first.as_str(),
            ".trash" | ".cache" | ".npm" | ".cargo" | ".gradle" | ".yarn" | ".bun" | ".m2"
        ) || s.starts_with("library/caches/")
            || s.starts_with("library/logs/")
            || s.starts_with("library/saved application state/")
            || s.starts_with("library/developer/xcode/deriveddata/")
            || crate::clean::DEV_CACHES
                .iter()
                .any(|(d, ..)| r.starts_with(d))
        {
            return 4;
        }
        if of_a_program(env, p) {
            return 3;
        }
        if first == "downloads" {
            return 1;
        }
        if matches!(
            first.as_str(),
            "documents" | "desktop" | "pictures" | "movies" | "music" | "public"
        ) {
            return 0;
        }
    }
    let abs = p.to_string_lossy().to_lowercase();
    if abs.contains("/.trash/")
        || abs.contains("/.trashes/")
        || abs.contains("/library/caches/")
        || abs.contains("/library/logs/")
        || abs.contains("/private/var/folders/")
    {
        return 4;
    }
    if of_a_program(env, p) {
        return 3;
    }
    0
}

/// Prefer durable folders first, then original-looking names over copy names.
fn copy_rank(env: &Env, p: &Path) -> (u8, u8) {
    let s = p
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let copy = s.ends_with(" copy")
        || s.contains(" copy ")
        || s.ends_with(')')
        || s.rsplit(' ')
            .next()
            .is_some_and(|w| s.contains(' ') && w.len() <= 2 && w.parse::<u8>().is_ok());
    (location_rank(env, p), u8::from(copy))
}

/// Is it in a hidden folder or in build output? Programs expect their files there, copies or not.
fn of_a_program(env: &Env, p: &Path) -> bool {
    p.strip_prefix(&env.home)
        .unwrap_or(p)
        .components()
        .any(|c| {
            let n = c.as_os_str().to_string_lossy();
            n.starts_with('.') || crate::purge::is_artifact_name(&n)
        })
}

/// Removal items for all copies but the first. Clones of the first are not preselected, they free
/// nothing. Neither are files a program may need where they are.
pub fn duplicate_items(env: &Env, d: &Dupes) -> Vec<Item> {
    let Some((first, rest)) = d.files.split_first() else {
        return vec![];
    };
    let keep = env.pretty(&first.path);
    let keep_attrs = hash::data_xattr_names(&first.path).ok();
    let mut v: Vec<Item> = rest
        .iter()
        .map(|f| {
            let stays = f.clone && f.storage == first.storage && f.id.dev == first.id.dev;
            let part = of_a_program(env, &f.path);
            let f_attrs = hash::data_xattr_names(&f.path).ok();
            let attr_problem = match (&keep_attrs, &f_attrs) {
                (Some(a), Some(b)) if a != b => {
                    Some("its extended attributes differ from the copy that stays")
                }
                (None, _) | (_, None) => Some("its extended attributes could not be read"),
                _ => None,
            };
            let mut why = if stays {
                format!("shares its storage with {keep}, which stays, so removing it frees no space")
            } else if f.clone {
                format!("same content as {keep}, which stays; shares its storage with another copy here, so the space is counted there")
            } else {
                format!("same content as {keep}, which stays")
            };
            if part && !stays {
                why += "; a program may need it in this place";
            }
            if let Some(w) = attr_problem {
                why = format!("{why}; {w}");
            }
            let mut i = Item::new(f.path.clone(), "Duplicate", why, Scope::Manual)
                .label(env.pretty(&f.path));
            i.selected = !stays && !part && attr_problem.is_none();
            if attr_problem.is_some() {
                i.document = true;
            }
            i
        })
        .collect();
    crate::item::measure(env, &mut v, &Ctl::default());
    for (i, f) in v.iter_mut().zip(rest) {
        i.selected &= i.blocked.is_none();
        if f.clone {
            i.size = 0;
        }
    }
    v
}

/// What was read since the last call of `vet`, with what tells that a file has changed since.
static READ: Mutex<Option<HashMap<FileId, (Stamp, String)>>> = Mutex::new(None);

type Stamp = (u64, i64, i64, i64, i64);

fn stamp(m: &std::fs::Metadata) -> Stamp {
    (
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    )
}

/// Has the file still the content it was compared by? `again` reads it even if it was read before
/// and does not look changed.
fn unchanged(f: &Copy, digest: &str, again: bool) -> bool {
    let now = || {
        let m = std::fs::symlink_metadata(&f.path).ok()?;
        (FileId::of(&f.path) == Some(f.id)).then(|| stamp(&m))
    };
    let Some(before) = now() else { return false };
    if !again
        && let Ok(r) = READ.lock()
        && let Some((at, d)) = r.as_ref().and_then(|r| r.get(&f.id))
        && *at == before
    {
        return d == digest;
    }
    let Ok(d) = hash::file(&f.path, None, &|| false) else {
        return false;
    };
    let d = hash::hex(&d);
    let same = d == digest;
    if now() == Some(before)
        && let Ok(mut r) = READ.lock()
    {
        r.get_or_insert_default().insert(f.id, (before, d));
    }
    same
}

/// What files read completely had in them. A file that does not look changed is not read again
/// to show duplicates, only before one is removed.
static KNOWN: Mutex<Option<HashMap<FileId, (Stamp, hash::Digest)>>> = Mutex::new(None);
/// More than so many are not kept in memory.
const KNOWN_MAX: usize = 50_000;

/// The digest of a whole file. Says how much of it is done.
fn whole(p: &Path, stop: &dyn Fn() -> bool, read: &dyn Fn(u64)) -> std::io::Result<hash::Digest> {
    let now = || {
        std::fs::symlink_metadata(p).map(|m| {
            (
                FileId {
                    dev: m.dev(),
                    ino: m.ino(),
                },
                stamp(&m),
            )
        })
    };
    let (id, before) = now()?;
    let known = KNOWN
        .lock()
        .ok()
        .and_then(|k| k.as_ref()?.get(&id).copied());
    if let Some((_, d)) = known.filter(|(at, _)| *at == before) {
        read(before.0);
        return Ok(d);
    }
    let d = hash::file_telling(p, None, stop, read)?;
    if now().is_ok_and(|n| n == (id, before))
        && let Ok(mut k) = KNOWN.lock()
    {
        let k = k.get_or_insert_default();
        if k.len() >= KNOWN_MAX {
            k.clear();
        }
        k.insert(id, (before, d));
    }
    Ok(d)
}

/// Do two files share all their data at this moment, so that one needs no reading when the other
/// was read?
fn share_all(a: &Copy, b: &Copy) -> bool {
    // A change made through mapped memory shows only once it is written.
    let written = |f: &Copy| {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&f.path)
            .is_ok_and(|x| {
                // SAFETY: an open descriptor. Only this makes the kernel write what is mapped.
                FileId::of(&f.path) == Some(f.id) && unsafe { libc::fsync(x.as_raw_fd()) } == 0
            })
    };
    a.id.dev == b.id.dev
        && written(a)
        && written(b)
        && !hash::may_have_resource_fork(&a.path)
        && !hash::may_have_resource_fork(&b.path)
        && clone_id(&a.path).is_some_and(|c| clone_id(&b.path) == Some(c))
}

/// Verifies one duplicate right before removal while holding the execution lock. `last` when
/// nothing comes between this and the removal.
pub(crate) fn check_keep_for_path(
    sets: &[Dupes],
    path: &Path,
    going: &HashSet<PathBuf>,
    last: bool,
) -> Result<(), String> {
    let mut known = false;
    for d in sets {
        let Some(me) = d.files.iter().find(|f| f.path == path) else {
            continue;
        };
        known = true;
        let stays = (d.files.iter())
            .filter(|f| f.path != path && !going.contains(&f.path))
            .find(|f| unchanged(f, &d.digest, false));
        if !stays.is_some_and(|s| share_all(me, s)) && !unchanged(me, &d.digest, last) {
            return Err("it has changed since it was compared".into());
        }
        if stays.is_none() {
            return Err("no unchanged copy would remain".into());
        }
    }
    // What was never compared is no copy of anything.
    known
        .then_some(())
        .ok_or_else(|| "no unchanged copy would remain".into())
}

/// Before removal every file is read again: what goes must still be a copy,
/// and a copy that does not go must still be there. Returns what may go, and why the rest stays.
pub fn vet(env: &Env, sets: &[Dupes], items: Vec<Item>) -> (Vec<Item>, Vec<Failure>) {
    if let Ok(mut r) = READ.lock() {
        *r = None;
    }
    let going: HashSet<PathBuf> = items
        .iter()
        .filter(|i| i.active())
        .map(|i| i.path.clone())
        .collect();
    let mut bad: HashMap<&Path, &str> = sets
        .par_iter()
        .flat_map_iter(|d| {
            let (go, stay): (Vec<&Copy>, Vec<&Copy>) =
                d.files.iter().partition(|f| going.contains(&f.path));
            let kept = (!go.is_empty())
                .then(|| stay.into_iter().find(|f| unchanged(f, &d.digest, false)))
                .flatten();
            go.into_iter()
                .filter_map(|f| {
                    let why = match kept {
                        None => "no unchanged copy would remain",
                        Some(k) if !share_all(f, k) && !unchanged(f, &d.digest, false) => {
                            "it has changed since it was compared"
                        }
                        Some(_) => return None,
                    };
                    Some((f.path.as_path(), why))
                })
                .collect::<Vec<_>>()
        })
        .collect();
    // What was never compared is no copy of anything.
    let known: HashSet<&Path> = (sets.iter().flat_map(|d| &d.files))
        .map(|f| f.path.as_path())
        .collect();
    for p in going.iter().filter(|p| !known.contains(p.as_path())) {
        bad.insert(p, "no unchanged copy would remain");
    }
    let failed = bad
        .iter()
        .map(|(p, why)| Failure {
            what: env.pretty(p),
            why: (*why).into(),
        })
        .collect();
    let ok = items
        .into_iter()
        .filter(|i| !bad.contains_key(i.path.as_path()))
        .collect();
    (ok, failed)
}

// ---- volumes ----

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Volume {
    pub name: String,
    pub path: PathBuf,
    pub total: u64,
    /// Free right now.
    pub free: u64,
    /// Free once macOS deletes what it can do without. This is the figure System Settings shows.
    pub available: u64,
    pub removable: bool,
    /// Nobody can or should make room there: it is a backup, on a server, or cannot be written to.
    #[serde(skip)]
    pub quiet: bool,
    pub snapshots: Vec<String>,
}

impl Volume {
    pub fn purgeable(&self) -> u64 {
        self.available.saturating_sub(self.free)
    }
}

pub fn volumes(env: &Env) -> Vec<Volume> {
    use objc2_foundation::*;
    if !env.live {
        return vec![Volume {
            name: "Macintosh HD".into(),
            path: env.root.clone(),
            total: 500_000_000_000,
            free: 100_000_000_000,
            available: 120_000_000_000,
            removable: false,
            quiet: false,
            snapshots: vec![],
        }];
    }
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: Foundation constants and typed keys.
        unsafe {
            let keys = NSArray::from_slice(&[
                NSURLVolumeNameKey,
                NSURLVolumeTotalCapacityKey,
                NSURLVolumeAvailableCapacityKey,
                NSURLVolumeAvailableCapacityForImportantUsageKey,
                NSURLVolumeIsRemovableKey,
                NSURLVolumeIsEjectableKey,
                NSURLVolumeIsLocalKey,
                NSURLVolumeIsReadOnlyKey,
            ]);
            let list = NSFileManager::defaultManager()
                .mountedVolumeURLsIncludingResourceValuesForKeys_options(
                    Some(&keys),
                    NSVolumeEnumerationOptions::SkipHiddenVolumes,
                );
            list.iter()
                .flat_map(|l| l.iter())
                .filter_map(|u| {
                    let v = u.resourceValuesForKeys_error(&keys).ok()?;
                    let n = |k: &NSString| {
                        v.objectForKey(k)
                            .and_then(|o| o.downcast::<NSNumber>().ok())
                            .map_or(0, |n| n.unsignedLongLongValue())
                    };
                    let name = v
                        .objectForKey(NSURLVolumeNameKey)
                        .and_then(|o| o.downcast::<NSString>().ok())
                        .map(|s| s.to_string())
                        .unwrap_or_default();
                    let path = PathBuf::from(u.path()?.to_string());
                    let free = n(NSURLVolumeAvailableCapacityKey);
                    let first = path == Path::new("/");
                    Some(Volume {
                        // The startup volume itself is read-only, what belongs to it is not.
                        quiet: !first
                            && (n(NSURLVolumeIsLocalKey) == 0
                                || n(NSURLVolumeIsReadOnlyKey) != 0
                                || is_backup(&path)),
                        name,
                        total: n(NSURLVolumeTotalCapacityKey),
                        free,
                        available: n(NSURLVolumeAvailableCapacityForImportantUsageKey).max(free),
                        removable: n(NSURLVolumeIsRemovableKey) != 0
                            || n(NSURLVolumeIsEjectableKey) != 0,
                        snapshots: if first { snapshots() } else { vec![] },
                        path,
                    })
                })
                .filter(|v| v.total > 0)
                .collect()
        }
    })
}

/// What macOS uses an APFS volume for, such as "Backup". Empty for a volume of the user.
fn roles(volume: &Path) -> Vec<String> {
    crate::fsutil::mounted_from(volume)
        .and_then(|n| crate::sys::iokit::media(&n))
        .and_then(|m| m.get("Role"))
        .map(|r| crate::sys::cf::items(&r))
        .unwrap_or_default()
        .iter()
        .filter_map(|r| crate::sys::cf::text(r))
        .collect()
}

/// Time Machine fills its disk by design.
fn is_backup(volume: &Path) -> bool {
    roles(volume).iter().any(|r| r == "Backup") || volume.join("Backups.backupdb").exists()
}

/// Ejects a disk that can be taken out, unless something still uses it.
pub fn eject(env: &Env, volume: &Path) -> Result<(), String> {
    crate::sys::host_call(env, || unmount(volume))
}

fn unmount(volume: &Path) -> Result<(), String> {
    use objc2_foundation::*;
    let (tx, rx) = std::sync::mpsc::channel();
    let done = block2::RcBlock::new(move |e: *mut NSError| {
        // SAFETY: null, or an error that lives through the call.
        let r = unsafe { e.as_ref() }.map(|e| e.localizedDescription().to_string());
        let _ = tx.send(r);
    });
    let u = NSURL::fileURLWithPath(&NSString::from_str(&volume.to_string_lossy()));
    let how = NSFileManagerUnmountOptions::AllPartitionsAndEjectDisk
        | NSFileManagerUnmountOptions::WithoutUI;
    // SAFETY: the block may run on any thread; all it holds is a sender.
    unsafe {
        NSFileManager::defaultManager()
            .unmountVolumeAtURL_options_completionHandler(&u, how, &done);
    }
    match rx.recv_timeout(std::time::Duration::from_secs(60)) {
        Ok(None) => Ok(()),
        Ok(Some(why)) => Err(why.trim_end_matches('.').to_owned()),
        Err(_) => Err("macOS did not answer in time".into()),
    }
}

/// Local Time Machine snapshots of the startup disk, returning an error if `tmutil` fails.
pub fn snapshots_checked() -> Result<Vec<String>, String> {
    let o = crate::run::tool("/usr/bin/tmutil", &["listlocalsnapshots", "/"]);
    if !o.ok() {
        return Err(format!("could not list local snapshots: {}", o.reason()));
    }
    Ok(o.out
        .lines()
        .filter(|l| l.contains("com.apple.TimeMachine"))
        .map(str::to_owned)
        .collect())
}

/// Local Time Machine snapshots of the startup disk.
pub fn snapshots() -> Vec<String> {
    snapshots_checked().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_role_of_a_volume_can_be_read() {
        assert_eq!(roles(Path::new("/System/Volumes/VM")), ["VM"]);
        assert!(!is_backup(Path::new("/")));
    }

    #[test]
    fn a_file_is_read_again_only_after_it_changed() {
        let f = crate::tests::fx::Fx::new();
        let p = f.file(f.env.h("a.mov"), &"a".repeat(5000));
        let read = std::cell::Cell::new(0);
        let look =
            |stop: bool| whole(&p, &|| stop, &|n| read.set(read.get() + n)).map_err(|e| e.kind());
        let first = look(false).unwrap();
        // Stopped at once, so an answer cannot come from the disk.
        assert_eq!(look(true).unwrap(), first);
        assert_eq!(read.get(), 10_000);
        // The same length and the same date, but other content.
        let date = std::fs::metadata(&p).unwrap().modified().unwrap();
        std::fs::write(&p, "b".repeat(5000)).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&p)
            .and_then(|x| x.set_modified(date))
            .unwrap();
        assert!(look(true).is_err());
        assert_ne!(look(false).unwrap(), first);
    }

    #[test]
    fn closed_folders_stay_closed_when_something_in_them_changes() {
        let f = crate::tests::fx::Fx::new();
        let d = f.env.h("data");
        let inside = f.file(d.join("private/x"), &"x".repeat(100_000));
        f.file(d.join("other/x"), &"x".repeat(100_000));
        let mut t = scan(&f.env, &d, &Ctl::default()).unwrap();
        t.area.private = vec![d.join("private")];
        t.area.skip = vec![d.join("other")];
        t.refresh(&[inside, d.join("other/x")], &Ctl::default());
        assert!(t.node.at(Path::new("private")).unwrap().denied);
        assert_eq!((t.node.size, t.node.denied_below()), (0, 1));
    }

    #[test]
    fn refresh_one_side_of_hard_link_reassigns_bytes_to_survivor() {
        let f = crate::tests::fx::Fx::new();
        let d = f.env.h("links");
        let a = f.file(d.join("a/file.bin"), &"x".repeat(200_000));
        let b_dir = d.join("b");
        std::fs::create_dir_all(&b_dir).unwrap();
        let b = b_dir.join("file.bin");
        std::fs::hard_link(&a, &b).unwrap();
        let mut t = scan(&f.env, &d, &Ctl::default()).unwrap();
        let expected = fsutil::size(&d);
        assert_eq!(t.node.size, expected);

        let owner = {
            let l = t.links.lock().unwrap();
            l.owner.values().next().cloned().unwrap()
        };
        let victim = if owner == a { &a } else { &b };
        std::fs::remove_file(victim).unwrap();
        t.refresh(std::slice::from_ref(victim), &Ctl::default());
        assert_eq!(t.node.size, expected);
    }
}
