# Tracking at the text's own size

Apple's system font has a table (`trak`) that moves the letters of each size a
little closer together or farther apart. Parley 0.12 looks the size up in
physical pixels, so on a screen with a scale of 3 a text of 17 points gets the
tracking of one with 51.

## Sources and adaptation

`crates/parley` and `crates/parley_engine` are the published 0.12.0 archives,
revision `6e1143dda817360dd3a2a64f9133c6e5dfabd881`, plus one patch. Slint 1.19
and Blitz share them.

`0001-tracking-at-the-texts-own-size.patch` is upstream
[linebender/parley#942](https://github.com/linebender/parley/pull/942), which
hands the shaper the size before scaling too, without its entry in the
changelog. The font's design for the size of a text goes with its tracking, and
neither should come without the other
([WebKit](https://bugs.webkit.org/show_bug.cgi?id=252592)). Slint's patch 0046
and Blitz's 0076 ask for that design.

`Cargo.toml.orig` is kept unchanged for provenance. The standalone lockfiles are
omitted, and the application lockfiles resolve the patched crates.

## Verification and removal

```sh
python3 scripts/verify-parley.py
```

The verifier downloads the checksum-pinned archives, checks their revision,
applies the patch, and compares every file with the vendored crates. It also
checks that the root, Android and OpenHarmony workspaces patch both crates and
that their lockfiles resolve them locally.

Parley 0.13 has the change, and Slint 1.20 uses a later one. Then remove the
vendored crates, this directory, the four manifest patches, the root workspace
exclusions, the `.gitignore` and `.gitattributes` entries, the verifier, its CI
step, and what `THIRD_PARTY_NOTICES.md` says of the patched copies. Then update
the three lockfiles and `packaging/flatpak/cargo-sources.json`.
