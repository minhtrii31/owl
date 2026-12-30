//! What macOS remembers about an app outside its files: Launch Services,
//! privacy permissions, Dock, default apps, login items, keychain, shell profiles.
use crate::env::Env;
use crate::fsutil::{self, name};
use crate::identity::{Identity, Other};
use crate::item::Certainty;
use crate::journal::Step;
use crate::run::tool;
use crate::sys::{keychain, loginitems, sqlite};
use objc2_core_foundation::{
    CFArray, CFPreferencesAppSynchronize, CFPreferencesCopyAppValue, CFPreferencesSetAppValue,
    CFRetained, CFString, CFType,
};
use serde::Serialize;
use std::path::{Path, PathBuf};

pub const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";
const HANDLERS: &str = "com.apple.LaunchServices/com.apple.launchservices.secure";
pub const PROFILES: &[&str] = &[
    ".zshrc",
    ".zprofile",
    ".zshenv",
    ".zlogin",
    ".profile",
    ".bash_profile",
    ".bashrc",
    ".bash_login",
    ".config/fish/config.fish",
];

/// Something on the disk that is listed for the app, for finding lines that refer to it.
#[derive(Clone, Debug)]
pub struct Known {
    pub path: PathBuf,
    /// Is it the app's, or may it be another's?
    pub sure: bool,
}

/// A registration, shown and selected like an item.
#[derive(Clone, Debug, Serialize)]
pub struct Reg {
    pub step: Step,
    pub title: String,
    pub why: String,
    pub certainty: Certainty,
    pub selected: bool,
    /// Said next to it, for example that it cannot be undone.
    pub note: Option<String>,
    /// Why it has to stay.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked: Option<String>,
    /// Extra identity data (such as a Keychain persistent ref) kept out of `Step`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<serde_json::Value>,
}

impl Reg {
    pub fn is_keychain(&self) -> bool {
        matches!(self.step, Step::Keychain { .. })
    }
}

/// Something only macOS or the user can remove, with what to do about it.
#[derive(Clone, Debug, Serialize)]
pub struct Manual {
    pub what: String,
    pub why: String,
    pub action: String,
}

// ---- preferences ----

fn pref_path(env: &Env, domain: &str) -> PathBuf {
    env.h("Library/Preferences").join(format!("{domain}.plist"))
}

fn pref_array(env: &Env, domain: &str, key: &str) -> Vec<plist::Value> {
    if !env.live {
        let v = plist::Value::from_file(pref_path(env, domain)).ok();
        return v
            .and_then(|v| v.as_dictionary()?.get(key)?.as_array().cloned())
            .unwrap_or_default();
    }
    let (d, k) = (CFString::from_str(domain), CFString::from_str(key));
    // SAFETY: plain preference reads with CF strings.
    let v: Option<CFRetained<CFType>> = CFPreferencesCopyAppValue(&k, &d);
    v.and_then(|v| crate::sys::cf::to_plist(&v))
        .and_then(plist::Value::into_array)
        .unwrap_or_default()
}

fn set_pref_array(env: &Env, domain: &str, key: &str, a: Vec<plist::Value>) -> Result<(), String> {
    if !env.live {
        let p = pref_path(env, domain);
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        if !crate::journal::local_path(env, &p) || !p.starts_with(env.h("Library/Preferences")) {
            return Err(crate::sys::HOST_DISABLED.into());
        }
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK)
            .open(&p)
            .map_err(|e| e.to_string())?;
        let meta = f.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.nlink() != 1 || meta.uid() != env.uid {
            return Err(crate::sys::HOST_DISABLED.into());
        }
        let mut v = plist::Value::from_reader(&mut f).map_err(|e| e.to_string())?;
        v.as_dictionary_mut()
            .ok_or("not a dictionary")?
            .insert(key.into(), plist::Value::Array(a));
        let mut buf = Vec::new();
        v.to_writer_binary(&mut buf).map_err(|e| e.to_string())?;
        return crate::settings::storage::replace(&p, &buf).map_err(|e| e.to_string());
    }
    let mut buf = Vec::new();
    plist::Value::Array(a)
        .to_writer_binary(&mut buf)
        .map_err(|e| e.to_string())?;
    let data = objc2_core_foundation::CFData::from_bytes(&buf);
    let (d, k) = (CFString::from_str(domain), CFString::from_str(key));
    // SAFETY: the property list is created from valid data and retained by the call.
    unsafe {
        let v = objc2_core_foundation::CFPropertyListCreateWithData(
            None,
            Some(&data),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
        .ok_or("could not build the preference")?;
        if v.downcast_ref::<CFArray>().is_none() {
            return Err("could not build the preference".into());
        }
        CFPreferencesSetAppValue(&k, Some(&v), &d);
        if CFPreferencesAppSynchronize(&d) {
            Ok(())
        } else {
            Err("macOS did not save the preference".into())
        }
    }
}

fn xml(v: &plist::Value) -> String {
    let mut b = Vec::new();
    let _ = v.to_writer_xml(&mut b);
    String::from_utf8(b).unwrap_or_default()
}

fn from_xml(s: &str) -> Option<plist::Value> {
    plist::Value::from_reader_xml(s.as_bytes()).ok()
}

fn matching(
    env: &Env,
    domain: &str,
    key: &str,
    f: impl Fn(&plist::Dictionary) -> bool,
) -> Option<Step> {
    let entries: Vec<(usize, String)> = pref_array(env, domain, key)
        .iter()
        .enumerate()
        .filter(|(_, v)| v.as_dictionary().is_some_and(&f))
        .map(|(i, v)| (i, xml(v)))
        .collect();
    (!entries.is_empty()).then(|| Step::Pref {
        domain: domain.into(),
        key: key.into(),
        entries,
    })
}

// ---- finding ----

pub fn find(env: &Env, id: &Identity, others: &[Other], places: &[Known]) -> Vec<Reg> {
    let mut v = Vec::new();
    let app = &id.app.path;
    let taken = |b: &str| others.iter().any(|o| o.ids.iter().any(|i| i == b));
    let sure = |step: Step, title: String, why: &str| Reg {
        step,
        title,
        why: why.into(),
        certainty: Certainty::Certain,
        selected: true,
        note: None,
        meta: None,
        blocked: None,
    };

    if env.live {
        for l in loginitems::list() {
            if let Some(p) = l.path.filter(|p| p.starts_with(app)) {
                v.push(sure(
                    Step::LoginItem {
                        path: p,
                        name: l.name.clone(),
                    },
                    format!("Opens at login: {}", l.name),
                    "the login item opens this app",
                ));
            }
        }
    }
    if fsutil::exists(app) {
        v.push(sure(
            Step::Unregister { app: app.clone() },
            "Launch Services record".into(),
            "lets macOS open files and links with the app",
        ));
        for child in nested_apps(app) {
            v.push(sure(
                Step::Unregister { app: child.clone() },
                format!("Launch Services record for {}", name(&child)),
                "nested app inside this bundle registered with macOS",
            ));
        }
    }
    let grants = privacy_grants(env);
    v.extend(privacy_regs(id, others, grants.as_ref()));
    let dock = |d: &plist::Dictionary| {
        let t = d.get("tile-data").and_then(|v| v.as_dictionary());
        let url = t
            .and_then(|t| {
                t.get("file-data")?
                    .as_dictionary()?
                    .get("_CFURLString")?
                    .as_string()
            })
            .map(file_url);
        url.as_deref() == Some(app.as_path())
    };
    for key in ["persistent-apps", "recent-apps"] {
        if let Some(s) = matching(env, "com.apple.dock", key, dock) {
            v.push(sure(
                s,
                if key == "recent-apps" {
                    "Recent app in the Dock"
                } else {
                    "Dock icon"
                }
                .into(),
                "the Dock entry points to this app",
            ));
        }
    }
    let main = id.main_id().to_owned();
    if !taken(&main)
        && let Some(s) = matching(env, HANDLERS, "LSHandlers", |d| {
            d.iter().any(|(k, v)| {
                k.starts_with("LSHandlerRole")
                    && v.as_string().is_some_and(|s| s.eq_ignore_ascii_case(&main))
            })
        })
    {
        let n = if let Step::Pref { entries, .. } = &s {
            entries.len()
        } else {
            0
        };
        v.push(sure(
            s,
            format!(
                "Default app for {}",
                fsutil::count(n, "type of file or link")
                    .replace("type of file or links", "types of files or links")
            ),
            "macOS chose this app to open them; it falls back to another",
        ));
    }
    if env.live {
        v.extend(
            keychain::list()
                .into_iter()
                .filter_map(|k| keychain_item(k, id, others)),
        );
    }
    v.extend(shell_lines(env, id, others, places));
    v
}

