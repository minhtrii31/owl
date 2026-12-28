//! Who signed a bundle and what it is entitled to.
use super::cf;
use objc2_core_foundation::{CFDictionary, CFType, CFURL};
use std::path::Path;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecStaticCodeCreateWithPath(url: *const CFURL, flags: u32, out: *mut *const CFType) -> i32;
    fn SecCodeCopySigningInformation(
        code: *const CFType,
        flags: u32,
        out: *mut *const CFType,
    ) -> i32;
    fn SecStaticCodeCheckValidity(code: *const CFType, flags: u32, req: *const CFType) -> i32;
}

#[derive(Clone, Debug, Default)]
pub struct Signature {
    pub id: String,
    pub team: Option<String>,
    pub groups: Vec<String>,
    /// Network and endpoint security entitlements: removal is best left to the vendor.
    pub security_product: bool,
}

fn code(p: &Path) -> Option<objc2_core_foundation::CFRetained<CFType>> {
    let u = CFURL::from_file_path(p)?;
    let mut c = std::ptr::null();
    // SAFETY: returns a +1 object on success.
    unsafe {
        if SecStaticCodeCreateWithPath(&raw const *u, 0, &mut c) != 0 {
            return None;
        }
        cf::own(c)
    }
}

pub fn read(p: &Path) -> Option<Signature> {
    let c = code(p)?;
    let mut info = std::ptr::null();
    // SAFETY: kSecCSSigningInformation | kSecCSRequirementInformation; +1 dictionary on success.
    let d = unsafe {
        if SecCodeCopySigningInformation(&raw const *c, 2 | 4, &mut info) != 0 {
            return None;
        }
        cf::own(info)?
    };
    let d = d.downcast_ref::<CFDictionary>()?;
    let s = |k: &str| cf::get(d, k).and_then(|v| cf::text(&v));
    let ent = cf::get(d, "entitlements-dict").and_then(|v| cf::to_plist(&v));
    let ent = ent.as_ref().and_then(plist::Value::as_dictionary);
    let groups = ent
        .and_then(|e| e.get("com.apple.security.application-groups")?.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_string().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let security_product = ent.is_some_and(|e| {
        [
            "com.apple.developer.endpoint-security.client",
            "com.apple.developer.networking.networkextension",
            "com.apple.developer.networking.vpn.api",
            "com.apple.developer.driverkit",
        ]
        .iter()
        .any(|k| e.contains_key(k))
    });
    Some(Signature {
        id: s("identifier")?,
        team: s("teamid"),
        groups,
        security_product,
    })
}

/// Whether it is signed with a certificate. macOS then knows an app again after an update, while an
/// ad-hoc signature makes every version a different app.
pub fn certified(p: &Path) -> bool {
    let Some(c) = code(p) else { return false };
    let mut info = std::ptr::null();
    // SAFETY: kSecCSSigningInformation; +1 dictionary on success.
    let d = unsafe {
        if SecCodeCopySigningInformation(&raw const *c, 2, &mut info) != 0 {
            return false;
        }
        cf::own(info)
    };
    d.as_ref()
        .and_then(|d| cf::get(d.downcast_ref::<CFDictionary>()?, "certificates"))
        .is_some_and(|v| !cf::items(&v).is_empty())
}

/// Whether the signature seal still holds, without looking at nested code.
pub fn valid(p: &Path) -> bool {
    // SAFETY: a null requirement means "any".
    code(p).is_some_and(
        |c| unsafe { SecStaticCodeCheckValidity(&raw const *c, 0, std::ptr::null()) } == 0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_a_certificate_from_an_ad_hoc_signature() {
        assert!(certified(Path::new("/bin/ls")));
        // The linker signs what cargo builds, without a certificate.
        assert!(!certified(&std::env::current_exe().unwrap()));
        assert!(!certified(Path::new("/nowhere")));
    }
}
