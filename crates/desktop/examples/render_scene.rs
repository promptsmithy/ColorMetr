//! Renders assets/scene.jpg, the test picture of the comparison view:
//! `cargo run --release -p colormetr-desktop --example render_scene`
//!
//! It is computed from scratch, so there is no photo licence to respect. It
//! covers what makes colour errors visible: sky, snow, greenery, wood, skin
//! tones, neutral greys and dark shadows.

use std::ops::{Add, Mul, Sub};

#[derive(Clone, Copy)]
struct V(f32, f32, f32);
impl Add for V {
    type Output = V;
    fn add(self, o: V) -> V {
        V(self.0 + o.0, self.1 + o.1, self.2 + o.2)
    }
}
impl Sub for V {
    type Output = V;
    fn sub(self, o: V) -> V {
        V(self.0 - o.0, self.1 - o.1, self.2 - o.2)
    }
}
impl Mul<f32> for V {
    type Output = V;
    fn mul(self, k: f32) -> V {
        V(self.0 * k, self.1 * k, self.2 * k)
    }
}
impl Mul for V {
    type Output = V;
    fn mul(self, o: V) -> V {
        V(self.0 * o.0, self.1 * o.1, self.2 * o.2)
    }
}
impl V {
    fn dot(self, o: V) -> f32 {
        self.0 * o.0 + self.1 * o.1 + self.2 * o.2
    }
    fn unit(self) -> V {
        self * (1.0 / self.dot(self).sqrt())
    }
    fn reflect(self, n: V) -> V {
        self - n * (2.0 * self.dot(n))
    }
    fn mix(self, o: V, t: f32) -> V {
        self * (1.0 - t) + o * t
    }
}

fn step(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn hash(x: i32, y: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77);
    h = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D);
    h = (h ^ (h >> 12)).wrapping_mul(0x297A_2D39);
    ((h ^ (h >> 15)) & 0xFF_FFFF) as f32 / 16_777_215.0
}

fn noise(x: f32, y: f32) -> f32 {
    let (ix, iy) = (x.floor(), y.floor());
    let (fx, fy) = (x - ix, y - iy);
    let (u, v) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let (i, j) = (ix as i32, iy as i32);
    let a = hash(i, j) * (1.0 - u) + hash(i + 1, j) * u;
    let b = hash(i, j + 1) * (1.0 - u) + hash(i + 1, j + 1) * u;
    a * (1.0 - v) + b * v
}

fn fbm(mut x: f32, mut y: f32, octaves: u32) -> f32 {
    let (mut sum, mut amp) = (0.0, 0.5);
    for _ in 0..octaves {
        sum += amp * noise(x, y);
        (x, y) = (1.6 * x + 1.2 * y + 3.1, -1.2 * x + 1.6 * y + 7.7);
        amp *= 0.5;
    }
    sum
}

const SUN: V = V(-0.62, 0.50, -0.32);
const SUNLIGHT: V = V(3.3, 2.85, 2.25);
const SKYLIGHT: V = V(0.42, 0.55, 0.80);

/// Ground without trees.
fn land(x: f32, z: f32, octaves: u32) -> f32 {
    let far = step(30.0, 120.0, z + 0.25 * x.abs());
    let mut ridge = 0.0;
    let (mut px, mut pz, mut amp) = (x * 0.018 + 4.3, z * 0.018 + 1.7, 0.55);
    for _ in 0..octaves {
        ridge += amp * (1.0 - (2.0 * noise(px, pz) - 1.0).abs()).powi(2);
        (px, pz) = (1.6 * px + 1.2 * pz, -1.2 * px + 1.6 * pz);
        amp *= 0.46;
    }
    let shore = 5.0 * (fbm(x * 0.05 + 9.0, z * 0.05, 3) - 0.5) + 0.09 * (z - 34.0) + 0.06 * (x.abs() - 14.0);
    shore.min(5.0) + far * 38.0 * ridge.powf(1.6)
}

