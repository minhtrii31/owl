//! Audio plug-ins that are installed. They are no apps, but own files just like one.
use crate::env::Env;
use crate::fsutil::{self, Kind};
use crate::identity::{self, Other};
use rayon::prelude::*;
use std::path::{Path, PathBuf};

/// Every format has a folder of its own in here, and makers add theirs below.
const FOLDERS: [&str; 2] = [
    "Library/Audio/Plug-Ins",
    "Library/Application Support/Avid/Audio/Plug-Ins",
];

/// Caches that hold more than what can be made again, whether or not a plug-in is installed.
const KEEPS: &[(&str, &str)] = &[
    (
        "com.paceap",
        "Apps and plug-ins may keep their activation here",
    ),
    (
        "com.spotify.client",
        "Spotify may keep changes here that it does not create again",
    ),
];

/// All plug-ins, for all users and for this one, whatever format they have.
pub fn installed(env: &Env) -> Vec<Other> {
    let mut found = Vec::new();
    for d in FOLDERS {
        bundles(&env.s(d), 4, &mut found);
        bundles(&env.h(d), 4, &mut found);
    }
    found
        .par_iter()
        .filter_map(|p| Other::plugin(p))
        .filter(|o| !crate::safety::is_apple(&o.id))
        .collect()
}

/// A folder with an ending and a description of itself is a plug-in; any other may hold some.
fn bundles(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    for e in fsutil::read_dir(dir).unwrap_or_default() {
        let p = dir.join(&e.name);
        if e.kind != Kind::Dir {
            continue;
        }
        if p.extension().is_some() && identity::info_plist(&p).is_some() {
            out.push(p);
        } else if depth > 0 {
            bundles(&p, depth - 1, out);
        }
    }
}

fn squeezed(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// Why a cache with this name may hold an activation or settings, so that the user has to decide.
/// What an installed app calls its own is an ordinary cache, also when its maker sells plug-ins.
pub fn keeps(folder: &str, plugins: &[Other], apps: &[Other]) -> Option<String> {
    let n = crate::find::stem(folder);
    let below = |n: &str, id: &str| {
        n == id
            || n.strip_prefix(id).is_some_and(|r| r.starts_with('.'))
            || n.matches('.').count() >= 2 && id.strip_prefix(n).is_some_and(|r| r.starts_with('.'))
    };
    if let Some((_, why)) = KEEPS.iter().find(|(id, _)| below(&n, id)) {
        return Some((*why).into());
    }
    let why = |o: &Other| format!("The plug-in {} may keep its license here", o.name);
    if let Some(o) = plugins
        .iter()
        .find(|o| o.ids.iter().any(|i| below(&n, i)) || o.names.contains(&n))
    {
        return Some(why(o));
    }
    if apps
        .iter()
        .any(|a| a.ids.iter().any(|i| below(&n, i)) || a.names.contains(&n))
    {
        return None;
    }
    // Makers also use one place for all their plug-ins.
    let maker = |o: &Other| {
        let v = identity::vendor(&o.id);
        if n.contains('.') {
            !identity::generic_id(&o.id) && identity::vendor(&n) == v
        } else {
            v.split('.')
                .nth(1)
                .is_some_and(|w| w.len() >= 4 && squeezed(w) == squeezed(&n))
        }
    };
    plugins.iter().find(|o| maker(o)).map(why)
}
