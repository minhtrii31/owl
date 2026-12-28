//! Low-level macOS probes for usage recording. Every private or undocumented
//! interface is isolated here and reports nothing when missing.
use super::{cf, iokit};
use objc2_core_foundation::{CFArray, CFDictionary, CFType};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

unsafe extern "C" {
    fn mach_timebase_info(i: *mut [u32; 2]) -> i32;
    fn mach_absolute_time() -> u64;
    fn mach_continuous_time() -> u64;
    fn IORegistryEntryGetChildIterator(
        entry: u32,
        plane: *const libc::c_char,
        iter: *mut u32,
    ) -> i32;
    fn IOIteratorNext(iter: u32) -> u32;
    fn IOObjectRelease(obj: u32) -> i32;
    fn IOPMCopyAssertionsByProcess(out: *mut *const CFDictionary) -> i32;
    fn CGDisplayIsAsleep(display: u32) -> i32;
    fn CGGetActiveDisplayList(max: u32, active: *mut u32, count: *mut u32) -> i32;
    fn CGEventSourceCounterForEventType(state: i32, kind: u32) -> u32;
    fn CGWindowListCopyWindowInfo(option: u32, relative: u32) -> *const CFArray;
    fn CGSessionCopyCurrentDictionary() -> *const CFDictionary;
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyDataSize(
        object: u32,
        addr: *const AudioObjectPropertyAddress,
        qualifier_size: u32,
        qualifier: *const libc::c_void,
        out_size: *mut u32,
    ) -> i32;
    fn AudioObjectGetPropertyData(
        object: u32,
        addr: *const AudioObjectPropertyAddress,
        qualifier_size: u32,
        qualifier: *const libc::c_void,
        io_size: *mut u32,
        out_data: *mut libc::c_void,
    ) -> i32;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioObjectPropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

fn timebase() -> f64 {
    static T: OnceLock<f64> = OnceLock::new();
    *T.get_or_init(|| {
        let mut i = [1u32, 1];
        // SAFETY: fills two 32-bit integers.
        unsafe { mach_timebase_info(&mut i) };
        f64::from(i[0]) / f64::from(i[1].max(1))
    })
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Clocks {
    /// Pauses while the Mac sleeps.
    pub awake_ns: u64,
    /// Advances while the Mac sleeps.
    pub continuous_ns: u64,
    /// Wall-clock seconds since the Unix epoch.
    pub wall_secs: f64,
}

pub fn clocks() -> Clocks {
    let tb = timebase();
    // SAFETY: plain clock queries with no preconditions.
    let (abs, cont) = unsafe { (mach_absolute_time(), mach_continuous_time()) };
    let wall_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    Clocks {
        awake_ns: (abs as f64 * tb) as u64,
        continuous_ns: (cont as f64 * tb) as u64,
        wall_secs,
    }
}

/// Process metadata returned by a single `sysctl KERN_PROC_ALL` call.
#[derive(Clone, Debug)]
pub struct ProcRow {
    pub pid: i32,
    pub ppid: i32,
    pub uid: u32,
    pub start_sec: u64,
    pub start_usec: u32,
    /// First 15 letters of the program's name, padded with zeros.
    pub comm: [u8; 16],
}

/// The name in `ProcRow::comm`.
pub fn comm_name(comm: &[u8; 16]) -> String {
    let end = comm.iter().position(|&b| b == 0).unwrap_or(comm.len());
    String::from_utf8_lossy(&comm[..end]).into_owned()
}

pub fn procs_all() -> Vec<ProcRow> {
    const KINFO_SIZE: usize = 648;
    const OFF_START_SEC: usize = 0;
    const OFF_START_USEC: usize = 8;
    const OFF_PID: usize = 40;
    const OFF_COMM: usize = 243;
    const OFF_UID: usize = 420;
    const OFF_PPID: usize = 560;

    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_ALL];
    let mut len = 0usize;
    // SAFETY: queries required buffer length without writing.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || len == 0
    {
        return Vec::new();
    }
    let cap = (len / KINFO_SIZE) + 64;
    let mut buf = vec![0u8; cap * KINFO_SIZE];
    let mut bytes = buf.len();
    // SAFETY: buffer holds `bytes` writable bytes matching the length passed to sysctl.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut bytes,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Vec::new();
    }
    let count = bytes / KINFO_SIZE;
    let rd_i32 = |rec: &[u8], off: usize| {
        i32::from_ne_bytes(rec[off..off + 4].try_into().unwrap_or_default())
    };
    let rd_u32 = |rec: &[u8], off: usize| {
        u32::from_ne_bytes(rec[off..off + 4].try_into().unwrap_or_default())
    };
    let rd_i64 = |rec: &[u8], off: usize| {
        i64::from_ne_bytes(rec[off..off + 8].try_into().unwrap_or_default())
    };
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let rec = &buf[i * KINFO_SIZE..(i + 1) * KINFO_SIZE];
        let pid = rd_i32(rec, OFF_PID);
        if pid <= 0 {
            continue;
        }
        let mut comm = [0u8; 16];
        comm.copy_from_slice(&rec[OFF_COMM..OFF_COMM + 16]);
        out.push(ProcRow {
            pid,
            ppid: rd_i32(rec, OFF_PPID),
            uid: rd_u32(rec, OFF_UID),
            start_sec: rd_i64(rec, OFF_START_SEC).max(0) as u64,
            start_usec: rd_i32(rec, OFF_START_USEC).max(0) as u32,
            comm,
        });
    }
    out
}

