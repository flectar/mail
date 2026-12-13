//! The font families installed on the device, which the composer offers by name after its
//! default, serif and fixed-width fonts (`rich_compose::FontFamily`).
//!
//! Listing them reads every font file's names, so it happens once. A compose editor loads the
//! system's fonts anyway, and lists them from its own database when it's made. Without one, as
//! when Settings shows its font list first, a thread of its own loads them.

use crate::InstalledFonts;
use crate::rich_compose::FontFamily;
use cosmic_text::fontdb::{Database, Source};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::sync::{Arc, OnceLock};

static FAMILIES: OnceLock<Arc<[SharedString]>> = OnceLock::new();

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
    families
        .into_iter()
        .map(|(_, name)| name.into())
        .collect()
}

/// Keeps the families of the fonts in `db`, a compose editor's, unless they're known.
pub(crate) fn remember(db: &Database) {
    if FAMILIES.get().is_none() {
        let _ = FAMILIES.set(families_in(db).into());
    }
}

/// The installed families, loading the system's fonts as a compose editor does when they
/// aren't known yet.
fn load() -> Arc<[SharedString]> {
    FAMILIES
        .get_or_init(|| {
            let mut db = Database::new();
            db.load_system_fonts();
            if let Some(fonts) = crate::platform::email_fonts() {
                db.load_fonts_dir(fonts.dir);
            }
            families_in(&db).into()
        })
        .clone()
}

/// Where `name` is in `families`, or -1.
fn index_of(families: &ModelRc<SharedString>, name: &str) -> i32 {
    families
        .iter()
        .position(|family| family == name)
        .and_then(|index| i32::try_from(index).ok())
        .unwrap_or(-1)
}

fn show<T>(window: &T, families: &[SharedString])
where
    T: ComponentHandle,
    for<'a> InstalledFonts<'a>: slint::Global<'a, T>,
{
    window
        .global::<InstalledFonts>()
        .set_families(ModelRc::new(VecModel::from_slice(families)));
}

/// Answers `window`'s font lists: fills `InstalledFonts.families` when a list first asks for
/// them, and finds a font in them.
pub(crate) fn connect<T>(window: &T)
where
    T: ComponentHandle + 'static,
    for<'a> InstalledFonts<'a>: slint::Global<'a, T>,
{
    let fonts = window.global::<InstalledFonts>();
    fonts.on_index_of(|families, name| index_of(&families, &name));
    let window = window.as_weak();
    fonts.on_wanted(move || {
        let Some(shown) = window.upgrade() else {
            return;
        };
        if shown.global::<InstalledFonts>().get_families().row_count() > 0 {
            return;
        }
        if let Some(families) = FAMILIES.get() {
            show(&shown, families);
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
        let families = families.iter().map(SharedString::as_str).collect::<Vec<_>>();
        assert_eq!(families, ["Arial", "Comic Sans MS", "Verdana"]);
    }

    #[test]
    fn finds_a_font_in_a_list() {
        let families = ModelRc::new(VecModel::from_slice(&[
            SharedString::from("Arial"),
            SharedString::from("Georgia"),
        ]));
        assert_eq!(index_of(&families, "Georgia"), 1);
        assert_eq!(index_of(&families, "georgia"), -1);
        assert_eq!(index_of(&families, "Verdana"), -1);
    }
}
