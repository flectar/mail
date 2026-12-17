#!/usr/bin/env python3
"""Embed the drawings in the screenshots' messages, and check them.

The reader shows the pictures a message carries and drops <svg>, as mail
clients do, and it is built without an SVG renderer. So the messages of the
screenshots hold each drawing the way a newsletter does: as a PNG in a data
URL, at twice the size it is shown at, for sharp screens. The drawing itself
is an SVG file beside its message, named by the data-drawing of its <img>.

Without arguments this writes every drawing's PNG into its <img>. Run it after
changing a drawing, or the size an <img> shows one at. It needs the resvg
command-line tool (`cargo install resvg`). --check only reads files.
"""

import argparse
import base64
from pathlib import Path
import re
import struct
import subprocess
import sys


PROJECT = Path(__file__).resolve().parent.parent
MESSAGES = (
    PROJECT / "resources/screenshots/demo-email.html",
    PROJECT / "resources/store/store-email.html",
)
# The screenshots are taken at twice the size of a logical pixel.
SCALE = 2
PREFIX = "data:image/png;base64,"
IMAGE = re.compile(r"<img\b[^>]*>")
SOURCE = re.compile(r'(?<![\w-])src="[^"]*"')


def attribute(tag, name):
    found = re.search(rf'(?<![\w-]){name}="([^"]*)"', tag)
    return found.group(1) if found else None


def drawings(message, text):
    """Every <img> of a message that shows a drawing: its tag, the drawing's
    file and the size of its picture in pixels."""
    for tag in IMAGE.findall(text):
        name = attribute(tag, "data-drawing")
        if name is None:
            continue
        try:
            size = tuple(int(attribute(tag, side)) * SCALE for side in ("width", "height"))
        except (TypeError, ValueError):
            raise ValueError(
                f"{message.name}: the <img> of {name} needs a width and a height in pixels"
            ) from None
        if SOURCE.search(tag) is None:
            raise ValueError(f"{message.name}: the <img> of {name} needs a src")
        yield tag, message.parent / name, size


def embed(message, resvg):
    text = message.read_text(encoding="utf-8")
    for tag, drawing, (width, height) in list(drawings(message, text)):
        png = subprocess.run(
            [resvg, "--width", str(width), "--height", str(height), str(drawing), "-c"],
            check=True,
            stdout=subprocess.PIPE,
        ).stdout
        source = f'src="{PREFIX}{base64.b64encode(png).decode("ascii")}"'
        text = text.replace(tag, SOURCE.sub(lambda _: source, tag, count=1))
    message.write_text(text, encoding="utf-8")


def png_size(data):
    if data[:8] != b"\x89PNG\r\n\x1a\n" or data[12:16] != b"IHDR":
        raise ValueError("not a PNG")
    return struct.unpack(">II", data[16:24])


def check(message):
    text = message.read_text(encoding="utf-8")
    errors = []
    if "<svg" in text:
        errors.append("draws with <svg>, which the reader drops")
    for tag, drawing, size in drawings(message, text):
        source = attribute(tag, "src")
        if not drawing.is_file():
            errors.append(f"has no drawing at {drawing.relative_to(PROJECT)}")
        elif not source.startswith(PREFIX):
            errors.append(f"does not hold the picture of {drawing.name}")
        else:
            try:
                found = png_size(base64.b64decode(source[len(PREFIX):], validate=True))
            except ValueError:
                errors.append(f"holds no PNG for {drawing.name}")
                continue
            if found != size:
                errors.append(
                    f"holds {drawing.name} at {found[0]}x{found[1]}, not {size[0]}x{size[1]}"
                )
    return [f"{message.relative_to(PROJECT)} {error}" for error in errors]


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--check", action="store_true", help="Read-only checks")
    parser.add_argument("--resvg", default="resvg", help="resvg executable used to rasterize")
    args = parser.parse_args()
    try:
        if not args.check:
            for message in MESSAGES:
                embed(message, args.resvg)
        errors = [error for message in MESSAGES for error in check(message)]
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"embed-email-pictures: {error}")
    for error in errors:
        print(error, file=sys.stderr)
    if errors:
        sys.exit(1)


if __name__ == "__main__":
    main()
