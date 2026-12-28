//! What was recorded, on disk: private to this user, bounded in size, and readable after a crash.
//!
//! `days/<day>.day` holds all apps of a day as of the last full save. `days/<day>.log` holds the
//! records that changed since: each replaces the one before it, so a frame that is read twice or
//! lost does no harm. `detail/<day>.log` holds the graphs and single runs.
use super::model::{
    AppDay, DETAIL_DAYS, DaySummary, MAX_STORAGE_BYTES, MacDay, RunRecord, SCHEMA_VERSION,
    TimelinePoint,
};
use super::state::{MAX_ACTIVE_MARKS, MarkEntry, intern};
use crate::env::Env;
use crate::fsutil;
use crate::settings::storage;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::path::PathBuf;

const FOLDERS: [&str; 3] = ["days", "detail", "corrupt"];

/// A detail file that has grown this large takes no more graphs, and at twice the size no runs.
const DETAIL_DAY_BYTES: u64 = 4_000_000;

/// The local date of a time, as `YYYY-MM-DD`.
pub fn day_key(ts: i64) -> String {
    fsutil::date(ts).get(..10).unwrap_or("1970-01-01").into()
}

/// The first day of a period that ends today.
pub fn first_day(now: i64, days: u32) -> String {
    day_key(now - i64::from(days.saturating_sub(1)) * 86_400)
}

pub fn usage_dir(env: &Env) -> PathBuf {
    env.data.join("usage")
}

fn folder(env: &Env, name: &str, create: bool) -> io::Result<File> {
    storage::directory(&usage_dir(env).join(name), create)
}

fn lock(env: &Env, create: bool) -> io::Result<File> {
    let dir = storage::directory(&usage_dir(env), create)?;
    dir.lock()?;
    Ok(dir)
}

fn lock_to_read(env: &Env) -> io::Result<File> {
    let dir = storage::directory(&usage_dir(env), false)?;
    dir.lock_shared()?;
    Ok(dir)
}

fn read(dir: &File, name: &str) -> io::Result<Vec<u8>> {
    storage::read_in(dir, &fsutil::cstr(name)?)
}

fn text(e: io::Error) -> String {
    e.to_string()
}

// Frames.

const MAGIC: &[u8; 4] = b"OWU1";
const HEADER: usize = 16;
const MOST_RAW: usize = 64 << 20;

#[link(name = "z")]
unsafe extern "C" {
    fn compressBound(source_len: libc::c_ulong) -> libc::c_ulong;
    fn compress2(
        dest: *mut u8,
        dest_len: *mut libc::c_ulong,
        source: *const u8,
        source_len: libc::c_ulong,
        level: libc::c_int,
    ) -> libc::c_int;
    fn uncompress(
        dest: *mut u8,
        dest_len: *mut libc::c_ulong,
        source: *const u8,
        source_len: libc::c_ulong,
    ) -> libc::c_int;
    fn crc32(crc: libc::c_ulong, buf: *const u8, len: libc::c_uint) -> libc::c_ulong;
}

fn sum_of(data: &[u8]) -> u32 {
    // SAFETY: reads `data.len()` bytes from a valid slice.
    unsafe { crc32(0, data.as_ptr(), data.len() as libc::c_uint) as u32 }
}

fn frame(value: &impl Serialize) -> Result<Vec<u8>, String> {
    let raw = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    // SAFETY: the buffer has the size zlib asks for, after the header.
    let mut out = unsafe {
        let mut len = compressBound(raw.len() as libc::c_ulong);
        let mut buf = vec![0u8; HEADER + len as usize];
        let source = raw.len() as libc::c_ulong;
        if compress2(
            buf[HEADER..].as_mut_ptr(),
            &mut len,
            raw.as_ptr(),
            source,
            6,
        ) != 0
        {
            return Err("Could not compress usage data".into());
        }
        buf.truncate(HEADER + len as usize);
        buf
    };
    let sum = sum_of(&out[HEADER..]);
    let size = (out.len() - HEADER) as u32;
    out[..4].copy_from_slice(MAGIC);
    out[4..8].copy_from_slice(&size.to_le_bytes());
    out[8..12].copy_from_slice(&(raw.len() as u32).to_le_bytes());
    out[12..16].copy_from_slice(&sum.to_le_bytes());
    Ok(out)
}

