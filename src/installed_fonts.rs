//! The font families installed on the device, which the composer offers by name after its
//! default, serif and fixed-width fonts (`rich_compose::FontFamily`, #840). A picker finds one
//! by searching their names, as the sender picker finds an address, and opens on the font in
//! use.
//!
//! Desktops and OpenHarmony's 2in1 form factor list them. Phones and tablets don't:
//! Android's and iOS's fonts aren't files the composer reads, and OpenHarmony lists the
//! system's fonts to apps only on PCs and 2-in-1 devices, though every device has them in
//! `/system/fonts`.
//!
//! Listing them reads every font file's names, so it happens once. A compose editor loads the
//! system's fonts anyway, and lists them from its own database when it's made. Without one,
//! as when Settings asks first, a thread of its own loads them.

use crate::InstalledFonts;
use crate::rich_compose::FontFamily;
use cosmic_text::fontdb::{Database, Source};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::sync::{Arc, Mutex};

static FAMILIES: Mutex<Option<Arc<[SharedString]>>> = Mutex::new(None);
static LOAD_LOCK: Mutex<()> = Mutex::new(());

fn cached_families() -> Option<Arc<[SharedString]>> {
    FAMILIES.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Settings can load the font picker before the first editor opens. Both must
/// see the same faces, whichever fills the cache first.
pub(crate) fn system_fonts() -> Database {
    let mut db = Database::new();
    db.load_system_fonts();
    // OpenHarmony ships no Fontconfig, so fontdb's system scan finds
    // nothing; load the platform font directory explicitly. Without it the
    // composer falls back to the bundled UI font alone, which has no CJK
    // coverage (typed Chinese renders as missing glyphs).
    if let Some(fonts) = crate::platform::email_fonts() {
        db.load_fonts_dir(fonts.dir);
    }
    if cfg!(target_os = "macos") {
        remove_bitmap_only_monospace_fonts(&mut db);
    }
    db
}

/// macOS's GB18030 Bitmap has a bitmap header (`bhed`) in place of `head`.
/// That leaves cosmic-text 0.19 with zero units per em and infinite advances.
/// It caches monospaced faces at startup and tries them before the Han fallback.
/// Keep fonts with a regular header, including those with embedded bitmaps.
pub(crate) fn remove_bitmap_only_monospace_fonts(db: &mut Database) {
    use cosmic_text::skrifa::{FontRef, Tag};

    let bitmap_only = |data: &[u8], index| {
        FontRef::from_index(data, index).is_ok_and(|font| {
            font.table_data(Tag::new(b"head")).is_none()
                && font.table_data(Tag::new(b"bhed")).is_some()
        })
    };
    let unusable = db
        .faces()
        .filter(|face| face.monospaced)
        .map(|face| face.id)
        .filter(|&id| db.with_face_data(id, bitmap_only) == Some(true))
        .collect::<Vec<_>>();
    for id in unusable {
        db.remove_face(id);
    }
}

/// The families of the fonts `db` loaded from files, each once, in alphabetical order. Fonts
/// built into the app aren't installed, and families named with a leading dot or at sign are
/// ones menus hide: macOS's interface fonts and Windows' vertical ones. So are names the
/// composer can't write into a message.
pub(crate) fn families_in(db: &Database) -> Vec<SharedString> {
    let mut families = db
        .faces()
        .filter(|face| !matches!(face.source, Source::Binary(_)))
        // The first name is the English one, when the font has it, which other apps know.
        .filter_map(|face| face.families.first().map(|(name, _)| name.as_str()))
        .filter(|name| !name.starts_with(['.', '@']) && FontFamily::named(name).is_some())
        .map(|name| (name.to_lowercase(), name))
        .collect::<Vec<_>>();
    families.sort_unstable();
    families.dedup_by(|(later, _), (earlier, _)| later == earlier);
    families.into_iter().map(|(_, name)| name.into()).collect()
}

/// Keeps the families of the fonts in `db`, a compose editor's, unless they're known.
/// Never waits for a background load to finish.
pub(crate) fn remember(db: &Database) {
    if cached_families().is_some() {
        return;
    }
    let families: Arc<[SharedString]> = families_in(db).into();
    let mut slot = FAMILIES.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        *slot = Some(families);
    }
}

