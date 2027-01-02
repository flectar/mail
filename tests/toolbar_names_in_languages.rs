//! In every language the app offers, a conversation's own window shows the
//! names of its toolbar's buttons whole (#1931), from the width at which they
//! fit beside every button, and the main ones below that.
use flectar_mail::{EmailReader, ReaderWindow, ToolbarNames};
use i_slint_core::lengths::LogicalLength;
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::fontique_012::fontique::{Blob, FallbackKey, Script};
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::rc::Rc;
use toolbar_buttons::ICON;

mod toolbar_buttons;

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The app's own fonts for the letters its first one lacks, in place of the
/// machine's.
fn install_fallback_fonts() {
    let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let mut fonts = slint::fontique_012::shared_collection();
    for (file, scripts) in [
        (
            "fonts/noto-sans-sc/NotoSansSC-Regular.otf",
            [*b"Cyrl", *b"Hani", *b"Hira", *b"Kana"].as_slice(),
        ),
        ("test-fonts/NotoSansKR-app.otf", [*b"Hang"].as_slice()),
    ] {
        let data = std::fs::read(resources.join(file)).unwrap();
        let families = fonts.register_fonts(Blob::from(data), None);
        for script in scripts {
            let key = FallbackKey::new(Script::from_bytes(*script), None);
            assert!(fonts.set_fallbacks(key, families.iter().map(|(family, _)| *family)));
        }
    }
}

#[test]
fn names_fit_in_every_language() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window))).unwrap();
    install_fallback_fonts();
    let reader = ReaderWindow::new().unwrap();
    reader.global::<EmailReader>().set_message_id(1);
    reader.show().unwrap();
    let context = WindowInner::from_pub(reader.window()).context().clone();
    let settle = || {
        for _ in 0..4 {
            slint::platform::update_timers_and_animations();
        }
    };
    let toolbar_at = |width: u32| {
        reader
            .window()
            .set_size(slint::PhysicalSize::new(width, 600));
        settle();
        let toolbar = toolbar_buttons::at_the_top(reader.window());
        for pair in toolbar.windows(2) {
            assert!(pair[0].end <= pair[1].start + 0.5, "{pair:?} at {width}");
        }
        assert!(toolbar.last().unwrap().end <= width as f32 - 13.5);
        toolbar
    };
    let names = |width: u32| {
        let names = toolbar_at(width).into_iter().map(|button| button.name);
        names.filter(|name| !name.is_empty()).collect::<Vec<_>>()
    };
    let shown = reader.global::<ToolbarNames>();
    for language in flectar_mail_ui::languages::UI_LANGUAGES {
        let catalog = if language == "en" { "" } else { language };
        slint::select_bundled_translation(catalog).unwrap();
        for size in [12.0, 16.0] {
            context.set_platform_default_font_size(Some(LogicalLength::new(size)));
            let about = format!("in {language} at {size}");
            shown.set_shown("icons".into());
            let icons = toolbar_at(3000);
            assert_eq!(icons.len(), 11, "{about}");
            assert_eq!(names(3000).len(), 0, "{about}");

            shown.set_shown("all".into());
            let wide = toolbar_at(3000);
            let (all, main) = (names(3000), [1, 4, 8]);
            assert_eq!(all.len(), 7, "{about}");
            let full_words = |toolbar: &[toolbar_buttons::Button]| {
                let words = toolbar.iter().map(|button| button.full_words().to_owned());
                words.collect::<Vec<_>>()
            };
            assert_eq!(full_words(&wide), full_words(&icons), "{about}");
            assert_eq!(wide[8].spoken, wide[8].name, "{about}");

            // Reply, Archive and Delete.
            let main = main.map(|index| wide[index].clone());
            let extra = |buttons: &[toolbar_buttons::Button]| {
                let named = buttons.iter().filter(|button| !button.name.is_empty());
                named
                    .map(|button| button.end - button.start - ICON)
                    .sum::<f32>()
            };
            let main_names = main.clone().map(|button| button.name);
            let least = |extra: f32| (28.0 + 11.0 * (ICON + 6.0) + extra).ceil() as u32;
            let (for_all, for_main) = (least(extra(&wide)), least(extra(&main)));
            assert_eq!(names(for_all), all, "{about}");
            assert_eq!(names(for_all - 2), main_names, "{about}");
            assert_eq!(names(for_main), main_names, "{about}");
            assert_eq!(names(for_main - 2).len(), 0, "{about}");

            shown.set_shown("main".into());
            assert_eq!(names(3000), main_names, "{about}");
            assert_eq!(names(for_main), main_names, "{about}");
            assert_eq!(names(for_main - 2).len(), 0, "{about}");
        }
    }
}
