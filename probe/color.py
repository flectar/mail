#!/usr/bin/env python3
"""color.py <png> <#aarrggbb or #rrggbb>: how much of a picture has a color,
and the middle of its largest run, as `count x y`."""
import sys
from PIL import Image

picture = Image.open(sys.argv[1]).convert("RGB")
wanted = sys.argv[2].lstrip("#")[-6:]
wanted = tuple(int(wanted[i : i + 2], 16) for i in (0, 2, 4))
width, height = picture.size
pixels = picture.load()
count = 0
rows = {}
for y in range(0, height, 2):
    run = best = start = at = 0
    for x in range(0, width, 2):
        near = all(abs(a - b) <= 2 for a, b in zip(pixels[x, y], wanted))
        if near:
            count += 4
            if run == 0:
                start = x
            run += 1
            if run > best:
                best, at = run, start
        else:
            run = 0
    if best:
        rows[y] = (best, at)
if not rows:
    print(0, 0, 0)
    sys.exit()
widest = max(best for best, _ in rows.values())
tall = [y for y, (best, _) in rows.items() if best > widest * 0.9]
y = tall[len(tall) // 2]
best, at = rows[y]
print(count, at + best, y)
