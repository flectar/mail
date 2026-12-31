"""How clear each pixel of a window is and what color it has, for photograph.py's
modules. Nothing is guessed or drawn.

`between` takes two photographs of the same moment: one with a plain black window
right behind the app's, and one with a plain white one. What covers the ground whole
is the same on both. Where the ground shows through, as in a shadow or at a round
corner, the two differ by just as much as it does, and the color that lies on it
follows.

`without_ground` is for a system that tells how clear its windows are.
"""
from PIL import Image, ImageChops, ImageMath


def between(black, white):
    """The window as an RGBA image, from its photographs on black and on white."""
    ground = black.getpixel((0, 0)), white.getpixel((0, 0))
    if ground != ((0, 0, 0), (255, 255, 255)):
        raise SystemExit(f"the ground behind the window is {ground}, not black and white")
    # All three channels tell the same, up to how each was rounded.
    through = middle(ImageChops.subtract(white, black))
    opaque = through.point(lambda v: 255 - v)

    def color(channel):
        return ImageMath.lambda_eval(
            lambda _: _["convert"](_["min"](_["max"](_["on"] * 255 / _["max"](_["alpha"], 1), 0), 255), "L"),
            on=channel, alpha=opaque)
    return Image.merge("RGBA", [*(color(channel) for channel in black.split()), opaque])


def middle(image):
    """The middle one of the three channels, at each pixel."""
    red, green, blue = image.split()
    low, high = ImageChops.darker(red, green), ImageChops.lighter(red, green)
    return ImageChops.lighter(low, ImageChops.darker(high, blue))


def without_ground(whole, empty, shape, shadowed):
    """The window from a photograph of the screen, clear outside its round corners.

    `empty` is the same part of the screen without the window. `shape` is how much of
    each pixel the window covers, `shadowed` how much it and its shadow cover together,
    both from the system. What is left of the ground in a pixel is taken off, and the
    rest is the window's own color with the light line that the system draws around it,
    as far as a picture can hold it: where that is brighter than white, it is white."""
    window = whole.convert("RGBA")
    window.putalpha(shape)
    pixels, seen, ground, cover = window.load(), whole.load(), empty.load(), shadowed.load()
    # Most of a window is covered whole, and those pixels stay as they are.
    edge = shape.point(lambda value: 0 if value == 255 else 255)
    for left, top, right, bottom in tiles(window.size):
        if not edge.crop((left, top, right, bottom)).getbbox():
            continue
        for y in range(top, bottom):
            for x in range(left, right):
                covered, clear = pixels[x, y][3], 255 - cover[x, y]
                if covered == 0:
                    pixels[x, y] = (0, 0, 0, 0)
                elif covered < 255:
                    color = ((255 * one - clear * under) / covered for one, under in zip(seen[x, y], ground[x, y]))
                    pixels[x, y] = (*(min(255, max(0, round(value))) for value in color), covered)
    return window


def tiles(size, side=40):
    for top in range(0, size[1], side):
        for left in range(0, size[0], side):
            yield left, top, min(left + side, size[0]), min(top + side, size[1])


def broken_edge(window):
    """Where the line around a window breaks off at a round corner, or None: a pixel
    the window covers in part is darker than those beside it further inside, or one it
    covers almost whole has another brightness than they."""
    width, height = window.size
    pixels, gray = window.load(), window.convert("RGB").convert("L").load()
    for left, top, right, bottom in tiles(window.size):
        if not (left < 200 or right > width - 200) or not (top < 200 or bottom > height - 200):
            continue
        for y in range(top, bottom):
            for x in range(left, right):
                covered = pixels[x, y][3]
                if not 64 <= covered < 255:
                    continue
                inside = [gray[x + (1 if x < width / 2 else -1), y], gray[x, y + (1 if y < height / 2 else -1)]]
                if gray[x, y] < min(inside) - 8 or covered > 200 and min(abs(gray[x, y] - one) for one in inside) > 12:
                    return f"at {x}, {y} the edge has {gray[x, y]}, beside it {inside}"
    return None
