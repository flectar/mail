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

/// The lowest and the highest row an outline reaches.
fn rows(outline: &str) -> (f32, f32) {
    let numbers: Vec<f32> = outline
        .split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
        .filter_map(|number| number.parse().ok())
        .collect();
    let rows = numbers.chunks_exact(2).map(|point| point[1]);
    rows.fold((f32::MAX, f32::MIN), |(low, high), y| {
        (low.min(y), high.max(y))
    })
}

#[test]
fn a_stroke_keeps_its_thickness_where_the_font_asks_for_smoothing() {
    // The font wants whole rows up to 19 pixels, and smoothing above.
    assert_eq!(rows(&outline('-', 16.0, true)), (0.0, 2.0));
    for size in [20.0, 22.0, 24.0_f32] {
        let (low, high) = rows(&outline('-', size, true));
        assert!(low == 0.0 && (high - size * 0.06).abs() < 0.05, "{size}: {high}");
        assert_eq!(rows(&outline('-', size, false)), (0.0, 2.0));
    }
}
