//! Languages named in the app's language (#240), from CLDR, as written in a
//! sentence: "This message is in German", "Translate into Spanish".

mod data {
    include!("names_data.rs");
}

/// The names in the app's language, else in English, a line for each language:
/// its tag, a tab and its name.
fn names_in(app_language: &str) -> &'static str {
    let wanted = app_language.replace('-', "_");
    data::NAMES
        .iter()
        .find(|(code, _)| code.eq_ignore_ascii_case(&wanted))
        .or_else(|| data::NAMES.iter().find(|(code, _)| *code == "en"))
        .map_or("", |(_, names)| names)
}

/// A language tag's name in the app's language, as written in a sentence.
/// A variant CLDR names, such as "pt-BR", has its own name, else it's named
/// as its language. `fallback` is for a tag CLDR has no name for, such as a
/// service's own name for it.
pub(crate) fn name(app_language: &str, tag: &str, fallback: &str) -> String {
    let names = names_in(app_language);
    let tag = tag.trim().replace('_', "-");
    let lookup = |wanted: &str| {
        names
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .find(|(code, _)| code.eq_ignore_ascii_case(wanted))
            .map(|(_, name)| name.to_owned())
    };
    let mut parts = tag.split('-');
    let primary = parts.next().unwrap_or_default().to_ascii_lowercase();
    let primary = match primary.as_str() {
        // Norwegian's codes are one language, named by its written standard.
        "no" | "nn" => "nb".to_owned(),
        "iw" => "he".to_owned(),
        "in" => "id".to_owned(),
        _ => primary,
    };
    // Chinese is named by its script: a Traditional region writes Hant.
    let chinese = |rest: &[&str]| {
        let traditional = rest.iter().any(|part| {
            ["hant", "tw", "hk", "mo"]
                .iter()
                .any(|value| part.eq_ignore_ascii_case(value))
        });
        if traditional { "zh-Hant" } else { "zh-Hans" }
    };
    let rest: Vec<&str> = parts.collect();
    let variant = if primary == "zh" && !rest.is_empty() {
        lookup(chinese(&rest))
    } else if rest.is_empty() {
        None
    } else {
        lookup(&tag)
    };
    variant.or_else(|| lookup(&primary)).unwrap_or_else(|| {
        if fallback.trim().is_empty() {
            tag.clone()
        } else {
            fallback.trim().to_owned()
        }
    })
}

/// A name as a menu or list shows it, capitalized, as CLDR's menus do.
pub(crate) fn menu_name(app_language: &str, tag: &str, fallback: &str) -> String {
    let name = name(app_language, tag, fallback);
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => name,
    }
}

/// A service's languages, each a tag and the service's own name for it, as a
/// list shows them, by name. Where two would look the same, such as Serbian
/// in both its scripts, a variant takes the service's name, and so does
/// Microsoft's "ku", which is Central Kurdish, beside Northern Kurdish.
pub(crate) fn menu_names(
    app_language: &str,
    targets: Vec<(String, String)>,
) -> Vec<(String, String)> {
    let shown: Vec<String> = targets
        .iter()
        .map(|(tag, service)| menu_name(app_language, tag, service))
        .collect();
    let northern = targets.iter().any(|(tag, _)| tag == "kmr");
    let mut named: Vec<(String, String)> = targets
        .into_iter()
        .zip(&shown)
        .map(|((tag, service), name)| {
            let twice = shown.iter().filter(|other| *other == name).count() > 1;
            let apart = (twice && tag.contains('-')) || (northern && tag == "ku");
            if apart && !service.trim().is_empty() {
                (tag, service.trim().to_owned())
            } else {
                (tag, name.clone())
            }
        })
        .collect();
    named.sort_by(|a, b| a.1.cmp(&b.1));
    named
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_in_the_app_s_language() {
        assert_eq!(menu_name("ar", "ar", ""), "العربية");
        assert_eq!(name("ar", "en", ""), "الإنجليزية");
        assert_eq!(name("en", "de", ""), "German");
        assert_eq!(name("es", "de", ""), "alemán");
        assert_eq!(menu_name("es", "de", ""), "Alemán");
        assert_eq!(name("de", "fr", ""), "Französisch");
        assert_eq!(name("zh_Hans", "en", ""), "英语");
    }

    #[test]
    fn variants_have_their_own_names_where_cldr_has_one() {
        assert_eq!(name("en", "pt-BR", ""), "Brazilian Portuguese");
        assert_eq!(name("en", "EN-GB", ""), "British English");
        assert_eq!(name("en", "zh-TW", ""), "Traditional Chinese");
        assert_eq!(name("en", "zh_Hans_CN", ""), "Simplified Chinese");
        // A variant without its own name is named as its language.
        assert_eq!(name("en", "de-AT", ""), "German");
        assert_eq!(name("en", "nn", ""), "Norwegian Bokmål");
    }

    #[test]
    fn every_line_is_a_tag_and_its_name() {
        for (code, names) in data::NAMES {
            assert!(names.lines().count() > 100, "{code}");
            for line in names.lines() {
                let fields: Vec<&str> = line.split('\t').collect();
                assert!(
                    matches!(fields[..], [tag, name] if !tag.is_empty() && !name.is_empty()),
                    "{code}: {line:?}"
                );
            }
        }
    }

    #[test]
    fn a_list_names_each_variant_apart() {
        let targets = [
            ("es", "Spanish"),
            ("es-MX", "Spanish (Mexico)"),
            ("sr-Cyrl", "Serbian (Cyrillic)"),
            ("sr-Latn", "Serbian (Latin)"),
            ("de", "German"),
            ("fr-CA", "French (Canada)"),
            ("ku", "Kurdish (Central)"),
            ("kmr", "Kurdish (Northern)"),
        ];
        let targets = targets.map(|(tag, name)| (tag.to_owned(), name.to_owned()));
        let named = menu_names("en", targets.to_vec());
        let named: Vec<(&str, &str)> = named
            .iter()
            .map(|(tag, name)| (tag.as_str(), name.as_str()))
            .collect();
        assert_eq!(
            named,
            [
                ("fr-CA", "Canadian French"),
                ("de", "German"),
                ("ku", "Kurdish (Central)"),
                ("kmr", "Kurdish (Northern)"),
                ("sr-Cyrl", "Serbian (Cyrillic)"),
                ("sr-Latn", "Serbian (Latin)"),
                ("es", "Spanish"),
                ("es-MX", "Spanish (Mexico)"),
            ]
        );
    }

    #[test]
    fn unknown_languages_fall_back() {
        // An app language without names uses English ones.
        assert_eq!(name("xx", "de", ""), "German");
        assert_eq!(name("en", "qaa", "Service name"), "Service name");
        assert_eq!(name("en", "qaa", ""), "qaa");
    }
}
