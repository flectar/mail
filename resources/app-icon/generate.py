#!/usr/bin/env python3
"""Generate and check the alternate app icons offered in Settings, the macOS
icon set and the Microsoft Store package logos.

Every variant is the master icon with its own colors; the default orange icon
is the master itself and is not generated. Outputs:

- resources/app-icon/variants: masked SVGs, the tray and 512 px PNGs used on
  the desktop, 512 px renderings for the macOS Dock, and the icons the
  Windows executable embeds for its shortcuts and taskbar pins;
- resources/app-icon/flectar-mail-window.svg and variants/<name>-window.svg:
  the window's icon as a finished picture of 256 px, for the master too;
- resources/app-icon/flectar-mail.iconset: the master icon at every size of
  the macOS .icns;
- platform/ios/Assets.xcassets/AppIcon<Name>.appiconset: opaque 1024 px
  alternate icons;
- platform/android/.../res: adaptive launcher icons for the launcher aliases;
- platform/ohos/shell/.../base/media: the layered icons HarmonyOS masks
  itself and AppGallery insists on, a background and an envelope of 1024 px
  each, and the finished icon the start window and the consent page show;
- platform/windows/msix/Assets: the master icon's logos for the Store package;
- fastlane/metadata/android/en-US/images/icon.png: the Google Play listing's
  512 px icon, full bleed because Play rounds its corners.

Rasterizing needs the resvg command-line tool (`cargo install resvg`); --check
only reads files, and also checks that the Android manifest, the iOS
project and OpenHarmony's app.json5 declare every icon.
"""

import argparse
import base64
from pathlib import Path
import re
import struct
import subprocess
import sys
import tempfile
import zlib


ROOT = Path(__file__).resolve().parent
PROJECT = ROOT.parents[1]
VARIANTS_DIR = ROOT / "variants"
IOS_ASSETS = PROJECT / "platform/ios/Assets.xcassets"
IOS_PROJECT = PROJECT / "platform/ios/project.yml"
ANDROID_MAIN = PROJECT / "platform/android/gradle/app/src/main"
ANDROID_RES = ANDROID_MAIN / "res"
WINDOWS_ASSETS = PROJECT / "platform/windows/msix/Assets"
OHOS_APP = PROJECT / "platform/ohos/shell/AppScope/app.json5"
OHOS_MEDIA = PROJECT / "platform/ohos/shell/AppScope/resources/base/media"
OHOS_START_ICON = PROJECT / "platform/ohos/shell/entry/src/main/resources/base/media/start_icon.png"
PLAY_ICON = PROJECT / "fastlane/metadata/android/en-US/images/icon.png"

# Background gradients run from the bottom stop to the top stop, like the
# master's. A glyph gradient replaces the white envelope.
VARIANTS = {
    "graphite": {"background": ("#121214", "#6C6F76")},
    "light": {"background": ("#E4E4E9", "#FFFFFF"), "glyph": ("#FF3F0A", "#FD8D0E")},
    "blue": {"background": ("#0A4FE0", "#38A1FF")},
    "green": {"background": ("#08814A", "#36C978")},
    "purple": {"background": ("#5A22D4", "#A65CF6")},
}
ICONS = ["orange", *VARIANTS]

# Logical name, pixel size. The tray size matches the master's
# flectar-mail-tray.png; 512 px feeds the Dock and the Linux icon theme.
RASTERS = (("512", 512), ("tray", 64))

# The window gives its icon to the system at every start, and drawing the
# shapes of the masked SVG takes a good part of the time until the window
# shows. These have the drawn picture in them, at the size window switchers
# show. They are SVGs all the same, as Slint keeps the decoded pixels of a
# PNG for the life of the process.
WINDOW_SIZE = 256
WINDOW_SVG = (
    '<svg xmlns="http://www.w3.org/2000/svg" width="%(size)d" height="%(size)d" viewBox="0 0 %(size)d %(size)d">'
    '<image width="%(size)d" height="%(size)d" href="data:image/png;base64,%(png)s"/></svg>\n')

