#!/usr/bin/env python3
"""The app's entry in the menu of its taskbar button, on a real Windows.

Usage: python capture_jump.py PART OUT_DIR APP_EXE SEED_DB
PART is plain (the program from its folder), store (the installed package,
whose program APP_EXE is), update (the package and its next version, whose file
NEXT names) or marks (packages whose pictures tell their file names, MARKS)."""
import ctypes
import json
import os
import shutil
import subprocess
import time
import winreg
from ctypes import wintypes
from pathlib import Path

from PIL import ImageGrab

import capture_finish as f
from capture_finish import EXE, OUT, PART, SEED, c, check, find, middle, say, shot, tap, user32

RECENT = Path(os.environ["APPDATA"]) / "Microsoft/Windows/Recent/CustomDestinations"
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
kernel32.OpenProcess.restype = wintypes.HANDLE
kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
kernel32.GetPackageFullName.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.UINT), wintypes.LPWSTR]
kernel32.CloseHandle.argtypes = [wintypes.HANDLE]


def package_of(pid):
    """The name of the package a process belongs to, or None."""
    handle = kernel32.OpenProcess(0x1000, False, pid)
    if not handle:
        return f"error {ctypes.get_last_error()}"
    size = wintypes.UINT(1024)
    name = ctypes.create_unicode_buffer(1024)
    found = kernel32.GetPackageFullName(handle, ctypes.byref(size), name)
    kernel32.CloseHandle(handle)
    return name.value if found == 0 else None


def processes():
    listed = subprocess.run(
        ["powershell", "-NoProfile", "-Command",
         "Get-CimInstance Win32_Process -Filter \"Name='flectar-mail.exe'\" | Select-Object ProcessId,CommandLine,ExecutablePath | ConvertTo-Json -Compress"],
        capture_output=True, text=True, check=False).stdout.strip()
    rows = json.loads(listed) if listed else []
    rows = rows if isinstance(rows, list) else [rows]
    return [{"pid": r["ProcessId"], "line": r["CommandLine"], "program": r["ExecutablePath"], "package": package_of(r["ProcessId"])} for r in rows]


def written_lists(since, folder=RECENT, keep=None):
    """The custom lists written since then that name the app's task, and what they say."""
    found = []
    for path in folder.glob("*.customDestinations-ms") if folder.exists() else ():
        data = path.read_bytes()
        texts = {name: name.encode("utf-16-le") in data
                 for name in ("--mailto mailto:", "New email", "Neue E-Mail", "flectar-mail.exe", "WindowsApps", "!FlectarMail", "ms-appx:///Assets/NewEmail.png")}
        if path.stat().st_mtime >= since - 1 and texts["--mailto mailto:"]:
            found.append({"name": path.name, "bytes": len(data), **texts})
            if keep:
                shutil.copy(path, OUT / f"{keep}-{path.name}")
    return found


class LUID(ctypes.Structure):
    _fields_ = [("low", wintypes.DWORD), ("high", wintypes.LONG)]


class DisplayHeader(ctypes.Structure):
    _fields_ = [("type", ctypes.c_int32), ("size", ctypes.c_uint32), ("adapter", LUID), ("id", ctypes.c_uint32)]


class ScaleGet(ctypes.Structure):
    _fields_ = [("header", DisplayHeader), ("least", ctypes.c_int32), ("now", ctypes.c_int32), ("most", ctypes.c_int32)]


class ScaleSet(ctypes.Structure):
    _fields_ = [("header", DisplayHeader), ("steps", ctypes.c_int32)]


SCALES = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500]


