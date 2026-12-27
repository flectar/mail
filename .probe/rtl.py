#!/usr/bin/env python3
"""The Mac look from right to left: AppKit's sidebar, menus, lists and questions, and the window's
buttons on a Mac whose own language reads that way too. Usage: rtl.py NEW_ZIP"""
from kit import *

ESC, COMMA = 53, 43


def key(code, *held, wait=0.6):
    tool("key", code, *held)
    time.sleep(wait)


def mac_language(*languages):
    defaults("-g", "AppleLanguages", "-array", *languages)
    run("killall", "cfprefsd")
    time.sleep(1.5)


def lights(app):
    """Where the window's own three buttons are."""
    return [line.strip() for line in tool("tree", app.pid, 2).splitlines() if line.strip().startswith("AXButton")][:6]


def sides(app, name, right_to_left):
    """Which side of the window a control is on."""
    at = frame_of(app, name, "AXButton")
    if not at:
        return
    middle = at[0] + at[2] / 2 - X
    verdict((middle > W / 2) == right_to_left, f"{name} is on the side the interface starts at", at)


def button_menu(app, tag, right_to_left):
    """A menu under its button."""
    at = frame_of(app, "Filter and sort mail")
    if not at:
        return
    tool("click", at[0] + at[2] / 2, at[1] + at[3] / 2)
    entries, frames = menu_now(app), menus_open(app)
    screen(f"{tag}-button-menu")
    say("the button", at, "the menu", frames, [i["title"] for i in entries][:4])
    if frames:
        x, y, w, h = frames[0]
        off = x + w - at[0] - at[2] if right_to_left else x - at[0]
        verdict(abs(off) <= 12, "the menu starts where its button does", off)
    key(ESC)


def row_menu(app, tag, right_to_left):
    """A right click's menu, with one that opens beside it."""
    x, y = X + (W - 480 if right_to_left else 480), Y + 280
    tool("rclick", x, y)
    menu_now(app)
    frames = menus_open(app)
    screen(f"{tag}-row-menu")
    say("the pointer", (x, y), "the menu", frames)
    if frames:
        verdict((frames[0][0] + frames[0][2] / 2 < x) == right_to_left, "it opens away from where the interface starts")
    key(ESC)
    at = frame_of(app, "Starred", "AXButton")
    if at:
        tool("rclick", at[0] + at[2] / 2, at[1] + at[3] / 2)
        if pick(app, "Show in Sidebar", how="move", wait=1.0):
            frames = menus_open(app)
            screen(f"{tag}-submenu")
            say("both menus", frames)
        key(ESC)
        key(ESC)


def lists(app, tag):
    """A list over its field, in Settings."""
    key(COMMA, "cmd", wait=1.6)
    screen(f"{tag}-settings")
    at = frame_of(app, "Message appearance", "AXPopUpButton")
    if at:
        tool("click", at[0] + at[2] / 2, at[1] + at[3] / 2)
        menu_now(app)
        screen(f"{tag}-list")
        say("the field", at, "the list", menus_open(app))
        key(ESC)
    key(ESC, wait=1.0)


def bar_menu(app, tag):
    """A menu of the menu bar, which AppKit draws."""
    opening = subprocess.Popen([str(HELP), "open", str(app.pid), "Message"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(1.2)
    screen(f"{tag}-bar-menu")
    key(ESC)
    opening.wait(timeout=10)


def question(app, tag):
    """AppKit's own sheet."""
    at = frame_of(app, "Queue", "AXButton")
    if at:
        tool("rclick", at[0] + at[2] / 2, at[1] + at[3] / 2)
        menu_now(app)
        if pick(app, "Delete Folder", wait=0.9):
            sheet(app)
            screen(f"{tag}-question")
            key(ESC, wait=1.0)


def sizes(app, tag):
    """The sidebar keeps to its edge while the window changes its size and in full screen."""
    app.place(w=900, h=560)
    shot(f"{tag}-smaller")
    app.place()
    shot(f"{tag}-back-to-size")
    tool("fullscreen", app.pid, "on")
    time.sleep(2.5)
    screen(f"{tag}-full-screen")
    tool("fullscreen", app.pid, "off")
    time.sleep(2.5)
    finder()
    screen(f"{tag}-inactive")
    app.front()


def use(bundle, tag, right_to_left, quick=False):
    say("=====", tag)
    seed()
    app = App(bundle, **(dict(FLECTAR_RIGHT_TO_LEFT="1") if right_to_left else {}))
    app.place()
    app.has("Inbox")
    time.sleep(0.8)
    shot(f"{tag}-main")
    say("the window's buttons", lights(app))
    step(sides, app, "Inbox", right_to_left)
    if not quick:
        step(button_menu, app, tag, right_to_left)
        step(row_menu, app, tag, right_to_left)
        step(bar_menu, app, tag)
        step(question, app, tag)
        step(lists, app, tag)
        step(sizes, app, tag)
        dark(True)
        shot(f"{tag}-dark")
        dark(False)
        tool("click", X + (W - 480 if right_to_left else 480), Y + 200)
        time.sleep(1.6)
        shot(f"{tag}-message")
    (OUT / f"tree-{tag}.txt").write_text(tool("tree", app.pid, 30))
    app.stop(f"{tag}.log")


bundle = unpack(sys.argv[1], "app")
use(bundle, "english", False)
use(bundle, "turned", True)
mac_language("ar", "en")
use(bundle, "arabic-mac-english", False, quick=True)
use(bundle, "arabic-mac-turned", True)
mac_language("en")
