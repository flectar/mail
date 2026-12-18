//! The look the interface is drawn in. Flectar Mail's own takes its theme,
//! corners and sidebar icons from the saved settings. A look that follows
//! the system sets them itself and leaves the saved ones as they are, so
//! they show again with Flectar Mail's own look, and the user's other
//! devices keep them.
//!
//! Omarchy's look shows the colors of the theme the system shows and
//! follows it as it changes, with square corners and sidebar icons of one
//! color (`omarchy`).
//!
//! The look a build is drawn with (docs/design-system.md, Looks) is the
//! interface's own business. Two ask something of this code, each on the
//! system it is made for: the Apple-style one's icons are the system's
//! symbols (`apple`), and the Windows-style one's ground is the material
//! Windows draws behind the window (`windows`).

use crate::{AppWindow, LookSettings};
use flectar_mail_core::models::Look;
use slint::ComponentHandle;

#[cfg(system_symbols)]
pub(crate) mod apple;
#[cfg(linux_desktop)]
mod omarchy;
#[cfg(system_material)]
pub(crate) mod windows;

/// Omarchy on this system.
#[cfg(linux_desktop)]
struct Omarchy {
    /// Where it keeps the theme in use.
    current: std::path::PathBuf,
    /// That theme, as last read.
    palette: omarchy::Palette,
    runtime: tokio::runtime::Handle,
    /// Its look on the window, while that shows.
    shown: Option<Shown>,
}

/// Omarchy's look on the window.
#[cfg(linux_desktop)]
struct Shown {
    /// The saved custom palette, which the look draws over.
    saved: SavedPalette,
    /// Tells of a new theme. `None` when the theme can't be followed.
    watch: Option<omarchy::Watch>,
}

/// The colors of one mode of a custom palette: primary, page, surface, text
/// and border.
#[cfg(linux_desktop)]
type Colors = [slint::Color; 5];

/// The custom palette as the settings hold it.
#[cfg(linux_desktop)]
#[derive(Clone, Copy)]
struct SavedPalette {
    light: Colors,
    dark: Colors,
}

#[cfg(linux_desktop)]
thread_local! {
    static OMARCHY: std::cell::RefCell<Option<Omarchy>> =
        const { std::cell::RefCell::new(None) };
}

/// Find the looks this system offers. Startup calls it before the saved
/// look applies.
pub(crate) fn offer(app: &AppWindow, runtime: &tokio::runtime::Handle) {
    #[cfg(linux_desktop)]
    if let Some((current, palette)) = omarchy::current() {
        offer_omarchy(app, runtime, current, palette);
    }
    let _ = (app, runtime);
}

/// Show `look` over the saved theme, corners and sidebar icons, which the
/// window shows already. A look this system doesn't offer, as after the
/// app's data moved here from one that does, shows as Flectar Mail's own.
pub(crate) fn apply(app: &AppWindow, look: Look) {
    let shown = if look == Look::Omarchy && show_omarchy(app) {
        Look::Omarchy
    } else {
        leave_omarchy();
        Look::Flectar
    };
    app.global::<LookSettings>().set_name(shown.as_str().into());
}

/// The look the window shows.
pub(crate) fn shown(app: &AppWindow) -> Look {
    Look::parse(&app.global::<LookSettings>().get_name()).unwrap_or_default()
}

/// Offer Omarchy's look: `current` holds the theme the system shows, which
/// is `palette` now.
#[cfg(linux_desktop)]
fn offer_omarchy(
    app: &AppWindow,
    runtime: &tokio::runtime::Handle,
    current: std::path::PathBuf,
    palette: omarchy::Palette,
) {
    OMARCHY.set(Some(Omarchy {
        current,
        palette,
        runtime: runtime.clone(),
        shown: None,
    }));
    app.global::<LookSettings>().set_omarchy_available(true);
}

/// Offer the look of an Omarchy that keeps its theme in use in `current`,
/// for the screenshots of it, which the build in Flectar Mail's own look
/// takes. False without a theme there.
#[cfg(all(test, linux_desktop, look_flectar))]
pub(crate) fn offer_omarchy_in(
    app: &AppWindow,
    runtime: &tokio::runtime::Handle,
    current: &std::path::Path,
) -> bool {
    let Some(palette) = omarchy::read(current) else {
        return false;
    };
    offer_omarchy(app, runtime, current.to_path_buf(), palette);
    true
}

