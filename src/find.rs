//! Finds everything an app left on the Mac and says how sure it is about each.
//!
//! Exact evidence is preselected. A matching name alone is only shown. Anything
//! another installed app also claims stays, with the reason.
use crate::env::Env;
use crate::fsutil::{self, Ctl, Kind, name};
use crate::identity::{Identity, Other, vendor};
use crate::item::{self, Certainty, Item};
use crate::places::{self, HOME, SYSTEM};
use crate::safety::{Guard, Scope, is_apple};
use crate::{brew, receipts, services, trace};
use rayon::prelude::*;
use std::path::{Path, PathBuf};

/// Bundle id part of a file name: without extension, group prefix or team id.
pub fn stem(n: &str) -> String {
    let l = n.to_lowercase();
    let l = [
        ".plist",
        ".savedstate",
        ".binarycookies",
        ".sfl4",
        ".sfl3",
        ".sfl2",
        ".bom",
        ".lockfile",
    ]
    .iter()
    .find_map(|s| l.strip_suffix(s))
    .unwrap_or(&l);
    let l = l.strip_prefix("group.").unwrap_or(l);
    let l = match l.split_once('.') {
        Some((t, r)) if is_team(t) && r.contains('.') => r.strip_prefix("group.").unwrap_or(r),
        _ => l,
    };
    // ByHost preferences end in the hardware id of the Mac.
    match l.rsplit_once('.') {
        Some((a, u)) if is_uuid(u) => a.to_owned(),
        _ => l.to_owned(),
    }
}

fn is_team(t: &str) -> bool {
    t.len() == 10
        && t.chars().all(|c| c.is_ascii_alphanumeric())
        && t.chars().any(|c| c.is_ascii_digit())
}

fn extends(s: &str, id: &str) -> bool {
    if crate::identity::generic_id(id) {
        return s == id;
    }
    s == id || s.strip_prefix(id).is_some_and(|r| r.starts_with('.'))
}

#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    Mine(Certainty, String),
    /// Belongs to the app but also to another one, so it stays.
    Shared(String),
}

/// Does an installed app claim this name with its bundle id, app group or own name?
pub fn claims(n: &str, o: &Other) -> bool {
    let n = n.strip_prefix('.').unwrap_or(n);
    let (s, low) = (stem(n), n.to_lowercase());
    o.ids.iter().any(|i| extends(&s, i))
        || o.names.iter().any(|x| spells(x, &low) || spells(x, &s))
        || has_group(o, &low)
}

/// Is this the app's name, however its words are joined?
fn spells(app: &str, n: &str) -> bool {
    let plain = |s: &str| fsutil::composed(s).replace([' ', '-', '_', '.'], "");
    app == n || plain(app).len() >= 3 && plain(app) == plain(n)
}

fn same_name(a: &str, b: &str) -> bool {
    fsutil::composed(a).to_lowercase() == fsutil::composed(b).to_lowercase()
}

/// Does this have the name of another installed app, with or without an extension, or lie in a
/// folder that has?
pub fn claimed(env: &Env, p: &Path, others: &[Other]) -> Option<String> {
    let n = name(p);
    let bare = n.rsplit_once('.').map(|(a, _)| a.to_owned());
    let places = trace::roots(env);
    let place = |d: &Path| env.home.starts_with(d) || places.iter().any(|(r, _)| r == d);
    let around = (p.ancestors().skip(1)).take_while(|d| !place(d)).map(name);
    let names: Vec<String> = bare.into_iter().chain([n]).chain(around).collect();
    others
        .iter()
        .find(|o| names.iter().any(|n| claims(n, o)))
        .map(|o| format!("{} uses it too", o.name))
}

/// Another copy of this app that stays needs the same data.
pub fn copy(id: &Identity, others: &[Other]) -> Option<String> {
    others
        .iter()
        .find(|o| o.id == id.main_id())
        .map(|o| format!("another copy of {} uses it: {}", o.name, o.path.display()))
}

/// Does something directly in this folder have the name of another installed app?
pub fn named_inside(p: &Path, others: &[Other]) -> Option<String> {
    let inside = fsutil::read_dir(p).ok()?;
    inside.iter().find_map(|e| {
        let n = e.name.to_string_lossy();
        others
            .iter()
            .find(|o| !is_apple(&o.id) && claims(&n, o))
            .map(|o| format!("{} keeps files there too", o.name))
    })
}

fn has_group(o: &Other, low: &str) -> bool {
    o.groups.iter().any(|g| {
        let g = g.to_lowercase();
        low == g || low.strip_prefix("group.") == Some(g.as_str())
    })
}

/// Why a folder is more than this app's: it has the name of another installed app's developer,
/// or something of another app is inside it (even if the parent itself carries this app's bundle id).
pub fn shared_folder(p: &Path, id: &Identity, others: &[Other]) -> Option<String> {
    let n = name(p);
    let exact = matches!(
        judge(&n, id, &[]),
        Some(Verdict::Mine(Certainty::Certain, _))
    );
    if !exact && let Some(o) = developer(&n, others) {
        return Some(format!("{} keeps files there too", o.name));
    }
    if fsutil::is_real_dir(p) {
        return shared_descendant(p, id, others, 6);
    }
    None
}

/// The installed app whose developer has this name.
fn developer<'a>(n: &str, others: &'a [Other]) -> Option<&'a Other> {
    let plain = n.to_lowercase().replace([' ', '-'], "");
    others.iter().find(|o| {
        o.id.split('.')
            .nth(1)
            .is_some_and(|v| v.replace('-', "") == plain)
    })
}

/// Why a folder could not be read.
pub(crate) fn closed(e: &std::io::Error) -> &'static str {
    // What macOS itself keeps from apps fails like this, and not for want of access rights.
    if e.raw_os_error() == Some(libc::EPERM) {
        item::NEEDS_FDA
    } else {
        "Owl could not inspect everything inside"
    }
}

fn shared_descendant(p: &Path, id: &Identity, others: &[Other], depth: usize) -> Option<String> {
    if depth == 0 {
        return None;
    }
    let list = match fsutil::read_dir(p) {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => return Some(closed(&e).into()),
    };
    for e in list {
        let child_name = e.name.to_string_lossy();
        let child_path = p.join(&e.name);
        if let Some(o) = others.iter().find(|o| {
            let st = stem(&child_name);
            let low = child_name.to_lowercase();
            o.ids.iter().any(|i| extends(&st, i)) || has_group(o, &low)
        }) && !id.ids.contains(&o.id)
        {
            return Some(format!("{} keeps files there too", o.name));
        }
        if e.kind == Kind::Dir
            && !is_apple(&child_name)
            && let Some(why) = shared_descendant(&child_path, id, others, depth - 1)
        {
            return Some(why);
        }
    }
    None
}

