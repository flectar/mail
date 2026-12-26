//! The emoji of the interface.
use slint::fontique_012::fontique::{Blob, Collection, FamilyId, GenericFamily};
use std::sync::Arc;

/// The bundled outline emoji font, for the UI and a phone's composer.
pub(crate) static NOTO_EMOJI: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/resources/fonts/noto-emoji/NotoEmoji[wght].ttf"
));

/// Show emoji in the system's own font, in color, and in the bundled outline font those it lacks.
///
/// Parley finds the emoji in a text and asks the fonts for emoji for them, so the rest keeps the
/// font of the interface. Each font is only opened once a text needs it.
pub(crate) fn use_for_emoji() -> Result<(), Box<dyn std::error::Error>> {
    let mut fonts = slint::fontique_012::shared_collection();
    let noto_emoji = fonts
        .register_fonts(Blob::new(Arc::new(NOTO_EMOJI)), None)
        .first()
        .map(|(family, _)| *family)
        .ok_or_else(|| std::io::Error::other("bundled Noto Emoji font is invalid"))?;
    #[cfg(linux_desktop)]
    go_before_undrawn_emoji(&mut fonts, noto_emoji);
    let families = system_emoji(&mut fonts).into_iter().chain([noto_emoji]);
    fonts.set_generic_families(GenericFamily::Emoji, families);
    use_for_symbols(&mut fonts);
    Ok(())
}

/// The system's emoji font, where Slint's renderers draw its colors.
#[cfg(desktop)]
fn system_emoji(fonts: &mut Collection) -> Option<FamilyId> {
    let family = fonts.generic_families(GenericFamily::Emoji).next()?;
    // Segoe UI Emoji and Apple Color Emoji are known. Fontconfig names some other font where there
    // is none for emoji.
    #[cfg(linux_desktop)]
    if colors(fonts, family) != Some(Colors::Drawn) {
        return None;
    }
    Some(family)
}

#[cfg(not(desktop))]
fn system_emoji(_: &mut Collection) -> Option<FamilyId> {
    None
}

#[cfg(linux_desktop)]
#[derive(PartialEq)]
enum Colors {
    /// Bitmaps, or version 0 of the `COLR` table.
    Drawn,
    /// Version 1 of the `COLR` table alone, for which Slint's renderers draw nothing.
    Undrawn,
}

/// How a font has its colors, if it has any.
/// <https://learn.microsoft.com/typography/opentype/spec/colr>
#[cfg(linux_desktop)]
fn colors(fonts: &mut Collection, family: FamilyId) -> Option<Colors> {
    use cosmic_text::skrifa::{FontRef, raw::TableProvider};

    let family = fonts.family(family)?;
    let font = family.default_font()?;
    let data = font.load(None)?;
    let font = FontRef::from_index(data.as_ref(), font.index()).ok()?;
    if font.cbdt().is_ok() || font.sbix().is_ok() {
        return Some(Colors::Drawn);
    }
    if font.colr().ok()?.num_base_glyph_records() > 0 {
        Some(Colors::Drawn)
    } else {
        Some(Colors::Undrawn)
    }
}

/// Put `drawn` before the system's emoji font in the interface's text when Slint's renderers draw
/// nothing for that one. Fontconfig lists it among the fonts for text as well, which are asked for
/// characters that are text unless they ask to be emoji (#1388).
#[cfg(linux_desktop)]
fn go_before_undrawn_emoji(fonts: &mut Collection, drawn: FamilyId) {
    let Some(emoji) = fonts.generic_families(GenericFamily::Emoji).next() else {
        return;
    };
    if colors(fonts, emoji) != Some(Colors::Undrawn) {
        return;
    }
    for text in [GenericFamily::SystemUi, GenericFamily::SansSerif] {
        // The system's own list follows what is set here.
        let mut first: Vec<_> = fonts
            .generic_families(text)
            .take_while(|family| *family != emoji)
            .collect();
        first.push(drawn);
        fonts.set_generic_families(text, first.into_iter());
    }
}

/// The system's font for characters that are text unless they ask to be emoji, such as a heart
/// (<https://www.unicode.org/reports/tr51/#Presentation_Style>). The fonts for text on Windows
/// lack most of them.
pub(crate) fn symbols(fonts: &mut Collection) -> Option<FamilyId> {
    if cfg!(windows) {
        fonts.family_id("Segoe UI Symbol")
    } else {
        None
    }
}

/// Look for characters no font for text has in the one for symbols. Its fallback is empty for
/// characters of no script, and for these scripts names a font that was asked before.
fn use_for_symbols(fonts: &mut Collection) {
    use slint::fontique_012::fontique::{FallbackKey, Script};

    let Some(symbols) = symbols(fonts) else {
        return;
    };
    for script in [*b"Zyyy", *b"Latn", *b"Grek", *b"Cyrl"] {
        let key = FallbackKey::new(Script::from_bytes(script), None);
        fonts.set_fallbacks(key, std::iter::once(symbols));
    }
}
