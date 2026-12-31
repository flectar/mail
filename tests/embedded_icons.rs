//! Our Slint reads only the size of an SVG in the program and parses it as it
//! is drawn (`patches/slint-core/0051`). Each of ours has the size and the
//! picture that parsing it at once gives.

use i_slint_core::graphics::euclid::Size2D;
use i_slint_core::graphics::{
    ImageInner, SharedImageBuffer, embedded_svg_data, load_image_from_embedded_data,
};
use slint::Image;
use std::path::{Path, PathBuf};

fn collect(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(&path, found);
        } else if path.extension().is_some_and(|kind| kind == "svg") {
            found.push(path);
        }
    }
}

fn embedded(data: &'static [u8]) -> Image {
    load_image_from_embedded_data(data.into(), b"svg".as_slice().into())
}

/// Whether it is parsed only as it is drawn.
fn waits(image: &Image) -> bool {
    let inner: &ImageInner = image.into();
    // A `VRc` itself prints only where it points to.
    matches!(inner, ImageInner::Svg(svg) if format!("{:?}", **svg).contains("EmbeddedSVG"))
}

fn drawn(image: &Image, size: Option<(u32, u32)>) -> Vec<u8> {
    let inner: &ImageInner = image.into();
    match inner.render_to_buffer(size.map(|(width, height)| Size2D::new(width, height))) {
        Some(SharedImageBuffer::RGBA8Premultiplied(buffer)) => buffer.as_bytes().to_vec(),
        _ => panic!("an SVG is drawn in this format"),
    }
}

#[test]
fn every_svg_of_the_app() {
    let mut files = Vec::new();
    for folder in ["ui", "resources"] {
        collect(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join(folder),
            &mut files,
        );
    }
    assert!(files.len() > 600, "only {} files", files.len());
    let mut parsed_at_once = Vec::new();
    for path in files {
        let name = path.display();
        let data: &'static [u8] = std::fs::read(&path).unwrap().leak();
        let parsed = Image::load_from_svg_data(data).unwrap();
        let embedded = embedded(data);
        assert_eq!(embedded.size(), parsed.size(), "{name}");
        assert!(drawn(&embedded, None) == drawn(&parsed, None), "{name}");
        let size = Some((40, 40));
        assert!(drawn(&embedded, size) == drawn(&parsed, size), "{name}");
        // Another thread draws the window's icon from this (patches/slint-winit).
        let source = embedded_svg_data(&embedded);
        assert_eq!(source.is_some(), waits(&embedded), "{name}");
        assert!(source.is_none_or(|source| source == data), "{name}");
        if !waits(&embedded) {
            parsed_at_once.push(name.to_string());
        }
    }
    // Pictures for the documentation, which have a style sheet.
    assert!(parsed_at_once.len() < 20, "{parsed_at_once:#?}");
}

/// How an SVG can say its size, and whether that takes parsing it.
#[test]
fn sizes_of_all_kinds() {
    const NAMESPACE: &str = "xmlns=\"http://www.w3.org/2000/svg\"";
    let plain = [
        r#"width="24" height="16" viewBox="0 0 48 32""#,
        r#"width="24.5" height='16.4'"#,
        r#"viewBox="0 -960 960 960""#,
        r#"viewBox="0.5 0.25 23.4 23.5" fill="none""#,
        "width = \"24\"\n  height=\"0.2\"",
    ];
    let others = [
        r#"width="2em" height="16""#,
        r#"width="100%" height="16""#,
        r#"width="0" height="16""#,
        r#"width="24" viewBox="0 0 4 4""#,
        r#"viewBox="0,0,4,5""#,
        r#"viewBox="0 0 4""#,
        r#"viewBox="0 0 4 4" style="width: 9px""#,
        "",
    ];
    let roots = plain.map(|root| (root, true));
    for (root, waiting) in roots.into_iter().chain(others.map(|root| (root, false))) {
        for before in [
            "",
            "<!-- a > b -->\n",
            "<?xml version=\"1.0\"?>\n<!--a--><!--b-->",
        ] {
            let svg =
                format!("{before}<svg {NAMESPACE} {root}><path d=\"M0 0h1v1z\"/></svg>").leak();
            let embedded = embedded(svg.as_bytes());
            let parsed = Image::load_from_svg_data(svg.as_bytes()).unwrap_or_default();
            assert_eq!(embedded.size(), parsed.size(), "{svg}");
            assert_eq!(waits(&embedded), waiting, "{svg}");
        }
    }
    let inside = ["<style>svg { fill: red }</style>", "<text>A</text>"];
    for inside in inside {
        let svg = format!("<svg {NAMESPACE} width=\"3\" height=\"2\">{inside}</svg>").leak();
        assert!(!waits(&embedded(svg.as_bytes())), "{svg}");
    }
    // All of ours name the namespace. The parser also takes one without it.
    let bare = embedded(b"<svg width=\"3\" height=\"2\"/>");
    assert_eq!((bare.size().width, waits(&bare)), (3, false));
    for svg in ["", "<svg", "<html/>"] {
        assert_eq!(embedded(svg.as_bytes()).size().width, 0, "{svg}");
    }
}

/// Nothing is drawn of one that turns out to be broken.
#[test]
fn a_broken_one() {
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="3" height="2"><path></svg>"#;
    assert_eq!(drawn(&embedded(svg.as_bytes()), None), [0; 3 * 2 * 4]);
}
