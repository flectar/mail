#!/usr/bin/env python3
"""Photographs Flectar Mail on a Windows runner, over a wallpaper of color fields.

Mica shows the wallpaper through a tint while its window is the active one and
a plain color while it is not. So the window's ground is photographed both
ways, light and dark, with each presenter, and its colors are measured: a
ground that differs between the two photographs, or that runs from one color
to another across the wallpaper's fields, is the live material.

The app is also photographed while the system's own light or dark differs
from the app's, as the system changes under an app that follows it, without a
tab bar, with the system's title bar, and in a window made again after the
app was hidden to the tray.

Usage: python capture_app.py OUT_DIR APP_EXE
"""
import ctypes
import json
import os
import platform
import queue
import shutil
import sqlite3
import subprocess
import sys
import threading
import time
import winreg
from ctypes import wintypes
from pathlib import Path

import numpy as np
from PIL import Image, ImageGrab

user32 = ctypes.WinDLL("user32", use_last_error=True)
dwmapi = ctypes.WinDLL("dwmapi")
user32.SetProcessDpiAwarenessContext.argtypes = [wintypes.HANDLE]
user32.SetProcessDpiAwarenessContext.restype = wintypes.BOOL
user32.SetProcessDpiAwarenessContext(wintypes.HANDLE(-4))
user32.GetClientRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
user32.ClientToScreen.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.POINT)]
user32.GetForegroundWindow.restype = wintypes.HWND
user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
user32.GetWindow.argtypes = [wintypes.HWND, wintypes.UINT]
user32.GetWindow.restype = wintypes.HWND
user32.IsWindowVisible.argtypes = [wintypes.HWND]
user32.IsIconic.argtypes = [wintypes.HWND]
user32.ShowWindow.argtypes = [wintypes.HWND, ctypes.c_int]
user32.GetWindowLongW.argtypes = [wintypes.HWND, ctypes.c_int]
user32.SetCursorPos.argtypes = [ctypes.c_int, ctypes.c_int]
user32.mouse_event.argtypes = [wintypes.DWORD, wintypes.DWORD, wintypes.DWORD, wintypes.DWORD,
                               ctypes.c_void_p]
user32.keybd_event.argtypes = [wintypes.BYTE, wintypes.BYTE, wintypes.DWORD, ctypes.c_void_p]
user32.SystemParametersInfoW.argtypes = [wintypes.UINT, wintypes.UINT, ctypes.c_void_p,
                                         wintypes.UINT]
user32.SystemParametersInfoW.restype = wintypes.BOOL
user32.SendMessageTimeoutW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM,
                                       wintypes.LPCWSTR, wintypes.UINT, wintypes.UINT,
                                       ctypes.POINTER(ctypes.c_size_t)]
user32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
user32.SetWindowPos.argtypes = [wintypes.HWND, wintypes.HWND, ctypes.c_int, ctypes.c_int,
                                ctypes.c_int, ctypes.c_int, wintypes.UINT]
user32.GetSystemMetrics.argtypes = [ctypes.c_int]
user32.GetDpiForWindow.argtypes = [wintypes.HWND]
user32.GetDpiForWindow.restype = wintypes.UINT
dwmapi.DwmGetWindowAttribute.argtypes = [wintypes.HWND, wintypes.DWORD, ctypes.c_void_p,
                                         wintypes.DWORD]
dwmapi.DwmGetWindowAttribute.restype = ctypes.c_long
dwmapi.DwmIsCompositionEnabled.argtypes = [ctypes.POINTER(wintypes.BOOL)]
ENUM_WINDOWS = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)


class MemoryCounters(ctypes.Structure):
    """PROCESS_MEMORY_COUNTERS_EX."""
    _fields_ = [("cb", wintypes.DWORD), ("PageFaultCount", wintypes.DWORD),
                ("PeakWorkingSetSize", ctypes.c_size_t), ("WorkingSetSize", ctypes.c_size_t),
                ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
                ("QuotaPagedPoolUsage", ctypes.c_size_t),
                ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
                ("QuotaNonPagedPoolUsage", ctypes.c_size_t), ("PagefileUsage", ctypes.c_size_t),
                ("PeakPagefileUsage", ctypes.c_size_t), ("PrivateUsage", ctypes.c_size_t)]


psapi = ctypes.WinDLL("psapi")
psapi.GetProcessMemoryInfo.argtypes = [wintypes.HANDLE, ctypes.POINTER(MemoryCounters),
                                       wintypes.DWORD]
psapi.GetProcessMemoryInfo.restype = wintypes.BOOL
user32.EnumWindows.argtypes = [ENUM_WINDOWS, wintypes.LPARAM]


