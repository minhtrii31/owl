//! What is plugged into the Mac.
use super::iokit;

/// A hub is only the way to something else.
const HUB: i64 = 9;

/// The names of the connected USB devices, as they give them themselves.
pub fn devices() -> Vec<String> {
    let mut v: Vec<String> = iokit::services("IOUSBHostDevice")
        .into_iter()
        .filter(|s| s.num("bDeviceClass") != Some(HUB) && !s.flag("Built-In"))
        .map(|s| {
            s.text("USB Product Name")
                .map(|n| n.trim().to_owned())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "USB device".into())
        })
        .collect();
    v.sort_by_key(|n| n.to_lowercase());
    v
}
