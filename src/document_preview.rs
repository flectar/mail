//! Shared bounded file decoding used by Mail attachment dialogs and Files.
use crate::ui_message::UiMessage;
use image::{ImageDecoder, metadata::Orientation};
use std::sync::Arc;
// Cancelling spawn_blocking does not stop an active decoder. Keep admission
// inside the worker until decoding really ends, and never queue more images.
static IMAGE_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
static THUMBNAIL_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
type Result<T> = std::result::Result<T, String>;
pub(crate) enum Preview {
    Text(String),
    /// What is shown instead of a preview, written out on the UI thread.
    Notice(UiMessage),
    Image(Vec<u8>, u32, u32),
    Pdf(Arc<Vec<u8>>, crate::pdf_preview::Page),
}
/// Media types that say nothing about a file's content, so its name decides.
const GENERIC_TYPES: [&str; 4] = [
    "application/octet-stream",
    "binary/octet-stream",
    "application/x-download",
    "application/force-download",
];

/// Whether a file is declared as a PDF, by its media type or, when the type is
/// missing or generic, by a `.pdf` name. Content alone never counts, so a file
/// sent as an image or any other kind of file never reaches PDFium.
pub(crate) fn declared_pdf(media: &str, name: &str) -> bool {
    let media = media.split(';').next().unwrap_or("").trim();
    let is = |kind: &str| media.eq_ignore_ascii_case(kind);
    if is("application/pdf") || is("application/x-pdf") {
        return true;
    }
    (media.is_empty() || GENERIC_TYPES.into_iter().any(is))
        && name
            .as_bytes()
            .get(name.len().saturating_sub(4)..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".pdf"))
}

pub(crate) async fn preview(data: Vec<u8>, media: &str, name: &str) -> Result<Preview> {
    let normalized = media
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let media = normalized.as_str();
    if declared_pdf(media, name) {
        // PDFium only parses files that are declared as PDFs and start like one.
        if !data.starts_with(b"%PDF-") {
            return Err("This file does not look like a PDF. Download it to view locally.".into());
        }
        let data = Arc::new(data);
        return crate::pdf_preview::render(data.clone(), 0, 200)
            .await
            .map(|page| Preview::Pdf(data, page));
    }
    if media.starts_with("image/") && media != "image/svg+xml" {
        if data.len() > 16 * 1024 * 1024 {
            return Ok(Preview::Notice(UiMessage::plain(
                "This image is too large to preview. Download it to view locally.",
            )));
        }
        return decode_image(move || {
            let image = decode_within(
                data,
                8192,
                "Could not decode this image safely. Download it to view locally.",
            )?;
            let image = match scaled_down_size(image.width(), image.height()) {
                Some((width, height)) => image.thumbnail_exact(width, height),
                None => image,
            }
            .into_rgba8();
            let (w, h) = image.dimensions();
            Ok(Preview::Image(image.into_raw(), w, h))
        })
        .await;
    }
    if (media.starts_with("text/") || matches!(media, "application/json" | "application/xml"))
        && data.len() <= 1024 * 1024
    {
        return Ok(Preview::Text(String::from_utf8_lossy(&data).into_owned()));
    }
    Ok(Preview::Notice(UiMessage::plain(
        "Preview is available for PDF, images and text files. Download this file to view it in a local application.",
    )))
}

/// A picture preview holds at most as many pixels as one of 1800 by 1400, about
/// 10 MB as RGBA, so a long screenshot keeps its width as a photo does.
const PREVIEW_PIXELS: f64 = 1800.0 * 1400.0;

/// The size a picture's preview shrinks to, keeping its shape, when it has more
/// pixels than `PREVIEW_PIXELS` or a side longer than a PDF page's. `None` keeps
/// the picture at its own size.
fn scaled_down_size(width: u32, height: u32) -> Option<(u32, u32)> {
    let (w, h) = (f64::from(width), f64::from(height));
    let edge = crate::pdf_preview::MAX_EDGE;
    let scale = (PREVIEW_PIXELS / (w * h))
        .sqrt()
        .min(f64::from(edge) / w.max(h));
    if scale >= 1.0 {
        return None;
    }
    let side = |length: f64| ((length * scale).round() as u32).clamp(1, edge);
    let size = (side(w), side(h));
    (size != (width, height)).then_some(size)
}

