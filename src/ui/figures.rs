//! The figures in the menu bar: what each one says, and how they stand side by side.
use super::board::{ink, warning};
use super::cards::Kind;
use super::kit::*;
use super::panel::battery_symbol;
use super::readings::{Hue, low};
use crate::fsutil::human;
use crate::i18n::tr;
use crate::monitor::{self, Snap};
use crate::settings::{MENU_ITEMS, Settings};
use crate::sys::host::Pressure;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::*;
use objc2_foundation::*;
use std::ops::Range;

/// How a figure stands in the menu bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style {
    /// Its symbol, and the figure beside it.
    #[default]
    Symbols,
    /// A small name above it.
    Names,
    /// Only the figure.
    Plain,
    /// Its symbol, and a small level instead of a share.
    Levels,
}

pub const STYLES: &[(&str, &str, Style)] = &[
    ("symbols", "Symbols", Style::Symbols),
    ("names", "Names", Style::Names),
    ("plain", "Figures only", Style::Plain),
    ("levels", "Levels", Style::Levels),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
    pub style: Style,
    /// Each figure has the colour of its kind, and another one when something is wrong.
    pub colors: bool,
    /// A temperature stands beside the use of its chip.
    pub beside: bool,
}

impl Look {
    pub fn of(s: &Settings) -> Self {
        Self {
            style: STYLES
                .iter()
                .find(|t| t.0 == s.menu_style)
                .map_or(Style::Symbols, |t| t.2),
            colors: s.menu_colors,
            beside: s.menu_beside,
        }
    }
}

/// The colour of a figure in the Colors look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shade {
    /// As everything else in the menu bar.
    Bar,
    Of(Hue),
    Warn,
}

/// One figure.
#[derive(Clone, Debug, PartialEq)]
pub struct Figure {
    pub key: &'static str,
    pub text: String,
    shade: Shade,
}

/// One or two figures that belong together, with their symbol or name.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub symbol: &'static str,
    name: &'static str,
    /// Beside each other, or two small ones above each other.
    pub figures: Vec<Figure>,
    stacked: bool,
    /// How full, from 0 to 1.
    level: Option<f64>,
}

/// Stands there while the Mac is kept awake.
pub const AWAKE: &str = "cup.and.saucer.fill";
pub const OWL: &str = "owl";

impl Part {
    /// A symbol that says something by itself.
    pub fn mark(symbol: &'static str) -> Self {
        Self {
            symbol,
            name: "",
            figures: vec![],
            stacked: false,
            level: None,
        }
    }
}

/// The panel a figure opens. None: the whole Mac.
pub fn kind(key: &str) -> Option<Kind> {
    Some(match key {
        "cpu" => Kind::Cpu,
        "gpu" => Kind::Gpu,
        "memory" => Kind::Memory,
        "disk" | "disk_activity" => Kind::Disk,
        "network" => Kind::Network,
        "temperature" | "gpu_temperature" | "battery_temperature" | "fan" => Kind::Sensors,
        "battery" | "battery_time" | "power" | "accessories" => Kind::Battery,
        _ => return None,
    })
}

/// What has to be measured for a figure.
pub fn wants(key: &str) -> u32 {
    match key {
        "gpu" => monitor::GPU,
        "disk" => monitor::DISKS,
        "temperature" | "gpu_temperature" | "battery_temperature" | "power" => monitor::HEAT,
        "fan" => monitor::SENSORS,
        "battery" | "battery_time" => monitor::BATTERY,
        "accessories" | "devices" => monitor::DEVICES,
        // The use of the processor, memory, network and the disk counters are always read.
        _ => 0,
    }
}

fn short(b: u64) -> String {
    human(b).replace(" bytes", " B").replace(' ', "\u{2009}")
}

/// "1.4 MB/s", never wider than its place.
fn rate(b: u64) -> String {
    match b {
        0..1_000_000 => format!("{} KB/s", b / 1000),
        1_000_000..9_950_000 => format!("{:.1} MB/s", b as f64 / 1e6),
        9_950_000..1_000_000_000 => format!("{} MB/s", b / 1_000_000),
        _ => format!("{:.1} GB/s", b as f64 / 1e9),
    }
}

fn degrees(t: Option<f64>) -> Option<String> {
    t.map(|t| format!("{t:.0}°"))
}

/// The lowest charge among the parts of an accessory.
fn charge(d: &crate::sys::bluetooth::Device) -> Option<i64> {
    d.levels.iter().map(|l| l.1).min()
}

