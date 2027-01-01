#!/usr/bin/env python3
"""The interface from right to left on Windows: the window's own buttons, what a screen reader is told, menus and
pages, beside the same from left to right.

Usage: python rtl_win.py LOOK OUT_DIR APP_EXE SEED_DB
LOOK is flectar or windows."""
import ctypes
import json
import os
import re
import shutil
import sys
import time
import traceback
from ctypes import wintypes

LOOK = sys.argv[1]
os.environ["FLECTAR_LOOK"] = LOOK
import capture_finish as f  # noqa: E402 (it reads the same arguments)

c, user32 = f.c, f.user32
user32.SendMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
user32.SendMessageW.restype = wintypes.LPARAM
user32.IsZoomed.argtypes = [wintypes.HWND]
CODES = {0: "nowhere", 1: "client", 2: "caption", 3: "system menu", 8: "minimize", 9: "maximize", 12: "top", 20: "close"}


class TitleBarInfo(ctypes.Structure):
    """Where a window that Windows gives its title bar has its buttons."""
    _fields_ = [("size", wintypes.DWORD), ("bar", wintypes.RECT), ("state", wintypes.DWORD * 6), ("places", wintypes.RECT * 6)]


MARKS = re.compile("[\u200e\u200f\u061c\u2066-\u2069\u202a-\u202e]")


def start(right_to_left):
    os.environ.pop("FLECTAR_RIGHT_TO_LEFT", None)
    if right_to_left:
        os.environ["FLECTAR_RIGHT_TO_LEFT"] = "1"
    f.seed(theme="light", composeInWindow=True)
    app = c.App(f.EXE)
    app.wait_for(c.METRIC_PREFIX, c.READY_EVENT, 90)
    hwnd = app.window()
    c.place(hwnd)
    app.drain(2.0)
    f.front(hwnd)
    app.drain(0.6)
    return app, hwnd


def across(hwnd, x, right_to_left):
    """A place from the side the interface starts at, as one from the left."""
    width = c.client_on_screen(hwnd)[2] / (user32.GetDpiForWindow(hwnd) / 96)
    return width - x if right_to_left else x


def controls(hwnd):
    """Every control with its place in the window."""
    left, top, width, height = c.client_on_screen(hwnd)
    found, seen = {}, {}
    for n in f.tree(hwnd):
        x0, y0, x1, y1 = n["box"]
        if x1 <= x0 or y1 <= y0:
            continue
        name = (n["kind"], MARKS.sub("", n["name"] or ""))
        seen[name] = seen.get(name, 0) + 1
        found[(*name, seen[name])] = (x0 - left, y0 - top, x1 - left, y1 - top)
    return found, width


def mirrored(what, plain, turned, width):
    """What a screen reader is told of each control's place, from both sides."""
    both = plain.keys() & turned.keys()
    off = []
    for name in both:
        (a0, b0, a1, b1), (x0, y0, x1, y1) = plain[name], turned[name]
        far = max(abs(width - a1 - x0), abs(width - a0 - x1), abs(b0 - y0), abs(b1 - y1))
        if far > 1:
            off.append((far, name, plain[name], turned[name]))
    off.sort(reverse=True)
    f.check(f"{what}: every control is where a mirror shows it", not off, same=len(both) - len(off), off=len(off),
            only_one=sorted(map(str, plain.keys() ^ turned.keys()))[:20])
    for far, name, a, b in off[:25]:
        print("     ", far, name, a, b, flush=True)


def buttons(hwnd, tag):
    """What Windows is told each place of the title bar is."""
    left, top, width, _ = c.client_on_screen(hwnd)
    for y in (4, 16):
        runs, last = [], None
        for x in range(width):
            at = ((top + y) & 0xFFFF) << 16 | ((left + x) & 0xFFFF)
            code = user32.SendMessageW(hwnd, 0x0084, 0, at)
            code = CODES.get(code, code)
            if code != last:
                runs.append([code, x])
                last = code
        f.say(f"{tag}: the title bar {y} px down", runs=runs, width=width)
    return runs


def middle_of(runs, code, width):
    for i, (what, x) in enumerate(runs):
        if what == code:
            return (x + (runs[i + 1][1] if i + 1 < len(runs) else width)) // 2
    return None


