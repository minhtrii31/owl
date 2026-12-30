//! What the recorded figures mean: which states matter, whether a build got better, what is
//! wrong, and the output for scripts.
use super::classify::Classifier;
use super::model::{
    AppDay, BuildDay, BuildKey, COMPARED, Finding, HeatPeriod, Impact, ImpactReport, MAC_KEY,
    MacDay, Metrics, Observation, PEAK_WINDOW_SECS, RunRecord, SCHEMA_VERSION, States,
    TimelinePoint, impact,
};
use super::state::{dimension_of, state_label};
use super::{engine::RawProc, store};
use crate::env::Env;
use crate::fsutil::{self, human, human_mem};
use crate::sys::usage as sys;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

/// Least time in a state before it is compared with other states, or between builds.
const RANK_SECS: f64 = 10.0;
const COMPARE_SECS: f64 = 20.0;

/// A share of one core or of the graphics time, as it is shown everywhere.
pub fn pct(v: f64) -> String {
    match v {
        v if v < 0.05 => "0%".into(),
        v if v < 9.95 => format!("{v:.1}%").replace(".0%", "%"),
        v => format!("{v:.0}%"),
    }
}

/// How long, in words short enough for a table.
pub fn span(secs: f64) -> String {
    let s = secs.round().max(0.0) as u64;
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min", s / 60),
        3600..86_400 if s % 3600 / 60 == 0 => format!("{} h", s / 3600),
        3600..86_400 => format!("{} h {} min", s / 3600, s % 3600 / 60),
        _ => fsutil::count((s / 86_400) as usize, "day"),
    }
}

#[derive(Clone, Debug)]
pub struct StateRow {
    pub key: &'static str,
    pub metrics: Metrics,
    /// How much of the difference in use the kind of this state explains.
    pub weight: f64,
}

#[derive(Clone, Debug, Default)]
pub struct RankedStates {
    /// The kinds of state that explain the use best come first.
    pub rows: Vec<StateRow>,
    pub top_dimension: Option<&'static str>,
    /// One sentence that sums the app up.
    pub summary: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Better,
    Worse,
    WithinVariation,
}

#[derive(Clone, Debug, Serialize)]
pub struct MetricDiff {
    pub metric: &'static str,
    pub unit: &'static str,
    pub before: f64,
    pub after: f64,
    /// Usual difference between two runs, once there were enough of them.
    pub spread: Option<f64>,
    pub verdict: Verdict,
}

#[derive(Clone, Debug, Serialize)]
pub struct StateComparison {
    pub state: &'static str,
    pub before_secs: f64,
    pub after_secs: f64,
    pub before_runs: u64,
    pub after_runs: u64,
    /// Empty when one side has too little time in this state.
    pub diffs: Vec<MetricDiff>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BuildComparison {
    pub before: BuildKey,
    pub after: BuildKey,
    pub states: Vec<StateComparison>,
}

#[derive(Clone, Debug)]
pub struct AppSummary {
    pub app: AppDay,
    pub impact: ImpactReport,
    pub ranked: RankedStates,
    pub comparison: Option<BuildComparison>,
    pub findings: Vec<Finding>,
}

/// Where the figures of a report come from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    #[default]
    Recorded,
    /// Counters of macOS since each app was started; nothing was recorded.
    SinceStart,
}

#[derive(Clone, Debug, Default)]
pub struct PeriodReport {
    pub source: Source,
    /// Put together from runs and graphs, which keep less than whole days do.
    pub since: bool,
    pub cores: usize,
    pub mac: MacDay,
    /// Those with the most impact first.
    pub apps: Vec<AppSummary>,
}

/// What a state is called within a sentence.
fn when(key: &str) -> String {
    match key {
        "app:starting" => "while it starts",
        "app:front" => "while in front",
        "app:visible" => "while behind other windows",
        "app:hidden" => "while in the background",
        "app:audio" => "while playing sound",
        "app:no_audio" => "without sound",
        "app:keeping_awake" => "while keeping the Mac awake",
        "app:not_keeping_awake" => "otherwise",
        "user:still" => "while you do nothing",
        "user:moving_pointer" => "while you move the pointer",
        "user:dragging" => "while you drag",
        "user:scrolling" => "while you scroll",
        "user:typing" => "while you type",
        "user:clicking" => "while you click",
        "mac:display_off" => "with the display off",
        "mac:display_on" => "with the display on",
        "mac:battery" => "while on battery",
        "mac:plugged_in" => "while plugged in",
        _ => return format!("during \u{201c}{}\u{201d}", state_label(key)),
    }
    .into()
}

/// A figure whose difference between states can explain what an app does.
struct Explains {
    of: fn(&Metrics) -> Option<f64>,
    /// Differences below this are not worth a sentence.
    least: f64,
    /// Turns the figure into something that adds up with the others.
    scale: f64,
    text: fn(f64, &str, f64, &str) -> String,
}

const EXPLAINS: [Explains; 3] = [
    Explains {
        of: Metrics::cpu_avg,
        least: 0.5,
        scale: 1.0,
        text: |a, x, b, y| format!("Uses {} of a core {x} and {} {y}.", pct(a), pct(b)),
    },
    Explains {
        of: Metrics::gpu_avg,
        least: 1.0,
        scale: 1.0,
        text: |a, x, b, y| {
            format!(
                "Uses {} of the graphics time {x} and {} {y}.",
                pct(a),
                pct(b)
            )
        },
    },
    Explains {
        of: Metrics::disk_write_bps,
        least: 200_000.0,
        scale: 1e-6,
        text: |a, x, b, y| {
            format!(
                "Writes {} a second {x} and {} a second {y}.",
                human(a as u64),
                human(b as u64)
            )
        },
    },
];

