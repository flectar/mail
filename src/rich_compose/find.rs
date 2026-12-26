//! Finding text in the message being written, and replacing it, without
//! regard to upper and lower case.

use super::*;
use crate::text_search::{self, Sought};

/// The places in `text` that say `sought`, but for what the composer itself puts before a
/// line: its indent, its list marker and its quote bar.
fn places_of(text: &str, sought: &str) -> Vec<Range<usize>> {
    let sought = Sought::new(sought);
    let mut places = Vec::new();
    for (line, _) in paragraph::lines(text) {
        let start = line.start + line_prefix_len(&text[line.clone()]);
        let says = &text[start..line.end];
        // A placeholder stands for a picture, and no two are the same.
        places.extend(
            text_search::places(says, says.char_indices(), &sought)
                .map(|place| start + place.start..start + place.end)
                .filter(|place| !text[place.clone()].contains(OBJECT_PLACEHOLDER)),
        );
    }
    places
}

/// What others wrote in `text`: quoted lines with the line above the first of them, which says
/// who wrote them, and all of a forwarded message.
fn words_of_others(text: &str) -> Vec<Range<usize>> {
    let mut others = Vec::new();
    // Each line above the one looked at, with whether it starts a paragraph.
    let mut above: Option<(Range<usize>, bool)> = None;
    for (line, _) in paragraph::lines(text) {
        let words = &text[line.clone()];
        let starts = above
            .as_ref()
            .is_none_or(|(above, _)| text[above.clone()].trim().is_empty());
        if starts && words.starts_with("---------- ") {
            others.push(line.start..text.len());
            break;
        }
        let is_quoted = words.starts_with('>')
            || block_prefix_text(words).is_some_and(|(kind, _)| kind == BlockKind::Quote);
        if is_quoted {
            if others.is_empty()
                && let Some((introduction, true)) = above
            {
                others.push(introduction);
            }
            others.push(line.clone());
        }
        above = Some((line, starts && !words.trim().is_empty()));
    }
    others
}

impl RichComposeDocument {
    /// Selects a place that says `sought`: the first after the selection for a `direction` over
    /// 0, the last before it under 0, and else the first from its start on. The search goes
    /// round at the ends. Gives the number of the place, from 1, and of all of them.
    pub(crate) fn find(&mut self, sought: &str, direction: i32) -> Option<(usize, usize)> {
        let places = places_of(&self.text, sought);
        let selection = self.selected_range();
        let index = match direction {
            ..0 => places
                .iter()
                .rposition(|place| place.end <= selection.start)
                .or(places.len().checked_sub(1)),
            0 => places
                .iter()
                .position(|place| place.start >= selection.start)
                .or(Some(0)),
            1.. => places
                .iter()
                .position(|place| place.start >= selection.end)
                .or(Some(0)),
        }?;
        let place = places.get(index)?;
        self.update_selection(to_i32(place.start), to_i32(place.end));
        Some((index + 1, places.len()))
    }

    /// Puts `with` in place of the selection if that says `sought`, as one undoable edit, and
    /// goes on to the next place, as [`Self::find`] does.
    pub(crate) fn replace_found(&mut self, sought: &str, with: &str) -> Option<(usize, usize)> {
        let selection = self.selected_range();
        if places_of(&self.text, sought).contains(&selection) {
            self.replace_places(vec![selection], with);
        }
        self.find(sought, 0)
    }

    /// Puts `with` in every place that says `sought`, as one undoable edit, and gives how many
    /// those were. What others wrote stays as they wrote it, and so does the `signature`.
    pub(crate) fn replace_all(
        &mut self,
        sought: &str,
        with: &str,
        signature: Option<Range<usize>>,
    ) -> usize {
        let mut places = places_of(&self.text, sought);
        for kept in words_of_others(&self.text).into_iter().chain(signature) {
            let first = places.partition_point(|place| place.end <= kept.start);
            let end = places.partition_point(|place| place.start < kept.end);
            places.drain(first..end.max(first));
        }
        let count = places.len();
        self.replace_places(places, with);
        count
    }

    /// The selected words, to look for more of them.
    pub(crate) fn selected_words(&self) -> Option<&str> {
        let words = &self.text[self.selected_range()];
        let is_one_line = !words.contains(|c| paragraph::is_break(c) || c == OBJECT_PLACEHOLDER);
        (!words.trim().is_empty() && is_one_line).then_some(words)
    }

    fn replace_places(&mut self, places: Vec<Range<usize>>, with: &str) {
        let (Some(first), Some(last)) = (places.first(), places.last()) else {
            return;
        };
        let range = first.start..last.end;
        let with = with_lf_line_breaks(with).replace(OBJECT_PLACEHOLDER, "");
        let pieces = places
            .into_iter()
            .map(|place| (place, with.clone()))
            .collect();
        self.replace_pieces(range, pieces, false);
    }

