//! What the panels and the Overview page say, as groups of rows. Nothing here draws: `board` shows
//! every group in the same way, so a reading looks alike wherever it stands.
use super::cards::Kind;
use crate::disk::Volume;
use crate::fsutil::{human, human_mem};
use crate::monitor::{self, Drive, Shared, Snap};
use crate::settings::Layout;
use crate::sys::host::Pressure;
use std::path::PathBuf;

/// Every kind of reading has one colour. Orange is none of them: it means a warning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hue {
    Cpu,
    Gpu,
    Memory,
    Battery,
    Power,
    Storage,
    /// What comes in, and what goes out.
    In,
    Out,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Good,
    Warn,
    Bad,
}

/// By what the apps are put in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum By {
    Cpu,
    Memory,
    Gpu,
    Power,
    Net,
}

impl By {
    pub fn wants(self) -> u32 {
        monitor::PROCS
            | match self {
                By::Cpu | By::Memory => 0,
                By::Gpu => monitor::APPS_GPU,
                By::Net => monitor::APPS_NET,
                By::Power => monitor::APPS_WATTS | monitor::SENSORS,
            }
    }
}

/// The scale of a graph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scale {
    Percent,
    /// The same, but it ends sooner while little is used. For a graph that says how high it goes.
    Share,
    Degrees,
    Watts,
    /// Bytes per second.
    Rate,
}

/// The next round figure at or above `v`: 1, 2 or 5 times a power of ten.
fn round_up(v: f64) -> f64 {
    let p = 10f64.powf(v.log10().floor());
    [1.0, 2.0, 5.0, 10.0]
        .into_iter()
        .map(|k| k * p)
        .find(|t| *t >= v * 0.999)
        .unwrap_or(v)
}

