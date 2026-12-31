//! Averages the middle of an unprocessed (Bayer) sensor image.

use colormetr_core::math::Mat3;
use std::time::Duration;

/// Rows and columns of tiles used to check that the patch fills the area.
const TILES: usize = 4;

/// Above this share of the reported range, pixels count as overexposed.
pub const CLIP_LEVEL: f64 = 0.8;

pub struct Bayer<'a> {
    pub data: &'a [u16],
    pub width: usize,
    pub height: usize,
    /// Row length in pixels, including padding.
    pub stride: usize,
    /// Colour (0 red, 1 green, 2 blue) of the 2x2 cell: top-left, top-right, bottom-left, bottom-right.
    pub cell: [usize; 4],
    pub black: f64,
    pub white: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stats {
    /// Mean red, green, blue; 0 is black and 1 is sensor saturation.
    pub mean: [f64; 3],
    /// Share of pixels at or near saturation.
    pub clipped: f64,
    /// Brightest tile divided by darkest tile.
    pub spread: f64,
}

pub fn center_stats(b: &Bayer) -> Option<Stats> {
    let range = b.white - b.black;
    // Even tile size, so every tile starts on the same colour.
    let tile = b.width.min(b.height) * 12 / 100 / TILES / 2 * 2;
    if range <= 0.0 || tile < 2 || b.stride < b.width || b.data.len() < b.stride * (b.height - 1) + b.width {
        return None;
    }
    let side = tile * TILES;
    let (x0, y0) = ((b.width - side) / 2 / 2 * 2, (b.height - side) / 2 / 2 * 2);
    // Real sensors stop short of the white level they report: an iPhone 15 Pro
    // Max flattens out at 85% of it.
    let limit = b.black + CLIP_LEVEL * range;
    let mut total = [0.0; 3];
    let mut clipped = 0usize;
    let (mut lo, mut hi) = (f64::MAX, f64::MIN);
    for t in 0..TILES * TILES {
        let (tx, ty) = (x0 + t % TILES * tile, y0 + t / TILES * tile);
        let mut sum = [0u64; 3];
        for y in ty..ty + tile {
            for x in tx..tx + tile {
                let v = b.data[y * b.stride + x];
                sum[b.cell[(y & 1) * 2 + (x & 1)]] += v as u64;
                clipped += (v as f64 >= limit) as usize;
            }
        }
        let quarter = (tile * tile / 4) as f64;
        let mean = [
            sum[0] as f64 / quarter,
            sum[1] as f64 / quarter / 2.0,
            sum[2] as f64 / quarter,
        ];
        let mean = mean.map(|m| (m - b.black) / range);
        (lo, hi) = (lo.min(mean[1]), hi.max(mean[1]));
        for c in 0..3 {
            total[c] += mean[c] / (TILES * TILES) as f64;
        }
    }
    Some(Stats {
        mean: total,
        clipped: clipped as f64 / (side * side) as f64,
        spread: if lo > 0.0 { hi / lo } else { f64::INFINITY },
    })
}

/// One photo, reduced to what a measurement needs.
#[derive(Clone, Debug)]
#[cfg_attr(test, allow(dead_code))]
pub struct Shot {
    pub stats: Stats,
    pub matrix: Option<Mat3>,
    /// Exposure time recorded in the photo itself.
    pub seconds: Option<f64>,
    /// Image size, pixel format and sensor levels.
    pub details: String,
}

/// Whether a photo's recorded time is the exact time `exact`, just rounded.
/// Photos store times as 1/n of a second, so 225 ms (1/4.4) becomes 250 ms (1/4).
fn is_rounded(recorded: f64, exact: f64) -> bool {
    (recorded / exact - 1.0).abs() < 0.05 || (1.0 / recorded - 1.0 / exact).abs() <= 0.51
}

/// The best known exposure time: the camera's exact one, unless the photo
/// clearly was taken with another.
pub fn exposure(recorded: Option<f64>, camera: f64) -> f64 {
    match recorded {
        Some(t) if !is_rounded(t, camera) => t,
        _ => camera,
    }
}

