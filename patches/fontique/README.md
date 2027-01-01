# Fontique patches

`crates/fontique` is the published 0.12.0 archive, revision
`6e1143dda817360dd3a2a64f9133c6e5dfabd881`, plus seven patches. Slint 1.19,
Parley 0.12 and Flectar Mail share this crate. We keep `Cargo.toml.orig`
for provenance and use the application lockfiles in place of the standalone
lockfile.

## Slanted italics from a `slnt` axis

When a font has no italic face, fontique 0.12 decides how to fake one. For a
variable font with a `slnt` axis and no `ital` axis it asks for `slnt` 14. A
positive `slnt` slants counter-clockwise, though, so the request points the
wrong way, and fonts whose axis only goes right-leaning clamp it to upright.
Italic text in such a font stayed upright. The bundled Google Sans Flex is one
(its `slnt` axis runs from -10 to 0). It is the last sans-serif fallback for
message text, and on OpenHarmony, where fontique finds no system fonts, the
only one. The same went for CSS obliques.

`0001-negate-synthesized-slant.patch` backports upstream
[linebender/parley#922](https://github.com/linebender/parley/pull/922), which
negates the synthesized `slnt` values. Drop this patch when Slint and Blitz
move to Parley 0.13 or later. Keep the `slant_axis_italics_lean_forward` test.

## Chinese font fallback on Android

`FallbackKey` normalizes Chinese Han requests to regional tags. Android's
`fonts.xml` can list the families by script instead. On the devices in
[#962](https://github.com/flectar/mail/issues/962), an exact lookup for
`zh-CN` missed `zh-Hans` and left Simplified Chinese characters without a font.

`0002-android-han-locale-fallback.patch` tries the exact tag first, then
the script with the same region, then the script alone. For example, a
request for `zh-HK` tries `zh-HK`, `zh-Hant-HK` and `zh-Hant` in that order.
The matcher uses `Hans` for `zh-CN` and `zh-SG`, and `Hant` for `zh-HK`,
`zh-MO` and `zh-TW`.
Ties follow the order in `fonts.xml`.

Fontique 0.13 and 0.14 still use exact locale matching on Android. Carry
this patch forward until the upstream Android backend handles these cases.
The host test imports the matcher directly, so check the same cases against
the replacement before removing `tests/android_font_fallback.rs`.

## Fallback fonts on Android 8 to 11

Fontique only takes a family from `fonts.xml` when the entry has a
`postScriptName`. Android 12 added that attribute. On Android 8 to 11 no entry
has one, so every script beyond Latin, Greek and Cyrillic was left without a
font.

`0003-android-fonts-by-file-name.patch` finds these fonts by file name, and by
`index` in a collection such as `NotoSansCJK-Regular.ttc`. It also reads the
languages of Android 9, which are separated by spaces. The first family in the
file still wins, which is the `elegant` one, as on later versions. A
`fonts.xml` with any `postScriptName` is read as before.

Fontique 0.14 still has the gap.
[linebender/parley#884](https://github.com/linebender/parley/pull/884)
proposes a lookup by file name without the `index`, which would give all
Chinese, Japanese and Korean text the last font of the collection. Check the
cases in `tests/android_font_fallback.rs` before removing this patch.

## One lookup of the system fonts

Slint's text and message text have a font collection each, since the fonts and
fallbacks registered for them differ, and each looked the system's fonts up. A
clone of a collection shares the system fonts, but also what is registered in
it. On Linux the second lookup had Fontconfig read its whole configuration
again on the UI thread for the first message, and keep a second copy of it.

`0004-share-the-system-fonts-between-collections.patch` adds
`Collection::with_same_system_fonts`, which gives a collection with the same
system fonts and nothing else. `share_system_fonts` in `src/renderer.rs` hands
message text the system fonts of Slint's collection. A panic while a message is
laid out is caught, so the shared fonts stay usable after one.

Fontique 0.14 has nothing like it. Keep the
`message_text_shares_only_the_system_fonts_of_the_ui` test.

## The fonts of a Mac by name first

Fontique opened every font file of a Mac to learn which families there are,
85 ms at each start, which the first window waited for.

`0005-apple-fonts-by-the-names-coretext-has.patch` takes the names from
CoreText and opens a family's files once the family is asked for, as fontique
does on Windows. Four things stay as they were.

- A font counts under every name in its file, also those in other languages.
  CoreText has one name for each family, so a thread reads all files after the
  list is handed over, and only whoever asks for a name CoreText doesn't have
  waits for it.
- A family that can't be drawn, such as PingFang, isn't found. Its files tell
  once it is asked for.
- Fonts CoreText hides, such as the system's own, are read from the
  Library/Fonts directories, now only the files that aren't on its list.
- The fallback for a script comes from CoreText. It never waits for the other
  files.

The test in `src/backend/coretext.rs` compares every name, family and fallback
with a scan of all files. It needs a Mac. The crate's own tests use two fonts
of Parley's repository that the published archive leaves out. Remove them
afterwards.

```sh
for font in Roboto-Regular RobotoFlex-VariableFont; do
  curl --fail --create-dirs --output crates/parley_dev/assets/fonts/roboto_fonts/$font.ttf \
    https://raw.githubusercontent.com/linebender/parley/6e1143dda817360dd3a2a64f9133c6e5dfabd881/parley_dev/assets/fonts/roboto_fonts/$font.ttf
done
cargo test --manifest-path crates/fontique/Cargo.toml --lib
```

Fontique 0.14 still opens every file.

## Generic families when they are asked for

On Linux, fontique had Fontconfig sort all fonts for each of the eight generic
families as it looked the system fonts up, 1.4 ms for each with 358 fonts. The
first window waited for that, and asks for three of them.

`0006-find-generic-families-when-asked.patch` sorts the fonts for a generic
family when it is first asked for, once for all collections that share the
system's fonts. The code that does it is the same. A family set in the
collection itself comes first, as before, and the system is only asked once
that list is used up. `prepare_message_fonts` in `src/renderer.rs` asks for the
two that messages use soon after the first picture, on a thread.

Fontique 0.14 still sorts for all of them at once.

## Reading a system font from the disk

To describe a font, fontique maps its file and looks at a few tables. Linux
reads what lies around each of them too, 128 KB on most file systems and 4 MB on
Btrfs. A start looks at the emoji font that way, which has 10 MB.

`0007-read-only-the-tables-of-a-font.patch` tells the system that such a mapping
isn't read in order, so it only reads the pages with the tables. A font that is
shown is mapped anew, as before.

Fontique 0.14 maps the file in the same way.

## Verification and removal

```sh
python3 scripts/verify-fontique.py
cargo test --locked --test android_font_fallback
```

The verifier downloads the checksum-pinned archive, checks its revision,
applies the patches, and compares every file with the vendored crate. It also
checks that the root, Android and OpenHarmony workspaces patch the crate and
that their lockfiles resolve it locally.

When the upstream version we use has all three fixes, lets collections share
the system fonts, takes a Mac's fonts by name, finds generic families when
asked and reads no more of a font than it looks at, remove the vendored crate,
this directory, the three manifest patches, the root workspace exclusion, the
`.gitignore` and `.gitattributes` entries, the verifier, its CI step, and the
fontique section of `THIRD_PARTY_NOTICES.md`. Then update the three lockfiles
and `packaging/flatpak/cargo-sources.json`.
