#!/usr/bin/env python3
"""Photograph the released app for the README, as people see it.

    python scripts/photographs/photograph.py APP OUT [SYSTEM [PICTURE...]]

The system takes every photograph, from its screen: the app as it was released,
and the system's own wallpaper behind it. Afterwards the desktop around the window
is cut away with the window's shadow, and the window keeps the corners its system
gives it.
A phone's picture is all of its screen. No color is changed, nothing is scaled and
nothing is painted.

GitHub's machines have no screen of high resolution, so one is added. On a Mac,
where macOS leaves its wallpaper off that screen, the same file is shown in a
window under all others, and transparency, motion and scroll bars are set as on a
new Mac. Windows draws Mica without a graphics card. The clock stands at the demo
mail's day.

OUT gets `pictures`, laid out as resources/screenshots, `screens`, the uncut
photographs, and `machine.txt`, which names the system and the app's version. It runs
only on GitHub's machines, which are thrown away: it deletes the app's data and
changes the passwords, the clock, the theme and the screen.
.github/workflows/photographs.yml starts it.

The app fetches the README's demo mailbox itself, from a small mail server on
this machine (demo_mailbox.py and demo_server.py).

What differs between systems is in one module for each, such as windows.py. SYSTEM
is the module's name, such as iphone, and the machine's own when it is left out.
PICTURE is one of its pictures, such as desktop, and all are taken when none is named.
A module has:

- `PICTURES`: the looks to photograph, each with the pictures it becomes, by
  their path in resources/screenshots without the theme and `.png`.
- `SEEN`: the size of the window, or of a phone's screen, in pixels.
- `DATA` and `CACHE`: the folders the app keeps its data and its cache in. They
  are read after `prepare`, which may set them.
- `prepare(app)`: get the screen and the desktop ready, and return a line that
  names the system's version and the app's.
- `window()`: the window's size and place, as the app keeps them in
  windows.json.
- `theme(name)`: set the system to `light` or `dark`, with the wallpaper it
  ships for that, and end the script if the system doesn't take it.
- `clock(moment)`: set the clock to a time of the demo's day, and keep the
  system from correcting it. `None` brings the right time back.
- `password(number, secret, kind)`: put a password of the account with this number
  where the app looks for it. The app has started once by then. `kind` is what it
  is for, `password` for the mail.
- `start(look)` and `stop()`: start the app in a look, and end it. `stop` does
  nothing when the app isn't running.
- `focus()`: make the app's window the active one, with nothing over it and the
  pointer beside it. Return whether it is the active one. Where the app may start
  in another look than the one asked for, end the script then.
- `active()`: whether it still is.
- `screen()`: a photograph of the whole screen.
- `place()`: where the window is in that photograph, as left, top, right and
  bottom.
- `cut(whole, place)`: the window without its shadow, clear around it, as an `RGBA`
  image, and where the window's upper left corner is in it. `None` stands for a
  phone's picture, which stays as it is. No image at all stands for a window that
  didn't stand still meanwhile, and has the script begin again.
- `finish()`: take back what a machine mustn't keep. It runs after a failure too.

And if it needs them:

- `click(x, y)`: click there in the window, in points from its corner, and take the
  pointer away again.
- `top(x, y)`: turn the wheel there until what is under it shows its top.
- `choose(file)`: name this file in the system's dialog that asks for one, or give
  False while there is none.
- `escape()`: press Escape.
- `SETTINGS`: settings of the app to add to the demo's.
- `tabs(kept)`: the tabs the app opens with, made from the demo's.
- `refresh()`: copy `DATA` and `CACHE` here again, where the app keeps them on a
  machine of its own. `start` then puts them there and `stop` gets them back.
"""
import contextlib
import importlib
import json
import os
import shutil
import sqlite3
import sys
import time
from pathlib import Path

from PIL import Image

import demo_mailbox as demo
import demo_more
import scenes

FIXTURE = Path(__file__).resolve().parents[2] / "resources/screenshots"
SYSTEMS = {"darwin": "mac", "win32": "windows"}
SENDER_ICONS = 7
# How far from a window's corners it may be clear, in pixels.
CORNER = 80
# How long the clock may stand at the demo's day, and how long it is right again
# then, in seconds. Meanwhile the machine can't reach GitHub, which gives a job up
# that says nothing for ten minutes.
AWAY, BACK = 240, 80
BEGAN = time.monotonic()


