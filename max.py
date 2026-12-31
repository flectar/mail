"""max.py OUT LABEL=EXE... : starts of a window that was maximized when it was last closed, picture by picture over the whole screen, and whether the size it goes back to stays. Built from why.py, made-up mail only."""
import sys
from pathlib import Path
src = (Path(__file__).resolve().parent / "why.py").read_text(encoding="utf-8"); sys.argv = [sys.argv[0], "max", *sys.argv[1:]]
exec(src[:src.index("# --- the rest: a timeline")])
class SI(ctypes.Structure): _fields_ = [("cb", w.DWORD), ("a", w.LPWSTR), ("desk", w.LPWSTR), ("title", w.LPWSTR), ("x", w.DWORD), ("y", w.DWORD), ("xs", w.DWORD), ("ys", w.DWORD), ("xc", w.DWORD), ("yc", w.DWORD), ("fill", w.DWORD), ("flags", w.DWORD), ("show", w.WORD), ("n", w.WORD), ("r", ctypes.c_void_p), ("i", w.HANDLE), ("o", w.HANDLE), ("e", w.HANDLE)]
class PLACEMENT(ctypes.Structure): _fields_ = [("length", w.UINT), ("flags", w.UINT), ("show", w.UINT), ("least", w.POINT), ("most", w.POINT), ("normal", w.RECT)]
u.GetWindowPlacement.argtypes = [w.HWND, ctypes.POINTER(PLACEMENT)]; u.IsIconic.argtypes = [w.HWND]; u.GetDpiForWindow.argtypes = [w.HWND]
box = lambda r: (r.left, r.top, r.right - r.left, r.bottom - r.top)
def work(): r = w.RECT(); u.SystemParametersInfoW(48, 0, ctypes.byref(r), 0); return box(r)
def told_of(h):
    r, c, pl = w.RECT(), w.RECT(), PLACEMENT(length=ctypes.sizeof(PLACEMENT)); u.GetWindowRect(h, ctypes.byref(r)); u.GetClientRect(h, ctypes.byref(c)); u.GetWindowPlacement(h, ctypes.byref(pl)); return dict(zoomed=bool(u.IsZoomed(h)), minimized=bool(u.IsIconic(h)), frame=box(r), inside=(c.right, c.bottom), goes_back_to=box(pl.normal), dpi=u.GetDpiForWindow(h))
def windows_of(pid):
    found = []
    def one(h, _):
        c = ctypes.create_unicode_buffer(200); u.GetClassNameW(h, c, 200); r = w.RECT(); u.GetWindowRect(h, ctypes.byref(r))
        if pid_of(h) == pid and u.IsWindowVisible(h) and not u.GetWindow(h, 4) and r.right - r.left > 150: found.append(h)
        return True
    u.EnumWindows(p.ENUM(one), 0); return found
SAVED = dict(width=1000.0, height=640.0, position=[200, 120])
def places(**kinds): (DATA / "windows.json").write_text(json.dumps(kinds))
def there(): return json.loads((DATA / "windows.json").read_text())
def go(b, args=(), show=None):
    si = subprocess.STARTUPINFO()
    if show is not None: si.dwFlags |= 1; si.wShowWindow = show
    return subprocess.Popen([BUILDS[b], *args], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, startupinfo=si)
def filmed(label, act, pid, seconds=1.7, keep=True):
    """Every picture of the whole screen from act on: when, how much changed, and what the windows were like by then."""
    eye = Eye(0, 0, W, H); last = first = eye.look(); film, seen_ = [], []; s = now(); q = act(); pid = pid or q.pid
    while now() - s < seconds:
        a = eye.look(); t = (now() - s) * 1000; h = windows_of(pid); st = [(x["frame"], x["zoomed"], x["minimized"]) for x in map(told_of, h)]
        if not seen_ or seen_[-1][1] != st: seen_.append((round(t, 1), st))
        if a != last: film.append((t, a)); last = a
    eye.close(); out = []; before = first
    for i, (t, a) in enumerate(film):
        n = sum(a[j:j + 3] != before[j:j + 3] for j in range(0, len(a), 164)) * 41 / (W * H); end = sum(a[j:j + 3] == film[-1][1][j:j + 3] for j in range(0, len(a), 164)) * 41 / (W * H); out.append((round(t, 1), round(n, 3), round(end, 3))); before = a
        if keep: png(OUT / f"{label}-{i:02}-{t:04.0f}ms.png", W, H, a)
    ROWS.append(dict(film=label, pictures=out, windows=seen_)); say(label, "pictures (ms, share changed, share as at the end):", out); say("      windows:", seen_); return q, out