/// Finds out from the figures alone which states separate heavy from light use: the kind of
/// state whose averages lie furthest apart, weighted by the time spent in each.
pub fn rank_states(app: &AppDay) -> RankedStates {
    let mut kinds: BTreeMap<&'static str, Vec<(&'static str, &Metrics)>> = BTreeMap::new();
    for (k, m) in app.states.iter() {
        // Heat follows from heavy use, and resting is light use by definition.
        if m.secs >= RANK_SECS
            && !matches!(dimension_of(k), "combined" | "resting" | "heat" | "other")
        {
            kinds.entry(dimension_of(k)).or_default().push((k, m));
        }
    }
    let mut weights: BTreeMap<&'static str, f64> = BTreeMap::new();
    let mut best: Option<(f64, &'static str, String)> = None;
    for (kind, states) in &kinds {
        for e in &EXPLAINS {
            let v: Vec<(&str, f64, f64)> = states
                .iter()
                .filter_map(|(k, m)| Some((*k, (e.of)(m)?, m.secs)))
                .collect();
            let (Some(hi), Some(lo)) = (
                v.iter().max_by(|a, b| a.1.total_cmp(&b.1)),
                v.iter().min_by(|a, b| a.1.total_cmp(&b.1)),
            ) else {
                continue;
            };
            if hi.1 - lo.1 < e.least || hi.1 < lo.1 * 1.8 {
                continue;
            }
            let secs: f64 = v.iter().map(|x| x.2).sum();
            let mean = v.iter().map(|x| x.1 * x.2).sum::<f64>() / secs;
            let apart = v.iter().map(|x| (x.1 - mean).powi(2) * x.2).sum::<f64>() / secs;
            let weight = apart.sqrt() * e.scale;
            let w = weights.entry(kind).or_default();
            *w = w.max(weight);
            if best.as_ref().is_none_or(|b| weight > b.0) {
                let text = (e.text)(hi.1, &when(hi.0), lo.1, &when(lo.0));
                best = Some((weight, kind, text));
            }
        }
    }
    let mut rows: Vec<StateRow> = app
        .states
        .iter()
        .map(|(key, m)| StateRow {
            key,
            metrics: m.clone(),
            weight: weights.get(dimension_of(key)).copied().unwrap_or(0.0),
        })
        .collect();
    rows.sort_by(|a, b| {
        let cpu = |r: &StateRow| r.metrics.cpu_avg().unwrap_or(0.0);
        b.weight
            .total_cmp(&a.weight)
            .then_with(|| dimension_of(a.key).cmp(dimension_of(b.key)))
            .then_with(|| cpu(b).total_cmp(&cpu(a)))
    });
    let (avg, peak) = (app.total.cpu_avg(), app.total.cpu_max().unwrap_or(0.0));
    let summary = match (&best, avg) {
        (Some(b), _) => b.2.clone(),
        (_, None) => "macOS does not tell how much this one uses.".into(),
        _ if app.total.secs < RANK_SECS => "Recorded for too short a time to say more.".into(),
        (_, Some(a)) if a < 0.5 && peak < 10.0 => "Uses next to nothing.".into(),
        (_, Some(a)) => match app.heavy_windows.first() {
            Some(w) if w.2 >= a * 2.0 => format!(
                "Uses {} of a core, whatever you do. Most at {}: {}.",
                pct(a),
                clock(w.0),
                pct(w.2)
            ),
            _ => format!("Uses {} of a core, whatever you do.", pct(a)),
        },
    };
    RankedStates {
        rows,
        top_dimension: best.map(|b| b.1),
        summary,
    }
}

/// Date and time without the year.
pub fn clock(at: i64) -> String {
    fsutil::date(at).get(5..).unwrap_or_default().into()
}

/// Compares the build used last with the one before it, state by state.
pub fn compare_builds(app: &AppDay) -> Option<BuildComparison> {
    let mut builds: Vec<&BuildDay> = app.builds.iter().collect();
    builds.sort_by_key(|b| std::cmp::Reverse((b.last_seen, b.first_seen)));
    let (after, earlier) = builds.split_first()?;
    let known = |b: &BuildDay, key: &str| b.states.get(key).is_some_and(|m| m.secs >= COMPARE_SECS);
    // One that only ran for a moment says nothing.
    let before = earlier
        .iter()
        .find(|b| {
            after
                .states
                .iter()
                .any(|(k, _)| known(b, k) && known(after, k))
        })
        .or(earlier.first())?;
    let mut states: Vec<StateComparison> = after
        .states
        .iter()
        .filter(|(k, _)| !matches!(dimension_of(k), "combined" | "resting" | "heat" | "power"))
        .filter_map(|(k, am)| {
            let bm = before.states.get(k)?;
            let (bs, as_) = (before.run_stats.get(k), after.run_stats.get(k));
            let enough = known(before, k) && known(after, k);
            let diffs = COMPARED
                .iter()
                .enumerate()
                .filter(|_| enough)
                .filter_map(|(i, c)| {
                    let (b, a) = ((c.of)(bm)?, (c.of)(am)?);
                    let sd = |s: Option<&super::model::StateRunStats>| s?.0[i].std_dev();
                    let spread = match (sd(bs), sd(as_)) {
                        (Some(x), Some(y)) => Some(x.max(y)),
                        (x, y) => x.or(y),
                    };
                    // Without enough runs to know their spread, only a large change counts.
                    let usual = spread.map_or(b * 0.3, |s| s * 2.0).max(c.least);
                    Some(MetricDiff {
                        metric: c.metric,
                        unit: c.unit,
                        before: b,
                        after: a,
                        spread,
                        verdict: match a - b {
                            d if d.abs() <= usual => Verdict::WithinVariation,
                            d if d < 0.0 => Verdict::Better,
                            _ => Verdict::Worse,
                        },
                    })
                })
                .collect();
            let runs = |s: Option<&super::model::StateRunStats>| s.map_or(0, |s| s.runs());
            Some(StateComparison {
                state: k,
                before_secs: bm.secs,
                after_secs: am.secs,
                before_runs: runs(bs),
                after_runs: runs(as_),
                diffs,
            })
        })
        .collect();
    states.sort_by(|a, b| b.after_secs.total_cmp(&a.after_secs));
    Some(BuildComparison {
        before: before.build.clone(),
        after: after.build.clone(),
        states,
    })
}

