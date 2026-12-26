//! JSContact to vCard (RFC 9555 section 3).

use std::collections::{BTreeMap, HashSet};

use serde_json::{Map, Value};

use super::document::write_card;
use super::import::{self, ADR_KINDS, Entry, N_KINDS, TEL_FEATURES, entry};
use super::values::{anniversary_date_to_vcard, jcard_line, utc_to_vcard};
use super::{Card, Error, has_scheme, is_id, normalize, patch};
use crate::jsconvert::line::{Line, Param, structured, text};

/// Converts a JSContact Card to a vCard 4.0 document.
///
/// [`super::from_vcard`] of the result gives the card back: members that
/// have no vCard property travel in JSPROP lines. Only a top-level member
/// whose name holds a control character is lost, as no vCard can name
/// it. JMAP members of a ContactCard (`id`, `addressBookIds`) are not
/// part of the card and must be removed first.
pub fn to_vcard(card: &Card) -> Result<String, Error> {
    if card.get("@type").is_some_and(|kind| kind != "Card") {
        return Err(Error::new("not a JSContact Card"));
    }
    let card = canonical(card);
    let mut lines = Export::new(&card).run();
    let reimported = import::from_vcard_unlimited(&write_card(&lines))?;
    let expected = normalize(&card);
    let patches = patch::diff(&expected, &normalize(&reimported));
    for (path, value) in patch::writable_patches(patches, &expected) {
        let json = serde_json::to_string(&value).map_err(|error| Error::new(error.to_string()))?;
        let mut line = Line::new("JSPROP", text(&json));
        line.params.push(Param::new("JSPTR", patch::jsptr(&path)));
        lines.push(line);
    }
    Ok(write_card(&lines))
}

/// The card with Stalwart's `vCard.properties` (the vCard properties it
/// could not convert) moved to `vCardProps`, the member RFC 9555 section
/// 2.15.1 defines for them.
fn canonical(card: &Card) -> Card {
    let mut card = card.clone();
    if card
        .get("vCardProps")
        .is_some_and(|props| !props.is_array())
    {
        return card;
    }
    let properties = match card.get_mut("vCard") {
        Some(Value::Object(vcard)) if vcard.get("properties").is_some_and(Value::is_array) => {
            vcard.remove("properties")
        }
        _ => None,
    };
    let Some(Value::Array(properties)) = properties else {
        return card;
    };
    if card
        .get("vCard")
        .and_then(Value::as_object)
        .is_some_and(Map::is_empty)
    {
        card.remove("vCard");
    }
    if let Value::Array(props) = card
        .entry("vCardProps")
        .or_insert_with(|| Value::Array(Vec::new()))
    {
        props.extend(properties);
    }
    card
}

/// A URI value as written in a vCard: not escaped as text, but a
/// backslash is doubled so that reading it back keeps it. URIs cannot
/// hold line breaks.
fn uri(value: &str) -> Option<String> {
    (!value.is_empty() && !value.contains(['\r', '\n'])).then(|| value.replace('\\', "\\\\"))
}

/// Whether a value that may be text or a URI reads as a URI: a scheme
/// and no white space, so "Work: 555 1234" stays text.
fn is_uri(value: &str) -> bool {
    has_scheme(value) && !value.contains(char::is_whitespace)
}

fn str_member<'a>(object: &'a Map<String, Value>, member: &str) -> Option<&'a str> {
    object.get(member).and_then(Value::as_str)
}

fn non_empty<'a>(object: &'a Map<String, Value>, member: &str) -> Option<&'a str> {
    str_member(object, member).filter(|value| !value.is_empty())
}

/// The entries of an `Id[...]` map, an unordered set (RFC 9553 section
/// 1.4.1), most preferred first, as `pref` orders them, then by key. One
/// without a preference is least preferred (section 1.5.3).
fn by_preference(map: Option<&Map<String, Value>>) -> Vec<(&str, &Map<String, Value>)> {
    let mut entries = map
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| Some((key.as_str(), value.as_object()?)))
        .collect::<Vec<_>>();
    entries.sort_by_key(|(_, object)| {
        object
            .get("pref")
            .and_then(Value::as_u64)
            .unwrap_or(u64::MAX)
    });
    entries
}

