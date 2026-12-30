//! Automatic per-app resource usage tracking, analysis, and local history.
pub mod analysis;
pub mod classify;
pub mod engine;
pub mod gaps;
pub mod model;
pub mod recorder;
pub mod state;
pub mod store;

pub use model::{
    AppDay, BuildKey, BuildKind, DaySummary, Finding, HeatPeriod, Impact, ImpactReport, MacDay,
    Metrics, PEAK_WINDOW_SECS, RunRecord, TimelinePoint, impact,
};
pub use recorder::Recorder;

/// When apps were in front since Owl started, for what cannot wait until it is saved.
pub mod latest {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    static SEEN: Mutex<Option<HashMap<PathBuf, i64>>> = Mutex::new(None);

    pub(super) fn note(app: &Path, at: i64) {
        if let Ok(mut s) = SEEN.lock() {
            let s = s.get_or_insert_default();
            match s.get_mut(app) {
                Some(t) => *t = at,
                None => drop(s.insert(app.into(), at)),
            }
        }
    }

    /// Recorded usage was deleted, or is no longer recorded.
    pub(super) fn forget() {
        if let Ok(mut s) = SEEN.lock() {
            *s = None;
        }
    }

    pub fn all() -> HashMap<PathBuf, i64> {
        SEEN.lock().ok().and_then(|s| s.clone()).unwrap_or_default()
    }
}

/// Tracks Owl's own finer UI and background-task states for self-profiling.
pub mod self_state {
    use std::collections::BTreeSet;
    use std::sync::{Mutex, OnceLock};

    #[derive(Default)]
    struct Inner {
        window_open: bool,
        page: Option<String>,
        panel_open: bool,
        prefs_tab: Option<String>,
        tasks: BTreeSet<String>,
    }

    fn inner() -> &'static Mutex<Inner> {
        static S: OnceLock<Mutex<Inner>> = OnceLock::new();
        S.get_or_init(Mutex::default)
    }

    pub fn set_window_page(page: Option<&str>) {
        if let Ok(mut s) = inner().lock() {
            s.window_open = page.is_some();
            s.page = page.map(str::to_owned);
        }
    }

    pub fn set_panel_open(open: bool) {
        if let Ok(mut s) = inner().lock() {
            s.panel_open = open;
        }
    }

    pub fn set_prefs_tab(tab: Option<&str>) {
        if let Ok(mut s) = inner().lock() {
            s.prefs_tab = tab.map(str::to_owned);
        }
    }

    pub fn begin_task(name: &str) {
        if let Ok(mut s) = inner().lock() {
            s.tasks.insert(name.to_owned());
        }
    }

    pub fn end_task(name: &str) {
        if let Ok(mut s) = inner().lock() {
            s.tasks.remove(name);
        }
    }

    /// The states Owl is in now.
    pub fn snapshot() -> Vec<&'static str> {
        use crate::usage::state::intern;
        let Ok(s) = inner().lock() else {
            return Vec::new();
        };
        let page = s.page.as_ref().filter(|_| s.window_open);
        let mut out = vec![page.map_or("owl:window_closed", |p| intern(&format!("owl:page:{p}")))];
        if s.panel_open {
            out.push("owl:panel:open");
        }
        if let Some(t) = &s.prefs_tab {
            out.push(intern(&format!("owl:prefs:{t}")));
        }
        out.extend(s.tasks.iter().map(|t| intern(&format!("owl:task:{t}"))));
        out
    }

    /// Guard that clears a running Owl task state on drop.
    pub struct TaskGuard {
        name: &'static str,
    }

    impl TaskGuard {
        pub fn enter(name: &'static str) -> Self {
            begin_task(name);
            Self { name }
        }
    }

    impl Drop for TaskGuard {
        fn drop(&mut self) {
            end_task(self.name);
        }
    }
}
