"""win-back.py photo|news OUT LABEL=EXE... : a window that was closed for HIDDEN seconds comes back by a second start, builds in turns. A label may end in +WAY, which the app gets as FLECTAR_BACK."""
import collections, ctypes, json, os, shutil, statistics, struct, subprocess, sys, threading, time, traceback, zlib
from ctypes import wintypes as w
from pathlib import Path
HERE = Path(__file__).resolve().parent; sys.path.insert(0, str(HERE))
import made, winproc as p
WHAT, OUT = sys.argv[1], Path(sys.argv[2]).resolve(); OUT.mkdir(parents=True, exist_ok=True); BUILDS = {a.split("=", 1)[0]: str(Path(a.split("=", 1)[1]).resolve()) for a in sys.argv[3:]}; E = os.environ
DATA, CACHE = Path(E["APPDATA"]) / "flectar-mail", Path(E["LOCALAPPDATA"]) / "flectar-mail"; KEEP = Path(E["LOCALAPPDATA"]) / "states"; SHORT = E.get("SHORT") == "1"; ROUNDS = int(E.get("ROUNDS", "3")); REST = float(E.get("REST", "300"))
made.OUT, made.DATA, made.PHOTOS = OUT, DATA, HERE / "photos"; u, k, g = p.u, p.k, p.g; W, H = 1920, 1080; now = time.perf_counter; BEGAN = now(); ROWS = []; SHOTS = {}; BAD = []; SAID = []
def say(*a): print(f"{now() - BEGAN:6.1f}", *a, flush=True)
ctypes.WinDLL("winmm").timeBeginPeriod(1)
# --- input, as in win-try.py
class MI(ctypes.Structure): _fields_ = [("dx", w.LONG), ("dy", w.LONG), ("data", w.DWORD), ("flags", w.DWORD), ("time", w.DWORD), ("extra", ctypes.c_size_t)]
class KI(ctypes.Structure): _fields_ = [("vk", w.WORD), ("scan", w.WORD), ("flags", w.DWORD), ("time", w.DWORD), ("extra", ctypes.c_size_t)]
class U(ctypes.Union): _fields_ = [("m", MI), ("k", KI)]
class INPUT(ctypes.Structure): _fields_ = [("type", w.DWORD), ("u", U)]
u.SendInput.argtypes = [w.UINT, ctypes.POINTER(INPUT), ctypes.c_int]; u.GetForegroundWindow.restype = w.HWND; u.ClientToScreen.argtypes = [w.HWND, ctypes.POINTER(w.POINT)]; u.GetWindowRect.argtypes = [w.HWND, ctypes.POINTER(w.RECT)]
u.GetClassNameW.argtypes = [w.HWND, w.LPWSTR, ctypes.c_int]; u.ShowWindow.argtypes = [w.HWND, ctypes.c_int]; u.IsZoomed.argtypes = [w.HWND]
def send(i):
    if u.SendInput(1, ctypes.byref(i), ctypes.sizeof(INPUT)) != 1: raise OSError("SendInput", ctypes.get_last_error())
def mouse(flags, x=None, y=None, data=0):
    i = INPUT(type=0); i.u.m.flags = flags; i.u.m.data = data & 0xFFFFFFFF
    if x is not None: i.u.m.flags |= 0x8001; i.u.m.dx = (x * 65536 + 32768) // W; i.u.m.dy = (y * 65536 + 32768) // H
    send(i)
def key(vk, down): i = INPUT(type=1); i.u.k.vk = vk; i.u.k.scan = u.MapVirtualKeyW(vk, 0); i.u.k.flags = 0 if down else 2; send(i)
def tap(vk): key(vk, True); time.sleep(.03); key(vk, False); time.sleep(.05)
def typ(t):
    for c in t: tap(0x20 if c == " " else 0x0D if c == "\n" else ord(c.upper()))
