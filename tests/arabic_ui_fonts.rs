//! Slint's label and text field share the look's font but shape text separately.
use slint::fontique_012::{
    fontique::{Blob, Collection, CollectionOptions, Script},
    set_shared_collection,
};
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Rgb8Pixel};
use std::{rc::Rc, sync::Arc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { Typeface } from "@look/font.slint";

    export component ArabicSample inherits Window {
        width: 256px;
        height: 144px;
        background: white;
        in property <string> sample;
        in property <bool> direct;
        default-font-family: root.direct ? "Noto Sans Arabic" : Typeface.family;
        default-font-size: 36px;
        Text {
            x: 8px;
            y: 0px;
            width: parent.width - 16px;
            height: parent.height / 2;
            color: black;
            text: root.sample;
            horizontal-alignment: left;
            vertical-alignment: center;
        }
        TextInput {
            x: 8px;
            y: parent.height / 2;
            width: parent.width - 16px;
            height: parent.height / 2;
            color: black;
            text: root.sample;
            read-only: true;
            horizontal-alignment: left;
            vertical-alignment: center;
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

#[test]
fn labels_and_fields_fall_back_to_the_arabic_face() {
    const WIDTH: usize = 256;
    const HEIGHT: usize = 144;

    let mut fonts = Collection::new(CollectionOptions {
        shared: true,
        system_fonts: false,
    });
    let bytes = include_bytes!("../resources/test-fonts/NotoSansArabic-joining.ttf");
    let face = fonts.register_fonts(Blob::new(Arc::new(bytes.as_slice())), None)[0].0;
    fonts.set_fallbacks(Script::from_bytes(*b"Arab"), [face].into_iter());
    set_shared_collection(fonts).unwrap();
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = ArabicSample::new().unwrap();
    ui.window()
        .set_size(slint::PhysicalSize::new(WIDTH as u32, HEIGHT as u32));
    ui.show().unwrap();

    // Compare the same face on the same renderer in this run. Counting ink
    // by column distinguishes joined forms even with equal total coverage,
    // without depending on the primary font's baseline.
    let ink = |text: &str, direct: bool| {
        ui.set_sample(text.into());
        ui.set_direct(direct);
        ui.window().request_redraw();
        let mut pixels = vec![Rgb8Pixel::default(); WIDTH * HEIGHT];
        assert!(window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, WIDTH);
        }));
        let (label, field) = pixels.split_at(pixels.len() / 2);
        [label, field].map(|row| {
            let lines = row.as_chunks::<WIDTH>().0;
            std::array::from_fn::<_, WIDTH, _>(|x| {
                lines.iter().filter(|line| line[x].r < 128).count()
            })
        })
    };
    let check = |text: &str| {
        let explicit = ink(text, true);
        assert!(
            explicit
                .iter()
                .all(|row| row.iter().any(|count| *count > 0)),
            "{text}: {explicit:?}"
        );
        assert_eq!(ink(text, false), explicit, "{text}");
        explicit
    };
    check("السَّلَامُ");
    check("١٢");
    for (plain, marked) in [("مم", "م\u{200c}م"), ("مم", "م\u{651}\u{64e}م"), ("لا", "لَا")]
    {
        let before = check(plain);
        let after = check(marked);
        assert_ne!(before[0], after[0], "label: {marked}");
        assert_ne!(before[1], after[1], "field: {marked}");
    }
}
