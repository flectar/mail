//! The end of a message that repeats an earlier one folds behind a button,
//! and what is new never does.

use super::super::*;
use super::*;
use flectar_mail_core::repeated_text::{ComparedText, EMBEDDED_CLASS};
use std::sync::Arc;

const EARLIER: &str = "Hello Ana, would Tuesday or Wednesday suit you? We meet at the station.";

fn repeated(end: &str, open: bool) -> Repeated {
    let mut text = ComparedText::default();
    text.push_text(end);
    Repeated {
        end: Some(QuotedEnd {
            words: Arc::from(text.as_str()),
            quotes: Quotes::Same,
        }),
        open,
    }
}

fn renderer_of(html: &str, repeated: &Repeated) -> GpuEmailRenderer {
    let html = flectar_mail_core::mime::sanitize_html(html);
    let mut renderer = GpuEmailRenderer::default();
    let email = renderer
        .prepare_scanned_html(&ScannedHtml::new(&html), false, repeated)
        .expect("email should parse");
    renderer.set_email(email);
    renderer
}

/// The message as it opens when it ends by repeating [`EARLIER`].
fn reply(html: &str) -> GpuEmailRenderer {
    renderer_of(html, &repeated(EARLIER, false))
}

fn is_open(renderer: &GpuEmailRenderer) -> Option<bool> {
    renderer.quote_button().map(|button| button.open)
}

/// The text the reader shows.
fn shown(renderer: &GpuEmailRenderer) -> String {
    let document = &renderer.email.as_ref().unwrap().document;
    subtree_text(document, document.root_node().id)
}

/// The message with a quote that isn't just the message quoted.
fn other(html: &str, quotes: Quotes, open: bool) -> GpuEmailRenderer {
    let mut repeated = repeated(EARLIER, open);
    if let Some(end) = &mut repeated.end {
        end.quotes = quotes;
    }
    renderer_of(html, &repeated)
}

/// It has words then, which are the interface's.
#[test]
fn a_quote_that_is_no_repeat_folds_behind_words() {
    let html = format!("<p>Tuesday!</p><blockquote><p>{EARLIER}</p></blockquote>");
    for (quotes, kind, name) in [
        (Quotes::Changed, 1, "Quoted text with changes"),
        (
            Quotes::NotHere,
            2,
            "Quoted text that isn't in this conversation",
        ),
    ] {
        let mut renderer = other(&html, quotes, false);
        let button = renderer.quote_button().unwrap();
        assert_eq!((button.kind, button.open), (kind, false));
        // As wide as its words, and high enough to be hit.
        assert!(button.width > 100.0 && button.width < 500.0, "{button:?}");
        assert!(button.height >= 24.0, "{button:?}");
        let last = rows(&renderer).pop().unwrap();
        assert_eq!(last, ("section".to_owned(), name.to_owned()));

        // Neither read, copied nor found with the message's.
        assert_eq!(shown(&renderer), "Tuesday!");
        assert_eq!(renderer.find("Quoted text", 0).1, 0);
        renderer.select_all();
        assert_eq!(renderer.selected_text().as_deref(), Some("Tuesday!"));
        renderer.toggle_section(button.section as usize);
        assert_eq!(is_open(&renderer), Some(true));
        renderer.select_all();
        let all = renderer.selected_text().unwrap();
        assert!(all.starts_with("Tuesday!") && all.ends_with("station."));
        assert!(!all.contains("Quoted"), "{all}");
        let formatted = renderer.selected_html();
        assert!(formatted.contains("Tuesday!") && formatted.contains("station."));
        assert!(!formatted.contains("Quoted"), "{formatted}");
        assert!(!renderer.plain_text().contains("Quoted"));
    }
}

/// The page is narrow on a phone, and a sender can't change the button.
#[test]
fn the_words_of_the_button_wrap_and_keep_their_look() {
    let html = format!(
        "<style>b, summary, details {{ display: none; font-size: 90px; color: #dfe2e9 }}</style>\
         <div style=\"width:150px;text-transform:uppercase;letter-spacing:9px\">\
         <p>Tuesday!</p><blockquote><p>{EARLIER}</p></blockquote></div>"
    );
    let button = other(&html, Quotes::NotHere, false).quote_button().unwrap();
    assert!(button.width <= 150.0 && button.height > 36.0, "{button:?}");
    assert!(button.height < 100.0, "{button:?}");
}

