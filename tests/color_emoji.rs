//! Emoji in the interface's texts are in color, as in a message, and a character that can be text
//! or an emoji is what the text asks for.
#![cfg(linux_desktop)]

use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Rgb8Pixel};
use std::{path::Path, process::Command, rc::Rc};

#[allow(dead_code)]
#[path = "../src/emoji_font.rs"]
mod emoji_font;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { LabelChip } from "../ui/components/label-chip.slint";
    import { Typeface } from "../ui/typeface.slint";

    export component Names inherits Window {
        in property <string> name;
        in property <bool> chip;
        width: 200px;
        height: 60px;
        background: white;
        default-font-family: Typeface.family;

        Text {
            visible: !root.chip;
            x: 10px;
            y: 10px;
            text: root.name;
            color: black;
            font-size: 24px;
        }
        LabelChip {
            visible: root.chip;
            x: 10px;
            y: 10px;
            name: root.name;
            label-color: black;
            text-color: black;
            chip-border-color: black;
        }
    }
}

const WIDTH: usize = 200;
const HEIGHT: usize = 60;

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The test below names the system's fonts before this process looks for any.
#[test]
#[ignore = "run by emoji_are_in_color"]
fn emoji_with_the_fonts_of_the_environment() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    emoji_font::use_for_emoji().unwrap();
    let ui = Names::new().unwrap();
    ui.window()
        .set_size(slint::PhysicalSize::new(WIDTH as u32, HEIGHT as u32));
    ui.show().unwrap();
    let shown = |name: &str, chip: bool| {
        ui.set_name(name.into());
        ui.set_chip(chip);
        slint::platform::update_timers_and_animations();
        let mut frame = vec![Rgb8Pixel::default(); WIDTH * HEIGHT];
        ui.window().request_redraw();
        assert!(window.draw_if_needed(|renderer| {
            renderer.render(&mut frame, WIDTH);
        }));
        frame
    };
    let colored = |frame: &[Rgb8Pixel]| {
        let colored = |pixel: &&Rgb8Pixel| {
            let sides = [pixel.r, pixel.g, pixel.b];
            sides.iter().max().unwrap() - sides.iter().min().unwrap() > 60
        };
        frame.iter().filter(colored).count()
    };

    assert_eq!(colored(&shown("Cars 1", false)), 0, "a text without emoji");
    for name in ["😀", "Cars 😀", "1\u{fe0f}\u{20e3}"] {
        let count = colored(&shown(name, false));
        assert!(count > 40, "{count} pixels of {name:?} are in color");
    }
    for name in ["😀", "Cars 😀"] {
        let count = colored(&shown(name, true));
        assert!(
            count > 20,
            "{count} pixels of the label {name:?} are in color"
        );
    }
    // The font for text has a glyph for this one as well.
    let text = shown("\u{a9}", false);
    assert!(
        text == shown("\u{a9}\u{fe0e}", false),
        "text that asks to be text"
    );
    assert!(
        text != shown("\u{a9}\u{fe0f}", false),
        "text that asks to be an emoji"
    );
}

#[test]
fn emoji_are_in_color() {
    let folder = tempfile::tempdir().unwrap();
    let config = folder.path().join("fonts.conf");
    let fonts = folder.path().join("fonts");
    std::fs::create_dir(&fonts).unwrap();
    // The outline font stands for one for text with emoji of its own, such as DejaVu Sans.
    let resources = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    for font in [
        "test-fonts/NotoColorEmoji-digits.ttf",
        "fonts/noto-emoji/NotoEmoji[wght].ttf",
    ] {
        let font = resources.join(font);
        std::fs::copy(&font, fonts.join(font.file_name().unwrap())).unwrap();
    }
    std::fs::write(
        &config,
        format!(
            "<?xml version=\"1.0\"?><!DOCTYPE fontconfig SYSTEM \"fonts.dtd\"><fontconfig>\
             <dir>{}</dir><cachedir>{}</cachedir>\
             <alias><family>sans-serif</family><prefer><family>Noto Emoji</family></prefer></alias>\
             <alias><family>system-ui</family><prefer><family>Noto Emoji</family></prefer></alias>\
             <alias><family>emoji</family><prefer><family>Noto Color Emoji</family></prefer></alias>\
             </fontconfig>",
            fonts.display(),
            folder.path().join("cache").display()
        ),
    )
    .unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "emoji_with_the_fonts_of_the_environment",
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