/// Full layout of macOS `struct rusage_info_v6` (464 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
struct RusageInfoV6 {
    ri_uuid: [u8; 16],
    ri_user_time: u64,
    ri_system_time: u64,
    ri_pkg_idle_wkups: u64,
    ri_interrupt_wkups: u64,
    ri_pageins: u64,
    ri_wired_size: u64,
    ri_resident_size: u64,
    ri_phys_footprint: u64,
    ri_proc_start_abstime: u64,
    ri_proc_exit_abstime: u64,
    ri_child_user_time: u64,
    ri_child_system_time: u64,
    ri_child_pkg_idle_wkups: u64,
    ri_child_interrupt_wkups: u64,
    ri_child_pageins: u64,
    ri_child_elapsed_abstime: u64,
    ri_diskio_bytesread: u64,
    ri_diskio_byteswritten: u64,
    ri_cpu_time_qos_default: u64,
    ri_cpu_time_qos_maintenance: u64,
    ri_cpu_time_qos_background: u64,
    ri_cpu_time_qos_utility: u64,
    ri_cpu_time_qos_legacy: u64,
    ri_cpu_time_qos_user_initiated: u64,
    ri_cpu_time_qos_user_interactive: u64,
    ri_billed_system_time: u64,
    ri_serviced_system_time: u64,
    ri_logical_writes: u64,
    ri_lifetime_max_phys_footprint: u64,
    ri_instructions: u64,
    ri_cycles: u64,
    ri_billed_energy: u64,
    ri_serviced_energy: u64,
    ri_interval_max_phys_footprint: u64,
    ri_runnable_time: u64,
    ri_flags: u64,
    ri_user_ptime: u64,
    ri_system_ptime: u64,
    ri_pinstructions: u64,
    ri_pcycles: u64,
    ri_energy_nj: u64,
    ri_penergy_nj: u64,
    ri_secure_time_in_system: u64,
    ri_secure_ptime_in_system: u64,
    ri_neural_footprint: u64,
    ri_lifetime_max_neural_footprint: u64,
    ri_interval_max_neural_footprint: u64,
    ri_conclave_footprint: u64,
    ri_page_wait_time_mach: u64,
    ri_page_cache_hits: u64,
    ri_reserved: [u64; 6],
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Rusage {
    pub cpu_ns: u64,
    pub pcpu_ns: u64,
    pub energy_nj: u64,
    pub penergy_nj: u64,
    pub wakeups: u64,
    pub footprint: u64,
    pub max_footprint: u64,
    pub disk_read: u64,
    pub disk_write: u64,
    pub start_abs_ns: u64,
    pub child_cpu_ns: u64,
    pub child_wakeups: u64,
    pub billed_sys_ns: u64,
    pub serviced_sys_ns: u64,
}

pub fn rusage_v6(pid: i32) -> Option<Rusage> {
    const RUSAGE_INFO_V6: i32 = 6;
    const _: () = assert!(size_of::<RusageInfoV6>() == 464);
    // SAFETY: RusageInfoV6 is plain zero-init data matching flavor 6 exactly.
    let mut r: RusageInfoV6 = unsafe { std::mem::zeroed() };
    // SAFETY: buffer size matches RUSAGE_INFO_V6.
    if unsafe { libc::proc_pid_rusage(pid, RUSAGE_INFO_V6, (&raw mut r).cast()) } != 0 {
        return None;
    }
    let tb = timebase();
    let to_ns = |t: u64| (t as f64 * tb) as u64;
    Some(Rusage {
        cpu_ns: to_ns(r.ri_user_time.saturating_add(r.ri_system_time)),
        pcpu_ns: to_ns(r.ri_user_ptime.saturating_add(r.ri_system_ptime)),
        energy_nj: r.ri_energy_nj,
        penergy_nj: r.ri_penergy_nj,
        wakeups: r.ri_pkg_idle_wkups.saturating_add(r.ri_interrupt_wkups),
        footprint: r.ri_phys_footprint,
        max_footprint: r.ri_lifetime_max_phys_footprint,
        disk_read: r.ri_diskio_bytesread,
        disk_write: r.ri_diskio_byteswritten,
        start_abs_ns: to_ns(r.ri_proc_start_abstime),
        child_cpu_ns: to_ns(r.ri_child_user_time.saturating_add(r.ri_child_system_time)),
        child_wakeups: r
            .ri_child_pkg_idle_wkups
            .saturating_add(r.ri_child_interrupt_wkups),
        billed_sys_ns: to_ns(r.ri_billed_system_time),
        serviced_sys_ns: to_ns(r.ri_serviced_system_time),
    })
}

pub type GpuMap = HashMap<(i32, u64), u64>;

/// Per-user-client accumulated GPU time (nanoseconds) and peak device utilization %
/// from a single `IOAccelerator` scan.
pub fn gpu_snapshot() -> (Option<GpuMap>, Option<f64>) {
    let accs = iokit::services("IOAccelerator");
    if accs.is_empty() {
        return (None, None);
    }
    let mut out = HashMap::new();
    let mut util: Option<f64> = None;
    for acc in accs {
        if let Some(p) = acc.sub("PerformanceStatistics", "Device Utilization %") {
            let pf = p as f64;
            util = Some(util.map_or(pf, |u| u.max(pf)));
        }
        let mut iter = 0u32;
        // SAFETY: IOService plane name is NUL-terminated; iter is released below.
        let rc =
            unsafe { IORegistryEntryGetChildIterator(acc.0, c"IOService".as_ptr(), &mut iter) };
        if rc != 0 {
            continue;
        }
        loop {
            // SAFETY: iter is valid until released.
            let raw = unsafe { IOIteratorNext(iter) };
            if raw == 0 {
                break;
            }
            let child = iokit::Service(raw);
            let Some(entry_id) = child.entry_id() else {
                continue;
            };
            let Some(creator) = child.text("IOUserClientCreator") else {
                continue;
            };
            let Some(pid) = parse_creator_pid(&creator) else {
                continue;
            };
            let Some(usage) = child.get("AppUsage") else {
                continue;
            };
            let total: u64 = cf::items(&usage)
                .into_iter()
                .filter_map(|item| {
                    let dict = item.downcast_ref::<CFDictionary>()?;
                    cf::num(&*cf::get(dict, "accumulatedGPUTime")?)
                        .filter(|v| *v >= 0)
                        .map(|v| v as u64)
                })
                .sum();
            if total > 0 {
                out.insert((pid, entry_id), total);
            }
        }
        // SAFETY: iter was created by IORegistryEntryGetChildIterator.
        unsafe { IOObjectRelease(iter) };
    }
    (Some(out), util)
}

/// Per-user-client accumulated GPU time (nanoseconds) from `IOAccelerator` children.
/// Keyed by `(pid, registry_entry_id)` so recreating a client does not masquerade as a reset.
pub fn gpu_usage() -> Option<GpuMap> {
    gpu_snapshot().0
}

fn parse_creator_pid(s: &str) -> Option<i32> {
    let rest = s.strip_prefix("pid ")?;
    let digits = rest.split([',', ' ']).next()?;
    digits.parse::<i32>().ok().filter(|p| *p > 0)
}

/// Raw monotonic HID event counters. Only event counts are read; never which key or button.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HidCounters {
    pub move_: u32,
    pub drag: u32,
    pub scroll: u32,
    pub click: u32,
    pub key: u32,
}

