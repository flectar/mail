"""win-states.py WHAT OUT LABEL=EXE... : builds against each other on Windows, in turns on one machine, each start from the same store of its own.
WHAT: mail (list, newsletter, one and four phone photos) | views (contacts, after a search, a new letter, the tray after three new mails and back) | times (start with
everything cached, photo and folder from the click to the last change) | rest-list | rest-tray (wakeups and processor time over five minutes). ROUNDS, REST (seconds) and SHORT=1 (a trial).
Memory: private bytes (committed) and the own part of the working set, in MB of 10^6. "highest" is the highest of the private bytes, read every 5 ms from the action on."""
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
    clear(); shutil.copytree(KEEP / b / "data", DATA); shutil.copytree(KEEP / b / "cache", CACHE); (CACHE / "update-check.json").write_text(json.dumps({"checked_at": int(time.time() * 1000), "newest": None, "dismissed": None}))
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
row = lambda i: (480, 190 + 96 * i)   # 0 a usual message, 1 four photos, 2 one photo, 3 the newsletter, 4 and on usual mail
CALM = 8 if SHORT else 45; START = 12 if SHORT else 25
def seen(sql="SELECT count(*) FROM messages WHERE body_state = 'cached'"): return (made.ask(sql) or [(0,)])[0][0]

def mail(b, rnd):
    for state, act in (("list", None), ("newsletter", 3), ("one photo", 2), ("four photos", 1)):
        def go(a, state=state, act=act):
            a.until(START); a.top = 0
            if act is not None: a.click(*row(act)); a.away()
            time.sleep(CALM); a.note(state, rnd)
        yield state, go
def views(b, rnd):
    def people(a): a.until(START); a.top = 0; a.click(28, 244); a.away(); time.sleep(CALM / 3); a.note("contacts", rnd); a.bottom(480, 500); a.away(); time.sleep(CALM); a.note("contacts at the end", rnd)
    def search(a): a.until(START); a.top = 0; a.click(450, 76); typ("invoice"); a.settle(1); a.click(*row(0)); a.shot("search", rnd); a.click(450, 76); key(0x11, True); tap(ord("A")); key(0x11, False); tap(8); tap(0x1B); a.away(); time.sleep(CALM); a.note("after a search", rnd)
    def letter(a): a.until(START); a.top = 0; a.click(170, 77); time.sleep(1.5); a.click(660, 232); typ("plans"); a.click(660, 500); typ("hello ana\nhere is the plan"); a.away(); time.sleep(CALM); a.note("new letter", rnd)
    def tray(a):
        a.until(START); a.click(*row(3)); a.away(); time.sleep(5); u.PostMessageW(a.hwnd, 0x10, 0, 0); time.sleep(CALM / 2); a.alive()
        if p.window(a.p.pid)[0]: BAD.append(f"{b}: the window is still there after closing")
        a.note("tray", rnd, False)
        for i in range(3): made_deliver(i); time.sleep(5)
        time.sleep(CALM); n = seen("SELECT count(*) FROM messages WHERE subject LIKE 'Arrived while hidden%'"); a.note("tray after three mails", rnd, False)
        if n != 3: BAD.append(f"{b}: {n} of 3 mails arrived in the tray")
        s = subprocess.Popen([BUILDS[b]], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); end = now() + 15
        while not p.window(a.p.pid)[0] and now() < end: time.sleep(.05)
        if not p.window(a.p.pid)[0]: BAD.append(f"{b}: did not come back from the tray"); return
        time.sleep(CALM / 3); a.note("back from the tray", rnd); s.poll() is None and BAD.append(f"{b}: the second start still runs")
    for x in (("contacts", people), ("after a search", search), ("new letter", letter), ("tray", tray)): yield x
def times(b, rnd):
    def clicks(a):
        a.until(10); a.click(*row(4)); a.settle(2)
        def press(x, y): a.at(x, y); time.sleep(.4); return lambda: (mouse(2), mouse(4))
        for name, at in (("one photo", row(2)), ("four photos", row(1)), ("newsletter", row(3)), ("folder", (144, 306)), ("folder back", (144, 204)), ("folder again", (144, 306))):
            f = a.last_change(press(*at)); time.sleep(.3); ROWS.append(dict(build=b, round=rnd, click=name, first=f[0], last=f[1], pictures=f[2])); say(b, rnd, name, f); name in ("one photo", "four photos", "folder") and a.shot("time " + name, rnd); a.click(*row(4)) if name in ("one photo", "four photos") else None; time.sleep(1)
    yield "clicks", clicks
