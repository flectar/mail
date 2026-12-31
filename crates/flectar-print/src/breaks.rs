//! Where a long message is cut into pages.

use blitz_dom::node::TextLayout;
use blitz_dom::{BaseDocument, NodeId};
use parley::PositionedLayoutItem;

/// How much of a page may stay empty to keep a table row or box whole. A
/// message is often laid out in a few tall cells, which are cut between their
/// lines instead.
const MOST_LEFT_EMPTY: f32 = 0.25;

/// The top and bottom of what isn't cut in two, in CSS pixels.
type Span = (f32, f32);

#[derive(Default)]
pub(crate) struct Whole {
    lines: Vec<Span>,
    /// Text with room or a border of its own around it, such as a button.
    buttons: Vec<Span>,
    pictures: Vec<Span>,
    cells: Vec<Span>,
}

impl Whole {
    /// Adds the lines, buttons, pictures and table cells of a laid out
    /// `document`, which starts at `offset` and is drawn at `zoom`.
    pub(crate) fn add(&mut self, document: &BaseDocument, offset: f32, zoom: f32) {
        let placed = |top: f32, bottom: f32| (offset + top * zoom, offset + bottom * zoom);
        let mut pending = vec![document.root_node().id];
        while let Some(node) = pending.pop().and_then(|id| document.get_node(id)) {
            // Boxes that hold text beside a block are only among these.
            if let Some(children) = node.layout_children.borrow().as_deref() {
                pending.extend(children.iter().rev().copied());
            }
            // Text has no box of its own, only its element does.
            if node.try_stylo_element_data().is_none() {
                continue;
            }
            let layout = node.final_layout();
            let top = node.absolute_position(0.0, 0.0).y;
            let Some(element) = node.element_data() else {
                continue;
            };
            let span = placed(top, top + layout.size.height);
            if element.image_data().is_some() {
                self.pictures.push(span);
            } else if matches!(&*element.name.local, "td" | "th") {
                self.cells.push(span);
            }
            if let Some(inline) = element.inline_layout_data.as_deref() {
                let scale = inline.layout.scale();
                let top = top + layout.border.top + layout.padding.top + inline.block_offset;
                self.lines.extend(inline.layout.lines().map(|line| {
                    let line = line.metrics();
                    let (start, end) = (line.block_min_coord, line.block_max_coord);
                    placed(top + start / scale, top + end / scale)
                }));
                if inline.block_edges > 0.0 {
                    let buttons = buttons(document, node.id, inline);
                    self.buttons
                        .extend(buttons.map(|(start, end)| placed(top + start, top + end)));
                }
            }
        }
    }

    /// Where the pages of `height` start, and where the last one ends. None once
    /// it is `cancelled`.
    pub(crate) fn pages(
        &self,
        height: f32,
        bottom: f32,
        cancelled: impl Fn() -> bool,
    ) -> Option<Vec<u32>> {
        let mut starts = vec![0];
        let mut start = 0.0;
        while bottom - start > height {
            if cancelled() {
                return None;
            }
            // Always goes on, as a page is at least a pixel high.
            start = self.cut(start, height).floor().max(start + 1.0);
            starts.push(start as u32);
        }
        starts.push(bottom.ceil().max(start + 1.0) as u32);
        Some(starts)
    }

    /// The best cut on the page of `height` that starts at `start`.
    fn cut(&self, start: f32, height: f32) -> f32 {
        let end = start + height;
        let kept = |kinds: &[&[Span]], least: f32| {
            let mut cut = end;
            loop {
                let above = kinds
                    .iter()
                    .flat_map(|spans| spans.iter())
                    // Neighbours may overlap by the rounding of their edges.
                    .filter(|(top, bottom)| *top < cut - 0.5 && *bottom > cut + 0.5)
                    // What is higher than a page is cut anyway.
                    .filter(|(top, bottom)| bottom - top <= height)
                    .map(|(top, _)| *top)
                    .reduce(f32::min);
                match above {
                    Some(top) if top >= least => cut = top,
                    Some(_) => return None,
                    None => return Some(cut),
                }
            }
        };
        let (lines, pictures, cells) = (&*self.lines, &*self.pictures, &*self.cells);
        let (buttons, least) = (&*self.buttons, end - height * MOST_LEFT_EMPTY);
        kept(&[lines, buttons, pictures, cells], least)
            // Where a whole paragraph has such room, its lines overlap.
            .or_else(|| kept(&[lines, buttons, pictures], least))
            .or_else(|| kept(&[lines, pictures], start + 1.0))
            .or_else(|| kept(&[lines], start + 1.0))
            .unwrap_or(end)
    }
}

