#!/usr/bin/env python3
"""Generate the store badges in resources/badges.

Each badge is a store's official badge art in the same black box, so badges
side by side have one size and color. The art is downloaded from the store.
Only its own background and border are dropped. The logo and text keep their
shapes, colors and proportions and are scaled into the middle of the box,
which has the size, color, border and corners of Google's badge.

Google's server has the badge in every README language. Its Arabic file still
shows the old Google Play logo, and Google asks for current artwork, so the
Arabic README uses the English badge. The Snap Store has no badge in Hindi or
Simplified Chinese, so those READMEs use its English one.

The Snapcraft logo is a registered trademark of Canonical Ltd, licensed under
CC BY-ND 2.0 UK, which allows it only unmodified.

Needs network access and nothing outside the standard library:

    python3 resources/badges/generate.py
"""

import base64
import collections
from pathlib import Path
import re
import struct
import urllib.request
from xml.etree import ElementTree
import zlib

ROOT = Path(__file__).resolve().parent

# Google's badge at 56 px: 564 x 168 px in its artwork, with a 4 px border
# and 18 px corners there.
WIDTH = 188
HEIGHT = 56
RADIUS = 6
BACKGROUND = "#000000"
BORDER = "#a6a6a6"
# Art wider than Google's shrinks to keep this much room on each side.
MIN_SIDE = 12

GOOGLE = "https://play.google.com/intl/en_us/badges/static/images/badges/{}_badge_web_generic.png"
MICROSOFT = "https://get.microsoft.com/images/{}%20dark.svg"
SNAP = "https://snapcraft.io/{}/dark/install.svg"

BADGES = {
    "google-play": (GOOGLE, "en", "Get it on Google Play"),
    "google-play-de": (GOOGLE, "de", "Jetzt bei Google Play"),
    "google-play-es": (GOOGLE, "es", "Disponible en Google Play"),
    "google-play-fr": (GOOGLE, "fr", "Disponible sur Google Play"),
    "google-play-hi": (GOOGLE, "hi", "इसे Google Play पर पाएं"),
    "google-play-pt-br": (GOOGLE, "pt-br", "Disponível no Google Play"),
    "google-play-ru": (GOOGLE, "ru", "Скачать из Google Play"),
    "google-play-zh-cn": (GOOGLE, "zh-cn", "去商店下载 Google Play"),
    "microsoft-store": (MICROSOFT, "en-us", "Download from the Microsoft Store"),
    "snap-store": (SNAP, "en", "Get it from the Snap Store"),
    "snap-store-ar": (SNAP, "ar", "احصل عليه من Snap Store"),
    "snap-store-de": (SNAP, "de", "Installieren vom Snap Store"),
    "snap-store-es": (SNAP, "es", "Instalar desde Snap Store"),
    "snap-store-fr": (SNAP, "fr", "Installer à partir du Snap Store"),
    "snap-store-pt-br": (SNAP, "pt", "Disponível na Snap Store"),
    "snap-store-ru": (SNAP, "ru", "Загрузите из Snap Store"),
}


def download(url):
    request = urllib.request.Request(url, headers={"User-Agent": "flectar-mail-badges"})
    with urllib.request.urlopen(request, timeout=30) as response:
        return response.read()


def decode_png(data):
    """Returns the width, height and RGBA rows of an 8-bit PNG."""
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError("not a PNG")
    position, compressed, palette, transparency = 8, b"", b"", b""
    while position < len(data):
        length, kind = struct.unpack(">I4s", data[position : position + 8])
        body = data[position + 8 : position + 8 + length]
        position += 12 + length
        if kind == b"IHDR":
            width, height, depth, color, _, _, interlace = struct.unpack(">IIBBBBB", body)
        elif kind == b"PLTE":
            palette = body
        elif kind == b"tRNS":
            transparency = body
        elif kind == b"IDAT":
            compressed += body
    channels = {2: 3, 3: 1, 6: 4}.get(color)
    if depth != 8 or interlace or channels is None:
        raise ValueError(f"unsupported PNG (depth {depth}, color {color}, interlace {interlace})")
    raw = zlib.decompress(compressed)
    stride = width * channels
    previous = bytearray(stride)
    rows = []
    for y in range(height):
        start = y * (stride + 1)
        line = unfilter(raw[start], bytearray(raw[start + 1 : start + 1 + stride]), previous, channels)
        if color == 6:
            rows.append([tuple(line[x : x + 4]) for x in range(0, stride, 4)])
        elif color == 2:
            rows.append([tuple(line[x : x + 3]) + (255,) for x in range(0, stride, 3)])
        else:
            rows.append(
                [
                    tuple(palette[index * 3 : index * 3 + 3])
                    + (transparency[index] if index < len(transparency) else 255,)
                    for index in line
                ]
            )
        previous = line
    return width, height, rows


