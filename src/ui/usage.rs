//! What was recorded about apps: the Mac and the list of apps over a day or a week, and a page
//! for each app.
use super::cards::{self, Plate};
use super::kit::*;
use super::outline::{Icon, List, Row, col};
use super::{app, env};
use crate::fsutil::{self, human, human_mem};
use crate::i18n::tr;
use crate::usage::analysis::{
    self, AppSummary, BuildComparison, PeriodReport, Source, StateRow, Verdict, pct, span,
};
use crate::usage::gaps::{self, Gap, Why};
use crate::usage::model::{
    AppDay, BuildKind, Finding, HeatContributor, HeatPeriod, Impact, ImpactReport, MAC_KEY,
    Metrics, RunRecord, TimelinePoint,
};
use crate::usage::state::{dimension_of, state_label};
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::path::PathBuf;

/// Width that text on the page of an app wraps at.
const TEXT: f64 = 560.0;

fn some(v: Option<String>) -> String {
    v.unwrap_or_else(|| "\u{2013}".into())
}

fn energy(m: &Metrics) -> Option<String> {
    let mwh = m.energy_mj()? / 3600.0;
    Some(match mwh {
        v if v < 1.0 => "< 1 mWh".into(),
        v if v < 1000.0 => format!("{v:.0} mWh"),
        v => format!("{:.1} Wh", v / 1000.0),
    })
}

fn power(mw: f64) -> String {
    if mw < 1000.0 {
        format!("{mw:.0} mW")
    } else {
        format!("{:.1} W", mw / 1000.0)
    }
}

// ---- the graph ----

/// One bar: the highest use in its time, and the state most of the work was done in.
#[derive(Clone, Copy, Default)]
struct Bar {
    peak: f64,
    work: f64,
    state: &'static str,
}

struct History {
    points: Vec<TimelinePoint>,
    from: i64,
    to: i64,
    top: f64,
}

/// A name without what the interface says in words of its own: that it is a build or compiling.
fn plain(name: &str, kind: BuildKind) -> &str {
    use BuildKind::{Compiling, Debug, Release};
    match name.rsplit_once(" (") {
        Some((n, _)) if matches!(kind, Debug | Release | Compiling) => n,
        _ => name,
    }
}

fn name_of(a: &AppDay) -> String {
    if a.key.ends_with("#short") {
        return tr(&a.name);
    }
    plain(&a.name, a.kind).into()
}

/// Colour and name of a state in the graph.
fn tint(state: &'static str) -> (Retained<NSColor>, String) {
    match state {
        "app:front" => (NSColor::controlAccentColor(), "In front".into()),
        "mac:display_on" => (NSColor::controlAccentColor(), "In use".into()),
        "app:audio" => (NSColor::systemTealColor(), "Playing sound".into()),
        "app:starting" => (NSColor::systemIndigoColor(), "Starting up".into()),
        "mac:hot" => (NSColor::systemOrangeColor(), "Hot".into()),
        "mac:display_off" => (NSColor::tertiaryLabelColor(), "Display off".into()),
        "app:hidden" | "app:visible" => (NSColor::systemGrayColor(), "In the background".into()),
        _ => (NSColor::systemPurpleColor(), state_label(state)),
    }
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OwlHistory"]
    #[ivars = History]
    struct HistoryView;

    impl HistoryView {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _r: NSRect) {
            let b = self.bounds().size;
            let h = self.ivars();
            NSColor::quaternaryLabelColor().setStroke();
            for k in 0..=2 {
                let y = (f64::from(k) / 2.0 * (b.height - 1.0)).round() + 0.5;
                NSBezierPath::strokeLineFromPoint_toPoint(NSPoint::new(0.0, y), NSPoint::new(b.width, y));
            }
            const STEP: f64 = 4.0;
            let n = (b.width / STEP).floor().max(1.0) as usize;
            let mut bars = vec![Bar::default(); n];
            let all = (h.to - h.from).max(1) as f64;
            for p in &h.points {
                let at = |t: f64| (t / all * n as f64) as usize;
                let start = (p.at - h.from) as f64;
                let (a, z) = (at(start.max(0.0)), at((start + p.dt_secs - 1.0).max(0.0)));
                for bar in bars.iter_mut().take(z.min(n - 1) + 1).skip(a) {
                    bar.peak = bar.peak.max(p.cpu_pct);
                    let work = p.cpu_pct * p.dt_secs;
                    if work >= bar.work {
                        (bar.work, bar.state) = (work, p.state);
                    }
                }
            }
            for (i, bar) in bars.iter().enumerate().filter(|b| b.1.peak > 0.0) {
                let tall = (bar.peak / h.top).min(1.0) * (b.height - 2.0);
                tint(bar.state).0.setFill();
                let r = rect(i as f64 * STEP, 1.0, STEP - 1.0, tall.max(1.0));
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, 1.0, 1.0).fill();
            }
        }
    }
);

