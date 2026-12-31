//! Writes a message that the reader has laid out as a PDF with real text.

mod breaks;
mod painter;

use blitz_dom::{BaseDocument, Point};
use breaks::Whole;
use krilla::Document;
use krilla::geom::Transform;
use krilla::page::PageSettings;
use krilla::surface::Surface;
use painter::{PageScene, Resources};
use std::mem::ManuallyDrop;

/// A sheet of paper and what stays empty around its edges, in points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Paper {
    pub width: f32,
    pub height: f32,
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Paper {
    /// How many CSS pixels go side by side on it.
    pub fn width_in_pixels(&self) -> f32 {
        (self.width - self.left - self.right).max(1.0) / 0.75
    }

    /// The part that is printed on, unless the edges leave none.
    fn printed(&self) -> Option<(f32, f32)> {
        let width = self.width - self.left - self.right;
        let height = self.height - self.top - self.bottom;
        (width >= 1.0 && height >= 1.0).then_some((width, height))
    }
}

#[derive(Debug, PartialEq)]
pub enum Unwritten {
    Cancelled,
    /// The paper has no room, or the PDF writer gives this reason.
    Failed(String),
}

/// A document laid out at a scale of 1, and the size of its content in CSS
/// pixels. The width fills the paper from edge to edge.
pub struct Part<'d> {
    pub document: &'d mut BaseDocument,
    pub width: f32,
    pub height: f32,
}

/// The most pages of a message. More is an error, so that nobody takes a part
/// of a message for all of it.
const MOST_PAGES: f32 = 1000.0;

/// The most shapes, clips and runs of text on all pages of a message together.
const MOST_DRAWN: usize = 1_000_000;