def rest(kind):
    def steps(b, rnd):
        def go(a):
            a.until(START)
            if kind == "tray": u.PostMessageW(a.hwnd, 0x10, 0, 0)
            a.until(START + (10 if SHORT else 40)); r = p.rest(a.h, a.p.pid, REST); a.alive(); ROWS.append(dict(build=b, round=rnd, rest=kind, **r)); say(b, rnd, "rest", kind, json.dumps(r)[:900])
        yield kind, go
    return steps
def plain(b, seconds=2.5):
    """A start as anybody would. When the window is there, and when the list stands (the last change on the screen). The store and the program are cached."""
    global PLACE
    eye = Eye(*(PLACE or (0, 0, W, H - 60))); before = last = eye.look(); s = now(); q = subprocess.Popen([BUILDS[b]], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); h = k.OpenProcess(0x1F0FFF, False, q.pid); r = {}; hw = None
    while now() - s < seconds:
        if not hw:
            hw, size = p.window(q.pid)
            if hw: r["window"] = (now() - s) * 1000
        a = eye.look()
        if a != last: last = a; t = (now() - s) * 1000; r.setdefault("first", t); r["stands"] = t; r["cpu"] = p.cpu(h)
    if PLACE is None and hw: o = w.POINT(0, 0); u.ClientToScreen(hw, ctypes.byref(o)); PLACE = (o.x, o.y, *size); say("the window at", PLACE)
    eye.close(); subprocess.run(["taskkill", "/F", "/PID", str(q.pid)], capture_output=True); q.wait(20); time.sleep(.8); return r

p.screen(W, H); u.SystemParametersInfoW(20, 0, "", 3); say("processors", os.cpu_count(), BUILDS); clear(); shutil.rmtree(KEEP, ignore_errors=True); made_deliver = undo = None; PLACE = None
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
names = list(BUILDS); order = lambda i: names[i % len(names):] + names[:i % len(names)]
if WHAT == "times":
    for b in names: fresh(b); plain(b)
    for i in range(3 if SHORT else 20):
        for b in order(i): fresh(b); plain(b) if False else None; r = plain(b); ROWS.append(dict(build=b, round=i + 1, click="start", **r))
STEPS = {"mail": mail, "views": views, "times": times, "rest-list": rest("list"), "rest-tray": rest("tray")}[WHAT]
for i in range(1, (ROUNDS if WHAT != "times" else 2 if SHORT else 8) + 1):
    for s in range(len(list(STEPS(names[0], i)))):
        for b in order(i + s):
            state, go = list(STEPS(b, i))[s]; a = None
            try: fresh(b); undo(); a = App(b); a.place(); go(a)
            except Exception as e: traceback.print_exc(); BAD.append(f"{b}, round {i}, {state}: {e!r}"); p.picture(OUT / f"failed-{state}-{b}-{i}.png".replace(" ", "-"))
            finally:
                if a: [(BAD if "panic" in l else SAID).append(f"{b}, round {i}, {state}: {l[:300]}") for l in a.lines]; a.end()
            (OUT / "rows.json").write_text(json.dumps(ROWS))
med = lambda v: f"{statistics.median(v):.2f} ({min(v):.2f} to {max(v):.2f}, {len(v)})" if v else "none"
def table(of, keys):
    for x in dict.fromkeys(r[of] for r in ROWS if of in r):
        for key_ in keys:
            if any(r.get(of) == x and r.get(key_) is not None for r in ROWS): print(f"{x:24} {key_:12} " + " | ".join(f"{b} {med([r[key_] for r in ROWS if r.get(of) == x and r['build'] == b and r.get(key_) is not None])}" for b in names))
print("\n== median (lowest to highest, how many)"); table("state", ("own", "private", "highest", "ws")); table("click", ("window", "first", "stands", "last", "cpu", "pictures")); table("rest", ("wakeups_a_second", "processor_ms", "threads"))
print("\n== pixels that differ: between rounds of one build, then between the builds in round 1")
for s, v in SHOTS.items():
    print(f"{s:24}", {b: [differ(v[b, 1], v[b, r]) for r in range(2, ROUNDS + 1) if (b, r) in v] for b in names if (b, 1) in v}, {f"{x}/{y}": differ(v[x, 1], v[y, 1]) for j, x in enumerate(names) for y in names[j + 1:] if (x, 1) in v and (y, 1) in v})
print("\n== warnings of the app:", *dict.fromkeys(SAID or ["none"]), sep="\n   "); print("\n== what went wrong:", *(BAD or ["nothing"]), sep="\n   "); clear(); shutil.rmtree(KEEP, ignore_errors=True); sys.exit(1 if BAD else 0)