/// Use of the processor over time with its scale, the time below it and what the colours mean.
fn history(
    title: &str,
    points: &[TimelinePoint],
    from: i64,
    tall: f64,
) -> Option<Retained<NSStackView>> {
    let points: Vec<TimelinePoint> = points.iter().filter(|p| p.at >= from).cloned().collect();
    let (first, last) = (points.first()?, points.last()?);
    let to = last.at + last.dt_secs as i64;
    let from = first.at.min(to - 600);
    let peak = points.iter().map(|p| p.cpu_pct).fold(0.0, f64::max);
    let mut states: Vec<&'static str> = Vec::new();
    for p in &points {
        if !states.contains(&p.state) {
            states.push(p.state);
        }
    }
    let highest = pct(peak);
    let v = HistoryView::alloc(mtm()).set_ivars(History {
        points,
        from,
        to,
        top: peak.max(5.0),
    });
    // SAFETY: plain init of a view.
    let v: Retained<HistoryView> =
        unsafe { msg_send![super(v), initWithFrame: rect(0.0, 0.0, 400.0, tall)] };
    height(&v, tall);
    v.setAccessibilityElement(true);
    // SAFETY: an AppKit constant.
    v.setAccessibilityRole(Some(unsafe { NSAccessibilityImageRole }));
    v.setAccessibilityLabel(Some(&ns(&format!(
        "{}, {}",
        tr(title),
        tr(&format!("Peak {highest}"))
    ))));

    let small = |s: &str| label(s, Style::Small);
    let head = row(
        &[&label(title, Style::Head), &spacer(), &small(&highest)],
        8.0,
    );
    let until = if fsutil::now() - to < 900 {
        tr("Now")
    } else {
        when(to)
    };
    let mut names: Vec<String> = Vec::new();
    let legend = row(&[], 14.0);
    for s in states {
        let (color, name) = tint(s);
        if names.contains(&name) || names.len() == 5 {
            continue;
        }
        let dot = image_view(symbol_sized("circle.fill", 7.0).as_deref());
        dot.setContentTintColor(Some(&color));
        legend.addArrangedSubview(&row(&[&dot, &small(&name)], 5.0));
        names.push(name);
    }
    legend.setHidden(names.len() < 2);
    // The names of the colours stand between the first and the last moment.
    let times = row(&[&small(&when(from)), &legend, &small(&until)], 8.0);
    times.setDistribution(NSStackViewDistribution::EqualSpacing);
    let c = column(&[&head, &v, &times], 6.0);
    c.setCustomSpacing_afterView(3.0, &v);
    for x in [&head as &NSView, &v, &times] {
        stretch(x, &c, 0.0);
    }
    Some(c)
}

// ---- parts ----

/// A reading with its name above and what belongs to it below.
fn stat(name: &str, value: Option<String>, more: &str) -> Retained<NSStackView> {
    let v = label(&some(value), Style::Body);
    v.setFont(Some(&display(17.0)));
    let m = label(more, Style::Small);
    for l in [&v, &m] {
        yields(l);
    }
    column(&[&label(name, Style::Small), &v, &m], 1.0)
}

fn stats(all: &[Retained<NSStackView>]) -> Retained<NSStackView> {
    let v: Vec<&NSView> = all.iter().map(|s| &***s as &NSView).collect();
    let r = row(&v, 16.0);
    r.setDistribution(NSStackViewDistribution::FillEqually);
    r.setAlignment(NSLayoutAttribute::Top);
    r
}