/// The entry for a keychain item that belongs to the app. Never selected.
pub(crate) fn keychain_item(k: keychain::KeyItem, id: &Identity, others: &[Other]) -> Option<Reg> {
    let s = k.service.to_lowercase();
    let exact = id.ids.iter().any(|i| {
        s == *i
            || s.strip_prefix(i.as_str())
                .is_some_and(|r| r.starts_with(['.', ' ', '-']))
    });
    let electron = id.names.iter().any(|n| s == format!("{n} safe storage"));
    let account = !exact && !electron && account_of(&k.account, id, others);
    let taken = others.iter().any(|o| o.ids.contains(&s));
    if !(exact || electron || account) || taken || crate::safety::is_apple(&s) {
        return None;
    }
    let meta = k.persistent_ref.as_deref().map(|bytes| {
        serde_json::json!({
            "persistent_ref": keychain::hex_encode(bytes),
            "port": k.port,
            "protocol": k.protocol,
            "path": k.path,
        })
    });
    let detail = if k.internet {
        let mut parts = Vec::new();
        if let Some(p) = k.port {
            parts.push(format!("port {p}"));
        }
        if !k.protocol.is_empty() {
            parts.push(k.protocol.clone());
        }
        if !k.path.is_empty() {
            parts.push(k.path.clone());
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!(" ({})", parts.join(", "))
        }
    } else {
        String::new()
    };
    Some(Reg {
        title: format!("Keychain item \"{}\"{detail}", k.service),
        why: if exact {
            "named after its bundle id"
        } else if electron {
            "named after the app"
        } else {
            "its account is named after the app"
        }
        .into(),
        step: Step::Keychain {
            service: k.service,
            account: k.account,
            internet: k.internet,
        },
        certainty: if exact {
            Certainty::Certain
        } else if electron {
            Certainty::Likely
        } else {
            Certainty::Possible
        },
        selected: false,
        meta,
        blocked: None,
        note: Some(
            "May hold a password or license. Cannot be undone, so choose it yourself".into(),
        ),
    })
}

/// Does the account of a keychain item start with this app's name, and with no other app's?
pub(crate) fn account_of(account: &str, id: &Identity, others: &[Other]) -> bool {
    let a = account.to_lowercase();
    let starts = |n: &String| {
        n.len() >= 5
            && a.strip_prefix(n.as_str())
                .is_some_and(|r| r.starts_with(['-', '_', '.', ' ']))
    };
    id.names.iter().any(starts) && !others.iter().any(|o| o.names.iter().any(starts))
}

fn file_url(u: &str) -> PathBuf {
    let s = u.strip_prefix("file://").unwrap_or(u).trim_end_matches('/');
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%'
            && let (Some(h), Some(l)) = (
                b.get(i + 1).copied().and_then(hex),
                b.get(i + 2).copied().and_then(hex),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_vec(out))
}

struct Grants {
    pairs: Vec<(String, String)>,
    user_read: bool,
    system_read: bool,
}

fn privacy_regs(id: &Identity, others: &[Other], grants: Option<&Grants>) -> Vec<Reg> {
    let taken = |b: &str| others.iter().any(|o| o.ids.iter().any(|i| i == b));
    let complete = grants.is_some_and(|g| g.user_read && g.system_read);
    let mut v = Vec::new();
    for b in &id.ids {
        // The original spelling matters to tccutil only for display, matching ignores case.
        let b = if *b == id.app.id.to_lowercase() {
            &id.app.id
        } else {
            b
        };
        if taken(&b.to_lowercase()) {
            continue;
        }
        let mine: Vec<&str> = grants
            .into_iter()
            .flat_map(|g| &g.pairs)
            .filter(|(c, _)| c.eq_ignore_ascii_case(b))
            .map(|(_, s)| s.as_str())
            .collect();
        let main = b.eq_ignore_ascii_case(&id.app.id);
        if (complete && mine.is_empty()) || (!complete && mine.is_empty() && !main) {
            continue;
        }
        let title = if mine.is_empty() {
            "Privacy permissions, if it has any".into()
        } else {
            format!("Privacy permissions: {}", mine.join(", "))
        };
        v.push(Reg {
            step: Step::Privacy { bundle: b.clone() },
            title,
            why: "granted to its bundle id".into(),
            certainty: Certainty::Certain,
            selected: true,
            note: Some(privacy_note(grants, !mine.is_empty())),
            meta: None,
            blocked: None,
        });
    }
    v
}

fn privacy_note(grants: Option<&Grants>, has_some: bool) -> String {
    const UNDO: &str = "After an undo the app has to ask for these again";
    let Some(g) = grants else {
        return UNDO.into();
    };
    let missing = match (g.user_read, g.system_read) {
        (true, true) => return UNDO.into(),
        (false, true) => {
            if has_some {
                "The user's privacy permissions could not be read, so there may be more"
            } else {
                "The user's privacy permissions could not be read"
            }
        }
        (true, false) => {
            if has_some {
                "System privacy permissions could not be read, so there may be more"
            } else {
                "System privacy permissions could not be read"
            }
        }
        (false, false) => {
            if has_some {
                "Privacy permissions could not be read, so there may be more"
            } else {
                "Privacy permissions could not be read"
            }
        }
    };
    format!("{missing}. {UNDO}")
}

/// User TCC database paths: macOS 27.3.1 ProtectedSystem container first, then legacy path.
fn user_tcc_paths(env: &Env) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut paths = Vec::new();
    let mut unread = Vec::new();
    let protected = env.s("private/var/containers/Data/ProtectedSystem");
    match fsutil::read_dir(&protected) {
        Ok(entries) => {
            for e in entries {
                let db = protected
                    .join(e.name)
                    .join("Data/Library/Application Support/com.apple.TCC/TCC.db");
                if fsutil::exists(&db) {
                    paths.push(db);
                }
            }
        }
        Err(e) if fsutil::is_denied(&e) => unread.push(protected),
        Err(_) => {}
    }
    let legacy = env.h("Library/Application Support/com.apple.TCC/TCC.db");
    if fsutil::exists(&legacy) {
        paths.push(legacy);
    }
    (paths, unread)
}

/// Filters TCC rows to entries that actually grant permission (2 = allowed, 3 = limited).
fn filter_tcc_rows(rows: &[Vec<String>]) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    for r in rows {
        let (client, service, allowed) = match r.as_slice() {
            [c, s, auth] => (c, s, matches!(auth.trim(), "2" | "3")),
            _ => continue,
        };
        if !allowed {
            continue;
        }
        let p = permission(service);
        if !pairs
            .iter()
            .any(|(ec, ep)| ec.eq_ignore_ascii_case(client) && *ep == p)
        {
            pairs.push((client.clone(), p));
        }
    }
    pairs
}

