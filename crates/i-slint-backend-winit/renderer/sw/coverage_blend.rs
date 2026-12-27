//! Blends a color into the pixels of a window through a row of coverage, as letters and icons are
//! drawn. Rows of letters are short, about seven pixels, so four pixels go through SSE2 or NEON at
//! once, which every processor of these kinds has, and nothing is asked or set up beforehand.

/// Draws `[red, green, blue]` over 0xAARRGGBB pixels, each with its `coverage` scaled by `alpha`.
/// Every pixel ends up as with `PremultipliedRgbaColor::blend`, translucent ones included.
#[inline]
pub(crate) fn blend_coverage(pixels: &mut [u32], coverage: &[u8], color: [u8; 3], alpha: u8) {
    let len = pixels.len().min(coverage.len());
    let (pixels, coverage) = (&mut pixels[..len], &coverage[..len]);
    let color = four::Color::new(color, alpha);
    let blend = |four: &mut [u32; 4], coverage: u32| {
        if coverage != 0 {
            *four = color.over(*four, coverage);
        }
    };

    let (fours, rest) = pixels.as_chunks_mut::<4>();
    for (four, coverage) in fours.iter_mut().zip(coverage.as_chunks::<4>().0) {
        blend(four, u32::from_le_bytes(*coverage));
    }
    let left = rest.len();
    if left == 0 {
        return;
    }
    if let (Some(four), Some(coverage)) = (pixels.last_chunk_mut::<4>(), coverage.last_chunk::<4>())
    {
        // The last four again. Those already drawn get no coverage, which leaves them alone.
        let drawn = 8 * (4 - left);
        blend(four, u32::from_le_bytes(*coverage) >> drawn << drawn);
        return;
    }
    let mut four = [0; 4];
    let mut covered = [0; 4];
    match (&*pixels, coverage) {
        ([a], [x]) => (four[0], covered[0]) = (*a, *x),
        ([a, b], [x, y]) => ([four[0], four[1]], [covered[0], covered[1]]) = ([*a, *b], [*x, *y]),
        ([a, b, c], [x, y, z]) => (four, covered) = ([*a, *b, *c, 0], [*x, *y, *z, 0]),
        _ => return,
    }
    blend(&mut four, u32::from_le_bytes(covered));
    for (pixel, drawn) in pixels.iter_mut().zip(four) {
        *pixel = drawn;
    }
}

// A channel becomes `dst * (255 - c) / 255 + color * c / 255`, both rounded down. The alpha channel
// becomes `dst + c - dst * c / 255`, which is `255 - (255 - dst) * (255 - c) / 255`: the same
// formula for the inverted channel and a color of 0.

#[cfg(target_arch = "x86_64")]
mod four {
    use core::arch::x86_64::*;

    #[derive(Clone, Copy)]
    pub struct Color {
        /// Blue, green, red and 0, in 16 bits each, twice.
        color: __m128i,
        alpha: __m128i,
    }

    impl Color {
        #[inline(always)]
        pub fn new([red, green, blue]: [u8; 3], alpha: u8) -> Self {
            let color = u64::from(blue) | u64::from(green) << 16 | u64::from(red) << 32;
            // SAFETY: every x86-64 processor has SSE2.
            unsafe {
                Self {
                    color: _mm_set1_epi64x(color as i64),
                    alpha: _mm_set1_epi16(i16::from(alpha)),
                }
            }
        }

        /// This color over four pixels, with the coverage of the first in the lowest byte.
        #[inline(always)]
        pub fn over(self, pixels: [u32; 4], coverage: u32) -> [u32; 4] {
            // SAFETY: every x86-64 processor has SSE2, and the pointers are to 16 bytes.
            unsafe {
                let zero = _mm_setzero_si128();
                let invert = _mm_set1_epi32(0xff00_0000_u32 as i32);
                let coverage = _mm_unpacklo_epi8(_mm_cvtsi32_si128(coverage as i32), zero);
                let coverage = div255(_mm_mullo_epi16(coverage, self.alpha));
                let coverage = _mm_unpacklo_epi16(coverage, coverage);
                let dst = _mm_xor_si128(_mm_loadu_si128(pixels.as_ptr().cast()), invert);
                let first = self.two(
                    _mm_unpacklo_epi8(dst, zero),
                    _mm_unpacklo_epi32(coverage, coverage),
                );
                let second = self.two(
                    _mm_unpackhi_epi8(dst, zero),
                    _mm_unpackhi_epi32(coverage, coverage),
                );
                let mut result = [0; 4];
                _mm_storeu_si128(
                    result.as_mut_ptr().cast(),
                    _mm_xor_si128(_mm_packus_epi16(first, second), invert),
                );
                result
            }
        }