/// What is wrong with an app, if anything, in plain sentences. Work the user asked for is not.
pub fn findings_for_app(
    app: &AppDay,
    heats: &[HeatPeriod],
    cmp: Option<&BuildComparison>,
    days: u32,
) -> Vec<Finding> {
    use super::model::BuildKind as K;
    let mut out = Vec::new();
    if app.kind.is_compiling() {
        return out;
    }
    let help = if app.apple {
        "It is part of macOS. Restarting the Mac often helps, and so do updates of macOS."
    } else if matches!(app.kind, K::Installed | K::AppBundle) {
        "Quit it when you do not need it, or look for an update."
    } else {
        "Stop it when you do not need it."
    };
    let mut add = |key: &str, high: bool, what: String, why: &str, help: &str| {
        out.push(Finding {
            key: key.into(),
            app_key: app.key.clone(),
            app_name: app.name.clone(),
            apple: app.apple,
            severity: if high { Impact::High } else { Impact::Medium },
            what,
            why: why.into(),
            help: help.into(),
        });
    };
    let name = &app.name;
    let state = |k: &str| app.states.get(k);
    let secs = |k: &str| state(k).map_or(0.0, |m| m.secs);

    // A program without windows that somebody started is meant to work; one that goes on for
    // an hour may have been forgotten.
    let long = if matches!(app.kind, K::Installed | K::AppBundle | K::System) {
        300.0
    } else {
        3600.0
    };
    let quiet = [
        ("mac:display_off", "with the display off"),
        ("app:hidden", "while in the background"),
    ];
    let busy = quiet.iter().find_map(|(k, text)| {
        let m = state(k)?;
        let cpu = m.cpu_avg()?;
        let asked = secs("app:audio") + secs("app:keeping_awake") > m.secs / 2.0;
        (m.secs >= long && cpu >= 15.0 && !asked).then_some((text, cpu, m.secs))
    });
    if let Some((text, cpu, secs)) = busy {
        add(
            "busy",
            cpu >= 50.0,
            format!(
                "{name} used {} of a core {text} for {}",
                pct(cpu),
                span(secs)
            ),
            "This warms the Mac and drains the battery while you get nothing from it.",
            help,
        );
    }

    // The first minutes of a run are always growth.
    let trend: Vec<&(i64, u64)> = app
        .mem_trend
        .iter()
        .filter(|t| t.0 >= app.run_started + 600)
        .collect();
    if let (Some(a), Some(b)) = (trend.first(), trend.last()) {
        let up = trend.windows(2).filter(|w| w[1].1 >= w[0].1).count();
        let grown = b.1.saturating_sub(a.1);
        if b.0 - a.0 >= 1800
            && grown >= 100_000_000
            && grown * 10 >= a.1 * 3
            && up * 4 >= (trend.len() - 1) * 3
        {
            add(
                "memory",
                grown >= 1_000_000_000,
                format!(
                    "Memory of {name} grew from {} to {} in {}",
                    human_mem(a.1),
                    human_mem(b.1),
                    span((b.0 - a.0) as f64)
                ),
                "When memory runs out, the Mac moves it to the disk and becomes slow.",
                if app.apple {
                    help
                } else {
                    "Quitting and opening it again gives the memory back."
                },
            );
        }
    }

    let written = app.total.disk_write_bytes / u64::from(days.max(1));
    if written >= 5_000_000_000 {
        add(
            "writes",
            written >= 30_000_000_000,
            if days > 1 {
                format!("{name} writes {} to the disk a day", human(written))
            } else {
                format!("{name} wrote {} to the disk today", human(written))
            },
            "That is normal for a download or an export. Every day, it wears the disk.",
            help,
        );
    }

    if let Some(m) = state("app:hidden")
        && let Some(w) = m.wakeups_ps()
        && m.secs >= long
        && w >= 200.0
        && busy.is_none()
    {
        add(
            "wakeups",
            false,
            format!("{name} wakes the processor {w:.0} times a second in the background"),
            "The processor cannot rest, which costs battery.",
            help,
        );
    }

    let hot: Vec<&HeatPeriod> = heats
        .iter()
        .filter(|h| {
            h.top
                .iter()
                .take(1)
                .any(|c| c.key == app.key && c.cpu_percent_of_core.is_some_and(|v| v >= 20.0))
        })
        .collect();
    let hot_secs: i64 = hot.iter().map(|h| h.secs()).sum();
    if hot_secs >= 300 {
        let most = hot.iter().map(|h| h.peak_c).fold(0.0, f64::max);
        add(
            "heat",
            most >= 95.0,
            format!(
                "{name} worked the most while the Mac was hot for {}, up to {most:.0} °C",
                span(hot_secs as f64)
            ),
            "A Mac that stays hot slows itself down.",
            help,
        );
    }

    let worse = cmp
        .into_iter()
        .flat_map(|c| &c.states)
        .flat_map(|s| s.diffs.iter().map(move |d| (s.state, d)))
        .filter(|(_, d)| d.verdict == Verdict::Worse && matches!(d.metric, "cpu" | "memory"))
        .max_by(|a, b| {
            let more = |d: &MetricDiff| d.after / d.before.max(1e-9);
            more(a.1).total_cmp(&more(b.1))
        });
    if let Some((st, d)) = worse {
        let text = |v: f64| match d.metric {
            "cpu" => pct(v),
            _ => human_mem(v as u64),
        };
        add(
            "build",
            false,
            format!(
                "The new build of {name} uses more {}: {} instead of {}",
                when(st),
                text(d.after),
                text(d.before)
            ),
            "The difference is larger than the usual one between two runs.",
            "The builds are compared below.",
        );
    }
    out.sort_by_key(|f| std::cmp::Reverse(f.severity));
    out
}

fn summarize(app: AppDay, mac: &MacDay, days: u32) -> AppSummary {
    let comparison = compare_builds(&app);
    AppSummary {
        impact: impact(&app.total, mac.secs),
        ranked: rank_states(&app),
        findings: findings_for_app(&app, &mac.hot_periods, comparison.as_ref(), days),
        comparison,
        app,
    }
}

fn report(source: Source, mac: MacDay, apps: Vec<AppDay>, days: u32) -> PeriodReport {
    let mut apps: Vec<AppSummary> = apps
        .into_iter()
        .filter(|a| a.total.secs > 0.0)
        .map(|a| summarize(a, &mac, days))
        .collect();
    apps.sort_by(|a, b| {
        b.impact
            .score
            .total_cmp(&a.impact.score)
            .then_with(|| a.app.name.cmp(&b.app.name))
    });
    PeriodReport {
        source,
        since: false,
        cores: cores(),
        mac,
        apps,
    }
}