fn read_tcc_sources(env: &Env) -> (Vec<(String, String)>, bool, bool, Vec<PathBuf>) {
    let mut pairs = Vec::new();
    let mut unchecked = Vec::new();
    let (user_paths, mut user_unread) = user_tcc_paths(env);
    let mut user_read = !user_paths.is_empty() && user_unread.is_empty();
    unchecked.append(&mut user_unread);
    if user_paths.is_empty() && unchecked.is_empty() {
        unchecked.push(env.h("Library/Application Support/com.apple.TCC/TCC.db"));
    }
    for db in user_paths {
        match sqlite::query(&db, "SELECT client, service, auth_value FROM access") {
            Some(rows) => {
                for (c, p) in filter_tcc_rows(&rows) {
                    if !pairs
                        .iter()
                        .any(|(ec, ep): &(String, String)| ec.eq_ignore_ascii_case(&c) && *ep == p)
                    {
                        pairs.push((c, p));
                    }
                }
            }
            None => {
                user_read = false;
                unchecked.push(db);
            }
        }
    }
    let sys_db = env.s("Library/Application Support/com.apple.TCC/TCC.db");
    let system_read = match sqlite::query(&sys_db, "SELECT client, service, auth_value FROM access")
    {
        Some(rows) => {
            for (c, p) in filter_tcc_rows(&rows) {
                if !pairs
                    .iter()
                    .any(|(ec, ep): &(String, String)| ec.eq_ignore_ascii_case(&c) && *ep == p)
                {
                    pairs.push((c, p));
                }
            }
            true
        }
        None => {
            unchecked.push(sys_db);
            false
        }
    };
    (pairs, user_read, system_read, unchecked)
}

/// Privacy database locations that could not be inspected for this environment.
pub fn privacy_unchecked(env: &Env) -> Vec<PathBuf> {
    if !env.live {
        return Vec::new();
    }
    if !env.full_disk_access() {
        let (mut paths, unread) = user_tcc_paths(env);
        paths.extend(unread);
        if paths.is_empty() {
            paths.push(env.h("Library/Application Support/com.apple.TCC/TCC.db"));
        }
        paths.push(env.s("Library/Application Support/com.apple.TCC/TCC.db"));
        paths.sort();
        paths.dedup();
        return paths;
    }
    let (_, _, _, mut unchecked) = read_tcc_sources(env);
    unchecked.sort();
    unchecked.dedup();
    unchecked
}

/// (client, permission) pairs plus whether each database could be read,
/// or None without Full Disk Access.
fn privacy_grants(env: &Env) -> Option<Grants> {
    if !env.full_disk_access() || !env.live {
        return None;
    }
    let (pairs, user_read, system_read, _) = read_tcc_sources(env);
    Some(Grants {
        pairs,
        user_read,
        system_read,
    })
}

fn permission(s: &str) -> String {
    let s = s.strip_prefix("kTCCService").unwrap_or(s);
    match s {
        "SystemPolicyAllFiles" => "Full Disk Access",
        "SystemPolicyDesktopFolder" => "Desktop folder",
        "SystemPolicyDocumentsFolder" => "Documents folder",
        "SystemPolicyDownloadsFolder" => "Downloads folder",
        "SystemPolicyAppBundles" => "App Management",
        "SystemPolicyAppData" => "Other apps' data",
        "ScreenCapture" => "Screen Recording",
        "ListenEvent" => "Input Monitoring",
        "PostEvent" => "Keystroke sending",
        "AppleEvents" => "Automation",
        "AddressBook" => "Contacts",
        o => o,
    }
    .into()
}

fn contains_path_boundary(line: &str, mark: &str) -> bool {
    let is_left = |c: char| {
        matches!(
            c,
            ' ' | '\t' | '=' | ':' | '"' | '\'' | '(' | '{' | ',' | ';'
        )
    };
    let is_right = |c: char| {
        matches!(
            c,
            ' ' | '\t' | '/' | '"' | '\'' | ':' | ';' | ')' | '}' | '|' | '&' | '>' | '<' | '\\'
        )
    };
    let mut from = 0;
    while let Some(rel) = line[from..].find(mark) {
        let start = from + rel;
        let end = start + mark.len();
        let left_ok = start == 0 || line[..start].chars().next_back().is_some_and(is_left);
        let ends_delim = mark.ends_with(['/', '"', '\'']);
        let right_ok =
            ends_delim || end == line.len() || line[end..].chars().next().is_some_and(is_right);
        if left_ok && right_ok {
            return true;
        }
        from = start + mark.chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// What else than these paths of the app a line of a shell profile needs: the rest of the line,
/// with `~` and `$HOME` written out, and the paths in it.
fn other_paths(env: &Env, line: &str, own: &[&Path]) -> (String, Vec<String>) {
    let home = env.home.display().to_string();
    let mut l = line.replace("\\ ", " ");
    for h in ["${HOME}", "$HOME"] {
        l = l.replace(h, &home);
    }
    l = l.replace("~/", &format!("{home}/"));
    for o in own {
        let o = o.display().to_string();
        let parts: Vec<&str> = l.split(o.as_str()).collect();
        let mut new = String::from(parts[0]);
        for p in &parts[1..] {
            // `/a/b` is not in `/a/bc`.
            let whole = !p.starts_with(|c: char| c.is_alphanumeric() || "-_.".contains(c));
            new += if whole { "\0" } else { &o };
            new += p;
        }
        l = new;
    }
    let paths = (l.split(|c: char| c.is_whitespace() || "=:\"'`(),;|&<>".contains(c)))
        .filter(|t| {
            t.starts_with('/') && t.len() > 1 && !t.starts_with("/dev/")
                || t.starts_with('$') && t.contains('/')
        })
        .map(str::to_owned)
        .collect();
    (l, paths)
}

/// The installed app that the rest of a line leads to: its bundle, or a hidden folder with its name.
fn used_by<'a>(
    env: &Env,
    (rest, paths): &(String, Vec<String>),
    others: &'a [Other],
) -> Option<&'a Other> {
    let hidden = |p: &String| {
        let inside = Path::new(p).strip_prefix(&env.home).ok()?;
        let n = inside.components().next()?.as_os_str().to_string_lossy();
        n.starts_with('.').then(|| n.into_owned())
    };
    others.iter().find(|o| {
        contains_path_boundary(rest, &o.path.display().to_string())
            || (paths.iter().filter_map(hidden)).any(|n| crate::find::claims(&n, o))
    })
}

/// What a line of a shell profile is to the shell.
#[derive(Default)]
struct Line {
    /// Only a part of a command, such as a line between `if` and `fi`. Without it the shell may
    /// not understand the rest.
    part: bool,
    commands: Vec<String>,
}

