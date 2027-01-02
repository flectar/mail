# Platform architecture

Flectar Mail is one shared application with thin, per-platform hosts.

| Layer | Location | Contains |
| --- | --- | --- |
| Core | `crates/flectar-mail-core` | Protocols, sync, storage, search. No UI and no host APIs. |
| Interface | `ui/`, `crates/flectar-mail-ui` | Slint UI, compiled in a crate of its own. Shared by every platform. |
| Application | `src/` | Controllers, rendering. Shared by every platform. |
| Platform layer | `src/platform/` | The application's only code that names a mobile operating system. |
| Hosts | `platform/<name>/` | Native entry points, packaging and native services (JNI, Objective-C). |

Desktop builds use the `flectar-mail` binary (`src/desktop.rs`), and the
release workflows package it for Linux, Windows and macOS. Mobile hosts embed
the same library.

## Capability aliases

Shared code never asks which operating system it runs on, only what the
platform provides. `build.rs` and `crates/flectar-mail-core/build.rs` define
these aliases with [`cfg_aliases`](https://crates.io/crates/cfg_aliases):

| Alias | Meaning |
| --- | --- |
| `mobile` | A host-managed sandbox: no file dialogs, tray, GnuPG, desktop renderer choice or system keychain access from the core. |
| `desktop` | `not(mobile)` |
| `linux_desktop` | A Linux desktop session (portals, X11/Wayland, Secret Service). Excludes OpenHarmony, which also reports `target_os = "linux"`. |
| `glibc` | Linux with the GNU C library. |
| `user_notifications` | New-mail notifications through Apple's User Notifications framework (macOS, iOS). |
| `background_checks` | The system suspends the app in the background and wakes it to check for new mail (iOS, Android, OpenHarmony). |
| `background_engine` | The system may start the app without its window, for a check for new mail or a button on a notification (Android, OpenHarmony). |
| `app_executable` | The system starts the app by running the `flectar-mail` binary, `src/desktop.rs` (desktop, iOS). Android and OpenHarmony load the library into a host of their own. |
| `http_agents` | OpenHarmony: the app serves MCP's Streamable HTTP transport itself, since there is no desktop launcher command for `flectar-mail mcp`. Its module provides `serves_agents()`, which the host sets with `configure_agents`, and the app offers agents only where it's true: on 2-in-1 devices, where an agent's app can work beside Flectar Mail. |
| `system_symbols` | The build's look shows the system's own symbols as its icons: the Apple-style look, `look-apple`, on macOS and iOS. |
| `appkit_look` | The build's look has AppKit's sidebar, menus, alerts, colors and scroll bars: the Apple-style look, `look-apple`, on macOS. |
| `uikit_look` | The build's look has UIKit's menus and alerts: the Apple-style look, `look-apple`, on iOS. |
| `system_material` | The build's look stands on a material the system draws behind the window: the Windows-style look, `look-windows`, on Windows. |
| `wallpaper_colors` | The build's look draws with the colors the system makes from the user's wallpaper: the Material-style look, `look-material`, on Android. |
| `look_flectar` | The build's look is Flectar Mail's own, `ui/looks/flectar`: no `look-*` feature names another. |
| `system_look_windows`, `system_look_apple`, `system_look_material` | The system the build is for has a look of its own, which its package holds beside Flectar Mail's, `src/system_look.rs`: the Windows-style look on Windows, the Apple-style look on macOS and iOS, the Material-style look on Android. |
| `look_host` | The program can start in the look of its system, which ships beside it as a library (Windows, macOS, iOS). |
| `look_library` | The build is in the look of its system and can be that library: `look-windows` on Windows, `look-apple` on macOS and iOS. |
| `look_package` | The system starts the app from a library, and the package holds one for each look. Its host loads the one to start in and tells the app what it found (Android). |
| `rename_noreplace` | Core only: kernels with an atomic no-replace directory rename. |
| `secret_service` | Core only: desktops that keep secrets in the freedesktop Secret Service (Linux, FreeBSD and OpenBSD, not OpenHarmony). |

Use them like any other `cfg`: `#[cfg(desktop)]`, `cfg!(mobile)`.

Cargo cannot evaluate build-script aliases in `[target.'cfg(...)']` tables, so
the manifests repeat the operating-system lists there with a comment naming the
alias. Keep the two in step.

`scripts/check-platform-gates.py` runs in CI and rejects `target_os =
"android"`, `"ios"` or `target_env = "ohos"` outside the build scripts and
`src/platform/`, and a bare `target_os = "linux"` anywhere in the application.
Windows and macOS conditions are allowed where code really is specific to them,
such as native window chrome or keyboard shortcut conventions.

## Host contract

A host runs the shared application by building a `PlatformContext` and calling
`flectar_mail::run` (or `run_desktop`). The context carries every
host-provided service:

| Field | Desktop | Mobile host |
| --- | --- | --- |
| `paths` | `Paths::default_dirs()` | App-private data and cache directories |
| `documents` | Native file dialogs | Implements `documents::DocumentProvider` with the system picker |
| `credentials` | System keychain (`SystemCredentialStore`) | Implements `CredentialStore` with the platform keystore |
| `oauth_redirects` | Loopback redirect broker | Implements `OAuthRedirectBroker` (app links, custom schemes) |
| `external_urls` | System URL launcher | `ExternalUrlOpener::new` with the host's native URL bridge |
| `notifications` | `None`; `run` creates the platform's own (toasts, User Notifications, the freedesktop server or the portal) | A `NotificationHost` that shows, withdraws and reports on notifications, or `None` where the host has none. The shared app decides what to show, sums up bursts and translates the text; the host lays each notification out, says per notification whether the system took it, and reports clicks and buttons through `respond`, or `respond_then` where the system suspends the app soon after. Where the system wakes the app to check for mail (`background_checks`), the host calls `check_in_background` when it does and `app_became_active` when the app comes to the front. It also reports when the app leaves the front, which calls `app_left_the_front` and closes the Gmail IDLE connection and an Exchange account's connection for events: Android through `set_app_active(false)`, iOS through the observer that calls `flectar_memory_pressure(false)` in the background |
| `spelling` | `None`; the app checks with the system's dictionaries or spell checker itself | A `SpellingHost` where the app has no checker of its own, or `None`. Android's host brings the spell checker chosen in the system's settings, which checks in its own process. The app opens a `SpellingSession` at a message's first check, calls it off the UI thread with the text in pieces, and drops it when the last message closes. iOS needs none, since the app checks with UITextChecker itself |

Mobile hosts use `PlatformContext::app_private(data_root, cache_dir, documents,
credentials, oauth_redirects)`, which keeps durable data below
`data_root/data`. A host without secure storage yet must pass
`UnavailableCredentialStore` so account setup reports the gap. Never fall back
to a plaintext store.

The constructors default `external_urls` to the system URL launcher. A host
without desktop launchers configures its context before calling `run`:

```rust,ignore
platform.external_urls = flectar_mail::ExternalUrlOpener::new(bridge::open_url);
```

This replaces the process-global `set_external_url_opener` registration. The
callback may capture host state; cloned contexts share it. Mail links invoke it
on the application event loop, and browser-based OAuth (including retries)
invokes it on a worker thread. The host must marshal calls onto any thread its
native API requires and return promptly after submitting the request. Errors
reach the UI without falling back to a desktop launcher. Email links retain
their `http`/`https`/`mailto`/`tel` allowlist, while browser authorization requires
a parsed HTTPS URL with a host. The existing in-app `mailto` compose route and
native OAuth broker flows remain in place.

Each mobile operating system also has a module in `src/platform/` that
provides these crate-internal items, which shared code calls without a `cfg`:

| Item | Purpose |
| --- | --- |
| `select_renderer()` | Install the Slint backend if the host has not, and return the renderer name for diagnostics. |
| `pdfium_library()` | Path of the bundled PDFium library. |
| `lower_current_thread_priority()` | Run the PDF worker thread at background priority. |
| `install_preview_lifecycle()` | Register for background/memory-pressure notifications, which must call `flectar_mail::suspend_file_preview()`. |
| `NAME` | The platform's name, which Settings uses to describe where the app icon appears. |
| `switches_app_icon()` | Whether apps may switch their home screen icon. Settings offers the choice only where they may. OpenHarmony says so once its host supplies `configure_app_icon`, which it does from API 26. |
| `show_app_icon(icon)` | Show the app icon chosen in Settings on the home screen. Android forwards it to the bridge its host registers with `configure_launcher_icon`; iOS switches to the alternate icon sets declared in `platform/ios/project.yml`; OpenHarmony forwards it to `configure_app_icon` and `bundleManager.setAlternateIcon`. |
| `hide_from_screen_sharing(hidden, keep)` | Keep the app's window out of screen sharing, recordings and screenshots, or show it there again. Android forwards it to the bridge its host registers with `configure_screen_sharing`. With `keep` it also keeps the choice for the next start. iOS has nothing that works, and OpenHarmony's `setWindowPrivacyMode` isn't built yet, so `HIDES_WINDOWS` is false on both and Settings leaves the switch out. |
| `system_languages()` / `system_language()` | The languages chosen in the system's settings, best first, and the first of them with its region. The app's own language, the date formats and the fonts go by them. `sys_locale` reads them everywhere but on OpenHarmony, whose host passes them on with `configure_system_languages`. |
| `email_fonts()` | Platform font directory and fallback policy for the email (Blitz/Parley) renderer and the composer on hosts without Fontconfig; `None` when the fontique system backend provides the fonts. The OpenHarmony host supplies its backend's policy with `configure_email_fonts`. |
| `bundled_chinese_font()` | File of the Chinese font the package brings, which the UI, mail and the composer fall back to where the system has none the app can read. Only iOS has one. |
| `composer_fonts()` | The font files the composer loads on a phone and the families that draw each script there; `None` where the composer finds the fonts itself or reads the directory `email_fonts()` names. Android names its font folder, iOS its bundled Chinese font and a few of the system's. |
| `lists_installed_fonts()` | Whether Settings and the composer offer the device's installed font families by name: true on desktop and the OpenHarmony 2in1 form factor, false on phones and tablets. OpenHarmony sets it with `configure_installed_fonts`. |
| `CHECKS_SPELLING` / `spell_checker()` | Whether the app checks spelling itself on this host and the checker it uses. OpenHarmony checks with the Hunspell dictionary it bundles, and its host says with `configure_spelling` where to unpack it and keep added words; Android uses its system spelling host; iOS uses UITextChecker. |
| `clipboard_html()` | The HTML on the clipboard, which a formatted paste in the composer uses. It is called only when the user pastes, and returns `None` where the host has no reader, so the paste is plain text. The OpenHarmony host supplies its reader with `configure_clipboard_html`, which leaves out HTML longer than `platform::MAX_CLIPBOARD_HTML_BYTES`, since a paste doesn't use it. |

Hosts that launch through `src/desktop.rs` (`app_executable`: desktop and
iOS) also provide `platform::launch_context()`. A mobile one whose program
can start in its system's look (`look_host`: iOS) provides
`platform::sandbox_paths()` as well, the folders of that context with
nothing created or started, since the program reads the look to start in
before the app starts.

A mobile host that the system wakes for a check for mail, and that has no
engine apart from the window's (`background_checks` without
`background_engine`: iOS), provides `platform::in_background()`: whether the
app runs with nobody to see its window. The guard of a start in the system's
look asks it as the event loop starts (`src/system_look.rs`).