/// The installed families, loading the system's fonts as a compose editor does when they
/// aren't known yet. One background load runs at a time.
fn load() -> Arc<[SharedString]> {
    if let Some(families) = cached_families() {
        return families;
    }
    let _loading = LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(families) = cached_families() {
        return families;
    }
    let families: Arc<[SharedString]> = families_in(&system_fonts()).into();
    let mut slot = FAMILIES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = slot.as_ref() {
        return Arc::clone(existing);
    }
    *slot = Some(Arc::clone(&families));
    families
}

/// The picker's rows for the `families` that `query` matches, best first: the name itself,
/// then names that start with it or have a word that does, then those that hold it anywhere.
/// It shows them all, as the Move to picker shows every folder.
fn matches(families: &[SharedString], query: &str) -> Vec<crate::SearchChoice> {
    let names = families
        .iter()
        .map(|family| (family.as_str(), family.as_str()))
        .collect::<Vec<_>>();
    let (shown, _) = crate::sender_picker::matching(&names, query, usize::MAX);
    shown
        .into_iter()
        .map(|index| crate::SearchChoice {
            index: i32::try_from(index).unwrap_or_default(),
            label: families[index].clone(),
        })
        .collect()
}

/// The row of `current`, the font in use, among the `rows` that `query` matches, for the
/// picker to start on: only before a search, which starts on its best match instead.
fn current_row(rows: &[crate::SearchChoice], query: &str, current: &str) -> i32 {
    let Some(FontFamily::Named(current)) = FontFamily::from_name(current) else {
        return -1;
    };
    if !query.trim().is_empty() {
        return -1;
    }
    let current = current.to_lowercase();
    rows.iter()
        .position(|row| row.label.to_lowercase() == current)
        .and_then(|row| i32::try_from(row).ok())
        .unwrap_or(-1)
}

fn show_matches<T>(window: &T, families: &[SharedString], query: &str)
where
    T: ComponentHandle,
    for<'a> InstalledFonts<'a>: slint::Global<'a, T>,
{
    let fonts = window.global::<InstalledFonts>();
    let rows = matches(families, query);
    fonts.set_current_row(current_row(&rows, query, &fonts.get_current()));
    fonts.set_matches(ModelRc::new(VecModel::from(rows)));
}

/// Gives `window` the families, and the picker the ones its search matches.
fn show<T>(window: &T, families: &[SharedString])
where
    T: ComponentHandle,
    for<'a> InstalledFonts<'a>: slint::Global<'a, T>,
{
    let fonts = window.global::<InstalledFonts>();
    fonts.set_families(ModelRc::new(VecModel::from_slice(families)));
    show_matches(window, families, &fonts.get_query());
}

/// Lists the families in `window` once they're known, loading them on a thread of their own
/// the first time.
fn want<T>(window: &slint::Weak<T>)
where
    T: ComponentHandle + 'static,
    for<'a> InstalledFonts<'a>: slint::Global<'a, T>,
{
    let Some(shown) = window.upgrade() else {
        return;
    };
    if shown.global::<InstalledFonts>().get_families().row_count() > 0 {
        return;
    }
    if let Some(families) = cached_families() {
        show(&shown, &families);
        return;
    }
    let window = window.clone();
    let _ = std::thread::Builder::new()
        .name("flectar-mail-installed-fonts".into())
        .spawn(move || {
            let families = load();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(window) = window.upgrade() {
                    show(&window, &families);
                }
            });
        });
}

