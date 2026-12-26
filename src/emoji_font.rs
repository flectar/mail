//! The emoji of the interface.
use slint::fontique_012::fontique::{Blob, GenericFamily};
#[cfg(linux_desktop)]
use slint::fontique_012::fontique::{Collection, FamilyId};
use std::sync::Arc;

/// The bundled outline emoji font, for the UI and a phone's composer.
pub(crate) static NOTO_EMOJI: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/resources/fonts/noto-emoji/NotoEmoji[wght].ttf"
));

/// Put the bundled outline emoji face in Parley's dedicated emoji slot.
///
/// Slint's software renderer does not reliably rasterize the color emoji fonts
/// supplied by every platform. Parley already detects emoji clusters while
/// shaping mixed text, so configuring its generic family keeps the normal UI
/// font and emoji font separate without rewriting folder names into image runs.
pub(crate) fn use_for_emoji() -> Result<(), Box<dyn std::error::Error>> {
    let mut fonts = slint::fontique_012::shared_collection();
    let noto_emoji = fonts
        .register_fonts(Blob::new(Arc::new(NOTO_EMOJI)), None)
        .first()
        .map(|(family, _)| *family)
        .ok_or_else(|| std::io::Error::other("bundled Noto Emoji font is invalid"))?;
    #[cfg(linux_desktop)]
    go_before_undrawn_emoji(&mut fonts, noto_emoji);
    fonts.set_generic_families(GenericFamily::Emoji, std::iter::once(noto_emoji));
    Ok(())
}

/// Put `drawn` before the system's emoji font in the interface's text when that one has its
/// colors in version 1 of the `COLR` table, for which the software renderer draws nothing.
/// Fontconfig lists it among the fonts for text as well, which are asked before the emoji
/// slot (#1388).
#[cfg(linux_desktop)]
fn go_before_undrawn_emoji(fonts: &mut Collection, drawn: FamilyId) {
    use cosmic_text::skrifa::{FontRef, raw::TableProvider};

    let Some(emoji) = fonts.generic_families(GenericFamily::Emoji).next() else {
        return;
    };
    let undrawn = fonts
        .family(emoji)
        .and_then(|family| {
            let font = family.default_font()?;
            let data = font.load(None)?;
            let font = FontRef::from_index(data.as_ref(), font.index()).ok()?;
            Some(font.colr().ok()?.version() >= 1)
        })
        .unwrap_or_default();
    if !undrawn {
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
