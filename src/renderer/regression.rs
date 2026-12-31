use super::*;

fn renderer(html: &str) -> GpuEmailRenderer {
    let mut r = GpuEmailRenderer::default();
    r.set_email(prepare_email_html(html).unwrap());
    r
}

const BODY: &str = "<body style='margin:0'><p style='margin:0;font-size:20px'>Cafe\u{301} hello <a href='https://example.com'>linked world</a></p></body>";

fn assert_line_edge(doc: &HtmlDocument, selector: &str, rtl: bool) -> usize {
    let node = doc
        .get_node(doc.query_selector(selector).unwrap().unwrap())
        .unwrap();
    let text = node
        .element_data()
        .unwrap()
        .inline_layout_data
        .as_ref()
        .unwrap();
    assert_eq!(text.layout.is_rtl(), rtl, "{selector}: {:?}", text.text);
    let width = node.final_layout().size.width;
    for line in text.layout.lines() {
        let metrics = line.metrics();
        let gap = if rtl {
            width - metrics.offset - metrics.advance
        } else {
            metrics.offset
        };
        assert!(
            gap.abs() < 1.0,
            "{selector}: {gap}px from the expected edge"
        );
    }
    text.layout.len()
}

#[test]
fn sanitized_newsletter_preserves_its_directions_links_and_reader_text() {
    let html = flectar_mail_core::mime::sanitize_html(
        "<body dir=ltr><div>مرحباً</div><div dir=auto><bdi>Ada</bdi> שלום \
         (<a dir=ltr href='mailto:ada@example.org'>ada@example.org!</a>)</div></body>",
    );
    let mut r = renderer(&html);
    let email = r.email.as_ref().unwrap();
    assert_line_edge(&email.document, "body > div:first-child", false);
    assert_line_edge(&email.document, "body > div[dir=auto]", true);
    assert!(
        email
            .links
            .iter()
            .any(|link| link.url == "mailto:ada@example.org")
    );
    let text = "Ada שלום (ada@example.org!)";
    assert_eq!(r.find(text, 0).1, 1);
    assert_eq!(r.selected_text().as_deref(), Some(text));
    let rich = r.selected_html();
    assert!(rich.contains("mailto:ada@example.org"), "{rich}");
    assert!(
        !rich.contains(['\u{2066}', '\u{2067}', '\u{2069}']),
        "{rich}"
    );
    assert!(r.reader_items().iter().all(|item| {
        !item
            .name
            .as_str()
            .contains(['\u{2066}', '\u{2067}', '\u{2069}'])
    }));
}

#[test]
fn plain_text_reads_and_copies_mixed_paragraphs_in_logical_order() {
    use flectar_mail_core::mime::{TextSectionKind, decode_text_section};

    let mut message = crate::mail::fixture_messages().remove(0);
    message.html_part = false;
    // Both versions decode to the same paragraph. Only the continuation
    // contains a strong character. The first space on the wire is stuffing.
    for (delsp, first) in [("yes", " ١٢ —  "), ("no", " ١٢ — ")] {
        let header = format!(
            "Content-Type: text/plain; charset=utf-8; format=flowed; delsp={delsp}\r\n\
             Content-Transfer-Encoding: 8bit\r\n"
        );
        let wire = format!(
            "{first}\r\nمرحباً يا سارة\r\n\r\n> See you at 12:30\r\n>> שלום ada@team.example"
        );
        let part = decode_text_section(
            TextSectionKind::Plain,
            None,
            header.as_bytes(),
            wire.as_bytes(),
        )
        .unwrap();
        message.text = Some(part.content);
        let mut r = renderer(&crate::plain_text_view::shown_html(&message, None).unwrap());
        let email = r.email.as_ref().unwrap();
        assert_line_edge(&email.document, "body > div:first-child", true);
        assert_line_edge(&email.document, "body > blockquote > div", false);
        assert_line_edge(&email.document, "blockquote blockquote > div", true);
        assert!(
            email
                .links
                .iter()
                .any(|link| link.url == "mailto:ada@team.example")
        );
        assert!(r.select_all());
        assert_eq!(
            r.selected_text().as_deref(),
            Some("١٢ — مرحباً يا سارة\n\nSee you at 12:30\nשלום ada@team.example")
        );
    }
}

#[test]
fn plain_text_wraps_from_the_paragraph_edge_and_keeps_each_quote_bar() {
    let text = format!(
        "> \u{2066}Ada\u{2069} مرحباً {}\n> Hello\n>> See you\n-- \nשלום",
        "English words ".repeat(12)
    );
    let html = crate::plain_text_view::document(
        &text,
        crate::plain_text_view::Look {
            fixed_width: true,
            ..Default::default()
        },
    );
    let mut r = renderer(&html);
    r.render_cpu_if_needed(360, 480, 1.0).unwrap();
    let doc = &r.email.as_ref().unwrap().document;
    assert!(assert_line_edge(doc, "blockquote > div:first-child", true) > 1);
    assert_line_edge(doc, "blockquote > div:nth-child(2)", false);
    assert_line_edge(doc, ".signature > div:last-child", true);
    let bar = |selector| {
        doc.get_node(doc.query_selector(selector).unwrap().unwrap())
            .unwrap()
            .final_layout()
            .border
    };
    let outer = bar("body > blockquote");
    let inner = bar("blockquote > blockquote");
    assert!(outer.right > 0.0 && outer.left == 0.0);
    assert!(inner.left > 0.0 && inner.right == 0.0);
}

#[test]
fn plain_text_translations_keep_the_target_direction() {
    for rtl in [false, true] {
        let html = crate::mail::text_to_html_in("Ada مرحباً\n> שלום", rtl);
        let email = prepare_email_html(&html).unwrap();
        assert_line_edge(&email.document, "body > div", rtl);
        assert_line_edge(&email.document, "blockquote > div", rtl);
    }
}

fn font_ctx_with_color_emoji() -> (parley::FontContext, parley::fontique::Blob<u8>) {
    use parley::fontique::{Blob, GenericFamily};
    let mut ctx = create_email_font_ctx_with_system_fonts(false);
    let emoji = Blob::new(Arc::new(
        include_bytes!("../../resources/test-fonts/NotoColorEmoji-digits.ttf").as_slice(),
    ) as _);
    let family = ctx.collection.register_fonts(emoji.clone(), None)[0].0;
    ctx.collection
        .set_generic_families(GenericFamily::Emoji, [family].into_iter());
    (ctx, emoji)
}

#[test]
fn issue_454_text_beside_a_block_in_body_counts_toward_the_height() {
    // Blitz lays bare text after a block out in an anonymous block, which the
    // surface must reach as it reaches the same text in a div.
    let bare = renderer(
        "<!doctype html><html><body><blockquote>Quote</blockquote>After 1<br>TAIL MARKER</body></html>",
    );
    let wrapped = renderer(
        "<!doctype html><html><body><blockquote>Quote</blockquote><div>After 1<br>TAIL MARKER</div></body></html>",
    );
    let quote_only =
        renderer("<!doctype html><html><body><blockquote>Quote</blockquote></body></html>");
    assert_eq!(bare.content_height, wrapped.content_height);
    assert!(bare.content_height > quote_only.content_height);
}

#[test]
fn issue_454_links_beside_a_block_can_be_clicked() {
    // The link's text is laid out in the anonymous block, which holds its box.
    let links = |html: &str| renderer(html).email.as_ref().unwrap().links.clone();
    let bare = links(
        "<body><blockquote>Quote</blockquote>See <a href='https://example.com/'>the site</a></body>",
    );
    let wrapped = links(
        "<body><blockquote>Quote</blockquote><div>See <a href='https://example.com/'>the site</a></div></body>",
    );
    assert_eq!(wrapped.len(), 1);
    assert_eq!(bare, wrapped);
}

#[test]
fn issue_454_selections_reach_text_beside_a_block() {
    const HTML: &str = "<body><blockquote>Quote</blockquote>After 1<br>TAIL MARKER</body>";
    let mut r = renderer(HTML);
    let control = InputModifiers::new(true, false, false, false);
    r.handle_key_event("a", true, false, control);
    let all = r.selected_text();
    assert!(
        all.as_deref()
            .is_some_and(|text| text.ends_with("TAIL MARKER")),
        "{all:?}"
    );
    // A new layout, as after a zoom, keeps the selection.
    let bookmark = r.selection_bookmark();
    r.set_email(prepare_email_html(HTML).unwrap());
    r.restore_selection(bookmark);
    assert_eq!(r.selected_text(), all);
    // Control+Shift+End selects to the end of the message.
    r.clear_selection();
    r.handle_key_event(
        "\u{f72b}",
        true,
        false,
        InputModifiers::new(true, true, false, false),
    );
    assert!(
        r.selected_text()
            .is_some_and(|text| text.ends_with("TAIL MARKER")),
        "{:?}",
        r.selected_text()
    );
}

#[test]
fn issue_23_missing_named_font_keeps_digits_out_of_emoji_fallback() {
    let (ctx, emoji) = font_ctx_with_color_emoji();
    let mut prepared = prepare_email_html_with_font_ctx(
        r#"<body style="margin:0;background:#fff"><div style="font-family:'Segoe UI';font-size:20px;color:#000">0123456789</div></body>"#,
        ctx,
    ).unwrap();
    let frame = render_prepared_cpu(&mut prepared, 300, 60, 1.0).unwrap();
    let pixels = frame.picture();
    let dark_pixels = pixels
        .as_slice()
        .iter()
        .filter(|p| p.a > 0 && p.r < 100 && p.g < 100 && p.b < 100)
        .count();
    assert!(
        dark_pixels > 100,
        "digits produced only {dark_pixels} visible pixels"
    );
    prepared.document.visit(|_, node| {
        if let Some(inline) = node
            .element_data()
            .and_then(|e| e.inline_layout_data.as_ref())
        {
            for line in inline.layout.lines() {
                for item in line.items() {
                    if let PositionedLayoutItem::GlyphRun(run) = item {
                        assert_ne!(
                            run.run().font().data.id(),
                            emoji.id(),
                            "plain digits selected the bitmap emoji font"
                        );
                    }
                }
            }
        }
    });
}

#[test]
fn issue_23_report_matches_explicit_text_font_at_multiple_scales() {
    let html = include_str!("../../resources/test-emails/dmarc-report.html");
    let reference = html.replace("Segoe UI", crate::compose_editor::UI_FONT_FAMILY);
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let (ctx, _) = font_ctx_with_color_emoji();
        let mut actual = prepare_email_html_with_font_ctx(html, ctx.clone()).unwrap();
        let mut expected = prepare_email_html_with_font_ctx(&reference, ctx).unwrap();
        let actual = render_prepared_cpu(&mut actual, 520, 900, scale).unwrap();
        let expected = render_prepared_cpu(&mut expected, 520, 900, scale).unwrap();
        assert_eq!(actual.tiles.len(), expected.tiles.len());
        for (actual, expected) in actual.tiles.iter().zip(&expected.tiles) {
            assert_eq!(
                actual.image.to_rgba8().unwrap().as_bytes(),
                expected.image.to_rgba8().unwrap().as_bytes(),
                "fallback changed report glyphs or spacing at scale {scale}"
            );
        }
    }
}

