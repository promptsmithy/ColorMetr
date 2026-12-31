//! Small 3x3 linear algebra and colorimetry helpers.

pub type Vec3 = [f64; 3];
/// Row-major 3x3 matrix.
pub type Mat3 = [[f64; 3]; 3];

/// CIE XYZ of the D65 white point, normalised to Y = 1.
pub const D65: Vec3 = [0.95047, 1.0, 1.08883];

/// Linear sRGB to CIE XYZ.
pub const SRGB: Mat3 = [
    [0.4123908, 0.3575843, 0.1804808],
    [0.2126390, 0.7151687, 0.0721923],
    [0.0193308, 0.1191948, 0.9505322],
];

pub fn times(a: &Mat3, b: &Mat3) -> Mat3 {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum()))
}

pub fn mul(m: &Mat3, v: Vec3) -> Vec3 {
    std::array::from_fn(|r| (0..3).map(|c| m[r][c] * v[c]).sum())
}

pub fn sub(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| a[i] - b[i])
}

pub fn from_columns(a: Vec3, b: Vec3, c: Vec3) -> Mat3 {
    std::array::from_fn(|r| [a[r], b[r], c[r]])
}

/// Inverse, or `None` when the matrix is not finite or close to singular.
pub fn invert(m: &Mat3) -> Option<Mat3> {
    let scale = m.iter().flatten().fold(0.0f64, |a, x| a.max(x.abs()));
    if !scale.is_finite() || scale == 0.0 {
        return None;
    }
    let cof = |r: usize, c: usize| {
        let (r1, r2, c1, c2) = ((r + 1) % 3, (r + 2) % 3, (c + 1) % 3, (c + 2) % 3);
        m[r1][c1] * m[r2][c2] - m[r1][c2] * m[r2][c1]
    };
    let det: f64 = (0..3).map(|c| m[0][c] * cof(0, c)).sum();
    if !det.is_finite() || (det / scale.powi(3)).abs() < 1e-5 {
        return None;
    }
    Some(std::array::from_fn(|r| std::array::from_fn(|c| cof(c, r) / det)))
}

/// CIE xy chromaticity.
pub fn xy(xyz: Vec3) -> Option<[f64; 2]> {
    let s: f64 = xyz.iter().sum();
    (s.is_finite() && s > 0.0).then(|| [xyz[0] / s, xyz[1] / s])
}

/// Position relative to D65 in the CIE 1976 u'v' diagram, where equal
/// distances look about equally different.
fn from_white(xyz: Vec3) -> Option<[f64; 2]> {
    let uv = |v: Vec3| {
        let d = v[0] + 15.0 * v[1] + 3.0 * v[2];
        (d.is_finite() && d > 0.0).then(|| [4.0 * v[0] / d, 9.0 * v[1] / d])
    };
    let (p, w) = (uv(xyz)?, uv(D65)?);
    Some([p[0] - w[0], p[1] - w[1]])
}

/// How different two colours look, whatever their brightness (CIE 1976 u'v').
pub fn distance(a: Vec3, b: Vec3) -> Option<f64> {
    let (a, b) = (from_white(a)?, from_white(b)?);
    Some((a[0] - b[0]).hypot(a[1] - b[1]))
}

/// CIE xy of red, green and blue of Display P3, which Apple's screens show.
pub const P3: [[f64; 2]; 3] = [[0.68, 0.32], [0.265, 0.69], [0.15, 0.06]];

/// The colour (any brightness) `factor` times as far from D65, same hue.
pub fn paler(xyz: Vec3, factor: f64) -> Option<Vec3> {
    let p = from_white(xyz)?;
    let d = D65[0] + 15.0 * D65[1] + 3.0 * D65[2];
    let (u, v) = (4.0 * D65[0] / d + p[0] * factor, 9.0 * D65[1] / d + p[1] * factor);
    (v > 1e-6).then(|| [9.0 * u / (4.0 * v), 1.0, (12.0 - 3.0 * u - 20.0 * v) / (4.0 * v)])
}

