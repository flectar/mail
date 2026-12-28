//! The emoji of the interface.
use slint::fontique_012::fontique::{
    Blob, Collection, FallbackKey, FamilyId, GenericFamily, Script,
};
use std::sync::Arc;

/// The bundled outline emoji font, for the UI and a phone's composer.
pub(crate) static NOTO_EMOJI: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/resources/fonts/noto-emoji/NotoEmoji[wght].ttf"
));

/// Show emoji in the system's own font, in color, and in the bundled outline font those it lacks.
///
/// Parley finds the emoji in a text and asks the fonts for emoji for them, so the rest keeps the
/// font of the interface. On Windows and a Mac each font is only opened once a text needs it.
///
/// Returns the bundled font, for [`ask_last`].
pub(crate) fn use_for_emoji() -> Result<FamilyId, Box<dyn std::error::Error>> {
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
    Ok(noto_emoji)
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

/// The system's fonts for characters that are text unless they ask to be emoji, such as a heart
/// (<https://www.unicode.org/reports/tr51/#Presentation_Style>), in the order they are asked. The
/// fonts for text on Windows and a Mac lack many of them.
pub(crate) fn symbols(fonts: &mut Collection) -> Vec<FamilyId> {
    symbols_on(std::env::consts::OS, fonts)
}

/// The fonts of [`symbols`] on a Mac. `CTFontCreateForString` names them for symbols Helvetica Neue
/// lacks: arrows are in Lucida Grande, hearts and check marks in Zapf Dingbats, the envelope in
/// Menlo, and a watch that asks to be text in Apple Symbols. In this order most symbols come from
/// the font it names.
///
/// It names Hiragino Sans for stars. That one isn't here, as it would also draw the punctuation
/// after a Latin word in Chinese, which goes by the reader's language (`han_fallback`).
pub(crate) const SYMBOLS_ON_MACOS: [&str; 5] = [
    "Lucida Grande",
    "Zapf Dingbats",
    "Menlo",
    "Apple Symbols",
    "STIX Two Math",
];

/// The font of [`symbols_in_color`] on a Mac.
pub(crate) const COLOR_ON_MACOS: &str = "Apple Color Emoji";

/// The [`symbols`] of `system` that `fonts` has.
pub(crate) fn symbols_on(system: &str, fonts: &mut Collection) -> Vec<FamilyId> {
    let names: &[&str] = match system {
        "windows" => &["Segoe UI Symbol"],
        "macos" => &SYMBOLS_ON_MACOS,
        _ => &[],
    };
    names
        .iter()
        .filter_map(|name| fonts.family_id(name))
        .collect()
}

/// The font a Mac draws a symbol in that no font for text has, such as a wastebasket, even where
/// it doesn't ask to be emoji. Only for [`ask_last`], as it also has some that the fonts for
/// Chinese and Japanese draw as text, such as a circled 祝.
pub(crate) fn symbols_in_color(fonts: &mut Collection) -> Option<FamilyId> {
    symbols_in_color_on(std::env::consts::OS, fonts)
}

/// The [`symbols_in_color`] of `system`, if `fonts` has it.
pub(crate) fn symbols_in_color_on(system: &str, fonts: &mut Collection) -> Option<FamilyId> {
    if system == "macos" {
        fonts.family_id(COLOR_ON_MACOS)
    } else {
        None
    }
}

/// Look for characters no font for text has in the ones for symbols. Its fallback is empty for
/// characters of no script, and for these scripts names a font that was asked before.
fn use_for_symbols(fonts: &mut Collection) {
    let symbols = symbols(fonts);
    if symbols.is_empty() {
        return;
    }
    for script in [*b"Zyyy", *b"Latn", *b"Grek", *b"Cyrl"] {
        let key = FallbackKey::new(Script::from_bytes(script), None);
        fonts.set_fallbacks(key, symbols.iter().copied());
    }
}

/// Ask `families` for characters no other font has, in a text of any script. A heart takes the
/// script of the letters before it, so the fallbacks of [`use_for_symbols`] miss it after Japanese
/// or Hebrew ones.
///
/// Fontique asks the fallback of Chinese characters after that of every script. This goes after
/// `han_fallback` has put its own fonts there, which it keeps before these.
pub(crate) fn ask_last(fonts: &mut Collection, families: impl IntoIterator<Item = FamilyId>) {
    let key = FallbackKey::new(Script::from_bytes(*b"Hani"), None);
    // The system's own font for the key is only looked up while the key has none.
    let mut all: Vec<_> = fonts.fallback_families(key).collect();
    for family in families {
        if !all.contains(&family) {
            all.push(family);
        }
    }
    fonts.set_fallbacks(key, all.into_iter());
}
