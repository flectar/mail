use crate::node::{RasterImageData, RasterImageStrip};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use linebender_resource_handle::Blob;
use std::{io::Cursor, sync::Arc};

#[derive(Clone, Copy, Debug)]
pub struct ImageDecodeLimits {
    pub max_source_dimension: u32,
    pub max_source_pixels: u64,
    /// JPEGs and non-interlaced PNGs can be admitted at a larger source size:
    /// JPEG uses native IDCT scaling and PNG streams and downscales row by row
    /// before retaining pixels. Progressive/lossless JPEGs and interlaced PNGs
    /// hold full-resolution state while decoding, so they stay at
    /// `max_source_dimension` and `max_source_pixels`.
    pub max_jpeg_source_dimension: u32,
    pub max_jpeg_source_pixels: u64,
    /// The largest pixel buffer a decode may allocate.
    pub max_alloc: u64,
    /// The widest a decoded image keeps, and the tallest each strip of it may
    /// be, so every strip fits in the GPU renderer's image atlas.
    pub target_dimension: u32,
    /// The most pixels a decoded image keeps across all of its strips.
    /// Bounding the area rather than the height keeps tall images sharp for
    /// the same memory.
    pub target_pixels: u64,
}

impl ImageDecodeLimits {
    /// Bound decoding and retain intrinsic dimensions independently of pixels.
    /// JPEG uses native IDCT scaling, non-interlaced PNG streams and reduces
    /// row by row, and other formats are resized after their bounded decode.
    /// The first frame is used for animated formats.
    ///
    /// EXIF orientation is applied, as `image-orientation: from-image` is the
    /// CSS default, so the intrinsic size is that of the upright image.
    pub fn decode(self, bytes: &[u8]) -> Result<RasterImageData, String> {
        let mut reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| e.to_string())?;
        let format = reader.format();
        let is_jpeg = format == Some(ImageFormat::Jpeg);
        let is_png = format == Some(ImageFormat::Png);
        let (max_source_dimension, max_source_pixels) = if is_jpeg || is_png {
            (self.max_jpeg_source_dimension, self.max_jpeg_source_pixels)
        } else {
            (self.max_source_dimension, self.max_source_pixels)
        };
        let mut reader_limits = image::Limits::default();
        reader_limits.max_image_width = Some(max_source_dimension);
        reader_limits.max_image_height = Some(max_source_dimension);
        reader_limits.max_alloc = Some(self.max_alloc);
        reader.limits(reader_limits);
        let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
        let (width, height) = decoder.dimensions();
        if width == 0
            || height == 0
            || width > max_source_dimension
            || height > max_source_dimension
            || u64::from(width) * u64::from(height) > max_source_pixels
            || self.target_dimension == 0
            || self.target_pixels == 0
        {
            return Err("Image dimensions exceed the document decoder limits".into());
        }
        // Malformed metadata must not lose an otherwise valid image.
        let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);

        let target = self.stored_target_size(width, height, orientation);
        if is_png
            && orientation == Orientation::NoTransforms
            && let Some(strips) = self.decode_png_strips(bytes, width, height, target)?
        {
            return Ok(RasterImageData::from_strips(
                width, height, target.0, target.1, strips,
            ));
        }
        let scaled = if is_jpeg && target != (width, height) {
            self.decode_scaled_jpeg(bytes, width, height, target)?
        } else if is_png {
            self.decode_scaled_png(bytes, width, height, target)?
        } else {
            None
        };
        let decoded = match scaled {
            Some(image) => image,
            None => {
                let mut limits = image::Limits::default();
                limits.max_image_width = Some(max_source_dimension);
                limits.max_image_height = Some(max_source_dimension);
                limits.max_alloc = Some(self.max_alloc);
                decoder.set_limits(limits).map_err(|e| e.to_string())?;
                // The general decoder allocates the whole source at once, and
                // `set_limits` does not check that allocation. Other formats are
                // already bounded by `max_source_pixels`; a JPEG or PNG admitted
                // under the larger limits must fit `max_alloc` at full size.
                if (is_jpeg || is_png) && decoder.total_bytes() > self.max_alloc {
                    return Err("Image exceeds the document decoder's allocation limit".into());
                }
                DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?
            }
        };
        let mut decoded = downscale(decoded, target);
        decoded.apply_orientation(orientation);
        let (width, height) = if swaps_axes(orientation) {
            (height, width)
        } else {
            (width, height)
        };

        let pixel_width = decoded.width();
        let pixel_height = decoded.height();
        let strips = split_rgba_strips(
            pixel_width,
            pixel_height,
            self.target_dimension,
            decoded.into_rgba8().into_raw(),
        );
        Ok(RasterImageData::from_strips(
            width,
            height,
            pixel_width,
            pixel_height,
            strips,
        ))
    }

    /// The largest size an upright `width` x `height` image is decoded to:
    /// within both the atlas width and the pixel budget, keeping its aspect
    /// ratio. Height may exceed `target_dimension` because tall images are
    /// stored as horizontal strips of at most `target_dimension` rows.
    pub fn target_size(self, width: u32, height: u32) -> (u32, u32) {
        let (w, h) = (f64::from(width), f64::from(height));
        let scale = (f64::from(self.target_dimension) / w)
            .min((self.target_pixels as f64 / (w * h)).sqrt())
            .min(1.0);
        if scale >= 1.0 {
            return (width, height);
        }
        let fit = |side: f64| ((side * scale).floor() as u32).max(1);
        (fit(w), fit(h))
    }

    /// The decoded upright pixel size of a stored `width` x `height` image
    /// after applying `orientation`.
    pub fn target_size_oriented(
        self,
        width: u32,
        height: u32,
        orientation: Orientation,
    ) -> (u32, u32) {
        if swaps_axes(orientation) {
            self.target_size(height, width)
        } else {
            self.target_size(width, height)
        }
    }

    fn stored_target_size(self, width: u32, height: u32, orientation: Orientation) -> (u32, u32) {
        let (upright_w, upright_h) = self.target_size_oriented(width, height, orientation);
        if swaps_axes(orientation) {
            (upright_h, upright_w)
        } else {
            (upright_w, upright_h)
        }
    }

    /// Stream an upright sequential PNG directly into `RasterImageStrip`s so
    /// neither the full-resolution source nor a second contiguous output copy
    /// is ever held in memory.
    fn decode_png_strips(
        self,
        bytes: &[u8],
        width: u32,
        height: u32,
        (target_width, target_height): (u32, u32),
    ) -> Result<Option<Vec<RasterImageStrip>>, String> {
        let mut writer = StripWriter::new(target_width, target_height, self.target_dimension);
        let streamed = self.stream_png_rows(
            bytes,
            width,
            height,
            (target_width, target_height),
            |row| writer.push_row(row),
        )?;
        Ok(streamed.then(|| writer.finish()))
    }

    /// Stream an oriented sequential PNG row by row into `target` before turning
    /// the reduced buffer upright.
    fn decode_scaled_png(
        self,
        bytes: &[u8],
        width: u32,
        height: u32,
        (target_width, target_height): (u32, u32),
    ) -> Result<Option<DynamicImage>, String> {
        let out_bytes = u64::from(target_width)
            .checked_mul(u64::from(target_height))
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| "PNG target allocation overflows".to_string())?;
        let mut out = Vec::new();
        let streamed = self.stream_png_rows(
            bytes,
            width,
            height,
            (target_width, target_height),
            |row| {
                if out.is_empty() {
                    out.reserve_exact(out_bytes as usize);
                }
                out.extend_from_slice(row);
            },
        )?;
        if !streamed {
            return Ok(None);
        }
        image::RgbaImage::from_raw(target_width, target_height, out)
            .map(|img| Some(DynamicImage::ImageRgba8(img)))
            .ok_or_else(|| "PNG scaled output size mismatch".into())
    }

    fn stream_png_rows(
        self,
        bytes: &[u8],
        width: u32,
        height: u32,
        (target_width, target_height): (u32, u32),
        mut on_row: impl FnMut(&[u8]),
    ) -> Result<bool, String> {
        let limits = png::Limits {
            bytes: self.max_alloc.min(usize::MAX as u64) as usize,
        };
        let mut decoder = png::Decoder::new_with_limits(Cursor::new(bytes), limits);
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
        let info = reader.info();
        if info.width != width || info.height != height {
            return Err("PNG header dimensions do not match".into());
        }
        let exceeds_generic = width > self.max_source_dimension
            || height > self.max_source_dimension
            || u64::from(width) * u64::from(height) > self.max_source_pixels;
        // Adam7 interlaced PNGs store odd rows in the final pass at the end of
        // the stream, so they cannot be reduced sequentially without buffering.
        if info.interlaced {
            if exceeds_generic {
                return Err("Interlaced PNG exceeds the document decoder limits".into());
            }
            return Ok(false);
        }
        let needs_stream = (target_width, target_height) != (width, height)
            || exceeds_generic
            || height > self.target_dimension
            || info.bit_depth == png::BitDepth::Sixteen;
        if !needs_stream || target_width > width || target_height > height {
            return Ok(false);
        }
        let (color_type, png::BitDepth::Eight) = reader.output_color_type() else {
            return Err("Unsupported PNG output sample format".into());
        };
        let channels: usize = match color_type {
            png::ColorType::Grayscale => 1,
            png::ColorType::GrayscaleAlpha => 2,
            png::ColorType::Rgb => 3,
            png::ColorType::Rgba => 4,
            png::ColorType::Indexed => return Err("Unexpanded indexed PNG output".into()),
        };
        let row_bytes = usize::try_from(width)
            .ok()
            .and_then(|w| w.checked_mul(channels))
            .ok_or_else(|| "PNG row size overflows".to_string())?;
        let out_width = usize::try_from(target_width).map_err(|_| "Invalid target width")?;
        let out_bytes = u64::from(target_width)
            .checked_mul(u64::from(target_height))
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| "PNG target allocation overflows".to_string())?;
        let scratch_bytes = (out_width as u64)
            .saturating_mul(68)
            .saturating_add(row_bytes as u64);
        if out_bytes.saturating_add(scratch_bytes) > self.max_alloc {
            return Err("PNG exceeds the document decoder's allocation limit".into());
        }

        let mut row_rgba = Vec::with_capacity(out_width * 4);
        let mut horz = vec![[0_u64; 4]; out_width];
        let mut acc = vec![[0_u64; 4]; out_width];
        let (src_w, src_h) = (u64::from(width), u64::from(height));
        let (dst_w, dst_h) = (u64::from(target_width), u64::from(target_height));
        let area = src_w * src_h;
        let mut y_rem = src_h;

        for _ in 0..height {
            let row = reader
                .next_row()
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "PNG ended before all rows were decoded".to_string())?;
            let data = row.data();
            if data.len() != row_bytes {
                return Err("PNG decoded row size mismatch".into());
            }
            reduce_png_row(data, color_type, src_w, dst_w, &mut horz);

            if dst_h < y_rem {
                for (dst, src) in acc.iter_mut().zip(&horz) {
                    for (d, &s) in dst.iter_mut().zip(src) {
                        *d += dst_h * s;
                    }
                }
                y_rem -= dst_h;
            } else {
                let spill = dst_h - y_rem;
                row_rgba.clear();
                for (dst, src) in acc.iter_mut().zip(&horz) {
                    for (d, &s) in dst.iter_mut().zip(src) {
                        *d += y_rem * s;
                    }
                    emit_premultiplied_pixel(*dst, area, &mut row_rgba);
                    for (d, &s) in dst.iter_mut().zip(src) {
                        *d = spill * s;
                    }
                }
                on_row(&row_rgba);
                y_rem = src_h - spill;
            }
        }
        Ok(true)
    }

    /// Decode a large JPEG at a reduced size using the decoder's IDCT scaling,
    /// at the smallest reduction that keeps the target resolution and fits
    /// `max_alloc`. `Ok(None)` defers to the general decoder for streams this
    /// decoder rejects.
    fn decode_scaled_jpeg(
        self,
        bytes: &[u8],
        width: u32,
        height: u32,
        (target_width, target_height): (u32, u32),
    ) -> Result<Option<DynamicImage>, String> {
        let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
        decoder.set_max_decoding_buffer_size(self.max_alloc.min(usize::MAX as u64) as usize);
        if decoder.read_info().is_err() {
            return Ok(None);
        }
        let Some(info) = decoder.info() else {
            return Ok(None);
        };
        // Progressive and lossless scans keep every full-resolution coefficient
        // until the last scan, whatever the output scale. The general decoder
        // does the same, so these are refused rather than deferred.
        if info.coding_process != jpeg_decoder::CodingProcess::DctSequential
            && u64::from(width) * u64::from(height) > self.max_source_pixels
        {
            return Err("Progressive JPEG exceeds the document decoder limits".into());
        }
        let channels: u64 = match info.pixel_format {
            jpeg_decoder::PixelFormat::RGB24 => 3,
            jpeg_decoder::PixelFormat::L8 => 1,
            jpeg_decoder::PixelFormat::CMYK32 => 4,
            _ => return Ok(None),
        };
        let mut divisor = [8, 4, 2]
            .into_iter()
            .find(|&divisor| {
                width.div_ceil(divisor) >= target_width && height.div_ceil(divisor) >= target_height
            })
            .unwrap_or(1);
        let scaled_bytes = |divisor: u32| {
            u64::from(width.div_ceil(divisor)) * u64::from(height.div_ceil(divisor)) * channels
        };
        while divisor < 8 && scaled_bytes(divisor) > self.max_alloc {
            divisor *= 2;
        }
        let Ok((w, h)) = decoder.scale(
            width.div_ceil(divisor) as u16,
            height.div_ceil(divisor) as u16,
        ) else {
            return Ok(None);
        };
        let Ok(pixels) = decoder.decode() else {
            return Ok(None);
        };
        let (w, h) = (u32::from(w), u32::from(h));
        Ok(match info.pixel_format {
            jpeg_decoder::PixelFormat::RGB24 => {
                image::RgbImage::from_raw(w, h, pixels).map(DynamicImage::ImageRgb8)
            }
            jpeg_decoder::PixelFormat::CMYK32 => {
                image::RgbImage::from_raw(w, h, cmyk_to_rgb(&pixels)).map(DynamicImage::ImageRgb8)
            }
            _ => image::GrayImage::from_raw(w, h, pixels).map(DynamicImage::ImageLuma8),
        })
    }
}

