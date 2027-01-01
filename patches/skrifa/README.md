# Hinting as on Windows

`crates/skrifa` is the published 0.44.0 archive, revision
`b373cdbc6043a791fb23b3e0f413649458f5e63a`, plus our patches. Both of the
renderers that draw messages hint letters with it, with options that are fixed
in `glifo` and `vello_encoding`. The patches act on Windows alone.
`Cargo.toml.orig` is kept unchanged for provenance. The standalone lockfile is
omitted, and the application lockfile resolves the patched crate.

## Strokes twice as thick as they should be

A font made for ClearType asks whether its edges are smoothed from top to
bottom. If they aren't, it moves horizontal strokes to whole pixel rows, and
those wider than a row become two rows thick. Both renderers say they never
smooth them. Windows follows the font's `gasp` table instead, which asks for
smoothing from about 20 pixels up. So at 150% of the display's scale the bars
of Calibri's and Segoe UI's e and a were twice as thick as the letters' other
strokes (Mail #2172).

`0001-symmetric-rendering-as-on-windows.patch` looks the answer up in the
font's `gasp` table, as [Microsoft's
documentation](https://learn.microsoft.com/en-us/typography/opentype/spec/gasp)
describes. A font without the newer version of the table gets the smoothing
above 20 pixels, as DirectWrite does it. skrifa 0.50 has the same rule in its
new `ScalerFont`, which neither renderer uses yet.

## Verification and removal

```sh
python3 scripts/verify-skrifa.py
```

The verifier downloads the checksum-pinned archive, checks its revision,
applies the patches, and compares every file with the vendored crate.
`crates/renderer-probe/tests/windows_hinting.rs` hints the font described in
`resources/test-fonts/README.md`.

When `glifo` and `vello_encoding` hint with `ScalerFont`, or let the app choose
the options, remove the vendored crate, this directory, the verifier, the
manifest patch, the root workspace exclusion, and the `.gitignore` and
`.gitattributes` entries. Keep the test.
