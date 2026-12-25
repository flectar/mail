//! Finding text in the message being written, and replacing it, without
//! regard to upper and lower case.

use super::*;

/// The places in `text` that say `sought`.
fn places_of(text: &str, sought: &str) -> Vec<Range<usize>> {
    let sought: Vec<char> = sought.chars().flat_map(char::to_lowercase).collect();
    let mut places = Vec::new();
    // A placeholder stands for a picture, and no two are the same.
    if sought.is_empty() || sought.contains(&OBJECT_PLACEHOLDER) {
        return places;
    }
    let mut from = 0;
    for (at, _) in text.char_indices() {
        if at >= from
            && let Some(length) = length_said(&text[at..], &sought)
        {
            from = at + length;
            places.push(at..from);
        }
    }
    places
}

/// How much of the start of `text` says `sought`, if it starts with it.
fn length_said(text: &str, mut sought: &[char]) -> Option<usize> {
    for (at, character) in text.char_indices() {
        if sought.is_empty() {
            return Some(at);
        }
        for lower in character.to_lowercase() {
            sought = sought.strip_prefix(&[lower])?;
        }
    }
    sought.is_empty().then_some(text.len())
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
        let places = places_of(&self.text[selection.clone()], sought);
        if places
            .first()
            .is_some_and(|place| *place == (0..selection.len()))
        {
            self.replace_places(vec![selection], with);
        }
        self.find(sought, 0)
    }

    /// Puts `with` in every place that says `sought`, as one undoable edit.
    pub(crate) fn replace_all(&mut self, sought: &str, with: &str) {
        self.replace_places(places_of(&self.text, sought), with);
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
        document.replace_all("ann", "Eve$1");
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
        document.replace_all("a", "\u{fffc}c");
        assert_eq!(document.text(), "c\u{fffc}b");
    }
}
