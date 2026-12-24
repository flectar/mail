//! vCard to JSContact (RFC 9555 section 2).

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Map, Value, json};

use super::document::parse_card;
use super::values::{self, anniversary_date, jcard_property, offset_zone, utc_from_vcard};
use super::{Card, Error, VERSION, has_scheme, is_id, language_tag, patch};
use crate::carddav::vcard::{MAX_VCARD_BYTES, split_escaped, unescape};
use crate::jsconvert::line::{Line, Param};

/// Converts one vCard (version 3.0 or 4.0) to a JSContact Card.
pub fn from_vcard(input: &str) -> Result<Card, Error> {
    if input.len() > MAX_VCARD_BYTES {
        return Err(Error::new("vCard exceeds the size limit"));
    }
    from_vcard_unlimited(input)
}

/// [`from_vcard`] without the size limit, for vCards this module wrote:
/// a card's photo may make it larger than any vCard a server sends.
pub(super) fn from_vcard_unlimited(input: &str) -> Result<Card, Error> {
    let lines = parse_card(input)?;
    Ok(Import::new(&lines).run())
}

const CONTEXTS: u8 = 1;
const PREF: u8 = 2;
const LABEL: u8 = 4;
const MEDIA_TYPE: u8 = 8;

/// A vCard property that becomes an entry of an `Id[...]` map.
#[derive(Clone, Copy)]
pub(super) struct Entry {
    /// The map's path in the card, such as `emails` or
    /// `speakToAs/pronouns`.
    pub map: &'static str,
    /// The prefix of the keys this module makes up, as in RFC 9555's
    /// figures.
    pub prefix: &'static str,
    pub kind: Option<&'static str>,
    caps: u8,
}

impl Entry {
    /// What a property that is not an entry may carry: nothing.
    pub const NONE: Self = Self::new("", "", None, 0);

    const fn new(
        map: &'static str,
        prefix: &'static str,
        kind: Option<&'static str>,
        caps: u8,
    ) -> Self {
        Self {
            map,
            prefix,
            kind,
            caps,
        }
    }

    pub fn has_contexts(self) -> bool {
        self.caps & CONTEXTS != 0
    }

    pub fn has_pref(self) -> bool {
        self.caps & PREF != 0
    }

    pub fn has_label(self) -> bool {
        self.caps & LABEL != 0
    }

    pub fn has_media_type(self) -> bool {
        self.caps & MEDIA_TYPE != 0
    }

    fn path(self, key: &str) -> Vec<String> {
        self.map
            .split('/')
            .map(str::to_owned)
            .chain(std::iter::once(key.to_owned()))
            .collect()
    }
}

pub(super) fn entry(name: &str) -> Option<Entry> {
    const ALL: u8 = CONTEXTS | PREF | LABEL | MEDIA_TYPE;
    Some(match name {
        "EMAIL" => Entry::new("emails", "EMAIL", None, CONTEXTS | PREF | LABEL),
        "TEL" => Entry::new("phones", "PHONE", None, CONTEXTS | PREF | LABEL),
        "ADR" => Entry::new("addresses", "ADDR", None, CONTEXTS | PREF),
        "NICKNAME" => Entry::new("nicknames", "NICK", None, CONTEXTS | PREF),
        "ORG" => Entry::new("organizations", "ORG", None, CONTEXTS),
        "TITLE" => Entry::new("titles", "TITLE", Some("title"), 0),
        "ROLE" => Entry::new("titles", "TITLE", Some("role"), 0),
        "URL" => Entry::new("links", "LINK", None, ALL),
        "CONTACT-URI" => Entry::new("links", "CONTACT", Some("contact"), ALL),
        "PHOTO" => Entry::new("media", "PHOTO", Some("photo"), ALL),
        "LOGO" => Entry::new("media", "LOGO", Some("logo"), ALL),
        "SOUND" => Entry::new("media", "SOUND", Some("sound"), ALL),
        "IMPP" | "SOCIALPROFILE" => {
            Entry::new("onlineServices", "OS", None, CONTEXTS | PREF | LABEL)
        }
        "LANG" => Entry::new("preferredLanguages", "LANG", None, CONTEXTS | PREF),
        "PRONOUNS" => Entry::new("speakToAs/pronouns", "PRONOUNS", None, CONTEXTS | PREF),
        "BDAY" => Entry::new("anniversaries", "ANNIVERSARY", Some("birth"), 0),
        "DEATHDATE" => Entry::new("anniversaries", "ANNIVERSARY", Some("death"), 0),
        "ANNIVERSARY" => Entry::new("anniversaries", "ANNIVERSARY", Some("wedding"), 0),
        "EXPERTISE" => Entry::new("personalInfo", "PERSINFO", Some("expertise"), LABEL),
        "HOBBY" => Entry::new("personalInfo", "PERSINFO", Some("hobby"), LABEL),
        "INTEREST" => Entry::new("personalInfo", "PERSINFO", Some("interest"), LABEL),
        "NOTE" => Entry::new("notes", "NOTE", None, 0),
        "KEY" => Entry::new("cryptoKeys", "KEY", None, ALL),
        "CALADRURI" => Entry::new(
            "schedulingAddresses",
            "SCHEDULING",
            None,
            CONTEXTS | PREF | LABEL,
        ),
        "CALURI" => Entry::new("calendars", "CAL", Some("calendar"), ALL),
        "FBURL" => Entry::new("calendars", "FBURL", Some("freeBusy"), ALL),
        "SOURCE" => Entry::new("directories", "ENTRY", Some("entry"), ALL),
        "ORG-DIRECTORY" => Entry::new("directories", "DIRECTORY", Some("directory"), ALL),
        _ => return None,
    })
}

/// TEL TYPE values and the Phone features they become (RFC 9555 Table 3).
pub(super) const TEL_FEATURES: [(&str, &str); 8] = [
    ("cell", "mobile"),
    ("fax", "fax"),
    ("main-number", "main-number"),
    ("pager", "pager"),
    ("text", "text"),
    ("textphone", "textphone"),
    ("video", "video"),
    ("voice", "voice"),
];

/// N components by position (RFC 9555 Table 1, RFC 9554 section 2.2).
pub(super) const N_KINDS: [&str; 7] = [
    "surname",
    "given",
    "given2",
    "title",
    "credential",
    "surname2",
    "generation",
];

/// ADR components by position (RFC 9555 Table 2, RFC 9554 section 2.1).
pub(super) const ADR_KINDS: [&str; 18] = [
    "postOfficeBox",
    "apartment",
    "name",
    "locality",
    "region",
    "postcode",
    "country",
    "room",
    "apartment",
    "floor",
    "number",
    "name",
    "building",
    "block",
    "subdistrict",
    "district",
    "landmark",
    "direction",
];

/// The order of an ADR's values without JSCOMPS when it uses the RFC 9554
/// components: those of the extended and street components take their
/// place (RFC 9555 Figure 15).
const ADR_ORDER: [usize; 16] = [0, 7, 9, 8, 12, 10, 11, 13, 17, 16, 14, 15, 3, 4, 5, 6];

