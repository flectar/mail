#!/usr/bin/env python3
"""Photograph the materials Windows draws behind a window, for the README's pictures of the
Windows-style look.

    python scripts/photograph-window-material.py OUT_DIR [--size 1320x800] [--at X,Y]

Windows 11 draws Mica behind a window that asks for it, and Mica Alt behind one with tabs in
its title bar: the desktop's picture under a wide blur and a tint, light or dark as the window
is. The app's screenshots are rendered offscreen, with nothing behind them, so this opens an
empty window on each material in both modes and saves what the screen shows of it as
mica-light.png, mica-dark.png, mica-alt-light.png and mica-alt-dark.png in OUT_DIR.
src/screenshot_looks.rs lays the app's frame over them.

The window's content is --size pixels, the size of the app's window in the screenshots, and
begins at --at on the screen, in the middle of it if not given.

The desktop shows a picture of this script's own meanwhile, soft fields of color, so that the
photographs show nobody's artwork and are the same on every screen of one size. The picture
that was there is back when the script ends. A slideshow comes back as the picture it showed
last, and has to be chosen again in Settings.

Windows draws a material with the desktop's picture in it behind the active window only, on a
machine with a graphics card, with Transparency effects on and outside a contrast theme. It
shows one plain color otherwise. A photograph of one color fails the script, which then says
so. GitHub's machines have no graphics card: there DWM draws its effects once
HKLM\\SOFTWARE\\Microsoft\\Windows\\Dwm has ForceEffectMode set to 2 and dwm.exe has started
again.
"""
import argparse
import ctypes
import math
import struct
import sys
import tempfile
import time
import zlib
from ctypes import wintypes
from pathlib import Path

if sys.platform != "win32":
    sys.exit("Windows draws these materials, so the photographs are taken on Windows 11")

user32 = ctypes.WinDLL("user32", use_last_error=True)
gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
dwmapi = ctypes.WinDLL("dwmapi")

LRESULT = ctypes.c_ssize_t
WNDPROC = ctypes.WINFUNCTYPE(LRESULT, wintypes.HWND, wintypes.UINT, wintypes.WPARAM,
                             wintypes.LPARAM)


class WNDCLASSW(ctypes.Structure):
    _fields_ = [("style", wintypes.UINT), ("lpfnWndProc", WNDPROC),
                ("cbClsExtra", ctypes.c_int), ("cbWndExtra", ctypes.c_int),
                ("hInstance", wintypes.HINSTANCE), ("hIcon", wintypes.HANDLE),
                ("hCursor", wintypes.HANDLE), ("hbrBackground", wintypes.HANDLE),
                ("lpszMenuName", wintypes.LPCWSTR), ("lpszClassName", wintypes.LPCWSTR)]


class MARGINS(ctypes.Structure):
    _fields_ = [("cxLeftWidth", ctypes.c_int), ("cxRightWidth", ctypes.c_int),
                ("cyTopHeight", ctypes.c_int), ("cyBottomHeight", ctypes.c_int)]


class BITMAPINFOHEADER(ctypes.Structure):
    _fields_ = [("biSize", wintypes.DWORD), ("biWidth", wintypes.LONG),
                ("biHeight", wintypes.LONG), ("biPlanes", wintypes.WORD),
                ("biBitCount", wintypes.WORD), ("biCompression", wintypes.DWORD),
                ("biSizeImage", wintypes.DWORD), ("biXPelsPerMeter", wintypes.LONG),
                ("biYPelsPerMeter", wintypes.LONG), ("biClrUsed", wintypes.DWORD),
                ("biClrImportant", wintypes.DWORD)]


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


def declare(function, result, *arguments):
    function.restype = result
    function.argtypes = list(arguments)


declare(user32.SetProcessDpiAwarenessContext, wintypes.BOOL, wintypes.HANDLE)
declare(user32.DefWindowProcW, LRESULT, wintypes.HWND, wintypes.UINT, wintypes.WPARAM,
        wintypes.LPARAM)
declare(user32.RegisterClassW, wintypes.ATOM, ctypes.POINTER(WNDCLASSW))
declare(user32.CreateWindowExW, wintypes.HWND, wintypes.DWORD, wintypes.LPCWSTR,
        wintypes.LPCWSTR, wintypes.DWORD, ctypes.c_int, ctypes.c_int, ctypes.c_int,
        ctypes.c_int, wintypes.HWND, wintypes.HANDLE, wintypes.HINSTANCE, ctypes.c_void_p)
