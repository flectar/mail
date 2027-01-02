//! The pictures of layout blocks, the parts of a message being written that keep a layout of
//! their own, such as a signature laid out in a table with a logo beside its text (#549). The
//! composer shows each in its place as the reader would show it.

use super::{
    build_email_font_ctx, content_bottom, content_surface_width, cpu_scene, device_pixels,
    prepare_email_html_at_with_font_ctx,
};
use crate::email_document::ScannedHtml;
use crate::message_appearance::EmailAppearance;
use anyrender::ImageRenderer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_paint::paint_scene_cached;
use blitz_traits::net::{Bytes, NetHandler, NetProvider, Request};
use blitz_traits::shell::Viewport;
use std::sync::Arc;

/// The most rows a block is painted in, which bounds the memory of one. A longer one is
/// painted smaller and shown stretched, so that all of it shows.
const MAX_PICTURE_HEIGHT: u32 = 8_192;
/// How many times as high as it's painted a block shows. The rest is cut off.
const MAX_STRETCH: u32 = 4;
/// The smallest scale at which a block can still be read. One laid out so wide that it would
/// need a smaller one shows as its text.
const MIN_BLOCK_ZOOM: f32 = 0.25;
/// The most that [`content_surface_width`] measures. What is wider would be cut off.
const MAX_BLOCK_WIDTH: f32 = 4096.0;

/// A layout block as the composer shows it.
#[derive(Debug)]
pub(crate) struct LayoutPicture {
    /// Its size in physical pixels.
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// The width and height it's painted in: its size, unless it's too long for that.
    pub(crate) painted: (u32, u32),
    /// Its pixels, premultiplied RGBA, in that width and height.
    pub(crate) pixels: Arc<[u8]>,
}

/// Hands a block the pictures it holds itself as soon as it asks for them, and nothing else:
/// its HTML was cleaned of all other addresses, and nothing is loaded from the web.
pub(super) struct EmbeddedPictures;

impl NetProvider for EmbeddedPictures {
    fn fetch(&self, _document: usize, request: Request, handler: Box<dyn NetHandler>) {
        if request.url.scheme() != "data" {
            return;
        }
        if let Some(bytes) = crate::remote::load_data_image(request.url.as_str()) {
            handler.bytes(request.url.to_string(), Bytes::from(bytes));
        }
    }
}

/// Paints `html`, a layout block's HTML, the way the reader shows a message in a window `width`
/// logical pixels wide at `scale` and zoomed to `zoom`, lined up as `align` says, in `colors`. Its
/// unstyled text is as large as the composer's, as the original below a reply is, and content laid
/// out wider than the window is scaled down to fit it whole. One whose pixels take more than `room`
/// bytes is painted smaller, as a very long one is. One that can't be laid out, or would be too
/// small to read, shows as its text.
pub(crate) fn paint_layout_block(
    html: &str,
    align: &str,
    width: f32,
    scale: f32,
    zoom: f32,
    colors: EmailAppearance,
    room: usize,
) -> Result<LayoutPicture, String> {
    let width = (width / zoom).max(1.0);
    let scale = scale.clamp(0.5, 4.0) * zoom;
    // Zoomed, it has less room and shows as large as before, so it can be read as well.
    let smallest = MIN_BLOCK_ZOOM / zoom;
    let html = if align == "left" {
        format!(
            "<body style=\"margin:0;font-size:{}px\">{html}</body>",
            crate::compose_editor::FONT_SIZE_LOGICAL
        )
    } else {
        format!(
            "<body style=\"margin:0;font-size:{}px\"><div align=\"{align}\" \
             style=\"text-align:{align}\">{html}</div></body>",
            crate::compose_editor::FONT_SIZE_LOGICAL
        )
    };
    let painted = |html: &ScannedHtml, smallest: Option<f32>| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            paint(html, width, scale, colors, room, smallest)
        }))
        .unwrap_or_else(|_| Err("The layout could not be shown".into()))
    };
    let html = ScannedHtml::new(&html);
    painted(&html, Some(smallest)).or_else(|error| {
        tracing::warn!(%error, "layout block shown as its text");
        painted(&ScannedHtml::new(&html.as_text()), None)
    })
}

