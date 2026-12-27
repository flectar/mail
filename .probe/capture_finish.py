#!/usr/bin/env python3
"""What the last parts of the Windows-style look do in the real app on Windows.

Usage: python capture_finish.py PART OUT_DIR APP_EXE SEED_DB
PART is theme, bars, contrast, windows, stuck, tips, menus, live or pages."""
import ctypes
import json
import os
import shutil
import subprocess
import sys
import time
import winreg
from ctypes import wintypes
from pathlib import Path

import numpy as np
from PIL import ImageGrab

import capture_app as c

PART, OUT, EXE, SEED = sys.argv[1], Path(sys.argv[2]), str(Path(sys.argv[3]).resolve()), Path(sys.argv[4]).resolve()
OUT.mkdir(parents=True, exist_ok=True)
user32 = c.user32
user32.SetForegroundWindow.argtypes = [wintypes.HWND]
user32.GetSysColor.restype = wintypes.DWORD
FACTS = []


def say(what, **facts):
    FACTS.append({"what": what, **facts})
    print(what, json.dumps(facts), flush=True)


def check(what, right, **facts):
    say(("OK   " if right else "NO   ") + what, **facts)
    return right


def seed(**fields):
    path = c.database()
    path.parent.mkdir(parents=True, exist_ok=True)
    for old in path.parent.glob("flectar-mail.db*"):
        old.unlink()
    shutil.copy(SEED, path)
    c.save_settings(**fields)


def start(**fields):
    seed(**fields)
    app = c.App(EXE)
    app.wait_for(c.METRIC_PREFIX, c.READY_EVENT, 90)
    hwnd = app.window()
    c.place(hwnd)
    app.drain(2.0)
    c.activate(hwnd)
    app.drain(0.6)
    return app, hwnd


def at(hwnd, x, y):
    left, top, width, height = c.client_on_screen(hwnd)
    scale = user32.GetDpiForWindow(hwnd) / 96
    x, y = round(x * scale), round(y * scale)
    return left + (x if x >= 0 else width + x), top + (y if y >= 0 else height + y)


def move(hwnd, x, y):
    user32.SetCursorPos(*at(hwnd, x, y))


def press(down):
    user32.mouse_event(0x0002 if down else 0x0004, 0, 0, 0, None)


def click(app, hwnd, x, y, wait=0.8):
    c.click(*at(hwnd, x, y))
    app.drain(wait)


def under(x, y):
    """The window that a press at this place of the screen reaches."""
    class Point(ctypes.Structure):
        _fields_ = [("x", ctypes.c_long), ("y", ctypes.c_long)]
    user32.WindowFromPoint.restype = wintypes.HWND
    user32.WindowFromPoint.argtypes = [Point]
    user32.GetAncestor.restype = wintypes.HWND
    hwnd = user32.GetAncestor(wintypes.HWND(user32.WindowFromPoint(Point(x, y))), 2)
    return hwnd, title(hwnd)


def title(hwnd):
    text = ctypes.create_unicode_buffer(200)
    user32.GetWindowTextW(wintypes.HWND(hwnd), text, 200)
    kind = ctypes.create_unicode_buffer(200)
    user32.GetClassNameW(wintypes.HWND(hwnd), kind, 200)
    return f"{text.value} [{kind.value}]"


def close_notices():
    """Close what Windows Server says about its paging file at the start."""
    found = []

    def collect(hwnd, _):
        if user32.IsWindowVisible(hwnd) and title(hwnd).startswith("System Properties"):
            found.append(hwnd)
        return True

    user32.EnumWindows(c.ENUM_WINDOWS(collect), 0)
    for hwnd in found:
        user32.PostMessageW(hwnd, c.WM_CLOSE, 0, 0)
    return len(found)


def opened_by(app, known, act, seconds=8):
    """The window that comes when act is done, which is done once more when none does."""
    for attempt in range(2):
        act()
        began = time.monotonic()
        while time.monotonic() - began < seconds:
            app.drain(0.2)
            new = [w for w in c.app_windows(app.process.pid) if w not in known]
            if new:
                app.drain(1.0)
                return new[0], round(time.monotonic() - began - 1.0, 1), attempt
        front_now = user32.GetForegroundWindow()
        say("nothing opened", attempt=attempt, front=title(front_now), at_the_pointer=under(*pointer())[1])
    return None, None, None


def pointer():
    point = wintypes.POINT()
    user32.GetCursorPos(ctypes.byref(point))
    return point.x, point.y


def front(hwnd):
    # A minimized window only comes back when it is restored.
    user32.ShowWindow(hwnd, 9 if user32.IsIconic(hwnd) else 5)
    # A press of Alt lets a program that isn't in front bring a window there.
    user32.keybd_event(0x12, 0, 0, None)
    user32.SetForegroundWindow(hwnd)
    user32.keybd_event(0x12, 0, 2, None)
    time.sleep(0.4)
    return user32.GetForegroundWindow() == hwnd


def shot(hwnd, name):
    return c.photograph(hwnd, OUT / f"{name}.png")


def grab(hwnd, x0, y0, x1, y1):
    left, top = at(hwnd, x0, y0)
    right, bottom = at(hwnd, x1, y1)
    return ImageGrab.grab(bbox=(left, top, right, bottom), all_screens=True)


def announce_once(name="ImmersiveColorSet"):
    result = ctypes.c_size_t()
    user32.SendMessageTimeoutW(wintypes.HWND(0xFFFF), 0x001A, 0, name, 0x0002, 2000, ctypes.byref(result))


def write_mode(light):
    with winreg.CreateKey(winreg.HKEY_CURRENT_USER, c.PERSONALIZE) as handle:
        winreg.SetValueEx(handle, "AppsUseLightTheme", 0, winreg.REG_DWORD, int(light))


def mode():
    return "light" if c.registry_value(winreg.HKEY_CURRENT_USER, c.PERSONALIZE, "AppsUseLightTheme") else "dark"


def looks(hwnd):
    page = c.page_color(hwnd)
    return "dark" if sum(page) / 3 < 110 else "light"


def end_settings():
    subprocess.run(["taskkill", "/F", "/IM", "SystemSettings.exe"], capture_output=True, check=False)


# A package that holds the look beside the app's own has a row more above the cards.
CARDS_AT = 385 + int(os.environ.get("ROW_ABOVE", "0"))
CARDS = {"System": 544, "Dark": 836, "Light": 1128}