/// Does a file or folder with this name belong to the app?
pub fn judge(n: &str, id: &Identity, others: &[Other]) -> Option<Verdict> {
    // Browsers and preferences being saved use hidden names such as ".com.google.Chrome.a1b2c3".
    let s = stem(n.strip_prefix('.').unwrap_or(n));
    let low = n.to_lowercase();
    // The longest bundle id that fits wins: com.google.Chrome.canary is not Chrome's.
    let best = id
        .ids
        .iter()
        .filter(|i| extends(&s, i))
        .max_by_key(|i| i.len());
    if let Some(b) = best {
        let rival = others
            .iter()
            .find(|o| o.ids.iter().any(|x| extends(&s, x) && x.len() >= b.len()));
        return Some(match rival {
            Some(o) if o.id == id.main_id() => Verdict::Shared(format!(
                "another copy of {} uses it: {}",
                o.name,
                o.path.display()
            )),
            Some(o) => Verdict::Shared(format!("{} uses the same identifier", o.name)),
            // A group container is often named after one app and used by several.
            None => match others.iter().find(|o| has_group(o, &low)) {
                Some(o) => Verdict::Shared(format!("{} uses the same app group", o.name)),
                None if crate::identity::generic_id(b) => Verdict::Mine(
                    Certainty::Possible,
                    format!("matches generic identifier {b}"),
                ),
                None => Verdict::Mine(Certainty::Certain, format!("named after its bundle id {b}")),
            },
        });
    }
    if let Some(g) = id
        .groups
        .iter()
        .find(|g| low == g.to_lowercase() || low == format!("group.{}", g.to_lowercase()))
    {
        let rival = others.iter().find(|o| has_group(o, &low));
        return Some(match rival {
            Some(o) => Verdict::Shared(format!("{} uses the same app group", o.name)),
            None => Verdict::Mine(Certainty::Certain, format!("its app group {g}")),
        });
    }
    if let Some(t) = &id.team
        && low.starts_with(&format!("{}.", t.to_lowercase()))
    {
        let rival = others.iter().find(|o| o.team.as_ref() == Some(t));
        return Some(match rival {
            Some(o) => Verdict::Shared(format!(
                "made by the same developer as {}, which is still installed",
                o.name
            )),
            None => Verdict::Mine(
                Certainty::Likely,
                format!("carries its developer's team id {t}"),
            ),
        });
    }
    let plain = low.strip_suffix(".plist").unwrap_or(&low);
    if id.names.iter().any(|x| spells(x, plain)) {
        let rival = others
            .iter()
            .find(|o| o.names.iter().any(|x| spells(x, plain)));
        return Some(match rival {
            Some(o) => Verdict::Shared(format!("{} has the same name", o.name)),
            None => Verdict::Mine(Certainty::Possible, "has the app's name".into()),
        });
    }
    None
}

fn is_uuid(n: &str) -> bool {
    n.len() == 36 && n.matches('-').count() == 4
}

/// The bundle id a sandbox container belongs to, for containers named by a UUID.
/// Not tried without Full Disk Access: it would fail and might make macOS ask.
fn container_id(env: &Env, p: &Path) -> Option<String> {
    if !env.full_disk_access() {
        return None;
    }
    let v = plist::Value::from_file(p.join(".com.apple.containermanagerd.metadata.plist")).ok()?;
    v.as_dictionary()?
        .get("MCMMetadataIdentifier")?
        .as_string()
        .map(str::to_owned)
}

#[derive(Default)]
pub struct Found {
    pub items: Vec<Item>,
    /// Places macOS did not let Owl search.
    pub unread: Vec<PathBuf>,
}

impl Found {
    /// What the user should know about places that were not searched.
    pub fn notice(&self, env: &Env) -> Option<String> {
        let first = env.pretty(self.unread.first()?);
        let (more, them) = match self.unread.len() - 1 {
            0 => (String::new(), "it"),
            n => (format!(" and {}", fsutil::count(n, "other place")), "them"),
        };
        Some(format!(
            "macOS did not let Owl look in {first}{more}. Allow Full Disk Access to include {them}."
        ))
    }
}

/// The same for lists of files, where a place may also be closed because it is only in iCloud.
pub fn incomplete(env: &Env, unread: &[PathBuf]) -> Option<String> {
    let first = env.pretty(unread.first()?);
    let more = match unread.len() - 1 {
        0 => String::new(),
        n => format!(" and {}", fsutil::count(n, "other place")),
    };
    Some(format!(
        "Owl could not look in {first}{more}, so something may be missing here."
    ))
}

struct Search<'a> {
    env: &'a Env,
    id: &'a Identity,
    others: &'a [Other],
    prov: Option<u64>,
    /// `prov` came from the app's own data and no other app has it, so it names this app alone.
    prov_own: bool,
    /// What the app was seen writing.
    seen: Vec<PathBuf>,
}