fn cores() -> usize {
    crate::sys::host::number("hw.logicalcpu")
        .unwrap_or(1)
        .max(1) as usize
}

/// The last `days` days including today, or what the counters know when nothing was recorded.
pub fn period_report(env: &Env, days: u32) -> PeriodReport {
    let stored = store::load_days(env, Some(&store::first_day(fsutil::now(), days)));
    if stored.is_empty() {
        return since_start(None);
    }
    let had = stored.len() as u32;
    let (mac, apps) = store::merge_days(stored);
    report(Source::Recorded, mac, apps, had)
}

/// What happened since a moment: runs that began after it count in full. For apps that were
/// running before, the graph gives the use without states.
pub fn since_report(env: &Env, from: i64) -> PeriodReport {
    let now = fsutil::now();
    let days = ((now - from).max(0) / 86_400 + 2) as u32;
    let first = store::first_day(now, days);
    let (mut mac, mut apps) = store::merge_days(store::load_days(env, Some(&first)));
    let (mut runs, points) = store::load_detail(env, Some(&first), |_| true);
    runs.extend(apps.iter().filter_map(|a| a.run.as_deref().cloned()));
    runs.retain(|r| r.started_at >= from);
    let mut graphs: BTreeMap<&str, Vec<&TimelinePoint>> = BTreeMap::new();
    for (k, p) in points.iter().filter(|p| p.1.at >= from) {
        graphs.entry(k).or_default().push(p);
    }
    apps.retain_mut(|a| {
        if a.last_seen < from {
            return false;
        }
        let mut total = Metrics::default();
        let mut states = States::default();
        let mine: Vec<&RunRecord> = runs.iter().filter(|r| r.app_key == a.key).collect();
        for r in &mine {
            total.merge(&r.metrics);
            states.merge(&r.states);
        }
        if mine.is_empty() {
            for p in graphs.get(a.key.as_str()).into_iter().flatten() {
                total.record(&Observation {
                    dt_secs: p.dt_secs,
                    cpu_ns: Some((p.cpu_pct * p.dt_secs * 1e7) as u64),
                    gpu_ns: p.gpu_pct.map(|g| (g * p.dt_secs * 1e7) as u64),
                    mem_bytes: p.mem_bytes,
                    ..Default::default()
                });
            }
            // The graph leaves out the time in which nothing happened.
            let rest = (a.last_seen - from.max(a.first_seen)) as f64 - total.secs;
            if rest > 0.0 && a.total.cpu_secs > 0.0 {
                total.record(&Observation {
                    dt_secs: rest,
                    cpu_ns: Some(0),
                    ..Default::default()
                });
            }
        }
        (a.total, a.states) = (total, states);
        a.builds.clear();
        a.mem_trend.clear();
        true
    });
    let period = MacDay {
        secs: ((now - from) as f64).min(mac.secs),
        cores: mac.cores,
        battery_wh: mac.battery_wh,
        ..Default::default()
    };
    let mut r = report(Source::Recorded, period, apps, 1);
    r.since = true;
    mac.hot_periods.retain(|h| h.ended_at >= from);
    r.mac = mac_since(&mac, graphs.get(MAC_KEY).map_or(&[], Vec::as_slice));
    r
}

/// The whole Mac for a part of the recorded time, from its graph. What the graph does not hold
/// stays unknown.
fn mac_since(all: &MacDay, graph: &[&TimelinePoint]) -> MacDay {
    let mut m = MacDay {
        cores: all.cores,
        battery_wh: all.battery_wh,
        hot_periods: all.hot_periods.clone(),
        ..Default::default()
    };
    for p in graph {
        m.secs += p.dt_secs;
        m.samples += 1;
        m.cpu_total_ns += (p.cpu_pct * m.cores.max(1) as f64 * p.dt_secs * 1e7) as u64;
        if let Some(g) = p.gpu_pct {
            m.gpu_pct_secs += g * p.dt_secs;
            m.gpu_secs += p.dt_secs;
        }
    }
    let hot = m.hot_periods.iter().map(|h| h.peak_c);
    m.temp_max_c = graph
        .iter()
        .filter_map(|p| p.temp_c)
        .chain(hot)
        .reduce(f64::max);
    m
}

/// What macOS counted since each app of this user was started. With `wait`, the figures are
/// those of that time instead.
pub fn since_start(wait: Option<Duration>) -> PeriodReport {
    // SAFETY: getuid cannot fail.
    let me = unsafe { libc::getuid() };
    let read = || -> Vec<(RawProc, sys::Rusage)> {
        sys::procs_all()
            .into_iter()
            .filter(|r| r.uid == me)
            .filter_map(|r| {
                let usage = sys::rusage_v6(r.pid);
                Some((
                    RawProc {
                        pid: r.pid,
                        ppid: r.ppid,
                        start: (r.start_sec, r.start_usec),
                        comm: r.comm,
                        usage,
                    },
                    usage?,
                ))
            })
            .collect()
    };
    let before: BTreeMap<_, _> = wait
        .map(|w| {
            let v = read();
            std::thread::sleep(w);
            v.into_iter().map(|(p, u)| ((p.pid, p.start), u)).collect()
        })
        .unwrap_or_default();
    let now = fsutil::now();
    let mut classifier = Classifier::new(std::process::id() as i32, crate::env::own_app());
    let mut apps: BTreeMap<String, (AppDay, Observation)> = BTreeMap::new();
    for (p, u) in read() {
        let d = super::recorder::describe(&p);
        let c = classifier.classify(
            p.pid,
            d.exe.as_deref(),
            &sys::comm_name(&p.comm),
            d.responsible.as_deref(),
            None,
        );
        let show = |p: Option<std::path::PathBuf>| p.map(|p| p.display().to_string());
        let started = p.start.0 as i64;
        let (a, o) = apps.entry(c.app_key.clone()).or_insert_with(|| {
            let mut a = AppDay {
                key: c.app_key,
                name: c.name,
                app_path: show(c.app_path),
                exe_path: show(c.exe_path),
                project_root: show(c.project_root),
                kind: c.kind,
                apple: c.apple,
                is_owl: c.is_owl,
                first_seen: started,
                last_seen: now,
                run_started: started,
                ..Default::default()
            };
            a.build(&c.build, started);
            (a, Observation::default())
        });
        a.first_seen = a.first_seen.min(started);
        a.run_started = a.first_seen;
        let old = before.get(&(p.pid, p.start)).copied().unwrap_or_default();
        let secs = wait.map_or((now - started).max(1) as f64, |w| w.as_secs_f64());
        o.dt_secs = o.dt_secs.max(secs);
        let add = |to: &mut Option<u64>, now: u64, old: u64| {
            *to = Some(to.unwrap_or(0) + now.saturating_sub(old));
        };
        add(&mut o.cpu_ns, u.cpu_ns, old.cpu_ns);
        add(&mut o.pcpu_ns, u.pcpu_ns, old.pcpu_ns);
        add(&mut o.energy_nj, u.energy_nj, old.energy_nj);
        add(&mut o.wakeups, u.wakeups, old.wakeups);
        add(&mut o.disk_read, u.disk_read, old.disk_read);
        add(&mut o.disk_write, u.disk_write, old.disk_write);
        add(&mut o.mem_bytes, u.footprint, 0);
        if a.mem_trend.is_empty() {
            o.mem_peak_bytes = Some(u.max_footprint);
            a.mem_trend.push((now, u.footprint));
        } else {
            o.mem_peak_bytes = None;
        }
    }
    let apps = apps
        .into_values()
        .map(|(mut a, o)| {
            a.mem_trend.clear();
            a.builds[0].total.record(&o);
            a.sum();
            a
        })
        .collect();
    let mac = MacDay {
        cores: cores(),
        battery_wh: sys::battery_wh(),
        ..Default::default()
    };
    let mut r = report(Source::SinceStart, mac, apps, 1);
    for a in &mut r.apps {
        a.findings.clear();
        a.ranked.summary = "Since it was started. Nothing was recorded yet.".into();
    }
    r
}

