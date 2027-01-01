"""photos.py OUT : four made-up photos of 6 to 9 million pixels, about 3 MB each, as a phone's camera would give them. Always the same ones. Needs Pillow."""
import random, sys
from pathlib import Path
from PIL import Image, ImageChops, ImageDraw, ImageFilter
out = Path(sys.argv[1]); out.mkdir(parents=True, exist_ok=True)
for n, (w, h) in enumerate(((3000, 2000), (4000, 2250), (3456, 2304), (3264, 2448))):
    r = random.Random(100 + n); a = Image.new("RGB", (24, 16)); a.putdata([tuple(r.randrange(30, 226) for _ in range(3)) for _ in range(24 * 16)]); a = a.resize((w, h), Image.BICUBIC); d = ImageDraw.Draw(a)
    for _ in range(260): x, y, s = r.randrange(w), r.randrange(h), r.randrange(20, 300); d.ellipse((x, y, x + s, y + s * r.uniform(.4, 1.6)), fill=tuple(r.randrange(256) for _ in range(3)))
    t = Image.new("L", (512, 512)); t.putdata([min(255, max(0, int(r.gauss(128, 30)))) for _ in range(512 * 512)]); g = Image.new("L", (w, h)); [g.paste(t, (x, y)) for x in range(0, w, 512) for y in range(0, h, 512)]
    a = ImageChops.add(a, Image.merge("RGB", (g,) * 3).filter(ImageFilter.GaussianBlur(.6)), 1, -128)
    lo, hi = 40, 97
    while lo < hi:  # the quality that comes closest to 3 MB
        q = (lo + hi + 1) // 2; a.save(out / f"{n}.jpg", quality=q)
        if (out / f"{n}.jpg").stat().st_size > 3_100_000: hi = q - 1
        else: lo = q
    a.save(out / f"{n}.jpg", quality=lo); print(n, w, h, "quality", lo, (out / f"{n}.jpg").stat().st_size)
