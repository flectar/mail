use cfg_aliases::cfg_aliases;

fn main() {
    generate_notification_words();
    name_build_commit();
    // Shared code selects behaviour by capability, never by naming a mobile
    // operating system. A new platform joins these groups here (and in the
    // core's build.rs) instead of editing call sites. See platform/README.md.
    cfg_aliases! {
        mobile: { any(target_os = "android", target_os = "ios", target_env = "ohos") },
        desktop: { not(mobile) },
        // OpenHarmony reports target_os = "linux" without a desktop session,
        // portals, X11 or a Secret Service.
        linux_desktop: { all(desktop, target_os = "linux", not(target_env = "ohos")) },
        glibc: { all(target_os = "linux", target_env = "gnu") },
        // Slint draws the window with Skia, which takes pictures as RGBA.
        skia_window: { any(target_os = "android", target_os = "ios") },
        // New-mail notifications through Apple's User Notifications.
        user_notifications: { any(target_os = "macos", target_os = "ios") },
        // The system suspends the app in the background and wakes it to
        // check for new mail.
        background_checks: { any(target_os = "ios", target_os = "android", target_env = "ohos") },
        // The system may start the app without its window, for a check for
        // new mail or a button on a notification.
        background_engine: { any(target_os = "android", target_env = "ohos") },
        // The system starts the app by running the flectar-mail binary,
        // src/desktop.rs. Android and OpenHarmony load the library into a
        // host of their own instead.
        app_executable: { any(desktop, target_os = "ios") },
        // There is no desktop command to launch `flectar-mail mcp`, so the
        // app serves local MCP clients its Streamable HTTP endpoint itself.
        http_agents: { target_env = "ohos" },
        // The build's look shows the system's own symbols as its icons:
        // the Apple-style look, on Apple's systems.
        system_symbols: { all(feature = "look-apple", any(target_os = "macos", target_os = "ios")) },
        // The build's look has AppKit's sidebar, menus, alerts, colors and
        // scroll bars: the Apple-style look, on macOS.
        appkit_look: { all(feature = "look-apple", target_os = "macos") },
        // The build's look has UIKit's menus, alerts and colors: the
        // Apple-style look, on iOS.
        uikit_look: { all(feature = "look-apple", target_os = "ios") },
        // The build's look has the system's accent and stands on a material
        // the system draws behind the window: the Windows-style look, on
        // Windows.
        system_material: { all(feature = "look-windows", target_os = "windows") },
        // The build's look draws with the colors the system makes from the
        // user's wallpaper: the Material look, on Android.
        wallpaper_colors: { all(feature = "look-material", target_os = "android") },
        // The build's look is Flectar Mail's own, ui/looks/flectar: no
        // feature names another.
        look_flectar: {
            not(any(feature = "look-windows", feature = "look-material", feature = "look-apple"))
        },
        // The system the build is for has a look of its own, which its
        // package holds beside Flectar Mail's (src/system_look.rs).
        system_look_windows: { target_os = "windows" },
        system_look_apple: { any(target_os = "macos", target_os = "ios") },
        system_look_material: { target_os = "android" },
        // The program can start in the look of its system, which ships
        // beside it as a library: on Windows, macOS and iOS.
        look_host: { all(look_flectar, any(system_look_windows, system_look_apple)) },
        // The build is in the look of its system and can run as that
        // library. cfg_aliases takes no comma after a list's last entry.
        look_library: {
            any(
                all(feature = "look-windows", system_look_windows),
                all(feature = "look-apple", system_look_apple)
            )
        },
        // The system starts the app from a library, and the package holds
        // one for each look. Its host loads the one to start in before any
        // of the app runs, and tells the app what it found
        // (platform/android).
        look_package: { target_os = "android" },
    }

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("ios") {
        let bridges = [
            "platform/ios/Documents.m",
            "platform/ios/PdfPreview.m",
            "platform/ios/AppIcon.m",
            "platform/ios/WebAuthentication.m",
            "platform/ios/MemoryPressure.m",
            "platform/ios/BackgroundChecks.m",
            "platform/ios/ReduceMotion.m",
            "platform/ios/QrScanner.m",
        ];
        let mut build = cc::Build::new();
        build.files(bridges).flag("-fobjc-arc");
        // The app in the Apple-style look is a library that the app in
        // Flectar Mail's own look loads (src/system_look.rs), so one process
        // holds this code twice. The Objective-C runtime keeps one class
        // under a name, so the look's build names its classes for itself.
        if std::env::var_os("CARGO_FEATURE_LOOK_APPLE").is_some() {
            for class in objc_classes(&bridges) {
                build.define(&class, format!("{class}Look").as_str());
            }
        }
        build.compile("flectar_documents");
        println!("cargo:rustc-link-lib=framework=UIKit");
        println!("cargo:rustc-link-lib=framework=Foundation");
        println!("cargo:rustc-link-lib=framework=AuthenticationServices");
        println!("cargo:rustc-link-lib=framework=BackgroundTasks");
        println!("cargo:rustc-link-lib=framework=AVFoundation");
        // iOS gives the main thread a 1 MB stack, and Slint's generated code
        // for the main window takes a 930 KiB frame when the mailbox first
        // appears (slint-ui/slint#14817). Ask for the 8 MiB the same code gets
        // on macOS and Linux; the kernel sizes the main stack from LC_MAIN.
        println!("cargo:rustc-link-arg-bins=-Wl,-stack_size,0x800000");
        for bridge in bridges {
            println!("cargo:rerun-if-changed={bridge}");
        }
    }
    if std::env::var_os("CARGO_CFG_TARGET_OS").as_deref() == Some(std::ffi::OsStr::new("windows")) {
        let mut resources = winresource::WindowsResource::new();
        resources.set_icon("resources/app-icon/flectar-mail.ico");
        // The other icons Settings offers, which this copy's shortcuts and
        // taskbar pins name by these ids (src/app_icon/taskbar.rs).
        for (id, name) in [
            (2, "graphite"),
            (3, "light"),
            (4, "blue"),
            (5, "green"),
            (6, "purple"),
        ] {
            let icon = format!("resources/app-icon/variants/{name}.ico");
            resources.set_icon_with_id(&icon, &id.to_string());
            println!("cargo:rerun-if-changed={icon}");
        }
        resources
            // Opts into the segment heap (Windows 10 2004 and later), which
            // Microsoft says generally reduces memory use. Nothing else is set:
            // declaring DPI awareness or an OS version would change behaviour.
            .set_manifest_file("platform/windows/flectar-mail.manifest.xml")
            .compile()
            .expect("failed to embed the Windows icons and manifest");
        println!("cargo:rerun-if-changed=resources/app-icon/flectar-mail.ico");
        println!("cargo:rerun-if-changed=platform/windows/flectar-mail.manifest.xml");
        // Windows loads these libraries at the first call into them instead of
        // before the program starts, in the program and in the look's library.
        // The window's thread calls none of them on its way to the first
        // picture, unless the GPU renderer draws it. The thread that collects
        // the fonts calls dwrite, and the one that makes the software
        // renderer's device d3d11 and dxgi. Connections need crypt32, dnsapi,
        // secur32 and winhttp, the app's shortcuts propsys, and the sandbox of
        // the PDF preview userenv.
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            let mut libraries = vec![
                "crypt32", "d3d11", "dnsapi", "dwrite", "dxgi", "propsys", "secur32", "userenv",
                "winhttp",
            ];
            if std::env::var_os("CARGO_FEATURE_GPU_RENDERER").is_some() {
                // OpenGL's library brings another one along.
                libraries.extend(["opengl32", "setupapi"]);
            }
            for library in libraries {
                println!("cargo:rustc-link-arg=/DELAYLOAD:{library}.dll");
            }
            println!("cargo:rustc-link-arg=delayimp.lib");
        }
    }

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
        .with_bundled_translations("lang");

    // Compile the non-visual tray separately from app.slint. Slint otherwise
    // registers app.slint's embedded font through the tray's shared
    // globals, which creates an unintended native WindowAdapter for a
    // SystemTrayIcon-rooted component. Keep the same style and translation
    // configuration for both compilation units.
    let manifest_dir = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by Cargo"),
    );
    let out_dir =
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    let tray_dependencies = slint_build::compile_with_output_path(
        manifest_dir.join("ui/tray.slint"),
        out_dir.join("tray.rs"),
        config
            .clone()
            .with_bundled_translations(manifest_dir.join("lang")),
    )
    .expect("failed to compile Slint tray UI");
    for dependency in tray_dependencies {
        println!("cargo:rerun-if-changed={}", dependency.display());
    }
    // The words of the Mac's menu bar are a unit of their own for the same
    // reason (src/menu_bar.rs).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        slint_build::compile_with_output_path(
            manifest_dir.join("ui/menu-bar.slint"),
            out_dir.join("menu_bar.rs"),
            config
                .clone()
                .with_bundled_translations(manifest_dir.join("lang")),
        )
        .expect("failed to compile the menu bar's words");
        println!("cargo:rerun-if-changed=ui/menu-bar.slint");
    }

    // The UI reaches the look it is drawn with, a folder in ui/looks, as the
    // `look` library (docs/design-system.md, Looks). slint-project.json names
    // the UI's main file, and Flectar Mail's own look for this build and for
    // every tool. A build for another look names that one's folder here
    // instead.
    let config = match look() {
        Some(look) => config.with_library_paths(std::collections::HashMap::from([(
            "look".to_string(),
            std::path::Path::new("ui/looks").join(look),
        )])),
        None => config,
    };
    slint_build::compile_with_config("slint-project.json", config)
        .expect("failed to compile Slint UI");
}

