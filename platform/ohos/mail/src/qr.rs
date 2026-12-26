//! Finds the QR code in a picture, for the OpenHarmony build, which has no
//! Scan Kit.
//!
//! The page takes the picture with the system's camera or gets it from the
//! gallery, and decodes it with the system's Image Kit. That reads what the
//! device's own camera writes, HEIC included, and scales while it decodes, so
//! a photo of many megapixels is never held at full size. Only the pixels
//! come here, and nothing leaves the device.

/// The longest side the page scales a picture to (ScanQr.openharmony.ets). A
/// pairing code is 49 modules wide, so one that takes a tenth of a photo still
/// has six pixels to a module. `rqrr` misses many codes with fewer than four.
const LONGEST_SIDE: usize = 3200;
/// Pictures with a longer side are searched at half their size first, which is
/// quicker and evens out a photo's noise.
const QUICK_SIDE: usize = 1600;

/// The sizes a picture is searched at.
enum Size {
    Half,
    Full,
    Double,
}

/// A picture in shades of gray, a byte for each pixel.
pub(super) struct Picture {
    width: usize,
    height: usize,
    gray: Vec<u8>,
}

impl Picture {
    /// The picture in `pixels`, four bytes for each: three colors in either
    /// order, multiplied by the opacity after them. Rows may end in padding.
    /// `None` when they aren't `width` by `height` pixels or are too many.
    pub(super) fn new(pixels: &[u8], width: usize, height: usize) -> Option<Self> {
        let sides = 1..=LONGEST_SIDE;
        if !sides.contains(&width) || !sides.contains(&height) {
            return None;
        }
        let row = pixels.len() / height;
        if row < width * 4 {
            return None;
        }
        let gray = pixels
            .chunks_exact(row)
            .take(height)
            .flat_map(|row| row[..width * 4].as_chunks::<4>().0)
            .map(|pixel| {
                let colors = u16::from(pixel[0]) + 2 * u16::from(pixel[1]) + u16::from(pixel[2]);
                // What is transparent shows white, as a code's light parts are.
                ((colors / 4) as u8).saturating_add(255 - pixel[3])
            })
            .collect();
        Some(Self {
            width,
            height,
            gray,
        })
    }

    /// The text of the QR code in the picture. Of several, a pairing code of
    /// Flectar Mail Sync comes first.
    pub(super) fn code(&self) -> Option<String> {
        let mut other = None;
        // A code too small to read at one size may be there at the next.
        for size in [Size::Half, Size::Full, Size::Double] {
            let codes = match size {
                Size::Half if self.width.max(self.height) <= QUICK_SIDE => continue,
                Size::Half => self.halved().codes(),
                Size::Full => self.codes(),
                Size::Double => self.doubled().codes(),
            };
            for code in codes {
                if flectar_mail::is_pairing_code(&code) {
                    return Some(code);
                }
                other.get_or_insert(code);
            }
        }
        other
    }

    /// The picture at half its size, each pixel the average of four.
    fn halved(&self) -> Self {
        let (width, height) = (self.width / 2, self.height / 2);
        let shade = |x: usize, y: usize| u16::from(self.gray[y * self.width + x]);
        let gray = (0..width * height)
            .map(|at| {
                let (x, y) = (at % width * 2, at / width * 2);
                let sum = shade(x, y) + shade(x + 1, y) + shade(x, y + 1) + shade(x + 1, y + 1);
                (sum / 4) as u8
            })
            .collect();
        Self {
            width,
            height,
            gray,
        }
    }

    /// The picture at twice its size, with the shades between two pixels.
    /// `rqrr` reads codes of three pixels to a module far more often this way.
    fn doubled(&self) -> Self {
        let (width, height) = (self.width * 2, self.height * 2);
        let shade = |x: usize, y: usize| {
            let (x, y) = (x.min(self.width - 1), y.min(self.height - 1));
            u16::from(self.gray[y * self.width + x])
        };
        let gray = (0..width * height)
            .map(|at| {
                let (x, y) = (at % width, at / width);
                let (left, right) = (x / 2, x.div_ceil(2));
                let (top, bottom) = (y / 2, y.div_ceil(2));
                let sum = shade(left, top)
                    + shade(right, top)
                    + shade(left, bottom)
                    + shade(right, bottom);
                (sum / 4) as u8
            })
            .collect();
        Self {
            width,
            height,
            gray,
        }
    }

