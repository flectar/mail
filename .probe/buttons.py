#!/usr/bin/env python3
"""The app on a Mac that puts a window's own buttons on the right, as one whose own language reads from right to left
does: nothing of ours may lie under them, in either direction. Usage: buttons.py NEW_ZIP"""
from kit import *

LIGHTS = OUT / "lights"
subprocess.run(["swiftc", "-swift-version", "5", "-suppress-warnings", str(HERE / "lights.swift"), "-o", str(LIGHTS)], check=True)
ESC, COMMA = 53, 43


def key(code, *held, wait=0.6):
    tool("key", code, *held)
    time.sleep(wait)


def right_buttons(on):
    for name in ("AppleTextDirection", "NSForceRightToLeftWritingDirection"):
        defaults("-g", name, *(("-bool", "YES") if on else ()))
    run("killall", "cfprefsd")
    time.sleep(1.5)


def lights(app):
    """The frames of the front window's own buttons."""
    found = []
    for line in run(LIGHTS, app.pid).splitlines():
        if line.startswith("end"):
            break
        name, *frame = line.split(" ")
        found.append((name.replace("AX", ""), *map(float, frame)))
    return found


def ours(app):
    """Every control of ours, and every line of text that says something, with its frame."""
    found = []
    for line in tool("tree", app.pid, 40).splitlines():
        parts = re.match(r"\s*(AXButton|AXTextField|AXTextArea|AXPopUpButton|AXCheckBox|AXRadioButton|AXStaticText|AXTabGroup|AXSlider|AXImage) \[(.*?)\] \[(.*?)\] (-?\d+),(-?\d+) (\d+)x(\d+)$", line)
        if parts and int(parts[6]) > 1 and int(parts[7]) > 1:
            found.append((parts[1], parts[2] or parts[3], *map(int, parts.groups()[3:])))
    return found


def look(app, name, on_right=True):
    """Nothing of ours is under the window's buttons, and they are where the test wants them."""
    shot(name)
    buttons = lights(app)
    if not buttons:
        return verdict(False, f"{name}: the window has no buttons of its own")
    left, right = min(b[1] for b in buttons), max(b[1] + b[3] for b in buttons)
    top, bottom = min(b[2] for b in buttons), max(b[2] + b[4] for b in buttons)
    window = re.search(r"AXWindow \[.*?\] \[.*?\] (-?\d+),(-?\d+) (\d+)x(\d+)", tool("tree", app.pid, 0))
    wx, wy, ww, wh = map(int, window.groups())
    side = (left + right) / 2 - wx > ww / 2
    verdict(side == on_right, f"{name}: the window's buttons are on the {'right' if side else 'left'}",
            f"{left - wx:.0f} to {right - wx:.0f} of {ww}, {top - wy:.0f} to {bottom - wy:.0f} down")
    under = [c for c in ours(app) if c[2] < right and c[2] + c[4] > left and c[3] < bottom and c[3] + c[5] > top]
    # A text that fills its row says less than its letters do, so it's only told.
    verdict(not [c for c in under if c[0] != "AXStaticText"], f"{name}: no control of ours is under them", under[:6])
    return side == on_right


def narrow(app, tag):
    app.place(w=420, h=640)
    time.sleep(1.0)
    look(app, f"{tag}-narrow")
    app.place()
    time.sleep(0.6)


def use(bundle, tag, which, right_to_left, on_right=True):
    say("=====", tag)
    seed()
    app = App(bundle, look=which, **(dict(FLECTAR_RIGHT_TO_LEFT="1") if right_to_left else {}))
    app.place()
    app.has("Inbox")
    time.sleep(0.8)
    look(app, f"{tag}-main", on_right)
    if on_right:
        # A message open, the folders hidden, Settings, a narrow window, full screen and back.
        tool("click", X + (W - 480 if right_to_left else 480), Y + 200)
        time.sleep(1.4)
        look(app, f"{tag}-message")
        if app.use("Hide folders", "AXButton", wait=1.0):
            look(app, f"{tag}-no-folders")
            app.use("Show folders", "AXButton", wait=1.0)
        else:
            say("no button that hides the folders")
        key(COMMA, "cmd", wait=1.6)
        look(app, f"{tag}-settings")
        key(ESC, wait=1.0)
        step(narrow, app, tag)
        tool("fullscreen", app.pid, "on")
        time.sleep(2.5)
        screen(f"{tag}-full-screen")
        tool("fullscreen", app.pid, "off")
        time.sleep(2.5)
        look(app, f"{tag}-after-full-screen")
        key(45, "cmd", wait=2.0)
        screen(f"{tag}-new-message")
        look(app, f"{tag}-with-new-message")
    app.stop(f"{tag}.log")


bundle = unpack(sys.argv[1], "app")
use(bundle, "as-it-is", "apple", False, on_right=False)
right_buttons(True)
use(bundle, "english", "apple", False)
use(bundle, "turned", "apple", True)
right_buttons(False)