def theme():
    """The app's System theme as Windows changes between light and dark."""
    c.set_system_light(True)
    app, hwnd = start(theme="system")
    check("started on a light system", looks(hwnd) == "light", app=looks(hwnd), dwm=c.window_attributes(hwnd))
    for light in (False, True, False, True):
        write_mode(light)
        announce_once()
        app.drain(2.5)
        want = "light" if light else "dark"
        check(f"Windows turned {want} and said so once", looks(hwnd) == want, app=looks(hwnd),
              dwm=c.window_attributes(hwnd))
        shot(hwnd, f"once-{len(FACTS)}-{want}")
    for name in ("dark.theme", "aero.theme"):
        path = Path(r"C:\Windows\Resources\Themes") / name
        if not path.exists():
            say(f"{name} isn't there", files=[p.name for p in path.parent.glob("*.theme")])
            continue
        os.startfile(path)
        app.drain(8.0)
        end_settings()
        app.drain(1.0)
        front(hwnd)
        app.drain(1.0)
        check(f"{name} opened, as Windows' own settings do it", looks(hwnd) == mode(), system=mode(),
              app=looks(hwnd), dwm=c.window_attributes(hwnd))
        shot(hwnd, f"file-{name}")
    # The app's own light or dark, and back to the system's (#431).
    click(app, hwnd, 24, -28, 2.0)
    for light in (False, True):
        c.set_system_light(light)
        app.drain(1.5)
        system = "light" if light else "dark"
        own = "Dark" if light else "Light"
        for card, want in ((own, own.lower()), ("System", system)):
            click(app, hwnd, CARDS[card], CARDS_AT, 1.5)
            c.park_cursor()
            app.drain(0.5)
            check(f"on a {system} system, chose {card}", looks(hwnd) == want, app=looks(hwnd),
                  dwm=c.window_attributes(hwnd))
            shot(hwnd, f"chose-{card}-on-{system}")
    c.set_system_light(True)
    app.close()


