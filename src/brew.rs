//! Homebrew casks: which cask installed an app and what its `zap` stanza names.
use crate::env::Env;
use crate::fsutil::{self, name};
use crate::identity::App;
use crate::run;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Cask {
    pub token: String,
    pub version: String,
    /// Where the cask came from, such as homebrew/cask. Not known for old installations.
    #[serde(default)]
    pub tap: Option<String>,
    /// The Caskroom folder.
    pub record: PathBuf,
    /// Paths named by `zap` and `uninstall` (`trash`/`delete`), with `~` resolved; may contain `*`.
    pub zap: Vec<String>,
    /// Paths named by `rmdir` (only remove when empty, never proof of owning contents).
    #[serde(default)]
    pub rmdir: Vec<String>,
    pub launchctl: Vec<String>,
    pub pkgs: Vec<String>,
    /// Bundle ids the cask asks to quit, so the ids of what it installs.
    #[serde(default)]
    pub quit: Vec<String>,
}

fn artifacts(c: &mut Cask, v: &serde_json::Value) {
    for a in v.as_array().into_iter().flatten() {
        for k in ["zap", "uninstall"] {
            for z in a[k].as_array().into_iter().flatten() {
                // `rmdir` names shared parents that go only when empty, so it is no evidence.
                for f in ["trash", "delete"] {
                    c.zap.extend(strings(&z[f]));
                }
                c.rmdir.extend(strings(&z["rmdir"]));
                c.launchctl.extend(strings(&z["launchctl"]));
                c.pkgs.extend(strings(&z["pkgutil"]));
                c.quit.extend(strings(&z["quit"]));
            }
        }
    }
}

pub fn prefixes(env: &Env) -> [PathBuf; 2] {
    [env.s("opt/homebrew"), env.s("usr/local")]
}

pub fn tool(env: &Env) -> Option<PathBuf> {
    prefixes(env)
        .into_iter()
        .map(|p| p.join("bin/brew"))
        .find(|p| p.exists() && env.live)
}

pub fn casks(env: &Env) -> Vec<Cask> {
    prefixes(env)
        .iter()
        .flat_map(|p| fsutil::list(&p.join("Caskroom")))
        .filter(|p| fsutil::is_real_dir(p) && !name(p).starts_with('.'))
        .map(|p| read(env, &p))
        .collect()
}

fn read(env: &Env, record: &Path) -> Cask {
    let mut c = Cask {
        token: name(record),
        record: record.into(),
        ..Default::default()
    };
    let mut versions: Vec<PathBuf> = fsutil::list(&record.join(".metadata"))
        .into_iter()
        .filter(|p| fsutil::is_real_dir(p))
        .collect();
    versions.sort_by_key(|p| fsutil::mtime(p));
    if let Some(v) = versions.last() {
        c.version = name(v);
    }
    // Current Homebrew writes everything needed into one receipt; older versions kept a copy of the cask.
    let json = |p: &Path| {
        std::fs::read(p)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
    };
    if let Some(v) = json(&record.join(".metadata/INSTALL_RECEIPT.json")) {
        artifacts(&mut c, &v["uninstall_artifacts"]);
        c.tap = v["source"]["tap"].as_str().map(str::to_owned);
    }
    if c.zap.is_empty() && c.quit.is_empty() {
        let file = versions
            .iter()
            .rev()
            .flat_map(|v| fsutil::list(v))
            .flat_map(|t| fsutil::list(&t.join("Casks")))
            .find(|f| matches!(fsutil::ext(f).as_str(), "json" | "rb"));
        match file {
            Some(f) if fsutil::ext(&f) == "json" => {
                artifacts(&mut c, &json(&f).unwrap_or_default()["artifacts"])
            }
            Some(f) => {
                let text = std::fs::read_to_string(&f).unwrap_or_default();
                let (zap, rmdir) = parse_ruby_zap(&text);
                c.zap = zap;
                c.rmdir = rmdir;
            }
            None => {}
        }
    }
    let home = env.home.to_string_lossy().into_owned();
    let root = env.root.to_string_lossy().trim_end_matches('/').to_owned();
    for z in &mut c.zap {
        *z = match z.strip_prefix('~') {
            Some(r) => format!("{home}{r}"),
            None if z.starts_with(&home) => z.clone(),
            None => format!("{root}{z}"),
        };
    }
    c.zap.retain(|z| !z.contains("#{") && !z.contains(".."));
    c.zap.sort();
    c.zap.dedup();
    c
}