/// A table that is part of a page. The first column takes the space that is left. `None` draws a
/// line between groups of rows.
fn table(head: &[(&str, f64)], rows: &[Option<Vec<String>>]) -> Retained<Plate> {
    let make = |cells: &[String], top: bool| {
        let r = row(&[], 10.0);
        for (i, (text, (_, w))) in cells.iter().zip(head).enumerate() {
            let l = label(text, if top { Style::Small } else { Style::Body });
            if i == 0 {
                yields(&l);
                l.setContentHuggingPriority_forOrientation(
                    1.0,
                    NSLayoutConstraintOrientation::Horizontal,
                );
            } else {
                if !top {
                    l.setFont(Some(&digits(12.0)));
                }
                l.setAlignment(NSTextAlignment::Right);
                width(&l, *w);
            }
            r.addArrangedSubview(&l);
        }
        r.setDistribution(NSStackViewDistribution::Fill);
        r
    };
    let c = column(&[], 7.0);
    let add = |v: &NSView| {
        c.addArrangedSubview(v);
        stretch(v, &c, 0.0);
    };
    let names: Vec<String> = head.iter().map(|h| h.0.to_owned()).collect();
    add(&make(&names, true));
    add(&line());
    for r in rows {
        match r {
            Some(cells) => add(&make(cells, false)),
            None => add(&line()),
        }
    }
    let p = cards::plate(false);
    fill(&c, &p, [12.0, 14.0, 12.0, 14.0]);
    p
}

fn boxed(v: &NSView) -> Retained<Plate> {
    let p = cards::plate(false);
    fill(v, &p, [12.0, 14.0, 12.0, 14.0]);
    p
}

fn icon_of(kind: BuildKind, path: Option<&str>) -> Icon {
    match (path, kind) {
        (Some(p), _) => Icon::File(p.into()),
        (_, BuildKind::Compiling) => Icon::Symbol("hammer".into()),
        (_, BuildKind::System) => Icon::Symbol("gearshape".into()),
        _ => Icon::Symbol("terminal".into()),
    }
}

// ---- a day or a week ----

pub struct Period {
    pub report: PeriodReport,
    gaps: Vec<Gap>,
    graph: Vec<TimelinePoint>,
    from: i64,
}

/// Reads what was recorded. Not for the main thread.
pub fn load(days: u32) -> Period {
    let e = env();
    let report = analysis::period_report(&e, days);
    let first = crate::usage::store::first_day(fsutil::now(), days);
    let graph = crate::usage::store::load_detail(&e, Some(&first), |k| k == MAC_KEY).1;
    Period {
        report,
        gaps: gaps::since(&e, gaps::start_of(days)),
        graph: graph.into_iter().map(|p| p.1).collect(),
        from: 0,
    }
}

/// The Mac as a whole, above the list of apps.
pub fn summary(p: &Period, on: bool) -> Retained<Plate> {
    let r = &p.report;
    let c = column(&[], 10.0);
    let add = |v: &NSView| {
        c.addArrangedSubview(v);
        stretch(v, &c, 0.0);
    };
    if !on || r.source == Source::SinceStart {
        let (title, text) = if on {
            (
                "Nothing recorded yet",
                "Until then, this is what macOS counted since each app was opened.",
            )
        } else {
            (
                "App usage is not being recorded",
                "Turn it on to see how much each app uses, and when.",
            )
        };
        let words = column(
            &[&label(title, Style::Head), &para(text, Style::Small, 420.0)],
            2.0,
        );
        let all = row(&[&words, &spacer()], 12.0);
        if !on {
            all.addArrangedSubview(&button("Open Settings", || {
                if let Some(a) = app() {
                    a.preferences_at("Usage");
                }
            }));
        }
        add(&all);
    }
    if r.source == Source::Recorded {
        let m = &r.mac;
        let hot: i64 = m.hot_periods.iter().map(HeatPeriod::secs).sum();
        add(&stats(&[
            stat(
                "Recorded",
                Some(span(m.secs)),
                &fsutil::count(r.apps.len(), "app"),
            ),
            stat("CPU", m.cpu_of_mac().map(pct), "of all cores"),
            stat("GPU", m.gpu_avg().map(pct), "on average"),
            stat(
                "Highest temperature",
                m.temp_max_c.map(|t| format!("{t:.0} °C")),
                &if hot > 0 {
                    format!("Hot for {}", span(hot as f64))
                } else {
                    "Never hot".into()
                },
            ),
            stat(
                "Not attributed",
                m.unattributed_share().map(|s| pct(s * 100.0)),
                "of the CPU use",
            ),
        ]));
        if let Some(g) = history("CPU of the whole Mac", &p.graph, p.from, 40.0) {
            add(&g);
        }
        if let Some(h) = m
            .hot_periods
            .iter()
            .max_by(|a, b| a.peak_c.total_cmp(&b.peak_c))
        {
            let l = label(&hot_line(h), Style::Small);
            yields(&l);
            hint(&l, &hot_line(h));
            add(&l);
        }
    }
    if on && !p.gaps.is_empty() {
        add(&line());
        add(&missing(&p.gaps));
    }
    boxed(&c)
}