impl Search<'_> {
    /// Electron keeps its data under the name written in the app's own package file.
    fn electron(&self, n: &str, v: Verdict) -> Verdict {
        match v {
            Verdict::Mine(c, _)
                if c != Certainty::Certain
                    && self.id.data_name.as_ref().is_some_and(|d| same_name(d, n)) =>
            {
                match self
                    .others
                    .iter()
                    .find(|o| o.names.iter().any(|x| same_name(x, n)))
                {
                    Some(o) => Verdict::Shared(format!("{} has the same name", o.name)),
                    None => Verdict::Mine(
                        Certainty::Certain,
                        "the data folder named in the app's own package file".into(),
                    ),
                }
            }
            v => v,
        }
    }

    fn same_developer(&self, o: &Other) -> bool {
        vendor(&o.id) == self.id.vendor() || o.team.is_some() && o.team == self.id.team
    }

    /// Where Electron itself makes a folder with that name.
    fn electron_place(&self, base: &Path) -> bool {
        ["Application Support", "Caches", "Logs"]
            .iter()
            .any(|d| base == self.env.h("Library").join(d))
    }

    /// Downloads of the updater most Electron apps ship, under the name their own settings give.
    fn updates(&self, base: &Path, n: &str) -> Option<Verdict> {
        let own = self.id.updater_cache.as_ref()?;
        if own != n || base != self.env.h("Library/Caches") {
            return None;
        }
        let same = |o: &&Other| {
            crate::identity::updater_cache(&o.path).is_some_and(|c| c.eq_ignore_ascii_case(n))
        };
        Some(match self.others.iter().find(same) {
            Some(o) => Verdict::Shared(format!("{} may use it too", o.name)),
            None => Verdict::Mine(
                Certainty::Certain,
                "the update folder named in the app's own settings file".into(),
            ),
        })
    }

    /// macOS keeps "<program>_<id of this Mac>.plist" for every program that crashed.
    fn crash_record(&self, what: &str, n: &str) -> Option<Verdict> {
        if what != "Crash report settings" {
            return None;
        }
        let (exec, mac) = n.strip_suffix(".plist")?.rsplit_once('_')?;
        // "Intervals" is the list macOS keeps about all of them.
        if !is_uuid(mac) || exec == "Intervals" || !self.id.execs.iter().any(|x| x == exec) {
            return None;
        }
        let low = exec.to_lowercase();
        let named = |o: &&Other| o.names.iter().any(|x| same_name(x, &low));
        if let Some(o) = self.others.iter().find(named) {
            return Some(Verdict::Shared(format!("{} has the same name", o.name)));
        }
        // Helpers called "Updater" are common; "Example Helper" is this app's.
        let own = self.id.names.iter().any(|x| low.starts_with(x.as_str()));
        Some(Verdict::Mine(
            if own {
                Certainty::Certain
            } else {
                Certainty::Likely
            },
            format!("macOS keeps it about crashes of {exec}"),
        ))
    }

    fn add(&self, out: &mut Vec<Item>, p: PathBuf, what: &str, v: Verdict) {
        let (c, why, blocked) = match v {
            Verdict::Mine(c, w) => (c, w, None),
            Verdict::Shared(w) => (Certainty::Possible, w.clone(), Some(w)),
        };
        let low = name(&p).to_lowercase();
        let hint = c == Certainty::Likely
            || c == Certainty::Possible && self.id.names.iter().any(|x| spells(x, &low));
        // The app's name plus proof that the same software wrote the file is better than a name alone.
        let (c, why) = if c == Certainty::Possible
            && blocked.is_none()
            && self.prov.is_some()
            && fsutil::provenance(&p) == self.prov
        {
            (
                // The name, and a mark macOS itself put there: two independent signs.
                if self.prov_own {
                    Certainty::Certain
                } else {
                    Certainty::Likely
                },
                format!("{why} and was created by the same software"),
            )
        } else {
            (c, why)
        };
        // So are the name or Homebrew's list, and the app at work in that very folder.
        let (c, why) = if hint
            && c != Certainty::Certain
            && blocked.is_none()
            && self.seen.iter().any(|s| s.starts_with(&p))
            && named_inside(&p, self.others).is_none()
        {
            (
                Certainty::Certain,
                format!("{why}, and the app was seen writing there"),
            )
        } else {
            (c, why)
        };
        let mut i = Item::new(p, what, why, Scope::Uninstall).sure(c);
        i.selected = c == Certainty::Certain;
        i.blocked = blocked;
        out.push(i);
    }

    /// The same for what is only a guess unless something else speaks for the app too.
    fn by_hand(&self, out: &mut Vec<Item>, p: PathBuf, what: &str, v: Verdict) {
        self.add(out, p, what, v);
        if let Some(i) = out.last_mut() {
            i.by_hand = i.certainty != Certainty::Certain;
        }
    }

    /// Lists what begins with the app's name, such as `Orbit.log`, `orbit-cache` or `.orbitrc`,
    /// unless it may be named after another installed app.
    fn begins(&self, out: &mut Vec<Item>, p: PathBuf, what: &str) {
        let n = fsutil::composed(&name(&p)).to_lowercase();
        // Reports are judged by what they say, and apps are not data.
        if what.starts_with("Crash report") || fsutil::ext(&p) == "app" {
            return;
        }
        let heads: Vec<&str> = (n.char_indices())
            .filter(|(i, c)| *i > 0 && " -_.(".contains(*c))
            .map(|(i, _)| &n[..i])
            .chain(n.strip_prefix('.').and_then(|r| r.strip_suffix("rc")))
            .collect();
        let has = |x: &str| x.chars().count() >= 3 && heads.iter().any(|h| spells(x, h));
        let product = self.program();
        let named = self.id.names.iter().any(|x| has(x))
            || product.as_ref().is_some_and(|x| has(x))
            || self.of_program(&p);
        let theirs = |o: &Other| claims(&n, o) || o.names.iter().any(|x| has(x));
        if named && !self.others.iter().any(theirs) {
            let v = Verdict::Mine(
                Certainty::Possible,
                "its name begins with the app's name".into(),
            );
            self.by_hand(out, p, what, v);
        }
    }

    /// The third part of the bundle id, which is a name when a program of the app is called that.
    fn program(&self) -> Option<String> {
        let product = self.id.main_id().split('.').nth(2)?.to_owned();
        let same = |e: &String| e.to_lowercase() == product;
        (product.len() >= 3 && self.id.execs.iter().any(same)).then_some(product)
    }

    /// Is this the hidden folder in home that has the name of the app's program? A command-line
    /// tool with that name keeps its files there as well.
    fn of_program(&self, p: &Path) -> bool {
        let n = name(p).to_lowercase();
        p.parent() == Some(&self.env.home)
            && n.strip_prefix('.')
                .is_some_and(|n| self.program().is_some_and(|x| x == n))
            && judge(&n[1..], self.id, self.others).is_none()
    }

    /// Whatever speaks for the app, these are only shown. The user decides about each.
    fn only_shown(&self, p: &Path) -> bool {
        p.parent() == Some(&self.env.h("Library/Sounds")) || self.of_program(p)
    }

    fn place(&self, base: &Path, depth: u8, what: &str, unread: &mut Vec<PathBuf>) -> Vec<Item> {
        let mut out = Vec::new();
        let list = match fsutil::read_dir(base) {
            Ok(l) => l,
            Err(e) => {
                if fsutil::is_denied(&e) {
                    unread.push(base.into());
                }
                return out;
            }
        };
        let vendor_part = self
            .id
            .main_id()
            .split('.')
            .nth(1)
            .unwrap_or_default()
            .to_owned();
        for e in list {
            let n = e.name.to_string_lossy().into_owned();
            let p = base.join(&e.name);
            if self.id.cask.as_ref().is_some_and(|c| c.record == p) {
                continue; // listed with its own reason
            }
            if is_uuid(&n) && what.contains("container") {
                if !self.env.full_disk_access() {
                    unread.push(base.into()); // whose it is can only be read inside
                }
                if let Some(v @ (Verdict::Mine(Certainty::Certain, _) | Verdict::Shared(_))) =
                    container_id(self.env, &p).and_then(|c| judge(&c, self.id, self.others))
                {
                    self.add(&mut out, p, what, v);
                }
                continue;
            }
            if is_apple(&n) {
                continue;
            }
            // Links in bin folders and completions point into the bundle.
            if e.kind == Kind::Link
                && std::fs::read_link(&p).is_ok_and(|t| {
                    let t = if t.is_absolute() { t } else { base.join(t) };
                    t.starts_with(&self.id.app.path)
                })
            {
                self.add(
                    &mut out,
                    p,
                    what,
                    Verdict::Mine(Certainty::Certain, "links to a file inside the app".into()),
                );
                continue;
            }
            if let Some(v) = judge(&n, self.id, self.others) {
                let v = if self.electron_place(base) {
                    self.electron(&n, v)
                } else {
                    v
                };
                let v = match v {
                    Verdict::Mine(Certainty::Certain, w)
                        if fsutil::is_real_dir(&p)
                            && shared_folder(&p, self.id, self.others).is_some() =>
                    {
                        Verdict::Shared(shared_folder(&p, self.id, self.others).unwrap_or(w))
                    }
                    other => other,
                };
                self.add(&mut out, p, what, v);
                continue;
            }
            if self.id.data_name.as_ref().is_some_and(|d| same_name(d, &n))
                && self.electron_place(base)
            {
                let v = self.electron(&n, Verdict::Mine(Certainty::Possible, String::new()));
                let v = match v {
                    Verdict::Mine(Certainty::Certain, w)
                        if fsutil::is_real_dir(&p)
                            && shared_folder(&p, self.id, self.others).is_some() =>
                    {
                        Verdict::Shared(shared_folder(&p, self.id, self.others).unwrap_or(w))
                    }
                    other => other,
                };
                self.add(&mut out, p, what, v);
                continue;
            }
            if let Some(v) = self
                .updates(base, &n)
                .or_else(|| self.crash_record(what, &n))
            {
                self.add(&mut out, p, what, v);
                continue;
            }
            if what == places::BROWSER
                && fsutil::ext(&p) == "json"
                && manifest_target(&p).is_some_and(|t| t.starts_with(&self.id.app.path))
            {
                self.add(
                    &mut out,
                    p,
                    what,
                    Verdict::Mine(
                        Certainty::Certain,
                        "connects browsers to a program inside the app".into(),
                    ),
                );
                continue;
            }
            self.begins(&mut out, p.clone(), what);
            if depth == 2 && e.kind == Kind::Dir {
                // Vendor/Product, as in Google/Chrome.
                let l = n.to_lowercase();
                let is_vendor = l == vendor_part
                    || l.replace(' ', "") == vendor_part
                    || extends(&l, &self.id.vendor())
                    || l.starts_with(&format!("{vendor_part} "));
                // With no other app of the developer, the rest in there may be this one's too.
                let alone = vendor_part != "github"
                    && vendor_part.len() >= 3
                    && l.replace([' ', '-'], "") == vendor_part.replace('-', "")
                    && !self.others.iter().any(|o| self.same_developer(o));
                let kids = fsutil::read_dir(&p);
                if kids.as_ref().is_err_and(fsutil::is_denied) {
                    unread.push(p.clone());
                }
                for q in kids.unwrap_or_default() {
                    let qn = q.name.to_string_lossy().into_owned();
                    // Google/Chrome spells out com.google.Chrome, which is as good as the id itself.
                    let main = self.id.main_id();
                    if main.split('.').count() == 3
                        && main
                            .split_once('.')
                            .is_some_and(|(_, r)| r == format!("{l}.{}", qn.to_lowercase()))
                    {
                        let rival = self
                            .others
                            .iter()
                            .find(|o| o.names.iter().any(|x| same_name(x, &qn)) || o.id == main);
                        let v = match rival {
                            Some(o) => Verdict::Shared(format!("{} may use it too", o.name)),
                            None => Verdict::Mine(
                                Certainty::Certain,
                                format!("developer and product folder of {main}"),
                            ),
                        };
                        self.add(&mut out, p.join(&q.name), what, v);
                        continue;
                    }
                    match judge(&qn, self.id, self.others) {
                        Some(v @ (Verdict::Mine(Certainty::Certain, _) | Verdict::Shared(_))) => {
                            self.add(&mut out, p.join(&q.name), what, v)
                        }
                        Some(Verdict::Mine(_, w)) if is_vendor => self.add(
                            &mut out,
                            p.join(&q.name),
                            what,
                            Verdict::Mine(
                                Certainty::Likely,
                                format!("{w}, in its developer's folder"),
                            ),
                        ),
                        None if is_vendor
                            && self.id.main_id().split('.').nth(2)
                                == Some(qn.to_lowercase().as_str()) =>
                        {
                            let rival = self.others.iter().find(|o| {
                                vendor(&o.id) == self.id.vendor()
                                    && o.id.split('.').nth(2) == Some(qn.to_lowercase().as_str())
                            });
                            let v = match rival {
                                Some(o) => Verdict::Shared(format!("{} may use it too", o.name)),
                                None => Verdict::Mine(
                                    Certainty::Likely,
                                    "product folder inside its developer's folder".into(),
                                ),
                            };
                            self.add(&mut out, p.join(&q.name), what, v);
                        }
                        None if alone && !is_apple(&qn) && qn != ".DS_Store" => {
                            let q = p.join(&q.name);
                            let v = match claimed(self.env, &q, self.others) {
                                Some(w) => Verdict::Shared(w),
                                None => Verdict::Mine(
                                    Certainty::Possible,
                                    "in the folder of its developer, who has no other app here"
                                        .into(),
                                ),
                            };
                            self.by_hand(&mut out, q, what, v);
                        }
                        None => self.begins(&mut out, p.join(&q.name), what),
                        _ => {}
                    }
                }
            }
        }
        out
    }

    /// Crash reports name the program and usually the bundle id.
    fn reports(&self, dir: &Path, unread: &mut Vec<PathBuf>) -> Vec<Item> {
        let list = match fsutil::read_dir(dir) {
            Ok(l) => l,
            Err(e) => {
                if fsutil::is_denied(&e) {
                    unread.push(dir.into());
                }
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        for e in list.into_iter().filter(|e| e.kind == Kind::File) {
            let p = dir.join(&e.name);
            let n = e.name.to_string_lossy();
            let n = fsutil::composed(&n);
            if !matches!(
                fsutil::ext(&p).as_str(),
                "ips" | "crash" | "diag" | "hang" | "spin" | "shutdownstall" | "panic"
            ) {
                continue;
            }
            let Some(exec) = self.id.execs.iter().find(|x| {
                n.strip_prefix(&*fsutil::composed(x))
                    .is_some_and(|r| r.starts_with(['-', '_', '.']))
            }) else {
                continue;
            };
            let v = match report_about(&p) {
                Some(b) if self.others.iter().any(|o| o.ids.contains(&b)) => continue,
                Some(b) if self.id.ids.contains(&b) => {
                    Verdict::Mine(Certainty::Certain, format!("report about {b}"))
                }
                Some(_) => continue,
                None => Verdict::Mine(
                    Certainty::Likely,
                    format!("report about a program called {exec}"),
                ),
            };
            self.add(&mut out, p, "Crash report", v);
        }
        out
    }
}

/// The bundle id a crash report is about: in the first line of an .ips file, which is JSON, or in
/// the "Identifier:" line of the plain text kinds.
fn report_about(p: &Path) -> Option<String> {
    use std::io::Read;
    let mut b = Vec::new();
    std::fs::File::open(p)
        .ok()?
        .take(64 * 1024)
        .read_to_end(&mut b)
        .ok()?;
    let text = String::from_utf8_lossy(&b);
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(text.lines().next()?) {
        return v["bundleID"].as_str().map(str::to_lowercase);
    }
    text.lines()
        .find_map(|l| l.strip_prefix("Identifier:"))
        .map(|l| l.trim().to_lowercase())
        // Programs without a bundle have only their name there.
        .filter(|l| l.contains('.') && !l.contains(char::is_whitespace))
}

fn manifest_target(p: &Path) -> Option<PathBuf> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(p).ok()?).ok()?;
    Some(PathBuf::from(v["path"].as_str()?))
}