pub fn hid_counters() -> HidCounters {
    // kCGEventSourceStateHIDSystemState = 1 ignores synthetic session-level events.
    const HID_STATE: i32 = 1;
    // CGEventType constants from CoreGraphics.
    const LEFT_MOUSE_DOWN: u32 = 1;
    const RIGHT_MOUSE_DOWN: u32 = 3;
    const MOUSE_MOVED: u32 = 5;
    const LEFT_MOUSE_DRAGGED: u32 = 6;
    const RIGHT_MOUSE_DRAGGED: u32 = 7;
    const KEY_DOWN: u32 = 10;
    const SCROLL_WHEEL: u32 = 22;
    const OTHER_MOUSE_DOWN: u32 = 25;
    const OTHER_MOUSE_DRAGGED: u32 = 27;

    let get = |k: u32| {
        // SAFETY: stateless CoreGraphics counter query requiring no permission.
        unsafe { CGEventSourceCounterForEventType(HID_STATE, k) }
    };
    HidCounters {
        move_: get(MOUSE_MOVED),
        drag: get(LEFT_MOUSE_DRAGGED)
            .wrapping_add(get(RIGHT_MOUSE_DRAGGED))
            .wrapping_add(get(OTHER_MOUSE_DRAGGED)),
        scroll: get(SCROLL_WHEEL),
        click: get(LEFT_MOUSE_DOWN)
            .wrapping_add(get(RIGHT_MOUSE_DOWN))
            .wrapping_add(get(OTHER_MOUSE_DOWN)),
        key: get(KEY_DOWN),
    }
}