        #[inline(always)]
        fn two(self, dst: __m128i, coverage: __m128i) -> __m128i {
            // SAFETY: every x86-64 processor has SSE2.
            unsafe {
                let kept = _mm_xor_si128(coverage, _mm_set1_epi16(0xff));
                _mm_add_epi16(
                    div255(_mm_mullo_epi16(dst, kept)),
                    div255(_mm_mullo_epi16(self.color, coverage)),
                )
            }
        }
    }

    /// Divides 16-bit values by 255, rounded down.
    #[inline(always)]
    fn div255(value: __m128i) -> __m128i {
        // SAFETY: every x86-64 processor has SSE2.
        unsafe { _mm_srli_epi16::<7>(_mm_mulhi_epu16(value, _mm_set1_epi16(0x8081_u16 as i16))) }
    }
}

#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
mod four {
    use core::arch::aarch64::*;

    #[derive(Clone, Copy)]
    pub struct Color {
        /// Blue, green, red and 0, twice.
        color: uint8x8_t,
        alpha: uint8x8_t,
    }

    impl Color {
        #[inline(always)]
        pub fn new([red, green, blue]: [u8; 3], alpha: u8) -> Self {
            // SAFETY: every 64-bit Arm processor that runs these systems has NEON.
            unsafe {
                Self {
                    color: vreinterpret_u8_u32(vdup_n_u32(u32::from_be_bytes([
                        0, red, green, blue,
                    ]))),
                    alpha: vdup_n_u8(alpha),
                }
            }
        }

        /// This color over four pixels, with the coverage of the first in the lowest byte.
        #[inline(always)]
        pub fn over(self, pixels: [u32; 4], coverage: u32) -> [u32; 4] {
            // SAFETY: every 64-bit Arm processor that runs these systems has NEON, and the
            // pointers are to 16 bytes.
            unsafe {
                let invert = vreinterpretq_u8_u32(vdupq_n_u32(0xff00_0000));
                let coverage = vreinterpret_u8_u32(vdup_n_u32(coverage));
                let coverage = div255(vmull_u8(coverage, self.alpha));
                let coverage = vzip1_u8(coverage, coverage);
                let coverage = vreinterpret_u16_u8(coverage);
                let coverage = vreinterpretq_u8_u16(vcombine_u16(
                    vzip1_u16(coverage, coverage),
                    vzip2_u16(coverage, coverage),
                ));
                let dst = veorq_u8(vreinterpretq_u8_u32(vld1q_u32(pixels.as_ptr())), invert);
                let first = self.two(vget_low_u8(dst), vget_low_u8(coverage));
                let second = self.two(vget_high_u8(dst), vget_high_u8(coverage));
                let mut result = [0; 4];
                vst1q_u32(
                    result.as_mut_ptr(),
                    vreinterpretq_u32_u8(veorq_u8(vcombine_u8(first, second), invert)),
                );
                result
            }
        }

        #[inline(always)]
        fn two(self, dst: uint8x8_t, coverage: uint8x8_t) -> uint8x8_t {
            // SAFETY: every 64-bit Arm processor that runs these systems has NEON.
            unsafe {
                vadd_u8(
                    div255(vmull_u8(dst, vmvn_u8(coverage))),
                    div255(vmull_u8(self.color, coverage)),
                )
            }
        }
    }

    /// Divides products of two bytes by 255, rounded down.
    #[inline(always)]
    fn div255(value: uint16x8_t) -> uint8x8_t {
        // SAFETY: every 64-bit Arm processor that runs these systems has NEON.
        unsafe { vshrn_n_u16::<8>(vsraq_n_u16::<8>(vaddq_u16(value, vdupq_n_u16(1)), value)) }
    }
}

#[cfg(not(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_endian = "little")
)))]
mod four {
    #[derive(Clone, Copy)]
    pub struct Color {
        /// Blue, green, red and 0, from the lowest byte up.
        color: u32,
        alpha: u8,
    }

    impl Color {
        #[inline(always)]
        pub fn new([red, green, blue]: [u8; 3], alpha: u8) -> Self {
            Self {
                color: u32::from_be_bytes([0, red, green, blue]),
                alpha,
            }
        }

        /// This color over four pixels, with the coverage of the first in the lowest byte.
        #[inline(always)]
        pub fn over(self, mut pixels: [u32; 4], coverage: u32) -> [u32; 4] {
            let times = |value: u8, share: u8| (u16::from(value) * u16::from(share) / 255) as u8;
            let color = self.color.to_le_bytes();
            for (pixel, coverage) in pixels.iter_mut().zip(coverage.to_le_bytes()) {
                let coverage = times(coverage, self.alpha);
                let dst = (*pixel ^ 0xff00_0000).to_le_bytes();
                let drawn = core::array::from_fn(|byte| {
                    times(dst[byte], u8::MAX - coverage) + times(color[byte], coverage)
                });
                *pixel = u32::from_le_bytes(drawn) ^ 0xff00_0000;
            }
            pixels
        }
    }
}
