//! New versions of Owl itself: looking for them, and putting one in place of this copy.
//!
//! Owl is signed ad hoc, so macOS cannot tell who made a build. Every release is therefore signed
//! with a key that only its author holds. The matching public key is built in, and nothing is
//! unpacked or started before that signature, the size and the hash are right.
use crate::env::{self, Env};
use crate::fdops::{self, Spot};
use crate::fsutil::{self, FileId};
use crate::run::{tool, tool_in};
use crate::selfremove::BUNDLE_ID;
use crate::settings::{Settings, storage};
use crate::updates::{compare, fetch, host};
use crate::{hash, identity, sys};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The main branch is what users get.
const FEED: &str = "https://raw.githubusercontent.com/minhtrii31/owl/main/dist/";
const MANIFEST: &str = "update.json";
const IMAGE: &str = "Owl.dmg";
/// The public point in hex. Empty: this build cannot update.
const KEY: &str = include_str!("update-key.txt");
const MAX_SIZE: u64 = 200_000_000;
const STAGE: &str = ".Owl-update-";
/// After a check that failed, for example without a network.
const RETRY: i64 = 3600;

/// How often Owl looks by itself: the setting, its name and the days in between.
pub const EVERY: &[(&str, &str, i64)] = &[
    ("never", "Never", 0),
    ("daily", "Every Day", 1),
    ("weekly", "Every Week", 7),
    ("monthly", "Every Month", 30),
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    pub min_macos: String,
    pub size: u64,
    pub sha256: String,
}

impl Release {
    pub fn newer(&self) -> bool {
        compare(&self.version, VERSION) == Ordering::Greater
    }

    pub fn fits(&self) -> bool {
        sys::host::text("kern.osproductversion")
            .is_some_and(|v| compare(&v, &self.min_macos) != Ordering::Less)
    }
}

/// The release as text, and the signature of exactly that text. One file, so that a server can
/// never hand out one without the other.
#[derive(Deserialize)]
struct Signed {
    release: String,
    signature: String,
}

/// What the copy that takes over has to know.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct After {
    pub version: String,
    /// No window was open, so none should appear.
    pub quiet: bool,
    pub login: bool,
    /// The copy before was signed with a certificate, so macOS still knows Owl.
    pub known: bool,
    /// Until when the copy before kept the Mac awake. 0: until it is switched off.
    pub awake: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// The last check that worked, and the last one that was tried.
    pub checked: i64,
    pub tried: i64,
    /// What the server said last, with its signature. It is verified again whenever it is used.
    found: Option<String>,
    pub skipped: String,
    /// Where an installation keeps its work. Still there only when it was interrupted.
    stage: Option<PathBuf>,
    after: Option<After>,
}

impl State {
    fn file(env: &Env) -> PathBuf {
        env.data.join("update.json")
    }

    pub fn load(env: &Env) -> Self {
        storage::read(&Self::file(env))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn change(env: &Env, f: impl FnOnce(&mut Self)) -> Result<(), String> {
        let mut s = Self::load(env);
        f(&mut s);
        let b = serde_json::to_vec_pretty(&s).map_err(|e| e.to_string())?;
        storage::replace(&Self::file(env), &b).map_err(|e| e.to_string())
    }
}

/// Debug builds can be pointed at a folder and another key, to try the whole way without a server.
fn testing(name: &str) -> Option<String> {
    if cfg!(debug_assertions) {
        std::env::var(name).ok()
    } else {
        None
    }
}

fn feed() -> String {
    testing("OWL_UPDATE_FEED").unwrap_or_else(|| FEED.to_owned())
}

fn key() -> Vec<u8> {
    unhex(testing("OWL_UPDATE_KEY").as_deref().unwrap_or(KEY)).unwrap_or_default()
}

/// The server a check contacts.
pub fn server() -> String {
    host(&feed())
}

/// Whether this build knows whose releases to trust.
pub fn possible() -> bool {
    key().len() == 65
}

/// Whether a check can do anything here. A sandbox has no network.
pub fn usable(env: &Env) -> bool {
    possible() && (env.live || feed().starts_with("file://"))
}

/// Whether what the user allowed in macOS outlasts an update of this copy.
pub fn keeps_access() -> bool {
    env::own_app().is_some_and(|a| sys::codesign::certified(&a))
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim().as_bytes();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    s.chunks(2)
        .map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok())
        .collect()
}

