"""Where Windows draws a caption's buttons and where they answer, with the caption turned around by
DWMWA_NONCLIENT_RTL_LAYOUT, by WS_EX_LAYOUTRTL and by neither."""
import ctypes, time, sys
from ctypes import wintypes as w
from PIL import ImageGrab
user32, dwm, kernel32 = ctypes.WinDLL("user32"), ctypes.WinDLL("dwmapi"), ctypes.WinDLL("kernel32")
ctypes.WinDLL("user32").SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
PROC = ctypes.WINFUNCTYPE(w.LPARAM, w.HWND, w.UINT, w.WPARAM, w.LPARAM)
user32.DefWindowProcW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]; user32.DefWindowProcW.restype = w.LPARAM
user32.SendMessageW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]; user32.SendMessageW.restype = w.LPARAM
user32.CreateWindowExW.restype = w.HWND
user32.CreateWindowExW.argtypes = [w.DWORD, w.LPCWSTR, w.LPCWSTR, w.DWORD] + [ctypes.c_int] * 4 + [w.HWND, w.HMENU, w.HINSTANCE, w.LPVOID]
kernel32.GetModuleHandleW.restype = w.HMODULE
kernel32.GetModuleHandleW.argtypes = [w.LPCWSTR]
dwm.DwmSetWindowAttribute.argtypes = [w.HWND, w.DWORD, w.LPVOID, w.DWORD]
dwm.DwmGetWindowAttribute.argtypes = [w.HWND, w.DWORD, w.LPVOID, w.DWORD]
commands = []
def proc(hwnd, message, wparam, lparam):
    if message == 0x0112:  # WM_SYSCOMMAND
        commands.append(hex(wparam & 0xFFF0)); return 0
    if message == 0x000F:
        user32.ValidateRect(hwnd, None); return 0
    return user32.DefWindowProcW(hwnd, message, wparam, lparam)
keep = PROC(proc)
class WNDCLASS(ctypes.Structure):
    _fields_ = [("style", w.UINT), ("proc", PROC), ("a", ctypes.c_int), ("b", ctypes.c_int), ("inst", w.HINSTANCE), ("icon", w.HICON),
                ("cursor", w.HANDLE), ("brush", w.HBRUSH), ("menu", w.LPCWSTR), ("name", w.LPCWSTR)]
cls = WNDCLASS(proc=keep, inst=kernel32.GetModuleHandleW(None), brush=6, name="CaptionProbe")
assert user32.RegisterClassW(ctypes.byref(cls))
def pump(seconds):
    end, msg = time.time() + seconds, w.MSG()
    while time.time() < end:
        while user32.PeekMessageW(ctypes.byref(msg), None, 0, 0, 1):
            user32.TranslateMessage(ctypes.byref(msg)); user32.DispatchMessageW(ctypes.byref(msg))
        time.sleep(0.01)
CODES = {0: "nowhere", 1: "client", 2: "caption", 3: "sysmenu", 8: "min", 9: "max", 10: "left", 11: "right", 12: "top", 13: "topleft", 14: "topright", 20: "close"}
class TITLEBARINFOEX(ctypes.Structure):
    _fields_ = [("size", w.DWORD), ("bar", w.RECT), ("state", w.DWORD * 6), ("rects", w.RECT * 6)]
def runs(hwnd, r):
    out, last = [], None
    y = r.top + 16
    for x in range(r.left, r.right):
        hit = CODES.get(user32.SendMessageW(hwnd, 0x84, 0, (y << 16) | (x & 0xFFFF)), "?")
        if hit != last: out.append([hit, x - r.left, x - r.left]); last = hit
        out[-1][2] = x - r.left
    return " ".join(f"{h}:{a}-{b}" for h, a, b in out)
def box(r, o): return (r.left - o.left, r.top - o.top, r.right - o.left, r.bottom - o.top)
for name, ex, attribute, when in (("plain", 0, 0, ""), ("dwm attribute", 0, 1, "before"), ("dwm attribute later", 0, 1, "after"), ("extended style", 0x400000, 0, "")):
    hwnd = user32.CreateWindowExW(ex, "CaptionProbe", "Ada to Ben", 0x00CF0000, 200, 150, 640, 300, None, None, cls.inst, None)
    def turn(on=1):
        value = w.BOOL(on)
        return hex(dwm.DwmSetWindowAttribute(hwnd, 6, ctypes.byref(value), 4) & 0xFFFFFFFF)
    if when == "before": print("set:", turn())
    user32.ShowWindow(hwnd, 5); user32.SetForegroundWindow(hwnd); pump(1.0)
    if when == "after": print("set:", turn()); pump(0.6)
    r = w.RECT(); user32.GetWindowRect(hwnd, ctypes.byref(r))
    b = w.RECT(); dwm.DwmGetWindowAttribute(hwnd, 5, ctypes.byref(b), 16)
    info = TITLEBARINFOEX(size=ctypes.sizeof(TITLEBARINFOEX)); user32.SendMessageW(hwnd, 0x033F, 0, ctypes.addressof(info))
    print(f"== {name}\n   window {box(r, r)}\n   buttons as DWM tells {(b.left, b.top, b.right, b.bottom)}")
    print("   title bar info min", box(info.rects[2], r), "max", box(info.rects[3], r), "close", box(info.rects[5], r))
    print("   hits", runs(hwnd, r))
    ImageGrab.grab((r.left - 10, r.top - 10, r.right + 10, r.top + 90)).save(f"{name.replace(' ', '-')}.png")
    # A real click on each end of the caption.
    for side, x in (("left end", r.left + 30), ("right end", r.right - 30)):
        commands.clear()
        user32.SetCursorPos(x, r.top + 16); pump(0.25)
        ImageGrab.grab((r.left - 10, r.top - 10, r.right + 10, r.top + 90)).save(f"{name.replace(' ', '-')}-{side.split()[0]}.png")
        user32.mouse_event(2, 0, 0, 0, 0); user32.mouse_event(4, 0, 0, 0, 0); pump(0.4)
        print(f"   a click at the {side}: {commands}")
    user32.DestroyWindow(hwnd); pump(0.2)
print(sys.getwindowsversion())
