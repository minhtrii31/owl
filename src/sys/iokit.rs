//! Reading the I/O Registry.
use super::cf;
use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType};
use std::ffi::{CString, c_char, c_void};

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingServices(port: u32, matching: *mut c_void, iter: *mut u32) -> i32;
    fn IOIteratorNext(iter: u32) -> u32;
    fn IORegistryEntryCreateCFProperty(
        e: u32,
        key: *const CFString,
        a: *const c_void,
        o: u32,
    ) -> *const CFType;
    fn IOObjectRelease(o: u32) -> i32;
    fn IORegistryEntryFromPath(port: u32, path: *const c_char) -> u32;
    fn IORegistryEntryGetRegistryEntryID(entry: u32, id: *mut u64) -> i32;
    fn IOBSDNameMatching(port: u32, options: u32, name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingService(port: u32, matching: *mut c_void) -> u32;
    fn IORegistryEntryCreateIterator(e: u32, plane: *const c_char, o: u32, it: *mut u32) -> i32;
    fn IOObjectConformsTo(o: u32, class: *const c_char) -> u32;
}

pub struct Service(pub u32);

impl Drop for Service {
    fn drop(&mut self) {
        // SAFETY: owned object, released once.
        unsafe { IOObjectRelease(self.0) };
    }
}

pub fn services(class: &str) -> Vec<Service> {
    let Ok(c) = CString::new(class) else {
        return Vec::new();
    };
    let mut it = 0;
    // SAFETY: the matching dictionary is consumed by the call; the iterator is owned.
    unsafe {
        if IOServiceGetMatchingServices(0, IOServiceMatching(c.as_ptr()), &mut it) != 0 {
            return Vec::new();
        }
        drain(it)
    }
}

/// Everything an iterator has, which is released.
///
/// # Safety
/// `it` must be an owned iterator.
unsafe fn drain(it: u32) -> Vec<Service> {
    let mut v = Vec::new();
    // SAFETY: promised by the caller; objects are owned by `Service`.
    unsafe {
        loop {
            let s = IOIteratorNext(it);
            if s == 0 {
                break;
            }
            v.push(Service(s));
        }
        IOObjectRelease(it);
    }
    v
}

/// The disk or partition with a name such as "disk3s1".
pub fn media(name: &str) -> Option<Service> {
    let c = CString::new(name).ok()?;
    // SAFETY: the matching dictionary is consumed by the call; the object is owned.
    let s = unsafe { IOServiceGetMatchingService(0, IOBSDNameMatching(0, 0, c.as_ptr())) };
    (s != 0).then_some(Service(s))
}

/// One registry entry by its path, such as "IODeviceTree:/cpus/cpu0".
pub fn entry(path: &str) -> Option<Service> {
    let mut b = [0 as c_char; 512];
    let p = path.as_bytes();
    if p.len() >= b.len() {
        return None;
    }
    p.iter()
        .zip(b.iter_mut())
        .for_each(|(s, d)| *d = *s as c_char);
    // SAFETY: the buffer has the fixed size of io_string_t and ends in zero.
    let e = unsafe { IORegistryEntryFromPath(0, b.as_ptr()) };
    (e != 0).then_some(Service(e))
}

impl Service {
    /// Everything of a class that this one depends on, nearest first.
    pub fn above(&self, class: &str) -> Vec<Service> {
        const UPWARDS: u32 = 1 | 2;
        let Ok(c) = CString::new(class) else {
            return Vec::new();
        };
        let mut it = 0;
        // SAFETY: an owned entry and a plane of macOS; the iterator is owned.
        let all = unsafe {
            if IORegistryEntryCreateIterator(self.0, c"IOService".as_ptr(), UPWARDS, &mut it) != 0 {
                return Vec::new();
            }
            drain(it)
        };
        all.into_iter()
            // SAFETY: an owned object and a string that ends in zero.
            .filter(|s| unsafe { IOObjectConformsTo(s.0, c.as_ptr()) } != 0)
            .collect()
    }
    pub fn entry_id(&self) -> Option<u64> {
        let mut id = 0u64;
        // SAFETY: owned IORegistry entry handle and writable u64 out pointer.
        (unsafe { IORegistryEntryGetRegistryEntryID(self.0, &mut id) } == 0).then_some(id)
    }
    pub fn bytes(&self, key: &str) -> Option<Vec<u8>> {
        self.get(key)?
            .downcast_ref::<objc2_core_foundation::CFData>()
            .map(|d| d.to_vec())
    }
    pub fn get(&self, key: &str) -> Option<CFRetained<CFType>> {
        let k = CFString::from_str(key);
        // SAFETY: returns a +1 object or null.
        unsafe {
            cf::own(IORegistryEntryCreateCFProperty(
                self.0,
                &raw const *k,
                std::ptr::null(),
                0,
            ))
        }
    }
    pub fn num(&self, key: &str) -> Option<i64> {
        cf::num(&*self.get(key)?)
    }
    pub fn flag(&self, key: &str) -> bool {
        self.get(key).is_some_and(|v| cf::truth(&v))
    }
    pub fn text(&self, key: &str) -> Option<String> {
        cf::text(&*self.get(key)?)
    }
    /// A number inside a dictionary property.
    pub fn sub(&self, key: &str, inner: &str) -> Option<i64> {
        let d = self.get(key)?;
        cf::num(&*cf::get(d.downcast_ref::<CFDictionary>()?, inner)?)
    }
}
