//! Which way the interface reads, and lines it puts together itself, such as
//! a name with its address. A part can be written the other way around than
//! the line it's in, so each is kept apart from what is around it. Slint does
//! this for the values of translated texts (patches/slint-core/0061). Keep
//! these lines out of fields to edit, copied text and mail.

use crate::UiDirection;
use flectar_mail_core::{display, mime::without_bidi_controls};
use i_slint_core::mirroring::{set_right_to_left, track_direction};
use i_slint_core::translations::{follow_interface, isolate, set_text_direction};
use slint::SharedString;
use std::borrow::Cow;

/// Lets everything this thread shows read from right to left, or from left to
/// right. Each window has its own `ui`.
pub(crate) fn apply(ui: &UiDirection<'_>, right_to_left: bool) {
    set_text_direction(display::subject_right_to_left);
    ui.on_address_label(|address| match display::address(&address) {
        Cow::Borrowed(_) => address,
        Cow::Owned(label) => label.into(),
    });
    // A line that the interface already shows is made again.
    ui.on_person_label(|person| {
        track_direction();
        person_label(&person)
    });
    ui.on_join(|first, separator, second| {
        track_direction();
        join(&[&first, &second], &separator)
    });
    ui.on_unmarked(|text| match without_bidi_controls(&text) {
        Cow::Borrowed(_) => text,
        Cow::Owned(text) => text.into(),
    });
    ui.on_starts_far(|text| {
        track_direction();
        starts_far(&text)
    });
    ui.on_with_word(|text, at, word| with_word(&text, at, &word));
    set_right_to_left(right_to_left);
    ui.set_right_to_left(right_to_left);
}

/// How far from the left edge of `window` something of that width is, which
/// `.slint` code has at `x` from the side the interface starts at. The system
/// counts from the left in every language.
#[cfg_attr(mobile, allow(dead_code))]
pub(crate) fn from_the_left(window: &slint::Window, x: f32, width: f32) -> f32 {
    if i_slint_core::mirroring::is_right_to_left() {
        window.size().to_logical(window.scale_factor()).width - x - width
    } else {
        x
    }
}

/// The same direction for a part of AppKit's, which goes the way of the Mac's
/// language otherwise.
#[cfg(target_os = "macos")]
pub(crate) fn appkit() -> objc2_app_kit::NSUserInterfaceLayoutDirection {
    use objc2_app_kit::NSUserInterfaceLayoutDirection as Direction;
    if i_slint_core::mirroring::is_right_to_left() {
        Direction::RightToLeft
    } else {
        Direction::LeftToRight
    }
}

/// Whether a line of `text` starts on the side where the interface ends. One
/// without letters, such as a phone number, goes from left to right, and an
/// empty one starts where the interface does.
fn starts_far(text: &str) -> bool {
    use unicode_bidi::{Direction, get_base_direction};

    let right_to_left = display::subject_right_to_left(text)
        .unwrap_or_else(|| get_base_direction(text) == Direction::Rtl);
    !text.is_empty() && right_to_left != i_slint_core::mirroring::is_right_to_left()
}

/// `text` with a `word` in it that an input method is still at, `at` bytes from
/// its start.
fn with_word(text: &str, at: i32, word: &str) -> SharedString {
    let at = text.floor_char_boundary(usize::try_from(at).unwrap_or(0));
    slint::format!("{}{word}{}", &text[..at], &text[at..])
}

/// The parts of a line, such as a file's sender and subject, with `separator`
/// between them. It leaves out empty ones.
pub(crate) fn join(parts: &[&str], separator: &str) -> SharedString {
    let parts = parts
        .iter()
        .copied()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    if let [part] = parts[..] {
        return part.into();
    }
    let parts = parts.into_iter().map(isolate).collect::<Vec<_>>();
    follow_interface(parts.join(separator).into())
}

/// Where a folder is, as "Work / Plans", or "/Work / Plans" in Files.
pub(crate) fn path(path: &str) -> SharedString {
    let (start, names) = path.split_at(usize::from(path.starts_with('/')));
    let names = names.split(" / ").map(isolate).collect::<Vec<_>>();
    follow_interface(format!("{start}{}", names.join(" / ")).into())
}

/// Several people in a row, each by a name or an address.
pub(crate) fn people<'a>(people: impl Iterator<Item = &'a str> + Clone) -> SharedString {
    let row =
        display::people(people.clone()).unwrap_or_else(|| people.collect::<Vec<_>>().join(", "));
    follow_interface(row.into())
}

/// Several names in a row, such as those of labels.
pub(crate) fn list(names: impl IntoIterator<Item = impl AsRef<str>>) -> SharedString {
    let names = names.into_iter().collect::<Vec<_>>();
    join(&names.iter().map(AsRef::as_ref).collect::<Vec<_>>(), ", ")
}

/// Several addresses in a row.
pub(crate) fn addresses<'a>(addresses: impl Iterator<Item = &'a str>) -> SharedString {
    list(addresses.map(display::address))
}

/// Everyone in a recipient field, as it names them.
pub(crate) fn recipients(field: &str) -> SharedString {
    list(crate::recipient_field::recipient_entries(field).map(person_label))
}

