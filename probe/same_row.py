#!/usr/bin/env python3
"""same_row.py PICTURE PICTURE Y DENSITY   whether two pictures show the same words in the row at Y.
The cursor blinks, so a difference as narrow as that doesn't count."""
import sys
from PIL import Image, ImageChops

dp = int(sys.argv[4]) / 160
y, high = int(sys.argv[3]), round(11 * dp)
one, other = (Image.open(name).convert("L") for name in sys.argv[1:3])
box = (0, y - high, one.width, y + high)
one, other = one.crop(box), other.crop(box)
ink = [sum(picture.histogram()[:110]) for picture in (one, other)]
where = ImageChops.difference(one, other).point(lambda value: 255 if value > 60 else 0).getbbox()
wide = where[2] - where[0] if where else 0
print(f"     the rows differ over {wide / dp:.0f} dp, with {ink[0]} and {ink[1]} dark pixels")
# A row without words would always be the same.
sys.exit(wide > 4 * dp or ink[0] < 20 * dp * dp)
