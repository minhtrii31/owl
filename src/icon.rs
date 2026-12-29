//! The owl, drawn from geometry so no image file is needed. The app icon shows it in glass, the menu
//! bar as a line, both from the same outline.
use rayon::prelude::*;

type Point = [f32; 2];
type Rgb = [f32; 3];
type Rgba = [f32; 4];

/// The canvas of the app icon, as on Apple's icon grid.
const CANVAS: f32 = 1024.0;
/// The outline is measured in the points of the menu bar item, which is so wide.
const MENU: f32 = 18.0;
/// The head: where it begins, and the curves from there, each with two handles and its end.
const TIP: Point = [3.4, 2.3];
const HEAD: [[Point; 3]; 9] = [
    [[4.3, 3.5], [5.5, 4.2], [6.6, 3.9]],
    [[8.1, 3.5], [9.9, 3.5], [11.4, 3.9]],
    [[12.5, 4.2], [13.7, 3.5], [14.6, 2.3]],
    [[15.1, 3.5], [14.72, 4.9], [14.85, 6.0]],
    [[14.98, 7.1], [15.5, 7.9], [15.5, 9.2]],
    [[15.5, 13.0], [12.7, 15.8], [9.0, 15.8]],
    [[5.3, 15.8], [2.5, 13.0], [2.5, 9.2]],
    [[2.5, 7.9], [3.02, 7.1], [3.15, 6.0]],
    [[3.28, 4.9], [2.9, 3.5], TIP],
];
const BEAK: [Point; 4] = [[9.0, 9.6], [10.0, 10.9], [9.0, 12.5], [8.0, 10.9]];