/// Paths that hold the user's own documents or unsaved drafts. Always require explicit selection.
pub fn is_document_path(env: &Env, p: &Path) -> bool {
    [
        "Documents",
        "Movies",
        "Music",
        "Pictures",
        "Desktop",
        "Public",
        "Library/Autosave Information",
    ]
    .iter()
    .any(|d| p.starts_with(env.h(d)))
}

/// Everything that belongs to the app, the app itself first.
pub fn search(env: &Env, id: &Identity, others: &[Other], ctl: &Ctl) -> Found {
    search_with_inventory(env, id, others, (&[], &[]), ctl)
}

/// The same when some installed apps could not be read, or when others leave together with this one.
pub fn search_with_inventory(
    env: &Env,
    id: &Identity,
    others: &[Other],
    (unread_apps, with): (&[PathBuf], &[Identity]),
    ctl: &Ctl,
) -> Found {
    let (prov, prov_own) = match provenance(env, id, others) {
        Some((p, own)) => (Some(p), own),
        None => (None, false),
    };
    let s = Search {
        env,
        id,
        others,
        prov,
        prov_own,
        seen: trace::seen(env, id),
    };
    let tasks: Vec<(PathBuf, u8, &str)> = HOME
        .iter()
        .map(|p| (env.h(p.dir), p.depth, p.what))
        .chain(SYSTEM.iter().map(|p| (env.s(p.dir), p.depth, p.what)))
        .collect();
    let (items, unread): (Vec<Vec<Item>>, Vec<Vec<PathBuf>>) = tasks
        .par_iter()
        .map(|(d, depth, what)| {
            let mut u = Vec::new();
            if ctl.stopped() {
                return (Vec::new(), u);
            }
            ctl.say(format!("Searching {}", env.pretty(d)));
            let mut v = s.place(d, *depth, what, &mut u);
            if d.ends_with("DiagnosticReports") || d.ends_with("Retired") {
                v.extend(s.reports(d, &mut u));
            }
            (v, u)
        })
        .unzip();
    let mut items: Vec<Item> = items.into_iter().flatten().collect();
    let mut unread: Vec<PathBuf> = unread.into_iter().flatten().collect();
    unread.extend(unread_apps.iter().cloned());

    s.loose(&mut items);
    s.recorded(&mut items, &mut unread);
    s.documents(&mut items);
    if let Some(v) = env.var_folder() {
        for (d, what) in [
            ("C", "Cache"),
            ("T", "Temporary files"),
            ("0", "Temporary files"),
            ("X", "Code signing copy"),
        ] {
            items.extend(s.place(&v.join(d), 1, what, &mut unread));
        }
    }
    // Reports about crashes come at any time and say themselves which program they are about.
    let report = |i: &Item| {
        i.path
            .components()
            .any(|c| c.as_os_str() == "DiagnosticReports")
    };
    items.extend((trace::evidence(env, id, others).into_iter()).filter(|i| !report(i)));
    items.retain(|i| !i.path.starts_with(&id.app.path) && fsutil::exists(&i.path));
    // `~/.config` or `~/.local` is no app's, whatever its name. What is in there is found by itself.
    items.retain(|i| !crate::safety::holds_places(env, &i.path));
    // A name match must never take a folder other software shares.
    items.retain(|i| {
        !(i.certainty != Certainty::Certain
            && i.path
                .parent()
                .is_some_and(|p| p == env.s("usr/local") || p == env.s("opt"))
            && places::shared_unix_folder(&name(&i.path)))
    });
    doubt(id, unread_apps, &mut items);
    best(&mut items);
    for i in items.iter_mut().filter(|i| s.only_shown(&i.path)) {
        i.selected = false;
        i.by_hand = true;
    }
    let rivals = trace::rivals(env, id, others);
    review(env, id, others, &rivals, &mut items);
    let open = Opening {
        env,
        id,
        others,
        unread_apps,
        rivals: &rivals,
        written: trace::written(env, id),
        with,
    };
    open.all(&mut items, &[]);
    item::outermost(&mut items);
    if fsutil::exists(&id.app.path) {
        let mut a = Item::new(
            id.app.path.clone(),
            "App",
            "the app itself",
            Scope::Uninstall,
        );
        a.selected = true;
        items.insert(0, a);
    }
    item::measure(env, &mut items, ctl);
    for i in &mut items {
        if i.blocked.is_some() || i.document {
            i.selected = false;
        }
    }
    unread.extend(kept_from_owl(&items));
    // One entry stands for everything that only the administrator can see.
    for p in &mut unread {
        if p.starts_with(env.s("private/var/root")) {
            *p = env.s("private/var/root/Library");
        }
    }
    unread.sort();
    unread.dedup();
    Found { items, unread }
}

