//! The colours a monitor says it has, from the data it sends over its cable.

/// CIE xy of red, green, blue and white, or `None` if the data is damaged or
/// cannot be true.
pub fn colours(edid: &[u8]) -> Option<[[f64; 2]; 4]> {
    let e = edid.get(..128)?;
    if e[..8] != [0, 255, 255, 255, 255, 255, 255, 0] || e.iter().fold(0u8, |a, b| a.wrapping_add(*b)) != 0 {
        return None;
    }
    // Ten bits each; the lowest two of all values share bytes 25 and 26.
    let value = |i: usize| {
        let low = e[25 + i / 4] >> (6 - 2 * (i % 4)) & 3;
        ((e[27 + i] as u32) << 2 | low as u32) as f64 / 1024.0
    };
    let c: [[f64; 2]; 4] = std::array::from_fn(|i| [value(2 * i), value(2 * i + 1)]);
    let [r, g, b, w] = c;
    let sane = r[0] > 0.55 && g[1] > 0.5 && b[0] < 0.2 && (0.02..0.12).contains(&b[1]);
    let white = (0.25..0.38).contains(&w[0]) && (0.25..0.40).contains(&w[1]);
    (sane && white && c.iter().all(|p| p[0] + p[1] <= 1.0)).then_some(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_are_read_and_checked() {
        let mut e = [0u8; 128];
        e[1..7].fill(255);
        // sRGB, as it is stored in countless monitors.
        e[25..35].copy_from_slice(&[0xEE, 0x91, 0xA3, 0x54, 0x4C, 0x99, 0x26, 0x0F, 0x50, 0x54]);
        e[127] = 0u8.wrapping_sub(e.iter().fold(0u8, |a, b| a.wrapping_add(*b)));
        let c = colours(&e).unwrap();
        let goal = [[0.64, 0.33], [0.30, 0.60], [0.15, 0.06], [0.3127, 0.329]];
        for (c, g) in c.iter().zip(goal) {
            assert!(
                (c[0] - g[0]).abs() < 0.002 && (c[1] - g[1]).abs() < 0.002,
                "{c:?} {g:?}"
            );
        }
        e[30] ^= 1;
        assert!(colours(&e).is_none(), "wrong checksum");
        assert!(colours(&e[..100]).is_none() && colours(&[0; 128]).is_none());
    }
}