impl Scale {
    /// The top of the scale for a highest value, and how it is written.
    pub fn top(self, peak: f64) -> (f64, String) {
        let peak = if peak.is_finite() { peak } else { 0.0 };
        match self {
            Scale::Percent => (100.0, "100%".into()),
            Scale::Share => {
                // Some room above the line.
                let t = [25.0, 50.0].into_iter().find(|t| peak * 1.1 < *t);
                let t = t.unwrap_or(100.0);
                (t, format!("{t:.0}%"))
            }
            Scale::Degrees => {
                let t = if peak > 100.0 { 120.0 } else { 100.0 };
                (t, format!("{t:.0} °C"))
            }
            Scale::Watts => {
                let t = round_up(peak.max(5.0));
                (t, format!("{t:.0} W"))
            }
            Scale::Rate => {
                let t = round_up(peak.max(100_000.0));
                (t, rate(t as u64).replace(".0 ", " "))
            }
        }
    }
    pub fn say(self, v: f64) -> String {
        match self {
            Scale::Percent | Scale::Share => format!("{v:.0}%"),
            Scale::Degrees => format!("{v:.0} °C"),
            Scale::Watts => format!("{v:.1} W"),
            Scale::Rate => rate(v as u64),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plot {
    pub lines: Vec<(Hue, Vec<(i64, f32)>)>,
    pub scale: Scale,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Shape {
    #[default]
    Line,
    /// The figure a panel is about.
    Big,
    /// Belongs to the row above.
    Small,
    /// Two of these share one line.
    Half,
    /// The same with name and figure in one line. Its cells are bars alone.
    Pair,
    /// The bar has a line of its own, because the name is long.
    Wide,
    /// Name, chart and figure in one line, in columns that all such rows share.
    Strip,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Does {
    #[default]
    Nothing,
    /// Unfolds a list of names and what is known about each.
    List(Vec<(String, String)>),
    /// Turns the panel to something else.
    Go(Kind),
    /// Shows this disk below.
    Pick(PathBuf),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub id: String,
    pub shape: Shape,
    pub name: String,
    /// The name comes from somewhere else and is not translated.
    pub own_name: bool,
    /// Explains the figure.
    pub note: String,
    pub value: String,
    /// The state in a word.
    pub word: Option<(Tone, String)>,
    pub bar: Option<f64>,
    /// The bar warns.
    pub warn: bool,
    pub hue: Option<Hue>,
    pub does: Does,
    /// The disk that is shown below.
    pub picked: bool,
    /// A volume that can be ejected.
    pub eject: Option<PathBuf>,
    /// The single readings behind the figure, such as every core or every sensor.
    pub cells: Vec<Cell>,
    /// The cells show their bars and no figures.
    pub bare: bool,
    pub plot: Option<Plot>,
}

/// One of many like it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cell {
    /// As macOS names it, or its number. Not translated.
    pub name: String,
    pub value: String,
    /// How far its bar goes, if it has one.
    pub part: Option<f64>,
    /// The highest of its kind.
    pub top: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub id: &'static str,
    /// Its name in the list where groups are put in order.
    pub name: &'static str,
    /// Also stands above it. A single row says it all by itself.
    pub titled: bool,
    pub rows: Vec<Row>,
    /// Always lists the apps that use the most.
    pub apps: Option<By>,
}

fn block(id: &'static str, name: &'static str, titled: bool, rows: Vec<Row>) -> Block {
    Block {
        id,
        name,
        titled,
        rows,
        apps: None,
    }
}

fn row(id: &str, name: &str, value: String) -> Row {
    Row {
        id: id.into(),
        name: name.into(),
        value,
        ..Default::default()
    }
}

fn small(id: &str, name: &str, value: String) -> Row {
    Row {
        shape: Shape::Small,
        ..row(id, name, value)
    }
}

/// A figure that is not known yet.
const SOON: &str = "–";

/// A reading in words. None hides it: it was asked for, and this Mac does not have it.
fn read<T>(s: &Snap, bit: u32, v: Option<T>, say: impl FnOnce(T) -> String) -> Option<String> {
    match v {
        Some(v) => Some(say(v)),
        None => (s.asked & bit == 0).then(|| SOON.into()),
    }
}

/// "1.4 MB/s". Never in bytes: that needs more room and changes with every reading.
pub fn rate(b: u64) -> String {
    if b < 1000 {
        return format!("{:.1} KB/s", b as f64 / 1000.0);
    }
    format!("{}/s", human(b))
}

fn degrees(t: f64) -> String {
    format!("{t:.0} °C")
}

fn watts(w: f64) -> String {
    format!("{w:.1} W")
}

/// Every sensor of the parts of the Mac with these names. No names: of all parts.
fn sensors_of(s: &Snap, names: &[&str]) -> Vec<Row> {
    crate::sys::hid::parts(&s.temperatures.all)
        .into_iter()
        .filter(|p| names.is_empty() || names.contains(&p.0))
        .map(|(name, v)| {
            let on = || v.iter().filter_map(|x| x.1);
            let (low, high) = (on().reduce(f64::min), on().reduce(f64::max));
            let value = match (low, high) {
                (Some(a), Some(b)) if a.round() < b.round() => {
                    format!("{:.0} to {:.0} °C", a.round(), b.round())
                }
                (Some(a), _) => degrees(a),
                _ => ASLEEP.into(),
            };
            let mut cells: Vec<Cell> = v
                .iter()
                .map(|(n, t)| Cell {
                    name: n.clone(),
                    value: t.map_or_else(|| SOON.into(), |t| format!("{t:.0}°")),
                    part: None,
                    top: t.is_some() && *t == high,
                })
                .collect();
            // One mark is enough when several are the same.
            let mut marked = false;
            for c in cells.iter_mut().filter(|c| c.top) {
                c.top = !std::mem::replace(&mut marked, true);
            }
            // Beside the cores themselves, their sensors could be taken for them.
            let label = match name {
                "Efficiency cores" | "Performance cores" | "CPU" if v.len() > 1 => {
                    format!("{name}, {} sensors", v.len())
                }
                _ => name.to_owned(),
            };
            Row {
                // The figure itself says it all of one sensor, or when all sleep.
                cells: if v.len() > 1 && high.is_some() {
                    cells
                } else {
                    vec![]
                },
                ..small(&format!("sensors {name}"), &label, value)
            }
        })
        .collect()
}

fn plot(d: &Shared, scale: Scale, lines: &[(Hue, &str)]) -> Option<Plot> {
    Some(Plot {
        lines: lines.iter().map(|(h, k)| (*h, d.series(k))).collect(),
        scale,
    })
}

/// Where someone looks at it, and what they chose.
#[derive(Clone, Debug, Default)]
pub struct See {
    /// In a panel, which says everything. A card says what matters most.
    pub panel: bool,
    /// The disk whose activity is shown.
    pub disk: Option<PathBuf>,
}

/// What a panel or card needs to have measured.
pub fn wants(k: Option<Kind>, panel: bool) -> u32 {
    use monitor::*;
    match k {
        None => MAC | PROCS,
        Some(Kind::Cpu) if panel => SENSORS | PROCS,
        Some(Kind::Cpu) => 0,
        Some(Kind::Memory) if panel => PROCS,
        Some(Kind::Memory) => 0,
        Some(Kind::Gpu) if panel => GPU | SENSORS | By::Gpu.wants(),
        Some(Kind::Gpu) => GPU | SENSORS,
        Some(Kind::Disk) if panel => DISKS | SMART,
        Some(Kind::Disk) => DISKS,
        Some(Kind::Network) if panel => By::Net.wants(),
        Some(Kind::Network) => 0,
        Some(Kind::Sensors) => SENSORS,
        Some(Kind::Battery) if panel => BATTERY | SENSORS | DEVICES,
        Some(Kind::Battery) => BATTERY | SENSORS,
        Some(Kind::Mac) => DEVICES,
    }
}

/// The groups of a page about one kind. The first one leads.
pub fn sections(k: Kind) -> &'static [&'static str] {
    match k {
        Kind::Cpu => &["use", "cores", "heat", "apps", "more"],
        Kind::Gpu => &["use", "heat", "apps", "more"],
        Kind::Memory => &["use", "parts", "apps"],
        Kind::Disk => &["activity", "disks", "more"],
        Kind::Network => &["now", "apps", "total", "links"],
        Kind::Sensors => &["cpu", "gpu", "every", "battery", "fans"],
        Kind::Battery => &[
            "whole",
            "battery",
            "energy",
            "flow",
            "health",
            "heat",
            "accessories",
        ],
        Kind::Mac => &["mac"],
    }
}

/// Every group there is to say, in the order Owl suggests. None: the whole Mac.
pub fn blocks(k: Option<Kind>, d: &Shared, see: &See) -> Vec<Block> {
    let mut v = match k {
        Some(k) if !see.panel => card(k, d),
        None => system(d),
        Some(Kind::Cpu) => cpu(d),
        Some(Kind::Gpu) => gpu(d),
        Some(Kind::Memory) => memory(d),
        Some(Kind::Disk) => disk(d, see),
        Some(Kind::Network) => network(d),
        Some(Kind::Sensors) => sensors(d),
        Some(Kind::Battery) => power(d),
        Some(Kind::Mac) => mac(d),
    };
    if see.panel {
        for r in v.iter_mut().flat_map(|b| &mut b.rows) {
            // One large chart for what the panel is about. The others stand in line with it.
            if r.shape == Shape::Line && r.plot.is_some() {
                r.shape = Shape::Strip;
            }
        }
    }
    v.retain(|b| !b.rows.is_empty() || b.apps.is_some());
    v
}

/// What a card says: the figure it is about, its graph, and a line or two. A panel says the rest.
fn card(k: Kind, d: &Shared) -> Vec<Block> {
    /// Disks on a card.
    const DISKS: usize = 3;
    let s = &d.now;
    let big = |r: Row| Row {
        shape: Shape::Big,
        ..r
    };
    let pair = |r: Row| Row {
        shape: Shape::Pair,
        ..r
    };
    let of = |id, rows| block(id, k.title(), false, rows);
    match k {
        Kind::Cpu => vec![
            of("use", vec![big(cpu_row(d))]),
            of("cores", if s.cpu_ok { bars(s) } else { vec![] }),
        ],
        Kind::Gpu => vec![
            of("use", gpu_row(d).map(big).into_iter().collect()),
            of(
                "more",
                (gpu_memory(s).into_iter().chain(gpu_power(s)))
                    .map(pair)
                    .collect(),
            ),
        ],
        Kind::Memory => {
            let m = &s.memory;
            let part = |id, name, v: u64| {
                pair(Row {
                    bar: Some(v as f64 / m.total.max(1) as f64),
                    hue: Some(Hue::Memory),
                    ..row(id, name, human_mem(v))
                })
            };
            let mut v = memory(d);
            v.truncate(1);
            if s.memory_ok {
                v[0].rows[0].note = format!("{} of {}", human_mem(m.used), human_mem(m.total));
                v.push(of(
                    "parts",
                    vec![
                        part("app", "App memory", m.app),
                        part("cached", "Cached files", m.cached),
                    ],
                ));
            }
            v
        }
        Kind::Disk => {
            let mut v = disk(d, &See::default());
            v.truncate(2);
            v[0].rows.truncate(DISKS);
            for r in &mut v[0].rows {
                (r.does, r.picked, r.eject) = (Does::Nothing, false, None);
            }
            v[1].rows.iter_mut().for_each(|r| r.shape = Shape::Pair);
            // The only one needs no name.
            if let [r] = &mut v[0].rows[..]
                && let Some(b) = r.bar
            {
                let all = s.volumes[0].total;
                r.shape = Shape::Big;
                r.note = format!("{} of {}", r.value, human(all));
                r.value = format!("{:.0}%", b * 100.0);
            }
            v
        }
        Kind::Network => {
            let total = network(d).into_iter().flat_map(|b| b.rows);
            vec![
                of("now", vec![big(net_row(d))]),
                of("total", total.filter(|r| r.id == "boot").collect()),
            ]
        }
        Kind::Sensors => {
            let (cpu, gpu) = heat_rows(d);
            let first = cpu.map(|r| {
                big(Row {
                    note: "CPU".into(),
                    plot: plot(d, Scale::Degrees, &[(Hue::Cpu, "temperature")]),
                    ..r
                })
            });
            let still = s.fans.iter().all(|f| f.rpm < 1.0);
            let fan = (!s.fans.is_empty()).then(|| {
                let v = if still { STILL.into() } else { fan_note(s) };
                row("fans", "Fan", v)
            });
            let battery = battery_heat(s).map(|v| row("heat battery", "Battery", v));
            // Two beside each other. The panel has all of them.
            let others = [gpu, fan, battery].into_iter().flatten().take(2);
            vec![
                of("heat", first.into_iter().collect()),
                of("others", others.map(pair).collect()),
            ]
        }
        Kind::Battery => vec![
            of("whole", whole(d).map(big).into_iter().collect()),
            of(
                "battery",
                battery_row(d)
                    .map(|r| Row {
                        shape: Shape::Wide,
                        plot: None,
                        ..r
                    })
                    .into_iter()
                    .collect(),
            ),
        ],
        Kind::Mac => {
            let on = if s.uptime > 0 {
                format!("On for {}", monitor::duration(s.uptime))
            } else {
                String::new()
            };
            let mut v = mac(d).remove(0).rows;
            let count = v.len();
            if count > DEVICES {
                v.truncate(DEVICES - 1);
                v.push(row("devices", "Connected devices", count.to_string()));
            } else if count == 0 {
                v = devices(s);
            }
            v.insert(
                0,
                big(Row {
                    note: on,
                    ..row("on", "On for", String::new())
                }),
            );
            vec![of("mac", v)]
        }
    }
}

fn busy(p: f64) -> &'static str {
    if p < 30.0 {
        "Little to do"
    } else if p < 80.0 {
        "At work"
    } else {
        "Very busy"
    }
}

fn cpu_row(d: &Shared) -> Row {
    let s = &d.now;
    Row {
        bar: Some(if s.cpu_ok { s.cpu / 100.0 } else { 0.0 }),
        hue: Some(Hue::Cpu),
        plot: plot(d, Scale::Percent, &[(Hue::Cpu, "cpu")]),
        ..row(
            "cpu",
            "CPU",
            if s.cpu_ok {
                format!("{:.0}%", s.cpu)
            } else {
                SOON.into()
            },
        )
    }
}

fn gpu_row(d: &Shared) -> Option<Row> {
    let s = &d.now;
    Some(Row {
        bar: Some(s.gpu.unwrap_or(0.0) / 100.0),
        hue: Some(Hue::Gpu),
        plot: plot(d, Scale::Percent, &[(Hue::Gpu, "gpu")]),
        ..row(
            "gpu",
            "GPU",
            read(s, monitor::GPU, s.gpu, |g| format!("{g:.0}%"))?,
        )
    })
}

/// How short of memory macOS says it is.
pub fn pressure(p: Pressure) -> Option<(Tone, String)> {
    let (t, w) = match p {
        Pressure::Normal => (Tone::Good, "Normal"),
        Pressure::Warning => (Tone::Warn, "High"),
        Pressure::Critical => (Tone::Bad, "Critical"),
        Pressure::Unknown => return None,
    };
    Some((t, w.into()))
}

/// macOS switches the graphics chip and its sensors off while there is nothing to draw.
fn gpu_asleep(s: &Snap) -> bool {
    let t = &s.temperatures;
    t.gpu.is_none() && t.all.iter().any(|(n, _)| n.starts_with("GPU"))
}

const ASLEEP: &str = "Asleep";
const STILL: &str = "Standing still";
const HEAT: u32 = monitor::SENSORS;

fn heat_rows(d: &Shared) -> (Option<Row>, Option<Row>) {
    let t = &d.now.temperatures;
    let cpu = read(&d.now, HEAT, t.cpu, degrees).map(|v| Row {
        hue: Some(Hue::Cpu),
        note: t
            .cpu_max
            .map(|m| format!("Up to {}", degrees(m)))
            .unwrap_or_default(),
        ..row("heat cpu", "CPU", v)
    });
    let gpu = if gpu_asleep(&d.now) {
        Some(ASLEEP.to_owned())
    } else {
        read(&d.now, HEAT, t.gpu, degrees)
    }
    .map(|v| Row {
        hue: Some(Hue::Gpu),
        ..row("heat gpu", "GPU", v)
    });
    (cpu, gpu)
}

/// The cores in the short form of the panel about the whole Mac: a line and a bar for each.
fn bars(s: &Snap) -> Vec<Row> {
    let mut v = kinds(s);
    for (r, (k, n, _)) in v.iter_mut().zip(s.kinds()) {
        // Half a panel has no room for the word as well. The bars below are the cores.
        r.name = format!("{n} {k}");
        r.bare = true;
        if r.shape == Shape::Half {
            r.shape = Shape::Pair;
        }
    }
    v
}

/// Both ways at once: down is the figure, up stands beside it.
fn net_row(d: &Shared) -> Row {
    let s = &d.now;
    let (down, up) = if s.cpu_ok {
        (format!("↓ {}", rate(s.down)), format!("↑ {}", rate(s.up)))
    } else {
        (SOON.into(), String::new())
    };
    Row {
        note: up,
        plot: plot(d, Scale::Rate, &[(Hue::In, "down"), (Hue::Out, "up")]),
        ..row("network", "Network", down)
    }
}

/// How fast the fans turn, as said beside the temperature.
fn fan_note(s: &Snap) -> String {
    if s.fans.is_empty() {
        String::new()
    } else if s.fans.iter().all(|f| f.rpm < 1.0) {
        "Fan off".into()
    } else {
        let v: Vec<_> = s.fans.iter().map(|f| format!("{:.0}", f.rpm)).collect();
        format!("{} rpm", v.join(" and "))
    }
}

/// What is taken of a disk, as its bar shows it.
fn used(v: &Volume) -> u64 {
    v.total - v.available.min(v.total)
}

/// Every core, below the use of all cores of its kind.
fn kinds(s: &Snap) -> Vec<Row> {
    // Beside each other while they are few. More of them need the whole width.
    let shape = if s.kinds().iter().any(|k| k.1 > 8) {
        Shape::Line
    } else {
        Shape::Half
    };
    s.kinds()
        .into_iter()
        .map(|(k, n, p)| {
            let own = s.cores.iter().filter(|c| c.kind == k);
            Row {
                shape,
                cells: own
                    .enumerate()
                    .map(|(n, c)| Cell {
                        name: (n + 1).to_string(),
                        value: format!("{:.0}%", c.percent),
                        part: Some(c.percent / 100.0),
                        top: false,
                    })
                    .collect(),
                ..row(
                    &format!("kind {k}"),
                    &format!("{n} {k} cores"),
                    format!("{p:.0}%"),
                )
            }
        })
        .collect()
}

/// Everything that changes from moment to moment on one time axis, then what there is in stock.
fn system(d: &Shared) -> Vec<Block> {
    let s = &d.now;
    let strip = |r: Row, k: Kind| Row {
        shape: Shape::Strip,
        bar: None,
        does: Does::Go(k),
        ..r
    };
    let one = |r: Option<Row>| r.into_iter().collect::<Vec<_>>();
    let cpu = strip(cpu_row(d), Kind::Cpu);
    let gpu = gpu_row(d).map(|r| strip(r, Kind::Gpu));
    let m = &s.memory;
    let memory = Row {
        // The headline says so, too, when memory is short.
        warn: matches!(m.pressure, Pressure::Warning | Pressure::Critical),
        plot: plot(d, Scale::Percent, &[(Hue::Memory, "memory")]),
        ..strip(
            row(
                "memory",
                "Memory",
                if s.memory_ok {
                    format!("{:.0}%", s.mem_percent())
                } else {
                    SOON.into()
                },
            ),
            Kind::Memory,
        )
    };
    let heat = heat_rows(d).0.map(|r| Row {
        name: "Temperature".into(),
        note: fan_note(s),
        plot: plot(d, Scale::Degrees, &[(Hue::Cpu, "temperature")]),
        ..strip(r, Kind::Sensors)
    });
    let net = strip(net_row(d), Kind::Network);
    let watts = read(s, HEAT, s.system_watts, watts).map(|v| Row {
        plot: plot(d, Scale::Watts, &[(Hue::Power, "power")]),
        ..strip(row("whole", "Power", v), Kind::Battery)
    });
    let half = |r: Row, k: Kind| Row {
        shape: Shape::Pair,
        plot: None,
        does: Does::Go(k),
        ..r
    };
    let mut stock = vec![];
    match s.disk().filter(|v| v.total > 0) {
        Some(v) => stock.push(half(
            Row {
                name: "Disk".into(),
                value: human(used(v)),
                note: format!("of {}", human(v.total)),
                ..storage(v)
            },
            Kind::Disk,
        )),
        None if s.asked & monitor::DISKS == 0 => {
            stock.push(half(row("storage", "Disk", SOON.into()), Kind::Disk));
        }
        None => {}
    }
    let mut stock_name = "Storage";
    if let Some(b) = battery_row(d) {
        stock_name = "Storage and Battery";
        let short = match &s.battery {
            Some(b) if !b.charging && b.plugged => "Plugged in".into(),
            _ => b.note.clone(),
        };
        stock.push(half(Row { note: short, ..b }, Kind::Battery));
    }
    vec![
        block("cpu", "CPU", false, vec![cpu]),
        block("gpu", "GPU", false, one(gpu)),
        block("memory", "Memory", false, vec![memory]),
        block("heat", "Temperature", false, one(heat)),
        // Between two rows that have a second figure.
        block("power", "Power", false, one(watts)),
        block("network", "Network", false, vec![net]),
        block(
            "cores",
            "Cores",
            false,
            if s.cpu_ok { bars(s) } else { vec![] },
        ),
        block("stock", stock_name, false, stock),
        Block {
            apps: Some(By::Cpu),
            ..block("apps", "Using the most", true, vec![])
        },
        // The fans and how long the Mac is on are said above.
        block("mac", "Connected devices", false, devices(s)),
    ]
}

/// The startup disk in one row.
fn storage(v: &Volume) -> Row {
    Row {
        bar: Some(1.0 - v.available.min(v.total) as f64 / v.total as f64),
        warn: v.available < 10_000_000_000,
        hue: Some(Hue::Storage),
        ..row("storage", "Storage", format!("{} free", human(v.available)))
    }
}

fn devices(s: &Snap) -> Vec<Row> {
    let list = connected(s);
    if !list.is_empty() {
        vec![Row {
            does: Does::List(list.clone()),
            ..row("devices", "Connected devices", list.len().to_string())
        }]
    } else if s.asked & monitor::DEVICES == 0 || !s.devices_ok {
        vec![row("devices", "Connected devices", SOON.into())]
    } else {
        vec![]
    }
}

/// Devices on a card.
const DEVICES: usize = 3;

pub fn more_devices(s: &Snap) -> bool {
    connected(s).len() > DEVICES
}

/// Every device that is connected.
fn mac(d: &Shared) -> Vec<Block> {
    let rows = connected(&d.now)
        .into_iter()
        .enumerate()
        .map(|(n, (name, about))| Row {
            own_name: true,
            ..row(&format!("device {n}"), &name, about)
        })
        .collect();
    vec![block("mac", "Connected devices", true, rows)]
}

/// Every device with how it is connected, or how much charge it has left.
fn connected(s: &Snap) -> Vec<(String, String)> {
    s.bluetooth
        .iter()
        .map(|b| {
            let c = charge(b);
            (
                b.name.clone(),
                if c.is_empty() { "Bluetooth".into() } else { c },
            )
        })
        .chain(s.usb.iter().map(|n| (n.clone(), "USB".into())))
        .collect()
}

/// "80%", or "Left 80%  Right 75%".
pub fn charge(b: &crate::sys::bluetooth::Device) -> String {
    b.levels
        .iter()
        .map(|(k, p)| {
            if k == "Battery" {
                format!("{p}%")
            } else {
                format!("{k} {p}%")
            }
        })
        .collect::<Vec<_>>()
        .join("  ")
}

fn cpu(d: &Shared) -> Vec<Block> {
    let s = &d.now;
    let first = cpu_row(d);
    let mut cores: Vec<Row> = vec![];
    if !s.cores.is_empty() {
        cores.extend(kinds(s));
    }
    let mut more = vec![];
    if s.cpu_ok {
        let l = s.load.map(|l| format!("{l:.2}")).join("  ");
        more.push(row("load", "Load, 1, 5 and 15 min", l));
    }
    let taken = s.watts.as_ref().and_then(|w| w.cpu);
    more.extend(taken.map(|w| row("cpu power", "Power", watts(w))));
    let heat = heat_rows(d).0.map(|r| Row {
        name: "Temperature".into(),
        // Every sensor follows. This is what they come to together.
        note: "Average".into(),
        plot: plot(d, Scale::Degrees, &[(Hue::Cpu, "temperature")]),
        ..r
    });
    vec![
        block(
            "use",
            "Usage",
            false,
            vec![Row {
                shape: Shape::Big,
                // The panel or card is named after the reading. The headline says what it means.
                name: if s.cpu_ok {
                    busy(s.cpu).into()
                } else {
                    first.name.clone()
                },
                does: Does::Nothing,
                ..first
            }],
        ),
        block("cores", "Cores", false, cores),
        block(
            "heat",
            "Temperature",
            false,
            heat.into_iter()
                .chain(sensors_of(
                    s,
                    &["Efficiency cores", "Performance cores", "CPU"],
                ))
                .collect(),
        ),
        block("more", "Load and Power", false, more),
        Block {
            apps: Some(By::Cpu),
            ..block("apps", "Using the most", true, vec![])
        },
    ]
}

fn gpu_memory(s: &Snap) -> Option<Row> {
    read(s, monitor::GPU, s.gpu_memory, human_mem).map(|v| row("gpu memory", "Memory in use", v))
}

fn gpu_power(s: &Snap) -> Option<Row> {
    part_power(s, |w| w.gpu).map(|v| row("gpu power", "Power", v))
}

/// The first of two readings has nothing to compare with.
fn part_power(s: &Snap, f: fn(&crate::sys::power::Watts) -> f64) -> Option<String> {
    s.watts
        .as_ref()
        .map(|w| watts(f(w)))
        .or_else(|| (s.asked & HEAT == 0 || s.watts_soon).then(|| SOON.into()))
}

fn gpu(d: &Shared) -> Vec<Block> {
    let s = &d.now;
    let Some(first) = gpu_row(d) else {
        return vec![];
    };
    let mut more = vec![];
    more.extend(gpu_memory(s));
    more.extend(gpu_power(s));
    more.extend(part_power(s, |w| w.ane).map(|v| row("ane power", "Neural Engine power", v)));
    let heat = heat_rows(d).1.map(|r| Row {
        name: "Temperature".into(),
        plot: plot(d, Scale::Degrees, &[(Hue::Gpu, "heat_gpu")]),
        ..r
    });
    vec![
        block(
            "use",
            "Usage",
            false,
            vec![Row {
                shape: Shape::Big,
                name: s.gpu.map_or_else(|| first.name.clone(), |g| busy(g).into()),
                does: Does::Nothing,
                ..first
            }],
        ),
        block(
            "heat",
            "Temperature",
            false,
            heat.into_iter()
                .chain(sensors_of(s, &["GPU", "Neural Engine"]))
                .collect(),
        ),
        block("more", "Memory and Power", false, more),
        Block {
            apps: Some(By::Gpu),
            ..block("apps", "Using the most", true, vec![])
        },
    ]
}

fn memory(d: &Shared) -> Vec<Block> {
    let s = &d.now;
    let m = &s.memory;
    let first = Row {
        shape: Shape::Big,
        bar: Some(if s.memory_ok {
            s.mem_percent() / 100.0
        } else {
            0.0
        }),
        warn: matches!(m.pressure, Pressure::Warning | Pressure::Critical),
        hue: Some(Hue::Memory),
        plot: plot(d, Scale::Percent, &[(Hue::Memory, "memory")]),
        ..row(
            "memory",
            &if s.memory_ok {
                format!("{} of {}", human_mem(m.used), human_mem(m.total))
            } else {
                "Memory".into()
            },
            if s.memory_ok {
                format!("{:.0}%", s.mem_percent())
            } else {
                SOON.into()
            },
        )
    };
    let mut parts = vec![];
    if s.memory_ok {
        if let Some(w) = pressure(m.pressure) {
            parts.push(Row {
                word: Some(w),
                ..row("pressure", "Pressure", String::new())
            });
        }
        parts.extend([
            small("app", "App memory", human_mem(m.app)),
            small("wired", "Wired", human_mem(m.wired)),
            small("compressed", "Compressed", human_mem(m.compressed)),
            small("cached", "Cached files", human_mem(m.cached)),
            small("swap", "Swap used", human_mem(m.swap_used)),
        ]);
    }
    vec![
        block("use", "Usage", false, vec![first]),
        block("parts", "Pressure and Parts", false, parts),
        Block {
            apps: Some(By::Memory),
            ..block("apps", "Using the most", true, vec![])
        },
    ]
}

/// The volume that was chosen, or the startup disk.
fn picked<'a>(s: &'a Snap, see: &See) -> Option<&'a Volume> {
    see.disk
        .as_ref()
        .and_then(|p| s.volumes.iter().find(|v| v.path == *p))
        .or_else(|| s.disk())
}

