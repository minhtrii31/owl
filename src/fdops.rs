//! Moving and erasing through file descriptors.
//!
//! A path is only a hint: between the check and the act anyone may swap a folder
//! for a symlink. So the parent folder is opened once with symlinks forbidden in
//! every component, the target is identified by device and inode inside that
//! descriptor, and it is identified again after the rename.
use crate::fsutil::{FileId, cstr};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const DIR: i32 = libc::O_SEARCH | libc::O_CLOEXEC;

fn err() -> io::Error {
    io::Error::last_os_error()
}

fn other(s: &str) -> io::Error {
    io::Error::other(s.to_owned())
}

pub const CHANGED: &str = "it changed since the scan, scan again";

fn openat(dir: RawFd, n: &CStr, flags: i32) -> io::Result<OwnedFd> {
    // SAFETY: valid C string; the new descriptor is owned by the result.
    unsafe {
        let fd = libc::openat(dir, n.as_ptr(), flags);
        if fd < 0 {
            Err(err())
        } else {
            Ok(OwnedFd::from_raw_fd(fd))
        }
    }
}

/// Opens a folder, refusing a symlink anywhere in its path.
pub fn open_dir(p: &Path) -> io::Result<OwnedFd> {
    openat(libc::AT_FDCWD, &cstr(p)?, DIR | libc::O_NOFOLLOW_ANY).map_err(|e| {
        if e.raw_os_error() == Some(libc::ELOOP) {
            other("a folder in its path is a link to somewhere else")
        } else {
            e
        }
    })
}

/// The path the kernel knows a descriptor by.
pub fn path_of(fd: &OwnedFd) -> Option<PathBuf> {
    let mut b = [0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH writes at most PATH_MAX bytes.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETPATH, b.as_mut_ptr()) } != 0 {
        return None;
    }
    let s = CStr::from_bytes_until_nul(&b).ok()?;
    Some(PathBuf::from(OsStr::from_bytes(s.to_bytes())))
}

pub fn stat_at(dir: &OwnedFd, n: &CStr) -> io::Result<libc::stat> {
    // SAFETY: stat is plain data filled in by fstatat.
    unsafe {
        let mut s: libc::stat = std::mem::zeroed();
        if libc::fstatat(
            dir.as_raw_fd(),
            n.as_ptr(),
            &mut s,
            libc::AT_SYMLINK_NOFOLLOW,
        ) != 0
        {
            Err(err())
        } else {
            Ok(s)
        }
    }
}

pub(crate) fn id_of(s: &libc::stat) -> FileId {
    FileId {
        dev: s.st_dev as u64,
        ino: s.st_ino,
    }
}

/// The name as stored on disk. Differs from what was asked for when the caller
/// relied on case or Unicode folding, which could dodge a protected-name check.
fn stored_name(dir: &OwnedFd, n: &CStr) -> Option<OsString> {
    #[repr(C)]
    struct Buf {
        len: u32,
        off: i32,
        nlen: u32,
        data: [u8; 1024],
    }
    // SAFETY: attrlist and Buf are plain data; sizes are passed along.
    unsafe {
        let mut al: libc::attrlist = std::mem::zeroed();
        al.bitmapcount = 5;
        al.commonattr = 1; // ATTR_CMN_NAME
        let mut b: Buf = std::mem::zeroed();
        let r = libc::getattrlistat(
            dir.as_raw_fd(),
            n.as_ptr(),
            (&raw mut al).cast(),
            (&raw mut b).cast(),
            size_of::<Buf>(),
            libc::FSOPT_NOFOLLOW as libc::c_ulong,
        );
        if r != 0 {
            return None;
        }
        let start = (b.off as usize).checked_sub(8)?;
        let end = start.checked_add((b.nlen as usize).checked_sub(1)?)?;
        Some(OsString::from_vec(b.data.get(start..end)?.to_vec()))
    }
}

