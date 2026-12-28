//! The states of apps, of the user and of the Mac, and which of them an interval counts for.
use super::model::States;
use crate::sys::usage::HidCounters;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::sync::Mutex;

/// State names as shared strings. There are few of them, and each is kept once.
pub fn intern(key: &str) -> &'static str {
    static NAMES: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    match names.get(key) {
        Some(k) => k,
        None => {
            let k: &'static str = Box::leak(key.into());
            names.insert(k);
            k
        }
    }
}

/// Where the windows of an app are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Visibility {
    Starting,
    Front,
    Visible,
    #[default]
    Hidden,
}

impl Visibility {
    pub fn key(self) -> &'static str {
        match self {
            Self::Starting => "app:starting",
            Self::Front => "app:front",
            Self::Visible => "app:visible",
            Self::Hidden => "app:hidden",
        }
    }
}

/// What the user did, from counters that say that something was pressed or moved, not what.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InputState {
    #[default]
    Still,
    MovingPointer,
    Dragging,
    Scrolling,
    Typing,
    Clicking,
    /// Several of them, so the time counts for none.
    Mixed,
}

impl InputState {
    /// The state for all apps, and the one for the app in front.
    fn keys(self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            Self::Still => ("user:still", "app:front+user:still"),
            Self::MovingPointer => ("user:moving_pointer", "app:front+user:moving_pointer"),
            Self::Dragging => ("user:dragging", "app:front+user:dragging"),
            Self::Scrolling => ("user:scrolling", "app:front+user:scrolling"),
            Self::Typing => ("user:typing", "app:front+user:typing"),
            Self::Clicking => ("user:clicking", "app:front+user:clicking"),
            Self::Mixed => return None,
        })
    }

    /// Joins what happened in two stretches of time.
    pub fn and(self, other: Self) -> Self {
        if self == other { self } else { Self::Mixed }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PowerSource {
    Battery,
    PluggedIn,
    #[default]
    Unknown,
}

/// Classifies user input between two HID counter snapshots. Wraps safely on u32 overflow.
pub fn classify_input(prev: HidCounters, now: HidCounters) -> InputState {
    let moved = now.move_.wrapping_sub(prev.move_) > 0;
    let dragged = now.drag.wrapping_sub(prev.drag) > 0;
    let scrolled = now.scroll.wrapping_sub(prev.scroll) > 0;
    let clicked = now.click.wrapping_sub(prev.click) > 0;
    let typed = now.key.wrapping_sub(prev.key) > 0;

    let kinds = usize::from(moved)
        + usize::from(dragged)
        + usize::from(scrolled)
        + usize::from(clicked)
        + usize::from(typed);
    match kinds {
        0 => InputState::Still,
        1 if moved => InputState::MovingPointer,
        1 if dragged => InputState::Dragging,
        1 if scrolled => InputState::Scrolling,
        1 if typed => InputState::Typing,
        1 => InputState::Clicking,
        // The pointer moves while something is dragged.
        2 if moved && dragged => InputState::Dragging,
        _ => InputState::Mixed,
    }
}

/// The state of the Mac at one moment.
#[derive(Clone, Debug, Default)]
pub struct MacSnapshot {
    pub display_asleep: bool,
    pub on_console: bool,
    pub power: PowerSource,
    pub temp_c: Option<f64>,
    pub front_pid: Option<i32>,
    pub visible_pids: HashSet<i32>,
    pub audio_pids: HashSet<i32>,
    pub awake_pids: HashSet<i32>,
}

/// The state of one app at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AppState {
    pub visibility: Visibility,
    pub audio: bool,
    pub keeping_awake: bool,
    pub display_off: bool,
    pub battery: bool,
    pub hot: bool,
    pub mark: Option<&'static str>,
}

/// The parts of the state that changed during an interval. It counts for none of the values
/// those parts had.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Changed(u8);

impl Changed {
    const VISIBILITY: u8 = 1;
    const AUDIO: u8 = 2;
    const AWAKE: u8 = 4;
    const DISPLAY: u8 = 8;
    const BATTERY: u8 = 16;
    const HOT: u8 = 32;
    const MARK: u8 = 64;
    /// What the app or Owl says about itself.
    const OWN: u8 = 128;