# --- windows and pictures
def pid_of(h): q = w.DWORD(); u.GetWindowThreadProcessId(h, ctypes.byref(q)); return q.value
def tidy(keep):
    def one(h, _):
        c = ctypes.create_unicode_buffer(200); u.GetClassNameW(h, c, 200)
        if u.IsWindowVisible(h) and pid_of(h) != keep and c.value not in ("Shell_TrayWnd", "Shell_SecondaryTrayWnd", "Progman", "WorkerW"):
            if c.value == "#32770": u.PostMessageW(h, 0x10, 0, 0)   # Windows' note about the paging file
            elif not u.GetWindow(h, 4): u.ShowWindow(h, 0)
        return True
    u.EnumWindows(p.ENUM(one), 0)
class Eye:
    """The inside of the window, read again and again."""
    def __init__(self, x, y, cw, ch):
        for f in (u.GetDC, g.CreateCompatibleDC, g.CreateDIBSection, g.SelectObject): f.restype = w.HANDLE
        self.x, self.y, self.w, self.h = x, y, cw, ch; self.s = w.HANDLE(u.GetDC(None)); self.m = w.HANDLE(g.CreateCompatibleDC(self.s)); head = (ctypes.c_int * 10)(40, cw, -ch, 1 | 32 << 16); self.bits = ctypes.c_void_p()
        self.d = w.HANDLE(g.CreateDIBSection(self.s, head, 0, ctypes.byref(self.bits), None, 0)); self.old = w.HANDLE(g.SelectObject(self.m, self.d))
    def look(self): g.BitBlt(self.m, 0, 0, self.w, self.h, self.s, self.x, self.y, 0x00CC0020); g.GdiFlush(); return ctypes.string_at(self.bits, self.w * self.h * 4)
    def close(self): g.SelectObject(self.m, self.old); g.DeleteObject(self.d); g.DeleteDC(self.m); u.ReleaseDC(None, self.s)
def differ(a, b): return 0 if a == b else sum(a[i:i + 3] != b[i:i + 3] for i in range(0, min(len(a), len(b)), 4)) + abs(len(a) - len(b)) // 4
def png(file, width, height, px):
    rgb = bytearray(width * height * 3); rgb[0::3], rgb[1::3], rgb[2::3] = px[2::4], px[1::4], px[0::4]; part = lambda n, x: struct.pack(">I", len(x)) + n + x + struct.pack(">I", zlib.crc32(n + x))
    rows = b"".join(b"\0" + rgb[y * width * 3:(y + 1) * width * 3] for y in range(height)); Path(file).write_bytes(b"\x89PNG\r\n\x1a\n" + part(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)) + part(b"IDAT", zlib.compress(rows, 6)) + part(b"IEND", b""))
# --- the store: made once with each build, a fresh copy for every start
def clear():
    for d in (DATA, CACHE):
        for i in range(60):
            try:
                if d.exists(): shutil.rmtree(d)
                break
            except OSError: time.sleep(.25)
def fresh(b):
    clear(); shutil.copytree(KEEP / b.partition("+")[0] / "data", DATA); shutil.copytree(KEEP / b.partition("+")[0] / "cache", CACHE); (CACHE / "update-check.json").write_text(json.dumps({"checked_at": int(time.time() * 1000), "newest": None, "dismissed": None}))