def shift(before, after):
    """By how many pixels the content went up from one picture to the other."""
    a, b = (np.asarray(p.convert("L"), dtype=np.int16)[:, ::3] for p in (before, after))
    height = a.shape[0]
    best = (1e9, 0)
    for s in range(-height * 3 // 4, height * 3 // 4 + 1):
        p, q = (a[s:], b[:height - s]) if s >= 0 else (a[:height + s], b[-s:])
        best = min(best, (float(np.abs(p - q).mean()), s))
    return best[1], round(best[0], 2)


def bars():
    """The scroll bar of the mail list."""
    # Animations in Windows, which the app follows. SPI_SETCLIENTAREAANIMATION
    user32.SystemParametersInfoW(0x1043, 0, ctypes.c_void_p(1), 2)
    for name in ("light", "dark"):
        app, hwnd = start(theme=name)
        bar = 663
        content = lambda: grab(hwnd, 330, 130, 640, 850)  # noqa: E731
        strip = lambda: grab(hwnd, 620, 88, 690, 871)  # noqa: E731
        strip().save(OUT / f"{name}-0-nothing-moves.png")
        for i in range(8):
            move(hwnd, 480 + i * 3, 400)
            time.sleep(0.03)
        app.drain(0.3)
        strip().save(OUT / f"{name}-1-pointer-moves.png")
        move(hwnd, bar, 500)
        began, pictures = time.monotonic(), []
        while time.monotonic() - began < 0.9:
            pictures.append((time.monotonic() - began, strip()))
            time.sleep(0.03)
        for moment, picture in pictures:
            picture.save(OUT / f"{name}-2-on-the-bar-{round(moment * 1000):04d}.png")
        before = content()

        def pressed(what, hold, want=None):
            nonlocal before
            press(True)
            time.sleep(hold)
            if hold > 0.3:
                strip().save(OUT / f"{name}-3-{what}-held.png")
            press(False)
            app.drain(0.35)
            now = content()
            moved, rest = shift(before, now)
            before = now
            if want is None:
                say(f"{name}: {what}", up=moved, difference=rest)
            else:
                check(f"{name}: {what}", moved == want, up=moved, difference=rest)

        move(hwnd, bar, -6)
        time.sleep(0.2)
        pressed("the lower arrow", 0.05, 16)
        pressed("the lower arrow again", 0.05, 16)
        pressed("the lower arrow for 0.8 s", 0.8)
        move(hwnd, bar, 98)
        time.sleep(0.2)
        pressed("the upper arrow", 0.05, -16)
        move(hwnd, bar, 700)
        time.sleep(0.2)
        pressed("the track under the thumb", 0.05)
        shot(hwnd, f"{name}-4-paged")
        move(hwnd, 480, 420)
        began, pictures = time.monotonic(), []
        while time.monotonic() - began < 3.0:
            pictures.append((time.monotonic() - began, strip()))
            time.sleep(0.08)
        for moment, picture in pictures:
            picture.save(OUT / f"{name}-5-off-the-bar-{round(moment * 1000):04d}.png")
        app.close()
    # Settings > Accessibility > Visual effects > Always show scrollbars.
    app, hwnd = start(theme="light")
    with winreg.CreateKey(winreg.HKEY_CURRENT_USER, r"Control Panel\Accessibility") as handle:
        winreg.SetValueEx(handle, "DynamicScrollbars", 0, winreg.REG_DWORD, 0)
    announce_once("Accessibility")
    announce_once()
    c.park_cursor()
    app.drain(3.0)
    shot(hwnd, "always-shown-while-it-runs")
    app.close()
    app, hwnd = start(theme="light")
    app.drain(2.5)
    shot(hwnd, "always-shown-from-the-start")
    app.close()
    with winreg.CreateKey(winreg.HKEY_CURRENT_USER, r"Control Panel\Accessibility") as handle:
        winreg.SetValueEx(handle, "DynamicScrollbars", 0, winreg.REG_DWORD, 1)


NAMES = {"Window": 5, "WindowText": 8, "Hotlight": 26, "GrayText": 17, "Highlight": 13, "HighlightText": 14,
         "ButtonFace": 15, "ButtonText": 18}


def colors():
    found = {}
    for name, index in NAMES.items():
        value = user32.GetSysColor(index)
        found[name] = "#%02x%02x%02x" % (value & 255, value >> 8 & 255, value >> 16 & 255)
    return found


def contrast():
    """The four contrast themes, one after another under the running app."""
    app, hwnd = start(theme="light", composeInWindow=True)
    shot(hwnd, "before")
    themes = Path(r"C:\Windows\Resources\Ease of Access Themes")
    for name in ("hcblack", "hcwhite", "hc1", "hc2"):
        os.startfile(themes / f"{name}.theme")
        app.drain(9.0)
        end_settings()
        c.clear_desktop()
        app.drain(1.0)
        front(hwnd)
        c.place(hwnd)
        app.drain(1.5)
        say(name, on=bool(c.high_contrast().dwFlags & 1), colors=colors(), front=user32.GetForegroundWindow() == hwnd)
        click(app, hwnd, 24, 68, 0.8)
        click(app, hwnd, 480, 130, 1.5)
        move(hwnd, 480, 300)
        app.drain(0.5)
        shot(hwnd, f"{name}-mail")
        move(hwnd, 612, 67)
        app.drain(1.3)
        shot(hwnd, f"{name}-help")
        for view, y in (("calendar", 108), ("contacts", 188), ("settings", -28)):
            click(app, hwnd, 24, y, 1.6)
            c.park_cursor()
            app.drain(0.3)
            shot(hwnd, f"{name}-{view}")
        # The composer's own window, with the caption Windows draws.
        click(app, hwnd, 24, 68, 0.8)
        other, _, _ = opened_by(app, {hwnd}, lambda: c.click(*at(hwnd, 168, 67)))
        if other:
            user32.SetWindowPos(other, None, 420, 220, 900, 620, 0x0004 | 0x0010)
            app.drain(0.8)
            shot(other, f"{name}-composer")
            user32.PostMessageW(other, c.WM_CLOSE, 0, 0)
            app.drain(1.0)
    c.set_high_contrast(False)
    app.drain(8.0)
    front(hwnd)
    app.drain(1.0)
    shot(hwnd, "after")
    say("after", on=bool(c.high_contrast().dwFlags & 1), looks=looks(hwnd))
    app.close()


def windows():
    """The caption of a composer's and a conversation's window, which Windows draws."""
    for own, light in (("dark", True), ("light", False), ("system", False), ("system", True)):
        system = "light" if light else "dark"
        name = f"{own}-on-{system}"
        c.set_system_light(light)
        app, hwnd = start(theme=own, composeInWindow=True)
        want = int((system if own == "system" else own) == "dark")
        composer, after, _ = opened_by(app, {hwnd}, lambda: c.click(*at(hwnd, 168, 67)))
        if composer:
            say(f"{name}: the composer came", after=after, title=title(composer))
            user32.SetWindowPos(composer, None, 900, 330, 860, 600, 0x0004 | 0x0010)
        front(hwnd)
        app.drain(0.5)

        def twice():
            for _ in range(2):
                c.click(*at(hwnd, 480, 214))

        conversation, after, _ = opened_by(app, {hwnd, composer}, twice)
        if conversation:
            say(f"{name}: the conversation came", after=after, title=title(conversation))
            user32.SetWindowPos(conversation, None, 480, 160, 860, 600, 0x0004 | 0x0010)
        app.drain(0.8)
        found = {"main": hwnd, "composer": composer, "conversation": conversation}

        def state(when, want):
            for kind, window in found.items():
                if not window:
                    say(f"{name}: no window of the {kind}")
                    continue
                dark = c.window_attributes(window)["dark"]
                check(f"{name}, {when}: the {kind}'s frame is {'dark' if want else 'light'}", dark == want, dark=dark)
                if kind != "main":
                    front(window)
                    app.drain(0.6)
                    shot(window, f"{name}-{when}-{kind}")

        state("opened", want)
        if own == "system":
            # Windows changes while they are open.
            c.set_system_light(not light)
            app.drain(1.5)
            state("windows-changed", int(light))
        else:
            # The user picks the other one in Settings while they are open.
            front(hwnd)
            click(app, hwnd, 24, -28, 1.6)
            click(app, hwnd, CARDS["Light" if own == "dark" else "Dark"], CARDS_AT, 1.5)
            shot(hwnd, f"{name}-changed-main")
            state("changed", 1 - want)
            front(hwnd)
            click(app, hwnd, CARDS["System"], CARDS_AT, 1.5)
            state("to-system", int(not light))
        app.process.kill()
        app.process.wait()
    c.set_system_light(True)


class GuiThreadInfo(ctypes.Structure):
    _fields_ = [("cbSize", wintypes.DWORD), ("flags", wintypes.DWORD), ("active", wintypes.HWND),
                ("focus", wintypes.HWND), ("capture", wintypes.HWND), ("menu", wintypes.HWND),
                ("move", wintypes.HWND), ("caret", wintypes.HWND), ("rect", wintypes.RECT)]


def cpu(process):
    """The processor time that the app has used so far, in seconds."""
    times = [wintypes.FILETIME() for _ in range(4)]
    ctypes.windll.kernel32.GetProcessTimes(wintypes.HANDLE(int(process._handle)), *map(ctypes.byref, times))
    return sum((t.dwHighDateTime << 32) + t.dwLowDateTime for t in times[2:]) / 1e7


def answers(hwnd):
    """How long the window's thread takes to answer, in milliseconds."""
    # A library of its own: the one that broadcasts a setting takes a text here.
    ask = ctypes.WinDLL("user32").SendMessageTimeoutW
    result, began = ctypes.c_size_t(), time.monotonic()
    done = ask(wintypes.HWND(hwnd), 0, 0, 0, 0x0002, 3000, ctypes.byref(result))
    return round((time.monotonic() - began) * 1000, 1) if done else None


def every_window(pid):
    """All top-level windows of the app, those that don't show too."""
    found = []

    def collect(hwnd, _):
        process, rect = wintypes.DWORD(), wintypes.RECT()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(process))
        if process.value == pid:
            user32.GetWindowRect(hwnd, ctypes.byref(rect))
            found.append([title(hwnd), bool(user32.IsWindowVisible(hwnd)), rect.left, rect.top, rect.right, rect.bottom])
        return True

    user32.EnumWindows(c.ENUM_WINDOWS(collect), 0)
    return found


def state_of(app, hwnd):
    info = GuiThreadInfo(cbSize=ctypes.sizeof(GuiThreadInfo))
    thread = user32.GetWindowThreadProcessId(wintypes.HWND(hwnd), None)
    user32.GetGUIThreadInfo(thread, ctypes.byref(info))
    names = {k: title(getattr(info, k)) for k in ("active", "focus", "capture", "menu", "move") if getattr(info, k)}
    return {"flags": info.flags, **names, "answers": answers(hwnd), "front": title(user32.GetForegroundWindow())}


