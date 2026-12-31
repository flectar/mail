//! The public holidays that Google publishes as calendars. Google documents
//! their addresses nowhere, so everything known of them is here. Each country
//! and each language below was tried on 2026-12-26.

/// The countries and regions, by their ISO 3166 codes, each with Google's name
/// for its calendar.
const CALENDARS: [(&str, &str); 31] = [
    ("AT", "austrian"),
    ("AU", "australian"),
    ("BE", "be"),
    ("BR", "brazilian"),
    ("CA", "canadian"),
    ("CH", "ch"),
    ("CN", "china"),
    ("CZ", "czech"),
    ("DE", "german"),
    ("DK", "danish"),
    ("ES", "spain"),
    ("FR", "french"),
    ("GB", "uk"),
    ("HK", "hong_kong"),
    ("IE", "irish"),
    ("IN", "indian"),
    ("IT", "italian"),
    ("JP", "japanese"),
    ("KR", "south_korea"),
    ("MX", "mexican"),
    ("NL", "dutch"),
    ("NZ", "new_zealand"),
    ("PL", "polish"),
    ("PT", "portuguese"),
    ("RU", "russian"),
    ("SG", "singapore"),
    ("SK", "slovak"),
    ("TR", "turkish"),
    ("TW", "taiwan"),
    ("UA", "ukrainian"),
    ("US", "usa"),
];

/// The app's languages, by their catalogs, each as Google calls it. Google
/// answers any other with an error. It names a calendar in all of them, and
/// its holidays in the languages of the country and otherwise in English.
const LANGUAGES: [(&str, &str); 17] = [
    ("ar", "ar"),
    ("cs", "cs"),
    ("da", "da"),
    ("de", "de"),
    ("en", "en"),
    ("es", "es"),
    ("fr", "fr"),
    ("it", "it"),
    ("ja", "ja"),
    ("ko", "ko"),
    ("nl", "nl"),
    ("pt", "pt"),
    ("pt_BR", "pt-BR"),
    ("ru", "ru"),
    ("tr", "tr"),
    ("zh_Hans", "zh-CN"),
    ("zh_Hant", "zh-TW"),
];

/// The codes of the countries and regions with a calendar.
pub fn regions() -> impl Iterator<Item = &'static str> {
    CALENDARS.iter().map(|(region, _)| *region)
}

/// The address of the public holidays of `region`, for someone who reads
/// `language`, the name of one of the app's catalogs. "official" leaves out
/// days such as Valentine's Day, which the same calendar without it has.
pub fn address(region: &str, language: &str) -> Option<String> {
    let known = |list: &[(&str, &'static str)], code: &str| {
        list.iter()
            .find(|(known, _)| *known == code)
            .map(|(_, name)| *name)
    };
    let calendar = known(&CALENDARS, region)?;
    let language = known(&LANGUAGES, language).unwrap_or("en");
    Some(format!(
        "https://calendar.google.com/calendar/ical/{language}.{calendar}.official\
         %23holiday%40group.v.calendar.google.com/public/basic.ics"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holidays_come_in_the_language_of_the_app() {
        let of = |region, language| address(region, language).unwrap();
        assert_eq!(
            of("BR", "pt_BR"),
            "https://calendar.google.com/calendar/ical/pt-BR.brazilian.official\
             %23holiday%40group.v.calendar.google.com/public/basic.ics"
        );
        assert!(of("BR", "xx").contains("/en.brazilian.official%23"));
        assert_eq!(address("XX", "en"), None);
        assert!(regions().all(|region| address(region, "en").is_some()));
    }
}
