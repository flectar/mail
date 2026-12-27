//! The countries and regions whose public holidays there are to subscribe
//! to, named in the app's language, from CLDR.

mod data {
    include!("regions_data.rs");
}

/// Each region's code and name in `language`, the name of one of the app's
/// catalogs, by name. The region of `system`, the system's locale, is first.
pub(super) fn named(language: &str, system: Option<&str>) -> Vec<(&'static str, &'static str)> {
    let names = |wanted: &str| {
        let found = data::NAMES.iter().find(|(code, _)| *code == wanted);
        found.map(|(_, names)| *names)
    };
    let mut regions: Vec<_> = names(language)
        .or_else(|| names("en"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .collect();
    let here = system.and_then(region);
    regions.sort_by_cached_key(|(region, name)| {
        let elsewhere = here.as_deref() != Some(*region);
        (elsewhere, sort_key(language, name))
    });
    regions
}

/// The region a locale names, such as AT for de-AT, de_AT.UTF-8 or
/// de-Latn-AT.
fn region(locale: &str) -> Option<String> {
    let locale = locale.split(['.', '@']).next()?;
    let part = locale
        .split(['-', '_'])
        .skip(1)
        .find(|part| part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_alphabetic()))?;
    Some(part.to_ascii_uppercase())
}

/// Sorts a name as its language does. An accent doesn't count, but in Czech
/// and Turkish it makes a letter of its own, right after the one without it.
fn sort_key(language: &str, name: &str) -> Vec<(char, bool)> {
    let own_letters = matches!(language, "cs" | "tr");
    name.chars()
        .map(|letter| {
            let plain = match letter {
                'Á' => 'A',
                'Ç' | 'Č' => 'C',
                'É' => 'E',
                'Í' | 'İ' => 'I',
                'Ö' => 'O',
                'Š' | 'Ş' => 'S',
                'Ü' => 'U',
                _ => return (letter, false),
            };
            (plain, own_letters)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use flectar_mail_core::calendar_subscriptions::holidays;

    #[test]
    fn every_region_has_a_name_in_every_language() {
        let catalogs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("lang");
        let catalogs = std::fs::read_dir(catalogs)
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().into_string().unwrap());
        for language in catalogs.chain(["en".to_owned()]) {
            assert!(data::NAMES.iter().any(|(code, _)| *code == language));
            let named = named(&language, None);
            for region in holidays::regions() {
                let name = named.iter().find(|(code, _)| *code == region);
                assert!(name.is_some_and(|(_, name)| !name.is_empty()), "{region}");
            }
        }
    }

    #[test]
    fn regions_are_sorted_as_the_language_does_with_ones_own_first() {
        let names = |language: &str, system: Option<&str>| -> Vec<_> {
            let named = named(language, system);
            named.into_iter().map(|(_, name)| name).collect()
        };
        let german = names("de", None);
        let place = |name: &str| german.iter().position(|other| *other == name).unwrap();
        assert!(place("Niederlande") < place("Österreich"));
        assert!(place("Österreich") < place("Polen"));
        assert_eq!(
            names("de", Some("de_AT.UTF-8"))[..2],
            ["Österreich", "Australien"]
        );
        assert_eq!(names("en", Some("zh-Hant-TW"))[0], "Taiwan");
        for elsewhere in ["en", "en-ZA", "C.UTF-8", "zh-Hant"] {
            assert_eq!(names("en", Some(elsewhere))[0], "Australia");
        }
        let czech = names("cs", None);
        let place = |start: &str| {
            let first = czech.iter().position(|name| name.starts_with(start));
            first.unwrap_or_else(|| panic!("{start}: {czech:?}"))
        };
        assert!(place("Spojen") < place("Š") && place("Š") < place("T"));
    }
}