/// An exclusion is stored using the spelling on the volume. The last entry
/// may itself be a link. Its target is never consulted.
pub fn stored_path(p: &Path) -> io::Result<PathBuf> {
    if !p.is_absolute() || p.components().any(|c| c == std::path::Component::ParentDir) {
        return Err(other("its path is not valid"));
    }
    if p == Path::new("/") {
        return Ok(p.to_owned());
    }
    let parent = p.parent().ok_or_else(|| other("its path is not valid"))?;
    let dir = open_dir(parent)?;
    let name = cstr(
        p.file_name()
            .ok_or_else(|| other("its path is not valid"))?,
    )?;
    let expected = id_of(&stat_at(&dir, &name)?);
    let mut actual =
        path_of(&dir).ok_or_else(|| other("its path is spelled differently on disk"))?;
    let stored =
        stored_name(&dir, &name).ok_or_else(|| other("its name on disk could not be verified"))?;
    actual.push(stored);
    if Spot::exact(&actual)?.id()? != expected {
        return Err(other(CHANGED));
    }
    Ok(actual)
}

/// Compare components from `/` without following links or failing on unrelated
/// unreadable folders. On APFS the volume decides case and Unicode equivalence.
pub fn exclusion_matches(path: &Path, excluded: &Path) -> bool {
    if path.starts_with(excluded) || excluded.starts_with(path) {
        return true;
    }
    if !path.is_absolute() || !excluded.is_absolute() {
        return true;
    }
    fn stat_entry(p: &Path) -> io::Result<libc::stat> {
        let parent = p.parent().ok_or_else(|| other("its path is not valid"))?;
        let name = p
            .file_name()
            .ok_or_else(|| other("its path is not valid"))?;
        stat_at(&open_dir(parent)?, &cstr(name)?)
    }
    let pc: Vec<_> = path.components().collect();
    let ec: Vec<_> = excluded.components().collect();
    let common = pc.len().min(ec.len());
    let mut p_cur = PathBuf::new();
    let mut e_cur = PathBuf::new();
    let mut diverged = false;
    for i in 0..common {
        p_cur.push(pc[i].as_os_str());
        e_cur.push(ec[i].as_os_str());
        if i == 0 {
            continue;
        }
        if !diverged && pc[i] == ec[i] {
            continue;
        }
        diverged = true;
        let ps = match stat_entry(&p_cur) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return false,
            Err(_) => return true,
        };
        let es = match stat_entry(&e_cur) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return false,
            Err(_) => return true,
        };
        if id_of(&ps) != id_of(&es) {
            // Only a non-directory with multiple links can match at another path.
            if i == common - 1 {
                let check_file = |cur: &libc::stat, other_path: &Path| {
                    if cur.st_mode & libc::S_IFMT == libc::S_IFDIR || cur.st_nlink <= 1 {
                        return false;
                    }
                    match stat_entry(other_path) {
                        Ok(o) => id_of(cur) == id_of(&o),
                        Err(e) => e.kind() != io::ErrorKind::NotFound,
                    }
                };
                if pc.len() <= ec.len() && check_file(&ps, excluded) {
                    return true;
                }
                if ec.len() <= pc.len() && check_file(&es, path) {
                    return true;
                }
            } else {
                // One side may still be a hard link to the other at full depth.
                let (short_p, long_p) = if pc.len() <= ec.len() {
                    (path, excluded)
                } else {
                    (excluded, path)
                };
                if let Ok(s) = stat_entry(short_p)
                    && s.st_mode & libc::S_IFMT != libc::S_IFDIR
                    && s.st_nlink > 1
                {
                    return match stat_entry(long_p) {
                        Ok(o) => id_of(&s) == id_of(&o),
                        Err(e) => e.kind() != io::ErrorKind::NotFound,
                    };
                }
            }
            return false;
        }
    }
    true
}

/// A verified place: an open parent folder and a name inside it.
pub struct Spot {
    pub dir: OwnedFd,
    pub name: CString,
}

impl Spot {
    pub fn open(p: &Path) -> io::Result<Self> {
        let (Some(parent), Some(n)) = (p.parent(), p.file_name()) else {
            return Err(other("not a removable path"));
        };
        let dir = open_dir(parent)?;
        if path_of(&dir).as_deref() != Some(parent) {
            return Err(other("its path is spelled differently on disk"));
        }
        Ok(Self {
            dir,
            name: cstr(n)?,
        })
    }

    /// Like `open`, and the last component must be stored under exactly this name.
    pub fn exact(p: &Path) -> io::Result<Self> {
        let s = Self::open(p)?;
        stat_at(&s.dir, &s.name)?;
        match stored_name(&s.dir, &s.name) {
            Some(n) if Some(n.as_os_str()) != p.file_name() => {
                Err(other("its name is spelled differently on disk"))
            }
            Some(_) => Ok(s),
            None => Err(other("its name on disk could not be verified")),
        }
    }

