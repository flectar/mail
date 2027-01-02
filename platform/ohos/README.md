# OpenHarmony platform

`platform/ohos` hosts the OpenHarmony port: a small Slint platform backend
that renders into an ArkTS `XComponent` surface, the NAPI cdylibs that host
it, and the ArkTS hap shell used to build and install both the backend demo
and the mail application. It mirrors `platform/android`; the shared UI and
application code stay at the repository root.

**Maintainer:** [springmin](https://github.com/springmin).

## How it plugs into the architecture

The application selects behaviour through the capability aliases declared in
`build.rs` (`mobile`, `desktop`, `linux_desktop`, ...), never through an
operating-system name. OpenHarmony is one of the `mobile` platforms:

- `build.rs` defines `mobile = any(target_os = "android", target_os = "ios",
  target_env = "ohos")` and keeps OHOS out of `desktop`/`linux_desktop`.
- `src/platform/ohos.rs` is the application-side platform module: the items
  of the host contract in [platform/README.md](../README.md) (PDFium location,
  renderer name, PDF worker priority, preview lifecycle, app icon, bundled
  spell checking) plus the system font directory for the email renderer.
- `src/platform/bundled_spelling.rs` checks spelling with the bundled
  dictionary. Only its list of files is OpenHarmony's, so every platform's
  tests build it and run it on the files in `resources/spelling`.
- This tree is the only place that may name OpenHarmony: the host builds a
  [`PlatformContext`](../README.md) (app-private paths, a document provider, a
  credential store and an OAuth redirect broker) and calls
  `flectar_mail::run`.

`scripts/check-platform-gates.py` (run in `quality.yml`) rejects operating
system names outside `src/platform/` and the build scripts, so new call sites
must use the aliases.

## Layout

| Path | What it is |
|------|------------|
| `backend/` | `slint-ohos-backend`: Slint `Platform`/`WindowAdapter` for a single XComponent window. femtovg/wgpu renderer (EGL/GLES) with the software renderer as fallback, input translation, IME hooks, clipboard, system fonts. |
| `mail/` | `flectar-mail-ohos` cdylib: NAPI module that builds the `PlatformContext` (app-private paths, `DocumentProvider` over the ArkTS pickers, Asset Store credential store, browser OAuth broker), starts the application, and exposes the ArkTS bridge (file pickers, clipboard, IME text, external links). |
| `demo/` | `slint-ohos-demo`: minimal cdylib used as a smoke target for backend changes. |
| `shell/` | DevEco shell project (ArkTS). `page-templates/Index.mail.ets` is the real app page and `page-templates/Index.demo.ets` the demo page; `page-templates/ScanQr.harmony.ets` and `ScanQr.openharmony.ets` are the scanner implementations, and `FileStaging.ets` is the shared bounded copy helper. `build-hap.sh` copies the selected templates to `shell/entry/src/main/ets/pages/`. |
| `scripts/env.sh` | Environment: SDK paths, `hdc`, `hap-sign-tool`, `LD_LIBRARY_PATH` for lld. Source it before any `cargo` command in this workspace. |
| `scripts/build-hap.sh` | End-to-end build: Rust cdylib → ArkTS `modules.abc` → hap staging → resources → signing. `APP=mail` or `APP=demo`; `SCAN_KIT=harmony`, `openharmony` or `auto`; `PACKAGE=app` for AppGallery's package. |
| `scripts/check-app.py` | Reads AppGallery's package back before it is signed. |
| `scripts/fetch-tools.sh` | Fetches Huawei's Command Line Tools for the workflow that builds AppGallery's package. |
| `scripts/run-device.sh` | Installs the built hap, starts it and streams filtered logs (demo by default). |
| `scripts/fetch-pdfium.sh` | Fetches the prebuilt `libpdfium.so` used by the PDF preview. |
| `prebuilt/arm64/` | Prebuilt native libraries that ride inside the hap (signature covers `libs/**`). |

The workspace repeats the root `[patch.crates-io]` entries because this
directory is a cargo workspace of its own, and it depends on the application
with `default-features = false` (the host only drives the library; the
desktop binary is not built). fontique is the patched copy in
`crates/fontique` (see `patches/fontique/README.md`), built with its
`fontconfig-dlopen` feature; OHOS has no Fontconfig, so the backend loads
system fonts explicitly from `/system/fonts`.

## Prerequisites

Paths come from `scripts/env.sh` unless a step says otherwise.

- The OpenHarmony SDK (`OHOS_SDK_ROOT`, default `~/.harmonybrew/opt/ohos-sdk`)
  plus its native subdirectory (`OHOS_SDK_NATIVE`). The Rust library links
  against that native SDK in both flavours below.
- For the HarmonyOS flavour, the DevEco Studio / Command Line Tools, whose SDK
  has `sdk/default/{openharmony,hms}`. `build-hap.sh` takes the newest HNP
  install under `/data/service/hnp/hmos-clt.org` that carries Scan Kit. Set
  `HARMONY_CLT_ROOT` to use another tools tree, or `HARMONY_SDK_ROOT`,
  `HARMONY_NODE_HOME`, `HARMONY_HVIGOR` and `HARMONY_HAP_SIGN_TOOL` to replace
  single parts of it.
- `hdc` and explicit debug signing material: the AGC debug profile,
  certificate and keystore through `DEBUG_PROFILE`, `DEBUG_CERT` and
  `DEBUG_P12` (plus `DEBUG_KEY_ALIAS`, and `DEBUG_KEY_PWD`/
  `DEBUG_STORE_PWD` or `DEBUG_PWD_FILE`). A debug build without this material
  stops before compiling, so no signing path is guessed.

  Neither password is stored in this repository. Debug signing is local-only:
  CI builds with `SKIP_SIGN=1` and never receives this material.
- HarmonyOS uses the CLT's own `node` and `hvigor` (`HARMONY_NODE_HOME`,
  `HARMONY_HVIGOR`), and OpenHarmony uses
  `$HOME/arkts-build/node_modules/@ohos/hvigor`. Both use OpenJDK 17
  (`$HOME/.harmonybrew/opt/openjdk@17`).
