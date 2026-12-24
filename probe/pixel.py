#!/usr/bin/env python3
"""pixel.py <png> <x> <y>: the color of a place, as #rrggbb."""
import sys
from PIL import Image

print("#%02x%02x%02x" % Image.open(sys.argv[1]).convert("RGB").getpixel((int(sys.argv[2]), int(sys.argv[3]))))