/// What macOS does not let Owl look into. Owl cannot say that it checked these.
pub(crate) fn kept_from_owl(items: &[Item]) -> Vec<PathBuf> {
    (items.iter())
        .filter(|i| i.blocked.as_deref() == Some(item::NEEDS_FDA))
        .map(|i| i.path.clone())
        .collect()
}

/// When an installed app could not be read, a name that only begins with this app's bundle id
/// might be that app's.
fn doubt(id: &Identity, unread_apps: &[PathBuf], items: &mut [Item]) {
    if unread_apps.is_empty() {
        return;
    }
    let main = id.main_id();
    for i in items {
        let st = stem(&name(&i.path));
        let is_extended = id.ids.iter().any(|x| {
            st != *x
                && st
                    .strip_prefix(x.as_str())
                    .is_some_and(|r| r.starts_with('.'))
        }) && st != main;
        if is_extended && i.certainty == Certainty::Certain && i.blocked.is_none() {
            i.certainty = Certainty::Possible;
            i.selected = false;
            i.why = format!(
                "{}; another installed app could not be read, so this might belong to it",
                i.why
            );
        }
    }
}

/// What a finder cannot know about an item: whether it is the user's own work, and whether
/// another app has something inside or was seen writing there.
fn review(
    env: &Env,
    id: &Identity,
    others: &[Other],
    rivals: &[trace::AppTrace],
    items: &mut [Item],
) {
    for i in items {
        if is_document_path(env, &i.path) {
            i.document = true;
            i.selected = false;
        }
        if i.blocked.is_none()
            && fsutil::is_real_dir(&i.path)
            && let Some(why) = shared_folder(&i.path, id, others)
        {
            i.blocked = Some(why);
        }
        if i.blocked.is_none()
            && let Some(d) = i.path.parent()
            && d.parent() == Some(&env.home)
            && name(d).starts_with('.')
            && fsutil::exists(&d.join(".git"))
        {
            i.blocked = Some("it is part of a Git repository".into());
        }
        if i.blocked.is_none() {
            i.blocked = trace::rival_inside(&i.path, rivals);
        }
        if i.blocked.is_some() {
            i.selected = false;
        }
    }
}

/// Lists the contents of a folder in its place when the folder itself stays but something inside it
/// is surely the app's. That can then go while the rest stays.
struct Opening<'a> {
    env: &'a Env,
    id: &'a Identity,
    others: &'a [Other],
    unread_apps: &'a [PathBuf],
    rivals: &'a [trace::AppTrace],
    /// What the app itself was seen writing.
    written: Vec<PathBuf>,
    /// The apps that leave at the same time, this one among them.
    with: &'a [Identity],
}

impl Opening<'_> {
    /// `also` names what is sure to go with other apps that leave at the same time.
    fn all(&self, items: &mut Vec<Item>, also: &[PathBuf]) {
        let guard = Guard::new(self.env);
        let allowed = |p: &Path| guard.check(p, Scope::Uninstall).is_ok();
        let sure: Vec<PathBuf> = items
            .iter()
            .filter(|i| i.active() && i.certainty == Certainty::Certain)
            .map(|i| &i.path)
            .chain(also)
            .filter(|p| allowed(p))
            .cloned()
            .collect();
        let mut k = 0;
        while k < items.len() {
            let i = &items[k];
            let shut = i.active()
                || i.document
                || !fsutil::is_real_dir(&i.path)
                || fsutil::exists(&i.path.join(".git"));
            if shut {
                k += 1;
                continue;
            }
            let known = sure.iter().any(|s| *s != i.path && s.starts_with(&i.path));
            // In a folder that is not sure to go, a file may have the app's bundle id for a name.
            let look = known || self.may_look(i);
            let Some(inside) = look.then(|| fsutil::read_dir(&i.path).ok()).flatten() else {
                k += 1;
                continue;
            };
            let named = |e: &fsutil::Entry| {
                self.sure(&e.name.to_string_lossy()).is_some() && allowed(&i.path.join(&e.name))
            };
            if !known && !inside.iter().any(named) {
                k += 1;
                continue;
            }
            let mut folder = items.swap_remove(k);
            if self.for_contents(&folder) {
                // What lies next to it is the app's own only where the folder has its name.
                folder.blocked = judge(&name(&folder.path), self.id, self.others)
                    .is_none()
                    .then(|| "another installed app keeps files in this folder".into());
            }
            // The Finder's note about the folder goes with the folder once it is empty.
            let mut parts: Vec<Item> = inside
                .into_iter()
                .filter(|e| e.name != ".DS_Store")
                .map(|e| folder.path.join(&e.name))
                .filter(|p| !items.iter().any(|x| x.path == *p))
                .map(|p| self.part(&folder, p))
                .collect();
            for id in std::iter::once(self.id).chain(self.with) {
                doubt(id, self.unread_apps, &mut parts);
            }
            review(self.env, self.id, self.others, self.rivals, &mut parts);
            items.extend(parts);
        }
    }

    /// Is this surely the app's, or that of an app that leaves with it?
    fn sure(&self, n: &str) -> Option<String> {
        (std::iter::once(self.id).chain(self.with)).find_map(|id| match judge(n, id, self.others) {
            Some(Verdict::Mine(Certainty::Certain, why)) => Some(why),
            _ => None,
        })
    }

    /// Can this folder hold things of the app, or is it another app's?
    fn may_look(&self, i: &Item) -> bool {
        let n = name(&i.path);
        !matches!(judge(&n, self.id, self.others), Some(Verdict::Shared(_)))
            && !self.others.iter().any(|o| claims(&n, o))
            && (self.env.full_disk_access() || !item::in_container(self.env, &i.path))
    }

    /// Is this folder held back only for single things in it, each of which is found by itself?
    fn for_contents(&self, i: &Item) -> bool {
        let whole = matches!(
            judge(&name(&i.path), self.id, self.others),
            Some(Verdict::Shared(_))
        ) || developer(&name(&i.path), self.others).is_some()
            || claimed(self.env, &i.path, self.others).is_some()
            || (self.rivals.iter().flat_map(|r| &r.entries)).any(|e| i.path.starts_with(&e.path));
        !whole
            && i.blocked.is_some()
            && [
                trace::rival_inside(&i.path, self.rivals),
                shared_descendant(&i.path, self.id, self.others, 6),
                named_inside(&i.path, self.others),
            ]
            .contains(&i.blocked)
    }

    /// One thing in a folder that was opened up. What nothing else is known about is no surer than
    /// the folder was, and stays if the whole folder had to stay.
    fn part(&self, folder: &Item, p: PathBuf) -> Item {
        const IN: &str = "in a folder listed for this reason: ";
        let n = name(&p);
        let why = match folder.why.strip_prefix(IN) {
            Some(_) => folder.why.clone(),
            None => format!("{IN}{}", folder.why),
        };
        let mut i = Item::new(p, folder.what.clone(), why, folder.scope)
            .sure(folder.certainty.max(Certainty::Likely));
        // Only the app's name on the folder says that all of it is the app's.
        i.by_hand = judge(&name(&folder.path), self.id, self.others).is_none();
        match (judge(&n, self.id, self.others), self.sure(&n)) {
            (Some(Verdict::Shared(why)), _) => i.blocked = Some(why),
            (_, Some(why)) => {
                i = i.sure(Certainty::Certain);
                i.selected = true;
                i.by_hand = false;
                i.why = why;
            }
            _ => {
                let seen = self.written.iter().any(|w| i.path.starts_with(w));
                i.blocked = claimed(self.env, &i.path, self.others)
                    .or_else(|| trace::rival(&i.path, self.rivals, !seen))
                    .or_else(|| folder.blocked.clone());
            }
        }
        i
    }
}