/// PIDs currently outputting audio via CoreAudio. Returns `None` if unavailable.
pub fn audio_output_pids() -> Option<HashSet<i32>> {
    const SYSTEM_OBJ: u32 = 1;
    const SCOPE_GLOBAL: u32 = u32::from_be_bytes(*b"glob");
    const PROCESS_LIST: u32 = u32::from_be_bytes(*b"prs#");
    const PROC_PID: u32 = u32::from_be_bytes(*b"ppid");
    const PROC_RUNNING_OUT: u32 = u32::from_be_bytes(*b"piro");

    let addr = AudioObjectPropertyAddress {
        selector: PROCESS_LIST,
        scope: SCOPE_GLOBAL,
        element: 0,
    };
    let mut size = 0u32;
    // SAFETY: queries property size from CoreAudio system object.
    if unsafe { AudioObjectGetPropertyDataSize(SYSTEM_OBJ, &addr, 0, std::ptr::null(), &mut size) }
        != 0
    {
        return None;
    }
    if size == 0 {
        return Some(HashSet::new());
    }
    let count = size as usize / size_of::<u32>();
    let mut objs = vec![0u32; count];
    // SAFETY: buffer matches `size` in bytes.
    if unsafe {
        AudioObjectGetPropertyData(
            SYSTEM_OBJ,
            &addr,
            0,
            std::ptr::null(),
            &mut size,
            objs.as_mut_ptr().cast(),
        )
    } != 0
    {
        return None;
    }
    objs.truncate(size as usize / size_of::<u32>());
    let mut playing = HashSet::new();
    for obj in objs {
        let mut out_flag = 0u32;
        let mut osz = size_of::<u32>() as u32;
        let oa = AudioObjectPropertyAddress {
            selector: PROC_RUNNING_OUT,
            scope: SCOPE_GLOBAL,
            element: 0,
        };
        // SAFETY: reads a 4-byte UInt32 output flag.
        let ok = unsafe {
            AudioObjectGetPropertyData(
                obj,
                &oa,
                0,
                std::ptr::null(),
                &mut osz,
                (&raw mut out_flag).cast(),
            )
        } == 0;
        if !ok || out_flag == 0 {
            continue;
        }
        let mut pid = 0i32;
        let mut psz = size_of::<i32>() as u32;
        let pa = AudioObjectPropertyAddress {
            selector: PROC_PID,
            scope: SCOPE_GLOBAL,
            element: 0,
        };
        // SAFETY: reads a 4-byte pid_t.
        if unsafe {
            AudioObjectGetPropertyData(
                obj,
                &pa,
                0,
                std::ptr::null(),
                &mut psz,
                (&raw mut pid).cast(),
            )
        } == 0
            && pid > 0
        {
            playing.insert(pid);
        }
    }
    Some(playing)
}

