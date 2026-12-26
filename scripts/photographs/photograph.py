#!/usr/bin/env python3
"""Photograph the released app for the README, as people see it.

    python scripts/photographs/photograph.py APP OUT [SYSTEM]

The system takes every photograph, from its screen: the app as it was released,
and the system's own wallpaper behind it. Afterwards the window is cut out along
its own edge. No color is changed and nothing is scaled.

GitHub's machines have no screen of high resolution, so one is added. On a Mac,
where macOS leaves its wallpaper off that screen, the same file is shown in a
window under all others, and transparency, motion and scroll bars are set as on a
new Mac. Windows draws Mica without a graphics card. The clock stands at the demo
mail's day.

OUT gets `pictures`, laid out as resources/screenshots, and `screens`, the uncut
photographs. It runs only on GitHub's machines, which are thrown away: it deletes
the app's data and changes the passwords, the clock, the theme and the screen.
.github/workflows/photographs.yml starts it.

The app fetches the README's demo mailbox itself, from a small mail server on
this machine (demo_mailbox.py and demo_server.py).

What differs between systems is in one module for each, such as windows.py. SYSTEM
is the module's name, such as iphone, and the machine's own when it is left out. A
module has:

- `PICTURES`: the looks to photograph, each with the pictures it becomes, by
  their path in resources/screenshots without the theme and `.png`.
- `SEEN`: the size every picture has, in pixels.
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
- `password(number, secret)`: put the password of the account with this number
  where the app looks for it. The app has started once by then.
- `start(look)` and `stop()`: start the app in a look, and end it. `stop` does
  nothing when the app isn't running.
- `focus()`: make the app's window the active one, with nothing over it and the
  pointer beside it. Return whether it is the active one. Where the app may start
  in another look than the one asked for, end the script then.
- `active()`: whether it still is.
- `screen()`: a photograph of the whole screen.
- `place()`: where the window is in that photograph, as left, top, right and
  bottom.
- `outline(place)`: the part of `place` to keep, as a box in it, and how opaque
  the window is at each pixel of that part, as an `L` image.
- `finish()`: take back what a machine mustn't keep. It runs after a failure too.

And if it needs them:

- `SETTINGS`: settings of the app to add to the demo's.
- `tabs(kept)`: the tabs the app opens with, made from the demo's.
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

import demo_mailbox as demo

FIXTURE = Path(__file__).resolve().parents[2] / "resources/screenshots"
SYSTEMS = {"darwin": "mac", "win32": "windows"}
SENDER_ICONS = 7
BEGAN = time.monotonic()


def say(*words):
    print(f"{time.monotonic() - BEGAN:6.1f}", *words, flush=True)


def until(what, seconds, name):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        try:
            if what():
                return say(name)
        except sqlite3.Error:
            pass  # The app is still making its store.
        time.sleep(0.4)
    sys.exit(f"never happened: {name}")


def fetch_mail(system, count):
    """The app's own first start, then both accounts, then all their mail."""
    store = system.DATA / "flectar-mail.db"
    system.stop()
    shutil.rmtree(system.DATA, ignore_errors=True)
    look = next(iter(system.PICTURES))
    system.start(look)
    until(lambda: store.exists() and demo.ask(store, "SELECT 1 FROM labels"), 60, "the app made its store")
    time.sleep(3)
    system.stop()
    demo.add_accounts(store)
    con = sqlite3.connect(store)
    settings = demo.SETTINGS | getattr(system, "SETTINGS", {})
    con.execute("INSERT OR REPLACE INTO app_settings VALUES ('settings', ?)", (json.dumps(settings),))
    con.commit()
    con.close()
    for number in range(1, len(demo.ACCOUNTS) + 1):
        system.password(number, demo.PASSWORD)
    system.start(look)
    until(lambda: demo.fetched(store, count), 90, "the app fetched its mail")
    time.sleep(5)
    for name, state, error in demo.ask(store, "SELECT name, sync_state, sync_error FROM accounts"):
        if state != "idle" or error:
            sys.exit(f"the account {name} isn't well: {state}, {error}")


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


def photograph(system, look, theme, out):
    """A start of its own, in the theme the system has by then."""
    system.stop()
    tabs = demo.tabs(system.DATA / "flectar-mail.db")
    if hasattr(system, "tabs"):
        tabs = system.tabs(tabs)
    (system.DATA / "tabs.json").write_text(json.dumps(tabs))
    (system.DATA / "windows.json").write_text(json.dumps({"main": system.window()}))
    system.clock(demo.TODAY)
    system.start(look)
    time.sleep(12)
    for _ in range(4):
        system.clock(demo.TODAY)
        whole = still(system) if system.focus() else None
        if whole:
            break
        say("once more: the window wasn't the active one, or didn't stand still")
    else:
        sys.exit(f"no photograph of {look}, {theme}")
    name = f"{look}-{theme}.png"
    whole.save(out / "screens" / name)
    place = system.place()
    box, opaque = system.outline(place)
    picture = whole.crop(place).crop(box)
    if picture.size != system.SEEN:
        sys.exit(f"the picture of {look}, {theme} is {picture.size}, not {system.SEEN}")
    picture.putalpha(opaque)
    for path in system.PICTURES[look]:
        file = out / "pictures" / f"{path}-{theme}.png"
        file.parent.mkdir(parents=True, exist_ok=True)
        picture.save(file, optimize=True)
        say(file.relative_to(out), picture.size)


def main():
    # A runner of our own has the first of them too, and isn't thrown away.
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        sys.exit("This would delete Flectar Mail's data on this computer, with all accounts and mail in it, and change"
                 " the clock, the theme and the screen. It runs only on GitHub's machines (.github/workflows/photographs.yml).")
    name = sys.argv[3] if len(sys.argv) == 4 else SYSTEMS.get(sys.platform)
    if len(sys.argv) not in (3, 4) or not name:
        sys.exit(__doc__.split("\n\n")[1].strip() + f"\non one of: {', '.join(SYSTEMS)}")
    app, out = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    system = importlib.import_module(name)
    (out / "screens").mkdir(parents=True, exist_ok=True)
    box = demo.Mailbox(FIXTURE, out / "server.log")
    try:
        say(system.prepare(app))
        box.start()
        # First at the right time: the senders' icons come over the network,
        # from sites whose certificates are newer than the demo's day.
        fetch_mail(system, box.count)
        icons = system.CACHE / "sender-icons"
        until(lambda: icons.is_dir() and len(list(icons.glob("*.icon"))) >= SENDER_ICONS, 40, "the senders' icons are there")
        time.sleep(3)
        system.stop()
        # Then on the demo's day, whose mail the app calls today's.
        system.clock(demo.TODAY)
        # The app takes no icon from its cache that is newer than the clock, and
        # every photograph sets the clock back to the same minute.
        earlier = demo.TODAY.timestamp() - 3600
        for icon in icons.iterdir():
            os.utime(icon, (earlier, earlier))
        fetch_mail(system, box.count)
        system.stop()
        demo.snooze(system.DATA / "flectar-mail.db")
        for theme in ("light", "dark"):
            system.theme(theme)
            for look in system.PICTURES:
                photograph(system, look, theme, out)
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
            after.callback(system.finish)
            after.callback(system.clock, None)
            after.callback(system.stop)


if __name__ == "__main__":
    main()
