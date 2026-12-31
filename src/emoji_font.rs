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
pub(crate) fn use_for_emoji(fonts: &mut Collection) -> Result<FamilyId, std::io::Error> {
    let noto_emoji = fonts
        .register_fonts(Blob::new(Arc::new(NOTO_EMOJI)), None)
        .first()
        .map(|(family, _)| *family)
        .ok_or_else(|| std::io::Error::other("bundled Noto Emoji font is invalid"))?;
    #[cfg(linux_desktop)]
    go_before_undrawn_emoji(fonts, noto_emoji);
    let families = system_emoji(fonts).into_iter().chain([noto_emoji]);
    fonts.set_generic_families(GenericFamily::Emoji, families);
    use_for_symbols(fonts);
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
    use slint::fontique_012::fontique::SourceKind;

    let family = fonts.family(family)?;
    let font = family.default_font()?;
    let data = font.load(None)?;
    let file: &[u8] = data.as_ref();
    let is_mapped = matches!(font.source().kind(), SourceKind::Path(_));
    let read = |how| {
        if is_mapped {
            // SAFETY: this only tells Linux how the file is read.
            unsafe { libc::madvise(file.as_ptr().cast_mut().cast(), file.len(), how) };
        }
    };
    // One page has the list of its tables, and another the start of `COLR`. Linux would read up to
    // 4 MiB around each, of a font of 10 MB that few lists of mail show anything of.
    read(libc::MADV_RANDOM);
    let colors = colors_in(file, font.index());
    // The mapping stays for the emoji that are drawn, whose neighbors are worth reading along.
    read(libc::MADV_NORMAL);
    colors
}

#[cfg(linux_desktop)]
fn colors_in(file: &[u8], index: u32) -> Option<Colors> {
    use cosmic_text::skrifa::{FontRef, raw::TableProvider};

    let font = FontRef::from_index(file, index).ok()?;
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
/// lack most of them. A Mac has several, which are only asked last ([`last_symbols`]).
pub(crate) fn symbols(fonts: &mut Collection) -> Option<FamilyId> {
    symbols_on(std::env::consts::OS, fonts)
}

/// The font of [`symbols`] on `system`, if `fonts` has it.
pub(crate) fn symbols_on(system: &str, fonts: &mut Collection) -> Option<FamilyId> {
    if system == "windows" {
        fonts.family_id("Segoe UI Symbol")
    } else {
        None
    }
}

/// The fonts of [`last_symbols`] on a Mac. `CTFontCreateForString` names them for symbols that
/// Helvetica Neue and the fonts for Chinese and Japanese lack: the option key is in Lucida Grande,
/// hearts and check marks in Zapf Dingbats, the gear in Menlo, the information sign in Apple
/// Symbols and the stopwatch in STIX Two Math. In this order most come from the font it names.
///
/// A symbol no font for text has, such as a wastebasket, is in color even where it doesn't ask to
/// be emoji.
pub(crate) const SYMBOLS_ON_MACOS: [&str; 6] = [
    "Lucida Grande",
    "Zapf Dingbats",
    "Menlo",
    "Apple Symbols",
    "STIX Two Math",
    "Apple Color Emoji",
];

/// The system's fonts for [`ask_last`], in the order they are asked. The fonts for Chinese and
/// Japanese come before them, so what those have, such as a star or a circled 祝, keeps its look.
pub(crate) fn last_symbols(fonts: &mut Collection) -> Vec<FamilyId> {
    last_symbols_on(std::env::consts::OS, fonts)
}

/// The [`last_symbols`] of `system` that `fonts` has.
pub(crate) fn last_symbols_on(system: &str, fonts: &mut Collection) -> Vec<FamilyId> {
    if system == "macos" {
        SYMBOLS_ON_MACOS
            .iter()
            .filter_map(|name| fonts.family_id(name))
            .collect()
    } else {
        symbols_on(system, fonts).into_iter().collect()
    }
}

/// Look for characters no font for text has in the one for symbols. Its fallback is empty for
/// characters of no script, and for these scripts names a font that was asked before.
fn use_for_symbols(fonts: &mut Collection) {
    let Some(symbols) = symbols(fonts) else {
        return;
    };
    for script in [*b"Zyyy", *b"Latn", *b"Grek", *b"Cyrl"] {
        let key = FallbackKey::new(Script::from_bytes(script), None);
        fonts.set_fallbacks(key, std::iter::once(symbols));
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
