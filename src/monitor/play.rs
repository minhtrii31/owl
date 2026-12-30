//! Debug builds only: the readings of a made-up Mac, for looking at every state without having it.
//! `OWL_PLAY=laptop`, `desktop`, `short` (of memory), `low` (on battery), `disks`, `full` (disk),
//! `hot`, `busy` (because of an app), `busy-long` (one with a long name), `busy-none` (no app) or
//! `studio` (as many cores, sensors, fans, disks and devices as there may be).
use super::*;
use crate::disk::Volume;
use crate::sys::battery::Battery;
use crate::sys::host::Pressure;

pub fn which() -> Option<String> {
    std::env::var("OWL_PLAY").ok().filter(|v| !v.is_empty())
}

/// A line that goes up and down, the same for every start.
fn wave(at: i64, mid: f64, by: f64, slow: f64) -> f64 {
    let t = at as f64 / slow;
    mid + by * (0.6 * t.sin() + 0.3 * (2.7 * t).sin() + 0.1 * (7.1 * t).cos())
}

fn volume(name: &str, path: &str, total: u64, available: u64, removable: bool) -> Volume {
    Volume {
        name: name.into(),
        path: path.into(),
        total: total * 1_000_000_000,
        free: available * 900_000_000,
        available: available * 1_000_000_000,
        removable,
        quiet: false,
        snapshots: vec![],
    }
}

fn groups(env: &Env, at: i64) -> Vec<Group> {
    let app = |n: &str, cpu: f64, mem: u64, gpu: f64, down: u64, watts: f64| {
        let k = wave(at + n.len() as i64 * 17, 1.0, 0.1, 5.0);
        Group {
            name: n.into(),
            app: Some(env.root.join(format!("Applications/{n}.app"))),
            cpu: cpu * k,
            mem: mem << 20,
            gpu: gpu * k,
            net: Traffic {
                down: (down as f64 * k) as u64,
                up: down / 9,
            },
            watts: watts * k,
            ..Default::default()
        }
    };
    vec![
        app("Pixel Forge", 118.0, 2840, 14.0, 0, 2.1),
        app("Lumen Player", 42.0, 610, 8.5, 1_420_000, 0.9),
        app("Cobalt Editor", 31.0, 1720, 1.2, 0, 0.6),
        app("Harbor Sync", 12.0, 240, 0.0, 310_000, 0.2),
        app("Northwind Mail", 6.0, 480, 0.4, 22_000, 0.1),
        Group {
            name: "WindowServer".into(),
            cpu: 56.0,
            mem: 900 << 20,
            gpu: 6.0,
            ..Default::default()
        },
    ]
}

