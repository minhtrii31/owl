//! Processes, through libproc.
use std::collections::HashMap;
use std::ffi::{CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

unsafe extern "C" {
    fn proc_listpidspath(
        kind: u32,
        info: u32,
        path: *const libc::c_char,
        flags: u32,
        buf: *mut libc::c_void,
        len: i32,
    ) -> i32;
    fn mach_timebase_info(i: *mut [u32; 2]) -> i32;
}

pub fn pids() -> Vec<i32> {
    // SAFETY: the buffer is sized from the first call with room to spare.
    unsafe {
        let n = libc::proc_listallpids(std::ptr::null_mut(), 0).max(0) as usize + 64;
        let mut v = vec![0i32; n];
        let got = libc::proc_listallpids(v.as_mut_ptr().cast(), (n * 4) as i32).max(0) as usize;
        v.truncate(got);
        v.retain(|p| *p > 0);
        v
    }
}

pub fn path(pid: i32) -> Option<PathBuf> {
    let mut b = [0u8; 4096];
    // SAFETY: buffer and size match.
    let n = unsafe { libc::proc_pidpath(pid, b.as_mut_ptr().cast(), b.len() as u32) };
    (n > 0).then(|| PathBuf::from(OsStr::from_bytes(&b[..n as usize])))
}

#[derive(Clone, Debug)]
pub struct Info {
    pub ppid: i32,
    pub uid: u32,
    pub start: u64,
    pub name: String,
}

pub fn info(pid: i32) -> Option<Info> {
    // SAFETY: proc_bsdinfo is plain data of the size passed.
    unsafe {
        let mut i: libc::proc_bsdinfo = std::mem::zeroed();
        let n = size_of::<libc::proc_bsdinfo>() as i32;
        if libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut i).cast(), n) != n {
            return None;
        }
        let s = |a: &[libc::c_char]| CStr::from_ptr(a.as_ptr()).to_string_lossy().into_owned();
        let long = s(&i.pbi_name);
        Some(Info {
            ppid: i.pbi_ppid as i32,
            uid: i.pbi_uid,
            start: i.pbi_start_tvsec,
            name: if long.is_empty() {
                s(&i.pbi_comm)
            } else {
                long
            },
        })
    }
}

/// The user a process runs as. Unlike `info`, this also works for the processes of others.
pub fn owner(pid: i32) -> Option<u32> {
    // SAFETY: proc_bsdshortinfo is plain data of the size passed.
    unsafe {
        let mut i: libc::proc_bsdshortinfo = std::mem::zeroed();
        let n = size_of::<libc::proc_bsdshortinfo>() as i32;
        (libc::proc_pidinfo(pid, libc::PROC_PIDT_SHORTBSDINFO, 0, (&raw mut i).cast(), n) == n)
            .then_some(i.pbsi_uid)
    }
}

/// Does the process belong to this user?
pub fn mine(pid: i32) -> bool {
    // SAFETY: getuid never fails.
    owner(pid) == Some(unsafe { libc::getuid() })
}

pub fn cwd(pid: i32) -> Option<PathBuf> {
    // SAFETY: as above.
    unsafe {
        let mut i: libc::proc_vnodepathinfo = std::mem::zeroed();
        let n = size_of::<libc::proc_vnodepathinfo>() as i32;
        if libc::proc_pidinfo(pid, libc::PROC_PIDVNODEPATHINFO, 0, (&raw mut i).cast(), n) != n {
            return None;
        }
        let b = CStr::from_ptr(i.pvi_cdir.vip_path.as_ptr().cast()).to_bytes();
        (!b.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(b)))
    }
}

/// Processes of this user that have the file or folder open right now.
pub fn holding(p: &Path) -> Vec<i32> {
    let Ok(c) = crate::fsutil::cstr(p) else {
        return Vec::new();
    };
    let mut v = vec![0i32; 256];
    // SAFETY: buffer and size match.
    let n = unsafe {
        proc_listpidspath(
            1,
            0,
            c.as_ptr(),
            0,
            v.as_mut_ptr().cast(),
            (v.len() * 4) as i32,
        )
    };
    v.truncate((n.max(0) / 4) as usize);
    if v.is_empty()
        && let Ok(m) = std::fs::symlink_metadata(p)
    {
        // An empty answer is not reliable: macOS gives up on a process that closes another file
        // meanwhile. "In use" protects files, so every process is asked again, file by file.
        use std::os::unix::fs::MetadataExt;
        v = pids();
        v.retain(|pid| opened(*pid, m.dev() as u32, m.ino(), |_| true));
    }
    v
}