/// The keys of a `String[Boolean]` set whose value is true.
fn set_keys(value: Option<&Value>) -> Vec<&str> {
    value
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, on)| **on == Value::Bool(true))
        .map(|(key, _)| key.as_str())
        .collect()
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A component of a Name or Address.
struct Component<'a> {
    kind: &'a str,
    value: &'a str,
}

fn components(object: &Map<String, Value>) -> Vec<Component<'_>> {
    object
        .get("components")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|component| {
            let component = component.as_object()?;
            Some(Component {
                kind: str_member(component, "kind")?,
                value: str_member(component, "value")?,
            })
        })
        .collect()
}

/// JSCOMPS (RFC 9555 section 3.3.1) for ordered components: the default
/// separator, then each component's position or separator value.
fn jscomps(object: &Map<String, Value>, entries: &[String]) -> Option<Param> {
    if object.get("isOrdered") != Some(&Value::Bool(true)) || entries.is_empty() {
        return None;
    }
    let first = match str_member(object, "defaultSeparator") {
        Some(separator) => format!("s,{}", text(separator)),
        None => String::new(),
    };
    let value = std::iter::once(first)
        .chain(entries.iter().cloned())
        .collect::<Vec<_>>()
        .join(";");
    Some(Param::new("JSCOMPS", value))
}

pub(super) fn position_entry(position: usize, index: usize) -> String {
    if index == 0 {
        position.to_string()
    } else {
        format!("{position},{index}")
    }
}

/// The full name of a Name without one (RFC 9555 section 3.1): ordered
/// components joined by their separators, or the components in the
/// usual Western order.
pub(super) fn derived_full_name(name: &Map<String, Value>) -> String {
    let components = components(name);
    if name.get("isOrdered") == Some(&Value::Bool(true)) {
        let default = str_member(name, "defaultSeparator").unwrap_or(" ");
        let mut full = String::new();
        let mut separator: Option<&str> = None;
        for component in &components {
            if component.kind == "separator" {
                separator = Some(component.value);
                continue;
            }
            if component.value.is_empty() {
                continue;
            }
            if !full.is_empty() {
                full.push_str(separator.unwrap_or(default));
            }
            separator = None;
            full.push_str(component.value);
        }
        return full;
    }
    let values = |kinds: &[&str]| {
        kinds
            .iter()
            .flat_map(|kind| {
                components
                    .iter()
                    .filter(move |component| component.kind == *kind)
            })
            .map(|component| component.value)
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>()
    };
    // Suffixes come after a comma, as in the names the app puts together
    // (`contact_name::full_name`).
    let name = values(&["title", "given", "given2", "surname", "surname2"]).join(" ");
    std::iter::once(name.as_str())
        .filter(|name| !name.is_empty())
        .chain(values(&["generation", "credential"]))
        .collect::<Vec<_>>()
        .join(", ")
}

struct Export<'a> {
    card: &'a Card,
    lines: Vec<Line>,
    groups: HashSet<String>,
    next_group: usize,
}

impl<'a> Export<'a> {
    fn new(card: &'a Card) -> Self {
        let mut groups = HashSet::new();
        collect_groups(card, &mut groups);
        Self {
            card,
            lines: Vec::new(),
            groups,
            next_group: 0,
        }
    }

    /// A property group no other line uses.
    fn group(&mut self) -> String {
        loop {
            self.next_group += 1;
            let name = format!("item{}", self.next_group);
            if self.groups.insert(name.clone()) {
                return name;
            }
        }
    }

