//! Paragraph formatting and UTF-8 boundaries shared by the composer and its editor.

use std::ops::Range;
use unicode_bidi::{BidiClass, bidi_class};
use unicode_properties::UnicodeEmoji as _;
use unicode_segmentation::GraphemeCursor;

/// Auto follows the paragraph's base direction. The other choices are physical.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Alignment {
    #[default]
    Auto,
    Left,
    Center,
    Right,
}

impl Alignment {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        [Self::Auto, Self::Left, Self::Center, Self::Right]
            .into_iter()
            .find(|align| align.name() == name)
    }
}

/// Auto stays unresolved in the document so editing the first strong character
/// can change how the paragraph reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ParagraphDirection {
    #[default]
    Auto,
    Ltr,
    Rtl,
}

impl ParagraphDirection {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ltr => "ltr",
            Self::Rtl => "rtl",
        }
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        [Self::Auto, Self::Ltr, Self::Rtl]
            .into_iter()
            .find(|direction| direction.name() == name)
    }

    pub(crate) fn from_attribute(value: &str) -> Option<Self> {
        Self::from_name(&value.trim().to_ascii_lowercase())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ParagraphStyle {
    pub(crate) direction: ParagraphDirection,
    pub(crate) align: Alignment,
}

impl ParagraphStyle {
    /// These settings, with those of `other` where they are automatic.
    pub(super) fn or(self, other: Self) -> Self {
        Self {
            direction: match self.direction {
                ParagraphDirection::Auto => other.direction,
                chosen => chosen,
            },
            align: match self.align {
                Alignment::Auto => other.align,
                chosen => chosen,
            },
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HtmlPurpose {
    Editable,
    Outgoing,
}

impl ParagraphDirection {
    pub(super) fn rtl(self, text: &str) -> bool {
        match self {
            Self::Auto => unicode_bidi::get_base_direction(text) == unicode_bidi::Direction::Rtl,
            Self::Ltr => false,
            Self::Rtl => true,
        }
    }

    /// Omitted direction in our standalone HTML, including old drafts, means Auto.
    /// Keep the common LTR case compact. An explicit choice always gets an attribute.
    pub(super) fn html(self, text: &str, purpose: HtmlPurpose) -> &'static str {
        match self {
            Self::Ltr => r#" dir="ltr""#,
            Self::Rtl => r#" dir="rtl""#,
            Self::Auto if !self.rtl(text) => "",
            Self::Auto if purpose == HtmlPurpose::Editable => r#" dir="auto""#,
            Self::Auto => r#" dir="rtl""#,
        }
    }
}

/// P2 ignores the contents of inline isolates when finding the first strong
/// character. Keep the usual case borrowed, including entirely unstyled text.
pub(crate) fn outside_isolates<'a>(
    text: &'a str,
    line: Range<usize>,
    isolates: impl Iterator<Item = Range<usize>>,
) -> std::borrow::Cow<'a, str> {
    let mut start = line.start;
    let mut visible = String::new();
    for range in isolates {
        if range.start >= line.end {
            break;
        }
        visible.push_str(&text[start..range.start.max(start)]);
        start = range.end.min(line.end);
    }
    if start == line.start {
        return std::borrow::Cow::Borrowed(&text[line]);
    }
    visible.push_str(&text[start..line.end]);
    std::borrow::Cow::Owned(visible)
}

/// Logical alignment is inherited as a keyword. Resolve it only after the
/// child block's direction and the entire line of text are known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HtmlAlignment {
    Physical(Alignment),
    Start,
    End,
}