# The sizes of flectar-mail.ico, the executable's own icon. Each variant's
# icon has the same sizes, as PNG images, which Windows reads at every size.
ICO_SIZES = (256, 128, 64, 48, 32, 24, 16)

# Apple's macOS app icon template (the macOS Sequoia production templates in
# Apple Design Resources) leaves a margin around the rounded square at every
# size of the .icns, with a black drop shadow at 30% opacity in it. Each
# canvas size maps to the rounded square's size and the shadow's offset and
# blur. The Dock and the app switcher show the whole canvas, so an icon
# without the margin looks larger than other apps' icons.
MACOS_GRID = {
    16: (14, None),
    32: (28, (1, 1)),
    64: (52, (1.5, 1)),
    128: (104, (2, 1.5)),
    256: (206, (3, 3)),
    512: (412, (5, 5)),
    1024: (824, (10, 10)),
}
MACOS_SHADOW_OPACITY = 77 / 255
# The template's corners are less round than the master's mask. Along the
# diagonal, the rounded square's edge is this fraction of its size away from
# its corner. Shrinking the master's corners to that keeps their curve and
# matches the template's mask to within half a pixel at 1024 px.
MACOS_CORNER_INSET = 54.06 / 824
MACOS_ICONSET = ROOT / "flectar-mail.iconset"
# The file names iconutil expects, with their canvas sizes.
ICONSET_FILES = {
    "icon_16x16.png": 16,
    "icon_16x16@2x.png": 32,
    "icon_32x32.png": 32,
    "icon_32x32@2x.png": 64,
    "icon_128x128.png": 128,
    "icon_128x128@2x.png": 256,
    "icon_256x256.png": 256,
    "icon_256x256@2x.png": 512,
    "icon_512x512.png": 512,
    "icon_512x512@2x.png": 1024,
}
# macOS 26 keeps the grid but draws the rounded square with the corners of the
# master's mask and a softer shadow, with this offset, blur and opacity at
# 1024 px, measured from the system's own rendering of Apple's icons and this
# one. It shows an icon set at run time as it is, so the Dock icons for
# macOS 26 carry that shape and shadow themselves.
MACOS_26_SHADOW = (8, 15, 64 / 255)
# The size of the icons the app shows in the Dock at run time.
MACOS_DOCK = 512
SVG_START = '<svg width="1024" height="1024" viewBox="0 0 1024 1024" fill="none" xmlns="http://www.w3.org/2000/svg">'
MASK = re.compile(r'(<clipPath id="appleCanvasMask"[^>]*>\s*<path d=")([^"]+)" transform="translate\(([-\d.]+) ([-\d.]+)\)"')



def windows_logos():
    """Store package logo file names, with their pixel size and icon scale.

    These are the sizes Microsoft's app icon guidance lists. Windows uses an
    exact size when it has one and otherwise shrinks the next larger file, so
    every size the taskbar, Start and title bars use at each display scale is
    rendered from the SVG. The altform-unplated (dark theme) and
    altform-lightunplated files stop Windows from drawing a plate behind the
    icon. Start menu tiles keep the icon at half size.
    """
    logos = {}
    for scale in (100, 125, 150, 200, 400):
        for name, base, icon in (("StoreLogo", 50, 1), ("Square44x44Logo", 44, 1), ("Square150x150Logo", 150, 0.5)):
            logos[f"{name}.scale-{scale}.png"] = (int(base * scale / 100 + 0.5), icon)
    for size in (16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 80, 96, 256):
        for form in ("", "_altform-unplated", "_altform-lightunplated"):
            logos[f"Square44x44Logo.targetsize-{size}{form}.png"] = (size, 1)
    return logos


MASTER_STOPS = ('<stop stop-color="#FF3F0A"/>', '<stop offset="1" stop-color="#FD8D0E"/>')
GLYPH_FILL = re.compile(r'(<path d="M[^"]*") fill="white"')
ANDROID_STOPS = ('android:startColor="#FF3F0A"', 'android:endColor="#FD8D0E"')
ANDROID_GLYPH = re.compile(
    r'<path\n(\s+)android:fillColor="#FFFFFFFF"\n\s+android:pathData="([^"]*)" />')