/// Follows blocks, brackets, quotes and operators through a shell profile. In doubt a line counts
/// as a part.
fn read_profile(all: &[&str], fish: bool) -> Vec<Line> {
    let (mut blocks, mut brackets) = (0usize, 0usize);
    let (mut quote, mut goes_on) = (None::<char>, false);
    let mut here: Option<String> = None;
    let mut out = Vec::new();
    for l in all {
        if let Some(end) = &here {
            if l.trim() == end {
                here = None;
            }
            out.push(Line {
                part: true,
                ..Line::default()
            });
            continue;
        }
        let before = blocks + brackets > 0 || quote.is_some() || goes_on;
        let (mut commands, mut cur) = (Vec::new(), String::new());
        let mut operator = false;
        goes_on = false;
        let mut it = l.chars().peekable();
        while let Some(c) = it.next() {
            if let Some(q) = quote {
                cur.push(c);
                if c == '\\' && q != '\'' {
                    cur.extend(it.next());
                } else if c == q {
                    quote = None;
                }
                continue;
            }
            match c {
                '\\' => match it.next() {
                    Some(n) => cur.extend([c, n]),
                    None => goes_on = true,
                },
                '"' | '\'' | '`' => {
                    quote = Some(c);
                    cur.push(c);
                }
                '#' if cur.is_empty() || cur.ends_with(char::is_whitespace) => break,
                // `2>&1` and `&>file` are no operators between commands.
                '&' if cur.ends_with(['>', '<']) || it.peek() == Some(&'>') => cur.push(c),
                ';' | '&' | '|' => {
                    let twice = it.next_if_eq(&c).is_some();
                    operator = c == '|' || c == '&' && twice;
                    commands.push(std::mem::take(&mut cur));
                }
                _ => {
                    match c {
                        '(' | '{' => brackets += 1,
                        ')' | '}' => brackets = brackets.saturating_sub(1),
                        _ => {}
                    }
                    cur.push(c);
                }
            }
        }
        goes_on |= operator && cur.trim().is_empty();
        commands.push(cur);
        commands.retain(|c| !c.trim().is_empty());
        for c in &commands {
            let mut last = "";
            for w in c.split_whitespace() {
                match w {
                    "else" | "then" | "do" | "{" | "!" | "and" | "or" => {}
                    "if" if fish && last == "else" => {}
                    "case" if fish => {}
                    "if" | "case" | "for" | "while" | "until" | "select" => blocks += 1,
                    "switch" | "function" | "begin" if fish => blocks += 1,
                    "fi" | "esac" | "done" => blocks = blocks.saturating_sub(1),
                    "end" if fish => blocks = blocks.saturating_sub(1),
                    _ => break,
                }
                last = w;
            }
        }
        // What follows `<<END` up to that word is text for the command.
        if let Some((_, w)) = l.split_once("<<").filter(|(_, w)| !w.starts_with('<')) {
            let w = w.trim_start_matches('-').trim_start();
            let w = w.split([' ', ';', '|', '&', '>']).next().unwrap_or(w);
            let w = w.trim_matches(['"', '\'', '\\']);
            here = w
                .starts_with(|c: char| c.is_alphabetic() || c == '_')
                .then(|| w.to_owned());
        }
        let after = blocks + brackets > 0 || quote.is_some() || goes_on || here.is_some();
        out.push(Line {
            part: before || after,
            commands,
        });
    }
    out
}

/// Ends a block, or does nothing without the rest of its line.
fn idle(command: &str) -> bool {
    let c = command.trim();
    ["fi", "done", "esac", "end", "true", ":", "export PATH"].contains(&c)
}

/// Lines of shell profiles that are about the app. A line that is about something else as well,
/// only a part of a command, or about a file that may be another's, stands alone, so that it is
/// never taken along with the rest.
fn shell_lines(env: &Env, id: &Identity, others: &[Other], places: &[Known]) -> Vec<Reg> {
    let app = Known {
        path: id.app.path.clone(),
        sure: true,
    };
    let own: Vec<&Known> = std::iter::once(&app).chain(places).collect();
    let paths: Vec<&Path> = own.iter().map(|k| k.path.as_path()).collect();
    // Text that proves a line is about this app: its bundle, or one of its own files or folders.
    let marks: Vec<(String, bool)> = own
        .iter()
        .flat_map(|k| {
            let mut v = vec![k.path.display().to_string()];
            if let Ok(r) = k.path.strip_prefix(&env.home) {
                let r = r.display();
                v.extend([
                    format!("~/{r}"),
                    format!("$HOME/{r}"),
                    format!("${{HOME}}/{r}"),
                ]);
            }
            v.into_iter().map(|m| (m, k.sure))
        })
        .filter(|(m, _)| m.len() > 4)
        .collect();
    let mut out = Vec::new();
    for f in PROFILES {
        let p = env.h(f);
        // Dotfiles kept in a repository are links; editing them would change that repository.
        if !p.is_file() || p.is_symlink() {
            continue;
        }
        let Ok(t) = std::fs::read_to_string(&p) else {
            continue;
        };
        let all: Vec<&str> = t.split('\n').collect();
        // The best sign in the text: is it sure?
        let hit = |l: &str| {
            let l = l.replace("\\ ", " ");
            (marks.iter())
                .filter(|(m, _)| contains_path_boundary(&l, m))
                .map(|(_, sure)| *sure)
                .max()
        };
        let reg = |lines: Vec<(usize, String)>, certainty, why: &str, note: &str, blocked| Reg {
            title: match lines.as_slice() {
                [(n, _)] => format!("Line {} in {}", n + 1, env.pretty(&p)),
                v => format!("{} in {}", fsutil::count(v.len(), "line"), env.pretty(&p)),
            },
            why: why.replace(
                "{}",
                &(lines.iter().map(|l| l.1.trim()))
                    .collect::<Vec<_>>()
                    .join("  ·  "),
            ),
            step: Step::Lines {
                file: p.clone(),
                lines,
            },
            certainty,
            selected: false,
            note: Some(note.into()),
            meta: None,
            blocked,
        };
        let shell = read_profile(&all, f.ends_with(".fish"));
        let mut lines: Vec<(usize, String)> = Vec::new();
        for (i, l) in all.iter().enumerate() {
            let Some(sure) = hit(l) else { continue };
            let rest = other_paths(env, l, &paths);
            let more = !rest.1.is_empty()
                || (shell[i].commands.iter()).any(|c| hit(c).is_none() && !idle(c));
            let shared = more && !l.trim_start().starts_with('#');
            let alone = if shared {
                Some((
                    "refers to the app and to something else: {}",
                    "Without this line, the rest of it is gone too",
                ))
            } else if shell[i].part {
                Some((
                    "refers to the app inside a longer command: {}",
                    "Without this line, the rest of the command may fail",
                ))
            } else if !sure {
                Some((
                    "refers to something that may be the app's: {}",
                    "Check the lines before choosing this",
                ))
            } else {
                None
            };
            if let Some((why, note)) = alone {
                let user = used_by(env, &rest, others).filter(|_| shared);
                let used = user.map(|o| format!("{} uses it too", o.name));
                let line = vec![(i, (*l).to_owned())];
                out.push(reg(line, Certainty::Possible, why, note, used));
                continue;
            }
            // The comment an installer puts above its own line goes too.
            if i > 0
                && all[i - 1].trim_start().starts_with('#')
                && (id.names.iter()).any(|n| all[i - 1].to_lowercase().contains(n.as_str()))
                && lines.last().is_none_or(|(k, _)| *k != i - 1)
            {
                lines.push((i - 1, all[i - 1].to_owned()));
            }
            lines.push((i, (*l).to_owned()));
        }
        if !lines.is_empty() {
            const KNOWN: &[&str] = &[
                "#",
                "export PATH=",
                "source ",
                ". ",
                "[ -",
                "[[ -",
                "alias ",
                "path+=",
                "fish_add_path",
            ];
            let simple = (lines.iter()).all(|(_, l)| KNOWN.iter().any(|k| l.trim().starts_with(k)));
            let certainty = if simple {
                Certainty::Likely
            } else {
                Certainty::Possible
            };
            let note = "Check the lines before choosing this";
            out.push(reg(lines, certainty, "refers to the app: {}", note, None));
        }
    }
    out
}

/// Does macOS keep notification settings for the app? None when that cannot be told: the file is
/// closed without Full Disk Access, and Apple does not document where it is. Owl only reads it.
/// One wrong write could take the notification settings of every app along.
pub fn notifications(env: &Env, id: &Identity) -> Option<bool> {
    const GROUP: &str = "group.com.apple.usernoted";
    let files = [
        env.h("Library/Group Containers")
            .join(GROUP)
            .join("Library/Preferences")
            .join(format!("{GROUP}.plist")),
        env.h("Library/Preferences/com.apple.ncprefs.plist"),
    ];
    let mut seen = false;
    for f in files {
        let Ok(v) = plist::Value::from_file(&f) else {
            // One that is there but closed may hold the answer.
            if fsutil::exists(&f) {
                return None;
            }
            continue;
        };
        let Some(apps) = v
            .as_dictionary()
            .and_then(|d| d.get("apps"))
            .and_then(|a| a.as_array())
        else {
            continue;
        };
        seen = true;
        if apps
            .iter()
            .filter_map(|a| a.as_dictionary()?.get("bundle-id")?.as_string())
            .any(|b| id.ids.contains(&b.to_lowercase()))
        {
            return Some(true);
        }
    }
    seen.then_some(false)
}

