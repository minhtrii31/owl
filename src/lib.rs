//! Owl: a complete uninstaller, cleaner, disk explorer and system monitor for macOS 27.
//!
//! Everything that removes something goes `Item` → `ops::execute` → `safety::Guard`
//! → `fdops`, and is written to `journal` first. The GUI and the CLI only call in here.
#![warn(clippy::undocumented_unsafe_blocks)]

pub mod awake;
pub mod brew;
pub mod catalog;
pub mod clean;
pub mod cli;
pub mod disk;
pub mod elevate;
pub mod env;
pub mod fdops;
pub mod feedback;
pub mod find;
pub mod fsutil;
pub mod guard;
pub mod guardian;
pub mod hash;
pub mod health;
pub mod helper;
pub mod i18n;
pub mod icon;
pub mod identity;
pub mod item;
pub mod journal;
pub mod log;
pub mod maintenance;
pub mod monitor;
pub mod ops;
pub mod places;
pub mod plugins;
pub mod purge;
pub mod receipts;
pub mod regs;
pub mod reports;
pub mod run;
pub mod running;
pub mod safety;
pub mod schedule;
pub mod selfremove;
pub mod selfupdate;
pub mod services;
pub mod settings;
pub mod startup;
pub mod sys;
pub mod trace;
mod tree;
pub mod ui;
pub mod uninstall;
pub mod updates;
pub mod usage;

#[cfg(test)]
mod tests;
