# Slint software renderer fixes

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

## Pictures that fade

The renderer draws a picture at its own size a row at a time, but only while it
is opaque. One that fades was fetched pixel by pixel, each with its position and
bounds checked first. Pages, lists and dialogs fade in, and that loop took 16%
of the UI thread's time while folders were switched.

## Opaque pictures

An opaque RGB picture at its own size is copied into the window a row at a time,
but pixel by pixel within the row. The page of an opened message is such a
picture, as large as the reading pane, and that copy was one of the largest
single costs of showing a message in CPU mode.

## Icons drawn again in every frame

The software renderer draws an SVG picture by running resvg at the size it is
shown, and keeps nothing for the next frame, while the GPU renderers keep a
texture. Every icon on screen was rendered again in every frame that redrew it:
about 6% of the UI thread while moving through messages with the arrow keys in
the CPU renderer, which desktop builds start with.

## Lines beside what is repainted

When a part of the window changes, the renderer repaints the pixels it covers,
whole ones at its edges too, but drew only the items within the part itself. A
part mostly ends within a pixel at a display scale such as 125% or 150%, and at
any scale where something is centered on half a pixel. A line in the rest of
that pixel was painted over, so separators beside a list, a label or a text
field lost pieces in CPU mode.

## Shapes blended twice

The parts to repaint may overlap. The renderer drew a `Path` into each of them,
so its smooth edges were blended twice where two parts overlap. The outline of a
tab and the caret of a tooltip came out darker there until the next repaint.

## A background that turns clear

The renderer read the window's background, and then Slint created the parts of
the window that were due in that frame. When such a part changed the background,
the frame was filled with the old color. The window counted as drawn with the
new one, so only what something else drew again got it. In the Apple-style look
on a Mac the sidebar's material showed in a strip under the scroll bar, and the
rest stayed painted.

## Pictures and glyphs of a hidden window

The renderer keeps the glyphs and SVG renderings it drew for as long as the
program runs, up to 1 MiB and 3.9 MiB of them. Flectar Mail runs in the tray
with its window hidden, where nothing is drawn.

## Sources and adaptation

`crates/i-slint-renderer-software` is the published 1.19.1 archive, revision
`5d235f5fbf237c74d18c1c6af4dd1821fe46acd0`, plus the patches below.

`0001-scaled-picture-edges.patch` backports slint-ui/slint#14646 at
`dc3c9f969ba3a2512da0a06ed43de0dc6cb507f1`, which upstream hasn't merged yet.
Steps and offsets become 32-bit values in 1/65536 of a pixel, and an enlarging
step that would stop short of the last source pixel grows by one unit. Only the
renderer sources are taken, with the 1.19 names `SceneTexture` and
`SceneTextureExtra` in place of upstream's `Texture` and `TextureExtra`.

`0002-cache-svg-renderings.patch` is ours. It keeps SVG renderings for the
thread that draws them, by the picture's source and the size drawn, as Slint's
FemtoVG renderer keys its textures. They stay within the pixels of a
1280 × 800 window, 3.9 MiB, and the least recently drawn goes first. A rendering
larger than a quarter of that isn't kept, so one large picture can't push out
the icons. A picture made at run time has no source to tell it apart by, so
it's rendered each time as before.

`0003-repaint-whole-pixels.patch` is ours. The renderer can already widen the
part to repaint, for displays that take only aligned areas. It now does so as
well when the part ends within a pixel.

`0004-blend-shapes-once.patch` is ours. It draws a `Path` along the lines that
the parts cover together, as the renderer does with everything else.

Slint 1.19.0 also panicked on a rounded `Clip` far out of view or taller than
32767 physical pixels, so Flectar Mail's CPU mode, the default, crashed on long
messages and threads. Slint 1.19.1 has that fix, and the patch this directory
carried for it is gone. Its regression test stays in
`src/tall_surface_tests.rs`.