#[derive(Clone, Copy, PartialEq)]
enum Role {
    /// A property without alternatives.
    Lone,
    /// The property that alternatives (ALTID) localize.
    Base,
    /// A localized alternative of the base.
    Alternate,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Structure {
    N,
    Adr,
}

/// An entry of JSCOMPS (RFC 9555 section 3.3.1).
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Jscomp {
    Position(usize, usize),
    Separator(String),
}

/// The default separator and entries of a JSCOMPS value.
pub(super) fn parse_jscomps(text: &str) -> Option<(Option<String>, Vec<Jscomp>)> {
    let entries = split_escaped(text, ';');
    if entries.len() < 2 {
        return None;
    }
    let default = match entries[0] {
        "" => None,
        first => Some(unescape(first.strip_prefix("s,")?)),
    };
    let mut parsed = Vec::with_capacity(entries.len() - 1);
    for entry in &entries[1..] {
        if let Some(verbatim) = entry.strip_prefix("s,") {
            parsed.push(Jscomp::Separator(unescape(verbatim)));
            continue;
        }
        let (position, index) = entry.split_once(',').unwrap_or((entry, "0"));
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if !digits(position) || !digits(index) {
            return None;
        }
        parsed.push(Jscomp::Position(
            position.parse().ok()?,
            index.parse().ok()?,
        ));
    }
    Some((default, parsed))
}

/// Whether JSCOMPS entries fit a structured value: every position names
/// a value, and each value is named once (RFC 9555 section 3.3.1).
pub(super) fn jscomps_valid(
    entries: &[Jscomp],
    components: &[Vec<String>],
    structure: Structure,
) -> bool {
    let value = |position: usize, index: usize| {
        components
            .get(position)
            .and_then(|values| values.get(index))
            .filter(|value| !value.is_empty())
    };
    let mut seen = HashSet::new();
    for entry in entries {
        if let Jscomp::Position(position, index) = entry
            && (value(*position, *index).is_none() || !seen.insert((*position, *index)))
        {
            return false;
        }
    }
    seen.len() == counted_values(components, structure) && !seen.is_empty()
}

fn non_empty(values: Option<&Vec<String>>) -> impl Iterator<Item = &String> {
    values
        .into_iter()
        .flatten()
        .filter(|value| !value.is_empty())
}

/// The N components that repeat others for older readers: secondary
/// surnames at the end of the family name, and generations in the
/// honorific suffixes (RFC 9554 section 2.2). Each designated value
/// cancels one equal value, so a surname that equals a secondary surname
/// still counts.
pub(super) fn n_copies(components: &[Vec<String>]) -> HashSet<(usize, usize)> {
    let mut copies = HashSet::new();
    for (copy, designated, from_end) in [(0, 5, true), (4, 6, false)] {
        let Some(values) = components.get(copy) else {
            continue;
        };
        for value in non_empty(components.get(designated)) {
            let mut matches = values
                .iter()
                .enumerate()
                .filter(|(index, other)| *other == value && !copies.contains(&(copy, *index)))
                .map(|(index, _)| index);
            let found = if from_end {
                matches.next_back()
            } else {
                matches.next()
            };
            if let Some(index) = found {
                copies.insert((copy, index));
            }
        }
    }
    copies
}

/// How many values JSCOMPS must name (RFC 9555 section 3.3.1): an N
/// value repeated for older readers counts once, and the street address
/// of an ADR in the RFC 9554 format does not count. Neither does its
/// extended address: RFC 9555 Table 2 has readers ignore it too, and
/// servers fill both next to JSCOMPS.
fn counted_values(components: &[Vec<String>], structure: Structure) -> usize {
    let new_adr = structure == Structure::Adr && uses_new_adr(components);
    let all: usize = components
        .iter()
        .enumerate()
        .filter(|(position, _)| !(new_adr && matches!(position, 1 | 2)))
        .map(|(_, values)| values.iter().filter(|value| !value.is_empty()).count())
        .sum();
    match structure {
        Structure::N => all - n_copies(components).len(),
        Structure::Adr => all,
    }
}

fn uses_new_adr(components: &[Vec<String>]) -> bool {
    components
        .iter()
        .skip(7)
        .any(|values| values.iter().any(|value| !value.is_empty()))
}

/// The positions of an ADR in the RFC 9554 format in the order RFC 9555
/// Figure 15 reads them, grouped as the extended and street address
/// components group them for older readers.
const ADR_GROUPS: [&[usize]; 7] = [
    &[0],
    &[7, 9, 8, 12],
    &[10, 11, 13, 17, 16, 14, 15],
    &[3],
    &[4],
    &[5],
    &[6],
];

/// Which of [`ADR_GROUPS`] the ADR value at `position` is in, the extended
/// and street address in that of the components they repeat.
fn adr_group(position: usize) -> usize {
    let position = match position {
        1 => 8,
        2 => 11,
        position => position,
    };
    ADR_GROUPS
        .iter()
        .position(|group| group.contains(&position))
        .unwrap_or(ADR_GROUPS.len() + position)
}

/// Where the property of an unfolded vCard line goes in the card it
/// converts to: the name, the keywords, or the entry its PROP-ID (RFC 9554
/// section 4.7) keys. `None` for a line that keys no entry.
pub(crate) fn converted_path(line: &str) -> Option<Vec<String>> {
    let line = crate::jsconvert::line::parse_line(line)?;
    match line.name.as_str() {
        "FN" => Some(vec!["name".into(), "full".into()]),
        "N" => Some(vec!["name".into()]),
        "CATEGORIES" => Some(vec!["keywords".into()]),
        name => {
            let id = line.param("PROP-ID")?.text();
            let entry = entry(name)?;
            is_id(&id).then(|| entry.path(&id))
        }
    }
}

/// The pointer of an unfolded JSPROP line (RFC 9555 section 3.2.1).
pub(crate) fn jsprop_pointer(line: &str) -> Option<Vec<String>> {
    let line = crate::jsconvert::line::parse_line(line)?;
    if line.name != "JSPROP" {
        return None;
    }
    Some(patch::tokens(&line.param("JSPTR")?.text()))
}

/// The text of an unfolded ADR line as one postal address, empty when the
/// line has none. A valid JSCOMPS orders the values and separates them
/// (RFC 9555 section 3.3.1). Where it names no separator, which RFC 9553
/// section 2.5.1.1 leaves to the client, values of one part of the address
/// take a space and the parts a comma, as without JSCOMPS: Stalwart orders
/// every address it stores and names no separators. Without one, the RFC
/// 9554 components stand in for the extended and street address that
/// repeat them, as when they convert (Table 2). An address without values
/// reads as its LABEL.
pub(crate) fn address_text(line: &str) -> String {
    let Some(line) = crate::jsconvert::line::parse_line(line) else {
        return String::new();
    };
    let parts = values::structured(&line.value);
    let ordered = line
        .param("JSCOMPS")
        .and_then(|param| parse_jscomps(&param.text()))
        .filter(|(_, entries)| jscomps_valid(entries, &parts, Structure::Adr));
    let text = if let Some((default, entries)) = ordered {
        let mut text = String::new();
        // The part of the address the last value is in, until a separator.
        let mut after: Option<usize> = None;
        for entry in &entries {
            match entry {
                Jscomp::Separator(separator) => {
                    text.push_str(separator);
                    after = None;
                }
                Jscomp::Position(position, index) => {
                    let part = adr_group(*position);
                    if let Some(before) = after {
                        let fallback = if before == part { " " } else { ", " };
                        text.push_str(default.as_deref().unwrap_or(fallback));
                    }
                    text.push_str(&parts[*position][*index]);
                    after = Some(part);
                }
            }
        }
        text
    } else if uses_new_adr(&parts) {
        let groups = ADR_GROUPS.iter().map(|positions| {
            positions
                .iter()
                .flat_map(|position| parts.get(*position).into_iter().flatten())
                .map(|value| value.trim())
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        });
        let unknown = parts
            .iter()
            .skip(ADR_KINDS.len())
            .map(|values| values.join(",").trim().to_owned());
        groups
            .chain(unknown)
            .filter(|group| !group.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        parts
            .iter()
            .map(|values| values.join(",").trim().to_owned())
            .filter(|component| !component.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let text = text.trim();
    if !text.is_empty() {
        return text.to_owned();
    }
    line.param("LABEL")
        .map(|label| label.text().trim().to_owned())
        .unwrap_or_default()
}

/// The vCard position (component and value index) each JSContact
/// component came from; separators have none.
type Origins = Vec<Option<(usize, usize)>>;

/// The JSContact components of an N or ADR value, and the vCard position
/// each came from.
fn components(
    components: &[Vec<String>],
    structure: Structure,
    jscomps: Option<&(Option<String>, Vec<Jscomp>)>,
    object: &mut Map<String, Value>,
) -> Option<Origins> {
    let kinds: &[&str] = match structure {
        Structure::N => &N_KINDS,
        Structure::Adr => &ADR_KINDS,
    };
    // Values in components this module does not know would be lost.
    if components
        .iter()
        .skip(kinds.len())
        .any(|values| values.iter().any(|value| !value.is_empty()))
    {
        return None;
    }
    let mut list = Vec::new();
    let mut origins = Vec::new();
    if let Some((default, entries)) =
        jscomps.filter(|(_, entries)| jscomps_valid(entries, components, structure))
    {
        for entry in entries {
            match entry {
                Jscomp::Position(position, index) => {
                    list.push(json!({
                        "kind": kinds[*position],
                        "value": components[*position][*index],
                    }));
                    origins.push(Some((*position, *index)));
                }
                Jscomp::Separator(value) => {
                    list.push(json!({ "kind": "separator", "value": value }));
                    origins.push(None);
                }
            }
        }
        object.insert("isOrdered".into(), true.into());
        if let Some(default) = default {
            object.insert("defaultSeparator".into(), default.clone().into());
        }
    } else {
        let (order, copies) = match structure {
            Structure::N => ((0..7).collect(), n_copies(components)),
            Structure::Adr if uses_new_adr(components) => (ADR_ORDER.to_vec(), HashSet::new()),
            Structure::Adr => ((0..7).collect::<Vec<usize>>(), HashSet::new()),
        };
        for position in order {
            for (index, value) in components.get(position).into_iter().flatten().enumerate() {
                if value.is_empty() || copies.contains(&(position, index)) {
                    continue;
                }
                list.push(json!({ "kind": kinds[position], "value": value }));
                origins.push(Some((position, index)));
            }
        }
    }
    if !list.is_empty() {
        object.insert("components".into(), Value::Array(list));
    }
    Some(origins)
}

/// The parameters of one line, marking those a conversion used. The rest
/// become `vCardParams`.
struct Params<'a> {
    params: &'a [Param],
    taken: Vec<bool>,
}

impl<'a> Params<'a> {
    fn new(line: &'a Line) -> Self {
        Self {
            params: &line.params,
            taken: vec![false; line.params.len()],
        }
    }

    fn peek(&self, name: &str) -> Option<&'a Param> {
        self.params
            .iter()
            .zip(&self.taken)
            .find(|(param, taken)| !**taken && param.name == name)
            .map(|(param, _)| param)
    }

    fn take(&mut self, name: &str) -> Option<&'a Param> {
        let index = self
            .params
            .iter()
            .zip(&self.taken)
            .position(|(param, taken)| !*taken && param.name == name)?;
        self.taken[index] = true;
        Some(&self.params[index])
    }

    fn take_text(&mut self, name: &str) -> Option<String> {
        self.take(name).map(Param::text)
    }

    fn take_all(&mut self, name: &str) -> Vec<&'a Param> {
        let mut all = Vec::new();
        while let Some(param) = self.take(name) {
            all.push(param);
        }
        all
    }