/// Why nothing was recorded for a while: the latest gaps, and all of them on request.
fn missing(all: &[Gap]) -> Retained<NSStackView> {
    const SHOWN: usize = 3;
    let head = row(&[&label("Not recorded", Style::Small), &spacer()], 8.0);
    if all.len() > SHOWN {
        let text: Vec<String> = all.iter().rev().map(|g| g.line(when)).collect();
        // More would not fit on the screen.
        let text = text[..text.len().min(25)].join("\n");
        let more = button("Show All", move || tell("Not recorded", &text));
        more.setControlSize(NSControlSize::Small);
        head.addArrangedSubview(&more);
    }
    let c = column(&[&head], 3.0);
    stretch(&head, &c, 0.0);
    for g in all.iter().rev().take(SHOWN) {
        let l = label(&g.line(when), Style::Small);
        yields(&l);
        let fault = matches!(g.why, Why::Ended | Why::Hung);
        let r = row(&[&l], 8.0);
        let at = g.from;
        let note = gaps::endings(&env()).into_iter().find(|n| n.at == at);
        if let Some(n) = note.filter(|_| fault) {
            let b = button("Details", move || super::guard::details(&n));
            b.setControlSize(NSControlSize::Small);
            r.addArrangedSubview(&b);
        }
        c.addArrangedSubview(&r);
    }
    c
}

/// When it was hot, and what worked the most at that time.
fn hot_line(h: &HeatPeriod) -> String {
    let names = |v: &[HeatContributor]| {
        let name = |c: &HeatContributor| plain(&c.name, c.kind).to_owned();
        let v: Vec<String> = v.iter().take(2).map(name).collect();
        v.join(", ")
    };
    let mut s = format!(
        "{}  ·  Hot for {}  ·  Up to {:.0} °C",
        when(h.started_at),
        span(h.secs() as f64),
        h.peak_c
    );
    if !h.top.is_empty() {
        s += &format!("  ·  Most work by {}", names(&h.top));
    }
    if !h.companions.is_empty() {
        s += &format!("  ·  At the same time {}", names(&h.companions));
    }
    s
}

pub fn list() -> List {
    let l = List::new(
        "App usage",
        "Name",
        &[
            col("Average", 66.0, true),
            col("Peak", 66.0, true),
            col("Background", 86.0, true),
            col("Memory", 80.0, true),
            col("Energy", 76.0, true),
            col("Impact", 84.0, false),
        ],
        false,
    );
    l.sort(6, false);
    l
}

pub fn rows(r: &PeriodReport) -> Vec<Row> {
    let recorded = r.source == Source::Recorded;
    r.apps
        .iter()
        .map(|s| {
            let m = &s.app.total;
            let (avg, peak) = (m.cpu_avg(), m.cpu_max().filter(|_| recorded));
            let hidden = s.app.states.get("app:hidden").and_then(Metrics::cpu_avg);
            let mem = m.mem_typical().or(m.mem_last);
            let mut sub = s.app.kind.label().to_owned();
            if m.mem_secs == 0.0 {
                sub += "  ·  Only its CPU use is known";
            } else if let Some(a) = avg {
                sub += &format!("  ·  {} of the Mac", pct(a / r.cores.max(1) as f64));
            }
            let path = s.app.app_path.as_ref().or(s.app.exe_path.as_ref());
            Row {
                sub,
                icon: icon_of(s.app.kind, s.app.app_path.as_deref()),
                cols: vec![
                    some(avg.map(pct)),
                    some(peak.map(pct)),
                    some(hidden.map(pct)),
                    some(mem.map(human_mem)),
                    some(energy(m)),
                    s.impact.level.label().into(),
                ],
                order: vec![
                    0.0,
                    avg.unwrap_or(-1.0),
                    peak.unwrap_or(-1.0),
                    hidden.unwrap_or(-1.0),
                    mem.map_or(-1.0, |v| v as f64),
                    m.energy_mj().unwrap_or(-1.0),
                    s.impact.score,
                ],
                path: path.map(PathBuf::from),
                ..Row::new(s.app.key.clone(), name_of(&s.app))
            }
        })
        .collect()
}