`0005-faded-pictures-by-the-row.patch` is ours. It draws RGB pictures that fade
a row at a time as well, which the compiler turns into vector instructions, and
the pixels stay the same. Slint 1.20 blends such rows with SIMD instructions
([Slint #15034](https://github.com/slint-ui/slint/pull/15034) and
[#15424](https://github.com/slint-ui/slint/pull/15424)). Those need a newer
`fearless_simd` than Vello uses, so they aren't backported.

`0006-background-of-the-frame-drawn.patch` is ours. It reads the background once
the parts are created, for whole frames and line by line. Its test is
`tests/background_turning_clear.rs`.

`0007-clear-rendering-caches.patch` is ours. It adds `clear_rendering_caches`,
which frees both, storage included. The app calls it once its window has been
hidden for a while, and the first frame afterwards renders what it shows again.

`0040-copy-opaque-pictures-by-the-row.patch` is ours. The pixel type of the
window can copy a whole row, as it can already blend one. Without a copy of its
own it goes pixel by pixel as before. Flectar Mail's window has one, in patch
0040 of `patches/slint-winit`.

`0041-frames-in-either-of-two-buffers.patch` is ours. A window can draw one
frame over the last one and the next over the one before it, as Flectar Mail's
does on Wayland with the patched softbuffer. The renderer keeps track of the
changes across the two, where it drew the whole window for each switch and
missed the changes of a frame drawn over the last one.
`tests/window_buffers.rs` compares such frames with whole ones.

`0042-clip-lines-without-copying-them.patch` is Slint's own change
`05200d20c`, which comes with 1.20. A line cut by a rounded corner no longer
copies 832 bytes of its clips.

`0043-letters-by-the-row.patch` is ours. Letters, and icons in one color, are
drawn at their own size through a new method of the pixel type,
`blend_coverage_slice`, a row at a time. It has the shape of the methods that
Slint 1.20 has for pictures, where letters still go pixel by pixel. Without one
of its own a pixel type blends each pixel as before. Flectar Mail's window has
one in patch 0051 of `patches/slint-winit`, and `tests/letter_rows.rs` compares
it with pixels blended one by one.
A letter that is kept is looked up by a number for its font, size and style,
which a run of letters looks up once, and its own number. The key was 48 bytes
of fonts and styles for each letter, hashed again for each letter drawn.
Where a run of letters is cut and what of it is repainted is worked out once for
the run, and each letter goes straight into the window's buffer. Letters at a
rounded corner, rotated screens and buffers with their own way to draw pictures
take the way from before. The font of a run works out its height and the like only
when it's asked for them, which drawing doesn't do.

`0044-paint-only-backgrounds-that-show.patch` is ours. The renderer painted the
window's background, a pane's on it, a card's on that and a picture's on top,
each in full. It now holds back what is opaque and in one color, also between
the corners of a large card, and paints it once the frame ends, or only its
lines that something is drawn on. A later opaque fill or picture takes away what
it covers. Sixteen fills are held back at most, and the smallest is painted when
there are more. The pixels are the same, which the renderer's own tests check
with random pictures. A buffer that can draw by itself gets every fill at once,
as before.

`0045-keep-small-gradients-and-shadows.patch` is ours. A row of a gradient that
runs straight down has one color, which is now blended in one go where the pixels
have eight bits per color. A small rounded gradient, such as the circle behind a
person's initials, and a small shadow are kept finished, so that drawing them
again only blends them: a gradient as its colors, a shadow as its coverage in
sixteen bits, since its color changes while it fades. A shape that the edge of a
list cuts or that is fading isn't kept. They take 64 KB at most at scale 1 and
256 KB at scale 2, and `clear_shape_cache` frees them, which the app calls once
its windows have been left alone for three seconds. A gradient's empty rounded
rectangle isn't drawn over it any more. The pixels are the same, which the
renderer's own tests check with random shapes.

`0046-icons-in-one-color-as-coverage.patch` is ours. Of an SVG that is drawn in
one color only the alpha of each pixel is used, so `svg_cache` keeps one byte per
pixel of it instead of four. An icon in its own size that no corner cuts is drawn
the way a letter is. The pixels are the same, which the renderer's own tests
check with random pictures, stretched, turned and tiled ones among them.

`0047-take-over-what-the-last-frame-drew.patch` is ours. `render_after()` draws
into a buffer that holds an older picture than another one does. It works out
what this frame changes, copies the rest of what the buffer lacks from the other
one, and returns only what the frame changes, where `SwappedBuffers` draws what
the last frame did again and returns that too. After a click on a message that
was the whole message, for a frame in which only its row changes.
`tests/window_buffers.rs` compares random frames with whole ones, among two and
three buffers.

`0048-events-only-where-the-pointer-is.patch` is ours. It answers the question
of patch 0071 of the Slint core, whether the pointer is over anything in a part
of the window, from what the renderer knows since the last picture.

`0049-kept-letters-in-one-table.patch` is ours. The letters that are kept lay in
a list of the `clru` crate that doubles when it is full, 64 bytes for each place,
with a table of 9 bytes for each beside it. After a day of use that was 300 KB
for half as many letters. They now lie one after the other, 48 bytes each, in
room for an eighth more. When their pixels exceed the megabyte they may take, the
least recently used go until three quarters are left, instead of one for each new
letter. The crate is no longer a dependency of the renderer.

`0050-old-letters-go-at-rest.patch` is ours. `drop_old_glyphs()` frees kept
letters that the last picture doesn't show, the least recently used first, until
100 kB are left. The app calls it once its window rests. A letter of the last
picture stays in any case.

`Cargo.toml.orig` is kept unchanged for provenance. The standalone lockfile is
omitted, and the application lockfiles resolve the patched crate.

## Verification and removal

```sh
python3 scripts/verify-slint-renderer-software.py
```

The verifier downloads the checksum-pinned archive, checks its revision,
applies the patches, and compares every file with the vendored crate. It also
checks that the root, Android and OpenHarmony workspaces patch the crate and
that their lockfiles resolve it locally for Slint 1.19.1.

When a Slint release has all of these changes, remove the vendored crate, this
directory, the three manifest patches, the root workspace exclusion, the
`.gitignore` and `.gitattributes` entries, the verifier, its CI step, and its
paragraph in `THIRD_PARTY_NOTICES.md`. Then update the three lockfiles and
`packaging/flatpak/cargo-sources.json`, and keep the regression tests.
