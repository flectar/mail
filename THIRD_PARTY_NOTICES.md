# Third-party notices

Flectar Mail contains third-party open-source software. The source and binary
forms remain subject to the licenses and copyright notices of their respective
authors.

## Slint

Slint 1.19 is copyright © SixtyFPS GmbH and Slint contributors. Flectar Mail
uses Slint under the `GPL-3.0-only` option offered by the Slint crates. The
license text is in [`LICENSES/GPL-3.0-only.txt`](LICENSES/GPL-3.0-only.txt), and
the upstream source is <https://github.com/slint-ui/slint>. The iPhone and iPad
app uses Slint under the `LicenseRef-Slint-Royalty-free-2.0` option instead,
the Slint Royalty-free Desktop, Mobile, and Web Applications License, because
the GPL doesn't allow the terms of Apple's App Store. Its text is in
[`LICENSES/LicenseRef-Slint-Royalty-free-2.0.md`](LICENSES/LicenseRef-Slint-Royalty-free-2.0.md),
and [`LICENSING.md`](LICENSING.md#additional-permissions) gives the permission
that combines it with Flectar Mail's code. The locally patched
`i-slint-backend-winit` 1.19.1 crate retains its upstream license texts in
[`crates/i-slint-backend-winit/LICENSES`](crates/i-slint-backend-winit/LICENSES).
Its Wayland file drop patch, source checksum, and removal condition are
documented in [`patches/slint-winit/README.md`](patches/slint-winit/README.md).
The locally patched `i-slint-backend-android-activity` 1.19.1 crate likewise
retains its upstream license texts in
[`crates/i-slint-backend-android-activity/LICENSES`](crates/i-slint-backend-android-activity/LICENSES),
and its patches for Back, read-only text menus, touches outside popups, mouse
clicks, text composition, keyboard event ordering, the keyboard of a turned
device, change handlers, the keyboard's movement and the view's focus are
documented in
[`patches/slint-android-activity/README.md`](patches/slint-android-activity/README.md).
The patch for the keyboard's movement is adapted from
[Jetpack Compose](https://github.com/androidx/androidx), copyright © 2022 The
Android Open Source Project and used under the Apache-2.0 license, whose text is
in [`LICENSES/Apache-2.0.txt`](LICENSES/Apache-2.0.txt).
The locally patched `i-slint-renderer-software` 1.19.1 crate retains its
upstream license texts in
[`crates/i-slint-renderer-software/LICENSES`](crates/i-slint-renderer-software/LICENSES),
and its local patches are documented in
[`patches/slint-renderer-software/README.md`](patches/slint-renderer-software/README.md).
The locally patched `i-slint-core` 1.19.1 crate retains its upstream license
texts in [`crates/i-slint-core/LICENSES`](crates/i-slint-core/LICENSES), and its
local patches are documented in
[`patches/slint-core/README.md`](patches/slint-core/README.md).
The locally patched `i-slint-compiler` and `slint` 1.19.1 crates retain their
upstream license texts in
[`crates/i-slint-compiler/LICENSES`](crates/i-slint-compiler/LICENSES) and
[`crates/slint/LICENSES`](crates/slint/LICENSES). The locally patched `vtable`
0.5.1 crate, used under its `MIT` option, retains its license texts in
[`crates/vtable/LICENSES`](crates/vtable/LICENSES). The patches of all three
are documented in
[`patches/slint-compiler/README.md`](patches/slint-compiler/README.md).

## Vello

Flectar Mail's GPU renderer paints mail with Vello, copyright © the Vello
Authors and used under its `MIT` option. The locally patched `vello` 0.11.0
crate retains its license texts in
[`crates/vello/LICENSE-MIT`](crates/vello/LICENSE-MIT) and
[`crates/vello/LICENSE-APACHE`](crates/vello/LICENSE-APACHE). The upstream
source is <https://github.com/linebender/vello>. Its bitmap strike fix, source
checksum, and removal condition are documented in
[`patches/vello/README.md`](patches/vello/README.md).

## winit

Slint's winit backend opens and drives windows through the locally patched
`winit` 0.30.13 crate, copyright © the winit contributors and used under the
Apache-2.0 license, whose text it retains in
[`crates/winit/LICENSE`](crates/winit/LICENSE). The upstream source is
<https://github.com/rust-windowing/winit>. The source checksum, the patches, and
their removal conditions are documented in
[`patches/winit/README.md`](patches/winit/README.md).

## softbuffer

Slint's winit backend shows the pictures it draws with the CPU through the
locally patched `softbuffer` 0.4.8 crate, copyright © the softbuffer
contributors and used under its `MIT` option. It retains its license texts in
[`crates/softbuffer/LICENSE-MIT`](crates/softbuffer/LICENSE-MIT) and
[`crates/softbuffer/LICENSE-APACHE`](crates/softbuffer/LICENSE-APACHE). The
upstream source is <https://github.com/rust-windowing/softbuffer>. The source
checksum, the patches, and their removal conditions are documented in
[`patches/softbuffer/README.md`](patches/softbuffer/README.md).

## smithay-clipboard

Slint's winit backend uses the locally patched `smithay-clipboard` 0.7.2 crate
for the Wayland clipboard and, through its patch, for files dropped on a
window. It is copyright © Smithay contributors and used under the MIT license,
whose text it retains in
[`crates/smithay-clipboard/LICENSE`](crates/smithay-clipboard/LICENSE). The
upstream source is <https://github.com/smithay/smithay-clipboard>. The source
checksum, the patch, and its removal condition are documented in
[`patches/smithay-clipboard/README.md`](patches/smithay-clipboard/README.md).

## jmap-client

Flectar Mail talks to JMAP servers with the locally patched `jmap-client` 0.4.2
crate, copyright © Stalwart Labs LLC and used under its `MIT` option. It
retains its license texts in
[`crates/jmap-client/LICENSE-MIT`](crates/jmap-client/LICENSE-MIT) and
[`crates/jmap-client/LICENSE-APACHE`](crates/jmap-client/LICENSE-APACHE). The
upstream source is <https://github.com/stalwartlabs/jmap-client>. Its proxy,
TLS, compression, null removal, crypto library, capability, existing id,
problem details and session patches, source checksum, and removal condition are documented in
[`patches/jmap-client/README.md`](patches/jmap-client/README.md).

## rustls-platform-verifier

The operating system checks server certificates through the locally patched
`rustls-platform-verifier` 0.7.1 crate, copyright © 2022 1Password and used
under its `MIT` option. It retains its license texts in
[`crates/rustls-platform-verifier/LICENSE-MIT`](crates/rustls-platform-verifier/LICENSE-MIT)
and
[`crates/rustls-platform-verifier/LICENSE-APACHE`](crates/rustls-platform-verifier/LICENSE-APACHE).
The upstream source is <https://github.com/rustls/rustls-platform-verifier>.
Its patch, source checksum, and removal condition are documented in
[`patches/rustls-platform-verifier/README.md`](patches/rustls-platform-verifier/README.md).

## web_atoms

html5ever, which reads HTML mail, takes its named character references from
the locally patched `web_atoms` 0.3.0 crate, copyright © The html5ever Project
Developers and used under its `MIT` option. It retains its license texts in
[`crates/web_atoms/LICENSE-MIT`](crates/web_atoms/LICENSE-MIT) and
[`crates/web_atoms/LICENSE-APACHE`](crates/web_atoms/LICENSE-APACHE). The
upstream source is <https://github.com/servo/html5ever>. Its patch, source
checksum, and removal condition are documented in
[`patches/web_atoms/README.md`](patches/web_atoms/README.md).

## Blitz

The locally patched `blitz-dom` and `blitz-paint` crates originate from the
DioxusLabs Blitz project and are used under their `Apache-2.0` option. The
license text is in [`LICENSES/Apache-2.0.txt`](LICENSES/Apache-2.0.txt), and the
upstream source is <https://github.com/DioxusLabs/blitz>. The pinned release,
checksums, and patch order are recorded in
[`upstream.toml`](patches/blitz/upstream.toml) and
[`series`](patches/blitz/series).

## Parley emoji presentation

Slint and Blitz use Parley 0.12.0 under the Apache-2.0 option. Its
`parley_emoji` sequence detector, from
[Parley PR #811](https://github.com/linebender/parley/pull/811), is based on
[Christian Hansen's c-emoji](https://github.com/chansen/c-emoji) and licensed
under MIT. Its copyright and license are included in
[`LICENSES/Parley-Emoji-MIT.txt`](LICENSES/Parley-Emoji-MIT.txt).
Published packages and checksums are pinned in `Cargo.lock`.

## Google Calendar's colors

How Google Calendar draws the colors its API names is taken from the
documentation of
[Google Calendar Simple API](https://github.com/kuzmoyev/google-calendar-simple-api),
copyright © 2017, which is licensed under MIT. Its license is included in
[`LICENSES/Google-Calendar-Simple-API-MIT.txt`](LICENSES/Google-Calendar-Simple-API-MIT.txt).

## cosmic-text

The composer uses [cosmic-text](https://github.com/pop-os/cosmic-text)
0.19.0, copyright © 2022 System76, under its `MIT` option. The locally
patched library retains [LICENSE-MIT](crates/cosmic-text/LICENSE-MIT)
and [LICENSE-APACHE](crates/cosmic-text/LICENSE-APACHE). The
[patch notes](patches/cosmic-text/README.md) document the source checksum,
paragraph direction, ligature and dependency changes, and removal conditions.

## fontique

Slint, Parley and Flectar Mail share the locally patched `fontique` 0.12.0
crate, which finds and matches fonts. It is copyright © the Parley Authors and,
like Parley, used under the Apache-2.0 option, whose text it retains in
[`crates/fontique/LICENSE-APACHE`](crates/fontique/LICENSE-APACHE). The upstream
source is <https://github.com/linebender/parley>. The source checksum, the
patches, and their removal conditions are documented in
[`patches/fontique/README.md`](patches/fontique/README.md).

## Candle

The optional CPU embedding runtime uses the published Candle crates under
Apache-2.0. Published packages and checksums are pinned in `Cargo.lock`.

## Unicode CLDR calendar time zones

The bundled Windows/IANA timezone mapping is derived from Unicode CLDR 48,
copyright © Unicode, Inc., under the Unicode License v3. Its pinned source,
reproduction script and complete license are retained in
[`crates/flectar-mail-core/src/calendar/data`](crates/flectar-mail-core/src/calendar/data).
Binary packages include the license in
[`LICENSES/Unicode-3.0.txt`](LICENSES/Unicode-3.0.txt).
No network access is needed to use the mapping.

## Reader integration dependencies

The reader integration uses these Rust packages under their Apache-2.0
license option. Their source distributions retain the authors' copyright
notices and license texts; the Apache-2.0 license is also included in
[`LICENSES/Apache-2.0.txt`](LICENSES/Apache-2.0.txt).

| Package | Locked version | Upstream source | Purpose |
| --- | --- | --- | --- |
| arboard | 3.6.1 | [1Password/arboard](https://github.com/1Password/arboard) | Desktop HTML and primary-selection clipboard |
| html5ever | 0.40.1 | [servo/html5ever](https://github.com/servo/html5ever) | HTML preflight and export tokenization |
| unicode-bidi | 0.3.18 | [servo/unicode-bidi](https://github.com/servo/unicode-bidi) | Plain-text quote direction |
| unicode-segmentation | 1.13.3 | [unicode-rs/unicode-segmentation](https://github.com/unicode-rs/unicode-segmentation) | Unicode word selection |
| percent-encoding | 2.3.2 | [servo/rust-url](https://github.com/servo/rust-url/) | Fragment and mailto decoding |
| base64 | 0.22.1 | [marshallpierce/rust-base64](https://github.com/marshallpierce/rust-base64) | Export CSP hash encoding |
| jpeg-decoder | 0.3.2 | [image-rs/jpeg-decoder](https://github.com/image-rs/jpeg-decoder) | Bounded native JPEG downsampling for email images |

## Message tile packing

On Linux, Windows and macOS, Flectar Mail packs the painted tiles of a message
in memory with the published [`lz4_flex`](https://github.com/PSeitz/lz4_flex)
0.13.1 crate, used under the MIT license. Its source distribution retains the
author's copyright notice and license text.

## OpenHarmony local agent dependencies

On OpenHarmony, Flectar Mail serves the local AI agent endpoint over MCP's
Streamable HTTP transport with the published `rmcp` 3.10.0 crate
(Apache-2.0) and its dependencies (MIT, Apache-2.0 or dual MIT/Apache-2.0),
including `async-trait`, `bytes`, `http`, `http-body-util`, `hyper`,
`hyper-util`, `httpdate`, `rand`, `sse-stream`, `tokio-stream`, `tokio-util`
and `tower`. The resolved versions are pinned in `Cargo.lock`,
`platform/ohos/Cargo.lock`, `platform/android/Cargo.lock` and
`packaging/flatpak/cargo-sources.json`. Their source distributions retain the
authors' copyright notices and license texts.

## OpenHarmony QR codes

On OpenHarmony, Flectar Mail finds QR codes in pictures with the
[rqrr](https://github.com/WanzenBug/rqrr) 0.11.0 crate, copyright © 2019 Moritz
Wanzenböck and used under its `Apache-2.0` option, whose text is in
[`LICENSES/Apache-2.0.txt`](LICENSES/Apache-2.0.txt). It is based on quirc,
copyright © 2010-2012 Daniel Beer, whose ISC license is in
[`LICENSES/rqrr-quirc-ISC.txt`](LICENSES/rqrr-quirc-ISC.txt). Its dependencies
`g2p`, `g2gen` and `g2poly` (MIT or Apache-2.0) and `lru` (MIT) are pinned in
`platform/ohos/Cargo.lock`. The HarmonyOS package uses the system's scanner and
doesn't include them.

## Spell checking

On Linux and OpenHarmony, Flectar Mail checks spelling with the locally patched
`spellbook` 0.4.2 crate, used under the MPL-2.0 license, whose text it retains in
[`crates/spellbook/LICENSE`](crates/spellbook/LICENSE) and packages include as
[`LICENSES/Spellbook-MPL-2.0.txt`](LICENSES/Spellbook-MPL-2.0.txt). The
upstream source is <https://github.com/helix-editor/spellbook>. Its word index
patch, source checksum, and verification are documented in
[`patches/spellbook/README.md`](patches/spellbook/README.md).

OpenHarmony has no system spell checker for apps, so packages for it bundle an
American English Hunspell dictionary, kept unmodified in
[`resources/spelling/en_US`](resources/spelling/en_US/README.md) with the
checksums that pin it. Every package includes its terms:

| Files | Source | License |
| --- | --- | --- |
| `resources/spelling/en_US` | en_US Hunspell dictionary 2020.12.07 from SCOWL, copyright © 2000-2018 Kevin Atkinson, with parts by Geoff Kuenning (the Ispell affix file) and Princeton University (WordNet 1.6), from [LibreOffice dictionaries `208a9fd80b2a182fe20f224cd615119c6323ae2e`](https://github.com/LibreOffice/dictionaries/tree/208a9fd80b2a182fe20f224cd615119c6323ae2e/en) | The terms in its upstream `README_en_US.txt`, packaged as [`LICENSES/en_US-dictionary-SCOWL.txt`](LICENSES/en_US-dictionary-SCOWL.txt) |

Tests and benchmarks read the Hunspell dictionaries in
`crates/spellbook/vendor`, which no package includes. Their provenance notes
are kept with them:

| Files | Source | Licenses |
| --- | --- | --- |
| `crates/spellbook/vendor/en_US` | en_US Hunspell dictionary 2017.08.24, from [LibreOffice dictionaries `6feecdc45bb14d46b4273f2cf6c0e3491cbee276`](https://github.com/LibreOffice/dictionaries/tree/6feecdc45bb14d46b4273f2cf6c0e3491cbee276/en) | The terms in that release's [`README_en_US.txt`](https://github.com/LibreOffice/dictionaries/blob/6feecdc45bb14d46b4273f2cf6c0e3491cbee276/en/README_en_US.txt), the same as above. The `license.txt` (GPL 2.0) and `WordNet_license.txt` beside the files cover other parts of LibreOffice's English extension. |
| `crates/spellbook/vendor/fr_FR` | Dictionnaires orthographiques français 7.0, Olivier R., [Grammalecte](https://grammalecte.net/) | MPL-2.0 ([`license.txt`](crates/spellbook/vendor/fr_FR/license.txt)) |

## PDF preview

Desktop, Android, and iOS packages include a non-V8 PDFium runtime from
[bblanchon/pdfium-binaries](https://github.com/bblanchon/pdfium-binaries), built
from [PDFium](https://pdfium.googlesource.com/pdfium/). The selected release and
per-platform SHA-256 digests are pinned in `scripts/stage-pdfium.py`. Every
package retains the archive's `LICENSE`, complete `licenses/` directory, and
build provenance under `pdfium-licenses` beside the private desktop library,
Android assets at `licenses/PDFium`, and iOS bundle resources at `Licenses/PDFium`.
PDFium's third-party components retain their respective licenses.

The Flatpak builds the same PDFium release from source instead, with the
revisions pinned in
[`packaging/flatpak/pdfium.yml`](packaging/flatpak/pdfium.yml), and links the
Flatpak runtime's FreeType, HarfBuzz, ICU, Little CMS, libjpeg-turbo, libpng,
OpenJPEG and zlib. It installs PDFium's `LICENSE` and the licenses of the
`third_party` code it compiles in under `share/licenses/flectar-mail/pdfium`.

The OpenHarmony package prefers a source build from the pinned
`OpenHarmonyPCDeveloper/pdfium` revision in
[`platform/ohos/scripts/build-pdfium-source.sh`](platform/ohos/scripts/build-pdfium-source.sh).
The fallback arm64 `ohos_pdfium` 7947 port has its archive URL and SHA-256
digest pinned in
[`platform/ohos/scripts/fetch-pdfium.sh`](platform/ohos/scripts/fetch-pdfium.sh).
The build stages and strips the library and packages this notice plus
[`LICENSES/PDFium-BSD-3-Clause.txt`](LICENSES/PDFium-BSD-3-Clause.txt) under
`resources/rawfile/` in the hap. The port is documented in
[`platform/ohos/prebuilt/README.md`](platform/ohos/prebuilt/README.md).

The source-built OpenHarmony PDFium component links the OHOS SDK's
`libc++_shared.so` C++ runtime. LLVM libc++ is Apache-2.0 with the LLVM
exception; the license and exception are retained in
[`LICENSES/LLVM-exception.txt`](LICENSES/LLVM-exception.txt). The pinned OHOS
source compatibility patch is
[`platform/ohos/patches/pdfium-ohos-compat.patch`](platform/ohos/patches/pdfium-ohos-compat.patch).

The Rust interface is [pdfium-render](https://github.com/ajrcarey/pdfium-render)
0.9.4, used under its Apache-2.0 option. Linux process restrictions use
[Landlock](https://github.com/landlock-lsm/rust-landlock) and
[seccompiler](https://github.com/rust-vmm/seccompiler), under their Apache-2.0
options. Rust package versions and source checksums are recorded in `Cargo.lock`.

## AppImage runtime

An AppImage begins with a small program that mounts the package and starts the
app. Ours is the
[AppImage type 2 runtime](https://github.com/AppImage/type2-runtime) with the
changes in [`packaging/appimage-runtime`](packaging/appimage-runtime), linked
with [squashfuse](https://github.com/vasi/squashfuse),
[libfuse](https://github.com/libfuse/libfuse),
[Zstandard](https://github.com/facebook/zstd) under its BSD option,
[zlib](https://zlib.net/), [mimalloc](https://github.com/microsoft/mimalloc) and
[musl](https://musl.libc.org/). libfuse is used under the LGPL-2.1, whose text
is in [`LICENSES/LGPL-2.1-only.txt`](LICENSES/LGPL-2.1-only.txt). The licenses of
the others are in
[`LICENSES/AppImage-runtime.txt`](LICENSES/AppImage-runtime.txt).
[`scripts/build-appimage-runtime.sh`](scripts/build-appimage-runtime.sh) fetches
the pinned sources and links the program, so it can also be built with another
version of libfuse.

## DirectX Shader Compiler

Windows packages include `dxcompiler.dll` from the
[DirectX Shader Compiler](https://github.com/microsoft/DirectXShaderCompiler),
taken from Microsoft's Microsoft.Direct3D.DXC 1.10.2611.19 NuGet package. The
GPU renderer compiles its shaders with it. The package version and SHA-256
digest are pinned in `scripts/stage-dxc.py`. The package's release notes place
the library under the LLVM Release License (University of Illinois/NCSA Open
Source License), and every Windows package keeps that license and the build
provenance under `LICENSES/DirectX Shader Compiler`.

## Lucide Icons

The original SVG inputs in `ui/icons/lucide/sources` are sourced from
[Lucide](https://lucide.dev) Static 1.46.0. The displayed outlines in
`ui/icons/lucide/outline` preserve that geometry with an adjusted stroke weight.
The active and sidebar variants in `ui/icons/lucide/filled` are modifications
created for Flectar Mail from the same 24px Lucide geometry. Lucide is licensed
under the ISC License, with Feather-derived icons covered by the MIT License.
Both notices are retained in `ui/icons/lucide/LICENSE`. Source mappings are
recorded in `ui/icons/lucide/sources.json` and `ui/icons/lucide/solid_recipes.py`.

## Fluent UI System Icons

The icons of the Windows-style look in `ui/icons/fluent` are Microsoft's
[Fluent UI System Icons](https://github.com/microsoft/fluentui-system-icons),
unchanged from `@fluentui/svg-icons` 1.1.348 and licensed under the MIT
License. The notice is retained in `ui/icons/fluent/LICENSE`, and
`ui/icons/fluent/sources.json` records which Fluent file each one is.

## Material Symbols

The icons of the Material-style look in `ui/icons/material` are Google's
[Material Symbols](https://github.com/google/material-design-icons),
unchanged from that repository at commit
`10ecc14790612ca8fd164e3f4ffe9c16fc50d5b7` and licensed under the Apache
License 2.0. The license is retained in `ui/icons/material/LICENSE`, and
`ui/icons/material/sources.json` records which Material file each one is.

## Google Sans Flex

The bundled Google Sans Flex font is distributed under the SIL Open Font
License 1.1. Its license, provenance, and checksum are retained in
[`resources/fonts/google-sans-flex`](resources/fonts/google-sans-flex).

Renderer regression tests also use two fonts derived from it under SIL OFL
1.1, with bitmap strikes added. Their license and reproduction instructions
are retained in [`resources/test-fonts`](resources/test-fonts).

## Noto Sans Arabic

The reader and composer tests use a subset of Noto Sans Arabic Regular,
copyright 2015–2021 Google LLC, under the [SIL Open Font License 1.1](resources/test-fonts/OFL-NotoSansArabic.txt).
Its source and reproduction instructions are in [the test font notes](resources/test-fonts/README.md#arabic-shaping-fixture).

## Noto Emoji

The bundled Noto Emoji font is distributed under the SIL Open Font License
1.1. Its license, provenance, and checksum are retained in
[`resources/fonts/noto-emoji`](resources/fonts/noto-emoji).

Renderer and composer tests also use subsets of Noto Color Emoji under SIL OFL
1.1. Their license and reproduction instructions are retained in
[`resources/test-fonts`](resources/test-fonts).

## Noto Sans KR

The layout tests use a subset of Noto Sans KR Regular, copyright 2014-2021
Adobe, under the [SIL Open Font License 1.1](resources/test-fonts/OFL-NotoSansKR.txt).
Its source and reproduction instructions are in [the test font notes](resources/test-fonts/README.md#korean-letters-for-the-layout-test).

## Noto Sans SC

The iPhone and iPad app includes the Noto Sans SC font, which is distributed
under the SIL Open Font License 1.1. Its license, provenance, and checksum are
retained in [`resources/fonts/noto-sans-sc`](resources/fonts/noto-sans-sc).

## Android instrumentation tests

Device tests use AndroidX Test Runner 1.7.0 and AndroidX Test JUnit 1.3.0
from [android/android-test](https://github.com/android/android-test), under
Apache-2.0. The license text is included in
[`LICENSES/Apache-2.0.txt`](LICENSES/Apache-2.0.txt). These dependencies are
included only in the test APK, not the application APK.

## Mail providers

The [provider icons](ui/icons/brand/README.md) identify services that
Flectar Mail can connect to. Third-party names and marks belong to their
respective owners. Their appearance does not imply affiliation or endorsement.
Zoho and Zoho Mail are trademarks of Zoho Corporation Private Limited and/or
its affiliates. The Google Translate attribution badges are provided by Google
under the [Cloud Translation Attribution Requirements](https://cloud.google.com/translate/attribution)
and remain subject to Google's trademark and brand guidelines.

## Store badges

The [store badges](resources/badges) in the README use each store's official
artwork. Third-party names and marks belong to their respective owners. Their
appearance does not imply affiliation or endorsement. The Snapcraft logo is a
registered trademark of Canonical Ltd, licensed under
[CC BY-ND 2.0 UK](https://creativecommons.org/licenses/by-nd/2.0/uk/).

## Screenshot examples

The fictional screenshot fixture uses real public sender domains so the same
favicon service used by the application can demonstrate sender recognition.
Third-party names and marks belong to their respective owners. Their appearance
does not imply affiliation, sponsorship, or endorsement.

Additional Rust dependencies are identified in `Cargo.lock` and retain the
license terms supplied by their upstream packages.
