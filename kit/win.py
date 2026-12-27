"""win.py OLD.exe NEW.exe : starts and returns from the tray in GPU mode on Windows' software card, two builds in turns, with an empty new profile.
Times until the window is on the screen with its first picture, until gpu_ready, and the own memory. The return counts from when the app shows its window again (its own timer, a few ms uncertain, the same for both)."""
import ctypes, json, os, shutil, statistics, subprocess, sys, threading, time
from ctypes import wintypes as W
from pathlib import Path
APPS = {"old": sys.argv[1], "new": sys.argv[2]}; N = int(os.environ.get("N", "12")); now = time.perf_counter; WAIT = 8
u = ctypes.WinDLL("user32"); g = ctypes.WinDLL("gdi32"); k = ctypes.WinDLL("kernel32"); u.SetProcessDpiAwarenessContext.argtypes = [ctypes.c_void_p]; u.SetProcessDpiAwarenessContext(-4)
u.GetDC.restype = W.HDC; u.GetDC.argtypes = [W.HWND]; u.IsWindowVisible.argtypes = [W.HWND]; u.GetWindowThreadProcessId.argtypes = [W.HWND, ctypes.POINTER(W.DWORD)]; u.GetWindowRect.argtypes = [W.HWND, ctypes.POINTER(W.RECT)]; u.GetWindowLongW.argtypes = [W.HWND, ctypes.c_int]
g.CreateCompatibleDC.restype = W.HDC; g.CreateCompatibleDC.argtypes = [W.HDC]; g.CreateCompatibleBitmap.restype = W.HBITMAP; g.CreateCompatibleBitmap.argtypes = [W.HDC, ctypes.c_int, ctypes.c_int]; g.SelectObject.argtypes = [W.HDC, W.HGDIOBJ]; g.SelectObject.restype = W.HGDIOBJ
g.StretchBlt.argtypes = [W.HDC] + [ctypes.c_int] * 4 + [W.HDC] + [ctypes.c_int] * 4 + [W.DWORD]; g.GetBitmapBits.argtypes = [W.HBITMAP, W.LONG, ctypes.c_void_p]
PROC = ctypes.WINFUNCTYPE(W.BOOL, W.HWND, W.LPARAM); u.EnumWindows.argtypes = [PROC, W.LPARAM]
screen = u.GetDC(None); small = g.CreateCompatibleDC(screen); bitmap = g.CreateCompatibleBitmap(screen, 160, 100); g.SelectObject(small, bitmap); buffer = ctypes.create_string_buffer(160 * 100 * 4)
def window(pid):
    found = []
    def one(h, _):
        p = W.DWORD(); u.GetWindowThreadProcessId(h, ctypes.byref(p)); r = W.RECT()
        if p.value == pid and u.IsWindowVisible(h) and not u.GetWindowLongW(h, -20) & 0x80 and u.GetWindowRect(h, ctypes.byref(r)) and r.right - r.left > 300: found.append((r.left, r.top, r.right - r.left, r.bottom - r.top))
        return True
    u.EnumWindows(PROC(one), 0); return found[0] if found else None
def drawn(r):
    x, y, w, h = r; g.StretchBlt(small, 0, 0, 160, 100, screen, x + 20, y + 60, w - 40, h - 80, 0x00CC0020); g.GetBitmapBits(bitmap, len(buffer), buffer); b = buffer.raw; return len({b[i:i + 3] for i in range(0, len(b), 4)}) >= 6
class Counters(ctypes.Structure): _fields_ = [("cb", W.DWORD), ("faults", W.DWORD)] + [(n, ctypes.c_size_t) for n in ("peak", "ws", "a", "b", "c", "d", "pagefile", "peakpage", "private")]
k.K32GetProcessMemoryInfo.argtypes = [W.HANDLE, ctypes.POINTER(Counters), W.DWORD]
def memory(p): c = Counters(cb=ctypes.sizeof(Counters)); k.K32GetProcessMemoryInfo(int(p._handle), ctypes.byref(c), c.cb); return c.private / 1e6
def wait(pid, began, limit=60):
    while now() < began + limit:
        r = window(pid)
        if r and drawn(r): return (now() - began) * 1000
        time.sleep(.002)
def profiles(): return [Path(os.environ[n]) / "flectar-mail" for n in ("APPDATA", "LOCALAPPDATA")]
def run(build):
    env = dict(os.environ, FLECTAR_STARTUP_METRICS="1", FLECTAR_RENDERER="gpu", SLINT_WGPU_CPU="1", FLECTAR_LOOK="flectar", FLECTAR_BENCHMARK_TRAY_INTERVAL_MS=str(WAIT * 1000)); lines = []
    began = now(); p = subprocess.Popen([APPS[build]], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    def read():
        for l in p.stderr: lines.append((now(), l.decode("utf-8", "replace").rstrip()))
    threading.Thread(target=read, daemon=True).start()
    at = lambda word, since=0: next((t for t, l in list(lines) if word in l and t > since), None)
    def ready(since, limit=60):
        while now() < since + limit:
            if t := at('"gpu_ready"', since): return (t - since) * 1000
            time.sleep(.01)
    first = {"window": wait(p.pid, began), "ready": ready(began)}
    while not at('"tray_hidden"') and p.poll() is None and now() < began + 60: time.sleep(.01)
    hidden = at('"tray_hidden"'); shown = hidden + WAIT; time.sleep(max(0, shown - now() - .3)); back = {"window": wait(p.pid, shown), "ready": ready(shown)}; time.sleep(5); own = memory(p); lost = [l for _, l in lines if "fallback" in l or "panicked" in l]
    p.kill(); p.wait(); time.sleep(1); return {"first start": first, "return": back, "own": own, "lost": lost, "lines": [f"{(t - began) * 1000:8.0f} {l}" for t, l in lines]}
created = [p for p in profiles() if not p.exists()]; got = {b: [] for b in APPS}
for b in APPS: r = run(b); print(b, *r["lines"], sep="\n", flush=True)
for i in range(N):
    for b in (("old", "new") if i % 2 else ("new", "old")):
        r = run(b); got[b].append(r)
        if r["lost"]: print(b, r["lost"], flush=True)
middle = lambda v: (lambda v: f"{statistics.median(v):7.1f} ({min(v):.1f} to {max(v):.1f}, {len(v)})" if v else "never")([x for x in v if x is not None])
for what in ("first start", "return"):
    for key in ("window", "ready"): print(f"{what:12} {key:7} ms ", "   ".join(f"{b} {middle([r[what][key] for r in got[b]])}" for b in APPS))
print("own memory after the return, MB ", "   ".join(f"{b} {middle([r['own'] for r in got[b]])}" for b in APPS))
for p in created: shutil.rmtree(p, ignore_errors=True)