def title(name):
    return name[0].upper() + name[1:]


def replace_once(text, old, new, source):
    if text.count(old) != 1:
        raise ValueError(f"{source} no longer has exactly one {old}")
    return text.replace(old, new)


def variant_svg(master, colors, source):
    bottom, top = colors["background"]
    svg = replace_once(master, MASTER_STOPS[0], f'<stop stop-color="{bottom}"/>', source)
    svg = replace_once(svg, MASTER_STOPS[1], f'<stop offset="1" stop-color="{top}"/>', source)
    if "glyph" in colors:
        bottom, top = colors["glyph"]
        # The envelope is drawn in a 24-unit grid; run the gradient over its
        # 4..20 vertical extent so it matches the master's background.
        svg = replace_once(svg, "</defs>", (
            '  <linearGradient id="glyph" x1="12" y1="20" x2="12" y2="4" gradientUnits="userSpaceOnUse">\n'
            f'    <stop stop-color="{bottom}"/>\n'
            f'    <stop offset="1" stop-color="{top}"/>\n'
            '  </linearGradient>\n'
            '</defs>'), source)
        svg, count = GLYPH_FILL.subn(r'\1 fill="url(#glyph)"', svg)
        if count != 2:
            raise ValueError(f"Expected two white envelope paths in {source}, found {count}")
    return svg


BACKGROUND_RECT = '<rect width="1024" height="1024" fill="url(#background)"/>'
GLYPH_GROUP = re.compile(r'<g transform="[^"]*">.*?</g>', re.DOTALL)


def layer_svgs(svg, source):
    """The full-bleed drawing's background and its envelope, apart."""
    foreground = replace_once(svg, BACKGROUND_RECT, "", source)
    background, count = GLYPH_GROUP.subn("", svg)
    if count != 1:
        raise ValueError(f"Expected one group with the envelope in {source}, found {count}")
    return background, foreground


def ohos_icons():
    """Each HarmonyOS icon's resource name, with the names of its two layers.
    The envelope is the same white one unless a variant colors it."""
    icons = {"app_icon": ("app_icon_background", "app_icon_foreground")}
    for name, colors in VARIANTS.items():
        glyph = f"app_icon_{name}_foreground" if "glyph" in colors else "app_icon_foreground"
        icons[f"app_icon_{name}"] = (f"app_icon_{name}_background", glyph)
    return icons


OHOS_LAYERED = """{
  "layered-image": {
    "background": "$media:%s",
    "foreground": "$media:%s"
  }
}
"""


def android_files():
    background = (ANDROID_RES / "drawable/ic_launcher_background.xml").read_text(encoding="utf-8")
    foreground = (ANDROID_RES / "drawable/ic_launcher_foreground.xml").read_text(encoding="utf-8")
    files = {}
    for name, colors in VARIANTS.items():
        bottom, top = colors["background"]
        source = "ic_launcher_background.xml"
        drawable = replace_once(background, ANDROID_STOPS[0], f'android:startColor="{bottom}"', source)
        drawable = replace_once(drawable, ANDROID_STOPS[1], f'android:endColor="{top}"', source)
        files[f"drawable/ic_launcher_background_{name}.xml"] = drawable
        glyph = "ic_launcher_foreground"
        if "glyph" in colors:
            bottom, top = colors["glyph"]
            glyph = f"ic_launcher_foreground_{name}"

            def gradient(match):
                indent = match.group(1)
                inner = indent + "    "
                return (
                    f'<path\n{indent}android:pathData="{match.group(2)}">\n'
                    f'{indent}<aapt:attr name="android:fillColor">\n'
                    f'{inner}<gradient\n'
                    f'{inner}    android:startX="12"\n'
                    f'{inner}    android:startY="20"\n'
                    f'{inner}    android:endX="12"\n'
                    f'{inner}    android:endY="4"\n'
                    f'{inner}    android:startColor="{bottom}"\n'
                    f'{inner}    android:endColor="{top}"\n'
                    f'{inner}    android:type="linear" />\n'
                    f'{indent}</aapt:attr>\n'
                    f'{indent[:-4]}</path>')

            drawable = replace_once(
                foreground,
                'xmlns:android="http://schemas.android.com/apk/res/android"\n',
                'xmlns:android="http://schemas.android.com/apk/res/android"\n'
                '    xmlns:aapt="http://schemas.android.com/aapt"\n',
                "ic_launcher_foreground.xml")
            drawable, count = ANDROID_GLYPH.subn(gradient, drawable)
            if count != 2:
                raise ValueError(f"Expected two white envelope paths in ic_launcher_foreground.xml, found {count}")
            files[f"drawable/{glyph}.xml"] = drawable
        for directory in ("mipmap-anydpi-v26", "mipmap-anydpi-v33"):
            for shape in ("ic_launcher", "ic_launcher_round"):
                icon = (ANDROID_RES / directory / f"{shape}.xml").read_text(encoding="utf-8")
                icon = replace_once(
                    icon, '"@drawable/ic_launcher_background"',
                    f'"@drawable/ic_launcher_background_{name}"', f"{directory}/{shape}.xml")
                # The monochrome layer keeps the plain envelope's shape.
                icon = replace_once(
                    icon, '<foreground android:drawable="@drawable/ic_launcher_foreground" />',
                    f'<foreground android:drawable="@drawable/{glyph}" />', f"{directory}/{shape}.xml")
                files[f"{directory}/{shape}_{name}.xml"] = icon
    return files


