//! Running system tools: absolute paths only, no shell, always with a time and output limit.
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAX_OUTPUT: usize = 32 * 1024 * 1024;

#[derive(Debug, Default, Clone)]
pub struct Out {
    pub code: i32,
    pub out: String,
    pub err: String,
}

impl Out {
    pub fn ok(&self) -> bool {
        self.code == 0
    }
    /// First useful line of the error, for showing to the user.
    pub fn reason(&self) -> String {
        let t = if self.err.trim().is_empty() {
            &self.out
        } else {
            &self.err
        };
        t.lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("the tool reported no reason")
            .trim()
            .to_owned()
    }
}

pub fn tool(path: &str, args: &[&str]) -> Out {
    tool_in(path, args, None, Duration::from_secs(30))
}

pub fn tool_in(path: &str, args: &[&str], input: Option<&[u8]>, limit: Duration) -> Out {
    tool_env(path, args, &[], input, limit)
}

fn set_nonblock(fd: i32) {
    // SAFETY: fcntl on an open pipe descriptor owned by ChildStdout/ChildStderr.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

fn drain_fd(fd: i32, buf: &mut Vec<u8>, truncated: &mut bool) -> bool {
    let mut chunk = [0u8; 8192];
    loop {
        // SAFETY: reading from an owned non-blocking pipe descriptor into a stack buffer.
        let n = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), chunk.len()) };
        if n > 0 {
            let slice = &chunk[..n as usize];
            let room = MAX_OUTPUT.saturating_sub(buf.len());
            if room > 0 {
                buf.extend_from_slice(&slice[..slice.len().min(room)]);
            }
            if slice.len() > room {
                *truncated = true;
            }
        } else if n == 0 {
            return true;
        } else {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::WouldBlock {
                return false;
            }
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return true;
        }
    }
}

fn kill_group(pid: u32) {
    // SAFETY: signaling the process group created by process_group(0) for our own child.
    unsafe {
        let _ = libc::killpg(pid as libc::pid_t, libc::SIGKILL);
    }
}

pub fn tool_env(
    path: &str,
    args: &[&str],
    vars: &[(&str, &str)],
    input: Option<&[u8]>,
    limit: Duration,
) -> Out {
    debug_assert!(path.starts_with('/'));
    let fail = |e: String| Out {
        code: -1,
        out: String::new(),
        err: e,
    };
    let mut c = match Command::new(path)
        .args(args)
        .env("LC_ALL", "C")
        .envs(vars.iter().copied())
        .process_group(0)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return fail(format!("{path}: {e}")),
    };
    let pid = c.id();
    let mut stdin = c.stdin.take();
    let mut stdin_pos = 0usize;
    let input_bytes = input.unwrap_or(&[]);
    if let Some(ref s) = stdin {
        set_nonblock(s.as_raw_fd());
    }
    if input_bytes.is_empty() {
        drop(stdin.take());
    }
    let mut stdout = c.stdout.take();
    let mut stderr = c.stderr.take();
    if let Some(ref o) = stdout {
        set_nonblock(o.as_raw_fd());
    }
    if let Some(ref e) = stderr {
        set_nonblock(e.as_raw_fd());
    }

    let deadline = Instant::now() + limit;
    let mut out_buf = Vec::new();
    let mut err_buf = Vec::new();
    let mut out_trunc = false;
    let mut err_trunc = false;
    let mut exit_code: Option<i32> = None;

    loop {
        if let Some(ref mut s) = stdin {
            match s.write(&input_bytes[stdin_pos..]) {
                Ok(0) => {
                    drop(stdin.take());
                }
                Ok(n) => {
                    stdin_pos += n;
                    if stdin_pos >= input_bytes.len() {
                        drop(stdin.take());
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => {
                    drop(stdin.take());
                }
            }
        }
        if let Some(ref o) = stdout
            && drain_fd(o.as_raw_fd(), &mut out_buf, &mut out_trunc)
        {
            drop(stdout.take());
        }
        if let Some(ref e) = stderr
            && drain_fd(e.as_raw_fd(), &mut err_buf, &mut err_trunc)
        {
            drop(stderr.take());
        }
        if exit_code.is_none() {
            match c.try_wait() {
                Ok(Some(s)) => exit_code = Some(s.code().unwrap_or(-1)),
                Ok(None) => {}
                Err(e) => {
                    kill_group(pid);
                    let _ = c.wait();
                    return fail(e.to_string());
                }
            }
        }
        if exit_code.is_some() && stdout.is_none() && stderr.is_none() {
            // Reap any lingering descendants in the same process group.
            kill_group(pid);
            break;
        }
        let now = Instant::now();
        if now >= deadline {
            kill_group(pid);
            let _ = c.kill();
            let _ = c.wait();
            return fail(format!(
                "{path} did not finish in {} seconds",
                limit.as_secs()
            ));
        }
        let wait_ms = deadline
            .saturating_duration_since(now)
            .min(Duration::from_millis(20))
            .as_millis()
            .max(1) as libc::c_int;
        let mut fds = Vec::with_capacity(3);
        if let Some(ref o) = stdout {
            fds.push(libc::pollfd {
                fd: o.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        if let Some(ref e) = stderr {
            fds.push(libc::pollfd {
                fd: e.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        if let Some(ref s) = stdin {
            fds.push(libc::pollfd {
                fd: s.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            });
        }
        if !fds.is_empty() {
            // SAFETY: pollfd slice points to valid open pipe descriptors for this call.
            unsafe {
                let _ = libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, wait_ms);
            }
        } else {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    if out_trunc || err_trunc {
        return Out {
            code: -1,
            out: String::from_utf8_lossy(&out_buf).into_owned(),
            err: format!("{path} produced more than {MAX_OUTPUT} bytes of output"),
        };
    }
    Out {
        code: exit_code.unwrap_or(-1),
        out: String::from_utf8_lossy(&out_buf).into_owned(),
        err: String::from_utf8_lossy(&err_buf).into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_covers_descendant_holding_pipes_open() {
        let start = Instant::now();
        let o = tool_in(
            "/bin/sh",
            &["-c", "(sleep 2; echo late) & echo early; exit 0"],
            None,
            Duration::from_millis(120),
        );
        assert!(!o.ok(), "{o:?}");
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "took {:?}",
            start.elapsed()
        );
    }
}
