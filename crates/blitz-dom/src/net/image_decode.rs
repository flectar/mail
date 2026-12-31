use crate::node::RasterImageData;
use image::metadata::Orientation;
use image::{DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader};
use std::io::Cursor;

#[derive(Clone, Copy, Debug)]
pub struct ImageDecodeLimits {
    pub max_source_dimension: u32,
    pub max_source_pixels: u64,
    /// An image that is made smaller while it is read can be larger, as it is
    /// never held whole. JPEGs are, by native IDCT scaling, and PNGs that
    /// `png_reads_in_rows`. Lossless JPEGs keep every pixel while
    /// decoding, so they are held to `max_source_pixels`. So are progressive
    /// ones, unless their coefficients need no more memory than those of
    /// three full components of that size.
    pub max_reduced_source_dimension: u32,
    pub max_reduced_source_pixels: u64,
    /// The largest pixel buffer a decode of such an image may allocate.
    pub max_alloc: u64,
    /// The widest a decoded image stays. It may be taller, in strips.
    pub target_dimension: u32,
    /// The most pixels a decoded image keeps. Bounding the area rather than
    /// the sides keeps tall and wide images sharp for the same memory.
    pub target_pixels: u64,
    /// The most rows of a decoded image kept in one piece. A renderer then
    /// only needs the strips that show.
    pub strip_rows: u32,
}

/// The most pixels an image keeps for which its size isn't asked for first.
const DECODED_AT_ONCE: u64 = 128 * 128;

/// An image whose header was read and is within the limits.
struct Opened<'a> {
    decoder: Box<dyn ImageDecoder + 'a>,
    is_jpeg: bool,
    in_rows: bool,
    /// Its size as it is stored.
    source: (u32, u32),
    orientation: Orientation,
}

/// A JPEG that is about to be decoded at a reduced size.
struct ReducedJpeg<'a> {
    decoder: jpeg_decoder::Decoder<Cursor<&'a [u8]>>,
    info: jpeg_decoder::ImageInfo,
    size: (u32, u32),
    /// How many bytes its decoded pixels take.
    bytes: u64,
    /// Whether it is one above `max_source_pixels` whose scans are all kept.
    held_whole: bool,
}

impl ReducedJpeg<'_> {
    /// What its scans keep until the last one, whatever the reduction. A
    /// sequential one goes row by row.
    fn scan_bytes(&self, bytes: &[u8]) -> u64 {
        if self.info.coding_process == jpeg_decoder::CodingProcess::DctSequential {
            return 0;
        }
        coefficient_bytes(bytes).unwrap_or(0)
    }
}

impl ImageDecodeLimits {
    /// Bound decoding and retain intrinsic dimensions independently of pixels.
    /// JPEG uses native IDCT scaling and most PNGs are reduced row by row;
    /// other formats are resized after their bounded decode. The first frame
    /// is used for animated formats.
    ///
    /// EXIF orientation is applied, as `image-orientation: from-image` is the
    /// CSS default, so the intrinsic size is that of the upright image.
    pub fn decode(self, bytes: &[u8]) -> Result<RasterImageData, String> {
        self.decode_unless(bytes, || false)
    }

    /// `decode`, which gives up on a PNG it reads row by row, the slowest it
    /// takes, soon after `stopped` says so.
    pub fn decode_unless(
        self,
        bytes: &[u8],
        stopped: impl Fn() -> bool,
    ) -> Result<RasterImageData, String> {
        let Opened {
            decoder,
            is_jpeg,
            in_rows,
            source,
            orientation,
        } = self.open(bytes)?;
        let (width, height) = source;
        let target = self.target_size_oriented(source, orientation);
        let decoded = if in_rows && target != source {
            // Its colour profile is not kept while the rows are read.
            drop(decoder);
            self.decode_png_rows(bytes, source, target, stopped)?
        } else {
            let mut decoder = Some(decoder);
            let scaled_jpeg = if is_jpeg && target != source {
                // It holds a copy of the whole file.
                decoder = None;
                self.decode_scaled_jpeg(bytes, width, height, target)?
            } else {
                None
            };
            match scaled_jpeg {
                Some(image) => image,
                None => {
                    let mut decoder = match decoder {
                        Some(decoder) => decoder,
                        None => self.open(bytes)?.decoder,
                    };
                    let mut limits = image::Limits::default();
                    limits.max_image_width = Some(width);
                    limits.max_image_height = Some(height);
                    limits.max_alloc = Some(self.max_alloc);
                    decoder.set_limits(limits).map_err(|e| e.to_string())?;
                    // The general decoder allocates the whole source at once, and
                    // `set_limits` does not check that allocation. Other formats
                    // are already bounded by `max_source_pixels`, and a PNG that
                    // keeps its size by `target_pixels`; a JPEG admitted under
                    // the larger limits must fit `max_alloc` at full size.
                    if is_jpeg && decoder.total_bytes() > self.max_alloc {
                        return Err("JPEG exceeds the document decoder's allocation limit".into());
                    }
                    DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?
                }
            }
        };
        let mut decoded = downscale(decoded, target);
        decoded.apply_orientation(orientation);
        Ok(RasterImageData::in_strips(
            upright(source, orientation),
            (decoded.width(), decoded.height()),
            decoded.into_rgba8().into_raw(),
            self.strip_rows,
        ))
    }