IOS_CONTENTS = """{
  "images" : [
    { "filename" : "AppIcon-1024.png", "idiom" : "universal", "platform" : "ios", "size" : "1024x1024" }
  ],
  "info" : {
    "author" : "xcode",
    "version" : 1
  }
}
"""


def png_header(path, data=None):
    header = (path.read_bytes() if data is None else data)[:26]
    if header[:8] != b"\x89PNG\r\n\x1a\n" or header[12:16] != b"IHDR":
        raise ValueError(f"Not a PNG file: {path}")
    width, height, depth, color = struct.unpack(">IIBB", header[16:26])
    return width, height, depth, color


def write_ico(path, pngs):
    """Write PNG images, largest first, as one .ico file."""
    entries = bytearray()
    images = bytearray()
    offset = 6 + 16 * len(pngs)
    for data in pngs:
        width, height, _, _ = struct.unpack(">IIBB", data[16:26])
        # A size of 0 stands for 256.
        entries += struct.pack("<BBBBHHII", width % 256, height % 256, 0, 0, 1, 32, len(data), offset)
        images += data
        offset += len(data)
    path.write_bytes(struct.pack("<HHH", 0, 1, len(pngs)) + entries + images)


def ico_sizes(path):
    """The sizes of the PNG images in an .ico file, in their order."""
    data = path.read_bytes()
    reserved, kind, count = struct.unpack("<HHH", data[:6])
    if (reserved, kind) != (0, 1):
        raise ValueError(f"Not an icon file: {path}")
    sizes = []
    for index in range(count):
        width, height, _, _, _, _, length, offset = struct.unpack(
            "<BBBBHHII", data[6 + 16 * index:22 + 16 * index])
        if data[offset:offset + 8] != b"\x89PNG\r\n\x1a\n":
            raise ValueError(f"{path} holds an image that is not a PNG")
        if (width or 256) != (height or 256) or len(data) < offset + length:
            raise ValueError(f"{path} has a damaged entry")
        sizes.append(width or 256)
    return tuple(sizes)


def png_chunks(data):
    position = 8
    while position < len(data):
        length, kind = struct.unpack(">I4s", data[position:position + 8])
        yield kind, data[position + 8:position + 8 + length]
        position += 12 + length