    /// A name inside a folder that is already open.
    pub fn inside(dir: &OwnedFd, n: &str) -> io::Result<Self> {
        Ok(Self {
            dir: dir.try_clone()?,
            name: cstr(Path::new(n))?,
        })
    }

    pub fn id(&self) -> io::Result<FileId> {
        stat_at(&self.dir, &self.name).map(|s| id_of(&s))
    }

    pub fn stat(&self) -> io::Result<libc::stat> {
        stat_at(&self.dir, &self.name)
    }
}

fn rename(a: &Spot, b: &Spot) -> io::Result<()> {
    // SAFETY: descriptors and names are alive. RENAME_EXCL never overwrites.
    let r = unsafe {
        libc::renameatx_np(
            a.dir.as_raw_fd(),
            a.name.as_ptr(),
            b.dir.as_raw_fd(),
            b.name.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    if r == 0 { Ok(()) } else { Err(err()) }
}

const LOCKS: u32 = libc::UF_IMMUTABLE | libc::UF_APPEND | libc::SF_IMMUTABLE | libc::SF_APPEND;

/// Takes the lock off a folder that is open. Returns whether it had one.
pub(crate) fn unlock_open(dir: &OwnedFd, flags: u32) -> io::Result<bool> {
    if flags & LOCKS == 0 {
        return Ok(false);
    }
    // SAFETY: a plain system call on an owned descriptor.
    if unsafe { libc::fchflags(dir.as_raw_fd(), flags & !LOCKS) } != 0 {
        return Err(err());
    }
    Ok(true)
}

/// Puts the lock back, as well as it can.
pub(crate) fn lock_open(dir: &OwnedFd, flags: u32) {
    // SAFETY: as above.
    unsafe { libc::fchflags(dir.as_raw_fd(), flags) };
}

/// "Locked" files refuse to be renamed. Refuses to clear flags on multi-linked inodes so an
/// external hard link never loses its lock.
fn unlock(dir: &OwnedFd, n: &CStr, st: &libc::stat) -> io::Result<u32> {
    if st.st_flags & LOCKS == 0 {
        return Ok(0);
    }
    if st.st_mode & libc::S_IFMT != libc::S_IFDIR && st.st_nlink > 1 {
        return Err(other("it is locked and has other hard links"));
    }
    let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_SYMLINK | libc::O_NONBLOCK;
    let f = openat(dir.as_raw_fd(), n, flags)?;
    // SAFETY: plain system calls on an owned descriptor, after confirming identity.
    unsafe {
        let mut s: libc::stat = std::mem::zeroed();
        if libc::fstat(f.as_raw_fd(), &mut s) != 0 {
            return Err(err());
        }
        if id_of(&s) != id_of(st) {
            return Err(other(CHANGED));
        }
        if s.st_mode & libc::S_IFMT != libc::S_IFDIR && s.st_nlink > 1 {
            return Err(other("it is locked and has other hard links"));
        }
        if libc::fchflags(f.as_raw_fd(), st.st_flags & !LOCKS) != 0 {
            return Err(err());
        }
    }
    Ok(st.st_flags)
}

pub fn relock(s: &Spot, id: FileId, flags: u32) {
    let _ = relock_checked(s, id, flags);
}

pub fn relock_checked(s: &Spot, id: FileId, flags: u32) -> io::Result<()> {
    if flags == 0 {
        return Ok(());
    }
    let f = openat(
        s.dir.as_raw_fd(),
        &s.name,
        libc::O_RDONLY | libc::O_CLOEXEC | libc::O_SYMLINK | libc::O_NONBLOCK,
    )?;
    // SAFETY: as in `unlock`.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstat(f.as_raw_fd(), &mut st) != 0 {
            return Err(err());
        }
        if id_of(&st) != id {
            return Err(other(CHANGED));
        }
        if libc::fchflags(f.as_raw_fd(), flags) != 0 {
            return Err(err());
        }
    }
    Ok(())
}