fn strings(v: &serde_json::Value) -> Vec<String> {
    match v {
        serde_json::Value::String(s) => vec![s.clone()],
        serde_json::Value::Array(a) => a.iter().flat_map(strings).collect(),
        _ => Vec::new(),
    }
}

fn quoted(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' || c == '\'' {
            let mut buf = String::new();
            let mut closed = false;
            while let Some(ch) = chars.next() {
                if ch == '\\'
                    && c == '"'
                    && let Some(next) = chars.next()
                {
                    buf.push(next);
                } else if ch == c {
                    closed = true;
                    break;
                } else {
                    buf.push(ch);
                }
            }
            if closed && (buf.starts_with('~') || buf.starts_with('/')) {
                out.push(buf);
            }
        } else if c == '#' {
            for ch in chars.by_ref() {
                if ch == '\n' {
                    break;
                }
            }
        }
    }
    out
}

/// Extract only `trash:`/`delete:` paths (and `rmdir:` separately) from a Ruby cask's `zap` stanza.
fn parse_ruby_zap(text: &str) -> (Vec<String>, Vec<String>) {
    let mut zap = Vec::new();
    let mut rmdir = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let Some(start) = lines.iter().position(|l| {
        let t = l.trim_start();
        t.starts_with("zap ") || t == "zap"
    }) else {
        return (zap, rmdir);
    };
    let base_indent = lines[start].len() - lines[start].trim_start().len();
    let mut block = String::new();
    block.push_str(lines[start].trim_start().strip_prefix("zap").unwrap_or(""));
    block.push('\n');
    let mut bracket_depth: i32 = block
        .chars()
        .map(|c| match c {
            '[' => 1,
            ']' => -1,
            _ => 0,
        })
        .sum();
    for line in &lines[start + 1..] {
        let trimmed = line.trim();
        let indent = line.len() - line.trim_start().len();
        if !trimmed.is_empty() && !trimmed.starts_with('#') {
            let prev_continues = block.trim_end().ends_with(',');
            let zap_key = [
                "trash:",
                "delete:",
                "rmdir:",
                "launchctl:",
                "pkgutil:",
                "quit:",
                "signal:",
                "script:",
            ]
            .iter()
            .any(|k| trimmed.starts_with(k));
            if bracket_depth <= 0 && indent < base_indent {
                break;
            }
            if bracket_depth <= 0 && indent == base_indent && !(prev_continues && zap_key) {
                break;
            }
            if bracket_depth <= 0 && !prev_continues && !zap_key {
                break;
            }
        }
        bracket_depth += line
            .chars()
            .map(|c| match c {
                '[' => 1,
                ']' => -1,
                _ => 0,
            })
            .sum::<i32>();
        block.push_str(line);
        block.push('\n');
    }
    let mut section: Option<&str> = None;
    let mut in_array = false;
    for raw in block.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut rest = line;
        for key in [
            "trash:",
            "delete:",
            "rmdir:",
            "launchctl:",
            "pkgutil:",
            "quit:",
            "signal:",
            "script:",
        ] {
            if let Some(after) = line.strip_prefix(key) {
                section = Some(key);
                rest = after.trim();
                in_array = rest.contains('[');
                break;
            }
        }
        match section {
            Some("trash:") | Some("delete:") => zap.extend(quoted(rest)),
            Some("rmdir:") => rmdir.extend(quoted(rest)),
            _ => {}
        }
        if in_array && rest.contains(']') {
            in_array = false;
            section = None;
        } else if !in_array && !rest.ends_with(',') {
            section = None;
        }
    }
    (zap, rmdir)
}

