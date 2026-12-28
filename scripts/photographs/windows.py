"""Windows 11 for photograph.py: a screen of high resolution, the desktop, and
the app's window on it.

GitHub's Windows machines have a small screen and no graphics card. The screen
comes from a display driver without hardware (DRIVER), and Windows draws Mica
there once the undocumented `ForceEffectMode` is 2 and its compositor has started
again. Mica has the desktop's picture in it behind the active window only, so a
window that isn't the active one is never photographed.
"""
import ctypes
import hashlib
import io
import json
import os
import subprocess
import sys
import time
import urllib.request
import uuid
import winreg
import zipfile
from ctypes import wintypes as w
from pathlib import Path

from PIL import Image, ImageChops

import clearness

PICTURES = {"windows": ["looks/windows"], "flectar": ["frameless/windows"]}
SEEN = (2640, 1600)
DATA = Path(os.environ["APPDATA"]) / "flectar-mail"
CACHE = Path(os.environ["LOCALAPPDATA"]) / "flectar-mail"

SCREEN, SCALE = (3840, 2400), 200
# How much is photographed around the window, in pixels.
AROUND = 8
# In points. Windows lays the window's border over the first row of them, so
# with 801 rows the 1320 x 800 of the other pictures are seen.
WINDOW = (1320, 801)
TASKBAR = 48

# Virtual Display Driver 26.12.3, by the project of that name, under the MIT
# license. SignPath Foundation signed it. Only the photographs' machine gets it,
# and nothing of it is part of the app.
# https://github.com/VirtualDrivers/Virtual-Display-Driver
DRIVER = ("https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/26.12.3/"
          "VirtualDisplayDriver-ARM64.Driver.Only.zip")
DRIVER_SHA256 = "7cab01391c58219fd37d04d01114a1f9b55241c321b3b0b074ffbaa3868c2274"

THEMES = {"light": "aero.theme", "dark": "dark.theme"}
PERSONALIZE = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"
# The Windows-style look. Without it the app starts in its own look instead.
LIBRARY = "flectar-mail-look.dll"

user32 = ctypes.WinDLL("user32", use_last_error=True)
gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)
setupapi = ctypes.WinDLL("setupapi", use_last_error=True)
newdev = ctypes.WinDLL("newdev", use_last_error=True)
dwmapi = ctypes.WinDLL("dwmapi")
user32.SetProcessDpiAwarenessContext.argtypes = [w.HANDLE]
user32.SetProcessDpiAwarenessContext(w.HANDLE(-4))
for function in (user32.GetDC, gdi32.CreateCompatibleDC, gdi32.CreateDIBSection, gdi32.SelectObject, gdi32.GetStockObject):
    function.restype = w.HANDLE
setupapi.SetupDiCreateDeviceInfoList.restype = w.HANDLE
user32.GetForegroundWindow.restype = user32.CreateWindowExW.restype = w.HWND
SCALES = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500]


class GUID(ctypes.Structure):
    _fields_ = [("bytes", ctypes.c_ubyte * 16)]


class DEVINFO(ctypes.Structure):
    _fields_ = [("size", w.DWORD), ("guid", GUID), ("inst", w.DWORD), ("reserved", ctypes.c_size_t)]


class CREDENTIAL(ctypes.Structure):
    _fields_ = [("Flags", w.DWORD), ("Type", w.DWORD), ("TargetName", w.LPWSTR), ("Comment", w.LPWSTR),
                ("LastWritten", w.FILETIME), ("BlobSize", w.DWORD), ("Blob", ctypes.c_char_p),
                ("Persist", w.DWORD), ("AttributeCount", w.DWORD), ("Attributes", ctypes.c_void_p),
                ("TargetAlias", w.LPWSTR), ("UserName", w.LPWSTR)]