/// Moves exactly the file identified by `id`. Returns the lock flags that were cleared.
pub fn move_exact(from: &Spot, to: &Spot, id: FileId) -> io::Result<u32> {
    let st = from.stat()?;
    if id_of(&st) != id {
        return Err(other(CHANGED));
    }
    let flags = unlock(&from.dir, &from.name, &st)?;
    if let Err(e) = rename(from, to) {
        let _ = relock_checked(from, id, flags);
        return Err(e);
    }
    // The name may have been swapped between the check and the rename.
    if to.id().ok() != Some(id) {
        let _ = rename(to, from);
        return Err(other(CHANGED));
    }
    Ok(flags)
}

fn unique(tag: &str) -> CString {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    CString::new(format!(
        ".owl-{tag}-{}-{}-{n}",
        std::process::id(),
        crate::fsutil::now_ms()
    ))
    .unwrap_or_default()
}

/// Compatibility entry point for privileged operations. The application
/// passes its original scan to Tree::erase instead.
pub fn erase_exact(at: &Spot, id: FileId, stop: &dyn Fn() -> bool) -> io::Result<()> {
    let tree = crate::tree::Tree::read(at, stop)?;
    if tree.id() != id {
        return Err(other(CHANGED));
    }
    tree.erase(at, stop)
}

pub(crate) fn erase_one(
    at: &Spot,
    id: FileId,
    contents: impl FnOnce(&Spot) -> io::Result<()>,
) -> io::Result<()> {
    let st = at.stat()?;
    if id_of(&st) != id {
        return Err(other(CHANGED));
    }
    let aside = Spot {
        dir: at.dir.try_clone()?,
        name: unique("erase"),
    };
    let flags = move_exact(at, &aside, id)?;
    let result = contents(&aside).and_then(|()| {
        if aside.id()? != id {
            return Err(other(CHANGED));
        }
        let flag = if st.st_mode & libc::S_IFMT == libc::S_IFDIR {
            libc::AT_REMOVEDIR
        } else {
            0
        };
        unlink(&aside.dir, &aside.name, flag)
    });
    if let Err(e) = result {
        let prefix = if st.st_mode & libc::S_IFMT == libc::S_IFDIR {
            "partially erased: "
        } else {
            ""
        };
        if aside.id().ok() != Some(id) || rename(&aside, at).is_err() {
            return Err(io::Error::other(format!(
                "{prefix}{e}. Check the temporary name {}",
                aside.name.to_string_lossy()
            )));
        }
        let relock_note = relock_checked(at, id, flags)
            .err()
            .map_or(String::new(), |re| {
                format!(" (could not restore lock: {re})")
            });
        return Err(io::Error::other(format!("{prefix}{e}{relock_note}")));
    }
    Ok(())
}

fn unlink(dir: &OwnedFd, n: &CStr, flag: i32) -> io::Result<()> {
    // SAFETY: descriptor and name are alive.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), n.as_ptr(), flag) } == 0 {
        Ok(())
    } else {
        Err(err())
    }
}

pub(crate) fn open_child(dir: &OwnedFd, n: &CStr) -> io::Result<OwnedFd> {
    openat(
        dir.as_raw_fd(),
        n,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
    )
}

pub(crate) fn names(dir: &OwnedFd) -> io::Result<Vec<CString>> {
    let mut v = Vec::new();
    // SAFETY: fdopendir takes ownership of the duplicate; closedir releases it.
    unsafe {
        let fd = openat(
            dir.as_raw_fd(),
            c".",
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )?;
        let d = libc::fdopendir(fd.as_raw_fd());
        if d.is_null() {
            return Err(err());
        }
        std::mem::forget(fd);
        loop {
            *libc::__error() = 0;
            let e = libc::readdir(d);
            if e.is_null() {
                if *libc::__error() != 0 {
                    let error = err();
                    libc::closedir(d);
                    return Err(error);
                }
                break;
            }
            let n = CStr::from_ptr((*e).d_name.as_ptr());
            if n != c"." && n != c".." {
                v.push(n.to_owned());
            }
        }
        libc::closedir(d);
    }
    Ok(v)
}

/// Who a folder belongs to and what it allows, so that it can be made again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Owner {
    mode: u16,
    uid: u32,
    gid: u32,
}

impl Owner {
    pub fn of(dir: &OwnedFd) -> io::Result<Self> {
        stat_at(dir, c".").map(|s| Self {
            mode: s.st_mode & 0o1777,
            uid: s.st_uid,
            gid: s.st_gid,
        })
    }
}

