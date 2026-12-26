//! The user chooses Windows' accent, and some accents are bright: text on them
//! and in them has to be readable in the Windows look, in light and in dark.
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{Color, ComponentHandle};
use std::rc::Rc;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/windows"]
    import { Palette } from "std-widgets.slint";
    import { AppTheme } from "../ui/design-system.slint";
    import { ThemeUtilities } from "../ui/theme-utilities.slint";
    import { WindowsAccent } from "../ui/look-host.slint";
    import { Win } from "../ui/looks/windows/win.slint";

    export component Accents inherits Window {
        in property <bool> dark;
        // Text on the accent's fill, at rest and under the pointer.
        out property <float> on-fill: ThemeUtilities.contrast(AppTheme.on-accent, AppTheme.primary);
        out property <float> on-hover: ThemeUtilities.contrast(AppTheme.on-accent, AppTheme.primary-hover);
        // The accent as text on the page and on the tint of a chosen day, and
        // a link in a message.
        out property <float> text: ThemeUtilities.contrast(AppTheme.accent-text, AppTheme.page-bg);
        out property <float> text-on-tint: ThemeUtilities.contrast(AppTheme.accent-text, AppTheme.accent-soft);
        out property <float> link: root.dark ? ThemeUtilities.contrast(AppTheme.dark-link, AppTheme.dark-surface)
            : ThemeUtilities.contrast(AppTheme.light-link, AppTheme.light-surface);
        // Selected text.
        out property <float> selected: ThemeUtilities.contrast(AppTheme.on-text-selection, AppTheme.text-selection);
        // Text on the red of a button that destroys something.
        out property <float> on-red: ThemeUtilities.contrast(Win.on-red, AppTheme.destructive);
        out property <bool> white-on-fill: AppTheme.on-accent == white;

        public function choose(light-3: color, light-2: color, base: color, dark-1: color, dark-2: color, dark-3: color) {
            WindowsAccent.light-3 = light-3;
            WindowsAccent.light-2 = light-2;
            WindowsAccent.base = base;
            WindowsAccent.dark-1 = dark-1;
            WindowsAccent.dark-2 = dark-2;
            WindowsAccent.dark-3 = dark-3;
        }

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

/// What Windows makes of an accent chosen in Settings, read from its UISettings:
/// Light3, Light2, the accent, Dark1, Dark2 and Dark3.
const ACCENTS: [(&str, [u32; 6]); 5] = [
    (
        "blue",
        [0x99ebff, 0x4cc2ff, 0x0078d4, 0x0067c0, 0x003e92, 0x001a68],
    ),
    (
        "yellow",
        [0xffe845, 0xffd52a, 0xffb900, 0xe19d00, 0x9b5d00, 0x5c2100],
    ),
    (
        "gold",
        [0xffd155, 0xffb634, 0xff8c00, 0xe37700, 0xa14600, 0x651900],
    ),
    (
        "bright orange",
        [0xfebd68, 0xfb9a44, 0xf7630c, 0xe05307, 0xa13105, 0x691202],
    ),
    (
        "seafoam",
        [0x69fcff, 0x29f7ff, 0x00b7c3, 0x009faa, 0x006770, 0x00343b],
    ),
];

#[test]
fn text_is_readable_with_every_accent() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = Accents::new().unwrap();
    ui.show().unwrap();
    for (name, shades) in ACCENTS {
        let [light_3, light_2, base, dark_1, dark_2, dark_3] =
            shades.map(|shade| Color::from_argb_encoded(0xff000000 | shade));
        ui.invoke_choose(light_3, light_2, base, dark_1, dark_2, dark_3);
        for dark in [false, true] {
            ui.set_dark(dark);
            slint::platform::update_timers_and_animations();
            for (what, contrast) in [
                ("text on its fill", ui.get_on_fill()),
                ("text on its fill under the pointer", ui.get_on_hover()),
                ("text in it", ui.get_text()),
                ("text in it on its tint", ui.get_text_on_tint()),
                ("a link in a message", ui.get_link()),
                ("selected text", ui.get_selected()),
                ("text on red", ui.get_on_red()),
            ] {
                // WCAG 2.2, 1.4.3 for text of this size.
                assert!(
                    contrast >= 4.5,
                    "{what} has {contrast}:1 with {name}, dark: {dark}"
                );
            }
            // Windows writes white on its own blue in light, and black in dark.
            if name == "blue" {
                assert_eq!(ui.get_white_on_fill(), !dark);
            }
        }
    }
}