impl PeriodReport {
    /// Whether the highest use of this app is known, and not only its mean over longer steps.
    pub fn peaks_known(&self, a: &AppSummary) -> bool {
        self.source == Source::Recorded && !(self.since && a.app.states.is_empty())
    }

    /// The app with this key, or the one at this path as `app:<path>` or `bin:<path>`.
    pub fn take(&mut self, key: &str) -> Option<AppSummary> {
        let path = key.split_once(':').map(|k| k.1);
        let at = |f: &dyn Fn(&AppDay) -> bool| self.apps.iter().position(|a| f(&a.app));
        let i = at(&|a| a.key == key).or_else(|| {
            at(&|a| {
                path.is_some() && [a.app_path.as_deref(), a.exe_path.as_deref()].contains(&path)
            })
        })?;
        Some(self.apps.swap_remove(i))
    }
}

/// Whether an app belongs to a project folder.
pub fn within(app: &AppDay, folder: &Path) -> bool {
    [&app.project_root, &app.exe_path, &app.app_path]
        .into_iter()
        .flatten()
        .any(|p| Path::new(p).starts_with(folder))
}

/// The runs and the graph of one app, or of the whole Mac.
pub fn history(env: &Env, app: &AppDay, days: u32) -> (Vec<RunRecord>, Vec<TimelinePoint>) {
    let first = store::first_day(fsutil::now(), days);
    let (mut runs, points) = store::load_detail(env, Some(&first), |k| k == app.key);
    runs.extend(app.run.as_deref().cloned());
    runs.reverse();
    (runs, points.into_iter().map(|p| p.1).collect())
}

// Output for scripts. Names carry their units, and what is not known is null.

/// Without `spread`, the figures are one long reading and tell nothing about peaks.
pub fn figures(m: &Metrics, cores: usize, battery_wh: Option<f64>, spread: bool) -> Value {
    json!({
        "duration_secs": m.secs,
        "samples": m.samples,
        "cpu_percent_of_core": m.cpu_avg(),
        "cpu_percent_of_mac": m.cpu_avg().map(|c| c / cores.max(1) as f64),
        "cpu_p95_percent_of_core": m.cpu_p95().filter(|_| spread),
        "cpu_peak_percent_of_core": m.cpu_max().filter(|_| spread),
        "cpu_peak_duration_secs": (spread && m.cpu_secs > 0.0).then(|| m.cpu_peak_secs()),
        "cpu_performance_cores_percent_of_core": m.pcpu_avg(),
        "cpu_duration_secs": m.cpu_secs,
        "gpu_percent": m.gpu_avg(),
        "gpu_p95_percent": m.gpu_p95().filter(|_| spread),
        "gpu_peak_percent": m.gpu_max().filter(|_| spread),
        "gpu_duration_secs": m.gpu_secs,
        "energy_mj": m.energy_mj(),
        "power_mw": m.power_mw(),
        "battery_percent_estimate": m.battery_percent(battery_wh),
        "energy_duration_secs": m.energy_secs,
        "memory_last_bytes": m.mem_last,
        "memory_typical_bytes": m.mem_typical(),
        "memory_peak_bytes": m.mem_peak,
        "memory_duration_secs": m.mem_secs,
        "disk_read_bytes": m.disk_bytes().map(|_| m.disk_read_bytes),
        "disk_write_bytes": m.disk_bytes().map(|_| m.disk_write_bytes),
        "wakeups_per_sec": m.wakeups_ps(),
        "disk_and_wakeups_duration_secs": m.io_secs,
        "system_cpu_for_this_app_ms": m.billed_sys_ns as f64 / 1e6,
        "cpu_for_other_apps_ms": m.serviced_sys_ns as f64 / 1e6,
    })
}

/// The figures of a single run, for which less is kept.
fn run_figures(m: &Metrics, cores: usize, battery_wh: Option<f64>) -> Value {
    fewer_figures(m, cores, battery_wh, true)
}

fn fewer_figures(m: &Metrics, cores: usize, battery_wh: Option<f64>, spread: bool) -> Value {
    let mut v = figures(m, cores, battery_wh, spread);
    for k in [
        "cpu_peak_duration_secs",
        "cpu_performance_cores_percent_of_core",
        "gpu_peak_percent",
        "system_cpu_for_this_app_ms",
        "cpu_for_other_apps_ms",
    ] {
        v[k] = Value::Null;
    }
    v
}