class DEVMODEW(ctypes.Structure):
    _fields_ = [
        ("dmDeviceName", wintypes.WCHAR * 32), ("dmSpecVersion", wintypes.WORD),
        ("dmDriverVersion", wintypes.WORD), ("dmSize", wintypes.WORD),
        ("dmDriverExtra", wintypes.WORD), ("dmFields", wintypes.DWORD),
        ("dmPositionX", wintypes.LONG), ("dmPositionY", wintypes.LONG),
        ("dmDisplayOrientation", wintypes.DWORD), ("dmDisplayFixedOutput", wintypes.DWORD),
        ("dmColor", wintypes.SHORT), ("dmDuplex", wintypes.SHORT),
        ("dmYResolution", wintypes.SHORT), ("dmTTOption", wintypes.SHORT),
        ("dmCollate", wintypes.SHORT), ("dmFormName", wintypes.WCHAR * 32),
        ("dmLogPixels", wintypes.WORD), ("dmBitsPerPel", wintypes.DWORD),
        ("dmPelsWidth", wintypes.DWORD), ("dmPelsHeight", wintypes.DWORD),
        ("dmDisplayFlags", wintypes.DWORD), ("dmDisplayFrequency", wintypes.DWORD),
        ("dmICMMethod", wintypes.DWORD), ("dmICMIntent", wintypes.DWORD),
        ("dmMediaType", wintypes.DWORD), ("dmDitherType", wintypes.DWORD),
        ("dmReserved1", wintypes.DWORD), ("dmReserved2", wintypes.DWORD),
        ("dmPanningWidth", wintypes.DWORD), ("dmPanningHeight", wintypes.DWORD),
    ]


class HIGHCONTRASTW(ctypes.Structure):
    _fields_ = [("cbSize", wintypes.UINT), ("dwFlags", wintypes.DWORD),
                ("lpszDefaultScheme", wintypes.LPWSTR)]


user32.EnumDisplaySettingsW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD,
                                        ctypes.POINTER(DEVMODEW)]
user32.ChangeDisplaySettingsExW.argtypes = [wintypes.LPCWSTR, ctypes.POINTER(DEVMODEW),
                                            wintypes.HWND, wintypes.DWORD, ctypes.c_void_p]
user32.ChangeDisplaySettingsExW.restype = ctypes.c_long

PERSONALIZE = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"
METRIC_PREFIX = "FLECTAR_STARTUP_METRIC "
RENDERER_PREFIX = "FLECTAR_RENDERER "
READY_EVENT = "core_ready_frame"
READY_SECONDS = 180
WM_CLOSE = 0x0010
GW_OWNER = 4
GWL_EXSTYLE = -20
WS_EX_TOOLWINDOW = 0x00000080
# Where the window is put for every photograph, in screen pixels.
PLACE = (230, 90, 1400, 880)


def registry_value(root, key, name):
    try:
        with winreg.OpenKey(root, key) as handle:
            return winreg.QueryValueEx(handle, name)[0]
    except OSError:
        return None


def system_facts():
    version = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"
    composition = wintypes.BOOL()
    dwmapi.DwmIsCompositionEnabled(ctypes.byref(composition))
    return {
        "platform": platform.platform(),
        "product": registry_value(winreg.HKEY_LOCAL_MACHINE, version, "ProductName"),
        "display_version": registry_value(winreg.HKEY_LOCAL_MACHINE, version, "DisplayVersion"),
        "build": registry_value(winreg.HKEY_LOCAL_MACHINE, version, "CurrentBuildNumber"),
        "transparency": registry_value(winreg.HKEY_CURRENT_USER, PERSONALIZE,
                                       "EnableTransparency"),
        "apps_light": registry_value(winreg.HKEY_CURRENT_USER, PERSONALIZE, "AppsUseLightTheme"),
        "force_effect_mode": registry_value(winreg.HKEY_LOCAL_MACHINE,
                                            r"SOFTWARE\Microsoft\Windows\Dwm", "ForceEffectMode"),
        "composition": bool(composition.value),
        "high_contrast": bool(high_contrast().dwFlags & 0x1),
        "screen": [user32.GetSystemMetrics(0), user32.GetSystemMetrics(1)],
    }


def set_resolution(width, height):
    mode = DEVMODEW(dmSize=ctypes.sizeof(DEVMODEW))
    available = set()
    index = 0
    while user32.EnumDisplaySettingsW(None, index, ctypes.byref(mode)):
        available.add((mode.dmPelsWidth, mode.dmPelsHeight))
        index += 1
    current = DEVMODEW(dmSize=ctypes.sizeof(DEVMODEW))
    user32.EnumDisplaySettingsW(None, -1, ctypes.byref(current))
    result = {"before": [current.dmPelsWidth, current.dmPelsHeight]}
    if (width, height) not in available:
        result["changed"] = False
        return result
    current.dmPelsWidth, current.dmPelsHeight = width, height
    current.dmFields = 0x00080000 | 0x00100000  # DM_PELSWIDTH | DM_PELSHEIGHT
    result["changed"] = user32.ChangeDisplaySettingsExW(None, ctypes.byref(current), None, 0,
                                                        None) == 0
    time.sleep(4)
    return result


