// Copyright 2024 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The system font collection, by the names CoreText knows until all font files are read.

use crate::{
    GenericFamily,
    backend::{NotReadYet, SystemFonts, read_names},
    fallback::FallbackKey,
    family::{FamilyId, FamilyInfo},
    family_name::FamilyNameMap,
    generic::GenericFamilyMap,
};
use alloc::sync::Arc;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

/// Data taken from the system font collection.
#[derive(Clone)]
pub(super) struct System {
    /// Never held while waiting for `family_names`, which needs it.
    fonts: Arc<Mutex<SystemFonts>>,
    /// Every name in the font files, once they are read.
    family_names: Arc<OnceLock<Arc<FamilyNameMap>>>,
    generic_families: Arc<GenericFamilyMap>,
}

impl System {
    pub(super) fn new() -> Self {
        let system = Self::without_reading_all();
        // A font can have names CoreText doesn't list, such as those in other languages. If there
        // is no thread, whoever asks for one of them reads the files.
        let reader = system.clone();
        let _ = std::thread::Builder::new()
            .name("font-names".into())
            .spawn(move || {
                reader.family_names();
            });
        system
    }

    fn without_reading_all() -> Self {
        let fonts = SystemFonts::new();
        Self {
            generic_families: fonts.generic_families.clone(),
            fonts: Arc::new(Mutex::new(fonts)),
            family_names: Arc::default(),
        }
    }

    fn fonts(&self) -> MutexGuard<'_, SystemFonts> {
        // A lookup for another collection that panicked leaves the fonts usable.
        self.fonts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until all font files are read.
    pub(super) fn family_names(&self) -> &FamilyNameMap {
        self.family_names.get_or_init(|| {
            let files = self.fonts().files();
            let names = read_names(&files);
            self.fonts().add_all_names(names)
        })
    }

    /// Waits until all font files are read if CoreText doesn't list the name.
    pub(super) fn family_id(&self, name: &str) -> Option<FamilyId> {
        if self.family_names.get().is_none() {
            let found = self.fonts().find(name);
            if let Ok(family) = found {
                return family;
            }
        }
        self.family_names().get(name).map(|name| name.id())
    }

    pub(super) fn generic_family(&self, family: GenericFamily) -> &[FamilyId] {
        self.generic_families.get(family)
    }

    pub(super) fn family(&self, id: FamilyId) -> Option<FamilyInfo> {
        self.fonts().family(id)
    }

    pub(super) fn fallback(&self, key: FallbackKey) -> Option<FamilyId> {
        let found = self.fonts().fallback(key);
        found.unwrap_or_else(|NotReadYet| {
            self.family_names();
            self.fonts().fallback(key).unwrap_or(None)
        })
    }
}
