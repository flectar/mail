//! The fonts of the interface.
//!
//! Asking the system for its fonts takes longer than anything else a start
//! waits for: 10 to 20 ms with a few hundred fonts on Linux. So a thread does
//! it from the very beginning, and adds the fonts the interface falls back to.
//! Slint waits for the thread as the backend is chosen, before any text is
//! measured.

use crate::{emoji_font, han_fallback, renderer};
use han_fallback::{HanFallback, HanFonts};
use slint::fontique_012::fontique::Collection;
use std::sync::mpsc::{Receiver, channel};

type Installed = Result<HanFallback, std::io::Error>;

pub(crate) struct UiFonts(Receiver<Installed>);

impl UiFonts {
    /// Call it before the backend is chosen, on the thread that chooses it.
    pub(crate) fn collect() -> Self {
        let (installed_tx, installed) = channel();
        i_slint_core::font_collection::prefetch_with(move |fonts| {
            // CoreText autoreleases, and a new thread has no pool.
            #[cfg(target_vendor = "apple")]
            let installed = objc2::rc::autoreleasepool(|_| install(fonts));
            #[cfg(not(target_vendor = "apple"))]
            let installed = install(fonts);
            let _ = installed_tx.send(installed);
        });
        Self(installed)
    }

    /// Call it once the backend is chosen, before the first window is made.
    pub(crate) fn finish(self) -> Result<(), std::io::Error> {
        let fallback = match self.0.recv() {
            Ok(installed) => installed?,
            // There was no thread for it.
            Err(_) => install(&mut slint::fontique_012::shared_collection())?,
        };
        han_fallback::follow_ui_language(fallback);
        Ok(())
    }
}

/// Register the deterministic emoji face and the Han fallback.
fn install(fonts: &mut Collection) -> Installed {
    let noto_emoji = emoji_font::use_for_emoji(fonts)?;
    let han = HanFonts::of_system(fonts);
    let fallback = HanFallback::install_ui(han, fonts);
    let symbols = emoji_font::last_symbols(fonts);
    emoji_font::ask_last(fonts, symbols.into_iter().chain([noto_emoji]));
    renderer::share_system_fonts(fonts, han);
    Ok(fallback)
}