def unfilter(kind, line, previous, step):
    for x in range(len(line)):
        left = line[x - step] if x >= step else 0
        up = previous[x]
        if kind == 1:
            line[x] = (line[x] + left) & 255
        elif kind == 2:
            line[x] = (line[x] + up) & 255
        elif kind == 3:
            line[x] = (line[x] + (left + up) // 2) & 255
        elif kind == 4:
            line[x] = (line[x] + paeth(left, up, previous[x - step] if x >= step else 0)) & 255
    return line


def paeth(left, up, corner):
    estimate = left + up - corner
    distances = abs(estimate - left), abs(estimate - up), abs(estimate - corner)
    if distances[0] <= distances[1] and distances[0] <= distances[2]:
        return left
    return up if distances[1] <= distances[2] else corner


def encode_png(rows):
    """Encodes RGBA rows, choosing each row's filter by the usual heuristic."""
    width, height = len(rows[0]), len(rows)
    previous = bytes(width * 4)
    filtered = bytearray()
    for row in rows:
        line = bytes(channel for pixel in row for channel in pixel)
        candidates = []
        for kind in range(5):
            out = bytearray([kind])
            for x, value in enumerate(line):
                left = line[x - 4] if x >= 4 else 0
                up = previous[x]
                corner = previous[x - 4] if x >= 4 else 0
                predictor = (0, left, up, (left + up) // 2, paeth(left, up, corner))[kind]
                out.append((value - predictor) & 255)
            candidates.append((sum(v if v < 128 else 256 - v for v in out[1:]), out))
        filtered += min(candidates, key=lambda candidate: candidate[0])[1]
        previous = line

    def chunk(kind, body):
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

    header = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(bytes(filtered), 9)) + chunk(b"IEND", b"")


def google_art(data):
    """Cuts the logo and text out of Google's badge.

    Returns them as a PNG on a transparent background, with their size in
    pixels and the badge's height in pixels.
    """
    width, height, rows = decode_png(data)
    opaque = [(x, y) for y in range(height) for x in range(width) if rows[y][x][3] > 128]
    left, right = min(x for x, _ in opaque), max(x for x, _ in opaque)
    top, bottom = min(y for _, y in opaque), max(y for _, y in opaque)
    background = collections.Counter(
        rows[y][x][:3] for y in range(top + 8, bottom - 8, 2) for x in range(left + 8, right - 8, 2)
    ).most_common(1)[0][0]
    # Skip the border along the edges and its arcs in the corners.
    edge, corner = 8, 30
    art = [
        (x, y)
        for y in range(top + edge, bottom - edge + 1)
        for x in range(left + edge, right - edge + 1)
        if not (min(x - left, right - x) < corner and min(y - top, bottom - y) < corner)
        and max(abs(rows[y][x][i] - background[i]) for i in range(3)) > 24
    ]
    x0, x1 = min(x for x, _ in art) - 2, max(x for x, _ in art) + 2
    y0, y1 = min(y for _, y in art) - 2, max(y for _, y in art) + 2
    cut = [[unblend(rows[y][x], background) for x in range(x0, x1 + 1)] for y in range(y0, y1 + 1)]
    return encode_png(cut), (x1 - x0 + 1, y1 - y0 + 1), bottom - top + 1


def unblend(pixel, background):
    """Undoes a pixel's blend with the background, giving it an alpha instead."""
    alpha = max(
        (max(pixel[i] - background[i], 0) / (255 - background[i]) if background[i] < 255 else 0)
        for i in range(3)
    )
    if alpha <= 0:
        return (0, 0, 0, 0)
    color = tuple(min(255, round(background[i] + (pixel[i] - background[i]) / alpha)) for i in range(3))
    return color + (round(alpha * 255),)


def microsoft_art(data):
    """Drops the background and outline of Microsoft's badge.

    Returns the rest of its SVG, the bounds of its logo and text, and the
    badge's height in its own units.
    """
    svg = data.decode()
    root = re.match(r"\s*<svg[^>]*>", svg)
    view_box = re.search(r'viewBox="([^"]+)"', root.group(0)).group(1).split()
    inner = svg[root.end() : svg.rindex("</svg>")]
    backgrounds = re.findall(r"<rect[^>]*/>\s*", inner)[:2]
    if not ('fill="#202020"' in backgrounds[0] and "stroke=" in backgrounds[1]):
        raise ValueError("Microsoft's badge no longer starts with its background and outline")
    for background in backgrounds:
        inner = inner.replace(background, "", 1)
    return inner, path_bounds(inner), float(view_box[3])


def snap_art(data):
    """Drops the background of the Snap Store's badge, which has its outline.

    Returns the logo and text as paths with the colors of its style sheet,
    their bounds, and the badge's height in its own units.
    """
    namespace = "{http://www.w3.org/2000/svg}"
    root = ElementTree.fromstring(data)
    colors = dict(re.findall(r"\.(\w+)\s*{[^}]*?fill:\s*(#\w+)", root.find(f"{namespace}style").text))
    shapes = []

    def collect(group, x, y):
        for element in group:
            # A translation without its second number moves sideways only.
            move = [float(value) for value in re.findall(r"-?[\d.]+", element.get("transform", ""))] + [0, 0]
            left, top = x + move[0], y + move[1]
            if element.tag == f"{namespace}g":
                collect(element, left, top)
            elif element.tag in (f"{namespace}path", f"{namespace}polygon"):
                color = next(colors[name] for name in element.get("class").split() if name in colors)
                shapes.append((element.get("d") or f"M{element.get('points')}z", color, left, top))

    collect(root, 0, 0)
    if [color for _, color, _, _ in shapes] != ["#252525", "#82BEA0", "#FA6441", "#FFFFFF", "#FFFFFF"]:
        raise ValueError("The Snap Store's badge is no longer its background, logo and two lines of text")
    bounds = []
    for d, _, left, top in shapes[1:]:
        x0, y0, x1, y1 = path_bounds(f'<path d="{d}"/>')
        bounds.append((x0 + left, y0 + top, x1 + left, y1 + top))
    x0, y0, x1, y1 = zip(*bounds)
    inner = "".join(
        f'<path transform="translate({number(left)} {number(top)})" fill="{color}" d="{" ".join(d.split())}"/>'
        for d, color, left, top in shapes[1:]
    )
    return inner, (min(x0), min(y0), max(x1), max(y1)), float(root.get("viewBox").split()[3])


def path_bounds(svg):
    """Bounds of every path's points, control points included."""
    xs, ys = [], []
    for d in re.findall(r'<path[^>]*\sd="([^"]+)"', svg):
        tokens = re.findall(r"[A-Za-z]|-?(?:\d+\.?\d*|\.\d+)(?:e-?\d+)?", d)
        x = y = start_x = start_y = 0.0
        command = None
        index = 0
        while index < len(tokens):
            if tokens[index].isalpha():
                command = tokens[index]
                index += 1
                if command in "Zz":
                    x, y = start_x, start_y
                    continue
            relative = command.islower()
            kind = command.upper()
            count = {"M": 2, "L": 2, "T": 2, "H": 1, "V": 1, "C": 6, "S": 4, "Q": 4, "A": 7}[kind]
            values = [float(value) for value in tokens[index : index + count]]
            index += count
            if kind == "H":
                x = values[0] + (x if relative else 0)
            elif kind == "V":
                y = values[0] + (y if relative else 0)
            elif kind == "A":
                x, y = values[5] + (x if relative else 0), values[6] + (y if relative else 0)
            else:
                for i in range(0, count, 2):
                    px = values[i] + (x if relative else 0)
                    py = values[i + 1] + (y if relative else 0)
                    xs.append(px)
                    ys.append(py)
                x, y = px, py
                if kind == "M":
                    start_x, start_y = x, y
                    command = "l" if relative else "L"
            xs.append(x)
            ys.append(y)
    return min(xs), min(ys), max(xs), max(ys)


def number(value):
    text = f"{value:.2f}".rstrip("0").rstrip(".")
    return "0" if text == "-0" else text


def badge(art, title):
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{HEIGHT}" '
        f'viewBox="0 0 {WIDTH} {HEIGHT}" role="img" aria-label="{title}">\n'
        f"<title>{title}</title>\n"
        f'<rect x="0.5" y="0.5" width="{WIDTH - 1}" height="{HEIGHT - 1}" rx="{RADIUS - 0.5}" '
        f'fill="{BACKGROUND}" stroke="{BORDER}"/>\n'
        f"{art}\n"
        "</svg>\n"
    )