/// Reads every intact frame. After a damaged one it goes on at the next that is whole.
fn frames<T: for<'a> Deserialize<'a>>(bytes: &[u8], mut each: impl FnMut(T)) {
    let mut at = 0;
    while at + HEADER <= bytes.len() {
        let field = |i: usize| {
            let b = &bytes[at + i..at + i + 4];
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        };
        let (size, raw_len) = (field(4) as usize, field(8) as usize);
        let body = bytes[at + HEADER..].get(..size);
        let value = body
            .filter(|b| {
                bytes[at..].starts_with(MAGIC) && raw_len <= MOST_RAW && sum_of(b) == field(12)
            })
            .and_then(|b| {
                let mut raw = vec![0u8; raw_len];
                let mut len = raw_len as libc::c_ulong;
                // SAFETY: both lengths are those of the slices.
                let ok = unsafe {
                    uncompress(
                        raw.as_mut_ptr(),
                        &mut len,
                        b.as_ptr(),
                        b.len() as libc::c_ulong,
                    )
                };
                (ok == 0 && len as usize == raw_len).then_some(raw)
            })
            .and_then(|raw| serde_json::from_slice(&raw).ok());
        match value {
            Some(v) => {
                each(v);
                at += HEADER + size;
            }
            None => {
                at += 1;
                while at < bytes.len() && !bytes[at..].starts_with(MAGIC) {
                    at += 1;
                }
            }
        }
    }
}

// Days.

#[derive(Serialize)]
struct Records<'a> {
    v: u32,
    /// Counts up with every save of a day, so that older records never replace newer ones.
    n: u64,
    mac: &'a MacDay,
    apps: &'a [&'a AppDay],
}

#[derive(Deserialize)]
struct RecordsRead {
    v: u32,
    n: u64,
    mac: MacDay,
    apps: Vec<AppDay>,
}

/// How many apps share a frame, so that a large day never stands in memory uncompressed.
const APPS_PER_FRAME: usize = 32;

fn records(n: u64, mac: &MacDay, apps: &[&AppDay]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for part in 0..apps.len().div_ceil(APPS_PER_FRAME).max(1) {
        let from = part * APPS_PER_FRAME;
        out.extend(frame(&Records {
            v: SCHEMA_VERSION,
            n,
            mac,
            apps: &apps[from..apps.len().min(from + APPS_PER_FRAME)],
        })?);
    }
    Ok(out)
}

/// Saves a whole day and drops the changes it now contains.
pub fn save_day(
    env: &Env,
    day: &str,
    n: u64,
    mac: &MacDay,
    apps: &[&AppDay],
) -> Result<(), String> {
    let data = records(n, mac, apps)?;
    let _lock = lock(env, true).map_err(text)?;
    let days = folder(env, "days", true).map_err(text)?;
    let name = |end: &str| fsutil::cstr(format!("{day}.{end}")).map_err(text);
    storage::replace_in(&days, &name("day")?, &data).map_err(text)?;
    storage::unlink_in(&days, &name("log")?).map_err(text)
}

/// Saves the records that changed.
pub fn save_changes(
    env: &Env,
    day: &str,
    n: u64,
    mac: &MacDay,
    apps: &[&AppDay],
) -> Result<(), String> {
    let data = records(n, mac, apps)?;
    let _lock = lock(env, true).map_err(text)?;
    let days = folder(env, "days", true).map_err(text)?;
    storage::append_in(
        &days,
        &fsutil::cstr(format!("{day}.log")).map_err(text)?,
        &data,
    )
    .map_err(text)
}

fn read_day(dir: &File, day: &str) -> Option<(u64, DaySummary)> {
    let mut out: Option<(u64, DaySummary)> = None;
    for end in ["day", "log"] {
        let Ok(bytes) = read(dir, &format!("{day}.{end}")) else {
            continue;
        };
        frames(&bytes, |r: RecordsRead| {
            let (n, d) = out.get_or_insert_with(|| (0, DaySummary::new(day.into())));
            if r.v == SCHEMA_VERSION && r.n >= *n {
                *n = r.n;
                d.mac = r.mac;
                for a in r.apps {
                    d.apps.insert(a.key.clone(), a);
                }
            }
        });
    }
    out
}

/// The days from `first` on, the oldest first.
pub fn load_days(env: &Env, first: Option<&str>) -> Vec<DaySummary> {
    let Ok(_lock) = lock_to_read(env) else {
        return Vec::new();
    };
    let Ok(dir) = folder(env, "days", false) else {
        return Vec::new();
    };
    let mut days: Vec<String> = storage::list_in(&dir)
        .unwrap_or_default()
        .iter()
        .filter_map(|n| Some(n.split_once('.')?.0.to_owned()))
        .filter(|d| first.is_none_or(|f| d.as_str() >= f))
        .collect();
    days.sort();
    days.dedup();
    days.iter()
        .filter_map(|d| Some(read_day(&dir, d)?.1))
        .collect()
}