def set_transparency(on):
    """Windows' own switch for its materials, "Transparency effects" in Settings."""
    with winreg.CreateKey(winreg.HKEY_CURRENT_USER, PERSONALIZE) as handle:
        winreg.SetValueEx(handle, "EnableTransparency", 0, winreg.REG_DWORD, int(on))
    announce_colors()


def high_contrast():
    state = HIGHCONTRASTW(cbSize=ctypes.sizeof(HIGHCONTRASTW))
    # SPI_GETHIGHCONTRAST
    user32.SystemParametersInfoW(0x0042, state.cbSize, ctypes.byref(state), 0)
    return state


def set_high_contrast(on):
    """A contrast theme, as Settings turns one on: the system's default one."""
    state = high_contrast()
    # HCF_HIGHCONTRASTON
    state.dwFlags = state.dwFlags | 0x1 if on else state.dwFlags & ~0x1
    # SPI_SETHIGHCONTRAST, written to the profile and announced.
    return bool(user32.SystemParametersInfoW(0x0043, state.cbSize, ctypes.byref(state), 3))


def set_wallpaper(out):
    width, height = user32.GetSystemMetrics(0), user32.GetSystemMetrics(1)
    # Fields of color that a heavy blur still tells apart from left to right.
    ramp = np.linspace(0.0, 1.0, width)
    red = np.clip(1.0 - 2.0 * ramp, 0.0, 1.0)
    blue = np.clip(2.0 * ramp - 1.0, 0.0, 1.0)
    green = 1.0 - red - blue
    row = np.stack([red, green, blue], axis=1)
    pixels = np.broadcast_to((row * 255).astype(np.uint8), (height, width, 3))
    path = (out / "wallpaper.bmp").resolve()
    Image.fromarray(np.ascontiguousarray(pixels)).save(path)
    # SPI_SETDESKWALLPAPER, written to the profile and announced.
    return bool(user32.SystemParametersInfoW(20, 0, str(path), 3))


def set_scenic_wallpaper(out):
    """Soft fields of color, as a desktop picture has them, for the photographs to show."""
    width, height = user32.GetSystemMetrics(0), user32.GetSystemMetrics(1)
    y, x = np.mgrid[0:height, 0:width].astype(np.float64)
    image = np.zeros((height, width, 3)) + np.array([16.0, 30.0, 74.0])
    fields = ((0.18, 0.30, 0.42, (0, 120, 212)), (0.78, 0.22, 0.38, (136, 23, 152)),
              (0.58, 0.88, 0.46, (255, 140, 0)), (0.08, 0.92, 0.34, (0, 178, 148)))
    for center_x, center_y, radius, color in fields:
        distance = ((x - center_x * width) ** 2 + (y - center_y * height) ** 2) / (
            radius * width) ** 2
        weight = np.exp(-2.5 * distance)[..., None]
        image = image * (1.0 - weight) + np.array(color, dtype=np.float64) * weight
    path = (out / "wallpaper-scenic.bmp").resolve()
    Image.fromarray(np.clip(image, 0, 255).astype(np.uint8)).save(path)
    return bool(user32.SystemParametersInfoW(20, 0, str(path), 3))


def profile_dirs():
    return [Path(os.environ[name]) / "flectar-mail" for name in ("APPDATA", "LOCALAPPDATA")]


def database():
    return Path(os.environ["APPDATA"]) / "flectar-mail" / "flectar-mail.db"


def seed_local_account():
    """The rows the app writes when mail is first kept on this device."""
    con = sqlite3.connect(database())
    try:
        now = int(time.time() * 1000)
        con.execute("INSERT INTO accounts (mail_protocol, created_at) VALUES ('local', ?)", (now,))
        account = con.execute(
            "SELECT id FROM accounts WHERE mail_protocol = 'local'").fetchone()[0]
        con.execute(
            "INSERT INTO folders (account_id, path, delimiter, role, detected_role, selectable,"
            " can_create_children, can_rename, can_delete)"
            " VALUES (?, 'Trash', '/', 'trash', 'trash', 1, 1, 1, 1)", (account,))
        con.commit()
    finally:
        con.close()


