//! The languages the UI is in: English and each catalog in lang/ that Weblate
//! has translated. Settings' picker, the system language and everything that
//! follows the UI language read this one list. A catalog Weblate is still
//! translating waits in `CATALOGS_IN_PROGRESS` until it's nearly complete.

use slint::{ModelRc, SharedString, VecModel};

use crate::AppWindow;
use crate::translation::names;
use crate::ui_message::{UiMessage, translated};

pub(crate) use flectar_mail_ui::languages::UI_LANGUAGES;

/// Catalogs Weblate is still translating, which the UI doesn't bundle yet, so
/// no language is listed under its own name while it's mostly English. One
/// moves to [`UI_LANGUAGES`] once Weblate has it nearly complete. A code can
/// be listed before Weblate's pull request brings its catalog.
#[cfg(test)]
const CATALOGS_IN_PROGRESS: [&str; 5] = ["ar", "ca", "pt", "vi", "zh_Hant"];

/// A stored or synced preference as one of [`UI_LANGUAGES`], or "system".
pub(crate) fn normalized_language_preference(language: &str) -> &'static str {
    UI_LANGUAGES
        .into_iter()
        .find(|code| *code == language)
        .or_else(|| bundled_language_for_locale(language))
        .unwrap_or("system")
}

/// The UI language for a system locale such as "it-IT" or "pt_PT.UTF-8".
pub(crate) fn bundled_language_for_locale(locale: &str) -> Option<&'static str> {
    let mut subtags = locale
        .split(['-', '_', '.', '@'])
        .filter(|part| !part.is_empty());
    let language = subtags.next()?.to_ascii_lowercase();
    match language.as_str() {
        // Bare `zh` defaults to Hans. A Hant script or Traditional Chinese
        // region must not fall back to the Simplified Chinese catalog.
        "zh" => {
            let is_traditional = subtags.next().is_some_and(|subtag| {
                ["hant", "tw", "hk", "mo"]
                    .iter()
                    .any(|value| subtag.eq_ignore_ascii_case(value))
            });
            (!is_traditional).then_some("zh_Hans")
        }
        // Brazilian Portuguese serves every region while lang/pt is in
        // progress, as Firefox's language negotiation matches a requested
        // region to another one.
        "pt" => Some("pt_BR"),
        language => UI_LANGUAGES.into_iter().find(|code| *code == language),
    }
}

/// The UI language for the system's preferred languages, in order: the first
/// one with a catalog, as gettext reads `LANGUAGE`, else English.
fn first_bundled(locales: impl IntoIterator<Item = String>) -> &'static str {
    locales
        .into_iter()
        .find_map(|locale| bundled_language_for_locale(&locale))
        .unwrap_or("en")
}

/// The catalog the UI shows for a normalized preference.
pub(crate) fn selected_language(mode: &'static str) -> &'static str {
    match mode {
        "system" => first_bundled(crate::platform::system_languages()),
        language => language,
    }
}

/// Settings' Display language choices: the system's language, then each
/// language named in itself, as language pickers do, so it can be found from
/// a UI in any language.
fn choices(system: SharedString) -> Vec<(&'static str, SharedString)> {
    let mut named: Vec<(&'static str, SharedString)> = UI_LANGUAGES
        .into_iter()
        .map(|code| (code, names::menu_name(code, code, code).into()))
        .collect();
    named.sort_by(|a, b| a.1.cmp(&b.1));
    named.insert(0, ("system", system));
    named
}

/// Show the picker's choices, with `mode` chosen, once the UI is in its
/// language.
pub(crate) fn show_choices(app: &AppWindow, mode: &str) {
    let choices = choices(translated(app, &UiMessage::plain("System language")));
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
            assert_eq!(bundled_language_for_locale(locale), expected, "{locale}");
        }
    }

    #[test]
    fn system_language_is_the_first_preferred_language_with_a_catalog() {
        let locales = |list: &[&str]| list.iter().map(|l| (*l).to_owned()).collect::<Vec<_>>();
        assert_eq!(first_bundled(locales(&["it-IT", "en-US"])), "it");
        assert_eq!(first_bundled(locales(&["uk-UA", "ru-RU", "en-US"])), "ru");
        assert_eq!(first_bundled(locales(&["en-US", "it-IT"])), "en");
        assert_eq!(first_bundled(locales(&["zh-TW", "ja-JP"])), "ja");
        assert_eq!(first_bundled(locales(&["ko-KR"])), "ko");
        assert_eq!(first_bundled(locales(&["pl-PL"])), "en");
        assert_eq!(first_bundled(locales(&[])), "en");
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
    fn ios_declares_every_ui_language() {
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
        use slint::Model;
        use slint::platform::{
            Platform, WindowAdapter,
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
        };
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
        show_choices(&app, "it");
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
        show_choices(&app, "system");
        assert_eq!(app.get_language_index(), 0);
        assert_eq!(list(app.get_language_choices())[0], "System language");
    }

    #[test]
    fn the_windows_package_declares_every_ui_language() {
        let manifest = include_str!("../platform/windows/msix/AppxManifest.xml.in");
        for code in UI_LANGUAGES {
            let tag = match code {
                "en" => "en-US".to_owned(),
                code => code.replace('_', "-"),
            };
            assert!(
                manifest.contains(&format!("<Resource Language=\"{tag}\" />")),
                "AppxManifest.xml.in lacks {tag}"
            );
        }
    }
}