def quiet(): mouse(0, W - 5, H // 2); tidy(0); time.sleep(.3)
def film_kinds(b, tag=""):
    for kind in ("plain", "max", "minimized", "tray", "tray plain"):
        q = None
        try:
            fresh(b); places(main=dict(SAVED, maximized="plain" not in kind)); quiet(); label = f"{tag}{b}-{kind}".replace(" ", "-")
            if kind.startswith("tray"):
                q = go(b, ["--in-tray"]); time.sleep(4); say(label, "windows before it is asked for:", [told_of(h) for h in windows_of(q.pid)]); _, _ = filmed(label, lambda: go(b), q.pid, 2.5)
            else: q, _ = filmed(label, lambda: go(b, show=7 if kind == "minimized" else None), None, 2.5 if kind == "minimized" else 1.7)
            h = windows_of(q.pid); say(label, "at the end:", [told_of(x) for x in h], "saved:", there())
            if kind == "minimized" and h: u.ShowWindow(h[0], 9); time.sleep(1); say(label, "brought back:", told_of(h[0])); png(OUT / f"{label}-back.png", W, H, look())
        except Exception as e_: traceback.print_exc(); BAD.append(f"{b} {kind}: {e_!r}")
        finally: q and finish(q)
def look(): e = Eye(0, 0, W, H); a = e.look(); e.close(); return a
def rounds(b, tag=""):
    """Start, restore, maximize, close, three times: the saved place and the one the window goes back to."""
    fresh(b); places(main=dict(SAVED, maximized=True)); got = []
    for i in range(3):
        q = go(b); time.sleep(3.5); h = (windows_of(q.pid) or [None])[0]
        if not h: BAD.append(f"{tag}{b}: no window in round {i}"); finish(q); return
        a = told_of(h); u.ShowWindow(h, 9); time.sleep(1); m = told_of(h); i == 0 and png(OUT / f"{tag}{b}-restored.png", W, H, look()); u.ShowWindow(h, 3); time.sleep(2.5); e_ = told_of(h); j = there()["main"]; finish(q); got.append((a["goes_back_to"], m["frame"], m["inside"], (j["width"], j["height"], j.get("position")), j["maximized"])); say(f"{tag}{b} round {i + 1}: opened", a, "restored", m, "maximized again", e_, "saved", j)
        if not (a["zoomed"] and e_["zoomed"]): BAD.append(f"{tag}{b} round {i + 1}: not maximized")
    if len({str(x) for x in got}) != 1: BAD.append(f"{tag}{b}: the place drifts {got}")
    say(f"{tag}{b} three rounds:", "the same each time" if len({str(x) for x in got}) == 1 else "DIFFERENT", got)
def tray_rounds(b, tag=""):
    """Three starts into the tray, each shown and left alone: the size must not grow."""
    fresh(b); places(main=dict(SAVED, maximized=False)); got = []
    for i in range(3):
        q = go(b, ["--in-tray"]); time.sleep(3.5); before = windows_of(q.pid); q2 = go(b); time.sleep(3); h = windows_of(q.pid); got.append((len(before), [told_of(x)["frame"] for x in h], there()["main"])); finish(q)
    say(f"{tag}{b} three rounds from the tray:", got)
def others(b, tag=""):
    """The window of a message and of a new one, both saved maximized."""
    q = None
    try:
        fresh(b); c = sqlite3.connect(DATA / "flectar-mail.db"); v = json.loads(c.execute("SELECT value FROM app_settings WHERE key = 'settings'").fetchone()[0]); v["composeInWindow"] = True; c.execute("UPDATE app_settings SET value = ? WHERE key = 'settings'", (json.dumps(v),)); c.commit(); c.close(); places(main=dict(width=1320.0, height=800.0, position=[60, 40], maximized=False), composer=dict(width=800.0, height=700.0, maximized=True), reader=dict(width=850.0, height=700.0, maximized=True)); quiet(); q = go(b); time.sleep(4); h = windows_of(q.pid)[0]; o = w.POINT(0, 0); u.ClientToScreen(h, ctypes.byref(o)); u.SetForegroundWindow(h)
        mouse(0, o.x + 480, o.y + 256); time.sleep(.6)
        def twice():
            for _ in range(2): mouse(2); time.sleep(.02); mouse(4); time.sleep(.04)
        filmed(f"{tag}{b}-message", twice, q.pid, 2); n = [x for x in windows_of(q.pid) if x != h]; say(f"{tag}{b}-message", [told_of(x) for x in n])
        for x in n: u.ShowWindow(x, 9); time.sleep(1); say("      restored:", told_of(x)); u.PostMessageW(x, 0x10, 0, 0)
        time.sleep(1); u.SetForegroundWindow(h); time.sleep(.5); mouse(0, o.x + 700, o.y + 10); mouse(2); mouse(4); time.sleep(.5)
        def new(): key(0x11, True); tap(ord("N")); key(0x11, False)
        filmed(f"{tag}{b}-compose", new, q.pid, 2.5); n = [x for x in windows_of(q.pid) if x != h]; say(f"{tag}{b}-compose", [told_of(x) for x in n])
        for x in n: u.ShowWindow(x, 9); time.sleep(1); say("      restored:", told_of(x))
    except Exception as e_: traceback.print_exc(); BAD.append(f"{b} others: {e_!r}")
    finally: q and finish(q)
def times(n):
    names = list(BUILDS); got = {b: [] for b in names}
    for i in range(n):
        for b in names[i % len(names):] + names[:i % len(names)]:
            fresh(b); places(main=dict(SAVED, maximized=True)); quiet(); q, out = filmed(f"time-{b}-{i}", lambda: go(b), None, 1.6, False); finish(q); got[b].append((out[0][0], next(t for t, _, e_ in out if all(y[2] > .97 for y in out if y[0] >= t)), out[-1][0], sum(x[1] > .2 for x in out)))
    for j, what in enumerate(("first change", "all but 3 % stands", "last change", "large pictures")): print(f"== {what:20}", " | ".join(f"{b} {statistics.median(x[j] for x in got[b]):.1f} ({min(x[j] for x in got[b]):.1f} to {max(x[j] for x in got[b]):.1f}, {n})" for b in names))
# --- the scale of the screen, and a bar at an edge, which takes room from the work area as the taskbar does
def scale(step):
    """step 0 is 100 %, 2 is 150 %, counted from what Windows recommends; the call that Windows' settings use."""
    class PATHS(ctypes.Structure): _fields_ = [("b", ctypes.c_byte * 72)]
    np, nm = w.UINT(), w.UINT(); u.GetDisplayConfigBufferSizes(2, ctypes.byref(np), ctypes.byref(nm)); ps_, ms = (ctypes.c_byte * (72 * np.value))(), (ctypes.c_byte * (64 * nm.value))(); r = u.QueryDisplayConfig(2, ctypes.byref(np), ps_, ctypes.byref(nm), ms, None); low, high, sid = struct.unpack_from("<IiI", bytes(ps_), 0)
    get = ctypes.create_string_buffer(struct.pack("<iIIiIiii", -3, 32, low, high, sid, 0, 0, 0)); a = u.DisplayConfigGetDeviceInfo(get); least, cur, most = struct.unpack_from("<iii", get.raw, 20); put = ctypes.create_string_buffer(struct.pack("<iIIiIi", -4, 24, low, high, sid, least + step), 24); z = u.DisplayConfigSetDeviceInfo(put); time.sleep(3); say("scale:", dict(paths=r, read=a, least=least, now=cur, most=most, set=z)); return z == 0
class BAR(ctypes.Structure): _fields_ = [("cb", w.DWORD), ("h", w.HWND), ("msg", w.UINT), ("edge", w.UINT), ("r", w.RECT), ("l", w.LPARAM)]
def bar(edge, size):
    u.CreateWindowExW.restype = w.HWND; u.CreateWindowExW.argtypes = [w.DWORD, w.LPCWSTR, w.LPCWSTR, w.DWORD] + [ctypes.c_int] * 4 + [w.HWND, w.HANDLE, w.HANDLE, ctypes.c_void_p]; h = u.CreateWindowExW(0x88, "Static", "bar", 0x90000000, 0, 0, 10, 10, None, None, None, None); s = ctypes.WinDLL("shell32"); s.SHAppBarMessage.argtypes = [w.DWORD, ctypes.POINTER(BAR)]
    d = BAR(cb=ctypes.sizeof(BAR), h=h, msg=0x401, edge=edge); s.SHAppBarMessage(0, ctypes.byref(d)); d.r = w.RECT(0, 0, size if edge == 0 else W, size if edge == 1 else H); s.SHAppBarMessage(2, ctypes.byref(d)); s.SHAppBarMessage(3, ctypes.byref(d)); u.MoveWindow(h, d.r.left, d.r.top, d.r.right - d.r.left, d.r.bottom - d.r.top, True); time.sleep(1.5); say("a bar at edge", edge, "work area", work()); return lambda: (s.SHAppBarMessage(1, ctypes.byref(d)), u.DestroyWindow(h), time.sleep(1.5))
def tray_kind(b, args, name, maximized=False, tag="", show=None):
    """Starts into the tray, each shown and left alone, with the profile kept: how large the window is and what is saved."""
    fresh(b); places(main=dict(SAVED, maximized=maximized)); c = sqlite3.connect(DATA / "flectar-mail.db"); row = c.execute("SELECT value FROM app_settings WHERE key = 'settings'").fetchone(); v = json.loads(row[0]); v["startInBackground"] = True; v["showTrayIcon"] = v["keepRunningOnClose"] = True
    c.execute("UPDATE app_settings SET value = ? WHERE key = 'settings'", (json.dumps(v),)); c.commit(); c.close(); got = []
    for i in range(4):
        q = go(b, args, show); time.sleep(3.5); before = len(windows_of(q.pid)); go(b); time.sleep(2.5); h = windows_of(q.pid); r = [(told_of(x)["frame"], told_of(x)["zoomed"], told_of(x)["goes_back_to"]) for x in h]
        if maximized and h: u.ShowWindow(h[0], 9); time.sleep(1); r.append(("restored", told_of(h[0])["frame"])); u.ShowWindow(h[0], 3); time.sleep(1.5)
        if h:  # closed into the tray, and shown again from there
            u.PostMessageW(h[0], 0x10, 0, 0); time.sleep(1.2); gone = len(windows_of(q.pid)); alive = q.poll() is None; go(b); time.sleep(2); r.append(("closed: windows", gone, "runs", alive, "shown again", [(told_of(x)["frame"], told_of(x)["zoomed"]) for x in windows_of(q.pid)]))
        i in (0, 3) and png(OUT / f"{tag}{b}-{name}-{i + 1}.png", W, H, look()); got.append((before, r, there()["main"])); finish(q)
    for i, x in enumerate(got): say(f"{tag}{b} {name}, start {i + 1}: windows before {x[0]}, shown {x[1]}, saved {x[2]}")
def cross(b):
    """A size saved at one scale and started into the tray at another: 100 % then 150 %, and 150 % then 100 %. Then a saved size that is already too tall."""
    def start(args, label):
        q = go(b, args); time.sleep(3.5); before = len(windows_of(q.pid)); go(b); time.sleep(2.5); h = windows_of(q.pid); got = [(told_of(x)["frame"], told_of(x)["dpi"]) for x in h]; png(OUT / f"cross-{b}-{label}.png".replace(" ", "-"), W, H, look()); j = there()["main"]; finish(q); say(f"cross {b} {label}: windows before {before}, shown {got}, saved {j}")
    def ready():
        c = sqlite3.connect(DATA / "flectar-mail.db"); v = json.loads(c.execute("SELECT value FROM app_settings WHERE key = 'settings'").fetchone()[0]); v["startInBackground"] = v["showTrayIcon"] = v["keepRunningOnClose"] = True; c.execute("UPDATE app_settings SET value = ? WHERE key = 'settings'", (json.dumps(v),)); c.commit(); c.close()
    for one, other, name in ((0, 2, "100 to 150"), (2, 0, "150 to 100")):
        fresh(b); places(main=dict(SAVED, maximized=False)); ready(); scale(one); start([], f"{name}, normal at the first"); scale(other)
        for i in range(2): start(["--background"], f"{name}, tray at the second, start {i + 1}")
        start([], f"{name}, normal at the second")
    scale(0)
    for tall in (764.0, 1200.0):
        fresh(b); places(main=dict(SAVED, height=tall, maximized=False)); ready()
        for i in range(2): start(["--background"], f"saved {tall:.0f} tall, start {i + 1}")
def maximized():
    say("work area", work())
    for t, step in (("", 0), ("150-", 2)):
        if step and not scale(step): break
        for b in list(BUILDS):
            for args, name in (([], "normal"), (["--background"], "sign-in"), (["--in-tray"], "in-tray")):
                try: tray_kind(b, args, name, tag=t)
                except Exception as e_: traceback.print_exc(); BAD.append(f"{b} {name}: {e_!r}")
            try: tray_kind(b, [], "minimized-shortcut", tag=t, show=7)
            except Exception as e_: traceback.print_exc(); BAD.append(f"{b} minimized: {e_!r}")
            try: tray_kind(b, ["--background"], "sign-in-maximized", True, t)
            except Exception as e_: traceback.print_exc(); BAD.append(f"{b} maximized: {e_!r}")
    scale(0)
    for b in list(BUILDS):
        try: cross(b)
        except Exception as e_: traceback.print_exc(); BAD.append(f"{b} cross: {e_!r}")
rest_ = src[src.index("p.screen(W, H); u.SystemParametersInfoW"):]; i = rest_.index('say("xperf:", XPERF)'); j = rest_.index("(OUT / \"rows.json\")")
exec(rest_[:i] + "maximized(); undo and undo()\n" + rest_[j:])