pub fn snap(env: &Env, which: &str, at: i64) -> Snap {
    let studio = which == "studio";
    let laptop = which != "desktop" && !studio;
    let short = which == "short";
    let low = which == "low";
    let busy = which.starts_with("busy");
    let mut groups = groups(env, at);
    match which {
        "busy-long" => groups[0].name = "Pixel Forge Professional Photo Studio".into(),
        "busy-none" => groups.iter_mut().for_each(|g| g.cpu = g.cpu.min(60.0)),
        _ => {}
    }
    let core = |n: i64| Core {
        kind: match n {
            0..4 => "Efficiency",
            4..20 => "Performance",
            _ => "Super",
        }
        .into(),
        percent: if busy {
            wave(at + n * 31, 96.0, 4.0, 11.0).min(100.0)
        } else {
            wave(at + n * 31, if n < 4 { 38.0 } else { 27.0 }, 26.0, 11.0).clamp(0.0, 100.0)
        },
    };
    let cores: Vec<Core> = (0..if studio { 32 } else { 8 }).map(core).collect();
    let heat = |mid: f64, by: f64| Some(wave(at, mid, by, 40.0));
    let mut volumes = vec![volume(
        "Macintosh HD",
        "/",
        494,
        if which == "full" { 4 } else { 212 },
        false,
    )];
    if which == "disks" {
        volumes.push(volume("Field Recorder", "/Volumes/Field", 128, 6, true));
    }
    if studio {
        for (n, name) in [
            "Archive of the Long Winter Tour",
            "Scratch",
            "Renders",
            "Field Recorder",
            "Library",
            "Photos",
        ]
        .iter()
        .enumerate()
        {
            let n = n as u64;
            volumes.push(volume(
                name,
                &format!("/Volumes/{name}"),
                1000 * (n + 1),
                340 * n + 20,
                n % 2 == 0,
            ));
        }
    }
    let drive = |id: u64, path: &str, read: f64| Drive {
        id,
        volumes: vec![path.into()],
        read: wave(at, read, read * 0.8, 9.0).max(0.0) as u64,
        write: wave(at + 40, read / 3.0, read / 4.0, 13.0).max(0.0) as u64,
        healthy: (id == 1).then_some(true),
    };
    let mut drives = vec![drive(1, "/", 24e6)];
    if which == "disks" {
        drives.push(drive(2, "/Volumes/Field", 3e6));
    }
    let used = if short { 15.4 } else { 11.3 };
    let gib = |g: f64| (g * f64::from(1 << 30)) as u64;
    Snap {
        at,
        cpu: cores.iter().map(|c| c.percent).sum::<f64>() / cores.len() as f64,
        cores,
        load: [2.41, 2.08, 1.77],
        memory: host::Memory {
            total: 16 << 30,
            used: gib(wave(at, used, 0.15, 60.0)),
            app: gib(6.8),
            wired: gib(2.2),
            compressed: gib(if short { 5.1 } else { 1.33 }),
            cached: gib(3.68),
            swap_used: if short { gib(4.6) } else { 512 << 20 },
            swap_total: 8 << 30,
            pressure: if short {
                Pressure::Critical
            } else {
                Pressure::Normal
            },
        },
        gpu: Some(wave(at, 30.0, 18.0, 17.0)),
        gpu_memory: Some(870 << 20),
        net: [
            ("en0", "Wi-Fi", "192.0.2.10"),
            ("en1", "Ethernet", "192.0.2.11"),
            (
                "en8",
                "Thunderbolt Bridge",
                "2001:db8:85a3:8d3:1319:8a2e:370:7348",
            ),
            ("utun4", "VPN", "198.51.100.7"),
        ][..if studio { 4 } else { 1 }]
            .iter()
            .map(|(name, label, address)| Net {
                name: (*name).into(),
                label: (*label).into(),
                address: Some((*address).into()),
                received: 48_200_000_000,
                sent: 3_900_000_000,
                received_here: 2_300_000_000,
                sent_here: 184_000_000,
                ..Default::default()
            })
            .collect(),
        down: wave(at, 1.7e6, 1.3e6, 8.0).max(0.0) as u64,
        up: wave(at + 9, 2.1e5, 1.8e5, 14.0).max(0.0) as u64,
        disk_read: drives.iter().map(|d| d.read).sum(),
        disk_write: drives.iter().map(|d| d.write).sum(),
        volumes,
        drives,
        temperatures: hid::Temperatures {
            cpu: heat(52.0, 6.0),
            cpu_max: heat(61.0, 7.0),
            gpu: heat(44.0, 3.0),
            battery: laptop.then_some(31.0),
            storage: Some(38.0),
            all: {
                let mut v = vec![];
                for (name, n, mid) in [
                    ("pACC MTR Temp Sensor", 7, 55.0),
                    ("eACC MTR Temp Sensor", 2, 49.0),
                    ("GPU MTR Temp Sensor", 2, 44.0),
                    ("SOC MTR Temp Sensor", 3, 50.0),
                    ("PMU tdie", 8, 52.0),
                    ("PMU tdev", 6, 48.0),
                ] {
                    let n = if studio { n * 3 } else { n };
                    v.extend(
                        (0..n).map(|i| (format!("{name}{i}"), wave(at + i * 53, mid, 5.0, 40.0))),
                    );
                }
                v.push(("ANE MTR Temp Sensor1".into(), 30.0));
                v.push(("NAND CH0 temp".into(), 38.0));
                if laptop {
                    v.extend((0..4).map(|i| ("gas gauge battery".into(), 30.0 + i as f64)));
                }
                v
            },
        },
        fans: if laptop {
            vec![smc::Fan {
                rpm: 2310.0,
                min: 1200.0,
                max: 7200.0,
            }]
        } else if studio {
            [980.0, 0.0]
                .map(|rpm| smc::Fan {
                    rpm,
                    min: 900.0,
                    max: 3500.0,
                })
                .into()
        } else {
            vec![]
        },
        fans_ok: true,
        watts: Some(power::Watts {
            cpu: Some(3.4),
            gpu: 1.2,
            ane: 0.0,
        }),
        system_watts: Some(wave(at, 9.5, 3.0, 21.0)),
        battery: laptop.then(|| Battery {
            percent: if low { 12 } else { 83 },
            charging: !low,
            plugged: !low,
            cycles: Some(118),
            health: Some(96),
            minutes_left: low.then_some(34),
            minutes_to_full: (!low).then_some(41),
            watts: Some(if low { -9.4 } else { 18.6 }),
            celsius: Some(31.0),
            adapter_watts: (!low).then_some(67),
            adapter_now: (!low).then_some(wave(at, 29.0, 3.0, 21.0)),
        }),
        bluetooth: vec![
            bluetooth::Device {
                name: "Studio Buds".into(),
                kind: "Headphones".into(),
                levels: vec![("Left".into(), 80), ("Right".into(), 75)],
            },
            bluetooth::Device {
                name: "Desk Mouse".into(),
                kind: "Mouse".into(),
                levels: vec![("Battery".into(), 46)],
            },
        ],
        usb: (0..if studio { 14 } else { 1 })
            .map(|n| match n {
                0 => "USB Audio Interface".into(),
                n => format!("USB Storage Controller {n}"),
            })
            .collect(),
        uptime: 2 * 86_400 + 5 * 3600,
        groups,
        cpu_ok: true,
        memory_ok: true,
        disk_io_ok: true,
        devices_ok: true,
        groups_ok: true,
        asked: u32::MAX,
        ..Default::default()
    }
}