/// Height added by trees, and how much of the ground is wooded.
fn trees(x: f32, z: f32, ground: f32) -> f32 {
    let wooded = step(0.5, 1.2, ground) * (1.0 - step(9.0, 15.0, ground + 5.0 * noise(x * 0.2, z * 0.2)));
    let wooded = wooded * step(0.36, 0.5, fbm(x * 0.07, z * 0.07 + 5.0, 3));
    if wooded <= 0.0 {
        return 0.0;
    }
    let (cx, cz) = ((x * 1.1).floor(), (z * 1.1).floor());
    let mut top = 0.0f32;
    for i in -1..=1 {
        for j in -1..=1 {
            let (gx, gz) = (cx as i32 + i, cz as i32 + j);
            let px = (gx as f32 + 0.2 + 0.6 * hash(gx, gz)) / 1.1;
            let pz = (gz as f32 + 0.2 + 0.6 * hash(gz + 71, gx)) / 1.1;
            let tall = 1.3 + 1.5 * hash(gx + 13, gz - 5);
            let d = ((x - px).powi(2) + (z - pz).powi(2)).sqrt();
            // Conifers: a cone with a ragged outline.
            top = top.max(tall * (1.0 - d / (0.24 * tall + 0.12)) + 0.18 * (noise(x * 9.0, z * 9.0) - 0.5));
        }
    }
    top.max(0.0) * wooded
}

fn height(x: f32, z: f32, octaves: u32) -> f32 {
    let g = land(x, z, octaves);
    g + trees(x, z, g)
}

fn march(o: V, d: V, start: f32, end: f32, octaves: u32) -> Option<f32> {
    let mut t = start;
    let mut last = t;
    while t < end {
        let p = o + d * t;
        if p.1 > 48.0 && d.1 > 0.0 {
            return None;
        }
        let gap = p.1 - height(p.0, p.2, octaves);
        if gap < 0.0 {
            let (mut a, mut b) = (last, t);
            for _ in 0..10 {
                let m = (a + b) / 2.0;
                let q = o + d * m;
                if q.1 < height(q.0, q.2, octaves) { b = m } else { a = m }
            }
            return Some(b);
        }
        last = t;
        t += (gap * 0.32).max(0.03 + 0.0012 * t);
    }
    None
}

fn sky(d: V) -> V {
    let up = d.1.max(0.0);
    let mut c = V(0.62, 0.76, 0.92).mix(V(0.10, 0.27, 0.66), step(0.0, 0.55, up).powf(0.7));
    let s = d.dot(SUN.unit()).max(0.0);
    c = c + V(1.0, 0.75, 0.45) * (0.35 * s.powi(8));
    if d.1 > 0.01 {
        let k = 60.0 / (d.1 + 0.04);
        let (x, z) = (d.0 * k * 0.012, d.2 * k * 0.012);
        let n = fbm(x * 1.4 + 2.0, z * 2.2 + 1.0, 7);
        let cover = step(0.50, 0.70, n) * step(0.01, 0.12, d.1);
        let shade = step(0.48, 0.80, fbm(x * 1.4 + 1.93, z * 2.2 + 1.06, 6));
        c = c.mix(V(1.18, 1.12, 1.05).mix(V(0.58, 0.63, 0.72), shade), cover * 0.93);
    }
    c
}

const DECK: f32 = 1.15;
/// Centre x, z, radius, colour, shininess.
const BALLS: [(f32, f32, f32, V, f32); 9] = [
    (-2.55, 4.35, 0.36, V(0.84, 0.84, 0.84), 0.04),
    (-1.75, 4.05, 0.33, V(0.80, 0.52, 0.39), 0.05),
    (-1.02, 4.35, 0.33, V(0.58, 0.31, 0.20), 0.05),
    (-0.32, 4.02, 0.33, V(0.32, 0.155, 0.09), 0.05),
    (0.36, 4.35, 0.33, V(0.095, 0.048, 0.032), 0.06),
    (1.05, 4.05, 0.33, V(0.20, 0.20, 0.20), 0.04),
    (1.78, 4.35, 0.36, V(0.62, 0.035, 0.03), 0.25),
    (2.48, 4.02, 0.31, V(0.86, 0.42, 0.03), 0.12),
    (3.10, 4.45, 0.34, V(0.012, 0.012, 0.014), 0.35),
];

fn ball(o: V, d: V) -> Option<(f32, usize)> {
    let mut best: Option<(f32, usize)> = None;
    for (i, b) in BALLS.iter().enumerate() {
        let c = o - V(b.0, DECK + b.2, b.1);
        let (h, k) = (c.dot(d), c.dot(c) - b.2 * b.2);
        let q = h * h - k;
        if q > 0.0 {
            let t = -h - q.sqrt();
            if t > 0.002 && best.is_none_or(|x| t < x.0) {
                best = Some((t, i));
            }
        }
    }
    best
}

fn on_deck(p: V) -> bool {
    p.2 < 5.2 && p.0.abs() < 6.5
}

