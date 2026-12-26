//! Screenshots of the look this build is drawn in, for the README's Looks.
//!
//! `scripts/generate-look-screenshots.sh` runs this ignored test with
//! `FLECTAR_LOOK_SCREENSHOTS` set to the output directory, once for each look
//! and on the system that look is made for, since its font and its icons may
//! be the system's own. The real application window
//! loads the fixture of the other screenshots and is rendered offscreen, as
//! in `screenshot_frameless`, so the images follow the shipping layout.
//!
//! The module is part of a build that can take its look's pictures: the
//! script refuses the others before it builds them. The Windows-style and the
//! Apple-style look's are photographs of the released app
//! (`scripts/photographs`).
//!
//! - Omarchy's look is the default build's on Linux. It shows two of the
//!   themes Omarchy ships, read from a directory laid out as Omarchy keeps
//!   the theme in use, through the code that follows the system's (`look`).
//! - The Material-style look's font and icons are built in.
use super::*;
use screenshot_fixture::ScreenshotWindow;
use std::path::Path;

const SCALE: f32 = 2.0;
const WIDTH: u32 = 1320;
const HEIGHT: u32 = 800;
/// The phone of the other screenshots.
#[cfg(feature = "look-material")]
const PHONE_WIDTH: u32 = 390;
#[cfg(feature = "look-material")]
const PHONE_HEIGHT: u32 = 844;

#[test]
#[ignore = "writes screenshots; run by scripts/generate-look-screenshots.sh"]
fn look_screenshots() {
    let Some(out) = std::env::var_os("FLECTAR_LOOK_SCREENSHOTS").map(PathBuf::from) else {
        panic!("set FLECTAR_LOOK_SCREENSHOTS to the output directory");
    };
    std::fs::create_dir_all(&out).unwrap();
    let screen = ScreenshotWindow::new(SCALE);
    pictures(&screen, &out);
}

/// Lay the window out at the size of the desktop screenshots and put the
/// demo message in its reader, at the reader's width there and in the
/// message colors of the theme the window has now.
fn show_message(screen: &ScreenshotWindow) {
    screen.capture(WIDTH, HEIGHT);
    screenshot_email::show(&screen.app, SCALE);
}

/// Draw no frame around the window: the system draws it, or has none.
fn without_frame(app: &AppWindow) {
    let chrome = app.global::<WindowChrome>();
    chrome.set_preference("system".into());
    chrome.set_integrated(false);
}

/// The `colors.toml` of two themes Omarchy ships, as they are in its
/// repository: Tokyo Night, the theme a new Omarchy shows, and Catppuccin
/// Latte, a light one.
#[cfg(all(linux_desktop, look_flectar))]
mod omarchy_themes {
    pub(super) const TOKYO_NIGHT: &str = r##"accent = "#7aa2f7"
cursor = "#c0caf5"
foreground = "#a9b1d6"
background = "#1a1b26"
selection_foreground = "#c0caf5"
selection_background = "#7aa2f7"

color0 = "#32344a"
color1 = "#f7768e"
color2 = "#9ece6a"
color3 = "#e0af68"
color4 = "#7aa2f7"
color5 = "#ad8ee6"
color6 = "#449dab"
color7 = "#787c99"
color8 = "#444b6a"
color9 = "#ff7a93"
color10 = "#b9f27c"
color11 = "#ff9e64"
color12 = "#7da6ff"
color13 = "#bb9af7"
color14 = "#0db9d7"
color15 = "#acb0d0"
"##;
    pub(super) const CATPPUCCIN_LATTE: &str = r##"accent = "#1e66f5"
cursor = "#dc8a78"
foreground = "#4c4f69"
background = "#eff1f5"
selection_foreground = "#eff1f5"
selection_background = "#dc8a78"

color0 = "#bcc0cc"
color1 = "#d20f39"
color2 = "#40a02b"
color3 = "#df8e1d"
color4 = "#1e66f5"
color5 = "#ea76cb"
color6 = "#179299"
color7 = "#5c5f77"
color8 = "#acb0be"
color9 = "#d20f39"
color10 = "#40a02b"
color11 = "#df8e1d"
color12 = "#1e66f5"
color13 = "#ea76cb"
color14 = "#179299"
color15 = "#6c6f85"
"##;
}

/// Omarchy's look, in a dark theme and a light one. Hyprland tiles Omarchy's
/// windows and draws no frame around them.
#[cfg(all(linux_desktop, look_flectar))]
fn pictures(screen: &ScreenshotWindow, out: &Path) {
    let app = &screen.app;
    without_frame(app);
    // The theme is followed on this runtime, which nothing drives here: the
    // look is shown again for the second theme instead.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let current = tempfile::tempdir().unwrap();
    let themes = [
        ("dark", omarchy_themes::TOKYO_NIGHT, false),
        ("light", omarchy_themes::CATPPUCCIN_LATTE, true),
    ];
    for (index, (name, colors, light_marker)) in themes.into_iter().enumerate() {
        // Omarchy puts a new directory in the place of the theme in use.
        let theme = current.path().join("theme");
        let _ = std::fs::remove_dir_all(&theme);
        std::fs::create_dir(&theme).unwrap();
        std::fs::write(theme.join("colors.toml"), colors).unwrap();
        if light_marker {
            // Omarchy's light themes have this file beside their colors.
            std::fs::write(theme.join("light.mode"), "").unwrap();
        }
        if index == 0 {
            assert!(look::offer_omarchy_in(
                app,
                runtime.handle(),
                current.path()
            ));
        }
        look::apply(app, flectar_mail_core::models::Look::Omarchy);
        show_message(screen);
        screen
            .capture(WIDTH, HEIGHT)
            .save(out.join(format!("omarchy-{name}.png")))
            .unwrap();
    }
}

/// The Material-style look, which is Android's: in a window as wide as the
/// other screenshots, and on a phone. Android draws no frame around an app.
#[cfg(feature = "look-material")]
fn pictures(screen: &ScreenshotWindow, out: &Path) {
    let app = &screen.app;
    without_frame(app);
    // The mobile app checks mail by pulling the list down.
    app.global::<AppIcon>().set_platform("android".into());
    for theme in ["light", "dark"] {
        app.set_theme_mode(theme.into());
        show_message(screen);
        screen
            .capture(WIDTH, HEIGHT)
            .save(out.join(format!("material-{theme}.png")))
            .unwrap();
    }
    for theme in ["light", "dark"] {
        app.set_theme_mode(theme.into());
        screen
            .capture(PHONE_WIDTH, PHONE_HEIGHT)
            .save(out.join(format!("material-mobile-{theme}.png")))
            .unwrap();
    }
}
