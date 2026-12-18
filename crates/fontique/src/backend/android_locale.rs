// SPDX-License-Identifier: Apache-2.0 OR MIT

use super::{FallbackKey, FamilyId, Language};

fn android_script_locale(locale: &Language) -> Option<Language> {
    if locale.language() != "zh" {
        return None;
    }
    let tag = match locale.script() {
        Some("Hans") => "zh-Hans",
        Some("Hant") => "zh-Hant",
        _ => match locale.region() {
            Some("HK" | "MO" | "TW") => "zh-Hant",
            _ => "zh-Hans",
        },
    };
    Language::parse(tag).ok()
}

pub(super) fn fallback(key: FallbackKey, entries: &[(Language, FamilyId)]) -> Option<FamilyId> {
    let locale = key.locale()?;
    entries
        .iter()
        .find(|(other, _)| locale == *other)
        .or_else(|| {
            let script_locale = android_script_locale(&locale)?;
            entries.iter().find(|(other, _)| script_locale == *other)
        })
        .map(|(_, id)| *id)
}