def stuck():
    """What the app does with clicks when its own mode isn't Windows'."""
    for number, (own, light) in enumerate((("light", False), ("system", False), ("light", False), ("dark", True),
                                           ("light", False))):
        system = "light" if light else "dark"
        name = f"{number}-{own}-on-{system}"
        c.set_system_light(light)
        app, hwnd = start(theme=own, composeInWindow=True)
        before, began = cpu(app.process), time.monotonic()
        app.drain(2.0)
        say(f"{name}: at rest", cpu=round((cpu(app.process) - before) / (time.monotonic() - began), 3),
            **state_of(app, hwnd))
        for what, x, y in (("folder", 130, 198), ("inbox", 130, 137), ("composer", 168, 67), ("row", 480, 214),
                           ("settings", 24, -28)):
            count = len(c.app_windows(app.process.pid))
            before, began = cpu(app.process), time.monotonic()
            c.click(*at(hwnd, x, y))
            time.sleep(0.4)
            soon = state_of(app, hwnd)
            app.drain(1.2)
            shot(hwnd, f"{name}-{what}")
            say(f"{name}: pressed {what}", windows=len(c.app_windows(app.process.pid)) - count,
                cpu=round((cpu(app.process) - before) / (time.monotonic() - began), 3), soon=soon,
                at_the_pointer=under(*pointer())[1])
            front(hwnd)
        say(f"{name}: windows", all=every_window(app.process.pid))
        (OUT / f"{name}.txt").write_text("\n".join(app.output), encoding="utf-8")
        app.process.kill()
        app.process.wait()
    c.set_system_light(True)


def tips():
    """The help of the toolbar's buttons, and the pill on its way between two folders."""
    user32.SystemParametersInfoW(0x1043, 0, ctypes.c_void_p(1), 2)
    for name in ("light", "dark"):
        app, hwnd = start(theme=name)
        look = lambda: grab(hwnd, 540, 0, 760, 130)  # noqa: E731
        empty = look()

        def watch(what, x, y, seconds):
            move(hwnd, x, y)
            began, base, seen = time.monotonic(), None, None
            while time.monotonic() - began < seconds:
                now = look()
                moment = time.monotonic() - began
                if base is None and moment > 0.2:
                    base = np.asarray(now.convert("L"), dtype=np.int16)
                elif base is not None and seen is None:
                    lit = np.abs(np.asarray(now.convert("L"), dtype=np.int16) - base)
                    if (lit > 6).sum() > 300:
                        seen = moment
                        break
                time.sleep(0.02)
            app.drain(0.3)
            look().save(OUT / f"{name}-{what}.png")
            say(f"{name}: {what}", after=round(seen, 2) if seen else None)

        empty.save(OUT / f"{name}-none.png")
        watch("first help", 650, 67, 1.6)
        watch("the next button's", 612, 67, 1.2)
        move(hwnd, 900, 500)
        app.drain(1.0)
        look().save(OUT / f"{name}-gone.png")
        watch("after a pause", 650, 67, 1.6)
        for direction, first, target in (("down", 198, 318), ("up", 318, 198)):
            click(app, hwnd, 130, first, 1.0)
            move(hwnd, 130, target)
            time.sleep(0.25)
            press(True)
            time.sleep(0.03)
            press(False)
            began, frames = time.monotonic(), []
            while time.monotonic() - began < 0.8:
                frames.append((time.monotonic() - began, grab(hwnd, 48, 150, 300, 420)))
            for moment, image in frames:
                image.save(OUT / f"{name}-pill-{direction}-{round(moment * 1000):04d}.png")
        app.close()


KEYS = {"escape": 0x1B, "left": 0x25, "right": 0x27, "enter": 0x0D, "space": 0x20, "down": 0x28, "up": 0x26, "tab": 0x09, "control": 0x11, "z": 0x5A}
ROW_MENU = ["Open in new tab", "Open in new window", "Star message", "Mark as unread", "Archive", "Snooze…", "Move to…",
            "Copy to…", "Move to spam", "Move to trash"]


def tap(app, name, wait=0.6):
    code = KEYS.get(name) or ord(name.upper())
    user32.keybd_event(code, 0, 0, None)
    time.sleep(0.03)
    user32.keybd_event(code, 0, 2, None)
    app.drain(wait)


def tree(hwnd):
    """Every control of a window as a screen reader gets it."""
    import uiautomation as auto
    found = []
    for control, depth in auto.WalkControl(auto.ControlFromHandle(hwnd), maxDepth=80):
        try:
            r = control.BoundingRectangle
            found.append({"depth": depth, "kind": control.ControlTypeName[:-7], "name": control.Name, "on": control.IsEnabled,
                          "box": (r.left, r.top, r.right, r.bottom)})
        except Exception as error:  # noqa: BLE001 (it went away while the tree was read)
            say("a control went away", error=str(error)[:120])
    return found


def inside(nodes, i, *kinds):
    found = []
    for other in nodes[i + 1:]:
        if other["depth"] <= nodes[i]["depth"]:
            break
        if other["kind"] in kinds:
            found.append(other)
    return found


def lists(nodes):
    return [{**n, "rows": inside(nodes, i, "Button", "ListItem", "CheckBox", "MenuItem", "RadioButton")}
            for i, n in enumerate(nodes) if n["kind"] == "List"]


def opened_lists(app, hwnd, act, wait=0.8):
    """The lists that weren't there before act was done."""
    known = {(n["name"], n["box"]) for n in lists(tree(hwnd))}
    act()
    app.drain(wait)
    return [n for n in lists(tree(hwnd)) if (n["name"], n["box"]) not in known and n["rows"]]


def middle(node):
    left, top, right, bottom = node["box"]
    return (left + right) // 2, (top + bottom) // 2


def find(hwnd, name, *kinds, nth=0):
    found = [n for n in tree(hwnd) if n["name"] == name and (not kinds or n["kind"] in kinds) and n["box"][2] > n["box"][0]]
    return found[nth] if len(found) > nth else None


def right_click(x, y):
    user32.SetCursorPos(x, y)
    time.sleep(0.2)
    user32.mouse_event(0x0008, 0, 0, 0, None)
    time.sleep(0.05)
    user32.mouse_event(0x0010, 0, 0, 0, None)


def row_of(found, name):
    return next((r for n in found for r in n["rows"] if r["name"] == name), None)


def names_of(found):
    return [[r["name"] for r in n["rows"]] for n in found]


def question(hwnd, name):
    """A dialog by its title, with what it says and its buttons."""
    nodes = tree(hwnd)
    for i, n in enumerate(nodes):
        if n["kind"] == "Group" and n["name"] == name:
            return {**n, "says": [t["name"] for t in inside(nodes, i, "Text")], "buttons": inside(nodes, i, "Button")}
    return None


