//! Cleaning at set times. Nobody looks at the list then, so only what Clean selects by itself is
//! taken, and all of it can be put back.
use crate::clean::{self, Group};
use crate::env::Env;
use crate::fsutil::{self, Ctl};
use crate::item::Item;
use crate::journal::{Lock, Mode};
use crate::ops::{self, Report};
use crate::safety::Scope;
use crate::settings::{Settings, storage};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Its key, its name and the days between two times.
pub const EVERY: &[(&str, &str, i64)] = &[
    ("never", "Never", 0),
    ("daily", "Every Day", 1),
    ("weekly", "Every Week", 7),
];

const DAY: i64 = 86_400;
/// After a time that did not work.
const RETRY: i64 = 3600;

/// What the last time took. The files themselves are in History.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Last {
    pub at: i64,
    pub items: usize,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// The choice that `since` belongs to.
    every: String,
    /// The last time, or when it was switched on: the first time comes a whole day or week later.
    since: i64,
    tried: i64,
    pub last: Option<Last>,
}

impl State {
    fn file(env: &Env) -> PathBuf {
        env.data.join("schedule.json")
    }

    pub fn load(env: &Env) -> Self {
        storage::read(&Self::file(env))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self, env: &Env) -> Result<(), String> {
        let b = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        storage::replace(&Self::file(env), &b).map_err(|e| e.to_string())
    }

    /// Does the time count from another choice, or from a clock that was wrong?
    fn stale(&self, s: &Settings, now: i64) -> bool {
        self.every != s.clean_every || self.since > now
    }
}

/// When it is time next. None: never.
pub fn next(s: &Settings, st: &State, now: i64) -> Option<i64> {
    let days = EVERY.iter().find(|e| e.0 == s.clean_every)?.2;
    if days == 0 {
        return None;
    }
    if st.stale(s, now) {
        return Some(now + days * DAY);
    }
    let t = st.since + days * DAY;
    Some(if st.tried > st.since && st.tried <= now {
        t.max(st.tried + RETRY)
    } else {
        t
    })
}

/// Is it time now? Starts to count when the choice is new.
pub fn due(env: &Env, now: i64) -> bool {
    let (s, st) = (Settings::load(env), State::load(env));
    let t = next(&s, &st, now);
    // Switching it off is noted too, or it would clean at once when it is switched on again.
    if st.stale(&s, now) && (t.is_some() || !st.every.is_empty()) {
        let st = State {
            every: s.clean_every,
            since: now,
            tried: 0,
            ..st
        };
        // Without a time to count from it is never due.
        let _ = st.save(env);
        return false;
    }
    t.is_some_and(|t| t <= now)
}

/// What may go without a look at it.
fn certain(groups: Vec<Group>) -> Vec<Item> {
    groups
        .into_iter()
        .filter(|g| !g.review && !g.erase_only)
        .flat_map(|g| g.items)
        .filter(|i| {
            i.active()
                && i.scope == Scope::Clean
                && !(i.document || i.by_hand || i.root || i.unread)
        })
        .collect()
}