/// Show the system's theme and follow it from now on. False on a system
/// without Omarchy.
#[cfg(linux_desktop)]
fn show_omarchy(app: &AppWindow) -> bool {
    let offered = OMARCHY.with_borrow_mut(|omarchy| {
        let omarchy = omarchy.as_mut()?;
        // The window shows the saved palette here.
        let theme = app.global::<crate::AppTheme>();
        let saved = SavedPalette {
            light: custom_colors(&theme, false),
            dark: custom_colors(&theme, true),
        };
        let following = omarchy.shown.take().and_then(|shown| shown.watch);
        let watch = following.or_else(|| {
            let weak = app.as_weak();
            let watch = omarchy::watch(&omarchy.current, &omarchy.runtime, move || {
                let _ = weak.upgrade_in_event_loop(|app| theme_changed(&app));
            });
            if watch.is_none() {
                tracing::warn!("the Omarchy theme can't be followed, and shows as it is now");
            }
            watch
        });
        omarchy.shown = Some(Shown { saved, watch });
        // The theme may have changed while nothing followed it. It is read
        // once the watch has started, so that no change in between is missed.
        if let Some(palette) = omarchy::read(&omarchy.current) {
            omarchy.palette = palette;
        }
        Some((omarchy.palette, saved))
    });
    let Some((palette, saved)) = offered else {
        return false;
    };
    show_palette(app, palette, saved);
    true
}

/// Only Linux runs Omarchy.
#[cfg(not(linux_desktop))]
fn show_omarchy(_app: &AppWindow) -> bool {
    false
}

/// Stop following the system's theme.
#[cfg(linux_desktop)]
fn leave_omarchy() {
    OMARCHY.with_borrow_mut(|omarchy| {
        if let Some(omarchy) = omarchy {
            omarchy.shown = None;
        }
    });
}

#[cfg(not(linux_desktop))]
fn leave_omarchy() {}

/// Something landed where Omarchy keeps its theme. A theme that reads as
/// another one shows. While Omarchy swaps themes there is none to read, and
/// the one shown stays.
#[cfg(linux_desktop)]
fn theme_changed(app: &AppWindow) {
    let changed = OMARCHY.with_borrow_mut(|omarchy| {
        let omarchy = omarchy.as_mut()?;
        // Told before the look was left.
        let saved = omarchy.shown.as_ref()?.saved;
        let palette =
            omarchy::read(&omarchy.current).filter(|palette| *palette != omarchy.palette)?;
        omarchy.palette = palette;
        Some((palette, saved))
    });
    if let Some((palette, saved)) = changed {
        show_palette(app, palette, saved);
    }
}

/// Draw the interface in `palette`: light or dark as the theme is, its
/// colors as that mode's custom palette, square corners and sidebar icons
/// of one color. The other mode's colors are the saved ones, which a message
/// shown light on a dark theme is drawn in.
#[cfg(linux_desktop)]
fn show_palette(app: &AppWindow, palette: omarchy::Palette, saved: SavedPalette) {
    let color = |[red, green, blue]: omarchy::Rgb| slint::Color::from_rgb_u8(red, green, blue);
    let colors = [
        palette.primary,
        palette.page,
        palette.surface,
        palette.text,
        palette.border,
    ]
    .map(color);
    let theme = app.global::<crate::AppTheme>();
    theme.set_preset("custom".into());
    set_custom_colors(&theme, palette.dark, colors);
    let other = if palette.dark {
        saved.light
    } else {
        saved.dark
    };
    set_custom_colors(&theme, !palette.dark, other);
    // The palette is the theme's now, and one left unsaved in Settings is
    // gone. Closing Settings would put it back otherwise.
    app.global::<crate::ThemeDraft>().set_dirty(false);
    app.set_theme_mode(if palette.dark { "dark" } else { "light" }.into());
    crate::corners::apply(app, flectar_mail_core::models::Corners::Square);
    app.set_monochrome_sidebar_icons(true);
}

