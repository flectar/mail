//! Blends a color into the opaque pixels of a window byte by byte, which the compiler turns
//! into vector instructions. It does so less well for pixels that are taken apart and put
//! together again one by one.

/// Draws `color`, premultiplied with its `alpha`, over `pixels` that are opaque. Each byte ends
/// up as with `PremultipliedRgbaColor::blend`.
pub(crate) fn blend_over_opaque(pixels: &mut [[u8; 4]], color: [u8; 4], alpha: u8) {
    let kept = (u8::MAX - alpha) as u16;
    let blend = |byte: &mut u8, color: u8| *byte = (*byte as u16 * kept / 255) as u8 + color;
    let color = [color; 4];
    let (fours, rest) = pixels.as_chunks_mut::<4>();
    for four in fours {
        for (byte, color) in four.as_flattened_mut().iter_mut().zip(color.as_flattened()) {
            blend(byte, *color);
        }
    }
    for (byte, color) in rest.as_flattened_mut().iter_mut().zip(color.as_flattened()) {
        blend(byte, *color);
    }
}