def holds_the_keys():
    import uiautomation as auto
    control = auto.GetFocusedControl()
    return f"{control.ControlTypeName} {control.Name}" if control else None


def menu_of_a_row(app, hwnd, tag):
    x, y = at(hwnd, 480, 300)
    found = opened_lists(app, hwnd, lambda: right_click(x, y))
    shot(hwnd, f"{tag}-row-menu")
    check(f"{tag}: a right click opens the row's menu", names_of(found) == [ROW_MENU], found=names_of(found))
    if found:
        left, top, _, _ = found[0]["box"]
        check(f"{tag}: at the pointer", abs(left - x) < 12 and abs(top - y) < 12, menu=found[0]["box"], pointer=(x, y))
        say(f"{tag}: its rows", heights=[r["box"][3] - r["box"][1] for r in found[0]["rows"]])
        lit = row_of(found, "Archive")
        user32.SetCursorPos(*middle(lit))
        app.drain(0.4)
        shot(hwnd, f"{tag}-row-menu-lit")
    tap(app, "escape")
    check(f"{tag}: Escape closes it", find(hwnd, "Copy to…") is None)
    return bool(found)


def menu_wait():
    """How long Windows waits before it opens a menu that the pointer rests on."""
    wait = ctypes.c_uint32(0)
    ok = user32.SystemParametersInfoW(0x006A, 0, ctypes.byref(wait), 0)
    return wait.value if ok else None


def menus_now(hwnd):
    return [n for n in lists(tree(hwnd)) if n["rows"]]


def with_row(hwnd, name):
    """The open menu that has a row of this name."""
    return next((n for n in menus_now(hwnd) if any(r["name"] == name for r in n["rows"])), None)


