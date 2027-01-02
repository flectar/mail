//! Behavioral coverage for the overlap between upstream layout and our email patches.
use anyrender::render_to_buffer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::{
    DocumentConfig, Node,
    node::{GeneratedText, ListItemLayoutPosition},
};
use blitz_html::HtmlDocument;
use blitz_traits::shell::{ColorScheme, Viewport};
use keyboard_types::NamedKey;
use parley::layout::{Affinity, Cursor};

// Exercise the actual HTML that survives quoting, including the styles
// inlined from the document head before embedding it in a new message.
#[path = "../../../src/email_document.rs"]
#[allow(dead_code)]
mod email_document;

// Exercise the reader's actual keyboard and pointer mapping against the
// pinned Parley and Blitz layout without starting a Slint window.
#[path = "../../../src/renderer/text.rs"]
mod text;
#[path = "../../../src/text_search.rs"]
#[allow(dead_code)]
mod text_search;

fn document(html: &str) -> HtmlDocument {
    let mut doc = HtmlDocument::from_html(
        &format!("<style>body{{margin:0}}td{{padding:0}}</style>{html}"),
        DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            ..Default::default()
        },
    );
    doc.resolve(0.0);
    doc
}

fn node<'a>(doc: &'a HtmlDocument, selector: &str) -> &'a Node {
    doc.get_node(doc.query_selector(selector).unwrap().unwrap())
        .unwrap()
}

#[track_caller]
fn close(actual: f32, expected: f32) {
    assert!((actual - expected).abs() <= 1.0, "{actual} != {expected}");
}

#[test]
fn fixed_columns_keep_upstream_percentage_spacing_and_col_precedence() {
    let doc = document(
        "<table style='table-layout:fixed;width:300px;border-spacing:10px'>
         <col style='width:25%'><col>
         <tr><td id='a' style='width:200px;height:20px'></td><td id='b'></td></tr></table>",
    );
    close(node(&doc, "#a").final_layout().size.width, 67.5);
    close(node(&doc, "#b").final_layout().size.width, 202.5);
}

#[test]
fn fixed_cell_percentages_include_padding_and_leave_auto_tracks_flexible() {
    let doc = document(
        "<table style='table-layout:fixed;width:300px;border-spacing:10px'>
         <tr><td id='a' style='width:25%;padding:0 10px;height:20px'></td>
         <td id='b'></td></tr></table>",
    );
    close(node(&doc, "#a").final_layout().size.width, 87.5);
    close(node(&doc, "#b").final_layout().size.width, 182.5);
}

#[test]
fn table_row_order_and_unconstrained_height_survive_the_local_collector() {
    let doc = document(
        "<table style='height:100px;border-spacing:0'><tfoot><tr><td id='foot' style='height:10px'></td></tr></tfoot>
         <tbody><tr><td id='body'><div style='height:10px'></div></td></tr></tbody>
         <thead><tr><td id='head' style='height:20px'></td></tr></thead></table>",
    );
    let head = node(&doc, "#head").final_layout();
    let body = node(&doc, "#body").final_layout();
    let foot = node(&doc, "#foot").final_layout();
    close(head.location.y, 0.0);
    close(head.size.height, 20.0);
    close(body.location.y, 20.0);
    close(body.size.height, 70.0);
    close(foot.location.y, 90.0);
}

#[test]
fn collapsed_cell_alignment_preserves_authored_style_and_repeated_layout() {
    let mut doc = document(
        "<table style='border-collapse:collapse;width:200px'><tr style='height:100px'>
         <td id='cell' style='vertical-align:bottom;border:4px solid red;padding:5px'>
         <div id='content' style='width:20px;height:20px'></div></td></tr></table>",
    );
    for width in [400, 320, 400] {
        doc.set_viewport(Viewport::new(width, 300, 1.0, ColorScheme::Light));
        doc.resolve(0.0);
        let cell = node(&doc, "#cell");
        let content = node(&doc, "#content");
        close(cell.final_layout().border.bottom, 2.0);
        close(content.final_layout().location.y, 73.0);
        let style = cell.primary_styles().unwrap();
        close(style.get_border().border_bottom_width.0.to_f32_px(), 4.0);
        close(style.clone_padding_top().0.to_length().unwrap().px(), 5.0);
    }
}

#[test]
fn rowgroup_background_and_absolute_children_remain_visible() {
    let mut doc = document(
        "<table style='border-spacing:0;position:relative;width:100px'>
         <tbody style='background:rgb(20,180,40)'><tr><td style='height:60px'>
         <div id='positioned' style='position:absolute;right:0;top:0;width:10px;height:10px;background:red'></div>
         </td></tr></tbody></table>",
    );
    let positioned = node(&doc, "#positioned").final_layout();
    close(positioned.location.x, 90.0);
    close(positioned.location.y, 0.0);
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| {
            blitz_paint::paint_scene(scene, &mut doc, 1.0, 400, 300, 0, 0);
        },
        400,
        300,
    );
    let at = |x: usize, y: usize| &pixels[(y * 400 + x) * 4..(y * 400 + x) * 4 + 4];
    assert_eq!(at(20, 20), &[20, 180, 40, 255]);
    assert_eq!(at(95, 5), &[255, 0, 0, 255]);
    // Re-resolving must not retain any transient table-cell style override.
    doc.resolve(0.0);
}

#[test]
fn language_hints_keep_xml_precedence_and_locale_sensitive_transform() {
    let doc = document(
        "<p id='turkish' lang='tr' style='text-transform:uppercase'>i</p>
         <svg><text id='override' lang='en' xml:lang='tr'>i</text></svg>",
    );
    assert_eq!(
        node(&doc, "#override")
            .primary_styles()
            .unwrap()
            .clone__x_lang()
            .0
            .to_string(),
        "tr"
    );
    let turkish = node(&doc, "#turkish");
    assert_eq!(
        turkish
            .primary_styles()
            .unwrap()
            .clone__x_lang()
            .0
            .to_string(),
        "tr"
    );
    assert_eq!(
        turkish
            .element_data()
            .unwrap()
            .inline_layout_data
            .as_ref()
            .unwrap()
            .text,
        "İ"
    );
}

#[test]
fn positioned_table_part_does_not_become_a_grid_cell() {
    let doc = document(
        "<div style='display:table;position:relative;width:100px;border-spacing:0'>
         <div style='display:table-row'>
         <div id='cell' style='display:table-cell;height:40px'></div>
         <div id='positioned' style='position:absolute;right:0;top:0;width:10px;height:10px'></div>
         </div></div>",
    );
    close(node(&doc, "#cell").final_layout().size.width, 100.0);
    close(node(&doc, "#positioned").final_layout().location.x, 90.0);
}

#[test]
fn rtl_collapsed_edges_keep_individual_colors_and_hidden_precedence() {
    let mut doc = document(
        "<table dir='rtl' style='border-collapse:collapse;width:100px'>
         <tr><td id='first' style='width:50px;height:40px;border:4px solid red'></td>
         <td id='second' style='width:50px;border:4px solid blue;border-right:hidden'></td></tr></table>",
    );
    let first = node(&doc, "#first").final_layout();
    let second = node(&doc, "#second").final_layout();
    assert!(first.location.x > second.location.x);
    // The hidden border wins against the neighboring red border.
    close(first.border.left, 0.0);
    close(second.border.right, 0.0);
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut doc, 1.0, 400, 300, 0, 0),
        400,
        300,
    );
    let colors = pixels.as_chunks::<4>().0;
    assert!(colors.contains(&[255, 0, 0, 255]));
    assert!(colors.contains(&[0, 0, 255, 255]));
}

#[test]
fn scrolled_offscreen_elements_are_not_painted() {
    // The cull box must apply each element's position once. Otherwise blocks far
    // above the viewport still reach the scene after scrolling.
    let blocks = "<div style='height:100px;background:#c00'></div>".repeat(60);
    for scale in [1.0_f32, 2.0] {
        let (width, height) = ((400.0 * scale) as u32, (300.0 * scale) as u32);
        let mut doc = HtmlDocument::from_html(
            &format!("<style>body{{margin:0}}</style>{blocks}"),
            DocumentConfig {
                viewport: Some(Viewport::new(width, height, scale, ColorScheme::Light)),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        // Scroll as the reader does for each tile: the viewport shows the last
        // three blocks.
        doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: 5700.0 });
        let mut scene = anyrender::Scene::default();
        blitz_paint::paint_scene(&mut scene, &mut doc, scale.into(), width, height, 0, 0);
        let fills = scene
            .commands
            .iter()
            .filter(|command| matches!(command, anyrender::recording::RenderCommand::Fill(_)))
            .count();
        assert!(fills <= 6, "scale {scale}: {fills} fills");
    }
}

fn solid_fills(scene: &anyrender::Scene) -> Vec<[u8; 3]> {
    scene
        .commands
        .iter()
        .filter_map(|command| match command {
            anyrender::recording::RenderCommand::Fill(fill) => match &fill.brush {
                anyrender::Paint::Solid(color) => {
                    let color = color.to_rgba8();
                    Some([color.r, color.g, color.b])
                }
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[test]
fn inline_backgrounds_stop_at_the_enclosing_block() {
    // Text beside a block child is wrapped in an anonymous inline root, but its
    // runs keep their DOM parents. The walk must stop at the first block instead
    // of painting that block's background again behind the text, while every
    // enclosing inline background still paints, outermost first.
    let mut doc = document(
        "<div style='background:rgb(1,2,3)'>Hello <b>world</b>
         <a style='background:rgb(4,5,6)'><span style='background:rgba(7,8,9,0.5)'>Go</span></a>
         <p>Block child</p></div>",
    );
    let mut scene = anyrender::Scene::default();
    blitz_paint::paint_scene(&mut scene, &mut doc, 1.0, 400, 300, 0, 0);
    let fills = solid_fills(&scene);
    let count = |rgb: [u8; 3]| fills.iter().filter(|fill| **fill == rgb).count();
    assert_eq!(count([1, 2, 3]), 1, "{fills:?}");
    let link: Vec<_> = fills
        .iter()
        .filter(|fill| [[4, 5, 6], [7, 8, 9]].contains(*fill))
        .collect();
    assert_eq!(link, [&[4, 5, 6], &[7, 8, 9]], "{fills:?}");
}

#[test]
fn float_slots_never_exceed_the_line_breaker_width() {
    // DioxusLabs/blitz#1443: f32 rounding with huge insets can make a float's
    // line slot wider than the layout, which trips Parley's line-breaker assert.
    let doc = document(
        "<div><div style='width:1000px;float:right'></div>
         <h2 style='padding:0 2147483652%;max-height:0'>x</h2></div>",
    );
    assert!(node(&doc, "h2").final_layout().size.width.is_finite());
}

fn decode_limits() -> blitz_dom::net::ImageDecodeLimits {
    blitz_dom::net::ImageDecodeLimits {
        max_source_dimension: 4096,
        max_source_pixels: 8 * 1024 * 1024,
        max_reduced_source_dimension: 16_384,
        max_reduced_source_pixels: 64 * 1024 * 1024,
        max_alloc: 32 * 1024 * 1024,
        target_dimension: 4096,
        target_pixels: 2048 * 2048,
        strip_rows: 1024,
    }
}

fn encoded(format: image::ImageFormat, image: image::DynamicImage) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, format).unwrap();
    bytes.into_inner()
}

#[test]
fn large_jpegs_keep_the_target_resolution() {
    // Halving this JPEG would leave 1250 px. It fits the allocation limit at
    // full size, so it is decoded whole and reduced to exactly the target.
    let jpeg = encoded(
        image::ImageFormat::Jpeg,
        image::DynamicImage::new_rgb8(2500, 100),
    );
    let limits = blitz_dom::net::ImageDecodeLimits {
        target_dimension: 2048,
        ..decode_limits()
    };
    let decoded = limits.decode(&jpeg).unwrap();
    assert_eq!((decoded.width, decoded.height), (2500, 100));
    assert_eq!(decoded.pixel_width, 2048);
}

#[test]
fn large_progressive_jpegs_are_refused() {
    // Progressive scans keep full-resolution coefficients at any output scale,
    // so they get the generic pixel limit. Only the frame header matters here.
    let mut jpeg = encoded(
        image::ImageFormat::Jpeg,
        image::DynamicImage::new_rgb8(16, 16),
    );
    let sof = jpeg
        .windows(2)
        .position(|marker| marker == [0xFF, 0xC0])
        .unwrap();
    jpeg[sof + 1] = 0xC2;
    jpeg[sof + 5..sof + 7].copy_from_slice(&3000u16.to_be_bytes());
    jpeg[sof + 7..sof + 9].copy_from_slice(&4000u16.to_be_bytes());
    let error = decode_limits().decode(&jpeg).unwrap_err();
    assert!(error.contains("Progressive"), "{error}");
}

#[test]
fn unscaled_jpegs_must_fit_the_allocation_limit() {
    let jpeg = encoded(
        image::ImageFormat::Jpeg,
        image::DynamicImage::new_rgb8(64, 64),
    );
    let limits = blitz_dom::net::ImageDecodeLimits {
        max_alloc: 1024,
        ..decode_limits()
    };
    assert!(limits.decode(&jpeg).is_err());
}

#[test]
fn translucent_images_shrink_without_dark_fringes() {
    // Columns alternate between transparent black and opaque white. Averaging
    // premultiplied colour keeps the visible half white.
    let pixels = image::RgbaImage::from_fn(4096, 2, |x, _| {
        if x % 2 == 0 {
            image::Rgba([0, 0, 0, 0])
        } else {
            image::Rgba([255, 255, 255, 255])
        }
    });
    let png = encoded(
        image::ImageFormat::Png,
        image::DynamicImage::ImageRgba8(pixels),
    );
    let limits = blitz_dom::net::ImageDecodeLimits {
        target_dimension: 2048,
        ..decode_limits()
    };
    let decoded = limits.decode(&png).unwrap();
    assert_eq!(decoded.pixel_width, 2048);
    let first = &decoded.strips[0].data.data()[..4];
    assert!(
        first[0] > 250 && (100..156).contains(&first[3]),
        "{first:?}"
    );
}

/// Holds image requests until the test delivers them, so a test decides
/// whether pixels arrive before or after the first layout.
#[derive(Default)]
struct HeldImages(std::sync::Mutex<Vec<(String, Box<dyn blitz_traits::net::NetHandler>)>>);

impl blitz_traits::net::NetProvider for HeldImages {
    fn fetch(
        &self,
        _doc_id: usize,
        request: blitz_traits::net::Request,
        handler: Box<dyn blitz_traits::net::NetHandler>,
    ) {
        self.0
            .lock()
            .unwrap()
            .push((request.url.to_string(), handler));
    }
}

fn image_size_after_load(html: &str, image: &[u8], deliver_before_layout: bool) -> (f32, f32) {
    let images = std::sync::Arc::new(HeldImages::default());
    let mut doc = HtmlDocument::from_html(
        &format!("<style>body{{margin:0}} img{{max-width:100%}}</style>{html}"),
        DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            net_provider: Some(images.clone()),
            ..Default::default()
        },
    );
    if !deliver_before_layout {
        doc.resolve(0.0);
    }
    for (url, handler) in images.0.lock().unwrap().drain(..) {
        handler.bytes(url, blitz_traits::net::Bytes::copy_from_slice(image));
    }
    doc.resolve(0.0);
    let size = node(&doc, "img").final_layout().size;
    (size.width, size.height)
}

#[test]
fn image_layout_does_not_depend_on_load_timing() {
    // Clamped by max-width, this image's height follows its natural aspect
    // ratio. As a flex item, its automatic minimum width does too.
    let cases = [
        (
            "<div style='width:300px'><img src='https://example.com/a.png' width=600 height=300></div>",
            image::DynamicImage::new_rgb8(600, 200),
        ),
        (
            "<div style='display:flex;width:200px'>
             <img src='https://example.com/a.png' style='width:300px;height:100px;max-width:none'></div>",
            image::DynamicImage::new_rgb8(400, 100),
        ),
    ];
    for (html, image) in cases {
        let png = encoded(image::ImageFormat::Png, image);
        assert_eq!(
            image_size_after_load(html, &png, false),
            image_size_after_load(html, &png, true),
            "{html}"
        );
    }
}

/// The first and last pixel rows that contain `color` in a 400px-wide render.
fn rows_with(pixels: &[u8], color: [u8; 4]) -> Option<(usize, usize)> {
    let rows: Vec<usize> = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, pixel)| **pixel == color)
        .map(|(index, _)| index / 400)
        .collect();
    Some((*rows.first()?, *rows.last()?))
}

#[test]
fn middle_aligned_cells_move_text_and_floats_once() {
    // The 20px line and the float are the cell's contents. In a 100px row
    // they start 40px down, painted where they were laid out.
    let mut doc = document(
        "<table style='border-spacing:0;font:16px/20px sans-serif'><tr>
         <td style='height:100px;width:50px'></td>
         <td style='vertical-align:middle'><span style='float:left;width:10px;height:10px;background:#00f'></span><span style='background:#f00'>x</span></td>
         </tr></table>",
    );
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut doc, 1.0, 400, 300, 0, 0),
        400,
        300,
    );
    let (text_top, text_bottom) = rows_with(&pixels, [255, 0, 0, 255]).unwrap();
    let (float_top, _) = rows_with(&pixels, [0, 0, 255, 255]).unwrap();
    assert!(
        (text_top + text_bottom).abs_diff(100) <= 4,
        "text rows {text_top}..{text_bottom}"
    );
    assert!(float_top.abs_diff(40) <= 1, "float top {float_top}");
}

#[test]
fn fluid_tables_narrow_columns_with_authored_widths() {
    // Two `width=300` columns in a 400px-wide `width=100%` table: as in
    // browsers, the authored widths are preferred, not minimums, so the
    // columns share the table instead of overflowing it. Each column moves
    // from its min-content width (40px, 100px) toward 300px by the same
    // fraction, (400 - 140) / (600 - 140) (CSS Tables 3 §3.9.3).
    let doc = document(
        "<table id='t' width='100%' style='border-spacing:0'><tr>
         <td id='a' width='300'><span style='display:inline-block;width:40px'></span></td>
         <td id='b' width='300'><span style='display:inline-block;width:100px'></span></td></tr></table>",
    );
    close(node(&doc, "#t").final_layout().size.width, 400.0);
    close(node(&doc, "#a").final_layout().size.width, 187.0);
    close(node(&doc, "#b").final_layout().size.width, 213.0);
}

#[test]
fn authored_columns_shrink_before_auto_columns_overflow() {
    // A `width=296` column next to an auto column in a 300px container: the
    // auto column keeps its 45px min-content width and the authored column
    // takes the rest, instead of the table growing to 341px.
    let doc = document(
        "<div style='width:300px'><table id='t' style='border-spacing:0'><tr>
         <td id='a' width='296'><span style='display:inline-block;width:30px'></span></td>
         <td id='b'><span style='display:inline-block;width:45px'></span> <span style='display:inline-block;width:45px'></span></td>
         </tr></table></div>",
    );
    close(node(&doc, "#t").final_layout().size.width, 300.0);
    close(node(&doc, "#a").final_layout().size.width, 255.0);
    close(node(&doc, "#b").final_layout().size.width, 45.0);
}

#[test]
fn fixed_tables_grow_to_hold_their_columns() {
    // Google Sheets pastes fixed tables with `width:0px` and `<col>` widths.
    // The table is as wide as its columns (CSS 2.1 §17.5.2.1), so it encloses
    // its cells and centres by its real width.
    let doc = document(
        "<table id='t' align='center' style='table-layout:fixed;width:0px;border-spacing:0'>
         <colgroup><col width='100'><col width='120'></colgroup>
         <tr><td id='a'>a</td><td id='b'>b</td></tr></table>",
    );
    let table = node(&doc, "#t").final_layout();
    close(table.size.width, 220.0);
    close(table.location.x, 90.0);
    close(node(&doc, "#b").final_layout().location.x, 100.0);
}

#[test]
fn collapsed_borders_follow_later_colour_changes() {
    // The reader lays a message out, then adds its appearance overrides as a
    // user-agent sheet. Colour changes only repaint, so collapsed borders must
    // read the winning box's colour when they paint, `currentcolor` included.
    let mut doc = document(
        "<table style='border-collapse:collapse'><tr>
         <td style='width:50px;height:40px;border:4px solid red'></td>
         <td style='width:50px;border:4px solid;color:red'></td></tr></table>",
    );
    let pixels = |doc: &mut HtmlDocument| {
        render_to_buffer::<VelloCpuImageRenderer, _>(
            |scene| blitz_paint::paint_scene(scene, doc, 1.0, 400, 300, 0, 0),
            400,
            300,
        )
    };
    assert!(rows_with(&pixels(&mut doc), [255, 0, 0, 255]).is_some());
    doc.add_user_agent_stylesheet(blitz_dom::UserAgentStylesheet::parse(
        "td { border-color: rgb(0, 0, 255) !important; color: rgb(0, 0, 255) !important }",
    ));
    doc.resolve(0.0);
    let pixels = pixels(&mut doc);
    assert!(rows_with(&pixels, [255, 0, 0, 255]).is_none());
    assert!(rows_with(&pixels, [0, 0, 255, 255]).is_some());
}

#[test]
fn collapsed_tables_relayout_after_border_changes() {
    // A later style change widens a row's border to 30px. The table resolves
    // its edges again, and the unchanged cell above gets the new 15px half.
    let mut doc = document(
        "<table style='border-collapse:collapse'>
         <tr><td id='above' style='border:10px solid green'>a</td></tr>
         <tr class='target'><td id='middle' style='border:10px solid green'>b</td></tr></table>",
    );
    let before = node(&doc, "#above").final_layout().size.height;
    doc.add_user_agent_stylesheet(blitz_dom::UserAgentStylesheet::parse(
        ".target { border: 30px solid green !important }",
    ));
    doc.resolve(0.0);
    close(node(&doc, "#middle").final_layout().border.top, 15.0);
    close(
        node(&doc, "#above").final_layout().size.height,
        before + 10.0,
    );
}

#[test]
fn bgcolor_maps_only_on_body_and_table_elements() {
    // Like browsers and the HTML Standard, `bgcolor` on a div is ignored.
    let mut doc = document(
        "<div bgcolor='#ff0000' style='height:20px'></div>
         <table><tr><td bgcolor='#0000ff' style='width:20px;height:20px'></td></tr></table>",
    );
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut doc, 1.0, 400, 300, 0, 0),
        400,
        300,
    );
    assert!(rows_with(&pixels, [255, 0, 0, 255]).is_none());
    assert!(rows_with(&pixels, [0, 0, 255, 255]).is_some());
}

#[test]
fn only_the_first_header_and_footer_groups_move() {
    // CSS 2.1 §17.2: later header and footer groups stay in document order.
    let doc = document(
        "<table style='border-spacing:0'>
         <tbody><tr><td id='b1' style='height:10px'></td></tr></tbody>
         <thead><tr><td id='h1' style='height:10px'></td></tr></thead>
         <thead><tr><td id='h2' style='height:10px'></td></tr></thead>
         <tfoot><tr><td id='f1' style='height:10px'></td></tr></tfoot>
         <tfoot><tr><td id='f2' style='height:10px'></td></tr></tfoot></table>",
    );
    let order: Vec<f32> = ["#h1", "#b1", "#h2", "#f2", "#f1"]
        .iter()
        .map(|id| node(&doc, id).final_layout().location.y)
        .collect();
    assert!(order.is_sorted_by(|a, b| a < b), "{order:?}");
}

#[test]
fn empty_collapsed_tables_have_no_border() {
    let doc = document(
        "<table id='t' style='border-collapse:collapse;border:10px solid'><tbody></tbody></table>",
    );
    let size = node(&doc, "#t").final_layout().size;
    close(size.width, 0.0);
    close(size.height, 0.0);
}