    /// The most bytes [`decode`](Self::decode) holds at once beside `bytes`, by
    /// what their header says. With `size_first` it's none for an image that
    /// [`measure_large`](Self::measure_large) measures. It's none for one that
    /// is refused as well.
    pub fn working_bytes(self, bytes: &[u8], size_first: bool) -> u64 {
        let Ok(image) = self.open(bytes) else {
            return 0;
        };
        let pixels = |(width, height): (u32, u32)| u64::from(width) * u64::from(height);
        let target = self.target_size_oriented(image.source, image.orientation);
        if size_first && pixels(target) > DECODED_AT_ONCE {
            return 0;
        }
        // The pixels it keeps, and their copy in strips or turned upright.
        let kept = pixels(target) * 8;
        if target != image.source {
            if image.in_rows {
                return kept;
            }
            if image.is_jpeg {
                match self.reduce_jpeg(bytes, image.source, target) {
                    // The planes of its colors and the pixels made of them,
                    // which are made smaller after that.
                    Ok(Some(reduced)) => {
                        let decoded = 2 * reduced.bytes + reduced.scan_bytes(bytes);
                        return decoded.max(reduced.bytes + kept);
                    }
                    Ok(None) => {}
                    Err(_) => return 0,
                }
            }
        }
        (pixels(image.source) * 4).min(self.max_alloc) * 2 + kept
    }