def glide(app, x, y, steps=6):
    """The pointer goes there in small steps, as a hand moves it."""
    spot = ctypes.wintypes.POINT()
    user32.GetCursorPos(ctypes.byref(spot))
    for i in range(1, steps + 1):
        user32.SetCursorPos(spot.x + (x - spot.x) * i // steps, spot.y + (y - spot.y) * i // steps)
        time.sleep(0.012)
    app.drain(0.02)


def menu_of_a_folder(app, hwnd, tag, keys=True):
    folder = find(hwnd, "Starred", "Button", "TreeItem", "ListItem")
    if not folder:
        return say(f"{tag}: Starred isn't there")
    found = opened_lists(app, hwnd, lambda: right_click(folder["box"][0] + 60, middle(folder)[1]))
    entry = row_of(found, "Show in sidebar")
    say(f"{tag}: Starred has", names=names_of(found), wait=menu_wait())
    if not entry:
        return check(f"{tag}: Starred has a second menu", False)
    glide(app, *middle(entry))
    app.drain(0.12)
    check(f"{tag}: nothing opens at once", with_row(hwnd, "Under More") is None)
    app.drain(1.0)
    second = with_row(hwnd, "Under More")
    shot(hwnd, f"{tag}-second-menu")
    check(f"{tag}: a second menu opens under a resting pointer", second is not None, found=names_of(menus_now(hwnd)))
    if not second:
        tap(app, "escape", 0.4)
        return tap(app, "escape")
    under, always = row_of([second], "Under More"), row_of([second], "Always")
    # The list's own box takes in the whole window, so its rows tell where it is.
    say(f"{tag}: where the rows are", entry=entry["box"], second=always and always["box"])
    check(f"{tag}: beside the first one", bool(always) and -4 <= always["box"][0] - entry["box"][2] <= 16 and abs(always["box"][1] - entry["box"][1]) <= 6)
    glide(app, *middle(under))
    app.drain(0.9)
    shot(hwnd, f"{tag}-second-menu-lit")
    check(f"{tag}: it stays while the pointer is on it", with_row(hwnd, "Under More") is not None)
    other = next(r for r in found[0]["rows"] if r["name"] != "Show in sidebar")
    glide(app, *middle(other))
    app.drain(1.0)
    check(f"{tag}: it closes once the pointer rests on another entry", with_row(hwnd, "Under More") is None and with_row(hwnd, "Show in sidebar") is not None)
    c.click(*middle(entry))
    app.drain(0.25)
    check(f"{tag}: a click opens it at once", with_row(hwnd, "Under More") is not None)
    if keys:
        tap(app, "left", 0.4)
        check(f"{tag}: Left closes the second menu only, which a click opened", with_row(hwnd, "Under More") is None and with_row(hwnd, "Show in sidebar") is not None)
        tap(app, "right", 0.4)
        check(f"{tag}: Right opens it", with_row(hwnd, "Under More") is not None)
        shot(hwnd, f"{tag}-second-menu-by-key")
        tap(app, "escape", 0.4)
        check(f"{tag}: Escape closes the second menu only", with_row(hwnd, "Under More") is None and with_row(hwnd, "Show in sidebar") is not None)
        tap(app, "escape", 0.4)
        check(f"{tag}: Escape closes the first", with_row(hwnd, "Show in sidebar") is None)
    else:
        click(app, hwnd, 900, 560, 0.5)
        check(f"{tag}: a press beside them closes both", with_row(hwnd, "Show in sidebar") is None)


def menus_of_a_message(app, hwnd, tag):
    click(app, hwnd, 480, 214, 1.8)
    found = opened_lists(app, hwnd, lambda: right_click(*at(hwnd, 900, 560)))
    shot(hwnd, f"{tag}-message-menu")
    say(f"{tag}: the message has", names=names_of(found), off=[r["name"] for n in found for r in n["rows"] if not r["on"]])
    tap(app, "escape")
    more = find(hwnd, "More message actions", "Button")
    if more:
        found = opened_lists(app, hwnd, lambda: c.click(*middle(more)))
        shot(hwnd, f"{tag}-more-menu")
        say(f"{tag}: the button's menu", names=names_of(found), button=more["box"], menu=[n["box"] for n in found])
        tap(app, "escape")


def list_of_a_field(app, hwnd, tag):
    click(app, hwnd, 24, -28, 1.8)
    fields = [n for n in tree(hwnd) if n["kind"] == "ComboBox"]
    say(f"{tag}: the fields", names=[n["name"] for n in fields])
    if not fields:
        return
    field = next((n for n in fields if n["name"] == "Message appearance"), fields[0])
    found = opened_lists(app, hwnd, lambda: c.click(*middle(field)))
    shot(hwnd, f"{tag}-list")
    if not check(f"{tag}: a click opens the field's list", bool(found), field=field["box"]):
        return
    rows = found[0]["rows"]
    over = min(rows, key=lambda r: abs(middle(r)[1] - middle(field)[1]))
    check(f"{tag}: a row lies over the field", abs(middle(over)[1] - middle(field)[1]) <= 2, row=over["name"], at=over["box"],
          field=field["box"], rows=[r["name"] for r in rows], heights=[r["box"][3] - r["box"][1] for r in rows])
    other = next(r for r in rows if r is not over)
    c.click(*middle(other))
    app.drain(1.2)
    shot(hwnd, f"{tag}-list-chosen")
    say(f"{tag}: chose", other=other["name"], keys=holds_the_keys())
    tap(app, "space", 0.8)
    check(f"{tag}: Space opens the list of the field that has the keys", bool(find(hwnd, over["name"], "ListItem")))
    tap(app, "up", 0.3)
    shot(hwnd, f"{tag}-list-by-keys")
    tap(app, "escape")


def ask_for_a_folder(app, hwnd, entry):
    folder = find(hwnd, "Queue", "Button", "TreeItem", "ListItem")
    if not folder:
        return None
    found = opened_lists(app, hwnd, lambda: right_click(folder["box"][0] + 60, middle(folder)[1]))
    row = row_of(found, entry)
    if row:
        c.click(*middle(row))
        app.drain(1.0)
        c.park_cursor()
        app.drain(0.3)
    return row


def question_about_a_folder(app, hwnd, tag, answers=True):
    click(app, hwnd, 24, 68, 1.0)
    if not ask_for_a_folder(app, hwnd, "Delete folder"):
        return say(f"{tag}: no menu for the folder")
    asked = question(hwnd, "Delete folder?")
    shot(hwnd, f"{tag}-question")
    if not check(f"{tag}: it asks", bool(asked)):
        return
    buttons = {b["name"]: b["box"] for b in asked["buttons"]}
    check(f"{tag}: Delete at the left, Cancel at the right, as wide", list(buttons) == ["Delete", "Cancel"]
          and buttons["Delete"][2] < buttons["Cancel"][0]
          and abs((buttons["Delete"][2] - buttons["Delete"][0]) - (buttons["Cancel"][2] - buttons["Cancel"][0])) <= 1,
          buttons=buttons, says=asked["says"], card=asked["box"], keys=holds_the_keys())
    if answers:
        before = [n["name"] for n in tree(hwnd) if n["kind"] == "TabItem"]
        c.click(*at(hwnd, 480, 300))
        app.drain(0.8)
        asked = question(hwnd, "Delete folder?")
        check(f"{tag}: a click beside it does nothing", bool(asked)
              and before == [n["name"] for n in tree(hwnd) if n["kind"] == "TabItem"], tabs=before)
        if asked:
            tap(app, "enter", 1.0)
            check(f"{tag}: Enter keeps the folder", bool(find(hwnd, "Queue")) and not question(hwnd, "Delete folder?"))
        ask_for_a_folder(app, hwnd, "Delete folder")
    tap(app, "escape", 0.8)
    check(f"{tag}: Escape keeps the folder", bool(find(hwnd, "Queue")) and not question(hwnd, "Delete folder?"))
    if ask_for_a_folder(app, hwnd, "New subfolder"):
        shot(hwnd, f"{tag}-form")
        say(f"{tag}: the form", keys=holds_the_keys(), groups=[(n["name"], n["box"]) for n in tree(hwnd) if n["kind"] == "Group"][-3:])
        tap(app, "escape", 0.8)


def question_about_a_draft(app, hwnd, tag):
    click(app, hwnd, 168, 67, 1.6)
    subject = find(hwnd, "Subject", "Edit")
    if not subject:
        return say(f"{tag}: no composer")
    c.click(*middle(subject))
    app.drain(0.5)
    for letter in "ASKED":
        tap(app, letter, 0.05)
    shot(hwnd, f"{tag}-composer")
    close = next((n for n in tree(hwnd) if n["kind"] == "Button" and n["name"] in ("Close", "Close composer")
                  and n["box"][1] > subject["box"][1] - 200), None)
    say(f"{tag}: the composer's buttons", names=[n["name"] for n in tree(hwnd) if n["kind"] == "Button"][-30:])
    if not close:
        return
    c.click(*middle(close))
    app.drain(1.0)
    asked = question(hwnd, "Discard this draft?")
    shot(hwnd, f"{tag}-draft-question")
    check(f"{tag}: closing a written message asks", bool(asked), buttons=[b["name"] for b in asked["buttons"]] if asked else None)
    tap(app, "escape", 0.8)
    check(f"{tag}: Escape keeps it", bool(find(hwnd, "Subject", "Edit")) and not question(hwnd, "Discard this draft?"))


def nameless(app, hwnd, tag):
    """The controls that a screen reader can say nothing about."""
    sections = ("Appearance", "Reading", "Composing", "System", "Accounts", "Sync", "Contacts", "Rules", "Translation", "AI",
                "Notifications", "Shortcuts", "Storage", "Network", "AI agents", "Services", "About")
    for view, y in (("mail", 68), ("calendar", 108), ("contacts", 188), ("settings", -28)):
        click(app, hwnd, 24, y, 1.6)
        for page in sections if view == "settings" else ("",):
            # The rail and the sidebar have a Contacts each: the last one is Settings' own.
            places = [n for n in tree(hwnd) if n["name"] == page and n["kind"] in ("Button", "TabItem", "ListItem", "RadioButton")] if page else []
            if page and not places:
                say(f"{tag}: no {page} in Settings")
                continue
            if page:
                c.click(*middle(places[-1]))
                app.drain(0.8)
            bare = [(n["kind"], n["box"]) for n in tree(hwnd)
                    if not n["name"] and n["kind"] in ("Button", "ComboBox", "Edit", "CheckBox", "RadioButton", "Slider", "Hyperlink")]
            check(f"{tag}: every control in {view} {page} has a name", not bare, bare=bare[:12])


def menus():
    """The look's menus, lists and dialogs, as a hand and a screen reader use them."""
    for name in ("light", "dark"):
        app, hwnd = start(theme=name)
        if name == "light":
            (OUT / "tree.txt").write_text("\n".join(f"{'  ' * n['depth']}{n['kind']} {n['name']!r} {n['box']}" for n in tree(hwnd)), encoding="utf-8")
        menu_of_a_row(app, hwnd, name)
        menu_of_a_folder(app, hwnd, name)
        menus_of_a_message(app, hwnd, name)
        question_about_a_folder(app, hwnd, name)
        list_of_a_field(app, hwnd, name)
        if name == "light":
            nameless(app, hwnd, name)
            click(app, hwnd, 24, 68, 1.0)
            question_about_a_draft(app, hwnd, name)
        app.close()
    app, hwnd = start(theme="light")
    themes = Path(r"C:\Windows\Resources\Ease of Access Themes")
    for name in ("hcblack", "hcwhite", "hc1", "hc2"):
        os.startfile(themes / f"{name}.theme")
        app.drain(9.0)
        end_settings()
        c.clear_desktop()
        app.drain(1.0)
        front(hwnd)
        c.place(hwnd)
        app.drain(1.5)
        click(app, hwnd, 24, 68, 1.0)
        menu_of_a_row(app, hwnd, name)
        menu_of_a_folder(app, hwnd, name, keys=False)
        question_about_a_folder(app, hwnd, name, answers=False)
        list_of_a_field(app, hwnd, name)
    c.set_high_contrast(False)
    app.close()


def pages():
    """The same pages of two builds, to put side by side. Main's build takes its look from the environment."""
    os.environ["FLECTAR_LOOK"] = "windows"

    def attempt(what, step):
        try:
            step()
        except Exception as error:  # noqa: BLE001 - one page must not end the others
            say(f"NO   {what}", error=repr(error))
            tap(app, "escape", 0.4)

    def row_menu():
        right_click(*at(hwnd, 480, 300))
        app.drain(1.2)
        shot(hwnd, f"{name}-row-menu")
        tap(app, "escape")

    def folder_menu():
        folder = find(hwnd, "Starred", "Button", "TreeItem", "ListItem")
        found = opened_lists(app, hwnd, lambda: right_click(folder["box"][0] + 60, middle(folder)[1]))
        c.click(*middle(row_of(found, "Show in sidebar")))
        app.drain(1.0)
        shot(hwnd, f"{name}-second-menu")
        tap(app, "escape", 0.4)
        tap(app, "escape", 0.4)

    def dialog(entry, picture):
        if ask_for_a_folder(app, hwnd, entry):
            shot(hwnd, f"{name}-{picture}")
            tap(app, "escape", 0.8)

    def message():
        click(app, hwnd, 480, 130, 1.8)
        c.park_cursor()
        app.drain(0.4)
        shot(hwnd, f"{name}-message")

    def field_list():
        click(app, hwnd, 24, -28, 1.8)
        c.park_cursor()
        app.drain(0.4)
        shot(hwnd, f"{name}-settings")
        # Main's fields have no names, so there it's the one beside its text.
        nodes = tree(hwnd)
        fields = [n for n in nodes if n["kind"] == "ComboBox"]
        label = next(n for n in nodes if n["name"] == "Message appearance" and n["kind"] != "ComboBox")
        c.click(*middle(min(fields, key=lambda n: abs(middle(n)[1] - middle(label)[1]))))
        app.drain(0.8)
        shot(hwnd, f"{name}-list")
        tap(app, "escape")

    def composer():
        click(app, hwnd, 24, 68, 1.0)
        began = time.monotonic()
        click(app, hwnd, 168, 67, 0.3)
        # The first one after the start takes its time.
        while not find(hwnd, "Subject", "Edit") and time.monotonic() - began < 12:
            app.drain(0.2)
        say(f"{name}: the composer came", after=round(time.monotonic() - began, 1))
        app.drain(1.2)
        c.park_cursor()
        app.drain(0.4)
        shot(hwnd, f"{name}-composer")
        tap(app, "escape", 0.8)

    for name in ("light", "dark"):
        app, hwnd = start(theme=name)
        shot(hwnd, f"{name}-mail")
        attempt("the row's menu", row_menu)
        attempt("a folder's menu", folder_menu)
        attempt("a question", lambda: dialog("Delete folder", "question"))
        attempt("a form", lambda: dialog("New subfolder", "form"))
        attempt("a message", message)
        attempt("a field's list", field_list)
        attempt("the composer", composer)
        app.close()
    app, hwnd = start(theme="light")
    themes = Path(r"C:\Windows\Resources\Ease of Access Themes")
    for name in ("hcblack", "hcwhite", "hc1", "hc2"):
        os.startfile(themes / f"{name}.theme")
        app.drain(9.0)
        end_settings()
        c.clear_desktop()
        app.drain(1.0)
        front(hwnd)
        c.place(hwnd)
        app.drain(1.5)
        click(app, hwnd, 24, 68, 1.0)
        attempt("a message", message)
        attempt("a question", lambda: dialog("Delete folder", "question"))
        attempt("a field's list", field_list)
    c.set_high_contrast(False)
    app.close()


SHADES = r"""
[void][Windows.UI.ViewManagement.UISettings,Windows.UI.ViewManagement,ContentType=WindowsRuntime]
$s = New-Object Windows.UI.ViewManagement.UISettings
foreach ($n in 'AccentLight3','AccentLight2','AccentLight1','Accent','AccentDark1','AccentDark2','AccentDark3','Background','Foreground') {
  $v = $s.GetColorValue([Windows.UI.ViewManagement.UIColorType]::$n); '{0} #{1:x2}{2:x2}{3:x2}' -f $n, $v.R, $v.G, $v.B }
"""


def shades():
    result = subprocess.run(["powershell.exe", "-NoProfile", "-Command", SHADES], capture_output=True, text=True, check=False)
    return dict(line.split() for line in result.stdout.split("\n") if line.count(" ") == 1) or result.stderr[-400:]


class Preference(ctypes.Structure):
    _fields_ = [("start", wintypes.DWORD), ("accent", wintypes.DWORD)]


uxtheme = ctypes.WinDLL("uxtheme")
get_preference = ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.POINTER(Preference), wintypes.BOOL)((120, uxtheme))
set_preference = ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.POINTER(Preference), wintypes.BOOL)((122, uxtheme))