pub const LOGIN_ITEMS: &str =
    "Open System Settings > General > Login Items & Extensions and remove it";
pub const NOTIFICATIONS: &str =
    "Open System Settings > Notifications, Control-click the app and choose Reset Notifications";

/// Things that only the user or macOS can remove.
pub fn manual(env: &Env, id: &Identity) -> Vec<Manual> {
    let mut v = Vec::new();
    if notifications(env, id) == Some(true) {
        v.push(Manual {
            what: "Notification settings".into(),
            why: "macOS lets only you reset them".into(),
            action: NOTIFICATIONS.into(),
        });
    }
    if !env.live {
        return v;
    }
    if !id.system_extensions.is_empty() {
        let l = tool("/usr/bin/systemextensionsctl", &["list"])
            .out
            .to_lowercase();
        for s in &id.system_extensions {
            for line in l.lines().filter(|l| l.contains(s.as_str())) {
                let waiting = line.contains("uninstall on reboot");
                v.push(Manual {
                    what: format!("System extension {s}"),
                    why: if waiting {
                        "macOS removes it at the next restart"
                    } else {
                        "macOS only lets the user or the app itself remove it"
                    }
                    .into(),
                    action: if waiting {
                        "Restart your Mac"
                    } else {
                        LOGIN_ITEMS
                    }
                    .into(),
                });
            }
        }
    }
    let vpn = tool("/usr/sbin/scutil", &["--nc", "list"]).out;
    for l in vpn
        .lines()
        .filter(|l| id.ids.iter().any(|i| l.to_lowercase().contains(i.as_str())))
    {
        v.push(Manual {
            what: format!(
                "VPN configuration {}",
                l.split('"').nth(1).unwrap_or(&id.app.name)
            ),
            why: "macOS keeps VPN configurations itself".into(),
            action: "Open System Settings > VPN and delete it".into(),
        });
    }
    let prof = tool("/usr/bin/profiles", &["show", "-output", "stdout-xml"]).out;
    if let Ok(p) = plist::Value::from_reader_xml(prof.as_bytes()) {
        for d in p
            .as_dictionary()
            .into_iter()
            .flat_map(plist::Dictionary::values)
            .filter_map(|a| a.as_array())
            .flatten()
        {
            let g = |k: &str| {
                d.as_dictionary()
                    .and_then(|d| d.get(k)?.as_string())
                    .unwrap_or_default()
                    .to_owned()
            };
            let pid = g("ProfileIdentifier").to_lowercase();
            if id
                .ids
                .iter()
                .any(|i| pid == *i || pid.starts_with(&format!("{i}.")))
            {
                v.push(Manual {
                    what: format!("Configuration profile {}", g("ProfileDisplayName")),
                    why: "macOS asks the user before a profile is removed".into(),
                    action: "Open System Settings > General > Device Management and remove it"
                        .into(),
                });
            }
        }
    }
    v
}

// ---- applying and undoing ----

pub fn apply(env: &Env, s: &Step) -> Result<(), String> {
    apply_ctx(env, s, None, None).map(|_| ())
}

fn handler_key(d: &plist::Dictionary) -> Vec<(String, String)> {
    let mut keys: Vec<(String, String)> = d
        .iter()
        .filter(|(k, _)| {
            !k.starts_with("LSHandlerRole") && k.as_str() != "LSHandlerPreferredVersions"
        })
        .map(|(k, v)| (k.clone(), xml(v)))
        .collect();
    keys.sort();
    keys
}

fn same_handler_target(a: &plist::Dictionary, b: &plist::Dictionary) -> bool {
    let ka = handler_key(a);
    !ka.is_empty() && ka == handler_key(b)
}

pub(crate) fn apply_ctx(
    env: &Env,
    s: &Step,
    app_id: Option<&str>,
    meta: Option<&serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    apply_ctx_with_env(env, None, s, app_id, meta)
}

pub(crate) fn apply_ctx_with_env(
    env: &Env,
    locked_env: Option<&Env>,
    s: &Step,
    app_id: Option<&str>,
    meta: Option<&serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    match s {
        Step::LoginItem { path, name } => loginitems::remove(env, Some(path), name).map(|()| None),
        Step::Unregister { app } if env.live => {
            let o = tool(LSREGISTER, &["-u", &app.to_string_lossy()]);
            if o.ok() || o.out.contains("-10814") || o.err.contains("-10814") {
                Ok(None)
            } else {
                Err(o.reason())
            }
        }
        Step::Privacy { bundle } if env.live => {
            let o = tool("/usr/bin/tccutil", &["reset", "All", bundle]);
            // -10814: macOS knows no app with this id, so there is nothing to reset.
            if o.ok() || o.err.contains("-10814") || o.out.contains("-10814") {
                Ok(None)
            } else {
                Err(o.reason())
            }
        }
        Step::Pref {
            domain,
            key,
            entries,
        } if domain == HANDLERS && key == "LSHandlers" => {
            let target_id =
                app_id.ok_or("cannot tell which app's default-handler role to remove")?;
            let mut a = pref_array(env, domain, key);
            let want: Vec<plist::Dictionary> = entries
                .iter()
                .filter_map(|(_, x)| from_xml(x)?.into_dictionary())
                .collect();
            let mut removed_roles = Vec::new();
            let mut next = Vec::with_capacity(a.len());
            let mut changed = false;
            for v in a.drain(..) {
                let Some(mut d) = v.into_dictionary() else {
                    continue;
                };
                if want.iter().any(|w| same_handler_target(w, &d)) {
                    let drop_keys: Vec<String> = d
                        .iter()
                        .filter(|(k, val)| {
                            k.starts_with("LSHandlerRole")
                                && val
                                    .as_string()
                                    .is_some_and(|s| s.eq_ignore_ascii_case(target_id))
                        })
                        .map(|(k, _)| k.clone())
                        .collect();
                    if !drop_keys.is_empty() {
                        changed = true;
                        let mut saved = serde_json::Map::new();
                        saved.insert(
                            "target".into(),
                            serde_json::Value::String(xml(&plist::Value::Dictionary(d.clone()))),
                        );
                        let mut roles = serde_json::Map::new();
                        for k in &drop_keys {
                            if let Some(val) = d.remove(k) {
                                roles.insert(k.clone(), serde_json::Value::String(xml(&val)));
                            }
                        }
                        saved.insert("roles".into(), serde_json::Value::Object(roles));
                        removed_roles.push(serde_json::Value::Object(saved));
                    }
                    let has_other_role = d.keys().any(|k| k.starts_with("LSHandlerRole"));
                    if has_other_role {
                        next.push(plist::Value::Dictionary(d));
                    }
                } else {
                    next.push(plist::Value::Dictionary(d));
                }
            }
            if !changed {
                return Ok(None);
            }
            set_pref_array(env, domain, key, next)?;
            refresh(env, domain);
            Ok(Some(serde_json::json!({"handler_roles": removed_roles})))
        }
        Step::Pref {
            domain,
            key,
            entries,
        } => {
            let mut a = pref_array(env, domain, key);
            let gone: Vec<plist::Value> = entries.iter().filter_map(|(_, x)| from_xml(x)).collect();
            let before = a.len();
            a.retain(|v| !gone.iter().any(|g| same(g, v)));
            if a.len() == before {
                return Ok(None);
            }
            set_pref_array(env, domain, key, a)?;
            refresh(env, domain);
            Ok(None)
        }
        Step::Lines { file, lines } => edit_checked(env, locked_env, file, None, |t| {
            for (i, l) in lines.iter().rev() {
                if t.get(*i) != Some(l) {
                    return Err("the file changed since the scan, scan again".into());
                }
                t.remove(*i);
            }
            Ok(())
        })
        .map(Some),
        Step::Keychain {
            service,
            account,
            internet,
        } if env.live => {
            let Some(m) = meta else {
                return Err("cannot uniquely identify this keychain item".into());
            };
            let pref = m
                .get("persistent_ref")
                .and_then(|v| v.as_str())
                .and_then(keychain::hex_decode)
                .ok_or("cannot uniquely identify this keychain item")?;
            let port = m.get("port").and_then(|v| v.as_i64());
            let protocol = m
                .get("protocol")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned();
            let path = m
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned();
            keychain::delete(&keychain::KeyItem {
                service: service.clone(),
                account: account.clone(),
                label: String::new(),
                internet: *internet,
                port,
                protocol,
                path,
                persistent_ref: Some(pref),
            })
            .map(|()| None)
        }
        Step::Unload {
            label,
            system: false,
            ..
        } => crate::services::unload(env, label).map(|()| None),
        Step::Disable {
            label,
            system: false,
            ..
        } => {
            let was_enabled = meta
                .and_then(|m| m.get("was_enabled"))
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| {
                    !env.live || !crate::services::disabled(env, false).contains(label)
                });
            crate::services::enable(env, label, false)?;
            if let Err(e) = crate::services::unload(env, label) {
                if was_enabled && let Err(re) = crate::services::enable(env, label, true) {
                    return Err(format!("{e}; could not re-enable: {re}"));
                }
                return Err(e);
            }
            Ok(Some(serde_json::json!({"was_enabled": was_enabled})))
        }
        _ => Ok(None),
    }
}

