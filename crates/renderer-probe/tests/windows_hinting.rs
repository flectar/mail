//! Hinting as on Windows, with the font of scripts/make-hinting-test-font.py.
use skrifa::{
    FontRef, MetadataProvider,
    instance::{LocationRef, Size},
    outline::{
        DrawSettings, Engine, HintingInstance, HintingOptions, SmoothMode, Target, pen::SvgPen,
    },
};

const FONT: &[u8] = include_bytes!("../../../resources/test-fonts/Hinting.ttf");

/// The options both renderers of messages hint with.
const OPTIONS: HintingOptions = HintingOptions {
    engine: Engine::AutoFallback,
    target: Target::Smooth {
        mode: SmoothMode::Lcd,
        symmetric_rendering: false,
        preserve_linear_metrics: true,
    },
};

/// The outline of `letter` in `font`. `windows` says whether it is hinted as on Windows, and
/// without it the system says so.
fn outline_in(font: &[u8], letter: char, size: f32, windows: Option<bool>) -> String {
    let font = FontRef::new(font).unwrap();
    let outlines = font.outline_glyphs();
    let (size, location) = (Size::new(size), LocationRef::default());
    let mut hinter = HintingInstance::new(&outlines, size, location, OPTIONS).unwrap();
    if let Some(windows) = windows {
        hinter
            .reconfigure_for(windows, &outlines, size, location, OPTIONS)
            .unwrap();
    }
    let glyph = outlines.get(font.charmap().map(letter).unwrap()).unwrap();
    let mut pen = SvgPen::new();
    glyph
        .draw(DrawSettings::hinted(&hinter, true), &mut pen)
        .unwrap();
    pen.to_string()
}

fn outline(letter: char, size: f32, windows: bool) -> String {
    outline_in(FONT, letter, size, Some(windows))
}

/// The font with `from` changed to `to`, which is as long, as ASCII and as UTF-16.
fn font_with(from: &str, to: &str) -> Vec<u8> {
    let wide = |text: &str| text.bytes().flat_map(|b| [0, b]).collect::<Vec<u8>>();
    let mut font = FONT.to_vec();
    let mut changed = 0;
    for (from, to) in [(from.into(), to.into()), (wide(from), wide(to))] {
        for at in 0..font.len() - from.len() {
            if font[at..].starts_with(&from) {
                font[at..at + to.len()].copy_from_slice(&to);
                changed += 1;
            }
        }
    }
    assert!(changed > 0, "the font has no {from}");
    font
}

/// From where to where an outline reaches, from left to right or from the bottom up.
fn extent(outline: &str, axis: usize) -> (f32, f32) {
    let numbers: Vec<f32> = outline
        .split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
        .filter_map(|number| number.parse().ok())
        .collect();
    let places = numbers.as_chunks::<2>().0.iter().map(|point| point[axis]);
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

#[test]
fn letters_are_hinted_as_the_system_does_it() {
    let (here, elsewhere) = (cfg!(windows), !cfg!(windows));
    for (letter, size) in [('-', 24.0), ('|', 20.0), ('-', 9.0)] {
        let drawn = outline_in(FONT, letter, size, None);
        assert_eq!(drawn, outline(letter, size, here), "{letter} at {size}");
        assert_ne!(
            drawn,
            outline(letter, size, elsewhere),
            "{letter} at {size}"
        );
    }
}

#[test]
fn a_font_without_a_gasp_table_is_smoothed_above_20_pixels() {
    let font = font_with("gasp", "gasq");
    let height = |size| rows(&outline_in(&font, '-', size, Some(true))).1;
    assert_eq!(height(20.0), 2.0);
    assert!((height(21.0) - 1.26).abs() < 0.05, "{}", height(21.0));
}

#[test]
fn a_font_that_needs_its_hinting_keeps_it() {
    // skrifa knows such fonts by their names.
    let font = font_with("Flectar", "MingLiU");
    let drawn = |letter, size, windows| outline_in(&font, letter, size, Some(windows));
    for (letter, size) in [('-', 9.0), ('|', 20.0)] {
        assert_eq!(drawn(letter, size, true), drawn(letter, size, false));
        assert_ne!(drawn(letter, size, true), outline(letter, size, true));
    }
    assert_eq!(drawn('-', 24.0, true), outline('-', 24.0, true));
}