impl Cask {
    /// Another installed app that shares this cask (suite cask or multi-app installer).
    pub fn shared_with<'a>(
        &self,
        bundle: &Path,
        others: &'a [crate::identity::Other],
    ) -> Option<&'a crate::identity::Other> {
        let linked: Vec<PathBuf> = fsutil::list(&self.record)
            .iter()
            .flat_map(|v| fsutil::list(v))
            .filter_map(|f| std::fs::read_link(&f).ok())
            .collect();
        others.iter().find(|o| {
            o.path != bundle
                && (linked.iter().any(|t| t == &o.path)
                    || (!self.pkgs.is_empty()
                        && self.quit.iter().any(|q| o.ids.contains(&q.to_lowercase()))))
        })
    }
}

/// What Homebrew downloaded to install a cask: the links named after it and the files they point
/// to. A file another cask points to as well is left out.
pub fn downloads(env: &Env, token: &str) -> Vec<PathBuf> {
    let base = env.h("Library/Caches/Homebrew");
    let links: Vec<(PathBuf, PathBuf)> = fsutil::list(&base.join("Cask"))
        .into_iter()
        .filter_map(|l| {
            let t = std::fs::read_link(&l).ok()?;
            let file = t.file_name()?.to_owned();
            // Homebrew writes "../downloads/<file>"; anything else is not its own.
            (t == Path::new("../downloads").join(&file))
                .then(|| (l, base.join("downloads").join(file)))
        })
        .collect();
    let mine = |l: &Path| name(l).split_once("--").is_some_and(|(t, _)| t == token);
    let mut out = Vec::new();
    for (link, file) in links.iter().filter(|(l, _)| mine(l)) {
        out.push(link.clone());
        if fsutil::exists(file) && !links.iter().any(|(l, f)| f == file && !mine(l)) {
            out.push(file.clone());
        }
    }
    out.sort();
    out.dedup();
    out
}

/// A file Homebrew keeps after it installed something, and what the link to it says.
#[derive(Clone, Debug)]
pub struct Kept {
    pub file: PathBuf,
    pub package: String,
    pub version: String,
    /// The newest version of the same package, when this one is older. None: it is the newest, or
    /// the versions cannot be compared.
    pub newer: Option<String>,
}

/// The version in the name of a link: "7.1.1" in "7.1.1.arm64_tahoe.bottle.1.tar.gz".
fn version_in(rest: &str) -> &str {
    if let Some((v, _)) = rest.split_once(".bottle.") {
        return v.rsplit_once('.').map_or(v, |(v, _)| v);
    }
    const ENDS: &[&str] = &[
        ".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst", ".tgz", ".txz", ".tbz", ".zip", ".dmg",
        ".pkg", ".xip", ".7z", ".jar", ".gz", ".xz",
    ];
    ENDS.iter()
        .find_map(|e| rest.strip_suffix(e))
        .unwrap_or(rest)
}

/// The downloads of all packages, casks and formulae.
pub fn kept(env: &Env) -> Vec<Kept> {
    let base = env.h("Library/Caches/Homebrew");
    let mut all: Vec<(String, Kept)> = vec![];
    for (dir, to) in [
        (base.clone(), "downloads"),
        (base.join("Cask"), "../downloads"),
    ] {
        for link in fsutil::list(&dir) {
            let Ok(t) = std::fs::read_link(&link) else {
                continue;
            };
            let Some(file) = t.file_name() else { continue };
            // Anything else is not a link of Homebrew.
            if t != Path::new(to).join(file) {
                continue;
            }
            let file = base.join("downloads").join(file);
            let n = name(&link);
            // "foo--part--1.0" is a part of foo with versions of its own.
            if let Some((package, rest)) = n.rsplit_once("--")
                && fsutil::exists(&file)
            {
                let kept = Kept {
                    file,
                    package: package.into(),
                    version: version_in(rest).into(),
                    newer: None,
                };
                all.push((format!("{to}/{package}"), kept));
            }
        }
    }
    let newer = |(key, k): &(String, Kept)| {
        let clear = |k: &Kept| k.version.starts_with(|c: char| c.is_ascii_digit());
        if !all.iter().filter(|(l, _)| l == key).all(|(_, o)| clear(o)) {
            return None;
        }
        let mut newest = &k.version;
        for (_, o) in all.iter().filter(|(l, _)| l == key) {
            match crate::updates::comparable(&o.version, newest)? {
                std::cmp::Ordering::Greater => newest = &o.version,
                _ => continue,
            }
        }
        // Every version of the package must be known to be in line with the newest one.
        all.iter()
            .filter(|(l, _)| l == key)
            .try_for_each(|(_, o)| crate::updates::comparable(&o.version, newest).map(drop))?;
        crate::updates::comparable(&k.version, newest)?
            .is_lt()
            .then(|| newest.clone())
    };
    let found: Vec<Option<String>> = all.iter().map(newer).collect();
    let mut out: Vec<Kept> = vec![];
    for ((_, k), newer) in all.into_iter().zip(found) {
        // Two links to one file: it is old only when both say so.
        if let Some(o) = out.iter_mut().find(|o| o.file == k.file) {
            if newer.is_none() {
                *o = k;
            }
            continue;
        }
        out.push(Kept { newer, ..k });
    }
    out
}