    /// The parameters no conversion used, as `vCardParams` (RFC 9555
    /// section 2.15.2), plus TYPE values that had no other place.
    fn rest(&self, extra_types: Vec<String>) -> Option<Map<String, Value>> {
        let mut params: BTreeMap<String, Vec<String>> = BTreeMap::new();
        if !extra_types.is_empty() {
            params.insert("type".into(), extra_types);
        }
        for (param, taken) in self.params.iter().zip(&self.taken) {
            if *taken || param.name == "VALUE" {
                continue;
            }
            params
                .entry(param.name.to_ascii_lowercase())
                .or_default()
                .extend(values::param_values(param));
        }
        (!params.is_empty()).then(|| {
            params
                .into_iter()
                .map(|(name, mut values)| {
                    let value = if values.len() == 1 {
                        Value::String(values.pop().unwrap_or_default())
                    } else {
                        Value::Array(values.into_iter().map(Value::String).collect())
                    };
                    (name, value)
                })
                .collect()
        })
    }
}

fn text_type(value_type: Option<&str>) -> bool {
    matches!(value_type, None | Some("text"))
}

/// URI, or URL as vCard 2.1 names it.
fn uri_type(value_type: Option<&str>) -> bool {
    matches!(value_type, None | Some("uri" | "url"))
}

/// The media type of base64 data, from the vCard 3.0 TYPE that names its
/// format or from the data's first bytes.
fn media_type(property: &str, format: Option<&str>, data: &str) -> String {
    if let Some(format) = format {
        if format.contains('/') {
            return format.to_ascii_lowercase();
        }
        let format = format.to_ascii_lowercase();
        return match property {
            "KEY" => match format.as_str() {
                "pgp" | "pgp-keys" => "application/pgp-keys".into(),
                "x509" => "application/pkix-cert".into(),
                _ => "application/octet-stream".into(),
            },
            "SOUND" => format!("audio/{format}"),
            _ => format!("image/{format}"),
        };
    }
    let sniffed = [
        ("/9j/", "image/jpeg"),
        ("iVBORw0KGgo", "image/png"),
        ("R0lGOD", "image/gif"),
        ("UklGR", "image/webp"),
    ]
    .into_iter()
    .find(|(magic, _)| property != "KEY" && property != "SOUND" && data.starts_with(magic));
    sniffed
        .map_or("application/octet-stream", |(_, media)| media)
        .into()
}

struct Import<'a> {
    lines: &'a [Line],
    card: Map<String, Value>,
    default_language: Option<String>,
    reserved: HashMap<&'static str, HashSet<String>>,
    used: HashMap<&'static str, HashSet<String>>,
    next: HashMap<(&'static str, &'static str), usize>,
    /// The objects each line became.
    placed: Vec<Vec<Vec<String>>>,
    /// Lines that live on in another line's object: labels, time zones,
    /// coordinates, places, and titles tied to an organization.
    consumed: HashSet<usize>,
    /// Lines kept verbatim in `vCardProps`.
    unknown: Vec<usize>,
    localizations: BTreeMap<String, Map<String, Value>>,
}

impl<'a> Import<'a> {
    fn new(lines: &'a [Line]) -> Self {
        Self {
            lines,
            card: Map::new(),
            default_language: None,
            reserved: HashMap::new(),
            used: HashMap::new(),
            next: HashMap::new(),
            placed: vec![Vec::new(); lines.len()],
            consumed: HashSet::new(),
            unknown: Vec::new(),
            localizations: BTreeMap::new(),
        }
    }

    fn run(mut self) -> Card {
        let lines = self.lines;
        for line in lines {
            let map = match line.name.as_str() {
                "GEO" | "TZ" => Some("addresses"),
                name => entry(name).map(|entry| entry.map),
            };
            if let (Some(map), Some(id)) = (map, line.param("PROP-ID").map(Param::text))
                && is_id(&id)
            {
                self.reserved.entry(map).or_default().insert(id);
            }
        }
        // The LANGUAGE property that `member` turns into the card's
        // language.
        self.default_language = lines
            .iter()
            .find(|line| {
                line.name == "LANGUAGE" && line.params.iter().all(|param| param.name == "VALUE")
            })
            .map(|line| language_tag(&unescape(&line.value)))
            .filter(|tag| !tag.is_empty());
        let has_n = lines.iter().any(|line| line.name == "N");
        if self.default_language.is_none()
            && let Some(language) = lines
                .iter()
                .find(|line| line.name == "FN" && !(has_n && derived(line)))
                .and_then(|line| line.param("LANGUAGE"))
        {
            let tag = language_tag(&language.text());
            self.card.insert("language".into(), tag.clone().into());
            self.default_language = Some(tag);
        }

        let units = self.units();
        let mut fn_units = Vec::new();
        let mut n_units = Vec::new();
        let mut deferred = Vec::new();
        for unit in units {
            let name = lines[unit[0]].name.as_str();
            match name {
                "VERSION" => {}
                "FN" => fn_units.push(unit),
                "N" => n_units.push(unit),
                "GEO" | "TZ" | "BIRTHPLACE" | "DEATHPLACE" | "X-ABLABEL" | "JSPROP" => {
                    deferred.push(unit)
                }
                _ => self.unit(&unit),
            }
        }
        self.names(fn_units, n_units, has_n);
        let jsprops = self.deferred(deferred);
        self.associate_groups();

        if !self.localizations.is_empty() {
            let localizations = std::mem::take(&mut self.localizations)
                .into_iter()
                .map(|(language, patch)| (language, Value::Object(patch)))
                .collect();
            self.card
                .insert("localizations".into(), Value::Object(localizations));
        }
        self.card.insert("@type".into(), "Card".into());
        self.card.insert("version".into(), VERSION.into());

        let mut unknown = std::mem::take(&mut self.unknown);
        let mut patches = Vec::with_capacity(jsprops.len());
        let mut valid = true;
        for &index in &jsprops {
            let line = &lines[index];
            let pointer = line
                .param("JSPTR")
                .map(|param| patch::tokens(&param.text()));
            let value = serde_json::from_str::<Value>(&unescape(&line.value));
            match (pointer, value) {
                (Some(pointer), Ok(value)) if !pointer.is_empty() => patches.push((pointer, value)),
                _ => valid = false,
            }
        }
        // JSPROP comes last: its patches apply to the converted card.
        let mut card = self.card;
        if !patches.is_empty() {
            unknown.sort_unstable();
            set_vcard_props(&mut card, lines, &unknown);
            if !(valid && patch::apply(&mut card, &patches)) {
                unknown.extend(jsprops);
                unknown.sort_unstable();
                set_vcard_props(&mut card, lines, &unknown);
            }
        } else {
            unknown.extend(jsprops);
            unknown.sort_unstable();
            set_vcard_props(&mut card, lines, &unknown);
        }
        card
    }

