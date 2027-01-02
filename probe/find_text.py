#!/usr/bin/env python3
"""find_text.py PICTURE TEXT [NTH]   prints the middle of where a picture shows a text, as "x y".
Without a match it lists the lines it read, and ends with 1. NTH counts from 1, or from the end with -1.
A TEXT that begins with * may be a part of a word."""
import csv, io, re, subprocess, sys, tempfile
from PIL import Image, ImageChops, ImageFilter

picture, wanted = sys.argv[1], sys.argv[2]
nth = int(sys.argv[3]) if len(sys.argv) > 3 else 1
image = Image.open(picture).convert("L")
# Text of 12 to 20 dp at 3 pixels per dp is larger than the reader likes.
scale = 2 if min(image.size) > 800 else 1
whole = image
image = image.resize((image.width // scale, image.height // scale), Image.LANCZOS)


def plain(text):
    # The reader takes some letters for one another, and splits words or runs them together.
    # A line at the end of a word is the cursor.
    return re.sub(r"[^\w|]+", "", text.replace("…", "")).strip("|").lower().translate(str.maketrans("1i|0", "lllo"))


def read(picture):
    with tempfile.NamedTemporaryFile(suffix=".png") as file:
        picture.save(file.name)
        out = subprocess.run(["tesseract", file.name, "stdout", "--psm", "11", "tsv"], capture_output=True, text=True).stdout
    rows = {}
    for word in csv.DictReader(io.StringIO(out), delimiter="\t", quoting=csv.QUOTE_NONE):
        if word["level"] == "5" and word["text"].strip():
            rows.setdefault((word["block_num"], word["par_num"], word["line_num"]), []).append(word)
    return rows.values()


target = plain(wanted)
fits = (lambda text: target in text) if wanted.startswith("*") else (lambda text: text == target)
seen = []
# The white text of a colored button is read alone, as black on white: what is light where
# the ground around it is dark.
ground = image.filter(ImageFilter.BoxBlur(24)).point(lambda value: 0 if value < 190 else 255)
on_color = ImageChops.lighter(image.point(lambda value: 0 if value > 190 else 255), ground)
# The smallest letters show only in the picture as it is.
for picture, scale in ((image, scale), (on_color, scale), *(((whole, 1),) if scale > 1 else ())):
    found = []
    for words in read(picture):
        texts = [plain(word["text"]) for word in words]
        seen.append(" ".join(word["text"] for word in words))
        for i in range(len(texts)):
            end = next((j for j in range(i + 1, len(texts) + 1) if fits("".join(texts[i:j]))), None)
            if texts[i] and end:
                part = words[i:end]
                left, top = (min(int(word[side]) for word in part) for side in ("left", "top"))
                right = max(int(word["left"]) + int(word["width"]) for word in part)
                bottom = max(int(word["top"]) + int(word["height"]) for word in part)
                found.append(((top + bottom) // 2 * scale, (left + right) // 2 * scale))
    found.sort()
    try:
        y, x = found[nth - 1 if nth > 0 else nth]
        print(x, y)
        sys.exit(0)
    except IndexError:
        pass
print("no", repr(wanted), "in", seen, file=sys.stderr)
sys.exit(1)