/// The cask whose Caskroom links to this bundle, or that names it as its app.
pub fn cask_of(casks: &[Cask], bundle: &Path, app: &App) -> Option<Cask> {
    let file = name(bundle);
    let id = app.id.to_lowercase();
    let hit = casks.iter().find(|c| {
        let linked = fsutil::list(&c.record)
            .iter()
            .flat_map(|v| fsutil::list(v))
            .any(|f| name(&f) == file && std::fs::read_link(&f).is_ok_and(|t| t == bundle));
        // Packages leave no link; the record names the app's own id instead.
        let named = !c.pkgs.is_empty() && c.quit.iter().any(|q| q.to_lowercase() == id);
        // Moved apps leave only the metadata; require an exact bundle id entry in zap, never a substring.
        let exact_zap = c.zap.iter().any(|z| {
            let leaf = name(Path::new(z));
            !leaf.contains('*') && crate::find::stem(&leaf) == id
        });
        linked || named || (exact_zap && c.token == app.name.to_lowercase().replace(' ', "-"))
    });
    hit.cloned()
}

/// Existing paths a zap pattern stands for. `*` matches within one name.
pub fn expand(pattern: &str) -> Vec<PathBuf> {
    let mut found = vec![PathBuf::from("/")];
    for part in pattern.split('/').filter(|p| !p.is_empty()) {
        found = found
            .into_iter()
            .flat_map(|d| {
                if part.contains('*') {
                    fsutil::list(&d)
                        .into_iter()
                        .filter(|p| glob(part, &name(p)))
                        .collect()
                } else {
                    let p = d.join(part);
                    if fsutil::exists(&p) { vec![p] } else { vec![] }
                }
            })
            .collect();
    }
    found
}

pub fn glob(pat: &str, s: &str) -> bool {
    let mut parts = pat.split('*');
    let Some(first) = parts.next() else {
        return false;
    };
    let Some(mut rest) = s.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, mid)) = parts.split_last() else {
        return rest.is_empty();
    };
    for m in mid {
        match rest.find(m) {
            Some(i) => rest = &rest[i + m.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

pub fn upgrade(env: &Env, token: &str) -> Result<(), String> {
    let b = tool(env).ok_or("Homebrew is not installed")?;
    let o = run::tool_env(
        &b.to_string_lossy(),
        &["upgrade", "--cask", token],
        // Nobody is there to answer a question.
        &[
            ("HOMEBREW_NO_ASK", "1"),
            ("HOMEBREW_NO_ANALYTICS", "1"),
            ("HOMEBREW_NO_ENV_HINTS", "1"),
        ],
        None,
        Duration::from_secs(1800),
    );
    if o.ok() {
        return Ok(());
    }
    if o.err.contains("sudo:") {
        return Err(format!(
            "Homebrew needs your password for this app. Run this in Terminal: brew upgrade --cask {token}"
        ));
    }
    // Warnings come first and say little about why it stopped.
    let error = o.err.lines().find_map(|l| l.strip_prefix("Error: "));
    Err(error.map_or_else(|| o.reason(), |l| l.trim().to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn globbing_stays_within_a_name() {
        assert!(glob("com.foo.*", "com.foo.bar"));
        assert!(glob("*.foo*.plist", "x.foo.y.plist"));
        assert!(!glob("com.foo.*", "com.food"));
        assert!(!glob("com.foo", "com.foo.bar"));
    }
}
