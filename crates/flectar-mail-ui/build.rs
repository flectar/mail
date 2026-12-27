//! Compiles the interface, which lies at the root of the repository: `ui/`, the
//! translations in `lang/` and `slint-project.json`. Editors, scripts and the
//! app's tests look for them there.

use std::path::{Path, PathBuf};

#[path = "src/languages.rs"]
mod languages;

fn main() {
    let manifest_dir = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by Cargo"),
    );
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("this crate lies in the repository's crates folder");
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    let catalogs = offered_catalogs(&root.join("lang"), &out_dir);
    // Slint looks for catalogs with the name of the package it compiles for,
    // and these have the app's.
    // SAFETY: nothing else runs yet that could read the environment.
    unsafe { std::env::set_var("CARGO_PKG_NAME", "flectar-mail") };

    // Application controls are painted from primitives in app.slint. Fluent is
    // only the deterministic implementation for the remaining layout/scroll
    // infrastructure and never selects a platform widget toolkit.
    let config = slint_build::CompilerConfiguration::new()
        // The `slint!` UI tests use the same edition, so they see the layout
        // and state behavior that the application gets.
        .with_edition((1, 19))
        .with_style("fluent".into())
        // A source phrase has one meaning throughout this application. Keeping
        // catalogs context-free avoids duplicate entries for shared controls.
        .with_default_translation_context(slint_build::DefaultTranslationContext::None)
        // Bundle the small gettext catalogs so desktop and mobile builds use
        // the same translations without depending on a system gettext install.
        .with_bundled_translations(&catalogs);

    // Compile the non-visual tray separately from app.slint. Slint otherwise
    // registers app.slint's embedded font through the tray's shared
    // globals, which creates an unintended native WindowAdapter for a
    // SystemTrayIcon-rooted component. Keep the same style and translation
    // configuration for both compilation units.
    compile(
        &root.join("ui/tray.slint"),
        &out_dir.join("tray.rs"),
        config.clone(),
        &catalogs,
    );
    // The words of the Mac's menu bar are a unit of their own for the same
    // reason (src/menu_bar.rs of the app).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        compile(
            &root.join("ui/menu-bar.slint"),
            &out_dir.join("menu_bar.rs"),
            config.clone(),
            &catalogs,
        );
    }

    // The UI reaches the look it is drawn with, a folder in ui/looks, as the
    // `look` library (docs/design-system.md, Looks). slint-project.json names
    // the UI's main file, and Flectar Mail's own look for this build and for
    // every tool. A build for another look names that one's folder here
    // instead.
    let config = match look() {
        Some(look) => config.with_library_paths(std::collections::HashMap::from([(
            "look".to_string(),
            root.join("ui/looks").join(look),
        )])),
        None => config,
    };
    compile(
        &root.join("slint-project.json"),
        &out_dir.join("app.rs"),
        config,
        &catalogs,
    );
    // Settings of Slint's compiler that a developer can give for one build.
    for name in [
        "SLINT_STYLE",
        "SLINT_FONT_SIZES",
        "SLINT_SCALE_FACTOR",
        "SLINT_ASSET_SECTION",
        "SLINT_EMBED_RESOURCES",
        "SLINT_EMIT_DEBUG_INFO",
        "SLINT_LIVE_PREVIEW",
        "SLINT_BUNDLE_TRANSLATIONS",
        "SLINT_ENABLE_EXPERIMENTAL_FEATURES",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
}

/// Copies the catalogs of the languages the UI offers into a folder of their
/// own, since Slint bundles every catalog of the folder it is given. One that
/// Weblate is still translating stays out until its language is listed.
fn offered_catalogs(lang: &Path, out_dir: &Path) -> PathBuf {
    let offered = out_dir.join("lang");
    // A language taken off the list must not stay from an earlier build.
    if offered.exists() {
        std::fs::remove_dir_all(&offered).expect("emptying the folder of the offered catalogs");
    }
    for language in languages::UI_LANGUAGES {
        if language == "en" {
            continue;
        }
        let file = Path::new(language).join("LC_MESSAGES/flectar-mail.po");
        let (from, to) = (lang.join(&file), offered.join(&file));
        println!("cargo:rerun-if-changed={}", from.display());
        std::fs::create_dir_all(to.parent().expect("a catalog lies in a folder"))
            .expect("making the folder of an offered catalog");
        std::fs::copy(&from, &to)
            .unwrap_or_else(|error| panic!("copying {}: {error}", from.display()));
    }
    offered
}

/// Compiles one unit of the interface and names the files it is made from.
/// The copied catalogs are new in every run, so Cargo would run this again
/// each time if it watched them. That is why this doesn't use
/// `compile_with_config`, which names their folder.
fn compile(
    source: &Path,
    output: &Path,
    config: slint_build::CompilerConfiguration,
    catalogs: &Path,
) {
    let dependencies = slint_build::compile_with_output_path(source, output, config)
        .unwrap_or_else(|error| panic!("failed to compile {}: {error}", source.display()));
    for dependency in dependencies {
        if !dependency.starts_with(catalogs) {
            println!("cargo:rerun-if-changed={}", dependency.display());
        }
    }
}

/// The look this build is drawn with, when it isn't Flectar Mail's own. A
/// build has one look, so the default one pays nothing for the others.
fn look() -> Option<&'static str> {
    let asked: Vec<&str> = ["windows", "material", "apple"]
        .into_iter()
        .filter(|look| {
            let feature = format!("CARGO_FEATURE_LOOK_{}", look.to_uppercase());
            std::env::var_os(feature).is_some()
        })
        .collect();
    assert!(
        asked.len() < 2,
        "a build has one look, and its features ask for {}",
        asked.join(" and ")
    );
    asked.first().copied()
}
