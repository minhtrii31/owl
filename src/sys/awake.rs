//! Asking macOS not to go to sleep by itself. Needs no permission, and ends with Owl.
use objc2_core_foundation::CFString;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionCreateWithDescription(
        kind: *const CFString,
        name: *const CFString,
        details: *const CFString,
        reason: *const CFString,
        bundle: *const CFString,
        timeout: f64,
        action: *const CFString,
        id: *mut u32,
    ) -> i32;
    fn IOPMAssertionRelease(id: u32) -> i32;
}

/// The Mac stays awake as long as this exists.
pub struct Hold(u32);

impl Hold {
    /// With `display` the screen stays on too. macOS itself ends it after `secs`, whatever Owl does.
    pub fn new(display: bool, secs: Option<u64>) -> Option<Self> {
        let kind = CFString::from_str(if display {
            "PreventUserIdleDisplaySleep"
        } else {
            "PreventUserIdleSystemSleep"
        });
        let name = CFString::from_str("Owl: Keep Awake");
        let action = CFString::from_str("TimeoutActionRelease");
        let mut id = 0;
        // SAFETY: strings that live through the call; the others may be null.
        let r = unsafe {
            IOPMAssertionCreateWithDescription(
                &raw const *kind,
                &raw const *name,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                secs.map_or(0.0, |s| s.max(1) as f64),
                &raw const *action,
                &mut id,
            )
        };
        (r == 0).then_some(Self(id))
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        // SAFETY: created in `new` and released once. macOS refuses one that has already ended.
        unsafe { IOPMAssertionRelease(self.0) };
    }
}