#[test]
fn collapsed_border_lines_land_on_whole_pixels() {
    // Six equal columns share 399px, which puts grid lines at fractional
    // positions. The 1px borders must sit on the cells' rounded edges instead
    // of smearing across two pixels.
    let cells = "<td style='height:20px;border:1px solid #000'></td>".repeat(6);
    let mut doc = document(&format!(
        "<table style='width:400px;border-collapse:collapse'><tr>{cells}</tr></table>"
    ));
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut doc, 1.0, 400, 300, 0, 0),
        400,
        300,
    );
    // Row 10 crosses every vertical line and no horizontal one. A smeared
    // line shows as partly transparent pixels on the transparent canvas.
    let row = &pixels.as_chunks::<4>().0[10 * 400..11 * 400];
    let partial = row
        .iter()
        .filter(|pixel| (1..255).contains(&pixel[3]))
        .count();
    let solid = row.iter().filter(|pixel| pixel[3] == 255).count();
    assert_eq!((partial, solid), (0, 7));
}

/// The scale a message is loaded at and the one it is drawn at. It is loaded at
/// that of the screen, or of the zoom the last one was left at, and zoomed or
/// moved to another screen after that.
const SCALES: [(f32, f32); 17] = [
    (1.0, 1.0),
    (1.25, 1.25),
    (1.5, 1.5),
    (1.54, 1.54),
    (1.6, 1.6),
    (1.75, 1.75),
    (2.0, 2.0),
    (1.0, 0.5),
    (1.0, 0.77),
    (1.0, 0.9),
    (1.0, 1.25),
    (1.0, 1.5),
    (1.035, 2.595),
    (1.0416666, 2.592),
    (1.75, 0.875),
    (2.0, 1.0),
    (2.0, 1.54),
];

/// A border of `css` pixels as computed at the scale `loaded`, in device pixels
/// there.
fn computed_border(css: f32, loaded: f32) -> f32 {
    (css * loaded + 0.001).floor().max(1.0)
}

/// What `css` pixels of a border take at `scale`.
fn drawn_border(css: f32, scale: f32) -> usize {
    match css > 0.0 {
        true => (css * scale + 0.002).round().max(1.0) as usize,
        false => 0,
    }
}

/// A document of 80 by 60 CSS pixels, loaded at one scale and drawn on white at
/// another, as opaque rows of pixels.
fn drawn_at(html: &str, (loaded, scale): (f32, f32)) -> Vec<Vec<[u8; 3]>> {
    let [width, height] = [80.0, 60.0].map(|side: f32| (side * scale).ceil() as u32);
    let mut doc = HtmlDocument::from_html(
        &format!("<style>html{{background:#fff}}body{{margin:0}}td{{padding:0}}</style>{html}"),
        DocumentConfig {
            viewport: Some(Viewport::new(width, height, loaded, ColorScheme::Light)),
            ..Default::default()
        },
    );
    doc.resolve(0.0);
    if scale != loaded {
        doc.set_viewport(Viewport::new(width, height, scale, ColorScheme::Light));
        doc.resolve(0.0);
    }
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut doc, scale.into(), width, height, 0, 0),
        width,
        height,
    );
    pixels.as_chunks::<4>().0[..]
        .chunks(width as usize)
        .map(|row| row.iter().map(|p| [p[0], p[1], p[2]]).collect())
        .collect()
}

/// The colours along a line of pixels, with the length of each run.
fn runs(line: impl IntoIterator<Item = [u8; 3]>) -> Vec<([u8; 3], usize)> {
    let mut runs: Vec<([u8; 3], usize)> = Vec::new();
    for color in line {
        match runs.last_mut() {
            Some((last, length)) if *last == color => *length += 1,
            _ => runs.push((color, 1)),
        }
    }
    runs
}

