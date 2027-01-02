//! Android makes the Material look's colors from the wallpaper, and stronger
//! ones where someone asks for more contrast. The page's text has to be
//! readable on everything that marks a choice with all of them.
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{Color, ComponentHandle, Global, Model};
use std::rc::Rc;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/material"]
    import { Palette } from "std-widgets.slint";
    import { AppTheme } from "../ui/design-system.slint";
    import { SidebarCount } from "../ui/look-parts.slint";
    import { ThemeUtilities } from "../ui/theme-utilities.slint";
    export { MaterialScheme, MaterialSchemes } from "../ui/look-host.slint";

    export component Choices inherits Window {
        in property <bool> dark;
        // What a chosen row, a ticked one, a chosen file and a switched-on
        // button stand on, and initials.
        out property <[color]> grounds: [
            AppTheme.selected-row, AppTheme.accent-soft, AppTheme.selected-file, AppTheme.control-on, AppTheme.avatar-bg,
        ];
        // The number at the end of a sidebar's chosen row.
        out property <float> number: ThemeUtilities.contrast(count.color, AppTheme.accent-soft);

        public pure function text-on(ground: color) -> float {
            return min(ThemeUtilities.contrast(AppTheme.title, ground),
                ThemeUtilities.contrast(AppTheme.body, ground), ThemeUtilities.contrast(AppTheme.secondary, ground));
        }
        public pure function icon-on(ground: color) -> float {
            return ThemeUtilities.contrast(AppTheme.accent, ground);
        }

        count := SidebarCount { tone: "accent"; }
        changed dark => { Palette.color-scheme = root.dark ? ColorScheme.dark : ColorScheme.light; }
        init => { Palette.color-scheme = ColorScheme.light; }
    }
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

/// What Android makes of the blue it ships with, for the light and the dark
/// theme (material-color-utilities 0.4.0): Primary, PrimaryContainer,
/// SecondaryContainer, OnSecondaryContainer, Surface, SurfaceDim,
/// SurfaceBright, OnSurface and OnSurfaceVariant.
const SCHEMES: [(&str, [[u32; 9]; 2]); 4] = [
    (
        "the usual contrast",
        [
            [
                0x475d92, 0xd9e2ff, 0xdce2f9, 0x404659, 0xfaf8ff, 0xdad9e0, 0xfaf8ff, 0x1a1b20,
                0x44464f,
            ],
            [
                0xb0c6ff, 0x2f4578, 0x404659, 0xdce2f9, 0x121318, 0x121318, 0x38393f, 0xe2e2e9,
                0xc5c6d0,
            ],
        ],
    ),
    (
        "medium contrast",
        [
            [
                0x1c3466, 0x566ca1, 0x666d81, 0xffffff, 0xfaf8ff, 0xc6c6cd, 0xfaf8ff, 0x0f1116,
                0x34363e,
            ],
            [
                0xd0dcff, 0x7a90c8, 0x8a90a5, 0x000000, 0x121318, 0x121318, 0x43444a, 0xffffff,
                0xdbdce6,
            ],
        ],
    ),
    (
        "high contrast",
        [
            [
                0x102a5c, 0x31487b, 0x42495b, 0xffffff, 0xfaf8ff, 0xb8b8bf, 0xfaf8ff, 0x000000,
                0x000000,
            ],
            [
                0xedefff, 0xacc2fd, 0xbcc2d8, 0x050b1b, 0x121318, 0x121318, 0x4f5056, 0xffffff,
                0xffffff,
            ],
        ],
    ),
    (
        "vibrant colors",
        [
            [
                0x0055c6, 0x749eff, 0xc9cfff, 0x2a3ca2, 0xf7f5ff, 0xccd2ff, 0xf7f5ff, 0x262c51,
                0x535981,
            ],
            [
                0x8aacff, 0x749eff, 0x293ba1, 0xc7cdff, 0x040a2f, 0x040a2f, 0x1d2760, 0xe2e3ff,
                0xa3a8d5,
            ],
        ],
    ),
];

fn scheme(roles: [u32; 9], rest: MaterialScheme) -> MaterialScheme {
    let [
        primary,
        primary_container,
        secondary_container,
        on_secondary_container,
        surface,
        surface_dim,
        surface_bright,
        on_surface,
        on_surface_variant,
    ] = roles.map(|role| Color::from_argb_encoded(0xff000000 | role));
    MaterialScheme {
        primary,
        primary_container,
        secondary_container,
        on_secondary_container,
        surface,
        surface_dim,
        surface_bright,
        on_surface,
        on_surface_variant,
        ..rest
    }
}

#[test]
fn text_is_readable_on_what_is_chosen() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = Choices::new().unwrap();
    ui.show().unwrap();
    let schemes = MaterialSchemes::get(&ui);
    for (name, [light, dark]) in SCHEMES {
        let light = scheme(light, schemes.get_light());
        let dark = scheme(dark, schemes.get_dark());
        schemes.set_light(light.clone());
        schemes.set_dark(dark.clone());
        for (is_dark, roles) in [(false, light), (true, dark)] {
            ui.set_dark(is_dark);
            slint::platform::update_timers_and_animations();
            let grounds: Vec<_> = ui.get_grounds().iter().collect();
            for &ground in &grounds {
                // WCAG 2.2, 1.4.3 for text of this size and 1.4.11 for icons.
                let (text, icon) = (ui.invoke_text_on(ground), ui.invoke_icon_on(ground));
                assert!(
                    text >= 4.5 && icon >= 3.,
                    "text has {text}:1 and an icon {icon}:1 on {ground} with {name}, dark: {is_dark}"
                );
            }
            let number = ui.get_number();
            assert!(
                number >= 4.5,
                "a number has {number}:1 with {name}, dark: {is_dark}"
            );
            // Material's own colors for what is chosen, wherever text can be
            // read on them.
            if name == "the usual contrast" {
                let chosen = roles.secondary_container;
                assert_eq!(
                    grounds,
                    [chosen, chosen, chosen, chosen, roles.primary_container]
                );
            }
        }
    }
}
