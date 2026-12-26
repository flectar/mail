//! Paint macOS traffic lights onto desktop screenshots that slint-viewer
//! rendered with the integrated macOS window frame. AppKit draws the native
//! window controls, so slint-viewer can't. They get the standard macOS colours.

use image::RgbImage;
use std::env;

/// generate-screenshots.sh renders at SLINT_SCALE_FACTOR=2.
const SCALE: f32 = 2.0;

/// Where macOS 26 has them, as in `WindowChrome`: centred in the 52px top bar.
const METRICS: Metrics = Metrics {
    x: 19.0,
    spacing: 23.0,
    size: 14.0,
    center_y: 26.0,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let paths: Vec<_> = env::args_os().skip(1).collect();
    if paths.is_empty() {
        return Err("usage: paint-screenshot-traffic-lights SCREENSHOT...".into());
    }
    for path in paths {
        let mut image = image::open(&path)?.into_rgb8();
        paint(&mut image, SCALE, &METRICS);
        image.save(&path)?;
    }
    Ok(())
}

/// Where AppKit has the native buttons, in logical pixels.
struct Metrics {
    /// Left edge of the first light.
    x: f32,
    /// Distance between the left edges of neighbouring lights.
    spacing: f32,
    size: f32,
    center_y: f32,
}

/// The standard macOS window-control colours: each light's fill and the
/// slightly darker rim AppKit draws around it.
struct TrafficLight {
    fill: [u8; 3],
    rim: [u8; 3],
}

const TRAFFIC_LIGHTS: [TrafficLight; 3] = [
    TrafficLight {
        fill: [0xff, 0x5f, 0x57],
        rim: [0xe0, 0x44, 0x3e],
    },
    TrafficLight {
        fill: [0xfe, 0xbc, 0x2e],
        rim: [0xde, 0xa1, 0x23],
    },
    TrafficLight {
        fill: [0x28, 0xc8, 0x40],
        rim: [0x1a, 0xab, 0x29],
    },
];

/// Paint the three lights onto an image rendered at `scale`.
fn paint(image: &mut RgbImage, scale: f32, metrics: &Metrics) {
    for (index, light) in TRAFFIC_LIGHTS.iter().enumerate() {
        let center_x = metrics.x + index as f32 * metrics.spacing + metrics.size / 2.0;
        paint_light(
            image,
            (center_x * scale, metrics.center_y * scale),
            metrics.size * scale,
            0.5 * scale,
            light,
        );
    }
}

/// Paint one antialiased light of `diameter` (physical pixels) with a
/// hairline rim.
fn paint_light(
    image: &mut RgbImage,
    center: (f32, f32),
    diameter: f32,
    rim_width: f32,
    light: &TrafficLight,
) {
    let radius = diameter / 2.0;
    let (cx, cy) = center;
    let x0 = (cx - radius - 1.0).floor().max(0.0) as u32;
    let y0 = (cy - radius - 1.0).floor().max(0.0) as u32;
    let x1 = ((cx + radius + 1.0).ceil() as u32).min(image.width());
    let y1 = ((cy + radius + 1.0).ceil() as u32).min(image.height());
    const SAMPLES: usize = 4;
    for y in y0..y1 {
        for x in x0..x1 {
            let mut inside = 0.0;
            let mut rim = 0.0;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let px = x as f32 + (sx as f32 + 0.5) / SAMPLES as f32 - cx;
                    let py = y as f32 + (sy as f32 + 0.5) / SAMPLES as f32 - cy;
                    let distance = (px * px + py * py).sqrt();
                    if distance <= radius {
                        inside += 1.0;
                        if distance > radius - rim_width {
                            rim += 1.0;
                        }
                    }
                }
            }
            if inside == 0.0 {
                continue;
            }
            let coverage = inside / (SAMPLES * SAMPLES) as f32;
            let rim = rim / inside;
            let pixel = image.get_pixel_mut(x, y);
            for channel in 0..3 {
                let fill = f32::from(light.fill[channel]);
                let color = fill + (f32::from(light.rim[channel]) - fill) * rim;
                let base = f32::from(pixel.0[channel]);
                pixel.0[channel] = (base * (1.0 - coverage) + color * coverage).round() as u8;
            }
        }
    }
}