    fn object(&self, member: &str) -> Option<&'a Map<String, Value>> {
        self.card.get(member).and_then(Value::as_object)
    }

    /// The entries of an `Id[...]` member, most preferred first.
    fn entries(&self, member: &str) -> Vec<(&'a str, &'a Map<String, Value>)> {
        by_preference(self.object(member))
    }

    fn run(mut self) -> Vec<Line> {
        self.root();
        self.name();
        self.speak_to_as();
        self.nicknames();
        self.organizations();
        self.emails();
        self.phones();
        self.online_services();
        self.addresses();
        // A link of another kind still shows as a URL; JSPROP keeps the kind.
        self.uri_entries("links", |kind| match kind {
            Some("contact") => Some("CONTACT-URI"),
            _ => Some("URL"),
        });
        self.anniversaries();
        self.uri_entries("media", |kind| match kind {
            Some("photo") => Some("PHOTO"),
            Some("logo") => Some("LOGO"),
            Some("sound") => Some("SOUND"),
            _ => None,
        });
        self.preferred_languages();
        self.uri_entries("calendars", |kind| match kind {
            Some("calendar") => Some("CALURI"),
            Some("freeBusy") => Some("FBURL"),
            _ => None,
        });
        self.uri_entries("schedulingAddresses", |_| Some("CALADRURI"));
        self.uri_entries("cryptoKeys", |_| Some("KEY"));
        self.uri_entries("directories", |kind| match kind {
            Some("entry") => Some("SOURCE"),
            Some("directory") => Some("ORG-DIRECTORY"),
            _ => None,
        });
        self.personal_info();
        self.notes();
        self.keywords();
        self.members();
        self.related();
        self.timestamps();
        self.vcard_props();
        self.lines
    }

    fn root(&mut self) {
        let card = self.card;
        if let Some(product) = non_empty(card, "prodId") {
            self.lines.push(Line::new("PRODID", text(product)));
        }
        if let Some(uid) = str_member(card, "uid").filter(|uid| !uid.trim().is_empty()) {
            let value = if is_uri(uid) {
                uri(uid)
            } else {
                Some(text(uid))
            };
            if let Some(value) = value {
                self.lines.push(Line::new("UID", value));
            }
        }
        if let Some(kind) = str_member(card, "kind").filter(|kind| {
            matches!(
                *kind,
                "individual" | "group" | "org" | "location" | "device" | "application"
            )
        }) {
            self.lines.push(Line::new("KIND", kind));
        }
        if let Some(language) = non_empty(card, "language") {
            self.lines.push(Line::new("LANGUAGE", text(language)));
        }
    }

    fn timestamps(&mut self) {
        for (member, property) in [("created", "CREATED"), ("updated", "REV")] {
            if let Some(value) = str_member(self.card, member).and_then(utc_to_vcard) {
                self.lines.push(Line::new(property, value));
            }
        }
    }

    /// FN and N (RFC 9555 sections 2.5.2, 2.5.5 and 3.1).
    fn name(&mut self) {
        let empty = Map::new();
        let name = self.object("name").unwrap_or(&empty);
        let components = components(name);
        let mut full = Line::new("FN", String::new());
        if let Some(value) = non_empty(name, "full") {
            full.value = text(value);
        } else {
            let derived = derived_full_name(name);
            if !derived.is_empty() {
                full.value = text(&derived);
                full.params.push(Param::new("DERIVED", "TRUE"));
            }
        }
        self.lines.push(full);

        // Secondary surnames follow the surnames in the family name, and
        // generations lead the honorific suffixes (RFC 9555 Table 1,
        // Figure 52).
        let values = |kind: &str| -> Vec<&str> {
            components
                .iter()
                .filter(|component| component.kind == kind && !component.value.is_empty())
                .map(|component| component.value)
                .collect()
        };
        let (surnames, surnames2) = (values("surname"), values("surname2"));
        let (credentials, generations) = (values("credential"), values("generation"));
        let mut positions: Vec<Vec<&str>> = vec![Vec::new(); N_KINDS.len()];
        positions[0] = surnames.iter().chain(&surnames2).copied().collect();
        positions[1] = values("given");
        positions[2] = values("given2");
        positions[3] = values("title");
        positions[4] = generations.iter().chain(&credentials).copied().collect();
        positions[5] = surnames2;
        positions[6] = generations.clone();
        if positions.iter().all(Vec::is_empty) {
            return;
        }
        let mut seen = [0usize; 7];
        let mut entries = Vec::new();
        for component in &components {
            if component.kind == "separator" {
                entries.push(format!("s,{}", text(component.value)));
                continue;
            }
            let Some(position) = N_KINDS.iter().position(|kind| *kind == component.kind) else {
                continue;
            };
            if component.value.is_empty() {
                continue;
            }
            let index = seen[position] + if position == 4 { generations.len() } else { 0 };
            seen[position] += 1;
            entries.push(position_entry(position, index));
        }
        let mut line = Line::new("N", structured(&positions));
        if let Some(param) = jscomps(name, &entries) {
            line.params.push(param);
        }
        if let Some(Value::Object(sort_as)) = name.get("sortAs") {
            let mut sort: Vec<String> = N_KINDS
                .iter()
                .map(|kind| str_member(sort_as, kind).unwrap_or_default().to_owned())
                .collect();
            while sort.last().is_some_and(String::is_empty) {
                sort.pop();
            }
            if !sort.is_empty() && sort.iter().all(|value| !value.contains(',')) {
                line.params.push(Param {
                    name: "SORT-AS".into(),
                    values: sort,
                });
            }
        }
        let mut types = Vec::new();
        let params = vcard_params(name, &mut line, &mut types);
        if !types.is_empty() {
            line.params.push(Param {
                name: "TYPE".into(),
                values: types,
            });
        }
        line.params.extend(params);
        self.lines.push(line);
    }

    fn speak_to_as(&mut self) {
        let Some(speak) = self.object("speakToAs") else {
            return;
        };
        if let Some(gender) = non_empty(speak, "grammaticalGender") {
            self.lines.push(Line::new("GRAMGENDER", text(gender)));
        }
        let pronouns = by_preference(speak.get("pronouns").and_then(Value::as_object));
        for (key, object) in pronouns {
            if let Some(value) = non_empty(object, "pronouns") {
                self.finish(Line::new("PRONOUNS", text(value)), key, object, Vec::new());
            }
        }
    }

    fn nicknames(&mut self) {
        for (key, object) in self.entries("nicknames") {
            if let Some(name) = non_empty(object, "name") {
                self.finish(Line::new("NICKNAME", text(name)), key, object, Vec::new());
            }
        }
    }

    /// ORG, TITLE and ROLE. A title of an organization shares a property
    /// group with its ORG (RFC 9555 section 2.9.6).
    fn organizations(&mut self) {
        let organizations = self.entries("organizations");
        let titles = self.entries("titles");
        let mut org_groups: BTreeMap<&str, String> = BTreeMap::new();
        for (_, title) in &titles {
            let Some(id) = str_member(title, "organizationId") else {
                continue;
            };
            let Some((key, organization)) = organizations.iter().find(|(key, _)| *key == id) else {
                continue;
            };
            if org_groups.contains_key(key) {
                continue;
            }
            let group = organization
                .get("vCardParams")
                .and_then(|params| params.get("group"))
                .and_then(Value::as_str)
                .filter(|group| valid_name(group))
                .map(str::to_owned);
            let group = group.unwrap_or_else(|| self.group());
            org_groups.insert(key, group);
        }
        for (key, organization) in &organizations {
            let name = str_member(organization, "name").unwrap_or_default();
            let units: Vec<&Map<String, Value>> = organization
                .get("units")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_object)
                .collect();
            if name.is_empty() && units.is_empty() {
                continue;
            }
            let mut parts = vec![vec![name]];
            parts.extend(
                units
                    .iter()
                    .map(|unit| vec![str_member(unit, "name").unwrap_or_default()]),
            );
            let mut line = Line::new("ORG", structured(&parts));
            line.group = org_groups.get(key).cloned();
            let mut sort: Vec<String> = std::iter::once(str_member(organization, "sortAs"))
                .chain(units.iter().map(|unit| str_member(unit, "sortAs")))
                .map(|sort| sort.unwrap_or_default().to_owned())
                .collect();
            while sort.last().is_some_and(String::is_empty) {
                sort.pop();
            }
            if !sort.is_empty() && sort.iter().all(|value| !value.contains(',')) {
                line.params.push(Param {
                    name: "SORT-AS".into(),
                    values: sort,
                });
            }
            self.finish(line, key, organization, Vec::new());
        }
        for (key, title) in titles {
            let Some(name) = non_empty(title, "name") else {
                continue;
            };
            let property = match str_member(title, "kind") {
                Some("role") => "ROLE",
                _ => "TITLE",
            };
            let mut line = Line::new(property, text(name));
            line.group = str_member(title, "organizationId")
                .and_then(|id| org_groups.get(id))
                .cloned();
            self.finish(line, key, title, Vec::new());
        }
    }

    fn emails(&mut self) {
        for (key, object) in self.entries("emails") {
            if let Some(address) = non_empty(object, "address") {
                self.finish(Line::new("EMAIL", text(address)), key, object, Vec::new());
            }
        }
    }

    fn phones(&mut self) {
        for (key, object) in self.entries("phones") {
            let Some(number) = non_empty(object, "number") else {
                continue;
            };
            let mut line = Line::new("TEL", text(number));
            if is_uri(number) {
                let Some(value) = uri(number) else {
                    continue;
                };
                line.value = value;
                line.params.push(Param::new("VALUE", "uri"));
            }
            let types = set_keys(object.get("features"))
                .into_iter()
                .filter_map(|feature| {
                    TEL_FEATURES
                        .iter()
                        .find(|(_, known)| *known == feature)
                        .map(|(tel, _)| (*tel).to_owned())
                })
                .collect();
            self.finish(line, key, object, types);
        }
    }

    /// IMPP for services converted from it (RFC 9555 section 2.7.2),
    /// SOCIALPROFILE for the rest (section 2.7.5).
    fn online_services(&mut self) {
        for (key, object) in self.entries("onlineServices") {
            let address = non_empty(object, "uri").and_then(uri);
            let user = non_empty(object, "user");
            let impp = str_member(object, "vCardName")
                .is_some_and(|name| name.eq_ignore_ascii_case("impp"));
            let mut line = match (address, user) {
                (Some(address), user) => {
                    let mut line = Line::new(if impp { "IMPP" } else { "SOCIALPROFILE" }, address);
                    if let Some(user) = user {
                        line.params.push(Param::new("USERNAME", user));
                    }
                    line
                }
                (None, Some(user)) => Line::new("SOCIALPROFILE", text(user)).with("VALUE", "text"),
                (None, None) => continue,
            };
            if let Some(service) = non_empty(object, "service") {
                line.params.push(Param::new("SERVICE-TYPE", service));
            }
            self.finish(line, key, object, Vec::new());
        }
    }

    fn preferred_languages(&mut self) {
        for (key, object) in self.entries("preferredLanguages") {
            if let Some(language) = non_empty(object, "language") {
                self.finish(Line::new("LANG", text(language)), key, object, Vec::new());
            }
        }
    }

    /// Entries whose vCard value is the object's `uri`.
    fn uri_entries(
        &mut self,
        member: &str,
        property: impl Fn(Option<&str>) -> Option<&'static str>,
    ) {
        for (key, object) in self.entries(member) {
            let Some(property) = property(str_member(object, "kind")) else {
                continue;
            };
            let Some(value) = non_empty(object, "uri").and_then(uri) else {
                continue;
            };
            let mut line = Line::new(property, value);
            if property == "ORG-DIRECTORY"
                && let Some(index) = object
                    .get("listAs")
                    .and_then(Value::as_u64)
                    .filter(|index| *index > 0)
            {
                line.params.push(Param::new("INDEX", index.to_string()));
            }
            self.finish(line, key, object, Vec::new());
        }
    }

    /// ADR (RFC 9555 section 2.6.1). Every value goes to its RFC 9554
    /// component; the street and extended address components repeat them
    /// for older readers (Table 2).
    fn addresses(&mut self) {
        const EXTENDED: [&str; 4] = ["room", "floor", "apartment", "building"];
        const STREET: [&str; 7] = [
            "number",
            "name",
            "block",
            "direction",
            "landmark",
            "subdistrict",
            "district",
        ];
        let addresses = self.entries("addresses");
        let alone = addresses.len() == 1;
        for (key, address) in addresses {
            if self.location(key, address, alone) {
                continue;
            }
            let components = components(address);
            let ordered = address.get("isOrdered") == Some(&Value::Bool(true));
            let mut positions: Vec<Vec<&str>> = vec![Vec::new(); ADR_KINDS.len()];
            let mut entries = Vec::new();
            for component in &components {
                if component.kind == "separator" {
                    entries.push(format!("s,{}", text(component.value)));
                    continue;
                }
                // The designated position: the RFC 9554 component, not the
                // backward-compatible one.
                let Some(position) = ADR_KINDS
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, kind)| **kind == component.kind)
                    .map(|(position, _)| position)
                else {
                    continue;
                };
                if component.value.is_empty() {
                    continue;
                }
                entries.push(position_entry(position, positions[position].len()));
                positions[position].push(component.value);
            }
            let joined = |kinds: &[&str]| -> String {
                let values: Vec<&str> = if ordered {
                    components
                        .iter()
                        .filter(|component| {
                            kinds.contains(&component.kind) && !component.value.is_empty()
                        })
                        .map(|component| component.value)
                        .collect()
                } else {
                    kinds
                        .iter()
                        .flat_map(|kind| {
                            components.iter().filter(move |component| {
                                component.kind == *kind && !component.value.is_empty()
                            })
                        })
                        .map(|component| component.value)
                        .collect()
                };
                values.join(" ")
            };
            let (extended, street) = (joined(&EXTENDED), joined(&STREET));
            if !extended.is_empty() {
                positions[1] = vec![extended.as_str()];
            }
            if !street.is_empty() {
                positions[2] = vec![street.as_str()];
            }
            let mut line = Line::new("ADR", structured(&positions));
            if let Some(param) = jscomps(address, &entries) {
                line.params.push(param);
            }
            if let Some(full) = non_empty(address, "full") {
                line.params.push(Param::new("LABEL", full));
            }
            if let Some(coordinates) = non_empty(address, "coordinates") {
                line.params.push(Param::new("GEO", coordinates));
            }
            if let Some(zone) = non_empty(address, "timeZone") {
                line.params.push(Param::new("TZ", zone));
            }
            if let Some(code) = non_empty(address, "countryCode") {
                line.params.push(Param::new("CC", code));
            }
            self.finish(line, key, address, Vec::new());
        }
    }

    /// An address that only locates the contact goes back to the GEO and
    /// TZ properties it comes from (RFC 9555 sections 2.8.1 and 2.8.2),
    /// as an ADR without a value would read as an empty address. Unless it
    /// is the card's only address, a property group keeps it apart from
    /// the others (section 2.8.3).
    fn location(&mut self, key: &str, address: &Map<String, Value>, alone: bool) -> bool {
        let coordinates = non_empty(address, "coordinates");
        let zone = non_empty(address, "timeZone");
        let mut group = None;
        let only = address.iter().all(|(member, value)| match member.as_str() {
            "@type" => value.as_str() == Some("Address"),
            "coordinates" => coordinates.is_some_and(is_uri),
            // A zone that reads as a UTC offset would come back changed.
            "timeZone" => {
                zone.is_some_and(|zone| zone.trim() == zone && !zone.starts_with(['+', '-']))
            }
            "vCardParams" => match value.as_object() {
                Some(params) if params.len() == 1 => {
                    group = params
                        .get("group")
                        .and_then(Value::as_str)
                        .filter(|group| valid_name(group));
                    group.is_some()
                }
                _ => false,
            },
            _ => false,
        });
        if !only || (coordinates.is_none() && zone.is_none()) {
            return false;
        }
        let group = match group {
            Some(group) => Some(group.to_owned()),
            None if alone => None,
            None => Some(self.group()),
        };
        for (property, value) in [("GEO", coordinates.and_then(uri)), ("TZ", zone.map(text))] {
            let Some(value) = value else {
                continue;
            };
            let mut line = Line::new(property, value);
            line.group = group.clone();
            if is_id(key) {
                line.params.push(Param::new("PROP-ID", key));
            }
            self.lines.push(line);
        }
        true
    }

    /// BDAY, DEATHDATE and ANNIVERSARY with BIRTHPLACE and DEATHPLACE. A
    /// vCard has at most one of each (RFC 6350 section 6.2.5, RFC 6474).
    fn anniversaries(&mut self) {
        let mut written = HashSet::new();
        for (key, anniversary) in self.entries("anniversaries") {
            let (property, place_property) = match str_member(anniversary, "kind") {
                Some("birth") => ("BDAY", Some("BIRTHPLACE")),
                Some("death") => ("DEATHDATE", Some("DEATHPLACE")),
                Some("wedding") => ("ANNIVERSARY", None),
                _ => continue,
            };
            let Some(date) = anniversary.get("date").and_then(Value::as_object) else {
                continue;
            };
            let Some(value) = anniversary_date_to_vcard(date) else {
                continue;
            };
            if !written.insert(property) {
                continue;
            }
            let mut line = Line::new(property, value);
            if let Some(scale) = non_empty(date, "calendarScale")
                && date.get("@type").and_then(Value::as_str) != Some("Timestamp")
            {
                line.params.push(Param::new("CALSCALE", scale));
            }
            self.finish(line, key, anniversary, Vec::new());
            let place = anniversary.get("place").and_then(Value::as_object);
            if let (Some(place_property), Some(place)) = (place_property, place) {
                if let Some(full) = non_empty(place, "full") {
                    self.lines.push(Line::new(place_property, text(full)));
                } else if let Some(coordinates) = non_empty(place, "coordinates")
                    .filter(|value| value.to_ascii_lowercase().starts_with("geo:"))
                    .and_then(uri)
                {
                    self.lines
                        .push(Line::new(place_property, coordinates).with("VALUE", "uri"));
                }
            }
        }
    }

    fn personal_info(&mut self) {
        for (key, object) in self.entries("personalInfo") {
            let property = match str_member(object, "kind") {
                Some("expertise") => "EXPERTISE",
                Some("hobby") => "HOBBY",
                Some("interest") => "INTEREST",
                _ => continue,
            };
            let Some(value) = non_empty(object, "value") else {
                continue;
            };
            let mut line = Line::new(property, text(value));
            if let Some(level) = non_empty(object, "level") {
                let level = match (property, level) {
                    ("EXPERTISE", "low") => "beginner",
                    ("EXPERTISE", "medium") => "average",
                    ("EXPERTISE", "high") => "expert",
                    (_, level) => level,
                };
                line.params.push(Param::new("LEVEL", level));
            }
            if let Some(index) = object
                .get("listAs")
                .and_then(Value::as_u64)
                .filter(|index| *index > 0)
            {
                line.params.push(Param::new("INDEX", index.to_string()));
            }
            self.finish(line, key, object, Vec::new());
        }
    }

    fn notes(&mut self) {
        for (key, object) in self.entries("notes") {
            let Some(note) = non_empty(object, "note") else {
                continue;
            };
            let mut line = Line::new("NOTE", text(note));
            if let Some(created) = str_member(object, "created").and_then(utc_to_vcard) {
                line.params.push(Param::new("CREATED", created));
            }
            if let Some(author) = object.get("author").and_then(Value::as_object) {
                if let Some(uri) = non_empty(author, "uri") {
                    line.params.push(Param::new("AUTHOR", uri));
                }
                if let Some(name) = non_empty(author, "name") {
                    line.params.push(Param::new("AUTHOR-NAME", name));
                }
            }
            self.finish(line, key, object, Vec::new());
        }
    }

    fn keywords(&mut self) {
        let keywords: Vec<String> = set_keys(self.card.get("keywords"))
            .into_iter()
            .filter(|keyword| !keyword.is_empty())
            .map(text)
            .collect();
        if !keywords.is_empty() {
            self.lines.push(Line::new("CATEGORIES", keywords.join(",")));
        }
    }

    fn members(&mut self) {
        for member in set_keys(self.card.get("members")) {
            if let Some(value) = uri(member) {
                self.lines.push(Line::new("MEMBER", value));
            }
        }
    }

    fn related(&mut self) {
        let related: Vec<(&str, &Map<String, Value>)> = self
            .object("relatedTo")
            .into_iter()
            .flatten()
            .filter_map(|(key, value)| Some((key.as_str(), value.as_object()?)))
            .collect();
        for (related, object) in related {
            let mut line = if is_uri(related) {
                match uri(related) {
                    Some(value) => Line::new("RELATED", value),
                    None => continue,
                }
            } else {
                Line::new("RELATED", text(related)).with("VALUE", "text")
            };
            let mut types: Vec<String> = set_keys(object.get("relation"))
                .into_iter()
                .map(str::to_owned)
                .collect();
            let params = vcard_params(object, &mut line, &mut types);
            if !types.is_empty() {
                line.params.push(Param {
                    name: "TYPE".into(),
                    values: types,
                });
            }
            line.params.extend(params);
            self.lines.push(line);
        }
    }

    fn vcard_props(&mut self) {
        let props = self.card.get("vCardProps").and_then(Value::as_array);
        for prop in props.into_iter().flatten() {
            let Some(line) = jcard_line(prop) else {
                continue;
            };
            // These would change the card around them.
            if matches!(line.name.as_str(), "BEGIN" | "END" | "VERSION" | "JSPROP") {
                continue;
            }
            self.lines.push(line);
        }
    }

    /// Adds what every entry may carry (PROP-ID, TYPE for contexts, PREF,
    /// MEDIATYPE, the label and `vCardParams`) and stores the line.
    fn finish(
        &mut self,
        mut line: Line,
        key: &str,
        object: &Map<String, Value>,
        mut types: Vec<String>,
    ) {
        let caps = entry(&line.name).unwrap_or(Entry::NONE);
        if is_id(key) {
            line.params.insert(0, Param::new("PROP-ID", key));
        }
        if caps.has_contexts() {
            let mut contexts: Vec<String> = set_keys(object.get("contexts"))
                .into_iter()
                .filter_map(|context| match context {
                    "private" => Some("home"),
                    "work" => Some("work"),
                    "billing" | "delivery" if line.name == "ADR" => Some(context),
                    _ => None,
                })
                .map(str::to_owned)
                .collect();
            contexts.append(&mut types);
            types = contexts;
        }
        if caps.has_pref()
            && let Some(pref) = object
                .get("pref")
                .and_then(Value::as_u64)
                .filter(|pref| (1..=100).contains(pref))
        {
            line.params.push(Param::new("PREF", pref.to_string()));
        }
        if caps.has_media_type()
            && let Some(media) = non_empty(object, "mediaType")
        {
            line.params.push(Param::new("MEDIATYPE", media));
        }
        let params = vcard_params(object, &mut line, &mut types);
        if !types.is_empty() {
            line.params.push(Param {
                name: "TYPE".into(),
                values: types,
            });
        }
        line.params.extend(params);
        let label = non_empty(object, "label").filter(|_| caps.has_label());
        let Some(label) = label else {
            self.lines.push(line);
            return;
        };
        let group = match line.group.clone() {
            Some(group) => group,
            None => self.group(),
        };
        line.group = Some(group.clone());
        self.lines.push(line);
        self.lines.push(Line {
            group: Some(group),
            name: "X-ABLabel".into(),
            params: Vec::new(),
            value: text(label),
        });
    }
}

