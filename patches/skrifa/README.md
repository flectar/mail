# Hinting as on Windows

`crates/skrifa` is the published 0.44.0 archive, revision
`b373cdbc6043a791fb23b3e0f413649458f5e63a`, plus our patches. Both of the
renderers that draw messages hint letters with it, with options that are fixed
in `glifo` and `vello_encoding`. So does `swash`, which draws the text of the
composer. The patches act on Windows alone.
`Cargo.toml.orig` is kept unchanged for provenance. The standalone lockfile is
omitted, and the application lockfile resolves the patched crate.

## Strokes twice as thick as they should be

A font made for ClearType asks whether its edges are smoothed from top to
bottom. If they aren't, it moves horizontal strokes to whole pixel rows, and
those wider than a row become two rows thick. Both renderers say they never
smooth them. Windows follows the font's `gasp` table instead, which asks for
smoothing from about 20 pixels up. So at 150% of the display's scale the bars
of Calibri's and Segoe UI's e and a were twice as thick as the letters' other
strokes (Mail #2172). `swash` says the opposite, that they are always smoothed,
so in the composer the patch changes the small sizes instead, and a message
being written looks like the one that is read.

`0001-symmetric-rendering-as-on-windows.patch` looks the answer up in the
font's `gasp` table, as [Microsoft's
documentation](https://learn.microsoft.com/en-us/typography/opentype/spec/gasp)
describes. A font without the newer version of the table gets the smoothing
above 20 pixels. Microsoft's page leaves that size open, and it is the one in
[skrifa 0.50](https://docs.rs/skrifa/0.50.0/src/skrifa/outline/glyf/hint/cleartype.rs.html),
which has the same rule in its new `ScalerFont`. None of the three use that yet.

## Spikes on SimSun's M and w

Since ClearType, fonts run in a mode that ignores what their programs move
sideways. SimSun, Constantia and Corbel opt out of it. Both renderers ask for
the mode regardless, and skrifa then ignores the opt-out. The programs of
SimSun's M and w first move points sideways and then place others on the lines
between them. With the first step left out, the point in the middle of the M
ends far below the line and the w gets a spike on top.

`0002-fonts-that-opt-out-of-backward-compatibility.patch` lets such fonts move
points sideways on Windows. Without it they would land on whole pixels, while
ClearType has sixteen places in each. The patch takes over how skrifa 0.50's
`ScalerFont` leaves these distances unrounded. Fonts that don't opt out stay as
they are, and letters keep the distances the layout gives them.

## Fonts that want no grid fitting

The `gasp` table also says at which sizes letters are moved to whole pixels at
all. Microsoft YaHei Bold and JhengHei Bold ask for none above 16 pixels, and
Windows leaves them as they are drawn.
`0003-no-grid-fitting-where-the-font-asks-for-none.patch` does the same for
fonts with the newer version of the table, as skrifa 0.50's `ScalerFont` does.

## Fonts that need their hinting

The programs of some old fonts, such as MingLiU and DFKai-SB, put the parts of a
letter in place, and skrifa has a list of them. They are left out of the second
and third patch, which skrifa 0.50 does too.

## Verification and removal

```sh
python3 scripts/verify-skrifa.py
```

The verifier downloads the checksum-pinned archive, checks its revision,
applies the patches, and compares every file with the vendored crate.
`crates/renderer-probe/tests/windows_hinting.rs` hints the font described in
`resources/test-fonts/README.md`.

When `glifo`, `vello_encoding` and `swash` all hint with `ScalerFont`, remove the
vendored crate, this directory, the verifier, the manifest patch, the root
workspace exclusion, and the `.gitignore` and `.gitattributes` entries. They
must leave linear metrics off, as fonts can't opt out with them on and SimSun's
spikes would come back. Keep the test.
