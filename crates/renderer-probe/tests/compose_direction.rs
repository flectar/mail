//! A minimal reproduction using the editor's shaping engine without a window.
use cosmic_text::{Align, Attrs, Buffer, FontSystem, Metrics, Shaping};

const SAMPLE: &str = "Ada (موعد) 12:30";

#[test]
fn alignment_does_not_override_paragraph_direction() {
    let mut fonts = FontSystem::new();
    let mut buffer = Buffer::new(&mut fonts, Metrics::new(16., 22.));
    buffer.set_size(Some(400.), None);
    let text = format!("{SAMPLE}\n{SAMPLE}");
    let attrs = Attrs::new();
    buffer.set_rich_text(
        [(text.as_str(), attrs.clone())],
        &attrs,
        Shaping::Advanced,
        Some(Align::Left),
    );
    for align in [Align::Left, Align::Right] {
        buffer.lines[1].set_align(Some(align));
        buffer.shape_until_scroll(&mut fonts, false);
        buffer.line_layout(&mut fonts, 1);
        let runs = buffer.layout_runs().collect::<Vec<_>>();
        assert_eq!(runs.len(), 2);
        assert!(!runs[0].rtl && !runs[1].rtl);
        let order = |line: usize| {
            runs[line]
                .glyphs
                .iter()
                .map(|g| (g.start, g.level.number()))
                .collect::<Vec<_>>()
        };
        assert_eq!(order(0), order(1));
        assert_eq!(runs[1].glyphs[0].x > 1., align == Align::Right);
    }
}

// Compile the composer's actual layout and cursor mapping without a Slint window.
#[path = "../../../src/rich_compose/paragraph.rs"]
#[allow(dead_code)]
mod paragraph;
#[path = "../../../src/compose_editor/paragraphs.rs"]
mod paragraphs;
