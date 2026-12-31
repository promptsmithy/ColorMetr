//! Turns camera readings into a per-channel correction table.
//!
//! The grey-ramp part works directly in the camera's own colour space: each
//! grey is decomposed into the display's measured red, green and blue. The
//! camera's colour matrix cancels out there, so tone and grey tracking do not
//! depend on how well the phone "sees" colour. Only the absolute white point
//! needs the matrix, which is why it is optional.

use crate::math::{self, Mat3, Vec3};
use crate::profile::Profile;
use serde::{Deserialize, Serialize};

/// Grey levels measured before calibrating (white and black are separate).
pub const GRAY_LEVELS: [u8; 17] = [
    240, 224, 208, 192, 176, 160, 144, 128, 112, 96, 80, 64, 48, 32, 24, 16, 10,
];
/// Shorter list used for the before/after check.
pub const VERIFY_LEVELS: [u8; 9] = [224, 192, 160, 128, 96, 64, 48, 32, 16];

/// No channel is dimmed below this, so a bad reading cannot wreck the picture.
pub const MIN_GAIN: f64 = 0.70;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Curve {
    Gamma22,
    Srgb,
}

impl Curve {
    pub fn linear(self, v: f64) -> f64 {
        match self {
            Curve::Gamma22 => v.max(0.0).powf(2.2),
            Curve::Srgb if v <= 0.04045 => v.max(0.0) / 12.92,
            Curve::Srgb => ((v + 0.055) / 1.055).powf(2.4),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WhiteTarget {
    /// Keep the display's own white; only even out greys and gamma.
    Native,
    /// Move white towards D65 using the phone's colour matrix (approximate).
    D65,
}

/// Which red, green and blue to aim for. Weak ones cannot be made stronger.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Colours {
    /// What nearly everything is made for.
    #[default]
    Srgb,
    /// Display P3, the colours of Apple's screens.
    P3,
    /// Leave them as they are.
    Own,
}

impl Colours {
    /// Strength of its red, green and blue compared with sRGB.
    pub fn strength(self) -> [f64; 3] {
        match self {
            Colours::P3 => std::array::from_fn(|c| {
                let [x, y] = math::P3[c];
                math::strength(c, [x / y, 1.0, (1.0 - x - y) / y]).expect("a constant")
            }),
            _ => [1.0; 3],
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Colours::P3 => "Display P3",
            _ => "sRGB",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Options {
    pub colours: Colours,
    pub curve: Curve,
    pub white: WhiteTarget,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            colours: Colours::Srgb,
            curve: Curve::Gamma22,
            white: WhiteTarget::D65,
        }
    }
}

/// Per-channel table with 256 16-bit entries, as graphics cards expect.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ramp(pub [Vec<u16>; 3]);

impl Ramp {
    pub fn identity() -> Self {
        Ramp(std::array::from_fn(|_| (0..256).map(|i| (i * 257) as u16).collect()))
    }

    /// True when every channel has 256 non-decreasing entries and a usable range.
    pub fn is_valid(&self) -> bool {
        self.0
            .iter()
            .all(|c| c.len() == 256 && c.windows(2).all(|w| w[0] <= w[1]) && c[255] > 0x7000 && c[0] < 0x4000)
    }

    /// The same correction with a weaker signal; 1 changes nothing.
    pub fn dimmed(&self, factor: f64) -> Self {
        if factor >= 1.0 {
            return self.clone();
        }
        Ramp(
            self.0
                .each_ref()
                .map(|c| c.iter().map(|x| (*x as f64 * factor).round() as u16).collect()),
        )
    }

    /// Output (0..1) for any input (0..1).
    pub fn at(&self, rgb: Vec3) -> Vec3 {
        std::array::from_fn(|c| {
            let x = rgb[c].clamp(0.0, 1.0) * 255.0;
            let i = (x as usize).min(254);
            let (a, b) = (self.0[c][i] as f64, self.0[c][i + 1] as f64);
            (a + (b - a) * (x - i as f64)) / 65535.0
        })
    }

    /// Output (0..1) for an 8-bit input.
    pub fn apply(&self, rgb: [u8; 3]) -> Vec3 {
        std::array::from_fn(|c| self.0[c][rgb[c] as usize] as f64 / 65535.0)
    }
}

/// Colours at least this strong are toned down. The camera is only good to
/// about 10%, so less than that may not be real.
pub const TOO_STRONG: f64 = 1.10;

/// A colour the camera sees at least this strong is stronger than sRGB.
pub const SURELY_STRONG: f64 = 1.08;

/// Signal (0..1) for linear light in the sRGB curve.
pub fn srgb_signal(lin: f64) -> f64 {
    if lin <= 0.0031308 {
        12.92 * lin.max(0.0)
    } else {
        1.055 * lin.min(1.0).powf(1.0 / 2.4) - 0.055
    }
}

/// What the graphics card makes of a colour (0..1) with a mixing matrix.
pub fn mixed(mix: &Mat3, rgb: Vec3) -> Vec3 {
    math::mul(mix, rgb.map(|v| Curve::Srgb.linear(v))).map(srgb_signal)
}

/// Everything measured with no correction applied. Values are linear camera
/// RGB, already normalised for exposure.
#[derive(Clone, Debug)]
pub struct Measurements {
    pub black: Vec3,
    pub white: Vec3,
    pub primaries: [Vec3; 3],
    pub grays: Vec<(u8, Vec3)>,
    /// XYZ (D65) -> camera RGB, from the phone's own RAW metadata.
    pub camera: Option<Mat3>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Quality {
    /// RMS deviation from the target tone curve, percent of signal.
    pub tone_error: f64,
    /// RMS colour cast in greys relative to the target white, percent of signal.
    pub tint_error: f64,
    /// Estimated white colour temperature, if the camera matrix is known.
    pub white_cct: Option<f64>,
}

impl Quality {
    pub fn total(&self) -> f64 {
        self.tone_error.hypot(self.tint_error)
    }
}

/// Display model recovered from the measurements.
#[derive(Clone, Debug)]
pub struct Model {
    to_channels: Mat3,
    black: Vec3,
    white_channels: Vec3,
    camera: Option<Mat3>,
    camera_inv: Option<Mat3>,
    /// Camera RGB of anything on this display -> XYZ, from the colours the
    /// monitor says it has. Better than the camera's own matrix.
    known: Option<Mat3>,
    /// Per channel: (signal, response^(1/2.2)), increasing in both.
    nodes: [Vec<(f64, f64)>; 3],
    gains: Vec3,
    opts: Options,
    pub gain_limited: bool,
}

fn enc(x: f64) -> f64 {
    x.max(0.0).powf(1.0 / 2.2)
}

/// Too close to sRGB for a phone camera to say how it differs.
pub fn near_srgb(strength: &[f64; 3]) -> bool {
    strength.iter().all(|s| (0.85..TOO_STRONG).contains(s))
}

impl Model {
    pub fn new(m: &Measurements, opts: Options) -> Result<Self, String> {
        let all = [m.black, m.white]
            .into_iter()
            .chain(m.primaries)
            .chain(m.grays.iter().map(|g| g.1));
        if all.flatten().any(|x| !x.is_finite()) {
            return Err("The phone sent invalid readings.".into());
        }
        if (0..3).any(|c| m.white[c] - m.black[c] < 0.5 * m.white[c].abs() || m.white[c] <= 0.0) {
            return Err("Too much room light on the screen. Dim the room and try again.".into());
        }
        let p = m.primaries.map(|p| math::sub(p, m.black));
        let to_channels = math::invert(&math::from_columns(p[0], p[1], p[2]))
            .ok_or("Red, green and blue could not be told apart. Is the camera on the coloured patch?")?;
        let white_channels = math::mul(&to_channels, math::sub(m.white, m.black));
        // 1.0 means the primaries add up to white, as they should.
        if white_channels.iter().any(|w| !(0.6..1.6).contains(w)) {
            return Err(
                "Red, green and blue do not add up to white. Turn off HDR, dynamic contrast and \
                        \"vivid\" picture modes, then try again."
                    .into(),
            );
        }

        // An unusable matrix means "native white only", not garbage colours.
        let camera_inv = m.camera.as_ref().and_then(math::invert);
        let camera = m.camera.filter(|_| camera_inv.is_some());

        let mut gains = [1.0; 3];
        let mut gain_limited = false;
        if let (WhiteTarget::D65, Some(cam)) = (opts.white, &camera) {
            let t = math::mul(&to_channels, math::mul(cam, math::D65));
            let rel: Vec3 = std::array::from_fn(|c| t[c] / white_channels[c]);
            let max = rel.iter().cloned().fold(f64::MIN, f64::max);
            if max.is_finite() && max > 0.0 {
                gains = rel.map(|g| g / max);
                gain_limited = gains.iter().any(|g| *g < MIN_GAIN);
                gains = gains.map(|g| g.max(MIN_GAIN));
            }
        }

        let mut grays = m.grays.clone();
        grays.sort_by_key(|g| g.0);
        let nodes = std::array::from_fn(|c| {
            let mut n = vec![(0.0, 0.0)];
            for (level, raw) in &grays {
                let lin = math::mul(&to_channels, math::sub(*raw, m.black))[c] / white_channels[c];
                let prev = n.last().unwrap().1;
                // Noise can make neighbouring darks swap; keep the curve increasing.
                n.push((*level as f64 / 255.0, enc(lin).clamp(prev + 1e-4, 0.999)));
            }
            n.push((1.0, 1.0));
            n
        });
        Ok(Model {
            to_channels,
            black: m.black,
            white_channels,
            camera,
            camera_inv,
            known: None,
            nodes,
            gains,
            opts,
            gain_limited,
        })
    }

    /// Signal that makes channel `c` emit `lin` (0..1) of its maximum.
    fn drive(&self, c: usize, lin: f64) -> f64 {
        let y = enc(lin);
        let n = &self.nodes[c];
        let i = n.partition_point(|p| p.1 < y).clamp(1, n.len() - 1);
        let ((x0, y0), (x1, y1)) = (n[i - 1], n[i]);
        if y1 <= y0 {
            return x1;
        }
        (x0 + (x1 - x0) * (y - y0) / (y1 - y0)).clamp(0.0, 1.0)
    }

    pub fn ramp(&self) -> Ramp {
        Ramp(std::array::from_fn(|c| {
            let mut last = 0u16;
            (0..256)
                .map(|i| {
                    let lin = self.gains[c] * self.opts.curve.linear(i as f64 / 255.0);
                    last = last.max((self.drive(c, lin) * 65535.0).round() as u16);
                    last
                })
                .collect()
        }))
    }

    pub fn has_camera_matrix(&self) -> bool {
        self.camera.is_some()
    }

    /// Uses the red, green and blue (CIE xy) the monitor says it has, if that
    /// can be true. Many monitors send standard values, or are in a mode with
    /// other colours, such as sRGB. White stays as the camera sees it, because
    /// it depends on the monitor's settings.
    ///
    /// Cameras tend to see the pure colours of wide gamut panels too weak: an
    /// iPhone 15 Pro Max reads one in its sRGB mode as 0.94, 0.90 and 0.87. So
    /// one colour seen clearly stronger than sRGB already proves that the
    /// monitor is not limited to it, and then the others may read weaker.
    pub fn use_known(&mut self, m: &Measurements, xy: [[f64; 2]; 3]) -> Result<(), String> {
        let inv = self.camera_inv.ok_or("the camera gave no colour data")?;
        let bad = || "they make no sense".to_string();
        let pure = xy.map(|[x, y]| [x / y, 1.0, (1.0 - x - y) / y]);
        let mut off = [0.0; 3];
        let (mut seen, mut says) = ([0.0; 3], [0.0; 3]);
        for c in 0..3 {
            let light = math::mul(&inv, math::sub(m.primaries[c], m.black));
            off[c] = math::distance(light, pure[c]).ok_or_else(bad)?;
            seen[c] = math::strength(c, light).ok_or_else(bad)?;
            says[c] = math::strength(c, pure[c]).ok_or_else(bad)?;
        }
        let same = (0..3).all(|c| off[c] <= 0.035 && (seen[c] - says[c]).abs() <= 0.08);
        let wide = (0..3).any(|c| says[c] >= TOO_STRONG && seen[c] >= SURELY_STRONG)
            && (0..3).all(|c| off[c] <= 0.09 && (-0.25..=0.05).contains(&(seen[c] - says[c])));
        if !same && !wide {
            return Err(format!(
                "the camera sees strengths {seen:.2?} instead of {says:.2?}, colours {off:.3?} away"
            ));
        }
        // Amounts of the three that make the white the camera sees.
        let white = math::mul(&inv, math::sub(m.white, m.black));
        let own = math::from_columns(pure[0], pure[1], pure[2]);
        let share = math::mul(&math::invert(&own).ok_or_else(bad)?, white);
        if share.iter().any(|s| !s.is_finite() || *s <= 0.0) {
            return Err(bad());
        }
        let light: [Vec3; 3] = std::array::from_fn(|c| pure[c].map(|x| x * share[c] / self.white_channels[c]));
        self.known = Some(math::times(
            &math::from_columns(light[0], light[1], light[2]),
            &self.to_channels,
        ));
        Ok(())
    }

    /// The correction with what a check still found wrong taken out, or `None`
    /// if that gives no usable table. `white` must come from the same pass.
    pub fn refine(&self, ramp: &Ramp, white: Vec3, greys: &[(u8, Vec3)]) -> Option<Ramp> {
        /// Part of the error to remove, so noise is not chased.
        const PART: f64 = 0.8;
        let channels = |raw: Vec3| -> Vec3 {
            let ch = math::mul(&self.to_channels, math::sub(raw, self.black));
            std::array::from_fn(|c| ch[c] / self.white_channels[c] / self.gains[c])
        };
        let w = channels(white);
        let scale = w.iter().sum::<f64>() / 3.0;
        let seen = |raw: Vec3| channels(raw).map(|x| enc(x / scale));
        // No channel can go above its maximum, so the others come down to it.
        let top = seen(white);
        let peak = (0..3)
            .map(|c| top[c] * 65535.0 / ramp.0[c][255].max(1) as f64)
            .fold(1.0, f64::min);
        let mut points: Vec<(f64, Vec3)> = greys
            .iter()
            .copied()
            .chain([(255, white)])
            .map(|(level, raw)| {
                let goal = enc(self.opts.curve.linear(level as f64 / 255.0)) * peak;
                let f = seen(raw).map(|e| (1.0 + PART * (goal / e - 1.0)).clamp(0.9, 1.1));
                (level as f64, f)
            })
            .collect();
        if points.iter().any(|p| p.1.iter().any(|f| !f.is_finite())) {
            return None;
        }
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        let factor = |c: usize, level: f64| {
            let i = points.partition_point(|p| p.0 < level).min(points.len() - 1);
            if i == 0 {
                return points[0].1[c];
            }
            let ((x0, f0), (x1, f1)) = (points[i - 1], points[i]);
            f0[c] + (f1[c] - f0[c]) * (level - x0) / (x1 - x0)
        };
        let new = Ramp(std::array::from_fn(|c| {
            let mut last = 0u16;
            (0..256)
                .map(|i| {
                    let x = (ramp.0[c][i] as f64 * factor(c, i as f64)).round().min(65535.0) as u16;
                    last = last.max(x);
                    last
                })
                .collect()
        }));
        new.is_valid().then_some(new)
    }

    /// Strength of the display's red, green and blue compared with sRGB, if the
    /// camera matrix is known. The gamma table does not change it.
    pub fn strength(&self, primaries: &[Vec3; 3]) -> Option<[f64; 3]> {
        let inv = self.known.as_ref().or(self.camera_inv.as_ref())?;
        let s = |c: usize| math::strength(c, math::mul(inv, math::sub(primaries[c], self.black)));
        Some([s(0)?, s(1)?, s(2)?])
    }

    /// Each channel at full (XYZ), with the correction applied.
    fn corrected(&self, m: &Measurements) -> Option<[Vec3; 3]> {
        let inv = self.known.as_ref().or(self.camera_inv.as_ref())?;
        Some(std::array::from_fn(|c| {
            let light = math::mul(inv, math::sub(m.primaries[c], m.black));
            light.map(|x| x * self.white_channels[c] * self.gains[c])
        }))
    }

    /// What the display looks like with the correction, for other apps. `mix`
    /// has toned down its strong colours.
    ///
    /// Close to sRGB it is called sRGB: the camera's own error, mostly in the
    /// hue of green, is larger than the difference it would report.
    pub fn profile(&self, m: &Measurements, mix: Option<Mat3>) -> Profile {
        let strength = self.strength(&m.primaries);
        let near = strength.is_none_or(|s| near_srgb(&s));
        let own = self.corrected(m);
        let sum: Option<Vec3> = own.map(|o| std::array::from_fn(|i| o.iter().map(|p| p[i]).sum()));
        let primaries = match (mix, self.opts.colours) {
            (None, _) => own.filter(|_| !near),
            // Wide colours, so describe exactly what is left of them.
            (Some(mix), Colours::P3) => own.map(|own| {
                std::array::from_fn(|c| std::array::from_fn(|i| (0..3).map(|k| own[k][i] * mix[k][c]).sum()))
            }),
            (Some(_), _) => None,
        };
        Profile {
            mix,
            primaries,
            white: sum.filter(|w| w.iter().all(|x| *x > 0.0)).unwrap_or(math::D65),
            curve: self.opts.curve,
        }
    }

    /// Matrix for linear RGB that tones down what is stronger than the colours
    /// aimed for, or `None` if nothing is. It only ever mixes a little of the other channels
    /// in, so nothing can clip, and greys are not changed.
    ///
    /// Hue is left alone: phone cameras see the hue of pure colours too poorly.
    pub fn tone_down(&self, m: &Measurements) -> Option<Mat3> {
        if self.opts.colours == Colours::Own {
            return None;
        }
        let aim = self.opts.colours.strength();
        let strength = self.strength(&m.primaries)?;
        let strength: [f64; 3] = std::array::from_fn(|c| strength[c] / aim[c]);
        if strength.iter().all(|s| *s < TOO_STRONG) {
            return None;
        }
        let own = self.corrected(m)?;
        let white: Vec3 = std::array::from_fn(|i| own.iter().map(|p| p[i]).sum());
        let mut goal = own;
        for c in 0..3 {
            if strength[c] > 1.0 {
                goal[c] = math::paler(own[c], 1.0 / strength[c])?;
            }
        }
        let columns = |p: [Vec3; 3]| math::from_columns(p[0], p[1], p[2]);
        // Together they must still make the same white.
        let share = math::mul(&math::invert(&columns(goal))?, white);
        let goal: [Vec3; 3] = std::array::from_fn(|c| goal[c].map(|x| x * share[c]));
        let mix = math::times(&math::invert(&columns(own))?, &columns(goal));
        let mix = mix.map(|row| {
            let row = row.map(|x| x.max(0.0));
            let sum: f64 = row.iter().sum();
            row.map(|x| x / sum)
        });
        // More than this is a bad reading, not a display.
        let sane = (0..3).all(|i| mix[i][i].is_finite() && mix[i][i] > 0.5);
        sane.then_some(mix)
    }

    /// Scores a set of greys. `white` must come from the same pass.
    pub fn quality(&self, white: Vec3, grays: &[(u8, Vec3)]) -> Quality {
        let channels = |raw: Vec3| -> Vec3 {
            let ch = math::mul(&self.to_channels, math::sub(raw, self.black));
            std::array::from_fn(|c| ch[c] / self.white_channels[c] / self.gains[c])
        };
        let w = channels(white);
        let scale = w.iter().sum::<f64>() / 3.0;
        let (mut tone, mut tint) = (0.0, 0.0);
        let steps = grays.iter().copied().chain([(255, white)]);
        for (level, raw) in steps {
            let e = channels(raw).map(|x| enc(x / scale));
            let mean = e.iter().sum::<f64>() / 3.0;
            tone += (mean - enc(self.opts.curve.linear(level as f64 / 255.0))).powi(2);
            tint += e.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / 3.0;
        }
        let n = (grays.len() + 1) as f64;
        let white_cct = self
            .camera_inv
            .as_ref()
            .and_then(|m| math::xy(math::mul(m, math::sub(white, self.black))))
            .map(math::cct)
            .filter(|k| (2000.0..20000.0).contains(k));
        Quality {
            tone_error: 100.0 * (tone / n).sqrt(),
            tint_error: 100.0 * (tint / n).sqrt(),
            white_cct,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IPHONE: Mat3 = [
        [0.9663, -0.3877, -0.1342],
        [-0.4061, 1.2983, 0.0852],
        [-0.1001, 0.2105, 0.4738],
    ];
    const OPTS: Options = Options {
        colours: Colours::Srgb,
        curve: Curve::Gamma22,
        white: WhiteTarget::D65,
    };

    fn real(black: Vec3, white: Vec3, primaries: [Vec3; 3]) -> (Measurements, Model) {
        let m = Measurements {
            black,
            white,
            primaries,
            grays: vec![(128, math::sub(white, black).map(|x| x * 0.22))],
            camera: Some(IPHONE),
        };
        let model = Model::new(&m, OPTS).unwrap();
        (m, model)
    }

    /// Readings of real monitors. The first has a wide gamut and was measured
    /// in its normal and in its sRGB mode.
    #[test]
    fn own_colours_are_used_only_when_they_are_shown() {
        let wide = [[0.675, 0.312], [0.259, 0.666], [0.146, 0.042]];
        let (m, mut normal) = real(
            [0.00030, 0.00084, 0.00071],
            [0.21685, 0.50764, 0.32364],
            [
                [0.15487, 0.04336, 0.00589],
                [0.02498, 0.32810, 0.06386],
                [0.00490, 0.05960, 0.20653],
            ],
        );
        let alone = normal.strength(&m.primaries).unwrap();
        normal.use_known(&m, wide).unwrap();
        let s = normal.strength(&m.primaries).unwrap();
        println!("alone {alone:.3?}, with its own colours {s:.3?}");
        for (s, goal) in s.iter().zip([1.19, 1.21, 1.13]) {
            assert!((s - goal).abs() < 0.01, "{s} {goal}");
        }
        // For Mac colours only its blue is too strong.
        let mut mac = normal.clone();
        mac.opts.colours = Colours::P3;
        let mix = mac.tone_down(&m).unwrap();
        println!("mix for P3 {mix:.4?}");
        let left = mac.profile(&m, Some(mix)).primaries.unwrap();
        let left: [f64; 3] = std::array::from_fn(|c| math::strength(c, left[c]).unwrap());
        println!("left {left:.3?} of {:.3?}", Colours::P3.strength());
        assert!(
            (left[2] - 1.0).abs() < 0.05 && left[0] > 1.12 && left[1] > 1.15,
            "{left:?}"
        );
        mac.opts.colours = Colours::Own;
        assert!(mac.tone_down(&m).is_none());
        // Toned down it has the strength of sRGB, and greys do not change.
        let mix = normal.tone_down(&m).unwrap();
        println!("mix {mix:.4?}");
        assert!(mix.iter().all(|r| (r.iter().sum::<f64>() - 1.0).abs() < 1e-9));
        let own = normal.corrected(&m).unwrap();
        for c in 0..3 {
            let share = mix.map(|row| row[c]);
            let shown: Vec3 = std::array::from_fn(|i| own.iter().zip(share).map(|(o, x)| o[i] * x).sum());
            let now = math::strength(c, shown).unwrap();
            assert!((now - 1.0).abs() < 0.05, "{c}: {now}");
        }

        let (m, mut limited) = real(
            [0.00034, 0.00085, 0.00061],
            [0.21480, 0.50747, 0.29861],
            [
                [0.13469, 0.05241, 0.00982],
                [0.05525, 0.37518, 0.07698],
                [0.00977, 0.05519, 0.18527],
            ],
        );
        let e = limited.use_known(&m, wide).unwrap_err();
        println!("sRGB mode: {e}");
        assert!(limited.tone_down(&m).is_none());

        let (m, mut plain) = real(
            [0.00036, 0.00099, 0.00078],
            [0.21050, 0.51147, 0.29674],
            [
                [0.15343, 0.05864, 0.00820],
                [0.04725, 0.39133, 0.06627],
                [0.00685, 0.05373, 0.21840],
            ],
        );
        plain
            .use_known(&m, [[0.648, 0.332], [0.325, 0.620], [0.155, 0.058]])
            .unwrap();
        assert!(plain.tone_down(&m).is_none());
    }
}
