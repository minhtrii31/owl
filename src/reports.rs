//! What macOS itself wrote down about trouble: crashes, apps that stopped responding, programs
//! that used too much CPU or disk writes, memory that ran out, and kernel panics.
//!
//! Only the beginning of each report is read, and nothing leaves the Mac.
use crate::env::Env;
use crate::fsutil;
use serde::Serialize;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum Kind {
    Crash,
    Hang,
    Cpu,
    DiskWrites,
    /// macOS ended programs because the whole Mac ran out of memory.
    Memory,
    Panic,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Event {
    pub kind: Kind,
    /// The program it is about. Empty when it is about the whole Mac.
    pub name: String,
    /// Part of macOS.
    pub apple: bool,
    /// An app with a window, not a tool or a service.
    pub app: bool,
    /// It lies in the Applications folder, so there is something to update.
    #[serde(default)]
    pub installed: bool,
    pub at: i64,
    /// Reported writes in MB, when present on a disk writes report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writes_mb: Option<f64>,
}

const DAY: i64 = 86_400;
/// The head of a text report. Everything Owl needs stands before the call stacks.
const HEAD: u64 = 16 * 1024;
/// A memory report lists every process, and the reason stands with one of them.
const LIST: u64 = 8 * 1024 * 1024;
const MOST: usize = 1000;

/// Reasons that say the Mac as a whole was short of memory. `per-process-limit` and `highwater`
/// are about one program that passed its own limit, and say nothing about the Mac.
const SHORTAGE: &[&str] = &[
    "vm-pageshortage",
    "vm-compressor-space-shortage",
    "vm-compressor-thrashing",
    "vm-thrashing",
    "fc-thrashing",
    "low-swap",
    "sustained-memory-pressure",
    "zone-map-exhaustion",
];

/// Everything of the last `days` days, the latest first, and the folders that could not be read.
pub fn recent(env: &Env, days: i64) -> (Vec<Event>, Vec<PathBuf>) {
    let since = fsutil::now() - days * DAY;
    let (mut files, mut closed) = (Vec::new(), Vec::new());
    for d in [
        env.h("Library/Logs/DiagnosticReports"),
        env.s("Library/Logs/DiagnosticReports"),
    ] {
        // macOS moves reports it has sent, or offered to send, to "Retired".
        for d in [d.clone(), d.join("Retired")] {
            match std::fs::read_dir(&d) {
                Ok(l) => files.extend(l.flatten().filter_map(|e| {
                    let m = e.metadata().ok().filter(std::fs::Metadata::is_file)?;
                    let at = std::os::unix::fs::MetadataExt::mtime(&m);
                    (at >= since).then(|| (at, e.path()))
                })),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => closed.push(d),
            }
        }
    }
    files.sort_by(|a, b| b.cmp(a));
    files.truncate(MOST);
    let v = files
        .iter()
        .filter_map(|(at, p)| read(env, p, *at))
        .collect();
    (v, closed)
}

fn head(p: &Path, most: u64) -> Option<String> {
    let mut b = Vec::new();
    std::fs::File::open(p)
        .ok()?
        .take(most)
        .read_to_end(&mut b)
        .ok()?;
    Some(String::from_utf8_lossy(&b).into_owned())
}

/// The app in the Applications folder that a program is part of, if it is still there.
fn installed(env: &Env, program: &str) -> bool {
    program.starts_with("/Applications/")
        && program
            .split_once(".app/")
            .is_some_and(|(a, _)| env.s(format!("{}.app", &a[1..])).is_dir())
}

fn read(env: &Env, p: &Path, at: i64) -> Option<Event> {
    let event = |kind, name: &str, apple, app, program: &str, writes_mb| {
        Some(Event {
            kind,
            name: name.to_owned(),
            apple,
            app,
            installed: installed(env, program),
            at,
            writes_mb,
        })
    };
    match fsutil::ext(p).as_str() {
        "panic" => event(Kind::Panic, "", true, false, "", None),
        "ips" => {
            let t = head(p, HEAD)?;
            let first: serde_json::Value = serde_json::from_str(t.lines().next()?).ok()?;
            let s = |k: &str| first[k].as_str().unwrap_or_default();
            // "ExcUserFault" records a fault the program survived, with the type of a real crash.
            if first["is_simulated"] == 1 {
                return None;
            }
            match s("bug_type") {
                "309" => {
                    let name = if s("app_name").is_empty() {
                        s("name")
                    } else {
                        s("app_name")
                    };
                    let program = t
                        .split_once("\"procPath\"")
                        .and_then(|(_, t)| t.split('"').nth(1))
                        .unwrap_or_default()
                        .replace("\\/", "/");
                    (!name.is_empty()).then(|| {
                        event(
                            Kind::Crash,
                            name,
                            first["is_first_party"] == 1,
                            !s("bundleID").is_empty(),
                            &program,
                            None,
                        )
                    })?
                }
                "210" => event(Kind::Panic, "", true, false, "", None),
                "298" => {
                    let t = head(p, LIST)?;
                    let all: serde_json::Value =
                        serde_json::from_str(t.split_once('\n')?.1).ok()?;
                    all["processes"]
                        .as_array()?
                        .iter()
                        .filter_map(|p| p["reason"].as_str())
                        .any(|r| SHORTAGE.contains(&r))
                        .then(|| event(Kind::Memory, "", true, false, "", None))?
                }
                _ => None,
            }
        }
        "diag" | "hang" | "spin" => {
            let t = head(p, HEAD)?;
            let s = |k: &str| {
                t.lines()
                    .find_map(|l| l.strip_prefix(k))
                    .map(str::trim)
                    .unwrap_or_default()
            };
            let kind = match s("Event:") {
                "cpu usage" => Kind::Cpu,
                "disk writes" => Kind::DiskWrites,
                e if e.starts_with("hang") => Kind::Hang,
                _ => return None,
            };
            let writes_mb = if kind == Kind::DiskWrites {
                parse_writes_mb(s("Writes caused:")).or_else(|| parse_writes_mb(s("Writes:")))
            } else {
                None
            };
            let name = s("Command:");
            let apple = match s("Is First Party:") {
                "Yes" => true,
                "No" => false,
                _ => is_apple(Path::new(s("Path:"))),
            };
            (!name.is_empty()).then(|| {
                let program = s("Path:");
                event(
                    kind,
                    name,
                    apple,
                    program.contains(".app/"),
                    program,
                    writes_mb,
                )
            })?
        }
        _ => None,
    }
}

fn parse_writes_mb(s: &str) -> Option<f64> {
    let mut parts = s.split_whitespace();
    let num: f64 = parts.next()?.parse().ok()?;
    let unit = parts.next()?.to_ascii_lowercase();
    let mb = match unit.as_str() {
        "kb" => num / 1000.0,
        "mb" => num,
        "gb" => num * 1000.0,
        _ => return None,
    };
    mb.is_finite().then_some(mb)
}

/// Does this program come with macOS?
pub fn is_apple(p: &Path) -> bool {
    [
        "/System",
        "/usr/libexec",
        "/usr/bin",
        "/usr/sbin",
        "/bin",
        "/sbin",
        "/Library/Apple",
        "/Library/Developer/CommandLineTools",
    ]
    .iter()
    .any(|d| p.starts_with(d))
}

/// One program with the same trouble again and again.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Habit {
    pub kind: Kind,
    pub name: String,
    pub apple: bool,
    pub app: bool,
    pub installed: bool,
    pub times: usize,
    /// On how many different days.
    pub days: usize,
    pub last: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_writes_mb: Option<f64>,
}