// ---- one app ----

pub struct Detail {
    pub app: AppSummary,
    source: Source,
    cores: usize,
    battery_wh: Option<f64>,
    hot: Vec<HeatPeriod>,
    runs: Vec<RunRecord>,
    points: Vec<TimelinePoint>,
}

/// What is known about one app. Not for the main thread.
pub fn load_app(key: &str, days: u32) -> Option<Detail> {
    let e = env();
    let mut r = analysis::period_report(&e, days);
    let app = r.take(key).or_else(|| {
        r = analysis::since_start(None);
        r.take(key)
    })?;
    let (runs, points) = match r.source {
        Source::Recorded => analysis::history(&e, &app.app, days),
        Source::SinceStart => Default::default(),
    };
    let mine = |h: &HeatPeriod| {
        h.top
            .iter()
            .chain(&h.companions)
            .any(|c| c.key == app.app.key)
    };
    Some(Detail {
        hot: r.mac.hot_periods.into_iter().filter(mine).collect(),
        source: r.source,
        cores: r.cores,
        battery_wh: r.mac.battery_wh,
        runs,
        points,
        app,
    })
}

/// What the impact of an app rests on.
fn basis(i: &ImpactReport) -> String {
    let v: Vec<String> = i
        .factors
        .iter()
        .filter(|f| f.level == i.level)
        .take(2)
        .map(|f| match f.metric.as_str() {
            "cpu" => format!("CPU {}", pct(f.value)),
            "gpu" => format!("GPU {}", pct(f.value)),
            "energy" => format!("Power {}", power(f.value)),
            _ => format!("Disk {}/s", human((f.value * 1e6) as u64)),
        })
        .collect();
    v.join("  ·  ")
}

fn figures(d: &Detail) -> Retained<Plate> {
    let m = &d.app.app.total;
    let recorded = d.source == Source::Recorded;
    let mut cpu = m
        .cpu_avg()
        .map(|c| format!("{} of the Mac", pct(c / d.cores.max(1) as f64)))
        .unwrap_or_default();
    if let Some(p) = m.cpu_max().filter(|_| recorded) {
        cpu = format!("Peak {}  ·  {cpu}", pct(p));
    }
    let up_to = |v: Option<String>| v.map_or(String::new(), |v| format!("Peak {v}"));
    let r = stats(&[
        stat("CPU", m.cpu_avg().map(pct), &cpu),
        stat(
            "Memory",
            m.mem_typical().or(m.mem_last).map(human_mem),
            &up_to(m.mem_peak.map(human_mem)),
        ),
        stat("GPU", m.gpu_avg().map(pct), &up_to(m.gpu_max().map(pct))),
        stat(
            "Energy",
            energy(m),
            &m.battery_percent(d.battery_wh)
                .map(|p| format!("About {} of the battery", pct(p)))
                .unwrap_or_default(),
        ),
        stat(
            "Written to disk",
            m.disk_bytes().map(|_| human(m.disk_write_bytes)),
            &some(
                m.disk_bytes()
                    .map(|_| format!("{} read", human(m.disk_read_bytes))),
            ),
        ),
    ]);
    boxed(&r)
}