/// Soft shadow on the foreground from several points of the sun's disc.
fn near_shadow(p: V, seed: u32) -> f32 {
    let mut lit = 0.0;
    for i in 0..6 {
        let j = |k: i32| (hash(seed as i32 + i * 17, k) - 0.5) * 0.09;
        if ball(p, (SUN.unit() + V(j(1), j(2), j(3))).unit()).is_none() {
            lit += 1.0 / 6.0;
        }
    }
    lit
}

/// Darkening of the deck where balls block the sky.
fn contact(p: V) -> f32 {
    BALLS.iter().fold(1.0, |a, b| {
        let d = ((p.0 - b.0).powi(2) + (p.2 - b.1).powi(2)).sqrt() / b.2;
        a * (1.0 - 0.72 * (-1.3 * d * d).exp())
    })
}

fn wood(p: V) -> (V, f32) {
    let plank = (p.2 * 1.9).floor();
    let edge = (p.2 * 1.9 - plank - 0.5).abs();
    let tone = hash(plank as i32, 7);
    let grain = fbm(p.0 * 1.3 + tone * 50.0, p.2 * 46.0, 5);
    let rings = (0.5 + 0.5 * ((p.2 * 60.0 + 9.0 * fbm(p.0 * 0.8 + tone * 9.0, p.2 * 5.0, 3)) * 1.1).sin()) * 0.22;
    let c = V(0.40, 0.215, 0.10).mix(V(0.20, 0.095, 0.042), (grain + rings).clamp(0.0, 1.0)) * (0.75 + 0.5 * tone);
    (c, 1.0 - 0.9 * step(0.465, 0.492, edge))
}

fn ground(p: V, d: V, t: f32) -> V {
    let e = 0.02 + 0.0012 * t;
    let h = |x: f32, z: f32| height(x, z, 8);
    let n = V(
        h(p.0 - e, p.2) - h(p.0 + e, p.2),
        2.0 * e,
        h(p.0, p.2 - e) - h(p.0, p.2 + e),
    )
    .unit();
    let bare = land(p.0, p.2, 8);
    let tree = trees(p.0, p.2, bare);
    let speck = fbm(p.0 * 2.3, p.2 * 2.3, 4);
    let rock = V(0.21, 0.19, 0.175).mix(V(0.36, 0.33, 0.30), speck);
    let grass = V(0.075, 0.155, 0.025).mix(V(0.25, 0.27, 0.055), fbm(p.0 * 0.25, p.2 * 0.25, 5));
    let mut c = rock.mix(
        grass,
        step(0.55, 0.8, n.1) * (1.0 - step(9.0, 15.0, bare + 5.0 * speck)),
    );
    c = c.mix(V(0.42, 0.35, 0.24), 1.0 - step(0.12, 0.45, bare));
    c = c.mix(
        V(0.86, 0.89, 0.94),
        step(15.0, 20.0, bare + 7.0 * speck) * step(0.42, 0.68, n.1),
    );
    if tree > 0.03 {
        let kind = hash((p.0 * 1.1).floor() as i32, (p.2 * 1.1).floor() as i32);
        c = V(0.022, 0.062, 0.018).mix(V(0.085, 0.135, 0.022), 0.75 * kind + 0.25 * speck) * (0.45 + 0.5 * tree);
    }
    let sun = SUN.unit();
    let lit = if march(p + n * 0.06, sun, 0.08, 70.0, 5).is_some() {
        0.0
    } else {
        n.dot(sun).max(0.0)
    };
    let c = c * (SUNLIGHT * lit + SKYLIGHT * (0.35 + 0.4 * n.1) + V(0.10, 0.09, 0.06));
    let haze = 1.0 - (-t * 0.0032).exp();
    c.mix(
        V(0.56, 0.69, 0.86) + V(0.25, 0.17, 0.08) * d.dot(sun).max(0.0).powi(4),
        haze,
    )
}

fn distant(o: V, d: V, bounce: bool, start: f32) -> V {
    let land = march(o, d, start, 330.0, 8);
    let lake = (d.1 < 0.0)
        .then(|| -o.1 / d.1)
        .filter(|t| *t > 0.0 && land.is_none_or(|l| *t < l));
    if let (Some(t), true) = (lake, bounce) {
        let p = o + d * t;
        let size = 0.055 / (1.0 + t * 0.035);
        let r = |x: f32, z: f32| fbm(x * 1.1, z * 3.4, 4);
        let n = V(
            (r(p.0, p.2) - r(p.0 + 0.1, p.2)) * size * 9.0,
            1.0,
            (r(p.0, p.2) - r(p.0, p.2 + 0.1)) * size * 9.0,
        )
        .unit();
        let mut m = d.reflect(n);
        m.1 = m.1.abs().max(0.004);
        let fresnel = 0.03 + 0.97 * (1.0 - (-d.dot(n)).clamp(0.0, 1.0)).powi(5);
        let deep = V(0.012, 0.075, 0.085).mix(V(0.10, 0.20, 0.15), step(-1.4, 0.0, land_at(p)));
        return deep.mix(
            distant(V(p.0, 0.02, p.2), m.unit(), false, 0.3),
            fresnel.clamp(0.0, 0.92),
        );
    }
    match land {
        Some(t) => ground(o + d * t, d, t),
        None => sky(d),
    }
}

