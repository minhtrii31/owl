//! owl-guard: a small program next to the app. It holds the Touch Bar at a brightness, and notices
//! when Owl crashes or hangs. It is built on its own, so nothing here may use the rest of Owl
//! except `sys::touchbar`.
pub mod notes;
pub mod program;
pub mod rules;

use serde::{Deserialize, Serialize};

/// How the Touch Bar goes dark when nobody uses the Mac.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Effect {
    Once,
    #[default]
    Soft,
    Fade,
}

impl Effect {
    pub const ALL: [(&'static str, Self); 3] = [
        ("once", Self::Once),
        ("soft", Self::Soft),
        ("fade", Self::Fade),
    ];

    pub fn of(key: &str) -> Self {
        Self::ALL
            .iter()
            .find(|e| e.0 == key)
            .map_or(Self::Soft, |e| e.1)
    }
}

/// What the user chose for the Touch Bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wish {
    /// Keep the brightness fixed.
    pub on: bool,
    /// 0 to 100. The bar is off at 0.
    pub level: u32,
    /// Seconds without input until it goes dark.
    pub off_after: u32,
    pub effect: Effect,
}

/// Who started the guard.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub pid: i32,
    pub started: i64,
    pub owl: String,
    pub macos: String,
}

/// A sign of life from Owl's main thread, with what is worth knowing if it is the last one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sign {
    /// Kinds of work, as in `usage::self_state`. Never a name of a file.
    pub work: Vec<String>,
    /// Percent of one core since the sign before.
    pub cpu: Option<f64>,
    pub memory: Option<u64>,
}

/// From Owl to the guard, one line of JSON each.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Say {
    Hello(Hello),
    Alive(Sign),
    Set(Wish),
    /// Whether this user's session is in front.
    Here(bool),
    Preview,
    /// Light the bar and leave it to macOS for a while.
    Relight,
    Bye,
}

/// Why the guard no longer holds the bar although it should.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Trouble {
    /// Something else keeps changing the brightness.
    Contested,
    /// macOS did not do what it was asked.
    Refused,
}

/// From the guard to Owl, one line of JSON each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tell {
    /// Whether this Mac has a Touch Bar that can be controlled.
    Usable(bool),
    /// Asks for a sign of life.
    Ask,
    /// Another copy of Owl holds the bar.
    Busy(bool),
    Stopped(Trouble),
    /// The answer to `Relight`: whether the bar is lit now.
    Relit(bool),
    /// Owl did not answer for too long. The guard ends after this.
    Hung,
}