    /// Lines grouped by ALTID per property name, in document order.
    fn units(&self) -> Vec<Vec<usize>> {
        let mut units: Vec<Vec<usize>> = Vec::new();
        let mut by_altid: HashMap<(&str, String), usize> = HashMap::new();
        for (index, line) in self.lines.iter().enumerate() {
            match line
                .param("ALTID")
                .map(Param::text)
                .filter(|id| !id.is_empty())
            {
                Some(altid) => match by_altid.get(&(line.name.as_str(), altid.clone())) {
                    Some(&unit) => units[unit].push(index),
                    None => {
                        by_altid.insert((&line.name, altid), units.len());
                        units.push(vec![index]);
                    }
                },
                None => units.push(vec![index]),
            }
        }
        units
    }

    fn is_default_language(&self, line: &Line) -> bool {
        match line.param("LANGUAGE") {
            None => true,
            Some(param) => self
                .default_language
                .as_deref()
                .is_some_and(|default| default.eq_ignore_ascii_case(&language_tag(&param.text()))),
        }
    }

    /// The base of a unit, its localized alternatives, and its phonetic
    /// alternatives.
    fn split(&self, unit: &[usize]) -> (Option<usize>, Vec<usize>, Vec<usize>) {
        let (phonetic, text): (Vec<usize>, Vec<usize>) = unit
            .iter()
            .partition(|&&index| self.lines[index].has_param("PHONETIC"));
        let base = text
            .iter()
            .copied()
            .find(|&index| !self.lines[index].has_param("LANGUAGE"))
            .or_else(|| {
                text.iter()
                    .copied()
                    .find(|&index| self.is_default_language(&self.lines[index]))
            })
            .or_else(|| text.first().copied());
        let alternates = text
            .into_iter()
            .filter(|&index| Some(index) != base)
            .collect();
        (base, alternates, phonetic)
    }

    fn key(&mut self, entry: Entry, line: &Line) -> String {
        let used = self.used.entry(entry.map).or_default();
        if let Some(id) = line.param("PROP-ID").map(Param::text)
            && is_id(&id)
            && used.insert(id.clone())
        {
            return id;
        }
        let reserved = self.reserved.get(entry.map);
        let next = self.next.entry((entry.map, entry.prefix)).or_insert(1);
        loop {
            let candidate = format!("{}-{}", entry.prefix, *next);
            *next += 1;
            if !used.contains(&candidate) && !reserved.is_some_and(|ids| ids.contains(&candidate)) {
                used.insert(candidate.clone());
                return candidate;
            }
        }
    }