def set_scale(percent):
    """The display's scale, as Settings changes it at once."""
    paths, modes = wintypes.UINT(), wintypes.UINT()
    status = user32.GetDisplayConfigBufferSizes(2, ctypes.byref(paths), ctypes.byref(modes))
    if status:
        return {"sizes": status}
    path_data = (ctypes.c_ubyte * (72 * paths.value))()
    mode_data = (ctypes.c_ubyte * (64 * modes.value))()
    status = user32.QueryDisplayConfig(2, ctypes.byref(paths), path_data, ctypes.byref(modes), mode_data, None)
    if status or not paths.value:
        return {"query": status, "paths": paths.value}
    # A path starts with its source, the adapter's id and the source's.
    adapter = LUID.from_buffer_copy(bytes(path_data[0:8]))
    source = int.from_bytes(bytes(path_data[8:12]), "little")
    got = ScaleGet(DisplayHeader(-3, ctypes.sizeof(ScaleGet), adapter, source))
    status = user32.DisplayConfigGetDeviceInfo(ctypes.byref(got))
    if status:
        return {"get": status}
    recommended = -got.least
    want = SCALES.index(percent) - recommended
    facts = {"recommended": SCALES[recommended], "now": SCALES[recommended + got.now], "most": SCALES[min(recommended + got.most, len(SCALES) - 1)]}
    if not got.least <= want <= got.most:
        return {**facts, "possible": False}
    change = ScaleSet(DisplayHeader(-4, ctypes.sizeof(ScaleSet), adapter, source), want)
    facts["set"] = user32.DisplayConfigSetDeviceInfo(ctypes.byref(change))
    time.sleep(6)
    return facts


def pin(aumid):
    """The app on the taskbar, by Windows' own policy for its layout."""
    layout = Path("C:/taskbar-layout.xml")
    layout.write_text(f"""<?xml version="1.0" encoding="utf-8"?>
<LayoutModificationTemplate xmlns="http://schemas.microsoft.com/Start/2014/LayoutModification"
    xmlns:defaultlayout="http://schemas.microsoft.com/Start/2014/FullDefaultLayout"
    xmlns:start="http://schemas.microsoft.com/Start/2014/StartLayout"
    xmlns:taskbar="http://schemas.microsoft.com/Start/2014/TaskbarLayout" Version="1">
  <CustomTaskbarLayoutCollection PinListPlacement="Replace">
    <defaultlayout:TaskbarLayout>
      <taskbar:TaskbarPinList>
        <taskbar:DesktopApp DesktopApplicationID="Microsoft.Windows.Explorer"/>
        <taskbar:UWA AppUserModelID="{aumid}"/>
      </taskbar:TaskbarPinList>
    </defaultlayout:TaskbarLayout>
  </CustomTaskbarLayoutCollection>
</LayoutModificationTemplate>
""", encoding="utf-8")
    for root in (winreg.HKEY_LOCAL_MACHINE, winreg.HKEY_CURRENT_USER):
        with winreg.CreateKey(root, r"SOFTWARE\Policies\Microsoft\Windows\Explorer") as handle:
            winreg.SetValueEx(handle, "LockedStartLayout", 0, winreg.REG_DWORD, 1)
            winreg.SetValueEx(handle, "StartLayoutFile", 0, winreg.REG_EXPAND_SZ, str(layout))
    subprocess.run(["taskkill", "/IM", "explorer.exe", "/F"], check=False, capture_output=True)
    time.sleep(6)
    if not subprocess.run(["tasklist", "/FI", "IMAGENAME eq explorer.exe", "/NH"], capture_output=True, text=True, check=False).stdout.count("explorer.exe"):
        subprocess.Popen(["explorer.exe"])
    time.sleep(14)
    f.close_notices()
    return taskbar_button()


def entry_from_start(title):
    """The entry in the pane that Start's search shows beside the app."""
    import uiautomation as auto
    user32.keybd_event(0x5B, 0, 0, None)
    user32.keybd_event(0x5B, 0, 2, None)
    time.sleep(3)
    auto.SendKeys("Flectar Mail", interval=0.05)
    time.sleep(6)
    screen("start-search")
    items, windows = menu_items()
    say("what Start's search says", items=[(i["kind"], i["name"], i["box"], i["window"]) for i in items if i["window"] != "Shell_TrayWnd"][:60], windows=windows)
    return entry_of(items, title)


def screen(name):
    ImageGrab.grab(all_screens=True).save(OUT / f"{name}.png")


