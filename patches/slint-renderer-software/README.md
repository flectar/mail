# Slint software renderer fixes

## Rounded clips far out of view

Slint 1.19's software renderer clips to the border radius of `Clip` items, which
it didn't before. Two places of that code convert a rect to the renderer's `i16`
coordinates before cutting it to what is in view. A rounded clip scrolled more
than 32767 physical pixels away, such as an avatar in a long conversation, or a
rectangle inside a rounded clip that is taller than that, then panics in
euclid's `cast`. Flectar Mail's CPU mode, the default, crashed on long messages
and threads. The reader tests in `src/reader_validation.rs` caught it.

## Edges of scaled pictures

The renderer walks through a scaled picture in steps of 1/256 of a source pixel
and drops the rest of each step (slint-ui/slint#14590). Unless the step is
exact, as at the picture's own size or twice it, the drawn pixels stop short of
the last source pixel, by up to one source pixel per 256 drawn ones. In CPU mode
at 125% or 150% a picture shown at its own size lost its last one or two columns
and rows, and a picture fitted to the attachment viewer lost a few more. The
offset into a scrolled picture was kept in 1/16 of a pixel in 16 bits, so a
picture taller or wider than 4096 pixels went blank once scrolled past that row
or column.

## Sources and adaptation

`crates/i-slint-renderer-software` is the published 1.19.0 archive, revision
`e436f546f71481d786cbc2a74316b1be1ef678c1`, plus two patches.

`0001-clip-far-out-of-view.patch` is ours. It cuts a rounded clip's rect to the
current clip, grown by its largest corner radius and border, before the
conversion. Outside that band its corners can't touch anything drawn, so what is
in view doesn't change, and a clip with nothing in view leaves an empty rect,
which hides its children as before. The rectangle check of the
`TargetPixelBuffer` hooks now cuts the rectangle to the clip before the
conversion too, as the texture check next to it already did. Upstream master
has the same code.

`0002-scaled-picture-edges.patch` backports slint-ui/slint#14646 at
`dc3c9f969ba3a2512da0a06ed43de0dc6cb507f1`, which upstream hasn't merged yet.
Steps and offsets become 32-bit values in 1/65536 of a pixel, and an enlarging
step that would stop short of the last source pixel grows by one unit. Only the
renderer sources are taken, with the 1.19 names `SceneTexture` and
`SceneTextureExtra` in place of upstream's `Texture` and `TextureExtra`.

`Cargo.toml.orig` is kept unchanged for provenance. The standalone lockfile is
omitted, and the application lockfiles resolve the patched crate.

## Verification and removal

```sh
python3 scripts/verify-slint-renderer-software.py
```

The verifier downloads the checksum-pinned archive, checks its revision,
applies the patches in order, and compares every file with the vendored crate.
It also checks that the root, Android and OpenHarmony workspaces patch the crate
and that their lockfiles resolve it locally for Slint 1.19.0.

When a Slint release has both fixes, remove the vendored crate, this directory,
the three manifest patches, the root workspace exclusion, the `.gitignore` and
`.gitattributes` entries, the verifier, its CI step, and its paragraph in
`THIRD_PARTY_NOTICES.md`. Then update the three lockfiles and
`packaging/flatpak/cargo-sources.json`, and keep the regression tests.