    fn insert(&mut self, path: &[String], value: Value) {
        let mut node = &mut self.card;
        for token in &path[..path.len() - 1] {
            let child = node
                .entry(token.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            if !child.is_object() {
                *child = Value::Object(Map::new());
            }
            let Value::Object(child) = child else {
                return;
            };
            node = child;
        }
        node.insert(path[path.len() - 1].clone(), value);
    }

    fn object_at(&self, path: &[String]) -> Option<&Map<String, Value>> {
        let mut node = &self.card;
        for token in path {
            node = node.get(token)?.as_object()?;
        }
        Some(node)
    }

    fn object_mut(&mut self, path: &[String]) -> Option<&mut Map<String, Value>> {
        let mut node = &mut self.card;
        for token in path {
            node = node.get_mut(token)?.as_object_mut()?;
        }
        Some(node)
    }

    fn unit(&mut self, unit: &[usize]) {
        let lines = self.lines;
        let name = lines[unit[0]].name.as_str();
        if let Some(entry) = entry(name) {
            return self.entry_unit(entry, unit);
        }
        if unit.len() > 1 && name != "GRAMGENDER" {
            self.unknown.extend(unit);
            return;
        }
        for &index in unit {
            if !self.member(&lines[index]) {
                self.unknown.push(index);
            }
        }
    }

    /// A property that sets a member of the card itself.
    fn member(&mut self, line: &Line) -> bool {
        let value_type = line.value_type();
        let value_type = value_type.as_deref();
        let only_value = line.params.iter().all(|param| param.name == "VALUE");
        let text = || unescape(&line.value);
        let single = |card: &Map<String, Value>, member: &str| !card.contains_key(member);
        match line.name.as_str() {
            "UID"
                if single(&self.card, "uid")
                    && matches!(value_type, None | Some("text" | "uri")) =>
            {
                let uid = text().trim().to_owned();
                if uid.is_empty() {
                    return false;
                }
                self.card.insert("uid".into(), uid.into());
            }
            "KIND" if only_value && single(&self.card, "kind") && text_type(value_type) => {
                let kind = text().trim().to_ascii_lowercase();
                let known = matches!(
                    kind.as_str(),
                    "individual" | "group" | "org" | "location" | "device" | "application"
                );
                if !known {
                    return false;
                }
                self.card.insert("kind".into(), kind.into());
            }
            "LANGUAGE" if only_value && single(&self.card, "language") => {
                let tag = language_tag(&text());
                if tag.is_empty() {
                    return false;
                }
                self.card.insert("language".into(), tag.into());
            }
            "PRODID" if only_value && single(&self.card, "prodId") && text_type(value_type) => {
                let product = text();
                if product.is_empty() {
                    return false;
                }
                self.card.insert("prodId".into(), product.into());
            }
            name @ ("REV" | "CREATED")
                if only_value && matches!(value_type, None | Some("timestamp")) =>
            {
                let member = if name == "REV" { "updated" } else { "created" };
                let Some(utc) = utc_from_vcard(&line.value).filter(|_| single(&self.card, member))
                else {
                    return false;
                };
                self.card.insert(member.into(), utc.into());
            }
            "GRAMGENDER" => {
                let gender = text().trim().to_ascii_lowercase();
                let others = line
                    .params
                    .iter()
                    .any(|param| !matches!(param.name.as_str(), "LANGUAGE" | "ALTID" | "VALUE"));
                if gender.is_empty() || others || !text_type(value_type) {
                    return false;
                }
                if self.is_default_language(line) {
                    let speak = self
                        .card
                        .entry("speakToAs")
                        .or_insert_with(|| Value::Object(Map::new()));
                    let Some(speak) = speak.as_object_mut() else {
                        return false;
                    };
                    if speak.contains_key("grammaticalGender") {
                        return false;
                    }
                    speak.insert("grammaticalGender".into(), gender.into());
                } else {
                    let language =
                        language_tag(&line.param("LANGUAGE").map(Param::text).unwrap_or_default());
                    let patch = self.localizations.entry(language).or_default();
                    if patch.contains_key("speakToAs/grammaticalGender") {
                        return false;
                    }
                    patch.insert("speakToAs/grammaticalGender".into(), gender.into());
                }
            }
            "MEMBER" if uri_type(value_type) => {
                let member = text().trim().to_owned();
                if member.is_empty() {
                    return false;
                }
                let members = self
                    .card
                    .entry("members")
                    .or_insert_with(|| Value::Object(Map::new()));
                let Some(members) = members.as_object_mut() else {
                    return false;
                };
                members.insert(member, true.into());
            }
            "RELATED" if matches!(value_type, None | Some("uri" | "text")) => {
                let related = text().trim().to_owned();
                if related.is_empty() {
                    return false;
                }
                let mut params = Params::new(line);
                params.take("VALUE");
                let mut relation = Map::new();
                for param in params.take_all("TYPE") {
                    for kind in param.items() {
                        relation.insert(kind.to_ascii_lowercase(), true.into());
                    }
                }
                let all = self
                    .card
                    .entry("relatedTo")
                    .or_insert_with(|| Value::Object(Map::new()));
                let Some(all) = all.as_object_mut() else {
                    return false;
                };
                let object = all
                    .entry(related)
                    .or_insert_with(|| json!({ "relation": {} }));
                let Some(object) = object.as_object_mut() else {
                    return false;
                };
                if let Some(Value::Object(existing)) = object.get_mut("relation") {
                    existing.extend(relation);
                }
                if let Some(rest) = params.rest(Vec::new()) {
                    object.insert("vCardParams".into(), Value::Object(rest));
                }
            }
            "CATEGORIES" if text_type(value_type) => {
                let keywords = self
                    .card
                    .entry("keywords")
                    .or_insert_with(|| Value::Object(Map::new()));
                let Some(keywords) = keywords.as_object_mut() else {
                    return false;
                };
                for keyword in values::text_list(&line.value) {
                    let keyword = keyword.trim();
                    if !keyword.is_empty() {
                        keywords.insert(keyword.to_owned(), true.into());
                    }
                }
            }
            _ => return false,
        }
        true
    }

    fn entry_unit(&mut self, entry: Entry, unit: &[usize]) {
        let lines = self.lines;
        let (base, alternates, phonetic) = self.split(unit);
        let Some(base) = base else {
            self.unknown.extend(unit);
            return;
        };
        let role = if unit.len() > 1 {
            Role::Base
        } else {
            Role::Lone
        };
        let line = &lines[base];
        if line.name == "NICKNAME" {
            return self.nicknames(entry, unit, base, role);
        }
        let Some((object, origins)) = self.object(entry, line, role, None) else {
            self.unknown.extend(unit);
            return;
        };
        let key = self.key(entry, line);
        let path = entry.path(&key);
        self.insert(&path, Value::Object(object.clone()));
        self.placed[base].push(path.clone());
        for alternate in alternates {
            self.localize(entry, alternate, &path, &object);
        }
        let structure = (line.name == "ADR").then_some(Structure::Adr);
        for index in phonetic {
            match structure {
                Some(structure) => self.phonetic(index, &path, &origins, structure),
                None => self.unknown.push(index),
            }
        }
    }

    fn nicknames(&mut self, entry: Entry, unit: &[usize], base: usize, role: Role) {
        let lines = self.lines;
        let line = &lines[base];
        let names: Vec<String> = values::text_list(&line.value)
            .into_iter()
            .filter(|name| !name.is_empty())
            .collect();
        if names.is_empty() || (unit.len() > 1 && names.len() > 1) {
            self.unknown.extend(unit);
            return;
        }
        let mut first = None;
        for name in names {
            let Some((object, _)) = self.object(entry, line, role, Some(name)) else {
                self.unknown.extend(unit);
                return;
            };
            let key = self.key(entry, line);
            let path = entry.path(&key);
            self.insert(&path, Value::Object(object.clone()));
            self.placed[base].push(path.clone());
            first.get_or_insert((path, object));
        }
        let (_, alternates, phonetic) = self.split(unit);
        if let Some((path, object)) = first {
            for alternate in alternates {
                self.localize(entry, alternate, &path, &object);
            }
        }
        self.unknown.extend(phonetic);
    }

    /// Adds a localized alternative as patches of the members it changes.
    fn localize(&mut self, entry: Entry, index: usize, path: &[String], base: &Map<String, Value>) {
        let line = &self.lines[index];
        let Some(language) = line
            .param("LANGUAGE")
            .map(|param| language_tag(&param.text()))
        else {
            self.unknown.push(index);
            return;
        };
        let override_value = (line.name == "NICKNAME").then(|| unescape(&line.value));
        let Some((object, _)) = self.object(entry, line, Role::Alternate, override_value) else {
            self.unknown.push(index);
            return;
        };
        let patch = self.localizations.entry(language).or_default();
        localized(path, base, &object, patch);
    }

    /// Sets phonetic values (RFC 9555 section 2.3.15) on the components of
    /// the N or ADR at `path`, or as localizations if in another language.
    fn phonetic(
        &mut self,
        index: usize,
        path: &[String],
        origins: &[Option<(usize, usize)>],
        structure: Structure,
    ) {
        let line = &self.lines[index];
        let system = line
            .param("PHONETIC")
            .map(|param| param.text().to_ascii_lowercase())
            .unwrap_or_default();
        let script = line.param("SCRIPT").map(Param::text);
        let phonetics = values::structured(&line.value);
        let max = match structure {
            Structure::N => N_KINDS.len(),
            Structure::Adr => ADR_KINDS.len(),
        };
        if phonetics.len() > max || !text_type(line.value_type().as_deref()) {
            self.unknown.push(index);
            return;
        }
        let mut members: Vec<(Vec<String>, Value)> = Vec::new();
        if !system.is_empty() && system != "script" {
            members.push((vec!["phoneticSystem".into()], system.into()));
        }
        if let Some(script) = script {
            members.push((vec!["phoneticScript".into()], script.into()));
        }
        for (component, origin) in origins.iter().enumerate() {
            if let Some((position, value)) = origin
                && let Some(phonetic) = phonetics
                    .get(*position)
                    .and_then(|values| values.get(*value))
                    .filter(|phonetic| !phonetic.is_empty())
            {
                members.push((
                    vec![
                        "components".into(),
                        component.to_string(),
                        "phonetic".into(),
                    ],
                    phonetic.clone().into(),
                ));
            }
        }
        if members.is_empty() {
            self.unknown.push(index);
            return;
        }
        if self.is_default_language(line) {
            let Some(object) = self.object_mut(path) else {
                self.unknown.push(index);
                return;
            };
            for (member, value) in members {
                match member.as_slice() {
                    [name] => {
                        object.insert(name.clone(), value);
                    }
                    [_, component, name] => {
                        if let Some(Value::Object(component)) =
                            object.get_mut("components").and_then(|components| {
                                components.get_mut(component.parse::<usize>().unwrap_or(usize::MAX))
                            })
                        {
                            component.insert(name.clone(), value);
                        }
                    }
                    _ => {}
                }
            }
        } else {
            let language =
                language_tag(&line.param("LANGUAGE").map(Param::text).unwrap_or_default());
            let patch = self.localizations.entry(language).or_default();
            for (member, value) in members {
                let full: Vec<&str> = path
                    .iter()
                    .map(String::as_str)
                    .chain(member.iter().map(String::as_str))
                    .collect();
                patch.insert(patch::pointer(&full), value);
            }
        }
    }

    /// The object a property line converts to, and for ADR the vCard
    /// position of each component.
    fn object(
        &self,
        entry: Entry,
        line: &Line,
        role: Role,
        nickname: Option<String>,
    ) -> Option<(Map<String, Value>, Origins)> {
        let mut params = Params::new(line);
        params.take_all("PROP-ID");
        if role != Role::Lone {
            params.take_all("ALTID");
        }
        if role == Role::Alternate || self.is_default_language(line) {
            params.take_all("LANGUAGE");
        }
        let value_type = params
            .take_text("VALUE")
            .map(|value| value.to_ascii_lowercase());
        let value_type = value_type.as_deref();
        let mut types: Vec<String> = params
            .take_all("TYPE")
            .into_iter()
            .flat_map(|param| param.items().map(str::to_owned).collect::<Vec<_>>())
            .collect();
        let mut object = Map::new();
        if let Some(kind) = entry.kind {
            object.insert("kind".into(), kind.into());
        }
        let text = || unescape(&line.value);
        let mut origins = Vec::new();
        match line.name.as_str() {
            "EMAIL" => {
                let address = text().trim().to_owned();
                if !text_type(value_type) || address.is_empty() {
                    return None;
                }
                object.insert("address".into(), address.into());
            }
            "TEL" => {
                let number = text().trim().to_owned();
                if !matches!(value_type, None | Some("text" | "uri")) || number.is_empty() {
                    return None;
                }
                object.insert("number".into(), number.into());
            }
            "NICKNAME" => {
                let name = nickname?;
                if !text_type(value_type) {
                    return None;
                }
                object.insert("name".into(), name.into());
            }
            "TITLE" | "ROLE" => {
                let name = text();
                if !text_type(value_type) || name.is_empty() {
                    return None;
                }
                object.insert("name".into(), name.into());
            }
            "NOTE" => {
                let note = text();
                if !text_type(value_type) || note.is_empty() {
                    return None;
                }
                object.insert("note".into(), note.into());
                if let Some(created) = params
                    .peek("CREATED")
                    .and_then(|param| utc_from_vcard(&param.text()))
                {
                    params.take("CREATED");
                    object.insert("created".into(), created.into());
                }
                let mut author = Map::new();
                if let Some(uri) = params.take_text("AUTHOR") {
                    author.insert("uri".into(), uri.into());
                }
                if let Some(name) = params.take_text("AUTHOR-NAME") {
                    author.insert("name".into(), name.into());
                }
                if !author.is_empty() {
                    object.insert("author".into(), Value::Object(author));
                }
            }
            "EXPERTISE" | "HOBBY" | "INTEREST" => {
                let value = text();
                if !text_type(value_type) || value.is_empty() {
                    return None;
                }
                object.insert("value".into(), value.into());
                if let Some(level) = params.take_text("LEVEL") {
                    let level = level.to_ascii_lowercase();
                    let level = match (line.name.as_str(), level.as_str()) {
                        ("EXPERTISE", "beginner") => "low".to_owned(),
                        ("EXPERTISE", "average") => "medium".to_owned(),
                        ("EXPERTISE", "expert") => "high".to_owned(),
                        _ => level,
                    };
                    object.insert("level".into(), level.into());
                }
                if let Some(index) = index(&mut params) {
                    object.insert("listAs".into(), index.into());
                }
            }
            "LANG" => {
                let language = language_tag(&text());
                if !matches!(value_type, None | Some("language-tag")) || language.is_empty() {
                    return None;
                }
                object.insert("language".into(), language.into());
            }
            "PRONOUNS" => {
                let pronouns = text();
                if !text_type(value_type) || pronouns.is_empty() {
                    return None;
                }
                object.insert("pronouns".into(), pronouns.into());
            }
            "IMPP" => {
                let uri = text().trim().to_owned();
                if !uri_type(value_type) || uri.is_empty() {
                    return None;
                }
                object.insert("uri".into(), uri.into());
                object.insert("vCardName".into(), "impp".into());
                if let Some(service) = params.take_text("SERVICE-TYPE") {
                    object.insert("service".into(), service.into());
                }
                if let Some(user) = params.take_text("USERNAME") {
                    object.insert("user".into(), user.into());
                }
            }
            "SOCIALPROFILE" => {
                let value = text().trim().to_owned();
                if value.is_empty() {
                    return None;
                }
                match value_type {
                    None | Some("uri") => {
                        object.insert("uri".into(), value.into());
                        if let Some(user) = params.take_text("USERNAME") {
                            object.insert("user".into(), user.into());
                        }
                    }
                    Some("text") => {
                        object.insert("user".into(), value.into());
                    }
                    _ => return None,
                }
                if let Some(service) = params.take_text("SERVICE-TYPE") {
                    object.insert("service".into(), service.into());
                }
            }
            "PHOTO" | "LOGO" | "SOUND" | "KEY" => {
                let base64 = params.peek("ENCODING").is_some_and(|param| {
                    matches!(param.text().to_ascii_lowercase().as_str(), "b" | "base64")
                });
                let uri = if base64 {
                    if !matches!(value_type, None | Some("binary")) {
                        return None;
                    }
                    params.take("ENCODING");
                    let data: String = line
                        .value
                        .chars()
                        .filter(|ch| !ch.is_whitespace())
                        .collect();
                    let format = types
                        .iter()
                        .position(|kind| {
                            !matches!(kind.to_ascii_lowercase().as_str(), "home" | "work" | "pref")
                        })
                        .map(|position| types.remove(position));
                    format!(
                        "data:{};base64,{data}",
                        media_type(&line.name, format.as_deref(), &data)
                    )
                } else {
                    let uri = text().trim().to_owned();
                    if !uri_type(value_type) {
                        return None;
                    }
                    uri
                };
                if uri.is_empty() {
                    return None;
                }
                object.insert("uri".into(), uri.into());
            }
            "URL" | "CONTACT-URI" | "CALADRURI" | "CALURI" | "FBURL" | "SOURCE"
            | "ORG-DIRECTORY" => {
                let uri = text().trim().to_owned();
                if !uri_type(value_type) || uri.is_empty() {
                    return None;
                }
                object.insert("uri".into(), uri.into());
                if line.name == "ORG-DIRECTORY"
                    && let Some(index) = index(&mut params)
                {
                    object.insert("listAs".into(), index.into());
                }
            }
            "BDAY" | "DEATHDATE" | "ANNIVERSARY" => {
                if !matches!(
                    value_type,
                    None | Some("date" | "date-time" | "date-and-or-time" | "timestamp")
                ) {
                    return None;
                }
                let mut date = anniversary_date(&line.value)?;
                if let Value::Object(date) = &mut date
                    && !date.contains_key("@type")
                    && let Some(scale) = params.take_text("CALSCALE")
                {
                    date.insert("calendarScale".into(), scale.to_ascii_lowercase().into());
                }
                object.insert("date".into(), date);
            }
            "ORG" => {
                if !text_type(value_type) {
                    return None;
                }
                let mut parts: Vec<String> = split_escaped(&line.value, ';')
                    .into_iter()
                    .map(unescape)
                    .collect();
                while parts.len() > 1 && parts.last().is_some_and(String::is_empty) {
                    parts.pop();
                }
                let name = parts.first().cloned().unwrap_or_default();
                if name.is_empty() && parts.len() < 2 {
                    return None;
                }
                let sort: Vec<String> = params
                    .take_all("SORT-AS")
                    .into_iter()
                    .flat_map(|param| {
                        param
                            .values
                            .iter()
                            .flat_map(|value| value.split(','))
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    })
                    .collect();
                if !name.is_empty() {
                    object.insert("name".into(), name.into());
                }
                if parts.len() > 1 {
                    let units: Vec<Value> = parts[1..]
                        .iter()
                        .enumerate()
                        .map(|(index, unit)| {
                            let mut unit = json!({ "name": unit });
                            if let Some(sort) = sort.get(index + 1).filter(|sort| !sort.is_empty())
                            {
                                unit["sortAs"] = sort.clone().into();
                            }
                            unit
                        })
                        .collect();
                    object.insert("units".into(), Value::Array(units));
                }
                if let Some(sort) = sort.first().filter(|sort| !sort.is_empty()) {
                    object.insert("sortAs".into(), sort.clone().into());
                }
            }
            "ADR" => {
                if !text_type(value_type) {
                    return None;
                }
                let parts = values::structured(&line.value);
                // JSCOMPS that does not fit the value is stale and says
                // nothing (RFC 9555 section 3.3.1).
                let jscomps = params
                    .take("JSCOMPS")
                    .and_then(|param| parse_jscomps(&param.text()));
                origins = components(&parts, Structure::Adr, jscomps.as_ref(), &mut object)?;
                if let Some(full) = params.take_text("LABEL") {
                    object.insert("full".into(), full.into());
                }
                if let Some(geo) = params.take_text("GEO") {
                    object.insert("coordinates".into(), geo.into());
                }
                if let Some(zone) = params.peek("TZ").map(Param::text) {
                    let zone = if zone.starts_with(['+', '-']) {
                        offset_zone(&zone)
                    } else {
                        Some(zone)
                    };
                    if let Some(zone) = zone.filter(|zone| !zone.is_empty()) {
                        params.take("TZ");
                        object.insert("timeZone".into(), zone.into());
                    }
                }
                if let Some(code) = params.take_text("CC") {
                    object.insert("countryCode".into(), code.into());
                }
                if object.is_empty() {
                    return None;
                }
            }
            _ => return None,
        }
        let mut extra = Vec::new();
        let mut contexts = Map::new();
        let mut features = Map::new();
        for kind in types {
            let lower = kind.to_ascii_lowercase();
            let feature = TEL_FEATURES
                .iter()
                .find(|(tel, _)| *tel == lower)
                .map(|(_, feature)| *feature);
            match lower.as_str() {
                "home" if entry.caps & CONTEXTS != 0 => {
                    contexts.insert("private".into(), true.into());
                }
                "work" if entry.caps & CONTEXTS != 0 => {
                    contexts.insert("work".into(), true.into());
                }
                "billing" | "delivery" if line.name == "ADR" => {
                    contexts.insert(lower, true.into());
                }
                "pref"
                    if entry.caps & PREF != 0
                        && !object.contains_key("pref")
                        && params.peek("PREF").is_none() =>
                {
                    object.insert("pref".into(), 1.into());
                }
                _ if line.name == "TEL" && feature.is_some() => {
                    features.insert(feature.unwrap_or_default().into(), true.into());
                }
                _ => extra.push(kind),
            }
        }
        if !contexts.is_empty() {
            object.insert("contexts".into(), Value::Object(contexts));
        }
        if !features.is_empty() {
            object.insert("features".into(), Value::Object(features));
        }
        if entry.caps & PREF != 0
            && let Some(pref) = params
                .peek("PREF")
                .and_then(|param| param.text().trim().parse::<u64>().ok())
                .filter(|pref| (1..=100).contains(pref))
        {
            params.take("PREF");
            object.insert("pref".into(), pref.into());
        }
        if entry.caps & MEDIA_TYPE != 0
            && let Some(media) = params.take_text("MEDIATYPE")
        {
            object.insert("mediaType".into(), media.into());
        }
        if let Some(rest) = params.rest(extra) {
            object.insert("vCardParams".into(), Value::Object(rest));
        }
        Some((object, origins))
    }

    fn names(&mut self, fn_units: Vec<Vec<usize>>, n_units: Vec<Vec<usize>>, has_n: bool) {
        let lines = self.lines;
        // FN (RFC 9555 section 2.5.2): the one in the card's language with
        // the fewest parameters is the full name; FN derived from N says
        // nothing N doesn't.
        let mut candidates = Vec::new();
        for unit in fn_units {
            if has_n && unit.iter().all(|&index| derived(&lines[index])) {
                continue;
            }
            let (base, _, _) = self.split(&unit);
            match base {
                Some(base) => candidates.push((base, unit)),
                None => self.unknown.extend(unit),
            }
        }
        let main = candidates
            .iter()
            .enumerate()
            .filter(|(_, (base, _))| self.is_default_language(&lines[*base]))
            .min_by_key(|(_, (base, _))| lines[*base].params.len())
            .or_else(|| candidates.iter().enumerate().next())
            .map(|(position, _)| position);
        let mut name = Map::new();
        for (position, (base, unit)) in candidates.into_iter().enumerate() {
            let full = unescape(&lines[base].value);
            if Some(position) != main || !text_type(lines[base].value_type().as_deref()) {
                self.unknown.extend(unit);
                continue;
            }
            if full.is_empty() {
                continue;
            }
            name.insert("full".into(), full.clone().into());
            let (_, alternates, phonetic) = self.split(&unit);
            for alternate in alternates {
                let line = &lines[alternate];
                let localized = unescape(&line.value);
                match line.param("LANGUAGE") {
                    Some(language) if localized != full => {
                        self.localizations
                            .entry(language_tag(&language.text()))
                            .or_default()
                            .insert("name/full".into(), localized.into());
                    }
                    Some(_) => {}
                    None => self.unknown.push(alternate),
                }
            }
            self.unknown.extend(phonetic);
        }

        // N (RFC 9555 section 2.5.5).
        let mut origins = Vec::new();
        let mut phonetics = Vec::new();
        let mut done = false;
        for unit in n_units {
            let (base, alternates, phonetic) = self.split(&unit);
            let Some(base) = base.filter(|_| !done) else {
                self.unknown.extend(unit);
                continue;
            };
            let line = &lines[base];
            let mut params = Params::new(line);
            params.take_all("PROP-ID");
            if unit.len() > 1 {
                params.take_all("ALTID");
            }
            if self.is_default_language(line) {
                params.take_all("LANGUAGE");
            }
            let value_type = params.take_text("VALUE");
            if !text_type(
                value_type
                    .as_deref()
                    .map(str::to_ascii_lowercase)
                    .as_deref(),
            ) {
                self.unknown.extend(unit);
                continue;
            }
            let parts = values::structured(&line.value);
            let jscomps = params
                .take("JSCOMPS")
                .and_then(|param| parse_jscomps(&param.text()));
            let mut object = Map::new();
            let Some(found) = components(&parts, Structure::N, jscomps.as_ref(), &mut object)
            else {
                self.unknown.extend(unit);
                continue;
            };
            done = true;
            if object.contains_key("components") {
                let sort: Vec<String> = params
                    .take_all("SORT-AS")
                    .into_iter()
                    .flat_map(|param| {
                        param
                            .values
                            .iter()
                            .flat_map(|value| value.split(','))
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    })
                    .collect();
                let mut sort_as = Map::new();
                for (position, value) in sort.into_iter().enumerate() {
                    if let Some(kind) = N_KINDS.get(position).filter(|_| !value.is_empty()) {
                        sort_as.insert((*kind).into(), value.into());
                    }
                }
                if !sort_as.is_empty() {
                    object.insert("sortAs".into(), Value::Object(sort_as));
                }
                if let Some(rest) = params.rest(Vec::new()) {
                    object.insert("vCardParams".into(), Value::Object(rest));
                }
            }
            for (member, value) in object.clone() {
                name.insert(member, value);
            }
            self.placed[base].push(vec!["name".into()]);
            for alternate in alternates {
                let line = &lines[alternate];
                let Some(language) = line
                    .param("LANGUAGE")
                    .map(|param| language_tag(&param.text()))
                else {
                    self.unknown.push(alternate);
                    continue;
                };
                let mut alternate_name = Map::new();
                let alternate_jscomps = line
                    .param("JSCOMPS")
                    .and_then(|param| parse_jscomps(&param.text()));
                if components(
                    &values::structured(&line.value),
                    Structure::N,
                    alternate_jscomps.as_ref(),
                    &mut alternate_name,
                )
                .is_none()
                {
                    self.unknown.push(alternate);
                    continue;
                }
                let patch = self.localizations.entry(language).or_default();
                localized(&["name".to_owned()], &object, &alternate_name, patch);
            }
            origins = found;
            phonetics = phonetic;
        }
        if !name.is_empty() {
            self.card.insert("name".into(), Value::Object(name));
        }
        for index in phonetics {
            self.phonetic(index, &["name".to_owned()], &origins, Structure::N);
        }
    }

    /// GEO, TZ, BIRTHPLACE, DEATHPLACE and X-ABLabel attach to objects
    /// made from other lines. Returns the JSPROP lines.
    fn deferred(&mut self, units: Vec<Vec<usize>>) -> Vec<usize> {
        let lines = self.lines;
        let mut jsprops = Vec::new();
        let mut labels = Vec::new();
        for unit in units {
            match lines[unit[0]].name.as_str() {
                "JSPROP" => jsprops.extend(unit),
                "X-ABLABEL" => labels.extend(unit),
                "GEO" | "TZ" if unit.len() == 1 => self.geo_tz(unit[0]),
                "BIRTHPLACE" | "DEATHPLACE" => self.place(&unit),
                _ => self.unknown.extend(unit),
            }
        }
        self.labels(labels);
        self.organizations();
        jsprops
    }

    /// GEO and TZ (RFC 9555 sections 2.8.1 to 2.8.3) join the address of
    /// their group, or become an address of their own.
    fn geo_tz(&mut self, index: usize) {
        let lines = self.lines;
        let line = &lines[index];
        let simple = line
            .params
            .iter()
            .all(|param| matches!(param.name.as_str(), "VALUE" | "PROP-ID"));
        let value_type = line.value_type();
        let (member, value) = if line.name == "GEO" {
            let value = unescape(&line.value).trim().to_owned();
            let value = if has_scheme(&value) {
                Some(value)
            } else {
                // vCard 3.0 writes "latitude;longitude".
                let raw = line.value.trim();
                raw.split_once(';')
                    .filter(|(lat, lon)| {
                        lat.trim().parse::<f64>().is_ok() && lon.trim().parse::<f64>().is_ok()
                    })
                    .map(|(lat, lon)| format!("geo:{},{}", lat.trim(), lon.trim()))
            };
            (
                "coordinates",
                value.filter(|_| matches!(value_type.as_deref(), None | Some("uri" | "float"))),
            )
        } else {
            let value = unescape(&line.value).trim().to_owned();
            let value = match value_type.as_deref() {
                Some("utc-offset") => offset_zone(&value),
                None | Some("text") if value.starts_with(['+', '-']) => offset_zone(&value),
                None | Some("text") if !value.is_empty() => Some(value),
                _ => None,
            };
            ("timeZone", value)
        };
        let Some(value) = value.filter(|_| simple) else {
            self.unknown.push(index);
            return;
        };
        let group = line.group.as_deref().map(str::to_ascii_lowercase);
        let addresses: Vec<usize> = (0..lines.len())
            .filter(|&other| {
                lines[other].name == "ADR"
                    && !self.placed[other].is_empty()
                    && lines[other].group.as_deref().map(str::to_ascii_lowercase) == group
            })
            .collect();
        let target = if group.is_none() && addresses.len() != 1 {
            None
        } else {
            addresses
                .into_iter()
                .map(|other| self.placed[other][0].clone())
                .find(|path| {
                    self.object_at(path)
                        .is_some_and(|object| !object.contains_key(member))
                })
        };
        if let Some(path) = target {
            if let Some(object) = self.object_mut(&path) {
                object.insert(member.into(), value.into());
            }
            self.consumed.insert(index);
            return;
        }
        // An address of its own, shared by GEO and TZ of one group.
        let shared = (0..index)
            .filter(|&other| {
                matches!(lines[other].name.as_str(), "GEO" | "TZ")
                    && !self.placed[other].is_empty()
                    && lines[other].group.as_deref().map(str::to_ascii_lowercase) == group
            })
            .map(|other| self.placed[other][0].clone())
            .find(|path| {
                self.object_at(path)
                    .is_some_and(|object| !object.contains_key(member))
            });
        let path = match shared {
            Some(path) => path,
            None => {
                let entry = Entry::new("addresses", "ADDR", None, 0);
                let key = self.key(entry, line);
                let path = entry.path(&key);
                self.insert(&path, Value::Object(Map::new()));
                path
            }
        };
        if let Some(object) = self.object_mut(&path) {
            object.insert(member.into(), value.into());
        }
        self.placed[index].push(path);
    }

    /// BIRTHPLACE and DEATHPLACE (RFC 9555 section 2.5.1) become the place
    /// of the first birth or death anniversary without one.
    fn place(&mut self, unit: &[usize]) {
        let lines = self.lines;
        let (base, alternates, phonetic) = self.split(unit);
        self.unknown.extend(phonetic);
        let Some(base) = base else {
            self.unknown.extend(unit);
            return;
        };
        let line = &lines[base];
        let kind = if line.name == "BIRTHPLACE" {
            "birth"
        } else {
            "death"
        };
        let place = |line: &Line| -> Option<Map<String, Value>> {
            let simple = line
                .params
                .iter()
                .all(|param| matches!(param.name.as_str(), "VALUE" | "ALTID" | "LANGUAGE"));
            if !simple {
                return None;
            }
            let mut place = Map::new();
            match line.value_type().as_deref() {
                None | Some("text") => {
                    let full = unescape(&line.value);
                    if full.is_empty() {
                        return None;
                    }
                    place.insert("full".into(), full.into());
                }
                Some("uri") if line.value.trim().to_ascii_lowercase().starts_with("geo:") => {
                    place.insert("coordinates".into(), line.value.trim().into());
                }
                _ => return None,
            }
            Some(place)
        };
        let Some(base_place) = place(line) else {
            self.unknown.extend(unit);
            return;
        };
        let target = (0..lines.len())
            .filter(|&other| {
                lines[other].name == if kind == "birth" { "BDAY" } else { "DEATHDATE" }
            })
            .flat_map(|other| self.placed[other].clone())
            .find(|path| {
                self.object_at(path)
                    .is_some_and(|object| !object.contains_key("place"))
            });
        let Some(path) = target else {
            self.unknown.extend(unit);
            return;
        };
        if !self.is_default_language(line) {
            self.unknown.extend(unit);
            return;
        }
        if let Some(object) = self.object_mut(&path) {
            object.insert("place".into(), Value::Object(base_place.clone()));
        }
        self.consumed.insert(base);
        let mut place_path = path.clone();
        place_path.push("place".into());
        for alternate in alternates {
            let line = &lines[alternate];
            match (line.param("LANGUAGE"), place(line)) {
                (Some(language), Some(localized_place)) => {
                    let patch = self
                        .localizations
                        .entry(language_tag(&language.text()))
                        .or_default();
                    localized(&place_path, &base_place, &localized_place, patch);
                    self.consumed.insert(alternate);
                }
                _ => self.unknown.push(alternate),
            }
        }
    }

    /// X-ABLabel (RFC 9555 section 2.11.11) labels the one object of its
    /// group that can have a label.
    fn labels(&mut self, labels: Vec<usize>) {
        let lines = self.lines;
        for index in labels {
            let line = &lines[index];
            let label = unescape(&line.value);
            let target = line.group.as_deref().and_then(|group| {
                let candidates: Vec<&Vec<String>> = (0..lines.len())
                    .filter(|&other| {
                        lines[other]
                            .group
                            .as_deref()
                            .is_some_and(|other_group| other_group.eq_ignore_ascii_case(group))
                            && entry(&lines[other].name).is_some_and(Entry::has_label)
                    })
                    .flat_map(|other| &self.placed[other])
                    .collect();
                (candidates.len() == 1).then(|| candidates[0].clone())
            });
            let usable = line.params.is_empty() && !label.is_empty();
            match target.filter(|_| usable) {
                Some(path)
                    if self
                        .object_at(&path)
                        .is_some_and(|object| !object.contains_key("label")) =>
                {
                    if let Some(object) = self.object_mut(&path) {
                        object.insert("label".into(), label.into());
                    }
                    self.consumed.insert(index);
                }
                _ => self.unknown.push(index),
            }
        }
    }

    /// A TITLE or ROLE in a group with exactly one ORG names that
    /// organization (RFC 9555 section 2.9.6).
    fn organizations(&mut self) {
        let lines = self.lines;
        let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (index, line) in lines.iter().enumerate() {
            if let Some(group) = &line.group
                && !self.placed[index].is_empty()
            {
                groups
                    .entry(group.to_ascii_lowercase())
                    .or_default()
                    .push(index);
            }
        }
        for members in groups.values() {
            let organizations: Vec<usize> = members
                .iter()
                .copied()
                .filter(|&index| lines[index].name == "ORG")
                .collect();
            let [organization] = organizations[..] else {
                continue;
            };
            let Some(key) = self.placed[organization]
                .first()
                .and_then(|path| path.last())
                .cloned()
            else {
                continue;
            };
            let titles: Vec<usize> = members
                .iter()
                .copied()
                .filter(|&index| matches!(lines[index].name.as_str(), "TITLE" | "ROLE"))
                .collect();
            for &title in &titles {
                let path = self.placed[title][0].clone();
                if let Some(object) = self.object_mut(&path) {
                    object.insert("organizationId".into(), key.clone().into());
                }
                self.consumed.insert(title);
            }
            if !titles.is_empty() {
                self.consumed.insert(organization);
            }
        }
    }

    /// Records a property group in `vCardParams` when the group ties an
    /// object to another object or to a line kept in `vCardProps`, and
    /// nothing else ties them (RFC 9555 section 2.3.9). GEO and TZ lines
    /// of one address are one object.
    fn associate_groups(&mut self) {
        let lines = self.lines;
        let unknown: HashSet<usize> = self.unknown.iter().copied().collect();
        let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (index, line) in lines.iter().enumerate() {
            if let Some(group) = &line.group {
                groups
                    .entry(group.to_ascii_lowercase())
                    .or_default()
                    .push(index);
            }
        }
        for (group, members) in groups {
            let open: Vec<usize> = members
                .iter()
                .copied()
                .filter(|index| !self.consumed.contains(index))
                .collect();
            let unknown_lines = open.iter().filter(|index| unknown.contains(index)).count();
            let objects: HashSet<&Vec<String>> =
                open.iter().flat_map(|&index| &self.placed[index]).collect();
            if unknown_lines == 0 && objects.len() < 2 {
                continue;
            }
            for index in members {
                for path in self.placed[index].clone() {
                    let Some(object) = self.object_mut(&path) else {
                        continue;
                    };
                    let params = object
                        .entry("vCardParams")
                        .or_insert_with(|| Value::Object(Map::new()));
                    if let Value::Object(params) = params {
                        params.insert("group".into(), group.clone().into());
                    }
                }
            }
        }
    }
}

fn derived(line: &Line) -> bool {
    line.param("DERIVED")
        .is_some_and(|param| param.text().eq_ignore_ascii_case("true"))
}

fn index(params: &mut Params<'_>) -> Option<u64> {
    let index = params
        .peek("INDEX")
        .and_then(|param| param.text().trim().parse::<u64>().ok())
        .filter(|index| *index > 0)?;
    params.take("INDEX");
    Some(index)
}

fn set_vcard_props(card: &mut Map<String, Value>, lines: &[Line], unknown: &[usize]) {
    let mut seen = HashSet::new();
    let props: Vec<Value> = unknown
        .iter()
        .filter(|index| seen.insert(**index))
        .map(|&index| jcard_property(&lines[index]))
        .collect();
    if props.is_empty() {
        card.remove("vCardProps");
    } else {
        card.insert("vCardProps".into(), Value::Array(props));
    }
}

/// Patches for the members of a localized alternative that differ from
/// the base object at `path`. Members only the base has stay as they are.
fn localized(
    path: &[String],
    base: &Map<String, Value>,
    alternate: &Map<String, Value>,
    patch: &mut Map<String, Value>,
) {
    for (member, value) in alternate {
        if member == "vCardParams" || base.get(member) == Some(value) {
            continue;
        }
        let mut full = path.to_vec();
        full.push(member.clone());
        match (base.get(member), value) {
            (Some(Value::Object(base)), Value::Object(value)) => {
                localized(&full, base, value, patch)
            }
            _ => {
                patch.insert(patch::pointer(&full), value.clone());
            }
        }
    }
}