def say(*words):
    print(f"{time.monotonic() - BEGAN:6.1f}", *words, flush=True)


def refresh(system):
    if hasattr(system, "refresh"):
        system.refresh()


def until(system, what, seconds, name):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        refresh(system)
        try:
            if what():
                return say(name)
        except sqlite3.Error:
            pass  # The app is still making its store.
        time.sleep(0.4)
    sys.exit(f"never happened: {name}")


def shows_more(system):
    """Whether a picture shows more than the mail."""
    return any(path in scenes.SCENES for paths in system.PICTURES.values() for path in paths)


def made(store, table):
    """Whether all of a store's tables are there, which they are once this one is and
    nothing has changed them for a while."""
    before = []

    def asked():
        there = store.exists() and demo.ask(store, f"SELECT 1 FROM sqlite_master WHERE name = '{table}'")
        before.append(demo.ask(store, "PRAGMA schema_version") if there else None)
        return there and before[-8:] == before[-1:] * 8
    return asked


def fetch_mail(system, count):
    """The app's own first start, then both accounts, then all their mail."""
    store = system.DATA / "flectar-mail.db"
    system.stop()
    shutil.rmtree(system.DATA, ignore_errors=True)
    look = next(iter(system.PICTURES))
    system.start(look)
    until(system, made(store, "labels"), 60, "the app made its store")
    time.sleep(2)
    system.stop()
    more = shows_more(system)
    if more:
        # The app makes these two when somebody first needs them, or at its start in
        # an empty file.
        others = {system.DATA / "flectar-calendar.db": "calendar_connections", system.DATA / "flectar-files.db": "connections"}
        for other in others:
            other.touch()
        system.start(look)
        for other, table in others.items():
            until(system, made(other, table), 60, f"the app made {other.name}")
        time.sleep(2)
        system.stop()
    demo.add_accounts(store)
    if more:
        demo_more.connect(system.DATA)
    con = sqlite3.connect(store)
    settings = demo.SETTINGS | getattr(system, "SETTINGS", {})
    con.execute("INSERT OR REPLACE INTO app_settings VALUES ('settings', ?)", (json.dumps(settings),))
    con.commit()
    con.close()
    for number in range(1, len(demo.ACCOUNTS) + 1):
        system.password(number, demo.PASSWORD, "password")
    for number, kind in demo_more.PASSWORDS if more else []:
        system.password(number, demo.PASSWORD, kind)
    system.start(look)
    until(system, lambda: demo.fetched(store, count), 90, "the app fetched its mail")
    if more:
        try:
            until(system, lambda: demo_more.fetched(system.DATA), 90, "the app fetched the calendars and the contacts")
        except SystemExit:
            say("the calendars and the contacts, as the app says:", demo_more.wrong(system.DATA))
            raise
    time.sleep(5)
    refresh(system)
    for name, state, error in demo.ask(store, "SELECT name, sync_state, sync_error FROM accounts"):
        if state != "idle" or error:
            sys.exit(f"the account {name} isn't well: {state}, {error}")


class Clock:
    # When it was right last.
    right = BEGAN


def report_back(system):
    """Between two pictures, while the app isn't running."""
    if time.monotonic() - Clock.right > AWAY:
        system.clock(None)
        time.sleep(BACK)
        system.clock(demo.TODAY)
        Clock.right = time.monotonic()


def still(system):
    """Wait until the window stands still, so that the scroll bars it shows at
    the start have faded. Return its last photograph, or None if it moves on or
    is no longer the active one."""
    before, same = None, 0
    end = time.monotonic() + 45
    while time.monotonic() < end and system.active():
        whole = system.screen()
        now = whole.crop(system.place()).tobytes()
        same = same + 1 if now == before else 0
        if same == 4:
            return whole if system.active() else None
        before = now
        time.sleep(1.2)
    return None


