//! Notifications for alerts the user switched on. The framework is loaded only then.
use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_foundation::{NSBundle, NSError, NSString};

fn center() -> Option<Retained<AnyObject>> {
    // UNUserNotificationCenter raises an exception outside an app bundle.
    crate::env::own_app()?;
    let b = NSBundle::bundleWithPath(&NSString::from_str(
        "/System/Library/Frameworks/UserNotifications.framework",
    ))?;
    // SAFETY: a framework of macOS.
    unsafe { b.load() };
    let c = AnyClass::get(c"UNUserNotificationCenter")?;
    // SAFETY: a class method that returns the shared object.
    unsafe { msg_send![c, currentNotificationCenter] }
}

/// Asks macOS for permission. `done` runs on some thread with the answer.
pub fn request(done: impl Fn(bool) + Send + 'static) {
    let Some(c) = center() else {
        return done(false);
    };
    let b = RcBlock::new(move |ok: Bool, _e: *mut NSError| done(ok.as_bool()));
    // Alert (4) and sound (2).
    // SAFETY: the block has the documented signature.
    unsafe { msg_send![&*c, requestAuthorizationWithOptions: 6usize, completionHandler: &*b] }
}

pub fn send(title: &str, text: &str) {
    let (Some(c), Some(content), Some(request)) = (
        center(),
        AnyClass::get(c"UNMutableNotificationContent"),
        AnyClass::get(c"UNNotificationRequest"),
    ) else {
        return;
    };
    // SAFETY: documented setters and factory methods; a nil trigger delivers at once.
    unsafe {
        let n: Retained<AnyObject> = msg_send![content, new];
        let () = msg_send![&*n, setTitle: &*NSString::from_str(title)];
        let () = msg_send![&*n, setBody: &*NSString::from_str(text)];
        let id = NSString::from_str(&crate::fsutil::now_ms().to_string());
        let r: Option<Retained<AnyObject>> = msg_send![request, requestWithIdentifier: &*id, content: &*n, trigger: std::ptr::null::<AnyObject>()];
        if let Some(r) = r {
            let () = msg_send![&*c, addNotificationRequest: &*r, withCompletionHandler: std::ptr::null::<AnyObject>()];
        }
    }
}