/// One day to go on recording into, and its counter. A file nobody can read is set aside.
pub fn resume_day(env: &Env, day: &str) -> (u64, DaySummary) {
    let empty = || (0, DaySummary::new(day.into()));
    let Ok(_lock) = lock(env, false) else {
        return empty();
    };
    let Ok(dir) = folder(env, "days", false) else {
        return empty();
    };
    if let Some(d) = read_day(&dir, day) {
        return d;
    }
    for end in ["day", "log"] {
        let name = format!("{day}.{end}");
        let aside = format!("{name}-{}", fsutil::now_ms());
        if let (Ok(corrupt), Ok(from), Ok(to)) = (
            folder(env, "corrupt", true),
            fsutil::cstr(&name),
            fsutil::cstr(&aside),
        ) {
            let _ = storage::rename_in(&dir, &from, &corrupt, &to);
        }
    }
    empty()
}

// Graphs and runs.

type StoredPoint = (
    usize,
    i64,
    f64,
    f64,
    Option<f64>,
    Option<u64>,
    Option<f64>,
    String,
);

#[derive(Default, Serialize, Deserialize)]
struct Detail {
    keys: Vec<String>,
    points: Vec<StoredPoint>,
    runs: Vec<RunRecord>,
}

pub fn save_detail(
    env: &Env,
    day: &str,
    points: &[(String, TimelinePoint)],
    runs: &[RunRecord],
) -> Result<(), String> {
    let _lock = lock(env, true).map_err(text)?;
    let dir = folder(env, "detail", true).map_err(text)?;
    let name = fsutil::cstr(format!("{day}.log")).map_err(text)?;
    let size = storage::size_in(&dir, &name);
    let mut d = Detail::default();
    let round = |v: f64| (v * 100.0).round() / 100.0;
    if size < DETAIL_DAY_BYTES {
        for (key, p) in points {
            let k = d.keys.iter().position(|x| x == key).unwrap_or_else(|| {
                d.keys.push(key.clone());
                d.keys.len() - 1
            });
            d.points.push((
                k,
                p.at,
                round(p.dt_secs),
                round(p.cpu_pct),
                p.gpu_pct.map(round),
                p.mem_bytes.map(|b| b / 100_000 * 100_000),
                p.temp_c.map(f64::round),
                p.state.into(),
            ));
        }
    }
    if size < DETAIL_DAY_BYTES * 2 {
        d.runs = runs.to_vec();
    }
    if d.points.is_empty() && d.runs.is_empty() {
        return Ok(());
    }
    storage::append_in(&dir, &name, &frame(&d)?).map_err(text)
}

/// The runs and graph of the apps `want` accepts, both in order of time.
pub fn load_detail(
    env: &Env,
    first: Option<&str>,
    want: impl Fn(&str) -> bool,
) -> (Vec<RunRecord>, Vec<(String, TimelinePoint)>) {
    let (mut runs, mut points) = (Vec::new(), Vec::new());
    let Ok(_lock) = lock_to_read(env) else {
        return (runs, points);
    };
    let Ok(dir) = folder(env, "detail", false) else {
        return (runs, points);
    };
    for name in storage::list_in(&dir).unwrap_or_default() {
        let day = name.trim_end_matches(".log");
        if first.is_some_and(|f| day < f) {
            continue;
        }
        frames(&read(&dir, &name).unwrap_or_default(), |d: Detail| {
            let keys: Vec<Option<&String>> = d.keys.iter().map(|k| want(k).then_some(k)).collect();
            for (k, at, dt_secs, cpu_pct, gpu_pct, mem_bytes, temp_c, state) in d.points {
                if let Some(Some(key)) = keys.get(k) {
                    points.push((
                        (*key).clone(),
                        TimelinePoint {
                            at,
                            dt_secs,
                            cpu_pct,
                            gpu_pct,
                            mem_bytes,
                            temp_c,
                            state: intern(&state),
                        },
                    ));
                }
            }
            runs.extend(d.runs.into_iter().filter(|r| want(&r.app_key)));
        });
    }
    runs.sort_by_key(|r| r.started_at);
    points.sort_by_key(|p| p.1.at);
    (runs, points)
}