/// PIDs holding active sleep-prevention assertions. Uses `AssertionOnBehalfOfPID`
/// when macOS names the process it acts for.
pub fn assertion_pids() -> Option<HashSet<i32>> {
    const KEEP_AWAKE: &[&str] = &[
        "PreventUserIdleSystemSleep",
        "PreventUserIdleDisplaySleep",
        "NoDisplaySleepAssertion",
        "NoIdleSleepAssertion",
        "PreventSystemSleep",
    ];
    let mut ptr: *const CFDictionary = std::ptr::null();
    // SAFETY: IOPMCopyAssertionsByProcess returns a +1 CFDictionary on success.
    if unsafe { IOPMCopyAssertionsByProcess(&mut ptr) } != 0 || ptr.is_null() {
        return None;
    }
    // SAFETY: owned +1 CF object wrapped immediately.
    let dict = unsafe { cf::own(ptr.cast())? };
    let dict = dict.downcast_ref::<CFDictionary>()?;
    let mut out = HashSet::new();
    let count = dict.count();
    if count <= 0 {
        return Some(out);
    }
    let mut keys: Vec<*const std::ffi::c_void> = vec![std::ptr::null(); count as usize];
    let mut vals: Vec<*const std::ffi::c_void> = vec![std::ptr::null(); count as usize];
    // SAFETY: arrays hold `count` pointers and remain borrowed while `dict` is alive.
    unsafe { dict.keys_and_values(keys.as_mut_ptr(), vals.as_mut_ptr()) };
    for (kp, vp) in keys.into_iter().zip(vals) {
        if kp.is_null() || vp.is_null() {
            continue;
        }
        // SAFETY: keys and values in IOPMCopyAssertionsByProcess are CFType objects owned by `dict`.
        let k = unsafe { &*kp.cast::<CFType>() };
        // SAFETY: same as above.
        let v = unsafe { &*vp.cast::<CFType>() };
        let Some(owner_pid) = cf::num(k).filter(|p| *p > 0).map(|p| p as i32) else {
            continue;
        };
        for item in cf::items(v) {
            let Some(d) = item.downcast_ref::<CFDictionary>() else {
                continue;
            };
            let level = cf::get(d, "AssertLevel")
                .and_then(|x| cf::num(&x))
                .unwrap_or(0);
            if level <= 0 {
                continue;
            }
            let ty = cf::get(d, "AssertType")
                .and_then(|x| cf::text(&x))
                .unwrap_or_default();
            if !KEEP_AWAKE.contains(&ty.as_str()) {
                continue;
            }
            let target = cf::get(d, "AssertionOnBehalfOfPID")
                .and_then(|x| cf::num(&x))
                .filter(|p| *p > 0)
                .map_or(owner_pid, |p| p as i32);
            out.insert(target);
        }
    }
    Some(out)
}

/// The app in front.
pub fn front_pid() -> Option<i32> {
    objc2::rc::autoreleasepool(|_| {
        objc2_app_kit::NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .map(|a| a.processIdentifier())
            .filter(|p| *p > 0)
    })
}

/// Apps with normal windows on the screen. Titles are never read or requested.
pub fn visible_pids() -> HashSet<i32> {
    let mut pids = HashSet::new();
    // kCGWindowListOptionOnScreenOnly (1 << 0) | kCGWindowListExcludeDesktopElements (1 << 4)
    const OPTS: u32 = 1 | 16;
    // SAFETY: returns a +1 CFArray or null; reads only PID, layer, alpha and bounds size.
    if let Some(arr) = unsafe { cf::own(CGWindowListCopyWindowInfo(OPTS, 0).cast()) } {
        for item in cf::items(&arr) {
            let Some(d) = item.downcast_ref::<CFDictionary>() else {
                continue;
            };
            let layer = cf::get(d, "kCGWindowLayer")
                .and_then(|v| cf::num(&v))
                .unwrap_or(-1);
            if layer != 0 {
                continue;
            }
            let alpha = cf::get(d, "kCGWindowAlpha")
                .and_then(|v| cf::float(&v))
                .unwrap_or(1.0);
            if alpha <= 0.01 {
                continue;
            }
            let big_enough = cf::get(d, "kCGWindowBounds")
                .and_then(|b| {
                    let b = b.downcast_ref::<CFDictionary>()?;
                    let w = cf::float(&*cf::get(b, "Width")?)?;
                    let h = cf::float(&*cf::get(b, "Height")?)?;
                    Some(w >= 32.0 && h >= 32.0)
                })
                .unwrap_or(true);
            if !big_enough {
                continue;
            }
            if let Some(pid) = cf::get(d, "kCGWindowOwnerPID")
                .and_then(|v| cf::num(&v))
                .filter(|p| *p > 0)
            {
                pids.insert(pid as i32);
            }
        }
    }
    pids
}

