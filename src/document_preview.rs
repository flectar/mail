//! Shared bounded file decoding used by Mail attachment dialogs and Files.
use crate::{file_kinds::media_essence, ui_message::UiMessage};
use image::{ImageDecoder, metadata::Orientation};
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
    Pdf(crate::pdf_preview::Page),
}
/// Media types that say nothing about a file's content, so its name decides.
const GENERIC_TYPES: [&str; 4] = [
    "application/octet-stream",
    "binary/octet-stream",
    "application/x-download",
    "application/force-download",
];

/// Types that stand for a picture besides those of `image/`. Some systems still
/// send them, and WebKit's table of picture types has them too.
const OTHER_IMAGE_TYPES: [&str; 4] = [
    "application/jpg",
    "application/x-jpg",
    "application/png",
    "application/x-png",
];

/// The endings of the pictures the `image` crate is built to read (Cargo.toml).
const IMAGE_ENDINGS: [&str; 9] = [
    "png", "apng", "jpg", "jpeg", "jpe", "jfif", "gif", "webp", "ico",
];

/// The endings of files whose own type is one that shows as text.
const TEXT_ENDINGS: [&str; 17] = [
    "txt", "text", "log", "md", "markdown", "csv", "tsv", "html", "htm", "css", "js", "ics", "vcf",
    "json", "xml", "diff", "patch",
];

/// How a file previews.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewKind {
    Pdf,
    Image,
    Text,
}

/// How a file previews, or `None` for one that can only be downloaded. Its
/// media type decides, and the ending of its name when the type is missing or
/// generic. The content never counts, so a file sent as an image or any other
/// kind of file never reaches PDFium.
pub(crate) fn preview_kind(media: &str, name: &str) -> Option<PreviewKind> {
    let media = media_essence(media);
    let media = media.as_str();
    if !says_nothing(media) {
        return match media {
            "application/pdf" | "application/x-pdf" => Some(PreviewKind::Pdf),
            "image/svg+xml" => None,
            "application/json" | "application/xml" => Some(PreviewKind::Text),
            _ if media.starts_with("image/") || OTHER_IMAGE_TYPES.contains(&media) => {
                Some(PreviewKind::Image)
            }
            _ if media.starts_with("text/") => Some(PreviewKind::Text),
            _ => None,
        };
    }
    let (_, ending) = name.rsplit_once('.')?;
    let is = |known: &&str| ending.eq_ignore_ascii_case(known);
    if is(&"pdf") {
        Some(PreviewKind::Pdf)
    } else if IMAGE_ENDINGS.iter().any(is) {
        Some(PreviewKind::Image)
    } else if TEXT_ENDINGS.iter().any(is) {
        Some(PreviewKind::Text)
    } else {
        None
    }
}

/// Whether a media type, in lower case and without parameters, says nothing
/// about what a file is.
fn says_nothing(media: &str) -> bool {
    media.is_empty() || GENERIC_TYPES.contains(&media)
}