#[test]
fn thin_borders_keep_all_four_edges_at_every_scale() {
    // A computed border width is a whole number of device pixels and never
    // less than one (css-values-4, "snap a length as a border width"). The
    // child fills the box inside the border, so it covers an edge that takes
    // no room. Colours in between would show an edge smeared over two pixels.
    const WHITE: [u8; 3] = [255; 3];
    const LINE: [u8; 3] = [0, 0, 255];
    const FILL: [u8; 3] = [255, 255, 0];
    let mut wrong = Vec::new();
    for (loaded, scale) in SCALES {
        for step in 0..24 {
            let place = 10.0 + step as f32 / 8.0;
            for (css, border) in [("1px", 1.0_f32), ("2px", 2.0), ("0.5px", 0.5)] {
                let image = drawn_at(
                    &format!(
                        "<div style='position:absolute;left:{place}px;top:{place}px;width:60px;
                         height:28px;border:{css} solid #00f'>
                         <div style='height:100%;background:#ff0'></div></div>"
                    ),
                    (loaded, scale),
                );
                // The computed width is kept in 1/60ths of a CSS pixel.
                let kept = (computed_border(border, loaded) / loaded * 60.0 + 0.001).floor();
                let device = drawn_border(kept / 60.0, scale);
                let middle = ((place + 15.0) * scale) as usize;
                for (name, line) in [
                    ("across", runs(image[middle].iter().copied())),
                    ("down", runs(image.iter().map(|row| row[middle]))),
                ] {
                    let colors: Vec<_> = line.iter().map(|run| run.0).collect();
                    if colors != [WHITE, LINE, FILL, LINE, WHITE]
                        || (line[1].1, line[3].1) != (device, device)
                    {
                        wrong.push(format!(
                            "{css} at {place}, {loaded} to {scale}, {name}: {line:?}"
                        ));
                    }
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn collapsed_lines_touch_their_cells_at_every_scale() {
    // The lines of a `border-collapse: collapse` table are drawn by the table,
    // its cells' backgrounds and content by the cells. Neither a gap nor a
    // smeared line may show between them, on either side of a cell, and an odd
    // width is split unevenly between two cells. Content that is painted over
    // the lines would cut into one that reached over the room for text.
    const WHITE: [u8; 3] = [255; 3];
    const LINE: [u8; 3] = [0, 0, 255];
    const FILL: [u8; 3] = [255, 255, 0];
    let mut wrong = Vec::new();
    for (loaded, scale) in SCALES {
        for step in 0..24 {
            let place = 10.0 + step as f32 / 8.0;
            for (border, frame) in [
                (1.0_f32, 0),
                (2.0, 0),
                (3.0, 0),
                (6.0, 0),
                (1.0, 1),
                (2.0, 1),
            ] {
                for (background, content) in [
                    ("#ff0", ""),
                    ("#f00", "background:#ff0"),
                    ("#f00", "background:#ff0;position:relative;z-index:1"),
                ] {
                    let cell = format!(
                        "<td style='background:{background};border:{border}px solid #00f'>
                     <div style='width:20.3px;height:12.3px;{content}'></div></td>"
                    );
                    // Inside a frame the table starts where the frame's border ends.
                    let image = drawn_at(
                        &format!(
                            "<div style='position:absolute;left:{place}px;top:{place}px;
                         border:{frame}px solid #fff'><table style='border-collapse:collapse'>
                         <tr>{cell}{cell}</tr><tr>{cell}{cell}</tr></table></div>"
                        ),
                        (loaded, scale),
                    );
                    let computed = computed_border(border, loaded);
                    let device = drawn_border((computed / 2.0).floor() / loaded, scale)
                        + drawn_border((computed / 2.0).ceil() / loaded, scale);
                    let middle = ((place + 9.0) * scale) as usize;
                    for (name, line) in [
                        ("across", runs(image[middle].iter().copied())),
                        ("down", runs(image.iter().map(|row| row[middle]))),
                    ] {
                        let colors: Vec<_> = line.iter().map(|run| run.0).collect();
                        if colors != [WHITE, LINE, FILL, LINE, FILL, LINE, WHITE]
                            || [line[1].1, line[3].1, line[5].1] != [device; 3]
                        {
                            wrong.push(format!(
                            "{border}px in {frame}px at {place}, {loaded} to {scale}, {name}, {content}: {line:?}"
                        ));
                        }
                    }
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn floats_shrink_within_their_margins() {
    // CSS 2.1 §10.3.5: a shrink-to-fit float gets the containing block's
    // width less its own margins, so its margin box stays inside the block.
    let doc = document(
        "<div style='width:300px'>Text <span id='f' style='float:left;margin-left:40px'>
         A long floated paragraph whose text is wide enough to wrap inside the block.</span></div>",
    );
    let float = node(&doc, "#f").final_layout();
    close(float.location.x, 40.0);
    close(float.size.width, 260.0);
}

#[test]
fn shrink_to_fit_boxes_make_room_for_their_floats() {
    // DioxusLabs/blitz#980: an outer float sized to fit its contents must
    // include its inner float, not just the short text beside it.
    let doc = document(
        "<div id='outer' style='float:left'>Hi <span style='float:left;width:150px;height:10px'></span></div>",
    );
    assert!(node(&doc, "#outer").final_layout().size.width >= 150.0);
}

#[test]
fn vertical_margin_percentages_of_floats_use_the_width() {
    // CSS 2.1 §8.3: `margin-top: 10%` of a float beside text in a 400px-wide
    // block is 40px, even though the block's height is auto.
    let doc = document(
        "<div style='width:400px'>Text <span id='f' style='float:left;margin-top:10%;width:50px;height:50px'></span></div>",
    );
    close(node(&doc, "#f").final_layout().location.y, 40.0);
}

#[test]
fn tiles_keep_ink_that_overflows_from_the_tile_above() {
    // The reader paints in tiles. A box ending 2px above this tile has a
    // shadow reaching 10px into it, which must not be culled with the box.
    let mut doc = document(
        "<div style='height:500px'></div>
         <div style='height:10px;box-shadow:0 12px 0 rgb(255,0,0)'></div>
         <div style='height:300px'></div>",
    );
    doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: 512.0 });
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut doc, 1.0, 400, 300, 0, 0),
        400,
        300,
    );
    assert_eq!(rows_with(&pixels, [255, 0, 0, 255]), Some((0, 9)));
}

#[test]
fn only_boxes_that_overflow_applies_to_clip() {
    // Rows and inline elements have no box of their own to clip to, so a link
    // inside them must not be clipped away (css-overflow-3 §3.1).
    let doc = document(
        "<table><tr id='row' style='overflow:hidden'><td id='cell' style='overflow:hidden'>
         <span id='inline' style='overflow:hidden'><a href='https://example.com/'>Offer</a></span></td></tr></table>",
    );
    assert!(!node(&doc, "#row").clips_content());
    assert!(!node(&doc, "#inline").clips_content());
    assert!(node(&doc, "#cell").clips_content());
}

#[test]
fn column_min_widths_floor_columns() {
    // A `<col>` min-width floors its column, with or without cells in it,
    // while a percentage column past the last cell adds nothing.
    let doc = document(
        "<table id='t' style='border-spacing:0'><col style='min-width:100px'><col style='min-width:50px'>
         <col style='width:50%'><tr><td id='a'>x</td></tr></table>",
    );
    close(node(&doc, "#a").final_layout().size.width, 100.0);
    close(node(&doc, "#t").final_layout().size.width, 150.0);
}

#[test]
fn cell_children_resolve_percent_heights_against_the_cell_height() {
    // The first cell is 50px tall but stretched to its 100px row; its child's
    // 200% height resolves against the cell's own 50px.
    let doc = document(
        "<table style='border-spacing:0'><tr><td style='height:50px'><div id='c' style='height:200%'></div></td>
         <td><div style='height:100px'></div></td></tr></table>",
    );
    close(node(&doc, "#c").final_layout().size.height, 100.0);
}

#[test]
fn length_columns_absorb_excess_width_without_auto_columns() {
    // CSS Tables 3 §3.9.3: with no auto columns, a definite-width table gives
    // its excess width to the length columns, so the cells fill the table.
    let doc = document(
        "<table id='t' style='width:300px;border-spacing:0'><tr><td id='a' style='width:20px'></td>
         <td id='b' style='width:40px'></td><td id='c' style='width:10%'></td></tr></table>",
    );
    let cells: f32 = ["#a", "#b", "#c"]
        .iter()
        .map(|id| node(&doc, id).final_layout().size.width)
        .sum();
    close(cells, 300.0);
    close(node(&doc, "#c").final_layout().size.width, 30.0);
}

#[test]
fn rowspans_end_with_their_row_group() {
    // HTML's "ending a row group": the rowspan stops at the end of its tbody,
    // so the next tbody's first cell starts in the first column.
    let doc = document(
        "<table style='border-spacing:0'><tbody><tr><td rowspan='3'>A</td><td>B</td></tr></tbody>
         <tbody><tr><td id='c'>C</td><td>D</td></tr></tbody></table>",
    );
    close(node(&doc, "#c").final_layout().location.x, 0.0);
}

#[test]
fn nested_tables_that_wrap_long_words_keep_their_row_height() {
    // The inner table only fits its 200px cell by wrapping the long word. The
    // outer row must be measured with that wrapping, or the inner table paints
    // over the next row.
    let mut doc = HtmlDocument::from_html(
        "<style>body{margin:0} html,body{overflow-wrap:break-word} table{max-width:100%}</style>
         <div style='width:200px'><table style='border-spacing:0'><tr><td id='outer'>
         <table style='border-spacing:0'><tr><td>Supercalifragilisticexpialidocious_and_more_text</td><td>x</td></tr></table>
         </td></tr><tr><td id='next'>Next row</td></tr></table></div>",
        DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            ..Default::default()
        },
    );
    doc.resolve(0.0);
    let outer = node(&doc, "#outer").final_layout();
    let inner = node(&doc, "#outer table").final_layout();
    assert!(
        inner.location.y + inner.size.height <= outer.size.height + 0.5,
        "inner table {:?} overflows its cell {:?}",
        inner.size,
        outer.size
    );
}

#[test]
fn wider_collapsed_edges_own_their_joints() {
    // A 3px header rule outranks the 1px cell borders meeting it, so the cells'
    // vertical lines stop at the rule instead of notching it.
    let mut doc = document(
        "<table style='border-collapse:collapse'>
         <tr><th style='width:60px;height:20px;border:1px solid rgb(0,0,255);border-bottom:3px solid rgb(255,0,0)'></th>
         <th style='width:60px;border:1px solid rgb(0,0,255);border-bottom:3px solid rgb(255,0,0)'></th></tr>
         <tr><td style='height:20px;border:1px solid rgb(0,0,255)'></td><td style='border:1px solid rgb(0,0,255)'></td></tr></table>",
    );
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut doc, 1.0, 400, 300, 0, 0),
        400,
        300,
    );
    let (top, bottom) = rows_with(&pixels, [255, 0, 0, 255]).unwrap();
    let rows = pixels.as_chunks::<4>().0;
    for y in top..=bottom {
        let row = &rows[y * 400..(y + 1) * 400];
        assert!(
            !row.contains(&[0, 0, 255, 255]),
            "blue notch in rule row {y}"
        );
    }
}

#[test]
fn table_align_maps_only_html_values() {
    // HTML maps table `align` left, right and center; `middle` is not one of them.
    let doc = document(
        "<div style='width:400px'><table id='m' align='middle' style='width:100px'><tr><td></td></tr></table>
         <table id='c' align='center' style='width:100px'><tr><td></td></tr></table></div>",
    );
    close(node(&doc, "#m").final_layout().location.x, 0.0);
    close(node(&doc, "#c").final_layout().location.x, 150.0);
}

#[test]
fn a_stale_line_cache_does_not_break_painting() {
    // Callers must clear the cache after a relayout. If one does not, painting
    // must still not index past the lines a relayout added.
    let text = "word ".repeat(200);
    let mut doc = document(&format!("<p id='p' style='width:380px'>{text}</p>"));
    let cache = blitz_paint::PaintCache::default();
    let mut scene = anyrender::Scene::default();
    blitz_paint::paint_scene_cached(&mut scene, &mut doc, 1.0, 400, 300, 0, 0, &cache);
    doc.add_user_agent_stylesheet(blitz_dom::UserAgentStylesheet::parse(
        "p { width: 100px !important }",
    ));
    doc.resolve(0.0);
    let mut scene = anyrender::Scene::default();
    blitz_paint::paint_scene_cached(&mut scene, &mut doc, 1.0, 400, 300, 0, 0, &cache);
}

/// First-line text range relative to the block, as measured in Chromium.
/// A physical text-align can put an RTL paragraph on the left and vice versa.
fn assert_first_line_edge(doc: &HtmlDocument, selector: &str, right: bool) {
    let block = node(doc, selector);
    let text = block
        .element_data()
        .unwrap()
        .inline_layout_data
        .as_ref()
        .unwrap();
    let line = text.layout.lines().next().unwrap();
    let metrics = line.metrics();
    let gap = if right {
        block.final_layout().size.width - metrics.offset - metrics.advance
    } else {
        metrics.offset
    };
    assert!(
        gap.abs() <= 1.0,
        "{selector} is {gap}px from the expected edge"
    );
}

#[test]
fn nested_reply_rules_and_text_keep_their_own_direction() {
    fn reply(original: &str) -> String {
        let body = email_document::quoted_body(original);
        let mut html = String::new();
        email_document::open_quote(&mut html, body.rtl);
        html.push_str(&body.html);
        html.push_str("</blockquote>");
        html
    }

    let earlier = reply("<html dir=ltr><body><div id=early>Friday at 10:30?</div></body></html>");
    let recent = reply(&format!(
        "<style>body{{direction:rtl}}</style><body><div id=recent>نعم، شكراً</div>{earlier}</body>"
    ));
    let doc = document(&format!(
        "<div id=reply dir=rtl>תודה</div><div id=by dir=auto>Maya wrote:</div>{recent}"
    ));
    for (selector, rtl) in [
        ("#reply", true),
        ("#by", false),
        ("#recent", true),
        ("#early", false),
    ] {
        assert_first_line_edge(&doc, selector, rtl);
    }
    let outer = node(&doc, "blockquote").final_layout();
    let inner = node(&doc, "blockquote blockquote").final_layout();
    close(outer.border.right, 1.0);
    close(inner.border.left, 1.0);
    assert_eq!(outer.border.left, 0.0);
    assert_eq!(inner.border.right, 0.0);
    assert!(outer.padding.right > 0.0 && outer.padding.left == 0.0);
    assert!(inner.padding.left > 0.0 && inner.padding.right == 0.0);
    assert!(outer.margin.right > 0.0 && outer.margin.left == 0.0);
    assert!(inner.margin.left > 0.0 && inner.margin.right == 0.0);
}

#[test]
fn html_direction_and_alignment_match_the_browser() {
    let doc = document(
        "<div id=unmarked>١٢ — مرحباً يا سارة</div>
         <div id=rtl dir=rtl>١٢ — مرحباً يا سارة</div>
         <div id=auto dir=auto>١٢ — مرحباً يا سارة</div>
         <div id=plain style='unicode-bidi:plaintext'>١٢ — مرحباً يا سارة</div>
         <section dir=rtl>
           <div id=inherited>See you at 12:30</div>
           <div id=ltr dir=ltr>See you at 12:30</div>
           <div id=english dir=auto>See you at 12:30</div>
           <div id=neutral dir=auto>123!</div>
         </section>
         <div id=name dir=auto><bdi>Ada</bdi> مرحباً</div>
         <div id=span dir=auto><span dir=ltr>Ada</span> مرحباً</div>
         <div id=url dir=auto>https://team.example/a?b=1 مرحباً</div>
         <div id=start dir=rtl style='text-align:start'>Ada 123</div>
         <div id=left dir=rtl style='text-align:left'>Ada 123</div>
         <div id=right dir=ltr style='text-align:right'>Ada 123</div>
         <div id=end dir=rtl style='text-align:end'>Ada 123</div>
         <blockquote dir=rtl style='border-inline-start:2px solid'><div id=quote dir=rtl>مرحباً</div></blockquote>",
    );
    for selector in [
        "#rtl",
        "#auto",
        "#plain",
        "#inherited",
        "#name",
        "#span",
        "#start",
        "#right",
        "#quote",
    ] {
        assert_first_line_edge(&doc, selector, true);
    }
    for selector in [
        "#unmarked",
        "#ltr",
        "#english",
        "#neutral",
        "#url",
        "#left",
        "#end",
    ] {
        assert_first_line_edge(&doc, selector, false);
    }
}

#[test]
fn automatic_direction_uses_eligible_dom_text_and_keeps_author_styles() {
    // See WPT html/dom/elements/global-attributes/dir-assorted.window.js.
    let doc = document(
        "<style>#author[dir=auto] { direction:ltr }</style>
         <section dir=AuTo>
           <script>ignored</script><style>/* ignored */</style><!-- ignored -->
           <textarea>ignored</textarea><bdi><b>Ada</b></bdi>
           <span dir=LTR><i>abc</i></span><span dir=auto>abc</span>
           <div id=first>123 <span dir=invalid><strong>שלום</strong></span></div>
           <div id=second>Inherited</div>
         </section>
         <div id=author dir=auto>مرحباً</div>
         <div dir=rtl><bdi>123!</bdi><bdi dir=invalid>Ada</bdi></div>
         <table dir=ltr style='width:380px;table-layout:fixed'><tr>
           <td dir=auto>שלום</td><td dir=auto>Hello</td><td>مرحباً</td>
         </tr></table>",
    );
    assert_first_line_edge(&doc, "#first", true);
    assert_first_line_edge(&doc, "#second", true);
    assert_first_line_edge(&doc, "#author", false);
    for selector in ["div > bdi:first-child", "div > bdi:last-child"] {
        assert!(
            node(&doc, selector)
                .primary_styles()
                .unwrap()
                .writing_mode
                .is_bidi_ltr()
        );
    }
    assert_first_line_edge(&doc, "td:first-child", true);
    assert_first_line_edge(&doc, "td:nth-child(2)", false);
    assert_first_line_edge(&doc, "td:last-child", false);
}

#[test]
fn inline_isolates_keep_punctuation_inside_the_link_without_changing_copied_text() {
    // Compare the first character and the exclamation mark with Chromium
    // Range.getBoundingClientRect(). The unisolated controls put the mark
    // on the other side. The surrounding parentheses belong to the sentence.
    for (html, first, mark_on_right) in [
        (
            "<div dir=rtl>שלום (<a dir=ltr href='mailto:ada@example.org'>ada@example.org!</a>) היום</div>",
            'a',
            true,
        ),
        (
            "<div dir=rtl>שלום (<a href='mailto:ada@example.org'>ada@example.org!</a>) היום</div>",
            'a',
            false,
        ),
        (
            "<div dir=ltr>News (<bdi>שלום!</bdi>) done.</div>",
            'ש',
            false,
        ),
        (
            "<div dir=ltr>News (<span>שלום!</span>) done.</div>",
            'ש',
            true,
        ),
    ] {
        let mut doc = document(html);
        let block = node(&doc, "div");
        let text = block
            .element_data()
            .unwrap()
            .inline_layout_data
            .as_ref()
            .unwrap();
        let x = |c: char| {
            let byte = text.text.find(c).unwrap();
            text.layout
                .lines()
                .flat_map(|line| line.runs())
                .flat_map(|run| run.clusters())
                .find(|cluster| cluster.text_range().contains(&byte))
                .unwrap()
                .visual_offset()
                .unwrap()
        };
        assert_eq!(x(first) < x('!'), mark_on_right, "{html}");
        let (left, right) = if first == 'a' { (')', '(') } else { ('(', ')') };
        assert!(
            x(left) < x(first).min(x('!')) && x(right) > x(first).max(x('!')),
            "{html}"
        );
        let expected = if first == 'a' {
            "שלום (ada@example.org!) היום"
        } else {
            "News (שלום!) done."
        };
        let len = text.text.len();
        assert_eq!(text.document_text(0..len).unwrap(), expected);
        let id = block.id;
        doc.set_text_selection(id, 0, id, len);
        assert_eq!(doc.get_selected_text().as_deref(), Some(expected));
    }
}

#[test]
fn inline_isolates_keep_authored_controls_and_collapse_spaces_across_tags() {
    let mut doc = document(
        "<div>See <bdi>   שלום <span dir=ltr>  Ada! </span>  </bdi>  \u{2066}a\u{2060}b\u{2069}.</div>",
    );
    let block = node(&doc, "div");
    let text = block
        .element_data()
        .unwrap()
        .inline_layout_data
        .as_ref()
        .unwrap();
    let expected = "See שלום Ada! \u{2066}a\u{2060}b\u{2069}.";
    let len = text.text.len();
    assert_eq!(text.document_text(0..len).unwrap(), expected);
    let id = block.id;
    doc.set_text_selection(id, 0, id, len);
    assert_eq!(doc.get_selected_text().as_deref(), Some(expected));
}

#[test]
fn inline_controls_preserve_tab_stops_and_copy_in_logical_order() {
    let mut doc = document("<pre dir=auto style='tab-size:4'>A<bdo dir=rtl>123!</bdo>\tB</pre>");
    let block = node(&doc, "pre");
    let text = block
        .element_data()
        .unwrap()
        .inline_layout_data
        .as_ref()
        .unwrap();
    let len = text.text.len();
    assert_eq!(text.document_text(0..len).unwrap(), "A123!   B");
    let byte = text.text.find('1').unwrap();
    assert!(
        text.layout
            .lines()
            .flat_map(|line| line.runs())
            .any(|run| run.text_range().contains(&byte) && run.is_rtl())
    );
    let id = block.id;
    doc.set_text_selection(id, 0, id, len);
    assert_eq!(doc.get_selected_text().as_deref(), Some("A123!\tB"));
}

/// The letters on each line of a paragraph from left to right, as they are
/// painted, without the spaces at its ends.
fn painted_lines(doc: &HtmlDocument, selector: &str) -> Vec<String> {
    let inline = text::inline(doc, node(doc, selector).id).unwrap();
    let lines = inline.layout.lines().map(|line| {
        let mut letters: Vec<(f32, &str)> = line
            .runs()
            .flat_map(|run| run.clusters().collect::<Vec<_>>())
            .filter(|c| c.style().brush.generated == GeneratedText::None)
            .filter(|c| !c.is_hard_line_break())
            .map(|c| (c.visual_offset().unwrap(), &inline.text[c.text_range()]))
            .collect();
        letters.sort_by(|a, b| a.0.total_cmp(&b.0));
        let line: String = letters.into_iter().map(|(_, letter)| letter).collect();
        line.trim().to_owned()
    });
    lines.collect()
}

#[test]
fn each_line_after_a_break_is_ordered_by_itself() {
    // The order Chromium paints. CSS Writing Modes 4 section 2.4.4 has the
    // directional scopes end at a forced break and start again after it.
    for (html, expected) in [
        ("<p>שלום<br>123-456</p>", &["םולש", "123-456"][..]),
        ("<p dir=rtl>שלום<br>123-456</p>", &["םולש", "123-456"]),
        (
            "<p dir=rtl>שלום <br> <bdi></bdi> 123-456</p>",
            &["םולש", "123-456"],
        ),
        (
            "<p dir=rtl>טלפון:<br><a href='tel:1'>+20 2 1234-5678</a></p>",
            &[":ןופלט", "1234-5678 2 20+"],
        ),
        (
            "<p dir=rtl>טלפון:<br><a dir=ltr href='tel:1'>+20 2 1234-5678</a></p>",
            &[":ןופלט", "+20 2 1234-5678"],
        ),
        (
            "<p><span dir=rtl>Hello!<br>World!</span></p>",
            &["!Hello", "!World"],
        ),
        (
            "<p>(<span dir=rtl>Hello! <bdi>Ada!<br>Bob!</bdi> Sam!<br> World!</span>) x</p>",
            &["(Ada! !Hello", "!Sam Bob!", "!World) x"],
        ),
        ("<p><bdo dir=rtl>abc<br>def</bdo></p>", &["cba", "fed"]),
        (
            "<p style='white-space:pre'><bdo dir=rtl>abc\ndef</bdo></p>",
            &["cba", "fed"],
        ),
        (
            "<p style='white-space:pre-line' dir=rtl>שלום \n <bdi>Ada!</bdi>  123-456 </p>",
            &["םולש", "123-456 Ada!"],
        ),
        (
            "<p style='unicode-bidi:bidi-override;direction:rtl'>abc!<br>de</p>",
            &["!cba", "ed"],
        ),
        (
            "<p style='unicode-bidi:plaintext'>שלום<br>123-456</p>",
            &["םולש", "123-456"],
        ),
    ] {
        let doc = document(html);
        assert_eq!(painted_lines(&doc, "p"), expected, "{html}");
        let inline = text::inline(&doc, node(&doc, "p").id).unwrap();
        let read = inline.document_text(0..inline.text.len()).unwrap();
        assert!(!read.contains("\n "), "{html}: {read:?}");
    }
    // Leaving an element after its last break adds no line.
    let height = |html: &str| node(&document(html), "p").final_layout().size.height;
    assert_eq!(
        height("<p>שלום <bdi>Ada!<br></bdi></p>"),
        height("<p>שלום <bdi>Ada!</bdi></p>")
    );
}

#[test]
fn directions_leave_left_to_right_paragraphs_as_they_were() {
    // Invisible controls would change where lines end.
    let words = "Your order has shipped, Ada (invoice 2026-12-23). ";
    let plain = words.repeat(4);
    let marked = format!(
        "<span dir=ltr>{}</span>{}<span dir=auto>{words}</span>",
        words.repeat(2),
        "Your order has <bdi>shipped, </bdi><bdo dir=ltr>Ada </bdo>(invoice 2026-12-23). "
    );
    let lines = |html: &str| {
        let doc = document(&format!("<p style='width:180px'>{html}</p>"));
        let inline = text::inline(&doc, node(&doc, "p").id).unwrap();
        assert_eq!(inline.text, plain.trim_end());
        let ranges = inline.layout.lines().map(|line| line.text_range());
        ranges.collect::<Vec<_>>()
    };
    assert!(lines(&plain).len() > 4);
    assert_eq!(lines(&marked), lines(&plain));
}

#[test]
fn a_paragraph_can_have_any_number_of_directions() {
    // Parley panics above 65,535 styles in one paragraph.
    let doc = document(&format!(
        "<p>{}</p>",
        "<bdo dir=rtl>ab</bdo>".repeat(20_000)
    ));
    let inline = text::inline(&doc, node(&doc, "p").id).unwrap();
    let read = inline.document_text(0..inline.text.len()).unwrap();
    assert!(read == "ab".repeat(20_000));
}

#[test]
fn list_numbers_go_the_way_of_their_item() {
    for (list, expected) in [
        ("<ol dir=rtl><li>שלום", " .1"),
        ("<ol dir=rtl><li>Ada", " .1"),
        ("<ol><li dir=auto>שלום", " .1"),
        ("<ol><li>שלום", "1. "),
        ("<ol dir=rtl><li dir=ltr>Ada", "1. "),
    ] {
        let doc = document(list);
        let item = node(&doc, "li").element_data().unwrap();
        let ListItemLayoutPosition::Outside(marker) =
            &item.list_item_data.as_ref().unwrap().position
        else {
            panic!("the marker is outside");
        };
        let mut letters: Vec<(f32, usize)> = marker
            .lines()
            .flat_map(|line| line.runs().collect::<Vec<_>>())
            .flat_map(|run| run.clusters().collect::<Vec<_>>())
            .map(|c| (c.visual_offset().unwrap(), c.text_range().start))
            .collect();
        letters.sort_by(|a, b| a.0.total_cmp(&b.0));
        let shown: String = letters.iter().map(|&(_, at)| &"1. "[at..=at]).collect();
        assert_eq!(shown, expected, "{list}");
    }
}

#[test]
fn inline_buttons_answer_wherever_they_are_painted() {
    // Rows in Chromium. Padding is painted beside a line without making it
    // taller, and a small line height leaves the text itself outside of it.
    let button = "<a id=a href='https://example.org' \
                  style='padding:12px 24px;background:#06c;color:#06c'>View</a>";
    let blue = [0, 0x66, 0xcc, 0xff];
    let hits = |doc: &HtmlDocument, x: f32, y: usize, id| {
        doc.hit(x, y as f32 + 0.5)
            .is_some_and(|hit| doc.node_chain(hit.node_id).contains(&id))
    };
    for html in [
        format!("<table style='border-spacing:0'><tr><td style='padding:20px'>{button}</table>"),
        format!("<p style='margin:20px'>{button}</p>"),
        format!("<div>Dear Sam,<br><br>{button}</div>"),
        format!("<div style='margin:20px;line-height:0'>{button}</div>"),
        format!("<div style='margin:20px;line-height:0'>{button}</div>").replace("12px 24px", "0"),
        format!("<div style='margin:20px;font-size:32px;line-height:10px'>{button}</div>"),
        format!(
            "<div style='margin:20px'><b style='padding:30px;background:#06c'>{button}</b></div>"
        )
        .replace("<a id=a", "<a")
        .replace("<b", "<b id=a"),
    ] {
        let mut doc = document(&html);
        let id = node(&doc, "#a").id;
        let (first, last) = rows_with(&paint(&mut doc), blue).unwrap();
        assert!(last - first > 10, "{html}: {first}..={last}");
        let rows: Vec<usize> = (0..300).filter(|&y| hits(&doc, 30.0, y, id)).collect();
        assert_eq!(rows, (first..=last).collect::<Vec<_>>(), "{html}");
    }
}

#[test]
fn a_line_is_clicked_over_the_button_above_it() {
    let doc = document(
        "<div style='font:16px/20px sans-serif'>\
         <a id=a href='https://example.org' style='padding:12px 80px 12px 0;background:#06c'>View</a><br>\
         <b id=b>Next line</b><br><i id=i style='pointer-events:none;padding:30px'>Last</i></div>",
    );
    let hit = |x: f32, y: f32| {
        let chain = doc.node_chain(doc.hit(x, y).unwrap().node_id);
        ["#a", "#b", "#i"]
            .into_iter()
            .find(|id| chain.contains(&node(&doc, id).id))
    };
    assert_eq!(hit(5.0, 10.0), Some("#a"));
    assert_eq!(hit(5.0, 30.0), Some("#b"));
    // Beside that text the padding shows, and under it nothing.
    assert_eq!(hit(100.0, 28.0), Some("#a"));
    assert_eq!(hit(5.0, 50.0), None);
    // A long link has no gaps between its lines.
    let doc = document(
        "<div style='width:80px;font:16px/40px sans-serif'><a id=a href='https://example.org'>\
         View your order</a></div>",
    );
    let id = node(&doc, "#a").id;
    let lines = text::inline(&doc, node(&doc, "div").id)
        .unwrap()
        .layout
        .len();
    assert!(lines > 1);
    for y in 0..lines * 40 {
        let hit = doc.hit(5.0, y as f32 + 0.5).unwrap();
        assert!(doc.node_chain(hit.node_id).contains(&id), "row {y}");
    }
}

#[test]
fn arrows_cross_isolates_and_rtl_paragraph_edges_without_extra_stops() {
    let doc = document("<p id=r dir=rtl>אב<bdi dir=ltr>XY</bdi>גד</p><p id=l>Next</p>");
    let r = node(&doc, "#r").id;
    let l = node(&doc, "#l").id;
    let inline = text::inline(&doc, r).unwrap();
    let step = |(id, cursor): (_, Cursor), key| {
        text::move_cursor(
            &doc,
            &[r, l],
            (id, cursor.index()),
            cursor.affinity(),
            key,
            false,
        )
        .unwrap()
    };
    let start = (
        r,
        Cursor::from_byte_index(&inline.layout, 0, Affinity::Downstream),
    );
    let x = |cursor: Cursor| cursor.geometry(&inline.layout, 1.0).x0;
    let mut here = start;
    for _ in 0..6 {
        let next = step(here, NamedKey::ArrowLeft);
        assert_eq!(next.0, r);
        assert!(x(next.1) < x(here.1), "{here:?} -> {next:?}");
        here = next;
    }
    let end = here;
    assert_eq!(step(end, NamedKey::End), end);
    for _ in 0..6 {
        let next = step(here, NamedKey::ArrowRight);
        assert!(x(next.1) > x(here.1), "{here:?} -> {next:?}");
        here = next;
    }
    assert_eq!(here, start);
    let next = step(end, NamedKey::ArrowLeft);
    assert_eq!((next.0, next.1.index()), (l, 0));
    assert_eq!(step(next, NamedKey::Home), next);
    assert_eq!(step(next, NamedKey::ArrowLeft), end);
}

#[test]
fn a_drag_over_an_image_on_a_line_of_its_own_selects_no_text() {
    let doc = document(
        "<p id=p style='margin:0;font:20px/30px sans-serif'>\
         <img style='width:390px;height:40px'>Wrapped</p><p id=i><img style='height:40px'></p>",
    );
    let p = node(&doc, "#p").id;
    let below = node(&doc, "#i").absolute_position(0.0, 0.0).y;
    assert!(text::cursor_at(&doc, 5.0, 20.0).is_none());
    let (id, cursor, _) = text::cursor_at(&doc, 5.0, 60.0).unwrap();
    assert_eq!((id, cursor.index()), (p, 0));
    // One can start on an image that is a paragraph by itself.
    assert!(text::cursor_at(&doc, 5.0, below + 10.0).is_some());
}

#[test]
fn whole_paragraph_handles_touch_the_letters_inside_the_isolate() {
    let doc = document("<p dir=rtl><bdi dir=ltr>Ada</bdi></p>");
    let inline = text::inline(&doc, node(&doc, "p").id).unwrap();
    let first = text::handle_cursor(inline, 0, Affinity::Downstream);
    let last = text::handle_cursor(inline, inline.text.len(), Affinity::Upstream);
    assert_eq!(&inline.text[first.index()..last.index()], "Ada");
    let rects = blitz_paint::text_selection_rects(&inline.layout, 0, inline.text.len(), false);
    assert_eq!(rects.len(), 1);
    close(
        first.geometry(&inline.layout, 1.).x0 as f32,
        rects[0].1.x0 as f32,
    );
    close(
        last.geometry(&inline.layout, 1.).x0 as f32,
        rects[0].1.x1 as f32,
    );
}

#[test]
fn arrow_keys_take_one_press_for_each_letter_across_a_line_wrap() {
    let doc = document(
        "<div id=p dir=rtl style='width:65px;font:22px/32px sans-serif'>\
         אבגד אבגד אבגד אבגד</div>",
    );
    let p = node(&doc, "#p").id;
    let inline = text::inline(&doc, p).unwrap();
    let layout = &inline.layout;
    assert!(layout.len() >= 2);
    let wrap = layout.get(0).unwrap().text_range().end;
    let step = |at, affinity, key| {
        let (_, cursor) = text::move_cursor(&doc, &[p], (p, at), affinity, key, false).unwrap();
        (cursor.index(), cursor.affinity())
    };
    let letters: Vec<usize> = inline.text.char_indices().map(|(at, _)| at).collect();
    let across = letters.iter().position(|&at| at == wrap).unwrap();
    for side in [Affinity::Upstream, Affinity::Downstream] {
        assert_eq!(step(wrap, side, NamedKey::ArrowLeft).0, letters[across + 1]);
        assert_eq!(
            step(wrap, side, NamedKey::ArrowRight).0,
            letters[across - 1]
        );
    }
    let mut at = (0, Affinity::Downstream);
    for &letter in &letters[1..] {
        at = step(at.0, at.1, NamedKey::ArrowLeft);
        assert_eq!(at.0, letter);
    }
    let down = step(0, Affinity::Downstream, NamedKey::ArrowDown);
    assert!(layout.get(1).unwrap().text_range().contains(&down.0));
    let up = step(down.0, down.1, NamedKey::ArrowUp);
    assert!(up.0 < wrap);
    let rects = blitz_paint::text_selection_rects(layout, 0, wrap, false);
    assert!(!rects.is_empty() && rects.iter().all(|(line, _)| *line == 0));
}

#[test]
fn mixed_search_and_touch_use_the_same_visible_clusters_as_links() {
    let doc = document(
        "<div id=r dir=rtl style='height:140px;padding:12px;align-content:center;font:20px/32px sans-serif'>\
         مرحبا <a dir=ltr id=a href='https://example.org'>Ada</a> اليوم</div>",
    );
    let r = node(&doc, "#r");
    let a = node(&doc, "#a");
    let inline = text::inline(&doc, r.id).unwrap();
    let matches: Vec<_> =
        text::matches(inline, &text_search::Sought::new("مرحبا ada اليوم")).collect();
    assert_eq!(matches.len(), 1);
    assert_eq!(
        inline.document_text(matches[0].clone()).unwrap(),
        "مرحبا Ada اليوم"
    );
    let word = text::matches(inline, &text_search::Sought::new("ada"))
        .next()
        .unwrap();
    let at =
        |i, side| Cursor::from_byte_index(&inline.layout, i, side).geometry(&inline.layout, 1.0);
    let start = at(word.start, Affinity::Downstream);
    let end = at(word.end, Affinity::Upstream);
    let y = 12.0 + inline.block_offset + ((start.y0 + start.y1) / 2.) as f32;
    let x = 12.0 + end.x0 as f32 - 1.;
    assert!(end.x0 > start.x0);
    let (id, cursor, _) = text::cursor_at(&doc, x, y).unwrap();
    assert_eq!(
        (id, cursor.index(), cursor.affinity()),
        (r.id, word.end, Affinity::Upstream)
    );
    assert_eq!(text::unit_at(inline, cursor, false), word);
    let hits_link = |x, y| {
        doc.hit(x, y)
            .is_some_and(|hit| doc.node_chain(hit.node_id).contains(&a.id))
    };
    assert!(hits_link(x, y));
    assert!(!hits_link(x, 15.0));
    assert!(!hits_link(x + 5.0, y));
    assert!(!hits_link(10.0 + start.x0 as f32, y));
}

#[test]
fn logical_copy_spans_and_disjoint_find_highlights_cover_the_same_letters() {
    let mut doc = document(
        "<p id=p dir=rtl style='margin:0;font:24px/36px sans-serif'>\
         שלום <a dir=ltr href='https://example.org'>Ada<b>42</b>!</a> היום</p>",
    );
    let p = node(&doc, "#p").id;
    let inline = text::inline(&doc, p).unwrap();
    let range = text::matches(inline, &text_search::Sought::new("ום ada"))
        .next()
        .unwrap();
    let parts = text::spans(inline, range.clone());
    let copied: String = parts.iter().map(|(r, _)| &inline.text[r.clone()]).collect();
    assert_eq!(copied, "ום Ada");
    // The logical prefix of the LTR link lies to the left of the *unselected*
    // suffix. Neither the selection nor the search paint may fill that gap.
    let mut rects =
        blitz_paint::text_selection_rects(&inline.layout, range.start, range.end, false);
    rects.sort_by(|a, b| a.1.x0.total_cmp(&b.1.x0));
    assert_eq!(rects.len(), 2, "{rects:?}");
    let (left, right) = (rects[0].1, rects[1].1);
    assert!(left.x1 + 5.0 < right.x0);
    let runs = [left, right].map(|r| (r.x0.ceil() as usize + 1)..(r.x1.floor() as usize - 1));
    let gap = left.x1.ceil() as usize + 1..right.x0.floor() as usize - 1;
    let check = |pixels: &[u8], color: [u8; 4]| {
        let painted = |x: usize| {
            (0..36).any(|y| {
                let i = (y * 400 + x) * 4;
                pixels[i..i + 4] == color
            })
        };
        assert!(runs.iter().all(|run| run.clone().any(painted)));
        assert!(!gap.clone().any(painted));
    };
    doc.set_text_selection(p, range.start, p, range.end);
    assert_eq!(doc.get_selected_text(), Some(copied));
    check(&paint(&mut doc), [180, 213, 255, 255]);
    doc.clear_text_selection();
    doc.set_text_highlights(vec![blitz_dom::TextHighlight {
        node: p,
        range,
        active: true,
    }]);
    check(&paint(&mut doc), [255, 150, 50, 255]);
}

/// A match can end before the vowel sign of its last letter, which is one with
/// the letter on the screen.
#[test]
fn a_match_that_ends_inside_a_cluster_is_marked_whole() {
    let doc = document(
        "<p id=a style='margin:0;font:24px/36px sans-serif'>กิน</p>\
         <p id=b style='margin:0;font:24px/36px sans-serif'>लड़का</p>",
    );
    for (id, words, marked) in [("#a", "ก", "กิ"), ("#b", "लड़क", "लड़का")]
    {
        let inline = text::inline(&doc, node(&doc, id).id).unwrap();
        let sought = text_search::Sought::new(words);
        let mut found = text::matches(inline, &sought);
        assert_eq!(found.next(), Some(0..words.len()));
        assert_eq!(found.next(), None);
        let marks = |end| {
            let rects = blitz_paint::text_selection_rects(&inline.layout, 0, end, false);
            rects.iter().map(|(_, rect)| rect.width()).sum::<f64>()
        };
        assert!(marks(words.len()) > 0.0, "{words}");
        close(marks(words.len()) as f32, marks(marked.len()) as f32);
    }
}

#[test]
fn rtl_selection_continues_to_the_left_at_a_paragraph_break() {
    let mut doc = document(
        "<p id=a dir=rtl style='margin:0;font:20px/30px sans-serif'>موعد</p>\
         <p id=b style='margin:0;font:20px/30px sans-serif'>Meeting</p>",
    );
    let a = node(&doc, "#a").id;
    let b = node(&doc, "#b").id;
    let bounds = |doc: &mut HtmlDocument| {
        let pixels = paint(doc);
        bounds_where(&pixels[..400 * 30 * 4], |p| *p == [180, 213, 255, 255]).unwrap()
    };
    doc.set_text_selection(a, 0, a, "موعد".len());
    let within = bounds(&mut doc);
    doc.set_text_selection(a, 0, b, 4);
    let across = bounds(&mut doc);
    assert_eq!(doc.get_selected_text().as_deref(), Some("موعد\n\nMeet"));
    assert!(across.0 + 2 < within.0, "{across:?} {within:?}");
    assert_eq!(across.2, within.2);
}

#[test]
fn outside_list_markers_follow_the_items_direction() {
    // Paint only the marker in red. Both border edges are 60px from
    // the viewport edges, with asymmetric insets inside the item.
    for list in ["ul", "ol"] {
        for (dir, right) in [("ltr", false), ("rtl", true), ("auto", true)] {
            let mut doc = document(&format!(
                "<{list} style='margin:0;padding:0 60px'>
                   <li dir={dir} style='color:red;border:3px solid transparent;padding:0 5px 0 17px'>
                     <span style='color:black'>שלום</span>
                   </li>
                 </{list}>"
            ));
            let pixels = paint(&mut doc);
            let (left, _, last, _) = bounds_where(&pixels, |p| {
                p[0] > 128 && p[1] < 32 && p[2] < 32 && p[3] > 128
            })
            .expect("visible list marker");
            assert!(
                if right { left >= 340 } else { last < 60 },
                "{list} {dir} at {left}..={last}"
            );
        }
    }
}

#[test]
fn copied_text_counts_a_trailing_break_once() {
    // Chromium's Selection.toString() counts each empty line once, even
    // when the next block is a quote in the opposite direction.
    for (lines, expected) in [
        ("<div>مرحباً</div><div><br></div>", "مرحباً\n\nHello"),
        ("<div>A</div><div><br></div><div><br></div>", "A\n\n\nHello"),
        ("<div>A<br></div>", "A\nHello"),
        ("<div>A\n</div>", "A\nHello"),
        ("<div>A</div><div><br>B</div>", "A\n\nB\nHello"),
    ] {
        let mut doc = document(&format!(
            "<style>div {{ white-space: pre-wrap; unicode-bidi: plaintext }}</style>\
             {lines}<blockquote><div id='end'>Hello</div></blockquote>"
        ));
        let first = doc.query_selector("div").unwrap().unwrap();
        let last = doc.query_selector("#end").unwrap().unwrap();
        doc.set_text_selection(first, 0, last, "Hello".len());
        assert_eq!(
            doc.get_selected_text().as_deref(),
            Some(expected),
            "{lines}"
        );
    }
}

#[test]
fn copied_text_keeps_cells_and_paragraphs_apart() {
    // Like innerText: a tab between the cells of a row and a blank line around
    // paragraphs, so a copied receipt keeps its columns.
    let mut doc = document(
        "<p id='a'>Receipt</p><table><tr><td>Item</td><td>$5</td></tr></table><p id='b'>Thanks</p>",
    );
    let first = doc.query_selector("#a").unwrap().unwrap();
    let last = doc.query_selector("#b").unwrap().unwrap();
    doc.set_text_selection(first, 0, last, "Thanks".len());
    assert_eq!(
        doc.get_selected_text().as_deref(),
        Some("Receipt\n\nItem\t$5\n\nThanks")
    );
}

#[test]
fn body_margin_attributes_set_both_sides() {
    // Per axis, the first of marginheight/topmargin and marginwidth/leftmargin
    // that exists sets both sides (HTML rendering, "The page").
    for (attrs, x, width, y) in [
        ("leftmargin='0' topmargin='0'", 0.0, 400.0, 0.0),
        (
            "marginwidth='20' leftmargin='5' marginheight='30' topmargin='5'",
            20.0,
            360.0,
            30.0,
        ),
        ("leftmargin='x' marginwidth='10'", 10.0, 380.0, 8.0),
    ] {
        let mut doc = HtmlDocument::from_html(
            &format!("<body {attrs}><div id='d' style='height:5px'></div></body>"),
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        let body = node(&doc, "body").final_layout();
        let div = node(&doc, "#d").final_layout();
        close(body.location.x + div.location.x, x);
        close(div.size.width, width);
        close(body.location.y, y);
    }
}

#[test]
fn invalid_font_faces_keep_the_inherited_family() {
    // `face` is parsed as a CSS family list; like browsers, a value that is
    // not one (Word's "Calibri (Body)") sets nothing.
    let doc = document(
        "<div style='font-family:monospace'><font id='bad' face='Calibri (Body)'>a</font>
         <font id='good' face='Georgia, serif'>b</font></div>",
    );
    let family = |selector| {
        let styles = node(&doc, selector).primary_styles().unwrap();
        format!("{:?}", styles.get_font().font_family)
    };
    assert!(family("#bad").contains("Monospace"), "{}", family("#bad"));
    assert!(family("#good").contains("Georgia"), "{}", family("#good"));
}

#[test]
fn elements_with_the_same_lang_share_styles() {
    // Outlook marks most paragraphs `lang=EN-US`; equal hints must not stop
    // siblings from sharing one computed style.
    let doc = document("<p id='a' lang='EN-US'>a</p><p id='b' lang='EN-US'>b</p>");
    let a = node(&doc, "#a").primary_styles().unwrap();
    let b = node(&doc, "#b").primary_styles().unwrap();
    assert!(std::ptr::eq(&**a, &**b));
}

#[test]
fn copied_text_leaves_out_hidden_text() {
    // Like browsers, a copy skips `visibility: hidden` text, as it does
    // `display: none` text.
    let mut doc = document(
        "<p id='a'>One <span style='visibility:hidden'>secret</span> two</p>
         <p id='b'>end <span style='visibility:hidden'>x<b style='visibility:visible'>shown</b></span></p>",
    );
    let first = doc.query_selector("#a").unwrap().unwrap();
    let last = doc.query_selector("#b").unwrap().unwrap();
    doc.set_text_selection(first, 0, last, "end xshown".len());
    assert_eq!(
        doc.get_selected_text().as_deref(),
        Some("One  two\n\nend shown")
    );
}

#[test]
fn collapsed_bevels_and_dashes_paint_like_browsers() {
    // `<table border=2>` collapses to a 2px `outset` table edge, which paints
    // as a groove (CSS 2.1 §17.6.3): a dark outer half over a light inner
    // half, as in Chrome, where black bevels between #545454 and #a8a8a8. A
    // dashed edge starts and ends with a dash.
    let mut doc = document(
        "<table border='2' style='border-collapse:collapse'><tr><td style='width:60px;height:20px'></td></tr></table>
         <table style='border-collapse:collapse;margin-top:10px'><tr>
         <td style='width:100px;height:20px;border:2px dashed rgb(255,0,0)'></td></tr></table>",
    );
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut doc, 1.0, 400, 300, 0, 0),
        400,
        300,
    );
    let pixel = |x: usize, y: usize| {
        let i = (y * 400 + x) * 4;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    };
    assert_eq!(pixel(30, 0), [84, 84, 84, 255]);
    assert_eq!(pixel(30, 1), [168, 168, 168, 255]);

    let red = [255, 0, 0, 255];
    let (top, _) = rows_with(&pixels, red).unwrap();
    assert_eq!(pixel(0, top), red, "dash at the start");
    assert_eq!(pixel(103, top), red, "dash at the end");
}

#[test]
fn positioned_children_of_collapsed_tables_keep_their_border() {
    // An absolutely positioned cell takes no part in the collapsed grid, so it
    // paints its own border.
    let mut doc = document(
        "<table style='border-collapse:collapse;position:relative'><tr>
         <td style='position:absolute;top:30px;left:0;width:20px;height:20px;border:2px solid rgb(255,0,0)'></td>
         <td style='width:40px;height:10px'></td></tr></table>",
    );
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut doc, 1.0, 400, 300, 0, 0),
        400,
        300,
    );
    assert!(rows_with(&pixels, [255, 0, 0, 255]).is_some());
}

