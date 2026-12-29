//! User settings, a small JSON file in the data folder.
use crate::env::Env;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::path::PathBuf;

pub(crate) mod storage;

pub const MENU_ITEMS: &[(&str, &str)] = &[
    ("owl", "Owl"),
    ("cpu", "CPU"),
    ("gpu", "GPU"),
    ("memory", "Memory"),
    ("disk", "Disk"),
    ("network", "Network"),
    ("temperature", "Temperature"),
    ("battery", "Battery"),
    ("battery_time", "Battery time left"),
    ("power", "Power"),
    ("fan", "Fan"),
    ("gpu_temperature", "GPU temperature"),
    ("battery_temperature", "Battery temperature"),
    ("disk_activity", "Reading and writing"),
    ("accessories", "Accessory battery"),
    ("devices", "Connected devices"),
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Alert {
    pub on: bool,
    pub limit: f64,
}

/// Its key, what the switch says, the unit and the limit at first. Without a unit there is no limit.
pub const ALERTS: &[(&str, &str, &str, f64)] = &[
    ("cpu", "CPU use stays above", "%", 90.0),
    ("memory", "Memory use rises above", "%", 90.0),
    ("pressure", "macOS runs short of memory", "", 0.0),
    ("disk", "Free disk space falls below", "GB", 10.0),
    ("temperature", "CPU temperature rises above", "°C", 95.0),
    ("battery", "Battery falls below", "%", 15.0),
    ("battery_hot", "Battery temperature rises above", "°C", 45.0),
];

/// Which groups of a panel are shown, and in which order. What is not named keeps the place Owl
/// gives it, so a group that comes with a later version is not lost.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    pub order: Vec<String>,
    pub hidden: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub exclusions: Vec<PathBuf>,
    /// "owl" and the readings chosen for the menu bar. Empty: Owl is not there at all.
    pub menu_items: Vec<String>,
    /// Every reading is an item of its own, instead of all together in one.
    pub menu_split: bool,
    /// How a figure stands there: "symbols", "names", "plain" or "levels".
    pub menu_style: String,
    /// Figures have colours. Otherwise they have that of the menu bar, whatever they say.
    pub menu_colors: bool,
    /// The temperatures of CPU and GPU stand beside their use.
    pub menu_beside: bool,
    pub alerts: BTreeMap<String, Alert>,
    /// "system", "light" or "dark".
    pub appearance: String,
    /// "system", "en" or "vi".
    pub language: String,
    pub trace: bool,
    /// Seconds between samples while the window is closed.
    pub background_interval: u32,
    pub welcomed: bool,
    /// How often Owl looks for a new version of itself, a key of `selfupdate::EVERY`.
    /// Empty: the user has not been asked yet, so it does not.
    pub update_check: String,
    /// "never", "daily" or "weekly": cleaning without being asked.
    pub clean_every: String,
    /// The hour from which it may look on a day it is due. None: at any time.
    pub update_hour: Option<u32>,
    /// Install a new version without asking.
    pub update_install: bool,
    /// Updates of other apps that are not wanted, by bundle id: one version, or `ALWAYS`.
    pub skipped_updates: BTreeMap<String, String>,
    /// Record per-app resource usage locally on this Mac.
    #[serde(default = "default_true")]
    pub usage_tracking: bool,
    /// Days of daily usage summaries to keep (clamped to 1..=365).
    #[serde(default = "default_usage_days")]
    pub usage_days: u32,
    /// Keep the Touch Bar at a fixed brightness.
    pub touch_bar: bool,
    /// Percent; the bar is off at 0.
    pub touch_bar_level: u32,
    /// Seconds without input until it goes dark.
    pub touch_bar_off_after: u32,
    /// A key of `guard::Effect`.
    pub touch_bar_effect: String,
    /// Why Owl switched the fixed brightness off by itself: a key of `guardian::WHY`, or empty.
    pub touch_bar_stopped: String,
    /// What the user changed about the panels of the menu bar.
    pub panels: BTreeMap<String, Layout>,
    /// Minutes the Mac was last kept awake for. 0: until switched off.
    pub awake_minutes: u32,
    /// Keep the display on as well.
    pub awake_display: bool,
    /// On battery, let the Mac sleep again below this charge. 0: never.
    pub awake_battery: u32,
}

fn default_true() -> bool {
    true
}

fn default_usage_days() -> u32 {
    30
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            exclusions: Vec::new(),
            menu_items: vec!["owl".into()],
            menu_split: false,
            menu_style: "symbols".into(),
            menu_colors: false,
            menu_beside: false,
            alerts: ALERTS
                .iter()
                .map(|(k, _, _, l)| {
                    (
                        (*k).to_owned(),
                        Alert {
                            on: false,
                            limit: *l,
                        },
                    )
                })
                .collect(),
            appearance: "system".into(),
            language: "system".into(),
            trace: false,
            background_interval: 3,
            welcomed: false,
            update_check: String::new(),
            clean_every: "never".into(),
            update_hour: None,
            update_install: false,
            skipped_updates: BTreeMap::new(),
            usage_tracking: true,
            usage_days: default_usage_days(),
            touch_bar: false,
            touch_bar_level: 60,
            touch_bar_off_after: 50,
            touch_bar_effect: "soft".into(),
            touch_bar_stopped: String::new(),
            panels: BTreeMap::new(),
            awake_minutes: 60,
            awake_display: true,
            awake_battery: 20,
        }
    }
}