- The Rust `aarch64-unknown-linux-ohos` target (built natively on the device).

The x64 `command-line-tools` archive cannot run its native tools on an arm64
device; use the DevEco Studio / HNP CLT installed for the device (the HNP
`node`, `es2abc`, `restool` and `hap-sign-tool` are arm64).

An x64 Linux computer builds with that archive instead, and the SDK's clang
cross-compiles the Rust library. Set `HARMONY_CLT_ROOT` to the unpacked
`command-line-tools`, `OHOS_SDK_ROOT` to `sdk/default/openharmony` in it, and
`JAVA_HOME` to JDK 21.

## Flavours

The port builds in two flavours, chosen with `SCAN_KIT`.

- **HarmonyOS** (`SCAN_KIT=harmony`, the primary one) compiles the ArkTS
  shell with the HarmonyOS SDK. Its `hms` tree carries Scan Kit, so this
  flavour scans QR codes on phones and tablets. Its minimum is HarmonyOS
  `6.1.0(23)`.
- **OpenHarmony** (`SCAN_KIT=openharmony`) compiles it with the OpenHarmony
  SDK. Scan Kit is not part of that SDK, so this flavour looks for the QR code
  with `rqrr`, in a photo from Camera Kit's system camera picker or a picture
  from the gallery. The profile keeps
  `compatibleSdkVersion: '18'` for its build, but the port's packaging keeps
  the HarmonyOS manifest coordinates the device loads, so the packaged hap
  still carries the HarmonyOS minimum. There is no OpenHarmony phone target
  yet.

`SCAN_KIT=auto`, the default, builds HarmonyOS when those tools are installed
with Scan Kit and OpenHarmony otherwise. A `RELEASE_SIGN=1` build never falls
back on its own, so a signed OpenHarmony release needs `SCAN_KIT=openharmony`.

The HarmonyOS hvigor rejects an OpenHarmony `runtimeOS`, so the flavours live
in `build-profile.json5` (HarmonyOS) and `build-profile.openharmony.json5`.
After compiling, the build checks the module table in `modules.abc`. An
OpenHarmony hap must not import any `@hms:` module, which would fail at
startup, and the HarmonyOS mail hap must import Scan Kit (`@hms:core.scan`).

## Build and install

