"""GNOME for photograph.py: its own shell, on a screen it makes itself.

`gnome-shell --headless` is GNOME's own way to run without a screen. Its unsafe
mode lets a script take photographs, as GNOME's own tests do, and changes nothing
that is seen.
"""
import json
import os
import subprocess
import time

import linux
from linux import (CACHE, DATA, SCALE, SCREEN, SEEN, State, clock, finish, keep, keyring, password, picture, run, start,  # noqa: F401
                   stop, wait)

PICTURES = {"flectar": ["frameless/linux-gnome", "frameless/linux-gnome-thread", "frameless/linux-gnome-calendar",
                        "frameless/linux-gnome-contacts"]}
MINE = "global.get_window_actors().map(a => a.meta_window).find(w => (w.get_wm_class() ?? '').includes('flectar'))"


def ask(script):
    """Have the shell run a line of JavaScript, and return what it says."""
    said = subprocess.run(["gdbus", "call", "--session", "--dest", "org.gnome.Shell", "--object-path", "/org/gnome/Shell",
                           "--method", "org.gnome.Shell.Eval", script], capture_output=True, text=True, timeout=30).stdout.strip()
    if not said.startswith("(true, "):
        return None
    text = said[len("(true, '"):-2]
    return json.loads(text) if text else None


def photograph(method, *words):
    """GNOME says whether it took one. It may not while the screen changes."""
    file = State.work / "photograph.png"
    for _ in range(5):
        file.unlink(missing_ok=True)
        said = run("gdbus", "call", "--session", "--dest", "org.gnome.Shell.Screenshot", "--object-path", "/org/gnome/Shell/Screenshot",
                   "--method", f"org.gnome.Shell.Screenshot.{method}", *words, file, must=False)
        # It answers before the file is whole.
        for _ in range(20):
            if file.exists() and file.read_bytes()[-8:-4] == b"IEND":
                return file
            time.sleep(0.25)
    print((State.work / "shell.log").read_text(errors="replace")[-4000:], flush=True)
    raise SystemExit(f"GNOME takes no photograph: {said!r}, {file.stat().st_size if file.exists() else 'no'} bytes")


def prepare(app):
    State.app = app
    keyring()
    # A new GNOME greets with a window over all others.
    run("gsettings", "set", "org.gnome.shell", "welcome-dialog-last-shown-version", "9999")
    keep("shell.log", "gnome-shell", "--headless", "--unsafe-mode", "--no-x11", "--wayland-display", "wayland-photographs",
         "--virtual-monitor", f"{SCREEN[0]}x{SCREEN[1]}")
    os.environ["WAYLAND_DISPLAY"] = "wayland-photographs"
    run("dbus-update-activation-environment", "--all")
    wait(lambda: ask("Main.layoutManager._startingUp === false") is True, 60, "GNOME has started")
    run("gdctl", "set", "--logical-monitor", "--primary", "--monitor", "Meta-0", "--scale", SCALE)
    ask("Main.overview.hide(); true")
    wait(lambda: screen().size == SCREEN and ask("global.display.get_monitor_scale(0)") == SCALE, 20, "the screen has its scale")
    return f"{linux.version(app)}, {run('gnome-shell', '--version')}"


def window():
    return {"width": SEEN[0] // SCALE, "height": SEEN[1] // SCALE}


def theme(name):
    run("gsettings", "set", "org.gnome.desktop.interface", "color-scheme", "prefer-dark" if name == "dark" else "default")


def focus():
    # In the middle of the room under the bar.
    x, y = (SCREEN[0] // SCALE - window()["width"]) // 2, 40 + (SCREEN[1] // SCALE - 40 - window()["height"]) // 2
    ask(f"Main.overview.hide(); const w = {MINE}; w.move_frame(true, {x}, {y}); w.activate(global.get_current_time()); true")
    return active()


def active():
    return ask(f"global.display.focus_window === {MINE} && !Main.overview.visible") is True


def hand(what):
    """A mouse made in the shell, as its keyboard on the screen makes one of its own."""
    made = ("globalThis.mouse ??= global.stage.context.get_backend().get_default_seat()"
            ".create_virtual_device(imports.gi.Clutter.InputDeviceType.POINTER_DEVICE)")
    if ask(f"{made}; mouse.{what.replace('(', '(imports.gi.GLib.get_monotonic_time(), ', 1)}; true") is not True:
        raise SystemExit(f"GNOME takes no {what}")
    time.sleep(0.15)


def point(x, y):
    left, top, _, _ = place()
    hand(f"notify_absolute_motion({left / SCALE + x}, {top / SCALE + y})")
    time.sleep(0.3)


def click(x, y):
    point(x, y)
    for state in ("PRESSED", "RELEASED"):
        hand(f"notify_button(1, imports.gi.Clutter.ButtonState.{state})")
    point(-20, y)


def top(x, y):
    point(x, y)
    for _ in range(20):
        hand("notify_discrete_scroll(imports.gi.Clutter.ScrollDirection.UP, imports.gi.Clutter.ScrollSource.WHEEL)")
    time.sleep(1)
    point(-20, y)


def screen():
    return picture(photograph("Screenshot", "false", "false"), "RGB")


def place():
    x, y, width, height = ask(f"const r = {MINE}.get_frame_rect(); [r.x, r.y, r.width, r.height]")
    return tuple(round(SCALE * value) for value in (x, y, x + width, y + height))


def cut(whole, place):
    """GNOME's own photograph of the window, which has its corners."""
    window = picture(photograph("ScreenshotWindow", "true", "false", "false"), "RGBA")
    left, top, right, bottom = window.getchannel("A").point(lambda v: 255 if v == 255 else 0).getbbox()
    print("GNOME's photograph of the window:", window.size, (left, top, right, bottom), place, flush=True)
    return window, (left, top)
