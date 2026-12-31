//! The languages the interface is offered in. This crate's build script and the
//! app's read the list too, so that only these catalogs of `lang/` are bundled.

/// The UI's languages, by their catalogs' names. English is the source and has
/// no catalog.
pub const UI_LANGUAGES: [&str; 14] = [
    "en", "cs", "da", "de", "es", "fr", "it", "ja", "ko", "nl", "pt_BR", "ru", "tr", "zh_Hans",
];
