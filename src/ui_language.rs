//! The languages the UI is in: English and each catalog in lang/ that Weblate
//! has translated. Settings' picker, the system language and everything that
//! follows the UI language read this one list. A catalog Weblate is still
//! translating waits in `CATALOGS_IN_PROGRESS` until it's nearly complete.

use slint::{ModelRc, SharedString, VecModel};

use crate::AppWindow;
use crate::translation::names;
use crate::ui_message::{UiMessage, translated};

pub(crate) use flectar_mail_ui::languages::UI_LANGUAGES;

/// Whether the interface goes from right to left in the language it's in.
/// `FLECTAR_RIGHT_TO_LEFT` turns it around in any, to try it before one that
/// reads this way is offered.
pub(crate) fn reads_right_to_left(language: &str) -> bool {
    flectar_mail_core::translate::right_to_left(language)
        || std::env::var_os("FLECTAR_RIGHT_TO_LEFT").is_some_and(|value| value == "1")
}

/// Catalogs Weblate is still translating, which the UI doesn't bundle yet, so
/// no language is listed under its own name while it's mostly English. One
/// moves to [`UI_LANGUAGES`] once Weblate has it nearly complete. A code can
/// be listed before Weblate's pull request brings its catalog.
#[cfg(test)]
const CATALOGS_IN_PROGRESS: [&str; 5] = ["ar", "ca", "pt", "vi", "zh_Hant"];

/// A stored or synced preference as one of [`UI_LANGUAGES`], or "system".
pub(crate) fn normalized_language_preference(language: &str) -> &'static str {
    catalog_for_locale(language, &UI_LANGUAGES).unwrap_or("system")
}

/// The language and region a locale such as `en_US.UTF-8` or `zh-Hans-TW`
/// names, such as "en" and "US", or "zh" and "TW".
pub(crate) fn language_and_region(locale: Option<&str>) -> (String, Option<String>) {
    let tag = locale
        .and_then(|locale| locale.split(['.', '@']).next())
        .unwrap_or_default();
    let mut subtags = tag.split(['-', '_']).filter(|subtag| !subtag.is_empty());
    let language = subtags.next().unwrap_or_default().to_ascii_lowercase();
    let region = subtags
        .take_while(|subtag| subtag.len() != 1)
        .find(|subtag| {
            (subtag.len() == 2 && subtag.bytes().all(|byte| byte.is_ascii_alphabetic()))
                || (subtag.len() == 3 && subtag.bytes().all(|byte| byte.is_ascii_digit()))
        })
        .map(str::to_ascii_uppercase);
    (language, region)
}

/// POSIX can set separate regional preferences for numbers and times.
pub(crate) fn regional_locale(_category: &str) -> Option<String> {
    #[cfg(all(desktop, unix, not(target_os = "macos")))]
    {
        for name in ["LC_ALL", _category, "LANG"] {
            if let Ok(value) = std::env::var(name)
                && !value.is_empty()
            {
                return Some(value);
            }
        }
    }
    None
}