def set_accent(red, green, blue):
    """What Settings does as a color is picked in Personalization > Colors."""
    before = Preference()
    first = get_preference(ctypes.byref(before), True)
    color = 0xFF000000 | blue << 16 | green << 8 | red
    wanted = Preference(color, color)
    second = set_preference(ctypes.byref(wanted), True)
    c.announce_colors()
    time.sleep(1.5)
    return {"get": first, "before": [hex(before.start), hex(before.accent)], "set": second, "shades": shades()}


def text_to(app, wanted):
    """Settings > Accessibility > Text size, set the way a person does."""
    import uiautomation as auto
    subprocess.Popen(["explorer.exe", "ms-settings:easeofaccess-display"])
    window = auto.WindowControl(searchDepth=1, Name="Settings")
    if not window.Exists(20, 0.5):
        return False
    app.drain(4.0)
    slider = apply = None
    for control, _ in auto.WalkControl(window, maxDepth=14):
        if control.ControlTypeName == "SliderControl" and slider is None:
            slider = control
            slider.GetRangeValuePattern().SetValue(wanted)
            app.drain(1.2)
        elif control.ControlTypeName == "ButtonControl" and control.Name == "Apply":
            apply = control
    if apply is None:
        return False
    apply.GetInvokePattern().Invoke()
    app.drain(6.0)
    return True