/// What a figure says. None: not known.
fn text(key: &str, s: &Snap) -> Option<String> {
    let b = s.battery.as_ref();
    match key {
        "cpu" => s.cpu_ok.then(|| format!("{:.0}%", s.cpu)),
        "gpu" => s.gpu.map(|g| format!("{g:.0}%")),
        "memory" => s.memory_ok.then(|| format!("{:.0}%", s.mem_percent())),
        "disk" => s.disk().map(|d| short(d.available)),
        "temperature" => degrees(s.temperatures.cpu),
        "gpu_temperature" => degrees(s.temperatures.gpu),
        "battery_temperature" => degrees(s.temperatures.battery),
        "battery" => b.map(|b| format!("{}%", b.percent)),
        "battery_time" => b
            .and_then(|b| {
                if b.charging {
                    b.minutes_to_full
                } else {
                    b.minutes_left
                }
            })
            .map(|m| format!("{}:{:02}", m / 60, m % 60)),
        "power" => s.system_watts.map(|w| format!("{w:.0} W")),
        "fan" => s
            .fans
            .iter()
            .map(|f| f.rpm)
            .reduce(f64::max)
            .map(|r| format!("{r:.0}")),
        "accessories" => s
            .bluetooth
            .iter()
            .filter_map(charge)
            .min()
            .map(|p| format!("{p}%")),
        "devices" => s
            .devices_ok
            .then(|| (s.bluetooth.len() + s.usb.len()).to_string()),
        _ => None,
    }
}

/// Whether this Mac was asked and has nothing to say here, now or ever.
fn absent(key: &str, s: &Snap) -> bool {
    match key {
        "fan" => s.fans_ok && s.fans.is_empty(),
        "battery" | "battery_time" | "battery_temperature" => {
            s.asked & monitor::BATTERY != 0 && s.battery.is_none()
        }
        "accessories" => s.devices_ok && s.bluetooth.iter().all(|d| d.levels.is_empty()),
        _ => false,
    }
}

fn level(key: &str, s: &Snap) -> Option<f64> {
    let p = match key {
        "cpu" if s.cpu_ok => s.cpu,
        "gpu" => s.gpu?,
        "memory" if s.memory_ok => s.mem_percent(),
        "battery" => s.battery.as_ref()?.percent as f64,
        "disk" => {
            let d = s.disk().filter(|d| d.total > 0)?;
            100.0 - 100.0 * d.available as f64 / d.total as f64
        }
        _ => return None,
    };
    Some((p / 100.0).clamp(0.0, 1.0))
}

fn shade(key: &str, s: &Snap) -> Shade {
    match key {
        "memory" if matches!(s.memory.pressure, Pressure::Warning | Pressure::Critical) => {
            Shade::Warn
        }
        "battery" | "battery_time" if low(s) => Shade::Warn,
        "cpu" | "temperature" => Shade::Of(Hue::Cpu),
        "gpu" | "gpu_temperature" => Shade::Of(Hue::Gpu),
        "memory" => Shade::Of(Hue::Memory),
        "disk" => Shade::Of(Hue::Storage),
        "battery" | "battery_time" | "battery_temperature" | "accessories" => {
            Shade::Of(Hue::Battery)
        }
        "power" | "fan" => Shade::Of(Hue::Power),
        _ => Shade::Bar,
    }
}

fn symbol_of(key: &str, s: &Snap) -> &'static str {
    match key {
        "battery" => battery_symbol(s),
        // The arrows and letters say it already.
        "network" | "disk_activity" => "",
        "power" => "bolt",
        "fan" => "fan",
        "gpu_temperature" | "battery_temperature" => "thermometer.medium",
        "battery_time" => "clock",
        "accessories" => "headphones",
        "devices" => "cable.connector",
        k => kind(k).map_or("", Kind::symbol),
    }
}

/// The name above a figure: as short as it can be understood.
fn short_name(key: &str) -> &'static str {
    match key {
        "cpu" => "CPU",
        "gpu" => "GPU",
        "memory" => "MEM",
        "disk" => "DISK",
        "temperature" => "CPU °C",
        "gpu_temperature" => "GPU °C",
        "battery_temperature" => "BAT °C",
        "battery" => "BAT",
        "battery_time" => "LEFT",
        "power" => "POWER",
        "fan" => "FAN",
        "accessories" => "ACC",
        "devices" => "DEV",
        _ => "",
    }
}