/// Makes a folder that is gone, and missing ones above it, the way it was. Folders that are there
/// stay as they are. Without `was`, only the owner may write to it.
pub fn remake(p: &Path, was: Option<Owner>) -> io::Result<OwnedFd> {
    match open_dir(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        r => return r,
    }
    let parent = p.parent().ok_or_else(|| other("no parent folder"))?;
    let above = remake(parent, was)?;
    let n = cstr(p.file_name().ok_or_else(|| other("no name"))?)?;
    // SAFETY: descriptor and name are alive.
    if unsafe { libc::mkdirat(above.as_raw_fd(), n.as_ptr(), 0o700) } != 0 {
        return Err(err());
    }
    let d = open_child(&above, &n)?;
    let s = stat_at(&d, c".")?;
    // Others may be able to rename things here, so this must be the folder that was just made.
    // SAFETY: geteuid never fails.
    if s.st_uid != unsafe { libc::geteuid() } || !names(&d)?.is_empty() {
        return Err(other(CHANGED));
    }
    // SAFETY: plain system calls on an owned descriptor.
    unsafe {
        if let Some(w) = was
            && (w.uid, w.gid) != (s.st_uid, s.st_gid)
            && libc::fchown(d.as_raw_fd(), w.uid, w.gid) != 0
        {
            return Err(err());
        }
        if libc::fchmod(d.as_raw_fd(), was.map_or(0o755, |w| w.mode)) != 0 {
            return Err(err());
        }
    }
    open_dir(p)
}

/// Opens the folder `n` inside `dir`, never through a symlink.
pub fn sub_dir(dir: &OwnedFd, n: &str) -> io::Result<OwnedFd> {
    openat(
        dir.as_raw_fd(),
        &cstr(Path::new(n))?,
        DIR | libc::O_NOFOLLOW,
    )
}

/// Creates the folder `n` inside `dir`. Fails if anything has that name.
pub fn new_dir(dir: &OwnedFd, n: &str, mode: u16) -> io::Result<OwnedFd> {
    let c = cstr(Path::new(n))?;
    // SAFETY: descriptor and name are alive.
    if unsafe { libc::mkdirat(dir.as_raw_fd(), c.as_ptr(), mode) } != 0 {
        return Err(err());
    }
    sub_dir(dir, n)
}

/// Opens the file `n` inside `dir`, never through a symlink. `new` creates it and refuses an existing one.
pub fn sub_file(dir: &OwnedFd, n: &str, new: bool) -> io::Result<std::fs::File> {
    let c = cstr(Path::new(n))?;
    let how = if new {
        libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_EXCL
    } else {
        libc::O_RDONLY | libc::O_NONBLOCK
    };
    // SAFETY: descriptor and name are alive; the new descriptor is owned by the result.
    unsafe {
        let fd = libc::openat(
            dir.as_raw_fd(),
            c.as_ptr(),
            how | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        );
        if fd < 0 {
            return Err(err());
        }
        Ok(std::fs::File::from(OwnedFd::from_raw_fd(fd)))
    }
}

/// Does it belong to the user this code runs as, and to nobody else?
pub fn private(fd: &impl AsRawFd) -> bool {
    // SAFETY: stat is plain data filled in by fstat.
    unsafe {
        let mut s: libc::stat = std::mem::zeroed();
        libc::fstat(fd.as_raw_fd(), &mut s) == 0
            && s.st_uid == libc::geteuid()
            && s.st_mode & 0o077 == 0
    }
}

/// Creates a folder and its missing parents, one descriptor at a time, never through a symlink.
pub fn make_dirs(p: &Path, mode: u16) -> io::Result<OwnedFd> {
    if let Ok(d) = open_dir(p) {
        return Ok(d);
    }
    let parent = p.parent().ok_or_else(|| other("no parent folder"))?;
    let d = make_dirs(parent, mode)?;
    let n = cstr(p.file_name().ok_or_else(|| other("no name"))?)?;
    // SAFETY: descriptor and name are alive.
    if unsafe { libc::mkdirat(d.as_raw_fd(), n.as_ptr(), mode) } != 0
        && err().raw_os_error() != Some(libc::EEXIST)
    {
        return Err(err());
    }
    openat(d.as_raw_fd(), &n, DIR | libc::O_NOFOLLOW)
}