/// The custom palette's colors of one mode.
#[cfg(linux_desktop)]
fn custom_colors(theme: &crate::AppTheme<'_>, dark: bool) -> Colors {
    if dark {
        [
            theme.get_custom_dark_primary(),
            theme.get_custom_dark_page_bg(),
            theme.get_custom_dark_surface(),
            theme.get_custom_dark_text(),
            theme.get_custom_dark_border(),
        ]
    } else {
        [
            theme.get_custom_light_primary(),
            theme.get_custom_light_page_bg(),
            theme.get_custom_light_surface(),
            theme.get_custom_light_text(),
            theme.get_custom_light_border(),
        ]
    }
}

/// Set the custom palette's colors of one mode.
#[cfg(linux_desktop)]
fn set_custom_colors(theme: &crate::AppTheme<'_>, dark: bool, colors: Colors) {
    let [primary, page, surface, text, border] = colors;
    if dark {
        theme.set_custom_dark_primary(primary);
        theme.set_custom_dark_page_bg(page);
        theme.set_custom_dark_surface(surface);
        theme.set_custom_dark_text(text);
        theme.set_custom_dark_border(border);
    } else {
        theme.set_custom_light_primary(primary);
        theme.set_custom_light_page_bg(page);
        theme.set_custom_light_surface(surface);
        theme.set_custom_light_text(text);
        theme.set_custom_light_border(border);
    }
}