/// The figures to show, each with its symbol, in the order they were chosen.
pub fn parts(keys: &[&'static str], s: &Snap, look: Look) -> Vec<Part> {
    let has = |k: &str| keys.contains(&k);
    let mut all = vec![];
    for &key in keys {
        if absent(key, s) && keys.len() > 1 {
            continue;
        }
        let host = match key {
            "temperature" => "cpu",
            "gpu_temperature" => "gpu",
            _ => "",
        };
        if look.beside && has(host) {
            continue;
        }
        let figure = |key: &'static str, text: Option<String>, shade| Figure {
            key,
            text: text.unwrap_or_else(|| "–".into()),
            shade,
        };
        let (figures, stacked) = match key {
            "network" => (
                vec![
                    figure(
                        key,
                        Some(format!("↑{}", tr(&rate(s.up)))),
                        Shade::Of(Hue::Out),
                    ),
                    figure(
                        key,
                        Some(format!("↓{}", tr(&rate(s.down)))),
                        Shade::Of(Hue::In),
                    ),
                ],
                true,
            ),
            "disk_activity" => (
                vec![
                    figure(
                        key,
                        Some(format!("R{}", tr(&rate(s.disk_read)))),
                        Shade::Of(Hue::In),
                    ),
                    figure(
                        key,
                        Some(format!("W{}", tr(&rate(s.disk_write)))),
                        Shade::Of(Hue::Out),
                    ),
                ],
                true,
            ),
            _ => {
                let mut f = vec![figure(key, text(key, s).map(|t| tr(&t)), shade(key, s))];
                let guest = match key {
                    "cpu" => "temperature",
                    "gpu" => "gpu_temperature",
                    _ => "",
                };
                if look.beside && has(guest) {
                    f.push(figure(
                        keys.iter().find(|k| **k == guest).copied().unwrap_or(key),
                        text(guest, s).map(|t| tr(&t)),
                        shade(guest, s),
                    ));
                }
                (f, false)
            }
        };
        all.push(Part {
            symbol: symbol_of(key, s),
            name: short_name(key),
            figures,
            stacked,
            level: (look.style == Style::Levels)
                .then(|| level(key, s))
                .flatten(),
        });
    }
    all
}

/// Between a symbol and its figure, and between one reading and the next. The second is clearly
/// wider, so that it is plain what belongs together, and both are the same everywhere.
const NEAR: f64 = 4.0;
const APART: f64 = 11.0;
const TALL: f64 = 22.0;