/// Opens up folders of this app that hold something sure to go with another app that leaves too.
pub fn open_for(
    env: &Env,
    id: &Identity,
    (others, unread_apps): (&[Other], &[PathBuf]),
    items: &mut Vec<Item>,
    (also, with): (&[PathBuf], &[Identity]),
    ctl: &Ctl,
) {
    let known: std::collections::HashSet<PathBuf> = items.iter().map(|i| i.path.clone()).collect();
    let open = Opening {
        env,
        id,
        others,
        unread_apps,
        rivals: &trace::rivals(env, id, others),
        written: trace::written(env, id),
        with,
    };
    open.all(items, also);
    let (mut old, mut new): (Vec<Item>, Vec<Item>) = std::mem::take(items)
        .into_iter()
        .partition(|i| known.contains(&i.path));
    if !new.is_empty() {
        item::measure(env, &mut new, ctl);
        old.extend(new);
        old.sort_by(|a, b| (a.path != id.app.path, &a.path).cmp(&(b.path != id.app.path, &b.path)));
    }
    *items = old;
}

/// Which of these may not go while the apps in `others` are there, by a fresh search, and why.
pub fn held(
    env: &Env,
    id: &Identity,
    others: &[Other],
    items: &[Item],
    ctl: &Ctl,
) -> Vec<(PathBuf, String)> {
    let found = search(env, id, others, ctl).items;
    items
        .iter()
        .filter(|i| i.path != id.app.path && fsutil::exists(&i.path))
        .filter_map(|i| {
            // Items do not lie inside one another, so at most one is this one or around it.
            let why = match found.iter().find(|x| i.path.starts_with(&x.path)) {
                Some(x) => x.blocked.clone()?,
                None => "an app that stays installed may use it".into(),
            };
            Some((i.path.clone(), why))
        })
        .collect()
}

/// Several finders may list the same path. The strongest evidence wins, but a sharing conflict
/// or a user-document flag always survives.
fn best(items: &mut Vec<Item>) {
    items.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then(b.blocked.is_some().cmp(&a.blocked.is_some()))
            .then(a.certainty.cmp(&b.certainty))
    });
    let mut keep: Vec<Item> = Vec::with_capacity(items.len());
    for i in items.drain(..) {
        if let Some(last) = keep.last_mut()
            && last.path == i.path
        {
            last.by_hand &= i.by_hand;
            if i.document {
                last.document = true;
                last.selected = false;
            }
            if i.blocked.is_some() && last.blocked.is_none() {
                last.blocked = i.blocked;
                last.selected = false;
            }
        } else {
            keep.push(i);
        }
    }
    *items = keep;
}

/// The id macOS stamps on files this app creates, learned from files that are surely its own.
/// Useless when another installed app carries the same id. The flag says whether it can only mean
/// this app: a bundle often carries the id of what installed it, such as Terminal.
pub fn provenance(env: &Env, id: &Identity, others: &[Other]) -> Option<(u64, bool)> {
    let sure = [
        env.h("Library/Application Support").join(&id.app.id),
        env.h("Library/Caches").join(&id.app.id),
        env.h("Library/HTTPStorages").join(&id.app.id),
    ];
    let learned = sure.iter().find_map(|p| fsutil::provenance(p));
    let marks: Vec<(String, Option<u64>)> = others
        .iter()
        .map(|o| (vendor(&o.id), fsutil::provenance(&o.path)))
        .collect();
    whose(learned, id.provenance, &id.vendor(), &marks)
}

/// The rule behind `provenance`, apart from the disk: only macOS can set these marks, so tests
/// cannot make files that carry them.
pub fn whose(
    learned: Option<u64>,
    bundle: Option<u64>,
    developer: &str,
    others: &[(String, Option<u64>)],
) -> Option<(u64, bool)> {
    let p = learned.or(bundle)?;
    let mut carriers = others.iter().filter(|o| o.1 == Some(p)).peekable();
    let own = learned.is_some() && bundle != Some(p) && carriers.peek().is_none();
    let shared = carriers.any(|o| o.0 != developer);
    (!shared).then_some((p, own))
}

/// Where a developer keeps a folder for several apps: `Application Support/Vendor`, `Library/Vendor`.
fn vendor_position(env: &Env, p: &Path) -> bool {
    let Some(up) = p.parent() else { return false };
    let deep = |x: &&places::Place| x.depth == 2;
    HOME.iter().filter(deep).any(|x| env.h(x.dir) == up)
        || SYSTEM.iter().filter(deep).any(|x| env.s(x.dir) == up)
        || (up == env.h("Library") || up == env.s("Library"))
            && !places::standard_library_folder(&name(p))
}