#[cfg(all(test, linux_desktop))]
mod tests {
    use super::*;
    use crate::startup::{SettingsChange, apply_look};
    use crate::{AppTheme, LayoutMetrics};
    use flectar_mail_core::models::{Corners, CustomTheme, Settings};
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};
    use std::rc::Rc;

    struct Headless(Rc<MinimalSoftwareWindow>);

    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    const NIGHT: &str = concat!(
        "accent = \"#7aa2f7\"\n",
        "background = \"#1a1b26\"\n",
        "dark_background = \"#13141c\"\n",
        "foreground = \"#c0caf5\"\n",
    );
    const DAY: &str = concat!(
        "mode = \"light\"\n",
        "accent = \"#1e66f5\"\n",
        "background = \"#eff1f5\"\n",
        "dark_background = \"#e3e4e8\"\n",
        "foreground = \"#4c4f69\"\n",
    );

    /// Put `colors` where Omarchy keeps its theme, the way it changes one.
    fn set_theme(current: &std::path::Path, colors: &str) {
        let staged = current.join("next-theme");
        std::fs::create_dir(&staged).unwrap();
        std::fs::write(staged.join("colors.toml"), colors).unwrap();
        let theme = current.join("theme");
        let _ = std::fs::remove_dir_all(&theme);
        std::fs::rename(staged, theme).unwrap();
    }

    fn hex(color: slint::Color) -> String {
        crate::theme::color_to_hex(color)
    }

    #[test]
    fn the_omarchy_look_follows_the_theme_and_leaves_the_saved_choices() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        // The watch only starts here. `omarchy`'s own test follows one.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let current = tempfile::tempdir().unwrap();
        set_theme(current.path(), NIGHT);

        let saved = Settings {
            theme: "light".into(),
            theme_preset: "teal".into(),
            custom_theme: CustomTheme {
                light_surface: "#FAF7F0".into(),
                dark_surface: "#202124".into(),
                ..CustomTheme::default()
            },
            corners: Corners::Large,
            monochrome_sidebar_icons: false,
            look: Look::Omarchy,
            ..Settings::default()
        };

        // A system without Omarchy shows the saved choices as they are.
        apply_look(&app, &saved, SettingsChange::Startup);
        assert_eq!(shown(&app), Look::Flectar);
        assert!(!app.global::<LookSettings>().get_omarchy_available());
        assert_eq!(app.get_theme_mode(), "light");
        assert_eq!(app.global::<AppTheme>().get_preset(), "teal");
        assert_eq!(app.global::<LayoutMetrics>().get_corners(), "large");
        assert!(!app.get_monochrome_sidebar_icons());

        // On Omarchy the look takes the theme's mode and colors, over a
        // palette Settings was showing unsaved too.
        let palette = omarchy::read(current.path()).unwrap();
        offer_omarchy(&app, runtime.handle(), current.path().to_owned(), palette);
        assert!(app.global::<LookSettings>().get_omarchy_available());
        let theme = app.global::<AppTheme>();
        let draft = app.global::<crate::ThemeDraft>();
        draft.invoke_begin();
        theme.set_custom_dark_primary(slint::Color::from_rgb_u8(0xff, 0, 0));
        apply_look(&app, &saved, SettingsChange::LookChanged);
        assert_eq!(shown(&app), Look::Omarchy);
        assert!(app.global::<LookSettings>().get_follows_system_theme());
        assert_eq!(app.get_theme_mode(), "dark");
        assert_eq!(theme.get_preset(), "custom");
        assert_eq!(hex(theme.get_custom_dark_primary()), "#7AA2F7");
        assert_eq!(hex(theme.get_custom_dark_page_bg()), "#13141C");
        assert_eq!(hex(theme.get_custom_dark_surface()), "#1A1B26");
        assert_eq!(hex(theme.get_custom_dark_text()), "#C0CAF5");
        assert_eq!(app.global::<LayoutMetrics>().get_corners(), "square");
        assert!(app.get_monochrome_sidebar_icons());
        // Closing Settings discards an unsaved palette, and none is left to
        // put back over the theme's.
        assert!(!draft.get_dirty());
        draft.invoke_revert();
        assert_eq!(hex(theme.get_custom_dark_primary()), "#7AA2F7");
        // A message shown light on the dark theme is drawn in the saved
        // light colors.
        assert_eq!(hex(theme.get_custom_light_surface()), "#FAF7F0");

        // A new theme shows once Omarchy has put it in place, which the
        // watch tells of. The dark colors are the saved ones again.
        set_theme(current.path(), DAY);
        theme_changed(&app);
        assert_eq!(app.get_theme_mode(), "light");
        assert_eq!(hex(theme.get_custom_light_primary()), "#1E66F5");
        assert_eq!(hex(theme.get_custom_light_surface()), "#EFF1F5");
        assert_eq!(hex(theme.get_custom_light_text()), "#4C4F69");
        assert_eq!(hex(theme.get_custom_dark_primary()), "#0969DA");
        assert_eq!(hex(theme.get_custom_dark_surface()), "#202124");

        // While Omarchy swaps themes there is none, and this one stays.
        std::fs::remove_dir_all(current.path().join("theme")).unwrap();
        theme_changed(&app);
        assert_eq!(hex(theme.get_custom_light_primary()), "#1E66F5");

        // Settings from another device show under the look, not over it.
        let synced = Settings {
            look: Look::Flectar,
            custom_theme: CustomTheme {
                dark_surface: "#000000".into(),
                ..saved.custom_theme.clone()
            },
            corners: Corners::Small,
            ..saved.clone()
        };
        apply_look(&app, &synced, SettingsChange::Synced);
        assert_eq!(shown(&app), Look::Omarchy);
        assert_eq!(app.global::<LayoutMetrics>().get_corners(), "square");
        assert_eq!(theme.get_preset(), "custom");
        assert_eq!(hex(theme.get_custom_light_primary()), "#1E66F5");
        assert_eq!(hex(theme.get_custom_dark_surface()), "#000000");

        // Flectar Mail's own look shows the saved choices again, and the
        // theme is followed no longer.
        apply_look(&app, &synced, SettingsChange::LookChanged);
        assert_eq!(shown(&app), Look::Flectar);
        assert!(!app.global::<LookSettings>().get_follows_system_theme());
        assert_eq!(app.get_theme_mode(), "light");
        assert_eq!(theme.get_preset(), "teal");
        assert_eq!(hex(theme.get_custom_light_primary()), "#0969DA");
        assert_eq!(app.global::<LayoutMetrics>().get_corners(), "small");
        assert!(!app.get_monochrome_sidebar_icons());
        set_theme(current.path(), NIGHT);
        theme_changed(&app);
        assert_eq!(app.get_theme_mode(), "light");
    }
}
