#!/usr/bin/env python3
"""Time what an app shows on the screen, the way docs/performance.md reports it.

    scripts/measure-speed.py start --list 660,255,280,165 -- flectar-mail
    scripts/measure-speed.py click 800,290 --area 980,186,628,752

It reads the screen's pixels from an X server over and over and notes when they
change, so every app is timed alike, whatever it is built with. Points are X,Y
and areas X,Y,WIDTH,HEIGHT, in pixels of the screen. Use a screen on which
nothing else changes, such as Xvfb with a window manager.

start: launches a command.
       window   the first change of the screen
       list     --list, where the first rows of the mail list appear, has text
click: clicks a message.
       starts   the first change of --area, where the message appears
       complete the last one
"""

from __future__ import annotations

import argparse
import ctypes
import subprocess
import sys
import time

# Nobody sees a pixel that is this many of 255 shades off. Some renderers draw
# a few edges of letters again, one shade off, long after a message shows.
UNSEEN = 2
# The edges of text have many shades, empty rows and placeholders have few.
TEXT_SHADES = 24

Area = list[int]
Frame = tuple[float, bytes]


class Screen:
    """An area of the X server's screen."""

    def __init__(self, area: Area | None = None) -> None:
        self.x11, self.xtst = ctypes.CDLL("libX11.so.6"), ctypes.CDLL("libXtst.so.6")
        for name in ("XOpenDisplay", "XDefaultVisual", "XCreateImage", "XGetSubImage", "XDefaultRootWindow"):
            getattr(self.x11, name).restype = ctypes.c_void_p
        self.display = ctypes.c_void_p(self.x11.XOpenDisplay(None))
        if not self.display:
            sys.exit("no X server, set DISPLAY")
        size = [self.x11.XDisplayWidth(self.display, 0), self.x11.XDisplayHeight(self.display, 0)]
        self.x, self.y, self.width, self.height = area or [0, 0, *size]
        self.root = ctypes.c_void_p(self.x11.XDefaultRootWindow(self.display))
        self.pixels = ctypes.create_string_buffer(self.width * self.height * 4)
        visual = ctypes.c_void_p(self.x11.XDefaultVisual(self.display, 0))
        self.image = ctypes.c_void_p(
            self.x11.XCreateImage(self.display, visual, 24, 2, 0, self.pixels, self.width, self.height, 32, 0)
        )

    def read(self) -> bytes:
        every_plane = ctypes.c_ulong(0xFFFFFFFF)
        at = (self.x, self.y, self.width, self.height)
        self.x11.XGetSubImage(self.display, self.root, *at, every_plane, 2, self.image, 0, 0)
        return self.pixels.raw

    def click(self) -> None:
        now = ctypes.c_ulong(0)
        for down in (1, 0):
            self.xtst.XTestFakeButtonEvent(self.display, 1, down, now)
        self.x11.XFlush(self.display)

    def point_at(self, x: int, y: int) -> None:
        self.xtst.XTestFakeMotionEvent(self.display, -1, x, y, ctypes.c_ulong(0))
        self.x11.XSync(self.display, 0)
        # The row under the pointer lights up first.
        time.sleep(0.15)

    def rows(self, frame: bytes, area: Area) -> list[bytes]:
        x, y, width, height = area
        starts = ((line * self.width + x - self.x) * 4 for line in range(y - self.y, y - self.y + height))
        return [frame[at : at + width * 4] for at in starts]


def changes(screen: Screen, before: bytes, start: float, area: Area, quiet: float, timeout: float) -> list[Frame]:
    """The times in ms since `start` at which the screen changed, each with the
    rows of `area`, until it stays still for `quiet` ms."""
    found: list[Frame] = []
    last = before
    while True:
        frame = screen.read()
        now = (time.perf_counter() - start) * 1000
        if frame != last:
            found.append((now, b"".join(screen.rows(frame, area))))
            last = frame
        if now >= timeout or (found and now - found[-1][0] >= quiet):
            return found


def has_text(pixels: bytes) -> bool:
    return len({pixels[at : at + 3] for at in range(0, len(pixels), 8)}) >= TEXT_SHADES


def differ(one: bytes, other: bytes, row: int) -> bool:
    for at in range(0, len(one), row):
        a, b = one[at : at + row], other[at : at + row]
        if a != b and any(abs(p - q) > UNSEEN for i in range(3) for p, q in zip(a[i::4], b[i::4])):
            return True
    return False


def numbers(count: int):
    def parse(text: str) -> list[int]:
        values = [int(part) for part in text.split(",")]
        if len(values) != count:
            raise ValueError
        return values

    parse.__name__ = f"{count} numbers separated by commas"
    return parse


def report(**times: float | None) -> None:
    print("  ".join(f"{name} {'-' if at is None else f'{at:.0f} ms'}" for name, at in times.items()))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--quiet", type=float, default=1500, help="ms without a change that end the measurement")
    parser.add_argument("--timeout", type=float, default=15000, help="ms after which it ends in any case")
    modes = parser.add_subparsers(dest="mode", required=True)
    start = modes.add_parser("start")
    start.add_argument("--list", type=numbers(4), required=True)
    start.add_argument("command", nargs="+")
    click = modes.add_parser("click")
    click.add_argument("point", type=numbers(2))
    click.add_argument("--area", type=numbers(4), required=True)
    args = parser.parse_args()
    if args.mode == "start":
        screen = Screen()
        before = screen.read()
        began = time.perf_counter()
        silent = subprocess.DEVNULL
        subprocess.Popen(args.command, stdin=silent, stdout=silent, stderr=silent, start_new_session=True)
        found = changes(screen, before, began, args.list, args.quiet, args.timeout)
        report(window=found[0][0] if found else None, list=next((at for at, rows in found if has_text(rows)), None))
    else:
        screen = Screen(args.area)
        screen.point_at(*args.point)
        before = screen.read()
        screen.click()
        found = changes(screen, before, time.perf_counter(), args.area, args.quiet, args.timeout)
        frames = [(0.0, before), *found]
        row, final = args.area[2] * 4, frames[-1][1]
        starts = next((at for at, frame in found if differ(before, frame, row)), None)
        steps = zip(reversed(frames[:-1]), reversed(frames[1:]))
        report(starts=starts, complete=next((after[0] for one, after in steps if differ(one[1], final, row)), None))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