fn land_at(p: V) -> f32 {
    land(p.0, p.2, 3)
}

fn trace(o: V, d: V, seed: u32) -> V {
    let sun = SUN.unit();
    let deck = (d.1 < 0.0)
        .then(|| (DECK - o.1) / d.1)
        .filter(|t| *t > 0.0 && on_deck(o + d * *t));
    if let Some((t, i)) = ball(o, d).filter(|b| deck.is_none_or(|k| b.0 < k)) {
        let p = o + d * t;
        let b = &BALLS[i];
        let n = (p - V(b.0, DECK + b.2, b.1)).unit();
        let m = d.reflect(n);
        // Light bounced up from the warm wood, and skylight from above.
        let fill = SKYLIGHT * (0.45 + 0.45 * n.1) + V(0.34, 0.18, 0.08) * (0.5 - 0.5 * n.1);
        let low = step(0.0, 0.5, p.1 - DECK);
        let lit = n.dot(sun).max(0.0) * near_shadow(p + n * 0.004, seed);
        let mut c = b.3 * (SUNLIGHT * lit + fill * (0.35 + 0.65 * low));
        let fresnel = b.4 * (0.25 + 0.75 * (1.0 + d.dot(n)).clamp(0.0, 1.0).powi(4));
        let mirror = if m.1 > 0.0 { sky(m) } else { V(0.22, 0.12, 0.06) };
        c = c + mirror * fresnel;
        return c + SUNLIGHT * (lit.min(1.0) * b.4 * 1.6 * m.dot(sun).max(0.0).powi(90));
    }
    if let Some(t) = deck {
        let p = o + d * t;
        let (c, gap) = wood(p);
        let light = SUNLIGHT * (sun.1 * near_shadow(p + V(0.0, 0.003, 0.0), seed)) + SKYLIGHT * (0.85 * contact(p));
        return c * light * gap;
    }
    distant(o, d, true, 6.0)
}

fn encode(x: f32) -> u8 {
    // Filmic curve: soft highlights, deep but open shadows.
    let x = x * 0.56;
    let y = ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0.0, 1.0);
    let s = if y <= 0.0031308 {
        12.92 * y
    } else {
        1.055 * y.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0 + 0.5) as u8
}

fn main() {
    let (w, h) = (1920usize, 1080usize);
    let samples = 3u32;
    let mut pixels = vec![0u8; w * h * 3];
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().saturating_sub(1).max(1));
    let rows: Vec<_> = pixels.chunks_mut(w * 3).enumerate().collect();
    let queue = std::sync::Mutex::new(rows.into_iter());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let next = queue.lock().unwrap().next();
                    let Some((y, row)) = next else { return };
                    for x in 0..w {
                        let mut sum = V(0.0, 0.0, 0.0);
                        for i in 0..samples * samples {
                            let sx = x as f32 + ((i % samples) as f32 + 0.5) / samples as f32;
                            let sy = y as f32 + ((i / samples) as f32 + 0.5) / samples as f32;
                            let u = (sx - w as f32 / 2.0) / h as f32;
                            let v = 0.5 - sy / h as f32;
                            let d = V(u * 0.95, v * 0.95 - 0.085, 1.0).unit();
                            let c = trace(V(0.2, 2.75, 0.0), d, (y * w + x) as u32 * 9 + i);
                            // Limit single bright samples, for clean edges.
                            sum = sum + V(c.0.min(4.0), c.1.min(4.0), c.2.min(4.0));
                        }
                        let c = sum * (1.0 / (samples * samples) as f32);
                        row[x * 3..x * 3 + 3].copy_from_slice(&[encode(c.0), encode(c.1), encode(c.2)]);
                    }
                }
            });
        }
    });
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/scene.jpg");
    let file = std::io::BufWriter::new(std::fs::File::create(out).expect("create picture"));
    image::codecs::jpeg::JpegEncoder::new_with_quality(file, 92)
        .encode(&pixels, w as u32, h as u32, image::ExtendedColorType::Rgb8)
        .expect("write picture");
}
