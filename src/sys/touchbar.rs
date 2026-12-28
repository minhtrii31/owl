//! The brightness of the Touch Bar. macOS has no public interface for it. Only owl-guard calls
//! this, so that a change in macOS can end the guard but never Owl.
use super::{cf, iokit};
use crate::guard::rules::{Bar, Moment};
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{msg_send, sel};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFString, CFType};
use std::ffi::{CStr, c_char, c_void};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IORegistryEntryGetParentEntry(e: u32, plane: *const c_char, parent: *mut u32) -> i32;
    fn IORegistryEntryGetName(e: u32, name: *mut c_char) -> i32;
    fn IONotificationPortCreate(port: u32) -> *mut c_void;
    fn IONotificationPortSetDispatchQueue(port: *mut c_void, queue: *const DispatchQueue);
    fn IOServiceAddInterestNotification(
        port: *mut c_void,
        service: u32,
        interest: *const c_char,
        call: extern "C" fn(*mut c_void, u32, u32, *mut c_void),
        context: *mut c_void,
        out: *mut u32,
    ) -> i32;
}

/// What macOS calls the display behind the keyboard.
const TOUCH_BAR: i64 = 3;
const AUTOMATIC: &str = "DisplayBrightnessAuto";
const BRIGHTNESS: &str = "DisplayBrightness";

pub struct TouchBar {
    brightness: Retained<AnyObject>,
    dimming: Retained<AnyObject>,
    display: u64,
    panel: iokit::Service,
    input: iokit::Service,
    power: iokit::Service,
    held: Option<File>,
}

/// The light of the Touch Bar, on Macs that have one.
fn panel() -> Option<iokit::Service> {
    iokit::services("AppleARMBacklight").into_iter().find(|s| {
        let mut parent = 0;
        let mut name = [0 as c_char; 128];
        // SAFETY: a live entry; the name has the fixed size of io_name_t and the parent is released.
        unsafe {
            if IORegistryEntryGetParentEntry(s.0, c"IOService".as_ptr(), &mut parent) != 0 {
                return false;
            }
            let parent = iokit::Service(parent);
            IORegistryEntryGetName(parent.0, name.as_mut_ptr()) == 0
                && CStr::from_ptr(name.as_ptr()) == c"backlight-dfr"
        }
    })
}

/// An object of a class that has all these methods.
fn client(framework: &CStr, class: &CStr, methods: &[Sel]) -> Option<Retained<AnyObject>> {
    // SAFETY: loads a framework of macOS by its full path.
    if unsafe { libc::dlopen(framework.as_ptr(), libc::RTLD_NOW) }.is_null() {
        return None;
    }
    let c = AnyClass::get(class)?;
    if methods.iter().any(|m| c.instance_method(*m).is_none()) {
        return None;
    }
    // SAFETY: every NSObject can be made this way.
    unsafe { msg_send![c, new] }
}

impl TouchBar {
    /// None without a Touch Bar, or when macOS no longer has what this needs.
    pub fn find() -> Option<Self> {
        let panel = panel()?;
        let brightness = client(
            c"/System/Library/PrivateFrameworks/CoreBrightness.framework/CoreBrightness",
            c"BrightnessSystemClient",
            &[
                sel!(copyPropertyForKey:andDisplay:),
                sel!(setProperty:withKey:andDisplay:),
            ],
        )?;
        let dimming = client(
            c"/System/Library/PrivateFrameworks/DFRBrightness.framework/DFRBrightness",
            c"DFRBrightnessClient",
            &[
                sel!(getDFRDisplayID),
                sel!(dimToStep:withPeriod:),
                sel!(dimToStep:withPeriod:andCoefficient:),
            ],
        )?;
        // SAFETY: a getter without arguments that returns an int.
        let display: i32 = unsafe { msg_send![&*dimming, getDFRDisplayID] };
        let bar = Self {
            brightness,
            dimming,
            // 0 is the main screen, which must never be touched.
            display: u64::try_from(display).ok().filter(|d| *d != 0)?,
            panel,
            input: iokit::services("IOHIDSystem").into_iter().next()?,
            power: iokit::services("IOPMrootDomain").into_iter().next()?,
            held: None,
        };
        let kind = bar.get("CBDisplayType").and_then(|v| cf::num(&v));
        (kind == Some(TOUCH_BAR)).then_some(bar)
    }

    fn get(&self, key: &str) -> Option<objc2_core_foundation::CFRetained<CFType>> {
        let key = CFString::from_str(key);
        let key: *const AnyObject = (&raw const *key).cast();
        // SAFETY: strings are the same objects in both worlds. The name starts with "copy", so the
        // caller owns what it returns, and `own` takes that over.
        unsafe {
            let v: Option<Retained<AnyObject>> =
                msg_send![&*self.brightness, copyPropertyForKey: key, andDisplay: self.display];
            cf::own(Retained::into_raw(v?).cast_const().cast())
        }
    }

    fn put(&mut self, key: &str, value: &CFType) -> bool {
        let key = CFString::from_str(key);
        let key: *const AnyObject = (&raw const *key).cast();
        let value: *const AnyObject = std::ptr::from_ref(value).cast();
        // SAFETY: property list objects are the same in both worlds and outlive the call.
        let done: Bool = unsafe {
            msg_send![&*self.brightness, setProperty: value, withKey: key, andDisplay: self.display]
        };
        done.as_bool()
    }

    fn step(&mut self, step: i64, secs: f32) {
        // SAFETY: plain numbers.
        let _: Bool = unsafe { msg_send![&*self.dimming, dimToStep: step, withPeriod: secs] };
    }

    fn step_to(&mut self, step: i64, secs: f32, part: f32) {
        // SAFETY: plain numbers.
        let _: Bool = unsafe {
            msg_send![&*self.dimming, dimToStep: step, withPeriod: secs, andCoefficient: part]
        };
    }

