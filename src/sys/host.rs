//! CPU, memory, swap and network counters from the kernel.
use super::iokit;
use serde::Serialize;
use std::ffi::{CStr, CString};

unsafe extern "C" {
    static mach_task_self_: u32;
    fn vm_deallocate(task: u32, addr: usize, size: usize) -> i32;
}

/// The host port is one right per process; asking again would only add references.
#[allow(deprecated)] // libc points to another crate for the same function
fn host() -> u32 {
    static H: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    // SAFETY: no arguments.
    *H.get_or_init(|| unsafe { libc::mach_host_self() })
}

/// Busy and total ticks of every core since the Mac started.
pub fn cpu_ticks() -> Vec<(u64, u64)> {
    let (mut n, mut info, mut len) = (0u32, std::ptr::null_mut::<i32>(), 0u32);
    // SAFETY: the kernel allocates an array of `len` integers, freed below.
    unsafe {
        if libc::host_processor_info(host(), 2, &mut n, &mut info, &mut len) != 0 || info.is_null()
        {
            return Vec::new();
        }
        let t = std::slice::from_raw_parts(info.cast::<u32>(), len as usize);
        // user, system, idle, nice
        let v = t.as_chunks::<4>().0.iter().map(|c| {
            let busy = u64::from(c[0]) + u64::from(c[1]) + u64::from(c[3]);
            (busy, busy + u64::from(c[2]))
        });
        let v = v.collect();
        vm_deallocate(mach_task_self_, info as usize, len as usize * 4);
        v
    }
}

fn raw<T: Copy>(name: &str) -> Option<T> {
    let c = CString::new(name).ok()?;
    // SAFETY: the buffer has the size passed; a shorter answer is rejected.
    unsafe {
        let mut v: T = std::mem::zeroed();
        let mut n = size_of::<T>();
        (libc::sysctlbyname(
            c.as_ptr(),
            (&raw mut v).cast(),
            &mut n,
            std::ptr::null_mut(),
            0,
        ) == 0
            && n == size_of::<T>())
        .then_some(v)
    }
}

pub fn number(name: &str) -> Option<u64> {
    raw::<u64>(name).or_else(|| raw::<u32>(name).map(u64::from))
}