    pub(super) fn selected_range(&self) -> Range<usize> {
        let (start, end) = ordered(
            valid_offset(&self.text, self.selection.0),
            valid_offset(&self.text, self.selection.1),
        );
        start..end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(text: &str) -> RichComposeDocument {
        let mut document = RichComposeDocument::default();
        document.synchronize(text, 0, 0);
        document
    }

    fn selected(document: &RichComposeDocument) -> &str {
        let ComposeSelection { start, end } = document.selection();
        &document.text()[start as usize..end as usize]
    }

    #[test]
    fn case_is_ignored_for_accented_letters() {
        let mut document = written("Été and ÉTÉ, étage");
        assert_eq!(document.find("été", 0), Some((1, 2)));
        assert_eq!(selected(&document), "Été");
        assert_eq!(document.find("été", 1), Some((2, 2)));
        assert_eq!(selected(&document), "ÉTÉ");
        assert_eq!(document.find("été", 1), Some((1, 2)), "round again");
        assert_eq!(document.find("ÉTÉ", -1), Some((2, 2)), "and back");
        assert_eq!(document.find("hiver", 1), None);
        assert_eq!(document.find("", 1), None);
        assert_eq!(selected(&document), "ÉTÉ", "nothing found moves nothing");
    }

    #[test]
    fn replace_all_is_one_undo_step() {
        let text = "Ann, ann and Anna";
        let mut document = written(text);
        document.format("bold", text, 0, 3);
        assert_eq!(document.replace_all("ann", "Eve$1", None), 3);
        assert_eq!(document.text(), "Eve$1, Eve$1 and Eve$1a");
        document.update_selection(0, 5);
        assert!(
            document.active_marks().bold,
            "in the look of what it replaces"
        );
        document.update_selection(7, 12);
        assert!(!document.active_marks().bold);
        document.history("undo").unwrap();
        assert_eq!(document.text(), text);
        document.update_selection(0, 3);
        assert!(document.active_marks().bold);
    }

    #[test]
    fn one_replacement_goes_on_to_the_next_place() {
        let mut document = written("cat, Cat, cat");
        assert_eq!(document.replace_found("cat", "dog"), Some((1, 3)));
        assert_eq!(document.text(), "cat, Cat, cat", "it is only found first");
        assert_eq!(document.replace_found("cat", "catkin"), Some((2, 3)));
        assert_eq!(document.text(), "catkin, Cat, cat");
        assert_eq!(selected(&document), "Cat");
    }

    #[test]
    fn a_picture_is_never_found() {
        let mut document = written("a\u{fffc}b");
        assert_eq!(document.find("\u{fffc}", 0), None);
        document.replace_all("a", "\u{fffc}c", None);
        assert_eq!(document.text(), "c\u{fffc}b");
    }

    #[test]
    fn replace_all_leaves_what_others_wrote() {
        let reply = "Ann, see below.\n\nOn Friday Ann wrote:\n│ Ask Ann\nAnn did.\n│ Ann\n\nAnn";
        let mut document = written(reply);
        assert_eq!(document.replace_all("ann", "Eve", None), 3);
        assert_eq!(
            document.text(),
            "Eve, see below.\n\nOn Friday Ann wrote:\n│ Ask Ann\nEve did.\n│ Ann\n\nEve"
        );
        let place = document.text().find("Ask Ann").unwrap() + "Ask ".len();
        document.update_selection(to_i32(place), to_i32(place + 3));
        document.replace_found("ann", "Eve");
        assert!(document.text().contains("│ Ask Eve\n"), "one is replaced");

        let forward = "Ann\n\n---------- Forwarded message ---------\nFrom: Ann\n\nAnn";
        let mut document = written(forward);
        assert_eq!(document.replace_all("ann", "Eve", None), 1);
        assert_eq!(document.text(), forward.replacen("Ann", "Eve", 1));

        let mut document = written("On Friday Ann wrote:\n│ Ann\n\nHi Ann");
        assert_eq!(document.replace_all("ann", "Eve", None), 1);
        assert_eq!(document.text(), "On Friday Ann wrote:\n│ Ann\n\nHi Eve");
    }

    #[test]
    fn the_marker_of_a_line_is_never_found() {
        let text = "1. In 1. place\n\t2. b\n• a • b\n│ c│";
        let mut document = written(text);
        assert_eq!(document.find("1", 0), Some((1, 1)));
        assert_eq!(document.selection().start, 6);
        assert_eq!(document.find("2", 0), None);
        assert_eq!(document.find("\t", 0), None);
        assert_eq!(document.find("• ", 0), Some((1, 1)));
        assert_eq!(document.find("│", 0), Some((1, 1)));
        assert_eq!(document.replace_all("1. ", "", None), 1);
        assert_eq!(document.text(), "1. In place\n\t2. b\n• a • b\n│ c│");
    }

    #[test]
    fn an_accent_of_its_own_stays_with_its_letter() {
        let mut document = written("cafe\u{301} here");
        assert_eq!(document.replace_all("e", "a", None), 2);
        assert_eq!(document.text(), "cafe\u{301} hara");
    }

    /// The whole text is gone over once, however many places there are.
    #[test]
    fn thousands_of_places_change_with_their_formatting() {
        const PLACES: usize = 5_000;
        let line = "A cat and more words here\n";
        let text = line.repeat(PLACES);
        let mut document = written(&text);
        document.styles.clear();
        for index in 0..PLACES {
            let start = index * line.len();
            for (range, marks) in [
                (0..2, 0),
                (2..5, BOLD * u8::from(index % 2 == 0)),
                (5..line.len(), 0),
            ] {
                let range = start + range.start..start + range.end;
                let style = CharacterStyle {
                    marks,
                    ..CharacterStyle::default()
                };
                push_style_run(&mut document.styles, range, style);
            }
        }
        let runs = document.style_runs().len();
        let started = std::time::Instant::now();
        assert_eq!(document.replace_all("CAT", "lion", None), PLACES);
        let took = started.elapsed();
        println!("{PLACES} places among {runs} runs: {took:?}");
        // A pass for each place takes far longer.
        assert!(took < std::time::Duration::from_secs(10), "{took:?}");
        assert_eq!(document.text(), text.replace("cat", "lion"));
        assert_eq!(document.style_runs().len(), runs);
        for (index, bold) in [(0, true), (1, false), (PLACES - 2, true)] {
            let start = to_i32(index * (line.len() + 1) + 2);
            document.update_selection(start, start + 4);
            assert_eq!(selected(&document), "lion");
            assert_eq!(document.active_marks().bold, bold);
        }
        document.history("undo").unwrap();
        assert_eq!(document.text(), text);
    }
}
