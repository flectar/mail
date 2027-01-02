#!/usr/bin/env python3
"""find_handle.py PICTURE DENSITY   prints the middle of each round handle that hangs from the cursor or from an end of a
selection, as "x y", from the top down. Ends with 1 where there is none. With a third argument it lists every blue shape."""
import os
import sys
from PIL import Image, ImageChops, ImageFilter

image = Image.open(sys.argv[1]).convert("RGB")
dp = float(sys.argv[2]) / 160
# A quarter of the pixels is enough for a shape of some 20 dp.
step = 2
image = image.resize((image.width // step, image.height // step), Image.BOX)
width, height = image.size
red, green, blue = image.split()
over = lambda channel, least: channel.point(lambda value: 255 if value > least else 0)
# The Material look's own blue is grayer. HANDLES=material asks for that.
def near(color, by):
    masks = [channel.point(lambda value, wanted=wanted: 255 if abs(value - wanted) <= by else 0) for channel, wanted in zip((red, green, blue), color)]
    return ImageChops.darker(masks[0], ImageChops.darker(masks[1], masks[2]))


MATERIAL = [(73, 93, 146), (42, 65, 116)]
material = os.environ.get("HANDLES") == "material"
# The app's own blue, which the handles have too.
mask = ImageChops.lighter(*(near(color, 14) for color in MATERIAL)) if material else ImageChops.darker(over(blue, 170), ImageChops.darker(over(ImageChops.subtract(blue, red), 120), over(ImageChops.subtract(blue, green), 60)))
# A handle can touch the blue line around its field. What is thinner than 9 dp goes.
size = int(9 * dp / step) // 2 * 2 + 1
mask = mask.filter(ImageFilter.MinFilter(size)).filter(ImageFilter.MaxFilter(size))
blue = mask.load()
seen = set()
found = []
for y in range(height):
    for x in range(width):
        if not blue[x, y] or (x, y) in seen:
            continue
        stack, shape = [(x, y)], []
        seen.add((x, y))
        while stack:
            at = stack.pop()
            shape.append(at)
            for by in ((1, 0), (-1, 0), (0, 1), (0, -1)):
                to = (at[0] + by[0], at[1] + by[1])
                if 0 <= to[0] < width and 0 <= to[1] < height and blue[to] and to not in seen:
                    seen.add(to)
                    stack.append(to)
        left, right = min(p[0] for p in shape), max(p[0] for p in shape) + 1
        top, bottom = min(p[1] for p in shape), max(p[1] for p in shape) + 1
        wide, high = (right - left) * step / dp, (bottom - top) * step / dp
        full = len(shape) / ((right - left) * (bottom - top))
        if len(sys.argv) > 3:
            print(f"{wide:.0f} x {high:.0f} dp, {full:.2f} full, at {(left + right) // 2 * step} {(top + bottom) // 2 * step}", file=sys.stderr)
        # A button is wider, and the marks of a day and of an account are larger or full squares.
        if 14 <= wide <= 27 and 14 <= high <= 27 and full <= 0.97:
            found.append(((left + right) // 2 * step, (top + bottom) // 2 * step))
for at in found:
    print(*at)
sys.exit(not found)