def taskbar_button():
    import uiautomation as auto
    bar = auto.PaneControl(searchDepth=1, ClassName="Shell_TrayWnd")
    seen = []
    for control, _ in auto.WalkControl(bar, maxDepth=12):
        try:
            if control.ControlTypeName == "ButtonControl":
                seen.append(control.Name)
                if control.Name.startswith("Flectar Mail"):
                    r = control.BoundingRectangle
                    return ((r.left + r.right) // 2, (r.top + r.bottom) // 2), seen
        except Exception:  # noqa: BLE001 (it went away while the bar was read)
            continue
    return None, seen


def menu_items():
    """What the menu above the taskbar says, wherever Windows puts it."""
    import uiautomation as auto
    root = auto.GetRootControl()
    items, windows = [], []
    for window in root.GetChildren():
        try:
            windows.append(f"{window.Name} [{window.ClassName}]")
            if window.ClassName == "Shell_TrayWnd" or window.Name.startswith("Flectar Mail ") and "Jump" not in window.Name:
                pass
            for control, _ in auto.WalkControl(window, maxDepth=14):
                if control.ControlTypeName in ("MenuItemControl", "ListItemControl", "ButtonControl", "TextControl") and control.Name:
                    r = control.BoundingRectangle
                    items.append({"kind": control.ControlTypeName[:-7], "name": control.Name, "box": (r.left, r.top, r.right, r.bottom),
                                  "window": window.ClassName})
        except Exception:  # noqa: BLE001 (it went away while it was read)
            continue
    return items, windows


def open_menu(name):
    """Right clicks the app's button on the taskbar and gives back the entry."""
    place, seen = taskbar_button()
    if not check(f"{name}: the taskbar has the app's button", bool(place), buttons=seen[-12:]):
        screen(f"{name}-no-button")
        return None
    f.right_click(*place)
    time.sleep(2.0)
    screen(f"{name}-menu")
    items, windows = menu_items()
    near = [i for i in items if i["box"][1] > place[1] - 420 and abs((i["box"][0] + i["box"][2]) // 2 - place[0]) < 260 and i["box"][3] < place[1] + 10]
    say(f"{name}: what the menu says", items=[(i["kind"], i["name"], i["box"]) for i in near][:20], windows=windows)
    return near


def entry_of(near, title):
    rows = [i for i in near or () if i["name"] == title]
    rows.sort(key=lambda i: i["kind"] not in ("ListItem", "MenuItem"))
    return rows[0] if rows else None


def set_system_mode(light):
    with winreg.CreateKey(winreg.HKEY_CURRENT_USER, c.PERSONALIZE) as handle:
        for name in ("AppsUseLightTheme", "SystemUsesLightTheme"):
            winreg.SetValueEx(handle, name, 0, winreg.REG_DWORD, int(light))
    c.announce_colors()
    time.sleep(2)


def composer_of(hwnd):
    nodes = f.tree(hwnd)
    names = [n["name"] for n in nodes if n["kind"] in ("Edit", "Button") and n["name"]]
    return "Send" in names or any(n.startswith("Send") for n in names), names[-30:]


def window_of(pid, seconds=40):
    until = time.monotonic() + seconds
    while time.monotonic() < until:
        found = c.app_windows(pid)
        if found:
            return found[0]
        time.sleep(0.4)
    return None


def plain():
    began = time.time()
    app, hwnd = f.start(theme="light", keepRunningOnClose=False)
    app.drain(9)
    lists = written_lists(began)
    check("the list is written once the app has started", len(lists) == 1 and lists[0]["--mailto mailto:"] and lists[0]["New email"], lists=lists)
    for light in (True, False):
        set_system_mode(light)
        near = open_menu("light" if light else "dark")
        entry = entry_of(near, "New email")
        check(f"{'light' if light else 'dark'}: the menu offers New email", bool(entry))
        if entry and not light:
            c.click(*middle(entry))
            app.drain(4)
            opened, names = composer_of(hwnd)
            shot(hwnd, "opened-from-the-menu")
            check("New email opens a new message in the running app", opened, names=names)
            running = processes()
            check("without a second app", len(running) == 1, running=running)
        else:
            tap(app, "escape")
            tap(app, "escape")
    set_system_mode(True)
    app.close()
    left = processes()
    check("the app has ended", not left, left=left)
    # What Explorer does with the entry while the app isn't running.
    began = time.time()
    app = c.App(EXE)
    app.close()
    link = OUT / "entry.lnk"
    subprocess.run(["powershell", "-NoProfile", "-Command",
                    f"$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{link.resolve()}'); $s.TargetPath='{EXE}'; $s.Arguments='--mailto mailto:'; $s.Save()"], check=True)
    os.startfile(str(link.resolve()))
    time.sleep(14)
    running = processes()
    hwnd = window_of(running[0]["pid"]) if running else None
    if check("the entry starts the app", len(running) == 1 and bool(hwnd), running=running):
        opened, names = composer_of(hwnd)
        shot(hwnd, "started-from-the-entry")
        check("and opens a new message in it", opened, names=names)
    for row in running:
        subprocess.run(["taskkill", "/PID", str(row["pid"]), "/F"], check=False)
    time.sleep(2)
    # Another language.
    began = time.time()
    app, hwnd = f.start(theme="light", keepRunningOnClose=False, language="de")
    app.drain(9)
    lists = written_lists(began)
    check("in German it says so", len(lists) == 1 and lists[0]["Neue E-Mail"] and not lists[0]["New email"], lists=lists)
    near = open_menu("german")
    check("german: the menu offers Neue E-Mail", bool(entry_of(near, "Neue E-Mail")))
    tap(app, "escape")
    app.close()


def launch():
    aumid = f"{os.environ['PACKAGE_FAMILY']}!FlectarMail"
    subprocess.run(["explorer.exe", f"shell:AppsFolder\\{aumid}"], check=False)
    until = time.monotonic() + 60
    while time.monotonic() < until:
        rows = processes()
        if rows and window_of(rows[0]["pid"], 1):
            return rows
        time.sleep(0.5)
    return processes()


def end():
    for row in processes():
        subprocess.run(["taskkill", "/PID", str(row["pid"]), "/F"], check=False, capture_output=True)
    time.sleep(3)


def escape():
    user32.keybd_event(0x1B, 0, 0, None)
    user32.keybd_event(0x1B, 0, 2, None)
    time.sleep(1)


def store():
    family = os.environ["PACKAGE_FAMILY"]
    private = Path(os.environ["LOCALAPPDATA"]) / "Packages" / family
    database = private / "LocalCache/Roaming/flectar-mail/flectar-mail.db"

    rows = launch()
    say("the package runs", rows=rows, database=database.exists())
    time.sleep(6)
    end()
    if database.exists():
        for old in database.parent.glob("flectar-mail.db*"):
            old.unlink()
        shutil.copy(SEED, database)
    began = time.time()
    rows = launch()
    time.sleep(12)
    real, inside = written_lists(began, keep="store"), written_lists(began, private / "LocalCache/Roaming/Microsoft/Windows/Recent/CustomDestinations")
    say("where the list went", for_windows=real, private=inside,
        every_new_file=[str(p) for p in private.rglob("*.customDestinations-ms")])
    for light in (True, False):
        set_system_mode(light)
        near = open_menu("store-light" if light else "store-dark")
        entry = entry_of(near, "New email")
        check(f"store, {'light' if light else 'dark'}: the menu offers New email", bool(entry))
        if entry and not light:
            before = processes()
            c.click(*middle(entry))
            time.sleep(5)
            after = processes()
            hwnd = window_of(after[0]["pid"]) if after else None
            opened, names = composer_of(hwnd) if hwnd else (False, [])
            if hwnd:
                shot(hwnd, "store-opened-from-the-menu")
            check("store: New email opens a new message in the running app", opened, names=names)
            check("store: without a second app", [r["pid"] for r in before] == [r["pid"] for r in after], before=before, after=after)
        else:
            escape()
    set_system_mode(True)
    # At a larger scale, whose pictures are larger.
    for percent in (150, 200):
        say(f"store: at {percent}%", scale=set_scale(percent))
        near = open_menu(f"store-{percent}")
        check(f"store, {percent}%: the menu offers New email", bool(entry_of(near, "New email")))
        escape()
    say("store: at 100% again", scale=set_scale(100))
    end()


def click_the_entry(name):
    """Clicks the entry of the app, which doesn't run, and says what starts."""
    before = processes()
    near = open_menu(name)
    entry = entry_of(near, "New email") if near else None
    if not entry:
        escape()
        entry = entry_from_start("New email")
    if not check(f"{name}: the entry is there while the app is closed", bool(entry) and not before, before=before):
        return
    c.click(*middle(entry))
    time.sleep(18)
    screen(f"{name}-started")
    rows = processes()
    check(f"{name}: the entry starts the package's own app", len(rows) == 1 and bool(rows[0]["package"]), rows=rows)
    unpackaged = Path(os.environ["APPDATA"]) / "flectar-mail"
    check(f"{name}: with the package's mail, not a second profile", not unpackaged.exists(), second=unpackaged.exists())
    hwnd = window_of(rows[0]["pid"]) if rows else None
    if check(f"{name}: with a window", bool(hwnd)):
        opened, names = composer_of(hwnd)
        shot(hwnd, f"{name}-window")
        check(f"{name}: and opens a new message in it", opened, names=names)


def install(package):
    done = subprocess.run(["powershell", "-NoProfile", "-Command",
                           f"Add-AppxPackage -Path '{package}'; (Get-AppxPackage -Name 'Flectar.FlectarMail').PackageFullName"],
                          capture_output=True, text=True, check=False)
    return {"now": done.stdout.strip(), "error": done.stderr.strip()[-600:]}


def update():
    aumid = f"{os.environ['PACKAGE_FAMILY']}!FlectarMail"
    place, seen = pin(aumid)
    say("the app is on the taskbar", place=place, buttons=seen[-12:])
    began = time.time()
    launch()
    time.sleep(12)
    say("the list of the first version", lists=written_lists(began, keep="first"))
    end()
    click_the_entry("first-version")
    end()
    say("the next version", **install(os.environ["NEXT"]))
    time.sleep(8)
    check("the next version hasn't run yet", not processes())
    click_the_entry("next-version")
    end()


def marks():
    say("scales", first=set_scale(100))
    for name in os.environ["MARKS"].split(";"):
        short = Path(name).stem
        end()
        say(f"{short}: installed", **install(name))
        time.sleep(3)
        launch()
        time.sleep(12)
        for percent in (100, 150, 200):
            facts = set_scale(percent)
            for light in (True, False):
                set_system_mode(light)
                near = open_menu(f"{short}-{percent}-{'light' if light else 'dark'}")
                entry = entry_of(near, "New email")
                check(f"{short}, {percent}%, {'light' if light else 'dark'}: the menu offers New email", bool(entry), entry=entry, scale=facts)
                escape()
    set_system_mode(True)
    set_scale(100)
    end()


def main():
    facts = {"before": c.system_facts(), "resolution": c.set_resolution(1920, 1080), "notices": f.close_notices(), "minimized": c.clear_desktop()}
    c.set_transparency(True)
    facts["wallpaper"] = c.set_scenic_wallpaper(OUT)
    time.sleep(2)
    print(json.dumps(facts, default=str), flush=True)
    for path in c.profile_dirs():
        shutil.rmtree(path, ignore_errors=True)
    try:
        {"plain": plain, "store": store, "update": update, "marks": marks}[PART.split("-")[0]]()
    except Exception as error:  # noqa: BLE001 - what was found so far is worth keeping
        check("the steps came to their end", False, error=repr(error))
        raise
    finally:
        screen("screen-at-the-end")
        (OUT / "facts.json").write_text(json.dumps(f.FACTS, indent=1, ensure_ascii=False, default=str), encoding="utf-8")


main()