/// The outline of the head, with so many straight pieces for each curve.
fn head(steps: usize) -> Vec<Point> {
    let mut from = TIP;
    let mut out = vec![];
    for [a, b, to] in HEAD {
        out.extend((1..=steps).map(|k| {
            let t = k as f32 / steps as f32;
            let w = 1.0 - t;
            [0, 1].map(|i| {
                w * w * w * from[i]
                    + 3.0 * w * w * t * a[i]
                    + 3.0 * w * t * t * b[i]
                    + t * t * t * to[i]
            })
        }));
        from = to;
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

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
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

const WHITE: Rgb = [1.0; 3];
const BLACK: Rgb = [0.0; 3];

/// The night sky with the moon, whose edge is so soft.
fn night(p: Point, soft: f32) -> Rgb {
    let y = ((p[1] + 412.0) / 824.0).max(0.0);
    let c = mix([0.039, 0.063, 0.200], [0.231, 0.341, 0.788], y.powf(1.15));
    let (d, _) = round(p, [175.0, -185.0], 0.0);
    let c = mix(c, [0.616, 0.706, 1.0], 0.45 * (-d * d / 60_000.0).exp());
    mix(c, [1.0, 0.953, 0.839], 1.0 - ramp(-soft, soft, d - 128.0))
}

/// The owl on the canvas of the app icon.
struct Glass {
    head: Vec<Point>,
    beak: Vec<Point>,
}

/// How large a point of the outline is on the canvas.
const K: f32 = 39.5;

/// From the points of the outline to the canvas, whose middle is the origin.
fn placed(p: Point) -> Point {
    [(p[0] - 9.0) * K, (p[1] - 9.35) * K]
}

impl Glass {
    fn new() -> Self {
        let beak: [Point; 4] = [[9.0, 9.9], [10.15, 11.35], [9.0, 13.2], [7.85, 11.35]];
        Self {
            head: head(40).into_iter().map(placed).collect(),
            beak: beak.map(placed).to_vec(),
        }
    }

    /// A little larger than the outline, which rounds the tips of the ears.
    fn edge(&self, p: Point) -> (f32, Point) {
        let (d, n) = distance(&self.head, p);
        (d - 14.0, n)
    }

    /// The nearest of the two rings and the beak.
    fn front(&self, p: Point) -> (f32, Point) {
        let ring = |x: f32| {
            let (d, n) = round(p, placed([x, 8.2]), 1.75 * K);
            (d.abs() - 0.72 * K, n.map(|v| v * d.signum()))
        };
        let (l, r, b) = (ring(6.25), ring(11.75), distance(&self.beak, p));
        let near = if l.0 < r.0 { l } else { r };
        if near.0 < b.0 { near } else { b }
    }

    /// The full icon at a point on the canvas.
    fn color(&self, p: Point) -> Rgba {
        let (d, n) = plate(p);
        if d > 0.0 {
            // The shadow every icon in the Dock casts.
            let s = plate([p[0], p[1] - 10.0]).0;
            return [0.0, 0.0, 0.0, 0.30 * (1.0 - ramp(-6.0, 26.0, s))];
        }
        let lit = (1.0 - ramp(0.0, 7.0, -d)) * (0.2 + shine(n));
        let mut c = mix(night(p, 3.0), WHITE, 0.42 * lit);
        // What stands above the plate darkens it below.
        let low = self.edge([p[0], p[1] - 26.0]).0;
        c = mix(c, BLACK, 0.5 * (1.0 - ramp(-40.0, 60.0, low)));

        let down = (p[1] + 290.0) / 570.0;
        let (g, n) = self.edge(p);
        if g < 0.0 {
            // Glass bends what is behind it toward its edge, where it is brightest.
            let bend = (1.0 - (-g / 96.0).min(1.0)).powi(2);
            let behind = n.map(|v| v * bend * 135.0);
            c = night([p[0] - behind[0], p[1] - behind[1]], 16.0);
            c = mix(c, WHITE, 0.30 - 0.17 * down);
            c = mix(c, WHITE, 0.34 * bend * (0.25 + shine([-n[0], -n[1]])));
            c = mix(c, BLACK, 0.10 * bend * (1.0 - shine(n)));
            let line = 1.0 - ramp(4.0, 13.0, -g);
            c = mix(c, WHITE, line * (0.30 + 0.70 * shine(n)));

            let low = self.front([p[0], p[1] - 16.0]).0;
            c = mix(c, BLACK, 0.38 * (1.0 - ramp(-14.0, 30.0, low)));
            let (f, n) = self.front(p);
            if f < 0.0 {
                let lip = 1.0 - ramp(0.0, 10.0, -f);
                c = mix(WHITE, [0.835, 0.859, 0.910], down);
                c = mix(c, [0.62, 0.66, 0.76], 0.35 * lip * (1.0 - shine(n)));
                c = mix(c, WHITE, (1.0 - ramp(0.0, 4.0, -f)) * shine(n));
            }
        }
        [c[0], c[1], c[2], 1.0]
    }
}

/// The owl of the menu bar in one colour: the line around its head, two rings and a beak.
fn mono(head: &[Point], p: Point) -> Rgba {
    let eye = |x: f32| (round(p, [x, 8.2], 1.75).0).abs() < 0.6;
    let on =
        distance(head, p).0.abs() < 0.68 || eye(6.3) || eye(11.7) || distance(&BEAK, p).0 < 0.0;
    [0.0, 0.0, 0.0, f32::from(u8::from(on))]
}

fn raster(n: u32, f: impl Fn(Point) -> Rgba + Sync) -> Vec<u8> {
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
                    ((v as f32 + (o as f32 + 0.5) / s as f32) / n as f32 - 0.5) * CANVAS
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

pub fn app_png(n: u32) -> Vec<u8> {
    let g = Glass::new();
    // Small sizes get a slightly larger owl, so that its eyes stay open.
    let k = if n <= 32 { 1.14 } else { 1.0 };
    let paint = |p: Point| {
        if k > 1.0 && plate(p).0 < -60.0 {
            g.color([p[0] / k, p[1] / k])
        } else {
            g.color(p)
        }
    };
    encode(n, &raster(n, paint)).unwrap_or_default()
}

/// The menu bar item; macOS tints it.
pub fn menu_png(n: u32) -> Vec<u8> {
    let head = head(12);
    let k = MENU / CANVAS;
    let at = |p: Point| mono(&head, [p[0] * k + MENU / 2.0, p[1] * k + MENU / 2.0]);
    encode(n, &raster(n, at)).unwrap_or_default()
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