    pub fn between(a: &AppState, b: &AppState, own: bool) -> Self {
        Self(
            [
                (a.visibility != b.visibility, Self::VISIBILITY),
                (a.audio != b.audio, Self::AUDIO),
                (a.keeping_awake != b.keeping_awake, Self::AWAKE),
                (a.display_off != b.display_off, Self::DISPLAY),
                (a.battery != b.battery, Self::BATTERY),
                (a.hot != b.hot, Self::HOT),
                (a.mark != b.mark, Self::MARK),
                (own, Self::OWN),
            ]
            .iter()
            .filter(|x| x.0)
            .fold(0, |v, x| v | x.1),
        )
    }

    pub fn add(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// The app in front, the display or a part of Owl changed at the end of the interval, not
    /// within it.
    pub fn at_switch(&mut self) {
        self.0 &= !(Self::VISIBILITY | Self::DISPLAY | Self::OWN);
    }

    /// Something about the app itself changed, not only about the Mac.
    pub fn of_the_app(self) -> bool {
        self.0 & (Self::VISIBILITY | Self::AUDIO | Self::AWAKE | Self::MARK) != 0
    }

    fn has(self, part: u8) -> bool {
        self.0 & part != 0
    }
}

/// States that are on or off: the name when on, when off, and for the time it changed. Only
/// "on" and "changing" are recorded; "off" is the rest of the time.
const SWITCHES: [(&str, &str, &str); 5] = [
    ("app:audio", "app:no_audio", "~app:audio"),
    (
        "app:keeping_awake",
        "app:not_keeping_awake",
        "~app:keeping_awake",
    ),
    ("mac:display_off", "mac:display_on", "~mac:display_off"),
    ("mac:battery", "mac:plugged_in", "~mac:battery"),
    ("mac:hot", "mac:cool", "~mac:hot"),
];

impl AppState {
    /// The states an interval counts for, given its state at the beginning and what changed.
    pub fn keys(
        &self,
        changed: Changed,
        input: Option<InputState>,
        own: &[&'static str],
        out: &mut Vec<&'static str>,
    ) {
        out.clear();
        let switches = [
            (self.audio, Changed::AUDIO),
            (self.keeping_awake, Changed::AWAKE),
            (self.display_off, Changed::DISPLAY),
            (self.battery, Changed::BATTERY),
            (self.hot, Changed::HOT),
        ];
        for ((on, part), names) in switches.into_iter().zip(SWITCHES) {
            if changed.has(part) {
                out.push(names.2);
            } else if on {
                out.push(names.0);
            }
        }
        // With the display off nothing is in front of anybody and nobody moves the pointer.
        if !self.display_off && !changed.has(Changed::DISPLAY) {
            if !changed.has(Changed::VISIBILITY) {
                out.push(self.visibility.key());
            }
            if let Some((all, front)) = input.and_then(InputState::keys) {
                out.push(all);
                if self.visibility == Visibility::Front && !changed.has(Changed::VISIBILITY) {
                    out.push(front);
                }
            }
        }
        if let Some(m) = self.mark
            && !changed.has(Changed::MARK)
        {
            out.push(m);
        }
        if !changed.has(Changed::OWN) {
            out.extend_from_slice(own);
        }
    }

    /// The one state that marks this time in a graph.
    pub fn label(&self) -> &'static str {
        match self {
            Self { mark: Some(m), .. } => m,
            Self {
                display_off: true, ..
            } => "mac:display_off",
            Self { audio: true, .. } => "app:audio",
            _ => self.visibility.key(),
        }
    }
}

/// Adds the "off" side of every switch that was on at some time, from the whole time.
pub fn fill_opposites(total: &super::model::Metrics, states: &mut States) {
    for (on, off, changing) in SWITCHES {
        let Some(m) = states.get(on) else { continue };
        let mut rest = total.minus(m);
        if let Some(c) = states.get(changing) {
            rest = rest.minus(c);
        }
        if rest.secs >= 1.0 {
            *states.at(off) = rest;
        }
    }
    states.drop_where(|k| k.starts_with('~'));
}

/// All states but those with a name of their own.
#[cfg(test)]
pub const STATES: &[&str] = &[
    "app:starting",
    "app:front",
    "app:visible",
    "app:hidden",
    "app:audio",
    "app:no_audio",
    "app:keeping_awake",
    "app:not_keeping_awake",
    "user:still",
    "user:moving_pointer",
    "user:dragging",
    "user:scrolling",
    "user:typing",
    "user:clicking",
    "mac:display_off",
    "mac:display_on",
    "mac:battery",
    "mac:plugged_in",
];

/// Name of a state in plain words.
pub fn state_label(key: &str) -> String {
    if let Some(m) = key.strip_prefix("mark:") {
        return m.into();
    }
    if let Some(o) = key.strip_prefix("owl:") {
        return match o.split_once(':') {
            Some(("page", p)) => format!("Page: {p}"),
            Some(("task", t)) => format!("Task: {t}"),
            Some(("prefs", t)) => format!("Settings: {t}"),
            Some(("panel", _)) => "Menu bar panel open".into(),
            _ => "Window closed".into(),
        };
    }
    match key {
        "app:starting" => "Starting up",
        "app:front" => "In front",
        "app:visible" => "Visible behind others",
        "app:hidden" => "In the background",
        "app:resting" => "Resting",
        "app:audio" => "Playing sound",
        "app:no_audio" => "Not playing sound",
        "app:keeping_awake" => "Keeping the Mac awake",
        "app:not_keeping_awake" => "Not keeping the Mac awake",
        "user:still" => "You do nothing",
        "user:moving_pointer" => "You move the pointer",
        "user:dragging" => "You drag",
        "user:scrolling" => "You scroll",
        "user:typing" => "You type",
        "user:clicking" => "You click",
        "app:front+user:still" => "In front, you do nothing",
        "app:front+user:moving_pointer" => "In front, you move the pointer",
        "app:front+user:dragging" => "In front, you drag",
        "app:front+user:scrolling" => "In front, you scroll",
        "app:front+user:typing" => "In front, you type",
        "app:front+user:clicking" => "In front, you click",
        "mac:display_off" => "Display off",
        "mac:display_on" => "Display on",
        "mac:battery" => "On battery",
        "mac:plugged_in" => "Plugged in",
        "mac:hot" => "Mac hot",
        "mac:cool" => "Mac not hot",
        other => other,
    }
    .into()
}

/// What a state is about. States of one kind exclude each other and can be compared.
pub fn dimension_of(key: &str) -> &'static str {
    if key.contains('+') {
        "combined"
    } else if key.starts_with("mark:") {
        "mark"
    } else if key.starts_with("owl:page:") || key == "owl:window_closed" {
        "owl_page"
    } else if key.starts_with("owl:") {
        "owl_other"
    } else if key.starts_with("user:") {
        "user_input"
    } else {
        match key {
            "app:starting" | "app:front" | "app:visible" | "app:hidden" => "visibility",
            "app:audio" | "app:no_audio" => "audio",
            "app:keeping_awake" | "app:not_keeping_awake" => "awake",
            "app:resting" => "resting",
            "mac:display_off" | "mac:display_on" => "display",
            "mac:battery" | "mac:plugged_in" => "power",
            "mac:hot" | "mac:cool" => "heat",
            _ => "other",
        }
    }
}