def save_settings(**fields):
    """The saved settings with these fields. A row that isn't there yet gets the field a
    saved row must hold."""
    con = sqlite3.connect(database())
    try:
        row = con.execute("SELECT value FROM app_settings WHERE key = 'settings'").fetchone()
        settings = json.loads(row[0]) if row else {"undoSendSeconds": 10}
        settings.update(fields)
        con.execute("INSERT OR REPLACE INTO app_settings (key, value) VALUES ('settings', ?)",
                    (json.dumps(settings),))
        con.commit()
        return bool(row)
    finally:
        con.close()


def saved_settings():
    if not database().exists():
        return None
    con = sqlite3.connect(database())
    try:
        row = con.execute("SELECT value FROM app_settings WHERE key = 'settings'").fetchone()
        return json.loads(row[0]) if row else None
    finally:
        con.close()


def announce_colors():
    result = ctypes.c_size_t()
    # WM_SETTINGCHANGE to every top-level window, more than once, as Settings sends it. On
    # Windows 11 24H2 a window that asks the system for its dark mode while it handles the
    # first of them is still told the old one.
    for _ in range(2):
        user32.SendMessageTimeoutW(wintypes.HWND(0xFFFF), 0x001A, 0, "ImmersiveColorSet",
                                   0x0002, 2000, ctypes.byref(result))
        time.sleep(0.5)


def set_system_light(light):
    """Windows' own choice of light or dark for apps."""
    with winreg.CreateKey(winreg.HKEY_CURRENT_USER, PERSONALIZE) as handle:
        winreg.SetValueEx(handle, "AppsUseLightTheme", 0, winreg.REG_DWORD, int(light))
    announce_colors()


def window_attributes(hwnd):
    """What DWM holds for the window: its backdrop's type and its dark mode."""
    found = {}
    for name, attribute in (("backdrop", 38), ("dark", 20)):
        value = ctypes.c_int(-1)
        result = dwmapi.DwmGetWindowAttribute(hwnd, attribute, ctypes.byref(value),
                                              ctypes.sizeof(value))
        found[name] = value.value if result >= 0 else f"0x{result & 0xFFFFFFFF:08X}"
    return found


def clear_desktop():
    """Minimize every other window, so that the desktop's picture is all that lies behind the
    app and beside it in a photograph."""
    minimized = []

    def collect(hwnd, _):
        name = ctypes.create_unicode_buffer(200)
        user32.GetClassNameW(hwnd, name, 200)
        if (user32.IsWindowVisible(hwnd) and not user32.IsIconic(hwnd)
                and not user32.GetWindow(hwnd, GW_OWNER)
                and not user32.GetWindowLongW(hwnd, GWL_EXSTYLE) & WS_EX_TOOLWINDOW
                and name.value not in ("Progman", "WorkerW", "Shell_TrayWnd",
                                       "Shell_SecondaryTrayWnd")):
            # SW_MINIMIZE
            user32.ShowWindow(hwnd, 6)
            minimized.append(name.value)
        return True

    user32.EnumWindows(ENUM_WINDOWS(collect), 0)
    return minimized


def app_windows(pid):
    found = []

    def collect(hwnd, _):
        process = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(process))
        if (process.value == pid and user32.IsWindowVisible(hwnd)
                and not user32.GetWindow(hwnd, GW_OWNER)
                and not user32.GetWindowLongW(hwnd, GWL_EXSTYLE) & WS_EX_TOOLWINDOW):
            found.append(hwnd)
        return True

    user32.EnumWindows(ENUM_WINDOWS(collect), 0)
    return found


def client_on_screen(hwnd):
    rect = wintypes.RECT()
    user32.GetClientRect(hwnd, ctypes.byref(rect))
    origin = wintypes.POINT(0, 0)
    user32.ClientToScreen(hwnd, ctypes.byref(origin))
    return origin.x, origin.y, rect.right - rect.left, rect.bottom - rect.top


def frame_on_screen(hwnd):
    rect = wintypes.RECT()
    # DWMWA_EXTENDED_FRAME_BOUNDS
    dwmapi.DwmGetWindowAttribute(hwnd, 9, ctypes.byref(rect), ctypes.sizeof(rect))
    return rect.left, rect.top, rect.right, rect.bottom


def foreground_facts():
    hwnd = user32.GetForegroundWindow()
    title = ctypes.create_unicode_buffer(200)
    user32.GetWindowTextW(hwnd, title, 200)
    name = ctypes.create_unicode_buffer(200)
    user32.GetClassNameW(hwnd, name, 200)
    return {"title": title.value, "class": name.value}


def click(x, y):
    # The window hears of the move before the press, and the press comes before a tooltip
    # opens and takes it.
    user32.SetCursorPos(x, y)
    time.sleep(0.15)
    user32.mouse_event(0x0002, 0, 0, 0, None)
    time.sleep(0.05)
    user32.mouse_event(0x0004, 0, 0, 0, None)