/// True when all active displays are asleep, or no active display exists.
pub fn display_asleep() -> bool {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    // SAFETY: writes at most 16 display IDs into `ids`.
    let rc = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if rc != 0 || count == 0 {
        return true;
    }
    let slice = &ids[..(count as usize).min(ids.len())];
    // SAFETY: each ID came from CGGetActiveDisplayList.
    slice.iter().all(|d| unsafe { CGDisplayIsAsleep(*d) != 0 })
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SessionState {
    pub on_console: bool,
    pub screen_locked: bool,
}

pub fn session_state() -> SessionState {
    // SAFETY: returns a +1 CFDictionary or null.
    let Some(raw) = (unsafe { cf::own(CGSessionCopyCurrentDictionary().cast()) }) else {
        return SessionState {
            on_console: true,
            screen_locked: false,
        };
    };
    let Some(d) = raw.downcast_ref::<CFDictionary>() else {
        return SessionState {
            on_console: true,
            screen_locked: false,
        };
    };
    let on_console = cf::get(d, "kCGSSessionOnConsoleKey").is_none_or(|v| cf::truth(&v));
    let screen_locked = cf::get(d, "CGSSessionScreenIsLocked").is_some_and(|v| cf::truth(&v));
    SessionState {
        on_console,
        screen_locked,
    }
}

/// Releases unused freed pages from the default allocator zones back to macOS.
pub fn release_malloc_pressure() {
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: usize) -> usize;
    }
    // SAFETY: passing null targets all zones with goal 0 (reclaim all fully empty pages).
    unsafe {
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
}

/// Today's full-charge battery energy in watt-hours, when available.
pub fn battery_wh() -> Option<f64> {
    let s = iokit::services("AppleSmartBattery").into_iter().next()?;
    if !s.flag("BatteryInstalled") {
        return None;
    }
    let mah = s
        .sub("BatteryData", "AppleRawMaxCapacity")
        .or_else(|| s.sub("BatteryData", "FullChargeCapacity"))
        .or_else(|| s.num("NominalChargeCapacity"))
        .filter(|v| *v > 100)? as f64;
    let mv = s
        .num("Voltage")
        .or_else(|| s.num("AppleRawBatteryVoltage"))
        .filter(|v| *v > 1000)? as f64;
    let wh = mah * mv / 1e6;
    (wh.is_finite() && (5.0..500.0).contains(&wh)).then_some(wh)
}

/// Lets the calling thread give way to all others.
pub fn run_in_background() {
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, priority: i32) -> i32;
    }
    const QOS_CLASS_UTILITY: u32 = 0x11;
    // SAFETY: changes only the calling thread.
    unsafe { pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0) };
}

/// Reads the Mach-O `LC_UUID` of an executable (preferring arm64 inside universal binaries),
/// falling back to a short SHA-256 fingerprint for scripts or non-Mach-O executables.
pub fn exe_build_id(path: &Path) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut head = [0u8; 64 * 1024];
    let n = read_up_to(&mut f, &mut head);
    if n < 4 {
        return None;
    }
    if let Some(uuid) = parse_macho_uuid(&head[..n], &mut f) {
        return Some(uuid);
    }
    // Fallback for scripts or non-Mach-O files: content hash prefix + size.
    Some(short_sha256(&head[..n], meta.len()))
}