Hosts that receive mail links on another thread can pass them to
`flectar_mail::open_external_links`; links wait until the app and its
composers are ready.

`DocumentProvider::export()` receives files from two app-private places:
generated files below the cache directory, and database snapshots, which are
staged as one zip in `snapshot-staging` beside the data directory because Core
refuses to write snapshots inside the data and cache roots. A host that
restricts export sources must accept both.

Shared code starts every picker and export through `documents::run_request`,
which runs the provider future on the Tokio runtime while the UI event loop
keeps going. A host that needs another threading policy while its picker is
up changes that one function.

### Known gaps

- Mobile document transfers are capped at 512 MiB, so Android and iOS cannot
  export database snapshots of larger mailboxes yet. The export fails before
  the picker opens.

## Adding a platform

1. Add the target to the `mobile` alias in both build scripts, if it is a
   mobile host, and to the matching `[target.'cfg(...)']` lists in both
   `Cargo.toml` files.
2. Add `src/platform/<name>.rs` with the items above and re-export it from
   `src/platform/mod.rs`.
3. Add `platform/<name>/` with the native entry point, packaging, and the
   native implementations of the `PlatformContext` services. Hosts with their
   own Cargo workspace repeat the root `[patch.crates-io]` entries and use
   `default-features = false`.
4. Run `python3 scripts/check-platform-gates.py` and the lint for the new target.
   If any shared code still needs changes, the platform needs a new
   capability alias, not a new operating-system condition at the call site.
