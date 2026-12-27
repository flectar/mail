//! The parts of a contact's name in the N property of a vCard (RFC 6350
//! section 6.2.2, RFC 9554 section 2.2): reading them, and writing only the
//! ones an edit changed.

use super::export::position_entry;
use super::import::{Jscomp, Structure, jscomps_valid, n_copies, parse_jscomps};
use super::{Card, values};
use crate::carddav::vcard::split_escaped;
use crate::jsconvert::line::{Line, Param, parse_line, structured, text, write_line};
use crate::jsconvert::patch;
use crate::models::ContactName;
use serde_json::Value;

const SURNAME: usize = 0;
const GIVEN: usize = 1;
const MIDDLE: usize = 2;
const PREFIX: usize = 3;
const SUFFIX: usize = 4;
const SURNAME2: usize = 5;
const GENERATION: usize = 6;

/// The components every N has. The two after them are only in a vCard 4.0
/// that keeps a second surname or a generation apart.
const COMPONENTS: usize = 5;

fn is_empty(value: &str) -> bool {
    value.trim().is_empty()
}

fn parts(components: &[Vec<String>]) -> ContactName {
    // A second surname and a generation are in the name twice, the other
    // time in the component older readers know. They count once.
    let copies = n_copies(components);
    let values = |position: usize| {
        components
            .get(position)
            .into_iter()
            .flatten()
            .enumerate()
            .filter(|(_, value)| !is_empty(value))
            .map(|(index, value)| ((position, index), value.trim()))
            .collect::<Vec<_>>()
    };
    let joined = |position: usize| {
        values(position)
            .into_iter()
            .filter(|(at, _)| !copies.contains(at))
            .map(|(_, value)| value)
            .collect::<Vec<_>>()
            .join(" ")
    };
    let suffixes = values(SUFFIX);
    let suffix = values(GENERATION)
        .into_iter()
        .filter(|(_, value)| suffixes.iter().all(|(_, other)| other != value))
        .chain(suffixes.iter().copied())
        .map(|(_, value)| value)
        .collect::<Vec<_>>()
        .join(", ");
    ContactName {
        prefix: joined(PREFIX),
        given: joined(GIVEN),
        middle: joined(MIDDLE),
        surname: joined(SURNAME),
        second_surname: joined(SURNAME2),
        suffix,
    }
}

/// The parts of the name in an unfolded N line.
pub(crate) fn read(line: &str) -> ContactName {
    parse_line(line)
        .map(|line| parts(&values::structured(&line.value)))
        .unwrap_or_default()
}

/// Which of the unfolded lines is the contact's own N. Others spell it for
/// another language or tell how it sounds (RFC 9554 section 4.6).
pub(crate) fn line_of<S: AsRef<str>>(lines: &[S]) -> Option<usize> {
    let names = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            let line = line.as_ref();
            // Most lines are something else, such as a long photo.
            let end = line.find([';', ':'])?;
            let name = line[..end].rsplit('.').next().unwrap_or_default();
            if !name.trim().eq_ignore_ascii_case("N") {
                return None;
            }
            Some((index, parse_line(line)?))
        })
        .filter(|(_, line)| !line.has_param("PHONETIC"))
        .collect::<Vec<_>>();
    names
        .iter()
        .find(|(_, line)| !line.has_param("LANGUAGE"))
        .or_else(|| names.first())
        .map(|(index, _)| *index)
}

fn single(value: &str) -> Vec<String> {
    Some(value.trim())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .into_iter()
        .collect()
}

fn suffixes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The value of an N for a card that has none yet.
pub(crate) fn value(name: &ContactName) -> String {
    let mut surnames = single(&name.surname);
    surnames.extend(single(&name.second_surname));
    structured(&[
        surnames,
        single(&name.given),
        single(&name.middle),
        single(&name.prefix),
        suffixes(&name.suffix),
    ])
}

