//! What a saved draft opens with.

use crate::compose_paste::draft;
use crate::compose_quote::ComposeQuote;
use crate::rich_compose::{OBJECT_PLACEHOLDER, RichComposeDocument};
use flectar_mail_core::signatures::insertion_point;

/// The body of a draft that opened, but for its text, which is in the document.
#[derive(Default)]
pub(super) struct OpenedDraftText {
    /// The original below the text.
    pub(super) quote: Option<ComposeQuote>,
    /// It was saved as plain text.
    pub(super) plain: bool,
    pub(super) foreign: Option<ForeignDraft>,
}

/// A draft another app wrote, as it opened. While nothing in it changes, it goes out with the
/// HTML it had, whose formatting the composer may not have a way to write (#1474).
pub(super) struct ForeignDraft {
    document: RichComposeDocument,
    quote: Option<ComposeQuote>,
    /// Its HTML, cleaned. `None` when it held text that the composer doesn't show.
    html: Option<String>,
}

impl ForeignDraft {
    /// The HTML it had, if `document` and `quote` are still what it opened with.
    pub(super) fn html_if_unchanged(
        &self,
        document: &RichComposeDocument,
        quote: Option<&ComposeQuote>,
    ) -> Option<&str> {
        self.html
            .as_deref()
            .filter(|_| self.quote.as_ref() == quote && self.document.is_as(document))
    }
}

/// Loads a draft's text into `document`: from the HTML this app wrote for it, or else from the
/// HTML another app wrote, or else from its plain text.
pub(super) fn open(document: &mut RichComposeDocument, html: &str, text: &str) -> OpenedDraftText {
    // The HTML keeps the draft's formatting and the original it quotes.
    let quote = ComposeQuote::split_saved(html, text, |own| {
        if own.trim().is_empty() {
            document.load("", 0, 0);
            return Some(0);
        }
        document.load_draft_html_start(own, text)
    });
    if quote.is_some() || document.load_draft_html(html, text).is_some() {
        return OpenedDraftText {
            quote,
            ..OpenedDraftText::default()
        };
    }
    let own_html = crate::mail::own_html(Some(html), Some(text));
    if let Some(html) = own_html.filter(|html| !is_made_from_text(html, text))
        && let Some(read) = draft::read(html, document.base_style())
    {
        document.load_read(read.text, read.runs);
        return OpenedDraftText {
            quote: read.quote.clone(),
            plain: false,
            foreign: Some(ForeignDraft {
                document: document.contents(),
                quote: read.quote,
                html: read.html,
            }),
        };
    }
    // Images the HTML no longer holds leave no mark in the text.
    let shown = text.replace(OBJECT_PLACEHOLDER, "");
    let cursor = i32::try_from(shown.len()).unwrap_or(i32::MAX);
    document.load(&shown, cursor, cursor);
    OpenedDraftText {
        plain: own_html.is_none() && !text.trim().is_empty(),
        ..OpenedDraftText::default()
    }
}

/// Where writing goes on in a reply that opens again with `text`: after the person's own text,
/// above the original and the `-- ` line of a signature. Once they wrote below the original, that
/// is the end, and between quoted lines the last line of their own.
pub(super) fn end_of_own_text(text: &str) -> usize {
    let (above, original) = text.split_at(insertion_point(text));
    let own = if above.lines().any(is_quoted) || !is_only_quoted(original) {
        &text[..end_of_last_answer(text).unwrap_or(text.len())]
    } else {
        above
    };
    own.rfind("\n-- \n")
        .filter(|line| !own[*line..].lines().any(is_quoted))
        .map_or(own.len(), |line| {
            own[..line].strip_suffix('\n').map_or(line, str::len)
        })
}

/// Where the last line of the person's own ends in a `text` that quoted lines end. A line that
/// says whose words follow isn't one.
fn end_of_last_answer(text: &str) -> Option<usize> {
    let mut below = text.trim_end().rsplit('\n').peekable();
    let mut end = text.trim_end().len();
    let mut under = below.next().filter(|line| is_quoted(line))?;
    end -= under.len();
    while let Some(line) = below.next() {
        // The line break under it.
        end -= 1;
        let starts = below.peek().is_none_or(|above| above.trim().is_empty());
        let introduces = starts && is_quoted(under);
        if !line.trim().is_empty() && !is_quoted(line) && !introduces {
            return Some(end);
        }
        end -= line.len();
        under = line;
    }
    None
}

/// Whether a reply was saved with nothing but the original in its text.
pub(super) fn has_only_the_original(text: &str) -> bool {
    insertion_point(&format!("\n\n{text}")) == 0 && is_only_quoted(text)
}

/// Whether `original` has quoted lines alone below the line that says whose they are.
fn is_only_quoted(original: &str) -> bool {
    let mut lines = original.trim_start().lines().skip(1);
    lines.all(|line| line.trim().is_empty() || is_quoted(line))
}

pub(super) fn is_quoted(line: &str) -> bool {
    line.starts_with(['>', '│'])
}

/// Whether `html` is what this app made of a plain-text draft up to 0.1.0-beta.1: `text` read
/// as Markdown, which says less than the text and formats what was never meant to be.
fn is_made_from_text(html: &str, text: &str) -> bool {
    const LOOK: &str = "margin:0;padding:0;font-family:arial,sans-serif;font-size:14px;\
                        line-height:1.55;color:#202124";
    let lower = html.to_ascii_lowercase();
    let Some(look) = lower
        .split_once("<body")
        .and_then(|(_, rest)| rest.split_once('>'))
        .and_then(|(attributes, _)| attributes.split_once("style=\""))
        .and_then(|(_, style)| style.split_once('"'))
        .map(|(style, _)| style.replace(' ', ""))
    else {
        return false;
    };
    let look = look.trim_end_matches(';');
    if look != LOOK {
        return false;
    }
    // All it says is in the text, in the same order.
    let mut written = text.chars().filter(|character| character.is_alphanumeric());
    crate::email_document::fallback(html)
        .chars()
        .filter(|character| character.is_alphanumeric())
        .all(|character| written.any(|other| other == character))
}