fn read_up_to(f: &mut File, buf: &mut [u8]) -> usize {
    let mut total = 0;
    while total < buf.len() {
        match f.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(k) => total += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    total
}

fn parse_macho_uuid(head: &[u8], file: &mut File) -> Option<String> {
    use std::io::{Seek, SeekFrom};
    const MH_MAGIC_64: u32 = 0xfeed_facf;
    const FAT_MAGIC: u32 = 0xcafe_babe;
    const FAT_CIGAM: u32 = 0xbeba_feca;
    const CPU_TYPE_ARM64: u32 = 0x0100_000c;
    const LC_UUID: u32 = 0x1b;

    let slice_uuid = |b: &[u8]| -> Option<String> {
        if b.len() < 32 {
            return None;
        }
        let magic = u32::from_le_bytes(b[0..4].try_into().ok()?);
        if magic != MH_MAGIC_64 {
            return None;
        }
        let ncmds = u32::from_le_bytes(b[16..20].try_into().ok()?) as usize;
        let mut off = 32usize;
        for _ in 0..ncmds.min(256) {
            if off + 8 > b.len() {
                break;
            }
            let cmd = u32::from_le_bytes(b[off..off + 4].try_into().ok()?);
            let cmdsize = u32::from_le_bytes(b[off + 4..off + 8].try_into().ok()?) as usize;
            if cmdsize < 8 || off + cmdsize > b.len() {
                break;
            }
            if cmd == LC_UUID && cmdsize >= 24 {
                let u = &b[off + 8..off + 24];
                return Some(format!(
                    "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                    u[0],
                    u[1],
                    u[2],
                    u[3],
                    u[4],
                    u[5],
                    u[6],
                    u[7],
                    u[8],
                    u[9],
                    u[10],
                    u[11],
                    u[12],
                    u[13],
                    u[14],
                    u[15]
                ));
            }
            off += cmdsize;
        }
        None
    };

    let magic_be = u32::from_be_bytes(head.get(0..4)?.try_into().ok()?);
    if magic_be == FAT_MAGIC || magic_be == FAT_CIGAM {
        let narch = u32::from_be_bytes(head.get(4..8)?.try_into().ok()?) as usize;
        let mut chosen_offset = None;
        for i in 0..narch.min(8) {
            let base = 8 + i * 20;
            let cputype = u32::from_be_bytes(head.get(base..base + 4)?.try_into().ok()?);
            let offset = u32::from_be_bytes(head.get(base + 8..base + 12)?.try_into().ok()?) as u64;
            if chosen_offset.is_none() || cputype == CPU_TYPE_ARM64 {
                chosen_offset = Some(offset);
                if cputype == CPU_TYPE_ARM64 {
                    break;
                }
            }
        }
        let off = chosen_offset?;
        file.seek(SeekFrom::Start(off)).ok()?;
        let mut slice = [0u8; 64 * 1024];
        let n = read_up_to(file, &mut slice);
        return slice_uuid(&slice[..n]);
    }
    slice_uuid(head)
}

fn short_sha256(head: &[u8], file_len: u64) -> String {
    unsafe extern "C" {
        fn CC_SHA256(data: *const libc::c_void, len: u32, md: *mut u8) -> *mut u8;
    }
    let mut input = Vec::with_capacity(head.len() + 8);
    input.extend_from_slice(&file_len.to_le_bytes());
    input.extend_from_slice(head);
    let mut digest = [0u8; 32];
    // SAFETY: input pointer/len and 32-byte digest output are valid.
    unsafe {
        CC_SHA256(
            input.as_ptr().cast::<libc::c_void>(),
            input.len() as u32,
            digest.as_mut_ptr(),
        );
    }
    format!(
        "sha:{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agx_creator_pid() {
        assert_eq!(parse_creator_pid("pid 403, WindowServer"), Some(403));
        assert_eq!(parse_creator_pid("pid 12345"), Some(12345));
        assert_eq!(parse_creator_pid("pid 0, kernel"), None);
        assert_eq!(parse_creator_pid("other"), None);
    }

    #[test]
    fn reads_own_rusage_and_build_uuid() {
        let me = std::process::id() as i32;
        let r = rusage_v6(me).unwrap();
        // Other tests take memory meanwhile, so the highest is read after the current one.
        let most = rusage_v6(me).unwrap().max_footprint;
        assert!(r.footprint > 0 && most >= r.footprint);
        assert!(r.cpu_ns > 0 && r.start_abs_ns > 0);
        let exe = std::env::current_exe().unwrap();
        let id = exe_build_id(&exe).unwrap();
        assert!(id.len() >= 12, "{id}");
        // Mach-O test binary should carry a 36-char UUID.
        assert_eq!(id.len(), 36, "{id}");
    }

    #[test]
    fn lists_all_processes_including_root() {
        let list = procs_all();
        assert!(list.iter().any(|p| p.pid == 1 && p.uid == 0));
        let me = std::process::id() as i32;
        assert!(list.iter().any(|p| p.pid == me));
    }
}
