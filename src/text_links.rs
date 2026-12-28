//! Web and email addresses in text the app shows as it came, such as a
//! plain-text message or an event's location and description, and that text
//! as styled text whose addresses are links.

use std::ops::Range;

use flectar_mail_core::calendar_subscriptions;
use linkify::{LinkFinder, LinkKind};
use slint::{ComponentHandle, StyledText};

use crate::{AppWindow, TextLinks};

/// The web and email addresses in `text`, and those of calendars (webcal),
/// each with where it is and what it opens. An address without a scheme links
/// only when it starts with "www.", so names such as "file.txt" stay text, and
/// one the app doesn't open, such as a web address that hides its site, stays
/// text too.
pub(crate) fn links(text: &str) -> impl Iterator<Item = (Range<usize>, String)> + '_ {
    let mut finder = LinkFinder::new();
    finder.url_must_have_scheme(false);
    finder.links(text).filter_map(|link| {
        let target = target(link.as_str(), link.kind())?;
        Some((link.start()..link.end(), target))
    })
}

fn target(link: &str, kind: &LinkKind) -> Option<String> {
    let lower = link.to_ascii_lowercase();
    let target = match kind {
        LinkKind::Email => format!("mailto:{link}"),
        LinkKind::Url if lower.starts_with("https://") || lower.starts_with("http://") => {
            link.to_owned()
        }
        LinkKind::Url if calendar_subscriptions::is_link(link) => {
            let url = url::Url::parse(link).ok()?;
            return (!crate::renderer::hides_its_site(&url)).then(|| link.to_owned());
        }
        LinkKind::Url if lower.starts_with("www.") => format!("https://{link}"),
        _ => return None,
    };
    crate::mail_render_projection::external_link(&target)
        .is_some()
        .then_some(target)
}

/// `text` as markdown that shows it as it is, with its addresses as links.
/// Each line stays a line, blank ones and indentation included, and nothing
/// in it reads as markup. The link at `focused` shows in bold, for the
/// keyboard.
pub(crate) fn markdown(text: &str, focused: Option<usize>) -> String {
    // Markdown ends a line at a carriage return too.
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim_matches('\n');
    let found: Vec<_> = links(text).collect();
    let mut out = String::with_capacity(text.len() * 2);
    let mut next = 0;
    let mut line_start = 0;
    for (number, line) in text.split('\n').enumerate() {
        if number > 0 {
            // A backslash ending a line breaks it there, which keeps the
            // line breaks of the text, empty lines too.
            out.push_str("\\\n");
        }
        let line = line.trim_end();
        let content = line.trim_start_matches([' ', '\t']);
        // Leading spaces would make an indented code block, and markdown
        // drops them at the start of a line anyway.
        for space in line[..line.len() - content.len()].chars() {
            let width = if space == '\t' { 4 } else { 1 };
            out.extend(std::iter::repeat_n('\u{a0}', width));
        }
        let end = line_start + line.len();
        let mut at = line_start + (line.len() - content.len());
        // Addresses never hold whitespace, so none runs past a line.
        while let Some((range, target)) = found.get(next).filter(|(range, _)| range.end <= end) {
            push_text(&mut out, &text[at..range.start]);
            let bold = if focused == Some(next) { "**" } else { "" };
            out.push('[');
            out.push_str(bold);
            push_text(&mut out, &text[range.clone()]);
            out.push_str(bold);
            out.push_str("](<");
            for character in target.chars() {
                if matches!(character, '\\' | '<' | '>') {
                    out.push('\\');
                }
                out.push(character);
            }
            out.push_str(">)");
            at = range.end;
            next += 1;
        }
        push_text(&mut out, &text[at..end]);
        line_start = text[end..]
            .find('\n')
            .map_or(text.len(), |offset| end + offset + 1);
    }
    out
}

/// `text` escaped for markdown: every ASCII punctuation mark may take a
/// backslash, which shows it as it is.
fn push_text(out: &mut String, text: &str) {
    for character in text.chars() {
        if character.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(character);
    }
}

/// `text` as styled text with its addresses as links, or plain if the
/// markdown fails to parse.
pub(crate) fn styled(text: &str, focused: Option<usize>) -> StyledText {
    StyledText::from_markdown(&markdown(text, focused))
        .unwrap_or_else(|_| StyledText::from_plain_text(text))
}