def opaque_rgb(path):
    """Rewrite an 8-bit RGBA PNG without its alpha channel. iOS requires
    opaque app icons and the App Store rejects icons with an alpha channel."""
    data = path.read_bytes()
    width, height, depth, color = png_header(path)
    if (depth, color) != (8, 6):
        raise ValueError(f"Expected an 8-bit RGBA PNG: {path}")
    raw = zlib.decompress(b"".join(body for kind, body in png_chunks(data) if kind == b"IDAT"))
    stride = width * 4
    previous = bytearray(stride)
    rows = []
    offset = 0
    for _ in range(height):
        kind = raw[offset]
        line = bytearray(raw[offset + 1:offset + 1 + stride])
        offset += 1 + stride
        for x in range(stride):
            left = line[x - 4] if x >= 4 else 0
            up = previous[x]
            corner = previous[x - 4] if x >= 4 else 0
            if kind == 1:
                line[x] = (line[x] + left) & 255
            elif kind == 2:
                line[x] = (line[x] + up) & 255
            elif kind == 3:
                line[x] = (line[x] + (left + up) // 2) & 255
            elif kind == 4:
                estimate = left + up - corner
                distances = (abs(estimate - left), abs(estimate - up), abs(estimate - corner))
                line[x] = (line[x] + (left if distances[0] <= distances[1] and distances[0] <= distances[2]
                                      else up if distances[1] <= distances[2] else corner)) & 255
        if any(line[x] != 255 for x in range(3, stride, 4)):
            raise ValueError(f"{path} is not opaque")
        rows.append(bytes(line))
        previous = line
    encoded = bytearray()
    above = bytes(width * 3)
    for row in rows:
        rgb = bytes(byte for index, byte in enumerate(row) if index % 4 != 3)
        # The Up filter suits vertical gradients.
        encoded.append(2)
        encoded.extend((value - prior) & 255 for value, prior in zip(rgb, above))
        above = rgb

    def chunk(kind, body):
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

    path.write_bytes(b"\x89PNG\r\n\x1a\n"
                     + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
                     + chunk(b"IDAT", zlib.compress(bytes(encoded), 9))
                     + chunk(b"IEND", b""))


def expected_text():
    masked = (ROOT / "flectar-mail-masked.svg").read_text(encoding="utf-8")
    files = {VARIANTS_DIR / f"{name}.svg": variant_svg(masked, colors, "flectar-mail-masked.svg")
             for name, colors in VARIANTS.items()}
    files.update({IOS_ASSETS / f"AppIcon{title(name)}.appiconset/Contents.json": IOS_CONTENTS
                  for name in VARIANTS})
    files.update({ANDROID_RES / relative: text for relative, text in android_files().items()})
    files.update({OHOS_MEDIA / f"{icon}.json": OHOS_LAYERED % layers for icon, layers in ohos_icons().items()})
    return files


def expected_rasters():
    rasters = {VARIANTS_DIR / f"{name}-{label}.png": (size, 6)
               for name in VARIANTS for label, size in RASTERS}
    rasters.update({VARIANTS_DIR / f"{name}-macos{suffix}.png": (MACOS_DOCK, 6)
                    for name in VARIANTS for suffix in ("", "-26")})
    rasters.update({MACOS_ICONSET / file: (size, 6) for file, size in ICONSET_FILES.items()})
    rasters.update({IOS_ASSETS / f"AppIcon{title(name)}.appiconset/AppIcon-1024.png": (1024, 2)
                    for name in VARIANTS})
    rasters.update({WINDOWS_ASSETS / name: (size, 6) for name, (size, _) in windows_logos().items()})
    rasters[PLAY_ICON] = (512, 6)
    for background, foreground in ohos_icons().values():
        rasters[OHOS_MEDIA / f"{background}.png"] = (1024, 2)
        rasters[OHOS_MEDIA / f"{foreground}.png"] = (1024, 6)
    rasters[OHOS_START_ICON] = (512, 6)
    return rasters


def window_icons():
    """The window's icon in each color, with the SVG it is drawn from."""
    icons = {VARIANTS_DIR / f"{name}-window.svg": VARIANTS_DIR / f"{name}.svg" for name in VARIANTS}
    return {ROOT / "flectar-mail-window.svg": ROOT / "flectar-mail-masked.svg", **icons}


def window_svg(png):
    return WINDOW_SVG % {"size": WINDOW_SIZE, "png": base64.b64encode(png).decode("ascii")}


def window_png(path):
    """The picture in a window's icon."""
    text = path.read_text(encoding="utf-8")
    match = re.search(r"base64,([^\"]*)", text)
    png = base64.b64decode(match.group(1), validate=True) if match else b""
    if window_svg(png) != text:
        raise ValueError(f"{path.relative_to(PROJECT)} is not a window icon this script writes")
    return png


def expected_icons():
    return [VARIANTS_DIR / f"{name}.ico" for name in VARIANTS]


def macos_mask(path, offset_x, offset_y, source):
    """The master's mask with the corners of Apple's macOS icon template."""
    tokens = re.findall(r"[MCVHZ]|-?(?:\d+\.?\d*|\.\d+)", path)
    segments = []
    command = None
    x = y = 0.0
    position = 0
    while position < len(tokens):
        if tokens[position] in "MCVHZ":
            command = tokens[position]
            position += 1
            if command == "Z":
                segments.append(("Z", []))
                continue
        count = {"M": 2, "C": 6, "V": 1, "H": 1}.get(command)
        if count is None or position + count > len(tokens):
            raise ValueError(f"Unexpected mask path in {source}")
        values = [float(token) for token in tokens[position:position + count]]
        position += count
        if command == "V":
            y = values[0] + offset_y
            segments.append(("L", [(x, y)]))
        elif command == "H":
            x = values[0] + offset_x
            segments.append(("L", [(x, y)]))
        else:
            points = [(values[index] + offset_x, values[index + 1] + offset_y)
                      for index in range(0, count, 2)]
            x, y = points[-1]
            segments.append((command, points))
    # The bottom right corner's point on the diagonal.
    corner = max((points[-1] for _, points in segments if points), key=sum)
    if abs(corner[0] - corner[1]) > 0.01:
        raise ValueError(f"The mask in {source} no longer has a point on the diagonal")
    scale = MACOS_CORNER_INSET * 1024 / (1024 - corner[0])

    def place(value):
        return value * scale if value < 512 else 1024 - (1024 - value) * scale

    return " ".join(command + " ".join(f"{place(px):.3f} {place(py):.3f}" for px, py in points)
                    for command, points in segments)


def macos_svg(svg, canvas, source, macos_26=False):
    """Draw a masked icon on Apple's macOS icon grid at `canvas` pixels, as
    macOS 26 draws it when `macos_26` is set."""
    body, shadow = MACOS_GRID[canvas]
    opacity = MACOS_SHADOW_OPACITY
    mask = MASK.search(svg)
    end = svg.rstrip().rfind("</svg>")
    if not svg.startswith(SVG_START) or not mask or end < 0:
        raise ValueError(f"{source} no longer has the 1024-unit <svg> element and appleCanvasMask clip path")
    drawing = svg[len(SVG_START):end]
    if macos_26:
        offset, blur, opacity = MACOS_26_SHADOW
        shadow = (offset * canvas / 1024, blur * canvas / 1024)
    else:
        path = macos_mask(mask.group(2), float(mask.group(3)), float(mask.group(4)), source)
        drawing = svg[len(SVG_START):mask.start()] + mask.group(1) + path + '"' + svg[mask.end():end]
    margin = (canvas - body) // 2
    group = f'<g transform="translate({margin} {margin}) scale({body / 1024})">{drawing}</g>'
    if shadow:
        offset, blur = shadow
        group = (f'<defs>\n  <filter id="macosShadow" x="0" y="0" width="{canvas}" height="{canvas}" '
                 'filterUnits="userSpaceOnUse">\n'
                 f'    <feDropShadow dx="0" dy="{offset:g}" stdDeviation="{blur:g}" flood-color="#000000" '
                 f'flood-opacity="{opacity:.4f}"/>\n  </filter>\n</defs>\n'
                 f'<g filter="url(#macosShadow)">{group}</g>')
    return (f'<svg width="{canvas}" height="{canvas}" viewBox="0 0 {canvas} {canvas}" fill="none" '
            f'xmlns="http://www.w3.org/2000/svg">\n{group}\n</svg>\n')


def scaled_svg(svg, scale, source):
    """Center the 1024-unit master at `scale` of its canvas."""
    side = round(1024 / scale)
    margin = (side - 1024) // 2
    return replace_once(
        svg, '<svg width="1024" height="1024" viewBox="0 0 1024 1024"',
        f'<svg width="{side}" height="{side}" viewBox="-{margin} -{margin} {side} {side}"', source)


def check_declarations():
    manifest = (ANDROID_MAIN / "AndroidManifest.xml").read_text(encoding="utf-8")
    aliases = re.findall(r'<activity-alias\s+android:name="\.Icon(\w+)"', manifest)
    if aliases != [title(name) for name in ICONS]:
        raise ValueError(f"AndroidManifest.xml declares launcher icons {aliases}, expected {ICONS}")
    project = IOS_PROJECT.read_text(encoding="utf-8")
    declared = re.search(r"ASSETCATALOG_COMPILER_ALTERNATE_APPICON_NAMES: \"([^\"]*)\"", project)
    expected = " ".join(f"AppIcon{title(name)}" for name in VARIANTS)
    if not declared or declared.group(1) != expected:
        raise ValueError(f"project.yml must list the alternate icons as \"{expected}\"")
    app = OHOS_APP.read_text(encoding="utf-8")
    alternates = re.findall(r"\{\s*name:\s*['\"](\w+)['\"],\s*icon:\s*['\"]\$media:(\w+)['\"]\s*\}", app)
    if alternates != [(name, f"app_icon_{name}") for name in VARIANTS]:
        raise ValueError(f"app.json5 declares the alternate icons {alternates}, expected "
                         + ", ".join(f"{name} as $media:app_icon_{name}" for name in VARIANTS))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true", help="Read-only freshness and size checks")
    parser.add_argument("--resvg", default="resvg", help="resvg executable used to rasterize")
    args = parser.parse_args()
    try:
        texts = expected_text()
        rasters = expected_rasters()
        icons = expected_icons()
        for directory in (VARIANTS_DIR, MACOS_ICONSET, WINDOWS_ASSETS, OHOS_MEDIA):
            unexpected = {path.name for path in directory.glob("*")} - {
                path.name for path in [*texts, *rasters, *icons, *window_icons()] if path.parent == directory}
            if unexpected:
                raise ValueError(f"Unexpected files in {directory.relative_to(PROJECT)}: "
                                 + ", ".join(sorted(unexpected)))
        stale = [path for path, text in texts.items()
                 if not path.is_file() or path.read_text(encoding="utf-8") != text]
        if args.check:
            check_declarations()
            if stale:
                raise ValueError("Stale icon variants: " + ", ".join(
                    str(path.relative_to(PROJECT)) for path in stale))
            for path, (size, color) in rasters.items():
                if not path.is_file():
                    raise ValueError(f"Missing icon raster: {path.relative_to(PROJECT)}")
                width, height, _, actual = png_header(path)
                if (width, height, actual) != (size, size, color):
                    raise ValueError(f"{path.relative_to(PROJECT)} is {width}x{height} "
                                     f"(color type {actual}), expected {size}x{size} (color type {color})")
            for path in window_icons():
                if not path.is_file():
                    raise ValueError(f"Missing window icon: {path.relative_to(PROJECT)}")
                if png_header(path, window_png(path)) != (WINDOW_SIZE, WINDOW_SIZE, 8, 6):
                    raise ValueError(f"{path.relative_to(PROJECT)} holds a picture of another kind or size")
            for path in icons:
                if not path.is_file():
                    raise ValueError(f"Missing Windows icon: {path.relative_to(PROJECT)}")
                if ico_sizes(path) != ICO_SIZES:
                    raise ValueError(f"{path.relative_to(PROJECT)} has the sizes {ico_sizes(path)}, "
                                     f"expected {ICO_SIZES}")
            print(f"Checked {len(VARIANTS)} icon variants, the macOS icon set and the store icons: "
                  f"{len(texts)} files, {len(rasters)} rasters and {len(icons)} Windows icons")
            return 0
        for path, text in texts.items():
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")

        def rasterize(svg, png, size):
            subprocess.run([args.resvg, "--width", str(size), "--height", str(size), str(svg), str(png)],
                           check=True)

        for name in VARIANTS:
            for label, size in RASTERS:
                rasterize(VARIANTS_DIR / f"{name}.svg", VARIANTS_DIR / f"{name}-{label}.png", size)
        PLAY_ICON.parent.mkdir(parents=True, exist_ok=True)
        rasterize(ROOT / "flectar-mail-nonmasked.svg", PLAY_ICON, 512)
        full_bleed = (ROOT / "flectar-mail-nonmasked.svg").read_text(encoding="utf-8")
        with tempfile.TemporaryDirectory() as directory:
            for name, colors in VARIANTS.items():
                svg = Path(directory) / f"{name}.svg"
                svg.write_text(variant_svg(full_bleed, colors, "flectar-mail-nonmasked.svg"), encoding="utf-8")
                png = IOS_ASSETS / f"AppIcon{title(name)}.appiconset/AppIcon-1024.png"
                rasterize(svg, png, 1024)
                opaque_rgb(png)
            OHOS_MEDIA.mkdir(parents=True, exist_ok=True)
            for icon, names in ohos_icons().items():
                colors = VARIANTS.get(icon.removeprefix("app_icon_"))
                drawing = variant_svg(full_bleed, colors, "flectar-mail-nonmasked.svg") if colors else full_bleed
                for layer, name in zip(layer_svgs(drawing, "flectar-mail-nonmasked.svg"), names):
                    svg = Path(directory) / f"{name}.svg"
                    svg.write_text(layer, encoding="utf-8")
                    rasterize(svg, OHOS_MEDIA / f"{name}.png", 1024)
                opaque_rgb(OHOS_MEDIA / f"{names[0]}.png")
            OHOS_START_ICON.parent.mkdir(parents=True, exist_ok=True)
            rasterize(ROOT / "flectar-mail-masked.svg", OHOS_START_ICON, 512)
            masked = (ROOT / "flectar-mail-masked.svg").read_text(encoding="utf-8")
            macos = {MACOS_ICONSET / file: (masked, size, "flectar-mail-masked.svg", False)
                     for file, size in ICONSET_FILES.items()}
            for name in VARIANTS:
                icon = (VARIANTS_DIR / f"{name}.svg").read_text(encoding="utf-8")
                macos[VARIANTS_DIR / f"{name}-macos.png"] = (icon, MACOS_DOCK, f"{name}.svg", False)
                macos[VARIANTS_DIR / f"{name}-macos-26.png"] = (icon, MACOS_DOCK, f"{name}.svg", True)
            MACOS_ICONSET.mkdir(exist_ok=True)
            for png, (icon, size, source, macos_26) in macos.items():
                svg = Path(directory) / f"macos-{png.parent.name}-{png.name}.svg"
                svg.write_text(macos_svg(icon, size, source, macos_26), encoding="utf-8")
                rasterize(svg, png, size)
            WINDOWS_ASSETS.mkdir(parents=True, exist_ok=True)
            for name, (size, scale) in windows_logos().items():
                svg = Path(directory) / f"windows-{scale}.svg"
                svg.write_text(scaled_svg(masked, scale, "flectar-mail-masked.svg"), encoding="utf-8")
                rasterize(svg, WINDOWS_ASSETS / name, size)
            for icon, svg in window_icons().items():
                png = Path(directory) / f"{icon.stem}.png"
                rasterize(svg, png, WINDOW_SIZE)
                icon.write_text(window_svg(png.read_bytes()), encoding="utf-8")
            for icon in icons:
                pngs = []
                for size in ICO_SIZES:
                    png = Path(directory) / f"{icon.stem}-{size}.png"
                    rasterize(VARIANTS_DIR / f"{icon.stem}.svg", png, size)
                    pngs.append(png.read_bytes())
                write_ico(icon, pngs)
        check_declarations()
        print(f"Generated {len(VARIANTS)} icon variants, the macOS icon set and the store icons: "
              f"{len(texts)} files, {len(rasters)} rasters and {len(icons)} Windows icons")
        return 0
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