fn swaps_axes(orientation: Orientation) -> bool {
    matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

fn reduce_png_row(
    data: &[u8],
    color_type: png::ColorType,
    src_w: u64,
    dst_w: u64,
    horz: &mut [[u64; 4]],
) {
    horz.fill([0; 4]);
    let mut x_d = 0_usize;
    let mut x_rem = src_w;
    let mut push = |sample: [u64; 4]| {
        if dst_w < x_rem {
            for (h, &s) in horz[x_d].iter_mut().zip(&sample) {
                *h += dst_w * s;
            }
            x_rem -= dst_w;
        } else {
            let spill = dst_w - x_rem;
            for (h, &s) in horz[x_d].iter_mut().zip(&sample) {
                *h += x_rem * s;
            }
            x_d += 1;
            x_rem = src_w - spill;
            if spill > 0 {
                for (h, &s) in horz[x_d].iter_mut().zip(&sample) {
                    *h += spill * s;
                }
            }
        }
    };
    match color_type {
        png::ColorType::Grayscale => {
            for &g in data {
                let v = u64::from(g) * 255;
                push([v, v, v, 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in data.as_chunks::<2>().0 {
                let (g, a) = (u64::from(px[0]), u64::from(px[1]));
                let ga = g * a;
                push([ga, ga, ga, a]);
            }
        }
        png::ColorType::Rgb => {
            for px in data.as_chunks::<3>().0 {
                push([
                    u64::from(px[0]) * 255,
                    u64::from(px[1]) * 255,
                    u64::from(px[2]) * 255,
                    255,
                ]);
            }
        }
        png::ColorType::Rgba => {
            for px in data.as_chunks::<4>().0 {
                let a = u64::from(px[3]);
                push([
                    u64::from(px[0]) * a,
                    u64::from(px[1]) * a,
                    u64::from(px[2]) * a,
                    a,
                ]);
            }
        }
        png::ColorType::Indexed => {}
    }
}

fn emit_premultiplied_pixel(acc: [u64; 4], area: u64, out: &mut Vec<u8>) {
    let alpha_sum = acc[3];
    let alpha = ((alpha_sum + area / 2) / area) as u8;
    if alpha == 0 || alpha_sum == 0 {
        out.extend_from_slice(&[0, 0, 0, 0]);
        return;
    }
    let channel = |sum: u64| ((sum + alpha_sum / 2) / alpha_sum).min(255) as u8;
    out.extend_from_slice(&[channel(acc[0]), channel(acc[1]), channel(acc[2]), alpha]);
}

#[derive(Clone, Copy)]
struct StripPlan {
    y: u32,
    paint_height: u32,
    sample_y: u32,
    height: u32,
}

fn plan_strips(pixel_height: u32, max_strip_height: u32) -> Vec<StripPlan> {
    let max_strip_height = max_strip_height.max(1);
    if pixel_height <= max_strip_height {
        return vec![StripPlan {
            y: 0,
            paint_height: pixel_height,
            sample_y: 0,
            height: pixel_height,
        }];
    }
    let mut plans = Vec::new();
    let mut y = 0_u32;
    while y < pixel_height {
        let top_halo = u32::from(y > 0 && max_strip_height >= 2);
        let sample_y = y - top_halo;
        let remaining = pixel_height - y;
        let (paint_height, bottom_halo) = if top_halo + remaining <= max_strip_height {
            (remaining, 0)
        } else {
            let bottom_halo = u32::from(max_strip_height >= top_halo + 2);
            ((max_strip_height - top_halo - bottom_halo).max(1), bottom_halo)
        };
        plans.push(StripPlan {
            y,
            paint_height,
            sample_y,
            height: top_halo + paint_height + bottom_halo,
        });
        y += paint_height;
    }
    plans
}

struct StripWriter {
    row_stride: usize,
    plans: Vec<StripPlan>,
    buffers: Vec<Vec<u8>>,
    finished: Vec<RasterImageStrip>,
    next_plan: usize,
    row_y: u32,
}

impl StripWriter {
    fn new(pixel_width: u32, pixel_height: u32, max_strip_height: u32) -> Self {
        let plans = plan_strips(pixel_height, max_strip_height);
        let count = plans.len();
        Self {
            row_stride: (pixel_width as usize) * 4,
            plans,
            buffers: vec![Vec::new(); count],
            finished: Vec::with_capacity(count),
            next_plan: 0,
            row_y: 0,
        }
    }

    fn push_row(&mut self, row: &[u8]) {
        let y = self.row_y;
        self.row_y += 1;
        for idx in self.next_plan..self.plans.len() {
            let plan = self.plans[idx];
            if y < plan.sample_y {
                break;
            }
            if y < plan.sample_y + plan.height {
                let buf = &mut self.buffers[idx];
                if buf.is_empty() {
                    buf.reserve_exact((plan.height as usize) * self.row_stride);
                }
                buf.extend_from_slice(row);
                if y + 1 == plan.sample_y + plan.height {
                    let bytes = std::mem::take(buf);
                    self.finished.push(RasterImageStrip {
                        y: plan.y,
                        paint_height: plan.paint_height,
                        sample_y: plan.sample_y,
                        height: plan.height,
                        data: Blob::new(Arc::new(bytes)),
                    });
                    self.next_plan = idx + 1;
                }
            }
        }
    }

    fn finish(self) -> Vec<RasterImageStrip> {
        self.finished
    }
}

/// Split an upright RGBA8 buffer into horizontal strips of at most
/// `max_strip_height` rows. Strips meeting at an internal seam each retain one
/// extra neighbour row so bilinear filtering across the seam matches an
/// unbroken texture.
fn split_rgba_strips(
    pixel_width: u32,
    pixel_height: u32,
    max_strip_height: u32,
    rgba: Vec<u8>,
) -> Vec<RasterImageStrip> {
    let plans = plan_strips(pixel_height, max_strip_height);
    if let [plan] = plans.as_slice() {
        return vec![RasterImageStrip {
            y: plan.y,
            paint_height: plan.paint_height,
            sample_y: plan.sample_y,
            height: plan.height,
            data: Blob::new(Arc::new(rgba)),
        }];
    }
    let row_stride = (pixel_width as usize) * 4;
    plans
        .into_iter()
        .map(|plan| {
            let start = (plan.sample_y as usize) * row_stride;
            let end = ((plan.sample_y + plan.height) as usize) * row_stride;
            RasterImageStrip {
                y: plan.y,
                paint_height: plan.paint_height,
                sample_y: plan.sample_y,
                height: plan.height,
                data: Blob::new(Arc::new(rgba[start..end].to_vec())),
            }
        })
        .collect()
}

/// Convert the decoder's CMYK output to RGB, as `image` did while it decoded
/// JPEGs with jpeg-decoder.
fn cmyk_to_rgb(cmyk: &[u8]) -> Vec<u8> {
    cmyk.as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| {
            let k = 255 - u16::from(pixel[3]);
            [0, 1, 2].map(|channel| ((255 - u16::from(pixel[channel])) * k / 255) as u8)
        })
        .collect()
}

/// Reduce an image to `target`, the size `target_size` gives its source.
/// Colour is averaged premultiplied, so fully transparent pixels do not
/// darken the edges of translucent images.
fn downscale(image: DynamicImage, (target_width, target_height): (u32, u32)) -> DynamicImage {
    let target_width = target_width.min(image.width());
    let target_height = target_height.min(image.height());
    if image.width() <= target_width && image.height() <= target_height {
        return image;
    }
    if !image.color().has_alpha() {
        return image.thumbnail_exact(target_width, target_height);
    }
    let mut rgba = image.into_rgba8();
    for pixel in rgba.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
        }
    }
    let mut reduced = DynamicImage::ImageRgba8(rgba)
        .thumbnail_exact(target_width, target_height)
        .into_rgba8();
    for pixel in reduced.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            if let Some(value) = (u16::from(*channel) * 255 + alpha / 2).checked_div(alpha) {
                *channel = value.min(255) as u8;
            }
        }
    }
    DynamicImage::ImageRgba8(reduced)
}