pub fn text(name: &str) -> Option<String> {
    let c = CString::new(name).ok()?;
    let mut b = [0u8; 256];
    let mut n = b.len();
    // SAFETY: buffer and size match.
    let r = unsafe {
        libc::sysctlbyname(
            c.as_ptr(),
            b.as_mut_ptr().cast(),
            &mut n,
            std::ptr::null_mut(),
            0,
        )
    };
    (r == 0)
        .then(|| {
            CStr::from_bytes_until_nul(&b)
                .ok()
                .map(|s| s.to_string_lossy().into_owned())
        })
        .flatten()
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Memory {
    pub total: u64,
    /// App memory, wired and compressed: what Activity Monitor calls Memory Used.
    pub used: u64,
    pub app: u64,
    pub wired: u64,
    pub compressed: u64,
    pub cached: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    pub pressure: Pressure,
}

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
pub enum Pressure {
    #[default]
    Unknown,
    Normal,
    Warning,
    Critical,
}

pub fn memory() -> Option<Memory> {
    // SAFETY: plain data; the count tells the kernel how much fits.
    let s = unsafe {
        let mut s: libc::vm_statistics64 = std::mem::zeroed();
        let mut n = libc::HOST_VM_INFO64_COUNT;
        if libc::host_statistics64(host(), libc::HOST_VM_INFO64, (&raw mut s).cast(), &mut n) != 0 {
            return None;
        }
        s
    };
    // SAFETY: sysconf has no preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(0) as u64;
    let p = |n: u32| u64::from(n) * page;
    let swap = raw::<libc::xsw_usage>("vm.swapusage");
    let app = p(s.internal_page_count).saturating_sub(p(s.purgeable_count));
    let (wired, compressed) = (p(s.wire_count), p(s.compressor_page_count));
    Some(Memory {
        total: number("hw.memsize")?,
        used: app + wired + compressed,
        app,
        wired,
        compressed,
        cached: p(s.external_page_count) + p(s.purgeable_count),
        swap_used: swap.as_ref().map_or(0, |x| x.xsu_used),
        swap_total: swap.as_ref().map_or(0, |x| x.xsu_total),
        pressure: match number("kern.memorystatus_vm_pressure_level") {
            Some(4) => Pressure::Critical,
            Some(2) => Pressure::Warning,
            Some(1) => Pressure::Normal,
            _ => Pressure::Unknown,
        },
    })
}

/// Bytes moved between memory and the disk since the Mac started.
pub fn swapped() -> Option<u64> {
    // SAFETY: plain data; the count tells the kernel how much fits.
    unsafe {
        let mut s: libc::vm_statistics64 = std::mem::zeroed();
        let mut n = libc::HOST_VM_INFO64_COUNT;
        if libc::host_statistics64(host(), libc::HOST_VM_INFO64, (&raw mut s).cast(), &mut n) != 0 {
            return None;
        }
        Some((s.swapins + s.swapouts) * libc::sysconf(libc::_SC_PAGESIZE).max(0) as u64)
    }
}

/// How hot the Mac is, as macOS itself judges it. From `Serious` on macOS slows the chip down.
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum Heat {
    #[default]
    Unknown,
    Nominal,
    Fair,
    Serious,
    Critical,
}

pub fn heat() -> Heat {
    use objc2_foundation::{NSProcessInfo, NSProcessInfoThermalState as T};
    if cfg!(debug_assertions) && std::env::var("OWL_PLAY").is_ok_and(|p| p == "hot") {
        return Heat::Serious;
    }
    match NSProcessInfo::processInfo().thermalState() {
        T::Nominal => Heat::Nominal,
        T::Fair => Heat::Fair,
        T::Serious => Heat::Serious,
        T::Critical => Heat::Critical,
        _ => Heat::Unknown,
    }
}

pub fn low_power() -> bool {
    objc2_foundation::NSProcessInfo::processInfo().isLowPowerModeEnabled()
}

pub fn uptime() -> u64 {
    raw::<libc::timeval>("kern.boottime")
        .map_or(0, |t| (crate::fsutil::now() - t.tv_sec).max(0) as u64)
}

pub fn load() -> [f64; 3] {
    let mut l = [0f64; 3];
    // SAFETY: room for three values.
    unsafe { libc::getloadavg(l.as_mut_ptr(), 3) };
    l
}

/// Kind of every core in the order of `cpu_ticks`, such as "Performance" or "Efficiency".
pub fn core_kinds() -> Vec<String> {
    let n = number("hw.logicalcpu").unwrap_or(0) as usize;
    let levels: Vec<(String, usize)> = (0..number("hw.nperflevels").unwrap_or(0))
        .filter_map(|i| {
            Some((
                text(&format!("hw.perflevel{i}.name"))?,
                number(&format!("hw.perflevel{i}.logicalcpu"))? as usize,
            ))
        })
        .collect();
    let mut v = vec![String::new(); n];
    for (i, k) in v.iter_mut().enumerate() {
        // The device tree says which cluster each core sits in: E, P, or M for newer middle cores.
        let Some(t) = iokit::entry(&format!("IODeviceTree:/cpus/cpu{i}"))
            .and_then(|s| s.bytes("cluster-type"))
        else {
            continue;
        };
        let first = t
            .first()
            .map(|c| (*c as char).to_string())
            .unwrap_or_default();
        *k = levels
            .iter()
            .find(|(l, _)| l.starts_with(&first))
            .map_or_else(
                || match first.as_str() {
                    "E" => "Efficiency".into(),
                    _ => levels
                        .first()
                        .map_or_else(|| "Performance".into(), |l| l.0.clone()),
                },
                |l| l.0.clone(),
            );
    }
    if v.iter().any(String::is_empty) {
        // Without a device tree: the slowest level comes first on every Apple chip so far.
        v = levels
            .iter()
            .rev()
            .flat_map(|(l, n)| std::iter::repeat_n(l.clone(), *n))
            .collect();
        v.resize(n, "Performance".into());
    }
    v
}

#[derive(Clone, Debug, Default)]
pub struct Traffic {
    pub name: String,
    pub received: u64,
    pub sent: u64,
    pub up: bool,
}

/// Byte counters of every network interface. The interface MIB is the only source that gives
/// ordinary programs all 64 bits: routing messages and getifaddrs wrap at 4 GB and round to 1 KB.
pub fn traffic() -> Vec<Traffic> {
    // SAFETY: both structures are plain data, and the kernel is told their size.
    unsafe {
        let read = |mib: &mut [i32], out: *mut libc::c_void, size: usize| {
            let (len, mut n) = (mib.len() as u32, size);
            libc::sysctl(mib.as_mut_ptr(), len, out, &mut n, std::ptr::null_mut(), 0) == 0
                && n == size
        };
        let mut last = 0i32;
        let mut mib = [
            libc::CTL_NET,
            libc::PF_LINK,
            libc::NETLINK_GENERIC,
            libc::IFMIB_SYSTEM,
            libc::IFMIB_IFCOUNT,
        ];
        if !read(&mut mib, (&raw mut last).cast(), size_of::<i32>()) {
            return Vec::new();
        }
        (1..=last)
            .filter_map(|i| {
                let mut d: libc::ifmibdata = std::mem::zeroed();
                let mut mib = [
                    libc::CTL_NET,
                    libc::PF_LINK,
                    libc::NETLINK_GENERIC,
                    libc::IFMIB_IFDATA,
                    i,
                    libc::IFDATA_GENERAL,
                ];
                // Numbers of interfaces that are gone are skipped.
                read(&mut mib, (&raw mut d).cast(), size_of::<libc::ifmibdata>()).then(|| Traffic {
                    name: CStr::from_ptr(d.ifmd_name.as_ptr())
                        .to_string_lossy()
                        .into_owned(),
                    received: d.ifmd_data.ifi_ibytes,
                    sent: d.ifmd_data.ifi_obytes,
                    up: d.ifmd_flags as i32 & (libc::IFF_UP | libc::IFF_RUNNING)
                        == libc::IFF_UP | libc::IFF_RUNNING,
                })
            })
            .collect()
    }
}

/// First address of every interface: IPv4 when there is one, else a routable IPv6 one.
pub fn addresses() -> std::collections::HashMap<String, String> {
    let mut v: std::collections::HashMap<String, String> = Default::default();
    // SAFETY: the list is walked while valid and freed once.
    unsafe {
        let mut l: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut l) != 0 {
            return v;
        }
        let mut p = l;
        while !p.is_null() {
            let i = &*p;
            p = i.ifa_next;
            if i.ifa_addr.is_null() {
                continue;
            }
            let name = CStr::from_ptr(i.ifa_name).to_string_lossy().into_owned();
            match i32::from((*i.ifa_addr).sa_family) {
                libc::AF_INET => {
                    let a = std::ptr::read_unaligned(i.ifa_addr.cast::<libc::sockaddr_in>());
                    v.insert(
                        name,
                        std::net::Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr)).to_string(),
                    );
                }
                libc::AF_INET6 => {
                    let a = std::ptr::read_unaligned(i.ifa_addr.cast::<libc::sockaddr_in6>());
                    let a = std::net::Ipv6Addr::from(a.sin6_addr.s6_addr);
                    if !a.is_unicast_link_local() && !a.is_loopback() {
                        v.entry(name).or_insert_with(|| a.to_string());
                    }
                }
                _ => {}
            }
        }
        libc::freeifaddrs(l);
    }
    v
}