def framed(picture, corner, size):
    """The window alone, up to its edge. It is clear outside its round corners only."""
    picture = picture.crop((*corner, corner[0] + size[0], corner[1] + size[1]))
    opaque = picture.getchannel("A")
    for right in (False, True):
        for low in (False, True):
            place = (size[0] - CORNER) * right, (size[1] - CORNER) * low
            tip = opaque.getpixel(((size[0] - 1) * right, (size[1] - 1) * low))
            if tip not in (0, 255):
                sys.exit(f"something of a shadow is left at the window's corner: {tip}")
            opaque.paste(255, (*place, place[0] + CORNER, place[1] + CORNER))
    if opaque.getextrema() != (255, 255):
        sys.exit("the window is clear in other places than its corners")
    return picture


def set_up(system, scene, box):
    """What the app opens with. It has ended by then."""
    store = system.DATA / "flectar-mail.db"
    if scene.get("mail", "") not in {"", *box.added}:
        box.added.add(scene["mail"])
        getattr(box, scene["mail"])()
        system.start(next(iter(system.PICTURES)))
        until(system, lambda: demo.fetched(store, box.count), 90, f"the mail for it is there, {scene['mail']}")
        time.sleep(5)
        system.stop()
    con = sqlite3.connect(store)
    kept = json.loads(con.execute("SELECT value FROM app_settings WHERE key = 'settings'").fetchone()[0])
    # Those of another scene go back to what a new app has.
    for name in {name for one in scenes.SCENES.values() for name in one.get("settings", {})}:
        kept.pop(name, None)
    con.execute("UPDATE app_settings SET value = ? WHERE key = 'settings'", (json.dumps(kept | scene.get("settings", {})),))
    con.commit()
    con.close()
    tabs = demo.tabs(store, *scene.get("conversations", ()))
    if hasattr(system, "tabs"):
        tabs = system.tabs(tabs)
    if "tabs" in scene:
        tabs = scene["tabs"](tabs)
    (system.DATA / "tabs.json").write_text(json.dumps(tabs))
    (system.DATA / "windows.json").write_text(json.dumps({"main": system.window()}))
    # What's new would open over the mail otherwise, as after an update.
    (system.DATA / "whats-new.json").write_text('{"seen":"9999.0.0"}')


def visit(system, look, scene, out, box):
    """What somebody did in the app before."""
    for one, start in enumerate(scene.get("before", [])):
        report_back(system)
        set_up(system, {"tabs": start["tabs"]}, box)
        system.clock(demo.TODAY)
        system.start(look)
        time.sleep(12)
        until(system, system.focus, 60, "the window is the active one")
        for number, step in enumerate(start["steps"], 1):
            if callable(step):
                until(system, lambda: step(system, box), 90, f"step {number}, {step.__name__}")
            else:
                system.click(*step)
            time.sleep(4)
            system.screen().save(out / "screens" / f"before-{one}-{number}.png")
        system.stop()


def photograph(system, look, paths, scene, theme, out, box):
    """A start of its own, in the theme the system has by then."""
    system.stop()
    report_back(system)
    if scene.get("before") and scene["turn"] not in box.added:
        for left in (2, 1, 0):
            try:
                visit(system, look, scene, out, box)
                break
            except SystemExit as problem:
                system.screen().save(out / "screens" / f"before-failed-{left}.png")
                if not left:
                    raise
                say("once more:", problem)
                system.stop()
        box.added.add(scene["turn"])
    set_up(system, scene, box)
    system.clock(demo.TODAY)
    system.start(look)
    time.sleep(12)
    clicks = list(scene.get("clicks", []))
    for _ in range(4):
        system.clock(demo.TODAY)
        whole = None
        if system.focus():
            while clicks:
                system.click(*clicks.pop(0))
                time.sleep(4)
            if "top" in scene:
                system.top(*scene["top"])
            whole = still(system)
        picture = None
        if whole:
            whole.save(out / "screens" / f"{look}-{paths[0].replace('/', '-')}-{theme}.png")
            place = system.place()
            if (place[2] - place[0], place[3] - place[1]) != system.SEEN:
                sys.exit(f"the window of {look}, {theme} is at {place}, not {system.SEEN} large")
            picture, corner = system.cut(whole, place)
        if picture:
            break
        say("once more: the window wasn't the active one, or didn't stand still")
    else:
        sys.exit(f"no photograph of {look}, {theme}")
    if corner:
        picture = framed(picture, corner, system.SEEN)
    for path in paths:
        file = out / "pictures" / f"{path}-{theme}.png"
        file.parent.mkdir(parents=True, exist_ok=True)
        picture.save(file, optimize=True)
        say(file.relative_to(out), picture.size)