/// Paints `html`, unless it would need a scale below `smallest`, too small to read.
fn paint(
    html: &ScannedHtml,
    width: f32,
    scale: f32,
    colors: EmailAppearance,
    room: usize,
    smallest: Option<f32>,
) -> Result<LayoutPicture, String> {
    let physical_width = device_pixels(width * scale).max(1);
    let mut email = prepare_email_html_at_with_font_ctx(
        html,
        Some(Arc::new(EmbeddedPictures)),
        (
            physical_width,
            physical_width,
            scale.to_bits(),
            width.to_bits(),
            width.to_bits(),
        ),
        build_email_font_ctx(),
        colors,
        &super::Repeated::default(),
    )?;
    // The pictures it holds came in as it was read.
    email.document.drain_pending_updates();
    let scheme = colors.scheme();
    // As auto-fit does in the reader: measure the authored width at 100%, then lay out the
    // window's width at the scale that fits it.
    email.document.set_viewport(Viewport::new(
        width.ceil() as u32,
        width.ceil() as u32,
        1.0,
        scheme,
    ));
    email.appearance.resolve(&mut email.document);
    let natural = content_surface_width(&email.document, width);
    let zoom = (width / natural.max(1.0)).min(1.0);
    let too_wide = |smallest| zoom < smallest || zoom < 1.0 && natural >= MAX_BLOCK_WIDTH;
    if smallest.is_some_and(too_wide) {
        return Err("The layout is too wide to be read".into());
    }
    let mut painted_scale = scale * zoom;
    email.document.set_viewport(Viewport::new(
        physical_width,
        physical_width,
        painted_scale,
        scheme,
    ));
    email.appearance.resolve(&mut email.document);
    let whole = (content_bottom(&email.document) * painted_scale).ceil() as u32;
    let height = whole.clamp(1, MAX_PICTURE_HEIGHT * MAX_STRETCH);
    let mut painted = (physical_width, height);
    let size = physical_width as f32 * height as f32;
    let smaller =
        (MAX_PICTURE_HEIGHT as f32 / height as f32).min((room as f32 / 4.0 / size).sqrt());
    if smaller < 1.0 {
        let side = |side: u32| ((side as f32 * smaller).round() as u32).max(1);
        painted = (side(physical_width), side(height));
        painted_scale *= smaller;
        email
            .document
            .set_viewport(Viewport::new(painted.0, painted.0, painted_scale, scheme));
        email.appearance.resolve(&mut email.document);
    }
    email.paint_cache.clear();
    let mut rgba = vec![0; painted.0 as usize * painted.1 as usize * 4];
    let mut painter = VelloCpuImageRenderer::new(painted.0, painted.1);
    painter.render(
        |scene| {
            paint_scene_cached(
                &mut cpu_scene::CpuScene(scene, &mut Default::default()),
                &mut email.document,
                f64::from(painted_scale),
                painted.0,
                painted.1,
                0,
                0,
                &email.paint_cache,
            );
        },
        &mut rgba,
    );
    if whole > height {
        tear_off(&mut rgba, painted, (6.0 * painted_scale).max(3.0) as usize);
    }
    Ok(LayoutPicture {
        width: physical_width,
        height,
        painted,
        pixels: rgba.into(),
    })
}