class DISPLAY_DEVICE(ctypes.Structure):
    _fields_ = [("cb", w.DWORD), ("name", w.WCHAR * 32), ("string", w.WCHAR * 128), ("flags", w.DWORD),
                ("id", w.WCHAR * 128), ("key", w.WCHAR * 128)]


class DEVMODE(ctypes.Structure):
    _fields_ = [("name", w.WCHAR * 32), ("spec", w.WORD), ("driver", w.WORD), ("size", w.WORD), ("extra", w.WORD),
                ("fields", w.DWORD), ("x", w.LONG), ("y", w.LONG), ("orientation", w.DWORD), ("fixed", w.DWORD),
                ("color", w.SHORT * 5), ("form", w.WCHAR * 32), ("logpixels", w.WORD), ("bits", w.DWORD),
                ("width", w.DWORD), ("height", w.DWORD), ("flags", w.DWORD), ("frequency", w.DWORD),
                ("rest", w.DWORD * 8)]


class WNDCLASS(ctypes.Structure):
    _fields_ = [("style", w.UINT), ("proc", ctypes.c_void_p), ("extra", ctypes.c_int), ("more", ctypes.c_int),
                ("instance", w.HANDLE), ("icon", w.HANDLE), ("cursor", w.HANDLE), ("background", w.HANDLE),
                ("menu", w.LPCWSTR), ("name", w.LPCWSTR)]


def check(ok, what):
    if not ok:
        sys.exit(f"{what}: {ctypes.WinError(ctypes.get_last_error() or ctypes.GetLastError())}")


def add_display(inf, hardware):
    """A device for a driver that has no hardware, then the driver for it."""
    kind = GUID((ctypes.c_ubyte * 16)(*uuid.UUID("4d36e968-e325-11ce-bfc1-08002be10318").bytes_le))
    devices = w.HANDLE(setupapi.SetupDiCreateDeviceInfoList(ctypes.byref(kind), None))
    one = DEVINFO(size=ctypes.sizeof(DEVINFO))
    check(setupapi.SetupDiCreateDeviceInfoW(devices, "Display", ctypes.byref(kind), None, None, 1, ctypes.byref(one)), "a device")
    names = ctypes.create_unicode_buffer(hardware + "\0")
    check(setupapi.SetupDiSetDeviceRegistryPropertyW(devices, ctypes.byref(one), 1, names, ctypes.sizeof(names)), "its name")
    # DIF_REGISTERDEVICE
    check(setupapi.SetupDiCallClassInstaller(0x19, devices, ctypes.byref(one)), "its registration")
    again = w.BOOL()
    check(newdev.UpdateDriverForPlugAndPlayDevicesW(None, hardware, str(inf), 1, ctypes.byref(again)), "its driver")


def displays():
    found, number = [], 0
    one = DISPLAY_DEVICE(cb=ctypes.sizeof(DISPLAY_DEVICE))
    while user32.EnumDisplayDevicesW(None, number, ctypes.byref(one), 0):
        found.append((one.name, one.flags))
        number += 1
    return found


def only_display(display, width, height):
    """This one is the desktop, and the others are switched off."""
    mode = DEVMODE(size=ctypes.sizeof(DEVMODE), fields=0x180020, width=width, height=height)
    # CDS_UPDATEREGISTRY | CDS_NORESET, and CDS_SET_PRIMARY.
    user32.ChangeDisplaySettingsExW(display, ctypes.byref(mode), None, 0x10000011, None)
    for name, flags in displays():
        if name != display and flags & 1:
            off = DEVMODE(size=ctypes.sizeof(DEVMODE), fields=0x180020)
            user32.ChangeDisplaySettingsExW(name, ctypes.byref(off), None, 0x10000001, None)
    user32.ChangeDisplaySettingsExW(None, None, None, 0, None)
    time.sleep(4)