pub fn undo(env: &Env, s: &Step) -> Result<(), String> {
    undo_ctx(env, s, None, None)
}

pub(crate) fn undo_ctx(
    env: &Env,
    s: &Step,
    app_id: Option<&str>,
    meta: Option<&serde_json::Value>,
) -> Result<(), String> {
    undo_ctx_with_env(env, None, s, app_id, meta)
}

pub(crate) fn undo_ctx_with_env(
    env: &Env,
    locked_env: Option<&Env>,
    s: &Step,
    app_id: Option<&str>,
    meta: Option<&serde_json::Value>,
) -> Result<(), String> {
    match s {
        Step::LoginItem { path, name } => {
            if fsutil::exists(path) {
                loginitems::add(env, path, name)
            } else {
                Err("the app is not back in its place".into())
            }
        }
        Step::Unregister { app } if env.live => {
            let o = tool(LSREGISTER, &["-f", &app.to_string_lossy()]);
            if o.ok() { Ok(()) } else { Err(o.reason()) }
        }
        Step::Pref {
            domain,
            key,
            entries,
        } if domain == HANDLERS && key == "LSHandlers" => {
            let mut a = pref_array(env, domain, key);
            if let Some(saved) = meta
                .and_then(|m| m.get("handler_roles"))
                .and_then(|v| v.as_array())
            {
                for item in saved {
                    let Some(target) = item
                        .get("target")
                        .and_then(|v| v.as_str())
                        .and_then(from_xml)
                        .and_then(plist::Value::into_dictionary)
                    else {
                        continue;
                    };
                    let Some(roles) = item.get("roles").and_then(|v| v.as_object()) else {
                        continue;
                    };
                    if let Some(existing) = a
                        .iter_mut()
                        .filter_map(plist::Value::as_dictionary_mut)
                        .find(|d| same_handler_target(d, &target))
                    {
                        for (rk, rv) in roles {
                            if !existing.contains_key(rk)
                                && let Some(val) = rv.as_str().and_then(from_xml)
                            {
                                existing.insert(rk.clone(), val);
                            }
                        }
                    } else {
                        let mut restored = target.clone();
                        for (rk, rv) in roles {
                            if let Some(val) = rv.as_str().and_then(from_xml) {
                                restored.insert(rk.clone(), val);
                            }
                        }
                        a.push(plist::Value::Dictionary(restored));
                    }
                }
            } else if let Some(id) = app_id {
                for (i, x) in entries {
                    let Some(orig) = from_xml(x).and_then(plist::Value::into_dictionary) else {
                        continue;
                    };
                    let app_roles: Vec<(String, plist::Value)> = orig
                        .iter()
                        .filter(|(k, v)| {
                            k.starts_with("LSHandlerRole")
                                && v.as_string().is_some_and(|s| s.eq_ignore_ascii_case(id))
                        })
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    if let Some(existing) = a
                        .iter_mut()
                        .filter_map(plist::Value::as_dictionary_mut)
                        .find(|d| same_handler_target(d, &orig))
                    {
                        for (rk, rv) in app_roles {
                            if !existing.contains_key(&rk) {
                                existing.insert(rk, rv);
                            }
                        }
                    } else {
                        a.insert((*i).min(a.len()), plist::Value::Dictionary(orig));
                    }
                }
            } else {
                return Err(
                    "cannot safely restore default-handler roles without app identity".into(),
                );
            }
            set_pref_array(env, domain, key, a)?;
            refresh(env, domain);
            Ok(())
        }
        Step::Pref {
            domain,
            key,
            entries,
        } => {
            let mut a = pref_array(env, domain, key);
            for (i, x) in entries {
                if let Some(v) = from_xml(x)
                    && !a.iter().any(|w| same(w, &v))
                {
                    a.insert((*i).min(a.len()), v);
                }
            }
            set_pref_array(env, domain, key, a)?;
            refresh(env, domain);
            Ok(())
        }
        Step::Lines { file, lines } => edit_checked(env, locked_env, file, meta, |t| {
            for (i, l) in lines {
                if *i > t.len() {
                    return Err("the file changed since the removal".into());
                }
                if t.get(*i) != Some(l) {
                    t.insert(*i, l.clone());
                }
            }
            Ok(())
        })
        .map(|_| ()),
        Step::Unload {
            plist,
            system: false,
            was_loaded,
            ..
        } => {
            if *was_loaded {
                crate::services::load(env, plist)
            } else {
                Ok(())
            }
        }
        Step::Disable {
            label,
            plist,
            system: false,
            was_loaded,
        } => {
            let was_enabled = meta
                .and_then(|m| m.get("was_enabled"))
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            if was_enabled {
                crate::services::enable(env, label, true)?;
            }
            if *was_loaded {
                crate::services::load(env, plist)
            } else {
                Ok(())
            }
        }
        Step::Privacy { .. } => Err(
            "macOS does not let anyone restore privacy permissions; the app will ask again".into(),
        ),
        Step::Keychain { .. } => Err("the keychain item was deleted for good".into()),
        _ => Ok(()),
    }
}

/// Dock entries carry changing fields such as dates, so the parts that identify them are compared.
fn same(a: &plist::Value, b: &plist::Value) -> bool {
    if a == b {
        return true;
    }
    let guid = |v: &plist::Value| {
        v.as_dictionary()
            .and_then(|d| d.get("GUID").and_then(plist::Value::as_signed_integer))
    };
    guid(a).is_some() && guid(a) == guid(b)
}

fn refresh(env: &Env, domain: &str) {
    if env.live && domain == "com.apple.dock" {
        // The Dock reads its entries only when it starts; launchd restarts it at once.
        tool("/usr/bin/killall", &["Dock"]);
    }
}

