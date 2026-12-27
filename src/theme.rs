//! Runtime helpers for the Slint theme editor.

use crate::{AppTheme, ThemeDraft, ThemeUtilities};
use flectar_mail_core::models::CustomTheme;
use slint::Color;

/// The color helpers a window's theme editor and label colors use.
pub(crate) fn register_theme_utilities(utilities: &ThemeUtilities<'_>) {
    utilities.on_color_to_hex(|color| color_to_hex(color).into());
    utilities.on_valid_color(|value| parse_hex_color(value.as_str()).is_some());
    utilities.on_parse_color(|value, fallback| parse_hex_color(value.as_str()).unwrap_or(fallback));
}

pub(crate) fn color_to_hex(color: Color) -> String {
    format!(
        "#{:02X}{:02X}{:02X}",
        color.red(),
        color.green(),
        color.blue()
    )
}

pub(crate) fn parse_hex_color(value: &str) -> Option<Color> {
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let encoded = u32::from_str_radix(hex, 16).ok()?;
    Some(Color::from_rgb_u8(
        ((encoded >> 16) & 0xff) as u8,
        ((encoded >> 8) & 0xff) as u8,
        (encoded & 0xff) as u8,
    ))
}

fn stored_color(value: &str, fallback: &str) -> Color {
    parse_hex_color(value)
        .or_else(|| parse_hex_color(fallback))
        .unwrap_or_default()
}

/// The light and dark colors as they appear on screen. Each mode holds
/// the primary, page background, surface, text and border, in that order.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct CustomPalette {
    pub(crate) light: [Color; 5],
    pub(crate) dark: [Color; 5],
}

impl CustomPalette {
    pub(crate) fn saved(custom: &CustomTheme) -> Self {
        Self {
            light: [
                stored_color(&custom.light_primary, "#0969DA"),
                stored_color(&custom.light_page_background, "#F2F2F0"),
                stored_color(&custom.light_surface, "#FFFFFF"),
                stored_color(&custom.light_text, "#202120"),
                stored_color(&custom.light_border, "#D9D9D6"),
            ],
            dark: [
                stored_color(&custom.dark_primary, "#0969DA"),
                stored_color(&custom.dark_page_background, "#111213"),
                stored_color(&custom.dark_surface, "#18191A"),
                stored_color(&custom.dark_text, "#F3F3F2"),
                stored_color(&custom.dark_border, "#3A3B3C"),
            ],
        }
    }

    pub(crate) fn before_edit(draft: &ThemeDraft<'_>) -> Self {
        Self {
            light: [
                draft.get_light_primary(),
                draft.get_light_page_bg(),
                draft.get_light_surface(),
                draft.get_light_text(),
                draft.get_light_border(),
            ],
            dark: [
                draft.get_dark_primary(),
                draft.get_dark_page_bg(),
                draft.get_dark_surface(),
                draft.get_dark_text(),
                draft.get_dark_border(),
            ],
        }
    }

    #[cfg(desktop)]
    pub(crate) fn shown(theme: &AppTheme<'_>) -> Self {
        Self {
            light: [
                theme.get_custom_light_primary(),
                theme.get_custom_light_page_bg(),
                theme.get_custom_light_surface(),
                theme.get_custom_light_text(),
                theme.get_custom_light_border(),
            ],
            dark: [
                theme.get_custom_dark_primary(),
                theme.get_custom_dark_page_bg(),
                theme.get_custom_dark_surface(),
                theme.get_custom_dark_text(),
                theme.get_custom_dark_border(),
            ],
        }
    }

    pub(crate) fn apply(self, theme: &AppTheme<'_>) {
        let [primary, page, surface, text, border] = self.light;
        theme.set_custom_light_primary(primary);
        theme.set_custom_light_page_bg(page);
        theme.set_custom_light_surface(surface);
        theme.set_custom_light_text(text);
        theme.set_custom_light_border(border);
        let [primary, page, surface, text, border] = self.dark;
        theme.set_custom_dark_primary(primary);
        theme.set_custom_dark_page_bg(page);
        theme.set_custom_dark_surface(surface);
        theme.set_custom_dark_text(text);
        theme.set_custom_dark_border(border);
    }
}