#[test]
fn column_and_column_group_borders_collapse_with_cells() {
    // Column group borders join collapsed border resolution (CSS 2.1
    // §17.6.2.1), here between the first group's column and the second's.
    let mut doc = document(
        "<table style='border-collapse:collapse'>
         <colgroup style='border-right:4px solid rgb(255,0,0)'><col></colgroup>
         <colgroup><col><col></colgroup>
         <tr><td style='width:30px;height:20px'></td><td style='width:30px'></td><td style='width:30px'></td></tr>
         </table>",
    );
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut doc, 1.0, 400, 300, 0, 0),
        400,
        300,
    );
    let red: Vec<usize> = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, pixel)| **pixel == [255, 0, 0, 255])
        .map(|(index, _)| index % 400)
        .collect();
    let (min, max) = (red.iter().min().unwrap(), red.iter().max().unwrap());
    assert!(*min >= 28 && *max <= 35, "red columns {min}..={max}");
}

#[test]
fn column_groups_without_columns_span_their_columns() {
    // `<colgroup span=2 width=50>` without `<col>` children stands for two
    // 50px columns, as in browsers.
    let doc = document(
        "<table style='border-spacing:0'><colgroup span='2' width='50'></colgroup>
         <tr><td id='a'>a</td><td id='b'>b</td><td id='c'>c</td></tr></table>",
    );
    close(node(&doc, "#a").final_layout().size.width, 50.0);
    close(node(&doc, "#b").final_layout().size.width, 50.0);
}

#[test]
fn svg_images_do_not_load() {
    // The app builds Blitz without its SVG renderer, and this probe builds it
    // the same way. A picture in no raster format is refused, under the
    // reader's decode limits and without them, and its element stays empty.
    // A PNG of the same size, delivered the same way, fills it.
    let size_after = |bytes: &[u8], limits: Option<blitz_dom::net::ImageDecodeLimits>| {
        let images = std::sync::Arc::new(HeldImages::default());
        let mut doc = HtmlDocument::from_html(
            "<img src='https://example.com/logo'>",
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                net_provider: Some(images.clone()),
                image_decode_limits: limits,
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        let held: Vec<_> = images.0.lock().unwrap().drain(..).collect();
        assert_eq!(held.len(), 1);
        for (url, handler) in held {
            handler.bytes(url, blitz_traits::net::Bytes::copy_from_slice(bytes));
        }
        doc.resolve(0.0);
        let size = node(&doc, "img").final_layout().size;
        (size.width, size.height)
    };
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="30"><rect width="40" height="30" fill="red"/></svg>"#;
    let png = encoded(
        image::ImageFormat::Png,
        image::DynamicImage::new_rgb8(40, 30),
    );
    for limits in [Some(decode_limits()), None] {
        assert_eq!(size_after(svg, limits), (0.0, 0.0));
        assert_eq!(size_after(&png, limits), (40.0, 30.0));
    }
}

#[test]
fn resource_damage_survives_a_resolve() {
    // `resolve` handles resource events itself; the embedder's next drain
    // must still report the damage they caused.
    let images = std::sync::Arc::new(HeldImages::default());
    let mut doc = HtmlDocument::from_html(
        "<img src='https://example.com/a.png' width='10' height='10'>",
        DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            net_provider: Some(images.clone()),
            ..Default::default()
        },
    );
    doc.resolve(0.0);
    doc.drain_pending_updates();
    let png = encoded(
        image::ImageFormat::Png,
        image::DynamicImage::new_rgb8(10, 10),
    );
    for (url, handler) in images.0.lock().unwrap().drain(..) {
        handler.bytes(url, blitz_traits::net::Bytes::copy_from_slice(&png));
    }
    doc.resolve(0.0);
    let updates = doc.drain_pending_updates();
    assert!(updates.changed);
    assert_eq!(
        updates.paint_nodes,
        vec![doc.query_selector("img").unwrap().unwrap()]
    );
}

#[test]
fn cells_lay_out_with_their_current_style() {
    // `vertical-align` changes need no table rebuild, so the cell's layout must
    // read its current style rather than one captured when the table was built.
    let mut doc = document(
        "<table style='border-collapse:collapse'><tr style='height:100px'>
         <td style='vertical-align:top;border:2px solid red'><div id='d' style='height:10px'></div></td>
         </tr></table>",
    );
    close(node(&doc, "#d").final_layout().location.y, 1.0);
    doc.add_user_agent_stylesheet(blitz_dom::UserAgentStylesheet::parse(
        "td { vertical-align: bottom !important }",
    ));
    doc.resolve(0.0);
    close(node(&doc, "#d").final_layout().location.y, 89.0);
}

#[test]
fn scaled_images_do_not_bleed_their_opposite_edge() {
    // A white image with a black bottom row, drawn at 2.5x: interpolating its
    // top edge with the bottom row (`Extend::Repeat`) darkens the top line.
    let mut image = image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 255, 255, 255]));
    for x in 0..8 {
        image.put_pixel(x, 7, image::Rgba([0, 0, 0, 255]));
    }
    let png = encoded(
        image::ImageFormat::Png,
        image::DynamicImage::ImageRgba8(image),
    );
    let images = std::sync::Arc::new(HeldImages::default());
    let mut doc = HtmlDocument::from_html(
        "<style>body{margin:0}</style><img src='https://example.com/a.png' style='width:20px;height:20px'>",
        DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            net_provider: Some(images.clone()),
            ..Default::default()
        },
    );
    doc.resolve(0.0);
    for (url, handler) in images.0.lock().unwrap().drain(..) {
        handler.bytes(url, blitz_traits::net::Bytes::copy_from_slice(&png));
    }
    doc.resolve(0.0);
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut doc, 1.0, 400, 300, 0, 0),
        400,
        300,
    );
    let top = &pixels[10 * 4..10 * 4 + 4];
    assert_eq!(top, [255, 255, 255, 255]);
}

#[test]
fn a_scale_change_rescales_every_overflow() {
    // Overflow is kept in device pixels. After a 1x layout, a 1.5x one must
    // rescale the overflow of text-free boxes too, or a tile further down
    // culls the red block before its real end at 900 device pixels.
    let mut doc =
        document("<div style='height:0'><div style='height:600px;background:#c00'></div></div>");
    doc.set_viewport(Viewport::new(600, 450, 1.5, ColorScheme::Light));
    doc.resolve(0.0);
    doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: 500.0 });
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut doc, 1.5, 600, 450, 0, 0),
        600,
        450,
    );
    let red = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| pixel[0] > 150 && pixel[1] < 50)
        .count();
    assert_eq!(red, 600 * 150);
}

#[test]
fn overflow_under_anonymous_blocks_follows_changes() {
    // The inline-block sits in an anonymous block beside a block sibling. When
    // its child grows past it, the new overflow must reach the culling of a
    // tile further down, even though anonymous boxes carry no damage.
    let mut doc = document(
        "<div><span style='display:inline-block;height:10px;width:50px'>
         <div id='o' style='height:10px;background:#c00'></div></span><div>block</div></div>",
    );
    doc.add_user_agent_stylesheet(blitz_dom::UserAgentStylesheet::parse(
        "#o { height: 600px !important }",
    ));
    doc.resolve(0.0);
    doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: 400.0 });
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut doc, 1.0, 400, 300, 0, 0),
        400,
        300,
    );
    assert!(rows_with(&pixels, [204, 0, 0, 255]).is_some());
}

#[test]
fn text_culling_follows_the_painter_offset() {
    // Painted 100px down the scene (as a sub-document is), the line near the
    // bottom of the document's viewport lands below 300 scene pixels and must
    // still be drawn.
    let mut doc = document(
        "<p style='position:absolute;top:250px;margin:0;font:20px/20px sans-serif;color:#c00'>MMMM</p>",
    );
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut doc, 1.0, 400, 300, 0, 100),
        400,
        400,
    );
    let (top, _) = rows_with(&pixels, [204, 0, 0, 255]).expect("text painted");
    assert!(top >= 340, "text at row {top}");
}

#[test]
fn tall_images_keep_their_detail_within_the_pixel_budget() {
    // Decoded images are bounded by their pixel count and their width: a tall
    // newsletter image within the budget keeps its resolution.
    let limits = blitz_dom::net::ImageDecodeLimits {
        target_dimension: 300,
        target_pixels: 100 * 100,
        ..decode_limits()
    };
    let png = encoded(
        image::ImageFormat::Png,
        image::DynamicImage::new_rgb8(20, 400),
    );
    let decoded = limits.decode(&png).unwrap();
    assert_eq!((decoded.pixel_width, decoded.pixel_height), (20, 400));
    // Past the budget, both sides shrink by the same factor.
    let png = encoded(
        image::ImageFormat::Png,
        image::DynamicImage::new_rgb8(400, 200),
    );
    let decoded = limits.decode(&png).unwrap();
    assert_eq!((decoded.pixel_width, decoded.pixel_height), (141, 70));
}

fn paint(doc: &mut HtmlDocument) -> Vec<u8> {
    render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, doc, 1.0, 400, 300, 0, 0),
        400,
        300,
    )
}

/// The bounding columns and rows of the pixels that pass `test`.
fn bounds_where(
    pixels: &[u8],
    test: impl Fn(&[u8; 4]) -> bool,
) -> Option<(usize, usize, usize, usize)> {
    let mut bounds: Option<(usize, usize, usize, usize)> = None;
    for (index, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
        if test(pixel) {
            let (x, y) = (index % 400, index / 400);
            bounds = Some(match bounds {
                Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
                None => (x, y, x, y),
            });
        }
    }
    bounds
}

#[test]
fn a_cell_height_is_the_minimum_of_its_row() {
    // CSS 2.1 §17.5.3: a row is as tall as its cells' heights and contents, so
    // a 1px cell grows to hold its content instead of spilling into the next
    // row.
    let doc = document(
        "<table style='border-spacing:0'>
         <tr><td id='short' style='height:1px'><div style='height:30px'></div></td></tr>
         <tr><td id='next' style='height:10px'></td></tr></table>",
    );
    close(node(&doc, "#short").final_layout().size.height, 30.0);
    close(node(&doc, "#next").final_layout().location.y, 30.0);
}

#[test]
fn block_cells_of_a_row_stack_in_one_anonymous_cell() {
    // A responsive email makes a row's cells blocks on a narrow screen. CSS 2.1
    // §17.2.1 wraps consecutive non-cells of a row in one anonymous cell, in
    // which they stack, comments between them notwithstanding.
    let doc = document(
        "<table style='width:200px;border-spacing:0'><tr>
         <!-- one --><td id='a' style='display:block'>A</td>
         <!-- two --><td id='b' style='display:block'>B</td></tr></table>",
    );
    let (a, b) = (node(&doc, "#a"), node(&doc, "#b"));
    let (a_pos, b_pos) = (a.absolute_position(0.0, 0.0), b.absolute_position(0.0, 0.0));
    close(a.final_layout().size.width, 200.0);
    close(b_pos.x, a_pos.x);
    close(b_pos.y, a_pos.y + a.final_layout().size.height);
}

/// Where the element `selector` finds starts, and its size.
fn place(doc: &HtmlDocument, selector: &str) -> (f32, f32, f32, f32) {
    let node = node(doc, selector);
    let (at, size) = (node.absolute_position(0.0, 0.0), node.final_layout().size);
    (at.x, at.y, size.width, size.height)
}

#[test]
fn table_parts_with_another_display_keep_their_place() {
    // A responsive email turns rows, row groups or cells into blocks or tables
    // on a narrow screen. CSS 2.2 §17.2.1 puts anonymous rows and cells around
    // them. Two rows of two cells, 20px high, are as Chromium lays them out.
    let table = "<table style='width:200px;border-spacing:0'><tbody>
         <tr><td><p id='a'>A</p></td><td><p id='b'>B</p></td></tr>
         <tr><td><p id='c'>C</p></td><td><p id='d'>D</p></td></tr></tbody></table>";
    for (rule, side_by_side) in [
        ("tr{display:table;width:100%}", true),
        ("tr{display:inline-table;width:100%}", true),
        ("tr{display:block}", true),
        ("tbody{display:table;width:100%}", true),
        ("tbody{display:block}", true),
        ("tbody,tr{display:block}", true),
        ("td{display:table;width:100%}", false),
        ("td{display:table-row}", false),
        ("tr,td{display:block}", false),
        ("tbody,tr,td{display:block}", false),
        ("tr{display:table-cell}", true),
    ] {
        let doc = document(&format!(
            "<style>p{{margin:0;height:20px}}{rule}</style>{table}"
        ));
        let [a, b, c, d] = ["#a", "#b", "#c", "#d"].map(|id| place(&doc, id));
        for (name, cell) in [("a", a), ("b", b), ("c", c), ("d", d)] {
            assert!(cell.2 > 5.0 && cell.3 >= 19.0, "{rule}: {name} is {cell:?}");
        }
        if side_by_side {
            assert!(b.0 >= a.0 + a.2 - 1.0, "{rule}: {a:?} {b:?}");
            close(b.1, a.1);
        } else {
            close(b.0, a.0);
            assert!(b.1 >= a.1 + a.3 - 1.0, "{rule}: {a:?} {b:?}");
        }
        if rule == "tr{display:table-cell}" {
            // Both rows are cells of one anonymous row.
            close(c.1, a.1);
            assert!(c.0 >= b.0 + b.2 - 1.0, "{rule}: {b:?} {c:?}");
        } else {
            close(c.0, a.0);
            assert!(c.1 >= b.1 + b.3 - 1.0, "{rule}: {b:?} {c:?}");
        }
        close(d.1 - c.1, b.1 - a.1);
    }
}

#[test]
fn missing_table_rows_and_cells_are_generated() {
    // The rules of CSS Tables 3 §2.2.1, after WPT's css-tables/table-model-fixup.
    let style = "<style>x-table{display:table;border-spacing:0}x-tbody{display:table-row-group}
         x-tr{display:table-row}x-td{display:table-cell}x-col{display:table-column}
         x-caption{display:table-caption}
         span{display:inline-block}</style>";
    let laid_out = |html: &str| document(&format!("{style}{html}"));

    // Consecutive children of a table that belong elsewhere share a row.
    let cells = "<x-td id='a' style='width:50%'>1</x-td>
         <x-td id='b' style='width:50px;height:100px'>2</x-td>";
    let missing = laid_out(&format!("<x-table>{cells}</x-table>"));
    let written = laid_out(&format!("<x-table><x-tr>{cells}</x-tr></x-table>"));
    for id in ["#a", "#b"] {
        assert_eq!(place(&missing, id), place(&written, id));
    }
    close(place(&missing, "#a").3, 100.0);

    // So do those of a row group, in which each run between cells is a cell.
    let doc = laid_out(
        "<x-table><x-tbody>
         <span id='a'>1</span><x-col style='width:100px'></x-col><x-td id='b'>2</x-td>
         <span id='c'>3</span><x-caption id='d'>x</x-caption></x-tbody>
         <x-col style='width:50px'></x-col><x-col style='width:50px'></x-col>
         <x-col style='width:50px'></x-col></x-table>",
    );
    let [a, b, c, d] = ["#a", "#b", "#c", "#d"].map(|id| place(&doc, id));
    close(b.0 - a.0, 50.0);
    close(c.0 - a.0, 100.0);
    close(d.0, c.0);
    assert!(d.1 >= c.1 + c.3 - 1.0, "{c:?} {d:?}");

    // A row of its own ends the run: what follows starts another.
    let doc = laid_out(
        "<x-table><x-td id='a'>1</x-td><x-tr><x-td id='b'>2</x-td></x-tr><x-td id='c'>3</x-td></x-table>",
    );
    let [a, b, c] = ["#a", "#b", "#c"].map(|id| place(&doc, id));
    close(b.0, a.0);
    close(c.0, a.0);
    close(b.1, a.1 + a.3);
    close(c.1, b.1 + b.3);

    // White space goes between table parts and stays between other content.
    let doc = laid_out(
        "<x-table><x-tr> <span id='a'>A</span> <span id='b'>B</span> </x-tr></x-table>
         <pre><x-table>\n\n<x-tr>\n<x-td id='c'>C</x-td>\n</x-tr>\n</x-table></pre>",
    );
    let [a, b] = ["#a", "#b"].map(|id| place(&doc, id));
    assert!(b.0 > a.0 + a.2 + 1.0, "{a:?} {b:?}");
    let table = place(&doc, "pre x-table");
    close(table.3, place(&doc, "#c").3);

    // Text alone in a table, a row group or a row gets a cell too.
    for html in [
        "<x-table id='t'>text</x-table>",
        "<x-table id='t'><x-tbody>text</x-tbody></x-table>",
        "<x-table id='t'><x-tr>text</x-tr></x-table>",
        "<x-table id='t'><i style='display:contents'>text</i></x-table>",
    ] {
        let table = place(&laid_out(html), "#t");
        assert!(table.2 > 10.0 && table.3 > 10.0, "{html}: {table:?}");
    }
}

#[test]
fn table_parts_follow_a_display_that_changes() {
    // A reader made narrower or wider switches a message's rows between rows
    // and tables, and back, on the document it has.
    let mut doc = document(
        "<style>@media (max-width:300px){tr{display:table;width:100%}}</style>
         <table style='width:100%;border-spacing:0'><tr><td id='a'>A</td><td id='b'>B</td></tr>
         <tr><td id='c'>A longer word</td><td id='d'>D</td></tr></table>",
    );
    let places = |doc: &HtmlDocument| ["#a", "#b", "#c", "#d"].map(|id| place(doc, id));
    let wide = places(&doc);
    close(wide[1].0, wide[3].0);
    for _ in 0..2 {
        doc.set_viewport(Viewport::new(250, 300, 1.0, ColorScheme::Light));
        doc.resolve(0.0);
        let narrow = places(&doc);
        assert!(
            (narrow[1].0 - narrow[3].0).abs() > 5.0,
            "each row has columns of its own: {narrow:?}"
        );
        close(narrow[2].1, narrow[0].1 + narrow[0].3);
        doc.set_viewport(Viewport::new(400, 300, 1.0, ColorScheme::Light));
        doc.resolve(0.0);
        assert_eq!(places(&doc), wide);
    }
}