5. Document the build in `platform/<name>/README.md` and add a CI job for the
   platform's support tier.

## Support tiers

| Tier | Platforms | Expectations |
| --- | --- | --- |
| 1 | Linux, Windows, macOS | Release packages. Lint and tests pass on every pull request, macOS as described below. |
| 2 | Android, iOS | Experimental builds. Lint passes on every pull request, iOS as described below; a broken build blocks merging. |
| 3 | OpenHarmony | In-tree with a named maintainer listed in the host README. Built by a manually dispatched workflow, not on pull requests. A port that stays broken while its maintainer can't be reached is marked unmaintained, and is removed only if nobody takes it over. |

macOS and iOS lint on GitHub's macOS machines, which are scarce. A pull
request lints them when it changes Apple code or how every target builds, such
as the Apple hosts, files named for an Apple system, the manifests, the
lockfile, build scripts, the toolchain or the lints' own workflow, whose paths
list in `.github/workflows/apple-lints.yml` says exactly which. Main lints them
after every merge, and a release tag lints them again unless they passed on its
commit on main, so a break that gets past a pull request shows on main and is
fixed there. To lint them on a branch, run the Apple lints workflow on it by
hand.

Android's instrumented tests run its Rust library's Java callbacks on an
emulator. A pull request runs them when it changes the Android host or the
Android-specific Rust code those tests reach, as the paths list in
`.github/workflows/android-tests.yml` says, with debug builds of the app's
libraries for the emulator's x86_64, made by the release builds' own script,
on the app's target API level. Main runs them every
night, and release builds run them on the signed arm64 library.

New platforms start at tier 3. A maintainer may promote a platform once it has
been kept green for several releases and has an owner for its release builds.

## Signing and secrets

Release signing material and provider client secrets exist only as GitHub
secrets used by manually dispatched or release workflows, never in pull
request workflows or the repository. Pull request checks build unsigned.

## Vendored dependencies

Prefer upstream fixes. When a platform needs a patched dependency before
upstream releases it, follow the existing format in `patches/<crate>/`: a
README explaining the change and its upstream link, the pinned upstream
revision and checksums, and the patch series. Add a verification step to
`.github/workflows/quality.yml`, and remove the vendored copy once upstream
ships the fix.