class App:
    def __init__(self, b, quick=False):
        self.b = b; self.t0 = now(); self.lines = []; self.p = subprocess.Popen([BUILDS[b]], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE); self.h = k.OpenProcess(0x1F0FFF, False, self.p.pid); self.top = 0; self.on = True
        def read():
            for l in iter(self.p.stderr.readline, b""):
                t = l.decode("utf-8", "replace").rstrip()
                if "panic" in t or "rror" in t: say("   app:", b, t[:300]); self.lines.append(t)
        threading.Thread(target=read, daemon=True).start()
        def high():
            m = p.PMC(cb=ctypes.sizeof(p.PMC))
            while self.on and self.p.poll() is None: p.ps.GetProcessMemoryInfo(self.h, ctypes.byref(m), m.cb); self.top = max(self.top, m.private); time.sleep(.005)
        if not quick: threading.Thread(target=high, daemon=True).start()
        end = now() + 60; self.hwnd = None
        while not self.hwnd and now() < end and self.p.poll() is None: time.sleep(.02); self.hwnd = p.window(self.p.pid)[0]
        if not self.hwnd: raise RuntimeError(f"{b}: no window, ended with {self.p.poll()}")
    def place(self):
        time.sleep(1.5); tidy(self.p.pid); h = self.hwnd
        if u.IsZoomed(h): u.ShowWindow(h, 9); time.sleep(.5)
        r, c = w.RECT(), w.RECT(); u.SetWindowPos(h, None, 60, 40, 1320, 800, 0x14); time.sleep(.6); u.GetWindowRect(h, ctypes.byref(r)); u.GetClientRect(h, ctypes.byref(c))
        u.SetWindowPos(h, None, 60, 40, 1320 + (r.right - r.left - c.right), 800 + (r.bottom - r.top - c.bottom), 0x14); time.sleep(.8); u.GetClientRect(h, ctypes.byref(c)); q = w.POINT(0, 0); u.ClientToScreen(h, ctypes.byref(q))
        self.x, self.y = q.x, q.y; self.eye = Eye(q.x, q.y, c.right, c.bottom); self.click(700, 10); self.away()
        if u.GetForegroundWindow() != h: say(self.b, "is not in front")
    def at(self, x, y): mouse(0, self.x + x, self.y + y)
    def away(self): mouse(0, 1900, 1000); time.sleep(.1)
    def settle(self, least=.4, most=6, quiet=.7):
        time.sleep(least); b = self.eye.look(); q = now(); end = now() + most
        while now() < end and now() - q < quiet:
            time.sleep(.05); n = self.eye.look()
            if n != b: b, q = n, now()
        return b
    def click(self, x, y): self.at(x, y); time.sleep(.08); mouse(2); time.sleep(.04); mouse(4); self.settle()
    def wheel(self, x, y, n, d=-1):
        self.at(x, y)
        for _ in range(n): mouse(0x800, data=d * 120); time.sleep(.02)
    def bottom(self, x, y):
        """Down to the end of a list that loads more as it goes: until nothing has moved for three rounds."""
        last, same = None, 0
        for i in range(150):
            self.wheel(x, y, 20); b = self.settle(.15, 3, .25); same = same + 1 if b == last else 0; last = b
            if same == 3: say(self.b, "at the end after", i + 1, "rounds"); return
        BAD.append(f"{self.b}: did not reach the end of the list")
    def until(self, s): time.sleep(max(0, self.t0 + s - now()))
    def alive(self):
        if self.p.poll() is not None: raise RuntimeError(f"{self.b} ENDED BY ITSELF with {self.p.returncode}")
    def note(self, state, rnd, picture=True):
        self.alive(); high = p.mb(self.top); r, _ = p.measure(self.h); own = r["own_in_ws"]; big = r["blocks_from_0.4_MB"]; q = dict(build=self.b, round=rnd, state=state, private=r["private_bytes"], own=round(sum(own.values()), 2), ws=r["working_set"], highest=high, heaps=r["heaps_handed_out_and_held"], blocks=big, own_by_kind=own)
        ROWS.append(q); say(self.b, rnd, state, "private", q["private"], "own", q["own"], "highest", high, "heaps", str(q["heaps"])[:160]); picture and self.shot(state, rnd); self.top = 0
    def shot(self, state, rnd):
        b = self.eye.look(); SHOTS.setdefault(state, {})[self.b, rnd] = b
        if rnd == 1 or SHORT: png(OUT / f"{state}-{self.b}-{rnd}.png".replace(" ", "-"), self.eye.w, self.eye.h, b)
    def last_change(self, act, most=6.0):
        """From the press of the button to the last change inside the window, and the first one."""
        b = self.eye.look(); act(); t = now(); first = last = None; n = 0
        while now() - t < most:
            c = self.eye.look()
            if c != b: b = c; last = (now() - t) * 1000; first = first or last; n += 1
        return first, last, n
    def end(self):
        self.on = False; subprocess.run(["taskkill", "/F", "/PID", str(self.p.pid)], capture_output=True)
        try: self.p.wait(20)
        except subprocess.TimeoutExpired: say("did not end")
        hasattr(self, "eye") and self.eye.close(); time.sleep(1)