def scale(percent):
    """Set the only display's scale, as Settings does, and return the one it has
    then. The two requests, -3 and -4, aren't documented. They count in steps from
    the scale Windows suggests."""
    paths, infos = w.UINT(), w.UINT()
    user32.GetDisplayConfigBufferSizes(2, ctypes.byref(paths), ctypes.byref(infos))
    path, info = (ctypes.c_ubyte * (72 * paths.value))(), (ctypes.c_ubyte * (64 * infos.value))()
    check(user32.QueryDisplayConfig(2, ctypes.byref(paths), path, ctypes.byref(infos), info, None) == 0, "the display's path")
    source = bytes(path[:12])

    def ask(kind, *numbers):
        numbers = (ctypes.c_int * len(numbers))(*numbers)
        packet = kind.to_bytes(4, "little", signed=True) + (20 + ctypes.sizeof(numbers)).to_bytes(4, "little") + source + bytes(numbers)
        packet = (ctypes.c_ubyte * len(packet))(*packet)
        call = user32.DisplayConfigGetDeviceInfo if kind == -3 else user32.DisplayConfigSetDeviceInfo
        result = call(packet)
        check(result == 0, f"the display's scale ({result})")
        return [int.from_bytes(bytes(packet[at:at + 4]), "little", signed=True) for at in range(20, len(packet), 4)]
    low, now, _ = ask(-3, 0, 0, 0)
    ask(-4, SCALES.index(percent) + low)
    time.sleep(3)
    low, now, _ = ask(-3, 0, 0, 0)
    return SCALES[now - low]


def size():
    return user32.GetSystemMetrics(0), user32.GetSystemMetrics(1)


def windows():
    """Every window that shows: its handle, program and class."""
    found = []

    @ctypes.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    def each(hwnd, _):
        hidden = w.DWORD()
        dwmapi.DwmGetWindowAttribute(w.HWND(hwnd), 14, ctypes.byref(hidden), 4)  # DWMWA_CLOAKED
        if user32.IsWindowVisible(w.HWND(hwnd)) and not hidden.value:
            pid, kind = w.DWORD(), ctypes.create_unicode_buffer(200)
            user32.GetWindowThreadProcessId(w.HWND(hwnd), ctypes.byref(pid))
            user32.GetClassNameW(w.HWND(hwnd), kind, 200)
            found.append((hwnd, pid.value, kind.value))
        return True
    user32.EnumWindows(each, 0)
    return found


def frame(hwnd):
    """What of the window is seen, without the room Windows keeps around it."""
    rect = w.RECT()
    # DWMWA_EXTENDED_FRAME_BOUNDS
    dwmapi.DwmGetWindowAttribute(w.HWND(hwnd), 9, ctypes.byref(rect), ctypes.sizeof(rect))
    return rect.left, rect.top, rect.right, rect.bottom


class State:
    """What this module keeps from one call to the next."""
    app = running = look = hwnd = None
    # The right time and the monotonic clock's, from before the clock was set.
    moved = None


def shell(command):
    result = subprocess.run(["powershell", "-NoProfile", "-Command", command], capture_output=True, text=True, timeout=120)
    if result.returncode:
        sys.exit(f"{command}: {result.stdout[-400:]}{result.stderr[-800:]}")
    return result.stdout.strip()


def end(*programs):
    for name in programs:
        subprocess.run(["taskkill", "/F", "/T", "/IM", name], capture_output=True)


def dword(root, path, name, value):
    with winreg.CreateKey(root, path) as key:
        winreg.SetValueEx(key, name, 0, winreg.REG_DWORD, value)


