//! Keychain items by name. Only attributes are read, never secrets, so macOS shows no prompt.
use super::cf;
use objc2_core_foundation::{
    CFData, CFDictionary, CFMutableDictionary, CFNumber, CFRetained, CFString, CFType,
    kCFBooleanTrue, kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks,
};
use serde::Serialize;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecItemCopyMatching(q: *const CFDictionary, out: *mut *const CFType) -> i32;
    fn SecItemDelete(q: *const CFDictionary) -> i32;
    static kSecClass: &'static CFString;
    static kSecClassGenericPassword: &'static CFString;
    static kSecClassInternetPassword: &'static CFString;
    static kSecMatchLimit: &'static CFString;
    static kSecMatchLimitAll: &'static CFString;
    static kSecMatchLimitOne: &'static CFString;
    static kSecReturnAttributes: &'static CFString;
    static kSecReturnPersistentRef: &'static CFString;
    static kSecValuePersistentRef: &'static CFString;
    static kSecAttrService: &'static CFString;
    static kSecAttrServer: &'static CFString;
    static kSecAttrAccount: &'static CFString;
    static kSecAttrLabel: &'static CFString;
    static kSecAttrPort: &'static CFString;
    static kSecAttrProtocol: &'static CFString;
    static kSecAttrPath: &'static CFString;
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct KeyItem {
    pub service: String,
    pub account: String,
    pub label: String,
    pub internet: bool,
    pub port: Option<i64>,
    pub protocol: String,
    pub path: String,
    /// Stable reference returned by Security.framework so deletion targets one exact entry.
    #[serde(skip)]
    pub persistent_ref: Option<Vec<u8>>,
}

fn query(pairs: &[(&CFString, &CFType)]) -> Option<CFRetained<CFMutableDictionary>> {
    // SAFETY: CF callbacks with CF keys and values, which the dictionary retains.
    unsafe {
        let d = CFMutableDictionary::new(
            None,
            0,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        )?;
        for (k, v) in pairs {
            CFMutableDictionary::set_value(
                Some(&d),
                std::ptr::from_ref(*k).cast(),
                std::ptr::from_ref(*v).cast(),
            );
        }
        Some(d)
    }
}

fn read_attrs(d: &CFDictionary, internet: bool) -> KeyItem {
    let g = |k: &CFString| {
        cf::get(d, &k.to_string())
            .and_then(|v| cf::text(&v))
            .unwrap_or_default()
    };
    // SAFETY: static CoreFoundation key constants are valid.
    let port = unsafe { cf::get(d, &kSecAttrPort.to_string()) }
        .and_then(|v| v.downcast::<CFNumber>().ok())
        .and_then(|n| n.as_i64());
    let pref = cf::get(d, "v_PersistentRef")
        .and_then(|v| v.downcast::<CFData>().ok())
        .map(|data| data.to_vec());
    // SAFETY: static CoreFoundation key constants are valid.
    let (service, account, label, protocol, path) = unsafe {
        (
            g(if internet {
                kSecAttrServer
            } else {
                kSecAttrService
            }),
            g(kSecAttrAccount),
            g(kSecAttrLabel),
            if internet {
                g(kSecAttrProtocol)
            } else {
                String::new()
            },
            if internet {
                g(kSecAttrPath)
            } else {
                String::new()
            },
        )
    };
    KeyItem {
        service,
        account,
        label,
        internet,
        port: if internet { port } else { None },
        protocol,
        path,
        persistent_ref: pref,
    }
}

pub fn list_checked() -> Result<Vec<KeyItem>, String> {
    let mut out = Vec::new();
    // SAFETY: framework constants and a +1 array result.
    unsafe {
        let Some(yes) = kCFBooleanTrue else {
            return Err("the keychain is unavailable".into());
        };
        for (class, internet) in [
            (kSecClassGenericPassword, false),
            (kSecClassInternetPassword, true),
        ] {
            let Some(q) = query(&[
                (kSecClass, class),
                (kSecMatchLimit, kSecMatchLimitAll),
                (kSecReturnAttributes, yes),
                (kSecReturnPersistentRef, yes),
            ]) else {
                return Err("could not build keychain query".into());
            };
            let mut r = std::ptr::null();
            let st = SecItemCopyMatching((&raw const *q).cast(), &mut r);
            if st == -25300 {
                continue;
            }
            if st != 0 {
                return Err(format!("the keychain refused ({st})"));
            }
            let Some(a) = cf::own(r) else {
                return Err("the keychain returned an empty response".into());
            };
            for i in cf::items(&a) {
                let Some(d) = i.downcast_ref::<CFDictionary>() else {
                    continue;
                };
                let item = read_attrs(d, internet);
                if !item.service.is_empty() {
                    out.push(item);
                }
            }
        }
    }
    Ok(out)
}

pub fn list() -> Vec<KeyItem> {
    list_checked().unwrap_or_default()
}

/// Pure identity comparison between an expected item and the live entry referenced by its persistent ref.
pub fn matches_identity(expected: &KeyItem, live: &KeyItem) -> bool {
    expected.internet == live.internet
        && expected.service == live.service
        && expected.account == live.account
        && expected.port == live.port
        && expected.protocol == live.protocol
        && expected.path == live.path
}

/// Deletes strictly one item verified by its persistent reference. There is no undo.
pub fn delete(k: &KeyItem) -> Result<(), String> {
    let Some(pref) = &k.persistent_ref else {
        return Err("cannot uniquely identify this keychain item".into());
    };
    let data = CFData::from_bytes(pref);
    // SAFETY: framework constants and CF values outlive both Security calls.
    let st = unsafe {
        let Some(yes) = kCFBooleanTrue else {
            return Err("the keychain is unavailable".into());
        };
        let Some(check_q) = query(&[
            (kSecValuePersistentRef, &data),
            (kSecReturnAttributes, yes),
            (kSecMatchLimit, kSecMatchLimitOne),
        ]) else {
            return Err("the keychain is unavailable".into());
        };
        let mut r = std::ptr::null();
        let found = SecItemCopyMatching((&raw const *check_q).cast(), &mut r);
        if found == -25300 {
            return Ok(());
        }
        if found != 0 {
            return Err(format!("the keychain refused ({found})"));
        }
        let Some(obj) = cf::own(r) else {
            return Err("cannot uniquely identify this keychain item".into());
        };
        let Some(d) = obj.downcast_ref::<CFDictionary>() else {
            return Err("cannot uniquely identify this keychain item".into());
        };
        let live = read_attrs(d, k.internet);
        if !matches_identity(k, &live) {
            return Err("the keychain item changed since the scan".into());
        }
        query(&[(kSecValuePersistentRef, &data)])
            .map_or(-1, |q| SecItemDelete((&raw const *q).cast()))
    };
    match st {
        0 | -25300 => Ok(()),
        // errSecNoAccessForItem and errSecInvalidOwnerEdit
        -25243 | -25244 => Err("macOS lets only you or the app that made it delete it".into()),
        s => Err(format!("the keychain refused ({s})")),
    }
}

pub fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || s.is_empty() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}
