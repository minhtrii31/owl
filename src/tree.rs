//! A removal is authorized for one observed version of each name. Walk via
//! descriptors so a long path or a changed parent cannot silently omit a child.
use crate::fdops::{self, CHANGED, Spot};
use crate::fsutil::{self, FileId};
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::io;
use std::os::fd::OwnedFd;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
struct Stamp {
    id: FileId,
    mode: u16,
    owner: (u32, u32),
    links: u16,
    len: i64,
    blocks: i64,
    flags: u32,
    modified: (i64, i64),
    changed: (i64, i64),
    born: (i64, i64),
}

impl Stamp {
    fn of(s: &libc::stat) -> Self {
        Self {
            id: fdops::id_of(s),
            mode: s.st_mode,
            owner: (s.st_uid, s.st_gid),
            links: s.st_nlink,
            len: s.st_size,
            blocks: s.st_blocks,
            flags: s.st_flags,
            modified: (s.st_mtime, s.st_mtime_nsec),
            changed: (s.st_ctime, s.st_ctime_nsec),
            born: (s.st_birthtime, s.st_birthtime_nsec),
        }
    }
    fn dir(self) -> bool {
        self.mode & libc::S_IFMT == libc::S_IFDIR
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Node {
    version: Stamp,
    children: Vec<(CString, usize)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tree(Arc<Vec<Node>>);

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Mark {
    changed: Option<(i64, i64)>,
    entries: usize,
}

impl Tree {
    pub fn read(at: &Spot, stop: &dyn Fn() -> bool) -> io::Result<Self> {
        let root = Stamp::of(&at.stat()?);
        let mut nodes = vec![Node {
            version: root,
            children: vec![],
        }];
        let mut stack = vec![(Arc::new(at.dir.try_clone()?), at.name.clone(), 0usize)];
        while let Some((parent, name, n)) = stack.pop() {
            if stop() {
                return Err(io::Error::other("cancelled"));
            }
            let v = nodes[n].version;
            if v.flags & (fsutil::SF_DATALESS | fsutil::SF_RESTRICTED | fsutil::SF_NOUNLINK) != 0
                || v.id.dev != root.id.dev
            {
                return Err(io::Error::other(
                    "the tree includes unavailable or protected data",
                ));
            }
            if !v.dir() {
                continue;
            }
            let folder = Arc::new(fdops::open_child(&parent, &name)?);
            if Stamp::of(&fdops::stat_at(&folder, c".")?) != v {
                return Err(io::Error::other(CHANGED));
            }
            let mut children = fdops::names(&folder)?;
            children.sort_unstable();
            for child in children {
                if stop() {
                    return Err(io::Error::other("cancelled"));
                }
                let version = Stamp::of(&fdops::stat_at(&folder, &child)?);
                let index = nodes.len();
                if version.dir() {
                    stack.push((folder.clone(), child.clone(), index));
                } else if version.flags
                    & (fsutil::SF_DATALESS | fsutil::SF_RESTRICTED | fsutil::SF_NOUNLINK)
                    != 0
                    || version.id.dev != root.id.dev
                {
                    return Err(io::Error::other(
                        "the tree includes unavailable or protected data",
                    ));
                }
                nodes.push(Node {
                    version,
                    children: vec![],
                });
                nodes[n].children.push((child, index));
            }
            if Stamp::of(&fdops::stat_at(&parent, &name)?) != v {
                return Err(io::Error::other(CHANGED));
            }
        }
        Ok(Self(Arc::new(nodes)))
    }

    /// Is `now` still what this was, though its contents changed? A folder must be the same one. A
    /// file may have been replaced as a whole, unless only an administrator may remove it.
    pub fn same_place(&self, now: &libc::stat, root: bool) -> bool {
        let (old, now) = (self.0[0].version, Stamp::of(now));
        let kind = |s: Stamp| s.mode & libc::S_IFMT;
        kind(old) == kind(now)
            && old.owner.0 == now.owner.0
            && (old.id == now.id
                || !root
                    && kind(now) == libc::S_IFREG
                    && now.links == 1
                    && old.id.dev == now.id.dev)
    }

    /// Why something inside could not be erased because of a lock. Known before the first change,
    /// so that nothing is erased by half.
    fn stuck(&self) -> Option<&'static str> {
        const USER: u32 = libc::UF_IMMUTABLE | libc::UF_APPEND;
        const SYSTEM: u32 = libc::SF_IMMUTABLE | libc::SF_APPEND;
        // SAFETY: geteuid never fails.
        let me = unsafe { libc::geteuid() };
        self.0.iter().map(|n| n.version).find_map(|v| {
            if v.flags & (USER | SYSTEM) == 0 {
                None
            } else if !v.dir() && v.links > 1 {
                Some("it is locked and has other hard links")
            } else if me != 0 && (v.flags & SYSTEM != 0 || v.owner.0 != me) {
                Some("something in it is locked, and only an administrator can unlock it")
            } else {
                None
            }
        })
    }

    pub fn id(&self) -> FileId {
        self.0[0].version.id
    }
    pub fn size(&self) -> u64 {
        let mut seen = HashSet::new();
        self.0
            .iter()
            .map(|n| n.version)
            .filter(|v| !v.dir() && (v.links == 1 || seen.insert(v.id)))
            .map(|v| v.blocks.max(0) as u64 * 512)
            .sum()
    }

    pub fn precious(&self) -> Option<(std::path::PathBuf, &'static str)> {
        self.precious_besides(|_| false)
    }

    /// The same, leaving out Git repositories a tool only fetched. `fetched` is given the path in
    /// this tree.
    pub fn precious_besides(
        &self,
        fetched: impl Fn(&std::path::Path) -> bool,
    ) -> Option<(std::path::PathBuf, &'static str)> {
        let mut candidate = None;
        let mut stack = vec![(0usize, std::path::PathBuf::new())];
        while let Some((n, rel)) = stack.pop() {
            for (name, child_idx) in &self.0[n].children {
                let name = name.to_string_lossy();
                let path = rel.join(name.as_ref());
                if let Some(kind) = fsutil::precious_name(&name) {
                    if kind != "a Git repository" {
                        return Some((path, kind));
                    }
                    if !fetched(&path) {
                        candidate = Some((path.clone(), kind));
                    }
                    if self.0[*child_idx].version.dir() {
                        stack.push((*child_idx, path));
                    }
                } else if self.0[*child_idx].version.dir() {
                    stack.push((*child_idx, path));
                }
            }
        }
        candidate
    }
    pub fn newest(&self) -> i64 {
        self.0
            .iter()
            .map(|v| v.version.modified.0)
            .max()
            .unwrap_or_default()
    }

    /// Remembered with a folder that goes to the Trash: the last change to anything inside, and
    /// how much there is. Changes made later show against it without a list of every file.
    pub fn mark(&self) -> Mark {
        Mark {
            changed: self.0[1..].iter().map(|n| n.version.changed).max(),
            entries: self.0.len() - 1,
        }
    }

    /// Files inside that were changed after `mark`, and how many entries are gone. What was only
    /// added, such as the Finder's .DS_Store, is no loss and does not count.
    pub fn since(&self, mark: &Mark) -> (Vec<std::path::PathBuf>, usize) {
        let later = |t: (i64, i64)| mark.changed.is_none_or(|m| t > m);
        let mut changed = Vec::new();
        let mut old = 0;
        let mut stack = vec![(0usize, std::path::PathBuf::new())];
        while let Some((n, rel)) = stack.pop() {
            for (name, child) in &self.0[n].children {
                let path = rel.join(name.to_string_lossy().as_ref());
                let v = self.0[*child].version;
                if !later(v.born) {
                    old += 1;
                    // A folder's own time also changes when something is added to it.
                    if !v.dir() && later(v.changed) {
                        changed.push(path.clone());
                    }
                }
                if v.dir() {
                    stack.push((*child, path));
                }
            }
        }
        changed.sort();
        (changed, mark.entries.saturating_sub(old))
    }

    /// Everything that was looked at, as one value that can be sent to the helper. Anything
    /// added, changed or taken away, however deep, gives another one.
    pub fn digest(&self) -> String {
        let mut b = Vec::with_capacity(self.0.len() * 160);
        for n in self.0.iter() {
            let v = n.version;
            for x in [
                v.id.dev,
                v.id.ino,
                v.mode.into(),
                v.owner.0.into(),
                v.owner.1.into(),
                v.links.into(),
                v.len as u64,
                v.blocks as u64,
                v.flags.into(),
                v.modified.0 as u64,
                v.modified.1 as u64,
                v.changed.0 as u64,
                v.changed.1 as u64,
                v.born.0 as u64,
                v.born.1 as u64,
                n.children.len() as u64,
            ] {
                b.extend_from_slice(&x.to_le_bytes());
            }
            for (name, index) in &n.children {
                // With its closing zero, so that two names never read as one.
                b.extend_from_slice(name.as_bytes_with_nul());
                b.extend_from_slice(&(*index as u64).to_le_bytes());
            }
        }
        crate::hash::hex(&crate::hash::sha256(&b))
    }

    /// The same tree after it was moved. A move changes only the top's own time and its lock.
    pub fn moved_to(&self, at: &Spot) -> io::Result<()> {
        let now = Self::read(at, &|| false)?;
        let top = Stamp {
            changed: self.0[0].version.changed,
            flags: self.0[0].version.flags,
            ..now.0[0].version
        };
        if top == self.0[0].version
            && now.0[0].children == self.0[0].children
            && now.0[1..] == self.0[1..]
        {
            Ok(())
        } else {
            Err(io::Error::other(CHANGED))
        }
    }

    pub fn verify(&self, at: &Spot, stop: &dyn Fn() -> bool) -> io::Result<()> {
        if Self::read(at, stop)? != *self {
            return Err(io::Error::other(CHANGED));
        }
        Ok(())
    }

    /// Once the enclosing directory has been moved aside, consume only names
    /// from the plan. A newly arrived child makes rmdir fail and stays intact.
    pub fn erase(&self, at: &Spot, stop: &dyn Fn() -> bool) -> io::Result<()> {
        self.verify(at, stop)?;
        if stop() {
            return Err(io::Error::other("cancelled"));
        }
        if let Some(why) = self.stuck() {
            return Err(io::Error::other(why));
        }
        let root = self.0[0].version;
        // Folders inside whose lock was taken off, to put it back if the erasing stops.
        let mut unlocked: Vec<(OwnedFd, u32)> = Vec::new();
        let result = fdops::erase_one(at, root.id, |aside| {
            if !root.dir() {
                return Ok(());
            }
            let dir = fdops::open_child(&aside.dir, &aside.name)?;
            let mut stack: Vec<(OwnedFd, usize, usize)> = vec![(dir, 0, 0)];
            let mut unlinked: HashMap<FileId, u16> = HashMap::new();
            while let Some((dir, n, next)) = stack.last_mut() {
                if stop() {
                    return Err(io::Error::other("cancelled"));
                }
                let node = &self.0[*n];
                if let Some((name, index)) = node.children.get(*next) {
                    *next += 1;
                    let expected = self.0[*index].version;
                    let current = Stamp::of(&fdops::stat_at(dir, name)?);
                    let dropped = unlinked.get(&expected.id).copied().unwrap_or(0);
                    let same = if dropped == 0 {
                        current == expected
                    } else {
                        current.id == expected.id
                            && current.mode == expected.mode
                            && current.owner == expected.owner
                            && current.len == expected.len
                            && current.blocks == expected.blocks
                            && current.flags == expected.flags
                            && current.modified == expected.modified
                            && current.born == expected.born
                            && current.links.checked_add(dropped) == Some(expected.links)
                    };
                    if !same {
                        return Err(io::Error::other(CHANGED));
                    }
                    if current.dir() {
                        let sub = fdops::open_child(dir, name)?;
                        if Stamp::of(&fdops::stat_at(&sub, c".")?) != expected {
                            return Err(io::Error::other(CHANGED));
                        }
                        // Nothing can be taken out of a locked folder.
                        if fdops::unlock_open(&sub, expected.flags)? {
                            unlocked.push((sub.try_clone()?, expected.flags));
                        }
                        stack.push((sub, *index, 0));
                    } else {
                        let leaf = Spot {
                            dir: dir.try_clone()?,
                            name: name.clone(),
                        };
                        fdops::erase_one(&leaf, current.id, |_| Ok(()))?;
                        if current.links > 1 {
                            *unlinked.entry(current.id).or_default() += 1;
                        }
                    }
                } else {
                    let id = node.version.id;
                    stack.pop();
                    if let Some((parent, idx, pos)) = stack.last() {
                        let name = self.0[*idx].children[*pos - 1].0.clone();
                        let child = Spot {
                            dir: parent.try_clone()?,
                            name,
                        };
                        fdops::erase_one(&child, id, |_| Ok(()))?;
                    }
                }
            }
            Ok(())
        });
        if result.is_err() {
            for (dir, flags) in unlocked.iter().rev() {
                fdops::lock_open(dir, *flags);
            }
        }
        result
    }
}
