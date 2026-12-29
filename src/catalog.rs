//! Homebrew's list of apps. The whole list is fetched and searched on this Mac, so the server does
//! not learn which apps are here.
use crate::env::Env;
use crate::identity::App;
use crate::settings::storage;
use crate::updates;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

pub const ADDRESS: &str = "https://formulae.brew.sh/api/cask.json";
/// Raised when `Entry` changes, so that an older file is not used.
const FORMAT: u32 = 2;

/// What Owl needs to know about one app of the list.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub token: String,
    pub version: String,
    pub disabled: bool,
    /// The website of the app.
    pub page: String,
    /// Names of the bundles it installs, in small letters: "obsidian.app".
    pub apps: Vec<String>,
    /// Bundle ids it names, in small letters.
    pub ids: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Catalog {
    format: u32,
    /// What the server calls this state of the list.
    etag: String,
    casks: Vec<Entry>,
}

#[derive(Debug, PartialEq)]
pub enum Match<'a> {
    One(&'a Entry),
    Several,
    Nothing,
}

#[derive(Deserialize)]
struct Raw {
    token: String,
    version: String,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(default)]
    artifacts: Vec<Value>,
}

/// Every text in a value, however deep.
fn texts(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|v| texts(v, out)),
        Value::Object(o) => o.values().for_each(|v| texts(v, out)),
        _ => {}
    }
}

fn last(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(path)
}

/// The bundle id a file of an app is named after, such as "~/Library/Preferences/com.example.Foo.plist".
fn id_in(path: &str) -> Option<String> {
    let mut n = last(path).trim_end_matches('*').trim_end_matches('.');
    if path.contains('/') {
        let ends = [".plist", ".savedState", ".binarycookies", ".sfl"];
        n = ends.iter().find_map(|e| n.strip_suffix(e)).unwrap_or(n);
    }
    let fits = n.contains('.')
        && !n.starts_with('.')
        && !n.ends_with(".app")
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    fits.then(|| n.to_lowercase())
}

impl From<Raw> for Entry {
    fn from(r: Raw) -> Self {
        let (mut apps, mut ids) = (BTreeSet::new(), BTreeSet::new());
        for a in &r.artifacts {
            if let Some(app) = a["app"].as_array() {
                // It may be installed under another name.
                let name = a["target"]
                    .as_str()
                    .or_else(|| app.iter().find_map(|x| x["target"].as_str()))
                    .or_else(|| app.first()?.as_str());
                apps.extend(name.map(|n| last(n).to_lowercase()));
            }
            for k in ["zap", "uninstall"] {
                let mut all = vec![];
                texts(&a[k], &mut all);
                for t in all {
                    let n = last(&t).to_lowercase();
                    if n.ends_with(".app") && t.starts_with("/Applications/") {
                        apps.insert(n);
                    } else {
                        ids.extend(id_in(&t));
                    }
                }
            }
        }
        Self {
            token: r.token,
            version: r.version,
            disabled: r.disabled,
            page: r
                .homepage
                .filter(|p| p.starts_with("https://"))
                .unwrap_or_default(),
            apps: apps.into_iter().collect(),
            ids: ids.into_iter().collect(),
        }
    }
}

fn parse(text: &str) -> Result<Vec<Entry>, String> {
    let bad = "Homebrew's answer was not understood";
    let raw: Vec<Raw> = serde_json::from_str(text).map_err(|_| bad)?;
    if raw.is_empty() {
        return Err(bad.into());
    }
    // Apps installed by a package name no bundle, but Homebrew's own record leads to them.
    Ok(raw
        .into_iter()
        .map(Entry::from)
        .filter(|e| !e.token.starts_with("font-"))
        .collect())
}

impl Catalog {
    fn load(file: &Path) -> Self {
        storage::read(file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Self>(&b).ok())
            .filter(|c| c.format == FORMAT && !c.casks.is_empty())
            .unwrap_or_default()
    }

    /// The list as it is now. The server sends it again only when it has changed.
    pub fn get(env: &Env) -> Result<Self, String> {
        // A debug build can read a made-up list, to look at the results without a server.
        #[cfg(debug_assertions)]
        if let Some(f) = std::env::var_os("OWL_CATALOG") {
            let t = std::fs::read_to_string(f).map_err(|e| e.to_string())?;
            return Ok(Self {
                casks: parse(&t)?,
                ..Default::default()
            });
        }
        let file = env.data.join("catalog.json");
        let kept = Self::load(&file);
        let answer = crate::sys::host_call(env, || updates::fetch_changed(ADDRESS, &kept.etag))?;
        let Some((text, etag)) = answer else {
            return Ok(kept);
        };
        let now = Self {
            format: FORMAT,
            etag,
            casks: parse(&text)?,
        };
        // Without a copy the list is only fetched again next time.
        if let Ok(b) = serde_json::to_vec(&now) {
            let _ = storage::replace(&file, &b);
        }
        Ok(now)
    }