/// How far a primary (0 red, 1 green, 2 blue) is from white compared with the
/// same sRGB primary. 1 is as strong as sRGB, more is stronger.
pub fn strength(primary: usize, xyz: Vec3) -> Option<f64> {
    const SRGB: [[f64; 2]; 3] = [[0.64, 0.33], [0.30, 0.60], [0.15, 0.06]];
    let [x, y] = SRGB[primary];
    let goal = from_white([x / y, 1.0, (1.0 - x - y) / y])?;
    let p = from_white(xyz)?;
    Some(p[0].hypot(p[1]) / goal[0].hypot(goal[1]))
}

/// Correlated colour temperature (McCamy). Only meaningful near the white locus.
pub fn cct(xy: [f64; 2]) -> f64 {
    let n = (xy[0] - 0.3320) / (0.1858 - xy[1]);
    449.0 * n.powi(3) + 3525.0 * n.powi(2) + 6823.3 * n + 5520.33
}

/// Part (0..1) of the colours of Display P3 that a display with this red, green
/// and blue (CIE xy) can show.
pub fn p3_part(own: [[f64; 2]; 3]) -> f64 {
    let side = |a: [f64; 2], b: [f64; 2], p: [f64; 2]| (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
    let area = |p: &[[f64; 2]]| {
        let next = p.iter().cycle().skip(1);
        p.iter().zip(next).map(|(a, b)| a[0] * b[1] - b[0] * a[1]).sum::<f64>() / 2.0
    };
    // Cut everything off that lies outside one of P3's sides.
    let mut shape = own.to_vec();
    for i in 0..3 {
        let (a, b) = (P3[i], P3[(i + 1) % 3]);
        let mut kept = Vec::new();
        for (j, p) in shape.iter().enumerate() {
            let q = shape[(j + 1) % shape.len()];
            let (x, y) = (side(a, b, *p), side(a, b, q));
            if x >= 0.0 {
                kept.push(*p);
            }
            if x * y < 0.0 {
                let t = x / (x - y);
                kept.push([p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t]);
            }
        }
        shape = kept;
    }
    area(&shape) / area(&P3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inverse_round_trips() {
        let m = [[0.4, 0.3, 0.2], [0.2, 0.7, 0.1], [0.02, 0.1, 0.9]];
        let v = mul(&invert(&m).unwrap(), mul(&m, [0.3, 0.5, 0.7]));
        assert!((v[0] - 0.3).abs() < 1e-12 && (v[2] - 0.7).abs() < 1e-12);
        assert!(invert(&[[1.0, 2.0, 3.0]; 3]).is_none());
        assert!(invert(&[[f64::NAN; 3]; 3]).is_none());
    }

    #[test]
    fn strength_compares_with_srgb() {
        let xyz = |x: f64, y: f64| [x / y, 1.0, (1.0 - x - y) / y];
        for (i, (x, y)) in [(0.64, 0.33), (0.30, 0.60), (0.15, 0.06)].into_iter().enumerate() {
            assert!((strength(i, xyz(x, y)).unwrap() - 1.0).abs() < 1e-9);
            assert!(strength(i, D65).unwrap() < 1e-9);
        }
        // Display P3 has stronger red and green and the same blue.
        assert!(strength(0, xyz(0.68, 0.32)).unwrap() > 1.1);
        assert!(strength(1, xyz(0.265, 0.69)).unwrap() > 1.2);
        assert!(strength(0, [0.0; 3]).is_none());
        assert!(strength(0, [f64::NAN; 3]).is_none());
    }

    #[test]
    fn part_of_p3() {
        let srgb = [[0.64, 0.33], [0.30, 0.60], [0.15, 0.06]];
        assert!((p3_part(P3) - 1.0).abs() < 1e-9);
        assert!((p3_part(srgb) - 0.737).abs() < 0.01, "{}", p3_part(srgb));
        // BT.2020 contains all of it.
        assert!(p3_part([[0.708, 0.292], [0.17, 0.797], [0.131, 0.046]]) > 0.99);
        // Two real monitors.
        assert!((p3_part([[0.675, 0.312], [0.259, 0.666], [0.146, 0.042]]) - 0.94).abs() < 0.01);
        assert!((p3_part([[0.648, 0.332], [0.325, 0.620], [0.155, 0.058]]) - 0.76).abs() < 0.01);
        assert_eq!(p3_part([[0.0; 2]; 3]), 0.0);
    }

    #[test]
    fn d65_is_about_6500k() {
        assert!((cct(xy(D65).unwrap()) - 6504.0).abs() < 20.0);
    }
}