#[test]
fn auto_columns_share_width_in_proportion_to_their_range() {
    // Chromium gives each auto column its min-content width plus the same
    // fraction of the way to its max-content width (CSS Tables 3 §3.9.3):
    // columns of 25..100px and 50..100px in 150px are 70px and 80px, where
    // equal shares would make them 62.5px and 87.5px.
    let boxes = |width: u32, count: usize| {
        vec![
            format!("<span style='display:inline-block;width:{width}px;height:5px'></span>");
            count
        ]
        .join(" ")
    };
    let doc = document(&format!(
        "<table style='width:150px;border-spacing:0;font-size:0'><tr>
         <td id='a'>{}</td><td id='b'>{}</td></tr></table>",
        boxes(25, 4),
        boxes(50, 2)
    ));
    close(node(&doc, "#a").final_layout().size.width, 70.0);
    close(node(&doc, "#b").final_layout().size.width, 80.0);
}

#[test]
fn inline_padding_and_margins_take_room_and_paint() {
    // The span's margins and padding take room in its line (CSS 2.1 §10.3.1)
    // and its background covers its padding box: 5px of margin, then 10px of
    // padding each side of a 20px box, so the next box starts at 50px.
    let mut doc = document(
        "<p style='margin:0;font-size:0'><span style='background:rgb(255,0,0);padding:4px 10px;margin:0 5px'>
         <span style='display:inline-block;width:20px;height:10px;background:rgb(0,0,255)'></span></span><span
         style='display:inline-block;width:10px;height:10px;background:rgb(0,255,0)'></span></p>",
    );
    let pixels = paint(&mut doc);
    let red =
        bounds_where(&pixels, |pixel| *pixel == [255, 0, 0, 255]).expect("background painted");
    assert_eq!((red.0, red.2), (5, 44), "{red:?}");
    let blue = bounds_where(&pixels, |pixel| *pixel == [0, 0, 255, 255]).unwrap();
    assert_eq!((blue.0, blue.2), (15, 34), "{blue:?}");
    let green = bounds_where(&pixels, |pixel| *pixel == [0, 255, 0, 255]).unwrap();
    assert_eq!(green.0, 50, "{green:?}");
}

#[test]
fn wrapped_inline_boxes_paint_their_edges_once() {
    // Sliced at its line breaks, a wrapped inline box has its left border on its
    // first line only and its right border on its last.
    let mut doc = document(
        "<div style='width:30px;font:10px/30px sans-serif'><span style='border:solid rgb(255,0,0);border-width:0 4px;color:transparent'>aaaa aaaa aaaa</span></div>",
    );
    let pixels = paint(&mut doc);
    let red_in_row = |y: usize| {
        (0..400)
            .filter(|x| pixels[(y * 400 + x) * 4..(y * 400 + x) * 4 + 4] == [255, 0, 0, 255])
            .count()
    };
    let lines: Vec<usize> = [15, 45, 75].into_iter().map(red_in_row).collect();
    // Four border columns on the first and last lines, none on the middle one.
    assert_eq!(lines, [4, 0, 4], "{lines:?}");
}

#[test]
fn inline_opacity_groups_text_and_boxes() {
    // An inline element's opacity applies to its text and to the boxes in it,
    // and at zero hides them, as for hidden preheader text.
    let mut doc = document(
        "<p style='margin:0;font:20px/24px sans-serif;color:rgb(255,0,0)'><span style='opacity:0'>HIDDEN</span></p>
         <p style='margin:0'><span style='opacity:0.5'><span style='display:inline-block;width:10px;height:10px;background:rgb(0,0,255)'></span></span></p>",
    );
    let pixels = paint(&mut doc);
    assert!(bounds_where(&pixels, |pixel| pixel[0] > 0 && pixel[3] > 0).is_none());
    let (x, y, _, _) = bounds_where(&pixels, |pixel| pixel[2] > 0).expect("box painted");
    let alpha = pixels[(y * 400 + x) * 4 + 3];
    assert!((120..=135).contains(&alpha), "alpha {alpha}");
}

#[test]
fn underlines_skip_descenders_but_not_trailing_spaces() {
    // `text-decoration-skip-ink: auto` interrupts the underline where a
    // descender crosses it, and a line's hanging space is not underlined.
    let mut doc = document(
        "<div style='width:120px;font:30px/40px sans-serif;color:rgb(0,0,0)'>
         <u style='text-decoration-color:rgb(255,0,0)'>xxgxx xxxxxxxx</u></div>",
    );
    let pixels = paint(&mut doc);
    let red =
        |x: usize, y: usize| pixels[(y * 400 + x) * 4..(y * 400 + x) * 4 + 4] == [255, 0, 0, 255];
    // The first line's underline row, and its runs of red.
    let row = (0..40)
        .max_by_key(|&y| (0..400).filter(|&x| red(x, y)).count())
        .unwrap();
    let mut runs = 0;
    for x in 0..400 {
        if red(x, row) && (x == 0 || !red(x - 1, row)) {
            runs += 1;
        }
    }
    assert!(
        runs >= 2,
        "the underline is interrupted under the g ({runs} runs)"
    );
    let underline_end = (0..400).rev().find(|&x| red(x, row)).unwrap();
    let text_end = (0..400)
        .rev()
        .find(|&x| {
            (0..40).any(|y| pixels[(y * 400 + x) * 4..(y * 400 + x) * 4 + 4] == [0, 0, 0, 255])
        })
        .unwrap();
    assert!(
        underline_end <= text_end + 2,
        "underline to {underline_end}, text to {text_end}"
    );
}

#[test]
fn a_wbr_breaks_text_that_does_not_wrap() {
    // As in Chromium, a <wbr> is a line break opportunity even under
    // `white-space: nowrap`.
    let doc = document(
        "<p id='p' style='margin:0;width:1px;white-space:nowrap;font:10px/20px sans-serif'>aaaa<wbr>bbbb</p>",
    );
    close(node(&doc, "#p").final_layout().size.height, 40.0);
}

#[test]
fn line_breaks_in_middle_aligned_cells_keep_their_line_height() {
    // A <br> sits on its parent's baseline: it isn't aligned to the cell's
    // middle a second time, which grew each line by a pixel.
    let doc = document(
        "<table style='border-spacing:0'><tr><td id='c' style='vertical-align:middle;font:16px/24px sans-serif'>a<br>b<br>c</td></tr></table>",
    );
    close(node(&doc, "#c").final_layout().size.height, 72.0);
}

#[test]
fn copied_text_leaves_out_inline_edges() {
    // An inline element's padding is laid out as an invisible placeholder,
    // which isn't the document's text.
    let mut doc =
        document("<p id='p'>a <span style='padding:0 5px;border:1px solid'>b</span>c<wbr>d</p>");
    let p = doc.query_selector("#p").unwrap().unwrap();
    let len = doc
        .get_node(p)
        .unwrap()
        .element_data()
        .unwrap()
        .inline_layout_data
        .as_ref()
        .unwrap()
        .text
        .len();
    doc.set_text_selection(p, 0, p, len);
    assert_eq!(doc.get_selected_text().as_deref(), Some("a bcd"));
}

#[test]
fn captions_sit_above_the_grid_outside_the_table_border() {
    // CSS 2.1 §17.4: a caption is as wide as the table, above its grid (below
    // it with `caption-side: bottom`), and the table's border surrounds the
    // grid alone.
    let mut doc = document(
        "<table style='border:4px solid rgb(255,0,0);border-spacing:0;width:100px'>
         <caption id='top' style='height:20px'></caption>
         <caption id='bottom' style='height:10px;caption-side:bottom'></caption>
         <tr><td id='cell' style='height:30px'></td></tr></table>",
    );
    let (top, cell, bottom) = (
        node(&doc, "#top"),
        node(&doc, "#cell"),
        node(&doc, "#bottom"),
    );
    close(top.final_layout().size.width, 100.0);
    close(top.final_layout().location.y, 0.0);
    close(cell.final_layout().location.y, 24.0);
    close(bottom.final_layout().location.y, 58.0);
    let pixels = paint(&mut doc);
    let red = bounds_where(&pixels, |pixel| *pixel == [255, 0, 0, 255]).expect("border painted");
    assert_eq!((red.1, red.3), (20, 57), "{red:?}");
}

#[test]
fn hidden_parts_of_a_cell_do_not_keep_it_wide() {
    // CSS Display 3 §2.5: `display: none` leaves no boxes for the element and
    // all below it, so the long word is all the cell holds, and breaks.
    let word = "letters".repeat(40);
    for hidden in [
        "<div style='display:none'><b>more</b></div>",
        "<table style='display:none'><tr><td>more</td></tr></table>",
        "<div style='display:none;width:700px'>more</div>",
        "<img style='display:none' width=700 height=10>",
    ] {
        let doc = document(&format!(
            "<table style='border-spacing:0;max-width:100%;overflow-wrap:break-word'>
             <tr><td id='a'>{word}{hidden}</td></tr></table>"
        ));
        let cell = node(&doc, "#a").final_layout().size;
        close(cell.width, 400.0);
        assert!(cell.height > 40.0, "the word takes several lines");
    }
    // `display: contents` takes away the element's box alone, as on every
    // `<picture>`. What is in it keeps its width.
    let image = "<img width=700 height=10 style='max-width:none'>";
    for shown in [
        format!("<picture>{image}</picture>"),
        format!("<span style='display:contents'>{image}</span>"),
    ] {
        let doc = document(&format!(
            "<table style='border-spacing:0;max-width:100%;overflow-wrap:break-word'>
             <tr><td id='a'>{shown}</td><td id='b'>{word}</td></tr></table>"
        ));
        close(node(&doc, "#a").final_layout().size.width, 700.0);
        close(node(&doc, "#b").absolute_position(0.0, 0.0).x, 700.0);
    }
}

#[test]
fn table_parts_outside_a_table_get_an_anonymous_table() {
    // CSS 2.1 §17.2.1: the rows of a table made `display: block` stack in an
    // anonymous table, and cells without a table share an anonymous row.
    let doc = document(
        "<table style='display:block'><tr><td id='a'>A</td></tr><tr><td id='b'>B</td></tr></table>
         <div><div id='c' style='display:table-cell'>C</div>
         <div id='d' style='display:table-cell'>D</div></div>",
    );
    let position = |selector: &str| node(&doc, selector).absolute_position(0.0, 0.0);
    let (a, b, c, d) = (
        position("#a"),
        position("#b"),
        position("#c"),
        position("#d"),
    );
    close(b.x, a.x);
    assert!(b.y > a.y, "rows stack: {a:?} {b:?}");
    close(d.y, c.y);
    assert!(d.x > c.x, "cells share a row: {c:?} {d:?}");
}

#[test]
fn image_minimums_keep_the_other_specified_size() {
    // A minimum doesn't change a specified size on the other axis (sections
    // 10.3.2 and 10.6.2 of CSS 2.1), so an email spacer with
    // `height:1px;min-width:300px` is 300 by 1, as in browsers, not a 300 by
    // 300 gap.
    let square = encoded(
        image::ImageFormat::Png,
        image::DynamicImage::new_rgb8(10, 10),
    );
    for (attributes, size) in [
        (
            "style='display:block;height:1px;min-width:300px'",
            (300.0, 1.0),
        ),
        (
            "style='display:block;width:1px;min-height:50px'",
            (1.0, 50.0),
        ),
        (
            "width=1 height=1 style='display:block;min-width:300px'",
            (300.0, 1.0),
        ),
        (
            "style='display:block;width:100%;height:1px;min-width:500px'",
            (500.0, 1.0),
        ),
        (
            "style='display:block;width:1px;height:1px;min-width:300px;min-height:2px'",
            (300.0, 2.0),
        ),
        (
            "style='display:block;width:1px;min-width:300px;min-height:2px'",
            (300.0, 300.0),
        ),
        ("style='display:block;width:600px'", (400.0, 400.0)),
    ] {
        let html = format!("<img src='https://example.com/a.png' {attributes}>");
        assert_eq!(
            image_size_after_load(&html, &square, false),
            size,
            "{attributes}"
        );
    }

    // A maximum scales both sizes, unlike in CSS 2.1, so that an image the
    // reader's `max-width: 100%` fits to the window keeps its proportions.
    let wide = encoded(
        image::ImageFormat::Png,
        image::DynamicImage::new_rgb8(20, 10),
    );
    assert_eq!(
        image_size_after_load(
            "<img src='https://example.com/a.png' width=600 height=300 style='display:block'>",
            &wide,
            false
        ),
        (400.0, 200.0)
    );
}

#[test]
fn lines_break_where_chromium_breaks_them() {
    // Between two ASCII characters, Chromium breaks only where its table
    // allows: not after a slash, so a path stays whole, but after a hyphen
    // between digits, so a date may wrap. An inline element's padding adds
    // no opportunity, and text that may break anywhere keeps UAX #14.
    for (style, text, lines) in [
        ("", "a/b/c", 1.0),
        ("", "2026-09-10", 3.0),
        ("", "a/<span style='padding:0 2px'>b</span>/c", 1.0),
        ("word-break:break-all", "a/b/c", 3.0),
    ] {
        let doc = document(&format!(
            "<p id='p' style='margin:0;width:1px;font:10px/20px sans-serif;{style}'>{text}</p>"
        ));
        close(node(&doc, "#p").final_layout().size.height, 20.0 * lines);
    }
}

#[test]
fn table_border_attributes_draw_borders_as_blink_does() {
    // `bordercolor` makes the table's border and its cells' borders solid in
    // that colour, where they were outset and inset bevels.
    let mut doc = document(
        "<table border=2 bordercolor='#ff0000' cellspacing=4><tr><td style='width:20px;height:20px'></td></tr></table>",
    );
    let pixels = paint(&mut doc);
    let red = |pixel: &[u8; 4]| *pixel == [255, 0, 0, 255];
    assert_eq!(bounds_where(&pixels, red), Some((0, 0, 33, 33)));
    let cell_edge = (15 * 400 + 6) * 4;
    assert_eq!(&pixels[cell_edge..cell_edge + 4], &[255, 0, 0, 255]);

    // `frame=void` hides the table's own border, and `rules=rows` draws lines
    // between rows only, in the table's border colour.
    let mut doc = document(
        "<table border=3 frame=void rules=rows style='color:rgb(0,0,255)'>
         <tr><td style='width:20px;height:10px'></td></tr>
         <tr><td style='width:20px;height:10px'></td></tr></table>",
    );
    let pixels = paint(&mut doc);
    let (x0, y0, x1, y1) = bounds_where(&pixels, |pixel| pixel[2] > 128 && pixel[0] < 128).unwrap();
    assert_eq!((x0, x1), (0, 19));
    assert!(
        y0 == y1 && (9..=11).contains(&y0),
        "one rule between the rows: {y0}..{y1}"
    );

    // Cells take the table's border colour, not their own text colour.
    let mut doc = document(
        "<table border=1 style='border-color:rgb(0,160,0)'><tr>
         <td style='width:20px;height:20px;color:rgb(0,0,255)'></td></tr></table>",
    );
    let pixels = paint(&mut doc);
    assert!(bounds_where(&pixels, |pixel| pixel[2] > 64 && pixel[2] > pixel[1]).is_none());
    assert!(
        bounds_where(&pixels, |pixel| pixel[1] > 64
            && pixel[0] < 64
            && pixel[2] < 64)
        .is_some()
    );
}

#[test]
fn wide_tables_share_spare_width_in_proportion_to_content() {
    // A 300px table whose auto columns want 100px, 50px and nothing gives
    // them 200px, 100px and none, as Chromium does (CSS Tables 3 §3.9.3),
    // where grid tracks would each grow by 50px.
    let doc = document(
        "<table width=300 cellspacing=0><tr>
         <td id=a><div style='width:100px;height:5px'></div></td>
         <td id=b><div style='width:50px;height:5px'></div></td>
         <td id=c></td></tr></table>",
    );
    close(node(&doc, "#a").final_layout().size.width, 200.0);
    close(node(&doc, "#b").final_layout().size.width, 100.0);
    close(node(&doc, "#c").final_layout().size.width, 0.0);
}

#[test]
fn tables_without_columns_have_no_spacing() {
    // As in Blink, an empty `<table cellspacing=10>` is only its border.
    let doc = document("<table id=t cellspacing=10 style='border:2px solid'><tr></tr></table>");
    let size = node(&doc, "#t").final_layout().size;
    close(size.width, 4.0);
    close(size.height, 4.0);
}

#[test]
fn a_selection_paints_the_line_breaks_it_selects() {
    // As in Blink, a line whose end the selection goes past ends in a box as
    // wide as a space, which shows that its line break is selected: a
    // selection going on into the next paragraph reaches further right than
    // one that ends with the first.
    let right_edge = |into_next: bool| {
        let mut doc = document(
            "<p id=a style='margin:0;font:20px/30px sans-serif'>ab</p>
             <p id=b style='margin:0;font:20px/30px sans-serif'>cd</p>",
        );
        let a = doc.query_selector("#a").unwrap().unwrap();
        let b = doc.query_selector("#b").unwrap().unwrap();
        if into_next {
            doc.set_text_selection(a, 0, b, 1);
        } else {
            doc.set_text_selection(a, 0, a, 2);
        }
        let pixels = paint(&mut doc);
        let first_line = &pixels[..400 * 30 * 4];
        bounds_where(first_line, |pixel| *pixel == [180, 213, 255, 255])
            .unwrap()
            .2
    };
    let (ending, going_on) = (right_edge(false), right_edge(true));
    assert!(going_on >= ending + 3, "{ending} {going_on}");
}

#[test]
fn highlighted_text_paints_as_blink_paints_find_matches() {
    // Matches are yellow and the active one orange, as tall as the text
    // rather than the line, and their text is black whatever its colour.
    let mut doc = document(
        "<p id=p style='margin:0;font:20px/40px sans-serif;color:rgb(255,255,255);background:rgb(0,0,128)'>one two</p>",
    );
    let p = doc.query_selector("#p").unwrap().unwrap();
    doc.set_text_highlights(vec![
        blitz_dom::TextHighlight {
            node: p,
            range: 0..3,
            active: false,
        },
        blitz_dom::TextHighlight {
            node: p,
            range: 4..7,
            active: true,
        },
    ]);
    let pixels = paint(&mut doc);
    let yellow = bounds_where(&pixels, |pixel| *pixel == [255, 255, 0, 255]).unwrap();
    let orange = bounds_where(&pixels, |pixel| *pixel == [255, 150, 50, 255]).unwrap();
    assert!(yellow.2 < orange.0, "{yellow:?} {orange:?}");
    assert!(yellow.3 - yellow.1 < 30, "{yellow:?}");
    let any_inside = |test: &dyn Fn(&[u8]) -> bool| {
        (yellow.1..=yellow.3).any(|y| {
            (yellow.0..=yellow.2).any(|x| {
                let i = (y * 400 + x) * 4;
                test(&pixels[i..i + 4])
            })
        })
    };
    assert!(any_inside(&|pixel| pixel[..3].iter().all(|&c| c < 60)));
    assert!(!any_inside(&|pixel| pixel[..3].iter().all(|&c| c > 200)));
}

#[test]
fn text_beside_a_highlight_stays_wherever_its_line_is() {
    // Only the match changes, also in a line that is centered, set to the
    // right or lower than its text.
    for style in [
        "",
        "text-align:center",
        "text-align:right",
        "direction:rtl",
        "text-align:justify;text-align-last:justify",
        "line-height:0;padding:40px 0",
    ] {
        let mut doc = document(&format!(
            "<p id=p style='margin:0;font:20px/30px sans-serif;{style}'>one two six</p>"
        ));
        let p = node(&doc, "#p").id;
        let plain = paint(&mut doc);
        doc.set_text_highlights(vec![blitz_dom::TextHighlight {
            node: p,
            range: 4..7,
            active: true,
        }]);
        let marked = paint(&mut doc);
        let mark = bounds_where(&marked, |pixel| *pixel == [255, 150, 50, 255]).unwrap();
        // The text left and right of the match.
        for columns in [0..mark.0 - 1, mark.2 + 2..400] {
            let ink = |pixels: &[u8]| -> Vec<u8> {
                let rows = pixels.as_chunks::<{ 400 * 4 }>().0.iter();
                rows.flat_map(|row| &row[columns.start * 4..columns.end * 4])
                    .copied()
                    .collect()
            };
            let (before, after) = (ink(&plain), ink(&marked));
            assert!(before.iter().any(|&value| value < 100), "{style}");
            assert!(before == after, "{style}: {columns:?}");
        }
    }
}

#[test]
fn cell_percentage_padding_resolves_against_the_table() {
    // As in Blink, a cell's percentage padding is a share of the table's
    // content width, not of its own column, so MJML's hero spacer cell with
    // `padding-bottom: 70%` is as tall as 70% of the table.
    let doc = document(
        "<table style='width:400px;border-collapse:collapse'><tr>
         <td id=a style='width:0.01%;padding-bottom:70%'></td><td>Hero</td></tr></table>",
    );
    close(node(&doc, "#a").final_layout().size.height, 280.0);
    // An auto-width table resolves it against the width it takes.
    let doc = document(
        "<table style='border-spacing:0'><tr>
         <td id=b style='padding-bottom:50%'><div style='width:200px'></div></td></tr></table>",
    );
    close(node(&doc, "#b").final_layout().size.height, 100.0);
}

#[test]
fn legacy_word_break_lets_long_words_break_in_narrow_columns() {
    // Browsers read the `word-break: break-word` that email templates put on
    // their cells as `overflow-wrap: anywhere`, so a long word doesn't hold
    // its column open. Stylo drops the keyword outside Gecko.
    let doc = document(
        "<table style='width:200px;border-spacing:0'><tr><td style='width:50%'>a</td>
         <td id=c style='width:50%;word-break:break-word;font:10px monospace'>xxxxxxxxxxxxxxxxxxxxxxxxxxxxxx</td>
         </tr></table>",
    );
    close(node(&doc, "#c").final_layout().size.width, 100.0);
}

#[test]
fn images_that_wont_load_lay_out_with_their_alt_text() {
    // As browsers lay out an image they can't show, one that the embedder
    // blocks or that fails to decode takes the room of its alt text, on one
    // line or wrapped inside a width it is given. An empty alt takes no room.
    let images = std::sync::Arc::new(HeldImages::default());
    let mut doc = HtmlDocument::from_html(
        "<style>body{margin:0} img{display:block;font:20px/30px sans-serif}</style>
         <img id=a src='https://example.com/a.png' alt='Weekly header'>
         <img id=b src='https://example.com/b.png' alt=''>
         <img id=c src='https://example.com/c.png' alt='Hero' style='width:100%'>
         <img id=d src='https://example.com/d.png' alt='Broken'>
         <img id=e src='https://example.com/e.png' alt='Weekly header' style='width:80px'>",
        DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            net_provider: Some(images.clone()),
            ..Default::default()
        },
    );
    doc.resolve(0.0);
    for (url, handler) in images.0.lock().unwrap().drain(..) {
        if url.ends_with("d.png") {
            handler.bytes(url, blitz_traits::net::Bytes::from_static(b"not an image"));
        }
    }
    for url in ["a", "b", "c", "e"] {
        doc.fail_image(&format!("https://example.com/{url}.png"));
    }
    doc.resolve(0.0);
    let size = |selector| node(&doc, selector).final_layout().size;
    assert!(size("#a").width > 60.0, "{:?}", size("#a"));
    close(size("#a").height, 30.0);
    assert_eq!((size("#b").width, size("#b").height), (0.0, 0.0));
    close(size("#c").width, 400.0);
    close(size("#c").height, 30.0);
    assert!(size("#d").width > 30.0, "{:?}", size("#d"));
    close(size("#d").height, 30.0);
    close(size("#e").width, 80.0);
    close(size("#e").height, 60.0);
}