#[test]
fn issue_23_text_fallback_preserves_real_emoji_and_authored_families() {
    let (ctx, emoji) = font_ctx_with_color_emoji();
    let html = r#"<body style="font-family:'Segoe UI'">
        <div id="text">0123456789 # * © ® 1︎ ©︎ ®︎</div>
        <div id="emoji">😀 1️⃣ ©️ ®️</div>
        <div id="authored" style="font-family:'Noto Color Emoji'">0123</div>
        </body>"#;
    let prepared = prepare_email_html_with_font_ctx(html, ctx).unwrap();
    for (id, expect_emoji) in [("text", false), ("emoji", true), ("authored", true)] {
        let node = prepared
            .document
            .get_node(prepared.document.get_element_by_id(id).unwrap())
            .unwrap();
        let inline = node
            .element_data()
            .unwrap()
            .inline_layout_data
            .as_ref()
            .unwrap();
        let mut checked = 0;
        for line in inline.layout.lines() {
            for item in line.items() {
                if let PositionedLayoutItem::GlyphRun(run) = item {
                    if inline.text[run.run().text_range()].trim().is_empty() {
                        continue;
                    }
                    assert_eq!(
                        run.run().font().data.id() == emoji.id(),
                        expect_emoji,
                        "{id}"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 0, "{id} must contain shaped glyphs");
    }
}

#[cfg(feature = "gpu-renderer")]
#[test]
#[ignore = "requires a working WGPU adapter"]
fn issue_23_gpu_paints_text_digits_with_color_emoji_installed() {
    let (ctx, _) = font_ctx_with_color_emoji();
    let mut prepared = prepare_email_html_with_font_ctx(
        "<body style=\"margin:0;color:black;background:white;font:20px 'Segoe UI'\">0123456789</body>", ctx,
    ).unwrap();
    let pixels = render_to_buffer::<anyrender_vello::VelloImageRenderer, _>(
        |scene| paint_scene(scene, &mut prepared.document, 1.0, 300, 60, 0, 0),
        300,
        60,
    );
    let dark_pixels = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[3] > 0 && p[0] < 100 && p[1] < 100 && p[2] < 100)
        .count();
    assert!(dark_pixels > 100);
}

/// A message in 24-pixel text, painted on the CPU with a font whose emoji are pictures, as those of
/// Linux and Apple's systems are.
fn with_emoji_pictures(body: &str) -> slint::SharedPixelBuffer<slint::Rgba8Pixel> {
    let (ctx, _) = font_ctx_with_color_emoji();
    let mut prepared = prepare_email_html_with_font_ctx(
        &format!(
            r#"<body style="margin:0;background:#fff;color:#000;font-size:24px">{body}</body>"#
        ),
        ctx,
    )
    .unwrap();
    render_prepared_cpu(&mut prepared, 120, 80, 1.0)
        .unwrap()
        .picture()
}

fn colored_pixels(pixels: &[slint::Rgba8Pixel]) -> usize {
    let colored = |p: &&slint::Rgba8Pixel| p.r.max(p.g).max(p.b) - p.r.min(p.g).min(p.b) > 60;
    pixels.iter().filter(colored).count()
}

#[test]
fn emoji_that_are_pictures_are_in_color() {
    let upright = colored_pixels(with_emoji_pictures("<div>😀</div>").as_slice());
    assert!(upright > 200, "{upright} pixels in color");
    for (what, style, times) in [
        ("large", "font-size:48px", 4.0),
        (
            "turned",
            "transform:rotate(30deg);width:30px;margin:20px",
            1.0,
        ),
        ("scaled", "transform:scale(2);transform-origin:0 0", 4.0),
        ("in italics", "font-style:italic", 1.0),
        ("on black", "background:#000", 1.0),
    ] {
        let picture = with_emoji_pictures(&format!(
            r#"<div style="height:80px"><div style="{style}">😀</div></div>"#
        ));
        let count = colored_pixels(picture.as_slice());
        let share = count as f64 / upright as f64 / times;
        assert!(
            (0.75..1.33).contains(&share),
            "{what}: {count} pixels in color, upright {upright}"
        );
    }
    let hidden = with_emoji_pictures(r#"<div style="color:transparent">😀</div>"#);
    assert_eq!(colored_pixels(hidden.as_slice()), 0, "text without a color");
}

/// Neighbouring tiles are painted in passes, each with a scene of its own.
#[test]
fn an_emoji_between_two_passes_is_whole() {
    let seam = CPU_TILE_ROWS * CPU_TILES_PER_PASS;
    let rows = |above: u32| {
        let picture = with_emoji_pictures(&format!(
            r#"<div style="height:{above}px"></div><div>😀</div>"#
        ));
        let width = picture.width() as usize;
        picture.as_slice()[above as usize * width..][..width * 28].to_vec()
    };
    let whole = rows(seam - 100);
    assert!(colored_pixels(&whole) > 200);
    assert!(rows(seam - 14) == whole);
}

/// Fonts built like Calibri, whose outlines come with monochrome bitmap
/// strikes. See resources/test-fonts/README.md.
fn bitmap_strike_fonts() -> [(parley::fontique::Blob<u8>, &'static str); 2] {
    use parley::fontique::Blob;
    [
        (
            Blob::new(Arc::new(
                include_bytes!("../../resources/test-fonts/BitmapStrikes-EBDT.ttf").as_slice(),
            ) as _),
            "Flectar EBDT Strikes Test",
        ),
        (
            Blob::new(Arc::new(
                include_bytes!("../../resources/test-fonts/BitmapStrikes-CBDT.ttf").as_slice(),
            ) as _),
            "Flectar CBDT Strikes Test",
        ),
    ]
}

fn prepare_with_font(font: &parley::fontique::Blob<u8>, family: &str) -> PreparedEmail {
    let mut ctx = create_email_font_ctx_with_system_fonts(false);
    ctx.collection.register_fonts(font.clone(), None);
    prepare_email_html_with_font_ctx(
        &format!(
            r#"<body style="margin:0;background:#fff"><div style="font-family:'{family}';font-size:16px;color:#000">FE</div></body>"#
        ),
        ctx,
    )
    .unwrap()
}

#[test]
fn struck_text_has_its_line_through_the_middle() {
    use parley::fontique::{Blob, FontInfoOverride};
    // The first dark row of a text whose letters are transparent, with the ascent for Windows
    // that its font gives.
    let line = |win_ascent: u16, decoration: &str| {
        let mut font = crate::compose_editor::UI_FONT_DATA.to_vec();
        let tables = u16::from_be_bytes([font[4], font[5]]) as usize;
        let os2 = (0..tables)
            .map(|table| 12 + table * 16)
            .find(|at| &font[*at..at + 4] == b"OS/2")
            .map(|at| u32::from_be_bytes(font[at + 8..at + 12].try_into().unwrap()) as usize)
            .unwrap();
        font[os2 + 74..os2 + 76].copy_from_slice(&win_ascent.to_be_bytes());
        let mut ctx = create_email_font_ctx_with_system_fonts(false);
        ctx.collection.register_fonts(
            Blob::new(Arc::new(font)),
            Some(FontInfoOverride {
                family_name: Some("Struck"),
                ..FontInfoOverride::default()
            }),
        );
        let mut prepared = prepare_email_html_with_font_ctx(
            &format!(
                "<body style='margin:0;background:#fff'><p style='margin:0;font:60px/100px Struck;\
                 color:transparent;text-decoration:{decoration} #000'>nnnn</p></body>"
            ),
            ctx,
        )
        .unwrap();
        let frame = render_prepared_cpu(&mut prepared, 100, 100, 1.0).unwrap();
        let pixels = frame.picture();
        pixels
            .as_slice()
            .chunks(pixels.width() as usize)
            .position(|row| row[20].a > 0 && row[20].r < 80)
            .unwrap()
    };
    // The font's own ascent.
    let ascent = 1932;
    for decoration in ["line-through", "overline"] {
        let (said, unsaid) = (line(ascent, decoration), line(0, decoration));
        assert_eq!(
            said, unsaid,
            "{decoration} of a font without one for Windows"
        );
        assert!(unsaid + 15 < line(0, "underline"), "{decoration}");
    }
}

#[test]
fn issue_342_bitmap_strikes_draw_from_outlines() {
    for (font, family) in bitmap_strike_fonts() {
        let mut prepared = prepare_with_font(&font, family);
        let frame = render_prepared_cpu(&mut prepared, 120, 40, 1.0).unwrap();
        let dark_pixels = frame
            .picture()
            .as_slice()
            .iter()
            .filter(|p| p.a > 0 && p.r < 100 && p.g < 100 && p.b < 100)
            .count();
        assert!(
            dark_pixels > 30,
            "{family}: the CPU renderer drew {dark_pixels} dark pixels"
        );

        // Vello's GPU scene dropped glyphs with a byte-aligned mask and drew
        // bit-aligned ones white, instead of drawing their outlines.
        #[cfg(feature = "gpu-renderer")]
        {
            let mut scene = vello::Scene::new();
            paint_scene(
                &mut VelloScenePainter::new(&mut scene),
                &mut prepared.document,
                1.0,
                120,
                40,
                0,
                0,
            );
            let resources = &scene.encoding().resources;
            let outlines: usize = resources
                .glyph_runs
                .iter()
                .filter(|run| run.font.data.id() == font.id())
                .map(|run| run.glyphs.len())
                .sum();
            assert_eq!(outlines, 2, "{family}: F and E must be drawn from outlines");
        }
    }
}

// Core Text doesn't hint, and the bytecode of Arial and Comic Sans leaves steps in their curves.
#[cfg(all(feature = "gpu-renderer", target_vendor = "apple"))]
#[test]
fn text_on_apple_is_unhinted_with_its_baseline_on_a_whole_row() {
    for scale in [1.0, 1.25, 2.0] {
        let mut prepared = prepare_email_html(
            "<body style='margin:0;font:15.3px/21.7px Arial'>One<br>Two\
             <p style='margin:0;transform:scale(1.3);transform-origin:0 0'>Three<br>Four</p></body>",
        )
        .unwrap();
        prepared.document.set_viewport(Viewport::new(
            300,
            200,
            scale,
            blitz_traits::shell::ColorScheme::Light,
        ));
        prepared.document.resolve(0.0);
        let mut scene = vello::Scene::new();
        paint_scene(
            &mut VelloScenePainter::new(&mut scene),
            &mut prepared.document,
            scale.into(),
            300,
            200,
            0,
            0,
        );
        let resources = &scene.encoding().resources;
        assert_eq!(resources.glyph_runs.len(), 4);
        let scaled = resources
            .glyph_runs
            .iter()
            .filter(|run| run.transform.matrix[3] > 1.0);
        assert_eq!(scaled.count(), 2);
        for run in &resources.glyph_runs {
            assert!(!run.hint, "hinted at {scale}");
            for glyph in &resources.glyphs[run.glyphs.clone()] {
                let y = run.transform.translation[1] + run.transform.matrix[3] * glyph.y;
                assert!((y - y.round()).abs() < 1e-3, "baseline {y} at {scale}");
            }
        }
    }
}

#[cfg(feature = "gpu-renderer")]
#[test]
#[ignore = "requires a working WGPU adapter"]
fn issue_342_gpu_paints_bitmap_strike_fonts() {
    for (font, family) in bitmap_strike_fonts() {
        let mut prepared = prepare_with_font(&font, family);
        prepared.document.resolve(0.0);
        let pixels = render_to_buffer::<anyrender_vello::VelloImageRenderer, _>(
            |scene| paint_scene(scene, &mut prepared.document, 1.0, 120, 40, 0, 0),
            120,
            40,
        );
        let dark_pixels = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 0 && p[0] < 100 && p[1] < 100 && p[2] < 100)
            .count();
        assert!(
            dark_pixels > 30,
            "{family}: the GPU drew {dark_pixels} dark pixels"
        );
    }
}

#[test]
fn default_link_color_preserves_sender_styles() {
    use blitz_dom::util::ToColorColor;
    let mut prepared = prepare_email_html(
        "<style>.brand { color:#008000 }</style><body style='margin:0;background:white;font-size:20px'>\
         <a href='https://example.com'>Default</a> \
         <a class='brand' href='https://example.com'>Brand</a> \
         <a style='color:white;background:#008000' href='https://example.com'>Button</a></body>",
    ).unwrap();
    let frame = render_prepared_cpu(&mut prepared, 520, 100, 1.0).unwrap();
    let pixels = frame.picture();
    assert!(
        pixels
            .as_slice()
            .iter()
            .any(|p| (p.r, p.g, p.b) == (9, 105, 218))
    );
    assert!(
        pixels
            .as_slice()
            .iter()
            .any(|p| (p.r, p.g, p.b) == (0, 128, 0))
    );
    let document = &prepared.document;
    let colors: Vec<_> = prepared
        .links
        .iter()
        .map(|link| {
            let hit = document
                .hit(
                    (link.x + link.width / 2.0) * 520.0,
                    (link.y + link.height / 2.0) * 520.0,
                )
                .unwrap();
            document
                .get_node(hit.node_id)
                .unwrap()
                .primary_styles()
                .unwrap()
                .get_inherited_text()
                .color
                .as_color_color()
                .to_rgba8()
                .to_u8_array()
        })
        .collect();
    assert_eq!(
        colors,
        [[9, 105, 218, 255], [0, 128, 0, 255], [255, 255, 255, 255]]
    );
}

#[test]
fn issue_16_digits_paint_with_a_deterministic_fallback() {
    let font_ctx = create_email_font_ctx_with_system_fonts(false);
    let mut prepared = prepare_email_html_with_font_ctx(
        r#"<body style="margin:0;background:#fff"><div style="font-family:'Segoe UI';font-size:20px;color:#000">0123456789</div></body>"#,
        font_ctx,
    )
    .unwrap();
    let frame = render_prepared_cpu(&mut prepared, 240, 60, 1.0).unwrap();
    let pixels = frame.picture();
    let dark_pixels = pixels
        .as_slice()
        .iter()
        .filter(|pixel| pixel.a > 0 && pixel.r < 100 && pixel.g < 100 && pixel.b < 100)
        .count();
    assert!(dark_pixels > 100, "digits produced no visible outlines");
}

#[test]
fn reader_mode_keeps_directions_in_quotes_and_around_anonymous_blocks() {
    let rows = |html| {
        renderer(html)
            .reader_items()
            .into_iter()
            .filter(|row| row.url.is_empty())
            .map(|row| (row.name.to_string(), row.rtl))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        rows("<blockquote dir=rtl><p>123</p><p dir=ltr>News</p></blockquote>"),
        [("123".to_owned(), true), ("News".to_owned(), false)],
    );
    assert_eq!(
        rows("<div dir=rtl>مرحبا<p dir=ltr>News</p>123</div>"),
        [
            ("مرحبا".to_owned(), true),
            ("News".to_owned(), false),
            ("123".to_owned(), true)
        ],
    );
}

#[test]
fn issue_16_reader_mode_keeps_text_around_nested_blocks() {
    let html = include_str!("../../resources/test-emails/dmarc-report.html");
    let r = renderer(html);
    let items = r.reader_items();
    let reader_text = items
        .iter()
        .filter(|item| item.url.is_empty())
        .map(|item| item.name.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(reader_text.contains("2026-09-09 00:00:00 UTC"));
    assert!(reader_text.contains("Please do not respond to this e-mail"));
    assert!(items.iter().any(|item| {
        item.url == "https://privacy.microsoft.com/en-us/privacystatement"
            && item.name == "Privacy Statement"
    }));
}

/// Run alone; reports application tile latency, not compositor frame time.
#[test]
#[ignore = "isolated scroll latency probe"]
fn scroll_latency_probe() {
    for (name, html) in [
        (
            "paragraphs",
            format!(
                "<body>{}</body>",
                "<p>Ordinary <b>formatted email text</b> and more words.</p>".repeat(250)
            ),
        ),
        (
            "long-inline",
            format!(
                "<body><p>{}</p></body>",
                "Ordinary <b>formatted email text</b> and more words. ".repeat(800)
            ),
        ),
        (
            "newsletter",
            include_str!("../../resources/test-emails/revolut-precision.html").to_owned(),
        ),
    ] {
        let mut r = renderer(&html);
        r.render_cpu_if_needed(700, 700, 1.0).unwrap();
        let layouts = r.layout_count;
        let mut timings = Vec::new();
        let end = (r.content_height - 700.0).max(0.0) as usize;
        for y in (0..end).step_by(30) {
            let start = Instant::now();
            if r.set_visible_region(y as f32, 700.0) {
                r.render_cpu_if_needed(700, 700, 1.0).unwrap();
                timings.push(start.elapsed().as_micros());
            }
            assert!(r.tiles.len() <= 6);
        }
        assert_eq!(r.layout_count, layouts, "scrolling must never relayout");
        timings.sort_unstable();
        if !timings.is_empty() {
            eprintln!(
                "{name}: {} tile updates, median {} us, p95 {} us, max {} us",
                timings.len(),
                timings[timings.len() / 2],
                timings[timings.len() * 95 / 100],
                timings.last().unwrap()
            );
        }
    }
}

#[test]
fn scrolling_reuses_pixels_and_layout_with_a_bounded_cache() {
    let mut r = renderer(&format!(
        "<body style='margin:0'>{}</body>",
        "<p style='height:110px;margin:0'>Scrollable words</p>".repeat(100)
    ));
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    let first = r.tiles[&1].image.clone();
    let layouts = r.layout_count;
    let tiles = r.tile_count;
    assert!(!r.set_visible_region(30.0, 900.0));
    assert!(r.render_cpu_if_needed(520, 900, 1.0).unwrap().is_none());
    assert_eq!(r.tile_count, tiles);
    r.set_visible_region(300.0, 900.0);
    r.render_cpu_if_needed(520, 900, 1.0).unwrap().unwrap();
    assert_eq!(r.tiles[&1].image, first);
    assert_eq!(r.tile_count, tiles + 1);
    for y in [8000.0, 4000.0, 1000.0, 0.0] {
        r.set_visible_region(y, 900.0);
        r.render_cpu_if_needed(520, 900, 1.0).unwrap();
        assert!(r.tiles.len() <= 7);
        assert_eq!(r.layout_count, layouts);
    }
    r.clear();
    assert!(r.tiles.is_empty() && r.backend.borrow().cpu_painter.is_none());
}

#[test]
fn exact_tile_boundary_has_only_one_overscan_tile() {
    assert_eq!(
        desired_tile_range(0.0, 512.0, 4096.0, 256.0, EMAIL_TILE_OVERSCAN),
        0..=2
    );
    assert_eq!(
        desired_tile_range(512.0, 512.0, 4096.0, 256.0, EMAIL_TILE_OVERSCAN),
        1..=4
    );
}

#[test]
fn memory_pressure_keeps_only_the_visible_tiles_until_it_passes() {
    let mut r = renderer(&format!(
        "<body style='margin:0'>{}</body>",
        "<p style='height:110px;margin:0'>Scrollable words</p>".repeat(100)
    ));
    let tiles = |r: &GpuEmailRenderer| r.tiles.keys().copied().collect::<Vec<_>>();
    r.set_visible_region(2000.0, 900.0);
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    // Tiles 7 to 11 show 2000-2900; 6 and 12 are overscan.
    assert_eq!(tiles(&r), [6, 7, 8, 9, 10, 11, 12]);

    assert!(r.release_caches(Instant::now() + Duration::from_secs(600)));
    assert_eq!(tiles(&r), [7, 8, 9, 10, 11]);
    assert!(r.backend.borrow().cpu_painter.is_none());
    assert_eq!(r.retained_tiles().len(), 5);
    // Scrolling paints what it reveals, still without overscan.
    r.set_visible_region(2200.0, 900.0);
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    assert_eq!(tiles(&r), [8, 9, 10, 11, 12]);

    // Once the pressure window has passed, overscan comes back.
    r.release_caches(Instant::now());
    assert!(r.set_visible_region(2200.0, 900.0));
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    assert_eq!(tiles(&r), [7, 8, 9, 10, 11, 12, 13]);
}

#[test]
fn releasing_paint_buffers_keeps_the_painter_and_its_pixels() {
    let mut r = renderer(&format!(
        "<body style='margin:0'>{}</body>",
        "<p style='margin:0;font-size:20px'>Cafe\u{301} hello <a href='https://example.com'>linked world</a></p>".repeat(40)
    ));
    let pixels = |r: &GpuEmailRenderer| {
        r.tiles
            .iter()
            .map(|(index, tile)| {
                let rgb = tile.image.to_rgb8().expect("tiles are RGB");
                (*index, rgb.as_bytes().to_vec())
            })
            .collect::<Vec<_>>()
    };
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    let painted = pixels(&r);
    assert!(!painted.is_empty());

    r.release_paint_buffers();
    assert!(
        r.backend.borrow().cpu_painter.is_some(),
        "the prepared glyphs stay"
    );
    r.tiles.clear();
    r.region_dirty = true;
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    assert_eq!(pixels(&r), painted);
}

/// What the painter gives back at rest changes nothing in what it paints next,
/// glyphs and a picture with the grain of a photo, scaled in and out.
#[test]
fn a_photo_and_text_painted_after_a_rest_are_the_same() {
    use base64::Engine;
    let mut grain = 1_u32;
    let photo = image::RgbImage::from_fn(300, 200, |x, y| {
        grain = grain.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let shade = (x / 3 + y / 4) as u8 + (grain >> 28) as u8;
        image::Rgb([shade, 200 - shade, shade / 2 + 60])
    });
    let mut png = std::io::Cursor::new(Vec::new());
    photo.write_to(&mut png, image::ImageFormat::Png).unwrap();
    let html = format!(
        "<body style='margin:0'>{}<img style='display:block;width:410px' src='data:image/png;base64,{}'></body>",
        "<p style='margin:0;font-size:20px'>Cafe\u{301} hello <a href='https://example.com'>linked world</a></p>".repeat(6),
        base64::engine::general_purpose::STANDARD.encode(png.into_inner())
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut r = GpuEmailRenderer::default();
    r.configure_resources(runtime.handle().clone(), false)
        .unwrap();
    let email = r.prepare_email_html(&html, false).unwrap();
    r.set_email(email);
    for _ in 0..200 {
        if picture_loaded(&r) {
            break;
        }
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
        r.poll_resources();
    }
    assert!(picture_loaded(&r), "the picture should load");

    let pixels = |r: &GpuEmailRenderer| {
        r.tiles
            .iter()
            .map(|(index, tile)| {
                let rgb = tile.image.to_rgb8().expect("tiles are RGB");
                (*index, rgb.as_bytes().to_vec())
            })
            .collect::<Vec<_>>()
    };
    for scale in [1.0, 1.25, 2.0] {
        r.render_cpu_if_needed(520, 900, scale).unwrap();
        let painted = pixels(&r);
        assert!(!painted.is_empty());

        r.release_paint_buffers();
        assert_eq!(pixels(&r), painted, "a rest leaves the tiles as they are");
        r.tiles.clear();
        r.region_dirty = true;
        r.render_cpu_if_needed(520, 900, scale).unwrap();
        assert!(pixels(&r) == painted, "at a scale of {scale}");
    }
}

/// Whatever comes after a rest, or after a phone's app was off the screen, a
/// message whose tiles were packed shows the same pictures as one whose tiles
/// weren't, and paints no tile more.
#[cfg(desktop)]
#[test]
fn packed_tiles_show_the_same_after_a_rest() {
    type Step = fn(&mut GpuEmailRenderer);
    const STEPS: [(&str, Step, f32); 7] = [
        ("the same view", |_| {}, 1.0),
        (
            "a scroll",
            |r| assert!(r.set_visible_region(700.0, 600.0)),
            1.0,
        ),
        ("a selection", |r| assert!(r.select_all()), 1.0),
        ("find", |r| assert!(r.find("linked", 1).1 > 0), 1.0),
        ("a zoom", |r| r.set_zoom(1.5), 1.0),
        ("another scale", |_| {}, 2.0),
        (
            "another message",
            |r| r.set_email(prepare_email_html("<body>Another <b>one</b></body>").unwrap()),
            2.0,
        ),
    ];
    let html = format!(
        "<body style='margin:0'>{}</body>",
        "<p style='font-size:20px'>Cafe\u{301} hello <a href='https://example.com'>linked world</a></p>".repeat(60)
    );
    type Pack = fn(&mut GpuEmailRenderer);
    // Whether tiles rest packed is up to the thread, so each has its own.
    let pictures = |rest: bool, pack: Pack| {
        let html = html.clone();
        std::thread::spawn(move || {
            if rest {
                crate::packed_tiles::enable();
            }
            let mut r = renderer(&html);
            r.set_visible_region(0.0, 600.0);
            r.render_cpu_if_needed(520, 600, 1.0).unwrap();
            STEPS.map(|(step, take, scale)| {
                pack(&mut r);
                take(&mut r);
                r.render_cpu_if_needed(520, 600, scale).unwrap();
                let tiles: Vec<_> = r
                    .retained_tiles()
                    .iter()
                    .map(|tile| tile.image.to_rgba8().unwrap().as_bytes().to_vec())
                    .collect();
                assert!(!tiles.is_empty(), "{step}");
                (step, tiles, r.tile_count)
            })
        })
        .join()
        .unwrap()
    };
    let kept = pictures(false, |_| {});
    let rested = pictures(true, |_| crate::packed_tiles::pack_all());
    let off_screen = pictures(false, GpuEmailRenderer::pack_tiles);
    for ((kept, rested), off_screen) in kept.into_iter().zip(rested).zip(off_screen) {
        assert!(kept == rested, "{} differs after a rest", kept.0);
        assert!(kept == off_screen, "{} differs after a leave", kept.0);
    }
}

/// While a phone's app is off the screen its tiles hold no pixels, and memory
/// pressure has nothing to show. A photo that doesn't pack stays as it is.
#[test]
fn tiles_hold_no_pixels_off_the_screen() {
    let pixels = |r: &GpuEmailRenderer| -> Vec<_> {
        r.retained_tiles()
            .iter()
            .map(|tile| tile.image.to_rgba8().unwrap().as_bytes().to_vec())
            .collect()
    };
    let mut r = renderer(&long_message());
    r.set_visible_region(0.0, 900.0);
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    let shown = pixels(&r);
    assert!(shown.len() > 1);
    r.pack_tiles();
    r.pack_tiles();
    assert!(r.tiles.values().all(|tile| tile.image.size().width == 0));
    assert!(!r.release_caches(Instant::now()));
    let left = r.tiles.len();
    r.unpack_tiles();
    assert!(left > 0 && pixels(&r) == shown[..left]);

    let mut state = 0x2545_f491_u32;
    let mut noise = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(600, 256);
    for byte in noise.make_mut_bytes() {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        *byte = (state >> 11) as u8;
    }
    r.tiles.get_mut(&0).unwrap().image = slint::Image::from_rgba8_premultiplied(noise);
    r.pack_tiles();
    assert_eq!(r.tiles[&0].image.size().width, 600);
}

/// Tiles meet on whole device pixels whatever the display scale and the zoom,
/// so none is resampled and no seam shows between two.
#[test]
fn tiles_are_whole_device_rows_at_every_scale_and_zoom() {
    for scale in [1.0, 1.25, 2.0] {
        for zoom in [0.5, 0.98, 1.2] {
            let mut r = renderer(&long_message());
            r.set_zoom(zoom);
            r.set_visible_region(0.0, 900.0);
            let frame = r.render_cpu_if_needed(520, 900, scale).unwrap().unwrap();
            let device = |of_width: f32| of_width * r.layout_width * scale;
            let mut top = 0;
            for tile in &frame.tiles {
                let rows = tile.image.size().height;
                assert_eq!(rows, 256, "scale {scale}, zoom {zoom}");
                assert!((device(tile.y) - top as f32).abs() < 0.01);
                assert!((device(tile.height) - rows as f32).abs() < 0.01);
                top += rows;
            }
            assert!(top as f32 >= 900.0 * scale, "scale {scale}, zoom {zoom}");
        }
    }
}

#[test]
fn hidpi_tiles_are_opaque_rgb_and_as_tall_as_at_any_scale() {
    let mut r = renderer(&format!(
        "<body style='margin:0'>{}</body>",
        "<p style='height:110px;margin:0'>Scrollable words</p>".repeat(100)
    ));
    let frame = r.render_cpu_if_needed(520, 900, 2.0).unwrap().unwrap();
    // 900 logical pixels need tiles 0 to 7 of 128; tile 8 is the overscan.
    assert_eq!(frame.tiles.len(), 9);
    for tile in &frame.tiles {
        let pixels = tile.image.to_rgb8().expect("tiles are RGB");
        assert_eq!((pixels.width(), pixels.height()), (1040, 256));
    }
    r.set_visible_region(2000.0, 900.0);
    let frame = r.render_cpu_if_needed(520, 900, 2.0).unwrap().unwrap();
    assert!(frame.tiles.len() <= 10);
}

#[test]
fn scroll_steps_prioritize_visible_tiles_and_discard_obsolete_work() {
    let mut r = renderer(&format!(
        "<body>{}</body>",
        "<p style='height:100px'>Words</p>".repeat(150)
    ));
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    let layouts = r.layout_count;
    let step = |r: &mut GpuEmailRenderer| {
        r.render_cpu(520.0, 900.0, 1.0, PaintExtent::ScrollStep)
            .unwrap();
        r.tiles.keys().copied().collect::<Vec<_>>()
    };
    // Tiles 19 to 23 show 5000-5900. How many a step paints depends on how
    // long they take, but what shows comes first, from the top.
    r.set_visible_region(5000.0, 900.0);
    assert!(r.needs_repaint());
    let mut held = Vec::new();
    while r.needs_repaint() || r.needs_margin() {
        let before = std::mem::replace(&mut held, step(&mut r));
        assert!(held.len() > before.len(), "a step paints something");
        assert!(
            [19..=20, 19..=22, 19..=24, 18..=24]
                .into_iter()
                .any(|tiles| held.iter().copied().eq(tiles)),
            "{held:?}"
        );
    }
    assert!(r.is_settled());

    // Back at the top before a step came, nothing is painted for in between.
    r.set_visible_region(9000.0, 900.0);
    r.set_visible_region(0.0, 900.0);
    while r.needs_repaint() || r.needs_margin() {
        step(&mut r);
    }
    assert!(r.tiles.keys().copied().eq(0..=4));
    assert_eq!(r.layout_count, layouts);
}

/// Two neighbours cost less in one pass than in two, but none of them may keep
/// a tile that shows waiting.
#[test]
fn passes_start_with_what_shows_and_pair_neighbours() {
    let passes = |missing: &[u32], in_view| {
        tile_passes(missing.iter().copied().collect(), in_view)
            .into_iter()
            .map(|pass| (*pass.start(), *pass.end()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        passes(&[18, 19, 20, 21, 22, 23, 24], 19..=23),
        [(19, 20), (21, 22), (23, 24), (18, 18)]
    );
    // A scroll down or up brings in the tile beyond along with the one in view.
    assert_eq!(passes(&[24, 25], 20..=24), [(24, 25)]);
    assert_eq!(passes(&[17, 18], 18..=22), [(17, 18)]);
    assert_eq!(passes(&[0, 5], 0..=4), [(0, 0), (5, 5)]);
    assert!(passes(&[], 0..=4).is_empty());
}

/// A message laid out again during a scroll, as a zoom does, is painted as far
/// as it showed before, however long that keeps the step.
#[test]
fn a_step_paints_all_that_showed_before() {
    let mut r = renderer(&long_message());
    r.set_visible_region(0.0, 9000.0);
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    r.set_zoom(1.1);
    r.render_cpu(520.0, 900.0, 1.0, PaintExtent::ScrollStep)
        .unwrap()
        .expect("the message is painted at its new zoom");
    assert!(!r.needs_repaint());
}

/// The pane says in its own pixels what shows, whatever the zoom, and gets the
/// same back.
#[test]
fn the_part_that_shows_follows_the_zoom() {
    let mut r = renderer(&long_message());
    r.set_visible_region(300.0, 700.0);
    assert_eq!(r.visible_region(), (300.0, 700.0));
    // The view keeps its height, and the top of the message it showed.
    r.set_zoom(2.0);
    assert_eq!(r.visible_region(), (600.0, 700.0));
    r.set_visible_region(-300.0, 700.0);
    assert_eq!(r.visible_region(), (0.0, 400.0));
}

/// A reader stays as large while its message zooms out to fit, and shows more
/// of it. A quote shrinks whole to the width of its composer, so another width
/// shows another part of it, which mustn't wait for the next scroll.
#[test]
fn fitting_a_message_keeps_what_shows() {
    let wide = format!(
        "<body style='margin:0'><table width='1040' style='width:1040px;max-width:none'>\
         {}</table></body>",
        "<tr><td height='400'>Newsletter</td></tr>".repeat(10)
    );
    let shows = |r: &GpuEmailRenderer, width: f32| {
        let more = 1040.0 / width;
        assert!((r.visible_scroll_y / (700.0 * more) - 1.0).abs() < 0.01);
        assert!((r.visible_height / (500.0 * more) - 1.0).abs() < 0.01);
        assert!(!r.needs_repaint());
    };
    let mut r = renderer(&wide);
    r.set_auto_fit(true);
    r.set_visible_region(700.0, 500.0);
    r.render_cpu_if_needed(520, 500, 1.0).unwrap();
    assert!(r.zoom < 0.6, "zoom {}", r.zoom);
    shows(&r, 520.0);
    let mut r = renderer(&wide);
    r.set_auto_fit(true);
    // The narrowest takes more than zooming out does.
    for width in [520.0, 780.0, 400.0, 600.0] {
        r.render_scaled_to_width(700.0, width, 500.0, 1.0)
            .unwrap()
            .expect("the quote is painted for its new width");
        shows(&r, width);
    }
}

/// The pane still reports what it shows once its message is closed. A frame
/// asked for then can't paint anything, so it must not lead to another one.
#[test]
fn a_closed_message_leaves_nothing_to_paint() {
    let mut r = renderer(BODY);
    assert!(r.set_visible_region(0.0, 900.0));
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    r.clear();
    for top in [0.0, 300.0] {
        assert!(!r.set_visible_region(top, 900.0));
        r.set_zoom(1.5);
        assert!(r.render_cpu_if_needed(520, 900, 1.0).unwrap().is_none());
        assert!(!r.needs_repaint() && !r.needs_margin());
    }
}

/// A message that opens or changes paints what it shows first. The tiles
/// around that follow once the reader rests.
#[test]
fn the_view_is_painted_before_the_tiles_around_it() {
    let mut r = renderer(&long_message());
    let tiles = |r: &GpuEmailRenderer| r.tiles.keys().copied().collect::<Vec<_>>();
    r.set_visible_region(1000.0, 500.0);
    r.render_cpu(520.0, 900.0, 1.0, PaintExtent::InView)
        .unwrap()
        .expect("the message is painted");
    assert_eq!(tiles(&r), [3, 4, 5]);
    assert!(r.needs_margin() && !r.needs_repaint());
    // Asked again, there is nothing to paint in view.
    assert!(
        r.render_cpu(520.0, 900.0, 1.0, PaintExtent::InView)
            .unwrap()
            .is_none()
    );
    r.render_cpu_if_needed(520, 900, 1.0)
        .unwrap()
        .expect("the tiles around the view are painted");
    assert_eq!(tiles(&r), [2, 3, 4, 5, 6]);
    assert!(!r.needs_margin());
}

/// The body starts below the message's heading, so at the top less of it
/// shows than the pane is tall.
#[test]
fn only_the_part_of_the_pane_the_body_covers_is_painted() {
    let mut r = renderer(&long_message());
    let mut tiles = |top: f32, height: f32| {
        r.set_visible_region(top, height);
        r.render_cpu(520.0, 900.0, 1.0, PaintExtent::InView)
            .unwrap();
        r.tiles.keys().copied().collect::<Vec<_>>()
    };
    assert_eq!(tiles(-300.0, 700.0), [0, 1]);
    assert_eq!(tiles(0.0, 700.0), [0, 1, 2]);
    // Out of view altogether, it keeps the tiles it starts with.
    r.set_visible_region(-900.0, 700.0);
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    assert!(r.tiles.keys().copied().eq(0..=1));
}

/// A pane that shows less of a message than before lets go of the pixels it
/// no longer needs, and the view hears of it though nothing is painted.
#[test]
fn a_smaller_view_gives_its_tiles_back() {
    let mut r = renderer(&long_message());
    r.set_overlay_selection(true);
    r.set_visible_region(0.0, 700.0);
    r.render_cpu_if_needed(520, 700, 1.0).unwrap();
    assert!(r.tiles.keys().copied().eq(0..=3));
    let painted = r.tile_count;

    assert!(r.set_visible_region(0.0, 440.0));
    let frame = r
        .render_cpu_if_needed(520, 700, 1.0)
        .unwrap()
        .expect("the view must drop the tile");
    assert_eq!(frame.tiles.len(), 3);
    assert_eq!(r.tile_count, painted);
}

#[derive(Default)]
pub(super) struct DeferredImages(
    std::sync::Mutex<Vec<(String, Box<dyn blitz_traits::net::NetHandler>)>>,
    /// How often an image was decoded again.
    std::sync::atomic::AtomicUsize,
);
impl blitz_traits::net::NetProvider for DeferredImages {
    fn fetch(
        &self,
        _: usize,
        request: blitz_traits::net::Request,
        handler: Box<dyn blitz_traits::net::NetHandler>,
    ) {
        // One it has already, to decode at the size it shows.
        if let blitz_traits::net::Body::Bytes(bytes) = request.body {
            self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            handler.bytes(request.url.to_string(), bytes);
            return;
        }
        self.0
            .lock()
            .unwrap()
            .push((request.url.to_string(), handler));
    }
}
impl DeferredImages {
    pub(super) fn deliver(&self, suffix: &str, bytes: Vec<u8>) {
        let mut queued = self.0.lock().unwrap();
        let index = queued
            .iter()
            .position(|(url, _)| url.ends_with(suffix))
            .unwrap();
        let (url, handler) = queued.remove(index);
        drop(queued);
        handler.bytes(url, blitz_traits::net::Bytes::from(bytes));
    }
}

/// A picture whose size the message doesn't give, as a phone's mail writes it,
/// pushes nothing away that is read below it.
#[test]
fn a_picture_that_gets_its_size_above_the_view_leaves_the_text_in_place() {
    const PICTURE: f32 = 300.0;
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(90, PICTURE as u32, image::Rgb([0, 180, 0]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let lines = |name: &str| -> String { (0..60).map(|n| format!("{name} {n}<br>")).collect() };
    let (before, after) = (lines("before"), lines("after"));
    for html in [
        // All of it is one paragraph, or the picture is a block of its own.
        format!("{before}<img src='https://example.com/a.png'><br>{after}"),
        format!(
            "<p>{before}</p><img style='display:block' src='https://example.com/a.png'>\
             <p>{after}</p>"
        ),
    ] {
        // Where the line with `text` is in the document.
        let line = |r: &GpuEmailRenderer, text: &str| {
            let document = &r.email.as_ref().unwrap().document;
            let found = r.unit_order.iter().find_map(|&id| {
                let inline = super::text::inline(document, id)?;
                let at = inline.text.find(text)?;
                let mut lines = inline.layout.lines();
                let line = lines.find(|line| line.text_range().contains(&at))?;
                let y = line.metrics().block_min_coord / inline.layout.scale();
                let node = document.get_node(id)?;
                Some(node.absolute_position(0.0, 0.0).y + inline.block_offset + y)
            });
            found.unwrap()
        };
        let opened = |top: &str, above: f32| {
            let (mut r, provider) = deferred(&html, 520, 1.0);
            r.render_cpu_if_needed(520, 400, 1.0).unwrap();
            let top = line(&r, top) - above;
            r.set_visible_region(top, 400.0);
            r.render_cpu_if_needed(520, 400, 1.0).unwrap();
            (r, provider, top)
        };
        let arrives = |r: &mut GpuEmailRenderer, provider: &DeferredImages| {
            let before = r.content_height;
            provider.deliver("a.png", png.clone());
            r.render_cpu_if_needed(520, 400, 1.0).unwrap().unwrap();
            let grown = r.content_height - before;
            assert!(grown > PICTURE / 2.0, "it had its size: {grown}");
            grown
        };

        // It's above the view, and what shows stays.
        let (mut r, provider, top) = opened("after 20", 7.0);
        let grown = arrives(&mut r, &provider);
        assert!((r.view_moved.get() - grown).abs() < 1.0, "{html}");
        assert!((r.visible_region().0 - top - grown).abs() < 1.0, "{html}");
        assert!((line(&r, "after 20") - r.visible_region().0 - 7.0).abs() < 1.0);

        // It's in the view or below it, and what is before it stays.
        for text in ["before 55", "before 10"] {
            let (mut r, provider, top) = opened(text, 7.0);
            arrives(&mut r, &provider);
            assert_eq!(r.view_moved.get(), 0.0, "{html}");
            assert_eq!(r.visible_region().0, top, "{html}");
        }

        // The start of a message stays at its start.
        let (mut r, provider) = deferred(&html, 520, 1.0);
        r.render_cpu_if_needed(520, 400, 1.0).unwrap();
        arrives(&mut r, &provider);
        assert_eq!((r.view_moved.get(), r.visible_region().0), (0.0, 0.0));
    }
}

#[test]
fn image_updates_preserve_fixed_layout_and_invalidate_only_affected_tiles() {
    let provider = Arc::new(DeferredImages::default());
    let html = "<body style='margin:0'><div style='height:600px'>Top</div><img src='https://example.com/fixed.png' width='90' height='60'><div style='height:1400px'>Bottom</div><img src='https://example.com/auto.png'></body>";
    let mut r = GpuEmailRenderer::default();
    r.set_email(prepare_email_html_with_provider(html, Some(provider.clone())).unwrap());
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    let top = r.tiles[&0].image.clone();
    let layouts = r.layout_count;
    let tiles = r.tile_count;
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(90, 60, image::Rgba([0, 180, 0, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    provider.deliver("fixed.png", png.get_ref().clone());
    r.render_cpu_if_needed(520, 900, 1.0).unwrap().unwrap();
    assert_eq!(r.layout_count, layouts);
    assert_eq!(r.tile_count, tiles + 1);
    assert_eq!(r.tiles[&0].image, top);
    let pixels = r.tiles[&2].image.to_rgba8().unwrap();
    assert!(
        pixels
            .as_slice()
            .iter()
            .any(|p| p.r < 10 && p.g > 150 && p.b < 10)
    );
    provider.deliver("auto.png", png.into_inner());
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    assert_eq!(
        r.layout_count,
        layouts + 1,
        "intrinsic sizing must still trigger layout"
    );
}

pub(super) fn png(width: u32, height: u32) -> Vec<u8> {
    png_of([0, 180, 0, 255], width, height)
}

fn png_of(color: [u8; 4], width: u32, height: u32) -> Vec<u8> {
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(width, height, image::Rgba(color))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    png.into_inner()
}

/// A message whose images arrive when `deliver` says so, shown `width` wide.
pub(super) fn deferred(
    html: &str,
    width: u32,
    scale: f32,
) -> (GpuEmailRenderer, Arc<DeferredImages>) {
    let provider = Arc::new(DeferredImages::default());
    let mut r = GpuEmailRenderer::default();
    r.set_email(prepare_email_html_with_provider(html, Some(provider.clone())).unwrap());
    r.render_cpu_if_needed(width, 400, scale).unwrap();
    (r, provider)
}

fn size_of(r: &GpuEmailRenderer, id: &str) -> (f32, f32) {
    let doc = &r.email.as_ref().unwrap().document;
    let node = doc.get_node(doc.get_element_by_id(id).unwrap()).unwrap();
    let size = node.final_layout().size;
    (size.width, size.height)
}

#[test]
fn a_css_image_takes_the_place_of_the_text_in_a_box_of_fixed_size() {
    let html = "<style>#logo{width:200px;height:40px;content:url(https://example.com/logo.png)}</style><body style='margin:0'><div id='logo'>Brand</div></body>";
    let (mut r, images) = deferred(html, 520, 1.0);
    // Until the image is here, and if it never comes, the text stays.
    assert!(r.text_at(10.0, 10.0));
    images.deliver("logo.png", png(200, 40));
    r.render_cpu_if_needed(520, 400, 1.0).unwrap().unwrap();
    assert!(!r.text_at(10.0, 10.0));
    assert_eq!(size_of(&r, "logo"), (200.0, 40.0));
    let pixels = r.tiles[&0].image.to_rgba8().unwrap();
    let mut logo = (0..40).flat_map(|y| &pixels.as_slice()[y * 520..y * 520 + 200]);
    assert!(logo.all(|p| p.r < 10 && p.g > 150 && p.b < 10));

    let (mut r, _) = deferred(html, 520, 1.0);
    let document = &mut r.email.as_mut().unwrap().document;
    document.fail_image("https://example.com/logo.png");
    r.render_cpu_if_needed(520, 400, 1.0).unwrap();
    assert!(r.text_at(10.0, 10.0));
}

#[test]
fn css_images_for_dense_screens_load_only_there() {
    for (css, dense_size) in [
        (
            "@media (-webkit-min-device-pixel-ratio: 2) { #logo { content: url(https://example.com/2x.png) } }",
            (200.0, 80.0),
        ),
        (
            "@media (min-resolution: 2dppx) { #logo { content: url(https://example.com/2x.png) } }",
            (200.0, 80.0),
        ),
        // The set says how dense each is, so both show at the same size.
        (
            "#logo { content: image-set(url(https://example.com/1x.png) 1x, 'https://example.com/2x.png' 2x) }",
            (100.0, 40.0),
        ),
        (
            "#logo { content: -webkit-image-set(url(https://example.com/1x.png) 1x, url(https://example.com/2x.png) 2x) }",
            (100.0, 40.0),
        ),
    ] {
        let html = format!(
            "<style>{css}</style><body style='margin:0'><img id='logo' src='https://example.com/1x.png'></body>"
        );
        let asked = |images: &DeferredImages, name: &str| {
            let queued = images.0.lock().unwrap();
            queued.iter().any(|(url, _)| url.ends_with(name))
        };
        let (mut r, images) = deferred(&html, 520, 1.0);
        assert!(!asked(&images, "2x.png"), "{css}");
        images.deliver("1x.png", png(100, 40));
        r.render_cpu_if_needed(520, 400, 1.0).unwrap();
        assert_eq!(size_of(&r, "logo"), (100.0, 40.0), "{css}");

        let (mut r, images) = deferred(&html, 520, 2.0);
        assert!(asked(&images, "2x.png"), "{css}");
        images.deliver("2x.png", png(200, 80));
        r.render_cpu_if_needed(520, 400, 2.0).unwrap();
        assert_eq!(size_of(&r, "logo"), dense_size, "{css}");
    }
}

#[test]
fn a_css_image_with_an_absurd_density_keeps_its_size() {
    let logo = |density: &str| {
        let html = format!(
            "<style>#logo{{content:image-set(url(https://example.com/logo.png) {density})}}</style><body style='margin:0'><div id='logo'>Brand</div></body>"
        );
        deferred(&html, 520, 1.0)
    };
    let (mut r, images) = logo("1e-38x");
    images.deliver("logo.png", png(100, 40));
    r.render_cpu_if_needed(520, 400, 1.0).unwrap();
    assert_eq!(size_of(&r, "logo"), (100.0, 40.0));
    // One of zero is no image, so none is asked for and the text stays.
    let (r, images) = logo("0x");
    assert!(images.0.lock().unwrap().is_empty());
    assert!(r.text_at(10.0, 10.0));
}

#[test]
fn a_table_gives_way_to_a_css_image_that_arrives_late() {
    // Its borders would show over the image, and the row's color behind it.
    let html = "<style>#logo{border-collapse:collapse;content:url(https://example.com/logo.png)}tr{background:#00f}td{border:6px solid #f00}</style><body style='margin:0'><table id='logo'><tr><td>Brand</td><td>Name</td></tr></table></body>";
    for (color, shown) in [
        ([0, 180, 0, 255], [0, 180, 0]),
        ([0, 0, 0, 0], [255, 255, 255]),
    ] {
        let (mut r, images) = deferred(html, 520, 1.0);
        assert!(r.text_at(12.0, 12.0));
        images.deliver("logo.png", png_of(color, 200, 40));
        r.render_cpu_if_needed(520, 400, 1.0).unwrap().unwrap();
        assert!(!r.text_at(12.0, 12.0));
        assert_eq!(size_of(&r, "logo"), (200.0, 40.0));
        let pixels = r.tiles[&0].image.to_rgba8().unwrap();
        let mut logo = (0..40).flat_map(|y| &pixels.as_slice()[y * 520..y * 520 + 200]);
        let other = logo.find(|p| {
            let near = |a: u8, b: u8| a.abs_diff(b) < 10;
            !(near(p.r, shown[0]) && near(p.g, shown[1]) && near(p.b, shown[2]))
        });
        assert_eq!(other, None, "{color:?}");
    }
}

#[test]
fn a_css_image_keeps_its_table_cell_as_wide_as_an_ordinary_one() {
    let cell = |css: &str, content: &str| {
        let html = format!(
            "<style>{css}</style><body style='margin:0'><table cellpadding='0' cellspacing='0'><tr><td id='cell'>{content}</td><td>{}</td></tr></table></body>",
            "word".repeat(60)
        );
        let (mut r, images) = deferred(&html, 300, 1.0);
        images.deliver("logo.png", png(180, 40));
        r.render_cpu_if_needed(300, 400, 1.0).unwrap();
        size_of(&r, "cell").0
    };
    // The reader lets its images shrink to their cell, a CSS image doesn't.
    let ordinary = cell(
        "img{max-width:none}",
        "<img src='https://example.com/logo.png'>",
    );
    assert!(ordinary >= 180.0);
    let url = "content:url(https://example.com/logo.png)";
    assert_eq!(
        cell(&format!("#logo{{{url}}}"), "<span id='logo'>Brand</span>"),
        ordinary
    );
    for side in ["before", "after"] {
        assert_eq!(
            cell(
                &format!("#logo::{side}{{{url}}}"),
                "<span id='logo'></span>"
            ),
            ordinary,
            "{side}"
        );
    }
}

#[test]
fn css_images_in_view_load_first() {
    let html = "<style>#top{content:url(https://example.com/top.png)}#badge::before{content:url(https://example.com/badge.png)}#far{content:url(https://example.com/far.png)}</style><body style='margin:0'><div id='top'>Top</div><p id='badge'>Badge</p><div style='height:9000px'></div><div id='far'>Far</div></body>";
    let (mut r, _) = deferred(html, 520, 1.0);
    r.set_visible_region(0.0, 400.0);
    r.render_cpu_if_needed(520, 400, 1.0).unwrap();
    r.update_image_priorities();
    let id = r.email.as_ref().unwrap().document.id();
    let first = r.resource_priorities.lock().unwrap();
    let is_first = |name: &str| {
        let url = format!("https://example.com/{name}.png");
        first.contains(&crate::remote::resource_key(id, &url))
    };
    assert!(is_first("top") && is_first("badge"));
    assert!(!is_first("far"));
}

#[test]
fn fixed_image_delivery_retains_intrinsic_size_for_later_responsive_layout() {
    let provider = Arc::new(DeferredImages::default());
    let html = "<style>#image{width:60px;height:30px}@media(max-width:400px){#image{width:auto;height:auto}}</style><body style='margin:0'><img id='image' src='https://example.com/responsive.png'></body>";
    let mut r = GpuEmailRenderer::default();
    r.set_email(prepare_email_html_with_provider(html, Some(provider.clone())).unwrap());
    r.render_cpu_if_needed(520, 400, 1.0).unwrap();
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(120, 80)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    provider.deliver("responsive.png", png.into_inner());
    for (width, expected) in [
        (520, (60.0, 30.0)),
        (320, (120.0, 80.0)),
        (520, (60.0, 30.0)),
    ] {
        r.render_cpu_if_needed(width, 400, 1.0).unwrap();
        let doc = &r.email.as_ref().unwrap().document;
        let size = doc
            .get_node(doc.get_element_by_id("image").unwrap())
            .unwrap()
            .final_layout()
            .size;
        assert_eq!((size.width, size.height), expected);
    }
}

#[test]
fn transformed_image_delivery_repaints_cached_tiles_without_relayout() {
    let provider = Arc::new(DeferredImages::default());
    let html = "<body style='margin:0'><div style='height:600px'></div><div style='transform:translateY(-200px)'><img src='https://example.com/moved.png' width='90' height='60'></div><div style='height:1400px'></div></body>";
    let mut r = GpuEmailRenderer::default();
    r.set_email(prepare_email_html_with_provider(html, Some(provider.clone())).unwrap());
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    let layouts = r.layout_count;
    let tiles = r.tile_count;
    let retained = r.tiles.len() as u64;
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(90, 60, image::Rgba([0, 180, 0, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    provider.deliver("moved.png", png.into_inner());
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    assert_eq!(r.layout_count, layouts);
    assert_eq!(r.tile_count, tiles + retained);
    assert!(
        r.tiles[&1]
            .image
            .to_rgba8()
            .unwrap()
            .as_slice()
            .iter()
            .any(|p| p.g > 150 && p.r < 10 && p.b < 10)
    );
}

#[test]
fn downsampled_images_keep_intrinsic_layout_and_background_scale() {
    for format in [image::ImageFormat::Jpeg, image::ImageFormat::Png] {
        let provider = Arc::new(DeferredImages::default());
        let html = "<body style='margin:0'><img id='natural' src='https://example.com/large'><div id='background' style='height:100px;width:600px;background-image:url(https://example.com/background);background-size:600px 100px;background-repeat:no-repeat'></div></body>";
        let mut r = GpuEmailRenderer::default();
        r.set_email(prepare_email_html_with_provider(html, Some(provider.clone())).unwrap());
        let mut bytes = std::io::Cursor::new(Vec::new());
        // 4.5 MP, past the decoded pixel budget, so both formats are reduced.
        let original = image::RgbImage::from_fn(4096, 1100, |x, _| {
            if x < 2048 {
                image::Rgb([230, 0, 0])
            } else {
                image::Rgb([0, 0, 230])
            }
        });
        original.write_to(&mut bytes, format).unwrap();
        provider.deliver("large", bytes.get_ref().clone());
        provider.deliver("background", bytes.into_inner());
        assert!(!r.has_large_pictures());
        r.render_cpu_if_needed(700, 700, 1.0).unwrap();
        let frame = r.render_cpu_if_needed(700, 700, 1.0).unwrap().unwrap();
        assert!(r.has_large_pictures());
        let doc = &r.email.as_ref().unwrap().document;
        let node = doc
            .get_node(doc.get_element_by_id("natural").unwrap())
            .unwrap();
        let decoded = node.element_data().unwrap().raster_image_data().unwrap();
        assert_eq!((decoded.width, decoded.height), (4096, 1100));
        assert_eq!(decoded.pixel_width, 700, "as wide as it shows");
        let background = doc
            .get_node(doc.get_element_by_id("background").unwrap())
            .unwrap();
        let layer = background.element_data().unwrap().background_images[0].as_ref();
        let blitz_dom::node::ImageData::Raster(decoded) = &layer.unwrap().image else {
            panic!("the background is here");
        };
        assert_eq!((decoded.width, decoded.height), (4096, 1100));
        assert!(decoded.pixel_width < decoded.width);
        assert!(u64::from(decoded.pixel_width) * u64::from(decoded.pixel_height) <= 2048 * 2048);
        // Two strips, which both hold the two rows where they meet.
        assert_eq!(
            decoded.retained_bytes(),
            (decoded.pixel_width * (decoded.pixel_height + 2) * 4) as usize
        );
        // The reader's UA stylesheet fits this auto-sized image to available width.
        // Its original aspect ratio must survive decoder scaling.
        let size = node.final_layout().size;
        assert_eq!(size.width, 700.0);
        assert!((size.height - 188.0).abs() <= 1.0);
        let sample_y = (background.absolute_position(0.0, 0.0).y + 50.0) as usize;
        let pixels = frame.picture();
        let red = pixels.as_slice()[sample_y * pixels.width() as usize + 100];
        let blue = pixels.as_slice()[sample_y * pixels.width() as usize + 500];
        assert!(red.r > 180 && red.b < 30, "{format:?}: left background");
        assert!(blue.b > 180 && blue.r < 30, "{format:?}: right background");
    }
}

/// The painter leaves some pixels a little short of opaque. Those kept for
/// Skia show the same colors as the ones without alpha.
#[test]
fn kept_pixels_are_opaque_in_either_format() {
    let painted = [10, 20, 30, 255, 40, 50, 60, 254, 0, 0, 0, 0, 7, 8, 9, 128];
    let rgba = opaque_rgba(&painted, 2, 2);
    let rgb = opaque_pixels(&painted, 2, 2);
    assert!(rgba.as_slice().iter().all(|pixel| pixel.a == 255));
    let colors = rgba.as_slice().iter().map(|pixel| slint::Rgb8Pixel {
        r: pixel.r,
        g: pixel.g,
        b: pixel.b,
    });
    assert!(colors.eq(rgb.as_slice().iter().copied()));
}

#[test]
fn culled_text_tiles_match_a_full_surface() {
    for (name, style) in [
        ("cached-lines", "font-family:'DejaVu Sans';font-size:16px"),
        ("ordinary", ""),
        (
            "overhang",
            "font-style:italic;line-height:12px;font-size:24px",
        ),
        (
            "transformed",
            "transform:rotate(3deg);transform-origin:top left",
        ),
        ("filtered", "filter:opacity(0.8)"),
        (
            "shadowed",
            "text-shadow:2px 3px 4px rgba(0,0,0,.6),0 0 6px #08f;filter:blur(0.5px)",
        ),
    ] {
        let text = if name == "cached-lines" {
            "Accents ÅÉgj <b>bold</b> <i>italic</i> café <span style='background:#cfc'>highlight</span> "
        } else {
            "Accents ÅÉgj <b>bold</b> <i>italic</i> <u>underlined</u> café 日本語 😀 <span style='background:#cfc'>highlight</span> "
        };
        let html = format!(
            "<body style='margin:0'><p style='{style}'>{}</p></body>",
            text.repeat(65)
        );
        for scale in [1.0, 1.25] {
            let mut email = prepare_email_html(&html).unwrap();
            let canvas = email.appearance.colors.canvas();
            let tiled = render_prepared_cpu(&mut email, 520, 900, scale).unwrap();
            if name == "cached-lines" {
                assert!(email.paint_cache.line_count() >= 16);
            }
            let mut emoji = Default::default();
            let full = render_to_buffer::<VelloCpuImageRenderer, _>(
                |scene| {
                    let mut scene = cpu_scene::CpuScene(scene, &mut emoji);
                    paint_canvas(&mut scene, canvas, tiled.width, tiled.height);
                    paint_scene(
                        &mut scene,
                        &mut email.document,
                        scale as f64,
                        tiled.width,
                        tiled.height,
                        0,
                        0,
                    )
                },
                tiled.width,
                tiled.height,
            );
            let full = opaque_pixels(&full, tiled.width, tiled.height);
            let full = full.as_bytes();
            let mut offset = 0;
            for tile in &tiled.tiles {
                let pixels = tile.image.to_rgb8().unwrap();
                let bytes = pixels.as_bytes();
                let reference = &full[offset..offset + bytes.len()];
                let different = bytes
                    .iter()
                    .zip(reference)
                    .filter(|(a, b)| a.abs_diff(**b) > 2)
                    .count();
                assert_eq!(different, 0, "{name} at {scale}, tile offset {offset}");
                offset += bytes.len();
            }
            assert_eq!(offset, full.len());
        }
    }
}

#[test]
fn ctrl_a_unicode_shift_caret_and_selection_restore() {
    let mut r = renderer(BODY);
    r.handle_key_event(
        "a",
        true,
        false,
        InputModifiers::new(true, false, false, false),
    );
    assert_eq!(
        r.selected_text().as_deref(),
        Some("Cafe\u{301} hello linked world")
    );
    r.handle_key_event(
        "\u{f702}",
        true,
        false,
        InputModifiers::new(false, true, false, false),
    );
    assert_eq!(
        r.selected_text().as_deref(),
        Some("Cafe\u{301} hello linked worl")
    );
    let bookmark = r.selection_bookmark();
    r.set_email(prepare_email_html(BODY).unwrap());
    r.restore_selection(bookmark);
    assert_eq!(
        r.selected_text().as_deref(),
        Some("Cafe\u{301} hello linked worl")
    );
    let (start, end) = r.selection_carets();
    assert!(start.valid && end.valid && end.x > start.x);
    r.clear_selection();
    r.handle_pointer_event(15.0, 10.0, "long-press", InputModifiers::default());
    r.handle_pointer_event(15.0, 10.0, "up", InputModifiers::default());
    assert_eq!(r.selected_text().as_deref(), Some("Cafe\u{301}"));
}

#[test]
fn touch_long_press_selection_slop_word_drag_and_handle_order() {
    const BODY: &str = "<body style='margin:0;font-size:16px'>Cafe\u{301} hello <a href='https://example.com'>linked</a> world</body>";
    let mut r = renderer(BODY);
    assert!(!r.unit_order.is_empty());

    // A small finger roll within 8px screen touch slop right after a long press
    // near the edge of a word does not pull in the adjacent space or word.
    r.handle_pointer_event(28.0, 10.0, "long-press", InputModifiers::default());
    r.handle_pointer_event(34.0, 10.0, "move", InputModifiers::default());
    r.handle_pointer_event(34.0, 10.0, "up", InputModifiers::default());
    assert_eq!(r.selected_text().as_deref(), Some("Cafe\u{301}"));

    // Touch slop scales with zoom so 8 screen pixels stays 8 screen pixels:
    // at 200% zoom, a 3px document move (6px on screen) stays inside slop.
    r.set_zoom(2.0);
    r.clear_selection();
    assert!(!r.unit_order.is_empty());
    r.handle_pointer_event(28.0, 10.0, "long-press", InputModifiers::default());
    r.handle_pointer_event(31.0, 10.0, "move", InputModifiers::default());
    r.handle_pointer_event(31.0, 10.0, "up", InputModifiers::default());
    assert_eq!(r.selected_text().as_deref(), Some("Cafe\u{301}"));
    r.set_zoom(1.0);

    // A finger that shifts inside the word before lifting keeps the word.
    r.clear_selection();
    r.handle_pointer_event(15.0, 10.0, "long-press", InputModifiers::default());
    r.handle_pointer_event(5.0, 10.0, "move", InputModifiers::default());
    r.handle_pointer_event(5.0, 10.0, "up", InputModifiers::default());
    assert_eq!(r.selected_text().as_deref(), Some("Cafe\u{301}"));

    // Dragging past touch slop after a long press grows whole words.
    r.clear_selection();
    r.handle_pointer_event(15.0, 10.0, "long-press", InputModifiers::default());
    r.handle_pointer_event(55.0, 10.0, "move", InputModifiers::default());
    r.handle_pointer_event(55.0, 10.0, "up", InputModifiers::default());
    assert_eq!(r.selected_text().as_deref(), Some("Cafe\u{301} hello"));

    // A backward drag draws carets in text order (start before end) while
    // keeping selection_focus at the dragged (earlier) end for keyboard
    // navigation and focus_caret() scrolling.
    r.clear_selection();
    r.handle_pointer_event(55.0, 10.0, "long-press", InputModifiers::default());
    r.handle_pointer_event(15.0, 10.0, "move", InputModifiers::default());
    let (drag_start, drag_end) = r.selection_carets();
    assert!(drag_start.valid && drag_end.valid && drag_start.x < drag_end.x);
    r.handle_pointer_event(15.0, 10.0, "up", InputModifiers::default());
    assert_eq!(r.selected_text().as_deref(), Some("Cafe\u{301} hello"));
    let (lift_start, lift_end) = r.selection_carets();
    assert!(lift_start.valid && lift_end.valid && lift_start.x < lift_end.x);
    assert_eq!(r.focus_caret().x, lift_start.x);
    assert!(!r.unit_order.is_empty());

    // Dragging the start handle after a backward drag moves the earlier end
    // (selection_focus) rather than the later anchor.
    let anchor_before = r.selection_anchor;
    r.handle_pointer_event(35.0, 10.0, "extend-start", InputModifiers::default());
    r.handle_pointer_event(0.0, 0.0, "up", InputModifiers::default());
    assert_eq!(r.selection_anchor, anchor_before);
    assert_eq!(r.selected_text().as_deref(), Some(" hello"));
}

#[test]
fn links_include_images_padding_transforms_and_exclude_hidden() {
    let mut r = renderer(
        "<body style='margin:0'><a href='https://example.com/image'><img width='100' height='40' alt='Shop'></a><div><a style='display:inline-block;padding:20px' href='https://example.com/button'>Go</a></div><p style='transform:translateX(100px)'><a href='https://example.com/shift'>Shifted</a></p><a style='visibility:hidden' href='https://example.com/hidden'>Hidden</a></body>",
    );
    let links = &r.email.as_ref().unwrap().links;
    assert_eq!(links.len(), 3, "{links:?}");
    let img = links.iter().find(|l| l.url.ends_with("image")).unwrap();
    assert!(img.width * 520.0 >= 99.0);
    assert_eq!(
        r.link_at(20.0, 20.0).as_deref(),
        Some("https://example.com/image")
    );
    let button = links.iter().find(|l| l.url.ends_with("button")).unwrap();
    let (x, y) = (button.x * 520.0 + 3.0, button.y * 520.0 + 3.0);
    assert_eq!(
        r.link_at(x, y).as_deref(),
        Some("https://example.com/button")
    );
    let shifted = links.iter().find(|l| l.url.ends_with("shift")).unwrap();
    assert!(shifted.x * 520.0 >= 99.0, "{shifted:?}");
    r.handle_pointer_event(x, y, "down", InputModifiers::default());
    r.handle_pointer_event(x, y, "up", InputModifiers::default());
    assert_eq!(
        r.take_activation().as_deref(),
        Some("https://example.com/button")
    );
}

#[test]
fn links_carry_the_text_they_show() {
    // What the check before a link opens compares with where it goes
    // (#257): the text in view, whatever the link's name for screen
    // readers.
    let r = renderer(
        "<body style='margin:0'><p style='margin:0'><a href='https://evil.example/' aria-label='Account'>https://www.<span style='display:none'>x</span>paypal.com</a></p></body>",
    );
    let link = &r.email.as_ref().unwrap().links[0];
    assert_eq!(link.name, "Account");
    assert_eq!(link.text, "https://www.paypal.com");
    let (x, y) = (link.x * 520.0 + 3.0, link.y * 520.0 + 3.0);
    assert_eq!(r.link_text_at(x, y), "https://www.paypal.com");
    assert_eq!(r.link_text_at(x, y + 200.0), "");
}

#[test]
fn text_is_told_from_the_space_around_it() {
    let mut r = renderer(
        "<body style='margin:0'><p style='margin:0;font-size:20px;line-height:40px'>Text</p><table cellpadding='30' style='border-spacing:0'><tr><td style='font-size:20px;line-height:40px'>Cell</td></tr></table><img width='100' height='40'></body>",
    );
    assert!(r.text_at(5.0, 20.0));
    // Right of a line, in a cell's padding, on an image, and below it all.
    assert!(!r.text_at(400.0, 20.0));
    assert!(!r.text_at(10.0, 50.0));
    assert!(r.text_at(35.0, 90.0));
    assert!(!r.text_at(20.0, 160.0));
    assert!(!r.text_at(5.0, 5000.0));
    // Points are in the zoomed body's pixels.
    r.set_zoom(2.0);
    r.render_cpu_if_needed(520, 400, 1.0).unwrap();
    assert!(r.text_at(10.0, 40.0));
    assert!(!r.text_at(20.0, 100.0));
}

#[test]
fn images_name_the_attachment_they_show() {
    let r = renderer(
        "<body style='margin:0'><img width='100' height='40' data-attachment='7'><a href='https://example.com/'><img width='100' height='40' data-attachment='8'></a><img width='100' height='40' data-attachment='x'><img width='100' height='40'><p style='margin:0'>Text</p></body>",
    );
    assert_eq!(r.image_at(20.0, 20.0), Some(7));
    // A linked image offers both.
    assert_eq!(r.image_at(120.0, 20.0), Some(8));
    assert_eq!(
        r.link_at(120.0, 20.0).as_deref(),
        Some("https://example.com/")
    );
    // Only an image the core named, by a number.
    assert_eq!(r.image_at(220.0, 20.0), None);
    assert_eq!(r.image_at(320.0, 20.0), None);
    assert_eq!(r.image_at(5.0, 52.0), None);
}

#[test]
fn only_an_image_that_was_loaded_and_is_missing_has_an_address_to_open() {
    use crate::remote::{ResourceState, resource_key};
    let states = [
        ("https://a.example/large.png", Some(ResourceState::Limited)),
        ("http://a.example/gone.png", Some(ResourceState::Failed)),
        (
            "https://a.example/blocked.png",
            Some(ResourceState::Blocked),
        ),
        (
            "https://a.example/loading.png",
            Some(ResourceState::Loading),
        ),
        ("https://a.example/never.png", None),
        ("data:image/png;base64,AQID", Some(ResourceState::Limited)),
        ("cid:part@x", Some(ResourceState::Limited)),
    ];
    let mut html = String::from("<body style='margin:0'>");
    for (url, _) in states {
        // Its text covers the box, and mustn't hide it.
        html += &format!(
            "<img style='display:block;width:200px;height:20px' src='{url}' alt='A chart of the year'>"
        );
    }
    let mut r = renderer(&(html + "<p style='margin:0'>Text</p></body>"));
    r.render_cpu_if_needed(400, 300, 1.0).unwrap();
    let id = r.email.as_ref().unwrap().document.id();
    for (url, state) in states {
        if let Some(state) = state {
            r.resources
                .lock()
                .unwrap()
                .insert(resource_key(id, url), state);
        }
    }
    for zoom in [1.0, 2.0] {
        r.set_zoom(zoom);
        r.render_cpu_if_needed(800, 600, 1.0).unwrap();
        let found = |index: usize, x: f32| {
            r.missing_image_url_at(x * zoom, (index as f32 * 20.0 + 10.0) * zoom)
        };
        assert_eq!(found(0, 10.0).as_deref(), Some(states[0].0));
        assert_eq!(found(1, 10.0).as_deref(), Some(states[1].0));
        for index in 2..=states.len() {
            assert_eq!(found(index, 10.0), None, "{index}");
        }
        assert_eq!(found(0, 210.0), None);
    }
}

#[test]
fn the_messages_own_image_over_the_limits_is_counted_and_opens() {
    let mut r = renderer(
        "<body style='margin:0'><img style='display:block' width='200' height='40' src='cid:' data-attachment='7' alt='A chart of the year'><img style='display:block' width='200' height='40' src='cid:other@x'></body>",
    );
    r.render_cpu_if_needed(400, 300, 1.0).unwrap();
    assert_eq!(r.missing_image_counts().limited, 1);
    assert_eq!(r.image_placeholders()[0].state.as_str(), "limited");
    assert_eq!(r.image_at(5.0, 10.0), Some(7));
    assert_eq!(r.image_at(190.0, 35.0), Some(7));
    assert_eq!(r.image_at(5.0, 50.0), None);
    assert_eq!(r.missing_image_url_at(5.0, 10.0), None);
}

#[test]
fn dragging_from_link_selects_without_navigation() {
    let mut r = renderer(BODY);
    let link = r.email.as_ref().unwrap().links[0].clone();
    let (x, y) = (link.x * 520.0 + 2.0, link.y * 520.0 + 10.0);
    r.handle_pointer_event(x, y, "down", InputModifiers::default());
    r.handle_pointer_event(x + 60.0, y, "move", InputModifiers::default());
    r.handle_pointer_event(x + 60.0, y, "up", InputModifiers::default());
    assert!(r.has_selection());
    assert!(r.take_activation().is_none());
}

#[test]
fn copy_preserves_inline_adjacency_blocks_pre_and_alt() {
    let r = renderer(
        "<span style='display:none'>HIDDEN</span><p>hel<b>lo</b>, world</p><p>Second<br>line</p><pre>a  b\nc  d</pre><img alt='Chart'>",
    );
    assert_eq!(
        r.plain_text(),
        "hello, world\n\nSecond\nline\n\na  b\nc  d\n\nChart"
    );
}

#[test]
fn rich_copy_resolves_directions_without_copying_sender_markup() {
    let mut r = renderer(
        r#"<body dir="rtl"><p>موعد <a dir="ltr" href="https://example.org/?x=1&amp;y=2"
            style="color:red" onclick="untrusted()"><strong>Ada</strong> &amp; Ben!</a> اليوم</p>
            <p dir="auto">Next <bdi><em>שלום</em>!</bdi><span style="visibility:hidden">secret</span></p>
            <p dir="rtl" style="direction:ltr">123 <a href="javascript:untrusted()">safe</a></p>
            <img src="https://example.org/image.png"></body>"#,
    );
    r.select_all();
    let rich = r.selected_html();
    assert_eq!(
        rich,
        concat!(
            r#"<p dir="rtl" style="white-space:pre-wrap">موعد "#,
            r#"<bdi dir="ltr"><a href="https://example.org/?x=1&amp;y=2"><strong>Ada</strong> &amp; Ben!</a></bdi> اليوم</p>"#,
            r#"<p dir="ltr" style="white-space:pre-wrap">Next <bdi dir="rtl"><em>שלום</em>!</bdi></p>"#,
            r#"<p dir="ltr" style="white-space:pre-wrap">123 safe</p>"#,
        )
    );
    let mut pasted = renderer(&rich);
    pasted.select_all();
    assert_eq!(pasted.selected_text(), r.selected_text());

    // Direction comes from the source paragraph and isolate even if the
    // first strong character of the copied part would suggest otherwise.
    r.find("da & ben!", 0);
    assert_eq!(r.selected_text().as_deref(), Some("da & Ben!"));
    let partial = r.selected_html();
    assert!(
        partial.starts_with(r#"<p dir="rtl" style="white-space:pre-wrap"><bdi dir="ltr">"#),
        "{partial}"
    );
    assert!(
        partial.contains("<strong>da</strong> &amp; Ben!"),
        "{partial}"
    );
}

#[test]
fn mixed_find_and_handle_positions_survive_zoom_and_a_fresh_layout() {
    const HTML: &str = "<body style='margin:0;font:20px/32px sans-serif'>\
        <p dir=rtl style='margin:0;padding:12px;align-content:center;height:120px'>\
        موعد <a dir=ltr href='https://example.org/'>Ada</a> اليوم</p>\
        <p dir=ltr>Ada replied</p></body>";
    let mut r = renderer(HTML);
    r.set_overlay_selection(true);
    r.set_zoom(1.25);
    r.render_cpu_if_needed(540, 400, 1.5).unwrap();
    let (index, count, y) = r.find("ada", 0);
    assert_eq!((index, count), (1, 2));
    let (start, end) = r.selection_carets();
    assert!(start.x < end.x && start.y > 30.);
    assert_eq!(y, Some(start.y));
    let rects = r.selection_rects();
    assert_eq!(rects.len(), 1);
    assert!((rects[0].x - start.x).abs() < 1.);
    assert!((rects[0].x + rects[0].width - end.x).abs() < 1.);
    let x = (start.x + end.x) / 2.;
    let y = start.y + start.height / 2.;
    assert_eq!(r.link_at(x, y).as_deref(), Some("https://example.org/"));
    let pointer = |r: &mut GpuEmailRenderer, x, y, kind| {
        r.handle_pointer_event(x, y, kind, InputModifiers::default());
    };
    for (x, y) in [(x, 18.), (start.x - 3., y), (end.x + 3., y)] {
        pointer(&mut r, x, y, "down");
        pointer(&mut r, x, y, "up");
        assert!(r.take_activation().is_none());
    }
    pointer(&mut r, x, y, "down");
    pointer(&mut r, x, y, "up");
    assert_eq!(r.take_activation().as_deref(), Some("https://example.org/"));

    let (index, count, _) = r.find("ada", 1);
    assert_eq!((index, count), (2, 2));
    let bookmark = r.selection_bookmark();
    r.set_email(prepare_email_html(HTML).unwrap());
    r.render_cpu_if_needed(540, 400, 1.5).unwrap();
    r.restore_selection(bookmark);
    let (second, last) = r.selection_carets();
    assert!(second.y > end.y && second.y == last.y);
    assert_eq!(r.selected_text().as_deref(), Some("Ada"));
    r.find("موعد", 0);
    let (first, arabic_end) = r.selection_carets();
    assert!(first.x > arabic_end.x);
    let y = first.y + first.height / 2.;
    pointer(&mut r, arabic_end.x + 1., y, "long-press");
    pointer(&mut r, arabic_end.x + 1., y, "up");
    assert_eq!(r.selected_text().as_deref(), Some("موعد"));
    let bottom = last.y + last.height / 2.;
    pointer(&mut r, last.x - 1., bottom, "extend-end");
    pointer(&mut r, last.x - 1., bottom, "up");
    assert_eq!(r.selected_text().as_deref(), Some("موعد Ada اليوم\n\nAda"));
    pointer(&mut r, start.x + 1., y, "extend-start");
    pointer(&mut r, start.x + 1., y, "up");
    assert_eq!(r.selected_text().as_deref(), Some("Ada اليوم\n\nAda"));
    assert!(r.take_activation().is_none());
}

#[test]
fn clicks_in_a_message_count_by_when_they_were_made() {
    let selected = |made: [u32; 3]| {
        let mut r = renderer("<p>one two three</p>");
        r.render_cpu_if_needed(540, 400, 1.).unwrap();
        r.find("one", 0);
        let (start, _) = r.selection_carets();
        let (x, y) = (start.x + 2., start.y + start.height / 2.);
        for made in made {
            r.set_press_time(Some(PressTime::made_at(made)));
            r.handle_pointer_event(x, y, "down", InputModifiers::default());
            r.handle_pointer_event(x, y, "up", InputModifiers::default());
        }
        r.selected_text().unwrap_or_default()
    };
    assert_eq!(selected([5_000, 5_100, 5_200]), "one two three");
    assert_eq!(selected([5_000, 6_000, 6_100]), "one");
    assert_eq!(selected([5_000, 5_100, 6_000]), "");
}

#[test]
fn shift_arrows_extend_from_rtl_into_ltr_in_logical_copy_order() {
    let mut r = renderer("<p dir=rtl>אב</p><p>CD</p>");
    let shift = InputModifiers::new(false, true, false, false);
    r.handle_key_event("\u{f702}", true, false, shift);
    assert_eq!(r.selected_text().as_deref(), Some("א"));
    r.handle_key_event("\u{f702}", true, false, shift);
    assert_eq!(r.selected_text().as_deref(), Some("אב"));
    let (_, end) = r.selection_carets();
    r.handle_key_event("\u{f702}", true, false, shift);
    assert!(r.focus_caret().y > end.y);
    r.handle_key_event("\u{f703}", true, false, shift);
    assert_eq!(r.selected_text().as_deref(), Some("אב\n\nC"));
    r.handle_key_event("\u{f702}", true, false, shift);
    r.handle_key_event("\u{f702}", true, false, shift);
    assert_eq!(r.selected_text().as_deref(), Some("אב"));
    assert_eq!(r.focus_caret().y, end.y);
}

#[test]
fn formatted_selection_keeps_safe_links_and_emphasis() {
    let mut r = renderer("<p>A <b>bold</b> <a href='https://example.com'>link</a></p>");
    r.select_all();
    let html = r.selected_html();
    assert!(html.contains("<strong>bold</strong>"), "{html}");
    assert!(html.contains("href=\"https://example.com/\""), "{html}");
    assert!(!html.contains("<style"));
}

#[test]
fn first_frame_reuses_prepared_layout_and_selection_only_repaints_changed_tiles() {
    let mut r = renderer(&format!(
        "<body style='margin:0'>{}</body>",
        "<p style='height:110px;margin:0'>Some selectable words</p>".repeat(30)
    ));
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    assert_eq!(r.layout_count, 1);
    let tiles = r.tile_count;
    r.handle_pointer_event(3.0, 8.0, "down", InputModifiers::default());
    r.handle_pointer_event(70.0, 8.0, "move", InputModifiers::default());
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    assert_eq!(r.layout_count, 1);
    assert_eq!(
        r.tile_count,
        tiles + 1,
        "Only the first tile contains changed selection"
    );
    assert!(r.render_cpu_if_needed(520, 900, 1.0).unwrap().is_none());
}

#[test]
fn wide_mail_and_zoom_keep_links_and_overflow_reachable() {
    let mut r = renderer(
        "<body style='margin:0'><div style='width:900px'><a style='display:block;margin-left:800px' href='https://example.com'>Edge</a></div></body>",
    );
    let frame = r.render_cpu_if_needed(520, 400, 1.0).unwrap().unwrap();
    assert!(frame.width >= 900);
    assert!(r.link_at(810.0, 8.0).is_some());
    r.set_zoom(0.5);
    let frame = r.render_cpu_if_needed(520, 400, 1.0).unwrap().unwrap();
    assert_eq!(frame.width, 520);
    assert!(r.link_at(405.0, 4.0).is_some());
}

#[test]
fn find_handles_unicode_cycles_and_decoded_fragments() {
    let mut r = renderer("<body><p>İstanbul café CAFÉ</p><p id='café'>Target</p></body>");
    assert_eq!(r.find("café", 0).1, 2);
    assert_eq!(r.selected_text().as_deref(), Some("café"));
    assert_eq!(r.find("café", 1).0, 2);
    assert_eq!(r.selected_text().as_deref(), Some("CAFÉ"));
    assert_eq!(r.find("i", 0).1, 1);
    assert_eq!(r.selected_text().as_deref(), Some("İ"));
    assert!(r.fragment_y("#caf%C3%A9").is_some());
    r.find("", 0);
    assert!(!r.has_selection());
}

/// By the same rules as in a message being written (`text_search`).
#[test]
fn find_has_whole_characters_in_every_script() {
    let mut r = renderer(
        "<body><p>Straße STRASSE ΟΔΟΣ οδός οδος cafe\u{301} लड़का กิน 👩\u{200d}💻</p>\
         <details><summary>More</summary><p>Straße cafe\u{301} लड़के กุ้ง</p></details></body>",
    );
    assert_eq!(r.find("strasse", 0).1, 3);
    assert_eq!(r.selected_text().as_deref(), Some("Straße"));
    assert_eq!(r.find("οδος", 0).1, 2);
    assert_eq!(r.find("👩", 0).1, 0);
    assert_eq!(r.find("cafe\u{301}", 0).1, 2);
    // Without the marks its last letter has in the message.
    assert_eq!(r.find("cafe", 0).1, 2);
    assert_eq!(r.find("लड़क", 0).1, 2);
    assert_eq!(r.find("ก", 0).1, 2);
}

#[test]
fn blocked_images_keep_room_for_their_alt_text() {
    // Remote images are blocked by default. One without a size lays out with
    // its alt text, as browsers lay out an image they can't show, so the
    // reader's placeholder has room to show that text. An empty alt still
    // takes no room.
    let mut r = GpuEmailRenderer::default();
    let provider =
        crate::remote::email_image_provider_tracked(Arc::new(|_| {}), false, r.resources.clone())
            .unwrap();
    r.set_email(
        prepare_email_html_with_provider(
            "<body style='margin:0'><img src='https://example.com/header.png' alt='Weekly header' style='display:block'>\
             <img src='https://example.com/spacer.gif' alt='' style='display:block'><p>After</p></body>",
            Some(provider),
        )
        .unwrap(),
    );
    r.render_cpu_if_needed(400, 300, 1.0).unwrap();
    let placeholders = r.image_placeholders();
    assert_eq!(placeholders.len(), 1);
    assert_eq!(placeholders[0].alt, "Weekly header");
    assert!(placeholders[0].width > 40.0 && placeholders[0].height >= 10.0);
}

/// The images of a message the reader won't load are failed before its first
/// layout. It shows as one whose images fail once it is laid out.
#[test]
fn a_message_with_blocked_images_is_laid_out_once() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let _guard = runtime.enter();
    let image = |name: &str, rest: &str| format!("<img src='https://a.example/{name}.png' {rest}>");
    let blocked = [
        image("bare", ""),
        image("alt", "alt='Weekly header'"),
        image("empty", "alt=''"),
        image("sized", "width='90' height='60' alt='A chart of the year'"),
        image("wide", "width='100%' alt='Sale'"),
        image(
            "block",
            "style='display:block;max-width:100%' alt='Our shop'",
        ),
        format!(
            "<p>Text <a href='https://b.example'>{}</a> and more text</p>",
            image("linked", "alt='Read on'")
        ),
        format!(
            "<table border='1'><tr><td>{}</td><td width='200'>{}</td></tr></table>",
            image("cell", "alt='Left'"),
            image("cell", "alt='The same one again' width='40'")
        ),
        "<p style='background-image:url(https://a.example/back.png)'>Over a picture</p>".into(),
    ]
    .concat();
    // Past the 64 images a message may hold itself, and one that fails later.
    let mixed = format!(
        "{blocked}<img src='data:image/png;base64,AQID' alt='Broken'>{}<p>End</p>",
        (0..70)
            .map(|index| format!(
                "<img src='{}' alt='Number {index}'>",
                solid_png([index, 9, 200])
            ))
            .collect::<String>()
    );
    let settle = |r: &mut GpuEmailRenderer| {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while r
            .resources
            .lock()
            .unwrap()
            .values()
            .any(|state| *state == crate::remote::ResourceState::Loading)
            || r.email
                .as_ref()
                .unwrap()
                .document
                .pending_image_urls()
                .next()
                .is_some()
        {
            assert!(std::time::Instant::now() < deadline, "images still load");
            std::thread::sleep(Duration::from_millis(5));
            r.poll_resources();
        }
    };
    let dark = EmailAppearance {
        original: false,
        dark: true,
        ..EmailAppearance::default()
    };
    for (body, alone) in [(&blocked, true), (&mixed, false)] {
        let html = format!("<body style='margin:0'>{body}</body>");
        for (scale, colors) in [
            (1.0, EmailAppearance::default()),
            (2.0, EmailAppearance::default()),
            (1.0, dark),
        ] {
            let shown = |before_layout: bool| {
                let mut r = GpuEmailRenderer::default();
                r.configure_resources(runtime.handle().clone(), false)
                    .unwrap();
                r.set_auto_fit(true);
                r.set_appearance(colors);
                r.prepare_for(520.0, 900.0, scale);
                let email = if before_layout {
                    r.prepare_email_html(&html, false)
                } else {
                    prepare_email_html_at(
                        &ScannedHtml::new(&html),
                        r.net_provider.clone(),
                        r.preparation_size,
                        colors,
                    )
                };
                r.set_email(email.unwrap());
                if alone {
                    let frame = r.render_cpu_if_needed(520, 900, scale).unwrap().unwrap();
                    let layouts = if before_layout { 1 } else { 2 };
                    assert_eq!(r.layout_count, layouts, "{scale}");
                    return (
                        frame.picture(),
                        r.image_placeholders(),
                        r.missing_image_counts(),
                    );
                }
                settle(&mut r);
                r.render_cpu_if_needed(520, 900, scale).unwrap();
                r.tiles.clear();
                r.paint_dirty = true;
                let frame = r.render_cpu_if_needed(520, 900, scale).unwrap().unwrap();
                (
                    frame.picture(),
                    r.image_placeholders(),
                    r.missing_image_counts(),
                )
            };
            let (picture, placeholders, missing) = shown(true);
            let (late_picture, late_placeholders, late_missing) = shown(false);
            assert!(picture.as_bytes() == late_picture.as_bytes(), "{scale}");
            assert_eq!(placeholders, late_placeholders);
            // All but the two without a size and a text take room.
            assert!(placeholders.len() >= 7, "{}", placeholders.len());
            assert_eq!(missing, late_missing);
            let (limited, failed) = if alone { (0, 0) } else { (7, 1) };
            assert_eq!(missing, MissingImageCounts { failed, limited });
        }
    }
}

#[test]
fn a_picture_in_the_message_is_decoded_once_and_shows_wherever_it_is_named() {
    picture_shows_wherever_it_is_named(Kept::Page);
}

#[test]
fn a_picture_in_a_file_is_read_once_and_shows_wherever_the_message_names_it() {
    picture_shows_wherever_it_is_named(Kept::File);
}

#[test]
fn a_picture_that_is_still_coming_shows_once_it_is_here() {
    picture_shows_wherever_it_is_named(Kept::Coming);
}

/// The download goes on only while something waits for it.
#[test]
fn a_message_that_goes_waits_for_no_picture() {
    use crate::email_document::pictures::PictureFile;
    use flectar_mail_core::pictures::{Arrival, Outcome};

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    let mut r = GpuEmailRenderer::default();
    let provider =
        crate::remote::email_image_provider_tracked(Arc::new(|_| {}), false, r.resources.clone())
            .unwrap();
    let outcome = tokio::sync::watch::Sender::<Outcome>::new(None);
    let address = "data:image/png;picture=1-2,";
    let file = PictureFile {
        path: Default::default(),
        len: 1,
        address_len: 2,
        coming: Some(crate::remote::once_here(Arrival::of(&outcome))),
    };
    let html = format!("<img src='{address}'>");
    let files = std::collections::HashMap::from([(address.to_owned(), file)]);
    let files = Arc::new(files);
    let email = prepare_email_html_at_with_font_ctx(
        &ScannedHtml::with_files(html.as_str().into(), html.len(), files),
        Some(provider),
        Some(&r.resources),
        initial_layout_size(),
        build_email_font_ctx(),
        EmailAppearance::default(),
        &Repeated::default(),
    );
    r.set_email(email.unwrap());
    let left = std::time::Duration::from_millis(300);
    let left = || rt.block_on(async { tokio::time::timeout(left, outcome.closed()).await });
    assert!(left().is_err(), "nothing waits for it");
    r.clear();
    assert!(left().is_ok(), "something still waits for it");
}

/// Where a message has its picture.
#[derive(Clone, Copy, PartialEq)]
enum Kept {
    Page,
    File,
    /// In a file, which isn't here when the message is laid out.
    Coming,
}

fn picture_shows_wherever_it_is_named(kept: Kept) {
    use crate::email_document::pictures::PictureFile;
    use base64::Engine as _;
    use flectar_mail_core::pictures::{Arrival, Arrived};

    let in_file = kept != Kept::Page;

    const SIDE: u32 = 40;
    let picture = image::RgbImage::from_fn(SIDE, SIDE, |x, y| {
        let noise = (x * 7919 + y * 104_729).wrapping_mul(2_654_435_761);
        let [r, g, b, _] = noise.to_le_bytes();
        image::Rgb([r, g, b])
    });
    let mut png = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut png, image::ImageFormat::Png).unwrap();
    let png = png.into_inner();
    let data = base64::engine::general_purpose::STANDARD.encode(&png);
    let whole = format!("data:image/png;base64,{data}");
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("picture");
    std::fs::write(&path, &png).unwrap();
    let outcome = tokio::sync::watch::Sender::new(None);
    let file = PictureFile {
        path: path.clone(),
        len: png.len(),
        address_len: whole.len(),
        coming: None,
    };
    let file = match kept {
        // Its message says another length.
        Kept::Coming => PictureFile {
            path: Default::default(),
            len: 1,
            coming: Some(crate::remote::once_here(Arrival::of(&outcome))),
            ..file
        },
        _ => file,
    };
    let address = match in_file {
        true => "data:image/png;picture=1-2,".to_owned(),
        false => whole,
    };
    let size = format!("width:{SIDE}px;height:{SIDE}px");
    let html = format!(
        "<style>#sheet{{background:url('{address}')}}</style><body style='margin:0'>\
         <img src='{address}' style='display:block'>\
         <table cellspacing='0' cellpadding='0'><tr>\
         <td background='{address}' style='{size}'></td></tr></table>\
         <div style='{size};background:url({address})'></div>\
         <div id='sheet' style='{size}'></div>\
         <img src='{address}' style='display:block'></body>"
    );

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    let mut r = GpuEmailRenderer::default();
    let provider =
        crate::remote::email_image_provider_tracked(Arc::new(|_| {}), false, r.resources.clone())
            .unwrap();
    let html = match in_file {
        true => {
            let files = Arc::new(std::collections::HashMap::from([(address, file)]));
            ScannedHtml::with_files(html.as_str().into(), html.len(), files)
        }
        false => ScannedHtml::new(&html),
    };
    let look = EmailAppearance::default();
    let email = prepare_email_html_at_with_font_ctx(
        &html,
        Some(provider),
        Some(&r.resources),
        initial_layout_size(),
        build_email_font_ctx(),
        look,
        &Repeated::default(),
    );
    r.set_email(email.unwrap());
    let states = || -> Vec<_> { r.resources.lock().unwrap().values().copied().collect() };
    if kept == Kept::Coming {
        assert_eq!(states(), [crate::remote::ResourceState::Loading]);
        outcome.send_replace(Some(Some(Arrived {
            path,
            len: png.len(),
            mime_type: "image/png".into(),
        })));
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while states() != [crate::remote::ResourceState::Ready] {
        assert!(std::time::Instant::now() < deadline, "{:?}", states());
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    r.email.as_ref().unwrap().document.visit(|_, node| {
        let attributes = node.element_data().map(|element| element.attrs.iter());
        for attribute in attributes.into_iter().flatten() {
            assert!(attribute.value.len() < 1024, "the document holds a picture");
        }
    });
    r.resource_poll_ticks
        .store(1, std::sync::atomic::Ordering::Release);
    r.poll_resources();
    let frame = r.render_cpu_if_needed(200, 400, 1.0).unwrap().unwrap();
    let shown = frame.picture();
    for (x, y, color) in (0..5).flat_map(|place| {
        picture
            .enumerate_pixels()
            .map(move |(x, y, color)| (x, y + place * SIDE, color.0))
    }) {
        let pixel = shown.as_slice()[(y * shown.width() + x) as usize];
        assert_eq!([pixel.r, pixel.g, pixel.b], color, "at {x}, {y}");
    }
    assert_eq!(r.missing_image_counts(), MissingImageCounts::default());
}

#[test]
fn a_photo_in_the_message_is_decoded_at_the_size_it_shows() {
    use base64::Engine as _;

    let photo = |format| {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_fn(2400, 1200, |x, _| {
            image::Rgb(if x < 1200 { [230, 0, 0] } else { [0, 0, 230] })
        })
        .write_to(&mut bytes, format)
        .unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(bytes.into_inner());
        format!("data:image/png;base64,{data}")
    };
    let jpeg = photo(image::ImageFormat::Jpeg);
    let png = photo(image::ImageFormat::Png);
    let html = format!(
        "<body style='margin:0'><img id='photo' src='{jpeg}' style='display:block'>\
         <img id='small' src='{png}' width='100' style='display:block'>\
         <img id='hidden' src='{}' style='display:none'></body>",
        // The same picture under another address.
        jpeg.replace("image/png", "image/jpeg")
    );

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    let mut r = GpuEmailRenderer::default();
    let provider =
        crate::remote::email_image_provider_tracked(Arc::new(|_| {}), false, r.resources.clone())
            .unwrap();
    r.set_email(prepare_email_html_with_provider(&html, Some(provider)).unwrap());

    fn width(r: &GpuEmailRenderer, id: &str) -> Option<u32> {
        let document = &r.email.as_ref().unwrap().document;
        let node = document.get_node(document.get_element_by_id(id).unwrap())?;
        let image = node.element_data()?.raster_image_data()?;
        assert_eq!((image.width, image.height), (2400, 1200));
        Some(image.pixel_width)
    }
    // Shows the message at `size` until `id` has as many pixels as `expected`.
    fn show(r: &mut GpuEmailRenderer, size: (u32, f32), id: &str, expected: u32) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            r.resource_poll_ticks
                .store(1, std::sync::atomic::Ordering::Release);
            r.poll_resources();
            r.render_cpu_if_needed(size.0, 600, size.1).unwrap();
            let decoded = width(r, id);
            if decoded == Some(expected) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "{id}: {decoded:?}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    show(&mut r, (600, 1.0), "photo", 600);
    show(&mut r, (600, 1.0), "small", 100);
    show(&mut r, (600, 1.0), "hidden", 0);
    let shown = r.render_cpu_if_needed(600, 600, 1.0).unwrap();
    assert!(shown.is_none(), "nothing is left to paint");
    let pixel = |r: &GpuEmailRenderer, x: usize| {
        let picture = r.tiles[&0].image.to_rgba8().unwrap();
        let pixel = picture.as_slice()[100 * picture.width() as usize + x];
        [pixel.r, pixel.g, pixel.b]
    };
    assert!(pixel(&r, 150)[0] > 200 && pixel(&r, 450)[2] > 200);

    // A sharper screen needs more, and a smaller place no fewer.
    show(&mut r, (600, 2.0), "photo", 1200);
    show(&mut r, (600, 2.0), "small", 200);
    show(&mut r, (300, 1.0), "photo", 1200);
    // Close to its own size it is kept whole.
    r.render_cpu_if_needed(1800, 600, 1.0).unwrap();
    let layouts = r.layout_count;
    show(&mut r, (1800, 1.0), "photo", 2400);
    assert_eq!(r.layout_count, layouts, "other pixels move nothing");
    assert_eq!(width(&r, "hidden"), Some(0));
    assert_eq!(r.missing_image_counts(), MissingImageCounts::default());
}

#[test]
fn a_picture_from_the_web_is_loaded_once_and_printed_at_full_size() {
    let provider = Arc::new(DeferredImages::default());
    let url = "https://example.com/offer.png";
    let html = format!(
        "<body style='margin:0'><img src='{url}' style='display:block;width:300px;height:150px'></body>"
    );
    let mut r = GpuEmailRenderer::default();
    r.set_email(prepare_email_html_with_provider(&html, Some(provider.clone())).unwrap());
    r.render_cpu_if_needed(600, 600, 1.0).unwrap();
    provider.deliver("offer.png", png(1200, 600));
    let decoded = |r: &GpuEmailRenderer| held_picture(r, url);
    let printed = |r: &GpuEmailRenderer| {
        let pictures = r.pictures_from_the_web();
        let picture = pictures.get(url).expect("the picture is printed");
        assert_eq!(picture.width, 1200);
        let bytes = crate::remote::load_data_image(&picture.data).unwrap();
        image::load_from_memory(&bytes).unwrap().width()
    };
    let bytes = Some(png(1200, 600).len());

    r.render_cpu_if_needed(600, 600, 1.0).unwrap();
    assert_eq!(decoded(&r), (0, bytes), "only its size at first");
    assert_eq!(printed(&r), 1200);
    r.render_cpu_if_needed(600, 600, 1.0).unwrap();
    assert_eq!(decoded(&r), (300, bytes));
    assert_eq!(printed(&r), 1200);
    let pixel = r.tiles[&0].image.to_rgba8().unwrap().as_slice()[0];
    assert!(pixel.r < 10 && pixel.g > 150 && pixel.b < 10);

    // With all of its pixels it doesn't need its bytes any more.
    for _ in 0..2 {
        r.render_cpu_if_needed(600, 600, 4.0).unwrap();
    }
    assert_eq!(decoded(&r), (1200, None));
    assert_eq!(printed(&r), 1200);
    let asked = provider.0.lock().unwrap().len();
    assert_eq!(asked, 0, "the server isn't asked again");
}

/// The only picture in a message: how many pixels wide it is held, and the
/// size of the file kept beside it.
fn held_picture(r: &GpuEmailRenderer, url: &str) -> (u32, Option<usize>) {
    let document = &r.email.as_ref().unwrap().document;
    let id = document.query_selector("img").unwrap().unwrap();
    let image = document.get_node(id).unwrap().element_data().unwrap();
    let bytes = document.image_bytes(url).map(<[u8]>::len);
    (image.raster_image_data().unwrap().pixel_width, bytes)
}

#[test]
fn a_picture_whose_file_is_larger_than_its_pixels_is_kept_whole() {
    let mut state = 1_u32;
    let noise = image::RgbaImage::from_fn(400, 400, |_, _| {
        // xorshift32
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        image::Rgba(state.to_le_bytes())
    });
    let mut file = std::io::Cursor::new(Vec::new());
    noise.write_to(&mut file, image::ImageFormat::Png).unwrap();
    let file = file.into_inner();
    assert!(file.len() > 400 * 400 * 4);

    let html =
        "<body style='margin:0'><img src='https://example.com/noise.png' width='100'></body>";
    let (mut r, images) = deferred(html, 600, 1.0);
    images.deliver("noise.png", file);
    for _ in 0..2 {
        r.render_cpu_if_needed(600, 400, 1.0).unwrap();
    }
    let held = held_picture(&r, "https://example.com/noise.png");
    assert_eq!(held, (400, None));
}

#[test]
fn a_window_made_wider_step_by_step_decodes_a_picture_a_few_times() {
    let html = "<body style='margin:0'><img src='https://example.com/wide.png'></body>";
    let (mut r, images) = deferred(html, 600, 1.0);
    images.deliver("wide.png", png(2048, 1024));
    for _ in 0..2 {
        r.render_cpu_if_needed(600, 400, 1.0).unwrap();
    }
    let held = |r: &GpuEmailRenderer| held_picture(r, "https://example.com/wide.png").0;
    assert_eq!(held(&r), 600);
    for width in (600..=2048).step_by(8) {
        r.render_cpu_if_needed(width, 400, 1.0).unwrap();
    }
    assert_eq!(held(&r), 2048);
    let decoded = images.1.load(std::sync::atomic::Ordering::Relaxed);
    assert!(decoded <= 5, "decoded {decoded} times");
}

#[test]
fn upright_photos_and_those_turned_by_their_camera_are_made_smaller() {
    // Red above blue, stored upright, and lying on its side with the note that
    // it has to be turned.
    let colour = |red| image::Rgb(if red { [230, 0, 0] } else { [0, 0, 230] });
    let jpeg = |picture: image::RgbImage| {
        let mut bytes = std::io::Cursor::new(Vec::new());
        picture
            .write_to(&mut bytes, image::ImageFormat::Jpeg)
            .unwrap();
        bytes.into_inner()
    };
    let upright = jpeg(image::RgbImage::from_fn(1200, 2400, |_, y| {
        colour(y < 1200)
    }));
    let lying = jpeg(image::RgbImage::from_fn(2400, 1200, |x, _| {
        colour(x < 1200)
    }));
    let note = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
    let length = (note.len() as u16 + 2).to_be_bytes();
    let turned = [&lying[..2], &[0xff, 0xe1], &length, note, &lying[2..]].concat();

    for (name, photo) in [("upright", upright), ("turned", turned)] {
        let html = "<body style='margin:0'><img src='https://example.com/photo.jpg' style='display:block' width='300'></body>";
        let (mut r, images) = deferred(html, 600, 1.0);
        images.deliver("photo.jpg", photo);
        r.set_visible_region(0.0, 600.0);
        r.render_cpu_if_needed(600, 600, 1.0).unwrap();
        let frame = r.render_cpu_if_needed(600, 600, 1.0).unwrap().unwrap();
        {
            let document = &r.email.as_ref().unwrap().document;
            let id = document.query_selector("img").unwrap().unwrap();
            let node = document.get_node(id).unwrap();
            let image = node.element_data().unwrap().raster_image_data().unwrap();
            assert_eq!((image.width, image.height), (1200, 2400), "{name}");
            let pixels = (image.pixel_width, image.pixel_height);
            assert_eq!(pixels, (300, 600), "{name}");
            assert_eq!(node.final_layout().size.height, 600.0, "{name}");
        }
        let shown = frame.picture();
        let pixel = |y: usize| shown.as_slice()[y * shown.width() as usize + 150];
        assert!(pixel(100).r > 200 && pixel(100).b < 30, "{name}: top");
        assert!(pixel(500).b > 200 && pixel(500).r < 30, "{name}: bottom");
    }
}

#[test]
fn limited_images_are_counted_separately_from_failed_images() {
    use crate::remote::{ResourceState, resource_key};
    use base64::Engine as _;

    let mut png = std::io::Cursor::new(Vec::new());
    image::GrayImage::new(1, 16_385)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let encoded = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
    let data_url = format!("data:image/png;base64,{encoded}");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    let mut e2e = GpuEmailRenderer::default();
    let (tx, rx) = std::sync::mpsc::channel();
    let provider = crate::remote::email_image_provider_tracked(
        Arc::new(move |_| {
            let _ = tx.send(());
        }),
        false,
        e2e.resources.clone(),
    )
    .unwrap();
    e2e.set_email(
        prepare_email_html_with_provider(
            &format!(
                "<body style='margin:0'><img src='{data_url}' width='100' height='100'></body>"
            ),
            Some(provider),
        )
        .unwrap(),
    );
    e2e.render_cpu_if_needed(400, 300, 1.0).unwrap();
    rx.recv_timeout(std::time::Duration::from_secs(5))
        .expect("image provider did not wake");
    let e2e_counts = e2e.missing_image_counts();
    assert_eq!(e2e_counts.limited, 1);
    assert_eq!(e2e_counts.failed, 0);
    let e2e_placeholders = e2e.image_placeholders();
    assert_eq!(e2e_placeholders.len(), 1);
    assert_eq!(e2e_placeholders[0].state.as_str(), "limited");

    let set_state = |r: &GpuEmailRenderer, url: &str, state: ResourceState| {
        let id = r.email.as_ref().unwrap().document.id();
        r.resources
            .lock()
            .unwrap()
            .insert(resource_key(id, url), state);
    };

    let mut mixed = renderer(
        "<body style='margin:0'>\
         <img src='https://a.example/limited.png' width='100' height='100'>\
         <img src='https://a.example/failed.png' width='100' height='100'>\
         <img src='https://a.example/blocked.png' width='100' height='100'>\
         <img src='https://a.example/loading.png' width='100' height='100'>\
         </body>",
    );
    mixed.render_cpu_if_needed(400, 300, 1.0).unwrap();
    set_state(
        &mixed,
        "https://a.example/limited.png",
        ResourceState::Limited,
    );
    set_state(
        &mixed,
        "https://a.example/failed.png",
        ResourceState::Failed,
    );
    set_state(
        &mixed,
        "https://a.example/blocked.png",
        ResourceState::Blocked,
    );
    set_state(
        &mixed,
        "https://a.example/loading.png",
        ResourceState::Loading,
    );
    let mixed_counts = mixed.missing_image_counts();
    assert_eq!(mixed_counts.limited, 1);
    assert_eq!(mixed_counts.failed, 1);
}

#[test]
fn tiny_images_and_hidden_ones_are_not_missed() {
    use crate::remote::{ResourceState, resource_key};
    let mut r = renderer(
        "<body style='margin:0'>\
         <img src='https://a.example/pixel.gif' width='1' height='1'>\
         <img src='https://a.example/zero.gif' width='0' height='0'>\
         <img src='https://a.example/styled.gif' style='width:1px;height:1px'>\
         <img src='https://a.example/line.gif' width='600' height='1'>\
         <div style='display:none'><img src='https://a.example/phone.png' width='300'></div>\
         <img src='https://a.example/unsized.png'>\
         <img src='https://a.example/wide.png' width='100%'>\
         <img src='https://a.example/flat.png' width='300' style='height:auto;max-height:0'>\
         <img src='https://a.example/narrow.png' width='300' height='200' style='max-width:1px'>\
         <img src='https://a.example/widened.png' style='width:1px;min-width:300px;height:200px'>\
         </body>",
    );
    r.render_cpu_if_needed(400, 300, 1.0).unwrap();
    let all = [
        "pixel.gif",
        "zero.gif",
        "styled.gif",
        "line.gif",
        "phone.png",
        "unsized.png",
        "wide.png",
        "flat.png",
        "narrow.png",
        "widened.png",
    ];
    for state in [ResourceState::Limited, ResourceState::Failed] {
        let id = r.email.as_ref().unwrap().document.id();
        for name in all {
            let url = format!("https://a.example/{name}");
            r.resources
                .lock()
                .unwrap()
                .insert(resource_key(id, &url), state);
        }
        let counts = r.missing_image_counts();
        // The one without a size, the wide one and the widened one, which
        // someone would miss.
        assert_eq!(counts.limited + counts.failed, 3, "{state:?}");
        assert_eq!(counts.limited == 3, state == ResourceState::Limited);
    }
}

#[test]
fn an_image_is_known_by_its_address_as_loaded() {
    use crate::remote::{ResourceState, resource_key};
    let mut r = renderer(
        "<body style='margin:0'><img src='HTTPS://A.example/tall chart.png' width='100' height='100'></body>",
    );
    r.render_cpu_if_needed(400, 300, 1.0).unwrap();
    let id = r.email.as_ref().unwrap().document.id();
    r.resources.lock().unwrap().insert(
        resource_key(id, "https://a.example/tall%20chart.png"),
        ResourceState::Limited,
    );
    assert_eq!(r.missing_image_counts().limited, 1);
    assert_eq!(r.image_placeholders()[0].state.as_str(), "limited");
}

/// It is ready before the document takes it in, as with a large photo of which
/// only the size is read at first.
#[test]
fn an_image_that_just_arrived_has_not_failed() {
    use crate::remote::{ResourceState, resource_key};
    let html = "<body style='margin:0'><img src='https://example.com/photo.png' width='100' height='100'></body>";
    for (bytes, failed) in [(png(200, 200), 0), (b"no picture".to_vec(), 1)] {
        let (mut r, images) = deferred(html, 400, 1.0);
        let id = r.email.as_ref().unwrap().document.id();
        r.resources.lock().unwrap().insert(
            resource_key(id, "https://example.com/photo.png"),
            ResourceState::Ready,
        );
        assert_eq!(r.missing_image_counts(), MissingImageCounts::default());
        assert_eq!(r.image_placeholders()[0].state.as_str(), "loading");
        images.deliver("photo.png", bytes);
        r.render_cpu_if_needed(400, 400, 1.0).unwrap();
        assert_eq!(r.missing_image_counts().failed, failed);
    }
}

/// What is missing of a message with `count` embedded images, each `side`
/// pixels wide and high. `last` says how the message shows the last one.
fn limited_after(count: u32, side: u32, last: &str) -> MissingImageCounts {
    use base64::Engine as _;
    let picture = |index: u32| {
        let mut png = std::io::Cursor::new(Vec::new());
        let color = image::Rgba([index as u8, (index >> 8) as u8, 9, 255]);
        image::RgbaImage::from_pixel(side, side, color)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
        format!("data:image/png;base64,{data}")
    };
    let mut html = String::from("<body style='margin:0'>");
    for index in 1..count {
        html += &format!("<img src='{}' width='20' height='20'>", picture(index));
    }
    html += &format!("<img src='{}' {last}></body>", picture(count));

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    let mut r = GpuEmailRenderer::default();
    let provider =
        crate::remote::email_image_provider_tracked(Arc::new(|_| {}), false, r.resources.clone())
            .unwrap();
    r.set_email(prepare_email_html_with_provider(&html, Some(provider)).unwrap());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        r.set_zoom(if r.zoom == 1.0 { 1.01 } else { 1.0 });
        r.render_cpu_if_needed(400, 300, 1.0).unwrap();
        let waiting = r
            .resources
            .lock()
            .unwrap()
            .values()
            .any(|state| *state == crate::remote::ResourceState::Loading);
        if !waiting {
            r.set_zoom(1.02);
            r.render_cpu_if_needed(400, 300, 1.0).unwrap();
            return r.missing_image_counts();
        }
        assert!(std::time::Instant::now() < deadline, "images still load");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn the_65th_image_is_over_the_limit_unless_nobody_sees_it() {
    let over = MissingImageCounts {
        failed: 0,
        limited: 1,
    };
    let none = MissingImageCounts::default();
    assert_eq!(limited_after(64, 2, "width='20' height='20'"), none);
    assert_eq!(limited_after(65, 2, "width='20' height='20'"), over);
    assert_eq!(limited_after(65, 2, "width='1' height='1'"), none);
}

#[test]
fn images_too_large_together_are_over_the_limit() {
    // Each is fine alone, and four fill the message's total of pixels.
    let counts = limited_after(5, 2_048, "width='20' height='20'");
    assert_eq!((counts.failed, counts.limited), (0, 1));
}

#[test]
fn xhtml_mail_parses_as_html() {
    // Browsers parse mail as HTML whatever its doctype, so a `<br>` or an
    // `<img>` without a closing slash doesn't swallow the text after it, as
    // it did when the XHTML doctype made Blitz parse the message as XML.
    for doctype in [
        r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Transitional//EN" "http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd">"#,
        r#"<?xml version="1.0" encoding="utf-8"?>"#,
        "\u{feff}",
    ] {
        let mut r = renderer(&format!(
            r#"{doctype}<html xmlns="http://www.w3.org/1999/xhtml"><body><p>One<br>Two<img src="cid:x" alt=""><p>Three</p></body></html>"#
        ));
        assert_eq!(r.find("Two", 0).1, 1, "{doctype}");
        assert_eq!(r.find("Three", 0).1, 1, "{doctype}");
    }
}

#[test]
fn find_highlights_every_match_until_find_ends() {
    let mut r = renderer("<body><p>one two one</p><p>one</p></body>");
    assert!(r.render_cpu_if_needed(520, 400, 1.0).unwrap().is_some());
    let highlights = |r: &GpuEmailRenderer| {
        r.email
            .as_ref()
            .unwrap()
            .document
            .text_highlights()
            .iter()
            .map(|highlight| highlight.active)
            .collect::<Vec<_>>()
    };
    assert_eq!(r.find("one", 0).1, 3);
    assert_eq!(highlights(&r), [true, false, false]);
    assert!(r.render_cpu_if_needed(520, 400, 1.0).unwrap().is_some());
    r.find("one", 1);
    assert_eq!(highlights(&r), [false, true, false]);
    assert!(r.render_cpu_if_needed(520, 400, 1.0).unwrap().is_some());
    // When find ends, the matches lose their highlights and the current one
    // stays selected, as in browsers.
    r.end_find();
    assert!(highlights(&r).is_empty());
    assert_eq!(r.selected_text().as_deref(), Some("one"));
    assert!(r.render_cpu_if_needed(520, 400, 1.0).unwrap().is_some());
    assert!(r.render_cpu_if_needed(520, 400, 1.0).unwrap().is_none());
}

#[test]
fn premultiplied_alpha_matches_white_canvas() {
    let mut email=prepare_email_html("<body style='margin:0'><div style='width:50px;height:50px;background:rgba(255,0,0,0.5)'></div></body>").unwrap();
    let pixels = render_prepared_cpu(&mut email, 100, 100, 1.0)
        .unwrap()
        .picture();
    let pixel = pixels.as_slice()[10 * 100 + 10];
    assert_eq!(pixel.r, 255);
    assert!((126..=129).contains(&pixel.g));
}

#[test]
fn deeply_nested_and_malformed_messages_have_readable_fallbacks() {
    let r = renderer(&format!(
        "{}Readable{}",
        "<div>".repeat(200),
        "</div>".repeat(200)
    ));
    assert!(r.notice.is_some());
    assert!(r.plain_text().contains("Readable"));
    for html in [
        "<table><td><a>oops</table>tail",
        "<style>p{width:calc(0px / 0)}</style><p>text",
        "<div style='transform:matrix(0,0,0,0,0,0)'>zero</div>",
    ] {
        let mut r = renderer(html);
        assert!(r.render_cpu_if_needed(320, 480, 1.0).is_ok());
    }
}

#[test]
fn document_replacement_aborts_old_resource_generation() {
    let mut r = renderer("<p>First</p>");
    let signal = r
        .email
        .as_ref()
        .unwrap()
        .abort
        .as_ref()
        .unwrap()
        .signal
        .clone();
    r.set_email(prepare_email_html("<p>Next</p>").unwrap());
    assert!(signal.aborted());
}

#[test]
fn narrow_responsive_tables_keep_authored_block_display() {
    let mut r = renderer(
        "<style>@media(max-width:400px){table,tbody,tr,td{display:block;width:100%}}</style><table width='600'><tr><td id='left'>Left</td><td id='right'>Right</td></tr></table>",
    );
    r.render_cpu_if_needed(320, 480, 1.0).unwrap();
    let doc = &r.email.as_ref().unwrap().document;
    let left = doc
        .get_node(doc.query_selector("#left").unwrap().unwrap())
        .unwrap();
    let right = doc
        .get_node(doc.query_selector("#right").unwrap().unwrap())
        .unwrap();
    assert!(right.absolute_position(0.0, 0.0).y > left.absolute_position(0.0, 0.0).y);
}

#[test]
fn clipped_and_singular_links_do_not_activate_in_invisible_areas() {
    let r = renderer(
        "<body style='margin:0'><div style='width:50px;height:20px;overflow:hidden'><a style='display:block;margin-left:100px' href='https://example.com/clipped'>Invisible</a></div><div style='transform:scale(0)'><a href='https://example.com/zero'>Zero</a></div><p>Visible</p></body>",
    );
    assert!(r.link_at(105.0, 10.0).is_none());
    assert!(r.email.as_ref().unwrap().links.is_empty());
}

#[test]
fn retina_and_zoom_geometry_stays_in_logical_coordinates() {
    let html = "<body style='margin:0'><p style='margin:0;font-size:20px'><a href='https://example.com'>Scale this link</a></p></body>";
    let mut r = renderer(html);
    r.render_cpu_if_needed(520, 400, 1.0).unwrap();
    r.select_all();
    let base = r.selection_carets().1.x;
    let width = r.email.as_ref().unwrap().links[0].width * 520.0;
    r.render_cpu_if_needed(520, 400, 2.0).unwrap();
    assert!((r.selection_carets().1.x - base).abs() < 2.0);
    assert!((r.email.as_ref().unwrap().links[0].width * 520.0 - width).abs() < 2.0);
    r.set_zoom(1.2);
    r.render_cpu_if_needed(520, 400, 2.0).unwrap();
    assert!((r.selection_carets().1.x - base * 1.2).abs() < 2.0);
}

/// Run alone to keep unrelated tests out of the process RSS measurements.
#[test]
#[ignore = "isolated memory and latency probe"]
fn repeated_open_memory_probe() {
    fn rss_kib() -> u64 {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|line| line.starts_with("VmRSS:"))
                    .and_then(|line| line.split_whitespace().nth(1))
                    .and_then(|n| n.parse().ok())
            })
            .unwrap_or(0)
    }
    let mut renderer = GpuEmailRenderer::default();
    let mut timings = Vec::new();
    let mut warm_rss = 0;
    for index in 0..160 {
        let html = format!("<body><h1>Message {index}</h1>{}</body>",
            "<p>Selectable <b>message content</b> with <a href='https://example.com'>a link</a>.</p>".repeat(80));
        let start = Instant::now();
        renderer.clear();
        renderer.set_email(prepare_email_html(&html).unwrap());
        let frame = renderer.render_cpu_if_needed(700, 700, 1.0).unwrap();
        drop(frame);
        assert!(
            renderer.tiles.len() <= 4,
            "only viewport tiles may be retained"
        );
        let id = renderer.email.as_ref().unwrap().document.id();
        renderer.resources.lock().unwrap().insert(
            crate::remote::resource_key(
                id,
                &format!("data:image/png;base64,{}", "A".repeat(1_000_000)),
            ),
            crate::remote::ResourceState::Ready,
        );
        assert_eq!(renderer.resources.lock().unwrap().len(), 1);
        if index == 39 {
            warm_rss = rss_kib();
        }
        if index >= 40 {
            timings.push(start.elapsed().as_millis());
        }
    }
    let final_rss = rss_kib();
    timings.sort_unstable();
    eprintln!(
        "repeated-open: 160 messages; warm RSS {warm_rss} KiB; final RSS {final_rss} KiB; median {} ms; p95 {} ms",
        timings[timings.len() / 2],
        timings[timings.len() * 95 / 100]
    );
    if warm_rss > 0 {
        assert!(
            final_rss < warm_rss + 24 * 1024,
            "memory must stabilize after warmup"
        );
    }
    renderer.clear();
    assert!(renderer.tiles.is_empty());
    assert!(renderer.resources.lock().unwrap().is_empty());
}

#[test]
fn marketing_precision_templates_render_text_and_links_without_fallback() {
    for (name, html, phrase) in [
        (
            "revolut",
            include_str!("../../resources/test-emails/revolut-precision.html"),
            "Te quedan 7 días",
        ),
        (
            "mailersend",
            include_str!("../../resources/test-emails/mailersend-precision.html"),
            "Dear customer",
        ),
    ] {
        let prepared = prepare_email_html(html).unwrap();
        assert!(prepared.notice.is_none(), "{name}: {:?}", prepared.notice);
        assert!(
            prepared.plain_text().contains(phrase),
            "{name}: {}",
            prepared.plain_text()
        );
        assert!(!prepared.links.is_empty(), "{name} needs actionable links");
        let mut renderer = GpuEmailRenderer::default();
        renderer.set_email(prepared);
        let frame = renderer
            .render_cpu_if_needed(700, 700, 1.0)
            .unwrap()
            .unwrap();
        let pixels = frame.picture();
        let ink = pixels
            .as_slice()
            .iter()
            .filter(|p| p.a > 0 && (p.r < 200 || p.g < 200 || p.b < 200))
            .count();
        assert!(ink > 100, "{name}: first viewport must not be blank");
        std::fs::create_dir_all("tmp/render-followup").unwrap();
        image::save_buffer(
            format!("tmp/render-followup/{name}.png"),
            pixels.as_bytes(),
            pixels.width(),
            pixels.height(),
            image::ColorType::Rgba8,
        )
        .unwrap();
    }
}

#[test]
fn complex_template_recovery_paints_text_in_the_first_viewport() {
    let html = format!(
        "<html><body>{}<div style='width:1e12px'>Readable recovery text</div>{}<p>Next paragraph</p></body></html>",
        "\n ".repeat(500),
        "\n ".repeat(500)
    );
    let mut renderer = renderer(&html);
    assert!(renderer.notice.is_some());
    let frame = renderer
        .render_cpu_if_needed(700, 700, 1.0)
        .unwrap()
        .unwrap();
    let pixels = frame.picture();
    assert!(
        pixels
            .as_slice()
            .iter()
            .filter(|p| p.a > 0 && p.r < 200)
            .count()
            > 100
    );
    assert!(
        renderer
            .email
            .as_ref()
            .unwrap()
            .plain_text()
            .contains("Readable recovery text")
    );
    std::fs::create_dir_all("tmp/render-followup").unwrap();
    image::save_buffer(
        "tmp/render-followup/fallback.png",
        pixels.as_bytes(),
        pixels.width(),
        pixels.height(),
        image::ColorType::Rgba8,
    )
    .unwrap();
}

#[test]
fn floated_inline_content_finishes_layout_and_remains_visible() {
    const CHILD: &str = "FLECTAR_FLOAT_LAYOUT_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        // An infinite line-breaking loop must fail this regression, not hang
        // the entire test suite. Keep the renderer in a killable subprocess.
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "renderer::regression::floated_inline_content_finishes_layout_and_remains_visible",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .spawn()
            .unwrap();
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "float layout regression failed: {status}");
                return;
            }
            if start.elapsed() > Duration::from_secs(20) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("floated inline content stalled during layout or painting");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    for attributes in [
        "align='left'",
        "align='right'",
        "style='float:left'",
        "style='float:right'",
    ] {
        // Surrounding text puts the floated table in an inline formatting
        // context, as whitespace/nbsp and aligned tables do in newsletters.
        let html = format!(
            "<body style='margin:0'><table width='100%'><tr><td id='container'>Before \
             <table id='float' width='140' {attributes}><tr><td style='background:#008000;padding:12px'>\
             <a href='https://example.com/offer'>Visible offer</a>\
             </td></tr></table> After</td></tr></table></body>"
        );
        for html in [html.clone(), flectar_mail_core::mime::sanitize_html(&html)] {
            let mut r = renderer(&html);
            assert!(r.notice.is_none());
            for phrase in ["Before", "Visible offer", "After"] {
                assert!(r.plain_text().contains(phrase), "{attributes}: {phrase}");
            }
            for width in [520, 900, 390] {
                let frame = r.render_cpu_if_needed(width, 700, 1.0).unwrap().unwrap();
                let link = frame
                    .links
                    .iter()
                    .find(|l| l.url.ends_with("/offer"))
                    .unwrap();
                assert!(link.width > 0.0 && link.height > 0.0);
                let document = &r.email.as_ref().unwrap().document;
                let container = document
                    .get_node(document.get_element_by_id("container").unwrap())
                    .unwrap();
                let floated = document
                    .get_node(document.get_element_by_id("float").unwrap())
                    .unwrap();
                let container_layout = container.final_layout();
                let left = container.absolute_position(0.0, 0.0).x
                    + container_layout.border.left
                    + container_layout.padding.left;
                let right = container.absolute_position(0.0, 0.0).x + container_layout.size.width
                    - container_layout.border.right
                    - container_layout.padding.right;
                let float_left = floated.absolute_position(0.0, 0.0).x;
                let aligned = if attributes.contains("left") {
                    float_left - left
                } else {
                    float_left + floated.final_layout().size.width - right
                };
                assert!(
                    aligned.abs() <= 1.0,
                    "{attributes} at {width}px: wrong float edge ({aligned})"
                );
                let pixels = frame.picture();
                let green = pixels
                    .as_slice()
                    .iter()
                    .filter(|p| p.a > 0 && p.r < 30 && (100..160).contains(&p.g) && p.b < 30)
                    .count();
                assert!(green > 500, "{attributes}: floated table must be painted");
            }
        }
    }
    float_text_wrap_and_clear();
    float_responsive_columns_and_auto_width();
}

fn float_text_wrap_and_clear() {
    for direction in ["left", "right"] {
        let html = format!(
            "<body style='margin:0'><div id='root' style='display:flow-root;width:300px;padding:16px'>\
             <div id='float' style='float:{direction};width:80px;height:68px;margin:0 8px;background:green'></div>\
             <p id='copy' style='margin:0;font:16px/20px sans-serif'>{}</p>\
             <div id='last-float' style='float:right;width:80px;height:120px'></div>\
             <div id='cleared' style='clear:both;height:8px'></div></div></body>",
            "Words wrapping around the image and continuing below it. ".repeat(5)
        );
        let mut r = renderer(&html);
        for zoom in [1.0, 1.25] {
            r.set_zoom(zoom);
            r.render_cpu_if_needed(520, 700, 1.0).unwrap();
            let document = &r.email.as_ref().unwrap().document;
            let node = |id| {
                document
                    .get_node(document.get_element_by_id(id).unwrap())
                    .unwrap()
            };
            let floated = node("float");
            let pos = floated.absolute_position(0.0, 0.0);
            let bottom = pos.y + floated.final_layout().size.height;
            let copy = node("copy");
            let origin = copy.absolute_position(0.0, 0.0);
            let inline = copy
                .element_data()
                .unwrap()
                .inline_layout_data
                .as_ref()
                .unwrap();
            let mut beside = false;
            let mut below = false;
            for line in inline.layout.lines() {
                let y = origin.y + line.metrics().block_min_coord / inline.layout.scale();
                if y >= bottom {
                    below = true;
                    continue;
                }
                beside = true;
                for item in line.items() {
                    if let PositionedLayoutItem::GlyphRun(run) = item {
                        let left = origin.x + run.offset() / inline.layout.scale();
                        let right = left + run.advance() / inline.layout.scale();
                        // Parley 0.12 includes trailing whitespace in a run's
                        // advance. That whitespace may hang beyond the line's
                        // edge, but must not count as text overlapping a float.
                        let content_end = origin.x
                            + (line.metrics().inline_min_coord
                                + line.metrics().offset
                                + line.metrics().advance
                                - line.metrics().hanging_advance)
                                / inline.layout.scale();
                        let right = right.min(content_end);
                        assert!(
                            if direction == "left" {
                                left >= pos.x + 80.0 + 7.0
                            } else {
                                right <= pos.x - 7.0
                            },
                            "{direction}: text overlaps float at zoom {zoom}: {left}..{right}"
                        );
                    }
                }
            }
            assert!(
                beside && below,
                "text must wrap beside and then below the float"
            );
            let last = node("last-float");
            let cleared = node("cleared").absolute_position(0.0, 0.0).y;
            assert!(
                cleared
                    >= last.absolute_position(0.0, 0.0).y + last.final_layout().size.height - 1.0
            );
            let root = node("root");
            assert!(
                root.absolute_position(0.0, 0.0).y + root.final_layout().size.height
                    >= cleared + 8.0
            );
        }
    }
}

fn float_responsive_columns_and_auto_width() {
    let mut r = renderer(
        "<html><head><style>
         .column { width:140px; height:80px; }
         @media (max-width:450px) { .column { float:none !important; width:100%; } }
         </style></head><body style='margin:0'>
         <div id='columns' style='display:flow-root'>
         <table id='left' class='column' align='left'><tr><td>Left column</td></tr></table>
         <table id='right' class='column' align='right'><tr><td>Right column</td></tr></table>
         </div>
         <div id='auto-container' style='display:flow-root;width:240px'>Before
         <span id='auto-float' style='float:left;background:green'>
         A floated box with enough ordinary words to need several lines in a narrow container.
         </span>After</div></body></html>",
    );
    // Resize both ways: media-query changes must invalidate float placement.
    for width in [520, 390, 900] {
        r.render_cpu_if_needed(width, 700, 1.0).unwrap();
        let document = &r.email.as_ref().unwrap().document;
        let node = |id| {
            document
                .get_node(document.get_element_by_id(id).unwrap())
                .unwrap()
        };
        let left = node("left");
        let right = node("right");
        let lp = left.absolute_position(0.0, 0.0);
        let rp = right.absolute_position(0.0, 0.0);
        if width > 450 {
            assert!((lp.y - rp.y).abs() <= 1.0, "columns must share a row");
            assert!((rp.x + right.final_layout().size.width - width as f32).abs() <= 1.0);
        } else {
            assert!(rp.y >= lp.y + left.final_layout().size.height - 1.0);
            assert!((right.final_layout().size.width - width as f32).abs() <= 1.0);
        }
        let auto = node("auto-float");
        assert!(
            auto.final_layout().size.width <= 241.0,
            "auto-width floats must shrink to fit"
        );
        assert!(
            auto.final_layout().size.height > 30.0,
            "auto-width float text must wrap"
        );
    }
}

#[test]
fn auto_fit_tracks_resize_and_preserves_explicit_zoom() {
    let mut r = renderer(
        "<body style='margin:0'><div style='width:900px;height:80px'>Wide newsletter</div></body>",
    );
    r.set_auto_fit(true);
    r.render_cpu_if_needed(600, 400, 1.0).unwrap();
    assert!((r.zoom - 600.0 / 900.0).abs() < 0.02);
    assert!(r.layout_width <= 601.0);
    r.render_cpu_if_needed(800, 400, 1.0).unwrap();
    assert!((r.zoom - 800.0 / 900.0).abs() < 0.02);
    r.render_cpu_if_needed(1100, 400, 1.0).unwrap();
    assert_eq!(r.zoom, 1.0);
    assert!(r.render_cpu_if_needed(1100, 400, 1.0).unwrap().is_none());
    r.render_cpu_if_needed(300, 500, 1.0).unwrap();
    assert_eq!(r.zoom, MIN_EMAIL_ZOOM);
    assert!(
        r.layout_width > 300.0,
        "Overflow below the readable zoom floor must remain scrollable"
    );
    r.set_auto_fit(false);
    r.set_zoom(1.25);
    r.render_cpu_if_needed(600, 400, 1.0).unwrap();
    assert_eq!(r.zoom, 1.25);
    r.set_auto_fit(true);
    r.render_cpu_if_needed(600, 400, 1.0).unwrap();
    assert!(r.zoom < 1.0);
    r.set_email(
        prepare_email_html("<body style='margin:0'><p>Responsive message</p></body>").unwrap(),
    );
    r.render_cpu_if_needed(600, 400, 1.0).unwrap();
    assert_eq!(r.zoom, 1.0);
}

/// The renderer after showing `html` 520 wide at each of `heights` in turn,
/// fitted as the app fits messages, in `colors`.
fn shown_at(html: &str, colors: EmailAppearance, heights: &[u32]) -> GpuEmailRenderer {
    let mut r = GpuEmailRenderer::default();
    r.set_appearance(colors);
    r.set_email(prepare_email_html(html).unwrap());
    r.set_auto_fit(true);
    for &height in heights {
        r.set_visible_region(0.0, height as f32);
        r.render_cpu_if_needed(520, height, 1.0).unwrap();
    }
    r
}

/// What the reader shows of a message.
#[derive(PartialEq)]
struct View {
    zoom: f32,
    content_height: f32,
    layout_width: f32,
    links: Vec<EmailLink>,
    plain_text: String,
    tiles: Vec<(u32, Vec<u8>)>,
}

fn view(r: &GpuEmailRenderer) -> View {
    let email = r.email.as_ref().unwrap();
    View {
        zoom: r.zoom,
        content_height: r.content_height,
        layout_width: r.layout_width,
        links: email.links.clone(),
        plain_text: email.plain_text(),
        tiles: r
            .tiles
            .iter()
            .map(|(index, tile)| {
                let pixels = tile.image.to_rgb8().expect("tiles are RGB");
                (*index, pixels.as_bytes().to_vec())
            })
            .collect(),
    }
}

/// Colors the reader works out from the message's own, as in dark mode.
fn adapted() -> EmailAppearance {
    use blitz_dom::util::Color;
    EmailAppearance {
        original: false,
        dark: true,
        background: Color::from_rgb8(24, 25, 26),
        foreground: Color::from_rgb8(243, 243, 242),
        link: Color::from_rgb8(92, 163, 255),
    }
}

#[test]
fn a_change_of_height_alone_keeps_the_layout() {
    // A notice row above the next message's body makes the reader shorter.
    let html = "<body style='margin:0'><p>A message</p><div style='height:900px'></div>\
                <a href='https://example.com'>A link</a></body>";
    for colors in [EmailAppearance::default(), adapted()] {
        let mut r = shown_at(html, colors, &[400]);
        let (layouts, tiles) = (r.layout_count, r.tile_count);
        r.set_visible_region(0.0, 361.0);
        r.render_cpu_if_needed(520, 361, 1.0).unwrap();
        assert_eq!(r.layout_count, layouts);
        assert_eq!(r.tile_count, tiles);
        assert!(view(&r) == view(&shown_at(html, colors, &[361])));
        r.render_cpu_if_needed(500, 361, 1.0).unwrap();
        assert!(
            r.layout_count > layouts,
            "a change of width lays it out again"
        );
    }
}

#[test]
fn a_message_that_depends_on_the_height_follows_it() {
    for html in [
        // Percentages of the viewport's height.
        "<html style='height:100%'><body style='margin:0;height:100%;background:#eee'>\
         <div style='height:50%;background:#c00'></div><p>Text</p></body></html>",
        // Viewport units.
        "<body style='margin:0'><div style='height:40vh;background:#c00'></div>\
         <p style='font-size:4vh'>Text</p></body>",
        // A color the reader's appearance covers with its own.
        "<style>@media (max-height: 380px) { p { color: #c00 } }</style>\
         <body style='margin:0'><p>Text</p></body>",
        // A box placed against the viewport.
        "<body style='margin:0'><p>Text</p><div style='position:fixed;bottom:0'>Footer</div></body>",
    ] {
        for colors in [EmailAppearance::default(), adapted()] {
            let followed = shown_at(html, colors, &[400, 361]);
            assert!(
                view(&followed) == view(&shown_at(html, colors, &[361])),
                "{html}"
            );
        }
    }
}

#[test]
fn a_message_zoomed_out_to_the_reader_follows_a_change_of_height() {
    for (style, keeps_its_layout) in [("height:80px", true), ("height:20vh", false)] {
        let html = format!(
            "<body style='margin:0'><div style='width:900px;{style}'>Wide newsletter</div></body>"
        );
        for colors in [EmailAppearance::default(), adapted()] {
            let mut r = shown_at(&html, colors, &[400]);
            assert!(r.zoom < 1.0);
            let layouts = r.layout_count;
            r.set_visible_region(0.0, 361.0);
            r.render_cpu_if_needed(520, 361, 1.0).unwrap();
            assert_eq!(r.layout_count == layouts, keeps_its_layout, "{style}");
            assert!(
                view(&r) == view(&shown_at(&html, colors, &[361])),
                "{style}"
            );
        }
    }
}

/// A message is painted with the pixels it shows with, whatever the zoom: one
/// more would be squeezed out of it, with rows of the text (#1350).
#[test]
fn a_zoomed_message_is_painted_at_the_size_it_shows_at() {
    let html = "<body style='margin:0'><p style='height:900px'>A message that wraps</p></body>";
    for scale in [1.0, 1.25, 1.5, 2.0] {
        // A pane's width is whole in the screen's pixels, not in logical ones.
        for screen_width in [593.0, 741.0, 890.0, 1003.0] {
            let width: f32 = screen_width / scale;
            for percent in [90, 100, 110, 120, 150, 200] {
                let case = format!("{screen_width} pixels at scale {scale}, zoom {percent}%");
                let mut r = renderer(html);
                r.set_zoom(percent as f32 / 100.0);
                r.set_visible_region(0.0, 445.0);
                let frame = r
                    .render_cpu(width, 445.3, scale, PaintExtent::Everything)
                    .unwrap()
                    .expect("the message is painted");
                assert_eq!(frame.width, screen_width as u32, "{case}");
                assert!((r.layout_width - width).abs() < 0.01, "{case}");
                assert!(frame.tiles.len() > 1, "{case}");
                for tile in &frame.tiles {
                    let shown = tile.height * r.layout_width * scale;
                    let painted = tile.image.size().height as f32;
                    assert!(
                        (shown - painted).abs() < 0.05,
                        "{case}: {shown} of {painted}"
                    );
                }
            }
        }
    }
}

/// A message shows with the layout it was prepared with. Only one that is
/// wider than the reader is laid out a second time, zoomed out to it.
#[test]
fn opening_a_message_lays_it_out_once() {
    let narrow = "<body><p>A message that wraps</p></body>";
    let wide = "<body style='margin:0'><table width='600' style='width:600px;max-width:none'>\
                <tr><td>Newsletter</td></tr></table></body>";
    let mut r = GpuEmailRenderer::default();
    r.set_auto_fit(true);
    for scale in [1.0, 1.25, 1.5, 2.0] {
        // The message before one doesn't pass its zoom on.
        for (html, layouts) in [(narrow, 1), (wide, 2), (narrow, 1)] {
            let before = r.layout_count;
            r.prepare_for(593.0, 445.0, scale);
            let email = r.prepare_email_html(html, false).unwrap();
            r.set_email(email);
            r.set_visible_region(0.0, 445.0);
            r.render_cpu_if_needed(593, 445, scale)
                .unwrap()
                .expect("the message is painted");
            assert_eq!(r.layout_count - before, layouts, "scale {scale}: {html}");
            assert_eq!(r.zoom < 1.0, layouts == 2, "scale {scale}: {html}");
        }
    }
}

/// A reader that gets wider or narrower lays a message out once, too.
#[test]
fn a_message_that_fits_a_new_width_is_laid_out_once() {
    let html = "<body style='margin:0'><p>A message that wraps</p>\
                <a href='https://example.com'>A link</a></body>";
    for colors in [EmailAppearance::default(), adapted()] {
        let mut r = shown_at(html, colors, &[400]);
        let layouts = r.layout_count;
        r.render_cpu_if_needed(400, 400, 1.0).unwrap();
        assert_eq!(r.layout_count, layouts + 1);
        r.render_cpu_if_needed(520, 400, 1.0).unwrap();
        assert_eq!(r.layout_count, layouts + 2);
        assert!(view(&r) == view(&shown_at(html, colors, &[400])));
    }
}

#[test]
fn long_table_content_reflows_at_readable_zoom() {
    let identifier = "account.notification.delivery.preference.identifier".repeat(4);
    let mut html = String::from("<body style='margin:0'>");
    for index in 0..252 {
        html.push_str(&format!(
            "<h3><code>{identifier}.{index}</code></h3><table><tr><th>translation</th><th>last changed by</th></tr><tr><td>{identifier}</td><td>Contributor, 2026-09-20</td></tr></table>"
        ));
    }
    html.push_str("</body>");

    let mut r = renderer(&html);
    assert!(
        !r.prefers_software_rendering(),
        "large but ordinary structured mail should remain GPU eligible"
    );
    r.set_auto_fit(true);
    r.set_visible_region(0.0, 700.0);
    let frame = r
        .render_cpu_if_needed(560, 700, 1.0)
        .unwrap()
        .expect("large structured message should render");

    assert_eq!(
        r.zoom, 1.0,
        "ordinary structured text should reflow, not shrink"
    );
    assert!(
        r.layout_width <= 561.0,
        "layout overflowed: {}",
        r.layout_width
    );
    assert_eq!(frame.width, 560);
    assert!(
        frame.height > 10_000,
        "the complete issue body must remain reachable"
    );
}

#[test]
fn preformatted_plain_text_wraps_at_readable_zoom() {
    let paragraph = "Ben asked me to pass this along, it is the recipe from the book.".repeat(16);
    let url = format!("https://example.com/{}", "a".repeat(300));
    let text = format!("Hi Suzy,\n\n{paragraph}\n\n  1 cup flour\n\n{url}");
    for tag in ["pre", "listing", "xmp", "plaintext"] {
        let mut r = renderer(&format!(
            "<body style='margin:0'><{tag}>{text}</{tag}></body>"
        ));
        r.set_auto_fit(true);
        r.render_cpu_if_needed(600, 400, 1.0).unwrap();
        assert_eq!(r.zoom, 1.0, "<{tag}> text should wrap, not shrink");
        assert!(
            r.layout_width <= 601.0,
            "<{tag}> overflowed: {}",
            r.layout_width
        );
        assert!(r.notice.is_none(), "<{tag}> notice: {:?}", r.notice);
        if tag == "pre" {
            assert_eq!(r.plain_text(), text, "wrapping must not change copy");
        }
    }

    let mut r = renderer(&format!(
        "<body style='margin:0'><pre style='white-space:pre'>{paragraph}</pre></body>"
    ));
    r.set_auto_fit(true);
    r.render_cpu_if_needed(600, 400, 1.0).unwrap();
    assert!(r.zoom < 1.0, "authored white-space should still apply");
}

#[test]
fn workflow_status_table_keeps_header_and_job_columns_readable() {
    let html = r#"<body style="margin:0;font:14px Arial,sans-serif">
      <table width="450" style="border-collapse:collapse;width:450px;max-width:100%"><tr><td>
        <table style="border-collapse:collapse;width:100%;text-align:left">
          <tr>
            <th id="status" style="width:24px;padding:16px 0 16px 16px">Status</th>
            <th id="job" style="width:100%;padding:16px">Job</th>
            <th style="white-space:nowrap;padding:16px 16px 16px 0">Observations</th>
          </tr>
          <tr><td style="padding:16px 0 16px 16px">●</td>
            <td style="width:100%;padding:16px">Demo workflow / Compile and validate</td>
            <td style="white-space:nowrap;padding:16px 16px 16px 0">1</td></tr>
        </table>
      </td></tr></table>
    </body>"#;
    let mut r = renderer(html);
    r.render_cpu_if_needed(600, 400, 1.0).unwrap();
    let doc = &r.email.as_ref().unwrap().document;
    let status = doc
        .get_node(doc.get_element_by_id("status").unwrap())
        .unwrap();
    let job = doc.get_node(doc.get_element_by_id("job").unwrap()).unwrap();
    assert!(
        status.final_layout().size.width >= 53.0,
        "Status should fit as a word, width={}",
        status.final_layout().size.width
    );
    assert!(
        status.final_layout().size.height < 90.0,
        "Status should not form a vertical column, height={}",
        status.final_layout().size.height
    );
    assert!(
        job.absolute_position(0.0, 0.0).x
            >= status.absolute_position(0.0, 0.0).x + status.final_layout().size.width - 1.0
    );
}

#[test]
fn notification_table_keeps_name_and_heading_readable() {
    let html = r#"<body style="max-width:420px;margin:0 auto;font:16px Arial,sans-serif">
      <table id="email_table" align="center" style="border-collapse:collapse;max-width:420px;margin:0 auto"><tr><td>
        <table width="100%" style="border-collapse:collapse"><tr>
          <td width="16" style="display:block;width:16px">&nbsp;&nbsp;&nbsp;</td><td>
            <table width="100%" style="border-collapse:collapse"><tr>
              <td width="32"><img width="32" height="32" alt="Logo"></td>
              <td id="recipient" width="32" style="line-height:21px"><a>Example Recipient</a></td>
              <td width="32"><img width="32" height="32" alt="Avatar"></td>
            </tr></table>
          </td><td width="16" style="display:block;width:16px">&nbsp;&nbsp;&nbsp;</td>
        </tr><tr><td width="16" style="display:block;width:16px">&nbsp;</td><td>
          <table width="100%" style="border-collapse:collapse"><tr><td id="heading" align="center">
            <a style="font-size:24px;line-height:24px">You have <b>2 updates to review today</b></a>
          </td></tr></table>
        </td><td width="16" style="display:block;width:16px">&nbsp;</td></tr></table>
      </td></tr></table>
    </body>"#;
    let mut r = renderer(html);
    r.render_cpu_if_needed(600, 600, 1.0).unwrap();
    let doc = &r.email.as_ref().unwrap().document;
    let recipient = doc
        .get_node(doc.get_element_by_id("recipient").unwrap())
        .unwrap();
    let heading = doc
        .get_node(doc.get_element_by_id("heading").unwrap())
        .unwrap();
    assert!(
        recipient.final_layout().size.width >= 80.0,
        "recipient column should fit the name, width={}",
        recipient.final_layout().size.width
    );
    assert!(
        recipient.final_layout().size.height < 65.0,
        "recipient name should not form a vertical column, height={}",
        recipient.final_layout().size.height
    );
    assert!(
        heading.final_layout().size.width >= 250.0,
        "notification heading should have a useful line width, width={}",
        heading.final_layout().size.width
    );
}

#[test]
fn relative_resource_urls_do_not_fail_the_message() {
    // The reader has no base URL, so relative image and @import URLs cannot be
    // resolved. They are skipped like failed loads; the message still renders.
    let html = r#"<html><head><style>@import url(fonts/brand.css); p { color: #123456 }</style></head>
        <body><img src="images/logo.png" alt="Logo" width="120" height="40"><p>Order shipped</p></body></html>"#;
    let renderer = GpuEmailRenderer::default();
    for html in [
        html.to_owned(),
        flectar_mail_core::mime::sanitize_html(html),
    ] {
        let prepared = renderer.prepare_email_html(&html, false).unwrap();
        assert!(prepared.notice.is_none());
        assert!(prepared.plain_text().contains("Order shipped"));
    }
}

/// Where the left edge of an italic `text` is, a quarter of the way down what
/// it paints and a quarter of the way up, through the CPU renderer.
fn italic_left_edges(
    ctx: parley::FontContext,
    font: &str,
    text: &str,
    scale: f32,
) -> (usize, usize) {
    let mut prepared = prepare_email_html_with_font_ctx(
        &format!(
            "<body style='margin:0;background:#fff'><p style=\"margin:0 0 0 40px;font:italic 120px {font};color:#000\">{text}</p></body>"
        ),
        ctx,
    )
    .unwrap();
    let frame = render_prepared_cpu(&mut prepared, 240, 200, scale).unwrap();
    let pixels = frame.picture();
    let left_edges: Vec<usize> = pixels
        .as_slice()
        .chunks(pixels.width() as usize)
        .filter_map(|row| row.iter().position(|p| p.r < 80 && p.g < 80 && p.b < 80))
        .collect();
    assert!(
        left_edges.len() > 40,
        "{text} in {font} was not painted at {scale}x"
    );
    let quarter = left_edges.len() / 4;
    (
        left_edges[quarter],
        left_edges[left_edges.len() - 1 - quarter],
    )
}

#[test]
fn synthetic_italics_lean_forward_on_the_cpu_renderer() {
    // Noto Emoji has no italic face and no `ital` or `slnt` axis, so an italic
    // square gets the skew of a synthetic italic.
    use parley::fontique::Blob;
    for scale in [1.0, 2.0] {
        let mut ctx = create_email_font_ctx_with_system_fonts(false);
        ctx.collection.register_fonts(
            Blob::new(Arc::new(
                include_bytes!("../../resources/fonts/noto-emoji/NotoEmoji[wght].ttf").as_slice(),
            ) as _),
            None,
        );
        let (top, bottom) = italic_left_edges(ctx, "'Noto Emoji'", "\u{2b1b}", scale);
        assert!(
            top > bottom + 4,
            "the italic square leans backwards at {scale}x, its left edge is at {top} near the top and {bottom} near the bottom"
        );
    }
}

#[test]
fn slant_axis_italics_lean_forward() {
    // The bundled Google Sans Flex has no italic face and no `ital` axis, so
    // its italics come from its `slnt` axis.
    for scale in [1.0, 2.0] {
        let ctx = create_email_font_ctx_with_system_fonts(false);
        let (top, bottom) = italic_left_edges(ctx, "'Google Sans Flex'", "l", scale);
        assert!(
            top > bottom + 4,
            "the italic l doesn't lean forward at {scale}x, its left edge is at {top} near the top and {bottom} near the bottom"
        );
    }
}

#[test]
fn message_text_shares_only_the_system_fonts_of_the_ui() {
    use parley::fontique::{Blob, Collection, CollectionOptions, FontInfoOverride, GenericFamily};
    let names = |collection: &mut Collection| {
        let mut names: Vec<_> = collection.family_names().map(str::to_owned).collect();
        names.sort_unstable();
        names
    };
    // As Slint makes the UI's: its clones see each other's changes.
    let mut ui = Collection::new(CollectionOptions {
        shared: true,
        system_fonts: true,
    });
    let system = names(&mut ui);
    let info = FontInfoOverride {
        family_name: Some("Only in the UI"),
        ..FontInfoOverride::default()
    };
    let added = ui.register_fonts(
        Blob::new(Arc::new(crate::compose_editor::UI_FONT_DATA) as _),
        Some(info),
    )[0]
    .0;
    ui.set_generic_families(GenericFamily::Emoji, [added].into_iter());

    let mut message = ui.with_same_system_fonts();
    assert_eq!(names(&mut message), system);
    assert!(
        !message
            .generic_families(GenericFamily::Emoji)
            .any(|family| family == added)
    );
    message.set_generic_families(GenericFamily::Emoji, std::iter::empty());
    assert!(
        ui.generic_families(GenericFamily::Emoji)
            .any(|family| family == added)
    );
}

/// The names of the elements in a prepared message.
fn element_names(prepared: &PreparedEmail) -> Vec<String> {
    let mut names = Vec::new();
    prepared.document.visit(|_, node| {
        if let Some(element) = node.element_data() {
            names.push(element.name.local.to_string());
        }
    });
    names
}

#[test]
fn sanitized_stylesheets_stay_text_in_the_reader() {
    for html in [
        // A stylesheet with text that looks like the end of the head, in a
        // message without a <body>.
        "<style>p{}</head><svg width=\"4\" height=\"4\"><image href=\"/x.png\"/></svg></style><p>Hi</p>",
        // An attribute on <html> that names the XHTML namespace.
        "<html title=\"xmlns='http://www.w3.org/1999/xhtml'\"><head></head><body><style>p{}<svg width=\"4\" height=\"4\"><image href=\"/x.png\"/></svg></style><p>Hi</p></body></html>",
    ] {
        let clean = flectar_mail_core::mime::sanitize_html(html);
        let prepared = prepare_email_html(&clean).unwrap();
        let names = element_names(&prepared);
        assert!(
            !names.iter().any(|name| name == "svg" || name == "image"),
            "{clean}: {names:?}"
        );
        assert!(names.iter().any(|name| name == "p"), "{clean}: {names:?}");
    }
}

/// A solid square picture as a data URL, which loads without a network.
fn solid_png(color: [u8; 3]) -> String {
    use base64::Engine;
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(16, 16, image::Rgb(color))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png.into_inner())
    )
}

fn picture_loaded(r: &GpuEmailRenderer) -> bool {
    let email = r.email.as_ref().unwrap();
    let id = email.document.query_selector("img").unwrap().unwrap();
    email
        .document
        .get_node(id)
        .and_then(|node| node.element_data())
        .and_then(|element| element.raster_image_data())
        .is_some()
}

/// A renderer on `backend` whose message is a picture in `color` taller than
/// the first tile, once the picture has loaded.
fn picture_renderer(
    backend: &Rc<RefCell<PaintBackend>>,
    runtime: &tokio::runtime::Runtime,
    color: [u8; 3],
) -> GpuEmailRenderer {
    let mut r = GpuEmailRenderer::with_backend(Rc::clone(backend));
    r.configure_resources(runtime.handle().clone(), false)
        .unwrap();
    let html = format!(
        "<body style='margin:0'><img style='display:block;width:520px;height:600px' src='{}'></body>",
        solid_png(color)
    );
    let email = r.prepare_email_html(&html, false).unwrap();
    r.set_email(email);
    for _ in 0..200 {
        if picture_loaded(&r) {
            break;
        }
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
        r.poll_resources();
    }
    assert!(picture_loaded(&r), "the picture should load");
    r
}

fn middle_of_first_tile(r: &GpuEmailRenderer) -> [u8; 3] {
    let pixels = r.tiles[&0].image.to_rgb8().expect("tiles are RGB");
    let (width, height) = (pixels.width() as usize, pixels.height() as usize);
    let pixel = pixels.as_slice()[height / 2 * width + width / 2];
    [pixel.r, pixel.g, pixel.b]
}

fn long_message() -> String {
    format!(
        "<body style='margin:0'>{}</body>",
        "<p style='height:110px;margin:0'>Scrollable words</p>".repeat(100)
    )
}

fn sharing(backend: &Rc<RefCell<PaintBackend>>, html: &str) -> GpuEmailRenderer {
    let mut r = GpuEmailRenderer::with_backend(Rc::clone(backend));
    r.set_email(prepare_email_html(html).unwrap());
    r
}

#[test]
fn renderers_sharing_a_backend_keep_their_own_pictures() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let backend = Rc::default();
    let (red, blue) = ([200, 30, 40], [20, 60, 210]);
    let mut first = picture_renderer(&backend, &runtime, red);
    let mut second = picture_renderer(&backend, &runtime, blue);
    first.render_cpu_if_needed(520, 900, 1.0).unwrap().unwrap();
    second.render_cpu_if_needed(520, 900, 1.0).unwrap().unwrap();
    assert!(backend.borrow().cpu_painter.is_some());

    // The painter's image cache now holds both pictures.
    first.tiles.clear();
    first.region_dirty = true;
    first.render_cpu_if_needed(520, 900, 1.0).unwrap().unwrap();
    for (r, color) in [(&first, red), (&second, blue)] {
        let painted = middle_of_first_tile(r);
        assert!(
            painted.iter().zip(color).all(|(a, b)| a.abs_diff(b) <= 2),
            "painted {painted:?} instead of {color:?}"
        );
    }
}

#[cfg(feature = "gpu-renderer")]
#[test]
fn giving_up_the_gpu_through_one_renderer_repaints_the_others() {
    let backend = Rc::default();
    let mut first = sharing(&backend, BODY);
    let mut second = sharing(&backend, BODY);
    first.render_cpu_if_needed(520, 900, 1.0).unwrap().unwrap();
    second.render_cpu_if_needed(520, 900, 1.0).unwrap().unwrap();
    assert!(!second.needs_repaint());
    let (layouts, tiles) = (second.layout_count, second.tile_count);

    // Its tiles may be textures on the device that was given up.
    first.teardown_gpu();
    assert!(second.needs_repaint());
    second
        .render_cpu_if_needed(520, 900, 1.0)
        .unwrap()
        .expect("the message is painted again");
    assert_eq!(second.layout_count, layouts + 1);
    assert_eq!(second.tile_count, tiles + second.tiles.len() as u64);
    assert!(!second.needs_repaint());
}

#[test]
fn suspending_through_one_renderer_stops_every_renderer() {
    let backend = Rc::default();
    let mut first = sharing(&backend, &long_message());
    let mut second = sharing(&backend, &long_message());
    first.render_cpu_if_needed(520, 900, 1.0).unwrap().unwrap();
    second.render_cpu_if_needed(520, 900, 1.0).unwrap().unwrap();

    first.set_suspended(true);
    assert!(second.set_visible_region(4000.0, 900.0));
    assert!(!second.needs_repaint());
    assert!(
        second
            .render_cpu_if_needed(520, 900, 1.0)
            .unwrap()
            .is_none()
    );

    first.set_suspended(false);
    assert!(second.needs_repaint());
    second
        .render_cpu_if_needed(520, 900, 1.0)
        .unwrap()
        .expect("painting goes on once resumed");
}

#[test]
fn memory_pressure_through_one_renderer_stops_overscan_for_every_renderer() {
    let backend = Rc::default();
    let mut first = sharing(&backend, &long_message());
    let mut second = sharing(&backend, &long_message());
    assert!(!first.release_caches(Instant::now() + Duration::from_secs(600)));
    second.set_visible_region(2000.0, 900.0);
    second.render_cpu_if_needed(520, 900, 1.0).unwrap();
    // Tiles 7 to 11 show 2000-2900, with no overscan around them.
    assert!(second.tiles.keys().copied().eq(7..=11));
}

#[test]
fn an_offscreen_message_holds_no_tiles_until_it_is_in_view_again() {
    let mut r = renderer(&long_message());
    r.set_visible_region(0.0, 900.0);
    r.render_cpu_if_needed(520, 900, 1.0).unwrap();
    assert!(!r.tiles.is_empty());
    // A hundred 110px paragraphs and the surface's 12px pad under them,
    // shown at their own size.
    let height = r.displayed_height();
    assert_eq!(height, 11_012.0);

    r.set_offscreen();
    assert!(r.tiles.is_empty());
    assert!(r.needs_repaint());
    r.render_cpu_if_needed(520, 900, 1.0)
        .unwrap()
        .expect("in view, it is painted again");
    assert!(!r.tiles.is_empty());
    assert_eq!(r.displayed_height(), height);
}

/// Rows below `from` that show the red content of `body_with_red`.
fn red_rows_below(html: &str, from: usize) -> usize {
    let mut prepared = prepare_email_html(html).unwrap();
    let pixels = render_prepared_cpu(&mut prepared, 520, 900, 1.0)
        .unwrap()
        .picture();
    let width = pixels.width() as usize;
    pixels
        .as_slice()
        .chunks(width)
        .skip(from)
        .filter(|row| row.iter().any(|p| p.r > 200 && p.g < 50 && p.b < 50))
        .count()
}

/// A document whose html and body are one viewport tall and whose body sets
/// `overflow`, with red content three viewports tall in it.
fn body_with_red(root_style: &str, body_style: &str) -> String {
    format!(
        r#"<html style="{root_style}"><head><style>html, body {{ height: 100% !important; margin: 0 }}</style></head><body style="{body_style}"><div style="height:2700px;background:#ff0000">x</div></body></html>"#
    )
}

#[test]
fn issue_1490_body_overflow_goes_to_the_viewport() {
    // As in the newsletter: the body's `overflow` applies to the viewport,
    // so the body clips nothing and the whole message is painted.
    let painted = red_rows_below(&body_with_red("", "overflow-x:hidden"), 1000);
    assert!(
        painted >= 1600,
        "only {painted} red rows below the first screen"
    );
    let painted = red_rows_below(&body_with_red("", "overflow:hidden"), 1000);
    assert!(
        painted >= 1600,
        "only {painted} red rows below the first screen"
    );
}

#[test]
fn issue_1490_body_keeps_its_overflow_when_contained() {
    // A body with paint containment clips to its one viewport of height.
    assert_eq!(
        red_rows_below(&body_with_red("", "overflow:hidden;contain:paint"), 1000),
        0
    );
    // Any other containment on either of the two does the same.
    for (root, body) in [
        ("", "overflow:hidden;contain:layout"),
        ("", "overflow:hidden;contain:style"),
        ("contain:layout", "overflow:hidden"),
    ] {
        assert_eq!(
            red_rows_below(&body_with_red(root, body), 1000),
            0,
            "{root} {body}"
        );
    }
}

#[test]
fn issue_1490_a_body_that_clips_nothing_reads_like_one_without_overflow() {
    // Boxes outside the body on every side, some of them absolute and fixed,
    // and a box that cuts its own content off.
    let shown = |direction: &str, overflow: &str, scale: f32| {
        let mut r = renderer(&format!(
            r#"<html dir="{direction}"><head><style>html, body {{ height: 100%; margin: 0 }}</style></head>
            <body style="background:#eef;{overflow}">
            <div style="position:absolute;top:-20px;left:-30px;width:60px;height:60px;background:#080"></div>
            <div style="position:fixed;top:40px;left:200px;width:60px;height:60px;background:#00f"></div>
            <div style="height:300px;overflow:hidden"><div style="height:2000px;background:#f00">x</div></div>
            <div style="height:1200px">x</div>
            <a href="https://example.com/below">Below the first screen</a>
            <div style="position:absolute;top:1700px;left:100px;width:900px;height:50px;background:#808">x</div>
            <div style="position:absolute;top:1900px;left:10px;width:50px;height:50px;z-index:-1;background:#088">x</div>
            </body></html>"#
        ));
        r.set_auto_fit(true);
        r.set_visible_region(0.0, 2100.0);
        r.render_cpu_if_needed(520, 700, scale).unwrap();
        r
    };
    for direction in ["ltr", "rtl"] {
        for scale in [1.0, 2.0] {
            let plain = shown(direction, "", scale);
            for overflow in ["hidden", "clip", "auto", "scroll"] {
                let r = shown(direction, &format!("overflow:{overflow}"), scale);
                assert!(
                    view(&r) == view(&plain),
                    "{direction} {overflow} at {scale} reads differently"
                );
                let link = &r.email.as_ref().unwrap().links[0];
                assert_eq!(link.url, "https://example.com/below");
                let (x, y) = (link.x + link.width / 2.0, link.y + link.height / 2.0);
                let hit = r.link_at(x * 520.0, y * 520.0);
                assert_eq!(hit.as_deref(), Some("https://example.com/below"));
            }
        }
    }
}

#[test]
fn a_root_with_overflow_does_not_leave_the_body_cut_off() {
    // The body would scroll by itself, which nothing in the reader does.
    for overflow in ["overflow-x:hidden", "overflow:auto", "overflow:hidden"] {
        let painted = red_rows_below(&body_with_red(overflow, overflow), 1000);
        assert!(painted >= 1600, "{overflow}: only {painted} red rows");
    }
}

#[test]
fn tall_infographic_images_keep_readable_width_and_paint_seamlessly() {
    for format in [image::ImageFormat::Png, image::ImageFormat::Jpeg] {
        let provider = Arc::new(DeferredImages::default());
        let html = "<body style='margin:0;background:#fff'>\
                    <img id='tall' src='https://cdn.example/infographic' \
                    style='display:block'></body>";
        let mut r = GpuEmailRenderer::default();
        r.set_email(prepare_email_html_with_provider(html, Some(provider.clone())).unwrap());

        // Over the 4.19 MP that are kept, so it is made smaller, and kept in
        // strips of 1022 rows and one of each neighbour.
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(600, 9000, image::Rgb([15, 30, 210]))
            .write_to(&mut bytes, format)
            .unwrap();
        provider.deliver("infographic", bytes.into_inner());
        // Its place first, and then the picture.
        r.render_cpu_if_needed(557, 700, 1.0).unwrap().unwrap();
        r.render_cpu_if_needed(557, 700, 1.0).unwrap().unwrap();

        let (pixel_w, pixel_h, seam_row, layout_size) = {
            let doc = &r.email.as_ref().unwrap().document;
            let node = doc
                .get_node(doc.get_element_by_id("tall").unwrap())
                .unwrap();
            let decoded = node.element_data().unwrap().raster_image_data().unwrap();
            assert_eq!((decoded.width, decoded.height), (600, 9000));
            assert!(
                decoded.pixel_width >= 300,
                "{format:?}: narrow pixel_width {}",
                decoded.pixel_width
            );
            assert_eq!(
                decoded.strips.len(),
                decoded.pixel_height.div_ceil(1022) as usize
            );
            assert!(decoded.strips.iter().all(|s| s.height <= 1024));
            (
                decoded.pixel_width,
                decoded.pixel_height,
                decoded.strips[1].y,
                node.final_layout().size,
            )
        };
        assert_eq!(layout_size.width, 557.0);
        let expected_h = 557.0 * 15.0;
        assert!((layout_size.height - expected_h).abs() <= 2.0);
        assert!(u64::from(pixel_w) * u64::from(pixel_h) <= 2048 * 2048);

        // Where the first two strips meet, at a scale that isn't whole, nothing
        // of the white behind them shows.
        let seam_y = (seam_row as f32 / pixel_h as f32) * layout_size.height;
        r.set_visible_region(seam_y - 120.0, 240.0);
        r.render_cpu_if_needed(557, 700, 1.0).unwrap();

        let start_row = (seam_y - 24.0).floor() as i32;
        let end_row = (seam_y + 24.0).ceil() as i32;
        let mut checked = 0;
        for tile in r.tiles.values() {
            let tile_top = (tile.y * r.layout_width).round() as i32;
            let rgba = tile.image.to_rgba8().unwrap();
            let (tw, th) = (rgba.width() as i32, rgba.height() as i32);
            for doc_y in start_row.max(tile_top)..end_row.min(tile_top + th) {
                let local_y = (doc_y - tile_top) as usize;
                let pixel = rgba.as_slice()[local_y * (tw as usize) + 200];
                assert!(
                    pixel.b > 170 && pixel.r < 30 && pixel.g < 45,
                    "{format:?}: seam bleed at y={doc_y} (seam={seam_y}): {pixel:?}"
                );
                checked += 1;
            }
        }
        assert!(
            checked >= 40,
            "{format:?}: seam rows not covered ({checked})"
        );
    }
}

/// Email nests tables with one large cell each (patches/blitz, 0062).
#[test]
fn tables_keep_no_spare_room() {
    use blitz_dom::node::SpecialElementData;

    let card = "<table><tr><td>One</td></tr></table>";
    let grid = "<tr><td>1</td><td>2</td><td>3</td></tr>".repeat(5);
    let r = renderer(&format!(
        "<table><tr><td>{card}{card}</td></tr></table><table>{grid}</table>"
    ));
    let mut sizes = Vec::new();
    r.email.as_ref().unwrap().document.visit(|_, node| {
        let data = node.element_data().map(|element| &element.special_data);
        if let Some(SpecialElementData::TableRoot(table)) = data {
            assert_eq!(table.cells.capacity(), table.cells.len());
            assert_eq!(table.rows.capacity(), table.rows.len());
            assert_eq!(table.columns.capacity(), table.columns.len());
            sizes.push((table.rows.len(), table.cells.len()));
        }
    });
    assert_eq!(sizes, [(1, 1), (1, 1), (1, 1), (5, 15)]);
}

#[cfg(feature = "gpu-renderer")]
fn painted<R: anyrender::ImageRenderer>(
    email: &mut PreparedEmail,
    width: u32,
    height: u32,
    scale: f32,
) -> Vec<u8> {
    let scale = f64::from(scale);
    let document = &mut email.document;
    render_to_buffer::<R, _>(
        |scene| paint_scene(scene, document, scale, width, height, 0, 0),
        width,
        height,
    )
}

#[cfg(feature = "gpu-renderer")]
#[test]
#[ignore = "requires a working WGPU adapter"]
fn a_tall_translucent_image_looks_the_same_on_the_gpu() {
    // Rows that differ, so one painted twice, left out or moved would show.
    let image = image::RgbaImage::from_fn(60, 3000, |x, y| {
        let wave = (y / 8 % 32) as u8;
        image::Rgba([x as u8 * 2, wave * 6, 200 - wave * 5, 128])
    });
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    for scale in [1.0_f32, 1.25, 1.5] {
        let provider = Arc::new(DeferredImages::default());
        let html = "<body style='margin:0;background:#fff'>\
                    <img src='https://cdn.example/tall' style='display:block;width:59px'></body>";
        let mut prepared = prepare_email_html_with_provider(html, Some(provider.clone())).unwrap();
        provider.deliver("tall", bytes.get_ref().clone());
        let (width, height) = ((60.0 * scale) as u32, (1300.0 * scale) as u32);
        prepared.document.set_viewport(Viewport::new(
            width,
            height,
            scale,
            prepared.appearance.colors.scheme(),
        ));
        prepared.appearance.resolve(&mut prepared.document);
        prepared.document.decode_shown_images();
        prepared.appearance.resolve(&mut prepared.document);
        // The part with the first edge between two strips.
        prepared
            .document
            .set_viewport_scroll(blitz_dom::Point { x: 0.0, y: 400.0 });
        let on_gpu =
            painted::<anyrender_vello::VelloImageRenderer>(&mut prepared, width, height, scale);
        let on_cpu = painted::<VelloCpuImageRenderer>(&mut prepared, width, height, scale);
        let row_bytes = width as usize * 4;
        for (y, (gpu, cpu)) in on_gpu
            .chunks(row_bytes)
            .zip(on_cpu.chunks(row_bytes))
            .enumerate()
        {
            let most = gpu.iter().zip(cpu).map(|(a, b)| a.abs_diff(*b)).max();
            assert!(most <= Some(3), "row {y} at {scale}: {most:?} apart");
        }
    }
}

#[test]
fn a_tall_css_image_shows_all_of_it() {
    let html = "<style>#logo{width:300px;height:4500px;content:url(https://example.com/logo.png)}</style><body style='margin:0'><div id='logo'>Brand</div></body>";
    let (mut r, images) = deferred(html, 520, 1.0);
    images.deliver("logo.png", png(600, 9000));
    let mut seen = std::collections::BTreeSet::new();
    for top in (0..4500).step_by(400) {
        r.set_visible_region(top as f32, 400.0);
        r.render_cpu_if_needed(520, 400, 1.0).unwrap();
        for tile in r.tiles.values() {
            let tile_top = (tile.y * r.layout_width).round() as usize;
            let rgba = tile.image.to_rgba8().unwrap();
            let rows = rgba.as_slice().chunks_exact(rgba.width() as usize);
            for (y, row) in rows.enumerate().take_while(|(y, _)| tile_top + y < 4500) {
                let pixel = row[150];
                assert!(
                    pixel.r < 10 && pixel.g > 150 && pixel.b < 10,
                    "row {}: {pixel:?}",
                    tile_top + y
                );
                seen.insert(tile_top + y);
            }
        }
    }
    assert_eq!(seen.len(), 4500);
    assert_eq!(size_of(&r, "logo"), (300.0, 4500.0));
}

#[test]
fn links_and_marks_lie_where_the_text_is_painted_at_fractional_scales() {
    // Boxes end on device pixels, which at these scales are between the CSS
    // pixels a link's area and the marks of a selection are given in.
    const HTML: &str = "<body style='margin:0;background:#fff;color:#fff'>\
        <div style='margin:9px;border:1px solid #999;padding:7.3px'>\
        <div style='border:1px solid #999;padding:3px'>\
        <a href='https://example.com' style='display:block;width:120.4px;height:31.2px;\
        background:#00f;color:#00f;border:1px solid #0f0;text-decoration:none'>harbor</a>\
        </div></div></body>";
    for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
        for zoom in [1.0_f32, 0.77, 1.1] {
            let mut r = renderer(HTML);
            r.set_overlay_selection(true);
            r.set_zoom(zoom);
            r.render_cpu_if_needed(520, 400, scale).unwrap();
            // The link with its border, and what is inside the border.
            let mut painted = [None::<(usize, usize, usize, usize)>; 2];
            for tile in r.tiles.values() {
                let rgba = tile.image.to_rgba8().unwrap();
                let top = (tile.y * r.layout_width * scale).round() as usize;
                for (y, row) in rgba
                    .as_slice()
                    .chunks_exact(rgba.width() as usize)
                    .enumerate()
                {
                    for (x, pixel) in row.iter().enumerate() {
                        let inside = pixel.b > 200 && pixel.r < 60;
                        let border = pixel.g > 200 && pixel.r < 60;
                        let y = top + y;
                        for (area, found) in painted.iter_mut().zip([inside || border, inside]) {
                            if found {
                                let p = area.unwrap_or((x, y, 0, 0));
                                *area =
                                    Some((p.0.min(x), p.1.min(y), p.2.max(x + 1), p.3.max(y + 1)));
                            }
                        }
                    }
                }
            }
            let [outer, inner] = painted.map(Option::unwrap);
            let link = r.email.as_ref().unwrap().links[0].clone();
            let device = r.layout_width * scale;
            for (edge, pixel) in [
                (link.x, outer.0),
                (link.y, outer.1),
                (link.x + link.width, outer.2),
                (link.y + link.height, outer.3),
            ] {
                assert!(
                    (edge * device - pixel as f32).abs() < 0.6,
                    "{edge} is {} and {pixel} is painted, {scale} {zoom}",
                    edge * device
                );
            }
            assert_eq!(r.find("harbor", 0).1, 1);
            let rects = r.selection_rects();
            assert_eq!(rects.len(), 1);
            let (left, top) = (rects[0].x * scale, rects[0].y * scale);
            assert!(
                (left - inner.0 as f32).abs() < 0.6 && (top - inner.1 as f32).abs() < 0.6,
                "marked at {left}, {top}, painted in {inner:?}, {scale} {zoom}"
            );
        }
    }
}

#[test]
fn a_message_fitted_to_the_reader_keeps_its_thin_borders() {
    // A message wider than the reader is laid out at 100% and zoomed out after
    // that. Each card is filled up to its border.
    let cards: String = (0..24)
        .map(|n| {
            format!(
                "<div style='margin:0 0 7px {}px;width:90px;height:21px;border:1px solid #00f'>\
                 <div style='height:21px;background:#ff0'></div></div>",
                10 + n * 5
            )
        })
        .collect();
    let html = format!(
        "<body style='margin:0;background:#fff'><div style='width:700px'>{cards}</div></body>"
    );
    for (width, scale) in [(520.0, 1.0_f32), (540.0, 1.0), (520.0, 2.0)] {
        let mut r = renderer(&html);
        r.set_auto_fit(true);
        r.set_visible_region(0.0, 1000.0);
        r.render_cpu(width, 900.0, scale, PaintExtent::Everything)
            .unwrap();
        assert!((r.zoom - width / 700.0).abs() < 0.01, "{}", r.zoom);
        let mut rows = std::collections::BTreeMap::new();
        for tile in r.tiles.values() {
            let rgba = tile.image.to_rgba8().unwrap();
            let top = (tile.y * r.layout_width * scale).round() as usize;
            for (y, row) in rgba
                .as_slice()
                .chunks_exact(rgba.width() as usize)
                .enumerate()
            {
                rows.insert(
                    top + y,
                    row.iter()
                        .map(|pixel| match (pixel.r > 128, pixel.b > 128) {
                            (true, true) => ' ',
                            (false, true) => '|',
                            _ => 'x',
                        })
                        .collect::<Vec<_>>(),
                );
            }
        }
        for n in 0..24 {
            let at = |css: f32| (css * r.zoom * scale) as usize;
            let (x, y) = (at((10 + n * 5) as f32 + 46.0), at(n as f32 * 30.0 + 11.5));
            let across: String = rows[&y].iter().collect();
            let down: String = (y - at(15.0).min(y)..y + at(15.0))
                .filter_map(|y| rows.get(&y))
                .map(|row| row[x])
                .collect();
            for line in [across, down] {
                let card = line.trim();
                assert!(
                    card.starts_with('|') && card.ends_with('|') && card.contains('x'),
                    "card {n} at {scale}, {}: {card}",
                    r.zoom
                );
            }
        }
    }
}

#[test]
fn percent_padding_in_a_cell_lays_out_alike_from_any_width() {
    const NESTED: &str = "<body><table width='600'><tr><td width='30%'>One <b>two</b> three</td><td><table><tr><td style='padding:5%'>Four five six seven eight nine ten</td></tr></table></td></tr></table></body>";
    const WHOLE: &str = "<body><table width='100%'><tr><td style='padding:5%'>Four five six seven eight nine ten</td><td>Side</td></tr></table></body>";
    fn boxes(r: &mut GpuEmailRenderer, width: u32) -> Vec<String> {
        r.render_cpu_if_needed(width, 900, 1.0).unwrap();
        let document = &r.email.as_ref().unwrap().document;
        let nodes = document.query_selector_all("table, td").unwrap();
        nodes
            .iter()
            .map(|&id| {
                let node = document.get_node(id).unwrap();
                let layout = node.final_layout();
                let name = &node.element_data().unwrap().name.local;
                format!("{name} {:?} {:?}", layout.location, layout.size)
            })
            .collect()
    }
    // A table as wide as its content doesn't count such padding, as in browsers.
    let width = |html: &str| {
        let mut r = renderer(html);
        boxes(&mut r, 520);
        let document = &r.email.as_ref().unwrap().document;
        let cell = document.query_selector("table table td").unwrap().unwrap();
        document.get_node(cell).unwrap().final_layout().size.width
    };
    assert_eq!(
        width(NESTED),
        width(&NESTED.replace("padding:5%", "padding:0"))
    );
    for html in [NESTED, WHOLE] {
        for width in [520, 700] {
            let opened = boxes(&mut renderer(html), width);
            assert!(opened.len() > 2);
            for other in [520, 700, width - 1, width + 1] {
                let mut kept = renderer(html);
                boxes(&mut kept, other);
                assert_eq!(
                    boxes(&mut kept, width),
                    opened,
                    "{other} to {width}: {html}"
                );
            }
        }
    }
}

#[test]
fn a_measured_table_keeps_its_cells_in_their_places() {
    const TEXT: &str = "Four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty";
    // A line measures the block in it, and the table around measures the line.
    let block = format!(
        "<div style='display:inline-block;max-width:300px'><table width='100%'><tr><td><p>{TEXT}</p></td></tr></table></div>"
    );
    let inside = format!("<table width='100%'><tr><td>{block}</td></tr></table>");
    let twice =
        format!("<table width='100%'><tr><td style='padding:10px'>{inside}</td></tr></table>");
    let boxes = |r: &mut GpuEmailRenderer, width: u32| -> Vec<String> {
        r.render_cpu_if_needed(width, 900, 1.0).unwrap();
        assert_eq!(
            r.layout_width, width as f32,
            "nothing is wider than the reader"
        );
        let document = &r.email.as_ref().unwrap().document;
        let nodes = document.query_selector_all("div, table, td, p").unwrap();
        nodes
            .iter()
            .map(|&id| {
                let layout = document.get_node(id).unwrap().final_layout();
                format!("{:?} {:?}", layout.location, layout.size)
            })
            .collect()
    };
    for html in [&block, &inside, &twice] {
        let html = format!("<body>{html}</body>");
        for width in [520, 700] {
            let opened = boxes(&mut renderer(&html), width);
            for other in [520, 700, width - 1, width + 1] {
                let mut kept = renderer(&html);
                boxes(&mut kept, other);
                assert_eq!(
                    boxes(&mut kept, width),
                    opened,
                    "{other} to {width}: {html}"
                );
            }
        }
    }
}