/// Find the addresses in the texts the UI shows through [`TextLinks`].
pub(crate) fn install(app: &AppWindow) {
    let links_ui = app.global::<TextLinks>();
    links_ui.on_styled(|text, focused| styled(&text, usize::try_from(focused).ok()));
    links_ui.on_count(|text| i32::try_from(links(&text).count()).unwrap_or(i32::MAX));
    links_ui.on_target(|text, index| {
        usize::try_from(index)
            .ok()
            .and_then(|index| links(&text).nth(index))
            .map(|(_, target)| crate::link_cleaning::shown(&target).into_owned())
            .unwrap_or_default()
            .into()
    });
    links_ui.on_address(|url| address(&url).into());
}

/// A web address as people write it: without "https://", or a slash that
/// ends it.
pub(crate) fn address(url: &str) -> &str {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &url[8..]
    } else if lower.starts_with("http://") {
        &url[7..]
    } else {
        url
    };
    rest.strip_suffix('/').unwrap_or(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets(text: &str) -> Vec<String> {
        links(text).map(|(_, target)| target).collect()
    }

    #[test]
    fn finds_web_and_email_addresses() {
        assert_eq!(
            targets(
                "See https://example.com/a?b=1&c=2, www.example.org or (pat@example.com). Not file.txt."
            ),
            [
                "https://example.com/a?b=1&c=2",
                "https://www.example.org",
                "mailto:pat@example.com",
            ]
        );
        assert_eq!(
            targets("Games: webcal://league.example/home.ics, webcal://a:b@league.example/b.ics"),
            ["webcal://league.example/home.ics"]
        );
        // Only web addresses link, whatever else is written as a link.
        assert!(targets("javascript:alert(1) ftp://example.com file:///etc").is_empty());
        // The link from the report, in a location as it came.
        assert_eq!(
            targets("Telemost: https://telemost.yandex.ru/j/12345678901234."),
            ["https://telemost.yandex.ru/j/12345678901234"]
        );
    }

    #[test]
    fn web_addresses_that_hide_their_site_stay_text() {
        let text = "Sign in at https://bank.example@phish.example/ or \
                    https://user:secret@phish.example/login, not https://bank.example/.";
        assert_eq!(targets(text), ["https://bank.example/"]);
    }

    #[test]
    fn writes_addresses_without_their_scheme() {
        assert_eq!(address("https://meet.example/j/1"), "meet.example/j/1");
        assert_eq!(address("HTTP://Example.org/"), "Example.org");
        assert_eq!(address("mailto:pat@example.com"), "mailto:pat@example.com");
        assert_eq!(address("https://"), "");
    }

    #[test]
    fn keeps_the_text_as_it_is() {
        assert_eq!(markdown("Hi *team* #1 <b>&amp;</b> 1. _x_", None), {
            "Hi \\*team\\* \\#1 \\<b\\>\\&amp\\;\\<\\/b\\> 1\\. \\_x\\_"
        });
        // Every line ends with a break, an empty one too, and keeps its
        // indentation; blank lines at the ends go.
        assert_eq!(
            markdown("\n\nAgenda:\r\n\n  - one\n\tdeep  \n---\n\n", None),
            "Agenda\\:\\\n\\\n\u{a0}\u{a0}\\- one\\\n\u{a0}\u{a0}\u{a0}\u{a0}deep\\\n\\-\\-\\-"
        );
    }

    #[test]
    fn makes_addresses_links_and_shows_the_focused_one_in_bold() {
        let text = "Join https://meet.example/j/1_(a)\nor pat@example.com";
        assert_eq!(
            markdown(text, None),
            "Join [https\\:\\/\\/meet\\.example\\/j\\/1\\_\\(a\\)](<https://meet.example/j/1_(a)>)\\\n\
             or [pat\\@example\\.com](<mailto:pat@example.com>)"
        );
        assert_eq!(
            markdown(text, Some(1)),
            "Join [https\\:\\/\\/meet\\.example\\/j\\/1\\_\\(a\\)](<https://meet.example/j/1_(a)>)\\\n\
             or [**pat\\@example\\.com**](<mailto:pat@example.com>)"
        );
    }

    #[test]
    fn parses_into_styled_text() {
        for text in [
            "Hi *team* #1 <b>&amp;</b> 1. _x_ `code` ~~gone~~ [a](b) <u>u</u> \\",
            "  1. one\n    two\n> three\n---\n===\n```\n| a | b |\n<!-- c -->",
            "https://example.com/a_(b)_c?d=<e>&f=\\g",
        ] {
            for focused in [None, Some(0)] {
                let source = markdown(text, focused);
                assert!(
                    StyledText::from_markdown(&source).is_ok(),
                    "{text:?} gave {source:?}"
                );
            }
        }
    }
}