/// A page at the end of `pdf`, and what `draw` says about it. When the PDF
/// writer is dropped it checks that all it opened is closed. After a panic in
/// `draw` that would be a second one, which ends the app. So it is left alone
/// then, and the panic goes on to who catches it.
fn on_page<T>(
    pdf: &mut Document,
    settings: PageSettings,
    draw: impl FnOnce(&mut Surface<'_>) -> T,
) -> T {
    let mut page = ManuallyDrop::new(pdf.start_page_with(settings));
    let mut surface = ManuallyDrop::new(page.surface());
    let drawn = draw(&mut surface);
    ManuallyDrop::into_inner(surface).finish();
    ManuallyDrop::into_inner(page).finish();
    drawn
}

/// `parts` below each other as a PDF, and its number of pages. The first one's
/// width decides how large a CSS pixel is on the paper to break the pages.
/// Without `backgrounds`, which `parts` have to leave out themselves, light text
/// is darkened to be read on white paper.
/// `cancelled` is asked before each page.
pub fn write(
    parts: &mut [Part<'_>],
    paper: Paper,
    backgrounds: bool,
    cancelled: impl Fn() -> bool,
) -> Result<(Vec<u8>, usize), Unwritten> {
    write_at_most(MOST_DRAWN, parts, paper, backgrounds, cancelled)
}

fn write_at_most(
    most_drawn: usize,
    parts: &mut [Part<'_>],
    paper: Paper,
    backgrounds: bool,
    cancelled: impl Fn() -> bool,
) -> Result<(Vec<u8>, usize), Unwritten> {
    let failed = |reason: &str| Unwritten::Failed(reason.to_owned());
    let (printed_width, printed_height) = paper
        .printed()
        .ok_or_else(|| failed("no room on the paper"))?;
    let width = parts.first().map_or(1.0, |part| part.width.max(1.0));
    let scale = printed_width / width;

    let mut whole = Whole::default();
    let mut bottom = 0.0;
    let mut places = Vec::new();
    for part in &*parts {
        let zoom = width / part.width.max(1.0);
        whole.add(part.document, bottom, zoom);
        places.push((bottom, zoom));
        bottom += part.height * zoom;
    }
    let page_height = printed_height / scale;
    if bottom.is_nan() || bottom > page_height * MOST_PAGES {
        return Err(failed("too many pages"));
    }
    let mut pages = whole
        .pages(page_height, bottom, &cancelled)
        .ok_or(Unwritten::Cancelled)?;

    // `page` at the end of `pdf`, and whether there is anything to see on it.
    let mut draw = |pdf: &mut Document, resources: &mut Resources, page: &[u32]| {
        if cancelled() {
            return Err(Unwritten::Cancelled);
        }
        let settings = PageSettings::from_wh(paper.width, paper.height)
            .ok_or_else(|| failed("no such paper"))?;
        let (start, end) = (page[0] as f32, page[1] as f32);
        let drawn = on_page(pdf, settings, |surface| {
            let mut drawn = false;
            for (part, (top, zoom)) in parts.iter_mut().zip(&places) {
                // What of the page this part covers, in pixels of the page.
                let from = start.max(*top);
                let to = end.min(top + part.height * zoom);
                if to <= from {
                    continue;
                }
                let height = (to - from) / zoom;
                surface.push_transform(&Transform::from_row(
                    scale * zoom,
                    0.0,
                    0.0,
                    scale * zoom,
                    paper.left,
                    paper.top + (from - start) * scale,
                ));
                let mut scene =
                    PageScene::new(surface, resources, (part.width, height), !backgrounds);
                part.document.set_viewport_scroll(Point {
                    x: 0.0,
                    y: f64::from((from - top) / zoom),
                });
                blitz_paint::paint_scene(
                    &mut scene,
                    part.document,
                    1.0,
                    part.width.ceil() as u32,
                    height.ceil() as u32,
                    0,
                    0,
                );
                part.document.set_viewport_scroll(Point::ZERO);
                drawn |= scene.finish();
                surface.pop();
            }
            drawn
        });
        if resources.is_over() {
            return Err(failed("too much to draw"));
        }
        Ok(drawn)
    };

    // A message may end in empty room, such as that of a blocked picture. It gets no paper.
    while let [_, .., from, to] = pages[..] {
        if draw(
            &mut Document::new(),
            &mut Resources::new(most_drawn),
            &[from, to],
        )? {
            break;
        }
        pages.pop();
    }
    let mut pdf = Document::new();
    let mut resources = Resources::new(most_drawn);
    for page in pages.windows(2) {
        draw(&mut pdf, &mut resources, page)?;
    }
    if cancelled() {
        return Err(Unwritten::Cancelled);
    }
    let bytes = pdf
        .finish()
        .map_err(|error| Unwritten::Failed(format!("{error:?}")))?;
    Ok((bytes, pages.len() - 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitz_dom::DocumentConfig;
    use blitz_html::HtmlDocument;
    use blitz_traits::shell::{ColorScheme, Viewport};

    #[test]
    fn a_message_with_too_much_to_draw_is_refused() {
        let config = DocumentConfig {
            viewport: Some(Viewport::new(200, 200, 1.0, ColorScheme::Light)),
            ..Default::default()
        };
        // Each box is on each of the ten pages.
        let boxes = "<div style='height:2000px;background:red;padding:1px'>".repeat(5);
        let mut document = HtmlDocument::from_html(&boxes, config);
        document.resolve(0.0);
        let mut written = |most_drawn| {
            let part = Part {
                document: &mut document,
                width: 200.0,
                height: 2000.0,
            };
            let paper = Paper {
                width: 200.0,
                height: 200.0,
                left: 0.0,
                top: 0.0,
                right: 0.0,
                bottom: 0.0,
            };
            write_at_most(most_drawn, &mut [part], paper, true, || false).map(|(_, pages)| pages)
        };
        assert_eq!(written(200), Ok(10));
        let refused = Err(Unwritten::Failed("too much to draw".into()));
        assert_eq!(written(40), refused);
    }

    #[test]
    fn a_panic_on_a_page_can_be_caught() {
        let drawn = std::panic::catch_unwind(|| {
            let settings = PageSettings::from_wh(100.0, 100.0).unwrap();
            on_page(&mut Document::new(), settings, |surface| {
                surface.push_transform(&Transform::identity());
                panic!("in the middle of a page");
            })
        });
        assert!(drawn.is_err());
    }
}