/// A developer's folder with nothing in it but what this app leaves goes as a whole, or an empty
/// folder would stay. It becomes an item of its own, read and checked like any other.
pub fn whole_vendor_folders(
    env: &Env,
    id: &Identity,
    others: &[Other],
    items: &mut Vec<Item>,
    ctl: &Ctl,
) {
    let sibling =
        |o: &Other| vendor(&o.id) == id.vendor() || (o.team.is_some() && o.team == id.team);
    if others.iter().any(sibling) {
        return;
    }
    let plain = |s: &str| s.to_lowercase().replace([' ', '-'], "");
    let part = plain(id.main_id().split('.').nth(1).unwrap_or_default());
    let sure = |i: &Item| i.active() && i.certainty == Certainty::Certain && !i.document;
    let mut parents: Vec<PathBuf> = items
        .iter()
        .filter(|i| sure(i) && i.path != id.app.path)
        .filter_map(|i| i.path.parent().map(Path::to_path_buf))
        .filter(|p| vendor_position(env, p) && !is_apple(&name(p)))
        .filter(|p| {
            part.len() >= 3 && plain(&name(p)).starts_with(&part)
                || id.cask.as_ref().is_some_and(|c| {
                    c.rmdir
                        .iter()
                        .any(|r| r.trim_end_matches('/') == env.pretty(p))
                })
        })
        .collect();
    parents.sort();
    parents.dedup();
    for p in parents {
        let Ok(list) = fsutil::read_dir(&p) else {
            continue;
        };
        let covered = list.iter().all(|e| {
            let q = p.join(&e.name);
            e.name == ".DS_Store" && e.kind == Kind::File
                || items.iter().any(|i| i.path == q && sure(i))
                || e.kind == Kind::Dir && fsutil::read_dir(&q).is_ok_and(|l| l.is_empty())
        });
        let Some(first) = items.iter().find(|i| i.path.parent() == Some(&p)) else {
            continue;
        };
        if !covered {
            continue;
        }
        let why = "its developer's folder, with nothing in it but this app's files";
        let mut whole = [Item::new(
            p.clone(),
            first.what.clone(),
            why,
            Scope::Uninstall,
        )];
        whole[0].selected = true;
        item::measure(env, &mut whole, ctl);
        if whole[0].active() {
            items.retain(|i| !i.path.starts_with(&p));
            items.extend(whole);
        }
    }
}

/// Developers' folders that are empty now that these paths are gone.
pub fn emptied(env: &Env, gone: &[PathBuf], others: &[Other]) -> Vec<PathBuf> {
    let apps = [env.s("Applications"), env.h("Applications")];
    let mut v: Vec<PathBuf> = gone
        .iter()
        .filter(|g| !fsutil::exists(g))
        .filter_map(|g| g.parent())
        .filter(|p| {
            vendor_position(env, p)
                || p.parent() == Some(&env.home)
                    && name(p).starts_with('.')
                    && Guard::new(env)
                        .check_path(p, Scope::Uninstall, true)
                        .is_ok()
                || p.parent().is_some_and(|u| apps.iter().any(|a| a == u)) && name(p) != "Utilities"
        })
        .filter(|p| {
            fsutil::is_real_dir(p)
                && !is_apple(&name(p))
                && !others.iter().any(|o| claims(&name(p), o))
                && fsutil::read_dir(p).is_ok_and(|l| {
                    l.iter()
                        .all(|e| e.name == ".DS_Store" && e.kind == Kind::File)
                })
        })
        .map(Path::to_path_buf)
        .collect();
    v.sort();
    v.dedup();
    v
}

impl Search<'_> {
    /// Folders directly in Library and hidden folders in home.
    fn loose(&self, out: &mut Vec<Item>) {
        for (base, sys) in [
            (self.env.h("Library"), false),
            (self.env.s("Library"), true),
        ] {
            for e in fsutil::read_dir(&base).unwrap_or_default() {
                let n = e.name.to_string_lossy().into_owned();
                if e.kind != Kind::Dir || places::standard_library_folder(&n) {
                    continue;
                }
                let p = base.join(&n);
                let what = if sys {
                    "App data for all users"
                } else {
                    "App data"
                };
                if let Some(v) = judge(&n, self.id, self.others) {
                    self.add(out, p, what, v);
                } else {
                    let vendor_part = self.id.main_id().split('.').nth(1).unwrap_or_default();
                    if n.to_lowercase().replace([' ', '-'], "") == vendor_part.replace('-', "") {
                        for q in fsutil::list(&p) {
                            if let Some(v) = judge(&name(&q), self.id, self.others) {
                                let v = match v {
                                    Verdict::Mine(c, w) => Verdict::Mine(
                                        c.min(Certainty::Likely),
                                        format!("{w}, in its developer's folder"),
                                    ),
                                    s => s,
                                };
                                self.add(out, q, what, v);
                            }
                        }
                    }
                }
            }
        }
        for e in fsutil::read_dir(&self.env.home).unwrap_or_default() {
            let n = e.name.to_string_lossy().into_owned();
            if let Some(rest) = n.strip_prefix('.') {
                let p = self.env.home.join(&n);
                match judge(rest, self.id, self.others) {
                    Some(v) => self.add(out, p, "Hidden folder in home", v),
                    None => self.begins(out, p, "Hidden folder in home"),
                }
            }
        }
    }

    /// Evidence that comes as explicit paths: receipts, Homebrew and launchd jobs.
    fn recorded(&self, out: &mut Vec<Item>, unread: &mut Vec<PathBuf>) {
        // Files of a package that also installed an app which stays may be needed by that app.
        // Asked once for each package: it may list thousands of files.
        let kept: std::collections::HashMap<&str, String> = (self.id.receipts.iter())
            .filter_map(|r| {
                let o = receipts::also_installed(self.env, r, self.others)?;
                Some((
                    r.as_str(),
                    format!("the package {r} also installed {}", o.name),
                ))
            })
            .collect();
        let kept = |r: &str| kept.get(r).cloned();
        let (owned, unread_receipts) = receipts::owned(self.env, self.id, self.others);
        unread.extend(unread_receipts);
        for (p, r) in owned {
            let v = match (judge(&name(&p), self.id, self.others), kept(&r)) {
                (
                    Some(v @ (Verdict::Shared(_) | Verdict::Mine(Certainty::Certain, _))),
                    Some(_),
                ) => v,
                (_, Some(why)) => Verdict::Shared(why),
                _ => Verdict::Mine(
                    Certainty::Certain,
                    format!("listed in the installer receipt {r}"),
                ),
            };
            self.add(out, p, "Installed file", v);
        }
        for r in receipts::all(self.env)
            .iter()
            .filter(|r| self.id.receipts.contains(&r.id))
        {
            let v = kept(&r.id).map_or_else(
                || {
                    Verdict::Mine(
                        Certainty::Certain,
                        format!("receipt of the package {}", r.id),
                    )
                },
                Verdict::Shared,
            );
            for f in [r.plist.clone(), r.plist.with_extension("bom")] {
                if fsutil::exists(&f) {
                    self.add(out, f, "Installer receipt", v.clone());
                }
            }
        }
        if let Some(c) = &self.id.cask {
            let shared_cask = c
                .shared_with(&self.id.app.path, self.others)
                .map(|o| format!("the cask {} also installed {}", c.token, o.name));
            let shared_data = shared_cask.clone().or_else(|| copy(self.id, self.others));
            self.add(
                out,
                c.record.clone(),
                "Homebrew record",
                match &shared_cask {
                    Some(why) => Verdict::Shared(why.clone()),
                    None => Verdict::Mine(
                        Certainty::Certain,
                        format!("the app was installed as the cask {}", c.token),
                    ),
                },
            );
            if shared_cask.is_none() {
                for p in brew::downloads(self.env, &c.token) {
                    self.add(
                        out,
                        p,
                        "Homebrew download",
                        Verdict::Mine(
                            Certainty::Certain,
                            format!("Homebrew downloaded it to install the cask {}", c.token),
                        ),
                    );
                }
            }
            let lone = shared_cask.is_none() && !self.others.iter().any(|o| self.same_developer(o));
            for p in c.zap.iter().flat_map(|z| brew::expand(z)) {
                if p == self.id.app.path || is_apple(&name(&p)) {
                    continue;
                }
                let named = judge(&name(&p), self.id, self.others);
                let kept = (shared_data.clone())
                    .or_else(|| claimed(self.env, &p, self.others).filter(|_| named.is_none()));
                let v = match (named, kept) {
                    (Some(v @ Verdict::Shared(_)), _) => v,
                    (Some(v @ Verdict::Mine(Certainty::Certain, _)), None) => v,
                    (_, Some(why)) => Verdict::Shared(why),
                    // Two independent signs: the name, and Homebrew's record of this very app.
                    (Some(_), None) => Verdict::Mine(
                        Certainty::Certain,
                        format!(
                            "has the app's name, and Homebrew's record of {} lists it",
                            c.token
                        ),
                    ),
                    (None, None) if lone => Verdict::Mine(
                        Certainty::Likely,
                        format!("Homebrew lists it as left behind by {}", c.token),
                    ),
                    (None, None) => Verdict::Mine(
                        Certainty::Possible,
                        "Homebrew lists it, but other apps of this developer are installed".into(),
                    ),
                };
                self.add(out, p, "App data", v);
            }
        }
        let all_jobs = services::jobs(self.env);
        for (j, claim) in services::of_app_checked(self.env, self.id, self.others) {
            let (mine, job_shared) = match claim {
                services::JobClaim::Mine(why) => (Verdict::Mine(Certainty::Certain, why), None),
                services::JobClaim::Shared(why) => (Verdict::Shared(why.clone()), Some(why)),
            };
            // Only examine the executable the job runs, never paths passed as arguments.
            if let Some(t) = j.executable(self.env) {
                let helper_place = !t.starts_with(&self.id.app.path)
                    && (t.starts_with(self.env.s("Library/PrivilegedHelperTools"))
                        || t.starts_with(self.env.s("Library/Application Support")));
                if helper_place && fsutil::exists(&t) {
                    let other_job = all_jobs
                        .iter()
                        .find(|o| o.plist != j.plist && o.executable(self.env).as_ref() == Some(&t))
                        .map(|o| format!("another background item ({}) uses it too", o.label));
                    let app_claim = match judge(&name(&t), self.id, self.others) {
                        Some(Verdict::Shared(w)) => Some(w),
                        _ => None,
                    };
                    let helper_verdict = match job_shared.or(other_job).or(app_claim) {
                        Some(why) => Verdict::Shared(why),
                        None => Verdict::Mine(
                            Certainty::Certain,
                            format!("run by the app's background item {}", j.label),
                        ),
                    };
                    self.add(out, t, "Background program", helper_verdict);
                }
            }
            self.add(
                out,
                j.plist,
                if j.system {
                    "Background service"
                } else {
                    "Background item"
                },
                mine,
            );
        }
    }

    /// Folders with the user's own work. Listed apart, never preselected.
    fn documents(&self, out: &mut Vec<Item>) {
        for d in [
            "Documents",
            "Movies",
            "Music",
            "Pictures",
            "Desktop",
            "Public",
        ] {
            let p = self.env.h(d).join(&self.id.app.name);
            if fsutil::is_real_dir(&p) {
                let mut i = Item::new(
                    p,
                    "Your documents",
                    format!("a folder in {d} with the app's name; it may hold your own work"),
                    Scope::Uninstall,
                )
                .sure(Certainty::Possible);
                i.document = true;
                out.push(i);
            }
        }
    }
}