/// An unfolded N line with the parts of `new`. A part that is the same
/// keeps its component as written, along with its place in the name
/// (JSCOMPS, RFC 9555 section 3.3.1) and how it sorts (SORT-AS, RFC 6350
/// section 5.9). `None` when no part changed.
pub(crate) fn edit(line: &str, new: &ContactName) -> Option<String> {
    let mut line = parse_line(line)?;
    let before = values::structured(&line.value);
    let old = parts(&before);
    let mut edits = Vec::<(usize, Vec<String>)>::new();
    for (position, old, new) in [
        (GIVEN, &old.given, &new.given),
        (MIDDLE, &old.middle, &new.middle),
        (PREFIX, &old.prefix, &new.prefix),
    ] {
        if old != new.trim() {
            edits.push((position, single(new)));
        }
    }
    let copies = n_copies(&before);
    let own = |position: usize| {
        before
            .get(position)
            .into_iter()
            .flatten()
            .enumerate()
            .filter(|(index, value)| !is_empty(value) && !copies.contains(&(position, *index)))
            .map(|(_, value)| value.clone())
            .collect::<Vec<_>>()
    };
    let surname_changed = old.surname != new.surname.trim();
    let second_changed = old.second_surname != new.second_surname.trim();
    if surname_changed || second_changed {
        let mut surnames = if surname_changed {
            single(&new.surname)
        } else {
            own(SURNAME)
        };
        let second = if second_changed {
            single(&new.second_surname)
        } else {
            own(SURNAME2)
        };
        surnames.extend(second.iter().cloned());
        edits.push((SURNAME, surnames));
        // Only a card that has a second surname takes one.
        if second_changed && before.len() > SURNAME2 {
            edits.push((SURNAME2, second));
        }
    }
    if old.suffix != new.suffix.trim() {
        let (was, now) = (suffixes(&old.suffix), suffixes(&new.suffix));
        let generations = own(GENERATION);
        let is_generation = |value: &String| generations.iter().any(|other| other.trim() == value);
        // One written over a generation is a generation too.
        let still = now
            .iter()
            .enumerate()
            .filter(|(index, value)| {
                is_generation(value)
                    || (was.len() == now.len() && was.get(*index).is_some_and(is_generation))
            })
            .map(|(_, value)| value.clone())
            .collect::<Vec<_>>();
        edits.push((SUFFIX, now));
        if !generations.is_empty() {
            edits.push((GENERATION, still));
        }
    }
    if edits.is_empty() {
        return None;
    }

    let mut components = split_escaped(&line.value, ';')
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut after = before.clone();
    let length = components.len().max(COMPONENTS);
    components.resize(length, String::new());
    after.resize(length, Vec::new());
    for (position, values) in &edits {
        components[*position] = values.iter().map(|v| text(v)).collect::<Vec<_>>().join(",");
        after[*position] = values.clone();
    }
    line.value = components.join(";");
    let edited = edits
        .iter()
        .map(|(position, _)| *position)
        .collect::<Vec<_>>();
    line.params = std::mem::take(&mut line.params)
        .into_iter()
        .filter_map(|param| match param.name.as_str() {
            "JSCOMPS" => reordered(&param.text(), &before, &after, &edited)
                .map(|value| Param::new("JSCOMPS", value)),
            "SORT-AS" => sorted(&param, &edited),
            _ => Some(param),
        })
        .collect();
    Some(write_line(&line))
}

/// SORT-AS without the keys of the edited components.
fn sorted(param: &Param, edited: &[usize]) -> Option<Param> {
    let mut keys = param
        .values
        .iter()
        .flat_map(|value| value.split(','))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    for position in edited {
        if let Some(key) = keys.get_mut(*position) {
            key.clear();
        }
    }
    while keys.last().is_some_and(|key| is_empty(key)) {
        keys.pop();
    }
    (!keys.is_empty()).then(|| Param {
        name: "SORT-AS".into(),
        values: keys,
    })
}