fn state_figures(
    states: &[StateRow],
    figures: fn(&Metrics, usize, Option<f64>) -> Value,
    cores: usize,
    battery_wh: Option<f64>,
) -> Vec<Value> {
    states
        .iter()
        .map(|r| {
            let mut v = figures(&r.metrics, cores, battery_wh);
            v["state"] = json!(r.key);
            v["label"] = json!(state_label(r.key));
            v
        })
        .collect()
}

fn run_json(r: &RunRecord, cores: usize, battery_wh: Option<f64>) -> Value {
    json!({
        "build": r.build.id(),
        "started_at": r.started_at,
        "ended_at": (!r.ongoing).then_some(r.ended_at),
        "ongoing": r.ongoing,
        "metrics": run_figures(&r.metrics, cores, battery_wh),
    })
}

fn head(a: &AppSummary, r: &PeriodReport) -> Value {
    let figures = if r.since { fewer_figures } else { figures };
    json!({
        "app_key": a.app.key,
        "name": a.app.name,
        "kind": a.app.kind,
        "apple": a.app.apple,
        "app_path": a.app.app_path,
        "exe_path": a.app.exe_path,
        "project_root": a.app.project_root,
        "partial": a.app.partial,
        "impact": a.impact.level,
        "impact_factors": a.impact.factors,
        "summary": a.ranked.summary,
        "runs": a.app.runs(),
        "metrics": figures(&a.app.total, r.cores, r.mac.battery_wh, r.peaks_known(a)),
    })
}

fn frame(r: &PeriodReport) -> Value {
    json!({
        "schema_version": SCHEMA_VERSION,
        "source": r.source,
        "cores": r.cores,
        "peak_window_min_secs": PEAK_WINDOW_SECS,
        "energy_scope": "cpu_only",
    })
}

fn join(mut a: Value, b: Value) -> Value {
    if let (Value::Object(a), Value::Object(b)) = (&mut a, b) {
        a.extend(b);
    }
    a
}

/// One app and nothing about others.
pub fn app_to_json(a: &AppSummary, r: &PeriodReport, runs: &[RunRecord], compare: bool) -> Value {
    let battery = r.mac.battery_wh;
    let mut v = join(frame(r), head(a, r));
    v["top_state_dimension"] = json!(a.ranked.top_dimension);
    v["states"] = json!(state_figures(
        &a.ranked.rows,
        if r.since {
            run_figures
        } else {
            |m, c, b| figures(m, c, b, true)
        },
        r.cores,
        battery
    ));
    v["findings"] = json!(a.findings);
    v["recent_runs"] = runs
        .iter()
        .take(20)
        .map(|x| run_json(x, r.cores, battery))
        .collect();
    if compare {
        v["comparison"] = json!(a.comparison);
    }
    v
}

pub fn run_states(run: &RunRecord) -> RankedStates {
    rank_states(&AppDay {
        total: run.metrics.clone(),
        states: run.states.clone(),
        ..Default::default()
    })
}

/// One run with its states.
pub fn run_to_json(a: &AppSummary, r: &PeriodReport, run: &RunRecord) -> Value {
    let ranked = run_states(run);
    let mut v = join(frame(r), run_json(run, r.cores, r.mac.battery_wh));
    v["app_key"] = json!(a.app.key);
    v["name"] = json!(a.app.name);
    v["summary"] = json!(ranked.summary);
    v["states"] = json!(state_figures(
        &ranked.rows,
        run_figures,
        r.cores,
        r.mac.battery_wh
    ));
    v
}

/// A list of apps, and the whole Mac when it was asked for.
pub fn report_to_json(r: &PeriodReport, all: bool, compare: bool) -> Value {
    let mut v = frame(r);
    v["apps"] = r
        .apps
        .iter()
        .map(|a| {
            let mut x = head(a, r);
            if compare {
                x["comparison"] = json!(a.comparison);
            }
            x
        })
        .collect();
    if all {
        let m = &r.mac;
        v["mac"] = json!({
            "duration_secs": m.secs,
            "samples": m.samples,
            "cpu_percent_of_mac": m.cpu_of_mac(),
            "cpu_percent_of_core": m.cpu_of_core(),
            "cpu_not_attributed_percent_of_total": m.unattributed_share().map(|s| s * 100.0),
            "cpu_of_short_programs_secs": (!r.since).then_some(m.child_recovered_cpu_ns as f64 / 1e9),
            "gpu_percent": m.gpu_avg(),
            "energy_mj": (m.energy_total_nj > 0).then_some(m.energy_total_nj as f64 / 1e6),
            "battery_wh": m.battery_wh,
            "temp_max_c": m.temp_max_c,
            "hot_periods": m.hot_periods,
        });
    }
    v
}

