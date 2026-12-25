//! Takes the alpha out of painted pixels. The compiler makes no vector
//! instructions of that loop without SSSE3, which x86-64 alone doesn't
//! promise, and every message that opens goes through it.

/// Writes the red, green and blue of `rgba`.
pub(super) fn copy(rgb: &mut [[u8; 3]], rgba: &[[u8; 4]]) {
    #[cfg(target_arch = "x86_64")]
    let (rgb, rgba) = if std::arch::is_x86_feature_detected!("ssse3") {
        // SAFETY: the processor has SSSE3.
        let done = unsafe { copy_fours(rgb, rgba) };
        (&mut rgb[done..], &rgba[done..])
    } else {
        (rgb, rgba)
    };
    for (out, [r, g, b, _]) in rgb.iter_mut().zip(rgba) {
        *out = [*r, *g, *b];
    }
}

/// Copies four pixels at a time for as long as 16 bytes can be written, and
/// returns how many it copied.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
fn copy_fours(rgb: &mut [[u8; 3]], rgba: &[[u8; 4]]) -> usize {
    use std::arch::x86_64::*;
    let order = _mm_setr_epi8(0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, -1, -1, -1, -1);
    let count = rgb.len().min(rgba.len());
    let mut done = 0;
    // Six pixels are 18 bytes, of which 16 are written and 12 stay.
    while done + 6 <= count {
        // SAFETY: both slices have six more elements from `done` on.
        unsafe {
            let four = _mm_loadu_si128(rgba.as_ptr().add(done).cast());
            let four = _mm_shuffle_epi8(four, order);
            _mm_storeu_si128(rgb.as_mut_ptr().add(done).cast(), four);
        }
        done += 4;
    }
    done
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_length_keeps_its_colors() {
        let rgba: Vec<[u8; 4]> = (0..40u8).map(|n| [n, n + 50, n + 100, n + 150]).collect();
        for length in 0..=rgba.len() {
            // One more than there is to copy, which stays as it was.
            let mut rgb = vec![[7; 3]; length + 1];
            super::copy(&mut rgb, &rgba[..length]);
            let expected = rgba[..length].iter().map(|[r, g, b, _]| [*r, *g, *b]);
            assert_eq!(rgb, expected.chain([[7; 3]]).collect::<Vec<_>>());
        }
    }
}