```sh
. platform/ohos/scripts/env.sh

# HarmonyOS, with the Scan Kit scanner.
SCAN_KIT=harmony APP=mail PROFILE=release CARGO_BUILD_JOBS=4 \
    sh platform/ohos/scripts/build-hap.sh
hdc file send platform/ohos/build/flectar_mail_ohos-signed.hap /data/local/tmp/flectar.hap
hdc shell "bm install -r -d -p /data/local/tmp/flectar.hap"
hdc shell "aa start -a EntryAbility -b com.flectar.mail"

# OpenHarmony, which finds QR codes in a photo or a picture.
SCAN_KIT=openharmony APP=mail PROFILE=release CARGO_BUILD_JOBS=4 \
    sh platform/ohos/scripts/build-hap.sh
```

The HarmonyOS mail hap keeps its established name and the OpenHarmony one is
`flectar_mail_ohos-openharmony-signed.hap`, so neither build overwrites the
other's hap. The demo has no scanner, so both of its flavours build the same
`slint_ohos_demo-signed.hap`, which `scripts/run-device.sh` installs by
default.

The bundle name defaults to `com.flectar.mail`. The hap version follows the
workspace `Cargo.toml`: `versionName` is the crate version and `versionCode`
follows the Android sequence from `scripts/android-version-code.py` (alpha <
beta < rc < release < the next patch), so store uploads stay monotonic
(`0.1.0-alpha.7` becomes `1000007`, `0.1.0` becomes `1009999`).
`VERSION_NAME` and `VERSION_CODE` override either value.

Release builds are signed with the AGC material through `hap-sign-tool`:

```sh
RELEASE_SIGN=1 \
RELEASE_P12=release.p12 RELEASE_CERT=com.flectar.mail.cer \
RELEASE_PROFILE=ACLReleaseProfileRelease.p7b \
RELEASE_KEY_ALIAS=releasekey RELEASE_KEY_PWD=... RELEASE_STORE_PWD=... \
APP=mail PROFILE=release sh platform/ohos/scripts/build-hap.sh
```

The ACL-enabled profile is required because the app declares
`ohos.permission.READ_PASTEBOARD`.

Without `RELEASE_SIGN=1` the script signs a debug hap and requires explicit
material: set `DEBUG_PROFILE`, `DEBUG_CERT` and `DEBUG_P12`, plus
`DEBUG_KEY_ALIAS` if it is not `releasekey`, and `DEBUG_KEY_PWD`/
`DEBUG_STORE_PWD` or `DEBUG_PWD_FILE`:

```sh
DEBUG_PROFILE=/path/to/ACLDebugProfileDebug.p7b \
DEBUG_CERT=/path/to/com.flectar.mail.debug.cer \
DEBUG_P12=/path/to/release.p12 DEBUG_PWD_FILE=/path/to/release.p12.pwd \
APP=mail sh platform/ohos/scripts/build-hap.sh
```

The debug and release profiles are checked before the build: the profile must
name the bundle, have the mode's type (`debug` for a debug build, `release`
for `RELEASE_SIGN=1`), and still be valid. A mismatch stops the build before
signing instead of producing a hap the device rejects with
`verify signature failed`.

Debug signing is for local device testing only: CI builds with `SKIP_SIGN=1`
and never receives the keystore or its password. The password comes from
`DEBUG_KEY_PWD`/`DEBUG_STORE_PWD` or `DEBUG_PWD_FILE`. `SIGN_ONLY=1` signs the
package such a build left in `build/` and builds nothing.