/// JSCOMPS for the edited components: a value keeps the place of the one it
/// replaces, a removed one takes a separator along, and an added one goes
/// where such a name has it, a suffix after a comma. `None` when it fits the
/// name no more.
fn reordered(
    jscomps: &str,
    before: &[Vec<String>],
    after: &[Vec<String>],
    edited: &[usize],
) -> Option<String> {
    let (separator, mut entries) = parse_jscomps(jscomps)?;
    if !jscomps_valid(&entries, before, Structure::N) {
        return None;
    }
    let place = |entries: &[Jscomp], position: usize| {
        entries
            .iter()
            .position(|entry| matches!(entry, Jscomp::Position(other, _) if *other == position))
    };
    let surname_first = match (place(&entries, SURNAME), place(&entries, GIVEN)) {
        (Some(surname), Some(given)) => surname < given,
        _ => false,
    };
    let order = if surname_first {
        [PREFIX, SURNAME, SURNAME2, GIVEN, MIDDLE, GENERATION, SUFFIX]
    } else {
        [PREFIX, GIVEN, MIDDLE, SURNAME, SURNAME2, GENERATION, SUFFIX]
    };
    let rank = |position: usize| order.iter().position(|other| *other == position);
    let copies = n_copies(after);
    for &position in order.iter().filter(|position| edited.contains(position)) {
        let mut values = after
            .get(position)
            .into_iter()
            .flatten()
            .enumerate()
            .filter(|(index, value)| !value.is_empty() && !copies.contains(&(position, *index)))
            .map(|(index, _)| Jscomp::Position(position, index));
        let mut at = 0;
        let mut last = None;
        while at < entries.len() {
            if !matches!(entries[at], Jscomp::Position(other, _) if other == position) {
                at += 1;
                continue;
            }
            if let Some(value) = values.next() {
                entries[at] = value;
                last = Some(at);
                at += 1;
                continue;
            }
            entries.remove(at);
            if matches!(entries.get(at), Some(Jscomp::Separator(_))) {
                entries.remove(at);
            } else if at > 0 && matches!(entries[at - 1], Jscomp::Separator(_)) {
                entries.remove(at - 1);
                at -= 1;
            }
        }
        let next = last
            .or_else(|| {
                entries.iter().rposition(|entry| {
                    matches!(entry, Jscomp::Position(other, _) if rank(*other) < rank(position))
                })
            })
            .map_or(0, |index| index + 1);
        let comma = (next > 0 && matches!(position, SUFFIX | GENERATION))
            .then(|| Jscomp::Separator(", ".into()));
        let added = values
            .flat_map(|value| comma.clone().into_iter().chain([value]))
            .collect::<Vec<_>>();
        entries.splice(next..next, added);
    }
    if !jscomps_valid(&entries, after, Structure::N) {
        return None;
    }
    let first = separator.map_or_else(String::new, |separator| format!("s,{}", text(&separator)));
    Some(
        std::iter::once(first)
            .chain(entries.into_iter().map(|entry| match entry {
                Jscomp::Position(position, index) => position_entry(position, index),
                Jscomp::Separator(separator) => format!("s,{}", text(&separator)),
            }))
            .collect::<Vec<_>>()
            .join(";"),
    )
}

/// The full name an unfolded N line stands for on its own, as this app
/// derives one (RFC 9555 section 3.1).
pub(crate) fn derived(line: &str) -> Option<String> {
    let line = parse_line(line)?;
    let card = super::from_vcard(&format!(
        "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:name\r\nFN:\r\n{}\r\nEND:VCARD\r\n",
        write_line(&Line {
            group: None,
            ..line
        })
    ))
    .ok()?;
    Some(super::export::derived_full_name(
        card.get("name")?.as_object()?,
    ))
}