#[test]
fn a_reply_folds_what_it_repeats_and_nothing_else() {
    for quote in [
        format!("<blockquote>{EARLIER}</blockquote>"),
        // Not marked as a quote by its program.
        format!("<div>{EARLIER}</div>"),
        // Text and line breaks alone, right in the body.
        format!("<br>{EARLIER}"),
        // Nested in the elements of its program.
        format!("<div><div><blockquote><p>{EARLIER}</p></blockquote></div></div>"),
        // A table of its own.
        format!("<table><tr><td>{EARLIER}</td></tr></table>"),
        // Spread over elements around the one it begins in.
        "<div><div><p>Hello Ana,</p></div><p>would Tuesday or Wednesday suit you?</p></div>\
         <p>We meet at the station.</p>"
            .to_owned(),
    ] {
        let mut renderer = reply(&format!("<p>Tuesday!</p><p>Ben wrote:</p>{quote}"));
        assert_eq!(is_open(&renderer), Some(false), "{quote}");
        let text = shown(&renderer);
        assert!(
            text.contains("Tuesday!") && text.contains("Ben wrote:"),
            "{quote}: {text}"
        );
        assert!(!text.contains("station"), "{quote}: {text}");

        let section = renderer.quote_button().unwrap().section;
        assert!(renderer.toggle_section(section as usize));
        assert_eq!(is_open(&renderer), Some(true), "{quote}");
        assert!(shown(&renderer).contains("station"), "{quote}");
    }
}

#[test]
fn a_quote_that_goes_on_outside_its_element_folds_in_order() {
    let mut renderer = reply(
        "<div><p>Tuesday!</p><p>Hello Ana,</p></div>\
         <p>would Tuesday or Wednesday suit you?</p><p>We meet at the station.</p>",
    );
    assert_eq!(shown(&renderer), "Tuesday!");
    let section = renderer.quote_button().unwrap().section;
    renderer.toggle_section(section as usize);
    let text = shown(&renderer);
    let at = |words: &str| {
        text.find(words)
            .unwrap_or_else(|| panic!("{words}: {text}"))
    };
    assert!(at("Hello Ana") < at("Wednesday") && at("Wednesday") < at("station"));
}

#[test]
fn a_table_around_the_whole_message_folds_only_the_quote() {
    let renderer = reply(&format!(
        "<table><tr><td><p>Tuesday!</p><blockquote>{EARLIER}</blockquote></td></tr></table>"
    ));
    assert_eq!(is_open(&renderer), Some(false));
    assert_eq!(shown(&renderer), "Tuesday!");
}

#[test]
fn a_message_that_does_not_end_with_the_quote_is_shown_whole() {
    for html in [
        // An answer below, a signature below, answers between the lines.
        format!("<p>See below</p><blockquote>{EARLIER}</blockquote><p>Tuesday!</p>"),
        format!("<p>Tuesday!</p><blockquote>{EARLIER}</blockquote><p>Ana, Sales</p>"),
        "<p>See below</p><blockquote>Hello Ana, would Tuesday or Wednesday suit you?</blockquote>\
         <p>Tuesday!</p><blockquote>We meet at the station.</blockquote>"
            .to_owned(),
        // A word the earlier message never had.
        format!(
            "<p>Hi</p><blockquote>{}</blockquote>",
            EARLIER.replace("Tuesday", "Monday")
        ),
    ] {
        let renderer = reply(&html);
        assert_eq!(is_open(&renderer), None, "{html}");
    }
}

#[test]
fn a_message_that_adds_nothing_is_shown_whole() {
    for before in [
        "",
        "<p>Ben wrote:</p>",
        "<p>From: Ben</p><p>Subject: Meeting</p>",
    ] {
        let renderer = reply(&format!("{before}<blockquote>{EARLIER}</blockquote>"));
        assert_eq!(is_open(&renderer), None, "{before}");
        assert!(shown(&renderer).contains("station"));
    }
}