/// Composer and conversation windows have their own globals, and follow the
/// main window's look and direction through here, as the system's own parts do.
pub(crate) fn follow_appearance(app: &crate::AppWindow) {
    use slint::ComponentHandle;
    let weak = app.as_weak();
    app.on_appearance_changed(move || {
        if let Some(app) = weak.upgrade() {
            #[cfg(any(mobile, target_os = "macos", target_os = "windows"))]
            crate::window_chrome::appearance_changed(&app);
            #[cfg(desktop)]
            {
                crate::composer::appearance_changed(&app);
                crate::reader_window::appearance_changed(&app);
            }
        }
    });
}

/// Give a window of its own the main window's look: its direction, numbers,
/// theme, colors and icon, and how much it moves, as composer and conversation
/// windows follow them.
#[cfg(desktop)]
pub(crate) fn copy_look<'a, C>(app: &crate::AppWindow, window: &'a C)
where
    crate::UiDirection<'a>: slint::Global<'a, C>,
    crate::Numbers<'a>: slint::Global<'a, C>,
    crate::AppTheme<'a>: slint::Global<'a, C>,
    crate::AppIcon<'a>: slint::Global<'a, C>,
    crate::MotionSettings<'a>: slint::Global<'a, C>,
    crate::LayoutMetrics<'a>: slint::Global<'a, C>,
{
    use crate::{AppIcon, LayoutMetrics, MotionSettings, Numbers, UiDirection};
    use slint::{ComponentHandle, Global};
    crate::direction::apply(
        &UiDirection::get(window),
        app.global::<UiDirection>().get_right_to_left(),
    );
    crate::number_format::install(&Numbers::get(window));
    let from = app.global::<AppTheme>();
    let to = AppTheme::get(window);
    to.set_preset(from.get_preset());
    CustomPalette::shown(&from).apply(&to);
    AppIcon::get(window).set_variant(app.global::<AppIcon>().get_variant());
    LayoutMetrics::get(window).set_corners(app.global::<LayoutMetrics>().get_corners());
    let (from, to) = (app.global::<MotionSettings>(), MotionSettings::get(window));
    to.set_enabled(from.get_enabled());
    to.set_preference(from.get_preference());
    to.set_system_reduced(from.get_system_reduced());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_hex_colors_round_trip_in_canonical_form() {
        let color = parse_hex_color("#09aB7f").unwrap();
        assert_eq!(color_to_hex(color), "#09AB7F");
        assert!(parse_hex_color("09AB7F").is_none());
        assert!(parse_hex_color("#12345").is_none());
        assert!(parse_hex_color("#12345Z").is_none());
    }

    fn relative_luminance(color: Color) -> f32 {
        fn linear(channel: u8) -> f32 {
            let value = f32::from(channel) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linear(color.red())
            + 0.7152 * linear(color.green())
            + 0.0722 * linear(color.blue())
    }

    fn contrast(first: Color, second: Color) -> f32 {
        let first = relative_luminance(first);
        let second = relative_luminance(second);
        (first.max(second) + 0.05) / (first.min(second) + 0.05)
    }

    #[test]
    fn preset_core_colors_meet_wcag_aa_in_both_schemes() {
        let palettes = [
            ("#006B7A", "#EDF5F7", "#FBFEFE", "#173039"),
            ("#2F6F44", "#F1F5EF", "#FCFDFB", "#213026"),
            ("#78418A", "#F6F1F7", "#FDFBFE", "#332537"),
            ("#006B7A", "#0B1519", "#122026", "#E5F0F2"),
            ("#2F6F44", "#101711", "#182019", "#E9F0E6"),
            ("#78418A", "#171119", "#201722", "#F1E8F3"),
        ];

        for (primary, page, surface, text) in palettes {
            let primary = parse_hex_color(primary).unwrap();
            let page = parse_hex_color(page).unwrap();
            let surface = parse_hex_color(surface).unwrap();
            let text = parse_hex_color(text).unwrap();
            let faint_text = text.mix(&page, 0.68);
            assert!(contrast(Color::from_rgb_u8(255, 255, 255), primary) >= 4.5);
            assert!(contrast(text, page) >= 4.5);
            assert!(contrast(text, surface) >= 4.5);
            assert!(contrast(faint_text, page) >= 4.5);
            assert!(contrast(faint_text, surface) >= 4.5);
        }
    }
}