def place(width, height, scale):
    """Centers art of the given size, scaled down if it is too wide."""
    scale = min(scale, (WIDTH - 2 * MIN_SIDE) / width)
    w, h = width * scale, height * scale
    return (WIDTH - w) / 2, (HEIGHT - h) / 2, w, h


def main():
    for name, (url, locale, title) in BADGES.items():
        data = download(url.format(locale))
        if url == GOOGLE:
            png, (width, height), badge_height = google_art(data)
            x, y, w, h = place(width, height, HEIGHT / badge_height)
            art = (
                f'<image x="{number(x)}" y="{number(y)}" width="{number(w)}" height="{number(h)}" '
                f'href="data:image/png;base64,{base64.b64encode(png).decode()}"/>'
            )
        else:
            inner, (x0, y0, x1, y1), badge_height = (snap_art if url == SNAP else microsoft_art)(data)
            x, y, w, h = place(x1 - x0, y1 - y0, HEIGHT / badge_height)
            art = (
                f'<svg x="{number(x)}" y="{number(y)}" width="{number(w)}" height="{number(h)}" '
                f'viewBox="{number(x0)} {number(y0)} {number(x1 - x0)} {number(y1 - y0)}" '
                f'fill="none" overflow="visible">{inner.strip()}</svg>'
            )
        path = ROOT / f"{name}.svg"
        path.write_text(badge(art, title))
        print(f"{path.name}: {path.stat().st_size} bytes")


if __name__ == "__main__":
    main()
