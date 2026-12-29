//! The apps that are open, as macOS lists them.
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Open {
    pub pid: i32,
    /// Has a place in the Dock. The others live in the menu bar or without any window.
    pub regular: bool,
    pub hidden: bool,
}

pub fn open() -> Vec<Open> {
    objc2::rc::autoreleasepool(|_| {
        NSWorkspace::sharedWorkspace()
            .runningApplications()
            .iter()
            .filter(|a| a.activationPolicy() != NSApplicationActivationPolicy::Prohibited)
            .map(|a| Open {
                pid: a.processIdentifier(),
                regular: a.activationPolicy() == NSApplicationActivationPolicy::Regular,
                hidden: a.isHidden(),
            })
            .filter(|a| a.pid > 0)
            .collect()
    })
}

/// Asks an app to hide its windows or to show them again. It goes on running.
/// The answer of macOS is left out: it says no even when it does it. Look at `open` a moment later.
pub fn hide(pid: i32, on: bool) {
    objc2::rc::autoreleasepool(|_| {
        if let Some(a) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
            if on {
                a.hide()
            } else {
                a.unhide()
            };
        }
    });
}
