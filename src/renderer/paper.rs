//! A message laid out for paper, for the systems without a browser that prints it.

use super::{
    PreparedEmail, Repeated, build_email_font_ctx, content_bottom, content_surface_width,
    prepare_email_html_at_with_font_ctx,
};
use crate::email_document::{Pictures, ScannedHtml};
use crate::message_appearance::EmailAppearance;
use crate::remote::PrintedPictures;
use blitz_dom::{UserAgentStylesheet, local_name};
use blitz_traits::net::{Bytes, NetHandler, NetProvider, Request};
use blitz_traits::shell::Viewport;
use std::sync::{Arc, LazyLock};

/// No style of a message outweighs an important one of the reader's own.
static NO_BACKGROUNDS: LazyLock<UserAgentStylesheet> = LazyLock::new(|| {
    UserAgentStylesheet::parse(
        "*, ::before, ::after { background-color: transparent !important; \
         background-image: none !important }",
    )
});

/// Hands a message the pictures it holds and those its reader shows. All others stay away, and
/// nothing is loaded from the web.
struct PicturesHere {
    from_the_web: Arc<Pictures>,
    limits: PrintedPictures,
}

impl NetProvider for PicturesHere {
    fn fetch(&self, _document: usize, request: Request, handler: Box<dyn NetHandler>) {
        let url = request.url.as_str();
        let embedded = request.url.scheme() == "data";
        let data = if embedded {
            Some(url)
        } else {
            self.from_the_web
                .iter()
                .find(|(source, _)| {
                    url::Url::parse(source).is_ok_and(|source| source == request.url)
                })
                .map(|(_, picture)| picture.data.as_str())
        };
        if let Some(bytes) = data.and_then(|data| self.limits.load(data, !embedded)) {
            handler.bytes(url.to_owned(), Bytes::from(bytes));
        }
    }
}

/// A message, or the lines above it, with the size of its content in CSS pixels.
pub(crate) struct OnPaper {
    email: PreparedEmail,
    width: f32,
    height: f32,
}

impl OnPaper {
    pub(crate) fn part(&mut self) -> flectar_print::Part<'_> {
        flectar_print::Part {
            document: &mut self.email.document,
            width: self.width,
            height: self.height,
        }
    }

    #[cfg(test)]
    pub(super) fn text(&self) -> &str {
        &self.email.plain_text
    }
}

/// Lays `html` out for paper `width` CSS pixels wide, always in light colors and with nothing
/// folded. Content that is wider gets that width, for the paper to show it smaller.
pub(crate) fn lay_out(
    html: &str,
    width: f32,
    backgrounds: bool,
    pictures: &Arc<Pictures>,
) -> Result<OnPaper, String> {
    let html = ScannedHtml::new(html);
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let colors = EmailAppearance::default();
        let pixels = |width: f32| width.ceil().max(1.0) as u32;
        let mut email = prepare_email_html_at_with_font_ctx(
            &html,
            Some(Arc::new(PicturesHere {
                from_the_web: Arc::clone(pictures),
                limits: PrintedPictures::default(),
            })),
            (
                pixels(width),
                pixels(width),
                1.0_f32.to_bits(),
                width.to_bits(),
                width.to_bits(),
            ),
            build_email_font_ctx(),
            colors,
            &Repeated::default(),
        )?;
        if !backgrounds {
            email
                .document
                .add_user_agent_stylesheet(NO_BACKGROUNDS.clone());
        }
        // The pictures came in as the message was read.
        email.document.drain_pending_updates();
        // The others never come, so their words stand in their place.
        let missing: Vec<String> = email
            .document
            .pending_image_urls()
            .map(str::to_owned)
            .collect();
        for url in missing {
            email.document.fail_image(&url);
        }
        email.document.drain_pending_updates();
        keep_picture_sizes(&mut email, pictures);
        email.appearance.resolve(&mut email.document);
        let mut wide = content_surface_width(&email.document, width);
        if wide > width {
            let viewport = Viewport::new(pixels(wide), pixels(wide), 1.0, colors.scheme());
            email.document.set_viewport(viewport);
            email.appearance.resolve(&mut email.document);
            wide = wide.ceil();
        }
        let height = content_bottom(&email.document).ceil();
        Ok(OnPaper {
            email,
            width: wide,
            height,
        })
    }))
    .unwrap_or_else(|_| Err("the message could not be laid out".into()))
}