    /// Calls `f` on some thread whenever the panel goes on or off, for as long as the program runs.
    pub fn follow(&self, f: impl Fn() + Send + Sync + 'static) {
        extern "C" fn told(context: *mut c_void, _: u32, _: u32, _: *mut c_void) {
            // SAFETY: the box below is never freed.
            let f = unsafe { &*context.cast::<Box<dyn Fn() + Send + Sync>>() };
            f();
        }
        let f: Box<Box<dyn Fn() + Send + Sync>> = Box::new(Box::new(f));
        let queue: DispatchRetained<DispatchQueue> = DispatchQueue::new("panel", None);
        let mut out = 0;
        // SAFETY: port, queue, notification and context all stay for the life of the program.
        unsafe {
            let port = IONotificationPortCreate(0);
            if port.is_null() {
                return;
            }
            IONotificationPortSetDispatchQueue(port, &raw const *queue);
            IOServiceAddInterestNotification(
                port,
                self.panel.0,
                c"IOGeneralInterest".as_ptr(),
                told,
                Box::into_raw(f).cast(),
                &mut out,
            );
        }
        std::mem::forget(queue);
    }

    /// Lit by an Owl that is gone, and nobody has it now: gives it back to macOS.
    pub fn recover(&mut self) {
        if self.claim() {
            self.unclaim();
        }
    }
}

/// The same for all copies of Owl of this user, whatever folder they keep their data in.
fn lock_file() -> Option<PathBuf> {
    const OWL: &str = match option_env!("OWL_BUNDLE_ID") {
        Some(s) => s,
        None => "local.owl.app",
    };
    let mut b = [0u8; 1024];
    // SAFETY: the buffer and its length match.
    let n = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_CACHE_DIR,
            b.as_mut_ptr().cast(),
            b.len(),
        )
    };
    let dir = b.get(..n.checked_sub(1)?)?;
    let dir = PathBuf::from(std::ffi::OsStr::from_bytes(dir)).join(OWL);
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    Some(dir.join("touchbar"))
}

impl Bar for TouchBar {
    fn claim(&mut self) -> bool {
        if self.held.is_some() {
            return true;
        }
        let Some(mut f) = lock_file().and_then(|p| {
            File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(p)
                .ok()
        }) else {
            return false;
        };
        if f.try_lock().is_err() {
            return false;
        }
        let mut old = Vec::new();
        let left = f.read_to_end(&mut old).is_ok() && !old.is_empty();
        // The mark has to survive a power failure, or the bar would stay as it was.
        if !left && f.write_all(b"held").and_then(|()| f.sync_all()).is_err() {
            return false;
        }
        self.held = Some(f);
        if left {
            self.set_automatic(true);
            if !self.lit() && !self.lid_closed() {
                self.light();
            }
        }
        true
    }

    fn unclaim(&mut self) {
        if let Some(mut f) = self.held.take() {
            let _ = f.seek(SeekFrom::Start(0));
            let _ = f.set_len(0);
            let _ = f.sync_all();
        }
    }

    fn lit(&mut self) -> bool {
        self.panel
            .sub("IOPowerManagement", "CurrentPowerState")
            .is_some_and(|s| s != 0)
    }

    fn nits(&mut self) -> i64 {
        self.panel.num("CurrentNits").unwrap_or(0)
    }

    fn idle(&mut self) -> f64 {
        self.input
            .num("HIDIdleTime")
            .map_or(0.0, |n| n as f64 / 1e9)
    }

    fn lid_closed(&mut self) -> bool {
        self.power.flag("AppleClamshellState")
    }

    fn level(&mut self) -> Option<f64> {
        let v = self.get(BRIGHTNESS)?;
        cf::float(&*cf::get(v.downcast_ref::<CFDictionary>()?, "Brightness")?)
    }

    fn shown(&mut self) -> f64 {
        // The light grows evenly from the lowest level to the highest.
        const LOWEST: f64 = 12.0;
        const HIGHEST: f64 = 357.0;
        ((self.nits() as f64 - LOWEST) / (HIGHEST - LOWEST)).clamp(0.0, 1.0)
    }

    fn automatic(&mut self) -> bool {
        self.get(AUTOMATIC).is_some_and(|v| match cf::num(&v) {
            Some(n) => n != 0,
            None => cf::truth(&v),
        })
    }

    fn set_automatic(&mut self, on: bool) -> bool {
        self.put(AUTOMATIC, CFBoolean::new(on).as_ref())
    }

    fn set_level(&mut self, level: f64) -> bool {
        let (key, value) = (
            CFString::from_str("Brightness"),
            CFNumber::new_f64(level.clamp(0.0, 1.0)),
        );
        let d = CFDictionary::from_slices(&[&*key], &[&*value]);
        self.put(BRIGHTNESS, d.as_ref())
    }

    fn light(&mut self) {
        // Through step 2, or a fade that macOS has begun goes on.
        if self.lit() {
            self.step_to(2, 0.0, 1.0);
        }
        self.step(1, 0.0);
    }

    fn dim(&mut self, secs: f32, part: f32) {
        self.step_to(2, secs, part);
    }

    fn switch_off(&mut self, secs: f32) {
        self.step(4, secs);
    }
}

/// How long the Mac was awake and asleep since it started.
pub fn moment() -> Moment {
    let read = |clock| {
        let mut t = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: a valid clock and a writable timespec.
        unsafe { libc::clock_gettime(clock, &mut t) };
        t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
    };
    let awake = read(libc::CLOCK_UPTIME_RAW);
    Moment {
        awake,
        // On macOS this clock goes on during sleep.
        slept: read(libc::CLOCK_MONOTONIC_RAW) - awake,
    }
}