/// The picture of the figures, and which key each stretch of it stands for.
pub struct Drawn {
    pub image: Retained<NSImage>,
    pub spots: Vec<(Range<f64>, &'static str)>,
}

struct Text {
    what: Retained<NSString>,
    at: NSPoint,
    font: Retained<NSFont>,
    color: Retained<NSColor>,
}

struct Gauge {
    frame: NSRect,
    part: f64,
    color: Retained<NSColor>,
}

fn attributes(f: &NSFont, c: &NSColor) -> Retained<NSDictionary<NSString, AnyObject>> {
    // SAFETY: a font and a colour are the right values for these keys.
    unsafe {
        NSDictionary::from_slices(
            &[NSFontAttributeName, NSForegroundColorAttributeName],
            &[f as &AnyObject, c as &AnyObject],
        )
    }
}

/// "5%" → "88%". Longer figures keep their own width.
fn two_digits(t: &str) -> String {
    let n = t.chars().take_while(char::is_ascii_digit).count();
    if n == 1 { format!("8{t}") } else { t.into() }
}

fn owl() -> Option<Retained<NSImage>> {
    let i = NSImage::initWithData(
        <NSImage as AnyThread>::alloc(),
        &NSData::with_bytes(&crate::icon::menu_png(36)),
    )?;
    i.setSize(size(18.0, 18.0));
    i.setTemplate(true);
    Some(i)
}

/// Draws readings side by side. A figure gets the room of two digits and stands at its right edge,
/// so the gaps stay equal and neither they nor the symbols beside them move while figures change.
pub fn drawn(parts: &[Part], look: Look) -> Drawn {
    let colored = look.colors && parts.iter().any(|p| !p.figures.is_empty());
    let bar = NSColor::labelColor();
    let pen = |s: Shade| match s {
        Shade::Of(h) if colored => ink(h),
        Shade::Warn if colored => warning(),
        _ if colored => bar.clone(),
        // A picture without colours of its own takes that of the menu bar.
        _ => NSColor::blackColor(),
    };
    let wide = |t: &str, f: &NSFont| {
        // SAFETY: only a string, a font and a colour are used.
        unsafe { ns(t).sizeWithAttributes(Some(&attributes(f, &bar))) }
    };
    let names = look.style == Style::Names;
    let (big, small, tiny) = (
        digits(if names { 11.0 } else { 12.0 }),
        digits(9.0),
        // SAFETY: an AppKit constant.
        NSFont::systemFontOfSize_weight(7.0, unsafe { NSFontWeightSemibold }),
    );
    let apart = match look.style {
        Style::Symbols | Style::Levels => APART,
        Style::Names | Style::Plain => 8.0,
    };
    let mut pictures = vec![];
    let mut texts: Vec<Text> = vec![];
    let mut gauges: Vec<Gauge> = vec![];
    let mut spots = vec![];
    let mut x = 0.0;
    for (n, p) in parts.iter().enumerate() {
        if n > 0 {
            x += apart;
        }
        let from = x;
        let mark = p.figures.is_empty();
        let image = match (p.symbol, look.style) {
            (OWL, _) => owl(),
            // Only a mark beside the rest.
            (AWAKE, _) => symbol_sized(AWAKE, 11.0),
            (s, Style::Symbols | Style::Levels) => symbol_sized(s, 13.0),
            _ => None,
        };
        if let Some(mut i) = image {
            let z = i.size();
            if colored
                && let Some(c) = i.imageWithSymbolConfiguration(
                    &NSImageSymbolConfiguration::configurationWithPaletteColors(
                        &NSArray::from_retained_slice(std::slice::from_ref(&bar)),
                    ),
                )
            {
                i = c;
            }
            pictures.push((i, rect(x, (TALL - z.height) / 2.0, z.width, z.height)));
            x += z.width + if mark { 0.0 } else { NEAR };
        }
        if p.stacked {
            let room = wide("888 KB/s", &small).width.ceil();
            let sign = wide("↓", &small).width.max(wide("W", &small).width) + 2.0;
            for (n, f) in p.figures.iter().enumerate() {
                let y = TALL - 11.0 * (n as f64 + 1.0);
                let mut c = f.text.chars();
                let s: String = c.by_ref().take(1).collect();
                let t = c.as_str();
                let w = wide(t, &small).width;
                for (what, at) in [(s.as_str(), x), (t, x + sign + room - w)] {
                    texts.push(Text {
                        what: ns(what),
                        at: NSPoint::new(at, y),
                        font: small.clone(),
                        color: pen(f.shade),
                    });
                }
            }
            x += sign + room;
            spots.push((from..x, p.figures[0].key));
            continue;
        }
        // What stands on one line, and how much room it takes.
        let start = x;
        let mut from = from;
        for (n, f) in p.figures.iter().enumerate() {
            if n > 0 {
                x += 5.0;
            }
            match p.level.filter(|_| n == 0) {
                Some(v) => {
                    gauges.push(Gauge {
                        frame: rect(x, 4.0, 6.0, TALL - 8.0),
                        part: v,
                        color: pen(f.shade),
                    });
                    x += 6.0;
                }
                None => {
                    let z = wide(&f.text, &big);
                    let room = z.width.max(wide(&two_digits(&f.text), &big).width);
                    let y = if names {
                        0.0
                    } else {
                        ((TALL - z.height) / 2.0).round()
                    };
                    texts.push(Text {
                        what: ns(&f.text),
                        at: NSPoint::new(x + room - z.width, y),
                        font: big.clone(),
                        color: pen(f.shade),
                    });
                    x += room;
                }
            }
            spots.push((from..x, f.key));
            from = x;
        }
        if names && !mark {
            let t = tr(p.name);
            let z = wide(&t, &tiny);
            let room = (x - start).max(z.width);
            // Both stand in the middle of their column.
            let push = (room - (x - start)) / 2.0;
            let k = texts.len() - p.figures.len();
            for t in &mut texts[k..] {
                t.at.x += push;
            }
            texts.push(Text {
                what: ns(&t),
                at: NSPoint::new(start + (room - z.width) / 2.0, TALL - z.height - 0.5),
                font: tiny.clone(),
                color: pen(Shade::Bar),
            });
            x = start + room;
            if let Some(s) = spots.last_mut() {
                s.0.end = x;
            }
        }
    }
    let draw = block2::RcBlock::new(move |_r: NSRect| {
        for (i, r) in &pictures {
            i.drawInRect(*r);
        }
        for t in &texts {
            // SAFETY: the attributes hold a font and a colour.
            unsafe {
                t.what
                    .drawAtPoint_withAttributes(t.at, Some(&attributes(&t.font, &t.color)));
            }
        }
        for g in &gauges {
            let round =
                |r: NSRect| NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, 1.5, 1.5);
            g.color.colorWithAlphaComponent(0.28).setFill();
            round(g.frame).fill();
            g.color.setFill();
            let mut full = g.frame;
            // A little is always seen, so that it does not look switched off.
            full.size.height = (full.size.height * g.part).max(1.5);
            round(full).fill();
        }
        true.into()
    });
    let image = NSImage::imageWithSize_flipped_drawingHandler(size(x.ceil(), TALL), false, &draw);
    image.setTemplate(!colored);
    Drawn { image, spots }
}

