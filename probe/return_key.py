#!/usr/bin/env python3
"""return_key.py PICTURE   prints the middle of the emulator's keyboard's Return key, which is round and green."""
import sys
from PIL import Image

image = Image.open(sys.argv[1]).convert("RGB")
width, height = image.size
left, top = width * 3 // 4, height // 2
part = image.crop((left, top, width, height))
at = [
    (i % part.width, i // part.width)
    for i, color in enumerate(part.getdata())
    if all(abs(have - want) < 25 for have, want in zip(color, (77, 182, 172)))
]
if len(at) < 200:
    sys.exit("no such key")
xs, ys = sorted(x for x, _ in at), sorted(y for _, y in at)
print(left + xs[len(xs) // 2], top + ys[len(ys) // 2])