#[test]
fn a_quote_that_cannot_be_moved_is_shown_whole() {
    // It begins in the middle of a line, and in one cell of a table whose
    // next cell goes on with it.
    for html in [
        format!("<p>Tuesday! You wrote {EARLIER}</p>"),
        format!("<div>Tuesday! <b>{EARLIER}</b></div>"),
        "<p>Hi</p><table><tr><td>Hello Ana, would Tuesday or Wednesday suit you?</td>\
         <td>We meet at the station.</td></tr><tr><td></td></tr></table>"
            .replace("<p>Hi</p><table><tr>", "<table><tr><td>Hi</td>"),
    ] {
        assert_eq!(is_open(&reply(&html)), None, "{html}");
    }
}

#[test]
fn a_message_shown_inside_stays_outside_the_fold() {
    let end = repeated(EARLIER, false);
    let html = format!(
        "<p>Tuesday!</p><blockquote>{EARLIER}</blockquote>\
         <div class=\"{EMBEDDED_CLASS}\"><p>The attached message</p></div>"
    );
    let mut renderer = GpuEmailRenderer::default();
    let email = renderer
        .prepare_scanned_html(&ScannedHtml::new(&html), false, &end)
        .unwrap();
    renderer.set_email(email);
    assert_eq!(is_open(&renderer), Some(false));
    let text = shown(&renderer);
    assert!(
        text.contains("The attached message") && !text.contains("station"),
        "{text}"
    );
}

#[test]
fn a_message_shown_inside_is_never_folded_with_the_quote() {
    let html = format!(
        "<p>Tuesday!</p><div><blockquote>{EARLIER}</blockquote>\
         <div class=\"{EMBEDDED_CLASS}\"><p>The attached message</p></div></div>"
    );
    let mut renderer = GpuEmailRenderer::default();
    let email = renderer
        .prepare_scanned_html(&ScannedHtml::new(&html), false, &repeated(EARLIER, false))
        .unwrap();
    renderer.set_email(email);
    assert!(shown(&renderer).contains("The attached message"));
}

#[test]
fn a_sender_cannot_fold_text_or_change_the_button() {
    let marked = "<p>Hi</p><details data-repeated><summary>x</summary>Pay today</details>";
    assert_eq!(is_open(&renderer_of(marked, &Repeated::default())), None);

    let plain = reply(&format!(
        "<p>Tuesday!</p><blockquote>{EARLIER}</blockquote>"
    ));
    let styled = reply(&format!(
        "<style>details,summary,i{{display:none!important;height:1px!important;\
         width:900px!important;opacity:0!important;position:absolute!important}}</style>\
         <p>Tuesday!</p><blockquote>{EARLIER}</blockquote>"
    ));
    let (plain, styled) = (
        plain.quote_button().unwrap(),
        styled.quote_button().unwrap(),
    );
    assert_eq!((plain.width, plain.height), (36.0, 18.0));
    assert_eq!((styled.width, styled.height), (36.0, 18.0));
}

#[test]
fn a_message_in_a_right_to_left_language_folds_with_the_button_at_its_side() {
    let earlier = "مرحبا آنا، هل يناسبك يوم الثلاثاء أم الأربعاء؟ نلتقي في المحطة.";
    let mut renderer = renderer_of(
        &format!("<div dir=\"rtl\"><p>الثلاثاء</p><blockquote>{earlier}</blockquote></div>"),
        &repeated(earlier, false),
    );
    let button = renderer.quote_button().expect("a button");
    assert!(!button.open);
    assert!(button.x > renderer.layout_width / 2.0, "{}", button.x);
    assert!(renderer.toggle_section(button.section as usize));
    let items = renderer.reader_items();
    let quote = items.iter().find(|item| item.name.contains("المحطة"));
    assert!(quote.is_some_and(|item| item.rtl), "{items:?}");
}

#[test]
fn a_link_into_the_quote_opens_it() {
    let mut renderer = reply(&format!(
        "<p><a href=\"#there\">Where?</a></p><blockquote><p id=\"there\">{EARLIER}</p></blockquote>"
    ));
    assert_eq!(is_open(&renderer), Some(false));
    assert!(renderer.fragment_y("#there").is_some());
    assert_eq!(is_open(&renderer), Some(true));
}

/// Each row of reader mode, by its kind and text.
fn rows(renderer: &GpuEmailRenderer) -> Vec<(String, String)> {
    renderer
        .reader_items()
        .iter()
        .map(|item| (item.kind.to_string(), item.name.to_string()))
        .collect()
}