// Size.

fn sizes(env: &Env) -> Vec<(&'static str, String, u64)> {
    let mut out = Vec::new();
    for sub in FOLDERS {
        if let Ok(dir) = folder(env, sub, false) {
            for n in storage::list_in(&dir).unwrap_or_default() {
                if let Ok(c) = fsutil::cstr(&n) {
                    let size = storage::size_in(&dir, &c);
                    out.push((sub, n, size));
                }
            }
        }
    }
    out
}

/// How much space the recordings take.
pub fn storage_bytes(env: &Env) -> u64 {
    sizes(env).iter().map(|x| x.2).sum()
}

fn remove(env: &Env, sub: &str, name: &str) -> io::Result<()> {
    storage::unlink_in(&folder(env, sub, false)?, &fsutil::cstr(name)?)
}

/// Removes what is older than `keep_days`, and then the oldest until all of it fits: damaged
/// files first, then graphs and runs, then days. Today's record always stays.
pub fn prune(env: &Env, keep_days: u32, now: i64) -> Result<(), String> {
    let _lock = lock(env, false).map_err(text)?;
    let keep = keep_days.clamp(1, 365);
    let today = day_key(now);
    let oldest = |sub: &str| {
        first_day(
            now,
            if sub == "days" {
                keep
            } else {
                keep.min(DETAIL_DAYS)
            },
        )
    };
    let mut files = sizes(env);
    files.retain(|(sub, name, _)| {
        let old = *sub != "corrupt" && name.as_str() < oldest(sub).as_str();
        !(old && remove(env, sub, name).is_ok())
    });
    let mut total: u64 = files.iter().map(|x| x.2).sum();
    for sub in ["corrupt", "detail", "days"] {
        for (_, name, size) in files.iter().filter(|x| x.0 == sub) {
            if total <= MAX_STORAGE_BYTES {
                return Ok(());
            }
            if !(sub == "days" && name.starts_with(&today)) && remove(env, sub, name).is_ok() {
                total -= size;
            }
        }
    }
    Ok(())
}

/// Deletes all recordings. A recorder that is running notices and starts from nothing.
pub fn delete_all(env: &Env) -> Result<(), String> {
    let dir = match lock(env, false) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        d => d.map_err(text)?,
    };
    for (sub, name, _) in sizes(env) {
        remove(env, sub, &name).map_err(text)?;
    }
    for name in [super::gaps::FILE, crate::guard::notes::FILE] {
        storage::unlink_in(&dir, &fsutil::cstr(name).map_err(text)?).map_err(text)?;
    }
    storage::replace_in(&dir, c"deleted", fsutil::now_ms().to_string().as_bytes()).map_err(text)
}

/// When the recordings were last deleted.
pub fn deleted_at(env: &Env) -> Option<Vec<u8>> {
    read(&storage::directory(&usage_dir(env), false).ok()?, "deleted").ok()
}

/// Held by the one Owl that records into this folder.
pub fn record_lock(env: &Env) -> Option<File> {
    let dir = storage::directory(&usage_dir(env), true).ok()?;
    let f = storage::open_in(&dir, c".recording", libc::O_RDWR | libc::O_CREAT).ok()?;
    f.try_lock().ok()?;
    Some(f)
}

