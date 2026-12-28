"""KDE Plasma for photograph.py: KWin on a screen it makes itself, with Plasma's
own desktop and panel on it.
"""
import os
import re
import threading
import time

import dbus
from PIL import Image

import linux
from linux import (CACHE, DATA, SCALE, SCREEN, SEEN, State, clock, finish, keep, keyring, password, run, start, stop,  # noqa: F401
                   wait)

PICTURES = {"flectar": ["frameless/linux-kde"]}
THEMES = {"light": "org.kde.breeze.desktop", "dark": "org.kde.breezedark.desktop"}
MINE = "workspace.windowList().find(w => w.resourceClass.includes('flectar'))"


def ask(script):
    """Have KWin run a script of its own language, and return the line it prints."""
    file, mark = State.work / "script.js", f"photographs-{time.monotonic_ns()}"
    file.write_text(f"const said = (() => {{ {script} }})(); print('{mark}', said);")
    number = run("qdbus-qt6", "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting.loadScript", file, mark)
    run("qdbus-qt6", "org.kde.KWin", f"/Scripting/Script{number}", "org.kde.kwin.Script.run")
    for _ in range(20):
        found = re.search(rf"{mark} (.*)", (State.work / "kwin.log").read_text(errors="replace"))
        if found:
            break
        time.sleep(0.1)
    run("qdbus-qt6", "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting.unloadScript", mark, must=False)
    return found[1].strip() if found else None


def photograph(method, *words, **options):
    """What KWin gives a program that takes photographs, such as Spectacle."""
    bus = dbus.SessionBus()
    kwin = dbus.Interface(bus.get_object("org.kde.KWin", "/org/kde/KWin/ScreenShot2"), "org.kde.KWin.ScreenShot2")
    read, write = os.pipe()
    pieces = []

    def collect():
        with os.fdopen(read, "rb") as pipe:
            pieces.append(pipe.read())
    reader = threading.Thread(target=collect)
    reader.start()
    try:
        about = getattr(kwin, method)(*words, dbus.Dictionary(options | {"native-resolution": True}, signature="sv"), dbus.types.UnixFd(write))
    finally:
        os.close(write)
    reader.join(20)
    # QImage's numbers for how a pixel is laid out: without clearness, with it, and with it
    # already in the colors.
    layouts = {4: ("RGB", "BGRX"), 5: ("RGBA", "BGRA"), 6: ("RGBa", "BGRa"), 16: ("RGB", "RGBX"), 17: ("RGBA", "RGBA"), 18: ("RGBa", "RGBa")}
    size, kind = (int(about["width"]), int(about["height"])), int(about["format"])
    if kind not in layouts:
        raise SystemExit(f"KWin's photograph has the format {kind}")
    mode, raw = layouts[kind]
    found = Image.frombuffer(mode, size, pieces[0], "raw", raw, int(about["stride"]), 1).copy()
    return found.convert("RGBA") if mode == "RGBa" else found


def prepare(app):
    State.app = app
    keyring()
    os.environ |= {"XDG_SESSION_TYPE": "wayland", "QT_QPA_PLATFORM": "wayland", "KDE_FULL_SESSION": "true", "KDE_SESSION_VERSION": "6",
                   "KWIN_SCREENSHOT_NO_PERMISSION_CHECKS": "1", "KWIN_WAYLAND_NO_PERMISSION_CHECKS": "1",
                   "QT_FORCE_STDERR_LOGGING": "1", "QT_LOGGING_RULES": "kwin_scripting.debug=true;js.debug=true;qml.debug=true"}
    keep("kwin.log", "kwin_wayland", "--virtual", "--no-lockscreen", "--socket", "wayland-photographs",
         "--width", str(SCREEN[0] // SCALE), "--height", str(SCREEN[1] // SCALE), "--scale", str(SCALE))
    os.environ["WAYLAND_DISPLAY"] = "wayland-photographs"
    wait(lambda: run("qdbus-qt6", "org.kde.KWin", "/KWin", must=False), 40, "KWin has started")
    run("dbus-update-activation-environment", "--all")
    keep("plasma.log", "plasmashell")
    time.sleep(12)
    # Plasma takes a screen it doesn't know for one of common density.
    name = ask("return workspace.screens[0].name;")
    run("kscreen-doctor", f"output.{name}.scale.{SCALE}")
    wait(lambda: ask("return workspace.screens[0].devicePixelRatio;") == str(SCALE), 20, "the screen has its scale")
    time.sleep(3)
    # Plasma's own services. One of them (kde-gtk-config) tells other apps which buttons
    # KWin gives a window.
    keep("kded.log", "kded6")
    wait(lambda: "minimize,maximize,close" in run("gsettings", "get", "org.gnome.desktop.wm.preferences", "button-layout"), 30,
         "other apps know of KWin's three buttons")
    print("buttons:", run("gsettings", "get", "org.gnome.desktop.wm.preferences", "button-layout"), flush=True)
    if screen().size != SCREEN:
        raise SystemExit(f"the screen is {screen().size}")
    return f"{linux.version(app)}, {run('kwin_wayland', '--version')}"


def window():
    return {"width": SEEN[0] // SCALE, "height": SEEN[1] // SCALE}


def theme(name):
    run("plasma-apply-lookandfeel", "--apply", THEMES[name])
    time.sleep(6)


def focus():
    x, y = (SCREEN[0] // SCALE - window()["width"]) // 2, (SCREEN[1] // SCALE - 44 - window()["height"]) // 2
    ask(f"const w = {MINE}; if (!w) return 'none'; const g = w.frameGeometry;"
        f" w.frameGeometry = {{x: {x}, y: {y}, width: g.width, height: g.height}}; workspace.activeWindow = w; return 'moved';")
    time.sleep(1)
    return active()


def active():
    return ask(f"return workspace.activeWindow === {MINE};") == "true"


def screen():
    return photograph("CaptureWorkspace").convert("RGB")


def place():
    x, y, width, height = map(float, ask(f"const g = {MINE}.frameGeometry; return [g.x, g.y, g.width, g.height].join(' ');").split())
    return tuple(round(SCALE * value) for value in (x, y, x + width, y + height))


def cut(whole, place):
    """KWin's own photograph of the window, without a shadow."""
    number = ask(f"return {MINE}.internalId;")
    window = photograph("CaptureWindow", number, **{"include-shadow": False, "include-decoration": True}).convert("RGBA")
    left, top, right, bottom = window.getchannel("A").point(lambda v: 255 if v == 255 else 0).getbbox()
    print("KWin's photograph of the window:", window.size, (left, top, right, bottom), place, flush=True)
    return window, (left, top)
