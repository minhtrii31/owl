//! SHA-256 from the system library.
use std::ffi::c_void;
use std::io::Read;
use std::path::Path;

unsafe extern "C" {
    fn CC_SHA256(data: *const c_void, len: u32, md: *mut u8) -> *mut u8;
    fn CC_SHA256_Init(c: *mut Ctx) -> i32;
    fn CC_SHA256_Update(c: *mut Ctx, data: *const c_void, len: u32) -> i32;
    fn CC_SHA256_Final(md: *mut u8, c: *mut Ctx) -> i32;
}

#[repr(C)]
struct Ctx {
    count: [u32; 2],
    hash: [u32; 8],
    wbuf: [u32; 16],
}

pub type Digest = [u8; 32];

pub fn sha256(b: &[u8]) -> Digest {
    let mut d = [0; 32];
    // SAFETY: data and output buffers are valid for the given lengths.
    unsafe { CC_SHA256(b.as_ptr().cast(), b.len() as u32, d.as_mut_ptr()) };
    d
}

/// Hash of a file (including its resource fork when hashing completely), or of its first `limit` bytes.
pub fn file(p: &Path, limit: Option<u64>, stop: &dyn Fn() -> bool) -> std::io::Result<Digest> {
    file_telling(p, limit, stop, &|_| ())
}

/// The same, and says how many bytes it has read each time it has read some.
pub fn file_telling(
    p: &Path,
    limit: Option<u64>,
    stop: &dyn Fn() -> bool,
    read: &dyn Fn(u64),
) -> std::io::Result<Digest> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(p)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let fd = f.as_raw_fd();
    let mut f = f.take(limit.unwrap_or(u64::MAX));
    let mut c = Ctx {
        count: [0; 2],
        hash: [0; 8],
        wbuf: [0; 16],
    };
    let mut d = [0; 32];
    let mut buf = vec![0u8; 256 * 1024];
    // SAFETY: the context has the layout of CC_SHA256_CTX and is used in order.
    unsafe {
        CC_SHA256_Init(&mut c);
        loop {
            if stop() {
                return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
            }
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            CC_SHA256_Update(&mut c, buf.as_ptr().cast(), n as u32);
            read(n as u64);
        }
        if limit.is_none() {
            let rfork = read_resource_fork(fd)?;
            match rfork {
                None => {
                    CC_SHA256_Update(&mut c, [0u8].as_ptr().cast(), 1);
                }
                Some(bytes) => {
                    let len = (bytes.len() as u64).to_le_bytes();
                    CC_SHA256_Update(&mut c, [1u8].as_ptr().cast(), 1);
                    CC_SHA256_Update(&mut c, len.as_ptr().cast(), len.len() as u32);
                    for chunk in bytes.chunks(1024 * 1024) {
                        if stop() {
                            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
                        }
                        CC_SHA256_Update(&mut c, chunk.as_ptr().cast(), chunk.len() as u32);
                    }
                }
            }
        }
        CC_SHA256_Final(d.as_mut_ptr(), &mut c);
    }
    Ok(d)
}

fn read_resource_fork(fd: std::os::fd::RawFd) -> std::io::Result<Option<Vec<u8>>> {
    let attr = c"com.apple.ResourceFork";
    loop {
        // SAFETY: querying length on a live owned descriptor.
        let need = unsafe { libc::fgetxattr(fd, attr.as_ptr(), std::ptr::null_mut(), 0, 0, 0) };
        if need < 0 {
            let e = std::io::Error::last_os_error();
            return match e.raw_os_error() {
                Some(libc::ENOATTR | libc::ENOTSUP) => Ok(None),
                _ => Err(e),
            };
        }
        if need == 0 {
            return Ok(Some(Vec::new()));
        }
        let mut out = vec![0u8; need as usize];
        // SAFETY: buffer has `need` writable bytes.
        let got =
            unsafe { libc::fgetxattr(fd, attr.as_ptr(), out.as_mut_ptr().cast(), out.len(), 0, 0) };
        if got < 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::ERANGE) {
                continue;
            }
            return Err(e);
        }
        out.truncate(got as usize);
        return Ok(Some(out));
    }
}

/// Has the file a resource fork, or can that not be told?
pub fn may_have_resource_fork(p: &Path) -> bool {
    let Ok(c) = crate::fsutil::cstr(p) else {
        return true;
    };
    // SAFETY: querying length for a valid C path, without following links.
    let n = unsafe {
        libc::getxattr(
            c.as_ptr(),
            c"com.apple.ResourceFork".as_ptr(),
            std::ptr::null_mut(),
            0,
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    n >= 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOATTR)
}

/// Non-volatile custom extended attributes whose values may differ between two copies.
pub fn data_xattr_names(p: &Path) -> std::io::Result<Vec<String>> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(p)?;
    let fd = f.as_raw_fd();
    // SAFETY: querying list length on a live descriptor.
    let need = unsafe { libc::flistxattr(fd, std::ptr::null_mut(), 0, 0) };
    if need < 0 {
        let e = std::io::Error::last_os_error();
        return match e.raw_os_error() {
            Some(libc::ENOATTR | libc::ENOTSUP) => Ok(Vec::new()),
            _ => Err(e),
        };
    }
    if need == 0 {
        return Ok(Vec::new());
    }
    let mut buf = vec![0u8; need as usize];
    // SAFETY: buffer has `need` writable bytes.
    let got = unsafe { libc::flistxattr(fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
    if got < 0 {
        return Err(std::io::Error::last_os_error());
    }
    buf.truncate(got as usize);
    let mut names: Vec<String> = buf
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .filter(|n| {
            n != "com.apple.ResourceFork"
                && !matches!(
                    n.as_str(),
                    "com.apple.lastuseddate#PS"
                        | "com.apple.provenance"
                        | "com.apple.quarantine"
                        | "com.apple.macl"
                        | "com.apple.FinderInfo"
                        | "com.apple.metadata:_kMDItemUserTags"
                        | "com.apple.metadata:kMDItemWhereFroms"
                        | "com.apple.metadata:kMDItemDownloadedDate"
                        | "com.apple.cs.CodeDirectory"
                        | "com.apple.cs.CodeRequirements"
                        | "com.apple.cs.CodeSignature"
                        | "com.apple.fs.compression"
                        | "com.apple.decmpfs"
                )
        })
        .collect();
    names.sort();
    Ok(names)
}

pub fn hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}