impl Settings {
    pub fn touch_bar_wish(&self) -> crate::guard::Wish {
        crate::guard::Wish {
            on: self.touch_bar,
            level: self.touch_bar_level.min(100),
            off_after: self.touch_bar_off_after,
            effect: crate::guard::Effect::of(&self.touch_bar_effect),
        }
    }

    pub fn lock(env: &Env) -> Result<File, String> {
        let dir = storage::directory(&env.data, true).map_err(|e| e.to_string())?;
        dir.lock().map_err(|e| e.to_string())?;
        Ok(dir)
    }

    fn read_from(dir: &File) -> Result<Self, String> {
        let bytes = match storage::read_in(dir, c"settings.json") {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return match storage::read_in(dir, c".settings-initialized") {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
                    _ => {
                        Err("Owl settings are missing. Restore settings.json and try again".into())
                    }
                };
            }
            Err(e) => return Err(format!("Cannot read Owl settings: {e}")),
        };
        Self::parse(&bytes)
    }

    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let invalid = "Owl settings are damaged. Restore settings.json and try again";
        let mut parsed: Self = serde_json::from_slice(bytes).map_err(|_| invalid)?;
        if serde_json::from_slice::<serde_json::Value>(bytes)
            .map_err(|_| invalid)?
            .get("exclusions")
            .is_none()
            || parsed.exclusions.iter().any(|p| {
                !p.is_absolute()
                    || p.components().any(|c| c == std::path::Component::ParentDir)
                    || p.as_os_str().as_encoded_bytes().contains(&0)
            })
        {
            return Err(invalid.into());
        }
        // Alerts that came with a later version than the one that saved this.
        for (k, a) in Self::default().alerts {
            parsed.alerts.entry(k).or_insert(a);
        }
        Ok(parsed)
    }

    pub fn load_checked(env: &Env) -> Result<Self, String> {
        match storage::directory(&env.data, false) {
            Ok(dir) => Self::read_from(&dir),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("Cannot read Owl settings: {e}")),
        }
    }

    /// Is there work for Owl while nothing of it is shown?
    pub fn works_unseen(&self) -> bool {
        self.trace || self.clean_every != "never" || self.alerts.values().any(|a| a.on)
    }

    /// Display preferences can fall back to defaults, removal must stay blocked.
    pub fn load(env: &Env) -> Self {
        Self::load_checked(env).unwrap_or_else(|_| Self {
            exclusions: vec![PathBuf::from("/")],
            ..Self::default()
        })
    }

    /// Hold the same lock as execution throughout the entire read-modify-write cycle.
    pub fn update(env: &Env, f: impl FnOnce(&mut Self)) -> Result<Self, String> {
        let dir = Self::lock(env)?;
        let before = Self::read_from(&dir)?;
        let mut s = before.clone();
        f(&mut s);
        let b = serde_json::to_vec_pretty(&s).map_err(|e| e.to_string())?;
        Self::parse(&b)?;
        if Self::read_from(&dir)? != before {
            return Err(crate::fdops::CHANGED.into());
        }
        // Publish the marker first so an interrupted first save cannot silently
        // forget that exclusions may already have been configured.
        match storage::read_in(&dir, c".settings-initialized") {
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                storage::replace_in(&dir, c".settings-initialized", b"1")
                    .map_err(|e| e.to_string())?
            }
            Err(e) => return Err(e.to_string()),
        }
        storage::replace_in(&dir, c"settings.json", &b).map_err(|e| e.to_string())?;
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fx::Fx;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn alerts_of_a_later_version_are_added_and_off() {
        let old = br#"{"exclusions":[],"alerts":{"cpu":{"on":true,"limit":70.0}}}"#;
        let s = Settings::parse(old).unwrap();
        assert_eq!(s.alerts.len(), ALERTS.len());
        assert!(s.alerts["cpu"].on && s.alerts["cpu"].limit == 70.0);
        assert!(!s.alerts["battery_hot"].on && s.alerts["battery_hot"].limit == 45.0);
    }

    #[test]
    fn damaged_or_missing_settings_never_reset_exclusions() {
        let f = Fx::new();
        let path = f.env.data.join("settings.json");
        let keep = f.h("Documents/keep");
        Settings::update(&f.env, |s| s.exclusions.push(keep.clone())).unwrap();
        let valid = fs::read(&path).unwrap();
        for bytes in [b"{".as_slice(), b"{}", br#"{"exclusions":["relative"]}"#] {
            fs::write(&path, bytes).unwrap();
            assert!(Settings::update(&f.env, |s| s.trace = true).is_err());
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert_eq!(Settings::load(&f.env).exclusions, [PathBuf::from("/")]);
        }
        fs::write(&path, &valid).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o0)).unwrap();
        assert!(Settings::update(&f.env, |s| s.trace = true).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), valid);
        fs::remove_file(&path).unwrap();
        assert!(Settings::update(&f.env, |s| s.trace = true).is_err());
        assert!(!path.exists());
        assert_eq!(fs::read(keep).unwrap(), b"data");
    }

    #[test]
    fn concurrent_settings_keep_both_changes() {
        let f = Fx::new();
        let (ready, receive) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let (done, second) = mpsc::channel();
        std::thread::scope(|scope| {
            let env = &f.env;
            scope.spawn(move || {
                Settings::update(env, |s| {
                    s.exclusions.push(env.h("keep"));
                    ready.send(()).unwrap();
                    wait.recv().unwrap();
                })
                .unwrap();
            });
            receive.recv().unwrap();
            scope.spawn(move || {
                Settings::update(env, |s| s.trace = true).unwrap();
                done.send(()).unwrap();
            });
            let blocked = second.recv_timeout(Duration::from_millis(100)).is_err();
            release.send(()).unwrap();
            assert!(blocked);
        });
        let saved = Settings::load(&f.env);
        assert!(saved.trace);
        assert_eq!(saved.exclusions, [f.env.h("keep")]);
    }

    #[test]
    fn settings_never_write_through_links() {
        for hard in [false, true] {
            let f = Fx::new();
            let victim = f.h("Documents/keep");
            fs::create_dir(&f.env.data).unwrap();
            let link = f.env.data.join("settings.tmp");
            if hard {
                fs::hard_link(&victim, &link).unwrap()
            } else {
                symlink(&victim, &link).unwrap()
            };
            Settings::update(&f.env, |s| s.trace = true).unwrap();
            assert_eq!(fs::read(&victim).unwrap(), b"data");
            assert_eq!(fs::read(link).unwrap(), b"data");
            let path = f.env.data.join("settings.json");
            assert_eq!(fs::symlink_metadata(&path).unwrap().mode() & 0o777, 0o600);
            fs::remove_file(&path).unwrap();
            symlink(&victim, &path).unwrap();
            assert!(Settings::update(&f.env, |s| s.trace = false).is_err());
            assert_eq!(fs::read(&victim).unwrap(), b"data");
        }
        let f = Fx::new();
        symlink(&f.env.home, &f.env.data).unwrap();
        assert!(Settings::update(&f.env, |s| s.trace = true).is_err());
        assert!(!f.env.h("settings.json").exists());
    }
    #[test]
    fn failed_writes_preserve_previous_settings() {
        let f = Fx::new();
        let target = f.env.data.join("settings.json");
        let mark = f.env.data.join(".settings-initialized");
        Settings::update(&f.env, |s| s.exclusions.push(f.env.h("keep"))).unwrap();
        let previous = fs::read(&target).unwrap();
        fs::set_permissions(&f.env.data, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(Settings::update(&f.env, |s| s.trace = true).is_err());
        fs::set_permissions(&f.env.data, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(fs::read(&target).unwrap(), previous);

        let keep = f.h("Documents/unrelated");
        fs::remove_file(&mark).unwrap();
        symlink(&keep, &mark).unwrap();
        assert!(Settings::update(&f.env, |s| s.exclusions.clear()).is_err());
        assert_eq!(fs::read(&keep).unwrap(), b"data");
        assert_eq!(fs::read(&target).unwrap(), previous);
    }

    #[test]
    fn changed_settings_while_writing_are_not_overwritten() {
        let f = Fx::new();
        let target = f.env.data.join("settings.json");
        Settings::update(&f.env, |s| s.exclusions.push(f.env.h("keep"))).unwrap();
        let result = Settings::update(&f.env, |s| {
            fs::write(&target, b"{").unwrap();
            s.exclusions.clear();
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&target).unwrap(), b"{");
    }

    #[test]
    fn usage_tracking_defaults_on_and_stays_off_once_disabled() {
        let f = Fx::new();
        // New install with no settings file.
        let fresh = Settings::load_checked(&f.env).unwrap();
        assert!(fresh.usage_tracking);
        assert_eq!(fresh.usage_days, 30);

        // Existing settings file from an older version without the field.
        fs::create_dir_all(&f.env.data).unwrap();
        fs::write(
            f.env.data.join("settings.json"),
            br#"{"exclusions":[],"trace":false}"#,
        )
        .unwrap();
        fs::write(f.env.data.join(".settings-initialized"), b"1").unwrap();
        let upgraded = Settings::load_checked(&f.env).unwrap();
        assert!(upgraded.usage_tracking);
        assert_eq!(upgraded.usage_days, 30);
        assert_eq!(
            upgraded.touch_bar_wish(),
            crate::guard::Wish {
                on: false,
                level: 60,
                off_after: 50,
                effect: crate::guard::Effect::Soft
            }
        );

        // Once switched off, it remains off across reloads and updates to other fields.
        Settings::update(&f.env, |s| s.usage_tracking = false).unwrap();
        Settings::update(&f.env, |s| s.trace = true).unwrap();
        let saved = Settings::load_checked(&f.env).unwrap();
        assert!(!saved.usage_tracking);
        assert!(saved.trace);
    }
}