/// The reader may keep a picture smaller than it is. Where the message doesn't say how large it
/// shows, it's as wide as on a printed page of a browser.
fn keep_picture_sizes(email: &mut PreparedEmail, pictures: &Pictures) {
    let mut unsized_pictures = Vec::new();
    email.document.visit(|id, node| {
        let attribute = |name| node.data.attr(name);
        if attribute(local_name!("width")).is_none()
            && attribute(local_name!("height")).is_none()
            && let Some(picture) = attribute(local_name!("src")).and_then(|src| pictures.get(src))
        {
            unsized_pictures.push((id, picture.width));
        }
    });
    let mut mutator = email.document.mutate();
    for (id, width) in unsized_pictures {
        let name = blitz_dom::qual_name!("width");
        mutator.set_attribute(id, name, &width.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email_document::Picture;

    fn png(side: u32) -> String {
        use base64::Engine;
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(side, side)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let png = base64::engine::general_purpose::STANDARD.encode(png);
        format!("data:image/png;base64,{png}")
    }

    fn nothing() -> Arc<Pictures> {
        Arc::default()
    }

    #[test]
    fn a_wide_message_keeps_its_width() {
        let page = lay_out("<p>Hello</p>", 700.0, true, &nothing()).unwrap();
        assert_eq!(page.width, 700.0);
        assert!(page.height > 10.0 && page.height < 100.0, "{}", page.height);
        let wide = "<div style=\"width:1400px;height:50px\">Hello</div>";
        let page = lay_out(wide, 700.0, true, &nothing()).unwrap();
        assert!(
            page.width >= 1400.0 && page.width < 1420.0,
            "{}",
            page.width
        );
    }

    #[test]
    fn only_pictures_that_the_reader_shows_are_printed() {
        let source = "https://pictures.example/a.png";
        let picture = Picture {
            data: png(4),
            width: 300,
        };
        let pictures = Arc::new(Pictures::from([(source.to_owned(), picture)]));
        let html = format!("<img src=\"{source}\"><br>End");
        let shown = lay_out(&html, 700.0, true, &pictures).unwrap();
        let blocked = lay_out(&html, 700.0, true, &nothing()).unwrap();
        assert!(shown.height >= 300.0, "{}", shown.height);
        assert!(blocked.height < 100.0, "{}", blocked.height);
        // One that the message holds itself needs no permission.
        let held = format!("<img width=\"200\" src=\"{}\">", png(4));
        assert!(lay_out(&held, 700.0, true, &nothing()).unwrap().height >= 200.0);
    }

    #[test]
    fn backgrounds_are_left_out_where_the_system_does() {
        let html = "<style>b { background: red !important }</style><b>A</b>\
                    <table bgcolor=\"#00ff00\"><tr><td style=\"background:linear-gradient(red,blue)\">B</table>";
        let drawn = |backgrounds| {
            let page = lay_out(html, 700.0, backgrounds, &nothing()).unwrap();
            let mut drawn = 0;
            page.email.document.visit(|_, node| {
                drawn += usize::from(node.primary_styles().is_some_and(|style| {
                    let background = style.get_background();
                    !background
                        .background_color
                        .resolve_to_absolute(&style.clone_color())
                        .is_transparent()
                        || background.background_image.0.iter().any(|image| {
                            !matches!(image, style::values::generics::image::GenericImage::None)
                        })
                }));
            });
            drawn
        };
        assert_eq!(drawn(true), 3);
        assert_eq!(drawn(false), 0);
    }

    #[test]
    fn a_printed_message_has_as_many_pictures_as_the_reader_shows() {
        let html: String = (1..=65)
            .map(|side| format!("<img src=\"{}\">", png(side)))
            .collect();
        let page = lay_out(&html, 700.0, true, &nothing()).unwrap();
        let mut shown = 0;
        page.email.document.visit(|_, node| {
            let element = node.element_data();
            shown += usize::from(element.is_some_and(|e| e.raster_image_data().is_some()));
        });
        assert_eq!(shown, 64);
    }

    #[test]
    fn the_words_of_a_blocked_picture_are_printed() {
        let words = "Everything in the harbour shop costs half. ".repeat(20);
        let html = format!("<img src=\"https://pictures.example/a.png\" alt=\"{words}\">");
        let page = lay_out(&html, 700.0, true, &nothing()).unwrap();
        assert!(page.height > 100.0, "{}", page.height);
    }

    #[test]
    fn all_of_a_message_is_printed() {
        let page = "<p>New</p><blockquote>On Monday you wrote</blockquote>";
        let page = lay_out(page, 700.0, true, &nothing()).unwrap();
        assert!(page.text().contains("On Monday you wrote"));
    }
}