/// Ends the picture `rgba` in a jagged gray edge with teeth `tooth` pixels high, for a block
/// that goes on below it.
fn tear_off(rgba: &mut [u8], (width, height): (u32, u32), tooth: usize) {
    let (width, height) = (width as usize, height as usize);
    let line = (tooth / 4).max(1);
    for x in 0..width {
        let along = x % (tooth * 2);
        let edge = height.saturating_sub(tooth + line) + along.abs_diff(tooth);
        for y in edge..height {
            let color = if y < edge + line {
                [0x80, 0x80, 0x80, 0xff]
            } else {
                [0; 4]
            };
            let at = (y * width + x) * 4;
            rgba[at..at + 4].copy_from_slice(&color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// At 100%.
    fn paint_layout_block(
        html: &str,
        align: &str,
        width: f32,
        scale: f32,
        colors: EmailAppearance,
        room: usize,
    ) -> Result<LayoutPicture, String> {
        super::paint_layout_block(html, align, width, scale, 1.0, colors, room)
    }

    const ROOM: usize = 64_000_000;

    /// A signature laid out in a table: a 40-pixel red logo beside two lines of text.
    fn signature() -> String {
        use base64::Engine;
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            4,
            4,
            image::Rgba([230, 20, 20, 255]),
        ))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
        format!(
            "<table cellpadding=\"0\" cellspacing=\"0\"><tr><td style=\"padding-right:12px\">\
             <img width=\"40\" height=\"40\" alt=\"Logo\" src=\"data:image/png;base64,{}\">\
             </td><td>Zoë Ortiz<br>Head of design</td></tr></table>",
            base64::engine::general_purpose::STANDARD.encode(png)
        )
    }

    fn pixel(picture: &LayoutPicture, x: u32, y: u32) -> [u8; 4] {
        let at = (y * picture.width + x) as usize * 4;
        picture.pixels[at..at + 4].try_into().unwrap()
    }

    #[test]
    fn a_block_shows_with_the_picture_it_holds() {
        let picture = paint_layout_block(
            &signature(),
            "left",
            300.0,
            2.0,
            EmailAppearance::default(),
            ROOM,
        )
        .unwrap();
        assert_eq!(picture.width, 600);
        // As tall as the logo, at twice the size, give or take the lines' rounding.
        assert!((80..=96).contains(&picture.height), "{}", picture.height);
        // The logo is painted at the left, embedded as it is.
        let [red, green, blue, alpha] = pixel(&picture, 20, 40);
        assert!(
            red > 200 && green < 60 && blue < 60 && alpha > 200,
            "{red} {green} {blue}"
        );
        // Dark text is painted beside it, on nothing: the editor's own background shows through.
        let text = (0..picture.height)
            .flat_map(|y| (110..400).map(move |x| (x, y)))
            .any(|(x, y)| {
                let [red, _, _, alpha] = pixel(&picture, x, y);
                alpha > 200 && red < 100
            });
        assert!(text, "no text beside the logo");
        assert_eq!(pixel(&picture, 599, 0)[3], 0, "the rest is see-through");
    }

    #[test]
    fn a_wider_block_fits_the_window() {
        // A table narrows to fit, as the reader lays tables out.
        let table = "<table width=\"600\" cellpadding=\"0\" cellspacing=\"0\"><tr>\
                     <td height=\"60\" bgcolor=\"#00ff00\">&nbsp;</td></tr></table>";
        let picture =
            paint_layout_block(table, "left", 300.0, 1.0, EmailAppearance::default(), ROOM)
                .unwrap();
        assert_eq!((picture.width, picture.height), (300, 60));
        assert!(
            pixel(&picture, 290, 10)[1] > 200,
            "it reaches the right edge"
        );

        // What can't narrow is scaled down whole: half as wide, so half as tall.
        let fixed = "<div style=\"width:600px;height:60px;background-color:#00ff00\"></div>";
        let picture =
            paint_layout_block(fixed, "left", 300.0, 1.0, EmailAppearance::default(), ROOM)
                .unwrap();
        assert_eq!(picture.width, 300);
        assert!((29..=31).contains(&picture.height), "{}", picture.height);
        assert!(
            pixel(&picture, 290, 10)[1] > 200,
            "it reaches the right edge"
        );
    }

    #[test]
    fn a_zoomed_block_is_as_sharp_and_reads_as_long_as_before() {
        let zoomed = |html: &str, scale: f32, zoom: f32| {
            let colors = EmailAppearance::default();
            super::paint_layout_block(html, "left", 300.0, scale, zoom, colors, ROOM).unwrap()
        };
        // A phone's display has three pixels for each.
        for scale in [1.0, 3.0] {
            let [plain, large] = [1.0, 2.0].map(|zoom| zoomed(&signature(), scale, zoom));
            assert_eq!(plain.width, (300.0 * scale) as u32);
            assert_eq!(large.width, plain.width);
            assert_eq!(large.painted, (large.width, large.height));
            let grown = large.height as f32 / plain.height as f32;
            assert!((1.9..=2.1).contains(&grown), "{grown} at {scale}");
        }
        // What only fits scaled down has no more room when zoomed, so it stays as it is.
        let wide = "<div style=\"width:1000px;height:200px;background-color:#00ff00\">Wide</div>";
        for zoom in [1.0, 2.0] {
            let picture = zoomed(wide, 1.0, zoom);
            assert!((59..=61).contains(&picture.height), "{}", picture.height);
            assert!(pixel(&picture, 290, 30)[1] > 200, "no layout at {zoom}");
        }
    }

    #[test]
    fn all_of_a_very_long_block_shows() {
        let row = "<tr><td height=\"100\">Offer</td><td>Price</td></tr>".repeat(119);
        let table = format!(
            "<table width=\"300\" cellpadding=\"0\" cellspacing=\"0\">{row}<tr>\
             <td height=\"100\" bgcolor=\"#00ff00\">Last</td><td>Row</td></tr></table>"
        );
        let picture =
            paint_layout_block(&table, "left", 300.0, 2.0, EmailAppearance::default(), ROOM)
                .unwrap();
        assert_eq!((picture.width, picture.height), (600, 24_000));
        let (width, height) = picture.painted;
        assert_eq!(height, MAX_PICTURE_HEIGHT);
        assert!((204..=206).contains(&width), "{width}");
        assert_eq!(picture.pixels.len(), width as usize * height as usize * 4);
        // Its last row is there.
        let at = ((height - 30) * width + 2) as usize * 4;
        assert!(picture.pixels[at + 1] > 200 && picture.pixels[at] < 60);

        // With less room it's as high, from fewer pixels.
        let small = paint_layout_block(
            &table,
            "left",
            300.0,
            2.0,
            EmailAppearance::default(),
            1_000_000,
        )
        .unwrap();
        assert_eq!((small.width, small.height), (600, 24_000));
        assert!((950_000..1_050_000).contains(&small.pixels.len()));
    }

    #[test]
    fn a_block_with_too_much_in_it_shows_as_its_text() {
        let cell = "<wbr> ".repeat(15_100);
        let html = format!("<table><tr><td>Total{cell}</td></tr></table>");
        let block = paint_layout_block(&html, "left", 300.0, 1.0, EmailAppearance::default(), ROOM);
        let pixels = block.unwrap().pixels;
        let dark = |pixel: &&[u8]| pixel[0] < 100 && pixel[3] > 200;
        assert!(pixels.chunks(4).filter(dark).count() > 20);
    }

    /// What a draft of another app has in a table or a quote goes out, so all of its text is
    /// drawn that isn't left out.
    #[test]
    fn the_text_of_a_kept_block_is_drawn() {
        // The changes of color from one pixel to the next, on a white page.
        let drawn = |html: &str, width: f32| {
            let picture =
                paint_layout_block(html, "left", width, 2.0, EmailAppearance::default(), ROOM)
                    .unwrap();
            let rows = picture.pixels.chunks(picture.painted.0 as usize * 4);
            rows.map(|row| {
                let on_white = |pixel: &[u8]| pixel[1].saturating_add(255 - pixel[3]);
                let greens = row.chunks(4).map(on_white).collect::<Vec<_>>();
                greens
                    .windows(2)
                    .filter(|pair| pair[0].abs_diff(pair[1]) > 24)
                    .count()
            })
            .sum::<usize>()
        };
        for cell in [
            "<td>|</td>",
            "<td style=\"max-width:0;overflow:hidden\">|</td>",
            "<td style=\"max-width:0;overflow:hidden;white-space:nowrap\">|</td>",
            "<td style=\"background:#036;color:#fff\">|</td>",
            "<td style=\"background:#036\"><div style=\"color:hsl(210,100%,20%)\">|</div></td>",
            "<td><div style=\"color:hsl(0,0%,100%)\">|</div></td>",
            "<td><div style=\"color:color(srgb 1 1 1)\">|</div></td>",
            "<td><div style=\"background:hsl(0,0%,0%)\">|</div></td>",
            "<td><div style=\"text-indent:-999px\">|</div></td>",
            "<td><div style=\"text-indent:4000px\">|</div></td>",
            "<td><div style=\"margin-left:-999px\">|</div></td>",
            "<td><div style=\"height:2px;overflow:hidden\">|</div></td>",
            "<td><div style=\"width:2px;overflow:hidden\">|</div></td>",
            "<td><div style=\"height:2px;background:#036;color:#fff\">|</div></td>",
            "<td><div style=\"background:#036;color:#fff\"><div style=\"float:left\">|</div></div></td>",
            "<td><div style=\"font-size:0.1vw\">|</div></td>",
            "<td><div style=\"line-height:0;background:#036;color:#fff\">|</div></td>",
            "<td><div style=\"letter-spacing:-99px\">|</div></td>",
            "<td><span style=\"vertical-align:-9999px\">|</span></td>",
            "<td><div style=\"display:table-column\">|</div></td>",
            "<td><div style=\"position:absolute;left:-900px\">|</div></td>",
            "<td><div style=\"transform:translateX(-900px)\">|</div></td>",
            "<td><div style=\"margin-left:900px\">|</div></td>",
            "<td><div style=\"text-indent:900px\">|</div></td>",
            "<td><table width=\"800\"><tr><td width=\"700\">C</td><td>|</td></tr></table></td>",
            "<td><table style=\"min-width:800px\"><tr><td>C</td><td align=\"right\">|</td></tr></table></td>",
            // A color is only behind the lines of an inline element, and not behind a caption.
            "<td><span style=\"background:#036;color:#fff\"><div>|</div></span></td>",
            "<td><span style=\"background:#036;color:#fff\"><b style=\"float:left\">|</b></span></td>",
            "<td><table style=\"background:#036;color:#fff\"><caption>|</caption><tr><td>C</td></tr></table></td>",
            "<td><ul><li style=\"background:#036;color:#fff\"><div style=\"float:left\">|</div></li></ul></td>",
            "<td><ul><li style=\"background:#036;color:#fff\"><p><b style=\"float:left\">|</b></p></li></ul></td>",
        ] {
            for quoted in [false, true] {
                let shown = |text: &str| {
                    let table = format!("<table><tr><td>A</td><td>B</td>{cell}</tr></table>")
                        .replace('|', text);
                    let html = if quoted {
                        format!("<p>Hi</p><blockquote>{table}</blockquote>")
                    } else {
                        table
                    };
                    let read = crate::compose_paste::draft::read(&html, &Default::default());
                    let read = read.unwrap();
                    match &read.quote {
                        Some(quote) => quote.html.clone(),
                        None => {
                            let mut blocks = read.runs.iter().filter_map(|run| run.style.layout());
                            blocks.next().unwrap().html.to_string()
                        }
                    }
                };
                let (html, empty) = (shown("Shown text"), shown("&nbsp;"));
                for width in [500.0, 320.0] {
                    let (with, without) = (drawn(&html, width), drawn(&empty, width));
                    assert!(with > without + 60, "{width}: {with} and {without}: {html}");
                }
            }
        }
    }

    #[test]
    fn a_block_too_wide_to_be_read_shows_as_its_text() {
        let colors = EmailAppearance::default();
        let is_text = |html: &str, width: f32| {
            let shown = paint_layout_block(html, "left", width, 2.0, colors, ROOM).unwrap();
            let text = ScannedHtml::new(html).as_text();
            let text = paint(&ScannedHtml::new(&text), width, 2.0, colors, ROOM, None).unwrap();
            (shown.height, shown.pixels) == (text.height, text.pixels)
        };
        let far = "<div style=\"margin-left:1000px;padding-left:1000px;text-indent:1000px\">\
                   Shown text</div>";
        let nested = |count: usize| {
            let open = "<div style=\"margin-left:900px\">".repeat(count);
            format!("{open}Shown text{}", "</div>".repeat(count))
        };
        assert!(is_text(far, 320.0));
        assert!(is_text(&nested(4), 320.0));
        // At this width it's the end of what is measured that counts.
        assert!(is_text(&nested(5), 1_100.0));
        // A wide table is small on a phone, but it can be read.
        let table = "<table style=\"min-width:800px\"><tr><td>Shown</td><td>text</td></tr></table>";
        assert!(!is_text(table, 320.0));
        // The text itself shows in any window.
        let text = "<div>Shown text</div>";
        for width in [1.0, 20.0] {
            assert!(paint_layout_block(text, "left", width, 1.0, colors, ROOM).is_ok());
            assert!(paint_layout_block(far, "left", width, 1.0, colors, ROOM).is_ok());
        }
    }

    #[test]
    fn a_block_that_is_cut_off_ends_in_a_jagged_edge() {
        let block = |height: u32| {
            let html = format!("<div style=\"height:{height}px;background-color:#00ff00\"></div>");
            paint_layout_block(&html, "left", 200.0, 1.0, EmailAppearance::default(), ROOM).unwrap()
        };
        let last_row = |picture: &LayoutPicture| {
            let row = picture.painted.0 as usize * 4;
            let pixels = &picture.pixels[picture.pixels.len() - row..];
            pixels.chunks(4).filter(|pixel| pixel[1] > 200).count()
        };
        let (whole, cut) = (block(30_000), block(40_000));
        assert_eq!((whole.height, cut.height), (30_000, 32_768));
        assert_eq!(last_row(&whole), whole.painted.0 as usize);
        assert_eq!(last_row(&cut), 0);
        // What is above it shows as before.
        let above = (cut.painted.1 as usize - 40) * cut.painted.0 as usize * 4;
        assert!(cut.pixels[above + 1] > 200);
    }

    #[test]
    fn nothing_but_embedded_pictures_loads() {
        let remote = "<div style=\"height:20px\">Text<img src=\"https://tracker.example/p.png\" \
                      width=\"20\" height=\"20\"></div>";
        // A picture from the web stays out without holding the block up.
        let picture = paint_layout_block(
            remote,
            "center",
            200.0,
            1.0,
            EmailAppearance::default(),
            ROOM,
        )
        .unwrap();
        assert_eq!(picture.width, 200);
    }
}
