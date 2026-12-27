//! The Material-style look on Android: it draws with the colors Android makes
//! from the user's wallpaper, as Google's own apps do.
//!
//! Android 12 and later work out a light and a dark scheme from the
//! wallpaper. The host reads them (`WallpaperColors.java`) before the window
//! opens, and the look draws with them in place of Material's baseline
//! schemes. Android starts the activity again after the colors changed, as it
//! does for any app that doesn't take that change itself, so a window shows
//! the ones there were as it opened.

use crate::{MaterialScheme, MaterialSchemes};
use slint::{Color, ComponentHandle, Global};

/// The color roles of a scheme, by their order in `MaterialScheme`.
pub(crate) const ROLES: usize = 32;

/// Draw `window` with `schemes`, the light one and the dark one, each of
/// their roles as `0xAARRGGBB`.
pub(crate) fn show<'a, W>(window: &'a W, [light, dark]: [[u32; ROLES]; 2])
where
    W: ComponentHandle,
    MaterialSchemes<'a>: Global<'a, W>,
{
    let schemes = MaterialSchemes::get(window);
    schemes.set_light(scheme(light));
    schemes.set_dark(scheme(dark));
}

fn scheme(roles: [u32; ROLES]) -> MaterialScheme {
    let [
        primary,
        on_primary,
        primary_container,
        on_primary_container,
        secondary,
        on_secondary,
        secondary_container,
        on_secondary_container,
        tertiary,
        on_tertiary,
        tertiary_container,
        on_tertiary_container,
        error,
        on_error,
        error_container,
        on_error_container,
        surface,
        surface_dim,
        surface_bright,
        surface_container_lowest,
        surface_container_low,
        surface_container,
        surface_container_high,
        surface_container_highest,
        surface_variant,
        on_surface,
        on_surface_variant,
        outline,
        outline_variant,
        inverse_surface,
        inverse_on_surface,
        inverse_primary,
    ] = roles.map(Color::from_argb_encoded);
    MaterialScheme {
        primary,
        on_primary,
        primary_container,
        on_primary_container,
        secondary,
        on_secondary,
        secondary_container,
        on_secondary_container,
        tertiary,
        on_tertiary,
        tertiary_container,
        on_tertiary_container,
        error,
        on_error,
        error_container,
        on_error_container,
        surface,
        surface_dim,
        surface_bright,
        surface_container_lowest,
        surface_container_low,
        surface_container,
        surface_container_high,
        surface_container_highest,
        surface_variant,
        on_surface,
        on_surface_variant,
        outline,
        outline_variant,
        inverse_surface,
        inverse_on_surface,
        inverse_primary,
    }
}