/// Someone by a name, an address, or a name with an address after it, as in
/// "Ada <ada@example.com>".
pub(crate) fn person_label(person: &str) -> SharedString {
    let entry = person
        .strip_suffix('>')
        .and_then(|entry| entry.rsplit_once('<'));
    let Some((name, address)) = entry.filter(|(name, _)| !name.trim().is_empty()) else {
        return display::person(person).as_ref().into();
    };
    let (name, space) = name.split_at(name.trim_end().len());
    let name = display::label(name);
    let address = display::address(address);
    follow_interface(format!("{}{space}<{}>", isolate(&name), isolate(&address)).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_written_from_left_to_right_stay_as_they_are() {
        assert_eq!(
            join(&["Ada", "", "Plans (2)", "3"], " · "),
            "Ada · Plans (2) · 3"
        );
        assert_eq!(join(&["", "Plans"], " · "), "Plans");
        assert_eq!(join(&[""], " · "), "");
        for folder in ["", "Plans", "Work / Plans", "/", "/Work / Plans"] {
            assert_eq!(path(folder), folder);
        }
        assert_eq!(people(["Ada", "Bo"].into_iter()), "Ada, Bo");
        assert_eq!(
            addresses(["ada@example.com", "bo@example.com"].into_iter()),
            "ada@example.com, bo@example.com"
        );
        assert_eq!(
            recipients("\"Doe, Jane\" <jane@example.com>; bo@example.com,"),
            "\"Doe, Jane\" <jane@example.com>, bo@example.com"
        );
        for person in [
            "Ada",
            "ada@example.com",
            "Ada  <ada@example.com>",
            "\"Doe, Jane @ Berlin\" <jane@example.com>",
        ] {
            assert_eq!(person_label(person), person);
        }
    }

    #[test]
    fn a_part_from_right_to_left_stays_apart_from_the_rest() {
        assert_eq!(
            join(&["ליאור", "Plans (2)"], " · "),
            "\u{2068}ליאור\u{2069} · Plans (2)"
        );
        assert_eq!(
            path("/Work / עבודה / תוכניות"),
            "/Work / \u{2068}עבודה\u{2069} / \u{2068}תוכניות\u{2069}"
        );
        assert_eq!(
            people(["Ada", "ליאור"].into_iter()),
            "\u{2068}Ada\u{2069}, \u{2068}ליאור\u{2069}"
        );
        assert_eq!(
            person_label("ליאור (Ada)\u{202e} <ada@example.com>"),
            "\u{2068}ליאור (Ada)\u{2069} <ada@example.com>"
        );
        assert_eq!(
            addresses(["ada@example.com", "ada@גד"].into_iter()),
            "ada@example.com, \u{2066}ada@\u{2066}גד\u{2069}\u{2069}"
        );
        assert_eq!(
            recipients("ada@example.com, ליאור <lior@example.com>"),
            "ada@example.com, \u{2068}\u{2068}ליאור\u{2069} <lior@example.com>\u{2069}"
        );
        // One alone goes its own way.
        assert_eq!(join(&["ליאור", ""], " · "), "ליאור");
        assert_eq!(person_label("ליאור"), "ליאור");
        assert_eq!(
            person_label("ada@גד.הו"),
            "\u{2066}ada@\u{2066}גד\u{2069}.\u{2066}הו\u{2069}\u{2069}"
        );
    }

    #[test]
    fn a_text_starts_at_its_own_side() {
        const FROM_THE_LEFT: [&str; 3] = ["Notes ליאור", "+1 555", "•••"];
        assert!(starts_far("ליאור Q3"));
        assert!(starts_far("Re: ליאור Q3"));
        assert!(!FROM_THE_LEFT.into_iter().any(starts_far));
        // A word counts where an input method is at it.
        assert!(starts_far(&with_word("Re: Plans", 4, "ליאור ")));
        assert!(!starts_far(&with_word("Re: Plans", 9, " ליאור")));
        assert_eq!(with_word("Zoë", 3, "-"), "Zo-ë");
        assert!(!starts_far(""));
        i_slint_core::mirroring::with_direction(true, || {
            assert!(!starts_far("ליאור Q3"));
            assert!(!starts_far("Re: ליאור Q3"));
            assert!(FROM_THE_LEFT.into_iter().all(starts_far));
            assert!(!starts_far(""));
        });
    }

    #[test]
    fn lines_start_on_the_right_with_the_interface() {
        i_slint_core::mirroring::with_direction(true, || {
            assert_eq!(
                join(&["Ada", "ליאור"], " · "),
                "\u{200f}\u{2068}Ada\u{2069} · \u{2068}ליאור\u{2069}"
            );
            assert_eq!(
                person_label("Ada <ada@example.com>"),
                "\u{200f}\u{2068}Ada\u{2069} <\u{2068}ada@example.com\u{2069}>"
            );
            assert_eq!(person_label("Ada"), "Ada");
            assert_eq!(
                path("/Work / עבודה"),
                "\u{200f}/\u{2068}Work\u{2069} / \u{2068}עבודה\u{2069}"
            );
            assert_eq!(
                people(["Ada", "ליאור"].into_iter()),
                "\u{200f}\u{2068}Ada\u{2069}, \u{2068}ליאור\u{2069}"
            );
        });
    }
}
