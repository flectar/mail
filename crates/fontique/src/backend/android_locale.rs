// SPDX-License-Identifier: Apache-2.0 OR MIT

use super::{FallbackKey, FamilyId, Language};

pub(super) fn fallback(key: FallbackKey, entries: &[(Language, FamilyId)]) -> Option<FamilyId> {
    let locale = key.locale()?;
    if let Some((_, id)) = entries.iter().find(|(other, _)| *other == locale) {
        return Some(*id);
    }

    // FallbackKey normalizes Chinese Han requests to these five regions.
    // Android's fonts.xml can name the script with or without the region.
    let region = locale.region()?;
    let script = match (locale.language(), region) {
        ("zh", "CN" | "SG") => "Hans",
        ("zh", "HK" | "MO" | "TW") => "Hant",
        _ => return None,
    };

    // Keep the first script match in file order while looking for a closer
    // match, such as zh-Hant-HK for zh-HK.
    let mut generic = None;
    for (other, id) in entries {
        if other.language() != "zh" || other.script() != Some(script) {
            continue;
        }
        match other.region() {
            Some(other_region) if other_region == region => return Some(*id),
            None if generic.is_none() => generic = Some(*id),
            _ => {}
        }
    }
    generic
}
