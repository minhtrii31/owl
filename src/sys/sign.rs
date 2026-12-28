//! Checks an ECDSA P-256 signature with the Security framework.
use super::cf;
use objc2_core_foundation::{
    CFData, CFMutableDictionary, CFString, CFType, kCFTypeDictionaryKeyCallBacks,
    kCFTypeDictionaryValueCallBacks,
};
use std::ptr;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecAttrKeyType: &'static CFString;
    static kSecAttrKeyTypeECSECPrimeRandom: &'static CFString;
    static kSecAttrKeyClass: &'static CFString;
    static kSecAttrKeyClassPublic: &'static CFString;
    static kSecKeyAlgorithmECDSASignatureMessageX962SHA256: &'static CFString;
    fn SecKeyCreateWithData(
        data: *const CFData,
        attributes: *const CFMutableDictionary,
        error: *mut *const CFType,
    ) -> *const CFType;
    fn SecKeyVerifySignature(
        key: *const CFType,
        algorithm: *const CFString,
        data: *const CFData,
        signature: *const CFData,
        error: *mut *const CFType,
    ) -> u8;
}

/// `key` is the public point (04, X, Y); `signature` is in DER, as openssl writes it.
pub fn valid(key: &[u8], data: &[u8], signature: &[u8]) -> bool {
    let (key, data, signature) = (
        CFData::from_bytes(key),
        CFData::from_bytes(data),
        CFData::from_bytes(signature),
    );
    // SAFETY: constants of the framework, live arguments, and a +1 key that `own` releases.
    // Errors are not asked for: null is allowed there.
    unsafe {
        let Some(about) = CFMutableDictionary::new(
            None,
            0,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        ) else {
            return false;
        };
        for (k, v) in [
            (kSecAttrKeyType, kSecAttrKeyTypeECSECPrimeRandom),
            (kSecAttrKeyClass, kSecAttrKeyClassPublic),
        ] {
            CFMutableDictionary::set_value(
                Some(&about),
                ptr::from_ref(k).cast(),
                ptr::from_ref(v).cast(),
            );
        }
        cf::own(SecKeyCreateWithData(
            &raw const *key,
            &raw const *about,
            ptr::null_mut(),
        ))
        .is_some_and(|k| {
            SecKeyVerifySignature(
                &raw const *k,
                kSecKeyAlgorithmECDSASignatureMessageX962SHA256,
                &raw const *data,
                &raw const *signature,
                ptr::null_mut(),
            ) != 0
        })
    }
}
