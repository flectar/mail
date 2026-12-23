#!/usr/bin/env python3
"""Build the interface font in resources/fonts/google-sans-flex.

The upstream font varies along six axes. The interface uses three of them:
weight, slant for italics, and width for the badge's digits. This keeps the
others at their defaults, so letters look as they did, and leaves out the data
for the rest, most of what laying out and drawing text would go through. A
message drawn in this font can no longer set those others either.

Generated with FontTools 4.69.1. Run with the upstream font from
https://fonts.google.com/specimen/Google+Sans+Flex:

    python3 scripts/make-interface-font.py UPSTREAM.ttf
"""

from hashlib import sha256
from pathlib import Path
import sys

from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont

FONTS = Path(__file__).resolve().parent.parent / "resources/fonts/google-sans-flex"
OUT = FONTS / "GoogleSansFlex-VariableFont_slnt,wdth,wght.ttf"
UPSTREAM_SHA256 = "c6d53424121196b81de816b8daccf200e285dd506df43766db3d7e8cdf06ee30"


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    upstream = Path(sys.argv[1])
    if sha256(upstream.read_bytes()).hexdigest() != UPSTREAM_SHA256:
        sys.exit(f"{upstream} isn't the upstream font named in {FONTS / 'README.md'}")
    font = TTFont(upstream, recalcTimestamp=False)
    unused = {"GRAD": None, "ROND": None, "opsz": None}
    instantiateVariableFont(font, unused).save(OUT)
    print(sha256(OUT.read_bytes()).hexdigest(), OUT.name)


if __name__ == "__main__":
    main()