fn findings(all: &[Finding]) -> Retained<Plate> {
    let rows: Vec<_> = all
        .iter()
        .enumerate()
        .map(|(n, f)| {
            let icon = image_view(symbol_sized("exclamationmark.triangle", 18.0).as_deref());
            let tint = if f.severity == Impact::High {
                NSColor::systemOrangeColor()
            } else {
                NSColor::controlAccentColor()
            };
            icon.setContentTintColor(Some(&tint));
            width(&icon, 28.0);
            let title = para(&f.what, Style::Head, TEXT);
            title.setTextColor(Some(&NSColor::labelColor()));
            // What helps against several is said once.
            let new = all[..n].iter().all(|o| o.help != f.help);
            let help = if new {
                format!("\n{}", f.help)
            } else {
                String::new()
            };
            let why = para(&(f.why.clone() + &help), Style::Small, TEXT);
            let r = row(&[&icon, &column(&[&title, &why], 3.0), &spacer()], 10.0);
            r.setAlignment(NSLayoutAttribute::Top);
            r
        })
        .collect();
    cards::grouped(&rows)
}

/// Kinds of state in the table. The others explain less, and `owl usage` lists them.
const KINDS: usize = 5;

/// States of one kind stand together, and the kind that explains the most comes first.
fn by_state(all: &[StateRow]) -> Option<Retained<Plate>> {
    let mut rows: Vec<Option<Vec<String>>> = Vec::new();
    let (mut last, mut kinds) = ("", 0);
    for r in all.iter().filter(|r| r.metrics.secs >= 1.0) {
        let kind = dimension_of(r.key);
        if matches!(kind, "combined" | "other") {
            continue;
        }
        if kind != last {
            kinds += 1;
            if kinds > KINDS {
                break;
            }
            if !last.is_empty() {
                rows.push(None);
            }
        }
        last = kind;
        let m = &r.metrics;
        rows.push(Some(vec![
            state_label(r.key),
            span(m.secs),
            some(m.cpu_avg().map(pct)),
            some(m.cpu_max().map(pct)),
            some(m.gpu_avg().map(pct)),
            some(m.power_mw().map(power)),
        ]));
    }
    (!rows.is_empty()).then(|| {
        table(
            &[
                ("State", 0.0),
                ("Time", 84.0),
                ("CPU", 56.0),
                ("Peak", 56.0),
                ("GPU", 56.0),
                ("Power", 72.0),
            ],
            &rows,
        )
    })
}

fn builds(c: &BuildComparison) -> Option<Retained<Plate>> {
    let rows: Vec<_> = c
        .states
        .iter()
        .flat_map(|s| s.diffs.iter().map(move |d| (s, d)))
        .filter(|(_, d)| matches!(d.metric, "cpu" | "memory"))
        .take(12)
        .map(|(s, d)| {
            let cpu = d.metric == "cpu";
            let text = |v: f64| if cpu { pct(v) } else { human_mem(v as u64) };
            Some(vec![
                format!(
                    "{}  ·  {}",
                    state_label(s.state),
                    if cpu { "CPU" } else { "Memory" }
                ),
                text(d.before),
                text(d.after),
                match d.verdict {
                    Verdict::Better => "Uses less",
                    Verdict::Worse => "Uses more",
                    Verdict::WithinVariation => "About the same",
                }
                .into(),
            ])
        })
        .collect();
    (!rows.is_empty()).then(|| {
        table(
            &[
                ("State", 0.0),
                ("Before", 90.0),
                ("Now", 90.0),
                ("Difference", 100.0),
            ],
            &rows,
        )
    })
}

fn runs(all: &[RunRecord]) -> Retained<Plate> {
    let rows: Vec<_> = all
        .iter()
        .take(8)
        .map(|r| {
            let m = &r.metrics;
            let mut name = when(r.started_at);
            if r.ongoing {
                name += &format!("  ·  {}", tr("Running"));
            }
            Some(vec![
                name,
                span((r.ended_at - r.started_at).max(0) as f64),
                some(m.cpu_avg().map(pct)),
                some(m.cpu_max().map(pct)),
                some(m.mem_peak.map(human_mem)),
            ])
        })
        .collect();
    table(
        &[
            ("Opened", 0.0),
            ("Time", 90.0),
            ("CPU", 60.0),
            ("Peak", 60.0),
            ("Most Memory", 100.0),
        ],
        &rows,
    )
}