fn disk(d: &Shared, see: &See) -> Vec<Block> {
    let s = &d.now;
    let now = picked(s, see);
    let many = s.volumes.len() > 1;
    let disks = s
        .volumes
        .iter()
        .map(|v| {
            let this = now.is_some_and(|n| n.path == v.path);
            Row {
                shape: Shape::Wide,
                own_name: true,
                note: if v.total > 0 {
                    let part = used(v) as f64 / v.total as f64 * 100.0;
                    format!("of {}  ·  {part:.0}%", human(v.total))
                } else {
                    String::new()
                },
                does: if many {
                    Does::Pick(v.path.clone())
                } else {
                    Does::Nothing
                },
                picked: many && this,
                eject: v.removable.then(|| v.path.clone()),
                value: human(used(v)),
                name: v.name.clone(),
                id: format!("disk {}", v.path.display()),
                ..storage(v)
            }
        })
        .collect::<Vec<_>>();
    let drive: Option<&Drive> =
        now.and_then(|n| s.drives.iter().find(|x| x.volumes.contains(&n.path)));
    // Without knowing which drive it is, the activity of all of them.
    let (read, write, lines) = match drive.filter(|_| many) {
        Some(x) => (
            x.read,
            x.write,
            [format!("read {}", x.id), format!("write {}", x.id)],
        ),
        None => (s.disk_read, s.disk_write, ["read".into(), "write".into()]),
    };
    let half = |id: &str, name: &str, hue, v| Row {
        shape: Shape::Half,
        hue: Some(hue),
        ..row(id, name, if s.disk_io_ok { rate(v) } else { SOON.into() })
    };
    let activity = vec![
        half("read", "Reading", Hue::In, read),
        Row {
            plot: plot(
                d,
                Scale::Rate,
                &[(Hue::In, &lines[0]), (Hue::Out, &lines[1])],
            ),
            ..half("write", "Writing", Hue::Out, write)
        },
    ];
    let mut more = vec![];
    more.extend(now.map(|v| row("free", "Free", human(v.available))));
    if let Some(v) = now.filter(|v| v.purgeable() > 0) {
        more.push(Row {
            note: "macOS removes it when room is needed".into(),
            ..row("purgeable", "Purgeable", human(v.purgeable()))
        });
    }
    if let Some(ok) = drive.and_then(|x| x.healthy) {
        more.push(Row {
            note: "What the disk says about itself".into(),
            word: Some(if ok {
                (Tone::Good, "In order".into())
            } else {
                (Tone::Bad, "Failing".into())
            }),
            ..row("smart", "Condition", String::new())
        });
    }
    vec![
        block("disks", "Disks", false, disks),
        block("activity", "Activity", false, activity),
        block("more", "Condition", false, more),
    ]
}

