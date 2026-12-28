//! Writes for Owl's own files. Anchor the transaction to the directory descriptor.
use crate::{fdops, fsutil};
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

fn check(m: &std::fs::Metadata) -> io::Result<()> {
    // SAFETY: getuid takes no arguments.
    if m.uid() != unsafe { libc::getuid() } || m.mode() & 0o022 != 0 {
        return Err(io::Error::other(
            "Owl cannot verify ownership or write access",
        ));
    }
    Ok(())
}

pub(crate) fn directory(path: &Path, create: bool) -> io::Result<File> {
    if create {
        fdops::make_dirs(path, 0o700)?;
    }
    let dir = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW_ANY | libc::O_CLOEXEC)
        .open(path)?;
    check(&dir.metadata()?)?;
    Ok(dir)
}

pub(crate) fn open_in(dir: &File, name: &CStr, flags: i32) -> io::Result<File> {
    // SAFETY: dir and name are valid and live. The optional creation mode is supplied.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOFOLLOW,
            0o600 as libc::c_int,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a new owned descriptor.
    let f = unsafe { File::from_raw_fd(fd) };
    let m = f.metadata()?;
    if !m.is_file() || m.nlink() != 1 {
        return Err(io::Error::other("The file may be shared or linked"));
    }
    check(&m)?;
    Ok(f)
}

pub(crate) fn read_in(dir: &File, name: &CStr) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    open_in(dir, name, libc::O_RDONLY)?.read_to_end(&mut data)?;
    Ok(data)
}

/// Appends bytes to a single-link file owned by this user inside `dir`, creating it with mode 0600.
/// Others can read them at once, but macOS decides when they reach the disk: only for what may
/// be lost with the power.
pub(crate) fn append_in(dir: &File, name: &CStr, data: &[u8]) -> io::Result<()> {
    open_in(dir, name, libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND)?.write_all(data)
}

/// Returns regular file names in `dir`, ignoring dotfiles and subdirectories.
pub(crate) fn list_in(dir: &File) -> io::Result<Vec<String>> {
    // SAFETY: dup creates an independent fd for fdopendir to own.
    let fd = unsafe { libc::dup(dir.as_raw_fd()) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is a fresh owned directory descriptor.
    let dp = unsafe { libc::fdopendir(fd) };
    if dp.is_null() {
        let e = io::Error::last_os_error();
        // SAFETY: fdopendir failed so fd is still ours to close.
        unsafe { libc::close(fd) };
        return Err(e);
    }
    // SAFETY: rewind ensures repeated scans start at the beginning.
    unsafe { libc::rewinddir(dp) };
    let mut names = Vec::new();
    loop {
        // SAFETY: dp is a valid DIR* stream.
        let ent = unsafe { libc::readdir(dp) };
        if ent.is_null() {
            break;
        }
        // SAFETY: d_name is NUL-terminated inside dirent.
        let name = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
        if let Ok(s) = name.to_str()
            && !s.starts_with('.')
        {
            names.push(s.to_owned());
        }
    }
    // SAFETY: closes dp and its dup'd fd once.
    unsafe { libc::closedir(dp) };
    names.sort();
    Ok(names)
}

pub(crate) fn unlink_in(dir: &File, name: &CStr) -> io::Result<()> {
    // SAFETY: dir and name are valid for the call.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) } != 0 {
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::NotFound {
            return Err(e);
        }
    }
    dir.sync_all()
}

pub(crate) fn rename_in(from_dir: &File, from: &CStr, to_dir: &File, to: &CStr) -> io::Result<()> {
    // SAFETY: both directory descriptors and names are valid.
    if unsafe {
        libc::renameat(
            from_dir.as_raw_fd(),
            from.as_ptr(),
            to_dir.as_raw_fd(),
            to.as_ptr(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    let _ = from_dir.sync_all();
    to_dir.sync_all()
}

pub(crate) fn size_in(dir: &File, name: &CStr) -> u64 {
    open_in(dir, name, libc::O_RDONLY)
        .and_then(|f| f.metadata())
        .map_or(0, |m| m.len())
}

fn parent(path: &Path, create: bool) -> io::Result<(File, CString)> {
    let dir = directory(
        path.parent()
            .ok_or_else(|| io::Error::other("No parent folder"))?,
        create,
    )?;
    let name = fsutil::cstr(
        path.file_name()
            .ok_or_else(|| io::Error::other("No file name"))?,
    )?;
    Ok((dir, name))
}

pub(crate) fn read(path: &Path) -> io::Result<Vec<u8>> {
    let (d, n) = parent(path, false)?;
    read_in(&d, &n)
}

pub(crate) struct Backup {
    dir: File,
    name: CString,
    file: File,
}

impl Backup {
    fn matches(&self) -> io::Result<()> {
        let original = self.file.metadata()?;
        let current = open_in(&self.dir, &self.name, libc::O_RDONLY)?.metadata()?;
        if original.dev() != current.dev() || original.ino() != current.ino() {
            return Err(io::Error::other(fdops::CHANGED));
        }
        Ok(())
    }

    pub(crate) fn remove(self) -> io::Result<()> {
        self.matches()?;
        // SAFETY: directory descriptor and name are valid for the call.
        if unsafe { libc::unlinkat(self.dir.as_raw_fd(), self.name.as_ptr(), 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        self.dir.sync_all()
    }
}

fn stage(dir: &File, data: &[u8]) -> io::Result<Backup> {
    // SAFETY: arc4random returns an integer, no arguments.
    let salt = unsafe { libc::arc4random() };
    let name = fsutil::cstr(format!(".owl-{}-{salt:08x}.tmp", std::process::id()))?;
    let mut tmp = Backup {
        dir: dir.try_clone()?,
        file: open_in(dir, &name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?,
        name,
    };
    if let Err(e) = tmp
        .file
        .write_all(data)
        .and_then(|()| tmp.file.sync_all())
        .and_then(|()| dir.sync_all())
    {
        let _ = tmp.remove();
        return Err(e);
    }
    Ok(tmp)
}

pub(crate) fn backup(dir: &Path, data: &[u8]) -> io::Result<Backup> {
    stage(&directory(dir, true)?, data)
}

pub(crate) fn replace_in(dir: &File, name: &CStr, data: &[u8]) -> io::Result<()> {
    let previous = match open_in(dir, name, libc::O_RDONLY) {
        Ok(f) => Some(f),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let tmp = stage(dir, data)?;
    let publish = || {
        tmp.matches()?;
        let flags = if let Some(f) = previous {
            let before = f.metadata()?;
            let now = open_in(dir, name, libc::O_RDONLY)?.metadata()?;
            if before.dev() != now.dev() || before.ino() != now.ino() {
                return Err(io::Error::other(fdops::CHANGED));
            }
            0
        } else {
            libc::RENAME_EXCL
        };
        // SAFETY: both names refer to entries in the same open directory.
        if unsafe {
            libc::renameatx_np(
                dir.as_raw_fd(),
                tmp.name.as_ptr(),
                dir.as_raw_fd(),
                name.as_ptr(),
                flags,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    if let Err(e) = publish() {
        let _ = tmp.remove();
        return Err(e);
    }
    dir.sync_all()
}

pub(crate) fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    let (d, n) = parent(path, true)?;
    replace_in(&d, &n, data)
}