row = lambda i: (480, 190 + 96 * i)
def seen(sql="SELECT count(*) FROM messages WHERE body_state = 'cached'"): return (made.ask(sql) or [(0,)])[0][0]
HIDDEN = 8 if SHORT else float(E.get("HIDDEN", "75")); FRAMES = {}
def way(b): return b.partition("+")[2]
def same(a, b, x0, x1, y0=60):
    """The share of sampled pixels of a part of the window that are alike."""
    cw = 1320; n = hit = 0
    for y in range(y0, 790, 5):
        for x in range(x0, x1, 5): o = (y * cw + x) * 4; n += 1; hit += a[o:o + 3] == b[o:o + 3]
    return hit / n
def in_ram(a): m = p.PMC(cb=ctypes.sizeof(p.PMC)); p.ps.GetProcessMemoryInfo(a.h, ctypes.byref(m), m.cb); return round(m.ws / 1e6, 1)
def shut(a, rnd, name, wait=None):
    """Closes the window and waits. What the app has in RAM meanwhile, twice a second, goes out at each change of 0.5 MB or more."""
    a.hwnd = p.window(a.p.pid)[0]; t = now(); u.PostMessageW(a.hwnd, 0x10, 0, 0); seen_ = []   # a window that came back has a new handle
    while now() - t < (wait or HIDDEN):
        m = in_ram(a)
        if not seen_ or abs(m - seen_[-1][1]) >= .5: seen_.append((round(now() - t, 1), m))
        time.sleep(.5)
    a.alive()
    if p.window(a.p.pid)[0]: BAD.append(f"{a.b}, {rnd}, {name}: the window is still there after closing")
    ROWS.append(dict(build=a.b, round=rnd, series=name, ram=seen_)); say(a.b, rnd, name, "RAM", seen_)