/// Photos taken before giving up on a stable reading.
const MAX_SHOTS: u32 = 6;

fn agree(a: &Shot, b: &Shot) -> bool {
    a.stats
        .mean
        .iter()
        .zip(b.stats.mean)
        .all(|(x, y)| (x - y).abs() <= 0.03 * x.abs().max(y.abs()) + 0.002)
}

/// Takes photos until one can be trusted, and returns it with the number taken.
///
/// After an exposure change, the camera may still deliver a photo with the
/// previous exposure. So a photo must record roughly the exposure asked for,
/// and after a change two photos in a row must also agree.
pub fn steady(
    wanted: f64,
    changed: bool,
    mut shoot: impl FnMut() -> Result<Shot, String>,
) -> Result<(Shot, u32), String> {
    let right = |s: &Shot| {
        s.seconds
            .is_none_or(|t| (t / wanted - 1.0).abs() < 0.2 || is_rounded(t, wanted))
    };
    let mut last = shoot()?;
    if !changed && right(&last) {
        return Ok((last, 1));
    }
    let mut stable = false;
    for n in 2..=MAX_SHOTS {
        let shot = shoot()?;
        stable = agree(&last, &shot);
        last = shot;
        if stable && right(&last) {
            return Ok((last, n));
        }
    }
    // The camera settled on another exposure. That is fine if we know which.
    if stable && last.seconds.is_some() {
        return Ok((last, MAX_SHOTS));
    }
    Err("The camera did not give a steady reading. Keep the phone still and try again.".into())
}

/// Patches with at least this exposure (seconds) are read three times.
#[cfg_attr(test, allow(dead_code))]
pub const DARK: f64 = 0.1;

/// How long to wait until a photo in the camera's memory cannot show the last
/// patch any more. The PC waits half a second itself before it asks.
pub fn stale_for(seconds: f64) -> Duration {
    // The newest finished photo began up to two exposures ago.
    Duration::from_secs_f64((2.0 * seconds + 0.1 - 0.4).max(0.0))
}

