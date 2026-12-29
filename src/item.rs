//! One thing Owl may remove, with the reason it is listed.
use crate::env::Env;
use crate::fsutil::{self, Ctl, FileId};
use crate::safety::{self, Guard, Scope};
use rayon::prelude::*;
use serde::Serialize;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Certainty {
    /// Exact evidence: bundle id, receipt, entitlement, observed writer.
    Certain,
    /// Several weaker signs agree.
    Likely,
    /// Only the name fits.
    Possible,
}

impl Certainty {
    pub fn text(self) -> &'static str {
        match self {
            Self::Certain => "certain",
            Self::Likely => "likely",
            Self::Possible => "possible",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Item {
    pub path: PathBuf,
    pub label: String,
    /// What it is: "Cache", "Preferences".
    pub what: String,
    /// Why it is listed.
    pub why: String,
    pub certainty: Certainty,
    pub size: u64,
    pub id: Option<FileId>,
    #[serde(skip)]
    pub(crate) tree: Option<crate::tree::Tree>,
    pub newest: i64,
    pub scope: Scope,
    pub selected: bool,
    /// Why it stays. Such an item cannot be selected.
    pub blocked: Option<String>,
    /// macOS did not let Owl look inside, so the size is not known.
    pub unread: bool,
    /// Needs an administrator password.
    pub root: bool,
    /// Something the user made, such as a project folder. Never preselected.
    pub document: bool,
    /// The open app this waits for: it could go once that one has quit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waits: Option<PathBuf>,
    /// Too little speaks for the app. Taken only when the user picks this very item.
    pub by_hand: bool,
}

impl Item {
    pub fn new(
        path: PathBuf,
        what: impl Into<String>,
        why: impl Into<String>,
        scope: Scope,
    ) -> Self {
        Self {
            label: fsutil::name(&path),
            id: FileId::of(&path),
            tree: None,
            newest: 0,
            path,
            what: what.into(),
            why: why.into(),
            certainty: Certainty::Certain,
            size: 0,
            scope,
            selected: false,
            blocked: None,
            unread: false,
            root: false,
            document: false,
            waits: None,
            by_hand: false,
        }
    }
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = l.into();
        self
    }
    pub fn sure(mut self, c: Certainty) -> Self {
        self.certainty = c;
        self
    }
    pub fn active(&self) -> bool {
        self.selected && self.blocked.is_none()
    }
    /// Selects or leaves it together with everything else in the list.
    pub fn select_with_all(&mut self, on: bool) {
        if !self.document && self.blocked.is_none() && (!on || !self.by_hand) {
            self.selected = on;
        }
    }
    pub fn size_text(&self) -> String {
        if self.unread && self.size == 0 {
            "unknown".into()
        } else {
            fsutil::human(self.size)
        }
    }
}

/// Fills in size, permission needs and what the safety gate says.
pub fn measure(env: &Env, items: &mut [Item], ctl: &Ctl) {
    let guard = Guard::new(env);
    let fda = env.full_disk_access();
    items.par_iter_mut().for_each(|i| {
        if ctl.stopped() {
            return;
        }
        // Looking inside another app's container without Full Disk Access fails
        // and may make macOS ask the user, so it is not even tried.
        let private = !fda && in_container(env, &i.path);
        i.tree = None;
        if private {
            i.unread = true;
        } else {
            let tree = crate::fdops::Spot::exact(&i.path)
                .and_then(|spot| crate::tree::Tree::read(&spot, &|| ctl.stopped()));
            i.unread = tree.is_err();
            let precious = tree.as_ref().ok().and_then(|t| match i.scope {
                Scope::Clean => t.precious_besides(|r| crate::clean::fetched(env, &i.path.join(r))),
                _ => t.precious(),
            });
            if let Ok(tree) = tree {
                i.size = tree.size();
                i.newest = tree.newest();
                if Some(tree.id()) != i.id {
                    i.blocked = Some(crate::fdops::CHANGED.into());
                }
                i.tree = Some(tree);
            }
            if let Some((at, what)) = precious
                && i.blocked.is_none()
                && i.scope != Scope::Trash
            {
                match i.scope {
                    // Clean, Purge and Manual never silently remove precious data or Git repos.
                    Scope::Clean | Scope::Purge | Scope::Manual => {
                        i.blocked = Some(format!("it contains {what}: {}", env.pretty(&at)))
                    }
                    _ if what != "a Git repository" => {
                        i.blocked = Some(format!("it contains {what}: {}", env.pretty(&at)))
                    }
                    // App data may hold checkouts with the user's own work; data folders may end in ".app".
                    _ if !crate::identity::is_app_bundle(&i.path) => {
                        i.selected = false;
                        i.why = format!("{}. It contains {what}: {}", i.why, env.pretty(&at));
                    }
                    _ => {}
                }
            }
        }
        i.root = safety::needs_root(&i.path);
        if i.blocked.is_none() {
            i.blocked = guard.check(&i.path, i.scope).err();
        }
        if i.blocked.is_none() && i.unread {
            i.blocked = Some(if private { NEEDS_FDA } else { UNREAD }.into());
        }
        if i.blocked.is_none() && i.root && !for_root(i.scope) {
            i.blocked = Some(NOT_AS_ROOT.into());
        }
        if i.blocked.is_some() {
            i.selected = false;
        }
    });
}

pub const UNREAD: &str = "Owl could not inspect everything inside. Check access and scan again";
pub const NOT_AS_ROOT: &str = "It needs an administrator. Owl uses that only for apps and caches";

/// What the helper agrees to take. Asking for a password for anything else would be in vain.
pub fn for_root(s: Scope) -> bool {
    matches!(s, Scope::Uninstall | Scope::Clean)
}
pub const NEEDS_FDA: &str = "macOS only allows this with Full Disk Access";

/// Folders in home whose contents macOS only shows with Full Disk Access.
pub const PRIVATE: &[&str] = &[
    "Library/Containers",
    "Library/Group Containers",
    "Library/Daemon Containers",
    "Library/Cookies",
    "Library/Safari",
    "Library/Mail",
    "Library/Messages",
];

/// macOS marks the data folders of other apps it guards with this attribute.
/// Apps carry it too, but anyone may read those. A name with more dots is a bundle id, so it is data.
pub fn guarded(p: &std::path::Path) -> bool {
    let app = safety::is_app(p) && fsutil::name(p).matches('.').count() == 1;
    !app && fsutil::xattr(p, "com.apple.macl").is_some()
}

pub fn in_container(env: &Env, p: &std::path::Path) -> bool {
    let lib = env.h("Library");
    PRIVATE.iter().any(|d| p.starts_with(env.h(d)))
        || p.starts_with(&lib)
            && p.ancestors()
                .take_while(|a| **a != lib)
                .any(|a| fsutil::is_real_dir(a) && guarded(a))
}

/// Drops items that lie inside another listed item, keeping any sharing conflict from children.
pub fn outermost(items: &mut Vec<Item>) {
    items.sort_by(|a, b| a.path.cmp(&b.path));
    let mut keep: Vec<Item> = Vec::with_capacity(items.len());
    for i in items.drain(..) {
        match keep.last_mut() {
            Some(l) if i.path == l.path => {
                let doc = l.document || i.document;
                let blocked = l.blocked.clone().or_else(|| i.blocked.clone());
                if i.certainty < l.certainty {
                    *l = i;
                }
                l.document = doc;
                l.blocked = blocked;
                if l.document || l.blocked.is_some() {
                    l.selected = false;
                }
            }
            Some(l) if i.path.starts_with(&l.path) => {
                if let Some(b) = i.blocked
                    && l.blocked.is_none()
                {
                    l.blocked = Some(format!("contains {}: {b}", fsutil::name(&i.path)));
                    l.selected = false;
                }
                if i.document {
                    l.document = true;
                    l.selected = false;
                }
            }
            _ => keep.push(i),
        }
    }
    *items = keep;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Total {
    pub count: usize,
    /// Apparent size summed across unique hard-link inodes in the selection.
    pub bytes: u64,
    /// True when hard links exist outside the selection or bytes may not free immediately.
    pub estimate: bool,
}

/// Active item count and estimated reclaimable bytes, deduplicating hard links across the selection.
pub fn estimate(items: &[Item]) -> Total {
    use std::collections::HashSet;
    use std::os::unix::fs::MetadataExt;
    let mut seen: HashSet<fsutil::FileId> = HashSet::new();
    let mut count = 0usize;
    let mut bytes = 0u64;
    let mut estimate = false;
    for i in items.iter().filter(|i| i.active()) {
        count += 1;
        if let Ok(m) = std::fs::symlink_metadata(&i.path)
            && m.is_file()
        {
            let id = fsutil::FileId {
                dev: m.dev(),
                ino: m.ino(),
            };
            if m.nlink() > 1 {
                estimate = true;
                if !seen.insert(id) {
                    continue;
                }
            }
        }
        bytes += i.size;
    }
    Total {
        count,
        bytes,
        estimate,
    }
}

pub fn total(items: &[Item]) -> (usize, u64) {
    let t = estimate(items);
    (t.count, t.bytes)
}