def park_cursor():
    user32.SetCursorPos(user32.GetSystemMetrics(0) - 6, user32.GetSystemMetrics(1) // 2)


def region(image, box, client, scale, left, top, right, bottom):
    """Mean color of a part of the client area and how it runs from left to right. The edges
    are logical pixels from the client area's left and top, or from its right and bottom when
    negative."""
    x, y, width, height = client

    def across(value, size):
        value = round(value * scale)
        return value if value >= 0 else size + value

    x0, x1 = x - box[0] + across(left, width), x - box[0] + across(right, width)
    y0, y1 = y - box[1] + across(top, height), y - box[1] + across(bottom, height)
    pixels = np.asarray(image.convert("RGB"), dtype=np.float64)[y0:y1, x0:x1]
    if pixels.size == 0:
        return None
    columns = pixels.mean(axis=0)
    third = max(columns.shape[0] // 3, 1)
    return {
        "mean": [round(v, 1) for v in pixels.reshape(-1, 3).mean(axis=0)],
        "left_third": [round(v, 1) for v in columns[:third].mean(axis=0)],
        "right_third": [round(v, 1) for v in columns[-third:].mean(axis=0)],
        "spread": [round(v, 2) for v in pixels.reshape(-1, 3).std(axis=0)],
    }


def photograph(hwnd, path):
    left, top, right, bottom = frame_on_screen(hwnd)
    box = (max(left - 24, 0), max(top - 24, 0), right + 24, bottom + 24)
    image = ImageGrab.grab(bbox=box, all_screens=True)
    image.save(path)
    client = client_on_screen(hwnd)
    scale = user32.GetDpiForWindow(hwnd) / 96
    return {
        "client": client,
        "scale": scale,
        "foreground": foreground_facts(),
        "dwm": window_attributes(hwnd),
        # The rail between its destinations and Settings, the strip between the tabs and the
        # window's buttons, and the page.
        "rail": region(image, box, client, scale, 4, 300, 44, -120),
        "strip": region(image, box, client, scale, -460, 6, -170, 36),
        "page": region(image, box, client, scale, 400, 300, 900, 600),
    }


def memory(process):
    """The app's private and resident memory, in megabytes."""
    counters = MemoryCounters()
    counters.cb = ctypes.sizeof(counters)
    if not psapi.GetProcessMemoryInfo(int(process._handle), ctypes.byref(counters), counters.cb):
        return None
    return {"private": round(counters.PrivateUsage / 1048576, 1),
            "resident": round(counters.WorkingSetSize / 1048576, 1)}


def shot(app, hwnd, path):
    facts = photograph(hwnd, path)
    try:
        facts["memory"] = memory(app.process)
    except Exception as error:  # noqa: BLE001 - a photograph is worth more than its figures
        facts["memory_error"] = repr(error)
    return facts


class App:
    def __init__(self, exe, environment=None):
        self.output = []
        self.lines = queue.Queue()
        self.process = subprocess.Popen(
            [exe], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
            env=dict(os.environ, FLECTAR_STARTUP_METRICS="1", **(environment or {})))
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in iter(self.process.stderr.readline, b""):
            self.lines.put(line.decode("utf-8", errors="replace").rstrip())
        self.lines.put(None)

    def drain(self, seconds):
        deadline = time.monotonic() + seconds
        while (remaining := deadline - time.monotonic()) > 0:
            try:
                line = self.lines.get(timeout=remaining)
            except queue.Empty:
                return
            if line is None:
                return
            self.output.append(line)

    def event(self, prefix, name):
        for line in self.output:
            if line.startswith(prefix):
                try:
                    payload = json.loads(line[len(prefix):])
                except ValueError:
                    continue
                if payload.get("event") == name:
                    return payload
        return None

    def wait_for(self, prefix, name, seconds):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            if self.event(prefix, name) is not None:
                return True
            if self.process.poll() is not None:
                self.drain(1)
                return self.event(prefix, name) is not None
            self.drain(0.5)
        return False

    def window(self, seconds=30):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            windows = app_windows(self.process.pid)
            if windows:
                return windows[0]
            self.drain(0.3)
        return None

    def close(self):
        for hwnd in app_windows(self.process.pid):
            user32.PostMessageW(hwnd, WM_CLOSE, 0, 0)
        try:
            self.process.wait(timeout=30)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        self.drain(2)
        return self.process.returncode

    def log(self):
        """What the renderers said, without the metrics."""
        return [line for line in self.output
                if line.startswith(("Slint:", RENDERER_PREFIX)) or "panicked" in line]


def activate(hwnd):
    """Click the rail between its destinations and Settings, where nothing answers."""
    x, y, _, height = client_on_screen(hwnd)
    scale = user32.GetDpiForWindow(hwnd) / 96
    click(x + round(24 * scale), y + height - round(260 * scale))
    time.sleep(0.4)
    park_cursor()


def mail_button(hwnd):
    """The first destination of the rail, in screen pixels, under a top bar or without."""
    x, y, _, _ = client_on_screen(hwnd)
    scale = user32.GetDpiForWindow(hwnd) / 96
    return x + round(24 * scale), y + round(68 * scale)


def deactivate():
    """Click the desktop beside the window."""
    click(user32.GetSystemMetrics(0) - 40, user32.GetSystemMetrics(1) - 160)
    time.sleep(0.4)
    park_cursor()


def settings_button(hwnd):
    """The lowest destination of the rail, in screen pixels."""
    x, y, _, height = client_on_screen(hwnd)
    scale = user32.GetDpiForWindow(hwnd) / 96
    return x + round(24 * scale), y + height - round(28 * scale)


def page_color(hwnd):
    """The mean color of the page's part that `photograph` measures."""
    left, top, right, bottom = frame_on_screen(hwnd)
    box = (max(left - 24, 0), max(top - 24, 0), right + 24, bottom + 24)
    image = ImageGrab.grab(bbox=box, all_screens=True)
    scale = user32.GetDpiForWindow(hwnd) / 96
    found = region(image, box, client_on_screen(hwnd), scale, 400, 300, 900, 600)
    return found["mean"] if found else None


def same_color(one, other):
    return bool(one and other) and all(abs(a - b) <= 3 for a, b in zip(one, other))


def leave_settings(app, hwnd, mail_page):
    """Back to mail, whose page has the color `mail_page`. The rail's first destination is
    tried, and Settings' own button, which closes it, makes sure. What the page showed after
    each click is recorded: "m" for mail and "s" for Settings, at a fifth of a second, at
    three fifths and at a second and a half."""
    found = {"clicks": []}

    def press(name, point):
        click(*point)
        seen = ""
        waited = 0.0
        for moment in (0.2, 0.6, 1.5):
            if moment == 0.6:
                park_cursor()
            app.drain(moment - waited)
            waited = moment
            seen += "m" if same_color(page_color(hwnd), mail_page) else "s"
        found["clicks"].append(f"{name} {seen}")
        return seen.endswith("m")

    left = press("mail", mail_button(hwnd))
    for _ in range(3):
        if left:
            break
        left = press("settings", settings_button(hwnd))
    found["left"] = left
    return found


def place(hwnd):
    left, top, width, height = PLACE
    # SWP_NOZORDER | SWP_NOACTIVATE
    user32.SetWindowPos(hwnd, None, left, top, width, height, 0x0004 | 0x0010)


def run(out, exe, name, environment=None, settle=3.0, inactive=True, settings=False,
        wait_gpu=False, steps=(), kill=False):
    """One launch of the app. `steps` are (suffix, action) pairs: each action gets the app and
    its window and returns the window to photograph under that suffix, or None for the same
    one."""
    record = {"name": name, "environment": environment or {}, "saved": saved_settings()}
    app = App(exe, environment)
    try:
        record["ready"] = app.wait_for(METRIC_PREFIX, READY_EVENT, READY_SECONDS)
        if wait_gpu:
            record["gpu_ready"] = app.wait_for(RENDERER_PREFIX, "gpu_ready", 90)
            record["gpu"] = app.event(RENDERER_PREFIX, "gpu_ready")
        hwnd = app.window()
        if not hwnd:
            record["error"] = "no window"
            return record
        place(hwnd)
        app.drain(settle)
        activate(hwnd)
        app.drain(settle)
        record["active"] = shot(app, hwnd, out / f"{name}-active.png")
        if inactive:
            deactivate()
            app.drain(settle)
            record["inactive"] = shot(app, hwnd, out / f"{name}-inactive.png")
        if settings:
            activate(hwnd)
            app.drain(1.0)
            click(*settings_button(hwnd))
            time.sleep(0.3)
            park_cursor()
            app.drain(settle + 2.0)
            record["settings"] = shot(app, hwnd, out / f"{name}-settings.png")
            # The app opens on the workspace it was closed in, so it is left in mail.
            record["leave_settings"] = leave_settings(app, hwnd, record["active"]["page"]["mean"])
        for suffix, action in steps:
            hwnd = action(app, hwnd) or hwnd
            app.drain(settle)
            record[suffix] = shot(app, hwnd, out / f"{name}-{suffix}.png")
        ImageGrab.grab(all_screens=True).save(out / f"{name}-screen.png")
    except Exception as error:  # noqa: BLE001 - a failed step is a finding of the probe
        record["error"] = repr(error)
    finally:
        if kill:
            app.process.kill()
            app.process.wait()
            app.drain(2)
            record["exit"] = "killed"
        else:
            record["exit"] = app.close()
        record["log"] = app.log()
        record["lines"] = len(app.output)
    return record


def system_dark(app, hwnd):
    set_system_light(False)
    app.drain(2.0)


def system_light(app, hwnd):
    set_system_light(True)
    app.drain(2.0)


def settings_announced(app, hwnd):
    """Windows announces a change of its settings while the app's theme isn't the system's."""
    announce_colors()
    app.drain(2.0)


def transparency_off(app, hwnd):
    set_transparency(False)
    app.drain(3.0)


def transparency_on(app, hwnd):
    set_transparency(True)
    app.drain(3.0)


def contrast_on(app, hwnd):
    set_high_contrast(True)
    app.drain(12.0)


def contrast_off(app, hwnd):
    set_high_contrast(False)
    app.drain(8.0)


def enlarged(app, hwnd):
    left, top, width, height = PLACE
    user32.SetWindowPos(hwnd, None, left - 60, top - 40, width + 240, height + 100,
                        0x0004 | 0x0010)
    app.drain(1.0)


def hidden_and_shown(exe):
    """Close the window, which hides the app to the tray, and launch the app again, which
    shows the one that runs in a new window."""
    def action(app, hwnd):
        user32.PostMessageW(hwnd, WM_CLOSE, 0, 0)
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and app_windows(app.process.pid):
            app.drain(0.3)
        if app_windows(app.process.pid) or app.process.poll() is not None:
            raise RuntimeError("the window did not hide to the tray")
        app.drain(2.0)
        subprocess.run([exe], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                       stderr=subprocess.DEVNULL, timeout=60, check=False)
        shown = app.window(30)
        if not shown:
            raise RuntimeError("the window did not come back")
        place(shown)
        app.drain(2.0)
        activate(shown)
        return shown
    return action


def main():
    out = Path(sys.argv[1])
    exe = str(Path(sys.argv[2]).resolve())
    out.mkdir(parents=True, exist_ok=True)
    facts = {"before": system_facts()}
    facts["resolution"] = set_resolution(1920, 1080)
    facts["minimized"] = clear_desktop()
    set_transparency(True)
    facts["wallpaper_set"] = set_wallpaper(out)
    time.sleep(3.0)
    facts["after"] = system_facts()
    ImageGrab.grab(all_screens=True).save(out / "desktop.png")
    print(json.dumps(facts, indent=1))
    sys.stdout.flush()

    for path in profile_dirs():
        shutil.rmtree(path, ignore_errors=True)
    records = []

    def record(*arguments, **options):
        result = run(out, exe, *arguments, **options)
        records.append(result)
        print(json.dumps(result))
        sys.stdout.flush()

    try:
        # A new profile opens on the welcome screen, which covers the window.
        record("welcome-light", inactive=False)
        seed_local_account()
        facts["settings_row_existed"] = save_settings(theme="light")
        record("mail-light", settings=True, steps=[("enlarged", enlarged)])
        # The app's theme against the system's, which stays light.
        save_settings(theme="dark")
        record("mail-dark", settings=True, steps=[("announced", settings_announced)])
        # The system dark under a light app.
        save_settings(theme="light")
        set_system_light(False)
        time.sleep(2.0)
        record("system-dark-app-light", inactive=False)
        set_system_light(True)
        time.sleep(2.0)
        # An app that follows the system, which changes under it.
        save_settings(theme="system")
        record("follow", inactive=False,
               steps=[("system-dark", system_dark), ("system-light", system_light)])
        set_system_light(True)
        # The system's own title bar, over the app's tab bar.
        save_settings(theme="light", windowFrame="system")
        record("system-frame-light")
        save_settings(theme="dark")
        record("system-frame-dark", inactive=False)
        # Without a bar at the window's top the material is Mica, not Mica Alt.
        save_settings(theme="light", showTabs=False)
        record("no-bar-light")
        save_settings(theme="dark")
        record("no-bar-dark")
        save_settings(showTabs=True)
        # A window made again after the app was hidden to the tray.
        save_settings(theme="light", windowFrame="integrated", closeToTray=True, showTrayIcon=True)
        record("tray-light", inactive=False, steps=[("shown-again", hidden_and_shown(exe))],
               kill=True)
        save_settings(theme="dark")
        record("tray-dark", inactive=False, steps=[("shown-again", hidden_and_shown(exe))],
               kill=True)
        save_settings(theme="light", closeToTray=False, showTrayIcon=False)
        # Windows' own switch for its materials, turned off and on under the app.
        record("effects-light", inactive=False,
               steps=[("transparency-off", transparency_off),
                      ("transparency-on", transparency_on)])
        set_transparency(True)
        # The same switch off before the app starts.
        set_transparency(False)
        time.sleep(2.0)
        try:
            record("no-transparency-light")
            save_settings(theme="dark")
            record("no-transparency-dark", inactive=False)
        finally:
            set_transparency(True)
            time.sleep(2.0)
        save_settings(theme="light")
        # The other presenters.
        record("gdi-light", {"SLINT_SOFTWARE_GDI": "1"}, inactive=False)
        # A window that can't show a material keeps none on the frame Windows draws, and
        # keeps the system's dark mode there.
        save_settings(windowFrame="system")
        record("gdi-frame-light", {"SLINT_SOFTWARE_GDI": "1"}, inactive=False)
        save_settings(theme="dark")
        record("gdi-frame-dark", {"SLINT_SOFTWARE_GDI": "1"}, inactive=False)
        save_settings(theme="light", windowFrame="integrated")
        record("gpu-light", {"FLECTAR_RENDERER": "gpu", "SLINT_WGPU_CPU": "1"}, settle=10.0,
               wait_gpu=True)
        save_settings(theme="dark")
        record("gpu-dark", {"FLECTAR_RENDERER": "gpu", "SLINT_WGPU_CPU": "1"}, settle=10.0,
               inactive=False, wait_gpu=True)
        # The same window over a desktop picture's soft colors.
        facts["scenic_wallpaper_set"] = set_scenic_wallpaper(out)
        time.sleep(3.0)
        save_settings(theme="light")
        record("scenic-light", settings=True)
        save_settings(theme="dark")
        record("scenic-dark", settings=True)
        # The states above once more over this picture, for the eye rather than the numbers.
        save_settings(theme="light", windowFrame="system")
        record("scenic-frame-light", inactive=False)
        save_settings(theme="dark")
        record("scenic-frame-dark", inactive=False)
        save_settings(theme="light", showTabs=False)
        record("scenic-no-bar-light", inactive=False)
        save_settings(theme="dark")
        record("scenic-no-bar-dark", inactive=False)
        save_settings(theme="light", showTabs=True, windowFrame="integrated")
        record("scenic-gdi-light", {"SLINT_SOFTWARE_GDI": "1"}, inactive=False)
        save_settings(theme="dark")
        record("scenic-gpu-dark", {"FLECTAR_RENDERER": "gpu", "SLINT_WGPU_CPU": "1"}, settle=10.0,
               inactive=False, wait_gpu=True)
        set_transparency(False)
        time.sleep(2.0)
        try:
            record("scenic-no-transparency-dark", inactive=False)
            save_settings(theme="light")
            record("scenic-no-transparency-light", inactive=False)
        finally:
            set_transparency(True)
            time.sleep(2.0)
        save_settings(theme="light")
        # A contrast theme, last, since it changes the whole desktop. First one that comes and
        # goes under the app.
        try:
            record("contrast-arrives-light", inactive=False,
                   steps=[("contrast-on", contrast_on), ("contrast-off", contrast_off)])
            # The same under the frame Windows draws, whose title bar stands on the material,
            # with the app as light as the system and then dark under it.
            save_settings(windowFrame="system")
            record("contrast-arrives-frame-light", inactive=False,
                   steps=[("contrast-on", contrast_on), ("contrast-off", contrast_off)])
            save_settings(theme="dark")
            record("contrast-arrives-frame-dark", inactive=False,
                   steps=[("contrast-on", contrast_on), ("contrast-off", contrast_off)])
        finally:
            set_high_contrast(False)
            time.sleep(8.0)
            save_settings(theme="light", windowFrame="integrated")
        try:
            facts["contrast_set"] = set_high_contrast(True)
            time.sleep(12.0)
            facts["contrast"] = system_facts()
            # A window made in a contrast theme, and the same window once the theme is gone.
            record("contrast-light", steps=[("contrast-left", contrast_off)])
            set_high_contrast(True)
            time.sleep(12.0)
            # The same under the frame Windows draws.
            save_settings(windowFrame="system")
            record("contrast-frame-light", inactive=False, steps=[("contrast-left", contrast_off)])
            set_high_contrast(True)
            time.sleep(12.0)
            save_settings(theme="dark", windowFrame="integrated")
            record("contrast-dark", inactive=False)
        finally:
            facts["contrast_unset"] = set_high_contrast(False)
            time.sleep(8.0)
    finally:
        (out / "results.json").write_text(
            json.dumps({"facts": facts, "runs": records}, indent=1), encoding="utf-8")


if __name__ == "__main__":
    main()