/// Data of apps that are no longer installed. Never preselected.
pub fn leftovers(env: &Env, ctl: &Ctl) -> Found {
    ctl.say("Reading which apps are installed");
    let mut others = crate::identity::others(env, &[]);
    others.extend(crate::plugins::installed(env));
    let run = crate::running::Running::scan(env);
    let vendors: std::collections::HashSet<String> = others
        .iter()
        .flat_map(|o| o.ids.iter().map(|i| vendor(i)))
        .collect();
    let teams: std::collections::HashSet<String> = others
        .iter()
        .filter_map(|o| o.team.as_ref().map(|t| t.to_lowercase()))
        .collect();
    let brewed: std::collections::HashSet<String> =
        [env.s("opt/homebrew/Cellar"), env.s("usr/local/Cellar")]
            .iter()
            .flat_map(|d| fsutil::list(d))
            .map(|p| name(&p).to_lowercase())
            .collect();
    // A background item whose program still exists is in use, whatever its name.
    let working: std::collections::HashSet<PathBuf> = services::jobs(env)
        .into_iter()
        .filter(|j| !j.broken(env))
        .map(|j| j.plist)
        .collect();
    let receipt_ids: std::collections::HashSet<String> = receipts::all(env)
        .into_iter()
        .map(|r| r.id.to_lowercase())
        .collect();
    let (mut out, mut unread) = (Vec::new(), Vec::new());
    let fda = env.full_disk_access();
    let homes = HOME
        .iter()
        .filter(|p| {
            p.dir.starts_with("Library/")
                && p.depth <= 2
                && !p.dir.contains("Diagnostic")
                && !p.dir.contains("sharedfilelist")
                && p.what != "Font"
                && p.what != places::SOUND
        })
        .map(|p| (env.h(p.dir), p.what));
    let sys = SYSTEM
        .iter()
        .filter(|p| {
            [
                "Library/Application Support",
                "Library/Caches",
                "Library/Preferences",
                "Library/Logs",
                "Library/PrivilegedHelperTools",
            ]
            .contains(&p.dir)
        })
        .map(|p| (env.s(p.dir), p.what));
    for (d, what) in homes.chain(sys) {
        if ctl.stopped() {
            break;
        }
        ctl.say(format!("Searching {}", env.pretty(&d)));
        let list = fsutil::read_dir(&d);
        if list.as_ref().is_err_and(fsutil::is_denied) {
            unread.push(d.clone());
        }
        for e in list.unwrap_or_default() {
            let n = e.name.to_string_lossy().into_owned();
            let p = d.join(&e.name);
            let real = if is_uuid(&n) {
                if !fda && what.contains("container") && unread.last() != Some(&d) {
                    unread.push(d.clone());
                }
                container_id(env, &p).unwrap_or_default()
            } else {
                n.clone()
            };
            let s = stem(&real);
            let parts: Vec<&str> = s.split('.').collect();
            let dns = parts.len() >= 3
                && parts.iter().all(|x| !x.is_empty() && !x.contains(' '))
                && parts[0].len() <= 7
                && parts[0].chars().all(|c| c.is_ascii_lowercase());
            let team = n
                .split('.')
                .next()
                .is_some_and(|t| is_team(t) && teams.contains(&t.to_lowercase()));
            if !dns
                || team
                || working.contains(&p)
                || is_apple(&real)
                || is_apple(&n)
                || vendors.contains(&vendor(&s))
                || run.owner(&s).is_some()
                || brewed.contains(parts[parts.len() - 1])
                || crate::identity::generic_id(&s)
            {
                continue;
            }
            let has_record = receipt_ids.contains(&s)
                || trace::load(env, &s).is_some()
                || is_uuid(&n) && !real.is_empty();
            let (certainty, why) = if has_record {
                (
                    Certainty::Likely,
                    format!("matches the recorded identifier {s}, and no installed app uses it"),
                )
            } else {
                (
                    Certainty::Possible,
                    format!(
                        "looks like the identifier {s}, but no record proves an app created it"
                    ),
                )
            };
            out.push(Item::new(p, what, why, Scope::Uninstall).sure(certainty));
        }
    }
    for j in services::jobs(env).into_iter().filter(|j| j.broken(env)) {
        let gone = j
            .program
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        out.push(Item::new(
            j.plist,
            "Broken background item",
            format!("the program it starts is gone: {gone}"),
            Scope::Uninstall,
        ));
    }
    best(&mut out);
    item::outermost(&mut out);
    item::measure(env, &mut out, ctl);
    out.sort_by_key(|i| std::cmp::Reverse(i.size));
    Found { items: out, unread }
}
