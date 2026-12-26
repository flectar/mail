//! The font families installed on the device, which the composer offers by name after its
//! default, serif and fixed-width fonts (`rich_compose::FontFamily`, #840). A picker finds one
//! by searching their names, as the sender picker finds an address, and opens on the font in
//! use.
//!
//! Desktops and OpenHarmony's 2in1 form factor list them. Phones and tablets don't: the
//! composer reads Android's and iOS's fonts only to fall back to them, and OpenHarmony lists
//! the system's fonts to apps only on PCs and 2-in-1 devices, though every device has them in
//! `/system/fonts`.
//!
//! Listing them reads every font file's names, so it happens once. A compose editor whose text
//! takes other fonts than the app's loads them all, and lists them from its own database.
//! Until one has, as when Settings asks first, a thread of its own loads them.

use crate::InstalledFonts;
use crate::han_fallback::HanLanguage;
use crate::rich_compose::FontFamily;
use cosmic_text::fontdb::{Database, FaceInfo, Source, Weight};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::path::PathBuf;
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
    // A phone names the few the composer needs. On iOS this would open them all.
    let phone = crate::platform::composer_fonts();
    if phone.is_none() {
        db.load_system_fonts();
    }
    // OpenHarmony ships no Fontconfig, so fontdb's system scan finds
    // nothing; load the platform font directory explicitly. Without it the
    // composer falls back to the bundled UI font alone, which has no CJK
    // coverage (typed Chinese renders as missing glyphs).
    if let Some(fonts) = crate::platform::email_fonts() {
        db.load_fonts_dir(fonts.dir);
    }
    if let Some(fonts) = phone {
        let han = HanLanguage::FALLBACK_ORDER
            .iter()
            .flat_map(|language| (fonts.han_families)(*language))
            .copied()
            .collect::<Vec<_>>();
        load_phone_fonts(&mut db, &(fonts.files)(), &han);
    }
    if cfg!(target_os = "macos") {
        remove_bitmap_only_monospace_fonts(&mut db);
    }
    db
}