/// The middle value of each colour; with two, their average.
pub fn middle(all: &[[f64; 3]]) -> [f64; 3] {
    std::array::from_fn(|c| {
        let mut v: Vec<f64> = all.iter().map(|x| x[c]).collect();
        v.sort_by(f64::total_cmp);
        let n = v.len();
        (v[(n - 1) / 2] + v[n / 2]) / 2.0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_photos_do_not_count() {
        assert_eq!(
            middle(&[[1.0, 5.0, 2.0], [9.0, 4.0, 2.0], [2.0, 4.5, 2.0]]),
            [2.0, 4.5, 2.0]
        );
        assert_eq!(middle(&[[1.0; 3], [2.0; 3]]), [1.5; 3]);
        assert_eq!(middle(&[[1.0; 3]]), [1.0; 3]);
        assert_eq!(stale_for(1.0 / 120.0), Duration::ZERO);
        assert!(stale_for(0.5) > Duration::from_millis(600));
    }

    const RGGB: [usize; 4] = [0, 1, 1, 2];
    const GBRG: [usize; 4] = [1, 2, 0, 1];

    fn image(cell: [usize; 4], rgb: [u16; 3], shade: impl Fn(usize) -> f64) -> Vec<u16> {
        let (stride, height) = (416, 300);
        (0..stride * height)
            .map(|i| {
                let (x, y) = (i % stride, i / stride);
                528 + (rgb[cell[(y & 1) * 2 + (x & 1)]] as f64 * shade(x)) as u16
            })
            .collect()
    }

    fn stats(data: &[u16], cell: [usize; 4]) -> Stats {
        center_stats(&Bayer {
            data,
            width: 400,
            height: 300,
            stride: 416,
            cell,
            black: 528.0,
            white: 4095.0,
        })
        .unwrap()
    }

    #[test]
    fn separates_colours_and_removes_black_level() {
        for cell in [RGGB, GBRG] {
            let s = stats(&image(cell, [1000, 2000, 500], |_| 1.0), cell);
            for (got, want) in s.mean.iter().zip([1000.0, 2000.0, 500.0]) {
                assert!((got - want / 3567.0).abs() < 1e-9);
            }
            assert_eq!((s.clipped, s.spread), (0.0, 1.0));
        }
    }

    #[test]
    fn notices_clipping_and_a_half_covered_target() {
        assert!((stats(&image(RGGB, [100, 3567, 100], |_| 1.0), RGGB).clipped - 0.5).abs() < 1e-9);
        assert!(stats(&image(RGGB, [900; 3], |x| if x < 200 { 1.0 } else { 0.2 }), RGGB).spread > 4.0);
    }

    #[test]
    fn refuses_truncated_images() {
        let b = Bayer {
            data: &[0; 100],
            width: 400,
            height: 300,
            stride: 416,
            cell: RGGB,
            black: 0.0,
            white: 1.0,
        };
        assert!(center_stats(&b).is_none());
    }

    fn shot(level: f64, seconds: Option<f64>) -> Shot {
        let stats = Stats {
            mean: [level; 3],
            clipped: 0.0,
            spread: 1.0,
        };
        Shot {
            stats,
            matrix: None,
            seconds,
            details: String::new(),
        }
    }

    fn run(wanted: f64, changed: bool, shots: &[(f64, Option<f64>)]) -> Result<(f64, u32), String> {
        let mut i = shots.iter().chain(std::iter::repeat(shots.last().unwrap()));
        steady(wanted, changed, || Ok(i.next().map(|s| shot(s.0, s.1)).unwrap())).map(|(s, n)| (s.stats.mean[0], n))
    }

    #[test]
    fn stale_exposures_are_retaken() {
        // Values from a real log: 49.8 ms was asked for, the photo had 33.1 ms.
        let (old, new) = (0.0331, 0.0498);
        assert_eq!(
            run(new, true, &[(0.276, Some(old)), (0.415, Some(new))]).unwrap(),
            (0.415, 3)
        );
        // The same when the photo records nothing, or claims the new exposure.
        assert_eq!(run(new, true, &[(0.276, None), (0.415, None)]).unwrap(), (0.415, 3));
        assert_eq!(
            run(new, true, &[(0.276, Some(new)), (0.415, Some(new))]).unwrap(),
            (0.415, 3)
        );
        // Black: nearly nothing at 8 ms, clearly more at 500 ms.
        assert_eq!(run(0.5, true, &[(0.0024, None), (0.14, None)]).unwrap(), (0.14, 3));
    }

    #[test]
    fn no_time_is_wasted_and_endless_changes_are_reported() {
        assert_eq!(run(0.01, false, &[(0.5, Some(0.01))]).unwrap().1, 1);
        assert_eq!(run(0.01, true, &[(0.5, Some(0.01))]).unwrap().1, 2);
        // Settled on a different, but known, exposure.
        assert_eq!(run(0.01, true, &[(0.5, Some(0.02))]).unwrap().1, MAX_SHOTS);
        let mut level = 0.1;
        let flicker = || {
            level += 0.1;
            Ok(shot(level, None))
        };
        assert!(steady(0.01, true, flicker).is_err());
    }

    #[test]
    fn notices_a_sensor_that_saturates_early() {
        // 85% of the reported range, as seen on a real iPhone.
        assert_eq!(stats(&image(RGGB, [3040; 3], |_| 1.0), RGGB).clipped, 1.0);
    }

    #[test]
    fn rounded_times_use_the_exact_one_but_stale_times_do_not() {
        // Recorded and exact times from a real log.
        for (photo, camera) in [
            (0.25, 0.225),
            (1.0 / 47.0, 0.0215),
            (1.0 / 9.0, 0.1109),
            (1.0 / 120.0, 0.0083),
        ] {
            assert_eq!(exposure(Some(photo), camera), camera);
        }
        for (photo, camera) in [(1.0 / 30.0, 0.0498), (1.0 / 120.0, 0.4997), (1.0 / 120.0, 0.0215)] {
            assert_eq!(exposure(Some(photo), camera), photo);
        }
        assert_eq!(exposure(None, 0.1), 0.1);
    }
}
