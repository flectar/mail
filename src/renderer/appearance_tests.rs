use super::*;
use blitz_dom::util::{Color, ToColorColor};

fn dark() -> EmailAppearance {
    EmailAppearance {
        original: false,
        dark: true,
        background: Color::from_rgb8(24, 25, 26),
        foreground: Color::from_rgb8(243, 243, 242),
        link: Color::from_rgb8(92, 163, 255),
    }
}

fn prepared(html: &str, appearance: EmailAppearance) -> PreparedEmail {
    prepare_email_html_at(
        &ScannedHtml::new(html),
        None,
        initial_layout_size(),
        appearance,
    )
    .unwrap()
}

fn colors(email: &PreparedEmail, selector: &str) -> (Color, Color) {
    let id = email.document.query_selector(selector).unwrap().unwrap();
    let style = email
        .document
        .get_node(id)
        .unwrap()
        .primary_styles()
        .unwrap();
    let foreground = style.clone_color();
    (
        foreground.as_color_color(),
        style
            .get_background()
            .background_color
            .resolve_to_absolute(&foreground)
            .as_color_color(),
    )
}

fn contrast(a: Color, b: Color) -> f32 {
    let (a, b) = (
        a.split().0.relative_luminance(),
        b.split().0.relative_luminance(),
    );
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn assert_color(actual: Color, expected: Color) {
    for (actual, expected) in actual.components.into_iter().zip(expected.components) {
        assert!(
            (actual - expected).abs() < 0.00001,
            "color changed: {actual}, {expected}"
        );
    }
}

fn pixels(email: &mut PreparedEmail) -> slint::SharedPixelBuffer<slint::Rgba8Pixel> {
    render_prepared_cpu(email, 520, 900, 1.0).unwrap().picture()
}

#[test]
fn dark_html_covers_legacy_tables_inline_important_buttons_and_gradients() {
    let mut email = prepared(
        r##"<body bgcolor="#ffffff" style="margin:0;color:#000 !important">
      <table><tr bgcolor="#f5f5f5"><td id="cell" bgcolor="#fff" style="color:#303348 !important">Readable prose</td></tr></table>
      <a id="cta" href="https://example.com" style="background:#4b5fff;color:#fff !important;padding:12px">Open</a>
      <div id="gradient" style="background:linear-gradient(90deg,#fff,#ffeeaa);color:#111">Gradient text</div>
      <p id="hidden" style="color:transparent">Hidden text</p>
      <p id="preheader" style="background:#fff;color:#fff">Hidden preview padding <span id="nested-preheader">including nested text</span></p>
      <p id="current" style="background:linear-gradient(currentColor,currentColor);color:white">Gradient</p>
    </body>"##,
        dark(),
    );
    let (fg, bg) = colors(&email, "#cell");
    assert!(bg.split().0.relative_luminance() < 0.05);
    assert!(
        contrast(fg, bg) >= 4.5,
        "text lost contrast: {fg:?}, {bg:?}"
    );
    let (fg, bg) = colors(&email, "#cta");
    assert!(contrast(fg, bg) >= 4.5);
    assert_color(bg, Color::from_rgb8(75, 95, 255));
    assert_eq!(colors(&email, "#hidden").0.components[3], 0.0);
    let (fg, bg) = colors(&email, "#preheader");
    assert_color(fg, bg);
    assert_color(colors(&email, "#nested-preheader").0, bg);
    let current = email.document.query_selector("#current").unwrap().unwrap();
    let current_css = {
        let styles = email
            .document
            .get_node(current)
            .unwrap()
            .primary_styles()
            .unwrap();
        style_traits::ToCss::to_css_string(&styles.get_background().background_image.0[0])
    };
    assert!(
        !current_css.contains("currentcolor"),
        "gradient must retain its resolved color: {current_css}"
    );
    let gradient = email.document.query_selector("#gradient").unwrap().unwrap();
    let css = {
        let styles = email
            .document
            .get_node(gradient)
            .unwrap()
            .primary_styles()
            .unwrap();
        style_traits::ToCss::to_css_string(&styles.get_background().background_image.0[0])
    };
    assert!(
        !css.contains("rgb(255, 255, 255)"),
        "gradient stayed white: {css}"
    );
    let frame = pixels(&mut email);
    assert!(
        frame
            .as_slice()
            .iter()
            .any(|p| p.r > 200 && p.g > 200 && p.b > 200),
        "light text should be painted"
    );
    assert!(
        frame
            .as_slice()
            .iter()
            .filter(|p| p.r < 70 && p.g < 70 && p.b < 70)
            .count()
            > frame.as_slice().len() / 2
    );
}

fn hex(value: u32) -> Color {
    let [r, g, b] = rgb(value);
    Color::from_rgb8(r, g, b)
}

fn theme(dark: bool, background: u32, foreground: u32) -> EmailAppearance {
    EmailAppearance {
        original: false,
        dark,
        background: hex(background),
        foreground: hex(foreground),
        ..EmailAppearance::default()
    }
}

fn text(email: &PreparedEmail, selector: &str) -> [u8; 3] {
    let [r, g, b, _] = colors(email, selector).0.to_rgba8().to_u8_array();
    [r, g, b]
}

fn rgb(value: u32) -> [u8; 3] {
    let [_, r, g, b] = value.to_be_bytes();
    [r, g, b]
}

/// `text` with a fifth of `surface` in it, as softer text shows.
fn softer(text: u32, surface: Color) -> [u8; 3] {
    let [r, g, b, _] = hex(text).lerp_rect(surface, 0.2).to_rgba8().to_u8_array();
    [r, g, b]
}

const DEMO: &str = include_str!("../../resources/screenshots/demo-email.html");

#[test]
fn a_theme_with_a_blue_background_keeps_its_text_color_on_gradients() {
    // Omarchy's Retro 82.
    let (background, foreground) = (0x05182e, 0xf6dcac);
    let cream = rgb(foreground);
    let email = prepared(DEMO, theme(true, background, foreground));
    assert_eq!(text(&email, "h1"), cream, "the heading on the gradient");
    assert_eq!(text(&email, "h1 + p"), cream, "the line under it");

    let email = prepared(
        r##"<body style="background:#fff">
          <div style="background:linear-gradient(#fff,#ffedcc)">
            <p id="soft" style="color:#7c7c7c">Softer text</p>
            <p id="readable" style="color:#aaa">Text that reads as it is</p>
          </div>
          <p id="panel" style="background:#f8fafc;color:#344054">A tinted panel</p>
        </body>"##,
        theme(true, background, foreground),
    );
    assert_eq!(text(&email, "#panel"), cream, "the panel");
    let soft = softer(foreground, hex(background));
    assert_eq!(text(&email, "#soft"), soft, "softer text");
    assert_eq!(text(&email, "#readable"), soft, "text of a light gray");
}

#[test]
fn other_themes_keep_their_text_color_on_gradients() {
    let html = r##"<body style="background:#fff">
      <div style="background:linear-gradient(#fff,#ffedcc)">
        <p id="black" style="color:#000">Text</p>
        <p id="soft" style="color:#aaa">Softer text</p>
      </div>
    </body>"##;
    for (name, background, foreground) in [
        ("default", 0x18191a, 0xf3f3f2),
        ("teal", 0x122026, 0xe5f0f2),
        ("green", 0x182019, 0xe9f0e6),
        ("purple", 0x201722, 0xf1e8f3),
        ("catppuccin", 0x1e1e2e, 0xcdd6f4),
        ("ethereal", 0x060b1e, 0xffcead),
        ("everforest", 0x2d353b, 0xd3c6aa),
        ("gruvbox", 0x282828, 0xd4be98),
        ("lumon", 0x16242d, 0xf2fcff),
        ("nord", 0x2e3440, 0xd8dee9),
        ("tokyo-night", 0x1a1b26, 0xc0caf5),
        ("vantablack", 0x000000, 0xffffff),
    ] {
        let email = prepared(html, theme(true, background, foreground));
        assert_eq!(text(&email, "#black"), rgb(foreground), "{name}");
        assert_eq!(
            text(&email, "#soft"),
            softer(foreground, hex(background)),
            "softer text in {name}"
        );
    }
    // A light theme leaves the gradient and the sender's dark text alone.
    for (background, foreground) in [(0xffffff, 0x202120), (0xfaf4ed, 0x575279)] {
        let email = prepared(html, theme(false, background, foreground));
        assert_eq!(text(&email, "#black"), [0; 3]);
    }
}

#[test]
fn text_takes_the_color_of_the_theme_only_where_its_own_cannot_stay() {
    let html = r##"<body style="background:#fff">
      <p id="label" style="background:#4b5fff;color:#fff">A white label</p>
      <p id="orange" style="background:#f6821f;color:#000">Black on orange</p>
      <p id="blue" style="background:#4b5fff;color:#000">Black on blue</p>
      <h1 id="title" style="background:#4b5fff;color:#000;font-size:24px">Large</h1>
      <p id="header" style="background:#111;color:#fff">White on black</p>
      <p id="gray" style="color:#9a9a9a">A soft gray</p>
      <h1 id="heading" style="background:#4b8bff;color:#fff;font-size:32px">Large</h1>
      <h1 id="navy" style="color:#1a2b6c;font-size:32px">Large</h1>
      <p id="small" style="background:#4b8bff;color:#fff;font-size:16px">Small</p>
      <p id="faint" style="background:#f5f5f5;color:#fff">Hardly seen</p>
    </body>"##;
    let (background, foreground) = (0x05182e, 0xf6dcac);
    let cream = rgb(foreground);
    let email = prepared(html, theme(true, background, foreground));
    assert_eq!(text(&email, "#label"), [255; 3], "a label that reads stays");
    assert_eq!(text(&email, "#orange"), cream, "black on orange");
    // Black on this blue has 4.4:1, enough for large text only.
    assert_eq!(text(&email, "#title"), [0; 3], "large text");
    // Navy has to change here, and gets as light as ordinary text.
    let navy = contrast(colors(&email, "#navy").0, hex(background));
    assert!((4.5..4.7).contains(&navy), "a navy heading: {navy}");
    let (shown, surface) = colors(&email, "#blue");
    assert!(contrast(shown, surface) >= 4.5);
    let [r, g, b] = text(&email, "#blue");
    assert!(r > g && g > b, "no lighter cream: {r}, {g}, {b}");

    let email = prepared(html, theme(false, 0xffffff, 0x202120));
    assert_eq!(
        text(&email, "#header"),
        rgb(0x202120),
        "white text whose background is light now"
    );
    // White on this blue has 3.3:1, enough for large text only.
    assert_eq!(text(&email, "#heading"), [255; 3], "a large white heading");
    let (shown, surface) = colors(&email, "#small");
    assert_ne!(text(&email, "#small"), [255; 3], "the same in small");
    assert!(contrast(shown, surface) >= 4.5);
    let (shown, _) = colors(&email, "#gray");
    let [r, g, b] = text(&email, "#gray");
    assert!(r == g && g == b, "a soft gray stays gray");
    assert!((4.5..4.7).contains(&contrast(shown, Color::WHITE)));
    let (shown, surface) = colors(&email, "#faint");
    assert!((4.5..4.7).contains(&contrast(shown, surface)), "faint text");
}

#[test]
fn every_element_shows_its_color_and_few_need_a_rule_for_it() {
    let light = EmailAppearance {
        dark: false,
        background: Color::from_rgb8(255, 248, 224),
        foreground: Color::from_rgb8(48, 40, 24),
        ..dark()
    };
    let has_rule = |email: &PreparedEmail, id| {
        let element = email.document.get_node(id).unwrap().element_data().unwrap();
        element
            .attrs
            .iter()
            .any(|attr| attr.name.local.starts_with("data-flectar-appearance-"))
    };
    let short = r##"<body style="background:#fff">
      <p>Inherited <b>all the way</b></p>
      <div style="color:#111"><span id="own-style" style="letter-spacing:1px">Its own text style, the color of its parent</span></div>
      <div style="background:#1a4fd0;color:#fff"><i>White on a color</i><i style="color:#000">Black on it</i></div>
      <div style="color:#c22"><u>Red</u><u style="color:#c22;letter-spacing:1px">Red again</u></div>
    </body>"##;
    for html in [
        short,
        include_str!("../../resources/test-emails/revolut-precision.html"),
        include_str!("../../resources/test-emails/mailersend-precision.html"),
    ] {
        for appearance in [dark(), light] {
            let mut email = prepared(html, appearance);
            let expected = email.appearance.text_colors(&mut email.document);
            email.appearance.resolve(&mut email.document);
            for (id, color) in expected {
                let node = email.document.get_node(id).unwrap();
                let shown = node.primary_styles().unwrap().clone_color();
                // A rule holds its color in 8 bits.
                assert_eq!(shown.as_color_color().to_rgba8(), color.to_rgba8());
            }
        }
    }
    let email = prepared(short, dark());
    for (selector, needed) in [
        ("html", true),
        ("p", false),
        ("b", false),
        ("#own-style", true),
    ] {
        let id = email.document.query_selector(selector).unwrap().unwrap();
        assert_eq!(has_rule(&email, id), needed, "{selector}");
    }
}

#[test]
fn dark_css_is_honored_and_original_colors_restore_exact_pixels() {
    let html = r#"<style>
      body { background:#fff; color:#111; }
      @media (prefers-color-scheme: dark) { body { background:#18252e; color:#dbeeff; } }
    </style><body style="margin:0"><p>Sender's native dark design</p><p><a href="https://example.com">A link</a></p></body>"#;
    let mut baseline = prepared(html, EmailAppearance::default());
    let original_pixels = pixels(&mut baseline);
    let mut renderer = GpuEmailRenderer::default();
    renderer.set_email(prepared(html, EmailAppearance::default()));
    let document_id = renderer.email.as_ref().unwrap().document.id();
    renderer.select_all();
    let selection = renderer.selected_text();
    assert!(
        selection
            .as_deref()
            .unwrap_or_default()
            .contains("Sender's native dark design")
    );
    assert_eq!(baseline.links.len(), 1);
    renderer.set_appearance(dark());
    renderer.render_cpu_if_needed(520, 900, 1.0).unwrap();
    assert_color(
        colors(renderer.email.as_ref().unwrap(), "body").1,
        Color::from_rgb8(24, 37, 46),
    );
    assert_eq!(renderer.selected_text(), selection);
    assert_eq!(renderer.email.as_ref().unwrap().document.id(), document_id);
    renderer.set_appearance(EmailAppearance::default());
    renderer.render_cpu_if_needed(520, 900, 1.0).unwrap();
    assert_eq!(renderer.selected_text(), selection);
    // Pixel equality excludes the selection highlight by clearing it on both.
    renderer
        .email
        .as_mut()
        .unwrap()
        .document
        .clear_text_selection();
    let restored = pixels(renderer.email.as_mut().unwrap());
    assert_eq!(original_pixels.as_bytes(), restored.as_bytes());
    assert_eq!(
        renderer.email.as_ref().unwrap().links.len(),
        baseline.links.len()
    );
}

#[test]
fn image_pixels_and_text_over_background_images_keep_authored_colors() {
    let mut image = image::RgbaImage::from_pixel(32, 32, image::Rgba([255, 112, 32, 255]));
    image.put_pixel(0, 0, image::Rgba([16, 255, 160, 255]));
    let mut data = std::io::Cursor::new(Vec::new());
    image.write_to(&mut data, image::ImageFormat::Png).unwrap();
    use base64::Engine;
    let url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(data.into_inner())
    );
    let html = format!(
        r#"<body style="margin:0;background:#fff"><img src="{url}" width="32" height="32"><div id="photo" style="background:white url('{url}');color:#111"><span id="caption">Caption</span></div></body>"#
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut renderer = GpuEmailRenderer::default();
    renderer
        .configure_resources(runtime.handle().clone(), false)
        .unwrap();
    renderer.set_email(renderer.prepare_email_html(&html, false).unwrap());
    let mut loaded = false;
    for _ in 0..100 {
        runtime.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(5)).await });
        renderer.poll_resources();
        let document = &renderer.email.as_ref().unwrap().document;
        let image_id = document.query_selector("img").unwrap().unwrap();
        let photo_id = document.query_selector("#photo").unwrap().unwrap();
        loaded = document
            .get_node(image_id)
            .unwrap()
            .element_data()
            .unwrap()
            .raster_image_data()
            .is_some()
            && document
                .get_node(photo_id)
                .unwrap()
                .element_data()
                .unwrap()
                .background_images
                .iter()
                .any(Option::is_some);
        if loaded {
            break;
        }
    }
    assert!(
        loaded,
        "both embedded images must decode before comparing pixels"
    );
    let email = renderer.email.as_mut().unwrap();
    let photo = colors(email, "#photo");
    let caption = colors(email, "#caption").0;
    let light = pixels(email);
    assert!(
        light
            .as_slice()
            .iter()
            .any(|p| p.r == 255 && p.g == 112 && p.b == 32),
        "decoded orange pixels must actually be painted"
    );
    renderer.set_appearance(dark());
    let email = renderer.email.as_mut().unwrap();
    let dark = pixels(email);
    assert_color(photo.0, colors(email, "#photo").0);
    assert_color(photo.1, colors(email, "#photo").1);
    assert_color(caption, colors(email, "#caption").0);
    for y in 0..32 {
        for x in 0..32 {
            assert_eq!(light.as_slice()[y * 520 + x], dark.as_slice()[y * 520 + x]);
        }
    }
}

#[test]
fn explicit_light_and_custom_palette_use_the_selected_surface() {
    let appearance = EmailAppearance {
        original: false,
        dark: false,
        background: Color::from_rgb8(255, 248, 224),
        foreground: Color::from_rgb8(48, 40, 24),
        ..EmailAppearance::default()
    };
    let mut email = prepared(
        "<body style='margin:0;background:#111;color:white'><p>Light message</p></body>",
        appearance,
    );
    let (fg, bg) = colors(&email, "body");
    assert!(contrast(fg, bg) >= 4.5);
    let frame = pixels(&mut email);
    let canvas = frame.as_slice().last().unwrap();
    assert!(
        canvas.r > 200 && canvas.g > 200,
        "canvas should follow the light palette"
    );
}

#[test]
fn appearance_changes_invalidate_tiles_once_and_keep_document_selection_and_links() {
    let mut renderer = GpuEmailRenderer::default();
    renderer.set_email(prepared(
        "<body><p>Hello <a href='https://example.com'>there</a></p></body>",
        EmailAppearance::default(),
    ));
    renderer.render_cpu_if_needed(520, 900, 1.0).unwrap();
    let before = renderer.tile_count;
    let document_id = renderer.email.as_ref().unwrap().document.id();
    renderer.set_visible_region(42.0, 300.0);
    assert!(renderer.set_appearance(dark()));
    assert!(
        renderer
            .render_cpu_if_needed(520, 900, 1.0)
            .unwrap()
            .is_some()
    );
    assert_eq!(renderer.email.as_ref().unwrap().document.id(), document_id);
    assert_eq!(renderer.visible_scroll_y, 42.0);
    assert!(renderer.tile_count > before);
    assert!(!renderer.set_appearance(dark()));
    assert!(
        renderer
            .render_cpu_if_needed(520, 900, 1.0)
            .unwrap()
            .is_none()
    );
    assert!(!renderer.email.as_ref().unwrap().links.is_empty());
}

#[test]
fn native_color_scheme_changes_refresh_reader_text_and_link_metadata() {
    let html = r#"<style>
        .dark { display:none; } .light { display:block; }
        @media (prefers-color-scheme:dark) { .light { display:none; } .dark { display:block; } }
    </style><body><p class='light'>Light version</p><p class='dark'><a href='https://example.com/dark'>Dark version</a></p></body>"#;
    let mut renderer = GpuEmailRenderer::default();
    renderer.set_email(prepared(html, EmailAppearance::default()));
    renderer.render_cpu_if_needed(520, 900, 1.0).unwrap();
    assert_eq!(renderer.plain_text(), "Light version");
    renderer.set_appearance(dark());
    renderer.render_cpu_if_needed(520, 900, 1.0).unwrap();
    assert_eq!(
        renderer.email.as_ref().unwrap().plain_text(),
        "Dark version"
    );
    assert_eq!(renderer.plain_text(), "Dark version");
    assert_eq!(
        renderer.email.as_ref().unwrap().links[0].url,
        "https://example.com/dark"
    );
    assert!(
        renderer
            .reader_items()
            .iter()
            .any(|item| item.name.contains("Dark version"))
    );
    renderer.set_appearance(EmailAppearance::default());
    renderer.render_cpu_if_needed(520, 900, 1.0).unwrap();
    assert_eq!(
        renderer.email.as_ref().unwrap().plain_text(),
        "Light version"
    );
    assert!(renderer.email.as_ref().unwrap().links.is_empty());
}

#[test]
fn a_custom_light_palette_replaces_white_even_when_the_surface_is_saturated() {
    let appearance = EmailAppearance {
        original: false,
        dark: false,
        background: Color::from_rgb8(36, 70, 91),
        foreground: Color::WHITE,
        ..EmailAppearance::default()
    };
    let mut email = prepared(
        "<body style='margin:0;background:white;color:black'><p>Custom colors</p></body>",
        appearance,
    );
    let (fg, bg) = colors(&email, "body");
    assert_color(bg, appearance.background);
    assert!(contrast(fg, bg) >= 4.5);
    let frame = pixels(&mut email);
    let canvas = frame.as_slice().last().unwrap();
    assert_eq!((canvas.r, canvas.g, canvas.b, canvas.a), (36, 70, 91, 255));
}

/// Each element's style. Blitz gives an element another one whenever it styles
/// it again.
fn styles(email: &PreparedEmail) -> Vec<(NodeId, usize)> {
    let mut styles = Vec::new();
    email.document.visit(|id, node| {
        if let Some(style) = node.primary_styles() {
            styles.push((id, std::ptr::from_ref(&**style).addr()));
        }
    });
    styles
}

/// The name of the rule for an element, if it has one.
fn rule(email: &PreparedEmail, selector: &str) -> Option<String> {
    let id = email.document.query_selector(selector).unwrap().unwrap();
    let element = email.document.get_node(id).unwrap().element_data().unwrap();
    let mut names = element
        .attrs
        .iter()
        .map(|attr| attr.name.local.to_string())
        .filter(|name| name.starts_with("data-flectar-appearance-"));
    let name = names.next();
    assert_eq!(names.next(), None, "{selector} has several");
    name
}

fn pixels_at(email: &mut PreparedEmail, width: u32, scale: f32) -> Vec<u8> {
    let picture = render_prepared_cpu(email, width, 400, scale)
        .unwrap()
        .picture();
    picture.as_bytes().to_vec()
}

#[test]
fn elements_that_take_the_same_colors_share_a_rule_and_a_style() {
    let cells = "<td class=c>Text</td>".repeat(12);
    let html = format!(
        "<style>.c{{background:#fff;color:#111;letter-spacing:1px}}#other{{background:#eee}}</style>\
         <body><table><tr id=r>{cells}<td id=other class=c>Other</td></tr></table></body>"
    );
    let email = prepared(&html, dark());
    let row = email.document.query_selector("#r").unwrap().unwrap();
    let row = email.document.get_node(row).unwrap();
    let cells: std::collections::HashSet<_> = styles(&email)
        .into_iter()
        .filter(|(id, _)| row.children[..12].contains(id))
        .map(|(_, style)| style)
        .collect();
    assert_eq!(cells.len(), 1, "twelve cells that look the same");
    let first = rule(&email, ".c").unwrap();
    assert_eq!(rule(&email, ".c:nth-child(12)").unwrap(), first);
    assert_ne!(rule(&email, "#other").unwrap(), first);
}

#[test]
fn a_rule_leaves_no_name_behind_that_means_other_colors_later() {
    let html = "<style>#b,#c{background:#fff;color:#111}#b{background:#ffeeaa}\
        @media (min-width:401px){#a{background:#fff;color:#111}}\
        @media (max-width:400px){#b{background:#111;color:#fff}}\
        </style><body style='margin:0;background:#fff'><p id=a>One</p><p id=b>Two</p><p id=c>Three</p></body>";
    let mut email = prepared(html, dark());
    let wide = pixels_at(&mut email, 520, 1.0);
    assert!(rule(&email, "#a").is_some());
    let narrow = pixels_at(&mut email, 380, 1.0);
    assert_eq!(rule(&email, "#a"), None, "it inherits all it needs now");
    let mut alone = prepared(html, dark());
    assert!(narrow == pixels_at(&mut alone, 380, 1.0));
    assert!(wide == pixels_at(&mut email, 520, 1.0));
}

/// What a message looks like never depends on what was kept from before.
#[test]
fn colors_that_are_kept_are_those_worked_out_anew() {
    let html = "<style>\
        #lines{border:0.6px solid #ccc;outline:1.4px solid #c22;color:#111;background:#fff}\
        #before::before{content:'Before';border:0.6px solid #aaa;background:#fff;color:#222}\
        #before::after{content:'After';color:#333}\
        #part{width:50vw;background:#ffeeaa;color:#111;font-size:3vw}\
        #dense{background-image:image-set(linear-gradient(#fff,#fff) 1x,linear-gradient(#123,#123) 2x);color:#111}\
        @media (max-width:400px){#phone{background:#dbeeff;color:#123}}\
        @media (min-resolution:1.5dppx){#sharp{background:#eee;color:#c22}}\
        @media (prefers-color-scheme:dark){#own{background:#18252e;color:#dbeeff}}\
        </style><body style='margin:0;background:#fff;color:#111'>\
        <div id=lines>Lines</div><div id=before>Between</div><div id=part>Half</div>\
        <div id=dense>Dense</div><div id=phone>Phone</div><div id=sharp>Sharp</div>\
        <div id=own>Own</div><table border=1 cellspacing=0><tr><td>Cell</td></tr></table>\
        <div style='width:700px;background:#f5f5f5'>Wide</div></body>";
    let light = EmailAppearance {
        dark: false,
        background: Color::from_rgb8(255, 248, 224),
        foreground: Color::from_rgb8(48, 40, 24),
        ..dark()
    };
    let mut kept = prepared(html, dark());
    let mut anew = prepared(html, dark());
    for (step, (width, scale, look)) in [
        (520, 1.0, dark()),
        (520, 2.0, dark()),
        (380, 2.0, dark()),
        (380, 1.0, dark()),
        (380, 1.25, light),
        (520, 1.25, light),
        (520, 1.0, light),
        (520, 1.0, EmailAppearance::default()),
        (520, 2.0, dark()),
        (500, 2.0, dark()),
    ]
    .into_iter()
    .enumerate()
    {
        kept.appearance.colors = look;
        anew.appearance.colors = look;
        anew.appearance.page_changed();
        let (kept, anew) = (
            pixels_at(&mut kept, width, scale),
            pixels_at(&mut anew, width, scale),
        );
        assert!(kept == anew, "step {step}, {width} at {scale}");
    }
}

#[test]
fn a_picture_and_a_new_scale_style_nothing_again_but_lines() {
    let html = "<body style='margin:0;background:#fff;color:#111'>\
        <p id=text style='background:#eee'>Text</p><img src='https://example.com/late.png'>\
        <div id=line style='border:0.5px solid #ccc'>Line</div></body>";
    let (mut r, images) = super::regression::deferred(html, 520, 1.0);
    r.set_appearance(dark());
    r.render_cpu_if_needed(520, 400, 1.0).unwrap();
    let before = styles(r.email.as_ref().unwrap());
    images.deliver("late.png", super::regression::png(200, 40));
    r.render_cpu_if_needed(520, 400, 1.0).unwrap().unwrap();
    assert!(styles(r.email.as_ref().unwrap()) == before, "a picture");

    let line = |r: &GpuEmailRenderer| {
        let document = &r.email.as_ref().unwrap().document;
        let id = document.query_selector("#line").unwrap().unwrap();
        // The final layout is on whole pixels, where a thinner line is 0 or 1 wide by its place.
        let width = document.get_node(id).unwrap().unrounded_layout().border.top;
        (id, width)
    };
    assert_eq!(line(&r).1, 1.0);
    r.render_cpu_if_needed(520, 400, 2.0).unwrap().unwrap();
    // A border is at least a pixel of the screen wide.
    let (id, width) = line(&r);
    assert_eq!(width, 0.5);
    let changed: Vec<_> = styles(r.email.as_ref().unwrap())
        .into_iter()
        .zip(before)
        .filter(|(now, before)| now != before)
        .map(|((id, _), _)| id)
        .collect();
    assert_eq!(changed, [id]);
}

#[test]
fn a_new_height_that_changes_the_senders_colors_changes_ours() {
    let html = "<style>#a{background:#fff;color:#111}\
        @media (max-height:300px){#a{background:#ffeeaa;color:#c22}}</style><body><p id=a>Text</p></body>";
    let mut r = GpuEmailRenderer::default();
    r.set_appearance(dark());
    r.set_email(prepared(html, dark()));
    r.render_cpu_if_needed(520, 400, 1.0).unwrap();
    let tall = colors(r.email.as_ref().unwrap(), "#a");
    r.render_cpu_if_needed(520, 250, 1.0).unwrap();
    let low = colors(r.email.as_ref().unwrap(), "#a");
    assert_ne!(low, tall);
    let mut alone = GpuEmailRenderer::default();
    alone.set_appearance(dark());
    alone.set_email(prepared(html, dark()));
    alone.render_cpu_if_needed(520, 250, 1.0).unwrap();
    assert_eq!(low, colors(alone.email.as_ref().unwrap(), "#a"));
}

#[test]
fn an_opened_section_shows_in_our_colors() {
    let html = "<body style='background:#fff;color:#111'><details><summary>More</summary>\
        <p id=in style='background:#fff;color:#111'>Inside</p></details></body>";
    let mut r = GpuEmailRenderer::default();
    r.set_appearance(dark());
    r.set_email(prepared(html, dark()));
    r.render_cpu_if_needed(520, 400, 1.0).unwrap();
    for _ in 0..2 {
        assert!(r.toggle_section(0));
        let email = r.email.as_ref().unwrap();
        assert_color(colors(email, "#in").1, dark().background);
        assert!(contrast(colors(email, "#in").0, dark().background) >= 4.5);
        assert!(r.toggle_section(0));
    }
}