/// Cleans if it is time. None: it was not, or something is in the way and it is tried again later.
pub fn run(env: &Env, ctl: &Ctl) -> Option<Report> {
    let now = fsutil::now();
    if !due(env, now) {
        return None;
    }
    let mut st = State::load(env);
    st.tried = now;
    // What cannot be noted would be done again and again.
    st.save(env).ok()?;
    // Something else is being removed or put back.
    drop(Lock::take(env)?);
    let items = certain(clean::scan(env, ctl));
    // The choice may have changed while Owl was looking.
    if ctl.stopped() || Settings::load(env).clean_every != st.every {
        return None;
    }
    let r = if items.is_empty() {
        Report::default()
    } else {
        ops::remove_items(
            env,
            "Scheduled cleaning",
            "clean",
            &items,
            Mode::Recoverable,
            ctl,
        )
    };
    st.since = now;
    st.last = Some(Last {
        at: now,
        items: r.done,
        bytes: r.bytes,
    });
    let _ = st.save(env);
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fx::Fx;

    fn every(v: &str) -> Settings {
        Settings {
            clean_every: v.into(),
            ..Default::default()
        }
    }

    #[test]
    fn the_first_time_comes_a_whole_day_or_week_later() {
        let now = 1_000_000_000;
        let st = |since: i64, tried: i64| State {
            every: "weekly".into(),
            since,
            tried,
            last: None,
        };
        assert_eq!(next(&Settings::default(), &State::default(), now), None);
        assert_eq!(next(&every("hourly"), &State::default(), now), None);
        let week = every("weekly");
        // New, changed, or a clock that was wrong before.
        for s in [State::default(), st(now + 5, 0)] {
            assert_eq!(next(&week, &s, now), Some(now + 7 * DAY));
        }
        assert_eq!(next(&every("daily"), &st(1, 0), now), Some(now + DAY));
        assert_eq!(next(&week, &st(now - DAY, 0), now), Some(now + 6 * DAY));
        // Owl was not open for long: at once, but not every minute when that fails.
        assert!(next(&week, &st(now - 30 * DAY, 0), now).unwrap() < now);
        let failed = st(now - 30 * DAY, now - 60);
        assert_eq!(next(&week, &failed, now), Some(now - 60 + RETRY));
    }

    #[test]
    fn only_what_clean_selects_goes_and_it_comes_back() {
        let f = Fx::new();
        let env = &f.env;
        let big = "x".repeat(20_000);
        let cache = f.file(env.h("Library/Caches/com.acme.Foo/c"), &big);
        let log = f.file(env.h("Library/Logs/Foo/foo.log"), &big);
        let stays = [
            // Lists that are for the user to look through.
            f.file(env.h("Library/Caches/ms-playwright/c"), &big),
            f.file(env.h("Library/Caches/pypoetry/virtualenvs/a/x"), &big),
            f.file(env.h("Library/Preferences/com.acme.bad.plist"), "broken"),
            f.file(
                env.h("Library/Application Support/MobileSync/Backup/1/Manifest.db"),
                &big,
            ),
            f.file(env.h("Library/Application Support/Gone/data"), &big),
            f.file(env.h("Downloads/Foo.dmg"), &big),
            f.file(env.h(".Trash/old/x"), &big),
            f.file(env.s("Library/Caches/com.acme.All/c"), &big),
            // The user's own work, wherever it lies.
            f.file(env.h("Library/Caches/Work/repo/.git/HEAD"), &big),
            f.file(env.h("Library/Caches/Mine/a.kdbx"), &big),
            f.file(env.h("Documents/a.txt"), &big),
            // What the user told Owl to leave alone.
            f.file(env.h("Library/Caches/com.acme.Kept/c"), &big),
        ];
        let choose = |v: &str| {
            Settings::update(env, |s| {
                s.clean_every = v.into();
                s.exclusions = vec![env.h("Library/Caches/com.acme.Kept")];
            })
            .unwrap();
        };
        let ctl = Ctl::default();
        let long_ago = || {
            let mut s = State::load(env);
            s.since = fsutil::now() - 8 * DAY;
            s.tried = 0;
            s.save(env).unwrap();
        };
        // Off, and just switched on: nothing happens.
        assert!(run(env, &ctl).is_none());
        choose("weekly");
        assert!(run(env, &ctl).is_none() && cache.exists());
        // While something else is being removed it waits.
        long_ago();
        let lock = Lock::take(env).unwrap();
        assert!(run(env, &ctl).is_none() && cache.exists());
        drop(lock);
        assert!(!due(env, fsutil::now()));
        // Switched off again.
        long_ago();
        choose("never");
        assert!(run(env, &ctl).is_none() && cache.exists());
        choose("weekly");
        assert!(run(env, &ctl).is_none() && cache.exists());

        long_ago();
        let mut fresh = env.clone();
        fresh.reload_exclusions();
        let r = run(&fresh, &ctl).unwrap();
        assert!(r.failed.is_empty() && r.done >= 2, "{r:?}");
        assert!(!cache.exists() && !log.exists());
        for p in &stays {
            assert!(p.exists(), "{}", p.display());
        }
        let last = State::load(env).last.unwrap();
        assert_eq!((last.items, last.bytes), (r.done, r.bytes));
        assert!(run(env, &ctl).is_none());

        let op = crate::journal::load(env, r.ids[0]).unwrap();
        assert_eq!(op.head.title, "Scheduled cleaning");
        assert!(ops::undo(env, r.ids[0], &ctl).failed.is_empty());
        assert!(cache.exists() && log.exists());
    }
}