/// Examples of all that is said here, for checking translations.
#[cfg(test)]
pub fn sentences() -> Vec<(String, Option<&'static str>)> {
    use super::state::STATES;
    let mut v: Vec<(String, Option<&'static str>)> = STATES
        .iter()
        .flat_map(|k| [(state_label(k), None), (when(k), None)])
        .collect();
    v.push((when("mark:export"), None));
    for e in &EXPLAINS {
        v.push((
            (e.text)(1250.0, &when("app:front"), 3.5, &when("app:hidden")),
            None,
        ));
    }
    v.push((
        (EXPLAINS[0].text)(3.5, &when("user:moving_pointer"), 0.0, &when("user:still")),
        Some("Dùng 3,5% của một nhân khi bạn di chuyển con trỏ, và 0% khi bạn không làm gì."),
    ));
    v.extend([5.0, 90.0, 3600.0, 5400.0, 200_000.0].map(|s| (span(s), None)));
    let mut a = AppDay {
        name: "Sample".into(),
        run_started: 1,
        mem_trend: (0..20)
            .map(|i| (700 + i * 300, 1_000_000_000 + i as u64 * 100_000_000))
            .collect(),
        ..Default::default()
    };
    a.total.disk_write_bytes = 40_000_000_000;
    let hidden = a.states.at("app:hidden");
    (hidden.secs, hidden.cpu_secs, hidden.io_secs) = (4000.0, 4000.0, 4000.0);
    hidden.cpu_total_ns = 2_000_000_000_000;
    let mut find = |a: &AppDay, days| {
        for f in findings_for_app(a, &[], None, days) {
            v.extend([(f.what, None), (f.why, None), (f.help, None)]);
        }
    };
    find(&a, 1);
    find(&a, 7);
    a.states.at("app:hidden").cpu_total_ns = 0;
    a.states.at("app:hidden").wakeups_total = 4_000_000;
    a.apple = true;
    find(&a, 1);
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::model::{BuildKind, StateRunStats};
    use crate::usage::state::intern;

    fn used(secs: f64, cpu: f64) -> Metrics {
        let mut m = Metrics::default();
        for _ in 0..20 {
            m.record(&Observation {
                dt_secs: secs / 20.0,
                cpu_ns: Some((cpu * secs / 20.0 * 1e7) as u64),
                wakeups: Some(1),
                ..Default::default()
            });
        }
        m
    }

    fn app(states: &[(&str, f64, f64)]) -> AppDay {
        let mut a = AppDay {
            key: "app:/Applications/Sample.app".into(),
            name: "Sample".into(),
            ..Default::default()
        };
        for (k, secs, cpu) in states {
            *a.states.at(intern(k)) = used(*secs, *cpu);
        }
        for (_, m) in a.states.iter().filter(|s| s.0.starts_with("app:")) {
            a.total.merge(m);
        }
        a
    }

    #[test]
    fn the_figures_say_which_state_matters() {
        let top = |states: &[_]| {
            let r = rank_states(&app(states));
            (r.top_dimension, r.summary)
        };
        let still = ("user:still", 100.0, 0.04);
        assert_eq!(
            top(&[
                still,
                ("user:moving_pointer", 20.0, 3.5),
                ("app:hidden", 120.0, 0.6)
            ]),
            (
                Some("user_input"),
                "Uses 3.5% of a core while you move the pointer and 0% while you do nothing."
                    .into()
            )
        );
        let r = top(&[
            ("app:front", 60.0, 35.0),
            ("app:hidden", 300.0, 2.0),
            ("user:still", 200.0, 9.0),
            ("user:typing", 60.0, 8.0),
        ]);
        assert_eq!(r.0, Some("visibility"));
        assert_eq!(
            r.1,
            "Uses 35% of a core while in front and 2% while in the background."
        );
        assert_eq!(
            top(&[("app:audio", 60.0, 12.0), ("app:no_audio", 60.0, 0.2)]).0,
            Some("audio")
        );
        assert_eq!(
            top(&[
                ("mark:export", 60.0, 80.0),
                ("app:front", 60.0, 5.0),
                ("mark:idle", 60.0, 1.0)
            ])
            .1,
            "Uses 80% of a core during \u{201c}export\u{201d} and 1% during \u{201c}idle\u{201d}."
        );
        // The same everywhere.
        let r = top(&[("app:front", 60.0, 42.0), ("app:hidden", 60.0, 41.0)]);
        assert_eq!(r, (None, "Uses 42% of a core, whatever you do.".into()));
        assert_eq!(
            top(&[("app:hidden", 600.0, 0.1)]).1,
            "Uses next to nothing."
        );
        // A moment in a state proves nothing.
        assert_eq!(
            top(&[("app:front", 2.0, 90.0), ("app:hidden", 600.0, 1.0)]).0,
            None
        );
    }

    fn build(id: &str, at: i64, secs: f64, cpu: f64, runs: &[f64]) -> BuildDay {
        let mut b = BuildDay {
            build: BuildKey {
                version: "1.0".into(),
                exe_id: id.into(),
            },
            first_seen: at,
            last_seen: at + 10,
            ..Default::default()
        };
        *b.states.at("app:front") = used(secs, cpu);
        let mut s = StateRunStats::default();
        runs.iter().for_each(|c| s.push(&used(10.0, *c)));
        *b.run_stats.at("app:front") = s;
        b
    }

    #[test]
    fn builds_differ_only_beyond_what_runs_differ() {
        let verdict = |after: BuildDay| {
            let mut a = app(&[]);
            a.builds = vec![
                build("first", 100, 60.0, 20.0, &[18.0, 20.0, 22.0]),
                // Too short to compare with.
                build("moment", 200, 3.0, 90.0, &[]),
                after,
            ];
            let c = compare_builds(&a).unwrap();
            assert_eq!(c.before.exe_id, "first");
            c.states[0].diffs[0].verdict
        };
        let v = verdict(build("new", 300, 60.0, 23.0, &[21.0, 23.0, 25.0]));
        assert_eq!(v, Verdict::WithinVariation);
        assert_eq!(
            verdict(build("new", 300, 60.0, 35.0, &[35.0])),
            Verdict::Worse
        );
        assert_eq!(verdict(build("new", 300, 60.0, 9.0, &[])), Verdict::Better);
        let mut a = app(&[]);
        a.builds = vec![build("a", 1, 60.0, 5.0, &[]), build("b", 2, 5.0, 50.0, &[])];
        assert!(compare_builds(&a).unwrap().states[0].diffs.is_empty());
        a.builds.pop();
        assert!(compare_builds(&a).is_none());
    }

    #[test]
    fn findings_leave_out_what_was_asked_for() {
        let keys = |a: &AppDay| -> Vec<String> {
            findings_for_app(a, &[], None, 1)
                .into_iter()
                .map(|f| f.key)
                .collect()
        };
        let mut a = app(&[("app:hidden", 1200.0, 60.0)]);
        assert_eq!(keys(&a), ["busy"]);
        let f = &findings_for_app(&a, &[], None, 1)[0];
        assert_eq!(
            f.what,
            "Sample used 60% of a core while in the background for 20 min"
        );
        assert_eq!(f.severity, Impact::High);
        for kind in [
            BuildKind::Compiling,
            BuildKind::Standalone,
            BuildKind::Release,
        ] {
            a.kind = kind;
            assert!(keys(&a).is_empty(), "{kind:?}");
        }
        assert!(
            keys(&app(&[
                ("app:hidden", 1200.0, 60.0),
                ("app:audio", 1100.0, 60.0)
            ]))
            .is_empty()
        );

        let mut a = app(&[("app:hidden", 6000.0, 1.0)]);
        a.apple = true;
        a.kind = BuildKind::System;
        a.run_started = 1000;
        a.mem_trend = vec![(1000, 10_000_000)];
        assert!(keys(&a).is_empty());
        a.mem_trend
            .extend((0..10).map(|i| (2000 + i * 300, 200_000_000 + i as u64 * 40_000_000)));
        a.total.disk_write_bytes = 9_000_000_000;
        let found = findings_for_app(&a, &[], None, 1);
        assert_eq!(found.len(), 2);
        for f in found {
            let help = f.help.to_lowercase();
            assert!(
                !["delete", "disable", "remove", "quit"]
                    .iter()
                    .any(|w| help.contains(w))
            );
        }
    }

    #[test]
    fn scripts_get_null_for_what_is_not_known_and_only_what_they_asked_for() {
        let r = report(
            Source::Recorded,
            MacDay::default(),
            vec![app(&[("app:hidden", 60.0, 5.0)])],
            1,
        );
        let v = app_to_json(&r.apps[0], &r, &[], true);
        assert_eq!(v["schema_version"], SCHEMA_VERSION);
        assert!(v["metrics"]["energy_mj"].is_null() && v["metrics"]["memory_last_bytes"].is_null());
        assert_eq!(v["metrics"]["samples"], 20);
        assert!(v.get("mac").is_none() && v.get("apps").is_none());
        assert!(report_to_json(&r, false, false).get("mac").is_none());
        assert!(report_to_json(&r, true, false).get("mac").is_some());
    }

    #[test]
    fn a_part_of_the_time_tells_what_the_mac_did_and_leaves_out_what_is_not_kept() {
        let f = crate::tests::fx::Fx::new();
        let now = fsutil::now();
        let from = now - 600;
        let day = store::day_key(now);
        let hot = |at: i64, peak_c: f64| HeatPeriod {
            started_at: at,
            ended_at: at + 20,
            peak_c,
            ..Default::default()
        };
        let mac = MacDay {
            secs: 5000.0,
            cores: 8,
            cpu_total_ns: 9_000_000_000_000,
            attributed_cpu_ns: 8_000_000_000_000,
            child_recovered_cpu_ns: 1_000_000_000,
            energy_total_nj: 5_000_000,
            hot_periods: vec![hot(now - 3000, 95.0), hot(now - 300, 84.5)],
            ..Default::default()
        };
        let named = |key: &str| AppDay {
            key: key.into(),
            name: key.into(),
            first_seen: now - 4000,
            last_seen: now,
            ..Default::default()
        };
        let mut began = named("began");
        began.build(&BuildKey::default(), now);
        let mut before = began.clone();
        (before.key, before.name) = ("before".into(), "before".into());
        before.builds[0].total = used(100.0, 5.0);
        store::save_day(&f.env, &day, 1, &mac, &[&began, &before]).unwrap();
        let point = |at: i64, cpu_pct: f64| TimelinePoint {
            at,
            dt_secs: 60.0,
            cpu_pct,
            gpu_pct: Some(cpu_pct * 2.0),
            temp_c: Some(cpu_pct + 50.0),
            state: "mac:display_on",
            ..Default::default()
        };
        let mut run = RunRecord {
            app_key: "began".into(),
            started_at: now - 500,
            ended_at: now - 100,
            metrics: Metrics {
                gpu_secs: 400.0,
                gpu_total_ns: 80_000_000_000,
                cpu_peak: 150.0,
                io_secs: 400.0,
                ..used(400.0, 30.0)
            },
            ..Default::default()
        };
        *run.states.at("app:front") = run.metrics.clone();
        store::save_detail(
            &f.env,
            &day,
            &[
                (MAC_KEY.into(), point(now - 2000, 90.0)),
                (MAC_KEY.into(), point(now - 400, 10.0)),
                (MAC_KEY.into(), point(now - 340, 20.0)),
                ("before".into(), point(now - 400, 12.0)),
            ],
            &[run],
        )
        .unwrap();

        let r = since_report(&f.env, from);
        let v = report_to_json(&r, true, false);
        let m = &v["mac"];
        assert_eq!(m["duration_secs"], 120.0);
        assert_eq!(m["cpu_percent_of_mac"], 15.0);
        assert_eq!(m["cpu_percent_of_core"], 120.0);
        assert_eq!(m["gpu_percent"], 30.0);
        assert_eq!(m["temp_max_c"], 84.5);
        assert_eq!(m["hot_periods"].as_array().unwrap().len(), 1);
        for k in [
            "energy_mj",
            "cpu_not_attributed_percent_of_total",
            "cpu_of_short_programs_secs",
        ] {
            assert!(m[k].is_null(), "{k}");
        }
        let of = |name: &str| r.apps.iter().find(|a| a.app.name == name).unwrap();
        let v = app_to_json(of("began"), &r, &[], false);
        for x in [&v["metrics"], &v["states"][0]] {
            assert_eq!(x["cpu_peak_percent_of_core"], 150.0);
            assert_eq!(x["gpu_percent"], 20.0);
            assert!(x["gpu_peak_percent"].is_null());
            assert!(x["cpu_performance_cores_percent_of_core"].is_null());
        }
        let v = app_to_json(of("before"), &r, &[], false);
        assert!(v["metrics"]["cpu_percent_of_core"].is_number());
        assert!(v["metrics"]["cpu_peak_percent_of_core"].is_null());

        // Nothing in the graph yet: unknown, not 0.
        let v = report_to_json(&since_report(&f.env, now - 200), true, false);
        assert!(v["mac"]["cpu_percent_of_mac"].is_null() && v["mac"]["gpu_percent"].is_null());
    }

    #[test]
    fn what_runs_now_is_known_without_recordings() {
        let r = since_start(None);
        assert_eq!(r.source, Source::SinceStart);
        assert!(
            r.apps
                .iter()
                .any(|a| a.app.total.cpu_total_ns > 0 && a.app.total.mem_peak.is_some())
        );
    }

    #[test]
    fn numbers_are_short() {
        let v = [0.01, 0.4, 9.94, 9.96, 162.4].map(pct);
        assert_eq!(v, ["0%", "0.4%", "9.9%", "10%", "162%"]);
        let v = [5.0, 90.0, 3600.0, 5400.0, 200_000.0].map(span);
        assert_eq!(v, ["5 s", "1 min", "1 h", "1 h 30 min", "2 days"]);
    }
}