#[test]
fn rules_and_bevels_paint_as_blink_paints_them() {
    // Blink shades an `inset`, `outset`, `groove` or `ridge` border whose
    // colour is `currentcolor` from rgb(238, 238, 238), except on tables and
    // their parts, so a default `<hr>` is pale. `<hr noshade>` fills with
    // Blink's dark gray, `color` with the colour, and `size` sets the height.
    let mut doc = document(
        "<style>body{margin:0} hr{margin:0 0 10px}</style>
         <hr id=a>
         <hr id=b noshade size=4>
         <hr id=c color=red size=1>
         <hr id=d size=6>
         <table id=t style='border:2px outset;border-spacing:0;color:rgb(0,0,255)'>
         <tr><td style='width:20px;height:10px;padding:0'></td></tr></table>",
    );
    let pixels = paint(&mut doc);
    let pixel = |x: usize, y: f32| {
        let i = (y as usize * 400 + x) * 4;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    };
    let top = |selector| node(&doc, selector).final_layout().location.y;
    let height = |selector| node(&doc, selector).final_layout().size.height;

    assert_eq!(pixel(100, top("#a")), [154, 154, 154, 255]);
    assert_eq!(pixel(100, top("#a") + 1.0), [238, 238, 238, 255]);
    close(height("#b"), 4.0);
    assert_eq!(pixel(100, top("#b") + 2.0), [128, 128, 128, 255]);
    close(height("#c"), 1.0);
    assert_eq!(pixel(100, top("#c")), [255, 0, 0, 255]);
    close(height("#d"), 6.0);
    // The table's bevel keeps its text colour: blue, darker at the bottom.
    let bottom = top("#t") + height("#t") - 1.0;
    let [r, g, b, _] = pixel(10, bottom);
    assert!(
        r == 0 && g == 0 && (150..200).contains(&b),
        "{:?}",
        [r, g, b]
    );
}

#[test]
fn text_shadows_paint_beneath_their_text() {
    // As in browsers, a shadow is the text drawn again, offset, beneath the
    // line's text, the first of a list on top, and it shadows the text's
    // decorations too.
    let mut doc = document(
        "<style>body{margin:0;font:bold 60px/80px sans-serif}</style>
         <div style='text-shadow:0 0 0 rgb(255,0,0)'>H</div>
         <div style='text-shadow:5px 5px 0 rgb(255,0,0), 5px 5px 0 rgb(0,0,255)'>H</div>
         <div style='font-size:20px;line-height:30px;text-decoration:underline;
                     text-shadow:0 8px 0 rgb(0,160,0)'>&nbsp;&nbsp;&nbsp;</div>",
    );
    let pixels = paint(&mut doc);
    let count = |rows: std::ops::Range<usize>, test: &dyn Fn(&[u8; 4]) -> bool| {
        pixels[rows.start * 400 * 4..rows.end * 400 * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| test(pixel))
            .count()
    };
    // The canvas is transparent, so colours must be opaque to count.
    let red = |p: &[u8; 4]| p[3] > 200 && p[0] > 200 && p[1] < 60 && p[2] < 60;
    let blue = |p: &[u8; 4]| p[3] > 200 && p[2] > 200 && p[0] < 60 && p[1] < 60;
    let black = |p: &[u8; 4]| p[3] > 200 && p[0] < 30 && p[1] < 30 && p[2] < 30;
    // A shadow right under its text is covered by it.
    assert!(count(0..80, &black) > 100);
    assert_eq!(count(0..80, &red), 0);
    // The first shadow covers the second.
    assert!(count(80..160, &red) > 100);
    assert_eq!(count(80..160, &blue), 0);
    // The underline's shadow lies 8px under it.
    let row_of = |color: [u8; 4]| {
        (160..300).find(|&y| {
            pixels[y * 400 * 4..(y + 1) * 400 * 4]
                .as_chunks::<4>()
                .0
                .contains(&color)
        })
    };
    let underline = row_of([0, 0, 0, 255]).expect("underline");
    assert_eq!(row_of([0, 160, 0, 255]), Some(underline + 8));
}

#[test]
fn lists_number_and_place_their_markers_as_browsers_do() {
    use blitz_dom::node::Marker;
    // `start`, `reversed`, `value` and `type` number and style a list as the
    // HTML standard and Blink do, in the predefined counter styles, and an
    // outside marker keeps the space after its `.`, so `1.` ends a space
    // before the item's content as in browsers.
    let mut doc = document(
        "<style>body{margin:0;font:16px/20px sans-serif;color:#000}
         ol,ul{margin:0;padding-left:40px}</style>
         <ol reversed><li id=a>a</li><li>b</li><li>c</li></ol>
         <ol start=-1 type=I><li>x</li><li id=b>y</li><li id=c value=4>z</li><li id=d>w</li></ol>
         <ul type=SQUARE><li id=e>s</li></ul>
         <ol><li type=a id=f>t</li><li style='list-style-type:hebrew' id=g>u</li></ol>
         <ol id=h><li>x</li></ol>",
    );
    let marker = |selector| {
        node(&doc, selector)
            .element_data()
            .unwrap()
            .list_item_data
            .as_ref()
            .map(|data| data.marker.clone())
    };
    let string = |text: &str| Some(Marker::String(text.to_string()));
    assert_eq!(marker("#a"), string("3. "));
    // Roman numerals start at 1, so 0 is decimal.
    assert_eq!(marker("#b"), string("0. "));
    assert_eq!(marker("#c"), string("IV. "));
    assert_eq!(marker("#d"), string("V. "));
    assert_eq!(marker("#e"), Some(Marker::Char('▪')));
    assert_eq!(marker("#f"), string("a. "));
    assert_eq!(marker("#g"), string("2. "));

    let pixels = paint(&mut doc);
    let list = node(&doc, "#h").final_layout();
    let (y0, y1) = (
        list.location.y as usize,
        (list.location.y + list.size.height) as usize,
    );
    let marker_end = (0..40)
        .rev()
        .find(|&x| (y0..y1).any(|y| pixels[(y * 400 + x) * 4 + 3] > 128))
        .expect("marker ink");
    assert!(marker_end < 36, "the marker ends at {marker_end}");
}

#[test]
fn a_br_that_clears_floats_starts_the_next_line_below_them() {
    // As in browsers, `<br clear>` moves the line after it below the floats
    // it clears, and the block grows to hold it. A trailing one only adds the
    // clearance, so the block ends with its float.
    let doc = document(
        "<style>body{margin:0;font:16px/20px sans-serif} .f{float:left;width:40px;height:50px}</style>
         <div id=a style='width:300px'><div class=f></div>beside<br clear=all>after</div>
         <div id=b style='width:300px'><div class=f></div>beside<br clear=right>still beside</div>
         <div id=c style='width:300px'><div class=f></div>trailing<br clear=ALL></div>",
    );
    let height = |selector| node(&doc, selector).final_layout().size.height;
    // The line after the `<br>` starts below the 50px float.
    close(height("#a"), 70.0);
    // Nothing floats on the right, so both lines stay beside the float.
    close(height("#b"), 40.0);
    close(height("#c"), 50.0);
}

#[test]
fn background_attributes_set_background_images() {
    // A table's, a table part's or the body's `background` attribute is a
    // background image, resolved against the document's URL like Blink's.
    let images = std::sync::Arc::new(HeldImages::default());
    let mut doc = HtmlDocument::from_html(
        "<body background='https://example.com/body.png'><table background='table.png'><tr>
         <td background=' cell.png '>a</td><td background=''>b</td></tr></table></body>",
        DocumentConfig {
            viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
            base_url: Some("https://example.com/mail/".to_string()),
            net_provider: Some(images.clone()),
            ..Default::default()
        },
    );
    doc.resolve(0.0);
    let mut requested: Vec<String> = images
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|(url, _)| url.clone())
        .collect();
    requested.sort();
    assert_eq!(
        requested,
        [
            "https://example.com/body.png",
            "https://example.com/mail/cell.png",
            "https://example.com/mail/table.png",
        ]
    );
}

#[test]
fn a_line_that_breaks_at_a_soft_hyphen_ends_with_a_hyphen() {
    // As in browsers, a line broken at a soft hyphen shows a hyphen, while
    // one broken at a `<wbr>` shows nothing more.
    let mut doc = document(
        "<style>body{margin:0;font:20px/30px monospace;color:#000} div{width:70px}</style>
         <div>aaaa&shy;bbbb</div><div>aaaa<wbr>bbbb</div>",
    );
    let pixels = paint(&mut doc);
    let ink_end = |rows: std::ops::Range<usize>| {
        (0..400)
            .rev()
            .find(|&x| rows.clone().any(|y| pixels[(y * 400 + x) * 4 + 3] > 128))
            .expect("ink")
    };
    let hyphenated = ink_end(0..30);
    let broken = ink_end(60..90);
    assert!(hyphenated > broken + 5, "{hyphenated} vs {broken}");
}

#[test]
fn images_without_a_usable_source_lay_out_with_their_alt_text() {
    // An image whose `src` is missing, empty or doesn't resolve (here a
    // relative URL in a document without a base) is broken, as browsers
    // treat it, so it takes the room of its alt text. With an empty alt it
    // takes none.
    let doc = document(
        "<style>body{margin:0} img{display:block;font:20px/30px sans-serif}</style>
         <img id=a alt='Logo'><img id=b src='' alt='Logo'>
         <img id=c src='images/logo.png' alt='Logo'><img id=d src='' alt=''>",
    );
    let size = |selector| node(&doc, selector).final_layout().size;
    for selector in ["#a", "#b", "#c"] {
        assert!(
            size(selector).width > 30.0,
            "{selector} {:?}",
            size(selector)
        );
        close(size(selector).height, 30.0);
    }
    assert_eq!((size("#d").width, size("#d").height), (0.0, 0.0));
}

#[test]
fn percentage_columns_share_auto_tables_as_blink_does() {
    // An auto-width table whose columns all have percentages is as wide as
    // its widest column needs at its percentage, within its room, as Blink
    // estimates it, and the columns share it in proportion to their
    // percentages, spare width included.
    let doc = document(
        "<style>body{margin:0;font:16px/20px sans-serif} table{border-spacing:0} div div{height:10px}</style>
         <div style='width:400px'><table><tr><td id=a style='width:87.5%'>a long line of
         text that is wider than the table can be at its widest</td></tr></table></div>
         <table id=b><tr><td width='50%'><div style='width:40px'></div></td></tr></table>
         <table><tr><td id=c1 width='30%'><div style='width:30px'></div></td>
         <td id=c2 width='30%'><div style='width:30px'></div></td></tr></table>
         <table><tr><td id=d1 width='25%'><div style='width:50px'></div></td>
         <td id=d2 width='75%'><div style='width:30px'></div></td></tr></table>",
    );
    let width = |selector| node(&doc, selector).final_layout().size.width;
    close(width("#a"), 400.0);
    close(width("#b"), 80.0);
    close(width("#c1"), 50.0);
    close(width("#c2"), 50.0);
    close(width("#d1"), 50.0);
    close(width("#d2"), 150.0);
}

#[test]
fn cells_fill_their_columns_and_ignore_percentage_max_widths() {
    // As in Blink, a cell always fills its column: a length `max-width` only
    // limits what the cell asks of the column, and a percentage one is
    // ignored.
    let doc = document(
        "<style>body{margin:0;font:16px/20px sans-serif} table{border-spacing:0}</style>
         <table style='width:400px'><tr><td id=a style='width:200px;max-width:33.333%'>a</td>
         <td>b</td></tr></table>
         <table><tr><td id=b style='max-width:100px'>a length max-width keeps this
         cell within a hundred pixels</td><td>b</td></tr></table>
         <table style='width:400px'><tr><td id=c style='max-width:100px'>short</td>
         <td style='width:50px'>b</td></tr></table>",
    );
    let width = |selector| node(&doc, selector).final_layout().size.width;
    close(width("#a"), 200.0);
    close(width("#b"), 100.0);
    close(width("#c"), 350.0);
}

#[test]
fn an_inline_that_holds_a_block_splits_around_it() {
    // As in browsers (CSS 2.1 section 9.2.1.1), the block sits between the
    // inline content before and after it, and the inline's parts share lines
    // with that content: text before a link and the link's text before the
    // block share a line, as do its text after the block and a `<br>` after
    // the link. The link's padding and border stay on its own lines, and a
    // `<br>` right after a link that holds only a block makes an empty line,
    // where the link keeps the box of the block.
    let doc = document(
        "<style>body{font:20px/30px sans-serif} .c{width:300px} .b{height:50px}</style>
         <div class=c id=c1><a href='#'><div class=b id=b1></div>tail</a><br>text</div>
         <div class=c id=c2>before <a href='#'>link <div class=b id=b2></div>tail</a> after</div>
         <div class=c id=c3><a href='#' style='padding:0 10px;border:2px solid blue'><div class=b id=b3></div></a>text</div>
         <div class=c id=c4><span>a <a href='#'>b <div class=b id=b4></div> c</a> d</span> e</div>
         <div class=c id=c5><a href='#' id=a5><div class=b id=b5></div></a><br>text</div>",
    );
    let layout = |selector| *node(&doc, selector).final_layout();
    close(layout("#b1").location.y, 0.0);
    close(layout("#c1").size.height, 110.0);
    for (block, container) in [("#b2", "#c2"), ("#b3", "#c3"), ("#b4", "#c4")] {
        close(layout(block).location.y, 30.0);
        close(layout(container).size.height, 110.0);
    }
    close(layout("#b3").location.x, 0.0);
    close(layout("#b3").size.width, 300.0);
    close(layout("#c5").size.height, 110.0);
    close(layout("#a5").size.height, 50.0);
}

#[test]
fn each_part_of_a_split_inline_has_its_own_line_box() {
    // Hit testing and selection find a text's line box through its layout
    // parent, which for a link's text before the block is the anonymous
    // block before it, and for its text after the block the one after it.
    let doc = document(
        "<div id=c style='width:300px'>before <a id=a href='#'>link <div id=b>block</div>tail</a> after</div>",
    );
    let children = node(&doc, "#c").layout_children.borrow().clone().unwrap();
    assert_eq!(children.len(), 3);
    let text = |id| {
        let node = doc.get_node(id).unwrap();
        let layout = node.element_data().unwrap().inline_layout_data.as_ref();
        layout.unwrap().text.trim().to_string()
    };
    assert_eq!(text(children[0]), "before link");
    assert_eq!(children[1], node(&doc, "#b").id);
    assert_eq!(text(children[2]), "tail after");
    let link = node(&doc, "#a");
    let root_of = |id| doc.get_node(id).unwrap().inline_root_ancestor().unwrap().id;
    assert_eq!(root_of(link.children[0]), children[0]);
    assert_eq!(root_of(link.children[2]), children[2]);
}

#[test]
fn restyling_a_split_inline_lays_out_both_of_its_parts() {
    let mut doc = document(
        "<div id=c style='width:300px;font:20px/30px sans-serif'><a id=a href='#'>link<div id=b style='height:50px'></div>tail</a></div>",
    );
    close(node(&doc, "#b").final_layout().location.y, 30.0);
    close(node(&doc, "#c").final_layout().size.height, 110.0);
    let link = node(&doc, "#a").id;
    doc.set_style_property(link, "line-height", "60px");
    doc.resolve(0.0);
    close(node(&doc, "#b").final_layout().location.y, 60.0);
    close(node(&doc, "#c").final_layout().size.height, 170.0);
}

#[test]
fn a_split_inline_has_its_edges_only_where_it_starts_and_ends() {
    // As in browsers, the block cuts the link's box: its left border is on
    // the line before the block, its right border on the line after it, and
    // no border goes around the block.
    let mut doc = document(
        "<style>body{font:20px/30px sans-serif}</style><div style='width:300px'><a href='#'
         style='padding:0 10px;border:2px solid #00f'><div style='height:50px;background:#f00'></div></a>text</div>",
    );
    let pixels = paint(&mut doc);
    let at = |x: usize, y: usize| <[u8; 4]>::try_from(&pixels[(y * 400 + x) * 4..][..4]).unwrap();
    assert_eq!(at(0, 15), [0, 0, 255, 255], "start edge before the block");
    assert_ne!(at(11, 15), [0, 0, 255, 255], "cut after the start");
    assert_eq!(at(1, 55), [255, 0, 0, 255], "the block without a border");
    assert_eq!(at(11, 95), [0, 0, 255, 255], "end edge after the block");
    assert_ne!(at(0, 95), [0, 0, 255, 255], "cut before the end");
}

#[test]
fn an_inline_table_sits_on_its_first_rows_baseline() {
    // As in Blink, a row's baseline is its baseline-aligned cells' first
    // baseline, and without one, as with the `middle` cells of most tables,
    // the bottom of the row, so the line's descent goes below the table. A
    // table's `valign` sets its own `vertical-align`, as in Blink.
    let doc = document(
        "<style>body{font:20px/30px sans-serif} table{display:inline-table;border-spacing:0}</style>
         <div id=a><table id=ta><tr><td>First<br>Second</td></tr></table></div>
         <div id=b><table id=tb><tr><td style='vertical-align:baseline'>First<br>Second</td></tr></table></div>
         <div id=c><table id=tc valign=top><tr><td>First<br>Second</td></tr></table></div>",
    );
    let layout = |selector| *node(&doc, selector).final_layout();
    for table in ["#ta", "#tb", "#tc"] {
        close(layout(table).size.height, 60.0);
    }
    assert!(layout("#a").size.height > 63.0, "{:?}", layout("#a").size);
    close(layout("#b").size.height, 60.0);
    close(layout("#c").size.height, 60.0);
}

#[test]
fn an_inline_tables_baseline_is_below_its_captions() {
    let doc = document(
        "<style>body{font:20px/30px sans-serif} table{display:inline-table;border-spacing:0}</style>
         <div id=a style='font:40px/60px sans-serif'>x <table id=t style='font:20px/30px sans-serif'>
         <caption>Caption</caption><tr><td style='vertical-align:baseline'>A</td></tr></table></div>",
    );
    // The row's baseline is the table's, 30px below its top here, so the
    // table's top is at the top of the line, which the caption fills.
    close(node(&doc, "#t").final_layout().location.y, 0.0);
}

#[test]
fn a_table_is_never_narrower_than_its_captions() {
    // As in Blink, a caption's min-content width, here its longest word, is
    // a minimum of the table's width, so the caption doesn't break inside
    // its words to fit columns that are narrower.
    let doc = document(
        "<style>body{font:20px/30px sans-serif} table{border-spacing:0}</style>
         <table id=t><caption>Wide caption</caption><tr><td>A</td></tr></table>
         <div id=w style='display:inline-block'>caption</div>",
    );
    let table = node(&doc, "#t").final_layout().size.width;
    let word = node(&doc, "#w").final_layout().size.width;
    assert!(table >= word - 0.5, "{table} < {word}");
}

#[test]
fn fixed_layout_columns_share_the_table_as_blink_does() {
    // As in Blink, percentages with their cells' padding scale down to fit
    // the table, length and percentage columns scale up to fill it when no
    // auto column takes the rest, and length columns wider than the table
    // widen it (CSS 2.1 section 17.5.2.1).
    let doc = document(
        "<style>table{width:400px;table-layout:fixed;border-spacing:0}</style>
         <table><tr><td id=a1 style='width:25%;padding-right:16px;border-right:1px solid'></td>
         <td id=b1 style='width:75%;padding-left:16px'></td></tr></table>
         <table><tr><td id=a2 style='width:100px'></td><td id=b2 style='width:100px'></td></tr></table>
         <table><tr><td id=a3 style='width:100px'></td><td id=b3></td><td id=c3></td></tr></table>
         <table id=t4><tr><td style='width:300px'></td><td style='width:200px'></td></tr></table>
         <table><tr><td id=a5 style='width:20%'></td><td id=b5 style='width:30%'></td></tr></table>
         <table><tr><td id=a6 style='width:100px'></td><td id=b6 style='width:50%'></td><td id=c6></td></tr></table>",
    );
    let width = |selector| node(&doc, selector).final_layout().size.width;
    for (selector, expected) in [
        ("#a1", 108.1),
        ("#b1", 291.9),
        ("#a2", 200.0),
        ("#b2", 200.0),
        ("#a3", 100.0),
        ("#b3", 150.0),
        ("#c3", 150.0),
        ("#t4", 500.0),
        ("#a5", 160.0),
        ("#b5", 240.0),
        ("#a6", 100.0),
        ("#b6", 200.0),
        ("#c6", 100.0),
    ] {
        close(width(selector), expected);
    }
}

#[test]
fn an_auto_table_widens_to_its_columns_within_its_container() {
    // As in browsers, a table narrower than its columns' minimums widens to
    // them. Only where they would overflow its container do text-only cells
    // break their words instead, once the table takes all the room it has.
    let doc = document(
        "<style>body{font:16px/20px sans-serif} html,body{overflow-wrap:break-word}
         table{border-spacing:0}</style>
         <div style='width:400px'><table id=a style='width:60px'><tr><td>Alimentari</td>
         <td>Riuniti</td></tr></table></div>
         <div style='width:100px'><table id=b style='width:60px'><tr><td>Alimentari</td>
         <td>Riuniti</td></tr></table></div>
         <span id=w style='display:inline-block'>Alimentari</span>",
    );
    let width = |selector| node(&doc, selector).final_layout().size.width;
    assert!(
        width("#a") > width("#w") + 20.0,
        "{} {}",
        width("#a"),
        width("#w")
    );
    assert!(width("#a") < 400.0, "{}", width("#a"));
    close(width("#b"), 100.0);
}

#[test]
fn collapsed_borders_follow_the_rows_below_a_caption() {
    // A caption above the table moves its rows down, and the borders the
    // table paints for them in the collapsing model go with them.
    let mut doc = document(
        "<table style='border-collapse:collapse'><caption style='height:40px'></caption>
         <tr><td style='border:2px solid #00f;width:50px;height:20px'></td></tr></table>",
    );
    let pixels = paint(&mut doc);
    let blue = |y: usize| pixels[(y * 400 + 25) * 4..][..4] == [0, 0, 255, 255];
    let rows: Vec<usize> = (0..80).filter(|&y| blue(y)).collect();
    assert!(
        !rows.is_empty() && rows.iter().all(|&y| y >= 39),
        "{rows:?}"
    );
}

#[test]
fn a_details_lays_out_its_summary_first_and_hides_the_rest_while_closed() {
    // As its shadow tree has it in browsers, a closed `<details>` shows only
    // its summary, text included, and an open one shows its summary first,
    // wherever it is, and everything else after it in one block.
    let doc = document(
        "<style>body{font:16px/20px sans-serif}</style>
         <details id=a><summary id=s>Sum</summary>Hidden bare text</details>
         <details id=b open>Before <summary id=t>Sum</summary> after</details>",
    );
    let layout = |selector| *node(&doc, selector).final_layout();
    close(layout("#a").size.height, layout("#s").size.height);
    close(layout("#t").location.y, 0.0);
    close(layout("#b").size.height, layout("#t").size.height + 20.0);
}

