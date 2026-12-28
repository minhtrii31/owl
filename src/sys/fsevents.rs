//! File system change notifications. Idle cost is practically zero: the kernel
//! reports changes in batches, and history since a given event can be replayed.
use objc2_core_foundation::{CFArray, CFRetained, CFString};
use std::ffi::{CStr, OsStr, c_char, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

pub const MUST_SCAN: u32 = 0x1;
pub const CREATED: u32 = 0x100;
pub const REMOVED: u32 = 0x200;
pub const RENAMED: u32 = 0x800;
pub const MODIFIED: u32 = 0x1000;
pub const HISTORY_DONE: u32 = 0x10;

#[derive(Clone, Debug)]
pub struct Event {
    pub path: PathBuf,
    pub flags: u32,
    pub id: u64,
}

type Handler = Box<dyn Fn(Vec<Event>) + Send + 'static>;
type Callback = unsafe extern "C" fn(
    *const c_void,
    *mut c_void,
    usize,
    *const *const c_char,
    *const u32,
    *const u64,
);

#[repr(C)]
struct Context {
    version: isize,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    describe: *const c_void,
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn FSEventStreamCreate(
        a: *const c_void,
        cb: Callback,
        c: *const Context,
        paths: *const CFArray,
        since: u64,
        latency: f64,
        flags: u32,
    ) -> *mut c_void;
    fn FSEventStreamSetDispatchQueue(s: *mut c_void, q: *mut c_void);
    fn FSEventStreamStart(s: *mut c_void) -> u8;
    fn FSEventStreamFlushSync(s: *mut c_void);
    fn FSEventStreamStop(s: *mut c_void);
    fn FSEventStreamInvalidate(s: *mut c_void);
    fn FSEventStreamRelease(s: *mut c_void);
    fn FSEventsGetCurrentEventId() -> u64;
}
unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
    fn dispatch_release(q: *mut c_void);
    fn dispatch_sync_f(q: *mut c_void, ctx: *mut c_void, f: extern "C" fn(*mut c_void));
}

pub fn now() -> u64 {
    // SAFETY: no arguments.
    unsafe { FSEventsGetCurrentEventId() }
}

pub struct Watcher {
    stream: *mut c_void,
    queue: *mut c_void,
    handler: *mut Handler,
}

// SAFETY: the stream is only touched through thread-safe calls, the handler is Send.
unsafe impl Send for Watcher {}

unsafe extern "C" fn deliver(
    _: *const c_void,
    info: *mut c_void,
    n: usize,
    paths: *const *const c_char,
    flags: *const u32,
    ids: *const u64,
) {
    // SAFETY: FSEvents passes arrays of `n` elements; `info` is the boxed handler, alive until the stream is released.
    let (h, ev) = unsafe {
        let ev = (0..n)
            .map(|i| Event {
                path: PathBuf::from(OsStr::from_bytes(CStr::from_ptr(*paths.add(i)).to_bytes())),
                flags: *flags.add(i),
                id: *ids.add(i),
            })
            .collect();
        (&*info.cast::<Handler>(), ev)
    };
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h(ev)));
}

impl Watcher {
    /// Watches folders and everything below them. `since` replays older events; `None` starts now.
    pub fn new(
        dirs: &[&Path],
        since: Option<u64>,
        latency: f64,
        own_changes: bool,
        f: impl Fn(Vec<Event>) + Send + 'static,
    ) -> Option<Self> {
        let s: Vec<CFRetained<CFString>> = dirs
            .iter()
            .map(|d| CFString::from_str(&d.to_string_lossy()))
            .collect();
        let a = CFArray::from_retained_objects(&s);
        let handler = Box::into_raw(Box::new(Box::new(f) as Handler));
        let c = Context {
            version: 0,
            info: handler.cast(),
            retain: std::ptr::null(),
            release: std::ptr::null(),
            describe: std::ptr::null(),
        };
        // File events, plus "ignore changes made by this process" where asked.
        let flags = 0x10 | if own_changes { 0 } else { 0x8 };
        // SAFETY: arguments outlive the call; the stream retains the array.
        unsafe {
            let stream = FSEventStreamCreate(
                std::ptr::null(),
                deliver,
                &c,
                (&raw const *a).cast(),
                since.unwrap_or(u64::MAX),
                latency,
                flags,
            );
            if stream.is_null() {
                drop(Box::from_raw(handler));
                return None;
            }
            let queue = dispatch_queue_create(c"local.owl.fsevents".as_ptr(), std::ptr::null());
            FSEventStreamSetDispatchQueue(stream, queue);
            let w = Self {
                stream,
                queue,
                handler,
            };
            (FSEventStreamStart(stream) != 0).then_some(w)
        }
    }

    /// Delivers everything that happened up to now before returning.
    pub fn flush(&self) {
        // SAFETY: the stream is running.
        unsafe { FSEventStreamFlushSync(self.stream) };
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        extern "C" fn nothing(_: *mut c_void) {}
        // SAFETY: after invalidation no new callback starts; draining the queue ends a running one.
        unsafe {
            FSEventStreamStop(self.stream);
            FSEventStreamInvalidate(self.stream);
            dispatch_sync_f(self.queue, std::ptr::null_mut(), nothing);
            FSEventStreamRelease(self.stream);
            dispatch_release(self.queue);
            drop(Box::from_raw(self.handler));
        }
    }
}