fn network(d: &Shared) -> Vec<Block> {
    let s = &d.now;
    let half = |id: &str, name: &str, hue, v| Row {
        shape: Shape::Half,
        hue: Some(hue),
        // A rate needs two readings, as the use of the processor does.
        ..row(id, name, if s.cpu_ok { rate(v) } else { SOON.into() })
    };
    let both = |a: u64, b: u64| format!("↓ {}   ↑ {}", human(a), human(b));
    // Tunnels and bridges carry the same bytes again, as in the total.
    let real = || {
        s.net
            .iter()
            .filter(|n| n.name.starts_with("en") || n.name.starts_with("pdp_ip"))
    };
    let sum = |f: fn(&monitor::Net) -> u64| real().map(f).sum::<u64>();
    let mut total = vec![];
    if real().next().is_some() {
        total = vec![
            row(
                "here",
                "Since Owl opened",
                both(sum(|n| n.received_here), sum(|n| n.sent_here)),
            ),
            row(
                "boot",
                "Since the Mac started",
                both(sum(|n| n.received), sum(|n| n.sent)),
            ),
        ];
    }
    let links = s
        .net
        .iter()
        .filter_map(|n| {
            let at = n.address.clone()?;
            // The long kind of address needs a line of its own.
            let (value, note) = if at.contains(':') {
                (String::new(), at)
            } else {
                (at, String::new())
            };
            Some(Row {
                own_name: true,
                note,
                ..row(
                    &format!("link {}", n.name),
                    &format!("{} ({})", n.label, n.name),
                    value,
                )
            })
        })
        .collect();
    vec![
        block(
            "now",
            "Activity",
            false,
            vec![
                half("down", "Download", Hue::In, s.down),
                Row {
                    plot: plot(d, Scale::Rate, &[(Hue::In, "down"), (Hue::Out, "up")]),
                    ..half("up", "Upload", Hue::Out, s.up)
                },
            ],
        ),
        Block {
            apps: Some(By::Net),
            ..block("apps", "Using the most", true, vec![])
        },
        block("total", "Total", false, total),
        block("links", "Addresses", false, links),
    ]
}