`bm install -r -d` is deliberate: `hdc install` rejects the hap ("install
version downgrade") because the shared bundle name carries the DevEco
project's version code.

The build script works in a fresh copy of `shell/` under `build/shell`, so it
never edits a tracked file. It generates the entry page (`Index.ets`) there
from `shell/page-templates/`, plus the scanner module (`ScanQr.ets`) and the
bounded copy helper (`FileStaging.ets`) the mail page imports. It also sets
the bundle and version in that copy's `app.json5` and, for OpenHarmony, puts
`build-profile.openharmony.json5` in place of `build-profile.json5`. An IDE
build of `shell/` itself needs the same pages copied into
`shell/entry/src/main/ets/pages/` first.

## AppGallery's package

AppGallery takes an `.app`, one package for phones, tablets and PCs:

```sh
PACKAGE=app APP=mail SCAN_KIT=harmony SKIP_SIGN=1 \
    sh platform/ohos/scripts/build-hap.sh
```

hvigor and Huawei's packing tool assemble it, so it needs the complete Command
Line Tools on a computer. It differs from the hap above in four ways:

- The Rust library is built like the releases for the other platforms, with the
  `store` profile in `Cargo.toml`.
- The version has no suffix, so `0.1.0-beta.2` is `0.1.0` there. AppGallery
  takes no test versions. The version code stays.
- AI features and AI agents are left out (`FLECTAR_AI=off`). AppGallery takes
  generative AI only with an algorithm filing and a security assessment in
  China.
- Google Translate is left out (`FLECTAR_GOOGLE_TRANSLATE=off`), since Google
  wants its name in the store's description and AppGallery wants permission
  before a description names another company's brand.

`scripts/check-app.py` then reads the package back, since hvigor packs whatever
the project holds without a word about what is missing. The hap inside it is
left in `build/` as `flectar_mail_ohos-app-unsigned.hap`, to sign for a test on
a device. [Huawei AppGallery package](../../docs/appgallery.md) covers the
workflow that builds and signs it on GitHub, and the release.

## CI

The platform is tier 3: it is built by manually dispatched workflows, not on
every pull request. `.github/workflows/appgallery.yml` builds and signs
AppGallery's package on GitHub's runners. `.github/workflows/ohos.yml` builds a
hap. The HarmonyOS SDK is not anonymously downloadable, so its build job
targets a self-hosted runner with the prerequisites above. It checks formatting
and clippy, runs the backend library tests, then runs the script with
`SKIP_SIGN=1` for the flavour chosen at dispatch and uploads the unsigned hap
under a name that carries the flavour. It never receives signing material, so
release signing stays the local `RELEASE_SIGN=1` step above.

## Why the hap is re-packed by hand

DevEco's `PackageHap` step needs the packing-tool jar, which the tools on a
device lack, so `build-hap.sh` builds the payload with hvigor only up to
`modules.abc` and assembles the hap itself. Three device-side quirks make the
hand packing necessary — they are handled (and asserted) in the script, do not
"simplify" them away:

1. **Resources index.** hvigor's resource compile passes a `compression`
   option and emits a legacy `resources.index` this device cannot load; every
   `$string`/`$media` reference silently resolves to nothing (blank icon, app
   name replaced by the bundle name). The script re-runs restool without
   `compression` to obtain the `RestoolV2` index DevEco-built haps carry.
2. **Zip layout.** `resources.index` and `resources/**` must be STORED, and
   the archive must not contain directory entries (the installer rejects
   them).
3. **Resolved ids and module fields.** `labelId`/`iconId`/... are normally
   resolved from `$string:`/`$media:` references by `PackageHap`; the script
   injects them from the compiler's `id_defined.json`, together with the
   device types (2in1/tablet/phone), `ohos.permission.INTERNET` (without it
   every socket fails with EPERM) and the HarmonyOS 6.1 SDK coordinates.

## Runtime notes

- **Logs**: `hdc shell "hilog -T slint-ohos,flectar-mail"` for the backend and
  application, `-T JSAPP` for the ArkTS console. A debug build shows the app's
  own messages in full. For those of a library, add it to `OWN_CRATES` in
  `src/app_log.rs`.
- **GPU rendering**: the femtovg/wgpu path (EGL/GLES) is attempted by default
  and falls back to the software renderer automatically — before the surface
  exists, after a failed attach, and permanently once an attach failed. Local
  runs can opt out with `FLECTAR_OHOS_SOFTWARE=1`; the device build has no
  environment, so the fallback is the safety net. The wgpu GL-backend
  subtleties (why `Backends::GL` must be requested explicitly) are documented
  in `backend/src/gpu.rs`.
- **Background checks**: `workScheduler.startWork` accepts a repeat no
  shorter than 20 minutes, but the system, not the app, chooses how often the
  `WorkSchedulerExtensionAbility` actually runs: at least two hours for most
  apps, and 30 minutes, or 20 while charging, for apps the system classes as
  email and keeps in its active group. Each run has about two minutes to
  finish; the extension stops the run as soon as its check ends, without
  cancelling the repeating schedule, so it doesn't sit idle for the rest of
  that budget. The check runs in its own process, so a lock file serializes
  it with the window's store. Before the window waits for that lock it takes
  a second one, and a running check stops as soon as it sees it, even when
  the system drops the window's request to stop the check, as it does while
  the check's process is still starting. The window keeps both locks until
  its process ends, so while the app stays in the background the system's
  checks find the store taken and skip. Checks run only once the app's
  process has ended.
- **Notification actions**: a button starts the app's `EntryAbility` with the
  action payload; OHOS has no public static-subscriber API to run it without
  the window, so the action is performed as the window opens.
- **Share target**: `EntryAbility` accepts `ohos.want.action.sendData` and
  `sendMultipleData` with text and/or file URIs (documented Share Kit
  `ohos.extra.param.key.share_text`, `ability.params.stream` and common
  aliases). The manifest declares file shares with `scheme: 'file'` and UTDs
  such as `general.file`/`general.object`/`general.text`, separately from the
  type-only skill, so the system share sheet lists the app on API 22. The page
  stages file URIs into its UIAbility cache (`context.cacheDir/imports`) within
  the same single-file/free-space limits as picked attachments, then sends the
  payload to the native `sharedReceived` hook; `OhosDocuments::copy_shared`
  accepts both that cache and the native app cache and hands the staged copies
  to the shared composer flow. Files are deleted when the message no longer
  needs them.
- **System pickers**: the document picker opens in a window over the
  XComponent without hiding it, and frames presented into the covered surface
  leave the window unresponsive once the picker closes. Each pending picker
  request therefore holds presentation (`backend/src/hold.rs`): the Slint
  thread waits, without drawing, until the page reports the result.
- **Soft keyboard**: the page attaches the OHOS input-method controller when
  Slint requests the input method. On 2in1 devices with a physical keyboard
  the system suppresses the soft keyboard (system applications included)
  unless it is explicitly summoned; the built-in IME uses `Alt+Shift`.
- **Input**: XComponent touch events drive Slint's pointer handling; physical
  keyboard events are translated (key codes to text, modifiers, auto-repeat)
  in `backend/src/xcomponent.rs`, and wheel/touchpad axis events reach the
  same module through the XComponent UI input callback (Slint's flickables
  then scroll without any application-side change). ArkUI reports the left
  button of a mouse as a touch and again as a mouse event, so the module passes
  it on once, as the mouse's.
- **Privacy**: Flectar publishes the app-specific policy at
  `https://flectar.com/mail/privacy/`. The shared app links it from the
  welcome screen and Settings > About, in the UI language. The port also shows
  a first-launch consent screen before the XComponent (and therefore any mail
  processing) starts; acceptance is stored in ArkData preferences, the policy
  link follows the app-preferred language, and Settings → About can withdraw
  the stored consent. Consent copy comes from HarmonyOS string resources
  (English, Simplified Chinese, Spanish, Turkish and Russian, with English as
  the base fallback); Traditional Chinese falls back to English. The
  notification permission is requested only after consent, once an account
  exists, and the page records that it asked so the prompt shows once.
  Settings then offers **Open system settings** so a refusal can be undone.
- **Network proxy**: the host reads HarmonyOS's system HTTP proxy through
  Network Kit (`OH_NetConn_GetDefaultHttpProxy`) and skips it for the servers
  in its exclusion list, by the rules of the system's own HTTP client. It
  applies to HTTP(S) traffic (OAuth, AI, Sync and updates); a changed system
  proxy is seen when the shared cache's minute expires. In automatic (PAC)
  mode the call returns the local proxy that runs the script. Mail stays
  direct unless it has its own SOCKS proxy, and a system proxy that asks for
  a password needs the manual proxy fields.
- **Metered connections**: Pause downloads in Settings → Network asks
  Network Kit whether the default network is metered
  (`OH_NetConn_IsDefaultNetMetered`), mobile data or a network the user marked
  as metered, every quarter minute. The call needs
  `ohos.permission.GET_NETWORK_INFO`, a normal permission the system grants at
  install; a failed read counts as not metered.
- **Clipboard**: copying needs no permission. The app reads the system
  pasteboard only when the user pastes something another app copied, never
  when the clipboard changes or the app comes back, and pasting an in-app copy
  reads nothing. Reading needs `ohos.permission.READ_PASTEBOARD`, an ACL
  (restricted) permission, except right after a physical Ctrl+V, for which
  the system allows one read. The module declares the permission, and the page
  asks for it when the system refuses a paste's read. After a refusal it
  offers the system's settings dialog, once per launch. A formatted paste in
  the composer takes the HTML from the same read. The signing profile must
  list the permission in `acls.allowed-acls`, and a hap built without such a
  profile fails to install with "grant request permissions failed".
- **Browser sign-in**: Gmail uses Google's desktop OAuth client and the
  loopback listener, because Google does not allow loopback or custom-scheme
  redirects for Android clients. Outlook uses the bundled Android client
  registration with its iOS redirect `msauth.com.flectar.mail://auth`, which
  the module claims and `EntryAbility` hands to the native broker; the broker
  checks the state before accepting the code. An Outlook registration entered
  in Settings uses the desktop loopback redirect instead, since it may not
  carry that custom scheme. Builds may bundle
  `FLECTAR_GOOGLE_DESKTOP_CLIENT_ID` and
  `FLECTAR_GOOGLE_DESKTOP_CLIENT_SECRET` plus
  `FLECTAR_MICROSOFT_ANDROID_CLIENT_ID`, or people can enter their own keys in
  Sign-in settings. A copy that signed in to Gmail with the old Android client
  ID signs in again after this change, since the refresh token belongs to the
  client that issued it.
- **Server certificates**: from API 26 the host verifies every TLS chain with
  NetStack's `OH_NetStack_CreateAndVerifySortedCertChain`, which follows the
  system and user-installed CA stores. Older releases keep the WebPKI checks
  the desktop builds use, with the system bundle when readable and Mozilla's
  bundled roots otherwise. Per-account imported certificates still work as
  before.
- **Data**: the application keeps its data under the standard bundle data
  path. Import/export goes through the system document picker via the host
  `DocumentProvider`, and credentials live in the system Asset Store, never
  in plain files.
- **Sync device name**: before the app starts, the host reads the market name
  (`OH_GetMarketName`, or `OH_GetProductModel` when there is none), so Flectar
  Mail Sync lists this device by a name people know instead of "Unnamed
  device".
- **Languages**: only ArkTS can read the languages chosen in the system's
  settings, so the page passes them to the module (`setSystemLanguages`) as soon
  as it has loaded, and the app waits for them before it builds its window. The
  background check gets them the same way. A language changed in the system
  shows after a restart.
- **App icon**: API 26 exposes alternate app icons
  (`bundleManager.setAlternateIcon`), so the host offers the Settings picker
  from API 26 only. `AppScope/app.json5` declares the five alternate icons;
  the host resolves their `iconId`s while packaging, and the Settings picker
  switches the launcher/taskbar icon, cancelling the alternate icon for
  Orange (API 26 reports error 17700309 when Orange is already the active
  icon). The page asks the system which icon it shows
  (`bundleManager.getAlternateIcons`) and switches only to a different one,
  one call at a time, since the system sets and announces an icon again even
  when it already shows it. Every icon is two layers, a background and a
  foreground, which AppGallery requires and the system cuts to shape.
  `resources/app-icon/generate.py` renders them, and `start_icon.png`, the
  finished shape for the start window and the consent screen, which show a
  picture as it is. The saved choice is stored by the shared app and replayed at
  startup.
- **Mail links**: `EntryAbility` declares `mailto` URI skills for
  `ohos.want.action.viewData` and `ohos.want.action.sendToData`. A cold or
  warm `mailto:` Want is passed through the ArkTS page to Rust and opens the
  composer pre-filled for review, with the same limits and notices as a link
  on desktop. Selecting the default email app remains a system setting
  (`defaultAppManager` only offers a query API).
- **Installed fonts**: on the 2in1 form factor, Settings → General → Writing →
  Font and the composer's Font menu list the system font families read from
  `/system/fonts` with cosmic-text's fontdb. Choosing one names it in
  `FontFamily::Named`, writes it into the message CSS with a generic fallback
  (`'Family', sans-serif|serif|monospace`), and renders it in the composer.
  Other form factors keep the default/serif/fixed-width choices and preserve a
  named font chosen on another device.
- **File drops**: the XComponent takes files other apps drag onto it. While a
  drag holds anything but text, links, HTML, a picture without a file or a
  folder, it shows the copy badge and the shared UI shows where the files
  would go (`dragHover`). The drop reads the FileUri entries, or the older File
  records, and opens every file at once, since the drop lets the app read
  them only while it lasts. The page then copies them as the picker copies
  several: into the app cache under generated names, within the free space.
  Rust removes each copy once the message no longer needs it
  (`filesDropped`), and a drop that couldn't be copied says why in the open
  message or at the foot of the window (`dropFailed`). Files dropped on an
  open message attach (or insert as pictures in rich text); files dropped on
  the main window start a new message with them.
- **Selection magnifier**: while a finger drags a selection in the compose
  editor, the host shows ArkUI's native magnifier (`UIContext.getMagnifier()`,
  API 22 and later) bound to the XComponent, as ArkUI's text fields do for
  touch. It appears once the finger has moved off where it pressed, at the
  finger's x on the line being selected, and goes when the finger lifts or the
  page disappears. A mouse or touchpad drag shows none.