/// The parameters in an object's `vCardParams` (RFC 9555 section
/// 2.15.2). Sets the line's group, adds TYPE values to `types`, and
/// leaves out parameters the line already has or that would change how
/// it reads back.
fn vcard_params(
    object: &Map<String, Value>,
    line: &mut Line,
    types: &mut Vec<String>,
) -> Vec<Param> {
    let mut params = Vec::new();
    let Some(Value::Object(vcard_params)) = object.get("vCardParams") else {
        return params;
    };
    for (name, value) in vcard_params {
        let upper = name.to_ascii_uppercase();
        if !valid_name(&upper) {
            continue;
        }
        let values: Vec<String> = match value {
            Value::String(value) => vec![value.clone()],
            Value::Array(values) => values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            _ => continue,
        };
        if values.is_empty() {
            continue;
        }
        match upper.as_str() {
            "GROUP" => {
                if line.group.is_none() && valid_name(&values[0]) {
                    line.group = Some(values[0].clone());
                }
            }
            "TYPE" => types.extend(values),
            "VALUE" | "PROP-ID" | "JSCOMPS" | "JSPTR" | "PHONETIC" => {}
            _ if line.has_param(&upper) => {}
            _ => params.push(Param {
                name: upper,
                values,
            }),
        }
    }
    params
}

/// Every property group the card names, in lowercase.
fn collect_groups(object: &Map<String, Value>, groups: &mut HashSet<String>) {
    for (key, child) in object {
        match (key.as_str(), child) {
            ("vCardParams", Value::Object(params)) => {
                if let Some(group) = params.get("group").and_then(Value::as_str) {
                    groups.insert(group.to_ascii_lowercase());
                }
            }
            ("vCardProps", Value::Array(props)) => {
                for prop in props {
                    if let Some(group) = prop
                        .get(1)
                        .and_then(|params| params.get("group"))
                        .and_then(Value::as_str)
                    {
                        groups.insert(group.to_ascii_lowercase());
                    }
                }
            }
            (_, Value::Object(child)) => collect_groups(child, groups),
            (_, Value::Array(items)) => {
                for item in items.iter().filter_map(Value::as_object) {
                    collect_groups(item, groups);
                }
            }
            _ => {}
        }
    }
}