/// Names people know, such as "Wi-Fi" for en0.
pub fn interface_names() -> std::collections::HashMap<String, String> {
    use super::cf;
    use objc2_core_foundation::{CFString, CFType};
    #[link(name = "SystemConfiguration", kind = "framework")]
    unsafe extern "C" {
        fn SCNetworkInterfaceCopyAll() -> *const CFType;
        fn SCNetworkInterfaceGetBSDName(i: *const CFType) -> *const CFString;
        fn SCNetworkInterfaceGetLocalizedDisplayName(i: *const CFType) -> *const CFString;
    }
    // SAFETY: "Copy" returns +1; "Get" results live as long as the interface.
    unsafe {
        let Some(a) = cf::own(SCNetworkInterfaceCopyAll()) else {
            return Default::default();
        };
        cf::items(&a)
            .iter()
            .filter_map(|i| {
                let b = SCNetworkInterfaceGetBSDName(&raw const **i)
                    .as_ref()?
                    .to_string();
                let n = SCNetworkInterfaceGetLocalizedDisplayName(&raw const **i)
                    .as_ref()?
                    .to_string();
                Some((b, n))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// `netstat` may read the full counters; ordinary programs get them from one place only.
    #[test]
    fn traffic_is_not_cut_to_32_bits() {
        let before = traffic();
        let o = crate::run::tool("/usr/sbin/netstat", &["-ibn"]).out;
        let after = traffic();
        let of = |v: &[Traffic], n: &str| v.iter().find(|t| t.name == n).map(|t| t.received);
        let mut seen = 0;
        for l in o.lines().filter(|l| l.contains("<Link#")) {
            let f: Vec<&str> = l.split_whitespace().collect();
            // The address column is empty for some interfaces, so columns count from the end.
            let bytes: u64 = f[f.len() - 5].parse().unwrap();
            let (Some(a), Some(b)) = (of(&before, f[0]), of(&after, f[0])) else {
                continue;
            };
            assert!((a..=b).contains(&bytes), "{}: {a} {bytes} {b}", f[0]);
            seen += 1;
        }
        assert!(seen > 0);
    }
}
