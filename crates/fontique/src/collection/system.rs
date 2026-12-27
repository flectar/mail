// Copyright 2024 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The system font collection.

#[cfg(not(all(feature = "system", any(target_os = "linux", target_os = "freebsd"))))]
use crate::generic::GenericFamilyMap;
#[cfg(all(feature = "system", any(target_os = "linux", target_os = "freebsd")))]
use crate::generic::LazyGenericFamilyMap as GenericFamilyMap;
use crate::{GenericFamily, backend::SystemFonts, family::FamilyId, family_name::FamilyNameMap};
#[cfg(feature = "system")]
use crate::{fallback::FallbackKey, family::FamilyInfo};
use alloc::sync::Arc;
#[cfg(feature = "system")]
use std::sync::{Mutex, PoisonError};

/// Data taken from the system font collection.
#[derive(Clone)]
pub(super) struct System {
    #[cfg(feature = "system")]
    fonts: Arc<Mutex<SystemFonts>>,
    family_names: Arc<FamilyNameMap>,
    generic_families: Arc<GenericFamilyMap>,
}

impl System {
    pub(super) fn new() -> Self {
        let fonts = SystemFonts::new();
        let family_names = fonts.name_map.clone();
        #[cfg(not(all(feature = "system", any(target_os = "linux", target_os = "freebsd"))))]
        let generic_families = fonts.generic_families.clone();
        #[cfg(all(feature = "system", any(target_os = "linux", target_os = "freebsd")))]
        let generic_families = Arc::default();
        #[cfg(feature = "system")]
        let fonts = Arc::new(Mutex::new(fonts));
        Self {
            #[cfg(feature = "system")]
            fonts,
            family_names,
            generic_families,
        }
    }

    pub(super) fn family_names(&self) -> &FamilyNameMap {
        &self.family_names
    }

    pub(super) fn family_id(&self, name: &str) -> Option<FamilyId> {
        self.family_names.get(name).map(|name| name.id())
    }

    pub(super) fn generic_family(&self, family: GenericFamily) -> &[FamilyId] {
        #[cfg(not(all(feature = "system", any(target_os = "linux", target_os = "freebsd"))))]
        return self.generic_families.get(family);
        // Fontconfig sorts all fonts for each generic family, so only for those that are used.
        #[cfg(all(feature = "system", any(target_os = "linux", target_os = "freebsd")))]
        self.generic_families.get(family, || {
            self.fonts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .generic_family(family)
        })
    }

    #[cfg(feature = "system")]
    pub(super) fn family(&self, id: FamilyId) -> Option<FamilyInfo> {
        // A lookup for another collection that panicked leaves the fonts usable.
        self.fonts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .family(id)
    }

    #[cfg(feature = "system")]
    pub(super) fn fallback(&self, key: FallbackKey) -> Option<FamilyId> {
        // Some platforms don't need mut System
        #[allow(unused_mut)]
        let mut fonts = self.fonts.lock().unwrap_or_else(PoisonError::into_inner);
        fonts.fallback(key)
    }
}
