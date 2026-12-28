//! Read-only queries through the system's SQLite.
use crate::fsutil::cstr;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;

#[link(name = "sqlite3")]
unsafe extern "C" {
    fn sqlite3_open_v2(
        f: *const c_char,
        db: *mut *mut c_void,
        flags: c_int,
        vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_prepare_v2(
        db: *mut c_void,
        q: *const c_char,
        n: c_int,
        st: *mut *mut c_void,
        tail: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_step(st: *mut c_void) -> c_int;
    fn sqlite3_column_count(st: *mut c_void) -> c_int;
    fn sqlite3_column_text(st: *mut c_void, i: c_int) -> *const u8;
    fn sqlite3_finalize(st: *mut c_void) -> c_int;
    fn sqlite3_close(db: *mut c_void) -> c_int;
}

/// None when the database cannot be opened or the query does not fit it.
pub fn query(db: &Path, sql: &str) -> Option<Vec<Vec<String>>> {
    let (f, q) = (cstr(db).ok()?, CString::new(sql).ok()?);
    let mut rows = Vec::new();
    // SAFETY: handles are checked and released; text is copied before the next step.
    unsafe {
        let (mut h, mut st) = (std::ptr::null_mut(), std::ptr::null_mut());
        let ok = sqlite3_open_v2(f.as_ptr(), &mut h, 1, std::ptr::null()) == 0
            && sqlite3_prepare_v2(h, q.as_ptr(), -1, &mut st, std::ptr::null_mut()) == 0;
        let mut done_ok = false;
        if ok {
            let mut rc = sqlite3_step(st);
            while rc == 100 {
                rows.push(
                    (0..sqlite3_column_count(st))
                        .map(|i| {
                            let t = sqlite3_column_text(st, i);
                            if t.is_null() {
                                String::new()
                            } else {
                                CStr::from_ptr(t.cast()).to_string_lossy().into_owned()
                            }
                        })
                        .collect(),
                );
                rc = sqlite3_step(st);
            }
            done_ok = rc == 101;
            sqlite3_finalize(st);
        }
        sqlite3_close(h);
        (ok && done_ok).then_some(rows)
    }
}