/// The page of one app.
pub fn page(d: &Detail, back: impl Fn() + 'static) -> View {
    let a = &d.app.app;
    let c = column(&[], 10.0);
    c.setEdgeInsets(NSEdgeInsets {
        top: 14.0,
        left: 20.0,
        bottom: 24.0,
        right: 20.0,
    });
    let add = |v: &NSView| {
        c.addArrangedSubview(v);
        stretch(v, &c, 20.0);
    };
    let title = |s: &str| {
        let all = c.arrangedSubviews();
        c.setCustomSpacing_afterView(20.0, &all.objectAtIndex(all.count() - 1));
        let l = label(s, Style::Head);
        c.addArrangedSubview(&l);
        c.setCustomSpacing_afterView(8.0, &l);
    };

    let back = icon_button("chevron.backward", "Back", back);
    back.setKeyEquivalent(&ns("\u{1b}"));
    let icon = match icon_of(a.kind, a.app_path.as_deref()) {
        Icon::File(p) => image_view(Some(&file_icon(&p, 44.0))),
        Icon::Symbol(s) => mark(&s, 28.0),
        _ => mark("terminal", 28.0),
    };
    width(&icon, 44.0);
    height(&icon, 44.0);
    let name = label("", Style::Title);
    set_name(&name, &name_of(a));
    yields(&name);
    let build = a
        .builds
        .iter()
        .max_by_key(|b| b.last_seen)
        .map(|b| &b.build);
    let mut about = match build.filter(|b| !b.version.is_empty()) {
        Some(b) => format!("Version {}", b.version),
        None => a.kind.label().into(),
    };
    if d.source == Source::Recorded {
        about += &format!("  ·  Recorded for {}", span(a.total.secs));
    }
    let about = label(&about, Style::Small);
    yields(&about);
    let level = label(
        match d.app.impact.level {
            Impact::High => "High impact",
            Impact::Medium => "Medium impact",
            Impact::Low => "Low impact",
        },
        Style::Head,
    );
    if d.app.impact.level == Impact::High {
        level.setTextColor(Some(&NSColor::systemOrangeColor()));
    }
    let right = column(&[&level, &label(&basis(&d.app.impact), Style::Small)], 2.0);
    right.setAlignment(NSLayoutAttribute::Trailing);
    let head = row(
        &[
            &back,
            &icon,
            &column(&[&name, &about], 2.0),
            &spacer(),
            &right,
        ],
        12.0,
    );
    add(&head);
    let sentence = para(&d.app.ranked.summary, Style::Body, 640.0);
    add(&sentence);
    if !d.app.findings.is_empty() {
        add(&findings(&d.app.findings));
    }
    add(&figures(d));
    if let Some(g) = history("CPU over time", &d.points, 0, 90.0) {
        add(&boxed(&g));
    }
    if d.source == Source::Recorded {
        if let Some(t) = by_state(&d.app.ranked.rows) {
            title("By State");
            add(&t);
        }
        if let Some(b) = &d.app.comparison {
            title("This Build and the One Before");
            match builds(b) {
                Some(t) => add(&t),
                None => add(&para(
                    "There is not enough recorded of both to compare them.",
                    Style::Small,
                    TEXT,
                )),
            }
        }
        if !d.runs.is_empty() {
            title("Opened Lately");
            add(&runs(&d.runs));
        }
        if !d.hot.is_empty() {
            title("While the Mac Was Hot");
            let v: Vec<_> = d
                .hot
                .iter()
                .rev()
                .take(5)
                .map(|h| row(&[&para(&hot_line(h), Style::Small, 640.0), &spacer()], 0.0))
                .collect();
            add(&cards::grouped(&v));
        }
    }
    let note = para(
        &format!(
            "CPU is a share of one core, as in Activity Monitor; this Mac has {}. A peak is the highest use over a second or two. States happened at the same time and need not be the cause. Energy is that of the processor alone, so the share of the battery is an estimate.",
            fsutil::count(d.cores, "core")
        ),
        Style::Small,
        640.0,
    );
    c.setCustomSpacing_afterView(
        20.0,
        &c.arrangedSubviews().lastObject().unwrap_or(retain(&*head)),
    );
    add(&note);

    let scroll = scrolling(&c);
    let view = NSView::new(mtm());
    fill(&scroll, &view, [0.0; 4]);
    view
}

/// Space that recorded usage takes, for Settings.
pub fn space_used() -> String {
    human(crate::usage::store::storage_bytes(&env()))
}