/// Brings the events together by program, the most frequent first.
pub fn habits(v: &[Event]) -> Vec<Habit> {
    let mut out: Vec<(Habit, std::collections::HashSet<String>)> = Vec::new();
    for e in v {
        // The user's day, not the one in Greenwich: "2026-12-27".
        let day = fsutil::date(e.at)[..10].to_owned();
        match out
            .iter_mut()
            .find(|(h, _)| h.kind == e.kind && h.name == e.name)
        {
            Some((h, days)) => {
                h.times += 1;
                h.last = h.last.max(e.at);
                h.installed |= e.installed;
                if let Some(w) = e.writes_mb {
                    h.max_writes_mb = Some(h.max_writes_mb.map_or(w, |c| c.max(w)));
                }
                days.insert(day);
                h.days = days.len();
            }
            None => out.push((
                Habit {
                    kind: e.kind,
                    name: e.name.clone(),
                    apple: e.apple,
                    app: e.app,
                    installed: e.installed,
                    times: 1,
                    days: 1,
                    last: e.at,
                    max_writes_mb: e.writes_mb,
                },
                [day].into(),
            )),
        }
    }
    let mut v: Vec<Habit> = out.into_iter().map(|(h, _)| h).collect();
    v.sort_by_key(|h| (std::cmp::Reverse(h.times), h.name.clone()));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fx::Fx;

    fn diag(event: &str, name: &str, more: &str) -> String {
        format!(
            "Date/Time:        2026-12-27 21:50:12.047 +0700\nCommand:          {name}\n{more}\n\nEvent:            {event}\nAction taken:     none\n"
        )
    }

    #[test]
    fn tells_real_trouble_from_noise() {
        let f = Fx::new();
        let d = |n: &str| f.env.s("Library/Logs/DiagnosticReports").join(n);
        let h = |n: &str| f.env.h("Library/Logs/DiagnosticReports").join(n);
        let ips = |t: &str, n: &str| {
            format!("{{\"app_name\":\"{n}\",\"bug_type\":\"{t}\",\"is_first_party\":0}}\n{{}}")
        };
        let jetsam = |r: &str| {
            format!(
                "{{\"bug_type\":\"298\"}}\n{{\"processes\":[{{\"name\":\"a\"}},{{\"name\":\"b\",\"reason\":\"{r}\"}}]}}"
            )
        };
        f.file(h("Foo-1.ips"), &ips("309", "Foo"));
        f.file(h("Retired/Foo-2.ips"), &ips("309", "Foo"));
        f.file(h("broken.ips"), "not json");
        f.file(d("JetsamEvent-1.ips"), &jetsam("per-process-limit"));
        f.file(d("JetsamEvent-2.ips"), &jetsam("vm-pageshortage"));
        f.file(
            d("Bar_1.cpu_resource.diag"),
            &diag(
                "cpu usage",
                "Bar",
                "Path:             /Applications/Bar.app/Contents/MacOS/Bar\nIs First Party:   No",
            ),
        );
        f.file(
            d("aned_1.diag"),
            &diag(
                "disk writes",
                "aned",
                "Path:             /usr/libexec/aned\nWrites caused:    2147.49 MB",
            ),
        );
        f.file(d("Bar_1.hang"), &diag("hang", "Bar", ""));
        f.file(d("Kernel-1.panic"), "panic(cpu 0)");
        f.file(d("shutdown_stall_1.shutdownStall"), "x");
        let (v, closed) = recent(&f.env, 7);
        assert!(closed.is_empty());
        let n = |k: Kind| v.iter().filter(|e| e.kind == k).count();
        assert_eq!(
            [
                Kind::Crash,
                Kind::Hang,
                Kind::Cpu,
                Kind::DiskWrites,
                Kind::Memory,
                Kind::Panic
            ]
            .map(n),
            [2, 1, 1, 1, 1, 1],
            "{v:?}"
        );
        let of = |k: Kind| v.iter().find(|e| e.kind == k).unwrap();
        assert!(!of(Kind::Cpu).apple && of(Kind::Cpu).app);
        assert!(of(Kind::DiskWrites).apple);
        assert_eq!(of(Kind::DiskWrites).writes_mb, Some(2147.49));
        let habit = habits(&v);
        assert_eq!((habit[0].name.as_str(), habit[0].times), ("Foo", 2));
    }

    #[test]
    fn old_reports_do_not_count() {
        let f = Fx::new();
        let p = f.env.h("Library/Logs/DiagnosticReports/Foo.ips");
        f.file(&p, "{\"app_name\":\"Foo\",\"bug_type\":\"309\"}\n{}");
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 86_400);
        std::fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(recent(&f.env, 7).0.is_empty());
        assert_eq!(recent(&f.env, 14).0.len(), 1);
    }

    #[test]
    fn a_simulated_crash_is_none() {
        let f = Fx::new();
        // As macOS 27.3 writes it: the same type as a real crash.
        f.file(
            f.env.h("Library/Logs/DiagnosticReports/ExcUserFault_iconservicesd-1.ips"),
            "{\"is_simulated\":1,\"app_name\":\"iconservicesd\",\"bug_type\":\"309\",\"is_first_party\":1}\n{}",
        );
        assert_eq!(recent(&f.env, 7).0, []);
    }

    #[test]
    fn a_day_is_the_day_of_the_user() {
        // SAFETY: tm is plain data; mktime reads it as local time.
        let at = |hour| unsafe {
            let mut m: libc::tm = std::mem::zeroed();
            (m.tm_year, m.tm_mon, m.tm_mday, m.tm_hour) = (126, 11, 20, hour);
            m.tm_isdst = -1;
            libc::mktime(&mut m)
        };
        let e = |at| Event {
            kind: Kind::Cpu,
            name: "Foo".into(),
            apple: false,
            app: false,
            installed: false,
            at,
            writes_mb: None,
        };
        let v: Vec<Event> = (0..24).map(|h| e(at(h))).collect();
        assert_eq!(habits(&v)[0].days, 1);
    }

    #[test]
    fn days_are_counted_once() {
        let e = |at| Event {
            kind: Kind::Cpu,
            name: "Foo".into(),
            apple: false,
            app: false,
            installed: false,
            at,
            writes_mb: None,
        };
        let h = habits(&[e(DAY * 9), e(DAY * 9 + 9), e(DAY * 3)]);
        assert_eq!((h[0].times, h[0].days, h[0].last), (3, 2, DAY * 9 + 9));
    }

    #[test]
    fn an_app_that_is_gone_is_not_installed() {
        let f = Fx::new();
        std::fs::create_dir_all(f.env.s("Applications/Foo.app/Contents/MacOS")).unwrap();
        assert!(installed(
            &f.env,
            "/Applications/Foo.app/Contents/MacOS/Foo"
        ));
        for gone in [
            "/Applications/Bar.app/Contents/MacOS/Bar",
            "/Library/Foo.app/Contents/MacOS/Foo",
            "/usr/bin/foo",
            "",
        ] {
            assert!(!installed(&f.env, gone), "{gone}");
        }
    }
}