/// Every file and folder this user's processes have open right now. For many places at once this is
/// far cheaper than `holding`, and it also answers for everything inside a folder.
pub fn open_paths() -> Vec<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let each = size_of::<libc::proc_fdinfo>();
    let mut out = Vec::new();
    for pid in pids() {
        // SAFETY: every buffer is passed with its own size, and the structures are plain data.
        unsafe {
            let need = libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0);
            if need <= 0 {
                continue;
            }
            let mut fds: Vec<libc::proc_fdinfo> =
                vec![std::mem::zeroed(); need as usize / each + 16];
            let got = libc::proc_pidinfo(
                pid,
                libc::PROC_PIDLISTFDS,
                0,
                fds.as_mut_ptr().cast(),
                (fds.len() * each) as i32,
            );
            fds.truncate(got.max(0) as usize / each);
            for f in fds
                .iter()
                .filter(|f| f.proc_fdtype == libc::PROX_FDTYPE_VNODE as u32)
            {
                const PATH_INFO: i32 = 2;
                // struct vnode_fdinfowithpath: proc_fileinfo and vnode_info, then the path.
                let mut b = [0u8; 176 + 1024];
                let n = b.len() as i32;
                if libc::proc_pidfdinfo(pid, f.proc_fd, PATH_INFO, b.as_mut_ptr().cast(), n) != n {
                    continue;
                }
                let path = &b[176..];
                let end = path.iter().position(|c| *c == 0).unwrap_or(path.len());
                if end > 0 {
                    out.push(std::ffi::OsStr::from_bytes(&path[..end]).into());
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Is this path, or something inside it, among the open ones? `open` is sorted.
pub fn any_open(open: &[std::path::PathBuf], p: &Path) -> bool {
    let at = open.partition_point(|o| o.as_path() < p);
    open.get(at).is_some_and(|o| o.starts_with(p))
}

/// Which processes of this user have these files open for writing, by the position of the file.
/// Reading or watching a file says nothing about who made it. All processes are gone through
/// once, however many files there are.
pub fn writing(files: &[&Path]) -> Vec<(usize, i32)> {
    use std::os::unix::fs::MetadataExt;
    const FWRITE: u32 = 2;
    let mut wanted: HashMap<(u32, u64), Vec<usize>> = HashMap::new();
    for (i, p) in files.iter().enumerate() {
        if let Ok(m) = std::fs::symlink_metadata(p) {
            wanted.entry((m.dev() as u32, m.ino())).or_default().push(i);
        }
    }
    let mut out = Vec::new();
    if wanted.is_empty() {
        return out;
    }
    for pid in pids() {
        any_file(pid, |flags, dev, ino| {
            if flags & FWRITE != 0
                && let Some(at) = wanted.get(&(dev, ino))
            {
                out.extend(at.iter().map(|i| (*i, pid)));
            }
            false
        });
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Whether the process has this file open with flags that fit.
fn opened(pid: i32, dev: u32, ino: u64, fits: impl Fn(u32) -> bool) -> bool {
    any_file(pid, |f, d, i| fits(f) && d == dev && i == ino)
}

/// Whether one of the files the process has open fits, by its flags, device and inode.
fn any_file(pid: i32, mut fits: impl FnMut(u32, u32, u64) -> bool) -> bool {
    const VNODE_INFO: i32 = 1;
    let each = size_of::<libc::proc_fdinfo>();
    // SAFETY: every buffer is passed with its own size, and proc_fdinfo is plain data.
    unsafe {
        let need = libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0);
        let mut fds: Vec<libc::proc_fdinfo> =
            vec![std::mem::zeroed(); need.max(0) as usize / each + 16];
        let got = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            fds.as_mut_ptr().cast(),
            (fds.len() * each) as i32,
        );
        fds.truncate(got.max(0) as usize / each);
        fds.iter()
            .filter(|f| f.proc_fdtype == libc::PROX_FDTYPE_VNODE as u32)
            .any(|f| {
                // struct vnode_fdinfo: open flags first, device at byte 24, inode at byte 32.
                let mut b = [0u64; 22];
                let n = size_of_val(&b) as i32;
                libc::proc_pidfdinfo(pid, f.proc_fd, VNODE_INFO, b.as_mut_ptr().cast(), n) == n
                    && fits(b[0] as u32, b[3] as u32, b[4])
            })
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Usage {
    /// CPU time in nanoseconds since the process started.
    pub cpu_ns: u64,
    /// Physical footprint, the figure Activity Monitor calls Memory.
    pub mem: u64,
    pub disk_read: u64,
    pub disk_write: u64,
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

/// Usage of a process of the same user; others are not readable without root.
pub fn usage(pid: i32) -> Option<Usage> {
    // SAFETY: rusage_info_v4 is plain data and the flavor matches it.
    unsafe {
        let mut r: libc::rusage_info_v4 = std::mem::zeroed();
        if libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&raw mut r).cast()) != 0 {
            return None;
        }
        Some(Usage {
            cpu_ns: ((r.ri_user_time + r.ri_system_time) as f64 * timebase()) as u64,
            mem: r.ri_phys_footprint,
            disk_read: r.ri_diskio_bytesread,
            disk_write: r.ri_diskio_byteswritten,
        })
    }
}

/// CPU time in nanoseconds a process of this user spent on the fast cores since it started.
/// macOS keeps background work on the efficiency cores, so only this share competes with the
/// app in front.
pub fn fast_ns(pid: i32) -> Option<u64> {
    const RUSAGE_INFO_V6: i32 = 6;
    // rusage_info_v6: a UUID, then 56 counters of 64 bits. ri_user_ptime and ri_system_ptime:
    const USER: usize = 2 + 36;
    const SYSTEM: usize = 2 + 37;
    let mut r = [0u64; 64];
    // SAFETY: the buffer is larger than the 464 bytes this flavor fills in.
    let ok = unsafe { libc::proc_pid_rusage(pid, RUSAGE_INFO_V6, r.as_mut_ptr().cast()) == 0 };
    ok.then(|| ((r[USER] + r[SYSTEM]) as f64 * timebase()) as u64)
}

/// Is it a program for Intel that Rosetta translates?
pub fn translated(pid: i32) -> bool {
    const P_TRANSLATED: u32 = 0x0002_0000;
    flags(pid).is_some_and(|f| f & P_TRANSLATED != 0)
}

/// `p_flag` of a process, which `sysctl` gives for the processes of every user.
fn flags(pid: i32) -> Option<u32> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    // kinfo_proc has 648 bytes; p_flag is at 32.
    let mut b = [0u32; 162];
    let mut n = size_of_val(&b);
    // SAFETY: the kernel is told the size of the buffer.
    let ok = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            4,
            b.as_mut_ptr().cast(),
            &mut n,
            std::ptr::null_mut(),
            0,
        ) == 0
    };
    (ok && n == size_of_val(&b)).then(|| b[8])
}

/// CPU time and memory of every process. `top` may read those of other users, and
/// reports the same memory figure as Activity Monitor.
pub fn usage_all() -> HashMap<i32, Usage> {
    parse_top(
        &crate::run::tool(
            "/usr/bin/top",
            &["-l", "1", "-R", "-F", "-stats", "pid,mem,time"],
        )
        .out,
    )
}

/// CPU time of all processes except kernel_task, much cheaper than `top`.
/// Memory is intentionally absent because `ps` reports RSS rather than physical footprint.
pub fn ps_times() -> HashMap<i32, u64> {
    parse_ps_times(&crate::run::tool("/bin/ps", &["-axo", "pid=,time="]).out)
}

fn parse_ps_times(text: &str) -> HashMap<i32, u64> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let pid = f.next()?.parse().ok()?;
            let secs = parse_cpu_time(f.next()?)?;
            Some((pid, (secs * 1e9) as u64))
        })
        .collect()
}