/// Whether an app used next to nothing.
pub fn is_resting(cpu_pct: f64, gpu_pct: f64, disk_bps: f64) -> bool {
    cpu_pct < 1.0 && gpu_pct < 0.5 && disk_bps < 16_000.0
}

/// Maximum number of live PIDs allowed to hold custom marks at once.
pub const MAX_ACTIVE_MARKS: usize = 64;
/// Maximum byte length of a custom mark state name.
pub const MAX_MARK_LEN: usize = 64;

/// A custom state reported by a same-user process via `owl usage mark`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkEntry {
    pub pid: i32,
    pub start_sec: u64,
    pub state: String,
    pub updated_at: i64,
}

/// Validates a custom state name: non-empty, <= 64 bytes, safe printable ASCII.
pub fn validate_mark(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("State name cannot be empty".into());
    }
    if trimmed.len() > MAX_MARK_LEN {
        return Err(format!(
            "State name must be at most {MAX_MARK_LEN} characters"
        ));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/' | ' '))
    {
        return Err(
            "State name may contain only ASCII letters, numbers, spaces, and - _ . : /".into(),
        );
    }
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::model::{Metrics, Observation};

    #[test]
    fn input_is_told_from_counters_that_may_wrap() {
        let base = HidCounters {
            move_: 10,
            drag: 20,
            scroll: 30,
            click: 40,
            key: u32::MAX,
        };
        let with = |f: fn(&mut HidCounters)| {
            let mut c = base;
            f(&mut c);
            classify_input(base, c)
        };
        assert_eq!(with(|_| ()), InputState::Still);
        assert_eq!(with(|c| c.move_ = 15), InputState::MovingPointer);
        assert_eq!(with(|c| c.scroll = 31), InputState::Scrolling);
        assert_eq!(with(|c| c.key = 0), InputState::Typing);
        assert_eq!(with(|c| (c.move_, c.drag) = (11, 21)), InputState::Dragging);
        assert_eq!(with(|c| (c.scroll, c.key) = (31, 1)), InputState::Mixed);
    }

    #[test]
    fn an_interval_counts_only_for_what_stayed_the_same() {
        let a = AppState {
            visibility: Visibility::Front,
            audio: true,
            ..Default::default()
        };
        let b = AppState {
            visibility: Visibility::Hidden,
            ..a
        };
        let mut keys = Vec::new();
        a.keys(Changed::default(), Some(InputState::Typing), &[], &mut keys);
        assert_eq!(
            keys,
            [
                "app:audio",
                "app:front",
                "user:typing",
                "app:front+user:typing"
            ]
        );
        // In front at the beginning, hidden at the end: sound and typing still hold.
        a.keys(
            Changed::between(&a, &b, false),
            Some(InputState::Typing),
            &[],
            &mut keys,
        );
        assert_eq!(keys, ["app:audio", "user:typing"]);
        a.keys(Changed::default(), Some(InputState::Mixed), &[], &mut keys);
        assert_eq!(keys, ["app:audio", "app:front"]);
        let off = AppState {
            display_off: true,
            ..a
        };
        off.keys(Changed::default(), Some(InputState::Still), &[], &mut keys);
        assert_eq!(keys, ["app:audio", "mac:display_off"]);
    }

    #[test]
    fn the_time_a_switch_was_off_is_the_rest_without_the_changes() {
        let part = |cpu: u64| {
            let mut m = Metrics::default();
            for _ in 0..10 {
                m.record(&Observation {
                    dt_secs: 1.0,
                    cpu_ns: Some(cpu),
                    ..Default::default()
                });
            }
            m
        };
        let (on, changing, off) = (part(400_000_000), part(200_000_000), part(10_000_000));
        let mut total = on.clone();
        total.merge(&changing);
        total.merge(&off);
        let mut states = States::default();
        *states.at("app:audio") = on;
        *states.at("~app:audio") = changing;
        fill_opposites(&total, &mut states);
        let quiet = states.get("app:no_audio").unwrap();
        assert!((quiet.secs - 10.0).abs() < 1e-6);
        assert!((quiet.cpu_avg().unwrap() - 1.0).abs() < 1e-6);
        assert!(quiet.cpu_peak <= 1.0 && quiet.cpu_p95().unwrap() <= 1.0);
        assert!(states.get("~app:audio").is_none());
        assert!(states.get("mac:cool").is_none());
    }

    #[test]
    fn marks_are_checked() {
        assert_eq!(validate_mark("  playing ").unwrap(), "playing");
        assert_eq!(validate_mark("scene/menu:v2").unwrap(), "scene/menu:v2");
        for bad in ["", "   ", "a\nb", &"x".repeat(MAX_MARK_LEN + 1)] {
            assert!(validate_mark(bad).is_err());
        }
    }
}