/// Replaces a shell profile atomically without following links, preserving mode. When `expected`
/// is given, the text must be what it was after the removal. The file itself is a new one after
/// every edit, so it is not compared.
fn edit_checked(
    env: &Env,
    locked_env: Option<&Env>,
    file: &Path,
    expected: Option<&serde_json::Value>,
    f: impl FnOnce(&mut Vec<String>) -> Result<(), String>,
) -> Result<serde_json::Value, String> {
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::MetadataExt;
    if !PROFILES.iter().any(|p| env.h(p) == file) {
        return Err("Owl only edits shell profiles".into());
    }
    let _settings_lock;
    let owned_fresh;
    let fresh = match locked_env {
        Some(f) => f,
        None => {
            let (l, f) = crate::ops::checked_environment(env)?;
            _settings_lock = l;
            owned_fresh = f;
            &owned_fresh
        }
    };
    if fresh.excluded(file) {
        return Err("you excluded it in Settings".into());
    }
    let parent_path = file.parent().ok_or("No parent folder")?;
    let leaf = fsutil::cstr(file.file_name().ok_or("No file name")?).map_err(|e| e.to_string())?;
    let dir_fd = crate::fdops::open_dir(parent_path).map_err(|e| e.to_string())?;
    // SAFETY: valid directory descriptor and C string name; never follows links.
    let fd = unsafe {
        libc::openat(
            dir_fd.as_raw_fd(),
            leaf.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: openat returned a new owned descriptor.
    let mut h = unsafe { std::fs::File::from_raw_fd(fd) };
    let meta = h.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != env.uid {
        return Err("This profile may be shared with another user or file".into());
    }
    let file_id = crate::fsutil::FileId {
        dev: meta.dev(),
        ino: meta.ino(),
    };
    let mut t = String::new();
    h.read_to_string(&mut t).map_err(|e| e.to_string())?;
    if let Some(exp) = expected {
        let want_sha = exp.get("after_sha256").and_then(|v| v.as_str());
        let cur_sha = crate::hash::hex(&crate::hash::sha256(t.as_bytes()));
        if want_sha.is_some_and(|w| w != cur_sha) {
            return Err("the profile changed or was replaced since the removal".into());
        }
    }
    let mut lines: Vec<String> = t.split('\n').map(str::to_owned).collect();
    f(&mut lines)?;
    let new = lines.join("\n");
    let after_sha = crate::hash::hex(&crate::hash::sha256(new.as_bytes()));
    let copy =
        crate::settings::storage::backup(&env.data, t.as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: arc4random takes no arguments.
    let salt = unsafe { libc::arc4random() };
    let tmp_name = fsutil::cstr(format!(
        ".owl-profile-{}-{salt:08x}.tmp",
        std::process::id()
    ))
    .map_err(|e| e.to_string())?;
    let mode = (meta.mode() & 0o777) as libc::c_int;
    // SAFETY: creating a new exclusive temp file in the open parent directory.
    let tfd = unsafe {
        libc::openat(
            dir_fd.as_raw_fd(),
            tmp_name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            mode,
        )
    };
    if tfd < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: tfd is a newly owned descriptor.
    let mut tmp = unsafe { std::fs::File::from_raw_fd(tfd) };
    let cleanup = || {
        // SAFETY: dir_fd and tmp_name remain valid.
        unsafe { libc::unlinkat(dir_fd.as_raw_fd(), tmp_name.as_ptr(), 0) };
    };
    if let Err(e) = tmp
        .write_all(new.as_bytes())
        .and_then(|()| {
            // SAFETY: setting exact original mode on our owned temp descriptor.
            if unsafe { libc::fchmod(tmp.as_raw_fd(), mode as libc::mode_t) } != 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        })
        .and_then(|()| tmp.sync_all())
    {
        cleanup();
        return Err(e.to_string());
    }
    drop(tmp);
    let now = crate::fdops::stat_at(&dir_fd, &leaf).map_err(|e| {
        cleanup();
        e.to_string()
    })?;
    if crate::fdops::id_of(&now) != file_id
        || now.st_mtime != meta.mtime()
        || now.st_mtime_nsec != meta.mtime_nsec()
        || now.st_size != meta.len() as i64
        || now.st_nlink != 1
    {
        cleanup();
        return Err(crate::fdops::CHANGED.into());
    }
    // SAFETY: atomic rename within the same verified parent directory descriptor.
    if unsafe {
        libc::renameat(
            dir_fd.as_raw_fd(),
            tmp_name.as_ptr(),
            dir_fd.as_raw_fd(),
            leaf.as_ptr(),
        )
    } != 0
    {
        let e = std::io::Error::last_os_error();
        cleanup();
        return Err(e.to_string());
    }
    // SAFETY: fsync on our owned parent directory descriptor.
    let _ = unsafe { libc::fsync(dir_fd.as_raw_fd()) };
    copy.remove().map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "after_sha256": after_sha }))
}

#[cfg(test)]
fn edit(
    env: &Env,
    file: &Path,
    f: impl FnOnce(&mut Vec<String>) -> Result<(), String>,
) -> Result<(), String> {
    edit_checked(env, None, file, None, f).map(|_| ())
}

/// Whether a registration is still there, for the residue check.
pub fn present(env: &Env, s: &Step) -> bool {
    present_for(env, s, None, &Bundles::default())
}

pub(crate) fn present_for(env: &Env, s: &Step, app_id: Option<&str>, listed: &Bundles) -> bool {
    match s {
        Step::LoginItem { path, name } => {
            env.live
                && loginitems::list()
                    .iter()
                    .any(|l| l.path.as_ref() == Some(path) || (l.path.is_none() && l.name == *name))
        }
        Step::Pref {
            domain,
            key,
            entries,
        } if domain == HANDLERS && key == "LSHandlers" => {
            let a = pref_array(env, domain, key);
            if let Some(id) = app_id {
                a.iter().filter_map(plist::Value::as_dictionary).any(|d| {
                    d.iter().any(|(k, v)| {
                        k.starts_with("LSHandlerRole")
                            && v.as_string().is_some_and(|s| s.eq_ignore_ascii_case(id))
                    })
                })
            } else {
                entries
                    .iter()
                    .filter_map(|(_, x)| from_xml(x))
                    .any(|g| a.iter().any(|v| same(&g, v)))
            }
        }
        Step::Pref {
            domain,
            key,
            entries,
        } => {
            let a = pref_array(env, domain, key);
            entries
                .iter()
                .filter_map(|(_, x)| from_xml(x))
                .any(|g| a.iter().any(|v| same(&g, v)))
        }
        Step::Lines { file, lines } => {
            let Ok(text) = std::fs::read_to_string(file) else {
                return false;
            };
            let current: Vec<&str> = text.split('\n').collect();
            lines
                .iter()
                .any(|(_, line)| current.contains(&line.as_str()))
        }
        Step::Unregister { app } => env.live && listed.has(app),
        Step::Keychain {
            service, account, ..
        } => {
            env.live
                && keychain::list()
                    .iter()
                    .any(|k| k.service == *service && k.account == *account)
        }
        Step::Unload { label, system, .. } | Step::Disable { label, system, .. } => {
            if *system {
                crate::services::system_loaded(env, label)
            } else {
                crate::services::loaded(env).contains_key(label)
            }
        }
        _ => false,
    }
}

/// Nested `.app` bundles contained inside an app's `Contents` directory (non-symlink only).
pub fn nested_apps(app: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in fsutil::read_dir(dir).unwrap_or_default() {
            if e.kind != fsutil::Kind::Dir {
                continue;
            }
            let p = dir.join(&e.name);
            if crate::safety::is_app(&p) {
                out.push(p.clone());
                let inner = p.join("Contents");
                if fsutil::is_real_dir(&inner) {
                    walk(&inner, out);
                }
            } else {
                walk(&p, out);
            }
        }
    }
    let mut out = Vec::new();
    let contents = app.join("Contents");
    if fsutil::is_real_dir(&contents) {
        walk(&contents, &mut out);
    }
    out.sort();
    out.dedup();
    out
}

/// Parses `lsregister -dump Bundle` output and returns every registered bundle path equal to or nested under `root`.
pub fn parse_lsregister_paths(out: &str, root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for l in out.lines().filter_map(|l| l.strip_prefix("path:")) {
        let l = l.trim();
        let p = PathBuf::from(l.rsplit_once(" (0x").map_or(l, |x| x.0));
        if p == root || p.starts_with(root) {
            found.push(p);
        }
    }
    found.sort();
    found.dedup();
    found
}

/// What Launch Services lists. macOS takes seconds to write it out, so it is read once, when it is
/// first needed, and shared by everything that asks at the same time.
pub struct Bundles {
    paths: std::sync::OnceLock<Vec<PathBuf>>,
    dump: fn() -> String,
}