fn parse_cpu_time(t: &str) -> Option<f64> {
    let (days, rest) = match t.split_once('-') {
        Some((d, r)) => (d.parse::<f64>().ok()?, r),
        None => (0.0, t),
    };
    let secs = rest
        .split(':')
        .try_fold(0.0, |a, p| p.parse::<f64>().ok().map(|v| a * 60.0 + v))?;
    (secs.is_finite() && days.is_finite()).then_some(days * 86_400.0 + secs)
}

type TopSample = (std::time::Instant, HashMap<i32, Usage>);

/// Persistent `top` stream used only while a view displaying system process memory is visible.
/// Subsequent samples reuse `top`'s internal state and cost a fraction of repeated `-l 1` calls.
pub struct TopStream {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    child_pid: std::sync::Arc<std::sync::atomic::AtomicI32>,
    latest: std::sync::Arc<std::sync::Mutex<Option<TopSample>>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl TopStream {
    pub fn start(interval_secs: u32) -> Self {
        use std::io::{BufRead, BufReader};
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::sync::atomic::Ordering::Relaxed;

        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let child_pid = std::sync::Arc::new(std::sync::atomic::AtomicI32::new(0));
        let latest = std::sync::Arc::new(std::sync::Mutex::new(None));
        let (s2, p2, l2) = (stop.clone(), child_pid.clone(), latest.clone());
        let every = interval_secs.clamp(2, 60).to_string();
        let worker = std::thread::Builder::new()
            .name("top-stream".into())
            .spawn(move || {
                let Ok(mut child) = Command::new("/usr/bin/top")
                    .args([
                        "-l",
                        "0",
                        "-s",
                        &every,
                        "-R",
                        "-F",
                        "-stats",
                        "pid,mem,time",
                    ])
                    .env("LC_ALL", "C")
                    .process_group(0)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                else {
                    return;
                };
                p2.store(child.id() as i32, Relaxed);
                if let Some(stdout) = child.stdout.take() {
                    let mut in_frame = false;
                    let mut frame_rows = HashMap::new();
                    for line in BufReader::new(stdout).lines() {
                        if s2.load(Relaxed) {
                            break;
                        }
                        let Ok(line) = line else { break };
                        let trimmed = line.trim_start();
                        if trimmed.starts_with("Processes:") {
                            if !frame_rows.is_empty()
                                && let Ok(mut g) = l2.lock()
                            {
                                *g = Some((
                                    std::time::Instant::now(),
                                    std::mem::take(&mut frame_rows),
                                ));
                            }
                            in_frame = false;
                        } else if trimmed.starts_with("PID") {
                            in_frame = true;
                            frame_rows.clear();
                        } else if in_frame && let Some((pid, u)) = parse_top_row(&line) {
                            frame_rows.insert(pid, u);
                        }
                    }
                    if !s2.load(Relaxed)
                        && !frame_rows.is_empty()
                        && let Ok(mut g) = l2.lock()
                    {
                        *g = Some((std::time::Instant::now(), frame_rows));
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
                p2.store(0, Relaxed);
            })
            .ok();
        Self {
            stop,
            child_pid,
            latest,
            worker,
        }
    }

    pub fn latest(&self) -> Option<(std::time::Instant, HashMap<i32, Usage>)> {
        self.latest.lock().ok().and_then(|g| g.clone())
    }
}

impl Drop for TopStream {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let pid = self.child_pid.load(std::sync::atomic::Ordering::Relaxed);
        if pid > 1 {
            // SAFETY: signaling the process group created by process_group(0) for our own `top` child.
            unsafe {
                let _ = libc::killpg(pid, libc::SIGKILL);
            }
        }
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

fn parse_top_row(l: &str) -> Option<(i32, Usage)> {
    let mut f = l.split_whitespace();
    let pid = f.next()?.trim_end_matches('*').parse().ok()?;
    let m = f.next()?.trim_end_matches(['+', '-']);
    let (n, unit) = m.split_at(m.len().checked_sub(1)?);
    let shift = match unit {
        "B" => 0,
        "K" => 10,
        "M" => 20,
        "G" => 30,
        "T" => 40,
        _ => return None,
    };
    let mem = (n.parse::<f64>().ok()? * (1u64 << shift) as f64) as u64;
    let secs = parse_cpu_time(f.next()?)?;
    Some((
        pid,
        Usage {
            cpu_ns: (secs * 1e9) as u64,
            mem,
            ..Default::default()
        },
    ))
}

fn parse_top(t: &str) -> HashMap<i32, Usage> {
    t.lines()
        .skip_while(|l| !l.trim_start().starts_with("PID"))
        .skip(1)
        .filter_map(parse_top_row)
        .collect()
}

/// The app macOS holds responsible for a process, so that Safari's web content counts as Safari.
pub fn responsible(pid: i32) -> i32 {
    type F = unsafe extern "C" fn(i32) -> i32;
    static R: OnceLock<Option<F>> = OnceLock::new();
    let f = R.get_or_init(|| {
        // SAFETY: the symbol, when present, takes and returns a process id.
        unsafe {
            let p = libc::dlsym(
                libc::RTLD_DEFAULT,
                c"responsibility_get_pid_responsible_for_pid".as_ptr(),
            );
            (!p.is_null()).then(|| std::mem::transmute::<*mut libc::c_void, F>(p))
        }
    });
    // SAFETY: as above.
    f.map_or(pid, |f| unsafe { f(pid) }).max(0)
}

pub fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks existence.
    unsafe { libc::kill(pid, 0) == 0 || *libc::__error() == libc::EPERM }
}

pub fn signal(pid: i32, sig: i32) -> Result<(), String> {
    if pid <= 1 {
        return Err("not a process Owl may stop".into());
    }
    // SAFETY: plain system call.
    if unsafe { libc::kill(pid, sig) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tells_writers_from_readers() {
        let f = crate::tests::fx::Fx::new();
        let p = f.env.s("writing");
        let me = std::process::id() as i32;
        let w = std::fs::File::create_new(&p).unwrap();
        assert_eq!(writing(&[&f.env.s("none"), &p, &p]), [(1, me), (2, me)]);
        drop(w);
        let r = std::fs::File::open(&p).unwrap();
        assert_eq!(holding(&p), [me]);
        assert!(writing(&[&p]).is_empty());
        drop(r);
        let _ = std::fs::remove_file(&p);
        assert!(mine(me) && owner(1) == Some(0));
    }
    /// macOS sometimes answers that nobody has a file open when its process closes other files
    /// at that moment. Clean would then take a file that is in use.
    #[test]
    fn finds_an_open_file_while_its_process_closes_others() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let f = crate::tests::fx::Fx::new();
        let p = f.env.s("held");
        let open = |n| {
            (0..n)
                .filter_map(|_| std::fs::File::open("/dev/null").ok())
                .collect::<Vec<_>>()
        };
        let before = open(60);
        let _w = std::fs::File::create_new(&p).unwrap();
        drop(before);
        let me = std::process::id() as i32;
        let stop = AtomicBool::new(false);
        let missed = std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        drop(open(25));
                    }
                });
            }
            let missed: Vec<_> = (0..30)
                .map(|_| holding(&p))
                // Spotlight and others may look at the new file too.
                .filter(|v| !v.contains(&me))
                .collect();
            stop.store(true, Ordering::Relaxed);
            missed
        });
        assert!(
            missed.is_empty(),
            "{} of 30, {me}: {missed:?}",
            missed.len()
        );
    }
    #[test]
    fn flags_are_where_owl_reads_them() {
        const P_LP64: u32 = 0x4;
        let f = flags(std::process::id() as i32).unwrap();
        assert!(f & P_LP64 != 0, "{f:x}");
        assert!(!translated(std::process::id() as i32));
        assert!(flags(1).is_some(), "of another user");
    }
    #[test]
    fn reads_top() {
        let m = parse_top(
            "Processes: 3\n\nPID    MEM   TIME\n1      19M+  01:02:03.50\n40979* 4928K 00:00.30\n5      1T    0:01.00\nx\n",
        );
        assert_eq!(m[&1].mem, 19 << 20);
        assert_eq!(m[&1].cpu_ns, 3_723_500_000_000);
        assert_eq!(m[&40979].mem, 4928 << 10);
        assert_eq!(m[&5].mem, 1u64 << 40);
        assert_eq!(m.len(), 3);
    }

    #[test]
    fn reads_ps_times_with_days_and_long_minutes() {
        let m = parse_ps_times("  403 107:08.81\n    1   1-02:03:04.50\n  bad\n");
        assert_eq!(m[&403], 6_428_810_000_000);
        assert_eq!(m[&1], 93_784_500_000_000);
        assert_eq!(m.len(), 2);
    }
}
