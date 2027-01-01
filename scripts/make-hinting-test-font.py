#!/usr/bin/env python3
"""Build resources/test-fonts/Hinting.ttf, a font that is hinted like those of Windows.

Its hyphen is a horizontal stroke, 60 of 1000 units thick. The glyph's program
asks whether edges are smoothed from top to bottom. If they aren't, it makes the
stroke two pixels thick, as Calibri does from 20 pixels up. The `gasp` table asks
for that smoothing above 19 pixels, and for no grid fitting up to 9, as Segoe
UI's does at similar sizes.

Its bar is an upright stroke that opts out of the older ClearType's rules, as
the letters of SimSun do. Its program rounds the stroke's place and then moves
it half a pixel to the right.

Generated with FontTools 4.69.1. Run from the repository root:

    python3 scripts/make-hinting-test-font.py
"""

from pathlib import Path

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import newTable
from fontTools.ttLib.tables.ttProgram import Program

OUT = Path(__file__).resolve().parent.parent / "resources/test-fonts/Hinting.ttf"

STROKE = """
SVTCA[0]
PUSHB[] 0
MDAP[1]
PUSHW[] 2048
GETINFO[]
NOT[]
IF[]
PUSHB[] 128
SMD[]
EIF[]
PUSHB[] 1
MDRP[01000]
PUSHB[] 2
MDRP[01000]
PUSHB[] 3
MDAP[1]
IUP[0]
"""

BAR = """
PUSHB[] 4 3
INSTCTRL[]
SVTCA[1]
PUSHB[] 0
MDAP[1]
PUSHB[] 1
ALIGNRP[]
PUSHB[] 2
MDRP[00000]
PUSHB[] 3
MDRP[00000]
PUSHB[] 0 1 2 3 32 4
SLOOP[]
SHPIX[]
"""


def box(x0, y0, x1, y1, program=None):
    pen = TTGlyphPen(None)
    pen.moveTo((x0, y0))
    pen.lineTo((x0, y1))
    pen.lineTo((x1, y1))
    pen.lineTo((x1, y0))
    pen.closePath()
    glyph = pen.glyph()
    if program:
        glyph.program = Program()
        glyph.program.fromAssembly(program.split("\n")[1:-1])
    return glyph


def main():
    font = FontBuilder(1000)
    font.setupGlyphOrder([".notdef", "hyphen", "bar"])
    font.setupCharacterMap({0x2D: "hyphen", 0x7C: "bar"})
    glyphs = {
        ".notdef": box(100, 0, 500, 700),
        "hyphen": box(100, 0, 500, 60, STROKE),
        "bar": box(115, 0, 175, 700, BAR),
    }
    font.setupGlyf(glyphs)
    font.setupHorizontalMetrics({name: (600, glyphs[name].xMin) for name in glyphs})
    font.setupHorizontalHeader(ascent=800, descent=-200)
    font.setupNameTable({"familyName": "Flectar Hinting Test", "styleName": "Regular"})
    font.setupOS2(sTypoAscender=800, sTypoDescender=-200, usWinAscent=800, usWinDescent=200)
    font.setupPost()
    tables = font.font
    tables["prep"] = newTable("prep")
    tables["prep"].program = Program()
    tables["prep"].program.fromAssembly(["PUSHW[] 511", "SCANCTRL[]"])
    tables["gasp"] = newTable("gasp")
    tables["gasp"].version = 1
    tables["gasp"].gaspRange = {9: 10, 19: 7, 65535: 15}
    limits = tables["maxp"]
    limits.maxStackElements = 16
    limits.maxSizeOfInstructions = 64
    limits.maxZones = 2
    tables["head"].created = tables["head"].modified = 0
    tables.recalcTimestamp = False
    tables.save(OUT)


if __name__ == "__main__":
    main()