declare(user32.DestroyWindow, wintypes.BOOL, wintypes.HWND)
declare(user32.AdjustWindowRectEx, wintypes.BOOL, ctypes.POINTER(wintypes.RECT),
        wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
declare(user32.SetWindowPos, wintypes.BOOL, wintypes.HWND, wintypes.HWND, ctypes.c_int,
        ctypes.c_int, ctypes.c_int, ctypes.c_int, wintypes.UINT)
declare(user32.ShowWindow, wintypes.BOOL, wintypes.HWND, ctypes.c_int)
declare(user32.SetForegroundWindow, wintypes.BOOL, wintypes.HWND)
declare(user32.GetForegroundWindow, wintypes.HWND)
declare(user32.GetClientRect, wintypes.BOOL, wintypes.HWND, ctypes.POINTER(wintypes.RECT))
declare(user32.ClientToScreen, wintypes.BOOL, wintypes.HWND, ctypes.POINTER(wintypes.POINT))
declare(user32.PeekMessageW, wintypes.BOOL, ctypes.POINTER(wintypes.MSG), wintypes.HWND,
        wintypes.UINT, wintypes.UINT, wintypes.UINT)
declare(user32.TranslateMessage, wintypes.BOOL, ctypes.POINTER(wintypes.MSG))
declare(user32.DispatchMessageW, LRESULT, ctypes.POINTER(wintypes.MSG))
declare(user32.GetSystemMetrics, ctypes.c_int, ctypes.c_int)
declare(user32.SetCursorPos, wintypes.BOOL, ctypes.c_int, ctypes.c_int)
declare(user32.mouse_event, None, wintypes.DWORD, wintypes.DWORD, wintypes.DWORD,
        wintypes.DWORD, ctypes.c_void_p)
declare(user32.SystemParametersInfoW, wintypes.BOOL, wintypes.UINT, wintypes.UINT,
        ctypes.c_void_p, wintypes.UINT)
declare(user32.EnumDisplaySettingsW, wintypes.BOOL, wintypes.LPCWSTR, wintypes.DWORD,
        ctypes.POINTER(DEVMODEW))
declare(user32.ChangeDisplaySettingsExW, wintypes.LONG, wintypes.LPCWSTR,
        ctypes.POINTER(DEVMODEW), wintypes.HWND, wintypes.DWORD, ctypes.c_void_p)
declare(user32.GetDC, wintypes.HDC, wintypes.HWND)
declare(user32.ReleaseDC, ctypes.c_int, wintypes.HWND, wintypes.HDC)
declare(gdi32.GetStockObject, wintypes.HANDLE, ctypes.c_int)
declare(gdi32.CreateCompatibleDC, wintypes.HDC, wintypes.HDC)
declare(gdi32.CreateDIBSection, wintypes.HANDLE, wintypes.HDC,
        ctypes.POINTER(BITMAPINFOHEADER), wintypes.UINT, ctypes.POINTER(ctypes.c_void_p),
        wintypes.HANDLE, wintypes.DWORD)
declare(gdi32.SelectObject, wintypes.HANDLE, wintypes.HDC, wintypes.HANDLE)
declare(gdi32.BitBlt, wintypes.BOOL, wintypes.HDC, ctypes.c_int, ctypes.c_int, ctypes.c_int,
        ctypes.c_int, wintypes.HDC, ctypes.c_int, ctypes.c_int, wintypes.DWORD)
declare(gdi32.DeleteObject, wintypes.BOOL, wintypes.HANDLE)
declare(gdi32.DeleteDC, wintypes.BOOL, wintypes.HDC)
declare(gdi32.GdiFlush, wintypes.BOOL)
declare(kernel32.GetModuleHandleW, wintypes.HMODULE, wintypes.LPCWSTR)
declare(dwmapi.DwmSetWindowAttribute, ctypes.c_long, wintypes.HWND, wintypes.DWORD,
        ctypes.c_void_p, wintypes.DWORD)
declare(dwmapi.DwmExtendFrameIntoClientArea, ctypes.c_long, wintypes.HWND,
        ctypes.POINTER(MARGINS))
declare(dwmapi.DwmFlush, ctypes.c_long)

# The window is asked in pixels of the screen, whatever the display's scale.
user32.SetProcessDpiAwarenessContext(wintypes.HANDLE(-4))

WS_OVERLAPPEDWINDOW = 0x00CF0000
WS_EX_TOPMOST = 0x00000008
# DWM_SYSTEMBACKDROP_TYPE: the base of a window, and of one with tabs in its title bar.
MATERIALS = (("mica", 2), ("mica-alt", 4))
# The room a window's title bar and the taskbar take above and below its content.
ROOM_ABOVE, ROOM_BELOW, ROOM_BESIDE = 60, 80, 20


@WNDPROC
def window_procedure(hwnd, message, wparam, lparam):
    return user32.DefWindowProcW(hwnd, message, wparam, lparam)


def screen_size():
    return user32.GetSystemMetrics(0), user32.GetSystemMetrics(1)


def fit_screen(width, height):
    """Have the screen hold a window with `width` by `height` pixels of content. GitHub's
    machines start with a screen smaller than that, and take 1920 by 1080, the commonest
    size, if they have it. True if the screen was changed."""
    needed = (width + 2 * ROOM_BESIDE, height + ROOM_ABOVE + ROOM_BELOW)
    if all(have >= need for have, need in zip(screen_size(), needed)):
        return False
    mode = DEVMODEW(dmSize=ctypes.sizeof(DEVMODEW))
    modes = set()
    index = 0
    while user32.EnumDisplaySettingsW(None, index, ctypes.byref(mode)):
        modes.add((mode.dmPelsWidth, mode.dmPelsHeight))
        index += 1
    fitting = sorted(mode for mode in modes if all(m >= n for m, n in zip(mode, needed)))
    if not fitting:
        sys.exit(f"the screen has no mode that holds a {width}x{height} window")
    chosen = (1920, 1080) if (1920, 1080) in fitting else fitting[0]
    # ENUM_CURRENT_SETTINGS
    user32.EnumDisplaySettingsW(None, 0xFFFFFFFF, ctypes.byref(mode))
    mode.dmPelsWidth, mode.dmPelsHeight = chosen
    mode.dmFields = 0x00080000 | 0x00100000  # DM_PELSWIDTH | DM_PELSHEIGHT
    # Not written to the registry, so the screen's own mode is one call away.
    if user32.ChangeDisplaySettingsExW(None, ctypes.byref(mode), None, 0, None) != 0:
        sys.exit(f"the screen refused the mode {chosen[0]}x{chosen[1]}")
    time.sleep(4)
    return True


def desktop_picture(width, height):
    """Soft fields of color over a dark blue, as a desktop picture has them: rows of red,
    green and blue from the top."""
    fields = ((0.18, 0.30, 0.42, (0, 120, 212)), (0.78, 0.22, 0.38, (136, 23, 152)),
              (0.58, 0.88, 0.46, (255, 140, 0)), (0.08, 0.92, 0.34, (0, 178, 148)))
    # A field's weight at a pixel is the product of one for its column and one for its row.
    columns = [[math.exp(-2.5 * ((x - center_x * width) / (radius * width)) ** 2)
                for x in range(width)] for center_x, _, radius, _ in fields]
    rows = bytearray()
    for y in range(height):
        lines = [math.exp(-2.5 * ((y - center_y * height) / (radius * width)) ** 2)
                 for _, center_y, radius, _ in fields]
        red, green, blue = [16.0] * width, [30.0] * width, [74.0] * width
        for column, line, (_, _, _, color) in zip(columns, lines, fields):
            weights = [weight * line for weight in column]
            red = [r + (color[0] - r) * w for r, w in zip(red, weights)]
            green = [g + (color[1] - g) * w for g, w in zip(green, weights)]
            blue = [b + (color[2] - b) * w for b, w in zip(blue, weights)]
        row = bytearray(width * 3)
        row[0::3] = bytes(int(value) for value in red)
        row[1::3] = bytes(int(value) for value in green)
        row[2::3] = bytes(int(value) for value in blue)
        rows += row
    return rows


def write_bmp(path, width, height, rgb):
    padding = (4 - width * 3 % 4) % 4
    lines = []
    # A bitmap's rows run from the bottom, each blue, green, red.
    for y in range(height - 1, -1, -1):
        row = rgb[y * width * 3:(y + 1) * width * 3]
        line = bytearray(width * 3)
        line[0::3], line[1::3], line[2::3] = row[2::3], row[1::3], row[0::3]
        lines.append(bytes(line) + b"\0" * padding)
    pixels = b"".join(lines)
    header = struct.pack("<2sIHHI", b"BM", 54 + len(pixels), 0, 0, 54)
    header += struct.pack("<IiiHHIIiiII", 40, width, height, 1, 24, 0, len(pixels), 2835, 2835,
                          0, 0)
    path.write_bytes(header + pixels)


def write_png(path, width, height, rgb):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(
            ">I", zlib.crc32(kind + data))

    lines = b"".join(b"\0" + rgb[y * width * 3:(y + 1) * width * 3] for y in range(height))
    path.write_bytes(b"\x89PNG\r\n\x1a\n"
                     + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
                     + chunk(b"IDAT", zlib.compress(lines, 9)) + chunk(b"IEND", b""))


def desktop_wallpaper():
    path = ctypes.create_unicode_buffer(520)
    # SPI_GETDESKWALLPAPER
    user32.SystemParametersInfoW(0x0073, len(path), path, 0)
    return path.value


def set_desktop_wallpaper(path):
    # SPI_SETDESKWALLPAPER, written to the profile and announced, as Settings does.
    if not user32.SystemParametersInfoW(0x0014, 0, ctypes.c_wchar_p(str(path)), 3):
        sys.exit("Windows refused the desktop's picture")
    time.sleep(3)


def settle(seconds):
    """Hand the window its messages for a while."""
    message = wintypes.MSG()
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        # PM_REMOVE
        while user32.PeekMessageW(ctypes.byref(message), None, 0, 0, 1):
            user32.TranslateMessage(ctypes.byref(message))
            user32.DispatchMessageW(ctypes.byref(message))
        time.sleep(0.02)


def content_on_screen(hwnd):
    """Where the window's content is on the screen, and its size."""
    rect = wintypes.RECT()
    user32.GetClientRect(hwnd, ctypes.byref(rect))
    origin = wintypes.POINT(0, 0)
    user32.ClientToScreen(hwnd, ctypes.byref(origin))
    return origin.x, origin.y, rect.right, rect.bottom


def open_window(x, y, width, height):
    """An empty window whose content is `width` by `height` pixels at `x`, `y` on the screen,
    clear all over, so that what Windows draws behind it shows."""
    instance = kernel32.GetModuleHandleW(None)
    window_class = WNDCLASSW(lpfnWndProc=window_procedure, hInstance=instance,
                             # BLACK_BRUSH. Black is clear where the frame reaches.
                             hbrBackground=gdi32.GetStockObject(4),
                             lpszClassName="FlectarMailWindowMaterial")
    if not user32.RegisterClassW(ctypes.byref(window_class)):
        raise ctypes.WinError(ctypes.get_last_error())
    outer = wintypes.RECT(x, y, x + width, y + height)
    user32.AdjustWindowRectEx(ctypes.byref(outer), WS_OVERLAPPEDWINDOW, False, WS_EX_TOPMOST)
    hwnd = user32.CreateWindowExW(WS_EX_TOPMOST, window_class.lpszClassName, "Window material",
                                  WS_OVERLAPPEDWINDOW, outer.left, outer.top,
                                  outer.right - outer.left, outer.bottom - outer.top, None,
                                  None, instance, None)
    if not hwnd:
        raise ctypes.WinError(ctypes.get_last_error())
    # A display with a scale of its own gives the window a frame of another size than the one
    # reckoned with above, so the window is moved by what its content is off.
    at_x, at_y, got_width, got_height = content_on_screen(hwnd)
    if (at_x, at_y, got_width, got_height) != (x, y, width, height):
        # SWP_NOZORDER | SWP_NOACTIVATE
        user32.SetWindowPos(hwnd, None, outer.left + x - at_x, outer.top + y - at_y,
                            outer.right - outer.left + width - got_width,
                            outer.bottom - outer.top + height - got_height, 0x0004 | 0x0010)
    # The whole window is frame, the sheet of glass DWM draws its materials on.
    margins = MARGINS(-1, -1, -1, -1)
    dwmapi.DwmExtendFrameIntoClientArea(hwnd, ctypes.byref(margins))
    # DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND. Windows 11 rounds a window's corners
    # and the desktop shows around them, which a photograph of the material mustn't hold.
    set_attribute(hwnd, 33, 1)
    # SW_SHOWNORMAL
    user32.ShowWindow(hwnd, 1)
    user32.SetForegroundWindow(hwnd)
    settle(1.0)
    if user32.GetForegroundWindow() != hwnd:
        # Windows keeps a program that isn't in front from coming to the front by itself. A
        # click on the window brings it there.
        user32.SetCursorPos(x + width // 2, y + height // 2)
        time.sleep(0.15)
        user32.mouse_event(0x0002, 0, 0, 0, None)  # MOUSEEVENTF_LEFTDOWN
        time.sleep(0.05)
        user32.mouse_event(0x0004, 0, 0, 0, None)  # MOUSEEVENTF_LEFTUP
        settle(0.5)
    # The pointer stays out of the photographs.
    user32.SetCursorPos(screen_size()[0] - 6, screen_size()[1] // 2)
    if user32.GetForegroundWindow() != hwnd:
        sys.exit("the window didn't become the active one, and only that one shows a material")
    return hwnd


def set_attribute(hwnd, attribute, value):
    value = ctypes.c_int(value)
    result = dwmapi.DwmSetWindowAttribute(hwnd, attribute, ctypes.byref(value),
                                          ctypes.sizeof(value))
    if result < 0:
        sys.exit(f"Windows refused the window attribute {attribute} (0x{result & 0xFFFFFFFF:08X}):"
                 " it draws these materials from Windows 11's 2022 update on")


def photograph(hwnd):
    """What the screen shows of the window's content: its width, height and rows of red, green
    and blue from the top."""
    x, y, width, height = content_on_screen(hwnd)
    screen = user32.GetDC(None)
    memory = gdi32.CreateCompatibleDC(screen)
    # A negative height makes the rows run from the top.
    header = BITMAPINFOHEADER(biSize=ctypes.sizeof(BITMAPINFOHEADER), biWidth=width,
                              biHeight=-height, biPlanes=1, biBitCount=32)
    bits = ctypes.c_void_p()
    bitmap = gdi32.CreateDIBSection(screen, ctypes.byref(header), 0, ctypes.byref(bits), None, 0)
    previous = gdi32.SelectObject(memory, bitmap)
    # SRCCOPY | CAPTUREBLT
    copied = gdi32.BitBlt(memory, 0, 0, width, height, screen, x, y, 0x00CC0020 | 0x40000000)
    gdi32.GdiFlush()
    pixels = ctypes.string_at(bits, width * height * 4) if copied else b""
    gdi32.SelectObject(memory, previous)
    gdi32.DeleteObject(bitmap)
    gdi32.DeleteDC(memory)
    user32.ReleaseDC(None, screen)
    if not copied:
        sys.exit("the screen couldn't be read")
    rgb = bytearray(width * height * 3)
    # The screen's pixels are blue, green, red and one unused byte.
    rgb[0::3], rgb[1::3], rgb[2::3] = pixels[2::4], pixels[1::4], pixels[0::4]
    return width, height, rgb


def flat(rgb):
    """Whether a photograph is one color, give or take a level."""
    return all(max(rgb[channel::3 * 97]) - min(rgb[channel::3 * 97]) <= 2 for channel in range(3))


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("out", type=Path)
    parser.add_argument("--size", default="1320x800")
    parser.add_argument("--at")
    arguments = parser.parse_args()
    width, height = (int(part) for part in arguments.size.split("x"))
    arguments.out.mkdir(parents=True, exist_ok=True)

    screen_changed = fit_screen(width, height)
    screen_width, screen_height = screen_size()
    if arguments.at:
        x, y = (int(part) for part in arguments.at.split(","))
    else:
        x = (screen_width - width) // 2
        y = max(ROOM_ABOVE, (screen_height - ROOM_BELOW - height) // 2)
    before = desktop_wallpaper()
    hwnd = None
    with tempfile.TemporaryDirectory() as directory:
        try:
            picture = Path(directory) / "desktop.bmp"
            write_bmp(picture, screen_width, screen_height,
                      desktop_picture(screen_width, screen_height))
            set_desktop_wallpaper(picture)
            hwnd = open_window(x, y, width, height)
            for material, backdrop in MATERIALS:
                for theme, dark in (("light", 0), ("dark", 1)):
                    # DWMWA_USE_IMMERSIVE_DARK_MODE, then DWMWA_SYSTEMBACKDROP_TYPE.
                    set_attribute(hwnd, 20, dark)
                    set_attribute(hwnd, 38, backdrop)
                    settle(1.5)
                    dwmapi.DwmFlush()
                    got_width, got_height, rgb = photograph(hwnd)
                    if (got_width, got_height) != (width, height):
                        sys.exit(f"the window is {got_width}x{got_height}, not {width}x{height}")
                    if flat(rgb):
                        sys.exit(f"Windows drew one plain color in the place of {material}"
                                 f" ({theme}): see this script's notes on when it draws"
                                 " a material")
                    write_png(arguments.out / f"{material}-{theme}.png", width, height, rgb)
                    print(f"{material}-{theme}.png")
        finally:
            if hwnd:
                user32.DestroyWindow(hwnd)
            set_desktop_wallpaper(before)
            if screen_changed:
                # The mode the registry holds, the screen's own.
                user32.ChangeDisplaySettingsExW(None, None, None, 0, None)


if __name__ == "__main__":
    main()