/// The UI language for a system locale such as "it-IT" or "pt_PT.UTF-8".
pub(crate) fn catalog_for_locale(locale: &str, offered: &[&'static str]) -> Option<&'static str> {
    if let Some(&code) = offered.iter().find(|&&code| code == locale) {
        return Some(code);
    }
    let mut subtags = locale
        .split(['-', '_', '.', '@'])
        .filter(|part| !part.is_empty());
    let language = subtags.next()?.to_ascii_lowercase();
    let wanted = match language.as_str() {
        // Bare `zh` defaults to Hans. A Hant script or Traditional Chinese
        // region must not fall back to the Simplified Chinese catalog.
        "zh" => {
            let is_traditional = subtags.next().is_some_and(|subtag| {
                ["hant", "tw", "hk", "mo"]
                    .iter()
                    .any(|value| subtag.eq_ignore_ascii_case(value))
            });
            (!is_traditional).then_some("zh_Hans")?
        }
        // Brazilian Portuguese serves every region while lang/pt is in
        // progress, as Firefox's language negotiation matches a requested
        // region to another one.
        "pt" => "pt_BR",
        language => language,
    };
    offered.iter().copied().find(|code| *code == wanted)
}

/// The preference shown in Settings and the catalog actually selected.
/// A system preference follows the first offered language in the OS list.
pub(crate) fn resolve<I: IntoIterator<Item = String>>(
    preference: &str,
    offered: &[&'static str],
    system: impl FnOnce() -> I,
) -> (&'static str, &'static str) {
    if let Some(code) = catalog_for_locale(preference, offered) {
        return (code, code);
    }
    let selected = system()
        .into_iter()
        .find_map(|locale| catalog_for_locale(&locale, offered))
        .unwrap_or("en");
    ("system", selected)
}

/// Settings' Display language choices: the system's language, then each
/// language named in itself, as language pickers do, so it can be found from
/// a UI in any language.
fn choices(system: SharedString, offered: &[&'static str]) -> Vec<(&'static str, SharedString)> {
    let mut named: Vec<(&'static str, SharedString)> = offered
        .iter()
        .map(|&code| (code, names::menu_name(code, code, code).into()))
        .collect();
    named.sort_by(|a, b| a.1.cmp(&b.1));
    named.insert(0, ("system", system));
    named
}

/// Show the picker's choices, with `mode` chosen, once the UI is in its
/// language.
pub(crate) fn show_choices(app: &AppWindow, mode: &str, offered: &[&'static str]) {
    let choices = choices(
        translated(app, &UiMessage::plain("System language")),
        offered,
    );
    let index = choices
        .iter()
        .position(|(code, _)| *code == mode)
        .unwrap_or(0);
    let (codes, names): (Vec<SharedString>, Vec<SharedString>) = choices
        .into_iter()
        .map(|(code, name)| (SharedString::from(code), name))
        .unzip();
    app.set_language_codes(ModelRc::new(VecModel::from(codes)));
    app.set_language_choices(ModelRc::new(VecModel::from(names)));
    app.set_language_index(i32::try_from(index).unwrap_or(0));
}

/// The window chooses a language before the mailbox state exists. Forward
/// that first choice as well as later changes, even if opening the store fails.
pub(crate) fn connect_host(
    app: &AppWindow,
    host: crate::AppLanguage,
    changed: impl Fn() + 'static,
) {
    host.set(&app.get_language_mode(), crate::number_format::language());
    app.on_app_language_changed(move |mode, selected| {
        host.set(&mode, &selected);
        changed();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_preferences_use_the_bundled_catalog_name() {
        for code in UI_LANGUAGES {
            assert_eq!(normalized_language_preference(code), code);
        }
        assert_eq!(normalized_language_preference("system"), "system");
        assert_eq!(normalized_language_preference("ru-RU"), "ru");
        assert_eq!(normalized_language_preference("ru_RU"), "ru");
        assert_eq!(normalized_language_preference("zh-Hans"), "zh_Hans");
        assert_eq!(normalized_language_preference("zh"), "zh_Hans");
        assert_eq!(normalized_language_preference("pt-BR"), "pt_BR");
        assert_eq!(normalized_language_preference("it-IT"), "it");
        assert_eq!(normalized_language_preference("zh_TW"), "system");
        assert_eq!(normalized_language_preference("unknown"), "system");
        assert_eq!(normalized_language_preference(""), "system");
    }

    #[test]
    fn language_system_locales_select_only_compatible_bundled_catalogs() {
        for (locale, expected) in [
            ("en_US", Some("en")),
            ("en-GB", Some("en")),
            ("cs-CZ", Some("cs")),
            ("cs_CZ.UTF-8", Some("cs")),
            ("es_MX.UTF-8", Some("es")),
            ("tr-TR", Some("tr")),
            ("ru", Some("ru")),
            ("ru_RU.UTF-8", Some("ru")),
            ("ru-RU", Some("ru")),
            ("ru_UA", Some("ru")),
            ("RU-ru", Some("ru")),
            ("it-IT", Some("it")),
            ("it_CH.UTF-8", Some("it")),
            ("de-AT", Some("de")),
            ("fr-CA", Some("fr")),
            ("nl-BE", Some("nl")),
            ("da-DK", Some("da")),
            ("ja-JP", Some("ja")),
            ("pt-BR", Some("pt_BR")),
            ("pt_PT.UTF-8", Some("pt_BR")),
            ("pt", Some("pt_BR")),
            ("zh", Some("zh_Hans")),
            ("zh_CN.UTF-8", Some("zh_Hans")),
            ("zh-Hans-CN", Some("zh_Hans")),
            ("zh_SG", Some("zh_Hans")),
            ("zh-Hans-TW", Some("zh_Hans")),
            ("zh_TW", None),
            ("zh_HK", None),
            ("zh_MO", None),
            ("zh-Hant-CN", None),
            ("ko-KR", Some("ko")),
            ("pl-PL", None),
            ("C", None),
            ("POSIX", None),
            // Catalog names are not language subtags.
            ("zh_hans", Some("zh_Hans")),
            ("pt_br", Some("pt_BR")),
        ] {
            assert_eq!(
                catalog_for_locale(locale, &UI_LANGUAGES),
                expected,
                "{locale}"
            );
        }
    }

    #[test]
    fn system_language_is_the_first_preferred_language_with_a_catalog() {
        let first = |list: &[&str]| {
            resolve("system", &UI_LANGUAGES, || {
                list.iter().map(|s| s.to_string())
            })
            .1
        };
        assert_eq!(first(&["it-IT", "en-US"]), "it");
        assert_eq!(first(&["uk-UA", "ru-RU", "en-US"]), "ru");
        assert_eq!(first(&["en-US", "it-IT"]), "en");
        assert_eq!(first(&["zh-TW", "ja-JP"]), "ja");
        assert_eq!(first(&["ko-KR"]), "ko");
        assert_eq!(first(&["pl-PL"]), "en");
        assert_eq!(first(&[]), "en");
    }

    #[test]
    fn when_offered_arabic_matches_regions_and_keeps_an_explicit_choice() {
        let offered = &["en", "ar", "fr"];
        for locale in ["ar", "ar-EG", "ar-SA", "ar_MA.UTF-8", "AR-Arab-EG"] {
            let system = || ["xx".to_owned(), locale.to_owned(), "fr".to_owned()].into_iter();
            assert_eq!(resolve("system", offered, system), ("system", "ar"));
            assert_eq!(resolve("en", offered, system), ("en", "en"));
            assert_eq!(
                resolve(locale, offered, || ["en-US".into()].into_iter()),
                ("ar", "ar")
            );
        }
        let list = choices("System".into(), offered);
        assert_eq!(
            list.iter().map(|(code, _)| *code).collect::<Vec<_>>(),
            ["system", "en", "fr", "ar"]
        );
        assert_eq!(list[3].1, "العربية");
    }

    #[test]
    fn an_unreleased_catalog_cannot_set_the_interface_direction() {
        assert!(CATALOGS_IN_PROGRESS.contains(&"ar"));
        assert_eq!(normalized_language_preference("ar"), "system");
        assert_eq!(normalized_language_preference("ar-EG"), "system");
        assert_eq!(
            resolve("system", &UI_LANGUAGES, || ["ar_EG.UTF-8".into()]
                .into_iter()),
            ("system", "en")
        );
        let (_, selected) = resolve("system", &UI_LANGUAGES, || {
            ["ar-MA".into(), "fr-MA".into()].into_iter()
        });
        assert_eq!(selected, "fr");
        assert!(!flectar_mail_core::translate::right_to_left(selected));
        assert!(flectar_mail_core::translate::right_to_left("ar"));
    }

    #[test]
    fn every_catalog_is_offered_or_in_progress() {
        let lang = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("lang");
        let catalogs: Vec<String> = std::fs::read_dir(&lang)
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect();
        for catalog in &catalogs {
            assert!(
                UI_LANGUAGES.contains(&catalog.as_str())
                    || CATALOGS_IN_PROGRESS.contains(&catalog.as_str()),
                "lang/{catalog} needs its code in UI_LANGUAGES or CATALOGS_IN_PROGRESS"
            );
        }
        for code in UI_LANGUAGES {
            assert!(
                code == "en" || catalogs.iter().any(|catalog| catalog == code),
                "UI language {code} has no catalog in lang/"
            );
            assert!(
                !CATALOGS_IN_PROGRESS.contains(&code),
                "{code} is both offered and in progress"
            );
        }
    }

    /// The App Store lists the languages the iOS app declares, and iOS shows
    /// its own parts of the app in them.
    #[test]
    fn ios_declares_exactly_the_offered_languages() {
        let project = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("platform/ios/project.yml"),
        )
        .unwrap();
        let declared: Vec<&str> = project
            .lines()
            .find_map(|line| line.trim().strip_prefix("CFBundleLocalizations:"))
            .expect("platform/ios/project.yml declares CFBundleLocalizations")
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .split(',')
            .map(str::trim)
            .collect();
        let languages: Vec<String> = UI_LANGUAGES
            .iter()
            .map(|code| code.replace('_', "-"))
            .collect();
        assert_eq!(
            declared, languages,
            "CFBundleLocalizations in platform/ios/project.yml and platform/ios/Info.plist should list UI_LANGUAGES"
        );
        let plist = include_str!("../platform/ios/Info.plist");
        let (_, localizations) = plist
            .split_once("<key>CFBundleLocalizations</key>")
            .unwrap();
        let (array, _) = localizations.split_once("</array>").unwrap();
        let tags: Vec<_> = array
            .lines()
            .filter_map(|line| {
                line.trim()
                    .strip_prefix("<string>")?
                    .strip_suffix("</string>")
            })
            .collect();
        assert_eq!(tags, languages, "CFBundleLocalizations in Info.plist");
    }

    /// macOS shows its own parts of the app, such as the About window and
    /// Services, in the languages the bundle declares, and offers them for
    /// the app in System Settings.
    #[test]
    fn macos_declares_every_ui_language() {
        let plist = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("platform/macos/Info.plist.in"),
        )
        .unwrap();
        let declared: Vec<&str> = plist
            .split_once("<key>CFBundleLocalizations</key>")
            .and_then(|(_, rest)| rest.split_once("</array>"))
            .expect("platform/macos/Info.plist.in declares CFBundleLocalizations")
            .0
            .split("<string>")
            .skip(1)
            .filter_map(|entry| Some(entry.split_once("</string>")?.0))
            .collect();
        let languages: Vec<String> = UI_LANGUAGES
            .iter()
            .map(|code| code.replace('_', "-"))
            .collect();
        assert_eq!(declared, languages);
    }

    #[test]
    fn every_ui_language_is_bundled_and_named_in_itself() {
        use slint::platform::{
            Platform, WindowAdapter,
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
        };
        use slint::{ComponentHandle, Model};
        use std::rc::Rc;

        struct Headless;
        impl Platform for Headless {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
            }
        }
        slint::platform::set_platform(Box::new(Headless)).unwrap();
        let app = AppWindow::new().unwrap();

        for code in UI_LANGUAGES {
            slint::select_bundled_translation(code)
                .unwrap_or_else(|error| panic!("{code} is not bundled: {error:?}"));
            assert!(
                flectar_mail_core::ai::ui_language_name(code).is_some(),
                "AI replies need a name for {code}"
            );
        }

        for code in CATALOGS_IN_PROGRESS {
            assert!(
                slint::select_bundled_translation(code).is_err(),
                "{code} is bundled, but not offered yet"
            );
        }

        // Italian chosen, with the UI in Italian.
        slint::select_bundled_translation("it").unwrap();
        show_choices(&app, "it", &UI_LANGUAGES);
        let list = |model: ModelRc<SharedString>| -> Vec<String> {
            model.iter().map(|value| value.to_string()).collect()
        };
        assert_eq!(
            list(app.get_language_choices()),
            [
                "Lingua di sistema",
                "Dansk",
                "Deutsch",
                "English",
                "Español",
                "Français",
                "Italiano",
                "Nederlands",
                "Português",
                "Türkçe",
                "Čeština",
                "Русский",
                "日本語",
                "简体中文",
                "한국어",
            ]
        );
        let codes = list(app.get_language_codes());
        assert_eq!(codes[0], "system");
        let index = usize::try_from(app.get_language_index()).unwrap();
        assert_eq!(codes[index], "it");

        // Following the system selects the first choice.
        slint::select_bundled_translation("en").unwrap();
        show_choices(&app, "system", &UI_LANGUAGES);
        assert_eq!(app.get_language_index(), 0);
        assert_eq!(list(app.get_language_choices())[0], "System language");

        // Use the real Arabic bundle as soon as Weblate supplies it, even
        // while Settings still omits it. Before then, exercise the failure
        // path with a missing bundle and a stale RTL flag.
        let bundled = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("lang/ar/LC_MESSAGES/flectar-mail.po")
            .is_file();
        let mut candidate = UI_LANGUAGES.to_vec();
        if !candidate.contains(&"ar") {
            candidate.push("ar");
        }
        let direction = app.global::<crate::UiDirection>();
        crate::direction::apply(&direction, !bundled);
        crate::apply_language_from(&app, "ar-EG", &candidate);
        assert_eq!(direction.get_right_to_left(), bundled);
        assert_eq!(
            crate::number_format::language(),
            if bundled { "ar" } else { "en" }
        );
        let index = app.get_language_index() as usize;
        assert_eq!(app.get_language_codes().row_data(index).unwrap(), "ar");
        assert_eq!(
            app.get_language_choices().row_data(index).unwrap(),
            "العربية"
        );
        crate::apply_language_from(&app, "en", &candidate);
        assert!(!direction.get_right_to_left());
        assert_eq!(crate::number_format::language(), "en");
        assert_eq!(
            app.get_language_choices().row_data(0).unwrap(),
            "System language"
        );
    }

    #[test]
    fn the_windows_package_declares_exactly_the_offered_languages() {
        let manifest = include_str!("../platform/windows/msix/AppxManifest.xml.in");
        let declared: Vec<_> = manifest
            .lines()
            .filter_map(|line| {
                line.trim()
                    .strip_prefix("<Resource Language=\"")?
                    .strip_suffix("\" />")
            })
            .collect();
        let languages: Vec<_> = UI_LANGUAGES
            .iter()
            .map(|&code| match code {
                "en" => "en-US".to_owned(),
                code => code.replace('_', "-"),
            })
            .collect();
        assert_eq!(declared, languages, "Resources in AppxManifest.xml.in");
    }
}