impl Default for Bundles {
    fn default() -> Self {
        Self::read_by(|| {
            crate::run::tool_in(
                LSREGISTER,
                &["-dump", "Bundle"],
                None,
                std::time::Duration::from_secs(60),
            )
            .out
        })
    }
}

impl Bundles {
    fn read_by(dump: fn() -> String) -> Self {
        Self {
            paths: Default::default(),
            dump,
        }
    }

    fn all(&self) -> &[PathBuf] {
        self.paths
            .get_or_init(|| parse_lsregister_paths(&(self.dump)(), Path::new("/")))
    }

    /// Is this exact path listed?
    pub fn has(&self, app: &Path) -> bool {
        self.all().iter().any(|p| p == app)
    }

    /// The bundles listed at `root` or inside it.
    pub fn under(&self, root: &Path) -> Vec<PathBuf> {
        let inside = self.all().iter().filter(|p| p.starts_with(root));
        inside.cloned().collect()
    }

    /// Bundles that are still listed in places where nothing is any more.
    pub fn in_emptied(&self, places: &[PathBuf]) -> Vec<PathBuf> {
        let empty: Vec<_> = places.iter().filter(|p| !fsutil::exists(p)).collect();
        if empty.is_empty() {
            return vec![];
        }
        let mut v: Vec<PathBuf> = empty.iter().flat_map(|root| self.under(root)).collect();
        v.sort();
        v.dedup();
        v
    }
}

/// Takes away what Launch Services remembers about places Owl has just emptied. macOS lists
/// every bundle it sees, in the Trash too, and keeps the entry when the bundle moves on.
/// A data folder counts as well: some apps, such as Discord, run from a copy they keep there.
/// Returns what is listed afterwards.
pub fn forget_emptied(env: &Env, places: &[PathBuf]) -> Bundles {
    let listed = Bundles::default();
    if !env.live {
        return listed;
    }
    let gone = listed.in_emptied(places);
    // Reading the list takes a while, and something may be back by now.
    for p in gone.iter().filter(|p| !fsutil::exists(p)) {
        let _ = tool(LSREGISTER, &["-u", &p.to_string_lossy()]);
    }
    if gone.is_empty() {
        listed
    } else {
        Bundles::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_macos_lists_is_read_once_and_only_when_needed() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        static READS: AtomicUsize = AtomicUsize::new(0);
        let listed = Bundles::read_by(|| {
            READS.fetch_add(1, SeqCst);
            "path: /nowhere/Main.app (0x1)\n\
             path: /nowhere/Main.app/Contents/Helpers/One.app (0x2)\n\
             path: /nowhere/Main.app/Contents/Helpers/Two.app (0x3)\n\
             path: /nowhere/Mainframe.app (0x4)\n"
                .into()
        });
        let main = Path::new("/nowhere/Main.app");
        assert!(listed.in_emptied(&["/".into()]).is_empty());
        assert_eq!(READS.load(SeqCst), 0, "nothing was asked yet");
        for one in ["One", "Two", "Three"] {
            let app = main.join(format!("Contents/Helpers/{one}.app"));
            assert_eq!(listed.has(&app), one != "Three");
        }
        assert!(listed.has(main) && !listed.has(Path::new("/nowhere")));
        assert_eq!(listed.under(main).len(), 3);
        assert_eq!(listed.in_emptied(&[main.into(), main.into()]).len(), 3);
        assert_eq!(READS.load(SeqCst), 1);
    }

    #[test]
    fn decodes_dock_urls() {
        assert_eq!(
            file_url("file:///Applications/Google%20Chrome.app/"),
            PathBuf::from("/Applications/Google Chrome.app")
        );
        assert_eq!(file_url("file:///a%zz"), PathBuf::from("/a%zz"));
    }

    #[test]
    fn unreadable_user_tcc_is_never_treated_as_empty() {
        let f = crate::tests::fx::Fx::new();
        let app = f.app("Demo", "com.example.demo");
        let id = crate::identity::Identity::of(&f.env, &app).unwrap();

        let both_empty = Grants {
            pairs: vec![],
            user_read: true,
            system_read: true,
        };
        assert!(privacy_regs(&id, &[], Some(&both_empty)).is_empty());

        let user_missing = Grants {
            pairs: vec![],
            user_read: false,
            system_read: true,
        };
        let r = privacy_regs(&id, &[], Some(&user_missing));
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].title, "Privacy permissions, if it has any");
        assert!(
            r[0].note
                .as_deref()
                .is_some_and(|n| n.contains("user's privacy permissions could not be read"))
        );

        let user_missing_with_sys = Grants {
            pairs: vec![("com.example.demo".into(), "Full Disk Access".into())],
            user_read: false,
            system_read: true,
        };
        let r = privacy_regs(&id, &[], Some(&user_missing_with_sys));
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].title, "Privacy permissions: Full Disk Access");
        assert!(
            r[0].note
                .as_deref()
                .is_some_and(|n| n.contains("there may be more"))
        );

        let sys_missing = Grants {
            pairs: vec![],
            user_read: true,
            system_read: false,
        };
        let r = privacy_regs(&id, &[], Some(&sys_missing));
        assert_eq!(r.len(), 1);
        assert!(
            r[0].note
                .as_deref()
                .is_some_and(|n| n.contains("System privacy permissions could not be read"))
        );

        let neither = Grants {
            pairs: vec![],
            user_read: false,
            system_read: false,
        };
        let r = privacy_regs(&id, &[], Some(&neither));
        assert_eq!(r.len(), 1);
        assert!(
            r[0].note
                .as_deref()
                .is_some_and(|n| n.contains("Privacy permissions could not be read"))
        );
    }

    #[test]
    fn tcc_filter_excludes_denied_and_unknown_auth_values() {
        let rows = vec![
            vec!["com.acme.a".into(), "kTCCServiceCamera".into(), "0".into()],
            vec!["com.acme.b".into(), "kTCCServiceCamera".into(), "1".into()],
            vec!["com.acme.c".into(), "kTCCServiceCamera".into(), "2".into()],
            vec!["com.acme.d".into(), "kTCCServicePhotos".into(), "3".into()],
        ];
        assert_eq!(
            filter_tcc_rows(&rows),
            vec![
                ("com.acme.c".into(), "Camera".into()),
                ("com.acme.d".into(), "Photos".into()),
            ]
        );
    }

    #[test]
    fn parses_lsregister_paths_for_nested_and_trash_bundles() {
        let out = "\
path: /Applications/Main.app (0x10)\n\
path: /Applications/Main.app/Contents/Library/LoginItems/Helper.app (0x20)\n\
path: /Applications/Main.app2 (0x30)\n\
path: /Users/me/.Trash/Main.app/Contents/Library/LoginItems/Helper.app (0x40)\n";
        assert_eq!(
            parse_lsregister_paths(out, Path::new("/Applications/Main.app")),
            vec![
                PathBuf::from("/Applications/Main.app"),
                PathBuf::from("/Applications/Main.app/Contents/Library/LoginItems/Helper.app"),
            ]
        );
        assert_eq!(
            parse_lsregister_paths(out, Path::new("/Users/me/.Trash/Main.app")),
            vec![PathBuf::from(
                "/Users/me/.Trash/Main.app/Contents/Library/LoginItems/Helper.app"
            )]
        );
    }
}

#[cfg(test)]
mod write_tests {
    use super::*;
    use crate::tests::fx::Fx;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn profile_backup_does_not_follow_a_link() {
        let f = Fx::new();
        let file = f.h(".zshrc");
        let keep = f.file(f.env.h("Documents/keep"), "secret");
        fs::create_dir(&f.env.data).unwrap();
        let link = f.env.data.join("profile-backup");
        symlink(&keep, &link).unwrap();
        edit(&f.env, &file, |lines| {
            lines.push("new".into());
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(&keep).unwrap(), b"secret");
        assert!(link.is_symlink());
        assert_eq!(fs::read(&file).unwrap(), b"data\nnew");
    }
}