    /// The text of each QR code that can be read.
    fn codes(&self) -> Vec<String> {
        if self.gray.is_empty() {
            return Vec::new();
        }
        let mut picture =
            rqrr::PreparedImage::prepare_from_greyscale(self.width, self.height, |x, y| {
                self.gray[y * self.width + x]
            });
        picture
            .detect_grids()
            .iter()
            .filter_map(|grid| grid.decode().ok())
            .map(|(_, text)| text)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAIRING: &str = "flectar-mail-sync:pair?v=1&server=https%3A%2F%2Fmail-sync.flectar.com&slot=AAAAAAAAAAAAAAAAAAAAAA&secret=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const OTHER: &str = "https://example.com/menu";

    /// A picture `width` by `height` pixels, lit unevenly like a photo.
    struct Scene {
        width: usize,
        height: usize,
        pixels: Vec<u8>,
    }

    impl Scene {
        fn new(width: usize, height: usize) -> Self {
            let pixels = (0..width * height)
                .flat_map(|at| {
                    let light = 150 + (at % width * 60 / width) as u8;
                    [light, light, light, 255]
                })
                .collect();
            Self {
                width,
                height,
                pixels,
            }
        }

        /// Draws `text` as a code `side` pixels wide on white paper, turned by
        /// `degrees` around its middle at `(x, y)`.
        fn with_code(mut self, text: &str, (x, y): (f64, f64), side: f64, degrees: f64) -> Self {
            // The level Sync shows its codes with.
            let code =
                qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M).unwrap();
            let modules = code.width() as f64;
            let dark = code.to_colors();
            let (sin, cos) = degrees.to_radians().sin_cos();
            let paper = -4.0..modules + 4.0;
            let inside = 0.0..modules;
            for at in 0..self.width * self.height {
                let (dx, dy) = ((at % self.width) as f64 - x, (at / self.width) as f64 - y);
                if dx.hypot(dy) > side {
                    continue;
                }
                // As a lens does, each pixel mixes what is around it.
                let mut light = 0.0;
                for part in 0..36 {
                    let dx = dx + (f64::from(part % 6) - 2.5) / 3.5;
                    let dy = dy + (f64::from(part / 6) - 2.5) / 3.5;
                    let across = ((dx * cos + dy * sin) / side + 0.5) * modules;
                    let down = ((dy * cos - dx * sin) / side + 0.5) * modules;
                    light += if inside.contains(&across)
                        && inside.contains(&down)
                        && dark[down as usize * code.width() + across as usize]
                            == qrcode::Color::Dark
                    {
                        30.0
                    } else if paper.contains(&across) && paper.contains(&down) {
                        235.0
                    } else {
                        f64::from(self.pixels[at * 4])
                    };
                }
                self.pixels[at * 4..at * 4 + 3].fill((light / 36.0) as u8);
            }
            self
        }

        fn code(&self) -> Option<String> {
            Picture::new(&self.pixels, self.width, self.height)
                .unwrap()
                .code()
        }
    }

    #[test]
    fn a_code_is_read_however_the_photo_is_turned() {
        for degrees in [0.0, 20.0, 90.0, 180.0, 270.0] {
            let scene = Scene::new(800, 600).with_code(PAIRING, (400.0, 300.0), 330.0, degrees);
            assert_eq!(scene.code().as_deref(), Some(PAIRING), "{degrees}");
        }
    }

    #[test]
    fn a_small_code_in_the_largest_photo_is_read() {
        // A tenth of the photo's width.
        for degrees in [5.0, 20.0] {
            let scene = Scene::new(3200, 2400).with_code(PAIRING, (2400.0, 600.0), 320.0, degrees);
            assert_eq!(scene.code().as_deref(), Some(PAIRING), "{degrees}");
        }
    }

    #[test]
    fn a_code_of_few_pixels_is_read() {
        // Four to a module, turned so that only the double size shows them.
        for degrees in [5.0, 30.0, 40.0] {
            let scene = Scene::new(720, 540).with_code(PAIRING, (360.0, 270.0), 196.0, degrees);
            assert_eq!(scene.code().as_deref(), Some(PAIRING), "{degrees}");
        }
    }

    #[test]
    fn a_small_pairing_code_counts_beside_a_large_other_code() {
        let scene = Scene::new(3200, 2400)
            .with_code(OTHER, (800.0, 1200.0), 900.0, 0.0)
            .with_code(PAIRING, (2400.0, 600.0), 240.0, 0.0);
        assert_eq!(scene.code().as_deref(), Some(PAIRING));
    }

    #[test]
    fn a_picture_without_a_code_has_none() {
        assert_eq!(Scene::new(640, 480).code(), None);
    }

    #[test]
    fn of_two_codes_the_pairing_code_counts() {
        for (above, below) in [(PAIRING, OTHER), (OTHER, PAIRING)] {
            let scene = Scene::new(600, 1200)
                .with_code(above, (300.0, 300.0), 330.0, 0.0)
                .with_code(below, (300.0, 900.0), 330.0, 0.0);
            assert_eq!(scene.code().as_deref(), Some(PAIRING));
        }
        let scene = Scene::new(600, 600).with_code(OTHER, (300.0, 300.0), 330.0, 0.0);
        assert_eq!(scene.code().as_deref(), Some(OTHER));
    }

    #[test]
    fn a_code_on_a_transparent_background_is_read() {
        let mut scene = Scene::new(600, 600).with_code(PAIRING, (300.0, 300.0), 330.0, 0.0);
        for pixel in scene.pixels.as_chunks_mut::<4>().0 {
            if pixel[0] > 100 {
                pixel.fill(0);
            }
        }
        assert_eq!(scene.code().as_deref(), Some(PAIRING));
    }

    #[test]
    fn rows_may_end_in_padding() {
        let scene = Scene::new(600, 600).with_code(PAIRING, (300.0, 300.0), 330.0, 0.0);
        let mut padded = Vec::new();
        for row in scene.pixels.as_chunks::<{ 600 * 4 }>().0 {
            padded.extend_from_slice(row);
            padded.extend_from_slice(&[0; 64]);
        }
        let picture = Picture::new(&padded, 600, 600).unwrap();
        assert_eq!(picture.code().as_deref(), Some(PAIRING));
    }

    #[test]
    fn pixels_that_do_not_fit_the_size_are_refused() {
        assert!(Picture::new(&[], 0, 0).is_none());
        assert!(Picture::new(&[0; 15], 2, 2).is_none());
        assert!(Picture::new(&[0; 16], 2, 2).is_some());
        // Half of the thinnest picture has no pixels.
        let line = Picture::new(&[255; 4 * 3200], 3200, 1).unwrap();
        assert_eq!(line.code(), None);
        assert!(Picture::new(&[0; 4 * 3201], 3201, 1).is_none());
        assert!(Picture::new(&[0; 4 * 3201], 1, 3201).is_none());
    }
}