- **QR scanning**: HarmonyOS uses Scan Kit. On OpenHarmony, the Sync scan
  button offers **Take a photo** (Camera Kit's system camera picker) and
  **Choose a picture** (the system's photo picker). Neither needs a
  permission. The words come from the app, so they follow its language. Image
  Kit decodes the picture off the UI thread, to at most 3200 pixels on the
  longer side, so every format the device reads works, HEIC included. The
  page hands the pixels to the NAPI `findQrCode` hook, and `rqrr` looks for
  the code on a thread of its own, at half, full and double size in turn. The
  photo is written to the app's cache and removed after decoding, or at the
  next start when the app stopped in between. A picture from the gallery isn't
  copied.
- **Spell checking**: OpenHarmony has no system spell-checking service for
  third-party apps, so the app bundles the `en_US` Hunspell dictionary from
  `resources/spelling/en_US` and checks with `flectar-spell`. The host names
  a cache and a data directory with `configure_spelling`, and nothing is
  written there until a message is checked. The first check after an
  install, an update or a cleared cache copies the dictionary into the cache
  and indexes it in the app's own process. Words added to the dictionary
  persist under the app's private files.
- **AI agents / MCP**: on 2-in-1 devices only. Before the app starts, the
  host reads the device type (`OH_GetDeviceType`) and passes it on with
  `configure_agents`, and elsewhere Settings leaves out the AI agents page.
  The system suspends an app in the background, so an agent's app has to work
  in a window beside Flectar Mail, which must stay open while it does. There
  is no launcher command on OpenHarmony for the desktop `flectar-mail mcp`
  stdio bridge, so while Settings → AI agents is on the app serves MCP's
  Streamable HTTP transport itself on `127.0.0.1`. Each start binds a random
  loopback port and requires a random path token, so the address on the AI
  agents page changes each time the app starts or access is turned on, and
  any other path returns 404. The endpoint rejects browser `Origin` headers
  and foreign `Host` headers, takes requests of up to 2 MiB as the desktop
  bridge does, serves bounded connections with a header timeout, and runs
  statelessly so disconnected clients don't leave sessions behind.
  Permissions, rate limits and the activity log are the desktop bridge's,
  with two differences. Apps here can't open each other's files, and this
  shell has no window to check a draft or a rule in, so save_attachment,
  send_draft, create_rule, update_rule and the draft tools' `attach` are left
  out of the tool list and refused when called anyway, and the page hides Save
  attachments, Attach files, Ask to send and Write rules. And a stateless
  request names its app only from MCP 2026-07-28 on, so the activity log lists
  older clients as "Unnamed agent". Linux desktop CI tests the server
  (`src/agents/http.rs`), since it builds no OpenHarmony.

## Lint

The ArkTS sources are checked with `oxk` from
[ohos-rs/oxc-ark](https://github.com/ohos-rs/oxc-ark), the ArkTS tooling built
on oxc/oxlint (`cargo install oxk --git
https://github.com/ohos-rs/oxc-ark.git` with the `scripts/env.sh` environment).
The rule selection and the project API level live in
`shell/.oxlintrc.jsonc`:

```sh
cd platform/ohos/shell
oxk lint entry/src/main/ets --config .oxlintrc.jsonc --threads 1
```

## Verified on device

HarmonyOS 7.0.0.111 (API 26), 2-in-1 (HUAWEI MateBook Pro):

- IMAP IDLE sync, SMTP sending, OAuth sign-in through the system browser
  (Gmail's loopback listener and Outlook's custom-scheme callback).
- CJK glyphs in mail bodies (Blitz/Parley) and the compose editor.
- Compose attachments, account-backup export, database-snapshot export and
  certificate import through the system pickers.
- External links, wheel/touchpad scrolling, Asset Store
  credentials including recovery from a stale row after reinstalling, and PDF
  attachment preview through the bundled PDFium.
- Fresh install signed with the AGC release and debug profiles under the AGC
  bundle.
- Alternate app icon switching in Settings General, including persistence
  across a cold start and restoring the default icon.
- Cold and warm `mailto:` Want launches opening the composer with recipient,
  subject and body filled in.
- Installed font selection in Settings and the composer: the system font list
  populates from `/system/fonts`, the chosen font is saved as the new-message
  default, and the composer Font menu applies a system family to selected
  text (verified with FT GreisSans and FT KliphSerif).
- File drops: a file from Files dropped on the main window starts a new
  message with it under its own name, files dropped on an open message attach
  (two at once too), a picture from Gallery goes into the text, a folder or
  dragged text does nothing, and removing an attachment deletes the app's copy.
- NetStack's system certificate checks on API 26 (`backend=system`), the
  foreground state flipping on Home and return, and a custom-scheme callback
  reaching the broker (a callback with no waiting sign-in is rejected).

OpenHarmony 6.0.2.130 (API 22), foldable phone (HUAWEI Mate X7):

- Native text-selection magnifier: once a finger dragging the selection in the
  composer moves past the touch slop, the magnifier shows the selected line at
  the finger's x, and it goes when the finger lifts while the selection stays
  highlighted. A long press, a smaller move or a mouse drag shows none.
- OpenHarmony QR scanning, in its first version: the Sync scan action showed
  its menu, taking a photo opened Camera Kit's system camera picker, and
  scanning a pairing QR shown on another screen and approving the new device
  completed the join flow. A code that isn't for pairing was rejected as not
  a Flectar Mail Sync code.

## Known limitations

- Pasting what another app copied uses the ACL permission
  `ohos.permission.READ_PASTEBOARD`, which Huawei grants to each app on request.
  A hap that declares it installs only with a signing profile whose
  `acls.allowed-acls` lists it.
- Backup and snapshot import and multi-account setups are not yet exercised on
  device.
- Drops take files from other apps. Text, links and pictures without a file
  can't be dropped, and folders are left out.
- The soft keyboard is summoned explicitly (Alt+Shift on 2-in-1) because the
  system suppresses it for native surfaces with a physical keyboard.
- Alternate app icons need API 26, so Settings offers them only from there,
  and the window title bar keeps the primary icon while the launcher/taskbar
  uses the alternate one. The system refuses a switch while a theme from its
  theme store styles the app's icon, and in an app clone, and Settings still
  shows the chosen icon then.
- Choosing Flectar Mail as the default email app is left to system Settings;
  `defaultAppManager` provides only `isDefaultApplication`.
- Apps that open the system's email panel (`startAbilityByType('mail')`)
  don't list Flectar Mail. That needs the `ComposeMail` link feature, which
  AppGallery reviews, and reading the panel's fields from the Want.
- Spell checking includes only the bundled `en_US` dictionary. Other
  languages would each need a dictionary bundled the same way.
- On a phone or tablet with no keyboard or mouse, the **Spelling** submenu
  that chooses the languages opens only from a tap on an underlined word.
  With the system in a language no bundled dictionary covers, nothing is
  underlined, so English can't be turned on unless it's the display language
  chosen in Settings.
- The email renderer runs on the CPU (upstream enables the GPU path only on
  desktop).
- On OpenHarmony, choosing a picture from the gallery, decoding with Image Kit
  and the removal of a leftover photo at the next start are not yet exercised
  on device.
- AI agents are offered on 2-in-1 devices only, and answer only while
  Flectar Mail stays open. MCP apps use the Streamable HTTP address the AI
  agents page shows, which changes each time the app starts or access is
  turned on. Agents can't save attachments, attach files, ask to send or write
  rules here.
- On 2in1, Settings and the composer offer only the fonts in `/system/fonts`,
  so a font the user installed isn't listed.
- New mail is checked in the background only once the app's process has
  ended (see Background checks above).
- Event reminders aren't offered yet, since notifications here show only new
  mail.

## Tests

The backend has no automated device-side harness: `cargo test` covers the
shared crates at the repository root, and `APP=demo` (installed with
`scripts/run-device.sh`) is the manual smoke target for backend changes.
The non-Latin font fallback policy lives in `backend/src/fonts.rs`; the host
hands it to the mail renderer and the composer with `configure_email_fonts`.
