# cosmic-text patches

The composer uses the [published 0.19.0 library](https://docs.rs/crate/cosmic-text/0.19.0/source/),
revision `c24886c2471e5606587c46090cd25dbbf209186b`. [upstream.json](upstream.json)
pins the archive checksum. The source subset contains `src`, the manifests,
the upstream revision, README and both license texts. Patch 0001 omits the
test and benchmark targets that rely on the upstream fixtures and fonts,
along with their development dependencies.

## Reproducing the limitation

Put two copies of `Ada (موعد) 12:30` on separate lines in one `Buffer`
with `Shaping::Advanced` and `Align::Left`. Set the second line's alignment
to `Right` and lay it out again. The [standalone regression test](../../crates/renderer-probe/tests/compose_direction.rs)
records what happens on 0.19.0. Both lines still have `rtl == false` and
the same glyph indices and levels, even though their x positions differ.
With explicit opposite paragraph levels and both lines left-aligned,
the first word on the left should be `Ada` on the first line and `12:30`
on the second. The text, byte offsets and styles must stay identical.

## Per-paragraph direction

Patch 0002 adds `BufferLine::set_direction`. It supplies the paragraph
level to `BidiInfo` before shaping, as allowed by
[UAX #9 HL1](https://www.unicode.org/reports/tr9/#HL1). Auto retains the
upstream behavior. A change drops that line's shaping and layout caches.
Splitting inherits the choice and recycling a line resets it. Empty
paragraphs keep an explicit level. No direction marks enter the text.

The upstream [buffer-wide override](https://github.com/pop-os/cosmic-text/pull/514)
has the same three choices for the entire buffer. Drop the local patch once
upstream supports independent paragraph levels with the existing editor
and cache. Keep the [editor tests](../../src/compose_editor/paragraphs.rs)
as a check on the replacement. The list and heading work in
[#1104](https://github.com/flectar/mail/pull/1104) can use the same paragraph
map. Enter keeps its existing behavior.

## Pointer hits and selection in ligatures

Patch 0003 makes `Buffer::hit` and `LayoutRun::highlight` use the same
grapheme positions as the caret. In a lam-alef ligature (`لا`) the first
letter occupies the right side, even in a left-to-right paragraph. All
three operations divide the advance equally among the graphemes, an
approximation when the font draws them at different widths. Clicking
outside an aligned line chooses the closest visible glyph edge.

Drop this patch when the upstream hit and highlight methods agree with
caret placement in the lam-alef, mixed-direction and aligned-line tests
in [paragraphs.rs](../../src/compose_editor/paragraphs.rs).

## Inline direction in pasted text

Patch 0004 gives a span an optional isolate direction. In the RTL paragraph
`موعد <span dir="ltr">12:30 UTC</span>` the time must read `12:30 UTC` even
when `UTC` is bold. Adjacent runs with the same isolate direction share one
isolate. The temporary input to the bidi algorithm uses the
[CSS mapping for inline isolates](https://www.w3.org/TR/css-writing-modes-3/#unicode-bidi)
under [UAX #9 HL3](https://www.unicode.org/reports/tr9/#HL3). The shaper
maps the resulting levels back to the original UTF-8 bytes before laying
out glyphs. The levels of the controls themselves stay with the spans they
separate, so an isolate keeps its place beside text without a space between
them. Paragraphs without isolates follow the existing path.

Drop this patch when upstream supports inline isolates with the same glyph
order, caret positions and hit targets in the [composer tests](../../src/compose_editor/paragraphs.rs).

## Styles inside a word

Patch 0005 backports two upstream fixes. A bold start no longer makes the
rest of an ASCII word bold ([ae81b6e](https://github.com/pop-os/cosmic-text/commit/ae81b6e56159c98c9f6f9927fb8078d6eb4081ec)),
and an underline no longer runs on to the next underlined word
([da8115a](https://github.com/pop-os/cosmic-text/commit/da8115af7aad88d64aba14aed1aa83e627acdde6)).
Drop it with the first release that has them.

Patch 0006 puts the parts of a right-to-left word in order when its style
changes in the middle, as in **שלום**, with a bold name before the comma.
The shaper returns each part from left to right, so a later part goes on
the left of the ones before it. Upstream has this as
[#564](https://github.com/pop-os/cosmic-text/issues/564). Drop the patch
when `a_change_of_style_inside_a_word_changes_only_its_own_letters` passes
without it.

## Bold in fonts without a bold face

The shaper takes the font chosen for a text only when it has the exact
weight, as a face or on its weight axis. Bold text in a font with nothing
but a regular face went to the next font that has a bold one, so the word
changed its typeface. The fallback lists left such fonts out as well, so
bold Chinese went to another font than the regular text beside it. Patch
0010 takes the closest face of the chosen font and of each listed one
instead, and marks its letters `FAKE_BOLD` when the text is more than 200
heavier than the face. They take as much room as before. Which face is the
closest follows the [rules of CSS](https://www.w3.org/TR/css-fonts-4/#font-style-matching),
as in the reader, by the font database's own search. Regular text in a listed
font with a light and a medium face takes the medium one.

The patch leaves it to the composer to thicken them, which
[glyph_images.rs](../../src/compose_editor/glyph_images.rs) does with the
reader's renderer. swash can thicken an outline too, but it moves the letter
to the right and up, and some letters of SimSun, such as its v, get thinner.

Upstream has no synthetic bold yet
([#5](https://github.com/pop-os/cosmic-text/issues/5)). Drop the patch when
it keeps the chosen font, marks such letters, and the tests in
[glyph_images.rs](../../src/compose_editor/glyph_images.rs) and
[installed_fonts.rs](../../src/installed_fonts.rs) pass without it.

## Verification

`python3 scripts/verify-cosmic-text.py` checks the published archive,
applies the patches, compares the library byte for byte and checks all
three workspaces. The `compose_direction` integration test in
`flectar-renderer-probe` exercises the production adapter without a window.
When retiring this copy, remove the workspace patches and exclusion,
the verifier and CI step, vendoring attributes, notices and this directory.
Refresh all three lockfiles and the Flatpak sources.