/// Previews an opened file. A PDF is only handed on to its renderer, so the
/// app never holds one.
/// `shown` is how the first page of one will be shown.
pub(crate) async fn preview(
    file: tokio::fs::File,
    media: &str,
    name: &str,
    shown: crate::pdf_preview::Shown,
) -> Result<Preview> {
    let kind = preview_kind(media, name);
    if kind == Some(PreviewKind::Pdf) {
        // PDFium only parses files that are declared as PDFs and start like one.
        return crate::pdf_preview::render(file, 0, shown)
            .await
            .map(Preview::Pdf);
    }
    let limit = crate::pdf_preview::MAX_DOCUMENT_BYTES;
    let data = read_at_most(file, limit + 1).await?;
    let picture = kind == Some(PreviewKind::Image);
    if data.len() > limit {
        let words = if picture {
            UiMessage::plain("This image is too large to preview. Download it to view locally.")
        } else {
            UiMessage::plain("This file is too large to preview. Download it to view locally.")
        };
        return Ok(Preview::Notice(words));
    }
    if picture {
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
    // Text has no zero bytes, so a file that only its name calls text and that
    // has some is something else.
    let is_text = || !says_nothing(&media_essence(media)) || !data.contains(&0);
    if kind == Some(PreviewKind::Text) && data.len() <= 1024 * 1024 && is_text() {
        return Ok(Preview::Text(String::from_utf8_lossy(&data).into_owned()));
    }
    Ok(Preview::Notice(UiMessage::plain(
        "Preview is available for PDF, images and text files. Download this file to view it in a local application.",
    )))
}

/// The start of a file, up to `max_bytes`, in a buffer no larger than that.
pub(crate) async fn read_at_most(file: tokio::fs::File, max_bytes: usize) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut reader = file.take(max_bytes as u64);
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 8 * 1024];
    loop {
        let count = reader
            .read(&mut chunk)
            .await
            .map_err(|error| error.to_string())?;
        if count == 0 {
            return Ok(bytes);
        }
        let required = bytes.len() + count;
        if required > bytes.capacity() {
            let target = required
                .max(bytes.capacity().saturating_mul(2))
                .min(max_bytes);
            bytes.reserve_exact(target - bytes.len());
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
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

    const SHOWN: crate::pdf_preview::Shown = crate::pdf_preview::Shown {
        zoom: crate::pdf_preview::Zoom::Set(1.0),
        scale: 1.0,
    };

    /// An opened file with this content.
    fn opened(content: &[u8]) -> tokio::fs::File {
        use std::io::{Seek, Write};
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(content).unwrap();
        file.rewind().unwrap();
        tokio::fs::File::from_std(file)
    }

    #[tokio::test]
    async fn preview_reads_bound_capacity_and_keep_the_over_limit_sentinel() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("attachment.bin");
        let source = (0..200_000)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        tokio::fs::write(&path, &source).await.unwrap();
        for limit in [0, 1, 8191, 8192, 8193, 65_537, 200_001] {
            let bytes = read_at_most(tokio::fs::File::open(&path).await.unwrap(), limit)
                .await
                .unwrap();
            assert_eq!(bytes, source[..source.len().min(limit)]);
            assert!(bytes.capacity() <= limit);
        }
    }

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
            assert_eq!(
                preview_kind(media, name),
                Some(PreviewKind::Pdf),
                "{media} {name}"
            );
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
            assert_ne!(
                preview_kind(media, name),
                Some(PreviewKind::Pdf),
                "{media} {name}"
            );
        }
    }

    #[test]
    fn the_type_decides_how_a_file_previews_and_else_the_name() {
        use PreviewKind::{Image, Pdf, Text};
        for (media, name, kind) in [
            // A type that says something counts, whatever the name is.
            ("image/jpeg", "photo", Some(Image)),
            ("IMAGE/PNG; name=\"notes.txt\"", "notes.txt", Some(Image)),
            ("image/heic", "photo.heic", Some(Image)),
            ("application/x-jpg", "photo.jpg", Some(Image)),
            ("application/png", "chart", Some(Image)),
            ("text/plain", "photo.jpg", Some(Text)),
            ("application/json", "data", Some(Text)),
            ("application/zip", "photo.jpg", None),
            ("application/msword", "letter.txt", None),
            ("image/svg+xml", "drawing.svg", None),
            ("image/svg+xml", "drawing.png", None),
            // One that is missing or generic leaves it to the name.
            ("application/octet-stream", "photo.jpg", Some(Image)),
            ("Application/Octet-Stream; x=1", "PHOTO.JPG", Some(Image)),
            ("binary/octet-stream", "chart.png", Some(Image)),
            ("application/x-download", "favicon.ico", Some(Image)),
            ("application/force-download", "party.gif", Some(Image)),
            ("", "holiday.2026.webp", Some(Image)),
            ("", "notes.txt", Some(Text)),
            ("application/octet-stream", "README.md", Some(Text)),
            ("application/octet-stream", "totals.CSV", Some(Text)),
            ("application/octet-stream", "report.pdf", Some(Pdf)),
            // Nothing the app draws.
            ("application/octet-stream", "drawing.svg", None),
            ("application/octet-stream", "photo.heic", None),
            ("application/octet-stream", "scan.tiff", None),
            ("application/octet-stream", "photo.jpg.exe", None),
            ("application/octet-stream", "site.zip", None),
            ("application/octet-stream", "jpg", None),
            ("", "", None),
        ] {
            assert_eq!(preview_kind(media, name), kind, "{media} {name}");
        }
    }

    #[test]
    fn a_picture_is_known_by_its_name_only_where_it_can_be_read() {
        for ending in IMAGE_ENDINGS {
            // The crate doesn't know this ending of a JPEG.
            let known = if ending == "jpe" { "jpg" } else { ending };
            assert!(
                image::ImageFormat::from_extension(known)
                    .is_some_and(|format| format.reading_enabled()),
                "{ending}"
            );
        }
    }

    #[test]
    fn a_file_without_a_type_previews_by_its_name() {
        let _turn = IMAGE_TESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut photo = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(4, 2)
            .write_to(&mut photo, image::ImageFormat::Jpeg)
            .unwrap();
        let photo = photo.into_inner();
        runtime.block_on(async {
            for media in ["application/octet-stream", "", "application/x-jpg"] {
                let shown = preview(opened(&photo), media, "photo.jpg", SHOWN).await;
                assert!(matches!(shown, Ok(Preview::Image(_, 4, 2))), "{media}");
            }
            let notes = preview(opened(b"Bring cake"), "application/octet-stream", "n.txt", SHOWN).await;
            assert!(matches!(notes, Ok(Preview::Text(text)) if text == "Bring cake"));

            // The name says one thing and the content another.
            let zip = b"PK\x03\x04\x14\0\0\0";
            let refused = preview(opened(zip), "application/octet-stream", "photo.jpg", SHOWN).await;
            assert_eq!(
                refused.err().as_deref(),
                Some("Could not decode this image safely. Download it to view locally.")
            );
            let refused = preview(opened(zip), "application/octet-stream", "notes.txt", SHOWN).await;
            assert!(matches!(
                refused,
                Ok(Preview::Notice(message)) if message.key().starts_with("Preview is available for PDF")
            ));
        });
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
            let image = preview(opened(&pdf), "image/png", "photo.png", SHOWN).await;
            assert_eq!(
                image.err().as_deref(),
                Some("Could not decode this image safely. Download it to view locally.")
            );
            // Text is shown as text.
            let shown = text(preview(opened(&pdf), "text/plain", "notes.txt", SHOWN).await);
            assert!(shown.starts_with("%PDF-1.7"));
            // Other types, and generic types without a PDF name, are not previewed.
            for (media, name) in [
                ("application/zip", "report.pdf"),
                ("application/octet-stream", "report.bin"),
                ("application/octet-stream", ""),
            ] {
                let shown = notice(preview(opened(&pdf), media, name, SHOWN).await);
                assert!(
                    shown.starts_with("Preview is available for PDF"),
                    "{media} {name}"
                );
            }
            // A declared PDF must also start like one before PDFium sees it.
            let html = b"<html>not a PDF</html>";
            let disguised = preview(opened(html), "application/pdf", "report.pdf", SHOWN).await;
            assert_eq!(
                disguised.err().as_deref(),
                Some("This file does not look like a PDF. Download it to view locally.")
            );
        });
    }

    #[tokio::test]
    async fn a_file_above_the_limit_is_not_previewed() {
        let limit = crate::pdf_preview::MAX_DOCUMENT_BYTES as u64;
        for (media, said) in [
            (
                "image/png",
                "This image is too large to preview. Download it to view locally.",
            ),
            (
                "text/plain",
                "This file is too large to preview. Download it to view locally.",
            ),
        ] {
            let file = tempfile::tempfile().unwrap();
            file.set_len(limit + 1).unwrap();
            let shown = preview(tokio::fs::File::from_std(file), media, "file", SHOWN).await;
            let Ok(Preview::Notice(message)) = shown else {
                panic!("{media} was previewed");
            };
            assert_eq!(message.key(), said);
        }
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
                .block_on(async {
                    preview(opened(encoded.get_ref()), "image/png", "fixture.png", SHOWN).await
                })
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
                .block_on(async {
                    preview(opened(&encoded), "image/jpeg", "fixture.jpg", SHOWN).await
                })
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