fn read(text: &str, key: &[u8]) -> Result<Release, String> {
    let bad = "The server's answer was not understood";
    let s: Signed = serde_json::from_str(text).map_err(|_| bad)?;
    if !unhex(&s.signature).is_some_and(|sig| sys::sign::valid(key, s.release.as_bytes(), &sig)) {
        return Err("The signature of the new version is not right, so Owl does not use it".into());
    }
    let r: Release = serde_json::from_str(&s.release).map_err(|_| bad)?;
    let version = !r.version.is_empty()
        && r.version.len() < 32
        && r.version.chars().all(|c| c.is_ascii_digit() || c == '.');
    if !version || r.size == 0 || r.size > MAX_SIZE || r.sha256.len() != 64 {
        return Err(bad.into());
    }
    Ok(r)
}

fn get(env: &Env, name: &str) -> Result<String, String> {
    let url = feed() + name;
    match url.strip_prefix("file://") {
        // Only a debug build has such an address.
        Some(p) => std::fs::read_to_string(p).map_err(|e| e.to_string()),
        None => sys::host_call(env, || fetch(&url)),
    }
}

/// Asks the server for the latest version. None: this one is it.
pub fn check(env: &Env) -> Result<Option<Release>, String> {
    if !possible() {
        return Err("This build of Owl cannot update itself".into());
    }
    let now = fsutil::now();
    let r = get(env, MANIFEST).and_then(|t| read(&t, &key()).map(|r| (t, r)));
    State::change(env, |s| {
        s.tried = now;
        if let Ok((t, r)) = &r {
            s.checked = now;
            s.found = r.newer().then(|| t.clone());
        }
    })?;
    r.map(|(_, r)| Some(r).filter(Release::newer))
}

/// The newer version the last check found.
pub fn known(env: &Env) -> Option<Release> {
    let t = State::load(env).found?;
    read(&t, &key()).ok().filter(Release::newer)
}

pub fn skip(env: &Env, version: &str) -> Result<(), String> {
    State::change(env, |s| s.skipped = version.to_owned())
}

/// The next moment at `hour` o'clock, local time, after `t`.
fn next_hour(t: i64, hour: u32) -> i64 {
    // SAFETY: tm is plain data that both calls fill in.
    unsafe {
        let mut m: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut m);
        (m.tm_hour, m.tm_min, m.tm_sec, m.tm_isdst) = (hour.min(23) as i32, 0, 0, -1);
        let (day, today) = (m, libc::mktime(&mut m));
        if today > t {
            return today;
        }
        m = day;
        m.tm_mday += 1;
        libc::mktime(&mut m)
    }
}

/// When Owl looks next. None: only when asked.
pub fn next(s: &Settings, st: &State, now: i64) -> Option<i64> {
    let days = EVERY.iter().find(|e| e.0 == s.update_check)?.2;
    if days == 0 {
        return None;
    }
    // A clock that was wrong before must not put checks off for years.
    let last = if st.checked > now { 0 } else { st.checked };
    let tried = if st.tried > now { 0 } else { st.tried };
    let t = match (s.update_hour, last) {
        (None, _) => last + days * 86_400,
        // Never checked: the first time the hour comes round.
        (Some(h), 0) => next_hour(tried.max(now - 86_400), h),
        (Some(h), _) => next_hour(last + (days - 1) * 86_400, h),
    };
    // The last try failed: not again at once.
    Some(if tried > last {
        t.max(tried + RETRY)
    } else {
        t
    })
}

/// The app that would be replaced, or why it cannot be.
pub fn place(env: &Env) -> Result<PathBuf, String> {
    use std::os::unix::fs::MetadataExt;
    if !env.live {
        return Err(sys::HOST_DISABLED.into());
    }
    let app = env::own_app().ok_or("This works only in the Owl app")?;
    let parent = app.parent().ok_or("This works only in the Owl app")?;
    if env::project_root().is_some() && testing("OWL_UPDATE_FEED").is_none() {
        return Err("This copy was built from its source folder. Build it again there".into());
    }
    if fsutil::read_only(&app) || app.to_string_lossy().contains("/AppTranslocation/") {
        return Err("Drag Owl to the Applications folder first and open it there".into());
    }
    let own = std::fs::symlink_metadata(&app).is_ok_and(|m| m.uid() == env.uid);
    // SAFETY: a plain system call with a valid path.
    let writes =
        fsutil::cstr(parent).is_ok_and(|p| unsafe { libc::access(p.as_ptr(), libc::W_OK) } == 0);
    if !own || !writes {
        return Err(format!(
            "Your account may not change {}. Ask an administrator to install the new version",
            env.pretty(&app)
        ));
    }
    Ok(app)
}