#[cfg(test)]
mod tests {
    use super::{ImageDecodeLimits, cmyk_to_rgb};

    fn test_limits() -> ImageDecodeLimits {
        ImageDecodeLimits {
            max_source_dimension: 4096,
            max_source_pixels: 8 * 1024 * 1024,
            max_jpeg_source_dimension: 16_384,
            max_jpeg_source_pixels: 64 * 1024 * 1024,
            max_alloc: 32 * 1024 * 1024,
            target_dimension: 4096,
            target_pixels: 2048 * 2048,
        }
    }

    fn png_crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0_u32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn with_png_exif_orientation(png: &[u8], orientation: u16) -> Vec<u8> {
        let mut tiff = b"II*\0".to_vec();
        tiff.extend_from_slice(&8_u32.to_le_bytes());
        tiff.extend_from_slice(&1_u16.to_le_bytes());
        tiff.extend_from_slice(&0x0112_u16.to_le_bytes());
        tiff.extend_from_slice(&3_u16.to_le_bytes());
        tiff.extend_from_slice(&1_u32.to_le_bytes());
        tiff.extend_from_slice(&u32::from(orientation).to_le_bytes());
        tiff.extend_from_slice(&0_u32.to_le_bytes());

        let mut chunk = Vec::with_capacity(4 + tiff.len());
        chunk.extend_from_slice(b"eXIf");
        chunk.extend_from_slice(&tiff);
        let crc = png_crc32(&chunk);

        let mut out = png[..33].to_vec();
        out.extend_from_slice(&(tiff.len() as u32).to_be_bytes());
        out.extend_from_slice(&chunk);
        out.extend_from_slice(&crc.to_be_bytes());
        out.extend_from_slice(&png[33..]);
        out
    }