/// Loads a phone's fonts, `files` or folders of them, for the composer to fall
/// back to, and the app's emoji font, which the interface shows as well. The
/// system's color emoji stay out, because cosmic-text draws nothing for those
/// of newer Android versions. A file that can't be read adds nothing. `han`
/// names the families for Han ideographs.
fn load_phone_fonts(db: &mut Database, files: &[PathBuf], han: &[&str]) {
    let mut found = Database::new();
    for path in files {
        if path.is_dir() {
            found.load_fonts_dir(path);
        } else if !crate::han_fallback::is_whole(path) || found.load_font_file(path).is_err() {
            tracing::warn!("composer: could not read a font file");
        }
    }
    let named =
        |face: &FaceInfo, family: &str| face.families.iter().any(|(name, _)| name == family);
    let bold = |family: &str| {
        found
            .faces()
            .any(|face| face.weight == Weight::BOLD && named(face, family))
    };
    for face in found.faces() {
        if face.post_script_name.contains("Emoji") {
            continue;
        }
        let face = FaceInfo {
            // cosmic-text tries every fixed-width face for fixed-width text
            // before the lists, whatever script it's made for.
            monospaced: false,
            ..face.clone()
        };
        // Its lists only take faces of the very weight the text has. After them
        // it tries every face, bold ones first for bold text. Older Android
        // versions and the font iOS gets from the app have no bold Chinese, so
        // the regular face stands in, or the text would take other fonts'.
        if face.weight == Weight::NORMAL
            && han
                .iter()
                .any(|family| named(&face, family) && !bold(family))
        {
            db.push_face_info(FaceInfo {
                weight: Weight::BOLD,
                ..face.clone()
            });
        }
        db.push_face_info(face);
    }
    db.load_font_source(Source::Binary(Arc::new(crate::emoji_font::NOTO_EMOJI)));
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
    use cosmic_text::fontdb::{ID, Language, Stretch, Style};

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

    /// The family and weight of the face the composer takes each character of
    /// `text` from on a phone, or none where no face has it.
    fn phone_faces(
        db: &Database,
        han: fn(HanLanguage) -> &'static [&'static str],
        text: &str,
        attrs: &cosmic_text::Attrs,
    ) -> Vec<Option<(String, Weight)>> {
        use crate::han_fallback::han_order;
        use cosmic_text::{Buffer, FontSystem, Metrics, Shaping};
        let phone = Box::leak(Box::new(crate::platform::ComposerFonts {
            files: Vec::new,
            families: |_| &[],
            han_families: han,
        }));
        let fallback =
            crate::han_fallback::ComposeFallback::with("en-US", Some(phone), &han_order([]));
        let mut fonts =
            FontSystem::new_with_locale_and_db_and_fallback("en-US".into(), db.clone(), fallback);
        let mut buffer = Buffer::new(&mut fonts, Metrics::new(16.0, 20.0));
        buffer.set_text(text, attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut fonts, false);
        buffer
            .layout_runs()
            .flat_map(|run| run.glyphs)
            .map(|glyph| {
                let face = fonts.db().face(glyph.font_id).unwrap();
                (glyph.glyph_id != 0).then(|| (face.families[0].0.clone(), face.weight))
            })
            .collect()
    }

    fn outline_test_font() -> PathBuf {
        PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/resources/test-fonts/ComposerFallback.ttc"
        ))
    }

    #[test]
    fn a_phones_fonts_and_the_apps_emoji_back_up_the_composers_font() {
        use cosmic_text::{Attrs, Family};
        let mut db = Database::new();
        // The folder holds a color emoji font and one with Han ideographs but
        // no bold face.
        let folder = outline_test_font().parent().unwrap().to_owned();
        load_phone_fonts(&mut db, &[folder], &["Flectar Outline Test"]);
        let ui = crate::compose_editor::UI_FONT_FAMILY;
        db.load_font_source(Source::Binary(Arc::new(
            crate::compose_editor::UI_FONT_DATA,
        )));
        let families = |emoji: bool| {
            db.faces()
                .filter(|face| face.post_script_name.contains("Emoji") == emoji)
                .map(|face| face.families[0].0.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(families(true), ["Noto Emoji"]);
        assert!(families(false).contains(&"Flectar Mono Test"));
        assert!(db.faces().all(|face| !face.monospaced));

        let faces = |text: &str, attrs: &Attrs| {
            phone_faces(&db, |_| &["Flectar Outline Test"], text, attrs)
        };
        let plain = Attrs::new().family(Family::Name(ui));
        for weight in [Weight::NORMAL, Weight::BOLD] {
            let attrs = plain.clone().weight(weight);
            let han = Some(("Flectar Outline Test".to_owned(), weight));
            assert_eq!(faces("漢", &attrs), [han]);
            let emoji = faces("😀", &attrs);
            assert_eq!(emoji.len(), 1);
            assert_eq!(emoji[0].as_ref().unwrap().0, "Noto Emoji");
            // Latin text and its digits stay in the app's font, whichever
            // font the message names.
            for family in [Family::Name(ui), Family::Serif, Family::Monospace] {
                let latin = faces("Hello2", &attrs.clone().family(family));
                assert_eq!(latin.len(), 6);
                for face in latin {
                    assert_eq!(face.unwrap().0, ui);
                }
            }
        }
    }

    #[test]
    fn bold_chinese_keeps_to_a_font_that_has_no_bold_face() {
        let font = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources/fonts/noto-sans-sc/NotoSansSC-Regular.otf");
        let han = ["Noto Sans SC"];
        let mut db = Database::new();
        // A file that is missing, no font or cut short adds nothing.
        let directory = tempfile::tempdir().unwrap();
        let cut = directory.path().join("cut.otf");
        std::fs::write(&cut, &std::fs::read(&font).unwrap()[..100_000]).unwrap();
        let unreadable = [
            font.with_file_name("missing.otf"),
            font.with_file_name("OFL.txt"),
            cut,
        ];
        load_phone_fonts(&mut db, &unreadable, &han);
        let families: Vec<_> = db.faces().map(|face| face.families[0].0.as_str()).collect();
        assert_eq!(families, ["Noto Emoji"]);

        // Like the Korean font, this one has a bold face and some ideographs,
        // here 漢.
        let mut other = Database::new();
        other.load_font_file(outline_test_font()).unwrap();
        let outline = other
            .faces()
            .find(|face| face.families[0].0 == "Flectar Outline Test")
            .unwrap();
        for weight in [Weight::NORMAL, Weight::BOLD] {
            db.push_face_info(FaceInfo {
                weight,
                ..outline.clone()
            });
        }
        let faces = |db: &Database, weight| {
            let attrs = cosmic_text::Attrs::new().weight(weight);
            phone_faces(db, |_| &["Noto Sans SC"], "漢字简体中文", &attrs)
        };
        let mut without = vec![None; 6];
        without[0] = Some(("Flectar Outline Test".to_owned(), Weight::BOLD));
        assert_eq!(faces(&db, Weight::BOLD), without);

        load_phone_fonts(&mut db, &[font], &han);
        for weight in [Weight::NORMAL, Weight::BOLD] {
            let noto = Some(("Noto Sans SC".to_owned(), weight));
            assert_eq!(faces(&db, weight), vec![noto; 6]);
            // Both have 漢. The list decides, also when a phone lacks its
            // first family, so no search through every font is needed.
            let attrs = cosmic_text::Attrs::new().weight(weight);
            let listed = |_| -> &'static [&'static str] { &["Missing", "Flectar Outline Test"] };
            let outline = Some(("Flectar Outline Test".to_owned(), weight));
            assert_eq!(phone_faces(&db, listed, "漢", &attrs), [outline]);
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
