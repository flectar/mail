//! Local QR decoding for the OpenHarmony shell.
//!
//! OpenHarmony has no Scan Kit, so the ArkTS page captures a photo through
//! Camera Kit's system camera picker (or picks an existing image) and hands
//! the sandbox path here. The image is decoded from the file and searched
//! with `rqrr`, which runs entirely in the app process.

use std::fs;
use std::io::Cursor;
use std::path::Path;

/// A picked image larger than this is rejected before reading it.
const MAX_IMAGE_BYTES: u64 = 64 * 1024 * 1024;

/// Camera photos are much larger than a QR code needs. Downscaling to this
/// side keeps detection quick on device while leaving the modules legible.
const MAX_DECODE_SIDE: u32 = 1600;

/// Read `path` and return the first QR code's text.
pub(super) fn decode_image_file(path: &Path) -> Result<String, String> {
    let metadata = fs::metadata(path).map_err(|error| format!("could not read image: {error}"))?;
    if metadata.len() == 0 {
        return Err("the image is empty".into());
    }
    if metadata.len() > MAX_IMAGE_BYTES {
        return Err("the image is too large".into());
    }
    let bytes = fs::read(path).map_err(|error| format!("could not read image: {error}"))?;
    decode_image(&bytes)
}

fn decode_image(bytes: &[u8]) -> Result<String, String> {
    let mut decoder = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| format!("unsupported image: {error}"))?
        .into_decoder()
        .map_err(|error| format!("could not decode image: {error}"))?;
    let orientation = image::ImageDecoder::orientation(&mut decoder).ok();
    let mut picture = image::DynamicImage::from_decoder(decoder)
        .map_err(|error| format!("could not decode image: {error}"))?;
    if let Some(orientation) = orientation {
        picture.apply_orientation(orientation);
    }
    let luma = if picture.width() > MAX_DECODE_SIDE || picture.height() > MAX_DECODE_SIDE {
        let longest = picture.width().max(picture.height());
        let scale = f64::from(MAX_DECODE_SIDE) / f64::from(longest);
        let width = ((f64::from(picture.width()) * scale).round() as u32).max(1);
        let height = ((f64::from(picture.height()) * scale).round() as u32).max(1);
        picture
            .resize_exact(width, height, image::imageops::FilterType::Triangle)
            .to_luma8()
    } else {
        picture.to_luma8()
    };
    let (width, height) = luma.dimensions();
    let mut prepared =
        rqrr::PreparedImage::prepare_from_greyscale(width as usize, height as usize, |x, y| {
            luma.get_pixel(x as u32, y as u32).0[0]
        });
    for grid in prepared.detect_grids() {
        if let Ok((_metadata, text)) = grid.decode() {
            return Ok(text);
        }
    }
    Err("no QR code was found in the image".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Luma};

    fn qr_png(text: &str) -> Vec<u8> {
        let code = qrcode::QrCode::new(text.as_bytes()).unwrap();
        let modules = code.width();
        let quiet = 4;
        let scale = 8;
        let side = (modules + 2 * quiet) * scale;
        let mut image = image::GrayImage::from_pixel(side as u32, side as u32, Luma([255]));
        for (index, color) in code.to_colors().into_iter().enumerate() {
            if color != qrcode::Color::Dark {
                continue;
            }
            let module_x = index % modules + quiet;
            let module_y = index / modules + quiet;
            for y in 0..scale {
                for x in 0..scale {
                    let px = (module_x * scale + x) as u32;
                    let py = (module_y * scale + y) as u32;
                    image.put_pixel(px, py, Luma([0]));
                }
            }
        }
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::ImageLuma8(image)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        png.into_inner()
    }

    #[test]
    fn decodes_a_pairing_code_from_png() {
        let code =
            "flectar-mail-sync:pair?v=1&server=https%3A%2F%2Fexample.com&slot=AAAA&secret=BBBB";
        let png = qr_png(code);
        assert_eq!(decode_image(&png).unwrap(), code);
    }

    #[test]
    fn reports_an_image_without_a_code() {
        let mut png = Cursor::new(Vec::new());
        image::GrayImage::from_pixel(64, 64, Luma([255]))
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        assert!(decode_image(png.get_ref()).is_err());
    }
}
