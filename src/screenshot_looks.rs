//! Screenshots of the look this build is drawn in, for the README's Looks.
//!
//! `scripts/generate-look-screenshots.sh` runs this ignored test with
//! `FLECTAR_LOOK_SCREENSHOTS` set to the output directory, once for each look
//! and on the system that look is made for, since its font, its icons and
//! its window's ground may be the system's own. The real application window
//! loads the fixture of the other screenshots and is rendered offscreen, as
//! in `screenshot_frameless`, so the images follow the shipping layout.
//!
//! The module is part of a build that can take its look's pictures: the
//! script refuses the others before it builds them.
//!
//! - Omarchy's look is the default build's on Linux. It shows two of the
//!   themes Omarchy ships, read from a directory laid out as Omarchy keeps
//!   the theme in use, through the code that follows the system's (`look`).
//! - The Material-style look's font and icons are built in.
//! - The Windows-style look's font is Windows', and its window stands on the
//!   material Windows draws behind it. An offscreen frame has nothing behind
//!   it, so `scripts/photograph-window-material.py` photographs the material
//!   by itself, and the frame is laid over the photograph the way Windows
//!   lays a window's frame over the material: `FLECTAR_LOOK_GROUNDS` names
//!   the directory of the photographs.
//! - The Apple-style look's font is the system's and its icons are the
//!   system's symbols, which reach the window as at startup (`look::apple`).
//!   macOS draws the window's buttons, which `screenshot_frameless` paints,
//!   and the sidebar has the color it shows where AppKit doesn't draw it. The
//!   iPhone's pictures are taken on the Mac too, in a window that is told it
//!   runs on an iPhone.
use super::*;
use screenshot_fixture::ScreenshotWindow;
use std::path::Path;

const SCALE: f32 = 2.0;
const WIDTH: u32 = 1320;
const HEIGHT: u32 = 800;
/// The phone of the other screenshots.
#[cfg(any(feature = "look-material", system_symbols))]
const PHONE_WIDTH: u32 = 390;
#[cfg(any(feature = "look-material", system_symbols))]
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

