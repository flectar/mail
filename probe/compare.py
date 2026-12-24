"""compare.py A B TOP BOTTOM: how many pixels differ between two pictures in
the rows from TOP to BOTTOM."""
import sys
from PIL import Image, ImageChops
a, b = (Image.open(p).convert("L") for p in sys.argv[1:3])
top, bottom = int(sys.argv[3]), int(sys.argv[4])
box = (0, top, min(a.width, b.width), min(bottom, a.height, b.height))
print(sum(p > 24 for p in ImageChops.difference(a.crop(box), b.crop(box)).getdata()))
