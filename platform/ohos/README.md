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
  renderer name, PDF worker priority, preview lifecycle, app icon) plus the
  system font directory for the email renderer.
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
| `mail/` | `flectar-mail-ohos` cdylib: NAPI module that builds the `PlatformContext` (app-private paths, `DocumentProvider` over the ArkTS pickers, Asset Store credential store, loopback OAuth broker), starts the application, and exposes the ArkTS bridge (file pickers, clipboard, IME text, external links). |
| `demo/` | `slint-ohos-demo`: minimal cdylib used as a smoke target for backend changes. |
| `shell/` | DevEco shell project (ArkTS). `page-templates/Index.mail.ets` is the real app page and `page-templates/Index.demo.ets` the demo page; `page-templates/ScanQr.harmony.ets` and `ScanQr.openharmony.ets` are the scanner implementations. `build-hap.sh` copies the selected templates to `shell/entry/src/main/ets/pages/`. |
| `scripts/env.sh` | Environment: SDK paths, `hdc`, `hap-sign-tool`, `LD_LIBRARY_PATH` for lld. Source it before any `cargo` command in this workspace. |
| `scripts/build-hap.sh` | End-to-end build: Rust cdylib → ArkTS `modules.abc` → hap staging → resources → signing. `APP=mail` or `APP=demo`; `SCAN_KIT=harmony`, `openharmony` or `auto`. |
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

The port builds in two flavours:

- **HarmonyOS** (primary): the DevEco Studio / Command Line Tools SDK with
  `sdk/default/{openharmony,hms}`. Set `HARMONY_CLT_ROOT` to the tools tree;
  `scripts/env.sh` auto-detects the installed HNP copy on this device. The
  `hms` tree carries Scan Kit, so this flavour scans QR codes on phones and
  tablets. Its minimum is HarmonyOS `6.1.0(23)`.
- **OpenHarmony**: the flat SDK at `OHOS_SDK_ROOT` (default
  `~/.harmonybrew/opt/ohos-sdk`) plus `OHOS_SDK_NATIVE`. Scan Kit is not part
  of that SDK, so this flavour has no scanner; Sync still pairs through codes
  and displayed QR codes. The profile keeps `compatibleSdkVersion: '18'` for
  its build, but the port's packaging keeps the HarmonyOS manifest
  coordinates the device loads, so the packaged hap still carries the
  HarmonyOS minimum. There is no OpenHarmony phone target yet.

`SCAN_KIT=auto` (the default) uses HarmonyOS when `HARMONY_CLT_ROOT` has the
hms Scan Kit, otherwise OpenHarmony. Set `SCAN_KIT=harmony` or
`SCAN_KIT=openharmony` to choose explicitly. The HarmonyOS hvigor rejects an
OpenHarmony `runtimeOS`, so the flavours live in `build-profile.json5`
(HarmonyOS) and `build-profile.openharmony.json5`. The build works in a fresh
copy of `shell/` under `build/shell` and uses the OpenHarmony profile there,
so it never edits a tracked file. The build
asserts the `modules.abc` module table contains `@hms:core.scan` only for
HarmonyOS.

- `hdc` and explicit debug signing material: the AGC debug profile,
  certificate and keystore through `DEBUG_PROFILE`, `DEBUG_CERT` and
  `DEBUG_P12` (plus `DEBUG_KEY_ALIAS`, and `DEBUG_KEY_PWD`/
  `DEBUG_STORE_PWD` or `DEBUG_PWD_FILE`). A debug build without this material
  stops before compiling, so no signing path is guessed.

  Neither password is stored in this repository. Debug signing is local-only:
  CI builds with `SKIP_SIGN=1` and never receives this material.
- HarmonyOS uses the CLT's own `node` and `hvigor` (`HARMONY_NODE_HOME`,
  `HARMONY_HVIGOR`); OpenHarmony uses `$HOME/arkts-build/node_modules/@ohos/hvigor`.
  Both use OpenJDK 17 (`$HOME/.harmonybrew/opt/openjdk@17`).
- The Rust `aarch64-unknown-linux-ohos` target (built natively on the device).

The x64 `command-line-tools` archive cannot run its native tools on an arm64
device; use the DevEco Studio / HNP CLT installed for the device (the HNP
`node`, `es2abc`, `restool` and `hap-sign-tool` are arm64).

## Build and install

```sh
. platform/ohos/scripts/env.sh

# HarmonyOS: Scan Kit on phones and tablets.
SCAN_KIT=harmony APP=mail PROFILE=release CARGO_BUILD_JOBS=4 \
    sh platform/ohos/scripts/build-hap.sh

# OpenHarmony: no scanner; pair with codes or displayed QR codes.
SCAN_KIT=openharmony APP=mail PROFILE=release SKIP_SIGN=1 \
    sh platform/ohos/scripts/build-hap.sh

hdc file send platform/ohos/build/flectar_mail_ohos-signed.hap /data/local/tmp/flectar.hap
hdc shell "bm install -r -d -p /data/local/tmp/flectar.hap"
hdc shell "aa start -a EntryAbility -b com.flectar.mail"
```

The HarmonyOS hap keeps the established `flectar_mail_ohos-signed.hap`
name; the OpenHarmony fallback is `flectar_mail_ohos-openharmony-signed.hap`
so the two builds cannot overwrite each other.

