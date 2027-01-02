#!/usr/bin/env python3
"""find_ends.py PICTURE DENSITY   whether a selection has a handle at each of its ends. A handle is round with one corner,
its tip: the start's points up to the right and the end's up to the left. Above the tip the marked text begins or ends.
Prints each handle with its tip and what is marked beside it, and ends with 1 unless both hang right."""
import os
import sys
from PIL import Image, ImageChops, ImageFilter

image = Image.open(sys.argv[1]).convert("RGB")
dp = float(sys.argv[2]) / 160
width, height = image.size
red, green, blue = image.split()
over = lambda channel, least: channel.point(lambda value: 255 if value > least else 0)
# The Material look's own blue is grayer. HANDLES=material asks for that.
def near(color, by):
    masks = [channel.point(lambda value, wanted=wanted: 255 if abs(value - wanted) <= by else 0) for channel, wanted in zip((red, green, blue), color)]
    return ImageChops.darker(masks[0], ImageChops.darker(masks[1], masks[2]))


MATERIAL = [(73, 93, 146), (42, 65, 116)]
material = os.environ.get("HANDLES") == "material"
solid = ImageChops.lighter(*(near(color, 14) for color in MATERIAL)) if material else ImageChops.darker(over(blue, 170), ImageChops.darker(over(ImageChops.subtract(blue, red), 120), over(ImageChops.subtract(blue, green), 60)))
marked = (ImageChops.lighter(near((179, 186, 211), 14), near((164, 171, 195), 14)) if material else over(ImageChops.subtract(blue, red), 60)).load()
step = 2
size = int(9 * dp / step) // 2 * 2 + 1
small = solid.resize((width // step, height // step), Image.BOX).point(lambda value: 255 if value > 127 else 0)
small = small.filter(ImageFilter.MinFilter(size)).filter(ImageFilter.MaxFilter(size))
mask = small.load()
seen, boxes = set(), []
for y in range(small.height):
    for x in range(small.width):
        if not mask[x, y] or (x, y) in seen:
            continue
        stack, shape = [(x, y)], []
        seen.add((x, y))
        while stack:
            at = stack.pop()
            shape.append(at)
            for by in ((1, 0), (-1, 0), (0, 1), (0, -1)):
                to = (at[0] + by[0], at[1] + by[1])
                if 0 <= to[0] < small.width and 0 <= to[1] < small.height and mask[to] and to not in seen:
                    seen.add(to)
                    stack.append(to)
        left, right = min(p[0] for p in shape), max(p[0] for p in shape) + 1
        top, bottom = min(p[1] for p in shape), max(p[1] for p in shape) + 1
        wide, high = (right - left) * step / dp, (bottom - top) * step / dp
        if 14 <= wide <= 27 and 14 <= high <= 27 and len(shape) / ((right - left) * (bottom - top)) <= 0.97:
            boxes.append((left * step, top * step, right * step, bottom * step))


def share(x, y):
    """How much of a strip 2 dp wide and 10 dp high, up from 2 dp above the tip, is marked."""
    spots = [(int(x + i), int(y - j)) for i in range(round(-dp), round(dp) + 1) for j in range(round(2 * dp), round(12 * dp))]
    spots = [p for p in spots if 0 <= p[0] < width and 0 <= p[1] < height]
    return sum(marked[p] > 0 for p in spots) / max(1, len(spots))


ends = {}
for left, top, right, bottom in boxes:
    near = round(1.5 * dp)
    corners = {"start": solid.getpixel((right - near, top + near)), "end": solid.getpixel((left + near, top + near))}
    # The screen's edge cuts one that hangs out over it, which has no corner there.
    if right >= width - step:
        corners["start"] = 0
    if left <= step:
        corners["end"] = 0
    kind = next((k for k, v in corners.items() if v and not corners["end" if k == "start" else "start"]), "cursor")
    x = {"start": right, "end": left}.get(kind, (left + right) // 2)
    inside, outside = (3, -3) if kind == "start" else (-3, 3)
    within, beyond = share(x + inside * dp, top), share(x + outside * dp, top)
    good = kind != "cursor" and within > 0.25 and beyond < 0.15
    print(f"{kind} at {x} {top}, marked {within:.2f} within and {beyond:.2f} beyond{'' if good else ', NOT there'}")
    ends.setdefault(kind, []).append(good)
sys.exit(not (ends.get("start") == [True] and ends.get("end") == [True]))