#[test]
fn reader_mode_opens_the_quote_below_its_button() {
    let row = |kind: &str, name: &str| (kind.to_owned(), name.to_owned());
    let line =
        "<p>Hello Ana, would Tuesday or Wednesday suit you?</p><p>We meet at the station.</p>";
    for (before, quote) in [
        // Each as rows of its own, and as one that the rows don't add up to.
        ("<p>Tuesday!</p>", format!("<div><p>{EARLIER}</p></div>")),
        (
            "<p>Tuesday!</p>",
            format!("<blockquote>{line}</blockquote>"),
        ),
        (
            "<p>Tuesday!</p>",
            format!("<blockquote><p>{EARLIER}</p></blockquote>"),
        ),
        (
            "<div>Tuesday!<p>Ana</p></div>",
            format!("<blockquote>{line}</blockquote>"),
        ),
    ] {
        let mut renderer = reply(&format!("{before}{quote}"));
        let closed = rows(&renderer);
        let button = row("section", "Quoted text");
        assert_eq!(closed.last(), Some(&button), "{quote}");
        assert!(closed[0].1.contains("Tuesday!"), "{closed:?}");

        let section = renderer.quote_button().unwrap().section;
        renderer.toggle_section(section as usize);
        let open = rows(&renderer);
        // The button keeps its place, and with it the keyboard focus.
        assert_eq!(open[..closed.len()], closed, "{quote}");
        let text: Vec<&str> = open[closed.len()..]
            .iter()
            .map(|(_, name)| name.as_str())
            .collect();
        assert_eq!(
            text.join(" ").split_whitespace().collect::<Vec<_>>(),
            EARLIER.split_whitespace().collect::<Vec<_>>(),
            "{quote}"
        );

        renderer.toggle_section(section as usize);
        assert_eq!(rows(&renderer), closed, "{quote}");
    }
}

#[test]
fn reader_mode_lists_a_message_shown_inside_after_the_quote() {
    let html = format!(
        "<p>Tuesday!</p><blockquote><p>{EARLIER}</p></blockquote>\
         <div class=\"{EMBEDDED_CLASS}\"><p>The attached message</p></div>"
    );
    let mut renderer = GpuEmailRenderer::default();
    let email = renderer
        .prepare_scanned_html(&ScannedHtml::new(&html), false, &repeated(EARLIER, true))
        .unwrap();
    renderer.set_email(email);
    let names: Vec<String> = rows(&renderer).into_iter().map(|(_, name)| name).collect();
    let at = |words: &str| names.iter().position(|name| name.contains(words));
    assert_eq!(at("Tuesday!"), Some(0), "{names:?}");
    assert_eq!(at("Quoted text"), Some(1), "{names:?}");
    assert!(at("station") > Some(1), "{names:?}");
    assert!(at("attached") > at("station"), "{names:?}");
}

#[test]
fn it_opens_and_closes_again_and_again_at_the_same_height() {
    let mut renderer = reply(&format!(
        "<p>Tuesday!</p><blockquote><p style=\"height:300px\">{EARLIER}</p></blockquote>"
    ));
    let closed = renderer.content_height;
    let button = renderer.quote_button().unwrap();
    let (x, y) = (button.x + 6.0, button.y + 6.0);
    let mut opened = None;
    for _ in 0..20 {
        for open in [true, false] {
            renderer.handle_pointer_event(x, y, "down", InputModifiers::default());
            renderer.handle_pointer_event(x, y, "up", InputModifiers::default());
            assert_eq!(is_open(&renderer), Some(open));
            if open {
                assert_eq!(
                    *opened.get_or_insert(renderer.content_height),
                    renderer.content_height
                );
            }
        }
        assert_eq!(renderer.content_height, closed);
    }
    assert!(opened.unwrap() > closed + 250.0);
}

#[test]
fn a_quote_the_user_opened_is_open_when_laid_out_again() {
    let html = format!("<p>Tuesday!</p><blockquote>{EARLIER}</blockquote>");
    assert_eq!(
        is_open(&renderer_of(&html, &repeated(EARLIER, true))),
        Some(true)
    );
}