    pub fn cask(&self, token: &str) -> Option<&Entry> {
        self.casks.iter().find(|c| c.token == token)
    }

    /// The entry for an app that was installed by hand. Its file name and its bundle id must both
    /// be named there: many apps share one of the two.
    pub fn find(&self, app: &App) -> Match<'_> {
        let name = crate::fsutil::name(&app.path).to_lowercase();
        let id = app.id.to_lowercase();
        let all: Vec<&Entry> = self
            .casks
            .iter()
            .filter(|c| c.apps.contains(&name) && c.ids.contains(&id))
            .collect();
        // "foo@beta" stands beside "foo", which is the one most people have.
        let main = || {
            let mut m = all.iter().filter(|c| !c.token.contains('@'));
            m.next().filter(|_| m.next().is_none())
        };
        match &all[..] {
            [] => Match::Nothing,
            [one] => Match::One(one),
            _ => main().map_or(Match::Several, |c| Match::One(c)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"[
      {"token":"foo","version":"2.0,20","homepage":"https://foo.example/","artifacts":[
        {"app":["Foo.app"],"target":"/Applications/Foo.app"},
        {"zap":[{"trash":["~/Library/Preferences/com.example.Foo.plist","~/Library/Application Support/Foo"]}]}]},
      {"token":"foo@beta","version":"3.0b1","homepage":"http://foo.example/","artifacts":[
        {"app":["Foo.app"]},{"zap":[{"trash":"~/Library/Caches/com.example.foo"}]}]},
      {"token":"other-foo","version":"9","artifacts":[
        {"app":["Foo.app"]},{"uninstall":[{"quit":"org.other.foo"}]}]},
      {"token":"bar-a","version":"1","artifacts":[{"app":["Old.app",{"target":"Bar.app"}]},{"uninstall":[{"quit":["com.example.bar"]}]}]},
      {"token":"bar-b","version":"2","disabled":true,"artifacts":[{"app":["Bar.app"]},{"uninstall":[{"signal":[["TERM","com.example.bar"]]}]}]},
      {"token":"pkg","version":"1","artifacts":[{"pkg":["Install.pkg"]},{"uninstall":[{"quit":"com.example.pkg","delete":"/Applications/Tool.app"}]}]},
      {"token":"bare","version":"5","artifacts":[{"pkg":["Install.pkg"]}]},
      {"token":"font-x","version":"1","artifacts":[{"font":["x.ttf"]}]}
    ]"#;

    fn app(file: &str, id: &str) -> App {
        App {
            path: format!("/Applications/{file}").into(),
            id: id.into(),
            ..Default::default()
        }
    }

    #[test]
    fn an_app_is_found_only_by_name_and_id_together() {
        let c = Catalog {
            casks: parse(LIST).unwrap(),
            ..Default::default()
        };
        assert!(c.cask("font-x").is_none());
        assert_eq!(c.cask("bare").unwrap().version, "5");
        let token = |file, id| match c.find(&app(file, id)) {
            Match::One(e) => e.token.clone(),
            m => format!("{m:?}"),
        };
        assert_eq!(token("Foo.app", "com.example.Foo"), "foo", "not the beta");
        assert_eq!(token("Foo.app", "org.other.foo"), "other-foo");
        assert_eq!(token("Tool.app", "com.example.pkg"), "pkg");
        // The name alone or the id alone is not enough.
        assert_eq!(token("Foo.app", "com.stranger.foo"), "Nothing");
        assert_eq!(token("Foo 2.app", "com.example.Foo"), "Nothing");
        assert_eq!(token("Bar.app", "com.example.bar"), "Several");
        assert_eq!(c.cask("foo").unwrap().page, "https://foo.example/");
        assert_eq!(c.cask("foo@beta").unwrap().page, "", "only secure pages");
        assert!(parse("[]").is_err() && parse("<html>").is_err());
    }

    #[test]
    fn ids_are_read_from_file_names() {
        for (path, id) in [
            (
                "~/Library/Preferences/com.Foo.Bar.plist",
                Some("com.foo.bar"),
            ),
            ("~/Library/x/com.foo.bar.sfl*", Some("com.foo.bar")),
            ("com.foo.bar", Some("com.foo.bar")),
            ("~/Library/Application Support/Foo", None),
            ("~/.config", None),
            ("/Applications/Foo.app", None),
        ] {
            assert_eq!(id_in(path).as_deref(), id, "{path}");
        }
    }
}