/// The picture in `data`, when neither side is longer than `max_side` pixels. Any picture
/// that can't be decoded within the limits fails with `refused`.
fn decode_within(data: Vec<u8>, max_side: u32, refused: &str) -> Result<image::DynamicImage> {
    // Read as a slice, as every picture here is: each reader type the decoders are handed
    // compiles them once more.
    let mut reader = image::ImageReader::new(std::io::Cursor::new(data.as_slice()))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(max_side);
    limits.max_image_height = Some(max_side);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits.clone());
    let is_webp = reader.format() == Some(image::ImageFormat::WebP);
    let refused = |_| refused.to_string();
    let mut decoder = reader.into_decoder().map_err(refused)?;
    // Keep the decoded buffer in the allocation budget, as ImageReader::decode does.
    limits.reserve(decoder.total_bytes()).map_err(refused)?;
    decoder.set_limits(limits).map_err(refused)?;
    let orientation = if is_webp {
        webp_orientation(&data).ok()
    } else {
        decoder.orientation().ok()
    };
    let mut image = image::DynamicImage::from_decoder(decoder).map_err(refused)?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    Ok(image)
}

// The image crate doesn't pass its allocation limit to WebP metadata reads.
// A chunk can't be larger than the file, so cap the buffer at the file size.
fn webp_orientation(data: &[u8]) -> std::result::Result<Orientation, image_webp::DecodingError> {
    let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(data))?;
    decoder.set_memory_limit(data.len());
    Ok(decoder
        .exif_metadata()?
        .as_deref()
        .and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms))
}