/// The frame around the window: the app's own as it draws it on `platform`,
/// or none where the system draws the frame or has no frames.
fn frame(app: &AppWindow, platform: Option<&str>) {
    let chrome = app.global::<WindowChrome>();
    let preference = match platform {
        Some(platform) => {
            chrome.set_platform(platform.into());
            "integrated"
        }
        None => "system",
    };
    chrome.set_preference(preference.into());
    chrome.set_integrated(platform.is_some());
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
    frame(app, None);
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
    frame(app, None);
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

/// The Windows-style look on Windows, on the material Windows draws behind
/// the window.
#[cfg(system_material)]
fn pictures(screen: &ScreenshotWindow, out: &Path) {
    let Some(grounds) = std::env::var_os("FLECTAR_LOOK_GROUNDS").map(PathBuf::from) else {
        panic!(
            "set FLECTAR_LOOK_GROUNDS to the photographs of scripts/photograph-window-material.py"
        );
    };
    let app = &screen.app;
    frame(app, Some("windows"));
    // The window shows the material, as `look::windows` says once Windows
    // draws it, and its ground is clear.
    let material = app.global::<WindowMaterial>();
    material.set_live(true);
    for theme in ["light", "dark"] {
        app.set_theme_mode(theme.into());
        show_message(screen);
        let window = capture_with_alpha(screen);
        // The material the look names for this layout, as light or dark as
        // the app is.
        let name = if material.get_tabbed() {
            "mica-alt"
        } else {
            "mica"
        };
        let path = grounds.join(format!("{name}-{theme}.png"));
        let ground = image::open(&path)
            .unwrap_or_else(|error| panic!("no photograph at {}: {error}", path.display()))
            .into_rgb8();
        over(&window, &ground)
            .save(out.join(format!("windows-{theme}.png")))
            .unwrap();
    }
}

/// The window's frame with its alpha, each color multiplied by it: what a
/// window whose ground is clear presents, for the system to lay over what it
/// draws behind the window.
#[cfg(system_material)]
fn capture_with_alpha(screen: &ScreenshotWindow) -> image::RgbaImage {
    use slint::platform::software_renderer::PremultipliedRgbaColor;
    let (width, height, pixels) = screen.draw::<PremultipliedRgbaColor>(WIDTH, HEIGHT);
    let bytes: Vec<u8> = pixels
        .iter()
        .flat_map(|pixel| [pixel.red, pixel.green, pixel.blue, pixel.alpha])
        .collect();
    image::RgbaImage::from_raw(width, height, bytes).unwrap()
}

/// `frame` over `ground`, as Windows lays a window's frame over the material
/// behind it. The frame's colors are multiplied by its alpha already. The
/// photograph is of a window the frame's size in logical pixels, and a
/// material is the desktop's picture under a blur far wider than a pixel of
/// either, so it is stretched to the frame's pixels.
#[cfg(system_material)]
fn over(frame: &image::RgbaImage, ground: &image::RgbImage) -> image::RgbImage {
    assert_eq!(
        u64::from(ground.width()) * u64::from(frame.height()),
        u64::from(ground.height()) * u64::from(frame.width()),
        "the photograph has another shape than the window"
    );
    let ground = image::imageops::resize(
        ground,
        frame.width(),
        frame.height(),
        image::imageops::FilterType::CatmullRom,
    );
    image::RgbImage::from_fn(frame.width(), frame.height(), |x, y| {
        let [red, green, blue, alpha] = frame.get_pixel(x, y).0;
        let behind = ground.get_pixel(x, y).0;
        let shows = 255 - u32::from(alpha);
        let mix = |front: u8, back: u8| {
            (u32::from(front) + (u32::from(back) * shows + 127) / 255).min(255) as u8
        };
        image::Rgb([
            mix(red, behind[0]),
            mix(green, behind[1]),
            mix(blue, behind[2]),
        ])
    })
}

/// The Apple-style look on a Mac, and as an iPhone shows it. The symbols and
/// the font are the same on both.
#[cfg(system_symbols)]
fn pictures(screen: &ScreenshotWindow, out: &Path) {
    let app = &screen.app;
    look::apple::show(app);
    frame(app, Some("macos"));
    for theme in ["light", "dark"] {
        app.set_theme_mode(theme.into());
        show_message(screen);
        let mut image = screen.capture(WIDTH, HEIGHT);
        screenshot_frameless::paint_traffic_lights(app, &mut image);
        image.save(out.join(format!("apple-{theme}.png"))).unwrap();
    }
    // The interface asks which system it runs on once for each window, and
    // the answer belongs to a thread, as Slint's windows do.
    std::thread::scope(|scope| {
        scope.spawn(|| iphone_pictures(out)).join().unwrap();
    });
}

/// The look with an iPhone's own sizes and colors, and with the text size a
/// new iPhone has.
#[cfg(system_symbols)]
fn iphone_pictures(out: &Path) {
    use i_slint_core::{
        OPERATING_SYSTEM_OVERRIDE, items::OperatingSystemType, lengths::LogicalLength,
        window::WindowInner,
    };
    OPERATING_SYSTEM_OVERRIDE.set(Some(OperatingSystemType::Ios));
    let screen = ScreenshotWindow::new(SCALE);
    let app = &screen.app;
    WindowInner::from_pub(app.window())
        .context()
        .set_platform_default_font_size(Some(LogicalLength::new(17.0)));
    look::apple::show(app);
    // An iPhone's app has no window frame, and checks mail by pulling the
    // list down.
    frame(app, None);
    app.global::<AppIcon>().set_platform("ios".into());
    for theme in ["light", "dark"] {
        app.set_theme_mode(theme.into());
        screen
            .capture(PHONE_WIDTH, PHONE_HEIGHT)
            .save(out.join(format!("apple-mobile-{theme}.png")))
            .unwrap();
    }
}