    #[test]
    fn cmyk_ink_converts_to_rgb() {
        // White paper, full cyan, and full black.
        let cmyk = [0, 0, 0, 0, 255, 0, 0, 0, 0, 0, 0, 255];
        assert_eq!(cmyk_to_rgb(&cmyk), [255, 255, 255, 0, 255, 255, 0, 0, 0]);
    }

    #[test]
    fn tall_png_streams_into_atlas_sized_strips_with_seam_halo() {
        let (width, height) = (1047_u32, 13_968_u32);
        let mut raw = vec![0_u8; (width * height) as usize];
        for y in 0..height {
            let shade = if y < height / 3 {
                40
            } else if y < 2 * height / 3 {
                120
            } else {
                220
            };
            let start = (y * width) as usize;
            raw[start..start + width as usize].fill(shade);
        }
        let mut encoded = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut encoded, width, height);
            encoder.set_color(png::ColorType::Grayscale);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&raw).unwrap();
        }
        drop(raw);

        let decoded = test_limits().decode(&encoded).unwrap();
        assert_eq!((decoded.width, decoded.height), (1047, 13_968));
        assert_eq!((decoded.pixel_width, decoded.pixel_height), (560, 7480));
        assert_eq!(decoded.strips.len(), 2);
        assert!(decoded.strips.iter().all(|strip| strip.height <= 4096));

        let first = &decoded.strips[0];
        let second = &decoded.strips[1];
        assert_eq!((first.y, first.paint_height, first.height), (0, 4095, 4096));
        assert_eq!(
            (second.y, second.paint_height, second.sample_y, second.height),
            (4095, 3385, 4094, 3386),
        );

        // Both strips carry rows 4094 and 4095 across the seam at y = 4095.
        let stride = (decoded.pixel_width as usize) * 4;
        let first_seam = &first.data.as_ref()[4094 * stride..4096 * stride];
        let second_seam = &second.data.as_ref()[..2 * stride];
        assert_eq!(first_seam, second_seam);
        assert_eq!(first.data.as_ref()[..4], [40, 40, 40, 255]);
        let tail = &second.data.as_ref()[second.data.len() - 4..];
        assert_eq!(tail, [220, 220, 220, 255]);
    }

    #[test]
    fn streamed_png_normalizes_palette_16bit_gray_alpha_and_orientation() {
        let limits = ImageDecodeLimits {
            target_dimension: 200,
            target_pixels: 200 * 200,
            ..test_limits()
        };

        // Palette + tRNS: alternating transparent black and opaque coral.
        let mut paletted = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut paletted, 400, 2);
            encoder.set_color(png::ColorType::Indexed);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_palette(vec![0, 0, 0, 240, 80, 40]);
            encoder.set_trns(vec![0, 255]);
            let mut writer = encoder.write_header().unwrap();
            let indices: Vec<u8> = (0..800).map(|i| (i % 2) as u8).collect();
            writer.write_image_data(&indices).unwrap();
        }
        let decoded = limits.decode(&paletted).unwrap();
        assert_eq!((decoded.pixel_width, decoded.pixel_height), (200, 1));
        assert_eq!(decoded.strips[0].data.as_ref()[..4], [240, 80, 40, 128]);

        // 16-bit RGB reduced 2x keeps the upper 8-bit sample values.
        let mut rgb16 = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut rgb16, 400, 4);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Sixteen);
            let mut writer = encoder.write_header().unwrap();
            let mut samples = Vec::with_capacity(400 * 4 * 6);
            for _ in 0..(400 * 4) {
                for hi in [30_u8, 140, 210] {
                    samples.extend_from_slice(&[hi, 0]);
                }
            }
            writer.write_image_data(&samples).unwrap();
        }
        let decoded = limits.decode(&rgb16).unwrap();
        assert_eq!((decoded.pixel_width, decoded.pixel_height), (200, 2));
        assert_eq!(decoded.strips[0].data.as_ref()[..4], [30, 140, 210, 255]);

        // GrayscaleAlpha premultiplies before averaging.
        let mut gray_alpha = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut gray_alpha, 400, 2);
            encoder.set_color(png::ColorType::GrayscaleAlpha);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            let mut samples = Vec::with_capacity(400 * 2 * 2);
            for i in 0..(400 * 2) {
                let pair = if i % 2 == 0 { [0, 0] } else { [220, 255] };
                samples.extend_from_slice(&pair);
            }
            writer.write_image_data(&samples).unwrap();
        }
        let decoded = limits.decode(&gray_alpha).unwrap();
        assert_eq!(decoded.strips[0].data.as_ref()[..4], [220, 220, 220, 128]);

        // Stored 500x60 with EXIF Rotate90 becomes upright 60x500 across 3 strips.
        let mut landscape = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut landscape, 500, 60);
            encoder.set_color(png::ColorType::Grayscale);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&vec![180; 500 * 60]).unwrap();
        }
        let rotated_tall = with_png_exif_orientation(&landscape, 6);
        let decoded = limits.decode(&rotated_tall).unwrap();
        assert_eq!((decoded.width, decoded.height), (60, 500));
        assert_eq!((decoded.pixel_width, decoded.pixel_height), (60, 500));
        assert_eq!(decoded.strips.len(), 3);
        assert!(decoded.strips.iter().all(|strip| strip.height <= 200));

        // Stored 60x500 with EXIF Rotate90 becomes upright 500x60, clamped to width 200.
        let mut portrait = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut portrait, 60, 500);
            encoder.set_color(png::ColorType::Grayscale);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&vec![180; 60 * 500]).unwrap();
        }
        let rotated_wide = with_png_exif_orientation(&portrait, 6);
        let decoded = limits.decode(&rotated_wide).unwrap();
        assert_eq!((decoded.width, decoded.height), (500, 60));
        assert_eq!((decoded.pixel_width, decoded.pixel_height), (200, 24));
        assert_eq!(decoded.strips.len(), 1);
    }

    #[test]
    fn oversized_interlaced_truncated_or_over_budget_png_is_refused() {
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 64, 5000);
            encoder.set_color(png::ColorType::Grayscale);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&vec![90; 64 * 5000]).unwrap();
        }

        // Unscaled tall sequential PNG (320k px <= 4.19M) splits into 2 strips.
        let ok = test_limits().decode(&png).unwrap();
        assert_eq!((ok.pixel_width, ok.pixel_height), (64, 5000));
        assert_eq!(ok.strips.len(), 2);

        // Adam7 interlaced header above max_source_dimension (4096) is refused.
        let mut interlaced = png.clone();
        interlaced[28] = 1;
        let crc = png_crc32(&interlaced[12..29]);
        interlaced[29..33].copy_from_slice(&crc.to_be_bytes());
        let err = test_limits().decode(&interlaced).unwrap_err();
        assert!(err.contains("Interlaced PNG"), "{err}");

        // Truncated IDAT stream on a downscaled tall PNG is refused.
        let tight = ImageDecodeLimits {
            target_pixels: 10_000,
            ..test_limits()
        };
        let truncated = &png[..png.len() / 2];
        assert!(tight.decode(truncated).is_err());

        // Allocation limit smaller than the target buffer is refused.
        let over_alloc = ImageDecodeLimits {
            max_alloc: 1024,
            target_pixels: 10_000,
            ..test_limits()
        };
        assert!(over_alloc.decode(&png).is_err());

        // Pre-IDAT metadata exceeding max_alloc is refused before decoding rows.
        let mut text_chunk = b"tEXtComment\0".to_vec();
        text_chunk.resize(4096, b'x');
        let text_crc = png_crc32(&text_chunk);
        let mut metadata_heavy = png[..33].to_vec();
        metadata_heavy.extend_from_slice(&((text_chunk.len() - 4) as u32).to_be_bytes());
        metadata_heavy.extend_from_slice(&text_chunk);
        metadata_heavy.extend_from_slice(&text_crc.to_be_bytes());
        metadata_heavy.extend_from_slice(&png[33..]);
        assert!(over_alloc.decode(&metadata_heavy).is_err());

        // Unscaled tall 16-bit RGBA PNG strips to 8-bit on the fly within a
        // 2 MiB max_alloc (full 16-bit buffer would require 2.56 MiB).
        let mut rgba16 = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut rgba16, 64, 5000);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Sixteen);
            let mut writer = encoder.write_header().unwrap();
            let row: Vec<u8> = [20_u8, 0, 120, 0, 200, 0, 255, 255].repeat(64);
            let mut all = Vec::with_capacity(row.len() * 5000);
            for _ in 0..5000 {
                all.extend_from_slice(&row);
            }
            writer.write_image_data(&all).unwrap();
        }
        let tight_alloc = ImageDecodeLimits {
            max_alloc: 2 * 1024 * 1024,
            ..test_limits()
        };
        let stripped16 = tight_alloc.decode(&rgba16).unwrap();
        assert_eq!((stripped16.pixel_width, stripped16.pixel_height), (64, 5000));
        assert_eq!(stripped16.strips.len(), 2);
        assert_eq!(stripped16.strips[0].data.as_ref()[..4], [20, 120, 200, 255]);
    }
}
