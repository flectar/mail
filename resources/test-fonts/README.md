# Arabic shaping fixture

`NotoSansArabic-joining.ttf` is a test-only subset of [Noto Sans Arabic
Regular 2.009](https://github.com/notofonts/noto-fonts/blob/ffebf8c1ee449e544955a7e813c54f9b73848eac/hinted/ttf/NotoSansArabic/NotoSansArabic-Regular.ttf).
The original font is copyright 2015–2021 Google LLC. Its name and copyright
records are retained. The [SIL Open Font License 1.1](OFL-NotoSansArabic.txt)
covers this subset. The app does not ship it.

The [reader and composer tests](../../crates/renderer-probe/tests/arabic_fonts.rs)
use this face without relying on installed Arabic fonts. Keep the
OpenType layout tables so the subset preserves joining forms, lam–alef
and mark positioning. The tests also exercise the effect of a zero-width
non-joiner between two meem letters.

Reproduce the fixture from this directory with FontTools 4.59.1.

```sh
curl -fLO https://raw.githubusercontent.com/notofonts/noto-fonts/ffebf8c1ee449e544955a7e813c54f9b73848eac/hinted/ttf/NotoSansArabic/NotoSansArabic-Regular.ttf
echo 'ceea25b464a656dc3b26849bab9356740401af62aedf1bfa8b7f0d9b75925b1b  NotoSansArabic-Regular.ttf' | sha256sum --check
python3 -m fontTools.subset NotoSansArabic-Regular.ttf \
  --unicodes=U+0020,U+0627,U+0628,U+0633,U+0639,U+0643-0645,U+064A,U+064E-0652,U+0660-0669,U+200C-200D \
  --layout-features='*' --output-file=NotoSansArabic-joining.ttf
echo '861452f925161ff8d4ad489e22f1ee9966b7158bbe00e01daeae3f1fdf8fe659  NotoSansArabic-joining.ttf' | sha256sum --check
```

# Color emoji regression fixture

`NotoColorEmoji-digits.ttf` is a test-only subset of Google's Noto Color Emoji,
licensed under SIL OFL 1.1 (see `OFL-NotoEmoji.txt`). It is not bundled into the
application. The font's embedded copyright/name records are retained.

Source: https://github.com/googlefonts/noto-emoji/blob/f3ae03f5e9b3b8516fa151f7168159ca1a3e7515/fonts/NotoColorEmoji.ttf

Original SHA-256: `72a635cb3d2f3524c51620cdde406b217204e8a6a06c6a096ff8ed4b5fd6e27b`

Reproduce with FontTools (`pyftsubset`):

```sh
pyftsubset NotoColorEmoji.ttf \
  --unicodes=U+0023,U+002A,U+0030-0039,U+00A9,U+00AE,U+20E3,U+FE0E,U+FE0F,U+1F600 \
  --output-file=NotoColorEmoji-digits.ttf
```

This retains the bitmap digits, hash, asterisk, copyright/registered symbols,
keycap sequences, and grinning face. It reproduces issues #16/#23 without
depending on fonts installed on the machine: when an email names an unavailable
platform font, Parley can select
this emoji font for plain digits before reaching its Latin/Common fallback.
Both of the reader's renderers then paint these bitmap digits as emoji, with
emoji metrics and excessive spacing.
The tests verify that text uses the regular fallback while real emoji still
select the emoji family.

## The same font with vector colors

`NotoColorEmoji-COLRv1.ttf` is a test-only subset of the Noto Color Emoji that
has its colors in version 1 of the `COLR` table and no outlines or bitmaps of
its own for them, under the same license. It holds the grinning face, the heart,
and the woman and the laptop with the one emoji they join into. The heart is
changed to use palette entry 0xFFFF, the color of the text, for all it draws.

Source: https://github.com/googlefonts/noto-emoji/blob/3f09871afd5de7289104b2feb6192f5c196af32a/2D/fonts/Noto-COLRv1.ttf

Original SHA-256: `b8e25ea68db82f9e4d0aee921f4420be2be39887bd5c893a2ad98710531f9d0c`

Reproduce with FontTools 4.59.1:

```sh
python3 scripts/make-colrv1-test-font.py Noto-COLRv1.ttf
echo '61dfa9d2d4b9a2c499db8829f5aa452ef3b1860e5e9b8647e354694f6408fa11  NotoColorEmoji-COLRv1.ttf' | sha256sum --check
```

Some Linux systems have such a font as their only one for emoji. swash draws
nothing for it, so an emoji was invisible in a message being written (#1388).
The tests check that the composer draws it, and that the recipients and the
subject use the outline font the app brings.

# Bitmap strike regression fixtures

`BitmapStrikes-EBDT.ttf` and `BitmapStrikes-CBDT.ttf` are test-only fonts
derived from the bundled Google Sans Flex, licensed under SIL OFL 1.1 (see
`OFL-GoogleSansFlex.txt`). They are not bundled into the application. Each is
the default instance subset to E, F and space, renamed to `Flectar EBDT
Strikes Test` and `Flectar CBDT Strikes Test`, with one 16 ppem monochrome
bitmap strike added, like the strikes in Calibri and Cambria. F's bitmap is
byte-aligned (image format 1, as in Calibri) and E's bit-aligned (format 2).
The EBDT font keeps them in `EBLC`/`EBDT`, the CBDT font in `CBLC`/`CBDT`.

Source: `resources/fonts/google-sans-flex`, SHA-256
`8e035ecf0ebae98ad4d8bf12827714e5d9be9ae3b01eca4c270ccc5ea9cd9651`

Reproduce with FontTools:

```sh
python3 scripts/make-bitmap-strike-test-fonts.py
```

Vello's GPU renderer dropped such glyphs or drew them white instead of drawing
their outlines (issue #342). The tests check that both renderers draw F and E
from their outlines.

## Composer fallback

`ComposerFallback.ttc` is built by the same script from the same Google Sans
Flex subset under SIL OFL 1.1. Its three faces model a fixed-width reply on
macOS. The first is monospaced with outlines and embedded strikes. The two
fallbacks map 漢 and 〇 to the E and F glyphs so the test needs no installed
CJK fonts. One has outlines. The other is monospaced and has only Apple
bitmap tables (`bhed`, `bloc`, `bdat`), like GB18030 Bitmap. The composer
must skip that face while keeping the other two in the same collection.

# Korean letters for the layout test

`NotoSansKR-app.otf` is a test-only subset of [Noto Sans KR Regular
2.004](https://github.com/notofonts/noto-cjk/tree/Sans2.004/Sans/SubsetOTF/KR),
licensed under SIL OFL 1.1 (see `OFL-NotoSansKR.txt`). The app does not ship it.
It has the letters of the app's own Korean texts, so that
[`tests/text_fit.rs`](../../tests/text_fit.rs) measures those the same on every
machine. A letter that a later translation adds is measured with a font of the
machine until the subset is made again.

Reproduce it from the repository's folder with FontTools 4.59.1.

```sh
curl -fLO https://raw.githubusercontent.com/notofonts/noto-cjk/Sans2.004/Sans/SubsetOTF/KR/NotoSansKR-Regular.otf
echo '69975a0ac8472717870aefeab0a4d52739308d90856b9955313b2ad5e0148d68  NotoSansKR-Regular.otf' | sha256sum --check
grep -oP '[\x{AC00}-\x{D7A3}\x{3131}-\x{318E}]' lang/ko/LC_MESSAGES/flectar-mail.po | LC_ALL=C sort -u > letters.txt
python3 -m fontTools.subset NotoSansKR-Regular.otf --text-file=letters.txt \
  --unicodes=U+0020 --output-file=resources/test-fonts/NotoSansKR-app.otf
```

# Hinting regression fixture

`Hinting.ttf` is a test-only font made from scratch by
`scripts/make-hinting-test-font.py`, under the repository's license. Its hyphen
is a stroke with a program like those of Windows' fonts, which makes it two
pixels thick unless edges are smoothed from top to bottom. Its `gasp` table asks
for that smoothing above 19 pixels, and for no grid fitting up to 9. Its bar
opts out of backward compatibility, as SimSun does, and moves sideways by half a
pixel (issue #2172).
