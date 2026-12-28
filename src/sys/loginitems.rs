//! "Open at Login" apps. The Shared File List interface is deprecated but is the
//! only one that lists other apps' items without an automation prompt.
use super::cf;
use objc2_core_foundation::{CFRetained, CFString, CFType, CFURL};
use std::path::{Path, PathBuf};

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    static kLSSharedFileListSessionLoginItems: &'static CFString;
    static kLSSharedFileListItemLast: *const CFType;
    fn LSSharedFileListCreate(
        a: *const CFType,
        name: *const CFString,
        opt: *const CFType,
    ) -> *const CFType;
    fn LSSharedFileListCopySnapshot(l: *const CFType, seed: *mut u32) -> *const CFType;
    fn LSSharedFileListItemCopyDisplayName(i: *const CFType) -> *const CFType;
    fn LSSharedFileListItemCopyResolvedURL(
        i: *const CFType,
        flags: u32,
        err: *mut *const CFType,
    ) -> *const CFType;
    fn LSSharedFileListItemRemove(l: *const CFType, i: *const CFType) -> i32;
    fn LSSharedFileListInsertItemURL(
        l: *const CFType,
        after: *const CFType,
        name: *const CFString,
        icon: *const CFType,
        url: *const CFURL,
        set: *const CFType,
        clear: *const CFType,
    ) -> *const CFType;
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct LoginItem {
    pub name: String,
    /// None when the app is gone.
    pub path: Option<PathBuf>,
}

fn each(f: &mut dyn FnMut(&CFType, &CFType, LoginItem)) -> bool {
    // SAFETY: every returned object follows the create rule. Flags: no user interaction, no mounting.
    unsafe {
        let Some(l) = cf::own(LSSharedFileListCreate(
            std::ptr::null(),
            kLSSharedFileListSessionLoginItems,
            std::ptr::null(),
        )) else {
            return false;
        };
        let mut seed = 0;
        let Some(a) = cf::own(LSSharedFileListCopySnapshot(&raw const *l, &mut seed)) else {
            return true;
        };
        for i in cf::items(&a) {
            let name = cf::own(LSSharedFileListItemCopyDisplayName(&raw const *i))
                .and_then(|v| cf::text(&v))
                .unwrap_or_default();
            let url = cf::own(LSSharedFileListItemCopyResolvedURL(
                &raw const *i,
                1 | 2,
                std::ptr::null_mut(),
            ));
            let path = url.and_then(|u| u.downcast_ref::<CFURL>().and_then(CFURL::to_file_path));
            f(&l, &i, LoginItem { name, path });
        }
    }
    true
}

pub fn list_checked() -> Result<Vec<LoginItem>, String> {
    let mut v = Vec::new();
    if each(&mut |_, _, i| v.push(i)) {
        Ok(v)
    } else {
        Err("macOS did not provide the login items list".into())
    }
}

pub fn list() -> Vec<LoginItem> {
    list_checked().unwrap_or_default()
}

pub fn remove(env: &crate::env::Env, path: Option<&Path>, name: &str) -> Result<(), String> {
    super::host_call(env, || remove_item(path, name))
}

fn remove_item(path: Option<&Path>, name: &str) -> Result<(), String> {
    let Some(target_path) = path else {
        return Err("cannot safely remove a login item whose target path is unknown".into());
    };
    let mut said = Vec::new();
    each(&mut |l, i, it| {
        if it.path.as_deref() == Some(target_path) && it.name == name {
            // SAFETY: both objects are alive during the callback.
            said.push(unsafe { LSSharedFileListItemRemove(l, i) });
        }
    });
    outcome(&said)
}

/// The same app may be listed twice under one name. Both entries open the same thing, so both go.
/// While one stays, the app still opens at login, and that is a failure.
fn outcome(said: &[i32]) -> Result<(), String> {
    match said.iter().find(|s| **s != 0) {
        Some(s) => Err(format!("macOS refused ({s})")),
        None if said.is_empty() => Err("it is no longer a login item".into()),
        None => Ok(()),
    }
}

pub fn add(env: &crate::env::Env, path: &Path, name: &str) -> Result<(), String> {
    super::host_call(env, || add_item(path, name))
}

fn add_item(path: &Path, name: &str) -> Result<(), String> {
    let u: CFRetained<CFURL> = CFURL::from_file_path(path).ok_or("bad path")?;
    let n = CFString::from_str(name);
    // SAFETY: as in `each`.
    unsafe {
        let l = cf::own(LSSharedFileListCreate(
            std::ptr::null(),
            kLSSharedFileListSessionLoginItems,
            std::ptr::null(),
        ))
        .ok_or("macOS offers no login item list")?;
        cf::own(LSSharedFileListInsertItemURL(
            &raw const *l,
            kLSSharedFileListItemLast,
            &raw const *n,
            std::ptr::null(),
            &raw const *u,
            std::ptr::null(),
            std::ptr::null(),
        ))
        .map(|_| ())
        .ok_or_else(|| "macOS refused".into())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn two_entries_of_one_app_count_as_one() {
        use super::outcome;
        assert!(outcome(&[]).is_err());
        assert!(outcome(&[0]).is_ok() && outcome(&[0, 0]).is_ok());
        assert!(outcome(&[0, -50]).is_err() && outcome(&[-50, 0]).is_err());
    }
}
