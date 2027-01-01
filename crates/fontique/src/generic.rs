// Copyright 2024 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Generic font families.

use super::FamilyId;
use crate::GenericFamily;
use smallvec::SmallVec;
#[cfg(all(feature = "system", any(target_os = "linux", target_os = "freebsd")))]
use {alloc::vec::Vec, std::sync::OnceLock};

type FamilyVec = SmallVec<[FamilyId; 2]>;
const COUNT: usize = GenericFamily::MAX_VALUE as usize + 1;

/// Maps generic families to family identifiers.
#[derive(Clone, Default, Debug)]
pub struct GenericFamilyMap {
    map: [FamilyVec; COUNT],
}

impl GenericFamilyMap {
    /// Returns the associated family identifiers for the given generic family.
    pub fn get(&self, generic: GenericFamily) -> &[FamilyId] {
        &self.map[generic as usize]
    }

    /// Sets the associated family identifiers for the given generic family.
    pub fn set(&mut self, generic: GenericFamily, families: impl Iterator<Item = FamilyId>) {
        let map = &mut self.map[generic as usize];
        map.clear();
        map.extend(families);
    }

    /// Appends the family identifiers to the list for the given generic family.
    pub fn append(&mut self, generic: GenericFamily, families: impl Iterator<Item = FamilyId>) {
        self.map[generic as usize].extend(families);
    }
}

/// Like [`GenericFamilyMap`], but each generic family is worked out when it is first asked for.
#[cfg(all(feature = "system", any(target_os = "linux", target_os = "freebsd")))]
#[derive(Default)]
pub(crate) struct LazyGenericFamilyMap {
    map: [OnceLock<Vec<FamilyId>>; COUNT],
}

#[cfg(all(feature = "system", any(target_os = "linux", target_os = "freebsd")))]
impl LazyGenericFamilyMap {
    /// Returns the family identifiers for the given generic family, those of `find` if nobody
    /// has asked for it before.
    pub(crate) fn get(
        &self,
        generic: GenericFamily,
        find: impl FnOnce() -> Vec<FamilyId>,
    ) -> &[FamilyId] {
        self.map[generic as usize].get_or_init(find)
    }
}
