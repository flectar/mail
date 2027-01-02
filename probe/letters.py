#!/usr/bin/env python3
"""letters.py PICTURE DENSITY Y COUNT   where the middle of each of COUNT letters is that are all as wide as each other,
in the line above the one at Y. The line begins with the first and ends with the last. Prints "X Y" for each."""
import sys
from PIL import Image

image = Image.open(sys.argv[1]).convert("L")
dp, y, count = float(sys.argv[2]) / 160, int(sys.argv[3]), int(sys.argv[4])
edge = round(8 * dp)

def ink(row):
    line = image.crop((edge, row, image.width - edge, row + 1)).point(lambda value: 255 if value < 110 else 0)
    box = line.getbbox()
    return box and (box[0] + edge, box[2] + edge)

while ink(y): y -= 1       # the upper half of the line at Y
while not ink(y): y -= 1   # what is between the two
bottom = y
ends = []
while ink(y):
    ends.append(ink(y))
    y -= 1
left, right = min(start for start, _ in ends), max(end for _, end in ends)
wide = (right - left) / count
print(f"     {count} letters from {left} to {right}, {wide / dp:.1f} dp each, from {y + 1} down to {bottom}", file=sys.stderr)
for n in range(count):
    print(round(left + (n + 0.5) * wide), (y + 1 + bottom) // 2)
