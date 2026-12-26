use blitz_dom::DocumentConfig;
use blitz_html::HtmlDocument;
use blitz_traits::shell::{ColorScheme, Viewport};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Held(Mutex<Vec<(String, Box<dyn blitz_traits::net::NetHandler>)>>);
impl blitz_traits::net::NetProvider for Held {
    fn fetch(&self, _: usize, r: blitz_traits::net::Request, h: Box<dyn blitz_traits::net::NetHandler>) {
        self.0.lock().unwrap().push((r.url.to_string(), h));
    }
}

#[test]
fn bytes_of_a_tall_image_painted_for_one_window() {
    let limits = blitz_dom::net::ImageDecodeLimits {
        max_source_dimension: 4096,
        max_source_pixels: 8 * 1024 * 1024,
        max_reduced_source_dimension: 16_384,
        max_reduced_source_pixels: 64 * 1024 * 1024,
        max_alloc: 32 * 1024 * 1024,
        target_dimension: 4096,
        target_pixels: 2048 * 2048,
        strip_rows: 1024,
    };
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(1080, 16_384).write_to(&mut png, image::ImageFormat::Png).unwrap();
    let images = Arc::new(Held::default());
    let mut doc = HtmlDocument::from_html(
        "<body style='margin:0'><img src='https://cdn.example/a' style='display:block;width:700px'>",
        DocumentConfig {
            viewport: Some(Viewport::new(700, 800, 1.0, ColorScheme::Light)),
            net_provider: Some(images.clone()),
            image_decode_limits: Some(limits),
            ..Default::default()
        },
    );
    doc.resolve(0.0);
    for (url, h) in images.0.lock().unwrap().drain(..) {
        h.bytes(url, blitz_traits::net::Bytes::copy_from_slice(png.get_ref()));
    }
    doc.resolve(0.0);
    for y in [0.0, 1000.0, 5000.0, 9000.0] {
        doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y });
        let mut scene = anyrender::Scene::default();
        blitz_paint::paint_scene(&mut scene, &mut doc, 1.0, 700, 800, 0, 0);
        let sizes: Vec<_> = scene.commands.iter().filter_map(|c| match c {
            anyrender::recording::RenderCommand::Fill(f) => match &f.brush {
                anyrender::Paint::Image(i) => Some(i.image.data.data().len()),
                _ => None,
            },
            _ => None,
        }).collect();
        println!("MEASURE at {y}: {} bytes in {} images", sizes.iter().sum::<usize>(), sizes.len());
    }
}
