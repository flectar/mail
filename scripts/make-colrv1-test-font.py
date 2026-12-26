#!/usr/bin/env python3
"""Cut the COLRv1 test font in resources/test-fonts out of Noto Color Emoji.

Needs FontTools 4.59.1 and the font's file, see resources/test-fonts/README.md:

    python3 scripts/make-colrv1-test-font.py Noto-COLRv1.ttf
"""

import hashlib
import pathlib
import sys

from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.ttLib.tables import otTables

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "resources/test-fonts/NotoColorEmoji-COLRv1.ttf"
SOURCE_SHA256 = "b8e25ea68db82f9e4d0aee921f4420be2be39887bd5c893a2ad98710531f9d0c"
# A face, a heart, and a woman and a laptop, which also join into one emoji.
CHARACTERS = [0x20, 0x1F600, 0x2764, 0x1F469, 0x1F4BB, 0x200D, 0xFE0F]
# The palette entry that stands for the color of the text (OpenType, COLR).
TEXT_COLOR = 0xFFFF


def color_as_text(paint, colr):
    """Give everything `paint` draws the color of the text."""

    def visit(paint):
        if paint.Format in (otTables.PaintFormat.PaintSolid, otTables.PaintFormat.PaintVarSolid):
            paint.PaletteIndex = TEXT_COLOR
        for stop in getattr(getattr(paint, "ColorLine", None), "ColorStop", []):
            stop.PaletteIndex = TEXT_COLOR

    paint.traverse(colr, visit)


def main():
    source = pathlib.Path(sys.argv[1])
    if hashlib.sha256(source.read_bytes()).hexdigest() != SOURCE_SHA256:
        sys.exit("this isn't the version of the font that README.md names")
    font = TTFont(source, recalcTimestamp=False)
    options = subset.Options(layout_features=["*"], notdef_outline=True)
    subsetter = subset.Subsetter(options)
    subsetter.populate(unicodes=CHARACTERS)
    subsetter.subset(font)
    colr = font["COLR"].table
    heart = font.getBestCmap()[0x2764]
    for record in colr.BaseGlyphList.BaseGlyphPaintRecord:
        if record.BaseGlyph == heart:
            color_as_text(record.Paint, colr)
    font.save(OUT)
    print(hashlib.sha256(OUT.read_bytes()).hexdigest(), OUT.name)


if __name__ == "__main__":
    main()