`SCAN_KIT=auto` omits the choice: it uses HarmonyOS when the CLT has the hms
Scan Kit, otherwise OpenHarmony. In each flavour the build verifies the ArkTS
module table: HarmonyOS must contain `@hms:core.scan`, OpenHarmony must not,
so an OpenHarmony hap cannot fail at startup on a missing HMS module.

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
`DEBUG_KEY_PWD`/`DEBUG_STORE_PWD` or `DEBUG_PWD_FILE`.

`bm install -r -d` is deliberate: `hdc install` rejects the hap ("install
version downgrade") because the shared bundle name carries the DevEco
project's version code.

The build script works in a copy of `shell/` under `build/shell`. It generates
the entry page (`Index.ets`) and the scanner module (`ScanQr.ets`) there from
`shell/page-templates/`, and sets the bundle and version in that copy's
`app.json5`. An IDE build of `shell/` itself needs those two pages copied into
`shell/entry/src/main/ets/pages/` first.

## CI

The platform is tier 3: it is built by a manually dispatched workflow
(`.github/workflows/ohos.yml`), not on every pull request. The HarmonyOS SDK
and hvigor are not anonymously downloadable, so the build job targets a
self-hosted runner with the prerequisites above. The workflow only builds. It
checks formatting and clippy, runs the script with `SKIP_SIGN=1` and uploads
the unsigned hap. It never receives signing material, so release signing stays
the local `RELEASE_SIGN=1` step above.

## Why the hap is re-packed by hand

DevEco's `PackageHap` step needs the packing-tool jar, so `build-hap.sh`
builds the payload with hvigor only up to `modules.abc` and assembles the hap
itself. Three device-side quirks make the hand packing necessary — they are
handled (and asserted) in the script, do not "simplify" them away:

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
  application, `-T JSAPP` for the ArkTS console.
- **GPU rendering**: the femtovg/wgpu path (EGL/GLES) is attempted by default
  and falls back to the software renderer automatically — before the surface
  exists, after a failed attach, and permanently once an attach failed. Local
  runs can opt out with `FLECTAR_OHOS_SOFTWARE=1`; the device build has no
  environment, so the fallback is the safety net. The wgpu GL-backend
  subtleties (why `Backends::GL` must be requested explicitly) are documented
  in `backend/src/gpu.rs`.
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
  then scroll without any application-side change).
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
- **Network proxy**: the host reads HarmonyOS's system HTTP proxy through
  Network Kit (`OH_NetConn_GetDefaultHttpProxy`) and skips it for the servers
  in its exclusion list, by the rules of the system's own HTTP client. It
  applies to HTTP(S) traffic (OAuth, AI, Sync and updates); a changed system
  proxy is seen when the shared cache's minute expires. In automatic (PAC)
  mode the call returns the local proxy that runs the script. Mail stays
  direct unless it has its own SOCKS proxy, and a system proxy that asks for
  a password needs the manual proxy fields.
- **Clipboard**: copying needs no permission, but pasting reads the system
  pasteboard and therefore requires `ohos.permission.READ_PASTEBOARD`, an ACL
  (restricted) permission. The module declares it and the page requests it on
  the first denied paste. The signing profile must list the permission in
  `acls.allowed-acls`; a hap built without such a profile fails to install
  with "grant request permissions failed".
- **Data**: the application keeps its data under the standard bundle data
  path. Import/export goes through the system document picker via the host
  `DocumentProvider`, and credentials live in the system Asset Store, never
  in plain files.
- **Sync device name**: before the app starts, the host reads the market name
  (`OH_GetMarketName`, or `OH_GetProductModel` when there is none), so Flectar
  Mail Sync lists this device by a name people know instead of "Unnamed
  device".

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

- IMAP IDLE sync, SMTP sending, OAuth sign-in through the system browser and
  the loopback broker.
- CJK glyphs in mail bodies (Blitz/Parley) and the compose editor.
- Compose attachments, account-backup export, database-snapshot export and
  certificate import through the system pickers.
- External links, wheel/touchpad scrolling, Asset Store
  credentials including recovery from a stale row after reinstalling, and PDF
  attachment preview through the bundled PDFium.
- Fresh install signed with the AGC release and debug profiles under the AGC
  bundle.

## Known limitations

- Clipboard paste uses the ACL permission `ohos.permission.READ_PASTEBOARD`
  (approved). A hap that declares it installs only with a signing profile
  whose `acls.allowed-acls` lists it.
- Backup and snapshot import and multi-account setups are not yet exercised on
  device.
- The clipboard path reads plain text only: no rich text, images or
  drag-and-drop.
- The soft keyboard is summoned explicitly (Alt+Shift on 2-in-1) because the
  system suppresses it for native surfaces with a physical keyboard.
- The email renderer runs on the CPU (upstream enables the GPU path only on
  desktop).

## Tests

The backend has no automated device-side harness: `cargo test` covers the
shared crates at the repository root, and `APP=demo` (installed with
`scripts/run-device.sh`) is the manual smoke target for backend changes.
The non-Latin font fallback policy lives in `backend/src/fonts.rs`; the host
hands it to the mail renderer and the composer with `configure_email_fonts`.
