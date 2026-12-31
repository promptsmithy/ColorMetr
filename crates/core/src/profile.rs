//! Colour profile of a calibrated display.
//!
//! It tells other apps what the display looks like with the correction on. The
//! colour table itself is not in it: ColorMetr sets that.
//!
//! It can also make Windows mix red, green and blue. The colour table can only
//! bend each channel by itself, but since Windows 11 a profile with an "MHC2"
//! tag can hold a matrix, which the graphics card applies to everything on the
//! screen. See "Windows hardware display color calibration pipeline" in
//! Microsoft's documentation.

use crate::calib::Curve;
use crate::math::{self, Mat3, Vec3};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    /// Matrix for linear RGB the graphics card should apply.
    pub mix: Option<Mat3>,
    /// XYZ of red, green and blue at full; `None` means those of sRGB.
    pub primaries: Option<[Vec3; 3]>,
    /// XYZ of white.
    pub white: Vec3,
    pub curve: Curve,
}

impl Profile {
    /// For a display that looks like sRGB with this matrix.
    pub fn srgb(mix: Option<Mat3>) -> Self {
        Profile {
            mix,
            primaries: None,
            white: math::D65,
            curve: Curve::Srgb,
        }
    }
}

/// Entries of the unused tone table inside the tag.
const TABLE: usize = 1024;
/// Only relevant for HDR, which this is never used with.
const NITS: f64 = 200.0;

/// sRGB red, green and blue as the profile format wants them (white is D50).
const SRGB_D50: [Vec3; 3] = [
    [0.43607, 0.22249, 0.01392],
    [0.38515, 0.71687, 0.09708],
    [0.14307, 0.06061, 0.71410],
];
const D50: Vec3 = [0.9642, 1.0, 0.8249];
/// Response of the eye's three receptors, for adapting colours to a white.
const BRADFORD: Mat3 = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];

/// Matrix that turns colours seen under `white` into those under D50, which is
/// what profiles are written in.
fn adapt(white: Vec3) -> Mat3 {
    let (from, to) = (math::mul(&BRADFORD, white), math::mul(&BRADFORD, D50));
    let scaled = std::array::from_fn(|r| BRADFORD[r].map(|x| x * to[r] / from[r]));
    math::times(&math::invert(&BRADFORD).expect("a constant"), &scaled)
}

fn fixed(x: f64) -> [u8; 4] {
    ((x * 65536.0).round() as i32).to_be_bytes()
}

fn tag(kind: &[u8; 4], body: impl IntoIterator<Item = u8>) -> Vec<u8> {
    kind.iter().copied().chain([0; 4]).chain(body).collect()
}

fn xyz(v: Vec3) -> Vec<u8> {
    tag(b"XYZ ", v.into_iter().flat_map(fixed))
}

fn text(s: &str) -> Vec<u8> {
    let utf16: Vec<u8> = s.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let head = [1u32, 12].map(u32::to_be_bytes).concat();
    let place = [utf16.len() as u32, 28].map(u32::to_be_bytes).concat();
    tag(b"mluc", head.into_iter().chain(*b"enUS").chain(place).chain(utf16))
}

/// Leaves colours as they are.
const NEUTRAL: Mat3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

fn mhc2(mix: &Mat3) -> Vec<u8> {
    // Windows wraps the matrix in conversions from and to sRGB, so undo those.
    let from_xyz = math::invert(&math::SRGB).expect("a constant");
    let m = math::times(&math::times(&math::SRGB, mix), &from_xyz);
    let (matrix, tables, size) = (36, 84, 8 + 4 * TABLE as u32);
    let mut out = tag(b"MHC2", (TABLE as u32).to_be_bytes());
    out.extend(fixed(0.0));
    out.extend(fixed(NITS));
    for at in [matrix, tables, tables + size, tables + 2 * size] {
        out.extend(at.to_be_bytes());
    }
    for row in m {
        out.extend(row.into_iter().chain([0.0]).flat_map(fixed));
    }
    let table = tag(b"sf32", (0..TABLE).flat_map(|i| fixed(i as f64 / (TABLE - 1) as f64)));
    (0..3).for_each(|_| out.extend(&table));
    out
}