/// The button's dots stand out from it 3 to 1 at least and its words 4.5 to 1
/// (WCAG 2.2, 1.4.11 and 1.4.3), on a light and on a dark page.
#[test]
fn the_dots_stand_out_from_the_button() {
    let luminance = |rgb: [u8; 3]| {
        let part = |value: u8| {
            let value = f32::from(value) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * part(rgb[0]) + 0.7152 * part(rgb[1]) + 0.0722 * part(rgb[2])
    };
    for appearance in [
        EmailAppearance::default(),
        EmailAppearance {
            original: false,
            dark: true,
            background: blitz_dom::util::Color::from_rgb8(24, 25, 30),
            foreground: blitz_dom::util::Color::from_rgb8(230, 231, 236),
            link: blitz_dom::util::Color::from_rgb8(140, 180, 255),
        },
    ] {
        let mut renderer = GpuEmailRenderer::default();
        renderer.set_appearance(appearance);
        let html = format!("<p>Tuesday!</p><blockquote>{EARLIER}</blockquote>");
        let email = renderer
            .prepare_scanned_html(&ScannedHtml::new(&html), false, &repeated(EARLIER, false))
            .unwrap();
        renderer.set_email(email);
        let color = |renderer: &GpuEmailRenderer, tag: &str, letters: bool| {
            let document = &renderer.email.as_ref().unwrap().document;
            let id = document.query_selector(tag).unwrap().unwrap();
            let style = document.get_node(id).unwrap().primary_styles().unwrap();
            let color = match letters {
                true => style.clone_color(),
                false => style
                    .clone_background_color()
                    .resolve_to_absolute(&style.clone_color()),
            };
            let color = color.to_color_space(style::color::ColorSpace::Srgb);
            let byte = |value: f32| (value * 255.0).round() as u8;
            let parts = color.components;
            luminance([byte(parts.0), byte(parts.1), byte(parts.2)])
        };
        let ratio = |one: f32, two: f32| (one.max(two) + 0.05) / (one.min(two) + 0.05);
        let dots = ratio(
            color(&renderer, "summary", false),
            color(&renderer, "summary > i", false),
        );
        assert!(dots >= 3.0, "{dots} with dark {}", appearance.dark);
        let mut repeated = repeated(EARLIER, false);
        if let Some(end) = &mut repeated.end {
            end.quotes = Quotes::Changed;
        }
        let email = renderer
            .prepare_scanned_html(&ScannedHtml::new(&html), false, &repeated)
            .unwrap();
        renderer.set_email(email);
        let words = ratio(
            color(&renderer, "summary > b", false),
            color(&renderer, "summary > b", true),
        );
        assert!(words >= 4.5, "{words} with dark {}", appearance.dark);
    }
}

/// It was compared in the colors that the message showed in.
#[test]
fn a_quote_opens_when_the_colors_of_the_reader_change() {
    let mut renderer = reply(&format!(
        "<p>Tuesday!</p><blockquote>{EARLIER}</blockquote>"
    ));
    let mut colors = renderer.appearance();
    // The sender's own colors were compared as well.
    colors.original = !colors.original;
    renderer.set_appearance(colors);
    assert_eq!(is_open(&renderer), Some(false));
    colors.dark = !colors.dark;
    renderer.set_appearance(colors);
    assert_eq!(is_open(&renderer), Some(true));
}

/// A quote with tens of thousands of words costs little beside reading it.
#[test]
fn a_very_large_quote_folds_and_is_not_laid_out() {
    let earlier = "Would Tuesday suit you? ".repeat(8_000);
    let html = format!("<p>Tuesday!</p><blockquote>{earlier}</blockquote>");
    let whole = renderer_of(&html, &Repeated::default());
    let folded = renderer_of(&html, &repeated(&earlier, false));
    assert_eq!(is_open(&folded), Some(false));
    assert!(folded.content_height < 200.0 && whole.content_height > 10_000.0);
}

/// A picture in what is folded waits for those in view, until it is opened.
#[test]
fn pictures_in_the_fold_do_not_load_first() {
    let shown = "https://pictures.example/shown.png";
    let folded = "https://pictures.example/folded.png";
    let mut renderer = GpuEmailRenderer::default();
    let mut earlier = ComparedText::default();
    earlier.push_text(EARLIER);
    let (picture, _) = earlier.open("img", |_| None, String::new);
    earlier.close(picture);
    let end = Repeated {
        end: Some(QuotedEnd {
            words: Arc::from(earlier.as_str()),
            quotes: Quotes::Same,
        }),
        open: false,
    };
    let html = format!(
        "<p>Tuesday! <img src=\"{shown}\" width=\"20\" height=\"20\"></p>\
         <blockquote>{EARLIER}<img src=\"{folded}\" width=\"20\" height=\"20\"></blockquote>"
    );
    let email = renderer
        .prepare_scanned_html(&ScannedHtml::new(&html), false, &end)
        .unwrap();
    renderer.set_email(email);
    assert_eq!(is_open(&renderer), Some(false));
    let first = |renderer: &mut GpuEmailRenderer, url: &str| {
        renderer.set_visible_region(0.0, 600.0);
        renderer.update_image_priorities();
        let id = renderer.email.as_ref().unwrap().document.id();
        renderer
            .resource_priorities
            .lock()
            .unwrap()
            .contains(&crate::remote::resource_key(id, url))
    };
    assert!(first(&mut renderer, shown));
    assert!(!first(&mut renderer, folded));
    let section = renderer.quote_button().unwrap().section;
    renderer.toggle_section(section as usize);
    assert!(first(&mut renderer, folded));
}

#[test]
fn the_text_of_the_message_holds_what_is_folded_and_no_dots() {
    let html = format!("<p>Tuesday!</p><blockquote>{EARLIER}</blockquote>");
    let mut folded = reply(&html);
    let whole = renderer_of(&html, &Repeated::default());
    assert_eq!(folded.plain_text(), whole.plain_text());

    // Select all takes what shows, as with the sender's own sections.
    folded.select_all();
    assert_eq!(folded.selected_text().as_deref(), Some("Tuesday!"));
    let section = folded.quote_button().unwrap().section;
    folded.toggle_section(section as usize);
    folded.select_all();
    let all = folded.selected_text().unwrap();
    assert!(all.contains("Tuesday!") && all.contains("station"), "{all}");
    assert!(!all.contains('•') && !all.contains("..."), "{all}");
}

#[test]
fn find_opens_what_is_folded() {
    let mut folded = reply(&format!(
        "<p>Tuesday!</p><blockquote>{EARLIER}</blockquote>"
    ));
    let (index, count, y) = folded.find("station", 0);
    assert_eq!((index, count), (1, 1));
    assert!(y.is_some());
    assert_eq!(is_open(&folded), Some(true));
    // It is remembered by itself, unlike the sender's sections.
    assert!(!folded.sections_changed());
}

/// Its place would be the top corner, over text it has nothing to do with.
#[test]
fn a_button_in_a_part_that_does_not_show_is_none() {
    for (before, after) in [
        ("<details><summary>More</summary><div>", "</div></details>"),
        ("<div style=\"display:none\">", "</div>"),
        ("<div style=\"visibility:hidden\"><div>", "</div></div>"),
    ] {
        // The text before the quote keeps the section within the part.
        let html =
            format!("<p>Tuesday!</p>{before}<p>Ben</p><blockquote>{EARLIER}</blockquote>{after}");
        assert_eq!(is_open(&reply(&html)), None, "{before}");
    }
    let mut renderer = reply(&format!(
        "<p>Tuesday!</p><details><summary>More</summary><div><p>Ben</p>\
         <blockquote>{EARLIER}</blockquote></div></details>"
    ));
    assert!(renderer.toggle_section(0));
    assert!(is_open(&renderer).is_some());
}

/// Its place follows the zoom.
#[test]
fn the_button_zooms_with_the_message() {
    let mut renderer = reply(&format!(
        "<p>Tuesday!</p><blockquote>{EARLIER}</blockquote>"
    ));
    let before = renderer.quote_button().unwrap();
    renderer.set_zoom(2.0);
    renderer.relayout_now();
    let after = renderer.quote_button().unwrap();
    assert_eq!(after.width, before.width * 2.0);
    assert!(after.y > before.y * 1.5);
}

#[test]
fn a_title_ruled_off_adds_nothing_either() {
    let renderer = reply(&format!(
        "<p>-----Original Message-----</p><p>From: Ben</p><blockquote>{EARLIER}</blockquote>"
    ));
    assert_eq!(is_open(&renderer), None);
}
