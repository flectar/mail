//! Copies rows of opaque pictures into the window. The compiler makes no vector instructions
//! of a loop that turns three bytes into four without SSSE3, which x86-64 alone doesn't promise.

/// Writes `rgb` as opaque 0xAARRGGBB pixels.
pub(crate) fn copy_rgb(pixels: &mut [u32], rgb: &[[u8; 3]]) {
    #[cfg(target_arch = "x86_64")]
    let (pixels, rgb) = if std::arch::is_x86_feature_detected!("ssse3") {
        // SAFETY: the processor has SSSE3.
        let done = unsafe { copy_fours(pixels, rgb) };
        (&mut pixels[done..], &rgb[done..])
    } else {
        (pixels, rgb)
    };
    for (pixel, [red, green, blue]) in pixels.iter_mut().zip(rgb) {
        *pixel = u32::from_be_bytes([0xff, *red, *green, *blue]);
    }
}

/// Copies four pixels at a time for as long as 16 bytes can be read, and returns how many it
/// copied.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
fn copy_fours(pixels: &mut [u32], rgb: &[[u8; 3]]) -> usize {
    use std::arch::x86_64::*;
    let order = _mm_setr_epi8(2, 1, 0, -1, 5, 4, 3, -1, 8, 7, 6, -1, 11, 10, 9, -1);
    let opaque = _mm_set1_epi32(0xff00_0000_u32 as i32);
    let count = pixels.len().min(rgb.len());
    let mut done = 0;
    // Six pixels are 18 bytes, of which 16 are read and 12 used.
    while done + 6 <= count {
        // SAFETY: both slices have six more elements from `done` on.
        unsafe {
            let four = _mm_loadu_si128(rgb.as_ptr().add(done).cast());
            let four = _mm_or_si128(_mm_shuffle_epi8(four, order), opaque);
            _mm_storeu_si128(pixels.as_mut_ptr().add(done).cast(), four);
        }
        done += 4;
    }
    done
}