/// Reads active custom marks without modifying disk.
pub fn read_marks(env: &Env) -> Vec<MarkEntry> {
    let Ok(dir) = storage::directory(&usage_dir(env), false) else {
        return Vec::new();
    };
    let Ok(cname) = fsutil::cstr("marks.json") else {
        return Vec::new();
    };
    match storage::read_in(&dir, &cname) {
        Ok(bytes) => serde_json::from_slice::<Vec<MarkEntry>>(&bytes).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// Sets or ends a custom mark for `pid`, pruning dead or reused PIDs.
pub fn set_mark(
    env: &Env,
    pid: i32,
    start_sec: u64,
    state: Option<String>,
    is_live: impl Fn(i32, u64) -> bool,
) -> Result<(), String> {
    let dir = lock(env, true).map_err(|e| e.to_string())?;
    let cname = fsutil::cstr("marks.json").map_err(|e| e.to_string())?;
    let mut marks: Vec<MarkEntry> = match storage::read_in(&dir, &cname) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    marks.retain(|m| m.pid != pid && is_live(m.pid, m.start_sec));
    if let Some(st) = state {
        if marks.len() >= MAX_ACTIVE_MARKS {
            return Err(format!("Too many active marks (limit {MAX_ACTIVE_MARKS})"));
        }
        marks.push(MarkEntry {
            pid,
            start_sec,
            state: st,
            updated_at: fsutil::now(),
        });
    }
    let bytes = serde_json::to_vec(&marks).map_err(|e| e.to_string())?;
    storage::replace_in(&dir, &cname, &bytes).map_err(|e| e.to_string())
}

/// Returns `(mtime_nanos, size)` of `marks.json` for cheap change detection.
pub fn marks_stamp(env: &Env) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(usage_dir(env).join("marks.json")).ok()?;
    Some((
        (m.mtime() as u64) * 1_000_000_000 + m.mtime_nsec() as u64,
        m.len(),
    ))
}

/// All days together, app by app.
pub fn merge_days(days: Vec<DaySummary>) -> (MacDay, Vec<AppDay>) {
    let mut mac = MacDay::default();
    let mut apps: BTreeMap<String, AppDay> = BTreeMap::new();
    for d in days {
        mac.merge(&d.mac);
        for (k, a) in d.apps {
            match apps.get_mut(&k) {
                Some(have) => have.merge(&a),
                None => {
                    apps.insert(k, a);
                }
            }
        }
    }
    let mut apps: Vec<AppDay> = apps.into_values().collect();
    apps.iter_mut().for_each(AppDay::sum);
    (mac, apps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fx::Fx;
    use crate::usage::model::{BuildKey, Observation};
    use std::fs;

    const NOON: i64 = 1_798_459_200;

    fn app(key: &str, cpu: u64) -> AppDay {
        let mut a = AppDay {
            key: key.into(),
            name: key.into(),
            first_seen: 100,
            last_seen: 110,
            ..Default::default()
        };
        a.build(&BuildKey::default(), 100);
        a.builds[0].total.record(&Observation {
            dt_secs: 10.0,
            cpu_ns: Some(cpu * 100_000_000),
            mem_bytes: Some(80_000_000),
            ..Default::default()
        });
        a
    }

    fn cpu(d: &DaySummary, key: &str) -> u64 {
        d.apps[key].builds[0].total.cpu_total_ns / 100_000_000
    }

    #[test]
    fn a_day_with_many_apps_is_read_as_a_whole() {
        let f = Fx::new();
        let (env, day) = (&f.env, "2026-12-28");
        let many: Vec<AppDay> = (0..100).map(|i| app(&format!("app{i}"), i)).collect();
        save_day(
            env,
            day,
            1,
            &MacDay::default(),
            &many.iter().collect::<Vec<_>>(),
        )
        .unwrap();
        let more: Vec<AppDay> = (50..90).map(|i| app(&format!("app{i}"), i * 2)).collect();
        save_changes(
            env,
            day,
            2,
            &MacDay::default(),
            &more.iter().collect::<Vec<_>>(),
        )
        .unwrap();
        let d = &load_days(env, None)[0];
        assert_eq!(d.apps.len(), 100);
        assert_eq!((cpu(d, "app49"), cpu(d, "app89")), (49, 178));
    }

    #[test]
    fn newer_records_replace_older_ones_and_damage_costs_only_itself() {
        let f = Fx::new();
        let (env, day) = (&f.env, "2026-12-28");
        let mac = MacDay::default();
        save_day(env, day, 5, &mac, &[&app("one", 5), &app("two", 5)]).unwrap();
        // A frame from before the full save, as after a crash between the two steps.
        save_changes(env, day, 4, &mac, &[&app("one", 4)]).unwrap();
        let log = f.env.data.join(format!("usage/days/{day}.log"));
        let mut bytes = fs::read(&log).unwrap();
        // One that was cut off.
        let cut = frame(&()).unwrap();
        bytes.extend_from_slice(&cut[..cut.len() - 3]);
        fs::write(&log, bytes).unwrap();
        save_changes(env, day, 6, &mac, &[&app("two", 6)]).unwrap();
        let d = load_days(env, None);
        assert_eq!((cpu(&d[0], "one"), cpu(&d[0], "two")), (5, 6));
        assert_eq!(d[0].apps["one"], app("one", 5));

        let (n, resumed) = resume_day(env, day);
        assert_eq!((n, resumed.apps.len()), (6, 2));
        let whole = f.env.data.join(format!("usage/days/{day}.day"));
        fs::write(&whole, b"nonsense").unwrap();
        fs::write(&log, b"nonsense").unwrap();
        assert!(load_days(env, None).is_empty());
        assert_eq!(resume_day(env, day).0, 0);
        assert!(!whole.exists() && !log.exists());
        assert_eq!(
            fs::read_dir(f.env.data.join("usage/corrupt"))
                .unwrap()
                .count(),
            2
        );
    }

    #[test]
    fn one_records_while_others_read() {
        let f = Fx::new();
        let (env, day) = (&f.env, "2026-12-28");
        let held = record_lock(env).unwrap();
        assert!(record_lock(env).is_none());
        drop(held);
        assert!(record_lock(env).is_some());
        let mac = MacDay::default();
        save_day(env, day, 1, &mac, &[&app("one", 1)]).unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                for n in 2..60 {
                    if n % 7 == 0 {
                        save_day(env, day, n, &mac, &[&app("one", n)]).unwrap();
                    } else {
                        save_changes(env, day, n, &mac, &[&app("one", n)]).unwrap();
                    }
                }
            });
            let mut last = 0;
            for _ in 0..60 {
                let now = cpu(&load_days(env, None)[0], "one");
                assert!(now >= last);
                last = now;
            }
        });
        assert_eq!(cpu(&load_days(env, None)[0], "one"), 59);
    }

    #[test]
    fn old_and_too_much_goes_but_today_stays() {
        let f = Fx::new();
        let mac = MacDay::default();
        for day in ["2026-10-01", "2026-12-20", "2026-12-28"] {
            save_day(&f.env, day, 1, &mac, &[&app("one", 1)]).unwrap();
            let run = RunRecord {
                app_key: "one".into(),
                ..Default::default()
            };
            save_detail(&f.env, day, &[], &[run]).unwrap();
        }
        prune(&f.env, 30, NOON).unwrap();
        assert_eq!(load_days(&f.env, None).len(), 2);
        assert_eq!(load_detail(&f.env, None, |_| true).0.len(), 1);

        let big = f.env.data.join("usage/detail/2026-12-27.log");
        fs::write(&big, vec![0u8; MAX_STORAGE_BYTES as usize]).unwrap();
        prune(&f.env, 30, NOON).unwrap();
        assert!(!big.exists() && storage_bytes(&f.env) <= MAX_STORAGE_BYTES);
        let today = f.env.data.join("usage/days/2026-12-28.log");
        fs::write(&today, vec![0u8; MAX_STORAGE_BYTES as usize]).unwrap();
        prune(&f.env, 30, NOON).unwrap();
        assert!(today.exists());
        assert_eq!(load_days(&f.env, None).len(), 1);

        assert!(deleted_at(&f.env).is_none());
        delete_all(&f.env).unwrap();
        assert!(deleted_at(&f.env).is_some());
        assert_eq!(storage_bytes(&f.env), 0);
        assert!(load_days(&f.env, None).is_empty());
    }

    #[test]
    fn a_full_detail_file_takes_no_more() {
        let f = Fx::new();
        let day = "2026-12-28";
        let p = TimelinePoint {
            at: 5,
            dt_secs: 15.0,
            cpu_pct: 12.345,
            mem_bytes: Some(123_456_789),
            state: "app:front",
            ..Default::default()
        };
        save_detail(
            &f.env,
            day,
            &[("a".into(), p.clone()), ("b".into(), p)],
            &[],
        )
        .unwrap();
        let (_, v) = load_detail(&f.env, None, |k| k == "b");
        assert_eq!(v.len(), 1);
        assert_eq!(
            (v[0].1.cpu_pct, v[0].1.mem_bytes),
            (12.35, Some(123_400_000))
        );
        let file = f.env.data.join(format!("usage/detail/{day}.log"));
        fs::write(&file, vec![0u8; DETAIL_DAY_BYTES as usize]).unwrap();
        save_detail(&f.env, day, &v, &[]).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().len(), DETAIL_DAY_BYTES);
    }

    #[test]
    fn marks_end_with_their_process() {
        let f = Fx::new();
        set_mark(&f.env, 100, 1, Some("playing".into()), |p, _| p == 100).unwrap();
        assert_eq!(read_marks(&f.env).len(), 1);
        set_mark(&f.env, 200, 2, Some("paused".into()), |p, _| p == 200).unwrap();
        let m = read_marks(&f.env);
        assert_eq!((m.len(), m[0].pid), (1, 200));
        set_mark(&f.env, 200, 2, None, |_, _| true).unwrap();
        assert!(read_marks(&f.env).is_empty());
    }
}