fn sensors(d: &Shared) -> Vec<Block> {
    let s = &d.now;
    let (cpu, gpu) = heat_rows(d);
    let one = |r: Option<Row>, hue, key| {
        r.map(|r| Row {
            plot: plot(d, Scale::Degrees, &[(hue, key)]),
            ..r
        })
        .into_iter()
        .collect()
    };
    let battery = battery_heat(s).map(|v| row("heat battery", "Battery", v));
    let storage =
        read(s, HEAT, s.temperatures.storage, degrees).map(|v| row("heat storage", "Storage", v));
    let fans = fans(s);
    let single = |r: Option<Row>| r.into_iter().collect::<Vec<_>>();
    let mut every = sensors_of(s, &[]);
    if every.is_empty() {
        every = single(storage);
    }
    vec![
        block("cpu", "CPU", false, one(cpu, Hue::Cpu, "temperature")),
        block("gpu", "GPU", false, one(gpu, Hue::Gpu, "heat_gpu")),
        block(
            "battery",
            "Battery",
            false,
            one(battery, Hue::Battery, "heat_battery"),
        ),
        block("fans", "Fans", false, fans),
        block("every", "Every Sensor", true, every),
    ]
}

/// Whether the fans turn, how fast, and where that is between their slowest and fastest.
fn fans(s: &Snap) -> Vec<Row> {
    let one = s.fans.len() == 1;
    s.fans
        .iter()
        .enumerate()
        .map(|(n, f)| {
            let room = f.max - f.min;
            let part = (room > 0.0).then(|| ((f.rpm - f.min) / room).clamp(0.0, 1.0));
            let still = f.rpm < 1.0;
            let note = match part {
                _ if still => STILL.into(),
                Some(p) if p < 0.02 => format!("At its slowest, fastest is {:.0} rpm", f.max),
                Some(p) if p > 0.98 => "At its fastest".into(),
                Some(p) => format!(
                    "At {:.0}% between {:.0} and {:.0} rpm",
                    p * 100.0,
                    f.min,
                    f.max
                ),
                None => "Turning".into(),
            };
            let name = if one {
                "Fan".to_owned()
            } else {
                format!("Fan {}", n + 1)
            };
            Row {
                bar: part,
                hue: Some(Hue::Power),
                note,
                ..row(&format!("fan {n}"), &name, format!("{:.0} rpm", f.rpm))
            }
        })
        .collect()
}