def client(hwnd):
    left, top, width, height = c.client_on_screen(hwnd)
    return ImageGrab.grab(bbox=(left, top, left + width, top + height), all_screens=True)


def apart(before, after):
    if before.size != after.size:
        return 255.0
    a, b = (np.asarray(p.convert("L"), dtype=np.int16) for p in (before, after))
    return round(float(np.abs(a - b).mean()), 2)


def luminance(color):
    parts = [v / 255 for v in color]
    parts = [v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4 for v in parts]
    return 0.2126 * parts[0] + 0.7152 * parts[1] + 0.0722 * parts[2]


def ink_on(box):
    """The fill of a control, the color on it that is furthest from it, and their contrast."""
    pixels = np.asarray(ImageGrab.grab(bbox=box, all_screens=True).convert("RGB")).reshape(-1, 3)
    colors, counts = np.unique(pixels, axis=0, return_counts=True)
    fill = colors[counts.argmax()]
    inside = np.asarray(ImageGrab.grab(bbox=(box[0] + 8, box[1] + 6, box[2] - 8, box[3] - 6), all_screens=True).convert("RGB")).reshape(-1, 3)
    ratio = lambda one, two: (max(one, two) + 0.05) / (min(one, two) + 0.05)  # noqa: E731
    ink = max(np.unique(inside, axis=0), key=lambda p: ratio(luminance(p), luminance(fill)))
    return {"fill": "#%02x%02x%02x" % tuple(fill), "ink": "#%02x%02x%02x" % tuple(ink), "contrast": round(ratio(luminance(ink), luminance(fill)), 2)}


def outer(hwnd):
    box = ctypes.wintypes.RECT()
    user32.GetWindowRect(hwnd, ctypes.byref(box))
    return [box.right - box.left, box.bottom - box.top]


def plain_windows():
    """Two windows of other programs, to see what Windows itself does to every window."""
    user32.FindWindowW.restype = ctypes.c_void_p
    code = "import tkinter as t; r = t.Tk(); r.title('A plain window'); r.geometry('420x300+40+40'); r.mainloop()"
    started = [subprocess.Popen([sys.executable, "-c", code]), subprocess.Popen(["notepad.exe"])]
    time.sleep(4)
    found = {"tk": user32.FindWindowW(None, "A plain window"), "notepad": user32.FindWindowW("Notepad", None)}
    return started, {name: hwnd for name, hwnd in found.items() if hwnd}


def live():
    """What the app does as Windows' text size and accent change while it is open."""
    started, plain = plain_windows()
    app, hwnd = start(theme="light", composeInWindow=True)
    composer, _, _ = opened_by(app, {hwnd}, lambda: c.click(*at(hwnd, 168, 67)))
    if composer:
        user32.SetWindowPos(composer, None, 900, 330, 860, 600, 0x0004 | 0x0010)
    seen = {}
    for step, size in (("100", None), ("150", 150), ("225", 225), ("100 again", 100)):
        if size and not text_to(app, size):
            check(f"text size {step}: Settings took it", False)
            continue
        end_settings()
        for kind, window in (("main", hwnd), ("composer", composer)):
            if not window:
                continue
            front(window)
            c.park_cursor()
            app.drain(2.5)
            seen[kind, step] = client(window)
            say(f"text size {step}: sizes", window=kind, outer=outer(window), plain={name: outer(ctypes.c_void_p(other)) for name, other in plain.items()})
            shot(window, f"text-{step.replace(' ', '-')}-{kind}")
            first = seen[kind, "100"]
            if step == "100 again":
                check(f"text size back at 100 %: the {kind} window is as before", apart(first, seen[kind, step]) < 0.4, apart=apart(first, seen[kind, step]))
            elif size:
                check(f"text size {step} %: the {kind} window follows at once", apart(first, seen[kind, step]) > 1.0, apart=apart(first, seen[kind, step]))
    for other in started:
        other.kill()
    if composer:
        user32.PostMessageW(composer, c.WM_CLOSE, 0, 0)
        app.drain(1.5)
    app.close()
    for theme in ("light", "dark"):
        app, hwnd = start(theme=theme)
        for name, color in {"yellow": (255, 185, 0), "gold": (255, 140, 0), "seafoam": (0, 183, 195), "orange": (247, 99, 12), "navy": (0, 24, 143), "blue": (0, 120, 212)}.items():
            say(f"{theme}: accent {name}", shades=set_accent(*color)["shades"])
            app.drain(2.0)
            front(hwnd)
            app.drain(0.8)
            click(app, hwnd, 24, 68, 1.0)
            c.park_cursor()
            app.drain(0.6)
            shot(hwnd, f"accent-{name}-{theme}")
            button = find(hwnd, "New email", "Button")
            if button:
                found = ink_on(button["box"])
                check(f"{theme}, {name}: the words on New email can be read", found["contrast"] >= 4.5, **found)
            if ask_for_a_folder(app, hwnd, "New subfolder"):
                tap(app, "Q", 0.4)
                shot(hwnd, f"accent-{name}-{theme}-form")
                create = find(hwnd, "Create", "Button")
                if create:
                    found = ink_on(create["box"])
                    check(f"{theme}, {name}: the words on a form's button can be read", found["contrast"] >= 4.5, **found)
                tap(app, "escape", 0.8)
        app.close()


def main():
    facts = {"before": c.system_facts(), "resolution": c.set_resolution(1920, 1080), "notices": close_notices(),
             "minimized": c.clear_desktop()}
    c.set_transparency(True)
    facts["wallpaper"] = c.set_scenic_wallpaper(OUT)
    time.sleep(2)
    print(json.dumps(facts), flush=True)
    for path in c.profile_dirs():
        shutil.rmtree(path, ignore_errors=True)
    try:
        {"theme": theme, "bars": bars, "contrast": contrast, "windows": windows, "tips": tips, "stuck": stuck,
         "menus": menus, "live": live, "pages": pages}[PART]()
    finally:
        ImageGrab.grab(all_screens=True).save(OUT / "screen-at-the-end.png")
        (OUT / "facts.json").write_text(json.dumps(FACTS, indent=1))


if __name__ == "__main__":
    main()