/// The profile file. `name` is what Windows shows.
pub fn icc(p: &Profile, name: &str) -> Vec<u8> {
    let white = p.white.map(|x| x / p.white[1]);
    let adapt = adapt(white);
    // The colours have to add up to white exactly.
    let colours = p.primaries.and_then(|c| {
        let c = c.map(|c| math::mul(&adapt, c).map(|x| x.max(0.0)));
        let share = math::mul(&math::invert(&math::from_columns(c[0], c[1], c[2]))?, D50);
        let sane = share.iter().all(|s| s.is_finite() && *s > 0.0);
        sane.then(|| std::array::from_fn(|i| c[i].map(|x| x * share[i])))
    });
    let [r, g, b] = colours.unwrap_or(SRGB_D50).map(xyz);
    let curve = match p.curve {
        Curve::Gamma22 => tag(b"para", [0; 4].into_iter().chain(fixed(2.2))),
        Curve::Srgb => {
            let parts = [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045];
            tag(
                b"para",
                [0, 3, 0, 0].into_iter().chain(parts.into_iter().flat_map(fixed)),
            )
        }
    };
    let mut tags: Vec<(&[u8; 4], Vec<u8>)> = vec![
        (b"desc", text(name)),
        (b"cprt", text("No copyright")),
        (b"wtpt", xyz(D50)),
        (b"chad", tag(b"sf32", adapt.into_iter().flatten().flat_map(fixed))),
        (b"rXYZ", r),
        (b"gXYZ", g),
        (b"bXYZ", b),
        (b"rTRC", curve.clone()),
        (b"gTRC", curve.clone()),
        (b"bTRC", curve),
        (b"lumi", xyz([0.0, NITS, 0.0])),
    ];
    // Also without a matrix, then with one that changes nothing: Windows was seen
    // to clear the colour table of a display whose profile lacks this tag each
    // time any profile changed, but not of one that has it.
    tags.push((b"MHC2", mhc2(p.mix.as_ref().unwrap_or(&NEUTRAL))));
    let mut index = (tags.len() as u32).to_be_bytes().to_vec();
    let mut data = Vec::new();
    let start = 128 + 4 + 12 * tags.len();
    for (name, body) in tags {
        index.extend(name);
        index.extend(((start + data.len()) as u32).to_be_bytes());
        index.extend((body.len() as u32).to_be_bytes());
        data.extend(body);
        data.resize(data.len().next_multiple_of(4), 0);
    }
    let mut out = vec![0; 128];
    out[0..4].copy_from_slice(&((start + data.len()) as u32).to_be_bytes());
    out[8..12].copy_from_slice(&[4, 0x30, 0, 0]);
    out[12..24].copy_from_slice(b"mntrRGB XYZ ");
    for (i, x) in [2026u16, 1, 1, 0, 0, 0].into_iter().enumerate() {
        out[24 + 2 * i..26 + 2 * i].copy_from_slice(&x.to_be_bytes());
    }
    out[36..40].copy_from_slice(b"acsp");
    out[40..44].copy_from_slice(b"MSFT");
    out[68..80].copy_from_slice(&D50.map(fixed).concat());
    out.extend(index);
    out.extend(data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_matrix_survives_the_file() {
        let mix = [[0.82, 0.18, 0.0], [0.03, 0.97, 0.0], [0.02, 0.07, 0.91]];
        let file = icc(&Profile::srgb(Some(mix)), "ColorMetr test");
        let int = |at: usize| u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!(int(0), file.len());
        let entry = (0..int(128))
            .map(|i| 132 + 12 * i)
            .find(|at| &file[*at..at + 4] == b"MHC2");
        let (at, size) = (int(entry.unwrap() + 4), int(entry.unwrap() + 8));
        assert_eq!(size, 84 + 3 * (8 + 4 * TABLE));
        assert_eq!(int(at + 8), TABLE);
        let m = at + int(at + 20);
        let value = |i: usize| int(m + 4 * i) as u32 as i32 as f64 / 65536.0;
        let stored: Mat3 = std::array::from_fn(|r| std::array::from_fn(|c| value(4 * r + c)));
        // What Windows does with it: from linear sRGB to XYZ, matrix, and back.
        let back = math::invert(&math::SRGB).unwrap();
        let got = math::times(&back, &math::times(&stored, &math::SRGB));
        for (a, b) in got.iter().flatten().zip(mix.iter().flatten()) {
            assert!((a - b).abs() < 2e-4, "{got:?}");
        }
        for i in 0..3 {
            let table = at + int(at + 24 + 4 * i);
            assert_eq!(&file[table..table + 4], b"sf32");
            assert_eq!((int(table + 8), int(table + 4 + 4 * TABLE)), (0, 65536));
        }
    }

    #[test]
    fn describes_the_display() {
        let find = |file: &[u8], name: &[u8; 4]| {
            let int = |at: usize| u32::from_be_bytes(file[at..at + 4].try_into().unwrap());
            let entry = (0..int(128) as usize).map(|i| 132 + 12 * i);
            let at = entry
                .map(|e| (e, int(e + 4)))
                .find(|(e, _)| &file[*e..e + 4] == name)?
                .1 as usize;
            Some(
                (0..3)
                    .map(|i| int(at + 8 + 4 * i) as i32 as f64 / 65536.0)
                    .collect::<Vec<_>>(),
            )
        };
        // sRGB written as measured colours must come out as the standard ones.
        let columns: [Vec3; 3] = std::array::from_fn(|c| std::array::from_fn(|r| 0.3 * math::SRGB[r][c]));
        let p = Profile {
            primaries: Some(columns),
            curve: Curve::Gamma22,
            ..Profile::srgb(None)
        };
        let file = icc(&p, "ColorMetr test");
        for (name, wanted) in [b"rXYZ", b"gXYZ", b"bXYZ"].into_iter().zip(SRGB_D50) {
            let got = find(&file, name).unwrap();
            assert!(
                got.iter().zip(wanted).all(|(a, b)| (a - b).abs() < 1e-3),
                "{got:?} {wanted:?}"
            );
        }
        assert!((find(&file, b"rTRC").unwrap()[1] - 2.2).abs() < 1e-3);
        // The matrix starts 36 bytes into the tag and must change nothing.
        let int = |at: usize| u32::from_be_bytes(file[at..at + 4].try_into().unwrap());
        let mut entries = (0..int(128) as usize).map(|i| 132 + 12 * i);
        let at = int(entries.find(|e| &file[*e..e + 4] == b"MHC2").unwrap() + 4) as usize + 36;
        for i in 0..12 {
            assert_eq!(int(at + 4 * i), if i % 5 == 0 { 65536 } else { 0 }, "entry {i}");
        }
        if let Some(path) = std::env::var_os("COLORMETR_ICC") {
            std::fs::write(path, file).unwrap();
        }
    }
}