def prepare(app):
    State.app = app
    # Mica without a graphics card, and nothing of Windows' own welcome.
    dword(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\Dwm", "ForceEffectMode", 2)
    dword(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\Policies\Microsoft\Windows\OOBE", "DisablePrivacyExperience", 1)
    dword(winreg.HKEY_CURRENT_USER, PERSONALIZE, "EnableTransparency", 1)
    # GitHub's machine starts this now and then, and its console opens over the app.
    with winreg.CreateKeyEx(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\wsl.exe",
                            0, winreg.KEY_SET_VALUE) as key:
        winreg.SetValueEx(key, "Debugger", 0, winreg.REG_SZ, "systray.exe")
    end("dwm.exe")
    time.sleep(8)
    # The links to the programs of GitHub's machine, which a new PC doesn't have.
    for folder in (Path(os.environ["PUBLIC"]) / "Desktop", Path.home() / "Desktop"):
        for link in folder.glob("*.lnk"):
            if link.stem != "Microsoft Edge":
                link.unlink()
    large_screen()
    tidy()
    return shell("$v = Get-ItemProperty 'HKLM:\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion';"
                 " \"$((Get-CimInstance Win32_OperatingSystem).Caption) $($v.DisplayVersion) $($v.CurrentBuild).$($v.UBR)"
                 f" $env:PROCESSOR_ARCHITECTURE, Flectar Mail $((Get-Item '{app}').VersionInfo.ProductVersion)\"")


def large_screen():
    with urllib.request.urlopen(DRIVER, timeout=60) as answer:
        package = answer.read()
    if hashlib.sha256(package).hexdigest() != DRIVER_SHA256:
        sys.exit("the display driver isn't the one this script names")
    # The driver reads its settings from this folder.
    folder = Path(r"C:\VirtualDisplayDriver")
    zipfile.ZipFile(io.BytesIO(package)).extractall(folder)
    file = folder / "vdd_settings.xml"
    settings = file.read_text(encoding="utf-8")
    first, last = settings.index("<resolutions>"), settings.index("</resolutions>")
    mode = f"<resolution><width>{SCREEN[0]}</width><height>{SCREEN[1]}</height><refresh_rate>60</refresh_rate></resolution>"
    file.write_text(settings[:first] + "<resolutions>" + mode + settings[last:], encoding="utf-8")
    # Its publisher is trusted here, so that Windows asks nobody.
    shell(f"$s = Get-AuthenticodeSignature '{folder}\\MttVDD.cat'; if ($s.Status -ne 'Valid') {{ throw $s.Status }};"
          " $t = New-Object Security.Cryptography.X509Certificates.X509Store('TrustedPublisher', 'LocalMachine');"
          " $t.Open('ReadWrite'); $t.Add($s.SignerCertificate); $t.Close()")
    before = {name for name, _ in displays()}
    add_display(folder / "MttVDD.inf", r"Root\MttVDD")
    time.sleep(8)
    new = [name for name, _ in displays() if name not in before]
    if not new:
        sys.exit("the display driver brought no display")
    only_display(new[0], *SCREEN)
    if size() != SCREEN or scale(SCALE) != SCALE:
        sys.exit(f"the screen is {size()}, not {SCREEN} at {SCALE} %")


def window():
    (width, height), factor = SCREEN, SCALE // 100
    # In the middle of the room the taskbar leaves.
    place = [(width - WINDOW[0] * factor) // 2, (height - (TASKBAR + WINDOW[1]) * factor) // 2]
    return {"width": WINDOW[0], "height": WINDOW[1], "position": place}


def theme(name):
    """One of Windows' own themes, chosen as a double click on its file does."""
    os.startfile(Path(r"C:\Windows\Resources\Themes") / THEMES[name])
    time.sleep(8)
    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, PERSONALIZE) as key:
        now = [winreg.QueryValueEx(key, value)[0] for value in ("AppsUseLightTheme", "SystemUsesLightTheme")]
    if now != [name == "light"] * 2:
        sys.exit(f"Windows isn't {name}: {now}")
    end("SystemSettings.exe")
    path = ctypes.create_unicode_buffer(520)
    user32.SystemParametersInfoW(0x73, 520, path, 0)  # SPI_GETDESKWALLPAPER
    print("wallpaper:", path.value, flush=True)
    if not Path(path.value).is_file():
        sys.exit("the desktop shows no picture")


def clock(moment):
    if moment is None:
        if State.moved:
            right = State.moved[0] + time.monotonic() - State.moved[1]
            shell(f"Set-Date ([DateTimeOffset]::FromUnixTimeSeconds({round(right)}).LocalDateTime)")
        return
    if not State.moved:
        State.moved = time.time(), time.monotonic()
        shell("Stop-Service w32time, vmictimesync -Force -ErrorAction SilentlyContinue; exit 0")
    shell(f"Set-Date '{moment:%Y-%m-%dT%H:%M:%S}'")


def password(number, secret, kind):
    """Into the Credential Manager, under the service the app named at its first
    start."""
    service, account = json.loads((DATA / "keyring.json").read_text())["service"], f"{number}:{kind}"
    blob = secret.encode("utf-16-le")
    one = CREDENTIAL(Type=1, TargetName=f"{account}.{service}", BlobSize=len(blob), Blob=blob, Persist=2, UserName=account)
    check(advapi32.CredWriteW(ctypes.byref(one), 0), "the password")


def start(look):
    pointer()
    State.running = subprocess.Popen([State.app], cwd=State.app.parent, env={**os.environ, "FLECTAR_LOOK": look})
    State.look, State.hwnd = look, None


def stop():
    if State.running:
        end(State.app.name)
        State.running.wait(20)
        State.running = State.hwnd = None
        time.sleep(1)


def finish():
    """The machine is thrown away."""


def tidy():
    """What else is open goes out of sight: consoles, Windows' welcome."""
    end("WWAHost.exe", "wsl.exe", "WindowsTerminal.exe", "OpenConsole.exe")
    mine = State.running.pid if State.running else None
    for hwnd, pid, kind in windows():
        if pid != mine and kind not in ("Shell_TrayWnd", "Shell_SecondaryTrayWnd", "Progman", "WorkerW"):
            user32.ShowWindow(w.HWND(hwnd), 0)


def pointer():
    """On the desktop beside the window, where it points at nothing."""
    user32.SetCursorPos(SCREEN[0] - 14, SCREEN[1] // 2)


def focus():
    tidy()
    mine = [hwnd for hwnd, pid, _ in windows() if pid == State.running.pid]
    if not mine:
        return False
    users = subprocess.run(["tasklist", "/M", LIBRARY, "/FO", "CSV", "/NH"], capture_output=True, text=True).stdout
    if (f'"{State.running.pid}"' in users) != (State.look == "windows"):
        sys.exit(f"the app isn't in the look {State.look}: {users}")
    State.hwnd = max(mine, key=lambda hwnd: frame(hwnd)[2] - frame(hwnd)[0])
    if not active():
        user32.SetForegroundWindow(w.HWND(State.hwnd))
        time.sleep(0.6)
    if not active():
        # Windows keeps a program from coming to the front by itself. A click on
        # the title bar, where it is empty, brings it there.
        _, top, right, _ = place()
        user32.SetCursorPos(right - 460, top + 28)
        time.sleep(0.2)
        for button in (2, 4):  # MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP
            user32.mouse_event(button, 0, 0, 0, None)
            time.sleep(0.05)
        time.sleep(0.6)
    pointer()
    return active()


def active():
    return user32.GetForegroundWindow() == State.hwnd


def screen():
    """The screen, as Windows copies it. A copy holds no pointer."""
    width, height = size()
    source = w.HANDLE(user32.GetDC(None))
    memory = w.HANDLE(gdi32.CreateCompatibleDC(source))
    # A BITMAPINFOHEADER. The negative height has the rows run from the top.
    header = (ctypes.c_int * 10)(40, width, -height, 1 | 32 << 16)
    bits = ctypes.c_void_p()
    bitmap = w.HANDLE(gdi32.CreateDIBSection(source, header, 0, ctypes.byref(bits), None, 0))
    gdi32.SelectObject(memory, bitmap)
    # SRCCOPY | CAPTUREBLT
    check(gdi32.BitBlt(memory, 0, 0, width, height, source, 0, 0, 0x40CC0020), "the photograph")
    gdi32.GdiFlush()
    pixels = ctypes.string_at(bits, width * height * 4)
    gdi32.DeleteDC(memory)
    gdi32.DeleteObject(bitmap)
    user32.ReleaseDC(None, source)
    return Image.frombuffer("RGB", (width, height), pixels, "raw", "BGRX", 0, 1).copy()


def place():
    """The window inside the thin border Windows draws around it."""
    left, top, right, bottom = frame(State.hwnd)
    border = w.UINT()
    # DWMWA_VISIBLE_FRAME_BORDER_THICKNESS
    dwmapi.DwmGetWindowAttribute(w.HWND(State.hwnd), 37, ctypes.byref(border), 4)
    thick = border.value
    return left + thick, top + thick, right - thick, bottom - thick


def cut(whole, place):
    """On a plain black and on a plain white window right behind the app's. The
    wallpaper stays as it is, since Mica has its colors. Windows leaves the shadow out for
    as long, and draws the border in the ground's color. So only the window inside of
    its border counts, with the corners people see."""
    shadow(False)
    try:
        return on_black_and_white(place)
    finally:
        border(0xFFFFFFFF)  # DWMWA_COLOR_DEFAULT
        shadow(True)


def shadow(on):
    """Windows's own setting for the shadows of all windows."""
    check(user32.SystemParametersInfoW(0x1025, 0, ctypes.c_void_p(int(on)), 2), "the shadow")  # SPI_SETDROPSHADOW, SPIF_SENDCHANGE


def border(color):
    value = w.DWORD(color)
    if dwmapi.DwmSetWindowAttribute(w.HWND(State.hwnd), 34, ctypes.byref(value), 4):  # DWMWA_BORDER_COLOR
        raise SystemExit("Windows doesn't take the color of the window's border")


def on_black_and_white(place):
    area = place[0] - AROUND, place[1] - AROUND, place[2] + AROUND, place[3] + AROUND
    taken = []
    for name, brush, color in (("black", 4, 0), ("white", 0, 0xFFFFFF)):  # BLACK_BRUSH, WHITE_BRUSH
        border(color)
        user32.RegisterClassW(ctypes.byref(WNDCLASS(proc=ctypes.cast(user32.DefWindowProcW, ctypes.c_void_p), name=name,
                                                    background=gdi32.GetStockObject(brush))))
        # WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, WS_POPUP
        ground = user32.CreateWindowExW(0x08000080, name, None, 0x80000000, area[0], area[1],
                                        area[2] - area[0], area[3] - area[1], None, None, None, None)
        check(ground, "the ground")
        # SWP_NOACTIVATE | SWP_SHOWWINDOW, right under the app's window.
        check(user32.SetWindowPos(w.HWND(ground), w.HWND(State.hwnd), *area[:2], area[2] - area[0], area[3] - area[1], 0x50), "its place")
        user32.UpdateWindow(w.HWND(ground))
        message = w.MSG()
        end = time.monotonic() + 1.5
        while time.monotonic() < end:
            while user32.PeekMessageW(ctypes.byref(message), None, 0, 0, 1):
                user32.DispatchMessageW(ctypes.byref(message))
            time.sleep(0.05)
        good = active()
        taken.append(screen().crop(area))
        good = good and active()
        user32.DestroyWindow(w.HWND(ground))
        if not good:
            return None, None
    window = clearness.between(*taken)
    print("clear and opaque:", window.getchannel("A").getextrema(), flush=True)
    middle = [one.crop((AROUND + 40, AROUND + 40, AROUND + SEEN[0] - 40, AROUND + SEEN[1] - 40)) for one in taken]
    if ImageChops.difference(*middle).getbbox():
        print("the window changed between its two photographs", flush=True)
        return None, None
    return window, (AROUND, AROUND)
