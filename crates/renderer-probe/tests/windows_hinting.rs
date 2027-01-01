//! Hinting as on Windows, with the font of scripts/make-hinting-test-font.py.
use skrifa::{
    FontRef, MetadataProvider,
    instance::{LocationRef, Size},
    outline::{
        DrawSettings, Engine, HintingInstance, HintingOptions, SmoothMode, Target, pen::SvgPen,
    },
};

const FONT: &[u8] = include_bytes!("../../../resources/test-fonts/Hinting.ttf");

/// The outline of `letter` with the options both of the app's renderers hint with.
fn outline(letter: char, size: f32, windows: bool) -> String {
    let font = FontRef::new(FONT).unwrap();
    let outlines = font.outline_glyphs();
    let options = HintingOptions {
        engine: Engine::AutoFallback,
        target: Target::Smooth {
            mode: SmoothMode::Lcd,
            symmetric_rendering: false,
            preserve_linear_metrics: true,
        },
    };
    let (size, location) = (Size::new(size), LocationRef::default());
    let mut hinter = HintingInstance::new(&outlines, size, location, options.clone()).unwrap();
    hinter
        .reconfigure_for(windows, &outlines, size, location, options)
        .unwrap();
    let glyph = outlines.get(font.charmap().map(letter).unwrap()).unwrap();
    let mut pen = SvgPen::new();
    glyph
        .draw(DrawSettings::hinted(&hinter, true), &mut pen)
        .unwrap();
    pen.to_string()
}

/// From where to where an outline reaches, from left to right or from the bottom up.
fn extent(outline: &str, axis: usize) -> (f32, f32) {
    let numbers: Vec<f32> = outline
        .split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
        .filter_map(|number| number.parse().ok())
        .collect();
    let places = numbers.chunks_exact(2).map(|point| point[axis]);
    places.fold((f32::MAX, f32::MIN), |(low, high), place| {
        (low.min(place), high.max(place))
    })
}

fn rows(outline: &str) -> (f32, f32) {
    extent(outline, 1)
}

#[test]
fn a_stroke_keeps_its_thickness_where_the_font_asks_for_smoothing() {
    // The font wants whole rows up to 19 pixels, and smoothing above.
    assert_eq!(rows(&outline('-', 16.0, true)), (0.0, 2.0));
    for size in [20.0, 22.0, 24.0_f32] {
        let (low, high) = rows(&outline('-', size, true));
        assert!(
            low == 0.0 && (high - size * 0.06).abs() < 0.05,
            "{size}: {high}"
        );
        assert_eq!(rows(&outline('-', size, false)), (0.0, 2.0));
    }
}

#[test]
fn a_font_that_opts_out_moves_its_strokes_sideways_by_parts_of_a_pixel() {
    // The stroke starts at 2.3 pixels, and its program moves it by half a pixel.
    for (windows, left) in [(true, 2.8), (false, 2.3_f32)] {
        let (low, high) = extent(&outline('|', 20.0, windows), 0);
        assert!((low - left).abs() < 0.05, "{windows}: {low}");
        assert!((high - low - 1.2).abs() < 0.05, "{windows}: {high}");
    }
}

#[test]
fn a_font_isnt_moved_to_whole_rows_where_it_asks_for_no_grid_fitting() {
    let (low, high) = rows(&outline('-', 9.0, true));
    assert!(low == 0.0 && (high - 0.54).abs() < 0.05, "{high}");
    assert_eq!(rows(&outline('-', 9.0, false)), (0.0, 2.0));
}