async fn decode_image(work: impl FnOnce() -> Result<Preview> + Send + 'static) -> Result<Preview> {
    let permit = IMAGE_SLOT
        .try_acquire()
        .map_err(|_| "Another image is still being decoded. Try again shortly.".to_string())?;
    flectar_mail_core::tasks::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Decode a small attachment thumbnail on a separate, serialized lane so
/// background list decoration cannot make an explicitly requested preview
/// report that its decoder is busy.
pub(crate) async fn image_thumbnail(data: Vec<u8>) -> Result<(Vec<u8>, u32, u32)> {
    if data.len() > 4 * 1024 * 1024 {
        return Err("Image is too large for an attachment thumbnail".into());
    }
    let permit = THUMBNAIL_SLOT.acquire().await.map_err(|e| e.to_string())?;
    flectar_mail_core::tasks::spawn_blocking(move || {
        let _permit = permit;
        let image = decode_within(data, 4096, "Could not decode attachment thumbnail")?
            .thumbnail(96, 96)
            .into_rgba8();
        let (width, height) = image.dimensions();
        Ok((image.into_raw(), width, height))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    // Tests that decode images share IMAGE_SLOT, so they take turns.
    static IMAGE_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn only_files_declared_as_pdfs_count_as_pdfs() {
        for (media, name) in [
            ("application/pdf", "scan"),
            ("Application/PDF; name=\"scan.pdf\"", "scan.pdf"),
            ("application/x-pdf", "scan"),
            ("application/octet-stream", "Report.PDF"),
            ("binary/octet-stream", "report.pdf"),
            ("", "report.pdf"),
        ] {
            assert!(declared_pdf(media, name), "{media} {name}");
        }
        for (media, name) in [
            ("image/png", "photo.png"),
            ("image/png", "photo.pdf"),
            ("text/plain", "notes.pdf"),
            ("application/zip", "report.pdf"),
            ("application/octet-stream", "report.bin"),
            ("application/octet-stream", "pdf"),
            ("", "report.pdf.exe"),
            ("", ""),
        ] {
            assert!(!declared_pdf(media, name), "{media} {name}");
        }
    }

    #[test]
    fn pdf_content_in_a_file_declared_as_something_else_never_reaches_pdfium() {
        let _turn = IMAGE_TESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let pdf = b"%PDF-1.7\n1 0 obj << /Type /Catalog >> endobj\n%%EOF\n".to_vec();
        let text = |result: Result<Preview>| match result {
            Ok(Preview::Text(text)) => text,
            _ => String::new(),
        };
        let notice = |result: Result<Preview>| match result {
            Ok(Preview::Notice(message)) => message.key(),
            _ => "",
        };
        runtime.block_on(async {
            // An image decoder, not PDFium, rejects it.
            let image = preview(pdf.clone(), "image/png", "photo.png").await;
            assert_eq!(
                image.err().as_deref(),
                Some("Could not decode this image safely. Download it to view locally.")
            );
            // Text is shown as text.
            let shown = text(preview(pdf.clone(), "text/plain", "notes.txt").await);
            assert!(shown.starts_with("%PDF-1.7"));
            // Other types, and generic types without a PDF name, are not previewed.
            for (media, name) in [
                ("application/zip", "report.pdf"),
                ("application/octet-stream", "report.bin"),
                ("application/octet-stream", ""),
            ] {
                let shown = notice(preview(pdf.clone(), media, name).await);
                assert!(
                    shown.starts_with("Preview is available for PDF"),
                    "{media} {name}"
                );
            }
            // A declared PDF must also start like one before PDFium sees it.
            let html = b"<html>not a PDF</html>".to_vec();
            let disguised = preview(html, "application/pdf", "report.pdf").await;
            assert_eq!(
                disguised.err().as_deref(),
                Some("This file does not look like a PDF. Download it to view locally.")
            );
        });
    }

    #[test]
    fn image_preview_only_scales_down() {
        let _turn = IMAGE_TESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        for ((width, height), expected) in [
            ((10, 10), (10, 10)),
            ((1800, 100), (1800, 100)),
            ((100, 2800), (100, 2800)),
            ((3600, 1200), (2750, 917)),
            ((300, 6000), (144, 2880)),
        ] {
            let source =
                image::RgbaImage::from_pixel(width, height, image::Rgba([24, 120, 176, 255]));
            let mut encoded = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(source)
                .write_to(&mut encoded, image::ImageFormat::Png)
                .unwrap();
            let result = runtime
                .block_on(preview(encoded.into_inner(), "image/png", "fixture.png"))
                .unwrap();
            let Preview::Image(pixels, w, h) = result else {
                panic!("expected an image preview");
            };
            assert_eq!((w, h), expected);
            assert_eq!(pixels.len(), (w * h * 4) as usize);
            assert_eq!(&pixels[..4], &[24, 120, 176, 255]);
        }
    }

    #[test]
    fn previews_keep_a_pixel_budget_rather_than_a_box() {
        for ((width, height), expected) in [
            ((1800, 1400), None),
            ((2520, 1000), None),
            ((1801, 1400), Some((1800, 1400))),
            // Phone screenshots keep nearly their full width.
            ((1080, 2400), Some((1065, 2366))),
            ((1290, 2796), Some((1078, 2337))),
            ((4032, 3024), Some((1833, 1375))),
            // Very long pictures stop at the longest side PDF pages get.
            ((1080, 8000), Some((389, 2880))),
            ((8000, 1000), Some((2880, 360))),
            ((1, 8192), Some((1, 2880))),
        ] {
            assert_eq!(
                scaled_down_size(width, height),
                expected,
                "{width}x{height}"
            );
        }
    }

    fn orientation_exif(orientation: u8) -> Vec<u8> {
        // A little-endian TIFF header and one IFD entry, for tag 0x0112 (Orientation).
        let mut exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\0\0\0\0\0\0\0\0".to_vec();
        exif[18] = orientation;
        exif
    }

    #[test]
    fn jpeg_previews_and_thumbnails_follow_exif_orientation() {
        use image::{ImageEncoder, codecs::jpeg::JpegEncoder};

        let _turn = IMAGE_TESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let source = image::RgbImage::from_fn(200, 100, |x, y| {
            image::Rgb([
                if x < 100 { 30 } else { 210 },
                if y < 50 { 50 } else { 190 },
                110,
            ])
        });
        for (orientation, corner) in [
            (1, (0, 0)),
            (2, (199, 0)),
            (3, (199, 99)),
            (4, (0, 99)),
            (5, (0, 0)),
            (6, (0, 99)),
            (7, (199, 99)),
            (8, (199, 0)),
        ] {
            let mut encoded = Vec::new();
            let mut encoder = JpegEncoder::new_with_quality(&mut encoded, 100);
            encoder
                .set_exif_metadata(orientation_exif(orientation))
                .unwrap();
            encoder
                .write_image(source.as_raw(), 200, 100, image::ExtendedColorType::Rgb8)
                .unwrap();
            let stored = image::load_from_memory(&encoded).unwrap().into_rgba8();
            let result = runtime
                .block_on(preview(encoded.clone(), "image/jpeg", "fixture.jpg"))
                .unwrap();
            let Preview::Image(pixels, width, height) = result else {
                panic!("expected an image preview");
            };
            let (thumbnail, thumb_width, thumb_height) =
                runtime.block_on(image_thumbnail(encoded)).unwrap();
            let (expected_size, expected_thumbnail) = if orientation < 5 {
                ((200, 100), (96, 48))
            } else {
                ((100, 200), (48, 96))
            };
            assert_eq!((width, height), expected_size, "orientation {orientation}");
            assert_eq!(
                &pixels[..4],
                &stored.get_pixel(corner.0, corner.1).0,
                "orientation {orientation}"
            );
            assert_eq!(
                (thumb_width, thumb_height),
                expected_thumbnail,
                "orientation {orientation}"
            );
            assert_eq!(
                &thumbnail[..4],
                &stored.get_pixel(corner.0, corner.1).0,
                "thumbnail orientation {orientation}"
            );
        }
    }

    #[test]
    fn webp_exif_is_limited_to_the_file_size() {
        use image::{ImageEncoder, codecs::webp::WebPEncoder};

        let pixels = [255, 0, 0, 0, 0, 255];
        let mut encoded = Vec::new();
        let mut encoder = WebPEncoder::new_lossless(&mut encoded);
        encoder.set_exif_metadata(orientation_exif(8)).unwrap();
        encoder
            .write_image(&pixels, 2, 1, image::ExtendedColorType::Rgb8)
            .unwrap();
        let decode = |data| decode_within(data, 4096, "WebP").unwrap().into_rgb8();
        let upright = decode(encoded.clone());
        assert_eq!(upright.dimensions(), (1, 2));
        assert_eq!(upright.into_raw(), [0, 0, 255, 255, 0, 0]);

        // Claim one byte more than the whole file. The decoder must reject
        // the size before reading the chunk, and the pixels must still load.
        let size_offset = encoded.windows(4).rposition(|tag| tag == b"EXIF").unwrap() + 4;
        let claimed = encoded.len() as u32 + 1;
        encoded[size_offset..size_offset + 4].copy_from_slice(&claimed.to_le_bytes());
        assert!(matches!(
            webp_orientation(&encoded),
            Err(image_webp::DecodingError::MemoryLimitExceeded)
        ));
        let stored = decode(encoded);
        assert_eq!(stored.dimensions(), (2, 1));
        assert_eq!(stored.into_raw(), pixels);
    }

    #[test]
    fn attachment_thumbnail_is_bounded_and_preserves_aspect_ratio() {
        let source = image::RgbaImage::from_pixel(200, 100, image::Rgba([24, 120, 176, 255]));
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(source)
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (pixels, width, height) = runtime
            .block_on(image_thumbnail(encoded.into_inner()))
            .unwrap();
        assert_eq!((width, height), (96, 48));
        assert_eq!(pixels.len(), (width * height * 4) as usize);
    }

    #[test]
    fn cancelling_a_preview_does_not_admit_another_decoder_until_the_worker_exits() {
        let _turn = IMAGE_TESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (started, wait_started) = tokio::sync::oneshot::channel();
            let (release, wait_release) = std::sync::mpsc::channel();
            let job = tokio::spawn(decode_image(move || {
                started.send(()).unwrap();
                wait_release
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                Ok(Preview::Text("finished".into()))
            }));
            wait_started.await.unwrap();
            job.abort();
            assert!(job.await.err().unwrap().is_cancelled());
            assert!(
                decode_image(|| panic!("second decoder started"))
                    .await
                    .is_err()
            );
            release.send(()).unwrap();
            let permit =
                tokio::time::timeout(std::time::Duration::from_secs(5), IMAGE_SLOT.acquire())
                    .await
                    .unwrap()
                    .unwrap();
            drop(permit);
            assert!(
                decode_image(|| Ok(Preview::Text("next".into())))
                    .await
                    .is_ok()
            );
        });
    }
}