fn folder(env: &Env) -> PathBuf {
    env.data.join("update")
}

fn is_image(p: &Path, r: &Release) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && m.len() == r.size)
        && hash::file(p, Some(MAX_SIZE), &|| false)
            .is_ok_and(|h| hash::hex(&h) == r.sha256.to_ascii_lowercase())
}

/// Whether the new version is here already and complete.
pub fn downloaded(env: &Env, r: &Release) -> bool {
    is_image(&folder(env).join(IMAGE), r)
}

/// Fetches the disk image. It counts only when size and hash are the signed ones.
pub fn download(env: &Env, r: &Release) -> Result<PathBuf, String> {
    let dir = folder(env);
    storage::directory(&dir, true).map_err(|e| e.to_string())?;
    let to = dir.join(IMAGE);
    if is_image(&to, r) {
        return Ok(to);
    }
    let _ = std::fs::remove_file(&to);
    let url = feed() + IMAGE;
    let path = to.to_string_lossy();
    if let Some(p) = url.strip_prefix("file://") {
        std::fs::copy(p, &to).map_err(|e| e.to_string())?;
    } else {
        sys::host_call(env, || {
            let o = tool_in(
                "/usr/bin/curl",
                &[
                    "-q",
                    "--globoff",
                    "--silent",
                    "--show-error",
                    "--fail",
                    "--proto",
                    "=https",
                    "--max-time",
                    "600",
                    "--max-filesize",
                    &r.size.to_string(),
                    "--user-agent",
                    "Owl",
                    "--output",
                    &path,
                    "--",
                    &url,
                ],
                None,
                Duration::from_secs(610),
            );
            if o.ok() { Ok(()) } else { Err(o.reason()) }
        })?;
    }
    if is_image(&to, r) {
        return Ok(to);
    }
    let _ = std::fs::remove_file(&to);
    Err("The download is not the version its author signed. Try again later".into())
}

/// A disk image that is let go of whatever happens.
struct Mounted(PathBuf);

impl Mounted {
    fn new(image: &Path, at: PathBuf) -> Result<Self, String> {
        // Left over from an installation that was interrupted.
        if !fsutil::list(&at).is_empty() {
            let _ = tool(
                "/usr/bin/hdiutil",
                &["detach", "-force", &at.to_string_lossy()],
            );
        }
        std::fs::create_dir_all(&at).map_err(|e| e.to_string())?;
        let o = tool_in(
            "/usr/bin/hdiutil",
            &[
                "attach",
                "-nobrowse",
                "-readonly",
                "-noautoopen",
                "-mountpoint",
                &at.to_string_lossy(),
                &image.to_string_lossy(),
            ],
            None,
            Duration::from_secs(60),
        );
        if o.ok() {
            Ok(Self(at))
        } else {
            Err(o.reason())
        }
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        let at = self.0.to_string_lossy();
        if !tool("/usr/bin/hdiutil", &["detach", &at]).ok() {
            let _ = tool("/usr/bin/hdiutil", &["detach", "-force", &at]);
        }
        let _ = std::fs::remove_dir(&self.0);
    }
}

