//! App updates, looked up only when asked. The network is used here, in `catalog` and in
//! `selfupdate`, nowhere else.
use crate::brew;
use crate::catalog::{self, Catalog, Entry, Match};
use crate::env::Env;
use crate::fsutil::Ctl;
use crate::identity::{self, App};
use crate::run::tool_in;
use crate::settings::Settings;
use rayon::prelude::*;
use serde::Serialize;
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Source {
    /// Homebrew cask token.
    Homebrew(String),
    /// Address of the app's own Sparkle feed.
    Sparkle(String),
    /// Where the updater of an Electron app looks.
    Electron(String),
    AppStore,
    /// Installed by hand. The cask that installs the same app, once it is found.
    Catalog(Option<String>),
    /// Cannot be checked, and why.
    Unknown(String),
}

impl Source {
    /// The address that is asked. None: no server is.
    fn address(&self) -> Option<&str> {
        match self {
            Self::Homebrew(_) | Self::Catalog(_) => Some(catalog::ADDRESS),
            Self::Sparkle(u) | Self::Electron(u) => Some(u),
            Self::AppStore => Some(STORE),
            Self::Unknown(_) => None,
        }
    }

    pub fn host(&self) -> Option<String> {
        self.address().map(host)
    }

    /// In a few words, for a list.
    pub fn about(&self) -> String {
        match self {
            Self::Homebrew(t) => format!("Homebrew cask {t}"),
            Self::Sparkle(u) | Self::Electron(u) => format!("Feed at {}", host(u)),
            Self::AppStore => "App Store".into(),
            Self::Catalog(Some(t)) => format!("Installed by hand, compared with Homebrew cask {t}"),
            Self::Catalog(None) => "Installed by hand, compared with Homebrew's list".into(),
            Self::Unknown(why) => why.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Candidate {
    pub app: App,
    /// The build number, which many feeds count by.
    pub build: String,
    /// The version Homebrew has on record.
    pub record: Option<String>,
    pub source: Source,
}

#[derive(Clone, Debug, Serialize)]
pub struct Update {
    pub app: App,
    pub source: Source,
    /// The newer version, or None when the app is up to date.
    pub newer: Option<String>,
    pub error: Option<String>,
    /// Where the newer version is, when Owl does not install it.
    pub page: Option<String>,
}

/// In `Settings::skipped_updates`: every version of the app.
pub const ALWAYS: &str = "*";

/// The user does not want to hear about this version, or None: about this app at all.
pub fn skipped(set: &Settings, app: &App, version: Option<&str>) -> bool {
    set.skipped_updates
        .get(&app.id)
        .is_some_and(|v| v == ALWAYS || Some(v.as_str()) == version)
}

/// What is still true of the results of a check, now that the apps were read again. An app that has
/// become the version that was found is up to date; one that changed in another way was not checked.
pub fn renewed(found: Vec<Update>, before: &[Candidate], now: &[Candidate]) -> Vec<Update> {
    let of = |all: &[Candidate], u: &Update| {
        let same = |c: &&Candidate| c.app.path == u.app.path && c.app.id == u.app.id;
        all.iter().find(same).cloned()
    };
    let keep = |mut u: Update| {
        let c = of(now, &u)?;
        let other = c.app.version != u.app.version;
        if other && u.newer.as_ref() == Some(&c.app.version) {
            u.newer = None;
            u.error = None;
            u.page = None;
        } else if other
            || u.newer.is_some()
                && of(before, &u)
                    .is_some_and(|b| (b.build, b.record) != (c.build, c.record.clone()))
        {
            return None;
        }
        u.app = c.app;
        Some(u)
    };
    found.into_iter().filter_map(keep).collect()
}

/// Shown instead of a guess.
const UNLIKE: &str =
    "its version numbers cannot be compared, so Owl cannot tell whether there is a newer one";
const STORE: &str = "https://itunes.apple.com/lookup";
const NO_SOURCE: &str = "It names no source of updates that Owl knows";

/// Every app and where its versions can be asked. Reads only local files.
pub fn candidates(env: &Env) -> Vec<Candidate> {
    let casks = brew::casks(env);
    identity::installed(env)
        .into_iter()
        .filter_map(|app| {
            let d = identity::info_plist(&app.path)?;
            let text = |k: &str| Some(d.get(k)?.as_string()?.trim().to_owned());
            let build = text("CFBundleVersion").unwrap_or_default();
            let receipt = app.path.join("Contents/_MASReceipt");
            let cask = brew::cask_of(&casks, &app.path, &app);
            let mut record = None;
            let source = if receipt.join("sandboxReceipt").exists() {
                Source::Unknown("TestFlight looks after its apps".into())
            } else if receipt.exists() {
                Source::AppStore
            } else if app.path.join("WrappedBundle").exists() {
                Source::Unknown("The App Store looks after apps for iPhone and iPad".into())
            // The names of casks from other taps mean nothing to Homebrew's own server.
            } else if let Some(c) =
                cask.filter(|c| c.tap.as_deref().is_none_or(|t| t == "homebrew/cask"))
            {
                record = Some(c.version);
                Source::Homebrew(c.token)
            // An unencrypted feed could be changed on the way.
            } else if let Some(u) = text("SUFeedURL").filter(|u| u.starts_with("https://")) {
                Source::Sparkle(u)
            } else if let Some(u) = identity::updater_settings(&app.path).and_then(|t| electron(&t))
            {
                Source::Electron(u)
            } else {
                Source::Catalog(None)
            };
            Some(Candidate {
                app,
                build,
                record,
                source,
            })
        })
        .collect()
}

/// Where electron-updater looks for the newest version, from the settings inside the app.
fn electron(settings: &str) -> Option<String> {
    let get = |k: &str| identity::updater_setting(settings, k);
    let word = |k: &str| {
        get(k).filter(|v| {
            v.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
    };
    let below = |base: String| {
        let path = get("path").unwrap_or_default().trim_matches('/');
        let path = if path.is_empty() {
            String::new()
        } else {
            format!("/{path}")
        };
        let channel = get("channel").unwrap_or("latest");
        format!("{base}{path}/{channel}-mac.yml")
    };
    let url = match get("provider")? {
        // A repository that is not public answers nobody.
        "github" if get("private") != Some("true") && get("host").is_none() => {
            format!(
                "https://github.com/{}/{}/releases/latest",
                word("owner")?,
                word("repo")?
            )
        }
        "generic" => {
            let channel = get("channel").unwrap_or("latest");
            format!("{}/{channel}-mac.yml", get("url")?.trim_end_matches('/'))
        }
        "s3" if get("endpoint").is_none() => below(format!(
            "https://{}.s3.amazonaws.com",
            word("bucket").filter(|b| !b.contains('.'))?
        )),
        "spaces" => below(format!(
            "https://{}.{}.digitaloceanspaces.com",
            word("name")?,
            word("region")?
        )),
        _ => return None,
    };
    let plain = |c: char| !c.is_control() && !matches!(c, ' ' | '$' | '{');
    (url.starts_with("https://") && url.chars().all(plain)).then_some(url)
}

pub fn host(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .rsplit('@')
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// The servers a check would contact, shown before it starts.
pub fn hosts(c: &[Candidate]) -> Vec<String> {
    c.iter()
        .filter_map(|c| c.source.host())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn resolve_redirect(base: &str, location: &str) -> Result<String, String> {
    let target = if location.starts_with("https://") || location.starts_with("http://") {
        location.to_owned()
    } else if location.starts_with("//") {
        format!("https:{location}")
    } else if location.starts_with('/') {
        let origin = base
            .split("://")
            .nth(1)
            .and_then(|r| r.split('/').next())
            .ok_or("invalid redirect base URL")?;
        format!("https://{origin}{location}")
    } else {
        let prefix = base
            .split(['?', '#'])
            .next()
            .unwrap_or(base)
            .rsplit_once('/')
            .map_or(base, |(d, _)| d);
        format!("{prefix}/{location}")
    };
    if !target.starts_with("https://") || target.chars().any(|c| c.is_control() || c == ' ') {
        return Err("redirected to an insecure or invalid address".into());
    }
    let old_host = host(base);
    let new_host = host(&target);
    if !new_host.eq_ignore_ascii_case(&old_host) {
        return Err(format!(
            "redirected to {new_host}, which was not in the host list"
        ));
    }
    Ok(target)
}

fn parse_curl_response(raw: &str) -> Result<(String, u16, String), String> {
    let (rest, redirect) = raw
        .rsplit_once("\n")
        .ok_or("could not parse server response")?;
    let (body, code_s) = rest
        .rsplit_once("\n")
        .ok_or("could not parse server response")?;
    let code = code_s
        .trim()
        .parse::<u16>()
        .map_err(|_| "could not parse server status")?;
    Ok((body.to_owned(), code, redirect.trim().to_owned()))
}

/// One question. Returns the answer, its status, and what `third` asks curl for.
fn ask(u: &str, more: &[&str], third: &str, limit: u64) -> Result<(String, u16, String), String> {
    if !u.starts_with("https://") || u.chars().any(|c| c.is_control() || c == ' ') {
        return Err("the address is not a secure web address".into());
    }
    let (time, out) = (limit.to_string(), format!("\n%{{http_code}}\n{third}"));
    let mut args = vec![
        "-q",
        "--globoff",
        "--silent",
        "--show-error",
        "--proto",
        "=https",
        "--max-time",
        &time,
        "--user-agent",
        "Owl",
        "-w",
        &out,
    ];
    args.extend(more);
    args.extend(["--", u]);
    let o = tool_in("/usr/bin/curl", &args, None, Duration::from_secs(limit + 5));
    if !o.ok() {
        let r = o.reason();
        return Err(r
            .strip_prefix("curl: (")
            .and_then(|r| r.split_once(") "))
            .map_or(r.clone(), |(_, r)| r.to_owned()));
    }
    parse_curl_response(&o.out)
}

const REDIRECT: &str = "%{redirect_url}";

pub(crate) fn fetch(u: &str) -> Result<String, String> {
    let mut current = u.to_owned();
    let mut seen = BTreeSet::new();
    for _ in 0..=5 {
        if !seen.insert(current.clone()) {
            return Err("the server redirected in a loop".into());
        }
        let (body, status, location) =
            ask(&current, &["--max-filesize", "20000000"], REDIRECT, 25)?;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if location.is_empty() {
                return Err("the server redirected without a destination".into());
            }
            current = resolve_redirect(&current, &location)?;
            continue;
        }
        if (200..300).contains(&status) {
            return Ok(body);
        }
        return Err(format!("the server returned HTTP {status}"));
    }
    Err("the server redirected too many times".into())
}

/// The answer and what the server calls its state. None: it is still the state `etag`.
pub(crate) fn fetch_changed(u: &str, etag: &str) -> Result<Option<(String, String)>, String> {
    let known = format!("If-None-Match: {etag}");
    let mut more = vec!["--compressed", "--max-filesize", "33000000"];
    if !etag.is_empty() {
        more.extend(["--header", &known]);
    }
    let (body, status, etag) = ask(u, &more, "%header{etag}", 60)?;
    match status {
        304 => Ok(None),
        200 => Ok(Some((body, etag))),
        s => Err(format!("the server returned HTTP {s}")),
    }
}

/// The name of the newest release on GitHub: its address leads there, so nothing else is asked.
fn github_newest(u: &str) -> Result<String, String> {
    let (_, status, to) = ask(u, &["--head"], REDIRECT, 25)?;
    if status == 404 {
        return Err("its page on GitHub has no releases".into());
    }
    to.strip_prefix(u.trim_end_matches("latest"))
        .and_then(|r| r.strip_prefix("tag/"))
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "its page on GitHub names no newest release".into())
}

/// The newer version and where it is, or why neither is known.
struct Answer {
    source: Source,
    newer: Result<Option<String>, String>,
    page: Option<String>,
}

/// Asks for the latest versions. Apps not asked about before `ctl` stopped are left out.
pub fn check(env: &Env, c: &[Candidate], ctl: &Ctl) -> Vec<Update> {
    let wants = |f: fn(&Source) -> bool| c.iter().any(|c| f(&c.source));
    let brew = wants(|s| matches!(s, Source::Homebrew(_) | Source::Catalog(_)));
    let shop = wants(|s| matches!(s, Source::AppStore));
    // One answer serves all apps of these two.
    let (list, shop) = rayon::join(
        || {
            brew.then(|| {
                ctl.say("Homebrew");
                Catalog::get(env)
            })
        },
        || {
            shop.then(|| {
                ctl.say("App Store");
                crate::sys::host_call(env, || ask_store(c))
            })
        },
    );
    // Only read for apps that made it ask.
    let none = "nothing was asked";
    let list = list.unwrap_or_else(|| Err(none.into()));
    let shop = shop.unwrap_or_else(|| Err(none.into()));
    let mut v: Vec<Update> = c
        .par_iter()
        .filter(|_| !ctl.stopped())
        .map(|c| {
            ctl.say(&c.app.name);
            let a = answer(env, c, &list, &shop);
            let (newer, error) = match a.newer {
                Ok(n) => (n, None),
                Err(e) => (None, Some(e)),
            };
            Update {
                app: c.app.clone(),
                source: a.source,
                page: a.page.filter(|_| newer.is_some()),
                newer,
                error,
            }
        })
        .collect();
    v.sort_by_key(|u| {
        (
            u.newer.is_none(),
            matches!(u.source, Source::Unknown(_)),
            u.app.name.to_lowercase(),
        )
    });
    v
}

fn answer(
    env: &Env,
    c: &Candidate,
    list: &Result<Catalog, String>,
    shop: &Result<Vec<Sold>, String>,
) -> Answer {
    let plain = |newer| Answer {
        source: c.source.clone(),
        newer,
        page: None,
    };
    let unknown = |why: &str| Answer {
        source: Source::Unknown(why.into()),
        newer: Ok(None),
        page: None,
    };
    match &c.source {
        Source::Homebrew(t) => plain(list.as_ref().map_err(Clone::clone).and_then(|l| {
            let e = l.cask(t).ok_or("Homebrew no longer offers this app")?;
            cask_newer(e, c)
        })),
        Source::Sparkle(u) => {
            plain(crate::sys::host_call(env, || fetch(u)).and_then(|t| feed_newer(&t, c)))
        }
        Source::Electron(u) => plain(
            crate::sys::host_call(env, || {
                if host(u) == "github.com" {
                    github_newest(u)
                } else {
                    fetch(u).and_then(|t| yml_version(&t))
                }
            })
            .and_then(|v| if_newer(&v, &c.app)),
        ),
        Source::AppStore => match shop {
            Err(e) => plain(Err(e.clone())),
            Ok(l) => match l.iter().find(|s| s.id.eq_ignore_ascii_case(&c.app.id)) {
                None => unknown("The App Store of your region does not list it"),
                // The number then is the one of the app for iPhone.
                Some(s) if s.kind != "mac-software" => {
                    unknown("The App Store does not say which version is for the Mac")
                }
                Some(s) => Answer {
                    page: s.page(),
                    ..plain(s.newer(&c.app))
                },
            },
        },
        Source::Catalog(_) => match list {
            Err(e) => plain(Err(e.clone())),
            Ok(l) => match l.find(&c.app) {
                Match::Nothing => unknown(NO_SOURCE),
                Match::Several => unknown("Homebrew lists several apps that look like it"),
                Match::One(e) => Answer {
                    source: Source::Catalog(Some(e.token.clone())),
                    newer: cask_newer(e, c),
                    page: (!e.page.is_empty()).then(|| e.page.clone()),
                },
            },
        },
        Source::Unknown(_) => plain(Ok(None)),
    }
}

fn if_newer(v: &str, app: &App) -> Result<Option<String>, String> {
    match comparable(v, &app.version) {
        None => Err(UNLIKE.into()),
        Some(Ordering::Greater) => Ok(Some(v.trim_start_matches('v').to_owned())),
        Some(_) => Ok(None),
    }
}

/// The version in the file electron-updater reads.
fn yml_version(t: &str) -> Result<String, String> {
    identity::updater_setting(t, "version")
        .filter(|v| v.len() < 64)
        .map(str::to_owned)
        .ok_or_else(|| "the feed lists no version".into())
}

/// An app as the App Store describes it.
#[derive(Debug, serde::Deserialize)]
struct Sold {
    #[serde(rename = "bundleId")]
    id: String,
    version: String,
    #[serde(default)]
    kind: String,
    #[serde(rename = "minimumOsVersion", default)]
    min_os: String,
    #[serde(rename = "trackViewUrl", default)]
    page: String,
}

impl Sold {
    /// Opens in the App Store, not in a browser.
    fn page(&self) -> Option<String> {
        self.page
            .strip_prefix("https://apps.apple.com/")
            .map(|r| format!("macappstore://apps.apple.com/{r}"))
    }

    fn newer(&self, app: &App) -> Result<Option<String>, String> {
        let os = crate::sys::host::text("kern.osproductversion").unwrap_or_default();
        if !self.min_os.is_empty() && compare(&self.min_os, &os).is_gt() {
            return Ok(None);
        }
        if_newer(&self.version, app)
    }
}

/// Asks the App Store about all of its apps at once.
fn ask_store(c: &[Candidate]) -> Result<Vec<Sold>, String> {
    let ids: Vec<&str> = c
        .iter()
        .filter(|c| c.source == Source::AppStore)
        .map(|c| c.app.id.as_str())
        .filter(|id| {
            id.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        })
        .collect();
    let mut v = vec![];
    for part in ids.chunks(50) {
        let u = format!(
            "{STORE}?bundleId={}&country={}&entity=macSoftware",
            part.join(","),
            region()
        );
        v.extend(sold(&fetch(&u)?)?);
    }
    Ok(v)
}

fn sold(t: &str) -> Result<Vec<Sold>, String> {
    #[derive(serde::Deserialize)]
    struct All {
        results: Vec<serde_json::Value>,
    }
    let all: All =
        serde_json::from_str(t).map_err(|_| "the App Store's answer was not understood")?;
    // One entry that is different must not hide the others.
    Ok(all
        .results
        .into_iter()
        .filter_map(|r| serde_json::from_value(r).ok())
        .collect())
}

/// The region of this Mac, because each has an App Store of its own.
fn region() -> String {
    objc2_foundation::NSLocale::currentLocale()
        .regionCode()
        .map(|c| c.to_string().to_lowercase())
        .filter(|c| c.len() == 2 && c.chars().all(|c| c.is_ascii_lowercase()))
        .unwrap_or_else(|| "us".into())
}

/// The version Homebrew would install, when that is newer than the app.
fn cask_newer(e: &Entry, c: &Candidate) -> Result<Option<String>, String> {
    let full = e.version.as_str();
    if full == "latest" {
        return Err("Homebrew does not keep track of its versions".into());
    }
    let old = c.record.as_deref().unwrap_or_default();
    if full == old {
        return Ok(None);
    }
    // "1.2.3,4567": the part after the comma is a build number.
    let split_build = |s: &str| match s.split_once(',') {
        Some((m, b)) => (m.to_owned(), Some(b.to_owned())),
        None => (s.to_owned(), None),
    };
    let (new, new_build) = split_build(full);
    let (old_main, old_build) = split_build(old);
    let builds = |have: Option<&str>| match (&new_build, have) {
        (Some(n), Some(h)) => comparable(n, h)
            .filter(|o| o.is_gt())
            .map(|o| (o, format!("{new} ({n})"))),
        _ => None,
    };
    let build = (!c.build.is_empty()).then_some(c.build.as_str());
    let same = || (Ordering::Equal, new.clone());
    let answer = if c.app.version.is_empty() {
        match comparable(&new, &old_main) {
            Some(Ordering::Equal) => Some(builds(old_build.as_deref()).unwrap_or_else(same)),
            o => o.map(|o| (o, new.clone())),
        }
    } else {
        // Some casks append the build number: 2.20.6.2655 is 2.20.6, build 2655.
        match new
            .strip_prefix(&c.app.version)
            .and_then(|r| r.strip_prefix('.'))
        {
            Some(b) if b.len() == c.build.len() && !b.contains('.') => {
                Some((compare(b, &c.build), new.clone()))
            }
            _ => match comparable(&new, &c.app.version) {
                Some(Ordering::Equal) => {
                    Some(builds(build.or(old_build.as_deref())).unwrap_or_else(same))
                }
                Some(o) => Some((o, new.clone())),
                // Homebrew may go by the number the app calls its build.
                None => build
                    .and_then(|b| comparable(&new, b))
                    .map(|o| (o, new.clone())),
            },
        }
    };
    let Some((order, display)) = answer else {
        return Err(UNLIKE.into());
    };
    if order != Ordering::Greater {
        return Ok(None);
    }
    if e.disabled {
        return Err("Homebrew no longer offers this app".into());
    }
    Ok(Some(display))
}

/// One version in a Sparkle feed.
#[derive(Default)]
struct Release {
    build: Option<String>,
    short: Option<String>,
    channel: Option<String>,
    os: Option<String>,
    min_os: Option<String>,
    max_os: Option<String>,
}

impl Release {
    /// Sparkle counts by build number and only shows the other one.
    /// Returns None when there is no common field to compare.
    fn order_checked(&self, build: Option<&str>, short: Option<&str>) -> Option<Ordering> {
        match (&self.build, build, &self.short, short) {
            (Some(a), Some(b), ..) if comparable(a, b).is_some() => comparable(a, b),
            (_, _, Some(a), Some(b)) => comparable(a, b),
            _ => None,
        }
    }
}

fn unescape_xml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Parses XML attributes allowing arbitrary whitespace (spaces, tabs, newlines) around names and `=`.
fn parse_attrs(mut s: &str) -> Result<Vec<(String, String)>, String> {
    let mut attrs = Vec::new();
    loop {
        s = s.trim_start();
        if s.is_empty() {
            break;
        }
        let name_end = s
            .find(|c: char| c.is_whitespace() || c == '=')
            .ok_or("malformed XML attribute")?;
        let name = s[..name_end].to_owned();
        s = s[name_end..].trim_start();
        if !s.starts_with('=') {
            return Err("malformed XML attribute".into());
        }
        s = s[1..].trim_start();
        let quote = s
            .chars()
            .next()
            .filter(|c| *c == '"' || *c == '\'')
            .ok_or("unquoted XML attribute")?;
        s = &s[1..];
        let val_end = s.find(quote).ok_or("unclosed XML attribute")?;
        attrs.push((name, unescape_xml(&s[..val_end])));
        s = &s[val_end + 1..];
    }
    Ok(attrs)
}

fn apply_sparkle_attr(r: &mut Release, k: &str, v: String) {
    let v = v.trim().to_owned();
    if v.is_empty() {
        return;
    }
    match k {
        "sparkle:version" => r.build = Some(v),
        "sparkle:shortVersionString" => r.short = Some(v),
        "sparkle:channel" => r.channel = Some(v),
        "sparkle:os" => r.os = Some(v.to_lowercase()),
        "sparkle:minimumSystemVersion" => r.min_os = Some(v),
        "sparkle:maximumSystemVersion" => r.max_os = Some(v),
        _ => {}
    }
}

/// Strict tokenizer for Sparkle RSS/Atom feeds that rejects truncated XML, honors CDATA/comments,
/// handles arbitrary whitespace in attributes, and ignores `<sparkle:deltas>`.
fn parse_sparkle_items(xml: &str) -> Result<Vec<Release>, String> {
    let mut items = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut cur_item: Option<Release> = None;
    let mut in_deltas = 0usize;
    let mut text_target: Option<String> = None;
    let mut text_buf = String::new();
    let mut saw_root = false;
    let mut rest = xml;

    while let Some(lt) = rest.find('<') {
        if let Some(ref _tag) = text_target
            && cur_item.is_some()
            && in_deltas == 0
        {
            text_buf.push_str(&unescape_xml(&rest[..lt]));
        }
        rest = &rest[lt..];
        if rest.starts_with("<!--") {
            let end = rest.find("-->").ok_or("truncated XML comment")?;
            rest = &rest[end + 3..];
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let end = rest.find("]]>").ok_or("truncated CDATA section")?;
            if text_target.is_some() && cur_item.is_some() && in_deltas == 0 {
                text_buf.push_str(&rest[9..end]);
            }
            rest = &rest[end + 3..];
            continue;
        }
        if rest.starts_with("<?") {
            let end = rest
                .find("?>")
                .ok_or("truncated XML processing instruction")?;
            rest = &rest[end + 2..];
            continue;
        }
        if rest.starts_with("<!") {
            let end = rest.find('>').ok_or("truncated XML declaration")?;
            rest = &rest[end + 1..];
            continue;
        }
        // Find closing '>' outside quoted attribute strings.
        let mut quote: Option<char> = None;
        let mut gt_idx = None;
        for (idx, ch) in rest.char_indices().skip(1) {
            match quote {
                Some(q) if ch == q => quote = None,
                Some(_) => {}
                None if ch == '"' || ch == '\'' => quote = Some(ch),
                None if ch == '>' => {
                    gt_idx = Some(idx);
                    break;
                }
                None => {}
            }
        }
        let gt = gt_idx.ok_or("truncated XML tag")?;
        let inner = &rest[1..gt];
        rest = &rest[gt + 1..];
        let inner = inner.trim();
        if inner.is_empty() {
            return Err("empty XML tag".into());
        }
        if let Some(closing) = inner.strip_prefix('/') {
            let name = closing.trim();
            let top = stack.pop().ok_or("unexpected closing XML tag")?;
            if top != name {
                return Err(format!("mismatched XML closing tag: </{name}>"));
            }
            if name == "sparkle:deltas" && in_deltas > 0 {
                in_deltas -= 1;
            } else if name == "item" {
                if let Some(r) = cur_item.take() {
                    items.push(r);
                }
            } else if let Some(target) = text_target.take()
                && target == name
                && let Some(r) = cur_item.as_mut()
                && in_deltas == 0
            {
                apply_sparkle_attr(r, &target, std::mem::take(&mut text_buf));
            }
            continue;
        }
        let (body, self_closing) = match inner.strip_suffix('/') {
            Some(b) => (b.trim_end(), true),
            None => (inner, false),
        };
        let name_end = body.find(char::is_whitespace).unwrap_or(body.len());
        let name = &body[..name_end];
        if name.is_empty() {
            return Err("empty XML tag name".into());
        }
        saw_root = true;
        let attrs = parse_attrs(&body[name_end..])?;
        if name == "item" && cur_item.is_none() {
            cur_item = Some(Release::default());
        } else if name == "sparkle:deltas" && cur_item.is_some() {
            in_deltas += 1;
        }
        if let Some(r) = cur_item.as_mut()
            && in_deltas == 0
            && matches!(name, "item" | "enclosure")
        {
            for (k, v) in attrs {
                apply_sparkle_attr(r, &k, v);
            }
        }
        if !self_closing {
            stack.push(name.to_owned());
            if cur_item.is_some() && in_deltas == 0 && name.starts_with("sparkle:") {
                text_target = Some(name.to_owned());
                text_buf.clear();
            }
        } else if name == "item" {
            if let Some(r) = cur_item.take() {
                items.push(r);
            }
        } else if name == "sparkle:deltas" && in_deltas > 0 {
            in_deltas -= 1;
        }
    }
    if !saw_root || !stack.is_empty() || cur_item.is_some() {
        return Err("truncated or malformed XML feed".into());
    }
    Ok(items)
}

/// The newest version in a feed when it is newer than the app. Beta channels and
/// versions for other systems do not count.
fn feed_newer(t: &str, c: &Candidate) -> Result<Option<String>, String> {
    let os = crate::sys::host::text("kern.osproductversion").unwrap_or_default();
    let parsed = parse_sparkle_items(t)?;
    let mut any = false;
    let mut any_comparable = false;
    let mut best: Option<Release> = None;
    let some = |s: &str| (!s.is_empty()).then(|| s.to_owned());
    let (build, short) = (some(&c.build), some(&c.app.version));
    for r in parsed {
        if r.build.is_none() && r.short.is_none() {
            continue;
        }
        any = true;
        let fits = r.channel.is_none()
            && r.os.as_deref().is_none_or(|o| o == "macos" || o == "osx")
            && r.min_os
                .as_deref()
                .is_none_or(|m| compare(m, &os) != Ordering::Greater)
            && r.max_os
                .as_deref()
                .is_none_or(|m| compare(m, &os) != Ordering::Less);
        if !fits {
            continue;
        }
        if r.order_checked(build.as_deref(), short.as_deref())
            .is_none()
        {
            continue;
        }
        any_comparable = true;
        if best.as_ref().is_none_or(|b| {
            r.order_checked(b.build.as_deref(), b.short.as_deref()) == Some(Ordering::Greater)
        }) {
            best = Some(r);
        }
    }
    if !any {
        return Err("the feed lists no version".into());
    }
    if !any_comparable {
        return Err(UNLIKE.into());
    }
    Ok(best
        .filter(|r| r.order_checked(build.as_deref(), short.as_deref()) == Some(Ordering::Greater))
        .and_then(|r| match (r.short, r.build) {
            (Some(s), Some(b)) if s == c.app.version => Some(format!("{s} ({b})")),
            (s, b) => s.or(b),
        }))
}

/// A version taken apart, so that two of them can be compared.
#[derive(Debug, PartialEq, Eq)]
struct Parts {
    numbers: Vec<u128>,
    /// "beta10" is ("beta", 10), so it is newer than "beta2".
    words: Vec<(String, u128)>,
    way: Way,
}

/// How an app counts its versions. Numbers counted in different ways say nothing about each other.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Way {
    /// 1.10.2
    Steps,
    /// 2026.10
    Year,
    /// 4205
    Count,
    /// Only a word, or a name made by a program: nightly, beta3, 3f9a1c07.
    Name,
}

const EARLY: [&str; 9] = [
    "alpha", "beta", "canary", "dev", "nightly", "pre", "preview", "rc", "snapshot",
];

fn parts(version: &str) -> Parts {
    let number = |p: &str| {
        if p.is_empty() {
            0
        } else {
            p.parse::<u128>().unwrap_or(u128::MAX)
        }
    };
    let whole = version.trim().to_lowercase();
    // "Build 4205", "Version 3.5.1" and "v1.2": the word in front is no part of the version.
    let (front, rest) = whole.split_at(
        whole
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(whole.len()),
    );
    let early = front
        .split(|c: char| !c.is_alphabetic())
        .any(|w| EARLY.contains(&w));
    let kept = if rest.is_empty() || early {
        whole.as_str()
    } else {
        rest
    };
    // "1.2 (345)" means 1.2; "1.2-beta" comes before 1.2.
    let s = if early {
        kept
    } else {
        kept.split([' ', '+', '(']).next().unwrap_or_default()
    };
    let (n, mut rest) = s.split_at(s.find(char::is_alphabetic).unwrap_or(s.len()));
    let numbers: Vec<u128> = n.split(|c: char| !c.is_ascii_digit()).map(number).collect();
    let mut words: Vec<(String, u128)> = vec![];
    while !rest.is_empty() {
        let (w, r) = rest.split_at(
            rest.find(|c: char| c.is_ascii_digit())
                .unwrap_or(rest.len()),
        );
        let (d, r) = r.split_at(r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len()));
        words.push((w.trim_matches(['.', '-', '_', ' ']).to_owned(), number(d)));
        rest = r;
    }
    let hash = whole.len() >= 7
        && whole.chars().all(|c| c.is_ascii_hexdigit())
        && whole.contains(char::is_alphabetic);
    let way = if hash || !n.contains(|c: char| c.is_ascii_digit()) {
        Way::Name
    } else if (1990..2100).contains(&numbers[0]) {
        Way::Year
    } else if numbers.len() == 1 && numbers[0] >= 1000 {
        Way::Count
    } else {
        Way::Steps
    };
    Parts {
        numbers,
        words,
        way,
    }
}

/// Compares versions number by number, so 1.10 is newer than 1.9 and 2.0 equals 2.
pub fn compare(a: &str, b: &str) -> Ordering {
    order(&parts(a), &parts(b))
}

/// The same for versions from two places. None when they are not counted in the same way.
pub fn comparable(a: &str, b: &str) -> Option<Ordering> {
    let (x, y) = (parts(a), parts(b));
    // Two plain numbers are always counted alike, also when one looks like a year.
    let plain = |p: &Parts| p.numbers.len() == 1 && p.words.is_empty() && p.way != Way::Name;
    let named = |p: &Parts| -> Vec<String> { p.words.iter().map(|(w, _)| w.clone()).collect() };
    let same = match (x.way, y.way) {
        (Way::Name, Way::Name) => x == y || (named(&x) == named(&y) && x.words.len() == 1),
        (Way::Name, _) | (_, Way::Name) => false,
        (p, q) => p == q || plain(&x) && plain(&y),
    };
    same.then(|| order(&x, &y))
}

fn order(a: &Parts, b: &Parts) -> Ordering {
    let ((x, p), (y, q)) = ((&a.numbers, &a.words), (&b.numbers, &b.words));
    for i in 0..x.len().max(y.len()) {
        let o = x.get(i).unwrap_or(&0).cmp(y.get(i).unwrap_or(&0));
        if o != Ordering::Equal {
            return o;
        }
    }
    match (p.is_empty(), q.is_empty()) {
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        _ => p.cmp(q),
    }
}

fn versions(app: &Path) -> Option<(App, String)> {
    let build = identity::info_plist(app)?
        .get("CFBundleVersion")
        .and_then(|v| v.as_string())
        .unwrap_or_default()
        .to_owned();
    Some((identity::app_at(app)?, build))
}

/// Homebrew replaces the app itself. Others update themselves, so the app is opened, or the place
/// where the new version is.
/// Afterwards `u` says what is installed now.
pub fn install(env: &Env, u: &mut Update) -> Result<String, String> {
    crate::sys::host_call(env, || install_update(env, u))
}

fn install_update(env: &Env, u: &mut Update) -> Result<String, String> {
    let app = u.app.path.clone();
    match &u.source {
        Source::Homebrew(t) => {
            if let Some(a) = crate::running::Running::scan(env).holds(&app) {
                return Err(format!("{a} is running. Quit it first"));
            }
            let before = versions(&app);
            brew::upgrade(env, t)?;
            let after = versions(&app);
            match after {
                Some((a, _)) if after != before => {
                    let s = format!("{} is now version {}.", a.name, a.version);
                    u.app = a;
                    u.newer = None;
                    Ok(s)
                }
                Some(_) => Err("Homebrew finished, but the app is still the same version".into()),
                None => Err("Homebrew finished, but the app is not where it was".into()),
            }
        }
        Source::Sparkle(_) | Source::Electron(_) => {
            open(&app.to_string_lossy())?;
            Ok(if matches!(u.source, Source::Sparkle(_)) {
                format!(
                    "{} is open. Choose Check for Updates in its menu.",
                    u.app.name
                )
            } else {
                format!("{} is open. It looks for updates by itself.", u.app.name)
            })
        }
        Source::AppStore | Source::Catalog(_) => {
            open(u.page.as_deref().ok_or("There is no page for this app")?)?;
            Ok(if u.source == Source::AppStore {
                format!("The App Store is open. Update {} there.", u.app.name)
            } else {
                format!(
                    "The website of {} is open. Owl does not replace apps that were installed by hand.",
                    u.app.name
                )
            })
        }
        Source::Unknown(why) => Err(why.clone()),
    }
}

fn open(what: &str) -> Result<(), String> {
    let o = crate::run::tool("/usr/bin/open", &[what]);
    if o.ok() { Ok(()) } else { Err(o.reason()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn versions() {
        for (a, b, o) in [
            ("1.10", "1.9", Ordering::Greater),
            ("2.0", "2", Ordering::Equal),
            ("v1.2", "1.2 (345)", Ordering::Equal),
            ("1.2-beta1", "1.2", Ordering::Less),
            ("1.2b2", "1.2b1", Ordering::Greater),
            ("1.2-beta10", "1.2-beta2", Ordering::Greater),
            ("1.2-rc1", "1.2-beta2", Ordering::Greater),
            ("1.2-2", "1.2", Ordering::Greater),
            ("131.0.6778.86", "131.0.6778.205", Ordering::Less),
        ] {
            assert_eq!(compare(a, b), o, "{a} {b}");
        }
    }

    #[test]
    fn words_in_front_and_other_ways_of_counting() {
        use Ordering::*;
        for (a, b, o) in [
            ("4205", "Build 4205", Some(Equal)),
            ("Build 4206", "Build 4205", Some(Greater)),
            ("3.5.1", "Version 3.5.1", Some(Equal)),
            ("Version 3.5.2", "3.5.1", Some(Greater)),
            ("1.10", "1.9", Some(Greater)),
            ("2.0", "2", Some(Equal)),
            ("beta10", "beta9", Some(Greater)),
            ("beta 10", "beta 9", Some(Greater)),
            ("1.0-beta10", "1.0-beta9", Some(Greater)),
            ("2026.10.0-297", "2026.9.1-300", Some(Greater)),
            ("2101", "1999", Some(Greater)),
            ("2026.10.0-297", "1.134.0", None),
            ("1.134.0", "2026.10.0-297", None),
            ("4205", "3.5.1", None),
            ("beta10", "1.0", None),
            ("nightly", "1.0", None),
            ("3f9a1c07", "9.1", None),
            ("3f9a1c07", "3f9a1c07", Some(Equal)),
            ("", "1.0", None),
        ] {
            assert_eq!(comparable(a, b), o, "{a} {b}");
        }
    }
    fn have(version: &str, build: &str, record: Option<&str>) -> Candidate {
        Candidate {
            app: App {
                version: version.into(),
                ..Default::default()
            },
            build: build.into(),
            record: record.map(str::to_owned),
            source: Source::Homebrew("x".into()),
        }
    }

    #[test]
    fn casks() {
        let entry = |v: &str| Entry {
            version: v.into(),
            ..Default::default()
        };
        let new = |v: &str, c: &Candidate| cask_newer(&entry(v), c);
        for (v, version, build, record, want) in [
            ("4.5.6,99", "4.5.5", "1", "4.5.5,98", Some("4.5.6")),
            ("4.5.6,99", "4.5.6", "99", "4.5.5,98", None), // it updated itself
            ("4.5.6", "4.5", "1", "4.5.6", None),          // Homebrew has nothing newer
            ("2.20.6.2655", "2.20.6", "2655", "2.20.5.2600", None),
            (
                "2.20.6.2700",
                "2.20.6",
                "2655",
                "2.20.6.2655",
                Some("2.20.6.2700"),
            ),
            ("1.2.1", "1.2", "500", "1.2", Some("1.2.1")),
            ("3.1", "", "", "3.0", Some("3.1")),
            ("4.5.6,99", "4.5.6", "98", "4.5.6,98", Some("4.5.6 (99)")),
            ("4.5.6,100", "4.5.6", "99", "4.5.6,99", Some("4.5.6 (100)")),
            ("4.5.6,97", "4.5.6", "98", "4.5.6,98", None),
            // The app updated itself, so Homebrew's record is old.
            ("4205", "Build 4205", "4205", "4180", None),
            ("4206", "Build 4205", "4205", "4180", Some("4206")),
            ("3.5.1", "Version 3.5.1", "9", "3.4", None),
            ("4205", "3.5", "4205", "4180", None),
        ] {
            let c = have(version, build, Some(record));
            assert_eq!(new(v, &c).unwrap().as_deref(), want, "{v} {version}");
        }
        let c = have("1.134.0", "7", Some("2026.9.0-280"));
        assert_eq!(new("2026.10.0-297", &c).unwrap_err(), UNLIKE);
        let c = have("1", "1", Some("1"));
        assert!(new("latest", &c).is_err());
        let gone = Entry {
            disabled: true,
            ..entry("2")
        };
        assert!(cask_newer(&gone, &c).is_err());
        // Installed by hand: Homebrew has no record of it.
        assert_eq!(new("2.1", &have("2.0", "7", None)).unwrap().unwrap(), "2.1");
        assert_eq!(new("2.0,7", &have("2.0", "7", None)).unwrap(), None);
    }

    #[test]
    fn electron_apps_say_where_they_look() {
        for (settings, url) in [
            (
                "owner: foo\nrepo: bar.app\nprovider: github\nupdaterCacheDirName: bar-updater\n",
                Some("https://github.com/foo/bar.app/releases/latest"),
            ),
            (
                "provider: generic\nurl: 'https://dl.example.com/mac/'\nchannel: beta",
                Some("https://dl.example.com/mac/beta-mac.yml"),
            ),
            (
                "provider: s3\nbucket: foo\npath: /a/b/",
                Some("https://foo.s3.amazonaws.com/a/b/latest-mac.yml"),
            ),
            (
                "provider: spaces\nname: foo\nregion: nyc3",
                Some("https://foo.nyc3.digitaloceanspaces.com/latest-mac.yml"),
            ),
            (
                "provider: github\nowner: foo\nrepo: bar\nprivate: true",
                None,
            ),
            ("provider: github\nowner: foo/../x\nrepo: bar", None),
            ("provider: generic\nurl: http://dl.example.com", None),
            (
                "provider: generic\nurl: https://dl.example.com/${arch}",
                None,
            ),
            ("provider: custom", None),
            ("", None),
        ] {
            assert_eq!(electron(settings).as_deref(), url, "{settings}");
        }
        assert_eq!(
            yml_version("version: 1.4.2\nfiles:\n  - url: a.zip\n").unwrap(),
            "1.4.2"
        );
        assert!(yml_version("<html>").is_err());
        let app = have("1.4.1", "", None).app;
        assert_eq!(if_newer("v1.4.2", &app).unwrap().unwrap(), "1.4.2");
        assert_eq!(if_newer("1.4.1", &app).unwrap(), None);
        assert_eq!(
            if_newer("1.4.2-beta.1", &have("1.4.2", "", None).app),
            Ok(None)
        );
        assert!(if_newer("nightly", &app).is_err());
    }

    #[test]
    fn the_app_store_answers_for_the_mac_only() {
        let t = r#"{"resultCount":3,"results":[
          {"bundleId":"com.example.Mac","version":"2.0","kind":"mac-software","minimumOsVersion":"13.0","trackViewUrl":"https://apps.apple.com/us/app/x/id1?mt=12"},
          {"bundleId":"com.example.phone","version":"9.0","kind":"software"},
          {"bundleId":"com.example.late","version":"9.0","kind":"mac-software","minimumOsVersion":"99.0"},
          {"wrapperType":"artist"}]}"#;
        let env = crate::tests::fx::Fx::new().env.clone();
        let shop = sold(t);
        let ask = |id: &str| {
            let mut c = have("1.0", "", None);
            c.source = Source::AppStore;
            c.app.id = id.into();
            answer(&env, &c, &Err(String::new()), &shop)
        };
        let a = ask("com.example.mac");
        assert_eq!(a.newer.unwrap().as_deref(), Some("2.0"));
        assert_eq!(
            a.page.as_deref(),
            Some("macappstore://apps.apple.com/us/app/x/id1?mt=12")
        );
        assert!(matches!(
            ask("com.example.phone").source,
            Source::Unknown(_)
        ));
        assert!(matches!(ask("com.example.none").source, Source::Unknown(_)));
        assert_eq!(ask("com.example.late").newer, Ok(None));
        assert!(sold("<html>").is_err());
    }

    #[test]
    fn a_version_or_an_app_can_be_skipped() {
        let mut set = Settings::default();
        let mut app = |id: &str, v: &str| {
            set.skipped_updates.insert(id.into(), v.into());
            App {
                id: id.into(),
                ..Default::default()
            }
        };
        let (one, all) = (app("one", "2.0"), app("all", ALWAYS));
        assert!(skipped(&set, &one, Some("2.0")) && !skipped(&set, &one, Some("2.1")));
        assert!(!skipped(&set, &one, None));
        assert!(skipped(&set, &all, Some("9")) && skipped(&set, &all, None));
        assert!(!skipped(&set, &App::default(), Some("2.0")));
    }

    #[test]
    fn feeds() {
        let f = r#"<rss><!-- <item><sparkle:version>99</sparkle:version></item> -->
        <item><sparkle:version>9</sparkle:version><sparkle:shortVersionString>1.9</sparkle:shortVersionString></item>
        <item><enclosure sparkle:shortVersionString="1.10" sparkle:version='10'/>
          <sparkle:deltas><enclosure sparkle:version="77" sparkle:deltaFrom="9"/></sparkle:deltas></item>
        <item><sparkle:channel>beta</sparkle:channel><sparkle:version>30</sparkle:version></item>
        <item><enclosure
          sparkle:os="windows" sparkle:version="40"/></item>
        <item><sparkle:description><![CDATA[<sparkle:version>999</sparkle:version>]]></sparkle:description><sparkle:version>8</sparkle:version></item>
        <item><sparkle:maximumSystemVersion>10.9</sparkle:maximumSystemVersion><sparkle:version>41</sparkle:version></item>
        <item><sparkle:minimumSystemVersion>99.0</sparkle:minimumSystemVersion><sparkle:version>20</sparkle:version></item></rss>"#;
        let new = |v, b| feed_newer(f, &have(v, b, None)).unwrap();
        assert_eq!(new("1.9", "9").as_deref(), Some("1.10"));
        assert_eq!(new("1.10", "9").as_deref(), Some("1.10 (10)"));
        assert_eq!(new("1.10", "10"), None);
        // The build number decides, not the name of the version.
        assert_eq!(new("1.2", "11"), None);
        assert!(feed_newer("<html>", &have("1", "1", None)).is_err());
        assert!(
            feed_newer(
                "<rss><item><sparkle:version>99</sparkle:version>",
                &have("1", "10", None)
            )
            .is_err()
        );
        // A feed that only counts builds cannot be compared with an app missing its build.
        let g = "<rss><item><sparkle:version>512</sparkle:version></item></rss>";
        assert!(feed_newer(g, &have("1.0", "", None)).is_err());
    }

    #[test]
    fn addresses() {
        assert_eq!(host("https://user@a.example.com/x?y"), "a.example.com");
        assert!(fetch("http://example.com").is_err());
        assert!(fetch("file:///etc/passwd").is_err());
        assert!(
            resolve_redirect("https://a.example/feed.xml", "https://b.example/feed.xml").is_err()
        );
        assert!(
            resolve_redirect("https://a.example/feed.xml", "http://a.example/feed.xml").is_err()
        );
        assert_eq!(
            resolve_redirect("https://a.example/dir/feed.xml", "/new/feed.xml").unwrap(),
            "https://a.example/new/feed.xml"
        );
        assert_eq!(
            parse_curl_response("<rss/>\n302\nhttps://a.example/next").unwrap(),
            ("<rss/>".into(), 302, "https://a.example/next".into())
        );
    }
}