fn battery_heat(s: &Snap) -> Option<String> {
    let t = s
        .temperatures
        .battery
        .or(s.battery.as_ref().and_then(|b| b.celsius));
    read(s, HEAT, t, degrees)
}

fn battery_row(d: &Shared) -> Option<Row> {
    let s = &d.now;
    let Some(b) = &s.battery else {
        return (s.asked & monitor::BATTERY == 0).then(|| row("battery", "Battery", SOON.into()));
    };
    let time = |m: Option<i64>| {
        m.map(|m| match m {
            0..60 => format!("{m} min"),
            _ => format!("{}:{:02}", m / 60, m % 60),
        })
    };
    let note = match (
        b.charging,
        b.plugged,
        time(b.minutes_to_full),
        time(b.minutes_left),
    ) {
        (true, _, Some(t), _) => format!("Full in {t}"),
        (true, _, None, _) => "Charging".into(),
        (_, true, _, _) => "On power adapter".into(),
        (_, _, _, Some(t)) => format!("{t} left"),
        _ => "On battery".into(),
    };
    Some(Row {
        note,
        bar: Some(b.percent as f64 / 100.0),
        warn: low(s),
        hue: Some(Hue::Battery),
        plot: plot(d, Scale::Percent, &[(Hue::Battery, "battery")]),
        ..row("battery", "Battery", format!("{}%", b.percent))
    })
}

/// So little charge that it is time to plug in.
pub fn low(s: &Snap) -> bool {
    s.battery
        .as_ref()
        .is_some_and(|b| b.percent <= 15 && !b.plugged)
}

/// What the whole Mac takes.
fn whole(d: &Shared) -> Option<Row> {
    read(&d.now, HEAT, d.now.system_watts, watts).map(|v| Row {
        plot: plot(d, Scale::Watts, &[(Hue::Power, "power")]),
        ..row("whole", "Whole Mac", v)
    })
}

