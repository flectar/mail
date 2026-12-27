"""Memory, screen size and a window on top, on Windows."""
import ctypes, time
from ctypes import wintypes as w

u = ctypes.WinDLL("user32", use_last_error=True); k = ctypes.WinDLL("kernel32", use_last_error=True); ps = ctypes.WinDLL("psapi", use_last_error=True)
u.SetProcessDpiAwarenessContext.argtypes = [w.HANDLE]; u.SetProcessDpiAwarenessContext(w.HANDLE(-4))
k.OpenProcess.argtypes = [w.DWORD, w.BOOL, w.DWORD]; k.OpenProcess.restype = w.HANDLE; k.CloseHandle.argtypes = [w.HANDLE]
class PMC(ctypes.Structure):
    _fields_ = [("cb", w.DWORD), ("faults", w.DWORD)] + [(n, ctypes.c_size_t) for n in ("peakws", "ws", "qpp", "qp", "qpnp", "qnp", "pagefile", "peakpagefile", "private", "own", "shared")]
class DEVMODE(ctypes.Structure):
    _fields_ = [("name", ctypes.c_wchar * 32), ("spec", w.WORD), ("drv", w.WORD), ("size", w.WORD), ("extra", w.WORD), ("fields", w.DWORD), ("pos", w.LONG * 2), ("orient", w.DWORD), ("fixed", w.DWORD), ("s", ctypes.c_short * 5), ("form", ctypes.c_wchar * 32), ("log", w.WORD), ("bpp", w.DWORD), ("width", w.DWORD), ("height", w.DWORD), ("rest", w.DWORD * 10)]
ps.GetProcessMemoryInfo.argtypes = [w.HANDLE, ctypes.POINTER(PMC), w.DWORD]
u.EnumDisplaySettingsW.argtypes = [w.LPCWSTR, w.DWORD, ctypes.POINTER(DEVMODE)]
u.ChangeDisplaySettingsExW.argtypes = [w.LPCWSTR, ctypes.POINTER(DEVMODE), w.HWND, w.DWORD, w.LPVOID]; u.ChangeDisplaySettingsExW.restype = ctypes.c_long
u.CreateWindowExW.argtypes = [w.DWORD, w.LPCWSTR, w.LPCWSTR, w.DWORD] + [ctypes.c_int] * 4 + [w.HWND, w.HMENU, w.HINSTANCE, w.LPVOID]; u.CreateWindowExW.restype = w.HWND
u.DestroyWindow.argtypes = [w.HWND]


def private_mb(pid):
    """Private bytes, and the private part of the working set, which Task Manager shows."""
    h = k.OpenProcess(0x1F0FFF, False, pid); m = PMC(cb=ctypes.sizeof(PMC))
    if not ps.GetProcessMemoryInfo(h, ctypes.byref(m), m.cb):
        raise ctypes.WinError(ctypes.get_last_error())
    k.CloseHandle(h)
    return f"{m.private / 1e6:.1f}/{m.own / 1e6:.1f}"


def largest():
    """The most pixels the screen has a mode for."""
    found, i, d = set(), 0, DEVMODE(size=ctypes.sizeof(DEVMODE))
    while u.EnumDisplaySettingsW(None, i, ctypes.byref(d)):
        found.add((d.width, d.height)); i += 1
    print("modes", sorted(found)); return max(found, key=lambda m: m[0] * m[1])


def resolution(width, height):
    d = DEVMODE(size=ctypes.sizeof(DEVMODE)); u.EnumDisplaySettingsW(None, 0xFFFFFFFF, ctypes.byref(d))
    d.width, d.height, d.fields = width, height, 0x180000
    print("resolution code", u.ChangeDisplaySettingsExW(None, ctypes.byref(d), None, 0, None)); time.sleep(3)


def cover(x, y, width, height):
    """A window without a frame that stays on top and takes no focus."""
    h = u.CreateWindowExW(0x08000088, "STATIC", "cover", 0x90000000, x, y, width, height, None, None, None, None)
    if not h:
        raise ctypes.WinError(ctypes.get_last_error())
    return h


def uncover(handle):
    u.DestroyWindow(handle)