/// Is this folder one that an installation made next to `app`?
fn is_stage(stage: &Path, app: &Path) -> bool {
    stage.parent().is_some() && stage.parent() == app.parent() && {
        let n = fsutil::name(stage);
        n.strip_prefix(STAGE)
            .is_some_and(|s| s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    }
}

fn erase_stage(stage: &Path, app: &Path) -> Result<(), String> {
    if !is_stage(stage, app) {
        return Err("not a folder of an update".into());
    }
    let Some(id) = FileId::of(stage) else {
        return Ok(());
    };
    let s = Spot::exact(stage).map_err(|e| e.to_string())?;
    if !fdops::sub_dir(&s.dir, &fsutil::name(stage)).is_ok_and(|d| fdops::private(&d)) {
        return Err("not a folder of an update".into());
    }
    fdops::erase_exact(&s, id, &|| false).map_err(|e| e.to_string())
}

/// Is this really Owl, whole, in the version that was promised, and does it start on this Mac?
fn examine(app: &Path, r: &Release) -> Result<(), String> {
    let text = |k: &str| {
        identity::info_plist(app)
            .and_then(|d| d.get(k)?.as_string().map(str::to_owned))
            .unwrap_or_default()
    };
    if text("CFBundleIdentifier") != BUNDLE_ID || text("CFBundleShortVersionString") != r.version {
        return Err("The download holds another app or version".into());
    }
    let o = tool(
        "/usr/bin/codesign",
        &["--verify", "--deep", "--strict", &app.to_string_lossy()],
    );
    if !o.ok() {
        return Err(format!("The new version is damaged: {}", o.reason()));
    }
    let o = tool(
        &app.join("Contents/MacOS/owl").to_string_lossy(),
        &["--version"],
    );
    if !o.ok() || o.out.trim() != format!("owl {}", r.version) {
        return Err("The new version does not start on this Mac".into());
    }
    Ok(())
}

fn swap(a: &Path, b: &Path) -> Result<(), String> {
    let e = |e: std::io::Error| e.to_string();
    let (a, b) = (Spot::exact(a).map_err(e)?, Spot::exact(b).map_err(e)?);
    use std::os::fd::AsRawFd;
    // SAFETY: descriptors and names are alive. Both names change places in one step.
    let r = unsafe {
        libc::renameatx_np(
            a.dir.as_raw_fd(),
            a.name.as_ptr(),
            b.dir.as_raw_fd(),
            b.name.as_ptr(),
            libc::RENAME_SWAP,
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(e(std::io::Error::last_os_error()))
    }
}

/// Puts the new version where this one is. There is an Owl in that place at every moment: either
/// this one, or the new one after it was checked. The caller ends this process soon after.
pub fn install(env: &Env, r: &Release, quiet: bool) -> Result<PathBuf, String> {
    if !r.newer() || !r.fits() {
        return Err(format!("Owl {} is not for this Mac", r.version));
    }
    let app = place(env)?;
    let lock = crate::journal::Lock::take(env)
        .ok_or("Owl is removing or putting back something. Try again when it is done")?;
    tidy(env);
    let image = download(env, r)?;
    // SAFETY: arc4random takes no arguments and returns a random integer.
    let name = format!("{STAGE}{:08x}", unsafe { libc::arc4random() });
    let parent = app.parent().ok_or("This works only in the Owl app")?;
    let stage = parent.join(&name);
    // Written down first, so that an interrupted installation is cleaned up later.
    State::change(env, |s| s.stage = Some(stage.clone()))?;
    let made = (|| {
        let dir = fdops::open_dir(parent).map_err(|e| e.to_string())?;
        fdops::new_dir(&dir, &name, 0o700).map_err(|e| e.to_string())?;
        let new = stage.join("Owl.app");
        {
            let m = Mounted::new(&image, folder(env).join("image"))?;
            let o = tool_in(
                "/usr/bin/ditto",
                &[
                    "--noqtn",
                    &m.0.join("Owl.app").to_string_lossy(),
                    &new.to_string_lossy(),
                ],
                None,
                Duration::from_secs(120),
            );
            if !o.ok() {
                return Err(o.reason());
            }
        }
        examine(&new, r)?;
        let login = sys::loginitem_self::enabled(env);
        State::change(env, |s| {
            s.after = Some(After {
                version: r.version.clone(),
                quiet,
                login,
                known: keeps_access(),
                awake: None,
            });
        })?;
        swap(&new, &app)
    })();
    if made.is_err() {
        let _ = State::change(env, |s| s.after = None);
    }
    // Now the old version lies in there, or what was made so far.
    tidy(env);
    if made.is_ok() {
        let _ = std::fs::remove_file(&image);
    }
    drop(lock);
    made.map(|()| app)
}

/// Clears away what an installation left behind.
fn tidy(env: &Env) {
    let Some(stage) = State::load(env).stage else {
        return;
    };
    if env::own_app().is_some_and(|a| erase_stage(&stage, &a).is_ok()) {
        let _ = State::change(env, |s| s.stage = None);
    }
}

/// Called once when the app starts. Says what an update has just changed, if this is the new copy.
pub fn arrived(env: &Env) -> Option<After> {
    let s = State::load(env);
    if s.stage.is_some()
        && let Some(_lock) = crate::journal::Lock::take(env)
    {
        tidy(env);
    }
    let a = s.after?;
    let _ = State::change(env, |s| {
        s.after = None;
        s.found = None;
    });
    if a.version != VERSION {
        return None;
    }
    if a.login && !sys::loginitem_self::enabled(env) {
        let _ = sys::loginitem_self::set(env, true);
    }
    Some(a)
}

/// The new version, which opens next, goes on keeping the Mac awake.
pub fn stay_awake(env: &Env, until: i64) {
    let _ = State::change(env, |s| {
        if let Some(a) = &mut s.after {
            a.awake = Some(until);
        }
    });
}

/// Opens `app` as soon as this process has ended.
pub fn reopen(app: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    const WAIT: &str = "n=0; while /bin/kill -0 \"$1\" 2>/dev/null && [ $n -lt 300 ]; do \
                        /bin/sleep 0.1; n=$((n+1)); done; exec /usr/bin/open \"$2\"";
    Command::new("/bin/sh")
        .args(["-c", WAIT, "owl", &std::process::id().to_string()])
        .arg(app)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fx::Fx;

    /// A key pair made for these tests alone. The signature is by openssl over RELEASE.
    const TEST_KEY: &str = "04a90fd32aafaed2e321dc99fb84dbc3129129a361415e3156d06b6451967d5eebc86dcf608e564e748b71a9cf5f53b5f190ddb4edb67916a08f34fcfed48f3a8e";
    const RELEASE: &str = r#"{"version":"99.1.0","min_macos":"27.0","size":5,"sha256":"2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"}"#;
    const SIGNATURE: &str = "30440220417606f96e03249a050569235a47b44ea394e77a0a553c503744f50a43cb64c5022040fe47284a211da3e01fe4bbf60e5d3a43096ed8bb2ac7ff0b5925068c92e1a5";

    fn signed(release: &str, signature: &str) -> String {
        serde_json::json!({"release": release, "signature": signature}).to_string()
    }

    #[test]
    fn only_what_the_author_signed_counts() {
        let key = unhex(TEST_KEY).unwrap();
        let r = read(&signed(RELEASE, SIGNATURE), &key).unwrap();
        assert_eq!((r.version.as_str(), r.size), ("99.1.0", 5));
        assert!(r.newer() && r.fits());

        let mut other = key.clone();
        other[40] ^= 1;
        let cut = &SIGNATURE[..SIGNATURE.len() - 2];
        for (text, key) in [
            (signed(&RELEASE.replace("99.1", "99.2"), SIGNATURE), &key),
            (signed(&format!("{RELEASE} "), SIGNATURE), &key),
            (signed(RELEASE, cut), &key),
            (signed(RELEASE, ""), &key),
            (signed(RELEASE, "zz"), &key),
            (signed(RELEASE, SIGNATURE), &other),
            (signed(RELEASE, SIGNATURE), &Vec::new()),
            (RELEASE.to_owned(), &key),
            (String::new(), &key),
        ] {
            assert!(read(&text, key).is_err(), "{text}");
        }
    }

    #[test]
    fn the_new_version_goes_on_keeping_the_mac_awake() {
        let fx = Fx::new();
        stay_awake(&fx.env, 50);
        assert_eq!(arrived(&fx.env), None, "nothing was installed");
        for until in [None, Some(0), Some(50)] {
            State::change(&fx.env, |s| {
                s.after = Some(After {
                    version: VERSION.into(),
                    ..Default::default()
                });
            })
            .unwrap();
            if let Some(u) = until {
                stay_awake(&fx.env, u);
            }
            assert_eq!(arrived(&fx.env).unwrap().awake, until);
            assert_eq!(arrived(&fx.env), None, "only once");
        }
    }

    #[test]
    fn the_built_in_key_is_a_key_or_missing() {
        let k = KEY.trim();
        assert!(k.is_empty() || unhex(k).is_some_and(|k| k.len() == 65 && k[0] == 4));
    }

    #[test]
    fn a_download_counts_only_with_the_signed_size_and_hash() {
        let f = Fx::new();
        let r: Release = serde_json::from_str(RELEASE).unwrap();
        assert!(!downloaded(&f.env, &r));
        std::fs::create_dir_all(folder(&f.env)).unwrap();
        let p = folder(&f.env).join(IMAGE);
        for (bytes, ok) in [("hello", true), ("hellp", false), ("hello ", false)] {
            std::fs::write(&p, bytes).unwrap();
            assert_eq!(downloaded(&f.env, &r), ok, "{bytes}");
        }
        // A sandbox has no network and no app to replace.
        assert!(download(&f.env, &r).is_err());
        assert!(!p.exists());
        assert!(install(&f.env, &r, false).is_err());
    }

    fn at(day: i32, hour: i32, min: i32) -> i64 {
        // SAFETY: plain data.
        unsafe {
            let mut m: libc::tm = std::mem::zeroed();
            (m.tm_year, m.tm_mon, m.tm_mday) = (126, 5, day);
            (m.tm_hour, m.tm_min, m.tm_isdst) = (hour, min, -1);
            libc::mktime(&mut m)
        }
    }

    #[test]
    fn looks_when_it_was_told_to() {
        let set = |every: &str, hour| Settings {
            update_check: every.into(),
            update_hour: hour,
            ..Settings::default()
        };
        let was = |checked, tried| State {
            checked,
            tried,
            ..State::default()
        };
        let now = at(10, 12, 0);
        let last = at(9, 14, 30);
        // Nothing before the user has chosen.
        for s in ["", "never", "nonsense"] {
            assert_eq!(next(&set(s, None), &was(0, 0), now), None, "{s}");
        }
        assert!(next(&set("weekly", None), &was(0, 0), now).unwrap() <= now);
        assert_eq!(
            next(&set("weekly", None), &was(last, last), now),
            Some(last + 7 * 86_400)
        );
        for (every, hour, due) in [
            ("daily", 9, at(10, 9, 0)),
            ("daily", 20, at(9, 20, 0)),
            ("weekly", 9, at(16, 9, 0)),
            ("weekly", 20, at(15, 20, 0)),
        ] {
            let n = next(&set(every, Some(hour)), &was(last, last), now);
            assert_eq!(n, Some(due), "{every} {hour}");
        }
        // Never checked, at an hour that is still to come, or has just passed.
        assert_eq!(
            next(&set("daily", Some(20)), &was(0, 0), at(10, 21, 0)),
            Some(at(10, 20, 0))
        );
        // It failed: again in an hour, not at once.
        assert_eq!(
            next(&set("daily", Some(9)), &was(last, now), now),
            Some(now + RETRY)
        );
        // The clock was ahead.
        assert!(next(&set("daily", None), &was(now + 9_999_999, 0), now).unwrap() <= now);
    }

    #[test]
    fn clears_away_only_its_own_folder() {
        let f = Fx::new();
        let app = f.env.s("Applications/Owl.app");
        std::fs::create_dir_all(&app).unwrap();
        let dir = fdops::open_dir(app.parent().unwrap()).unwrap();
        let stage = f.env.s("Applications/.Owl-update-0badcafe");
        fdops::new_dir(&dir, ".Owl-update-0badcafe", 0o700).unwrap();
        std::fs::write(stage.join("part"), "x").unwrap();
        erase_stage(&stage, &app).unwrap();
        assert!(!stage.exists());
        erase_stage(&stage, &app).unwrap();
        for other in [
            f.env.s("Applications/Other.app"),
            f.env.s("Applications/.Owl-update-x"),
            f.env.h(".Owl-update-0badcafe"),
        ] {
            std::fs::create_dir_all(&other).unwrap();
            assert!(erase_stage(&other, &app).is_err());
            assert!(other.exists());
        }
        // The right name, but open to others, so it was not made by Owl.
        std::fs::create_dir(&stage).unwrap();
        assert!(erase_stage(&stage, &app).is_err() && stage.exists());
        assert!(app.exists());
    }
}
