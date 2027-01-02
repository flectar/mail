#!/usr/bin/env python3
"""crop_to.py PICTURE 1080x2340   takes away what a picture has around a screen of that size."""
import sys
from PIL import Image

picture = Image.open(sys.argv[1])
short, long = sorted(map(int, sys.argv[2].split("x")))
wide, high = (long, short) if picture.width > picture.height else (short, long)
left, top = (picture.width - wide) // 2, (picture.height - high) // 2
if left > 0 or top > 0:
    picture.crop((left, top, left + wide, top + high)).save(sys.argv[1])