fn power(d: &Shared) -> Vec<Block> {
    let s = &d.now;
    let heat = s
        .battery
        .as_ref()
        .and_then(|_| battery_heat(s))
        .map(|v| Row {
            cells: sensors_of(s, &["Battery"])
                .into_iter()
                .flat_map(|r| r.cells)
                .collect(),
            ..small("heat battery", "Battery temperature", v)
        });
    let mut flow = vec![];
    let mut health = vec![];
    if let Some(b) = &s.battery {
        if b.plugged {
            flow.push(Row {
                note: b
                    .adapter_watts
                    .map(|w| format!("{w} W at most"))
                    .unwrap_or_default(),
                ..row(
                    "adapter",
                    "Adapter",
                    b.adapter_now.map_or_else(|| "Connected".into(), watts),
                )
            });
        }
        if let Some(w) = b.watts {
            flow.push(Row {
                note: if b.charging {
                    "Charging"
                } else if w < -0.05 {
                    "Giving power to the Mac"
                } else {
                    "Not charging"
                }
                .into(),
                ..row("current", "Battery", watts(w.abs()))
            });
        }
        if b.health.is_some() || b.cycles.is_some() {
            health.push(Row {
                note: b
                    .cycles
                    .map(|c| crate::fsutil::count(c.max(0) as usize, "cycle"))
                    .unwrap_or_default(),
                ..row(
                    "health",
                    "Battery Health",
                    b.health.map_or_else(|| SOON.into(), |h| format!("{h}%")),
                )
            });
        }
    }
    let accessories = s
        .bluetooth
        .iter()
        .filter(|b| !b.levels.is_empty())
        .map(|b| Row {
            own_name: true,
            ..row(&format!("device {} {}", b.kind, b.name), &b.name, charge(b))
        })
        .collect();
    vec![
        block(
            "battery",
            "Battery",
            false,
            battery_row(d)
                .map(|b| match b.note.is_empty() {
                    true => b,
                    false => Row {
                        shape: Shape::Big,
                        name: b.note.clone(),
                        note: String::new(),
                        ..b
                    },
                })
                .into_iter()
                .collect(),
        ),
        block("whole", "Whole Mac", false, whole(d).into_iter().collect()),
        block("flow", "Adapter and Charging", false, flow),
        block("heat", "Temperature", false, heat.into_iter().collect()),
        block("health", "Battery Health", false, health),
        Block {
            apps: Some(By::Power),
            ..block("energy", "Using the most", true, vec![])
        },
        block("accessories", "Accessories", true, accessories),
    ]
}

// ---- the user's order ----

/// The groups in the user's order, those that are hidden among them.
pub fn ordered(v: Vec<Block>, l: &Layout) -> Vec<Block> {
    // A group that is not named stands behind the one it follows by itself.
    let mut last = (-1, 0);
    let mut v: Vec<_> = v
        .into_iter()
        .enumerate()
        .map(|(n, b)| {
            last = match l.order.iter().position(|o| o == b.id) {
                Some(p) => (p as i64, 0),
                None => (last.0, n + 1),
            };
            (last, b)
        })
        .collect();
    v.sort_by_key(|x| x.0);
    v.into_iter().map(|x| x.1).collect()
}

