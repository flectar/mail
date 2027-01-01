//! The recipients and the subject show emoji on a system whose only emoji font has its colors in
//! version 1 of the `COLR` table, which the software renderer doesn't draw (#1388): the
//! interface shows them in the font the app brings.
#![cfg(linux_desktop)]

use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::TextInput;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Rgb8Pixel};
use std::{ops::ControlFlow, path::Path, process::Command, rc::Rc};

#[allow(dead_code)]
#[path = "../src/emoji_font.rs"]
mod emoji_font;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { EmailComposer } from "../ui/components/email-composer.slint";
    import { Typeface } from "../ui/typeface.slint";
    export { MotionSettings } from "../ui/design-system.slint";

    export component FieldsHarness inherits Window {
        preferred-width: 900px;
        preferred-height: 640px;
        // Text the app has no font for would be in the system's.
        default-font-family: Typeface.family;

        EmailComposer {
            width: parent.width;
            height: parent.height;
            background-color: white;
            body-color: black;
            title-color: black;
        }
    }
}

const WIDTH: usize = 900;
const HEIGHT: usize = 640;

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The field called `label`.
fn field(window: &slint::Window, label: &str) -> ItemRc {
    let root = ItemRc::new_root(WindowInner::from_pub(window).component());
    root.visit_descendants(|item| {
        let its_label = item.accessible_string_property(AccessibleStringProperty::Label);
        if item.downcast::<TextInput>().is_some()
            && item.is_visible()
            && its_label.as_deref() == Some(label)
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
    .unwrap_or_else(|| panic!("no field called {label}"))
}

/// The test below sets up the fonts before this process looks for any.
#[test]
#[ignore = "run by the_recipients_and_the_subject_show_emoji"]
fn fields_with_the_fonts_of_the_environment() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let mut fonts = slint::fontique_012::shared_collection();
    emoji_font::use_for_emoji(&mut fonts).unwrap();
    assert!(
        fonts.family_id("Noto Color Emoji").is_some(),
        "the system's emoji font is there"
    );
    let ui = FieldsHarness::new().unwrap();
    ui.window()
        .set_size(slint::PhysicalSize::new(WIDTH as u32, HEIGHT as u32));
    ui.global::<MotionSettings>().set_enabled(false);
    ui.show().unwrap();

    // What the field called `label` looks like with `text` in it.
    let shown = |label: &str, text: &str| {
        let item = field(ui.window(), label);
        let input = item.downcast::<TextInput>().unwrap();
        input.as_pin_ref().text.set(text.into());
        slint::platform::update_timers_and_animations();
        assert_eq!(input.as_pin_ref().text(), text);
        let geometry = item.geometry();
        let place = item.map_to_window(geometry.origin);
        let mut frame = vec![Rgb8Pixel::default(); WIDTH * HEIGHT];
        ui.window().request_redraw();
        assert!(window.draw_if_needed(|renderer| {
            renderer.render(&mut frame, WIDTH);
        }));
        let columns =
            place.x.max(0.0) as usize..((place.x + geometry.width().min(60.0)) as usize).min(WIDTH);
        let rows = place.y.max(0.0) as usize..((place.y + geometry.height()) as usize).min(HEIGHT);
        assert!(columns.len() > 10 && rows.len() > 10, "the field is shown");
        rows.flat_map(|y| &frame[y * WIDTH..][columns.clone()])
            .copied()
            .collect::<Vec<_>>()
    };
    let different = |one: &[Rgb8Pixel], other: &[Rgb8Pixel]| {
        assert_eq!(one.len(), other.len());
        one.iter()
            .zip(other)
            .filter(|(one, other)| one != other)
            .count()
    };
    for label in ["To", "Subject"] {
        let count = different(&shown(label, ""), &shown(label, "W"));
        assert!(count > 40, "{label}: a letter shows in {count} pixels");
        let face = shown(label, "😀");
        // Two emoji that didn't show, or showed as the box of a missing one, would look alike.
        for other in ["❤\u{fe0f}", "\u{e000}"] {
            let count = different(&face, &shown(label, other));
            assert!(count > 40, "{label}: {count} pixels unlike {other:?}");
        }
    }
}

#[test]
fn the_recipients_and_the_subject_show_emoji() {
    let folder = tempfile::tempdir().unwrap();
    let fonts = folder.path().join("fonts");
    std::fs::create_dir(&fonts).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("resources/test-fonts/NotoColorEmoji-COLRv1.ttf"),
        fonts.join("NotoColorEmoji.ttf"),
    )
    .unwrap();
    let config = folder.path().join("fonts.conf");
    std::fs::write(
        &config,
        format!(
            "<?xml version=\"1.0\"?><!DOCTYPE fontconfig SYSTEM \"fonts.dtd\"><fontconfig>\
             <dir>{}</dir><cachedir>{}</cachedir></fontconfig>",
            fonts.display(),
            folder.path().join("cache").display()
        ),
    )
    .unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "fields_with_the_fonts_of_the_environment",
            "--ignored",
            "--nocapture",
        ])
        .env("FONTCONFIG_FILE", &config)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && said.contains("1 passed"),
        "{said}"
    );
}