/// What VoiceOver says for all figures.
pub fn spoken(parts: &[Part]) -> String {
    let name = |k: &str| MENU_ITEMS.iter().find(|m| m.0 == k).map_or("", |m| m.1);
    let mut said = vec![];
    for f in parts.iter().flat_map(|p| &p.figures) {
        said.push(format!("{} {}", tr(name(f.key)), f.text));
    }
    if parts.iter().any(|p| p.symbol == AWAKE) {
        said.push(tr("Keep Awake"));
    }
    said.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::battery::Battery;
    use crate::sys::hid::Temperatures;

    fn snap() -> Snap {
        Snap {
            cpu: 31.0,
            cpu_ok: true,
            memory_ok: true,
            asked: u32::MAX,
            temperatures: Temperatures {
                cpu: Some(52.0),
                ..Default::default()
            },
            battery: Some(Battery {
                percent: 80,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn says(p: &[Part]) -> Vec<Vec<&str>> {
        p.iter()
            .map(|p| p.figures.iter().map(|f| f.text.as_str()).collect())
            .collect()
    }

    #[test]
    fn a_temperature_joins_its_chip_only_when_asked() {
        let keys = ["cpu", "battery", "temperature"];
        let apart = parts(&keys, &snap(), Look::default());
        assert_eq!(says(&apart), [vec!["31%"], vec!["80%"], vec!["52°"]]);
        let look = Look {
            beside: true,
            ..Default::default()
        };
        assert_eq!(
            says(&parts(&keys, &snap(), look)),
            [vec!["31%", "52°"], vec!["80%"]]
        );
        // Without the chip it stands by itself.
        assert_eq!(says(&parts(&["temperature"], &snap(), look)), [vec!["52°"]]);
    }

    #[test]
    fn what_a_mac_lacks_takes_no_room() {
        let s = Snap {
            battery: None,
            fans_ok: true,
            ..snap()
        };
        let all = parts(&["cpu", "battery", "fan"], &s, Look::default());
        assert_eq!(says(&all), [["31%"]]);
        // An item of its own stays, so that it can be opened and hidden.
        assert_eq!(says(&parts(&["fan"], &s, Look::default())), [["–"]]);
    }

    #[test]
    fn only_trouble_changes_a_colour() {
        let mut s = snap();
        assert_eq!(shade("battery", &s), Shade::Of(Hue::Battery));
        assert_eq!(shade("memory", &s), Shade::Of(Hue::Memory));
        s.battery.as_mut().unwrap().percent = 9;
        s.memory.pressure = Pressure::Warning;
        assert_eq!(shade("battery", &s), Shade::Warn);
        assert_eq!(shade("memory", &s), Shade::Warn);
    }

    #[test]
    fn every_figure_has_a_name_a_panel_and_a_sign() {
        for (k, _) in MENU_ITEMS.iter().filter(|m| m.0 != "owl") {
            assert!(kind(k).is_some() || *k == "devices", "{k}");
            let two = matches!(*k, "network" | "disk_activity");
            assert_eq!(short_name(k).is_empty(), two, "{k}");
            assert_eq!(symbol_of(k, &snap()).is_empty(), two, "{k}");
        }
    }

    #[test]
    fn rates_never_outgrow_their_place() {
        for (b, t) in [
            (0, "0 KB/s"),
            (999_999, "999 KB/s"),
            (1_400_000, "1.4 MB/s"),
            (9_949_999, "9.9 MB/s"),
            (999_999_999, "999 MB/s"),
            (2_500_000_000, "2.5 GB/s"),
        ] {
            assert_eq!(rate(b), t);
            assert!(t.len() <= "888 KB/s".len());
        }
    }

    #[test]
    fn one_digit_keeps_the_room_of_two() {
        assert_eq!(two_digits("5%"), "85%");
        assert_eq!(two_digits("42%"), "42%");
        assert_eq!(two_digits("100%"), "100%");
        assert_eq!(two_digits("–"), "–");
    }
}
