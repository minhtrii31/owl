//! Keep Awake: the Mac does not go to sleep by itself for a while.
//! Closing the lid still puts it to sleep, which only an administrator could change.
use crate::reports;
use crate::sys::awake::Hold;
use crate::sys::battery::Battery;
use crate::sys::{proc, usage};
use std::path::Path;

/// How long, in minutes. 0: until it is switched off.
pub const TIMES: &[(u32, &str)] = &[
    (30, "30 Minutes"),
    (60, "1 Hour"),
    (120, "2 Hours"),
    (0, "Until Switched Off"),
];

/// Below which charge the Mac may sleep again.
pub const LIMITS: &[(u32, &str)] = &[
    (0, "Never"),
    (10, "10%"),
    (20, "20%"),
    (30, "30%"),
    (50, "50%"),
];

struct On {
    _hold: Hold,
    until: Option<i64>,
}

#[derive(Default)]
pub struct Awake(Option<On>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    Time,
    Battery,
}

/// Is there too little charge to keep the Mac awake?
pub fn too_low(b: Option<&Battery>, limit: u32) -> bool {
    b.is_some_and(|b| !b.plugged && b.percent < i64::from(limit))
}

impl Awake {
    /// Starts, or starts anew with other wishes. False: macOS refused.
    pub fn start(&mut self, until: Option<i64>, display: bool, now: i64) -> bool {
        let secs = until.map(|u| (u - now).max(1) as u64);
        self.0 = Hold::new(display, secs).map(|h| On { _hold: h, until });
        self.0.is_some()
    }

    pub fn stop(&mut self) {
        self.0 = None;
    }

    /// The end, or None inside when there is none. None: it is off.
    pub fn until(&self) -> Option<Option<i64>> {
        self.0.as_ref().map(|o| o.until)
    }

    /// Ends it when it is time, and says why.
    pub fn check(&mut self, now: i64, b: Option<&Battery>, limit: u32) -> Option<Ended> {
        let until = self.until()?;
        let why = if until.is_some_and(|u| now >= u) {
            Ended::Time
        } else if too_low(b, limit) {
            Ended::Battery
        } else {
            return None;
        };
        self.stop();
        Some(why)
    }
}

/// "42m", "1h", "1h 5m". The last minute counts as one.
pub fn left(until: i64, now: i64) -> String {
    let m = ((until - now).max(1) + 59) / 60;
    if m < 60 {
        format!("{m}m")
    } else if m % 60 == 0 {
        format!("{}h", m / 60)
    } else {
        format!("{}h {}m", m / 60, m % 60)
    }
}

/// Who else keeps the Mac awake now: apps, and tools that are not part of macOS.
pub fn others() -> Vec<String> {
    let mut v: Vec<String> = usage::assertion_pids()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| *p != std::process::id() as i32)
        .filter_map(proc::path)
        .filter_map(|p| name(&p))
        .collect();
    v.sort_by_key(|n| n.to_lowercase());
    v.dedup();
    v
}

fn name(p: &Path) -> Option<String> {
    let app = p
        .ancestors()
        .filter(|a| crate::safety::is_app(a))
        .last()
        .filter(|a| !reports::is_apple(a) || a.starts_with("/System/Applications"));
    // Someone typed this one.
    let tool = !reports::is_apple(p) || p.ends_with("caffeinate");
    match app {
        Some(a) => a.file_stem().map(|s| s.to_string_lossy().into_owned()),
        None => tool.then(|| crate::fsutil::name(p)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn battery(percent: i64, plugged: bool) -> Battery {
        Battery {
            percent,
            plugged,
            ..Default::default()
        }
    }

    fn mine() -> bool {
        usage::assertion_pids()
            .unwrap()
            .contains(&(std::process::id() as i32))
    }

    #[test]
    fn it_ends_with_the_time_the_charge_or_the_button() {
        let mut a = Awake::default();
        assert!(!mine());
        assert_eq!(a.check(0, None, 20), None);
        for display in [false, true] {
            assert!(a.start(Some(100), display, 40));
            assert!(mine(), "macOS knows");
            // Plugged in, the charge does not matter; at the limit it is still enough.
            assert_eq!(a.check(99, Some(&battery(5, true)), 20), None);
            assert_eq!(a.check(99, Some(&battery(20, false)), 20), None);
            assert_eq!(a.check(99, Some(&battery(5, false)), 0), None, "never");
            assert!(mine());
            assert_eq!(
                a.check(99, Some(&battery(19, false)), 20),
                Some(Ended::Battery)
            );
            assert!(!mine() && a.until().is_none());
        }
        assert!(a.start(Some(100), true, 40));
        assert_eq!(a.check(100, None, 20), Some(Ended::Time));
        assert!(!mine());
        assert!(a.start(None, true, 40));
        assert_eq!(a.until(), Some(None));
        assert_eq!(a.check(i64::MAX, None, 20), None);
        a.stop();
        assert!(!mine());
        // macOS ends it on its own if Owl hangs.
        assert!(a.start(Some(1), true, 0));
        std::thread::sleep(std::time::Duration::from_millis(1600));
        assert!(!mine());
    }

    #[test]
    fn the_last_minute_counts() {
        for (secs, t) in [
            (1, "1m"),
            (60, "1m"),
            (61, "2m"),
            (3600, "1h"),
            (7200, "2h"),
        ] {
            assert_eq!(left(secs, 0), t);
        }
    }

    #[test]
    fn parts_of_macos_are_no_news() {
        let n = |p: &str| name(Path::new(p));
        assert_eq!(n("/usr/libexec/powerd"), None);
        assert_eq!(n("/System/Library/CoreServices/Finder.app/x"), None);
        assert_eq!(n("/usr/bin/caffeinate"), Some("caffeinate".into()));
        assert_eq!(
            n("/Applications/Lumen Player.app/Contents/MacOS/x"),
            Some("Lumen Player".into())
        );
    }
}