def used(app, hwnd, tag, runs, right_to_left):
    """The three buttons do what they show, where they show it."""
    left, top, width, _ = c.client_on_screen(hwnd)
    places = {what: middle_of(runs, what, width) for what in ("minimize", "maximize", "close")}
    if not f.check(f"{tag}: Windows knows all three buttons", None not in places.values(), places=places):
        return
    f.check(f"{tag}: they are on the side where the interface ends", (places["close"] < width / 2) == right_to_left)
    c.click(left + places["maximize"], top + 16)
    app.drain(1.2)
    big = bool(user32.IsZoomed(hwnd))
    f.check(f"{tag}: the button in the middle fills the screen", big)
    f.shot(hwnd, f"{tag}-maximized")
    if big:
        runs = buttons(hwnd, f"{tag}, maximized")
        left, top, width, _ = c.client_on_screen(hwnd)
        c.click(left + (middle_of(runs, "maximize", width) or 0), top + 16)
        app.drain(1.2)
        f.check(f"{tag}: and gives it back", not user32.IsZoomed(hwnd))
    left, top, _, _ = c.client_on_screen(hwnd)
    # The choice of layouts that Windows 11 shows over the button, and the button lit.
    user32.SetCursorPos(left + places["maximize"], top + 16)
    app.drain(1.6)
    f.shot(hwnd, f"{tag}-over-maximize")
    c.click(left + places["minimize"], top + 16)
    app.drain(1.2)
    f.check(f"{tag}: the last one puts the window away", bool(user32.IsIconic(hwnd)))
    f.front(hwnd)
    app.drain(0.8)
    # The system's own menu, and moving the window by its title bar.
    x, y = f.at(hwnd, across(hwnd, 420, right_to_left), 14)
    f.right_click(x, y)
    app.drain(0.9)
    f.shot(hwnd, f"{tag}-system-menu")
    f.tap(app, "escape")
    before = c.client_on_screen(hwnd)
    user32.SetCursorPos(x, y)
    time.sleep(0.2)
    f.press(True)
    for step in range(1, 9):
        user32.SetCursorPos(x - 5 * step, y + 4 * step)
        time.sleep(0.04)
    f.press(False)
    app.drain(0.8)
    after = c.client_on_screen(hwnd)
    f.check(f"{tag}: the window moves by its title bar", after[:2] != before[:2], before=before[:2], after=after[:2])
    c.place(hwnd)
    app.drain(0.8)


def pages(app, hwnd, tag, right_to_left):
    """A message, a row's menu, a list over a field and Settings."""
    trees = {}

    def there(name):
        f.shot(hwnd, f"{tag}-{name}")
        trees[name], trees["width"] = controls(hwnd)

    there("list")
    f.click(app, hwnd, across(hwnd, 460, right_to_left), 250, 2.0)
    there("message")
    f.right_click(*f.at(hwnd, across(hwnd, 460, right_to_left), 330))
    app.drain(0.9)
    there("row-menu")
    f.tap(app, "escape")
    f.click(app, hwnd, across(hwnd, 24, right_to_left), -28, 2.0)
    there("settings")
    return trees


def composer(app, hwnd, tag, right_to_left):
    """A new message in a window of its own, whose title bar is Windows' own."""
    window, _, _ = f.opened_by(app, {hwnd}, lambda: c.click(*f.at(hwnd, across(hwnd, 168, right_to_left), 67)))
    if not f.check(f"{tag}: a composer opens in its own window", bool(window)):
        return None
    user32.SetWindowPos(window, None, 900, 330, 860, 600, 0x0004 | 0x0010)
    app.drain(1.2)
    f.front(window)
    app.drain(0.6)
    f.shot(window, f"{tag}-composer")
    trees = controls(window)
    frame = wintypes.RECT()
    user32.GetWindowRect(window, ctypes.byref(frame))
    info = TitleBarInfo(size=ctypes.sizeof(TitleBarInfo))
    user32.SendMessageW(window, 0x033F, 0, ctypes.addressof(info))
    places = {}
    for name, index in (("minimize", 2), ("maximize", 3), ("close", 5)):
        box = info.places[index]
        places[name] = ((box.left + box.right) // 2, (box.top + box.bottom) // 2)
    middle = (frame.left + frame.right) / 2
    f.check(f"{tag}: the composer's buttons are on the side where the interface ends",
            all((x < middle) == right_to_left for x, _ in places.values()), places=places, frame=(frame.left, frame.right))
    c.click(*places["maximize"])
    app.drain(1.2)
    f.check(f"{tag}: the composer fills the screen", bool(user32.IsZoomed(window)))
    f.shot(window, f"{tag}-composer-maximized")
    user32.ShowWindow(window, 9)
    app.drain(0.8)
    c.click(*places["close"])
    app.drain(1.5)
    f.shot(hwnd, f"{tag}-after-composer")
    f.check(f"{tag}: the composer closes", window not in c.app_windows(app.process.pid))
    return trees


def main():
    print(json.dumps({"system": c.system_facts(), "resolution": c.set_resolution(1920, 1080), "notices": f.close_notices(),
                      "minimized": c.clear_desktop()}, default=str), flush=True)
    for path in c.profile_dirs():
        shutil.rmtree(path, ignore_errors=True)
    found = {}
    for right_to_left in (False, True):
        tag = "turned" if right_to_left else "normal"
        app, hwnd = start(right_to_left)
        f.say(f"== {LOOK}, {tag}", client=c.client_on_screen(hwnd), dpi=user32.GetDpiForWindow(hwnd))
        try:
            found[tag] = pages(app, hwnd, tag, right_to_left)
            f.tap(app, "escape")
            used(app, hwnd, tag, buttons(hwnd, tag), right_to_left)
            tree = composer(app, hwnd, tag, right_to_left)
            if tree:
                found[tag]["composer"] = tree
        except Exception:  # noqa: BLE001 (the other direction is worth more than a clean end)
            traceback.print_exc(file=sys.stdout)
        for line in app.log():
            print("     ", line, flush=True)
        app.close()
    for name in ("list", "message", "row-menu", "settings"):
        if name in found.get("normal", {}) and name in found.get("turned", {}):
            mirrored(name, found["normal"][name], found["turned"][name], found["normal"]["width"])
    if "composer" in found.get("normal", {}) and "composer" in found.get("turned", {}):
        (plain, width), (turned, _) = found["normal"]["composer"], found["turned"]["composer"]
        mirrored("composer", plain, turned, width)
    (f.OUT / "facts.json").write_text(json.dumps(f.FACTS, indent=1, default=str), encoding="utf-8")


main()
