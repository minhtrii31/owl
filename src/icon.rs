//! The mark of Owl, drawn from geometry so no image file is needed: an owl's face in two halves,
//! one of clear glass and one solid. The app icon and the menu bar item are made from the same outline.
use rayon::prelude::*;

type Point = [f32; 2];
type Rgba = [f32; 4];

/// The canvas all measures below refer to, as on Apple's icon grid.
const CANVAS: f32 = 1024.0;

/// Corners of the right half, clockwise from the inner top, each with its radius.
/// The origin is the middle of the face and y points down. The left half is its mirror image.
const HALF: [(Point, f32); 8] = [
    ([14.0, -138.0], 34.0),
    ([132.0, -166.0], 130.0),
    ([276.0, -262.0], 46.0),
    ([276.0, 246.0], 196.0),
    ([14.0, 246.0], 34.0),
    // The two halves leave a beak between them.
    ([14.0, 150.0], 12.0),
    ([45.0, 98.0], 14.0),
    ([14.0, 74.0], 12.0),
];
/// The pane inside the solid edge of the clear half.
const PANE: [(Point, f32); 5] = [
    ([54.0, -106.0], 20.0),
    ([142.0, -127.0], 150.0),
    ([238.0, -190.0], 26.0),
    ([238.0, 208.0], 160.0),
    ([54.0, 208.0], 20.0),
];
/// Middle and radius of the right eye.
const EYE: (Point, f32) = ([146.0, -4.0], 72.0);

/// The outline of one half as points on the canvas.
fn half(right: bool, steps: usize) -> Vec<Point> {
    rounded(&HALF, right, steps)
}

/// The outline of the pane in the clear half.
fn pane(steps: usize) -> Vec<Point> {
    rounded(&PANE, false, steps)
}

fn rounded(path: &[(Point, f32)], right: bool, steps: usize) -> Vec<Point> {
    let s = if right { 1.0 } else { -1.0 };
    let n = path.len();
    let mut out = Vec::with_capacity(n * (steps + 1));
    for i in 0..n {
        let (a, (b, r), c) = (path[(i + n - 1) % n].0, path[i], path[(i + 1) % n].0);
        let unit = |p: Point| {
            let l = (p[0] - b[0]).hypot(p[1] - b[1]);
            ([(p[0] - b[0]) / l, (p[1] - b[1]) / l], l)
        };
        let ((u, lu), (v, lv)) = (unit(a), unit(c));
        let angle = (u[0] * v[0] + u[1] * v[1]).clamp(-1.0, 1.0).acos();
        let cut = (r / (angle / 2.0).tan()).min(lu * 0.5).min(lv * 0.5);
        let (p, q) = (
            [b[0] + u[0] * cut, b[1] + u[1] * cut],
            [b[0] + v[0] * cut, b[1] + v[1] * cut],
        );
        for k in 0..=steps {
            // A curve with handles a little longer than a circle's, for corners that start softly.
            let t = k as f32 / steps as f32;
            let h = 0.60;
            let (c1, c2) = (
                [p[0] + (b[0] - p[0]) * h, p[1] + (b[1] - p[1]) * h],
                [q[0] + (b[0] - q[0]) * h, q[1] + (b[1] - q[1]) * h],
            );
            let w = 1.0 - t;
            let at = |i: usize| {
                w * w * w * p[i]
                    + 3.0 * w * w * t * c1[i]
                    + 3.0 * w * t * t * c2[i]
                    + t * t * t * q[i]
            };
            out.push([at(0) * s, at(1)]);
        }
    }
    out
}

/// Signed distance to a closed outline (negative inside) and the direction away from its edge.
fn distance(shape: &[Point], p: Point) -> (f32, Point) {
    let (mut best, mut near, mut inside) = (f32::MAX, [0.0; 2], false);
    let mut a = shape[shape.len() - 1];
    for &b in shape {
        let (e, w) = ([b[0] - a[0], b[1] - a[1]], [p[0] - a[0], p[1] - a[1]]);
        let len = (e[0] * e[0] + e[1] * e[1]).max(1e-9);
        let t = ((w[0] * e[0] + w[1] * e[1]) / len).clamp(0.0, 1.0);
        let d = [w[0] - e[0] * t, w[1] - e[1] * t];
        let l = d[0] * d[0] + d[1] * d[1];
        if l < best {
            (best, near) = (l, d);
        }
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < e[0] * (p[1] - a[1]) / e[1] + a[0] {
            inside = !inside;
        }
        a = b;
    }
    let l = best.sqrt().max(1e-4);
    let s = if inside { -1.0 } else { 1.0 };
    (l * s, [near[0] / l * s, near[1] / l * s])
}

