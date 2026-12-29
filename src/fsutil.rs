//! Reading the file system: fast directory listing, disk usage and small helpers.
//! Sizes are blocks really used on disk. Symlinks are never followed, other
//! volumes are never entered and hard links count once.
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::ffi::{CString, OsStr, OsString};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub const SF_RESTRICTED: u32 = 0x0008_0000;
pub const SF_NOUNLINK: u32 = 0x0010_0000;
pub const SF_DATALESS: u32 = 0x4000_0000;

/// Identity of a file when it was scanned, checked again just before acting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileId {
    pub dev: u64,
    pub ino: u64,
}

impl FileId {
    pub fn of(p: &Path) -> Option<Self> {
        fs::symlink_metadata(p).ok().map(|m| Self {
            dev: m.dev(),
            ino: m.ino(),
        })
    }
}

/// Cancel flag and progress counter shared between a long job and whoever started it.
#[derive(Clone, Default, Debug)]
pub struct Ctl {
    pub cancel: Arc<AtomicBool>,
    pub seen: Arc<AtomicU64>,
    pub note: Arc<Mutex<String>>,
}

impl Ctl {
    pub fn stopped(&self) -> bool {
        self.cancel.load(Relaxed)
    }
    pub fn stop(&self) {
        self.cancel.store(true, Relaxed);
    }
    pub fn say(&self, s: impl Into<String>) {
        if let Ok(mut n) = self.note.lock() {
            *n = s.into();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Dir,
    File,
    Link,
    Other,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: OsString,
    pub kind: Kind,
    pub id: FileId,
    pub size: u64,
    pub links: u32,
    pub mtime: i64,
    pub flags: u32,
}

/// The same text with every accented letter as one character. A name can be written both ways, and
/// macOS takes both for the same.
pub fn composed(s: &str) -> std::borrow::Cow<'_, str> {
    if s.is_ascii() {
        return s.into();
    }
    objc2::rc::autoreleasepool(|_| {
        objc2_foundation::NSString::from_str(s)
            .precomposedStringWithCanonicalMapping()
            .to_string()
            .into()
    })
}

pub fn cstr(p: impl AsRef<OsStr>) -> io::Result<CString> {
    CString::new(p.as_ref().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

fn open_dir(p: &Path) -> io::Result<OwnedFd> {
    let c = cstr(p)?;
    // SAFETY: valid C string; the descriptor is owned by the returned value.
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW_ANY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new descriptor nobody else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// One directory, names and attributes together, a few system calls in all.
pub fn read_dir(p: &Path) -> io::Result<Vec<Entry>> {
    const NAME: u32 = 0x1;
    const DEVID: u32 = 0x2;
    const OBJTYPE: u32 = 0x8;
    const MODTIME: u32 = 0x400;
    const FLAGS: u32 = 0x4_0000;
    const FILEID: u32 = 0x0200_0000;
    const ERROR: u32 = 0x2000_0000;
    const RETURNED: u32 = 0x8000_0000;
    const F_LINKS: u32 = 0x1;
    const F_ALLOC: u32 = 0x4;
    let fd = open_dir(p)?;
    // SAFETY: attrlist is plain data.
    let mut al: libc::attrlist = unsafe { std::mem::zeroed() };
    al.bitmapcount = 5;
    al.commonattr = RETURNED | NAME | DEVID | OBJTYPE | MODTIME | FLAGS | FILEID | ERROR;
    al.fileattr = F_LINKS | F_ALLOC;
    let mut buf = vec![0u8; 128 * 1024];
    let mut out = Vec::new();
    loop {
        // SAFETY: pointers and lengths describe live buffers.
        let n = unsafe {
            libc::getattrlistbulk(
                fd.as_raw_fd(),
                (&raw mut al).cast(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                0,
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if n == 0 {
            return Ok(out);
        }
        let mut at = 0;
        for _ in 0..n {
            let rd32 = |o: usize| u32::from_ne_bytes(buf[o..o + 4].try_into().unwrap_or_default());
            let rd64 = |o: usize| u64::from_ne_bytes(buf[o..o + 8].try_into().unwrap_or_default());
            let len = rd32(at) as usize;
            let (common, file) = (rd32(at + 4), rd32(at + 4 + 12));
            let mut o = at + 24;
            if common & ERROR != 0 {
                let error = rd32(o) as i32;
                if error != 0 {
                    return Err(io::Error::from_raw_os_error(error));
                }
                o += 4;
            }
            let required = NAME | DEVID | OBJTYPE | MODTIME | FLAGS | FILEID;
            if common & required != required {
                return Err(io::Error::other("Missing file attributes"));
            }
            let mut e = Entry {
                name: OsString::new(),
                kind: Kind::Other,
                id: FileId { dev: 0, ino: 0 },
                size: 0,
                links: 1,
                mtime: 0,
                flags: 0,
            };
            if common & NAME != 0 {
                let (off, l) = (rd32(o) as usize, rd32(o + 4) as usize);
                e.name = OsString::from_vec(buf[o + off..o + off + l.saturating_sub(1)].to_vec());
                o += 8;
            }
            if common & DEVID != 0 {
                e.id.dev = i64::from(rd32(o) as i32) as u64;
                o += 4;
            }
            if common & OBJTYPE != 0 {
                e.kind = match rd32(o) {
                    1 => Kind::File,
                    2 => Kind::Dir,
                    5 => Kind::Link,
                    _ => Kind::Other,
                };
                o += 4;
            }
            if common & MODTIME != 0 {
                e.mtime = rd64(o) as i64;
                o += 16;
            }
            if common & FLAGS != 0 {
                e.flags = rd32(o);
                o += 4;
            }
            if common & FILEID != 0 {
                e.id.ino = rd64(o);
                o += 8;
            }
            if file & F_LINKS != 0 {
                e.links = rd32(o);
                o += 4;
            }
            if file & F_ALLOC != 0 {
                e.size = rd64(o);
            }
            at += len;
            if !e.name.is_empty() {
                out.push(e);
            }
        }
    }
}

/// What a walk below a path found.
#[derive(Clone, Default, Debug)]
pub struct Probe {
    pub size: u64,
    pub files: u64,
    /// Folders macOS refused to open.
    pub denied: u64,
    /// Newest modification time below, seconds since 1970.
    pub newest: i64,
    /// Something inside that must not go along with an ordinary removal.
    pub precious: Option<(PathBuf, &'static str)>,
}

impl Probe {
    fn join(mut self, o: Self) -> Self {
        self.size += o.size;
        self.files += o.files;
        self.denied += o.denied;
        self.newest = self.newest.max(o.newest);
        self.precious = self.precious.or(o.precious);
        self
    }
}

pub fn precious_name(n: &str) -> Option<&'static str> {
    let l = n.to_ascii_lowercase();
    let ends = |s: &[&str]| s.iter().any(|x| l.ends_with(x));
    if l == ".git" {
        Some("a Git repository")
    } else if ends(&[
        ".photoslibrary",
        ".photolibrary",
        ".aplibrary",
        ".musiclibrary",
        ".tvlibrary",
        ".lrlibrary",
    ]) {
        Some("a photo or music library")
    } else if ends(&[".kdbx", ".opvault", ".agilekeychain", ".keychain-db"]) {
        Some("a password database")
    } else {
        None
    }
}

pub fn probe(p: &Path, ctl: &Ctl) -> Probe {
    let Ok(m) = fs::symlink_metadata(p) else {
        return Probe {
            denied: 1,
            ..Probe::default()
        };
    };
    let precious = precious_name(&name(p)).map(|w| (p.to_path_buf(), w));
    if !m.is_dir() {
        return Probe {
            size: m.blocks() * 512,
            files: 1,
            newest: m.mtime(),
            precious,
            ..Default::default()
        };
    }
    let seen = Mutex::new(HashSet::new());
    let mut r = walk(p, m.dev(), &seen, ctl);
    r.precious = precious.or(r.precious);
    r.newest = r.newest.max(m.mtime());
    r
}

fn walk(p: &Path, dev: u64, seen: &Mutex<HashSet<u64>>, ctl: &Ctl) -> Probe {
    if ctl.stopped() {
        return Probe::default();
    }
    let list = match read_dir(p) {
        Ok(l) => l,
        Err(_) => {
            return Probe {
                denied: 1,
                ..Default::default()
            };
        }
    };
    ctl.seen.fetch_add(list.len() as u64, Relaxed);
    let mut r = Probe::default();
    let mut dirs = Vec::new();
    for e in list {
        if e.id.dev != dev || e.flags & SF_DATALESS != 0 {
            r.denied += 1;
            continue;
        }
        r.newest = r.newest.max(e.mtime);
        if r.precious.is_none()
            && let Some(w) = e.name.to_str().and_then(precious_name)
        {
            r.precious = Some((p.join(&e.name), w));
        }
        if e.kind == Kind::Dir {
            // Entering a dataless folder would make the cloud provider download it.
            if e.flags & SF_DATALESS == 0 {
                dirs.push(p.join(&e.name));
            }
            continue;
        }
        r.files += 1;
        if e.links <= 1 || seen.lock().is_ok_and(|mut s| s.insert(e.id.ino)) {
            r.size += e.size;
        }
    }
    dirs.par_iter()
        .map(|d| walk(d, dev, seen, ctl))
        .reduce(Probe::default, Probe::join)
        .join(r)
}

pub fn size(p: &Path) -> u64 {
    probe(p, &Ctl::default()).size
}

/// Children of a folder, or nothing when it cannot be read. Use `read_dir` when the difference matters.
pub fn list(p: &Path) -> Vec<PathBuf> {
    read_dir(p)
        .map(|v| v.into_iter().map(|e| p.join(e.name)).collect())
        .unwrap_or_default()
}

pub fn is_denied(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::EPERM | libc::EACCES))
}

pub fn name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The name of an app without ".app".
pub fn app_name(p: &Path) -> String {
    let n = name(p);
    n.strip_suffix(".app").unwrap_or(&n).to_owned()
}

pub fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

pub fn is_real_dir(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// Does Finder show this folder as one document? Known kinds count even when their app is not installed.
pub fn is_package(p: &Path) -> bool {
    use objc2_foundation::{NSNumber, NSString, NSURL, NSURLIsPackageKey};
    const KNOWN: &[&str] = &[
        "band",
        "logicx",
        "fcpbundle",
        "imovielibrary",
        "theater",
        "sparsebundle",
        "rtfd",
        "pages",
        "numbers",
        "key",
        "scriv",
        "utm",
        "pvm",
        "vmwarevm",
        "xcarchive",
    ];
    let x = ext(p);
    if !x.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return false;
    }
    KNOWN.contains(&x.as_str())
        || p.to_str().is_some_and(|s| {
            objc2::rc::autoreleasepool(|_| {
                let u = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(s), true);
                let mut v = None;
                // SAFETY: a Foundation constant; the value of this key is a number.
                unsafe { u.getResourceValue_forKey_error(&mut v, NSURLIsPackageKey) }.is_ok()
                    && v.and_then(|v| v.downcast::<NSNumber>().ok())
                        .is_some_and(|n| n.boolValue())
            })
        })
}

/// Apps opened from the Finder may hold only 256 files open. Erasing holds one folder open per
/// level, so a deeper tree would be left half erased.
pub fn allow_many_open_files() {
    let mut l = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: plain calls with a valid struct.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) == 0 {
            // The most that setrlimit(2) promises to accept.
            const OPEN_MAX: libc::rlim_t = 10_240;
            let want = l.rlim_max.min(OPEN_MAX);
            if l.rlim_cur < want {
                l.rlim_cur = want;
                libc::setrlimit(libc::RLIMIT_NOFILE, &l);
            }
        }
    }
}

/// Reading a file to compare it is not using it: this process leaves the dates of last use alone.
pub fn keep_access_times() {
    unsafe extern "C" {
        fn setiopolicy_np(kind: i32, scope: i32, policy: i32) -> i32;
    }
    // IOPOL_TYPE_VFS_ATIME_UPDATES, IOPOL_SCOPE_PROCESS, IOPOL_ATIME_UPDATES_OFF
    // SAFETY: plain numbers from sys/resource.h.
    unsafe { setiopolicy_np(2, 0, 1) };
}

pub fn ext(p: &Path) -> String {
    p.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

pub fn flags(p: &Path) -> u32 {
    use std::os::darwin::fs::MetadataExt;
    fs::symlink_metadata(p).map(|m| m.st_flags()).unwrap_or(0)
}

/// macOS itself forbids removing this, even for root.
pub fn sip_protected(p: &Path) -> bool {
    flags(p) & (SF_RESTRICTED | SF_NOUNLINK) != 0
}

/// Is it on a disk nothing can be written to, such as an open disk image?
pub fn read_only(p: &Path) -> bool {
    let Ok(c) = cstr(p) else { return false };
    // SAFETY: statfs is plain data filled in by the call.
    unsafe {
        let mut s: libc::statfs = std::mem::zeroed();
        libc::statfs(c.as_ptr(), &mut s) == 0 && s.f_flags & libc::MNT_RDONLY as u32 != 0
    }
}

/// How many volumes are mounted. Changes when a disk comes or goes.
pub fn mounts() -> i32 {
    // SAFETY: without a buffer, only the number is given.
    unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) }
}

/// The disk or partition a mounted volume comes from, such as "disk3s1".
pub fn mounted_from(p: &Path) -> Option<String> {
    let c = cstr(p).ok()?;
    // SAFETY: statfs is plain data filled in by the call; the name ends in zero.
    let from = unsafe {
        let mut s: libc::statfs = std::mem::zeroed();
        if libc::statfs(c.as_ptr(), &mut s) != 0 {
            return None;
        }
        std::ffi::CStr::from_ptr(s.f_mntfromname.as_ptr())
            .to_string_lossy()
            .into_owned()
    };
    from.strip_prefix("/dev/").map(str::to_owned)
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

pub fn mtime(p: &Path) -> i64 {
    fs::symlink_metadata(p).map_or(0, |m| m.mtime())
}

/// When this was put into its folder. Unlike the other dates, tools cannot set it back.
pub fn added(p: &Path) -> Option<i64> {
    let c = cstr(p).ok()?;
    // SAFETY: attrlist is plain data; the buffer holds the length and one timespec, packed.
    unsafe {
        let mut al: libc::attrlist = std::mem::zeroed();
        al.bitmapcount = 5;
        al.commonattr = libc::ATTR_CMN_ADDEDTIME;
        let mut b = [0u8; 20];
        let r = libc::getattrlist(
            c.as_ptr(),
            (&raw mut al).cast(),
            b.as_mut_ptr().cast(),
            b.len(),
            libc::FSOPT_NOFOLLOW,
        );
        let t = i64::from_ne_bytes(b[4..12].try_into().ok()?);
        (r == 0 && t > 0).then_some(t)
    }
}

pub fn days_since(t: i64) -> i64 {
    ((now() - t) / 86_400).max(0)
}

pub fn xattr(p: &Path, key: &str) -> Option<Vec<u8>> {
    let (c, k) = (cstr(p).ok()?, cstr(key).ok()?);
    let mut b = vec![0u8; 256];
    // SAFETY: the buffer length matches; XATTR_NOFOLLOW reads the link itself.
    let n = unsafe {
        libc::getxattr(
            c.as_ptr(),
            k.as_ptr(),
            b.as_mut_ptr().cast(),
            b.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    (n > 0).then(|| {
        b.truncate(n as usize);
        b
    })
}

/// macOS stamps files with an id of the software that created them.
pub fn provenance(p: &Path) -> Option<u64> {
    let v = xattr(p, "com.apple.provenance")?;
    let id = u64::from_le_bytes(v.get(3..11)?.try_into().ok()?);
    (id != 0).then_some(id)
}

/// Starts with a capital letter, except for names that have their own spelling.
pub fn sentence(s: &str) -> String {
    if s.starts_with("macOS") || s.starts_with("iCloud") {
        return s.to_owned();
    }
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

/// Local date and time, such as "2026-12-27 14:05".
pub fn date(t: i64) -> String {
    // SAFETY: tm is plain data filled in by the call.
    unsafe {
        let mut m: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut m);
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            m.tm_year + 1900,
            m.tm_mon + 1,
            m.tm_mday,
            m.tm_hour,
            m.tm_min
        )
    }
}

/// Decimal units, like Finder.
pub fn human(b: u64) -> String {
    let (mut v, mut u) = (b as f64, 0);
    while v >= 999.5 && u < 4 {
        v /= 1000.0;
        u += 1;
    }
    let unit = ["bytes", "KB", "MB", "GB", "TB"][u];
    if u == 0 || v >= 99.95 {
        format!("{v:.0} {unit}")
    } else {
        format!("{v:.1} {unit}")
    }
}

/// Binary units, like the memory figures in Activity Monitor.
pub fn human_mem(b: u64) -> String {
    let (mut v, mut u) = (b as f64, 0);
    while v >= 1023.5 && u < 4 {
        v /= 1024.0;
        u += 1;
    }
    let unit = ["bytes", "KB", "MB", "GB", "TB"][u];
    if u == 0 || v >= 99.95 {
        format!("{v:.0} {unit}")
    } else {
        format!("{v:.1} {unit}")
    }
}

/// "3 items, 1.2 GB", without the size when nothing has one.
pub fn items(n: usize, bytes: u64) -> String {
    let n = count(n, "item");
    if bytes == 0 {
        n
    } else {
        format!("{n}, {}", human(bytes))
    }
}

/// "85,547".
pub fn whole(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn count(n: usize, one: &str) -> String {
    let many = match one.strip_suffix('y') {
        Some(s) if !s.ends_with(['a', 'e', 'o', 'u']) => format!("{s}ies"),
        _ if one.ends_with(['x', 's']) => format!("{one}es"),
        _ => format!("{one}s"),
    };
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", whole(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_keep_their_spelling_at_the_start() {
        assert_eq!(sentence("it runs"), "It runs");
        assert_eq!(sentence("macOS keeps it"), "macOS keeps it");
        assert_eq!(sentence("iCloud has it"), "iCloud has it");
        assert_eq!(sentence(""), "");
    }

    #[test]
    fn reading_does_not_count_as_use() {
        keep_access_times();
        let f = crate::tests::fx::Fx::new();
        let p = f.h("x");
        let s = std::process::Command::new("/usr/bin/touch")
            .args(["-a", "-t", "202001010000"])
            .arg(&p)
            .status();
        assert!(s.unwrap().success());
        let used = || fs::metadata(&p).unwrap().atime();
        let before = used();
        fs::read(&p).unwrap();
        assert_eq!(used(), before);
    }
}
