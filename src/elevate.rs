//! Getting administrator rights for one operation. Nothing stays installed.
//!
//! An `SMAppService` daemon was tried first: from an ad-hoc signed app macOS
//! refuses it until the user approves it in System Settings, and every rebuild
//! would ask again. So Owl asks for the password when an operation needs it.
//! In Terminal that is `sudo`, in the app the standard macOS dialog. The helper
//! is copied to a folder only root can write, its hash is checked there, and
//! only that copy runs, so nobody can swap it after the password was entered.
use crate::env::Env;
use crate::helper::{Answer, Ask, Root, VERSION};
use std::ffi::{CString, c_char, c_void};
use std::fs::File;
use std::io::{BufRead, BufReader, IsTerminal, Write};
use std::os::fd::FromRawFd;
use std::process::{Child, Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// The user closed the password dialog. Nothing was changed.
    Cancelled,
    Failed(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("the administrator password was not entered"),
            Self::Failed(s) => f.write_str(s),
        }
    }
}

enum Link {
    /// Sandbox: the same code, without root, on the fake disk.
    Local(Box<Root>),
    Pipe {
        out: File,
        input: BufReader<File>,
        child: Option<Child>,
    },
}

pub struct Session(Link);

const BOOT: &str = r#"set -eu
umask 077
d=$(/usr/bin/mktemp -d /private/var/root/.owl.XXXXXXXX)
trap '/bin/rm -rf "$d"' EXIT
/bin/cp "$1" "$d/owl-helper"
h=$(/sbin/sha256sum <"$d/owl-helper")
[ "${h%% *}" = "$2" ] || exit 97
/bin/chmod 700 "$d/owl-helper"
if /usr/bin/xattr -p com.apple.quarantine "$d/owl-helper" >/dev/null 2>&1; then
  /usr/bin/xattr -d com.apple.quarantine "$d/owl-helper"
fi
"$d/owl-helper"
"#;

#[repr(C)]
struct AuthItem {
    name: *const c_char,
    len: usize,
    value: *mut c_void,
    flags: u32,
}
#[repr(C)]
struct AuthItems {
    count: u32,
    items: *mut AuthItem,
}
#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn AuthorizationCreate(
        rights: *const AuthItems,
        env: *const AuthItems,
        flags: u32,
        auth: *mut *mut c_void,
    ) -> i32;
    fn AuthorizationCopyRights(
        auth: *mut c_void,
        rights: *const AuthItems,
        env: *const AuthItems,
        flags: u32,
        out: *mut *mut AuthItems,
    ) -> i32;
    fn AuthorizationFree(auth: *mut c_void, flags: u32) -> i32;
}

type Execute = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    u32,
    *const *mut c_char,
    *mut *mut libc::FILE,
) -> i32;

/// Deprecated for years but still the only way to run a tool as root once without
/// installing anything. Looked up at run time so Owl still works if Apple drops it.
fn execute_fn() -> Option<Execute> {
    // SAFETY: the symbol, when present, has this signature.
    unsafe {
        let p = libc::dlsym(
            libc::RTLD_DEFAULT,
            c"AuthorizationExecuteWithPrivileges".as_ptr(),
        );
        (!p.is_null()).then(|| std::mem::transmute::<*mut c_void, Execute>(p))
    }
}

impl Session {
    /// Asks for the password now, so that a refusal comes before anything is changed.
    pub fn open(env: &Env, prompt: &str) -> Result<Self, Refused> {
        if !env.live {
            return Ok(Self(Link::Local(Box::new(Root::new(env.clone())))));
        }
        let f = |s: String| Refused::Failed(s);
        let helper = env
            .helper()
            .ok_or_else(|| f("owl-helper is missing from the app. Reinstall Owl".into()))?;
        let body = std::fs::read(&helper).map_err(|e| f(e.to_string()))?;
        let hash = crate::hash::hex(&crate::hash::sha256(&body));
        let path = helper.to_string_lossy().into_owned();
        let terminal = std::io::stdin().is_terminal() && std::env::var_os("OWL_DIALOG").is_none();
        // SAFETY: geteuid never fails.
        let is_root = unsafe { libc::geteuid() } == 0;
        let mut s = if terminal || is_root {
            Self::sudo(&path, &hash, prompt)?
        } else {
            Self::dialog(&path, &hash, prompt)?
        };
        match s.read() {
            Ok(Answer::Hello { version }) if version == VERSION => Ok(s),
            Ok(_) => Err(f("the helper is a different version. Reinstall Owl".into())),
            Err(_) if terminal => Err(Refused::Cancelled),
            Err(e) => Err(f(format!("the administrator helper did not start: {e}"))),
        }
    }