fn round(p: Point, c: Point, r: f32) -> (f32, Point) {
    let d = [p[0] - c[0], p[1] - c[1]];
    let l = d[0].hypot(d[1]).max(1e-4);
    (l - r, [d[0] / l, d[1] / l])
}

fn ramp(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

/// Light falls from the top left and comes back, weaker, from the bottom right.
fn shine(n: Point) -> f32 {
    let l = -(n[0] * 0.50 + n[1] * 0.866);
    if l > 0.0 { l * l } else { l * l * 0.55 }
}

/// Distance to the edge of the icon's plate, whose corners follow the system's.
fn plate(p: Point) -> (f32, Point) {
    const R: f32 = 252.0;
    const E: f32 = 2.55;
    let q = [p[0].abs() - (412.0 - R), p[1].abs() - (412.0 - R)];
    let s = [p[0].signum(), p[1].signum()];
    if q[0] > 0.0 && q[1] > 0.0 {
        let l = (q[0].powf(E) + q[1].powf(E)).powf(1.0 / E);
        let g = [(q[0] / l).powf(E - 1.0), (q[1] / l).powf(E - 1.0)];
        let m = g[0].hypot(g[1]).max(1e-4);
        ((l - R) / m, [g[0] / m * s[0], g[1] / m * s[1]])
    } else if q[0] > q[1] {
        (q[0] - R, [s[0], 0.0])
    } else {
        (q[1] - R, [0.0, s[1]])
    }
}

/// The night behind the glass.
fn night(p: Point) -> f32 {
    let y = (p[1] + 412.0) / 824.0;
    let glow = (-(p[0] * p[0] + (p[1] + 250.0).powi(2)) / 170_000.0).exp();
    lerp(0.205, 0.050, y) + 0.075 * glow
}

struct Face {
    left: Vec<Point>,
    pane: Vec<Point>,
    right: Vec<Point>,
}

/// The full icon at a point on the canvas, middle at the origin.
fn color(f: &Face, p: Point) -> Rgba {
    let (d, n) = plate(p);
    if d > 0.0 {
        // The shadow every icon in the Dock casts.
        let s = plate([p[0], p[1] - 10.0]).0;
        return [0.0, 0.0, 0.0, 0.30 * (1.0 - ramp(-6.0, 26.0, s))];
    }
    let mut c = night(p);
    c += 0.34 * (1.0 - ramp(0.0, 7.0, -d)) * (0.25 + shine(n));

    let ((l, ln), (r, rn)) = (distance(&f.left, p), distance(&f.right, p));
    // What stands above the plate darkens it below.
    let low = [p[0], p[1] - 22.0];
    let s = distance(&f.left, low).0.min(distance(&f.right, low).0);
    c *= 1.0 - 0.55 * (1.0 - ramp(-30.0, 54.0, s));

    let eye = |right: bool| {
        round(
            p,
            [if right { EYE.0[0] } else { -EYE.0[0] }, EYE.0[1]],
            EYE.1,
        )
    };
    let down = (p[1] + 262.0) / 508.0;
    // Frosted glass: bright, darker toward the ground, with a thin lip that catches the light.
    let solid = |deep: f32, n: Point| {
        let lip = 1.0 - ramp(0.0, 13.0, deep);
        let edge = 1.0 - ramp(1.0, 5.0, deep);
        let base = lerp(0.955, 0.70, down);
        (base - 0.10 * lip * (1.0 - shine(n)) + 0.30 * edge * shine(n)).clamp(0.0, 1.0)
    };
    if l < 0.0 {
        let deep = -l;
        let (i, pn) = distance(&f.pane, p);
        c = if i > 0.0 {
            solid(deep.min(i), if deep < i { ln } else { [-pn[0], -pn[1]] })
        } else {
            let inner = -i;
            // Clear glass bends what is behind it toward the edge, where the frosted rim lights it up.
            let bend = (1.0 - ramp(0.0, 58.0, inner)).powi(2);
            let mut g = night([p[0] - pn[0] * bend * 120.0, p[1] - pn[1] * bend * 120.0]);
            g += lerp(0.150, 0.045, down);
            g += 0.20 * bend * (0.35 + 0.65 * shine([-pn[0], -pn[1]]));
            g += 0.30 * (1.0 - ramp(0.0, 4.0, inner)) * shine(pn);
            let (e, en) = eye(false);
            let under = round(p, [-EYE.0[0], EYE.0[1] + 18.0], EYE.1).0;
            g *= 1.0 - 0.50 * (1.0 - ramp(-10.0, 44.0, under));
            if e < 0.0 { solid(-e, en) } else { g }
        };
    }
    if r < 0.0 {
        let (e, en) = eye(true);
        let away = [-en[0], -en[1]];
        c = if e < 0.0 {
            // A hole down to the plate, in the shade of its own rim, with a glint at the bottom.
            let lit = round(p, [EYE.0[0], EYE.0[1] + 26.0], EYE.1).0;
            night(p) * (0.42 + 0.58 * ramp(0.0, 60.0, -lit))
                + 0.42 * (1.0 - ramp(0.0, 5.0, -e)) * shine(away)
        } else if e < -r {
            solid(e, away)
        } else {
            solid(-r, rn)
        };
    }
    [c, c, c * 1.012, 1.0]
}

/// How wide the eyes of the one-colour mark are open: 1 awake, 0 asleep.
fn mono(f: &Face, p: Point, open: f32) -> Rgba {
    let (l, r) = (distance(&f.left, p).0, distance(&f.right, p).0);
    let lid = |right: bool| {
        let x = p[0] - if right { EYE.0[0] } else { -EYE.0[0] };
        let y = p[1] - EYE.0[1];
        let r = if right { EYE.1 } else { EYE.1 * 0.90 };
        if open > 0.98 {
            return x.hypot(y) < r;
        }
        // The upper lid comes down until only a line is left.
        let top = lerp(0.42 * r, -r, open);
        let drop = top + 0.30 * r * (1.0 - open) * (1.0 - (x / r).powi(2));
        x.hypot(y) < r && y > drop
    };
    let framed = l < 0.0 && distance(&f.pane, p).0 > -3.0;
    let on = framed || lid(false) || (r < 0.0 && !lid(true));
    [0.0, 0.0, 0.0, f32::from(u8::from(on))]
}

fn raster(n: u32, zoom: f32, f: impl Fn(Point) -> Rgba + Sync) -> Vec<u8> {
    let s: u32 = match n {
        0..=64 => 8,
        65..=256 => 5,
        _ => 3,
    };
    let row = |y: u32| {
        let mut out = Vec::with_capacity(n as usize * 4);
        for x in 0..n {
            let mut a = [0.0f32; 4];
            for i in 0..s * s {
                let at = |v: u32, o: u32| {
                    ((v as f32 + (o as f32 + 0.5) / s as f32) / n as f32 - 0.5) * CANVAS / zoom
                };
                let c = f([at(x, i % s), at(y, i / s)]);
                (0..3).for_each(|k| a[k] += c[k].clamp(0.0, 1.0) * c[3]);
                a[3] += c[3];
            }
            let w = a[3].max(1e-6);
            out.extend((0..3).map(|k| (a[k] / w * 255.0).round() as u8));
            out.push((a[3] / (s * s) as f32 * 255.0).round() as u8);
        }
        out
    };
    (0..n).into_par_iter().flat_map_iter(row).collect()
}

fn encode(n: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let mut b = Vec::new();
    let mut e = png::Encoder::new(&mut b, n, n);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    e.write_header()
        .and_then(|mut w| w.write_image_data(rgba))
        .map_err(|e| e.to_string())?;
    Ok(b)
}

fn face() -> Face {
    Face {
        left: half(false, 12),
        pane: pane(48),
        right: half(true, 12),
    }
}

pub fn app_png(n: u32) -> Vec<u8> {
    let f = face();
    // Small sizes get a slightly larger mark, so the two halves stay apart.
    let k = if n <= 32 { 1.14 } else { 1.0 };
    let paint = |p: Point| {
        if k > 1.0 && plate(p).0 < -60.0 {
            color(&f, [p[0] / k, p[1] / k])
        } else {
            color(&f, p)
        }
    };
    encode(n, &raster(n, 1.0, paint)).unwrap_or_default()
}

/// The menu bar item; macOS tints it.
pub fn menu_png(n: u32, open: f32) -> Vec<u8> {
    let f = face();
    encode(n, &raster(n, 1.70, |p| mono(&f, [p[0], p[1] - 6.0], open))).unwrap_or_default()
}

/// Every size `iconutil` expects.
pub fn write_iconset(dir: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    for s in [16u32, 32, 128, 256, 512] {
        for (k, tag) in [(1, ""), (2, "@2x")] {
            std::fs::write(dir.join(format!("icon_{s}x{s}{tag}.png")), app_png(s * k))
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