/// The text on each line of `root` with the padding and borders of the inline
/// elements it is in, which take no room in the line. From the top of the
/// lines, in CSS pixels.
fn buttons<'a>(
    document: &'a BaseDocument,
    root: NodeId,
    inline: &'a TextLayout,
) -> impl Iterator<Item = Span> + 'a {
    let scale = inline.layout.scale();
    let items = inline.layout.lines().flat_map(|line| line.items());
    items.filter_map(move |item| {
        let PositionedLayoutItem::GlyphRun(run) = item else {
            return None;
        };
        let (mut above, mut below) = (0.0_f32, 0.0_f32);
        let mut next = Some(run.style().brush.id).filter(|id| *id != root);
        while let Some(node) = next.and_then(|id| document.get_node(id)) {
            if let Some(style) = node.primary_styles() {
                let display = style.clone_display();
                if !display.is_contents() && !display.is_inline_flow() {
                    break;
                }
                let (padding, border) = (style.get_padding(), style.get_border());
                let length = |length: Option<f32>| length.unwrap_or(0.0);
                let top = length(padding.padding_top.0.to_length().map(|top| top.px()));
                let bottom = length(padding.padding_bottom.0.to_length().map(|end| end.px()));
                // A border's width stays `medium` when it has no style.
                let line = |none: bool, width: f32| if none { 0.0 } else { width };
                above = above.max(
                    top + line(
                        border.border_top_style.none_or_hidden(),
                        border.border_top_width.0.to_f32_px(),
                    ),
                );
                below = below.max(
                    bottom
                        + line(
                            border.border_bottom_style.none_or_hidden(),
                            border.border_bottom_width.0.to_f32_px(),
                        ),
                );
            }
            next = node.parent.filter(|id| *id != root);
        }
        let font = run.run().font_metrics();
        let (top, bottom) = (run.baseline() - font.ascent, run.baseline() + font.descent);
        (above > 0.0 || below > 0.0).then_some((top / scale - above, bottom / scale + below))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitz_dom::DocumentConfig;
    use blitz_html::HtmlDocument;
    use blitz_traits::shell::{ColorScheme, Viewport};

    fn pages(whole: &Whole, height: f32, bottom: f32) -> Vec<u32> {
        whole.pages(height, bottom, || false).unwrap()
    }

    #[test]
    fn a_cancelled_message_is_not_cut_any_further() {
        let asked = std::cell::Cell::new(0);
        let cut = Whole::default().pages(100.0, 1000.0, || {
            asked.set(asked.get() + 1);
            asked.get() == 3
        });
        assert_eq!((cut, asked.get()), (None, 3));
    }

    /// The first cut of a message on pages 305 pixels high.
    fn first_cut(body: &str) -> u32 {
        let style = "margin:0;font-size:16px;line-height:20px";
        let mut document = HtmlDocument::from_html(
            &format!("<body style='{style}'>{body}</body>"),
            DocumentConfig {
                viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
                ..Default::default()
            },
        );
        document.resolve(0.0);
        let mut whole = Whole::default();
        whole.add(&document, 0.0, 1.0);
        pages(&whole, 305.0, 600.0)[1]
    }

    #[test]
    fn a_button_goes_to_the_next_page_with_the_room_around_its_text() {
        let button = |style: &str| {
            let link = format!("<a style='background:blue;{style}'>Show</a>");
            first_cut(&format!(
                "<div style='height:280px'></div><div>{link}</div>"
            ))
        };
        assert_eq!(button(""), 305);
        // The text is at 280, give or take the height of the font.
        let padded = button("padding:12px");
        assert!((264..=272).contains(&padded), "{padded}");
        let bordered = button("border:12px solid red");
        assert!((264..=272).contains(&bordered), "{bordered}");
        assert_eq!(button("border:12px none red"), 305);
    }

    #[test]
    fn a_paragraph_with_room_around_its_text_is_cut_between_its_lines() {
        let lines = "Text<br>".repeat(20);
        let marked = format!("<div><span style='padding:12px'>{lines}</span></div>");
        assert_eq!(first_cut(&marked), 300);
    }

    fn lines(count: u32, height: f32) -> Vec<Span> {
        (0..count)
            .map(|line| (line as f32 * height, (line + 1) as f32 * height))
            .collect()
    }

    #[test]
    fn a_page_ends_between_two_lines() {
        let whole = Whole {
            lines: lines(10, 30.0),
            ..Whole::default()
        };
        assert_eq!(pages(&whole, 100.0, 300.0), [0, 90, 180, 270, 300]);
    }

    #[test]
    fn a_short_message_is_one_page() {
        assert_eq!(pages(&Whole::default(), 100.0, 100.0), [0, 100]);
        assert_eq!(pages(&Whole::default(), 100.0, 0.0), [0, 1]);
    }

    #[test]
    fn a_picture_goes_to_the_next_page_whole() {
        let whole = Whole {
            pictures: vec![(40.0, 130.0)],
            ..Whole::default()
        };
        assert_eq!(pages(&whole, 100.0, 200.0), [0, 40, 140, 200]);
    }

    #[test]
    fn a_picture_higher_than_a_page_is_cut() {
        let whole = Whole {
            pictures: vec![(0.0, 250.0)],
            ..Whole::default()
        };
        assert_eq!(pages(&whole, 100.0, 250.0), [0, 100, 200, 250]);
    }

    #[test]
    fn a_row_stays_whole_unless_that_leaves_much_of_the_page_empty() {
        let mut whole = Whole {
            lines: lines(20, 10.0),
            cells: vec![(80.0, 120.0)],
            ..Whole::default()
        };
        assert_eq!(pages(&whole, 100.0, 200.0), [0, 80, 180, 200]);
        whole.cells = vec![(20.0, 110.0)];
        assert_eq!(pages(&whole, 100.0, 200.0), [0, 100, 200]);
    }

    #[test]
    fn columns_side_by_side_are_cut_where_no_line_is() {
        let whole = Whole {
            lines: vec![(70.0, 95.0), (90.0, 110.0)],
            ..Whole::default()
        };
        assert_eq!(pages(&whole, 100.0, 150.0), [0, 70, 150]);
    }
}