/// Answers `window`'s font lists on a desktop: lists the families when one first asks for
/// them, and the ones the picker's search matches.
pub(crate) fn connect<T>(window: &T)
where
    T: ComponentHandle + 'static,
    for<'a> InstalledFonts<'a>: slint::Global<'a, T>,
{
    if !crate::platform::lists_installed_fonts() {
        return;
    }
    let fonts = window.global::<InstalledFonts>();
    fonts.set_offered(true);
    let weak = window.as_weak();
    fonts.on_wanted(move || want(&weak));
    let weak = window.as_weak();
    fonts.on_search(move |query| {
        // Until they're loaded, the picker fills in once they are.
        want(&weak);
        if let (Some(families), Some(window)) = (cached_families(), weak.upgrade()) {
            show_matches(&window, &families, &query);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic_text::fontdb::{FaceInfo, ID, Language, Stretch, Style, Weight};

    fn face(name: &str, source: Source) -> FaceInfo {
        FaceInfo {
            id: ID::dummy(),
            source,
            index: 0,
            families: vec![(name.to_owned(), Language::English_UnitedStates)],
            post_script_name: name.replace(' ', ""),
            style: Style::Normal,
            weight: Weight::NORMAL,
            stretch: Stretch::Normal,
            monospaced: false,
        }
    }

    #[test]
    fn picker_omits_the_bitmap_only_face_of_a_collection() {
        let mut db = Database::new();
        db.load_font_file(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/test-fonts/ComposerFallback.ttc"
        ))
        .unwrap();
        assert_eq!(families_in(&db).len(), 3);
        remove_bitmap_only_monospace_fonts(&mut db);
        let families = families_in(&db);
        let names = families
            .iter()
            .map(SharedString::as_str)
            .collect::<Vec<_>>();
        assert_eq!(names, ["Flectar Mono Test", "Flectar Outline Test"]);
    }

    #[test]
    fn lists_each_installed_family_once_in_order() {
        let mut db = Database::new();
        let file = |name: &str| Source::File(format!("{name}.ttf").into());
        for name in [
            "Verdana",
            "arial",
            "Arial",
            "Comic Sans MS",
            ".SF NS",
            "@MS Gothic",
            "Bad, Name",
        ] {
            db.push_face_info(face(name, file(name)));
        }
        // The app's own font isn't one the device has.
        db.push_face_info(face(
            "Google Sans Flex",
            Source::Binary(Arc::new(Vec::<u8>::new())),
        ));
        let families = families_in(&db);
        let families = families
            .iter()
            .map(SharedString::as_str)
            .collect::<Vec<_>>();
        assert_eq!(families, ["Arial", "Comic Sans MS", "Verdana"]);
    }

    #[test]
    fn a_search_lists_the_name_then_words_then_anywhere() {
        let families = [
            "Arial",
            "Arial Black",
            "Fira Sans",
            "Georgia",
            "Opensans",
            "Sans",
        ]
        .map(SharedString::from);
        let found = |query: &str| {
            matches(&families, query)
                .into_iter()
                .map(|row| (row.index, row.label.to_string()))
                .collect::<Vec<_>>()
        };
        // Every family, in order, before a search.
        let all = found(" ");
        assert_eq!(all.len(), families.len());
        assert_eq!(all[0], (0, "Arial".to_owned()));
        // The name itself, then a name or word starting with the search, then anywhere.
        assert_eq!(
            found("sans"),
            [
                (5, "Sans".to_owned()),
                (2, "Fira Sans".to_owned()),
                (4, "Opensans".to_owned()),
            ]
        );
        assert_eq!(
            found("Arial"),
            [(0, "Arial".to_owned()), (1, "Arial Black".to_owned())]
        );
        assert_eq!(found("org"), [(3, "Georgia".to_owned())]);
        assert!(found("Helvetica").is_empty());
    }

    #[test]
    fn the_picker_starts_on_the_font_in_use_until_a_search() {
        let families = ["Arial", "Comic Sans MS", "Georgia"].map(SharedString::from);
        let start =
            |query: &str, current: &str| current_row(&matches(&families, query), query, current);
        // Names match whatever their case, as the list holds each family once.
        assert_eq!(start("", "Comic Sans MS"), 1);
        assert_eq!(start(" ", "comic sans ms"), 1);
        // A search starts on its best match.
        assert_eq!(start("geo", "Georgia"), -1);
        // The built-in fonts and fonts this device lacks aren't in the list.
        assert_eq!(start("", "serif"), -1);
        assert_eq!(start("", "default"), -1);
        assert_eq!(start("", "Helvetica"), -1);
        assert_eq!(start("", ""), -1);
    }
}