    /// Read the header of an image and hold it to the limits.
    fn open(self, bytes: &[u8]) -> Result<Opened<'_>, String> {
        let mut reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| e.to_string())?;
        let is_jpeg = reader.format() == Some(ImageFormat::Jpeg);
        let in_rows = png_reads_in_rows(bytes);
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(self.max_alloc);
        reader.limits(limits);
        let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
        let (width, height) = decoder.dimensions();
        let (max_source_dimension, max_source_pixels) = if is_jpeg || in_rows {
            (
                self.max_reduced_source_dimension,
                self.max_reduced_source_pixels,
            )
        } else {
            (self.max_source_dimension, self.max_source_pixels)
        };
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
        Ok(Opened {
            decoder: Box::new(decoder),
            is_jpeg,
            in_rows,
            source: (width, height),
            orientation,
        })
    }

    /// The size of an image whose pixels would take more than
    /// [`DECODED_AT_ONCE`], from its header. `None` for a smaller one, which
    /// is as well decoded right away.
    pub fn measure_large(self, bytes: &[u8]) -> Result<Option<RasterImageData>, String> {
        let image = self.open(bytes)?;
        let (width, height) = upright(image.source, image.orientation);
        let (decoded_width, decoded_height) = self.target_size(width, height);
        if u64::from(decoded_width) * u64::from(decoded_height) <= DECODED_AT_ONCE {
            return Ok(None);
        }
        // Whether it is refused has to be known before it takes its place.
        if image.is_jpeg && (decoded_width, decoded_height) != (width, height) {
            let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
            if decoder.read_info().is_ok()
                && let Some(info) = decoder.info()
            {
                self.check_scans(bytes, &info, image.source)?;
            }
        }
        Ok(Some(RasterImageData::of_size(width, height)))
    }

    /// Progressive and lossless scans keep every full-resolution coefficient
    /// until the last scan, whatever the output scale. The general decoder
    /// does the same, so these are refused rather than deferred. Returns
    /// whether it is one above `max_source_pixels` that is allowed.
    fn check_scans(
        self,
        bytes: &[u8],
        info: &jpeg_decoder::ImageInfo,
        (width, height): (u32, u32),
    ) -> Result<bool, String> {
        let held_whole = info.coding_process != jpeg_decoder::CodingProcess::DctSequential
            && u64::from(width) * u64::from(height) > self.max_source_pixels;
        if held_whole
            && !(info.coding_process == jpeg_decoder::CodingProcess::DctProgressive
                && coefficient_bytes(bytes)
                    .is_some_and(|needed| needed <= self.max_source_pixels.saturating_mul(6)))
        {
            return Err("JPEG held whole exceeds the document decoder limits".into());
        }
        Ok(held_whole)
    }

    /// The size an image stored as `source` is decoded to before `orientation`
    /// turns it upright.
    pub fn target_size_oriented(self, source: (u32, u32), orientation: Orientation) -> (u32, u32) {
        let (width, height) = upright(source, orientation);
        upright(self.target_size(width, height), orientation)
    }

    /// Reduce a PNG to `target` while its rows are read, so that it is never
    /// held whole.
    fn decode_png_rows(
        self,
        bytes: &[u8],
        source: (u32, u32),
        target: (u32, u32),
        stopped: impl Fn() -> bool,
    ) -> Result<DynamicImage, String> {
        if u64::from(target.0) * u64::from(target.1) * 4 > self.max_alloc {
            return Err("PNG exceeds the document decoder's allocation limit".into());
        }
        let limits = png::Limits {
            bytes: self.max_alloc.min(usize::MAX as u64) as usize,
        };
        let mut decoder = png::Decoder::new_with_limits(Cursor::new(bytes), limits);
        decoder.set_ignore_text_chunk(true);
        decoder.set_ignore_iccp_chunk(true);
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
        let (color, depth) = reader.output_color_type();
        let channels = color.samples();
        let mut reducer = RowReducer::new(source, target);
        for y in 0..source.1 {
            if y % ROWS_BETWEEN_STOPS == 0 && stopped() {
                return Err("The image is no longer wanted".into());
            }
            let row = reader
                .next_row()
                .map_err(|e| e.to_string())?
                .ok_or("PNG ended before its last row")?;
            // Rounded as `image` rounds 16 bits to 8.
            let eight_bits =
                |sample: &[u8; 2]| ((u32::from(u16::from_be_bytes(*sample)) + 128) / 257) as u8;
            match depth {
                png::BitDepth::Sixteen => {
                    let samples = row.data().as_chunks::<2>().0;
                    reducer.push(samples.chunks_exact(channels).map(|pixel| {
                        let mut eight = [0; 4];
                        for (to, from) in eight.iter_mut().zip(pixel) {
                            *to = eight_bits(from);
                        }
                        to_rgba(&eight[..channels])
                    }));
                }
                _ => reducer.push(row.data().chunks_exact(channels).map(to_rgba)),
            }
        }
        image::RgbaImage::from_raw(target.0, target.1, reducer.pixels)
            .map(DynamicImage::ImageRgba8)
            .ok_or_else(|| "PNG rows do not fill the image".into())
    }

    /// The largest size an upright `width` x `height` image is decoded to:
    /// within both the width and the pixel budget, keeping its aspect ratio.
    pub fn target_size(self, width: u32, height: u32) -> (u32, u32) {
        let (w, h) = (f64::from(width), f64::from(height));
        let scale = (f64::from(self.target_dimension) / w)
            .min((self.target_pixels as f64 / (w * h)).sqrt())
            .min(1.0);
        if scale >= 1.0 {
            return (width, height);
        }
        // A side that comes to a whole number can be computed a little below it.
        let fit = |side: f64| ((side * scale + 1e-6).floor() as u32).max(1);
        (fit(w), fit(h))
    }

    /// Set up the decoder's IDCT scaling for a large JPEG, at the smallest
    /// reduction that keeps the target resolution and fits `max_alloc`.
    /// `Ok(None)` defers to the general decoder for streams this decoder
    /// rejects.
    fn reduce_jpeg(
        self,
        bytes: &[u8],
        (width, height): (u32, u32),
        (target_width, target_height): (u32, u32),
    ) -> Result<Option<ReducedJpeg<'_>>, String> {
        let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
        decoder.set_max_decoding_buffer_size(self.max_alloc.min(usize::MAX as u64) as usize);
        if decoder.read_info().is_err() {
            return Ok(None);
        }
        let Some(info) = decoder.info() else {
            return Ok(None);
        };
        let held_whole = self.check_scans(bytes, &info, (width, height))?;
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
        let size = (u32::from(w), u32::from(h));
        Ok(Some(ReducedJpeg {
            decoder,
            info,
            size,
            bytes: u64::from(size.0) * u64::from(size.1) * channels,
            held_whole,
        }))
    }

    /// Decode a large JPEG at a reduced size. `Ok(None)` defers to the general
    /// decoder.
    fn decode_scaled_jpeg(
        self,
        bytes: &[u8],
        width: u32,
        height: u32,
        target: (u32, u32),
    ) -> Result<Option<DynamicImage>, String> {
        let Some(mut jpeg) = self.reduce_jpeg(bytes, (width, height), target)? else {
            return Ok(None);
        };
        let pixels = match jpeg.decoder.decode() {
            Ok(pixels) => pixels,
            Err(error) if jpeg.held_whole => return Err(error.to_string()),
            Err(_) => return Ok(None),
        };
        let (w, h) = jpeg.size;
        Ok(match jpeg.info.pixel_format {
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

/// The memory the decoder takes for the coefficients of a progressive JPEG,
/// 16 bits for each. Every component has its blocks, by its sampling factors,
/// in as many whole MCUs as cover the image (ITU T.81, A.2.4). `None` if the
/// decoder can't read the frame header.
fn coefficient_bytes(bytes: &[u8]) -> Option<u64> {
    let mut read = Cursor::new(bytes);
    let mut decoder = jpeg_decoder::Decoder::new(&mut read);
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    drop(decoder);
    let count = match info.pixel_format {
        jpeg_decoder::PixelFormat::L8 => 1,
        jpeg_decoder::PixelFormat::RGB24 => 3,
        jpeg_decoder::PixelFormat::CMYK32 => 4,
        _ => return None,
    };
    // It has read as far as the end of the frame header, whose last bytes are
    // three for each component. The second holds its sampling factors.
    let end = usize::try_from(read.position()).ok()?;
    let components = bytes.get(end.checked_sub(3 * count)?..end)?;
    let sampling = || {
        components
            .iter()
            .skip(1)
            .step_by(3)
            .map(|factors| (u64::from(factors >> 4), u64::from(factors & 15)))
    };
    let across = sampling().map(|(h, _)| h).max()?;
    let down = sampling().map(|(_, v)| v).max()?;
    // Both are 1 to 4 and a side is at most 65535, so nothing overflows.
    let mcus =
        u64::from(info.width).div_ceil(8 * across) * u64::from(info.height).div_ceil(8 * down);
    Some(mcus * sampling().map(|(h, v)| h * v).sum::<u64>() * 64 * 2)
}

/// How many rows of a PNG are read before asking again whether to stop.
const ROWS_BETWEEN_STOPS: u32 = 64;

/// Whether `bytes` are a PNG whose rows are stored from top to bottom, so that
/// it can be made smaller without holding it whole. The rows of an interlaced
/// one are spread over the file.
pub fn png_reads_in_rows(bytes: &[u8]) -> bool {
    // The interlace method is the last byte of the header chunk, always first.
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        && bytes.get(12..16).is_some_and(|name| name == b"IHDR")
        && bytes.get(28) == Some(&0)
}

/// `size` with its sides swapped if `orientation` turns the image a quarter.
fn upright((width, height): (u32, u32), orientation: Orientation) -> (u32, u32) {
    match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (height, width),
        _ => (width, height),
    }
}

/// One pixel of a PNG that has no palette left.
fn to_rgba(pixel: &[u8]) -> [u8; 4] {
    match *pixel {
        [gray] => [gray, gray, gray, 255],
        [gray, alpha] => [gray, gray, gray, alpha],
        [r, g, b] => [r, g, b, 255],
        [r, g, b, a] => [r, g, b, a],
        _ => [0; 4],
    }
}

/// Reduces an image given row by row. Each pixel it makes is the average of
/// the area it covers, and colour counts by its alpha, so fully transparent
/// pixels do not darken the edges of translucent images.
struct RowReducer {
    source: (u64, u64),
    target: (u64, u64),
    /// The row being read, reduced in width. Sums are of colour times alpha,
    /// and of alpha.
    row: Vec<[u64; 4]>,
    /// The sums of the row being made.
    sums: Vec<[u64; 4]>,
    /// How much of the height that row covers is still to come. A row read is
    /// as high as `target.1` and a row made as high as `source.1`.
    missing: u64,
    pixels: Vec<u8>,
}

impl RowReducer {
    /// Neither side of `target` may be longer than that of `source`.
    fn new(source: (u32, u32), target: (u32, u32)) -> Self {
        Self {
            source: (source.0.into(), source.1.into()),
            target: (target.0.into(), target.1.into()),
            row: vec![[0; 4]; target.0 as usize],
            sums: vec![[0; 4]; target.0 as usize],
            missing: source.1.into(),
            pixels: Vec::with_capacity(target.0 as usize * target.1 as usize * 4),
        }
    }

    fn push(&mut self, pixels: impl Iterator<Item = [u8; 4]>) {
        self.row.fill([0; 4]);
        let mut made = self.row.iter_mut();
        let mut current = made.next();
        let mut missing = self.source.0;
        for [r, g, b, a] in pixels {
            let alpha = u64::from(a);
            let pixel = [r, g, b, 255].map(|channel| u64::from(channel) * alpha);
            let mut width = self.target.0;
            if width >= missing {
                if let Some(sums) = current {
                    add(sums, pixel, missing);
                }
                width -= missing;
                missing = self.source.0;
                current = made.next();
            }
            if let Some(sums) = &mut current {
                add(sums, pixel, width);
            }
            missing -= width;
        }

        let mut height = self.target.1;
        if height >= self.missing {
            self.add_row(self.missing);
            height -= self.missing;
            self.missing = self.source.1;
            let area = self.source.0 * self.source.1 * 255;
            for sums in &mut self.sums {
                let [r, g, b, a] = *sums;
                // `a` is 255 times the sum of alpha.
                let colour = |sum: u64| (sum * 255 + a / 2).checked_div(a).unwrap_or(0) as u8;
                let alpha = ((a + area / 2) / area) as u8;
                self.pixels.extend([colour(r), colour(g), colour(b), alpha]);
                *sums = [0; 4];
            }
        }
        self.add_row(height);
        self.missing -= height;
    }

    fn add_row(&mut self, height: u64) {
        for (sums, pixel) in self.sums.iter_mut().zip(&self.row) {
            add(sums, *pixel, height);
        }
    }
}

fn add(sums: &mut [u64; 4], pixel: [u64; 4], weight: u64) {
    for (sum, channel) in sums.iter_mut().zip(pixel) {
        *sum += channel * weight;
    }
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

/// Reduce an image to `target`, the size `target_size` gives its source. A
/// JPEG comes at less than twice that, where giving each of its pixels to one
/// of the target's shows as a pattern of lines.
fn downscale(image: DynamicImage, target: (u32, u32)) -> DynamicImage {
    let (width, height) = image.dimensions();
    if width <= target.0 && height <= target.1 {
        return image;
    }
    let target = (target.0.min(width), target.1.min(height));
    let mut reducer = RowReducer::new((width, height), target);
    let pixels = width as usize;
    match &image {
        DynamicImage::ImageLuma8(image) => {
            for row in image.chunks_exact(pixels) {
                reducer.push(row.iter().map(|&gray| [gray, gray, gray, 255]));
            }
        }
        DynamicImage::ImageRgb8(image) => {
            for row in image.chunks_exact(pixels * 3) {
                let row = row.as_chunks::<3>().0;
                reducer.push(row.iter().map(|&[r, g, b]| [r, g, b, 255]));
            }
        }
        DynamicImage::ImageRgba8(image) => {
            for row in image.chunks_exact(pixels * 4) {
                reducer.push(row.as_chunks::<4>().0.iter().copied());
            }
        }
        image => {
            for y in 0..height {
                reducer.push((0..width).map(|x| image.get_pixel(x, y).0));
            }
        }
    }
    let reduced = image::RgbaImage::from_raw(target.0, target.1, reducer.pixels);
    DynamicImage::ImageRgba8(reduced.expect("each row was reduced"))
}

#[cfg(test)]
mod tests {
    use super::{ImageDecodeLimits, cmyk_to_rgb, downscale};
    use image::{DynamicImage, ImageFormat};
    use png::{BitDepth, ColorType};
    use std::cell::Cell;
    use std::io::Cursor;

    const LIMITS: ImageDecodeLimits = ImageDecodeLimits {
        max_source_dimension: 4096,
        max_source_pixels: 8 * 1024 * 1024,
        max_reduced_source_dimension: 16_384,
        max_reduced_source_pixels: 64 * 1024 * 1024,
        max_alloc: 32 * 1024 * 1024,
        target_dimension: 4096,
        target_pixels: 2048 * 2048,
        strip_rows: 1024,
    };

    fn png(
        (width, height): (u32, u32),
        color: ColorType,
        depth: BitDepth,
        extra: impl FnOnce(&mut png::Encoder<'_, &mut Vec<u8>>),
        data: &[u8],
    ) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(color);
        encoder.set_depth(depth);
        encoder.set_filter(png::Filter::NoFilter);
        extra(&mut encoder);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(data).unwrap();
        writer.finish().unwrap();
        bytes
    }

    fn gray(width: u32, height: u32) -> Vec<u8> {
        let rows: Vec<u8> = (0..height)
            .flat_map(|y| vec![(y * 255 / height) as u8; width as usize])
            .collect();
        png(
            (width, height),
            ColorType::Grayscale,
            BitDepth::Eight,
            |_| (),
            &rows,
        )
    }

    fn crc(bytes: &[u8]) -> [u8; 4] {
        let crc = bytes.iter().fold(!0_u32, |crc, &byte| {
            (0..8).fold(crc ^ u32::from(byte), |crc, _| {
                (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
            })
        });
        (!crc).to_be_bytes()
    }

    /// `png` with one more chunk behind its header.
    fn with_chunk(png: &[u8], name: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let chunk = [name.as_slice(), data].concat();
        let length = (data.len() as u32).to_be_bytes();
        [&png[..33], &length, &chunk, &crc(&chunk), &png[33..]].concat()
    }

    /// `png` with an EXIF orientation of 6, which `Rotate90` undoes.
    fn turned(png: &[u8]) -> Vec<u8> {
        let exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        with_chunk(png, b"eXIf", exif)
    }

    /// The average of the area each pixel of a smaller image covers, computed
    /// one pixel at a time from the image as `image` decodes it.
    fn averaged(png: &[u8], (width, height): (u32, u32)) -> Vec<u8> {
        let image = image::load_from_memory(png).unwrap().into_rgba8();
        let covered = |at: u32, source: u32, size: u32| -> Vec<(u32, u64)> {
            // In parts of a source pixel so small that every edge is whole.
            let (start, end) = (at * source, (at + 1) * source);
            (0..source)
                .map(|i| {
                    let part = end.min((i + 1) * size).saturating_sub(start.max(i * size));
                    (i, u64::from(part))
                })
                .collect()
        };
        let mut pixels = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let (mut sums, mut alphas, mut area) = ([0; 3], 0, 0);
                for (from_y, high) in covered(y, image.height(), height) {
                    for (from_x, wide) in covered(x, image.width(), width) {
                        let [r, g, b, a] = image[(from_x, from_y)].0.map(u64::from);
                        let part = high * wide;
                        for (sum, channel) in sums.iter_mut().zip([r, g, b]) {
                            *sum += part * a * channel;
                        }
                        alphas += part * a;
                        area += part;
                    }
                }
                let average = |sum: u64, of: u64| match of {
                    0 => 0,
                    _ => ((sum + of / 2) / of) as u8,
                };
                pixels.extend(sums.map(|sum| average(sum, alphas)));
                pixels.push(average(alphas, area));
            }
        }
        pixels
    }

    #[test]
    fn a_photo_that_ends_early_is_made_smaller_all_the_same() {
        let mut photo = Cursor::new(Vec::new());
        image::RgbImage::from_fn(400, 300, |x, y| {
            image::Rgb([(x * y % 251) as u8, (x % 256) as u8, (y % 256) as u8])
        })
        .write_to(&mut photo, ImageFormat::Jpeg)
        .unwrap();
        let limits = ImageDecodeLimits {
            target_dimension: 100,
            ..LIMITS
        };
        let whole = photo.get_ref().as_slice();
        let cut = &whole[..whole.len() / 2];
        // The decoder that reduces it gives up, so the general one reads it.
        let reduced = |bytes| limits.decode_scaled_jpeg(bytes, 400, 300, (100, 75));
        assert!(reduced(whole).unwrap().is_some());
        assert!(reduced(cut).unwrap().is_none());
        for bytes in [whole, cut] {
            let image = limits.decode(bytes).unwrap();
            assert_eq!((image.width, image.height), (400, 300));
            assert_eq!((image.pixel_width, image.pixel_height), (100, 75));
        }
    }

    #[test]
    fn cmyk_ink_converts_to_rgb() {
        // White paper, full cyan, and full black.
        let cmyk = [0, 0, 0, 0, 255, 0, 0, 0, 0, 0, 0, 255];
        assert_eq!(cmyk_to_rgb(&cmyk), [255, 255, 255, 0, 255, 255, 0, 0, 0]);
    }

    #[test]
    fn png_rows_are_averaged_whatever_their_format() {
        use BitDepth::{Eight, Four, One, Sixteen, Two};
        use ColorType::{Grayscale, GrayscaleAlpha, Indexed, Rgb, Rgba};
        // Not a multiple of the size they are reduced to.
        let (width, height) = (11_u32, 7_u32);
        for (color, depth, trns) in [
            (Grayscale, One, None),
            (Grayscale, Two, None),
            (Grayscale, Four, None),
            (Grayscale, Eight, None),
            (Grayscale, Eight, Some(vec![0, 37])),
            (Grayscale, Sixteen, None),
            (GrayscaleAlpha, Eight, None),
            (GrayscaleAlpha, Sixteen, None),
            (Rgb, Eight, None),
            (Rgb, Eight, Some(vec![0, 37, 0, 74, 0, 111])),
            (Rgb, Sixteen, None),
            (Rgba, Eight, None),
            (Rgba, Sixteen, None),
            (Indexed, One, None),
            (Indexed, Two, Some(vec![0, 90, 200])),
            (Indexed, Four, Some(vec![0, 90, 200])),
        ] {
            let row = (width as usize * color.samples() * depth as usize).div_ceil(8);
            // Every sample differs from the ones beside it, down to its low bits.
            let data: Vec<u8> = (1..=row * height as usize)
                .map(|i| (i * 37) as u8)
                .collect();
            let has_trns = trns.is_some();
            let bytes = png(
                (width, height),
                color,
                depth,
                |encoder| {
                    if color == Indexed {
                        encoder.set_palette((0..48).map(|i| (i * 53) as u8).collect::<Vec<_>>());
                    }
                    if let Some(trns) = trns {
                        encoder.set_trns(trns);
                    }
                },
                &data,
            );
            for (target_dimension, target_pixels) in [(4, 77), (11, 24), (1, 77)] {
                let limits = ImageDecodeLimits {
                    target_dimension,
                    target_pixels,
                    ..LIMITS
                };
                let target = limits.target_size(width, height);
                assert!(target.0 < width && target.1 < height);
                let decoded = limits.decode(&bytes).unwrap();
                assert_eq!((decoded.width, decoded.height), (width, height));
                assert_eq!((decoded.pixel_width, decoded.pixel_height), target);
                assert_eq!(
                    decoded.strips[0].data.data(),
                    averaged(&bytes, target),
                    "{color:?} {depth:?}, transparency {has_trns}, to {target:?}"
                );
            }
        }
    }

    #[test]
    fn a_whole_image_is_averaged_as_png_rows_are() {
        let (width, height) = (11_u32, 7_u32);
        let target = (8, 5);
        let samples: Vec<u8> = (1..=width * height * 4).map(|i| (i * 37) as u8).collect();
        let rgba = image::RgbaImage::from_raw(width, height, samples).unwrap();
        let translucent = DynamicImage::ImageRgba8(rgba);
        for (whole, color) in [
            (translucent.clone(), ColorType::Rgba),
            (translucent.to_rgb8().into(), ColorType::Rgb),
            (translucent.to_luma8().into(), ColorType::Grayscale),
            (
                translucent.to_luma_alpha8().into(),
                ColorType::GrayscaleAlpha,
            ),
        ] {
            let bytes = png(
                (width, height),
                color,
                BitDepth::Eight,
                |_| (),
                whole.as_bytes(),
            );
            let reduced = downscale(whole, target).into_rgba8();
            assert_eq!(reduced.dimensions(), target);
            assert_eq!(reduced.into_raw(), averaged(&bytes, target), "{color:?}");
        }
    }

    #[test]
    fn an_even_pattern_shows_no_lines_when_it_is_made_a_little_smaller() {
        // As a JPEG comes from its own reduction, 1.33 times too large.
        let (width, target) = (400_usize, 300_usize);
        let reduced = |row: Vec<u8>| -> Vec<u8> {
            let image = image::GrayImage::from_raw(width as u32, 4, row.repeat(4)).unwrap();
            let image = downscale(DynamicImage::ImageLuma8(image), (target as u32, 3));
            let pixels = image.into_rgba8().into_raw();
            let row = &pixels[..target * 4];
            assert!(pixels.chunks_exact(target * 4).all(|other| other == row));
            row.iter().step_by(4).copied().collect()
        };
        // Columns that are light and dark in turns. One that took a single
        // column would be as light or as dark as that.
        let columns = reduced((0..width).map(|x| (x % 2) as u8 * 255).collect());
        assert!(
            columns.iter().all(|column| (63..=192).contains(column)),
            "{columns:?}"
        );
        // Each column counts the same in the result, wherever it is.
        for light in 0..12 {
            let columns = reduced((0..width).map(|x| u8::from(x == light) * 240).collect());
            let sum: u32 = columns.into_iter().map(u32::from).sum();
            assert_eq!(sum, 240 * target as u32 / width as u32, "column {light}");
        }
    }

    #[test]
    fn sixteen_bits_round_as_image_rounds_them() {
        for sample in [
            0x0000_u16, 0x007F, 0x0080, 0x0081, 0x01FF, 0x7F7F, 0x80FF, 0xFFFF,
        ] {
            let data = sample.to_be_bytes().repeat(4 * 4);
            let bytes = png(
                (4, 4),
                ColorType::Grayscale,
                BitDepth::Sixteen,
                |_| (),
                &data,
            );
            let whole = LIMITS.decode(&bytes).unwrap();
            let reduced = ImageDecodeLimits {
                target_dimension: 2,
                ..LIMITS
            }
            .decode(&bytes)
            .unwrap();
            let first = |image: &crate::node::RasterImageData| image.strips[0].data.data()[0];
            assert_eq!(first(&reduced), first(&whole), "{sample:#06x}");
        }
    }

    #[test]
    fn a_tall_png_is_kept_in_strips_that_share_rows() {
        let decoded = LIMITS.decode(&gray(1047, 13_968)).unwrap();
        assert_eq!((decoded.width, decoded.height), (1047, 13_968));
        assert_eq!((decoded.pixel_width, decoded.pixel_height), (560, 7480));
        assert!(decoded.opaque);

        let row_bytes = decoded.pixel_width as usize * 4;
        let row = |strip: usize, row: u32| {
            let strip = &decoded.strips[strip];
            let start = (row - strip.first_row()) as usize * row_bytes;
            &strip.data.data()[start..start + row_bytes]
        };
        let mut next = 0;
        for (i, strip) in decoded.strips.iter().enumerate() {
            assert_eq!(strip.y, next, "each row is painted once");
            next += strip.paint_height;
            assert!(strip.height <= LIMITS.strip_rows);
            assert_eq!(strip.data.data().len(), strip.height as usize * row_bytes);
            if i > 0 {
                // The rows on both sides of the edge are in both strips.
                assert_eq!(row(i - 1, strip.y - 1), row(i, strip.y - 1));
                assert_eq!(row(i - 1, strip.y), row(i, strip.y));
            }
        }
        assert_eq!(next, decoded.pixel_height);
        assert_eq!(decoded.strips.len(), 8);
    }

    #[test]
    fn a_png_one_pixel_wide_is_read_to_its_last_row() {
        let limits = ImageDecodeLimits {
            target_pixels: 8192,
            ..LIMITS
        };
        let bytes = gray(1, 16_384);
        let decoded = limits.decode(&bytes).unwrap();
        let (width, height) = (decoded.pixel_width, decoded.pixel_height);
        assert_eq!((width, height), limits.target_size(1, 16_384));
        assert_eq!(width, 1);
        let last = decoded.strips.last().unwrap();
        assert_eq!(last.y + last.paint_height, height);
        assert_eq!(last.data.data().last_chunk(), Some(&[254, 254, 254, 255]));
    }

    #[test]
    fn a_turned_png_is_limited_by_its_width_upright() {
        let limits = ImageDecodeLimits {
            target_dimension: 200,
            target_pixels: 200 * 200,
            strip_rows: 200,
            ..LIMITS
        };
        // Tall when upright, so it keeps its size.
        let decoded = limits.decode(&turned(&gray(500, 60))).unwrap();
        assert_eq!((decoded.width, decoded.height), (60, 500));
        assert_eq!((decoded.pixel_width, decoded.pixel_height), (60, 500));
        assert_eq!(decoded.strips.len(), 3);

        // Wide when upright.
        let decoded = limits.decode(&turned(&gray(60, 500))).unwrap();
        assert_eq!((decoded.width, decoded.height), (500, 60));
        assert_eq!((decoded.pixel_width, decoded.pixel_height), (200, 24));
        // Its first row was black, and is on the right now.
        let row = &decoded.strips[0].data.data()[..200 * 4];
        assert!(row[0] > 240 && row[199 * 4] < 10, "{row:?}");
    }

    #[test]
    fn an_interlaced_png_with_16_bits_still_shows() {
        // Larger than what is kept, and 8 bytes a pixel whole.
        let (width, height) = (2100_u32, 2100_u32);
        let passes: [(u32, u32, u32, u32); 7] = [
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ];
        let length: u32 = passes
            .iter()
            .map(|(x, y, across, down)| {
                (height - y).div_ceil(*down) * (1 + 8 * (width - x).div_ceil(*across))
            })
            .sum();
        // The encoder doesn't interlace, but the zeros of one long row are the
        // zeros of all passes.
        let zeros = vec![0; length as usize - 1];
        let mut bytes = png(
            (length - 1, 1),
            ColorType::Grayscale,
            BitDepth::Eight,
            |_| (),
            &zeros,
        );
        bytes[16..20].copy_from_slice(&width.to_be_bytes());
        bytes[20..24].copy_from_slice(&height.to_be_bytes());
        bytes[24..29].copy_from_slice(&[16, 6, 0, 0, 1]);
        let sum = crc(&bytes[12..29]);
        bytes[29..33].copy_from_slice(&sum);

        assert!(u64::from(width) * u64::from(height) * 8 > LIMITS.max_alloc);
        let decoded = LIMITS.decode(&bytes).unwrap();
        assert_eq!((decoded.width, decoded.height), (width, height));
        assert_eq!((decoded.pixel_width, decoded.pixel_height), (2048, 2048));
    }

    #[test]
    fn a_png_over_a_limit_or_cut_short_is_refused() {
        let bytes = gray(64, 5000);
        assert!(LIMITS.decode(&bytes).is_ok());

        // Interlaced, it can't be read row by row, and is too tall otherwise.
        let mut interlaced = bytes.clone();
        interlaced[28] = 1;
        let sum = crc(&interlaced[12..29]);
        interlaced[29..33].copy_from_slice(&sum);
        let error = LIMITS.decode(&interlaced).unwrap_err();
        assert!(error.contains("exceed"), "{error}");

        let reduced = ImageDecodeLimits {
            target_pixels: 10_000,
            ..LIMITS
        };
        assert!(reduced.decode(&bytes).is_ok());
        assert!(reduced.decode(&bytes[..bytes.len() / 2]).is_err());

        let little_memory = ImageDecodeLimits {
            max_alloc: 16 * 1024,
            ..reduced
        };
        let error = little_memory.decode(&bytes).unwrap_err();
        assert!(error.contains("allocation"), "{error}");
        let text = [b"Comment\0".as_slice(), &[b'x'; 64 * 1024]].concat();
        let error = little_memory
            .decode(&with_chunk(&bytes, b"tEXt", &text))
            .unwrap_err();
        assert!(!error.contains("allocation limit"), "{error}");
    }

    #[test]
    fn a_png_no_longer_wanted_is_not_read_on() {
        let reduced = ImageDecodeLimits {
            target_pixels: 10_000,
            ..LIMITS
        };
        let asked = Cell::new(0);
        let stopped = || {
            asked.set(asked.get() + 1);
            asked.get() == 3
        };
        let error = reduced.decode_unless(&gray(64, 5000), stopped).unwrap_err();
        assert!(error.contains("no longer wanted"), "{error}");
        assert_eq!(asked.get(), 3);
    }

    /// A gray progressive JPEG whose components have these sampling factors.
    /// Its only scan holds the mean of each block, one bit for no change.
    fn progressive((width, height): (u16, u16), sampling: &[(u8, u8)]) -> Vec<u8> {
        let count = sampling.len() as u8;
        let mut jpeg = b"\xff\xd8\xff\xdb\x00\x43\x00".to_vec();
        jpeg.extend([1; 64]);
        jpeg.extend([0xff, 0xc2, 0, 8 + 3 * count, 8]);
        jpeg.extend(height.to_be_bytes());
        jpeg.extend(width.to_be_bytes());
        jpeg.push(count);
        for (id, (h, v)) in (1..).zip(sampling) {
            jpeg.extend([id, h << 4 | v, 0]);
        }
        // One code, a single 0, which stands for the value 0.
        jpeg.extend([0xff, 0xc4, 0, 20, 0, 1]);
        jpeg.extend([0; 16]);
        jpeg.extend([0xff, 0xda, 0, 6 + 2 * count, count]);
        for id in 1..=count {
            jpeg.extend([id, 0]);
        }
        jpeg.extend([0, 0, 0]);
        let across = sampling.iter().map(|(h, _)| h).max().unwrap();
        let down = sampling.iter().map(|(_, v)| v).max().unwrap();
        let mcus = usize::from(width).div_ceil(8 * usize::from(*across))
            * usize::from(height).div_ceil(8 * usize::from(*down));
        let blocks: usize = sampling.iter().map(|(h, v)| usize::from(h * v)).sum();
        jpeg.resize(jpeg.len() + (mcus * blocks).div_ceil(8), 0);
        jpeg.extend([0xff, 0xd9]);
        jpeg
    }

    const HALF: [(u8, u8); 3] = [(2, 2), (1, 1), (1, 1)];
    const FULL: [(u8, u8); 3] = [(1, 1); 3];

    #[test]
    fn a_progressive_jpeg_is_limited_by_the_memory_it_needs() {
        let decode = |size, sampling: &[(u8, u8)]| LIMITS.decode(&progressive(size, sampling));
        for (size, sampling) in [
            ((4000, 3000), &HALF[..]),
            ((4608, 3456), &HALF),
            ((5792, 4344), &[(1, 1)]),
            ((4000, 3000), &[(4, 1), (1, 1), (1, 1)]),
            // As before, whatever the components, up to `max_source_pixels`.
            ((3344, 2508), &FULL),
            ((3344, 2508), &[(1, 1); 4]),
        ] {
            let shown =
                decode(size, sampling).unwrap_or_else(|e| panic!("{size:?} {sampling:?} {e}"));
            assert_eq!((shown.width, shown.height), (size.0.into(), size.1.into()));
        }
        for (size, sampling) in [
            ((4000, 3000), &FULL[..]),
            ((5200, 3900), &HALF),
            ((6000, 4500), &[(1, 1)]),
            ((3500, 2500), &[(1, 1); 4]),
        ] {
            assert!(decode(size, sampling).is_err(), "{size:?} {sampling:?}");
        }
        // Its size is asked for first, which has to agree.
        let measure =
            |sampling: &[(u8, u8)]| LIMITS.measure_large(&progressive((4000, 3000), sampling));
        assert!(measure(&HALF).unwrap().is_some());
        assert!(measure(&FULL).is_err());
    }

    #[test]
    fn coefficients_are_counted_in_whole_mcus() {
        for (size, sampling, blocks) in [
            ((16, 16), &HALF[..], 6),
            ((17, 16), &HALF, 12),
            ((17, 17), &FULL, 27),
            ((33, 8), &[(4, 1), (1, 1), (1, 1)], 12),
            ((65535, 65535), &[(4, 4); 4], 2048 * 2048 * 64),
        ] {
            let mut jpeg = progressive((8, 8), sampling);
            let frame = jpeg.windows(2).position(|m| m == b"\xff\xc2").unwrap();
            jpeg[frame + 5..frame + 7].copy_from_slice(&u16::to_be_bytes(size.1));
            jpeg[frame + 7..frame + 9].copy_from_slice(&u16::to_be_bytes(size.0));
            assert_eq!(
                super::coefficient_bytes(&jpeg),
                Some(blocks * 128),
                "{size:?}"
            );
        }
    }

    #[test]
    fn a_progressive_jpeg_that_lies_or_ends_early_is_no_trouble() {
        let whole = progressive((4000, 3000), &HALF);
        let frame = whole.windows(2).position(|m| m == b"\xff\xc2").unwrap();
        // Cut off after the frame header and within it.
        for end in [frame + 19, frame + 12] {
            assert!(LIMITS.decode(&whole[..end]).is_err());
        }
        // The header says more than the scan holds, and more than is allowed.
        let mut large = whole.clone();
        large[frame + 5..frame + 9].copy_from_slice(&[0x40, 0, 0x40, 0]);
        assert!(LIMITS.decode(&large).is_err());
        // It counts other components than it lists.
        for count in [1, 4, 255] {
            let mut wrong = whole.clone();
            wrong[frame + 9] = count;
            assert!(LIMITS.decode(&wrong).is_err());
        }
        // Sampling factors no JPEG may have.
        for factors in [0x00, 0x02, 0x52, 0xff] {
            let mut wrong = whole.clone();
            wrong[frame + 11] = factors;
            assert!(LIMITS.decode(&wrong).is_err());
        }
    }
}