impl HtmlAlignment {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "start" => Some(Self::Start),
            "end" => Some(Self::End),
            "left" => Some(Self::Physical(Alignment::Left)),
            "right" => Some(Self::Physical(Alignment::Right)),
            "center" | "middle" => Some(Self::Physical(Alignment::Center)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HtmlParagraph {
    pub(crate) direction: ParagraphDirection,
    alignment: Option<HtmlAlignment>,
}

impl HtmlParagraph {
    pub(crate) fn resolve(self, text: &str) -> ParagraphStyle {
        let align = match self.alignment {
            // Browsers write start on every block they copy. It is the side
            // the text starts on, which Auto goes on following.
            None | Some(HtmlAlignment::Start) => Alignment::Auto,
            Some(HtmlAlignment::Physical(align)) => align,
            Some(HtmlAlignment::End) if self.direction.rtl(text) => Alignment::Left,
            Some(HtmlAlignment::End) => Alignment::Right,
        };
        ParagraphStyle {
            direction: self.direction,
            align,
        }
    }

    /// As [`Self::resolve`], for text from elsewhere. Pages often name the
    /// side their text starts on anyway, which Auto goes on following.
    pub(crate) fn resolve_pasted(self, text: &str) -> ParagraphStyle {
        let mut style = self.resolve(text);
        let side = if self.direction.rtl(text) {
            Alignment::Right
        } else {
            Alignment::Left
        };
        if style.align == side {
            style.align = Alignment::Auto;
        }
        style
    }

    /// Attributes are presentation hints. Inline CSS on the same element wins.
    pub(crate) fn attributes(&mut self, dir: Option<&str>, align: Option<&str>) {
        if let Some(direction) = dir.and_then(ParagraphDirection::from_attribute) {
            self.direction = direction;
        }
        if let Some(align) = align.and_then(HtmlAlignment::parse) {
            self.alignment = Some(align);
        }
    }

    /// Parse each complete declaration, so a semicolon in a string or URL
    /// cannot introduce another declaration. Only paste skips unrelated CSS.
    fn apply_css(&mut self, parent: Self, css: &str, strict: bool) -> Option<()> {
        let hint = *self;
        let mut direction_important = false;
        let mut align_important = false;
        let mut declarations = cssparser::Parser::new(css);
        while !declarations.is_exhausted() {
            if declarations.try_parse(|p| p.expect_semicolon()).is_ok() {
                continue;
            }
            let parsed =
                declarations.parse_until_after::<_, _, ()>(cssparser::Delimiter::Semicolon, |p| {
                    let name = p.expect_ident()?.to_ascii_lowercase();
                    p.expect_colon()?;
                    let value = p.expect_ident()?.to_ascii_lowercase();
                    Ok((name, value, p.try_parse(cssparser::parse_important).is_ok()))
                });
            let Ok((name, value, important)) = parsed else {
                if strict {
                    return None;
                }
                continue;
            };
            match name.as_str() {
                "direction" if important || !direction_important => {
                    self.direction = match value.as_str() {
                        "rtl" => ParagraphDirection::Rtl,
                        "ltr" | "initial" => ParagraphDirection::Ltr,
                        "inherit" | "unset" | "revert" => parent.direction,
                        "revert-layer" => hint.direction,
                        _ if strict => return None,
                        _ => continue,
                    };
                    direction_important = important;
                }
                "text-align" if important || !align_important => {
                    self.alignment = match value.as_str() {
                        "inherit" | "unset" | "revert" => parent.alignment,
                        "revert-layer" => hint.alignment,
                        "initial" => Some(HtmlAlignment::Start),
                        "justify" if !strict => None,
                        value => match HtmlAlignment::parse(value) {
                            Some(align) => Some(align),
                            None if strict => return None,
                            None => continue,
                        },
                    };
                    align_important = important;
                }
                "direction" | "text-align" => {}
                _ if strict => return None,
                _ => {}
            }
        }
        Some(())
    }

    pub(crate) fn pasted(
        mut self,
        dir: Option<&str>,
        align: Option<&str>,
        style: Option<&str>,
    ) -> Self {
        let parent = self;
        self.attributes(dir, align);
        if let Some(css) = style {
            self.apply_css(parent, css, false);
        }
        self
    }

    /// These settings in a table's cell. Its sides aren't those of the message,
    /// other than the right one of a table that reads `from_right`. `columns`
    /// only line up from the side where a line starts.
    pub(crate) fn in_cell(mut self, columns: bool, from_right: bool) -> Self {
        self.alignment = self.alignment.filter(|align| match align {
            HtmlAlignment::Physical(Alignment::Center) => !columns,
            HtmlAlignment::Physical(Alignment::Right) => !columns && from_right,
            _ => false,
        });
        self
    }

    /// The direction `text` has with these settings, if it has letters.
    pub(crate) fn direction_of(self, text: &str) -> Option<ParagraphDirection> {
        let letters = match unicode_bidi::get_base_direction(text) {
            unicode_bidi::Direction::Ltr => ParagraphDirection::Ltr,
            unicode_bidi::Direction::Rtl => ParagraphDirection::Rtl,
            unicode_bidi::Direction::Mixed => return None,
        };
        Some(match self.direction {
            ParagraphDirection::Auto => letters,
            given => given,
        })
    }

    /// Reopening a draft is stricter than pasting. Reject unsupported CSS
    /// and disagreeing copies of the alignment instead of losing formatting.
    pub(super) fn saved(
        mut self,
        dir: Option<&str>,
        align: Option<&str>,
        style: Option<&str>,
    ) -> Option<Self> {
        let parent = self;
        self.attributes(dir, None);
        let attribute = match align {
            Some(value) => Some(HtmlAlignment::parse(value)?),
            None => None,
        };
        if attribute.is_some() {
            self.alignment = attribute;
        }
        if let Some(css) = style {
            self.apply_css(parent, css, true)?;
        }
        if attribute.is_some() && self.alignment != attribute {
            return None;
        }
        Some(self)
    }
}

pub(super) fn is_break(c: char) -> bool {
    bidi_class(c) == BidiClass::B
}

/// The caret, selection and IME must never split a UTF-8 character or CRLF.
pub(crate) fn valid_offset(text: &str, offset: i32) -> usize {
    let offset =
        text.floor_char_boundary(usize::try_from(offset).unwrap_or_default().min(text.len()));
    if text[..offset].ends_with('\r') && text[offset..].starts_with('\n') {
        offset - 1
    } else {
        offset
    }
}

/// A font fallback or a style boundary can split a single grapheme into
/// several glyphs. Keep both ends of a pointer selection on caret stops.
pub(crate) fn snap_grapheme(text: &str, at: usize, forward: bool) -> usize {
    let mut cursor = GraphemeCursor::new(at, text.len(), true);
    if cursor.is_boundary(text, 0).unwrap() {
        at
    } else if forward {
        cursor.next_boundary(text, 0).unwrap().unwrap_or(text.len())
    } else {
        cursor.prev_boundary(text, 0).unwrap().unwrap_or(0)
    }
}

/// Backspace and Delete are logical even when the visual order changes.
/// Delete removes a whole cluster. Backspace takes back what was typed last,
/// a vowel mark or an accent before the letter it's on, as browsers, Android
/// and Qt do. Parts of an emoji mean nothing alone, so one goes whole.
pub(super) fn deletion(text: &str, selection: Range<usize>, backward: bool) -> Range<usize> {
    let start = snap_grapheme(text, selection.start, false);
    let end = snap_grapheme(text, selection.end, true);
    if !selection.is_empty() {
        return start..end;
    }
    // The cluster around the caret, or else the one beside it.
    let mut cursor = GraphemeCursor::new(start, text.len(), true);
    let cluster = if start != end {
        start..end
    } else if backward {
        cursor.prev_boundary(text, 0).unwrap().unwrap_or(0)..end
    } else {
        start..cursor.next_boundary(text, 0).unwrap().unwrap_or(text.len())
    };
    if !backward || is_whole(&text[cluster.clone()]) {
        return cluster;
    }
    let caret = selection.start;
    let mut typed = text[cluster.start..caret].char_indices().rev();
    let mut last = typed.next();
    // A variation selector shows nothing itself, so it goes with its letter.
    if last.is_some_and(|(_, character)| is_variation_selector(character)) {
        last = typed.next().or(last);
    }
    cluster.start + last.map_or(0, |(at, _)| at)..caret
}

/// A line end, an emoji sequence, a flag or a keycap.
fn is_whole(cluster: &str) -> bool {
    cluster == "\r\n"
        || cluster.chars().all(|character| {
            character.is_emoji_char_or_emoji_component() || is_variation_selector(character)
        })
}

fn is_variation_selector(character: char) -> bool {
    matches!(character, '\u{180B}'..='\u{180D}' | '\u{180F}' | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}')
}

/// Consecutive breaks can carry different styles. Prefer the edit that ends
/// at the new caret if the unchanged prefix and suffix both agree with it.
pub(super) fn edit_at_caret(
    before: &str,
    after: &str,
    caret: i32,
) -> Option<(usize, usize, usize)> {
    let end = valid_offset(after, caret);
    let old_end = before.len().checked_sub(after.len() - end)?;
    let start = end.min(old_end);
    (before.as_bytes()[..start] == after.as_bytes()[..start]
        && before.as_bytes()[old_end..] == after.as_bytes()[end..])
        .then_some((start, old_end, end))
}

pub(super) fn start(text: &str, at: usize) -> usize {
    text[..at]
        .rmatch_indices(is_break)
        .next()
        .map_or(0, |(byte, separator)| byte + separator.len())
}

/// The content and the byte after its separator. A final separator leaves
/// a real empty paragraph. CRLF counts as one separator.
pub(crate) fn lines(text: &str) -> impl Iterator<Item = (Range<usize>, usize)> + Clone + '_ {
    let mut start = 0;
    text.match_indices(is_break)
        .chain(std::iter::once((text.len(), "")))
        .filter_map(move |(at, separator)| {
            if at < start {
                return None; // The LF of a CRLF.
            }
            let content = start..at;
            start = at + separator.len();
            if separator == "\r" && text[start..].starts_with('\n') {
                start += 1;
            }
            Some((content, start))
        })
}

/// Include the separators carrying the selected paragraphs' styles. Ending
/// exactly at the start of the next paragraph leaves that paragraph alone.
pub(super) fn selected(text: &str, selection: Range<usize>) -> Range<usize> {
    let first = start(text, selection.start);
    let end = selection.end;
    if !selection.is_empty() && text[..end].ends_with(is_break) {
        return first..end;
    }
    let (_, after) = lines(&text[end..]).next().unwrap();
    first..end + after
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_strong_character_skips_the_contents_of_inline_isolates() {
        let text = "123 Ada 42 موعد";
        let rest = outside_isolates(text, 0..text.len(), [4..7, 8..10].into_iter());
        assert_eq!(rest, "123   موعد");
        assert!(ParagraphDirection::Auto.rtl(&rest));
        let range = 5..text.len();
        let rest = outside_isolates(text, range, std::iter::once(4..7));
        assert_eq!(rest, " 42 موعد");
    }

    #[test]
    fn editable_direction_remains_automatic_and_outgoing_direction_is_resolved() {
        let auto = ParagraphDirection::Auto;
        let sample = "123 موعد";
        assert_eq!(auto.html(sample, HtmlPurpose::Editable), r#" dir="auto""#);
        assert_eq!(auto.html(sample, HtmlPurpose::Outgoing), r#" dir="rtl""#);
        for purpose in [HtmlPurpose::Editable, HtmlPurpose::Outgoing] {
            assert_eq!(auto.html("Ada", purpose), "");
            assert_eq!(
                ParagraphDirection::Ltr.html(sample, purpose),
                r#" dir="ltr""#
            );
            assert_eq!(
                ParagraphDirection::Rtl.html("Ada", purpose),
                r#" dir="rtl""#
            );
        }
    }

    #[test]
    fn inherited_logical_alignment_resolves_after_direction_on_the_child() {
        let mut parent = HtmlParagraph::default();
        parent.attributes(Some("RTL"), Some("start"));
        let first = parent.resolve("Ada");
        assert_eq!(first.direction, ParagraphDirection::Rtl);
        assert_eq!(first.align, Alignment::Auto);
        let css = "text-align: end; direction: LTR !important;";
        let child = parent.saved(None, None, Some(css)).unwrap();
        assert_eq!(child.resolve("موعد").align, Alignment::Right);
        assert_eq!(child.resolve("موعد").direction, ParagraphDirection::Ltr);
        let automatic = parent.pasted(Some("auto"), None, Some("text-align:end"));
        assert_eq!(automatic.resolve("123 موعد").align, Alignment::Left);
        assert_eq!(automatic.resolve("123 Ada").align, Alignment::Right);
        assert_eq!(automatic.resolve("123").align, Alignment::Right);
        // A page's own left or right is a choice only on the far side.
        for (side, text, pasted) in [
            ("left", "Ada", "auto"),
            ("right", "Ada", "right"),
            ("center", "Ada", "center"),
            ("left", "موعد", "left"),
            ("right", "موعد", "auto"),
        ] {
            let css = format!("text-align:{side}");
            let page = HtmlParagraph::default().pasted(None, None, Some(&css));
            assert_eq!(page.resolve(text).align.name(), side, "{text}");
            assert_eq!(
                page.resolve_pasted(text).align.name(),
                pasted,
                "{side} {text}"
            );
        }
        assert_eq!(parent.resolve("Ada"), first);
        assert!(
            parent
                .saved(None, Some("left"), Some("text-align:right"))
                .is_none()
        );
        assert!(
            parent
                .saved(None, None, Some("text-align:justify"))
                .is_none()
        );
    }

    #[test]
    fn invalid_or_lower_priority_declarations_cannot_redirect_a_paragraph() {
        let parent = HtmlParagraph::default().pasted(Some("rtl"), Some("end"), None);
        let css = r#"font-family:'x;direction:rtl;';direction:ltr !IMPORTANT;direction:rtl;text-align:start!important;text-align:end"#;
        let pasted = parent.pasted(None, None, Some(css));
        assert_eq!(
            pasted.resolve("موعد"),
            ParagraphStyle {
                direction: ParagraphDirection::Ltr,
                align: Alignment::Auto
            }
        );
        let saved = parent
            .saved(
                Some("ltr"),
                None,
                Some("direction:inherit;text-align:inherit"),
            )
            .unwrap();
        assert_eq!(saved, parent);
        let css = r#"background:url('data:text/plain;direction:ltr;'); direction:ltr junk"#;
        assert_eq!(parent.pasted(None, None, Some(css)), parent);
        assert!(parent.saved(None, None, Some(css)).is_none());
    }

    #[test]
    fn selections_and_carets_use_the_same_complete_breaks() {
        for separator in ["\r\n", "\u{2029}", "\n", "\r", "\u{85}"] {
            let text = format!("אב{separator}Ada{separator}{separator}好{separator}");
            let second = text.find("Ada").unwrap();
            let third = second + 3 + separator.len();
            let fourth = text.find('好').unwrap();
            let end = text.len();
            let ranges = lines(&text).collect::<Vec<_>>();
            assert_eq!(ranges.len(), 5);
            for (content, after) in ranges {
                for pos in content.clone().chain([content.end]) {
                    if text.is_char_boundary(pos) {
                        assert_eq!(selected(&text, pos..pos), content.start..after);
                    }
                }
            }
            assert_eq!(selected(&text, 2..second), 0..second);
            assert_eq!(selected(&text, 2..second + 1), 0..third);
            assert_eq!(selected(&text, second..fourth), second..fourth);
            assert_eq!(selected(&text, third..end), third..end);
            assert_eq!(selected(&text, end..end), end..end);
        }
        assert_eq!(selected("", 0..0), 0..0);
    }

    #[test]
    fn delete_removes_a_cluster_and_backspace_what_was_typed_last() {
        // Each cluster with what the first Backspace after it leaves.
        for (unit, left) in [
            ("a", ""),
            ("e\u{301}", "e"),
            ("\u{628}\u{651}\u{650}", "\u{628}\u{651}"),
            ("\u{5e9}\u{5c1}\u{5b8}", "\u{5e9}\u{5c1}"),
            ("ค\u{e48}", "ค"),
            ("नि", "न"),
            ("葛\u{e0100}", ""),
            ("👩🏽‍💻", ""),
            ("🇪🇬", ""),
            ("1\u{fe0f}\u{20e3}", ""),
            ("☎\u{fe0e}", ""),
            ("🏴\u{e0067}\u{e0062}\u{e007f}", ""),
            ("\r\n", ""),
            ("\n", ""),
        ] {
            assert!(unit.starts_with(left));
            let text = format!("א{unit}x");
            let start = "א".len();
            let end = start + unit.len();
            assert_eq!(deletion(&text, start..start, false), start..end, "{unit:?}");
            assert_eq!(
                deletion(&text, end..end, true),
                start + left.len()..end,
                "{unit:?}"
            );
            assert_eq!(deletion(&text, start..end, true), start..end, "{unit:?}");
            // From inside the cluster, Delete still removes all of it and
            // Backspace only a character before the caret.
            for (at, _) in unit.char_indices().skip(1) {
                let at = start + at;
                assert_eq!(deletion(&text, at..at, false), start..end, "{unit:?}");
                let removed = deletion(&text, at..at, true);
                assert!(
                    removed == (start..end) || removed.end == at && removed.start >= start,
                    "{unit:?}: {removed:?}"
                );
            }
        }
        assert_eq!(deletion("א", 0..0, true), 0..0);
        assert_eq!(deletion("א", 2..2, false), 2..2);
    }

    #[test]
    fn adjacent_breaks_are_disambiguated_by_the_caret() {
        let before = "א\nB";
        let after = "א\n\nB";
        assert_eq!(edit_at_caret(before, after, 3), Some((2, 2, 3)));
        assert_eq!(edit_at_caret(before, after, 4), Some((3, 3, 4)));
        assert_eq!(edit_at_caret(after, before, 2), Some((2, 3, 2)));
        assert_eq!(edit_at_caret(after, before, 3), Some((3, 4, 3)));
        assert_eq!(edit_at_caret(before, after, 0), None);
        assert_eq!(edit_at_caret(before, "א\nC", 4), None);
    }

    #[test]
    fn direction_and_alignment_commands_are_independent() {
        for alignment in [
            Alignment::Auto,
            Alignment::Left,
            Alignment::Center,
            Alignment::Right,
        ] {
            assert_eq!(Alignment::from_name(alignment.name()), Some(alignment));
        }
        assert_eq!(Alignment::from_name("rtl"), None);
        assert_eq!(ParagraphDirection::from_name("left"), None);
        assert_eq!(
            ParagraphDirection::from_name("auto"),
            Some(ParagraphDirection::Auto)
        );
        assert_eq!(
            ParagraphDirection::from_name("ltr"),
            Some(ParagraphDirection::Ltr)
        );
        assert_eq!(
            ParagraphDirection::from_name("rtl"),
            Some(ParagraphDirection::Rtl)
        );
    }
}