def back(b, rnd):
    def go(a):
        a.until(8 if SHORT else 14); a.click(*row(2 if WHAT == "photo" else 3)); a.away(); time.sleep(4 if SHORT else 8); a.settle(.2, 6, 1); before = a.eye.look(); a.note("open", rnd)
        shut(a, rnd, "closed")
        if p.window(a.p.pid)[0]: BAD.append(f"{b}, {rnd}: the window is still there after closing")
        a.note("closed", rnd, False); cpu0 = p.cpu(a.h); frames = [(0.0, a.eye.look())]; seen_at = None
        t = now(); s = subprocess.Popen([BUILDS[b]], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        while now() - t < 3.5:
            if seen_at is None and p.window(a.p.pid)[0]: seen_at = (now() - t) * 1000
            c = a.eye.look()
            if c != frames[-1][1]: frames.append(((now() - t) * 1000, c))
        cpu = p.cpu(a.h) - cpu0
        if seen_at is None: BAD.append(f"{b}, {rnd}: did not come back"); return
        marks = {}
        for at, px in frames[1:]:
            l, m = same(before, px, 250, 690), same(before, px, 720, 1310)
            if l > .97: marks.setdefault("list", at)
            if m > .97: marks.setdefault("message", at)
            say("     ", f"{at:7.1f} list {l:.3f} message {m:.3f}")
        if len(marks) < 2: BAD.append(f"{b}, {rnd}: the window didn't come back as it was, {marks}")
        if rnd == 1:
            png(OUT / f"before-{b}.png", 1320, 800, before)
            for i, (at, px) in enumerate(frames[1:9]): png(OUT / f"back-{b}-{i}-{at:.0f}ms.png", 1320, 800, px)
        ROWS.append(dict(build=b, round=rnd, click="back", window=seen_at, cpu=cpu, pictures=len(frames) - 1, **marks)); say(b, rnd, "back", ROWS[-1]); time.sleep(5); a.note("back", rnd, False)
        if s.poll() is None: BAD.append(f"{b}, {rnd}: the second start still runs")
        if rnd <= 3:
            shut(a, rnd, "closed again"); made_deliver(1); time.sleep(15); n = seen("SELECT count(*) FROM messages WHERE subject LIKE 'Arrived while hidden%'")
            if n != 1: BAD.append(f"{b}, {rnd}: {n} of 1 mails arrived")
            a.note("closed, after a mail", rnd, False)
    yield "back", go

p.screen(W, H); u.SystemParametersInfoW(20, 0, "", 3); say("processors", os.cpu_count(), BUILDS); clear(); shutil.rmtree(KEEP, ignore_errors=True); made_deliver = undo = None
WAYS = dict(BUILDS); BUILDS = {x.partition("+")[0]: y for x, y in WAYS.items()}
for b in list(BUILDS):
    try:
        clear(); CACHE.mkdir(parents=True, exist_ok=True); (CACHE / "update-check.json").write_text(json.dumps({"checked_at": int(time.time() * 1000), "newest": None, "dismissed": None})); a = App(b, True); end = now() + 60
        while not made.ask("SELECT 1 FROM labels") and now() < end: time.sleep(.3)
        time.sleep(3); a.place(); png(OUT / f"welcome-{b}.png", a.eye.w, a.eye.h, a.eye.look()); a.end(); made.add_account(DATA / "flectar-mail.db"); made.contacts(DATA / "flectar-mail.db"); p.password(json.loads((DATA / "keyring.json").read_text())["service"], "1:password", made.WORD)
        if not made_deliver: made_deliver, undo = made.mailbox()
        a = App(b, True); end = now() + 240; n = 0
        while n < made.COUNT and now() < end: time.sleep(1); n = seen()
        say(b, "mails here:", n, "of", made.COUNT, made.ask("SELECT sync_state, sync_error FROM accounts"), made.ask("PRAGMA user_version")); time.sleep(12); a.end(); (DATA / "tabs.json").unlink(missing_ok=True); shutil.copytree(DATA, KEEP / b / "data"); shutil.copytree(CACHE, KEEP / b / "cache")
        if n < made.COUNT: BAD.append(f"{b}: only {n} mails fetched")
    except Exception as e: traceback.print_exc(); BAD.append(f"{b}: could not be prepared, {e!r}"); p.picture(OUT / f"failed-prepare-{b}.png"); BUILDS.pop(b)
BUILDS = {x: y for x, y in WAYS.items() if x.partition("+")[0] in BUILDS}
if not BUILDS: print(*BAD, sep="\n"); sys.exit(1)
names = list(BUILDS); order = lambda i: names[i % len(names):] + names[:i % len(names)]
if SHORT: ROUNDS = 1
for i in range(1, ROUNDS + 1):
    for b in order(i):
        state, go = next(back(b, i)); a = None
        try: os.environ["FLECTAR_BACK"] = way(b); fresh(b); undo(); a = App(b); a.place(); go(a)
        except Exception as e: traceback.print_exc(); BAD.append(f"{b}, round {i}: {e!r}"); p.picture(OUT / f"failed-{b}-{i}.png")
        finally:
            if a: [(BAD if "panic" in l else SAID).append(f"{b}, round {i}: {l[:300]}") for l in a.lines if not l.startswith("BACK")]; a.end()
        (OUT / "rows.json").write_text(json.dumps(ROWS))
med = lambda v: f"{statistics.median(v):.2f} ({min(v):.2f} to {max(v):.2f}, {len(v)})" if v else "none"
def table(of, keys):
    for x in dict.fromkeys(r[of] for r in ROWS if of in r):
        for key_ in keys:
            if any(r.get(of) == x and r.get(key_) is not None for r in ROWS): print(f"{x:24} {key_:12} " + " | ".join(f"{b} {med([r[key_] for r in ROWS if r.get(of) == x and r['build'] == b and r.get(key_) is not None])}" for b in names))
print("\n== median (lowest to highest, how many)"); table("state", ("own", "private", "highest", "ws")); table("click", ("window", "list", "message", "cpu", "pictures")); table("rest", ("wakeups_a_second", "processor_ms", "threads"))
print("\n== pixels that differ: between rounds of one build, then between the builds in round 1")
for s, v in SHOTS.items():
    print(f"{s:24}", {b: [differ(v[b, 1], v[b, r]) for r in range(2, ROUNDS + 1) if (b, r) in v] for b in names if (b, 1) in v}, {f"{x}/{y}": differ(v[x, 1], v[y, 1]) for j, x in enumerate(names) for y in names[j + 1:] if (x, 1) in v and (y, 1) in v})
print("\n== warnings of the app:", *dict.fromkeys(SAID or ["none"]), sep="\n   "); print("\n== what went wrong:", *(BAD or ["nothing"]), sep="\n   "); clear(); shutil.rmtree(KEEP, ignore_errors=True); sys.exit(1 if BAD else 0)
