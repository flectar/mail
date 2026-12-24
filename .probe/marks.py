#!/usr/bin/env python3
"""Pictures for the entry's icon that tell which file Windows chose.

Usage: python marks.py ASSETS_DIR all|sizes|scales
The left half's color names the form (gray none, dark green unplated, pink
lightunplated, dark blue a scale), the right half's the size."""
import sys
from pathlib import Path

from PIL import Image

SIZES = {16: (220, 0, 0), 20: (255, 140, 0), 24: (250, 220, 0), 32: (0, 200, 0), 40: (0, 200, 200), 48: (0, 90, 255), 64: (140, 0, 220), 256: (255, 0, 200)}
FORMS = {"": (120, 120, 120), "_altform-unplated": (0, 90, 0), "_altform-lightunplated": (255, 130, 190)}
SCALES = {100: (220, 0, 0), 125: (255, 140, 0), 150: (250, 220, 0), 200: (0, 200, 0), 400: (0, 90, 255)}

folder, kind = Path(sys.argv[1]), sys.argv[2]
for old in folder.glob("NewEmail.*"):
    old.unlink()


def mark(name, size, left, right):
    picture = Image.new("RGBA", (size, size), (*right, 255))
    picture.paste((*left, 255), (0, 0, size // 2, size))
    picture.save(folder / name)


if kind in ("all", "sizes"):
    for size, color in SIZES.items():
        for form, left in FORMS.items():
            if form and kind == "sizes":
                continue
            mark(f"NewEmail.targetsize-{size}{form}.png", size, left, color)
if kind in ("all", "scales"):
    for scale, color in SCALES.items():
        mark(f"NewEmail.scale-{scale}.png", 16 * scale // 100, (0, 0, 110), color)
print(sorted(p.name for p in folder.glob("NewEmail.*")))