/// JSPROP lines (RFC 9555 section 3.2.1) for what the name in `before` holds
/// besides its N, as far as an edit that made the vCard `after` left it as
/// it was: how the same parts sound, and members other apps added.
pub(crate) fn kept(before: &str, after: &str) -> Vec<String> {
    let name = |document: &str| match super::from_vcard(document).ok()?.remove("name") {
        Some(Value::Object(name)) => Some(name),
        _ => None,
    };
    let (Some(before), Some(after)) = (name(before), name(after)) else {
        return Vec::new();
    };
    let same = |a: &Value, b: &Value| a["kind"] == b["kind"] && a["value"] == b["value"];
    let list = |name: &Card| {
        name.get("components")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut old = list(&before);
    let mut components = list(&after);
    for component in &mut components {
        let Some(index) = old.iter().position(|other| same(other, component)) else {
            continue;
        };
        if let (Value::Object(old), Value::Object(component)) = (old.remove(index), component) {
            for (member, value) in old {
                component.entry(member).or_insert(value);
            }
        }
    }
    let sounds = components
        .iter()
        .any(|component| component.get("phonetic").is_some());
    let mut kept = after.clone();
    if !components.is_empty() {
        kept.insert("components".into(), Value::Array(components));
    }
    for (member, value) in before {
        let left = match member.as_str() {
            // These go with FN and N.
            "components" | "defaultSeparator" | "full" | "isOrdered" | "sortAs" | "vCardParams" => {
                false
            }
            "phoneticScript" | "phoneticSystem" => sounds,
            _ => true,
        };
        if left {
            kept.entry(member).or_insert(value);
        }
    }
    let root = |name: Card| Value::Object(Card::from_iter([("name".to_owned(), name.into())]));
    let kept = root(kept);
    patch::writable_patches(patch::diff(&kept, &root(after)), &kept)
        .into_iter()
        .map(|(path, value)| {
            write_line(
                &Line::new("JSPROP", text(&value.to_string())).with("JSPTR", patch::jsptr(&path)),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edited(line: &str, change: impl FnOnce(&mut ContactName)) -> String {
        let mut name = read(line);
        change(&mut name);
        edit(line, &name).unwrap_or_else(|| line.to_owned())
    }

    #[test]
    fn an_edit_writes_only_the_part_it_changed() {
        let line = "item1.N;X-KEEP=1:de la Cruz,Sol;Ana;María,Luz;Dr.,Prof.;PhD";
        let name = read(line);
        assert_eq!(name.surname, "de la Cruz Sol");
        assert_eq!(name.middle, "María Luz");
        assert_eq!(name.prefix, "Dr. Prof.");
        assert_eq!(edit(line, &name), None);
        assert_eq!(
            edited(line, |name| name.given = "Eva; Ana".into()),
            "item1.N;X-KEEP=1:de la Cruz,Sol;Eva\\; Ana;María,Luz;Dr.,Prof.;PhD"
        );
        assert_eq!(
            edited(line, |name| name.suffix = "MD, PhD".into()),
            "item1.N;X-KEEP=1:de la Cruz,Sol;Ana;María,Luz;Dr.,Prof.;MD,PhD"
        );
        // An N of fewer components is filled up.
        assert_eq!(
            edited("N:King;Ada", |name| name.prefix = "Dr.".into()),
            "N:King;Ada;;Dr.;"
        );
    }

    #[test]
    fn a_second_surname_and_a_generation_show_once_and_change_in_both_places() {
        let line = "N:García,López;Ana;;;Jr.,PhD;López;Jr.";
        let name = read(line);
        assert_eq!(name.surname, "García");
        assert_eq!(name.second_surname, "López");
        assert_eq!(name.suffix, "Jr., PhD");
        assert_eq!(
            edited(line, |name| name.second_surname = "Ruiz".into()),
            "N:García,Ruiz;Ana;;;Jr.,PhD;Ruiz;Jr."
        );
        assert_eq!(
            edited(line, |name| name.surname = "Vega".into()),
            "N:Vega,López;Ana;;;Jr.,PhD;López;Jr."
        );
        assert_eq!(
            edited(line, |name| name.suffix = "III, PhD".into()),
            "N:García,López;Ana;;;III,PhD;López;III"
        );
        assert_eq!(
            edited(line, |name| name.suffix = "PhD".into()),
            "N:García,López;Ana;;;PhD;López;"
        );
        assert_eq!(
            edited(line, |name| name.second_surname.clear()),
            "N:García;Ana;;;Jr.,PhD;;Jr."
        );
        // A generation that is missing among the suffixes shows as well.
        assert_eq!(read("N:King;Ada;;;PhD;;Jr.").suffix, "Jr., PhD");
    }

    #[test]
    fn the_order_and_sort_keys_of_the_other_parts_stay() {
        let line = "N;SORT-AS=\"King,Ada\";JSCOMPS=\";0;s,\\, ;1\":van King;Ada;;;";
        assert_eq!(
            edited(line, |name| name.given = "Eva".into()),
            "N;SORT-AS=King;JSCOMPS=\";0;s,\\, ;1\":van King;Eva;;;"
        );
        assert_eq!(
            edited(line, |name| name.surname = "Lovelace".into()),
            "N;SORT-AS=,Ada;JSCOMPS=\";0;s,\\, ;1\":Lovelace;Ada;;;"
        );
        assert_eq!(
            edited(line, |name| name.middle = "Augusta".into()),
            "N;SORT-AS=King,Ada;JSCOMPS=\";0;s,\\, ;1;2\":van King;Ada;Augusta;;"
        );
        // A suffix comes after a comma, as in the full name beside it.
        let suffixed = edited("N;JSCOMPS=\";1;0\":King;Ada;;;", |name| {
            name.suffix = "Jr., PhD".into()
        });
        assert_eq!(
            suffixed,
            "N;JSCOMPS=\";1;0;s,\\, ;4;s,\\, ;4,1\":King;Ada;;;Jr.,PhD"
        );
        assert_eq!(derived(&suffixed).as_deref(), Some("Ada King, Jr., PhD"));
        assert_eq!(
            derived("N:King;Ada;;;Jr.,PhD").as_deref(),
            Some("Ada King, Jr., PhD")
        );
        // A removed part takes its separator along.
        assert_eq!(
            edited(line, |name| name.surname.clear()),
            "N;SORT-AS=,Ada;JSCOMPS=\";1\":;Ada;;;"
        );
        // Values of one component stay where they were.
        let line = "N;JSCOMPS=\"s, ;1;2;1,1;0\":King;Ada,Eva;May;;";
        assert_eq!(
            edited(line, |name| name.middle = "June".into()),
            "N;JSCOMPS=\"s, ;1;2;1,1;0\":King;Ada,Eva;June;;"
        );
        assert_eq!(
            edited(line, |name| name.given = "Zoe".into()),
            "N;JSCOMPS=\"s, ;1;2;0\":King;Zoe;May;;"
        );
        // One that never fit the name goes.
        assert_eq!(
            edited("N;JSCOMPS=\";0;1;2\":King;Ada;;;", |name| {
                name.given = "Eva".into()
            }),
            "N:King;Eva;;;"
        );
    }

    #[test]
    fn the_name_of_the_contact_is_not_how_it_sounds_or_in_another_language() {
        assert_eq!(
            line_of(&[
                "PHOTO:data:image/png;base64,AAAA",
                "NOTE:N",
                "N;ALTID=1;PHONETIC=ipa:x;y;;;",
                "N;ALTID=1;LANGUAGE=ja:王;伟;;;",
                "a.n;ALTID=1:Wang;Wei;;;",
            ]),
            Some(4)
        );
        assert_eq!(line_of(&["N;LANGUAGE=en:King;Ada;;;"]), Some(0));
        assert_eq!(line_of(&["FN:Ada"]), None);
    }
}