#[test]
fn empty_inline_elements_make_no_line_and_keep_their_blocks_sizes() {
    // A line box with only an empty inline element and white space that
    // collapses away is a zero-height line box (CSS 2.1 section 9.4.2), so
    // margins collapse through it, and a block that holds one keeps its own
    // size, as a spacer with an anchor or an empty span in it does.
    let doc = document(
        "<style>body{font:16px/20px sans-serif} ul{margin:16px 0}
         h1{margin:21px 0;font-size:32px;line-height:38px}</style>
         <ul id=u><li>x</li></ul>
         <a name=x></a>
         <h1 id=h>Title</h1>
         <div id=a style='height:20px'><span></span></div>
         <div id=b style='min-height:30px'><a name=y></a></div>",
    );
    let layout = |selector| *node(&doc, selector).final_layout();
    let list = layout("#u");
    close(
        layout("#h").location.y,
        list.location.y + list.size.height + 21.0,
    );
    close(layout("#a").size.width, 400.0);
    close(layout("#a").size.height, 20.0);
    close(layout("#b").size.height, 30.0);
}

#[test]
fn a_line_with_only_an_atomic_inline_without_height_keeps_its_strut() {
    // An image, inline block or inline table is in-flow content even when it
    // has no height (CSS 2.1 section 9.4.2), so its line is as tall as the
    // block's line height, as in browsers.
    let doc = document(
        "<style>div{font:50px/1 sans-serif}</style>
         <div id=a><img width=20 height=0 src='images/spacer.gif'></div>
         <div id=b><span style='display:inline-block'></span></div>",
    );
    close(node(&doc, "#a").final_layout().size.height, 50.0);
    close(node(&doc, "#b").final_layout().size.height, 50.0);
}

#[test]
fn lang_matches_the_nearest_language_by_extended_filtering() {
    // An element's language is its own `lang` or its nearest ancestor's, which
    // `:lang()` matches by RFC 4647 extended filtering (Selectors 4 section
    // 7.2), so a regional German matches `:lang(de)`, and an empty language
    // matches nothing, as in browsers.
    let doc = document(
        "<style>div{height:10px} :lang(de){width:100px} p:lang(fr){width:200px}</style>
         <div id=a lang=de-CH></div>
         <div id=b lang=en></div>
         <div lang=fr><p id=c></p></div>
         <div lang=de style='width:300px'><div id=d lang=''></div></div>",
    );
    let width = |selector| node(&doc, selector).final_layout().size.width;
    close(width("#a"), 100.0);
    close(width("#b"), 400.0);
    close(width("#c"), 200.0);
    close(width("#d"), 300.0);
}

#[test]
fn superscripts_and_subscripts_shift_as_far_as_in_blink() {
    // Blink and WebKit raise `vertical-align: super` by a third of the
    // parent's font size and lower `sub` by a fifth of it, each plus a pixel,
    // so these lines are 26.3 and 24.2 pixels tall in Chrome.
    let doc = document(
        "<style>p{margin:0;font:16px/20px sans-serif}</style>
         <p id=a>x<span style='vertical-align:super'>y</span></p>
         <p id=b>x<span style='vertical-align:sub'>y</span></p>",
    );
    close(node(&doc, "#a").final_layout().size.height, 26.3);
    close(node(&doc, "#b").final_layout().size.height, 24.2);
}

#[test]
fn shrink_to_fit_widths_keep_their_fractions_and_lines() {
    // A float is as wide as its content to the fraction, as in browsers,
    // where Blitz rounded it up to a whole pixel, and content that just fits
    // stays on one line (upstream #1375 and #1449).
    let doc = document(
        "<div id=f style='float:left'><span id=a style='display:inline-block;width:10.25px;height:5px'></span><span id=b style='display:inline-block;width:20.5px;height:5px'></span></div>",
    );
    let width = node(&doc, "#f").unrounded_layout().size.width;
    assert!((width - 30.75).abs() < 0.01, "{width} != 30.75");
    let a = node(&doc, "#a").unrounded_layout().location;
    let b = node(&doc, "#b").unrounded_layout().location;
    assert_eq!(a.y, b.y);
    assert!((b.x - 10.25).abs() < 0.01, "{} != 10.25", b.x);
}

#[test]
fn a_fixed_table_with_a_percentage_width_fills_the_box_around_it() {
    // Blink makes a fixed-layout table with a percentage width a million
    // pixels wide at its max-content size, so a float or an auto-width table
    // around one takes all the room it has, as the columns around SendGrid's
    // image wrappers do on phones, whatever the images' sizes.
    let doc = document(
        "<div id=f style='float:left'><table style='table-layout:fixed;width:100%'><tr><td><div style='width:10px;height:10px'></div></td></tr></table></div>
         <div style='clear:both'></div>
         <table id=t><tr><td><table style='table-layout:fixed;width:100%'><tr><td><div style='width:10px;height:10px'></div></td></tr></table></td></tr></table>",
    );
    close(node(&doc, "#f").final_layout().size.width, 400.0);
    close(node(&doc, "#t").final_layout().size.width, 400.0);
}

#[test]
fn a_fixed_size_inline_block_keeps_its_baseline_when_its_cell_is_measured() {
    // An inline block whose styles fix its size sits on its text's baseline
    // when a table measures its cell, as it does when laid out, so the row is
    // as tall as the line, 32 pixels as in Chrome. It sat on its bottom edge
    // while measured, which made the row about 8 pixels taller.
    let doc = document(
        "<style>table{border-spacing:0} span{display:inline-block;width:32px;height:32px;line-height:32px;font-size:16px}</style>
         <table id=t><tr><td><div style='font:15px/1.65 sans-serif'><span>A</span></div></td></tr></table>",
    );
    close(node(&doc, "#t").final_layout().size.height, 32.0);
}

#[test]
fn a_block_level_replaced_element_shrinks_with_its_column() {
    // A replaced element whose `max-width` is a percentage adds nothing to
    // its column's minimum width (CSS Sizing 3 section 5.2.2) when it is
    // block-level as when it is inline, as in Chrome, so a table column
    // holding a `display: block` image can shrink on a narrow screen. An
    // image showing its alt text keeps its width, as a broken one in Chrome.
    let doc = document(
        "<style>table{border-spacing:0}</style>
         <table style='width:1px'><tr><td id=a><canvas style='display:block;width:48px;max-width:100%'></canvas></td></tr></table>
         <table style='width:1px'><tr><td id=b><canvas style='display:block;width:48px'></canvas></td></tr></table>
         <table style='width:1px'><tr><td id=c><img alt='editorialista' style='display:block;width:48px;max-width:100%'></td></tr></table>",
    );
    close(node(&doc, "#a").final_layout().size.width, 1.0);
    close(node(&doc, "#b").final_layout().size.width, 48.0);
    close(node(&doc, "#c").final_layout().size.width, 48.0);
}

#[test]
fn percentage_columns_share_the_whole_table_in_proportion() {
    // The percentage columns of a table with a set width and no other
    // columns share all of its width in proportion to their percentages, as
    // in browsers, also when the percentages fall short of 100% or a column's
    // content outgrows its percentage. Part of the table was left empty.
    let doc = document(
        "<table width=300 cellspacing=0><tr><td id=a width='40%'>a</td><td id=b width='40%'>b</td></tr></table>
         <table width=300 cellspacing=0><tr><td id=c width='75%'>c</td><td id=d width='25%'><div style='width:120px'></div></td></tr></table>",
    );
    close(node(&doc, "#a").final_layout().size.width, 150.0);
    close(node(&doc, "#b").final_layout().size.width, 150.0);
    close(node(&doc, "#c").final_layout().size.width, 180.0);
    close(node(&doc, "#d").final_layout().size.width, 120.0);
}

#[test]
fn an_inline_block_of_blocks_sits_on_its_last_line() {
    // An inline block's baseline is that of its last line box (CSS 2.1
    // section 10.8.1), also when its lines are in block children, so a
    // one-line inline block beside a three-line one lines up with the last
    // line, as in browsers, in a table cell too. Taffy's block layout reports
    // a first baseline only, so it lined up with the first.
    let doc = document(
        "<style>body{font:16px/20px sans-serif} p{margin:0} .c{display:inline-block;width:150px}</style>
         <div><div class=c><p>One</p><p>Two</p><p>Three</p></div><div id=b class=c><p>Only one</p></div></div>
         <table cellspacing=0><tr><td id=t><div class=c><p>One</p><p>Two</p><p>Three</p></div><div id=c class=c><p>Only one</p></div></td></tr></table>",
    );
    close(node(&doc, "#b").final_layout().location.y, 40.0);
    close(node(&doc, "#c").final_layout().location.y, 40.0);
    close(node(&doc, "#t").final_layout().size.height, 60.0);
}

#[test]
fn a_preserved_tab_advances_to_its_tab_stop_and_copies_as_a_tab() {
    // A preserved tab advances to the next multiple of `tab-size` columns
    // (CSS Text 3 section 4.2), which in the monospace font `<pre>` has is
    // that many spaces, so it is as wide as them, and copies as the tab. It
    // was drawn as a missing glyph.
    let mut doc = document(
        "<style>pre{display:inline-block;margin:0}</style>
         <div><pre id=a>ab\tc</pre></div>
         <div><pre id=b>ab      c</pre></div>
         <div><pre id=c style='tab-size:4'>ab\tc</pre></div>
         <div><pre id=d>ab  c</pre></div>",
    );
    let width = |doc: &HtmlDocument, selector| node(doc, selector).final_layout().size.width;
    close(width(&doc, "#a"), width(&doc, "#b"));
    close(width(&doc, "#c"), width(&doc, "#d"));
    let a = doc.query_selector("#a").unwrap().unwrap();
    let len = doc
        .get_node(a)
        .unwrap()
        .element_data()
        .unwrap()
        .inline_layout_data
        .as_ref()
        .unwrap()
        .text
        .len();
    doc.set_text_selection(a, 0, a, len);
    assert_eq!(doc.get_selected_text().as_deref(), Some("ab\tc"));
}

#[test]
fn the_root_or_body_background_covers_the_canvas_once() {
    // The root element's background, or the body's when the root has none,
    // is the canvas background (CSS Backgrounds 3 section 2.11): it covers
    // the body's margins and the canvas below the root's box, is tiled from
    // the root's box, and isn't painted again in the element's own box.
    let tile = image::RgbaImage::from_fn(10, 10, |x, _| {
        image::Rgba(if x < 5 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 255, 255]
        })
    });
    let png = encoded(
        image::ImageFormat::Png,
        image::DynamicImage::ImageRgba8(tile),
    );
    let paint = |html: &str| {
        let images = std::sync::Arc::new(HeldImages::default());
        let mut doc = HtmlDocument::from_html(
            html,
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                net_provider: Some(images.clone()),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        for (url, handler) in images.0.lock().unwrap().drain(..) {
            handler.bytes(url, blitz_traits::net::Bytes::copy_from_slice(&png));
        }
        doc.resolve(0.0);
        render_to_buffer::<VelloCpuImageRenderer, _>(
            |scene| blitz_paint::paint_scene(scene, &mut doc, 1.0, 400, 300, 0, 0),
            400,
            300,
        )
    };
    let at = |pixels: &[u8], x: usize, y: usize| -> [u8; 4] {
        pixels[(y * 400 + x) * 4..][..4].try_into().unwrap()
    };
    let (red, blue) = ([255, 0, 0, 255], [0, 0, 255, 255]);

    let pixels = paint(
        "<body style='margin:12px;background:url(https://example.com/tile.png)'>
         <div style='height:50px'></div></body>",
    );
    assert_eq!(at(&pixels, 2, 2), red);
    assert_eq!(at(&pixels, 7, 2), blue);
    assert_eq!(at(&pixels, 2, 250), red);
    // Tiled from the root's box at 0, not the body's at 12
    assert_eq!(at(&pixels, 10, 20), red);
    assert_eq!(at(&pixels, 15, 20), blue);

    // A root background keeps the body's in the body's box
    let pixels = paint(
        "<html style='background:url(https://example.com/tile.png)'>
         <body style='margin:20px;background:#0f0'><div style='height:50px'></div></body></html>",
    );
    assert_eq!(at(&pixels, 2, 2), red);
    assert_eq!(at(&pixels, 30, 30), [0, 255, 0, 255]);
    assert_eq!(at(&pixels, 2, 250), red);

    // A translucent root background is painted once
    let pixels = paint(
        "<html style='background:rgba(255,0,0,0.5)'><body><div style='height:50px'></div></body></html>",
    );
    let alpha = at(&pixels, 5, 5)[3];
    assert!((126..=130).contains(&alpha), "{alpha}");
}

#[test]
fn ex_and_cap_come_from_the_glyphs_when_the_font_does_not_give_them() {
    // A font whose OS/2 table is version 1, as DejaVu's is, gives no x-height
    // or cap height. As in browsers, `ex` and `cap` then measure the top of
    // its "x" and "H", which match the values this font gives. They were half
    // an em and the ascent.
    let font = include_bytes!(
        "../../../resources/fonts/google-sans-flex/GoogleSansFlex-VariableFont_slnt,wdth,wght.ttf"
    );
    let tables = usize::from(u16::from_be_bytes([font[4], font[5]]));
    let os2 = (0..tables)
        .map(|index| &font[12 + 16 * index..28 + 16 * index])
        .find(|record| &record[..4] == b"OS/2")
        .unwrap();
    let os2 = u32::from_be_bytes(os2[8..12].try_into().unwrap()) as usize;
    let mut version_1 = font.to_vec();
    version_1[os2..os2 + 2].copy_from_slice(&1u16.to_be_bytes());
    let widths = |font: Vec<u8>| {
        let mut font_ctx = blitz_dom::FontContext::default();
        font_ctx.collection.register_fonts(font.into(), None);
        let mut doc = HtmlDocument::from_html(
            "<div id=ex style=\"font:20px 'Google Sans Flex';width:10ex\"></div>
             <div id=cap style=\"font:20px 'Google Sans Flex';width:10cap\"></div>",
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                font_ctx: Some(font_ctx),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        let width = |selector| node(&doc, selector).final_layout().size.width;
        (width("#ex"), width("#cap"))
    };
    let (ex, cap) = widths(font.to_vec());
    let (glyph_ex, glyph_cap) = widths(version_1);
    close(ex, 102.0);
    close(glyph_ex, ex);
    close(glyph_cap, cap);
}

#[test]
fn style_text_keeps_its_character_references() {
    // A style element holds raw text, so its character references stay as
    // written, as in browsers. `&gt;` is not a child combinator and `&amp;`
    // in an attribute selector doesn't match the decoded attribute, so only
    // the last rule applies.
    let doc = document(
        "<style>div &gt; #a{width:10px}#b[title='x&amp;y']{width:20px}#c{width:30px}</style>
         <div><p id='a'>a</p></div><p id='b' title='x&amp;y'>b</p><p id='c'>c</p>",
    );
    let width = |selector| node(&doc, selector).final_layout().size.width;
    close(width("#a"), 400.0);
    close(width("#b"), 400.0);
    close(width("#c"), 30.0);
}

#[test]
fn a_box_in_a_padded_line_is_hit_where_it_is_painted() {
    // A button's table laid out in the line of a padded cell, as Cloudflare's
    // mail has it, was hit one padding right of and below where it's painted.
    let doc = document(
        "<table style='border-spacing:0'><tr><td id='cell' style='padding:30px 40px'>
         <table id='button' style='display:inline-block;border-spacing:0'><tr>
         <td id='label' style='width:100px;height:30px'></td></tr></table></td></tr></table>",
    );
    let hits = |x: f32, y: f32, selector: &str| {
        let mut id = doc.hit(x, y).map(|hit| hit.node_id);
        while let Some(node) = id.and_then(|id| doc.get_node(id)) {
            if node.id == self::node(&doc, selector).id {
                return true;
            }
            id = node.parent;
        }
        false
    };
    let at = node(&doc, "#label").absolute_position(0.0, 0.0);
    close(at.x, 40.0);
    close(at.y, 30.0);
    assert!(hits(at.x + 2.0, at.y + 2.0, "#label"));
    assert!(hits(at.x + 98.0, at.y + 28.0, "#label"));
    // Past the right edge is the cell around the button.
    assert!(!hits(at.x + 110.0, at.y + 15.0, "#button"));
    assert!(hits(at.x + 110.0, at.y + 15.0, "#cell"));
}

#[test]
fn a_details_closed_again_leaves_no_box_pointing_at_a_freed_block() {
    // An open `<details>` lays out its content in an anonymous block, and
    // closing it again frees that block. The content it held, as GitHub's
    // notification in #1035 had it, kept the freed block as its layout parent,
    // so walking up its containing blocks panicked.
    let mut doc = document(
        "<details id=d><summary>AI Summary:</summary><br>
         <p id=p><strong>Setup:</strong> one</p>
         <table><tr><td id=c>Idle</td><td>3.5 ms</td></tr></table></details>",
    );
    let details = doc.query_selector("#d").unwrap().unwrap();
    doc.mutate()
        .set_attribute(details, blitz_dom::qual_name!("open"), "");
    doc.resolve(0.0);
    assert!(node(&doc, "#c").final_layout().size.height > 0.0);
    doc.mutate()
        .clear_attribute(details, blitz_dom::qual_name!("open"));
    doc.resolve(0.0);

    let mut ids = Vec::new();
    doc.visit(|id, _| ids.push(id));
    for id in ids {
        let node = doc.get_node(id).unwrap();
        if let Some(parent) = node.layout_parent.get() {
            assert!(
                doc.get_node(parent).is_some(),
                "{id:?} points at freed {parent:?}"
            );
        }
        if node.is_element() {
            node.absolute_position(0.0, 0.0);
        }
    }
    assert_eq!(node(&doc, "#p").layout_parent.get(), None);
}

/// Open and close the `<details id=d>` of `html`, then walk up the containing
/// blocks of `#i`, as the reader does for an element with a background image.
fn open_and_close_then_place_inner(html: &str) {
    let mut doc = document(html);
    let details = doc.query_selector("#d").unwrap().unwrap();
    doc.mutate()
        .set_attribute(details, blitz_dom::qual_name!("open"), "");
    doc.resolve(0.0);
    doc.mutate()
        .clear_attribute(details, blitz_dom::qual_name!("open"));
    doc.resolve(0.0);
    let inner = node(&doc, "#i");
    if let Some(parent) = inner.layout_parent.get() {
        assert!(
            doc.get_node(parent).is_some(),
            "#i points at freed {parent:?}"
        );
    }
    inner.absolute_position(0.0, 0.0);
}

#[test]
fn a_details_closed_again_frees_no_parent_of_display_contents_children() {
    // The section's inline content is laid out by its anonymous slot, which
    // takes the children of a `display: contents` element as its own.
    open_and_close_then_place_inner(
        "<details id=d><summary>s</summary><span style='display:contents'>
         <span id=i style='background-image:url(x.png)'>t</span></span></details>",
    );
}

#[test]
fn a_details_closed_again_frees_no_parent_of_a_split_elements_content() {
    // An inline element that holds a block is split around it (0026), and the
    // content of each part is laid out directly by the part's anonymous block.
    open_and_close_then_place_inner(
        "<details id=d><summary>s</summary><span><b id=i style='background-image:url(x.png)'>a</b>
         <div>b</div></span></details>",
    );
}

#[test]
fn a_details_closed_again_frees_no_parent_of_a_split_elements_pseudo() {
    // A split element's `::before` is one of its boxes in the first part (0026).
    let mut doc = document(
        "<style>#s::before{content:'x';background-image:url(x.png)}</style>
         <details id=d><summary>s</summary><span id=s>a<div>b</div></span></details>",
    );
    let details = doc.query_selector("#d").unwrap().unwrap();
    doc.mutate()
        .set_attribute(details, blitz_dom::qual_name!("open"), "");
    doc.resolve(0.0);
    doc.mutate()
        .clear_attribute(details, blitz_dom::qual_name!("open"));
    doc.resolve(0.0);
    let before = node(&doc, "#s").before().expect("#s has a ::before");
    let before = doc.get_node(before).unwrap();
    if let Some(parent) = before.layout_parent.get() {
        assert!(
            doc.get_node(parent).is_some(),
            "::before points at freed {parent:?}"
        );
    }
    before.absolute_position(0.0, 0.0);
}

/// `html` laid out in a window of `(view_w, view_h)` CSS pixels, with
/// `image_bytes` for each of its images.
fn document_with_image(
    html: &str,
    image_bytes: &[u8],
    limits: blitz_dom::net::ImageDecodeLimits,
    (view_w, view_h): (u32, u32),
    scale: f32,
) -> HtmlDocument {
    let images = std::sync::Arc::new(HeldImages::default());
    let (dev_w, dev_h) = (
        (view_w as f32 * scale).round() as u32,
        (view_h as f32 * scale).round() as u32,
    );
    let mut doc = HtmlDocument::from_html(
        html,
        DocumentConfig {
            viewport: Some(Viewport::new(dev_w, dev_h, scale, ColorScheme::Light)),
            net_provider: Some(images.clone()),
            image_decode_limits: Some(limits),
            ..Default::default()
        },
    );
    doc.resolve(0.0);
    for (url, handler) in images.0.lock().unwrap().drain(..) {
        handler.bytes(url, blitz_traits::net::Bytes::copy_from_slice(image_bytes));
    }
    doc.resolve(0.0);
    doc
}

fn render_with_limits(
    html: &str,
    image_bytes: &[u8],
    limits: blitz_dom::net::ImageDecodeLimits,
    view: (u32, u32),
    scale: f32,
) -> (Vec<u8>, usize) {
    let mut doc = document_with_image(html, image_bytes, limits, view, scale);
    let (dev_w, dev_h) = doc.viewport().window_size;
    let strip_count = doc
        .query_selector("#target")
        .ok()
        .flatten()
        .and_then(|id| doc.get_node(id))
        .and_then(|node| node.element_data())
        .and_then(|el| {
            el.raster_image_data()
                .map(|img| img.strips.len())
                .or_else(|| {
                    el.background_images
                        .first()
                        .and_then(|bg| bg.as_ref())
                        .and_then(|bg| match &bg.image {
                            blitz_dom::node::ImageData::Raster(img) => Some(img.strips.len()),
                            _ => None,
                        })
                })
        })
        .unwrap_or(0);
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut doc, f64::from(scale), dev_w, dev_h, 0, 0),
        dev_w,
        dev_h,
    );
    (pixels, strip_count)
}

