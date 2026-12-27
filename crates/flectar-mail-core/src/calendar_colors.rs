//! The colors of calendars: those to choose from, the one a calendar without
//! a color gets, and Google's.

/// The colors to choose from, which are Google Calendar's. Calendars without
/// a color get them in this order, in which neighbors look different.
pub const PALETTE: [&str; 24] = [
    "#4285f4", "#f4511e", "#0b8043", "#8e24aa", "#f6bf26", "#009688", "#d81b60", "#795548",
    "#3f51b5", "#7cb342", "#e67c73", "#039be5", "#ef6c00", "#9e69af", "#e4c441", "#616161",
    "#d50000", "#33b679", "#7986cb", "#f09300", "#ad1457", "#c0ca33", "#b39ddb", "#a79b8e",
];

/// The color of the events in no calendar, which are on this device alone.
pub const ON_THIS_DEVICE: &str = PALETTE[0];

/// The color for a calendar that has none, while the others have `taken`:
/// the first that no other has yet, or else the one the fewest have.
pub(crate) fn unused(taken: &[String]) -> &'static str {
    PALETTE
        .into_iter()
        .min_by_key(|color| taken.iter().filter(|other| other == color).count())
        .expect("the palette has colors")
}

/// Google's calendar colors by their `colorId`, which counts from 1: what
/// the Calendar API says (its `colors.get`), and what Google's pages draw.
/// People can choose Google's "classic" colors there, which are the API's,
/// instead of its "modern" ones, which are these. The API doesn't say which
/// they chose. The pairs are those in the documentation of Google Calendar
/// Simple API
/// (<https://github.com/kuzmoyev/google-calendar-simple-api>,
/// docs/source/colors.rst), which is under the MIT License in
/// LICENSES/Google-Calendar-Simple-API-MIT.txt.
const GOOGLE: [(&str, &str); 24] = [
    ("#ac725e", "#795548"),
    ("#d06b64", "#e67c73"),
    ("#f83a22", "#d50000"),
    ("#fa573c", "#f4511e"),
    ("#ff7537", "#ef6c00"),
    ("#ffad46", "#f09300"),
    ("#42d692", "#009688"),
    ("#16a765", "#0b8043"),
    ("#7bd148", "#7cb342"),
    ("#b3dc6c", "#c0ca33"),
    ("#fbe983", "#e4c441"),
    ("#fad165", "#f6bf26"),
    ("#92e1c0", "#33b679"),
    ("#9fe1e7", "#039be5"),
    ("#9fc6e7", "#4285f4"),
    ("#4986e7", "#3f51b5"),
    ("#9a9cff", "#7986cb"),
    ("#b99aff", "#b39ddb"),
    ("#c2c2c2", "#616161"),
    ("#cabdbf", "#a79b8e"),
    ("#cca6ac", "#ad1457"),
    ("#f691b2", "#d81b60"),
    ("#cd74e6", "#8e24aa"),
    ("#a47ae2", "#9e69af"),
];

/// The color Google draws for the one its API says. One that the user mixed
/// at Google is in no list and stays as it is.
pub(crate) fn google_drawn(said: &str) -> &str {
    GOOGLE
        .iter()
        .find(|(old, _)| old.eq_ignore_ascii_case(said))
        .map_or(said, |&(_, drawn)| drawn)
}

/// Google's `colorId` for a color it draws.
pub(crate) fn google_id(color: &str) -> Option<usize> {
    GOOGLE
        .iter()
        .position(|(_, drawn)| *drawn == color)
        .map(|index| index + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_calendar_without_a_color_gets_one_no_other_has() {
        let mut taken = vec![PALETTE[0].to_owned(), "#123456".to_owned()];
        assert_eq!(unused(&taken), PALETTE[1]);
        for _ in 1..PALETTE.len() {
            let color = unused(&taken);
            assert!(!taken.iter().any(|other| other == color), "{color}");
            taken.push(color.to_owned());
        }
        // All are taken, so the next is one that a single calendar has.
        assert_eq!(unused(&taken), PALETTE[0]);
        taken.push(PALETTE[0].to_owned());
        assert_eq!(unused(&taken), PALETTE[1]);
    }

    #[test]
    fn google_has_every_color_to_choose_from() {
        let mut ids: Vec<_> = PALETTE
            .iter()
            .map(|color| google_id(color).unwrap())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, (1..=24).collect::<Vec<_>>());
        assert_eq!(google_id("#123456"), None);
        assert_eq!(google_drawn("#9FC6E7"), "#4285f4");
        for color in PALETTE.into_iter().chain(["#123456"]) {
            assert_eq!(google_drawn(color), color);
        }
    }
}
