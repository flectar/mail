//! Letters and icons are drawn several pixels at a time, and every pixel comes out as if it were
//! blended by itself.
#[path = "../crates/i-slint-backend-winit/renderer/sw/coverage_blend.rs"]
mod coverage_blend;

use coverage_blend::blend_coverage;

/// `color` with `coverage` over one 0xAARRGGBB pixel, as the renderer blends pixel by pixel.
fn blended(pixel: u32, [red, green, blue]: [u8; 3], coverage: u8) -> u32 {
    let [a, r, g, b] = pixel.to_be_bytes();
    let part = |value: u8, share: u8| (u16::from(value) * u16::from(share) / 255) as u8;
    let over = |under: u8, over: u8| part(under, u8::MAX - coverage) + part(over, coverage);
    let alpha = u16::from(a) + u16::from(coverage) - u16::from(a) * u16::from(coverage) / 255;
    u32::from_be_bytes([alpha as u8, over(r, red), over(g, green), over(b, blue)])
}

const COLORS: [[u8; 3]; 5] = [
    [0, 0, 0],
    [255, 255, 255],
    [27, 110, 243],
    [254, 1, 128],
    [200, 127, 3],
];

#[test]
fn every_coverage_over_every_value() {
    for color in COLORS {
        for alpha in [255, 254, 200, 128, 97, 1, 0] {
            for coverage in 0..=u8::MAX {
                // Each value once in every channel, translucent pixels among them.
                let under: Vec<u32> = (0..=u8::MAX)
                    .map(|v| u32::from_be_bytes([v, 255 - v, v.wrapping_mul(7), v]))
                    .chain((0..=u8::MAX).map(|v| u32::from_be_bytes([255, v, v ^ 0x55, 255 - v])))
                    .collect();
                let mut found = under.clone();
                blend_coverage(&mut found, &[coverage; 512], color, alpha);
                let scaled = (u16::from(coverage) * u16::from(alpha) / 255) as u8;
                for (found, under) in found.iter().zip(&under) {
                    assert_eq!(
                        *found,
                        blended(*under, color, scaled),
                        "{coverage} of {color:?} with {alpha} over {under:x}"
                    );
                }
            }
        }
    }
}

#[test]
fn every_length_at_every_offset() {
    // Letters have many pixels without coverage and many with all of it.
    let coverage: Vec<u8> = (0..60u32)
        .map(|n| match n * 7 % 5 {
            0 => 0,
            1 => 255,
            _ => (n * 97 % 256) as u8,
        })
        .collect();
    let under: Vec<u32> = (0..60u32)
        .map(|n| 0xff00_0000 | n.wrapping_mul(0x0123_4567))
        .collect();
    for length in 0..=40 {
        for from in 0..8 {
            for to in 0..8 {
                let mut found = under.clone();
                let row = &coverage[from..from + length];
                blend_coverage(&mut found[to..to + length], row, [27, 110, 243], 230);
                let mut expected = under.clone();
                for (pixel, coverage) in expected[to..].iter_mut().zip(row) {
                    let scaled = (u16::from(*coverage) * 230 / 255) as u8;
                    *pixel = blended(*pixel, [27, 110, 243], scaled);
                }
                assert_eq!(found, expected, "{length} pixels from {from} to {to}");
            }
        }
    }
}
