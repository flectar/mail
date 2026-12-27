// SPDX-License-Identifier: Apache-2.0 OR MIT

use super::FamilyId;
use roxmltree::Node;
use std::{collections::HashMap, string::String, vec::Vec};

/// Whether `fonts.xml` names its fonts only by file, as it does up to
/// Android 11. Android 12 added `postScriptName`.
pub(super) fn only_files(familyset: Node<'_, '_>) -> bool {
    !familyset
        .descendants()
        .any(|node| node.has_attribute("postScriptName"))
}

/// The installed families by font file name and index in that file.
#[derive(Default)]
pub(super) struct FontFiles(HashMap<String, Vec<(u32, FamilyId)>>);

impl FontFiles {
    pub(super) fn insert(&mut self, file: &str, index: u32, family: FamilyId) {
        self.0.entry(file.into()).or_default().push((index, family));
    }

    /// The family of the first `<font>` in `nodes` that is installed.
    pub(super) fn family(&self, nodes: &[Node<'_, '_>]) -> Option<&FamilyId> {
        nodes.iter().find_map(|node| {
            // Line breaks can surround the name.
            let faces = self.0.get(node.text()?.trim())?;
            let index = match node.attribute("index") {
                Some(index) => index.parse().ok()?,
                None => 0,
            };
            faces
                .iter()
                .find(|(face, _)| *face == index)
                .map(|(_, family)| family)
        })
    }
}

/// The languages of a family. Android 9 separates them with a space, later
/// versions with a comma.
pub(super) fn langs(lang: &str) -> impl Iterator<Item = &str> {
    lang.split([',', ' ']).filter(|lang| !lang.is_empty())
}