/// The commit this build was made from, for Settings → About, so a tester can
/// tell which build is running. `FLECTAR_MAIL_COMMIT` names it, or git does for
/// a release build. It stays empty in a source archive and in a debug build,
/// which would otherwise compile the app again after every commit.
fn name_build_commit() {
    println!("cargo:rerun-if-env-changed=FLECTAR_MAIL_COMMIT");
    let release = std::env::var("PROFILE").as_deref() == Ok("release");
    let commit = std::env::var("FLECTAR_MAIL_COMMIT")
        .ok()
        // A workflow without one gives an empty value.
        .filter(|commit| !commit.trim().is_empty())
        .or_else(|| release.then(checked_out_commit).flatten())
        .unwrap_or_default();
    // Cut here, as the length git shortens to depends on what else a clone holds.
    let commit: String = commit.trim().chars().take(8).collect();
    println!("cargo:rustc-env=FLECTAR_MAIL_COMMIT={commit}");
}

/// The commit checked out here, or None without git or its repository.
fn checked_out_commit() -> Option<String> {
    // A source archive can lie in a repository of something else, such as a
    // package's, whose commit isn't this one's. In a worktree this is a file.
    if !std::path::Path::new(".git").exists() {
        return None;
    }
    // A checkout changes HEAD, and its log gets a line for each commit too.
    // Cargo runs this again at every build for a path that doesn't exist.
    for path in ["HEAD", "logs/HEAD"] {
        if let Some(path) = git(&["rev-parse", "--git-path", path])
            && std::path::Path::new(&path).exists()
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    git(&["rev-parse", "HEAD"])
}

/// What git prints for `args` in this repository, or None if it fails.
fn git(args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| text.trim().to_owned())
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

/// The Objective-C classes that `sources` define. A category has no name
/// to change, and would add its methods to the same class twice.
fn objc_classes(sources: &[&str]) -> Vec<String> {
    let mut classes = Vec::new();
    for source in sources {
        let text = std::fs::read_to_string(source)
            .unwrap_or_else(|error| panic!("{source} can't be read: {error}"));
        for line in text.lines() {
            let Some(rest) = line.strip_prefix("@implementation ") else {
                continue;
            };
            let name: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            assert!(
                !name.is_empty() && !rest[name.len()..].trim_start().starts_with('('),
                "{source} defines a category or a class without a name: {line}"
            );
            classes.push(name);
        }
    }
    classes
}

/// The words of notifications and of the dates reminders give from every
/// bundled catalog, for a process that shows them without the window
/// (src/notifications/words.rs). Slint bundles the same catalogs
/// (`with_bundled_translations`); this reads them the way it does, so the
/// words come out the same.
fn generate_notification_words() {
    use rspolib::TranslatedEntry;
    use std::fmt::Write;

    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const WEEKDAYS: [&str; 7] = [
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
    ];

    // As app.slint's I18n asks for them: context, message, plural message.
    // Keep in step with SINGLES in src/notifications/words.rs.
    const SINGLES: &[(&str, &str)] = &[
        ("", "New message"),
        ("", "(No subject)"),
        ("", "Open"),
        ("", "Mark as read"),
        ("", "Archive"),
        ("", "Delete"),
        ("", "New mail"),
        ("", "New mail without sound"),
        ("a button that opens an online meeting", "Join"),
        (
            "a reminder's button that shows it again a few minutes later",
            "Snooze",
        ),
        ("a reminder's button that takes it away", "Dismiss"),
        ("", "Event reminders"),
        ("", "Event reminders without sound"),
        ("", "Today"),
        ("", "Tomorrow"),
        ("", "All day"),
        ("", "(untitled event)"),
    ];
    const PLURALS: &[(&str, &str)] = &[
        ("", "{n} new message"),
        (
            "the first senders of new mail, then how many others",
            "{0} and {n} more",
        ),
        ("", "{n} unread message"),
        ("", "{n} unread conversation"),
    ];
    // The date vocabulary of I18n's date callbacks, in the order
    // src/notifications/words.rs reads it: months abbreviated, in a date and
    // on their own, weekdays and their abbreviations from Monday, AM and PM,
    // Yesterday, the patterns in date_format's PatternKey order, and the
    // range and date-and-time templates.
    let mut dates = Vec::new();
    for (context, months) in [
        (
            "abbreviated month in a date",
            [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ],
        ),
        ("month in a date", MONTHS),
        ("month on its own", MONTHS),
    ] {
        dates.extend(months.map(|month| (context, month)));
    }
    dates.extend(WEEKDAYS.map(|weekday| ("", weekday)));
    dates.extend(WEEKDAYS.map(|weekday| ("", &weekday[..3])));
    dates.extend([
        ("time of day", "AM"),
        ("time of day", "PM"),
        ("", "Yesterday"),
        (
            "date pattern (CLDR): day and month of recent mail in lists",
            "MMM d",
        ),
        (
            "date pattern (CLDR): date of older mail in lists, keep it short",
            "MMM d, y",
        ),
        ("date pattern (CLDR): a date on its own", "MMM d, y"),
        (
            "date pattern (CLDR): a date with its weekday",
            "EEE, MMM d, y",
        ),
        (
            "date pattern (CLDR): day heading in the agenda",
            "EEEE, MMMM d",
        ),
        (
            "date pattern (CLDR): month heading, LLLL is the month name on its own",
            "LLLL y",
        ),
        (
            "date pattern (CLDR): first date of a range within one month",
            "MMMM d",
        ),
        (
            "date pattern (CLDR): last date of a range within one month",
            "d, y",
        ),
        (
            "date pattern (CLDR): first date of a range within one year",
            "MMM d",
        ),
        (
            "date pattern (CLDR): last date of a range within one year",
            "MMM d, y",
        ),
        ("time pattern (CLDR): 24-hour clock", "HH:mm"),
        (
            "time pattern (CLDR): 12-hour clock, a is AM or PM",
            "h:mm a",
        ),
        ("time pattern (CLDR): whole hour on a 12-hour clock", "h a"),
        ("date range", "{0} – {1}"),
        ("date and time", "{0} at {1}"),
    ]);

    let mut languages = std::fs::read_dir("lang")
        .expect("reading lang/")
        .map(|entry| entry.expect("reading lang/").path())
        .filter(|path| path.join("LC_MESSAGES/flectar-mail.po").exists())
        .collect::<Vec<_>>();
    languages.sort();
    let mut out = String::from(
        "// Generated by build.rs from lang/*/LC_MESSAGES/flectar-mail.po.\n\
         static CATALOGS: &[Catalog] = &[\n",
    );
    for directory in &languages {
        let path = directory.join("LC_MESSAGES/flectar-mail.po");
        println!("cargo:rerun-if-changed={}", path.display());
        let catalog = rspolib::pofile(path.as_path())
            .unwrap_or_else(|error| panic!("parsing {}: {error}", path.display()));
        let rule = catalog
            .metadata
            .get("Plural-Forms")
            .and_then(|header| {
                header.split(';').find_map(|part| {
                    let (key, expression) = part.split_once('=')?;
                    (key.trim() == "plural").then(|| expression.trim().to_owned())
                })
            })
            .unwrap_or_else(|| "n != 1".to_owned());
        let language = directory.file_name().unwrap().to_string_lossy();
        let find = |context: &str, message: &str| {
            catalog
                .find_by_msgid_msgctxt(message, context)
                .filter(|entry| entry.translated())
        };
        write!(out, "    Catalog {{\n        language: {language:?},\n        plural: {rule:?},\n        singles: &[").unwrap();
        for (context, message) in SINGLES {
            match find(context, message).and_then(|entry| entry.msgstr) {
                Some(text) => write!(out, "Some({text:?}), ").unwrap(),
                None => out.push_str("None, "),
            }
        }
        out.push_str("],\n        dates: &[");
        for (context, message) in &dates {
            match find(context, message).and_then(|entry| entry.msgstr) {
                Some(text) => write!(out, "Some({text:?}), ").unwrap(),
                None => out.push_str("None, "),
            }
        }
        out.push_str("],\n        plurals: &[");
        for (context, message) in PLURALS {
            match find(context, message)
                .map(|entry| entry.msgstr_plural)
                .filter(|forms| !forms.is_empty())
            {
                Some(forms) => write!(out, "Some(&{forms:?}), ").unwrap(),
                None => out.push_str("None, "),
            }
        }
        out.push_str("],\n    },\n");
    }
    out.push_str("];\n");
    let path = std::path::Path::new(&std::env::var_os("OUT_DIR").expect("OUT_DIR is set by Cargo"))
        .join("notification_words.rs");
    std::fs::write(path, out).expect("writing the notification words");
}