/// The name of a panel in the settings.
pub fn key(k: Option<Kind>) -> &'static str {
    match k {
        None => "system",
        Some(Kind::Cpu) => "cpu",
        Some(Kind::Gpu) => "gpu",
        Some(Kind::Memory) => "memory",
        Some(Kind::Disk) => "disk",
        Some(Kind::Network) => "network",
        Some(Kind::Sensors) => "temperature",
        Some(Kind::Battery) => "power",
        Some(Kind::Mac) => "mac",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::battery::Battery;

    fn shared(now: Snap) -> Shared {
        Shared {
            now,
            ..Default::default()
        }
    }

    fn panel() -> See {
        See {
            panel: true,
            disk: None,
        }
    }

    #[test]
    fn many_cores_take_the_whole_width_and_none_is_left_out() {
        let with = |n: usize| {
            let core = |i| monitor::Core {
                kind: if i < 4 { "Efficiency" } else { "Performance" }.into(),
                percent: 10.0,
            };
            kinds(&Snap {
                cores: (0..n).map(core).collect(),
                ..Default::default()
            })
        };
        for (n, shape) in [(8, Shape::Half), (12, Shape::Half), (32, Shape::Line)] {
            let v = with(n);
            assert!(v.iter().all(|r| r.shape == shape), "{n}");
            assert_eq!(v.iter().map(|r| r.cells.len()).sum::<usize>(), n);
        }
    }

    #[test]
    fn the_whole_mac_is_said_in_short_and_keeps_every_core() {
        let core = |kind: &str| monitor::Core {
            kind: kind.into(),
            percent: 40.0,
        };
        let fan = |rpm| crate::sys::smc::Fan {
            rpm,
            min: 1200.0,
            max: 7200.0,
        };
        let mut s = Snap {
            cpu_ok: true,
            asked: u32::MAX,
            cores: ["Efficiency", "Efficiency", "Performance"]
                .map(core)
                .to_vec(),
            fans: vec![fan(2310.0)],
            ..Default::default()
        };
        s.temperatures.cpu = Some(54.0);
        s.battery = Some(Battery {
            percent: 83,
            charging: true,
            plugged: true,
            minutes_to_full: Some(161),
            ..Default::default()
        });
        let v = blocks(None, &shared(s.clone()), &panel());
        let cores: Vec<_> = (v.iter().flat_map(|b| &b.rows))
            .filter(|r| r.id.starts_with("kind "))
            .collect();
        assert_eq!(cores.iter().map(|r| r.cells.len()).sum::<usize>(), 3);
        assert!(cores.iter().all(|r| r.bare && r.shape == Shape::Pair));
        assert_eq!(cores[0].name, "2 Efficiency");
        let note = |id: &str| find(&v, id).unwrap().note.clone();
        assert_eq!(note("heat cpu"), "2310 rpm");
        assert_eq!(note("battery"), "Full in 2:41");
        assert_eq!(note("cpu"), "");

        s.fans = vec![fan(980.0), fan(0.0)];
        assert_eq!(fan_note(&s), "980 and 0 rpm");
        s.fans = vec![fan(0.0)];
        assert_eq!(fan_note(&s), "Fan off");
        s.fans.clear();
        assert_eq!(fan_note(&s), "");
        let disk = Volume {
            total: 494_000_000_000,
            available: 212_000_000_000,
            ..Default::default()
        };
        s.volumes = vec![disk];
        let v = blocks(Some(Kind::Disk), &shared(s), &panel());
        let r = &v[0].rows[0];
        assert_eq!(
            (r.value.as_str(), r.note.as_str()),
            ("282 GB", "of 494 GB  ·  57%")
        );
    }

    #[test]
    fn a_card_is_short_and_nothing_on_it_can_be_opened() {
        let mut s = Snap {
            cpu_ok: true,
            memory_ok: true,
            asked: u32::MAX,
            gpu: Some(20.0),
            system_watts: Some(9.0),
            uptime: 7200,
            ..Default::default()
        };
        s.temperatures.cpu = Some(54.0);
        s.temperatures.gpu = Some(44.0);
        s.memory.total = 16 << 30;
        s.memory.used = 11 << 30;
        s.usb = vec!["Desk Hub".into()];
        s.volumes = (0..9)
            .map(|n| Volume {
                path: format!("/Volumes/{n}").into(),
                removable: true,
                total: 10,
                ..Default::default()
            })
            .collect();
        let d = shared(s);
        for k in ALL.into_iter().flatten() {
            let v = blocks(Some(k), &d, &See::default());
            let rows: Vec<_> = v.iter().flat_map(|b| &b.rows).collect();
            assert!((1..=5).contains(&rows.len()), "{k:?} {}", rows.len());
            assert!(v.iter().all(|b| b.apps.is_none()), "{k:?}");
            for r in rows {
                assert_eq!(r.does, Does::Nothing, "{k:?} {}", r.id);
                assert!(r.eject.is_none(), "{k:?} {}", r.id);
            }
        }
        for k in ALL.into_iter().flatten() {
            for b in blocks(Some(k), &d, &panel()) {
                assert!(sections(k).contains(&b.id), "{k:?} {}", b.id);
            }
        }
        let v = blocks(Some(Kind::Battery), &d, &See::default());
        assert_eq!(v[0].rows[0].value, "9.0 W");
        let v = blocks(Some(Kind::Mac), &d, &panel());
        assert_eq!(v[0].rows[0].name, "Desk Hub");
    }

    #[test]
    fn sensors_are_not_taken_for_cores() {
        let mut s = Snap::default();
        s.temperatures.all = (0..7)
            .map(|n| (format!("pACC MTR Temp Sensor{n}"), 50.0))
            .collect();
        let v = sensors_of(&s, &[]);
        assert_eq!(v[0].name, "Performance cores, 7 sensors");
        assert_eq!(v[0].cells.len(), 7);
    }

    fn find<'a>(v: &'a [Block], id: &str) -> Option<&'a Row> {
        v.iter().flat_map(|b| &b.rows).find(|r| r.id == id)
    }

    const ALL: [Option<Kind>; 9] = [
        None,
        Some(Kind::Cpu),
        Some(Kind::Gpu),
        Some(Kind::Memory),
        Some(Kind::Disk),
        Some(Kind::Network),
        Some(Kind::Sensors),
        Some(Kind::Battery),
        Some(Kind::Mac),
    ];

    #[test]
    fn a_scale_ends_at_a_round_figure() {
        for (peak, top) in [(3.0, "5 W"), (7.6, "10 W"), (11.0, "20 W"), (21.0, "50 W")] {
            assert_eq!(Scale::Watts.top(peak).1, top);
        }
        for (peak, top) in [(3.0, 25.0), (31.0, 50.0), (49.0, 100.0), (100.0, 100.0)] {
            assert_eq!(Scale::Share.top(peak).0, top);
        }
        assert_eq!(Scale::Rate.top(3.2e6).1, "5 MB/s");
        assert_eq!(Scale::Rate.top(0.0).1, "100 KB/s");
        assert_eq!(Scale::Degrees.top(104.0).1, "120 °C");
        for s in [
            Scale::Percent,
            Scale::Share,
            Scale::Degrees,
            Scale::Watts,
            Scale::Rate,
        ] {
            for peak in [0.0, 1.0, 99.9, 1e9, f64::NAN, f64::NEG_INFINITY] {
                let t = s.top(peak).0;
                assert!(t.is_finite() && t > 0.0, "{s:?} {peak}: {t}");
            }
        }
    }

    #[test]
    fn nothing_is_said_before_it_is_measured() {
        let d = shared(Snap::default());
        for k in ALL {
            for r in blocks(k, &d, &panel()).iter().flat_map(|b| &b.rows) {
                let digits = r.value.chars().any(|c| c.is_ascii_digit());
                assert!(!digits, "{k:?} {}: {}", r.id, r.value);
                assert!(r.word.is_none(), "{k:?} {}", r.id);
            }
        }
    }

    #[test]
    fn what_this_mac_does_not_have_is_not_shown() {
        let mut s = Snap {
            cpu_ok: true,
            memory_ok: true,
            fans_ok: true,
            devices_ok: true,
            asked: u32::MAX,
            ..Default::default()
        };
        let d = shared(s.clone());
        let power = blocks(Some(Kind::Battery), &d, &panel());
        for id in ["battery", "health", "adapter", "whole"] {
            assert!(find(&power, id).is_none(), "{id}");
        }
        let heat = blocks(Some(Kind::Sensors), &d, &panel());
        assert!(
            !heat
                .iter()
                .flat_map(|b| &b.rows)
                .any(|r| r.id.starts_with("fan"))
        );
        assert!(find(&blocks(None, &d, &panel()), "battery").is_none());

        s.battery = Some(Battery {
            percent: 12,
            minutes_left: Some(34),
            ..Default::default()
        });
        let d = shared(s);
        let b = find(&blocks(None, &d, &panel()), "battery").cloned();
        let b = b.expect("a battery");
        assert_eq!((b.value.as_str(), b.warn), ("12%", true));
    }

    #[test]
    fn a_figure_carries_its_meaning_in_a_word() {
        assert_eq!(
            pressure(Pressure::Normal),
            Some((Tone::Good, "Normal".into()))
        );
        assert_eq!(
            pressure(Pressure::Critical),
            Some((Tone::Bad, "Critical".into()))
        );
        assert_eq!(pressure(Pressure::Unknown), None);
        assert_eq!(busy(5.0), "Little to do");
        assert_eq!(busy(95.0), "Very busy");
    }

    #[test]
    fn groups_follow_the_wish_and_new_ones_their_neighbour() {
        let v = || {
            ["a", "b", "c", "d"]
                .map(|n| block(n, n, false, vec![]))
                .to_vec()
        };
        let ids = |l: &Layout| ordered(v(), l).iter().map(|b| b.id).collect::<Vec<_>>();
        assert_eq!(ids(&Layout::default()), ["a", "b", "c", "d"]);
        let l = Layout {
            order: ["c", "gone", "a"].map(str::to_owned).to_vec(),
            hidden: vec![],
        };
        assert_eq!(ids(&l), ["c", "d", "a", "b"], "behind the one they follow");
    }

    #[test]
    fn every_group_and_row_has_a_name_of_its_own() {
        let d = shared(Snap {
            asked: u32::MAX,
            cpu_ok: true,
            memory_ok: true,
            ..Default::default()
        });
        for k in ALL {
            let v = blocks(k, &d, &panel());
            let mut rows: Vec<_> = v.iter().flat_map(|b| &b.rows).map(|r| &r.id).collect();
            let mut groups: Vec<_> = v.iter().map(|b| b.id).collect();
            let (r, g) = (rows.len(), groups.len());
            rows.sort();
            rows.dedup();
            groups.sort_unstable();
            groups.dedup();
            assert_eq!((rows.len(), groups.len()), (r, g), "{k:?}");
        }
    }
}
