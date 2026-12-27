"""How clear each pixel of a window is, for photograph.py's modules, from two
photographs of the same moment: one with a plain black window right behind the
app's, and one with a plain white one.

What covers the ground whole is the same on both. Where the ground shows through,
as in a shadow or at a round corner, the two differ by just as much as it does,
and the color that lies on it follows. Nothing is guessed or drawn.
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