def main():
    # A runner of our own has the first of them too, and isn't thrown away.
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        sys.exit("This would delete Flectar Mail's data on this computer, with all accounts and mail in it, and change"
                 " the clock, the theme and the screen. It runs only on GitHub's machines (.github/workflows/photographs.yml).")
    name = sys.argv[3] if len(sys.argv) > 3 else SYSTEMS.get(sys.platform)
    if len(sys.argv) < 3 or not name:
        sys.exit(__doc__.split("\n\n")[1].strip() + f"\non one of: {', '.join(SYSTEMS)}")
    app, out = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    system = importlib.import_module(name)
    if asked := sys.argv[4:]:
        unknown = set(asked) - {path for paths in system.PICTURES.values() for path in paths}
        if unknown:
            sys.exit(f"{name} has no picture {', '.join(sorted(unknown))}")
        some = {look: [path for path in paths if path in asked] for look, paths in system.PICTURES.items()}
        system.PICTURES = {look: paths for look, paths in some.items() if paths}
    (out / "screens").mkdir(parents=True, exist_ok=True)
    box = demo.Mailbox(FIXTURE, out / "server.log")
    more, missing = None, []
    try:
        machine = system.prepare(app)
        say(machine)
        (out / "machine.txt").write_text(f"{machine}\n", encoding="utf-8")
        box.start()
        if shows_more(system):
            more = demo_more.serve(FIXTURE, out / "more.log")
        # First at the right time: the senders' icons come over the network,
        # from sites whose certificates are newer than the demo's day.
        fetch_mail(system, box.count)
        icons = system.CACHE / "sender-icons"
        until(system, lambda: icons.is_dir() and len(list(icons.glob("*.icon"))) >= SENDER_ICONS, 40, "the senders' icons are there")
        time.sleep(3)
        system.stop()
        # Then on the demo's day, whose mail the app calls today's.
        Clock.right = time.monotonic()
        system.clock(demo.TODAY)
        # The app takes no icon from its cache that is newer than the clock, and
        # every photograph sets the clock back to the same minute.
        earlier = demo.TODAY.timestamp() - 3600
        for icon in icons.iterdir():
            os.utime(icon, (earlier, earlier))
        fetch_mail(system, box.count)
        system.stop()
        demo.snooze(system.DATA / "flectar-mail.db")
        if more:
            demo_more.favor(system.DATA / "flectar-mail.db")
        shots = [(look, paths, scene) for look in system.PICTURES for scene, paths in scenes.groups(system.PICTURES[look])]
        for turn in sorted({shot[2].get("turn", 0) for shot in shots}):
            some = [shot for shot in shots if shot[2].get("turn", 0) == turn]
            for theme in ("light", "dark") if some else ():
                system.theme(theme)
                for shot in some:
                    if theme not in shot[2].get("themes", [theme]):
                        continue
                    # Another picture may still come well.
                    try:
                        photograph(system, *shot, theme, out, box)
                    except (Exception, SystemExit) as failure:
                        name = f"{shot[1][0]}-{theme}"
                        say("failed:", name, repr(failure))
                        missing.append(name)
                        system.screen().save(out / "screens" / f"failed-{name.replace('/', '-')}.png")
        if missing:
            sys.exit(f"these pictures are missing: {', '.join(missing)}")
    except BaseException as failure:
        say("failed:", repr(failure))
        try:
            system.screen().save(out / "screens/failed.png")
        except (Exception, SystemExit) as error:
            say("no photograph of the failure:", error)
        raise
    finally:
        # From the last to the first, each of them even if one before it failed.
        with contextlib.ExitStack() as after:
            after.callback(box.stop)
            if more:
                after.callback(more.shutdown)
            after.callback(system.finish)
            after.callback(system.clock, None)
            after.callback(system.stop)


if __name__ == "__main__":
    main()
