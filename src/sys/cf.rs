//! Small Core Foundation helpers on top of objc2-core-foundation.
use objc2_core_foundation::{
    CFArray, CFBoolean, CFData, CFDictionary, CFNumber, CFPropertyListFormat, CFRetained, CFString,
    CFType,
};
use std::ptr::NonNull;

/// Takes ownership of a "create rule" pointer returned by a C function.
///
/// # Safety
/// `p` must be null or a +1 Core Foundation object.
pub unsafe fn own(p: *const CFType) -> Option<CFRetained<CFType>> {
    // SAFETY: promised by the caller.
    NonNull::new(p.cast_mut()).map(|p| unsafe { CFRetained::from_raw(p) })
}

/// Any property-list-like object as a `plist::Value`.
pub fn to_plist(v: &CFType) -> Option<plist::Value> {
    // SAFETY: CFPropertyListCreateData accepts any object and returns null for ones it cannot encode.
    let d: CFRetained<CFData> = unsafe {
        objc2_core_foundation::CFPropertyListCreateData(
            None,
            Some(v),
            CFPropertyListFormat::BinaryFormat_v1_0,
            0,
            std::ptr::null_mut(),
        )
    }?;
    plist::Value::from_reader(std::io::Cursor::new(d.to_vec())).ok()
}

pub fn get(d: &CFDictionary, key: &str) -> Option<CFRetained<CFType>> {
    let k = CFString::from_str(key);
    // SAFETY: the dictionary uses CF object keys; the value is retained before use.
    unsafe {
        let p = d.value((&raw const *k).cast());
        NonNull::new(p.cast::<CFType>().cast_mut()).map(|p| CFRetained::retain(p))
    }
}

pub fn num(v: &CFType) -> Option<i64> {
    v.downcast_ref::<CFNumber>().and_then(CFNumber::as_i64)
}

pub fn float(v: &CFType) -> Option<f64> {
    v.downcast_ref::<CFNumber>().and_then(CFNumber::as_f64)
}

pub fn truth(v: &CFType) -> bool {
    v.downcast_ref::<CFBoolean>().is_some_and(|b| b.as_bool())
}

pub fn text(v: &CFType) -> Option<String> {
    v.downcast_ref::<CFString>().map(|s| s.to_string())
}

pub fn items(v: &CFType) -> Vec<CFRetained<CFType>> {
    let Some(a) = v.downcast_ref::<CFArray>() else {
        return Vec::new();
    };
    (0..a.count())
        // SAFETY: indices are in range and elements are CF objects.
        .filter_map(|i| unsafe {
            NonNull::new(a.value_at_index(i).cast::<CFType>().cast_mut())
                .map(|p| CFRetained::retain(p))
        })
        .collect()
}
