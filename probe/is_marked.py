#!/usr/bin/env python3
"""is_marked.py PICTURE DENSITY X Y   whether the text around a place is marked: a third of a box of 24 by 14 dp has
the color of a selection. Prints how much of it."""
import os
import sys
from PIL import Image

image = Image.open(sys.argv[1]).convert("RGB")
dp, x, y = float(sys.argv[2]) / 160, int(sys.argv[3]), int(sys.argv[4])
box = image.crop((int(x - 12 * dp), int(y - 7 * dp), int(x + 12 * dp), int(y + 7 * dp)))
near = lambda pixel, color: all(abs(a - b) <= 14 for a, b in zip(pixel, color))
if os.environ.get("HANDLES") == "material":
    marked = lambda p: near(p, (179, 186, 211)) or near(p, (164, 171, 195))
else:
    marked = lambda p: p[2] - p[0] > 60
pixels = [box.getpixel((i, j)) for i in range(box.width) for j in range(box.height)]
share = sum(map(marked, pixels)) / len(pixels)
print(f"{share:.2f}")
sys.exit(0 if share > 1 / 3 else 1)
