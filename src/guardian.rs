//! Owl's side of owl-guard: starts it, talks to it and notices when it ends.
use crate::env::Env;
use crate::guard::{Hello, Say, Tell, Wish, program::GIVE_BACK};
use crate::settings::storage;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// Why the fixed brightness was switched off, as kept in the settings and as told.
pub const WHY: &[(&str, &str)] = &[
    (
        "contested",
        "Owl switched it off, because something else on this Mac kept changing the brightness of the Touch Bar.",
    ),
    (
        "refused",
        "Owl switched it off, because macOS did not accept the brightness.",
    ),
    (
        "crashed",
        "Owl switched it off, because the part of Owl that does this ended unexpectedly three times within an hour.",
    ),
];

/// What becomes of a guard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heard {
    Tell(Tell),
    /// It ended. `well`: because it was told to.
    Ended {
        well: bool,
    },
}

pub struct Guard {
    pid: i32,
    input: File,
    /// Closed once the process is gone.
    ended: Receiver<()>,
}

fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let (r, w) = io::pipe()?;
    Ok((r.into(), w.into()))
}

/// Starts a program in a session of its own, with nothing of Owl open in it but these two ends.
fn start(program: &Path, arg: &CString, input: &OwnedFd, output: &OwnedFd) -> io::Result<i32> {
    const CLOEXEC_DEFAULT: i32 = 0x4000;
    const SETSID: i32 = 0x0400;
    let path = crate::fsutil::cstr(program)?;
    let argv = [
        path.as_ptr().cast_mut(),
        arg.as_ptr().cast_mut(),
        std::ptr::null_mut(),
    ];
    // As for Owl itself: less memory at the cost of a little speed.
    let env = [
        c"MallocSpaceEfficient=1".as_ptr().cast_mut(),
        std::ptr::null_mut(),
    ];
    let check = |r: i32| {
        if r == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(r))
        }
    };
    let mut pid = 0;
    // SAFETY: both objects are made before use and destroyed once; all strings and arrays outlive
    // the call and the arrays end in null.
    unsafe {
        let mut files = std::mem::zeroed();
        let mut how = std::mem::zeroed();
        check(libc::posix_spawn_file_actions_init(&mut files))?;
        check(libc::posix_spawnattr_init(&mut how))?;
        let r = (|| {
            check(libc::posix_spawn_file_actions_adddup2(
                &mut files,
                input.as_raw_fd(),
                0,
            ))?;
            check(libc::posix_spawn_file_actions_adddup2(
                &mut files,
                output.as_raw_fd(),
                1,
            ))?;
            check(libc::posix_spawn_file_actions_addopen(
                &mut files,
                2,
                c"/dev/null".as_ptr(),
                libc::O_WRONLY,
                0,
            ))?;
            check(libc::posix_spawnattr_setflags(
                &mut how,
                (CLOEXEC_DEFAULT | SETSID) as libc::c_short,
            ))?;
            check(libc::posix_spawn(
                &mut pid,
                path.as_ptr(),
                &files,
                &how,
                argv.as_ptr(),
                env.as_ptr(),
            ))
        })();
        libc::posix_spawn_file_actions_destroy(&mut files);
        libc::posix_spawnattr_destroy(&mut how);
        r?;
    }
    Ok(pid)
}

/// Waits for the end of a child. True when it ended by itself and without an error.
fn reap(pid: i32) -> bool {
    let mut status = 0;
    loop {
        // SAFETY: a child of this process that nobody else waits for.
        let r = unsafe { libc::waitpid(pid, &mut status, 0) };
        if r == pid {
            return libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0;
        }
        if r < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return false;
        }
    }
}

impl Guard {
    /// `hear` runs on a thread of its own.
    pub fn start(
        env: &Env,
        hello: Hello,
        wish: Wish,
        here: bool,
        hear: impl Fn(Heard) + Send + 'static,
    ) -> io::Result<Self> {
        let program = env
            .guard()
            .ok_or_else(|| io::Error::other("owl-guard is missing"))?;
        let folder = crate::usage::store::usage_dir(env);
        storage::directory(&folder, true)?;
        let (theirs_in, ours_in) = pipe()?;
        let (ours_out, theirs_out) = pipe()?;
        let pid = start(
            &program,
            &crate::fsutil::cstr(&folder)?,
            &theirs_in,
            &theirs_out,
        )?;
        drop((theirs_in, theirs_out));
        // Owl must never wait for the guard, whatever became of it.
        // SAFETY: an owned descriptor.
        unsafe { libc::fcntl(ours_in.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
        let (gone, ended) = channel();
        let me = Self {
            pid,
            input: File::from(ours_in),
            ended,
        };
        std::thread::Builder::new()
            .name("guard".into())
            .stack_size(256 << 10)
            .spawn(move || {
                for line in BufReader::new(File::from(ours_out)).lines() {
                    let Ok(line) = line else { break };
                    if let Ok(t) = serde_json::from_str(&line) {
                        hear(Heard::Tell(t));
                    }
                }
                let well = reap(pid);
                drop(gone);
                hear(Heard::Ended { well });
            })?;
        me.say(&Say::Hello(hello));
        me.say(&Say::Here(here));
        me.say(&Say::Set(wish));
        Ok(me)
    }

    /// What does not fit is lost: then the guard does not read, and ends soon.
    pub fn say(&self, s: &Say) {
        if let Ok(mut line) = serde_json::to_vec(s) {
            line.push(b'\n');
            let _ = (&self.input).write_all(&line);
        }
    }

    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// Ends one that no longer answers.
    pub fn kill(&self) {
        if self.ended.try_recv() == Err(std::sync::mpsc::TryRecvError::Empty) {
            // SAFETY: a child that was not waited for yet, so the number is still its own.
            unsafe { libc::kill(self.pid, libc::SIGKILL) };
        }
    }

    /// Says goodbye and waits a moment until the Touch Bar is back with macOS.
    pub fn stop(self) {
        self.say(&Say::Bye);
        let Self { input, ended, .. } = self;
        drop(input);
        let _ = ended.recv_timeout(Duration::from_secs(1));
    }
}

/// Gives the Touch Bar back after a guard that could not do it itself. Not for the main thread.
pub fn give_back(env: &Env) -> io::Result<()> {
    let program = env
        .guard()
        .ok_or_else(|| io::Error::other("owl-guard is missing"))?;
    let arg = CString::new(GIVE_BACK)?;
    // SAFETY: opens a device by its fixed path; a negative result is not used.
    let null = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if null < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just opened, and owned by nobody else.
    let null = unsafe { OwnedFd::from_raw_fd(null) };
    let pid = start(&program, &arg, &null, &null)?;
    let (done, wait) = channel();
    std::thread::spawn(move || {
        let _ = done.send(reap(pid));
    });
    if wait.recv_timeout(Duration::from_secs(5)).is_err() {
        // SAFETY: a child that was not waited for yet.
        unsafe { libc::kill(pid, libc::SIGKILL) };
        return Err(io::Error::other("owl-guard did not finish"));
    }
    Ok(())
}