    fn sudo(path: &str, hash: &str, prompt: &str) -> Result<Self, Refused> {
        let mut c = Command::new("/usr/bin/sudo")
            .args([
                "-p",
                &format!("{prompt}\nPassword for %u: "),
                "--",
                "/bin/sh",
                "-c",
                BOOT,
                "owl",
                path,
                hash,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| Refused::Failed(e.to_string()))?;
        let (Some(i), Some(o)) = (c.stdin.take(), c.stdout.take()) else {
            return Err(Refused::Failed("no connection to the helper".into()));
        };
        let out = File::from(std::os::fd::OwnedFd::from(i));
        let input = BufReader::new(File::from(std::os::fd::OwnedFd::from(o)));
        Ok(Self(Link::Pipe {
            out,
            input,
            child: Some(c),
        }))
    }

    fn dialog(path: &str, hash: &str, prompt: &str) -> Result<Self, Refused> {
        const CANCELLED: i32 = -60006;
        let exec = execute_fn().ok_or_else(|| {
            Refused::Failed("this macOS version offers no way to ask for a password here. Use the owl command in Terminal".into())
        })?;
        let text = CString::new(crate::i18n::shown(prompt).replace('\0', "")).unwrap_or_default();
        // SAFETY: all pointers outlive the calls; the authorization is freed on every path.
        unsafe {
            let mut auth = std::ptr::null_mut();
            let st = AuthorizationCreate(std::ptr::null(), std::ptr::null(), 0, &mut auth);
            if st != 0 {
                return Err(Refused::Failed(format!("macOS refused the request ({st})")));
            }
            let mut right = AuthItem {
                name: c"system.privilege.admin".as_ptr(),
                len: 0,
                value: std::ptr::null_mut(),
                flags: 0,
            };
            let rights = AuthItems {
                count: 1,
                items: &mut right,
            };
            let mut msg = AuthItem {
                name: c"prompt".as_ptr(),
                len: text.as_bytes().len(),
                value: text.as_ptr() as *mut c_void,
                flags: 0,
            };
            let envs = AuthItems {
                count: 1,
                items: &mut msg,
            };
            // interaction allowed | extend rights | preauthorize
            let st =
                AuthorizationCopyRights(auth, &rights, &envs, 1 | 2 | 16, std::ptr::null_mut());
            if st != 0 {
                AuthorizationFree(auth, 8);
                return Err(if st == CANCELLED {
                    Refused::Cancelled
                } else {
                    Refused::Failed(format!("macOS refused the request ({st})"))
                });
            }
            // -p keeps root rights although the real user id is still the user's;
            // env -i drops anything the calling environment could smuggle in.
            let args: Vec<CString> = ["-i", "/bin/sh", "-p", "-c", BOOT, "owl", path, hash]
                .iter()
                .filter_map(|a| CString::new(*a).ok())
                .collect();
            let mut argv: Vec<*mut c_char> = args.iter().map(|a| a.as_ptr().cast_mut()).collect();
            argv.push(std::ptr::null_mut());
            let mut pipe: *mut libc::FILE = std::ptr::null_mut();
            let st = exec(auth, c"/usr/bin/env".as_ptr(), 0, argv.as_ptr(), &mut pipe);
            AuthorizationFree(auth, 8); // destroy the right, so nothing can reuse it
            if st != 0 || pipe.is_null() {
                return Err(if st == CANCELLED {
                    Refused::Cancelled
                } else {
                    Refused::Failed(format!("macOS refused the request ({st})"))
                });
            }
            let fd = libc::fileno(pipe);
            let (a, b) = (libc::dup(fd), libc::dup(fd));
            libc::fclose(pipe);
            if a < 0 || b < 0 {
                return Err(Refused::Failed("no connection to the helper".into()));
            }
            Ok(Self(Link::Pipe {
                out: File::from_raw_fd(a),
                input: BufReader::new(File::from_raw_fd(b)),
                child: None,
            }))
        }
    }

    fn read(&mut self) -> Result<Answer, String> {
        let Link::Pipe { input, .. } = &mut self.0 else {
            return Err("no pipe".into());
        };
        let mut l = String::new();
        match input.read_line(&mut l) {
            Ok(0) => Err("the helper stopped".into()),
            Ok(_) => serde_json::from_str(&l).map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Sends one request. `each` sees every item's result as it arrives.
    pub fn ask(
        &mut self,
        ask: Ask,
        each: &mut dyn FnMut(usize, Result<u32, String>),
    ) -> Result<(), String> {
        let mut end = None;
        let mut take = |a: Answer| match a {
            Answer::Item { n, ok, why, flags } => each(n, if ok { Ok(flags) } else { Err(why) }),
            Answer::End { ok, why } => end = Some(if ok { Ok(()) } else { Err(why) }),
            Answer::Hello { .. } => {}
        };
        match &mut self.0 {
            Link::Local(r) => r.handle(ask, &mut take),
            Link::Pipe { out, .. } => {
                let mut b = serde_json::to_vec(&ask).map_err(|e| e.to_string())?;
                b.push(b'\n');
                out.write_all(&b).map_err(|e| e.to_string())?;
                loop {
                    let a = self.read()?;
                    let last = matches!(a, Answer::End { .. });
                    match a {
                        Answer::Item { n, ok, why, flags } => {
                            each(n, if ok { Ok(flags) } else { Err(why) })
                        }
                        Answer::End { ok, why } => return if ok { Ok(()) } else { Err(why) },
                        Answer::Hello { .. } => {}
                    }
                    debug_assert!(!last);
                }
            }
        }
        end.unwrap_or_else(|| Err("the helper gave no answer".into()))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Link::Pipe { out, child, .. } = &mut self.0 {
            // Closing its input ends the helper, which deletes its own copy.
            if let Ok(null) = File::open("/dev/null") {
                *out = null;
            }
            if let Some(c) = child {
                let _ = c.wait();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boot_script_handles_quarantined_clean_and_tampered_helpers() {
        let f = crate::tests::fx::Fx::new();
        let stage = f.env.s("root-stage");
        std::fs::create_dir_all(&stage).unwrap();
        let script = BOOT.replace(
            "/private/var/root/.owl.XXXXXXXX",
            &format!("{}/.owl.XXXXXXXX", stage.display()),
        );
        let src = f.env.s("helper.c");
        std::fs::write(&src, "int main(void) { return 0; }\n").unwrap();
        let helper = f.env.s("owl-helper");
        let st = Command::new("/usr/bin/clang")
            .arg(&src)
            .arg("-o")
            .arg(&helper)
            .status()
            .unwrap();
        assert!(st.success());
        let st = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&helper)
            .status()
            .unwrap();
        assert!(st.success());
        let hash = crate::hash::hex(&crate::hash::sha256(&std::fs::read(&helper).unwrap()));

        // Clean copy (no quarantine attribute): must succeed under `set -eu`.
        let out = Command::new("/usr/bin/env")
            .args(["-i", "/bin/sh", "-p", "-c", &script, "owl"])
            .arg(&helper)
            .arg(&hash)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out);

        // Quarantined copy: the flag stays on the source, is removed from the copy, and the copy runs.
        let st = Command::new("/usr/bin/xattr")
            .args([
                "-w",
                "com.apple.quarantine",
                "0081;00000000;Test;00000000-0000-0000-0000-000000000000",
            ])
            .arg(&helper)
            .status()
            .unwrap();
        assert!(st.success());
        let out = Command::new("/usr/bin/env")
            .args(["-i", "/bin/sh", "-p", "-c", &script, "owl"])
            .arg(&helper)
            .arg(&hash)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out);
        assert!(
            crate::fsutil::xattr(&helper, "com.apple.quarantine").is_some(),
            "source quarantine flag should remain untouched"
        );

        // Hash mismatch must abort with code 97 before running or clearing quarantine.
        let bad = Command::new("/usr/bin/env")
            .args(["-i", "/bin/sh", "-p", "-c", &script, "owl"])
            .arg(&helper)
            .arg("0".repeat(64))
            .output()
            .unwrap();
        assert_eq!(bad.status.code(), Some(97));
        assert!(std::fs::read_dir(&stage).unwrap().next().is_none());
    }
}