#[test]
fn tall_png_and_jpeg_strips_paint_without_seams_at_fractional_scales() {
    let unbroken = decode_limits();
    let stripped = blitz_dom::net::ImageDecodeLimits {
        strip_rows: 64,
        ..unbroken
    };

    // High-contrast dark gradient over white backdrop exposes both 1px white
    // conflation gaps and bilinear discontinuities across strip boundaries.
    let gradient = image::RgbImage::from_fn(48, 200, |x, y| {
        image::Rgb([12 + (x as u8), 18 + ((y * 80 / 200) as u8), 90])
    });
    for format in [image::ImageFormat::Png, image::ImageFormat::Jpeg] {
        let bytes = encoded(format, image::DynamicImage::ImageRgb8(gradient.clone()));
        for (css_w, scale) in [(73, 1.0_f32), (31, 1.0), (59, 1.5)] {
            let html = format!(
                "<body style='margin:0;background:#fff'>\
                 <img id='target' src='https://cdn.example/tall' \
                 style='display:block;width:{css_w}px'></body>"
            );
            let (actual, strips) = render_with_limits(&html, &bytes, stripped, (140, 340), scale);
            let (reference, ref_strips) =
                render_with_limits(&html, &bytes, unbroken, (140, 340), scale);
            assert!(strips >= 4, "{format:?} strips: {strips}");
            assert_eq!(ref_strips, 1);
            let max_diff = actual
                .iter()
                .zip(&reference)
                .map(|(&a, &b)| a.abs_diff(b))
                .max()
                .unwrap_or(0);
            assert!(
                max_diff <= 1,
                "{format:?} width={css_w} scale={scale}: seam diff {max_diff}"
            );
        }
    }

    // Translucent PNG must neither leak unblended white nor double-composite a
    // darker seam row where two strips meet.
    let translucent = image::RgbaImage::from_pixel(48, 200, image::Rgba([20, 60, 180, 128]));
    let png = encoded(
        image::ImageFormat::Png,
        image::DynamicImage::ImageRgba8(translucent),
    );
    let html = "<body style='margin:0;background:#fff'>\
                <img id='target' src='https://cdn.example/alpha.png' \
                style='display:block;width:67px'></body>";
    let (actual, strips) = render_with_limits(html, &png, stripped, (100, 320), 1.0);
    let (reference, _) = render_with_limits(html, &png, unbroken, (100, 320), 1.0);
    assert!(strips >= 4);
    let max_diff = actual
        .iter()
        .zip(&reference)
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap_or(0);
    assert!(max_diff <= 1, "translucent strip seam diff {max_diff}");

    // Repeated CSS background-image with multiple horizontal strips matches an
    // unbroken background texture across tile and strip boundaries, including
    // fractional HiDPI tile heights (149 * 1.5 = 223.5 device px).
    let periodic = image::RgbImage::from_fn(48, 200, |x, y| {
        let wave = if y < 100 { y } else { 199 - y };
        image::Rgb([12 + (x as u8), 18 + ((wave * 80 / 100) as u8), 90])
    });
    let bg_bytes = encoded(
        image::ImageFormat::Png,
        image::DynamicImage::ImageRgb8(periodic),
    );
    let bg_html = "<body style='margin:0;background:#fff'>\
                   <div id='target' style='width:90px;height:310px;\
                   background-image:url(https://cdn.example/bg.png);\
                   background-size:53px 149px;background-repeat:repeat'></div></body>";
    for scale in [1.0_f32, 1.5] {
        let (actual, strips) = render_with_limits(bg_html, &bg_bytes, stripped, (100, 320), scale);
        let (reference, ref_strips) =
            render_with_limits(bg_html, &bg_bytes, unbroken, (100, 320), scale);
        assert!(strips >= 4);
        assert_eq!(ref_strips, 1);
        let max_diff = actual
            .iter()
            .zip(&reference)
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap_or(0);
        assert!(
            max_diff <= 1,
            "background strip seam diff {max_diff} at {scale}"
        );
    }

    // Near-zero repeated background-size on a multi-strip image must not hang.
    let tiny_bg = "<body style='margin:0;background:#fff'>\
                   <div id='target' style='width:90px;height:90px;\
                   background-image:url(https://cdn.example/bg.png);\
                   background-size:53px 0.0001px;background-repeat:repeat'></div></body>";
    let (_, strips) = render_with_limits(tiny_bg, &bg_bytes, stripped, (100, 100), 1.0);
    assert!(strips >= 4);
}

/// How many images a window of 100 x 40 pixels paints, scrolled to `y`.
fn painted_images(doc: &mut HtmlDocument, y: f64) -> usize {
    doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y });
    let mut scene = anyrender::Scene::default();
    blitz_paint::paint_scene(&mut scene, doc, 1.0, 100, 40, 0, 0);
    scene
        .commands
        .iter()
        .filter(|command| {
            matches!(command, anyrender::recording::RenderCommand::Fill(fill)
                if matches!(fill.brush, anyrender::Paint::Image(_)))
        })
        .count()
}

#[test]
fn only_the_strips_in_view_are_painted() {
    let limits = blitz_dom::net::ImageDecodeLimits {
        strip_rows: 64,
        ..decode_limits()
    };
    let png = encoded(
        image::ImageFormat::Png,
        image::DynamicImage::new_rgb8(48, 620),
    );
    let painted = |html: &str, y: f64| {
        let html = format!("<body style='margin:0'>{html}<p style='height:900px'></p></body>");
        let mut doc = document_with_image(&html, &png, limits, (100, 40), 1.0);
        painted_images(&mut doc, y)
    };
    // Ten strips of 62 rows each.
    let image = "<img src='https://cdn.example/tall' style='display:block'>";
    assert_eq!(painted(image, 0.0), 1);
    assert_eq!(painted(image, 300.0), 2);
    assert_eq!(painted(image, 580.0), 1);
    // A blur brings rows from outside the window into it.
    let blurred = format!("<div style='filter:blur(80px)'>{image}</div>");
    assert_eq!(painted(&blurred, 300.0), 10);
    // Turned a quarter around its middle, it lies across the window.
    let turned = image.replace("block", "block;transform:rotate(90deg)");
    let across = painted(&turned, 290.0);
    assert!((1..10).contains(&across), "{across}");
    // Of thirty repeats, those in view.
    let repeated = "<div style='width:90px;height:18600px;\
                    background:url(https://cdn.example/bg.png)'></div>";
    assert_eq!(painted(repeated, 6200.0 + 300.0), 2);
    assert_eq!(painted(repeated, 6200.0 - 20.0), 2);
}

#[test]
fn small_repeats_of_a_tall_image_are_painted_far_down() {
    // More repeats than are painted at once.
    let png = encoded(
        image::ImageFormat::Png,
        image::DynamicImage::new_rgb8(8, 2000),
    );
    let html = "<body style='margin:0;background:#fff'>\
                <div style='width:100px;height:9000px;\
                background:url(https://cdn.example/bg.png) 0 0/8px 10px'></div></body>";
    let mut doc = document_with_image(html, &png, decode_limits(), (100, 40), 1.0);
    assert!(painted_images(&mut doc, 8000.0) > 0);
}

#[test]
fn repeats_of_a_tall_image_meet_on_one_pixel() {
    // At 1.25, a repeat is 127.5 pixels high. Computed from the rows of the
    // image, its end can come out a hair lower than the start of the next one,
    // and round to the pixel before.
    let png = encoded(
        image::ImageFormat::Png,
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            8,
            7480,
            image::Rgba([10, 20, 160, 128]),
        )),
    );
    for top in [0, 3, 10] {
        let html = format!(
            "<body style='margin:0;background:#fff'>\
             <div id='target' style='width:80px;height:1500px;margin-top:{top}px;\
             background:url(https://cdn.example/bg.png) 0 0/80px 102px'></div></body>"
        );
        let view = (80, 1400);
        let (pixels, strips) = render_with_limits(&html, &png, decode_limits(), view, 1.25);
        assert_eq!(strips, 8);
        let row = |y: usize| &pixels[(y * 100 + 50) * 4..][..4];
        let inside = row(60);
        assert!(inside[0] < 200, "{inside:?}");
        for y in top as usize * 5 / 4 + 1..1750 {
            assert_eq!(row(y), inside, "row {y}, {top} px down");
        }
    }
}

#[test]
fn a_turned_tall_image_shows_nothing_between_its_strips() {
    let limits = blitz_dom::net::ImageDecodeLimits {
        strip_rows: 64,
        ..decode_limits()
    };
    let png = encoded(
        image::ImageFormat::Png,
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            60,
            400,
            image::Rgb([10, 20, 160]),
        )),
    );
    // In its size, and at a third of it.
    for (angle, width) in [(7, 60), (90, 60), (187, 60), (7, 20), (120, 20)] {
        let height = width * 400 / 60;
        let html = format!(
            "<body style='margin:0;background:#fff'>\
             <img id='target' src='https://cdn.example/tall' \
             style='display:block;position:absolute;width:{width}px;height:{height}px;\
             left:{}px;top:{}px;transform:rotate({angle}deg)'></body>",
            200 - width / 2,
            200 - height / 2,
        );
        let (pixels, strips) = render_with_limits(&html, &png, limits, (400, 400), 1.0);
        assert_eq!(strips, 7);
        // Along the middle of the image, from near one end to the other.
        let (sin, cos) = f64::from(angle).to_radians().sin_cos();
        for along in 10 - height / 2..height / 2 - 10 {
            let along = f64::from(along);
            let x = (200.0 - along * sin) as usize;
            let y = (200.0 + along * cos) as usize;
            let pixel = &pixels[(y * 400 + x) * 4..][..4];
            assert_eq!(
                pixel,
                [10, 20, 160, 255],
                "{along} along, {width} wide, turned {angle}"
            );
        }
    }
}

#[test]
fn a_tall_image_is_not_decoded_for_a_closed_document() {
    let limits = blitz_dom::net::ImageDecodeLimits {
        target_pixels: 1000,
        ..decode_limits()
    };
    let png = encoded(
        image::ImageFormat::Png,
        image::DynamicImage::new_rgb8(8, 2000),
    );
    for close in [false, true] {
        let images = std::sync::Arc::new(HeldImages::default());
        let abort = blitz_traits::net::AbortController::default();
        let mut doc = HtmlDocument::from_html(
            "<img id='target' src='https://cdn.example/tall'>\
             <p style='background:url(https://cdn.example/bg.png)'></p>\
             <div style='content:url(https://cdn.example/content.png)'></div>",
            DocumentConfig {
                viewport: Some(Viewport::new(100, 100, 1.0, ColorScheme::Light)),
                net_provider: Some(images.clone()),
                image_decode_limits: Some(limits),
                abort_signal: Some(abort.signal.clone()),
                ..Default::default()
            },
        );
        doc.resolve(0.0);
        if close {
            abort.abort();
        }
        let held: Vec<_> = images.0.lock().unwrap().drain(..).collect();
        assert_eq!(held.len(), 3);
        for (url, handler) in held {
            handler.bytes(url, blitz_traits::net::Bytes::copy_from_slice(&png));
        }
        doc.resolve(0.0);
        let image = doc.query_selector("#target").unwrap().unwrap();
        let image = doc.get_node(image).unwrap().element_data().unwrap();
        assert_eq!(image.raster_image_data().is_none(), close);
        let paragraph = doc.query_selector("p").unwrap().unwrap();
        let paragraph = doc.get_node(paragraph).unwrap().element_data().unwrap();
        let background = paragraph.background_images[0].as_ref().unwrap();
        assert_eq!(
            !matches!(background.image, blitz_dom::node::ImageData::Raster(_)),
            close
        );
        let content = doc.query_selector("div").unwrap().unwrap();
        let content = doc.get_node(content).unwrap().element_data().unwrap();
        assert_eq!(!content.has_loaded_content_image(), close, "content: url()");
    }
}

#[test]
fn table_calc_survives_restyle() {
    let cases = [
        (
            "fixed table width calc + color restyle",
            "<table class='t' style='table-layout:fixed;width:calc(100% - 2rem)'>\
             <tr><td class='c'>a</td></tr></table>",
            ".t { color: rgba(230,231,236,1) !important } .c { color: rgba(230,231,236,1) !important }",
        ),
        (
            "fixed table margin calc + color restyle",
            "<table class='t' style='table-layout:fixed;width:100%;margin-left:calc(10% + 4px)'>\
             <tr><td class='c'>a</td></tr></table>",
            ".t { color: rgba(230,231,236,1) !important; margin-left: calc(20% + 8px) !important }",
        ),
        (
            "fixed table cell width/padding calc + color restyle",
            "<table class='t' style='table-layout:fixed;width:100%'>\
             <tr><td class='c' style='width:calc(100% - 2rem);padding:calc(1% + 4px)'>a</td></tr></table>",
            ".c { color: rgba(230,231,236,1) !important }",
        ),
        (
            "auto table width/padding/margin calc + color restyle",
            "<table class='t' style='width:calc(100% - 2rem);padding:calc(1% + 4px);margin:calc(2% + 2px)'>\
             <tr><td class='c' style='width:calc(50% - 10px);margin:calc(1% + 2px)'>a</td></tr></table>",
            ".t { color: rgba(230,231,236,1) !important } .c { color: rgba(230,231,236,1) !important }",
        ),
    ];
    for (name, html, css) in cases {
        let mut doc = document(html);
        doc.resolve(0.0);
        doc.add_user_agent_stylesheet(blitz_dom::UserAgentStylesheet::parse(css));
        doc.resolve(0.0);
        // Reuse freed chunks so a dangling calc pointer fails loudly.
        let _junk: Vec<Vec<u8>> = (0..256).map(|_| vec![0xfeu8; 48]).collect();
        let _junk2: Vec<Vec<u8>> = (0..256).map(|_| vec![0xfeu8; 64]).collect();
        let _junk3: Vec<Vec<u8>> = (0..256).map(|_| vec![0xfeu8; 96]).collect();
        doc.set_viewport(Viewport::new(500, 400, 1.0, ColorScheme::Dark));
        doc.resolve(0.0);
        assert!(
            node(&doc, ".t").final_layout().size.width > 0.0,
            "{name} should lay out cleanly"
        );
    }

    // Changing a table's `margin-left` also rebuilds its layout context.
    let mut doc = document(
        "<table class='t' style='table-layout:fixed;width:100%;margin-left:calc(10% + 4px)'>\
         <tr><td>a</td></tr></table>",
    );
    doc.set_viewport(Viewport::new(500, 400, 1.0, ColorScheme::Light));
    doc.resolve(0.0);
    close(node(&doc, ".t").final_layout().margin.left, 54.0);
    doc.add_user_agent_stylesheet(blitz_dom::UserAgentStylesheet::parse(
        ".t { margin-left: calc(20% + 8px) !important }",
    ));
    doc.resolve(0.0);
    close(node(&doc, ".t").final_layout().margin.left, 108.0);
}

#[test]
fn z_index_box_is_clipped_by_overflow_hidden_and_rounded_corners() {
    // Issue #2233: a box with position: relative and z-index inside an
    // overflow: hidden ancestor must be clipped to the ancestor's padding box
    // and rounded corners.
    let mut doc = document(
        "<div style='overflow:hidden;width:200px;height:30px;background:rgb(221,221,221)'>
           <div style='position:relative;z-index:1;width:150px;height:60px;background:rgb(204,51,51)'></div>
         </div>",
    );
    let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut doc, 1.0, 400, 300, 0, 0),
        400,
        300,
    );
    let red = [204, 51, 51, 255];
    let (top, bottom) = rows_with(&pixels, red).expect("red box should be visible inside outer");
    assert!(
        bottom - top <= 31,
        "z-indexed child overflowed its 30px overflow:hidden parent (red rows {top}..={bottom})"
    );

    // Rounded corners on the overflow: hidden ancestor must also clip the z-indexed child.
    let mut rounded = document(
        "<div style='overflow:hidden;width:100px;height:100px;border-radius:40px;background:rgb(255,255,255)'>
           <div style='position:relative;z-index:1;width:100px;height:100px;background:rgb(204,51,51)'></div>
         </div>",
    );
    let rounded_pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut rounded, 1.0, 200, 200, 0, 0),
        200,
        200,
    );
    let outer_loc = node(&rounded, "div").final_layout().location;
    let corner_x = outer_loc.x as usize + 2;
    let corner_y = outer_loc.y as usize + 2;
    let center_x = outer_loc.x as usize + 50;
    let center_y = outer_loc.y as usize + 50;
    let rows = rounded_pixels.as_chunks::<4>().0;
    assert_eq!(rows[center_y * 200 + center_x], red, "center should be red");
    assert_ne!(
        rows[corner_y * 200 + corner_x],
        red,
        "rounded corner should clip the z-indexed child"
    );

    // A position: absolute; z-index: 1 box whose containing block is outside a
    // non-positioned overflow: hidden ancestor must NOT be clipped by it.
    let mut escaped = document(
        "<div style='overflow:hidden;width:200px;height:30px;background:rgb(221,221,221)'>
           <div style='position:absolute;top:0;left:0;z-index:1;width:150px;height:60px;background:rgb(204,51,51)'></div>
         </div>",
    );
    let escaped_pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut escaped, 1.0, 400, 300, 0, 0),
        400,
        300,
    );
    let (esc_top, esc_bottom) =
        rows_with(&escaped_pixels, red).expect("absolute child should be visible");
    assert!(
        esc_bottom - esc_top >= 55,
        "absolute child whose containing block is outside overflow:hidden should not be clipped (red rows {esc_top}..={esc_bottom})"
    );

    // Negative z-index inside an overflow: hidden box is also clipped.
    let mut neg_z = document(
        "<div style='position:relative;z-index:0'>
           <div style='overflow:hidden;width:200px;height:30px'>
             <div style='position:relative;z-index:-1;width:150px;height:60px;background:rgb(204,51,51)'></div>
           </div>
         </div>",
    );
    let neg_pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, &mut neg_z, 1.0, 400, 300, 0, 0),
        400,
        300,
    );
    let (neg_top, neg_bottom) =
        rows_with(&neg_pixels, red).expect("negative z-index child should be visible");
    assert!(
        neg_bottom - neg_top <= 31,
        "negative z-index child overflowed its 30px overflow:hidden parent (red rows {neg_top}..={neg_bottom})"
    );
}

/// Pages with a box that is cut off by the ones around it, `Z` being its
/// `z-index`. Nothing else overlaps the box, so the index changes nothing.
const CUT_OFF_PAGES: [&str; 11] = [
    "<div class=cut><div class=box style='z-index:Z'>text</div></div>",
    "<div class=cut style='border-radius:20px'><div class=box style='z-index:Z'>text</div></div>",
    "<div class=cut style='padding:6px'><div class=box style='z-index:Z'>text</div></div>",
    "<div class=cut style='overflow:visible;contain:paint'><div class=box style='z-index:Z'></div></div>",
    // Each in one of its own, and two in one.
    "<div class=cut><div class=box style='z-index:Z'></div></div><div class=cut><div class=box style='z-index:Z'></div></div>",
    "<div class=cut><div class=small style='z-index:Z'></div><div class=box style='z-index:Z'></div></div>",
    // One in another, and boxes that cut nothing off between them.
    "<div class=cut><p style='margin:5px'></p><div class=cut style='width:60px;height:90px;border-radius:9px'>
       <div style='margin-left:20px'><div class=box style='z-index:Z'></div></div></div>
       <div class=small style='z-index:Z'></div></div>",
    "<div class=cut style='position:relative'><div style='overflow:hidden;width:50px'>
       <div class=small style='position:absolute;left:80px;top:9px;z-index:Z'></div></div></div>",
    "<div class=cut style='position:relative;left:30px'><div class=small style='position:absolute;right:-9px;bottom:-9px;z-index:Z'></div></div>",
    "<table><tr><td class=cut style='max-width:90px'><div class=box style='z-index:Z'></div></td></tr></table>",
    "<div style='opacity:.5'><div class=cut><div class=box style='z-index:Z'></div></div></div>",
];

/// `page` with that `z-index`, and behind its boxes a background only if they
/// are in front of it.
fn cut_off_page(page: &str, z_index: &str, background: &str) -> HtmlDocument {
    document(&format!(
        "<style>.cut{{overflow:hidden;width:120px;height:50px;background:{background}}}
         .box{{position:relative;width:150px;height:80px;background:#c33}}
         .small{{position:relative;width:30px;height:30px;background:#36c}}</style>{}",
        page.replace('Z', z_index)
    ))
}

fn painted_at(doc: &mut HtmlDocument, scale: f32) -> Vec<u8> {
    let (width, height) = ((400.0 * scale) as u32, (300.0 * scale) as u32);
    doc.set_viewport(Viewport::new(width, height, scale, ColorScheme::Light));
    doc.resolve(0.0);
    render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| blitz_paint::paint_scene(scene, doc, scale.into(), width, height, 0, 0),
        width,
        height,
    )
}

#[test]
fn a_z_index_changes_nothing_about_where_a_box_is_cut_off() {
    let border = "<div class=cut style='border:7px solid #080;border-radius:20px'>
        <div class=box style='z-index:Z'></div></div>";
    for page in CUT_OFF_PAGES.into_iter().chain([border]) {
        for (z_index, background) in [("1", "#ddd"), ("-1", "none")] {
            // Behind the border, the box is mixed with it in another order.
            if page == border && z_index == "-1" {
                continue;
            }
            let mut plain = cut_off_page(page, "auto", background);
            let mut indexed = cut_off_page(page, z_index, background);
            for scale in [1.0, 1.5] {
                // The smoothed pixels at round corners are mixed in another
                // order, which rounds them another way.
                let apart = painted_at(&mut plain, scale)
                    .into_iter()
                    .zip(painted_at(&mut indexed, scale))
                    .map(|(plain, indexed)| plain.abs_diff(indexed))
                    .max();
                assert!(
                    apart <= Some(2),
                    "{page} with {z_index} at {scale} is {apart:?} apart"
                );
            }
        }
    }
}

#[test]
fn a_box_with_a_z_index_is_pressed_only_where_it_shows() {
    let pressed = |doc: &HtmlDocument| -> Vec<_> {
        (0..120)
            .step_by(3)
            .flat_map(|y| (0..200).step_by(3).map(move |x| (x as f32, y as f32)))
            .map(|(x, y)| doc.hit(x, y).map(|hit| hit.node_id))
            .collect()
    };
    for page in CUT_OFF_PAGES {
        let plain = cut_off_page(page, "auto", "#ddd");
        let indexed = cut_off_page(page, "1", "#ddd");
        assert!(pressed(&plain) == pressed(&indexed), "{page}");
    }

    // The cut is at the inner edge of a border.
    let doc = cut_off_page(
        "<div class=cut style='border:7px solid #080'><div class=box style='z-index:1'></div></div>",
        "1",
        "#ddd",
    );
    let hit = |x, y| doc.hit(x, y).unwrap().node_id;
    assert_eq!(hit(126.0, 30.0), node(&doc, ".box").id);
    assert_eq!(hit(130.0, 30.0), node(&doc, ".cut").id);
    assert_eq!(hit(60.0, 60.0), node(&doc, ".cut").id);

    // A box that is placed by one further out isn't cut off in between.
    let doc = cut_off_page(
        "<div class=cut><div class=box style='position:absolute;z-index:Z'></div></div>",
        "1",
        "#ddd",
    );
    assert_eq!(doc.hit(60.0, 70.0).unwrap().node_id, node(&doc, ".box").id);
}

#[test]
fn a_box_with_a_z_index_scrolls_in_the_box_that_cuts_it_off() {
    let page = "<div class=cut style='margin:10px;overflow:auto'><div style='height:30px'></div>
        <div class=cut><div class=small style='z-index:Z'></div><div class=box style='z-index:Z'></div></div>
        <div style='height:90px'></div></div>";
    let [mut plain, mut indexed] = ["auto", "1"].map(|z_index| {
        let mut doc = cut_off_page(page, z_index, "#ddd");
        let id = node(&doc, ".cut").id;
        doc.get_node_mut(id).unwrap().scroll_offset_mut().y = 45.0;
        doc
    });
    assert!(painted_at(&mut plain, 1.0) == painted_at(&mut indexed, 1.0));
    for y in 0..80 {
        let at = |doc: &HtmlDocument| doc.hit(40.0, y as f32 + 0.5).map(|hit| hit.node_id);
        assert_eq!(at(&plain), at(&indexed), "at {y}");
    }
}

#[test]
fn boxes_with_a_z_index_share_what_cuts_them_off() {
    use anyrender::recording::RenderCommand;

    let clips = |boxes: usize| {
        let small = "<div class=small style='z-index:1;height:1px'></div>";
        let mut doc = cut_off_page(
            &format!(
                "<div class=cut><div class=cut>{0}</div><div>{0}</div></div>",
                small.repeat(boxes)
            ),
            "1",
            "#ddd",
        );
        let mut scene = anyrender::Scene::default();
        blitz_paint::paint_scene(&mut scene, &mut doc, 1.0, 400, 300, 0, 0);
        let count = |wanted: fn(&RenderCommand) -> bool| {
            scene
                .commands
                .iter()
                .filter(|command| wanted(command))
                .count()
        };
        let clips = count(|command| matches!(command, RenderCommand::PushClipLayer(_)));
        assert_eq!(
            clips + count(|command| matches!(command, RenderCommand::PushLayer(_))),
            count(|command| matches!(command, RenderCommand::PopLayer)),
        );
        clips
    };
    assert_eq!(clips(20), clips(1));
}
