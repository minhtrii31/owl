//! "Open at login" for Owl itself, through SMAppService.
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::NSError;

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

fn service() -> Option<Retained<AnyObject>> {
    // SMAppService raises an exception outside an app bundle.
    crate::env::own_app()?;
    let c = AnyClass::get(c"SMAppService")?;
    // SAFETY: a class property that returns an autoreleased object.
    unsafe { msg_send![c, mainAppService] }
}

pub fn enabled(env: &crate::env::Env) -> bool {
    env.live
        && service().is_some_and(|s| {
            // SAFETY: `status` returns an NSInteger; 1 means enabled.
            let st: isize = unsafe { msg_send![&*s, status] };
            st == 1
        })
}

pub fn set(env: &crate::env::Env, on: bool) -> Result<(), String> {
    super::host_call(env, || set_login(on))
}

fn set_login(on: bool) -> Result<(), String> {
    let s = service().ok_or("this works only in the Owl app")?;
    // SAFETY: both methods take an error out-parameter, which msg_send turns into a Result.
    let r: Result<(), Retained<NSError>> = unsafe {
        if on {
            msg_send![&*s, registerAndReturnError: _]
        } else {
            msg_send![&*s, unregisterAndReturnError: _]
        }
    };
    r.map_err(|e| e.localizedDescription().to_string())
}
