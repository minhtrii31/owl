//! Settings that macOS still has to write. Apps hand theirs to a system service, which saves them up
//! to ten seconds later, even when the app has ended by then. A settings file removed before that
//! would simply come back.
use super::cf;
use objc2_core_foundation::{CFString, CFType};
use std::path::Path;

unsafe extern "C" {
    static kCFPreferencesCurrentUser: &'static CFString;
    static kCFPreferencesAnyHost: &'static CFString;
    fn CFPreferencesSynchronize(
        app: *const CFString,
        user: *const CFString,
        host: *const CFString,
    ) -> u8;
    fn CFPreferencesCopyMultiple(
        keys: *const CFType,
        app: *const CFString,
        user: *const CFString,
        host: *const CFString,
    ) -> *const CFType;
}

/// What macOS holds for a settings file, saved or not. `None` when it does not say.
fn held(file: &Path) -> Option<plist::Dictionary> {
    // A path without its ending is a valid name for these calls, for any folder.
    let name = CFString::from_str(file.with_extension("").to_str()?);
    // SAFETY: the arguments are alive during the calls and the result follows the create rule.
    let all = unsafe {
        let (user, host) = (kCFPreferencesCurrentUser, kCFPreferencesAnyHost);
        // Lets go of an older copy, so that the answer is the current one.
        CFPreferencesSynchronize(&raw const *name, user, host);
        cf::own(CFPreferencesCopyMultiple(
            std::ptr::null(),
            &raw const *name,
            user,
            host,
        ))?
    };
    cf::to_plist(&all)?.into_dictionary()
}

/// Does this settings file still lack something macOS is going to write?
pub fn unsaved(file: &Path) -> bool {
    let Some(held) = held(file).filter(|d| !d.is_empty()) else {
        return false;
    };
    plist::Value::from_file(file)
        .ok()
        .and_then(plist::Value::into_dictionary)
        .is_none_or(|saved| saved != held)
}
