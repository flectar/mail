"""mac-states.py WHAT OUT LABEL=APP... : builds against each other on a Mac, in turns on one machine, each start from the same store of its own. The parts and options are those of win-states.py;
the tray is here the app without a window. Memory: the physical footprint, as Activity Monitor shows it, in MB of 10^6. "highest" is read every 5 ms from the action on."""
import ctypes, json, os, shutil, statistics, struct, subprocess, sys, threading, time, traceback, zlib
from pathlib import Path
HERE = Path(__file__).resolve().parent; sys.path.insert(0, str(HERE))
import made, macstat
WHAT, OUT = sys.argv[1], Path(sys.argv[2]).resolve(); OUT.mkdir(parents=True, exist_ok=True); BUILDS = {a.split("=", 1)[0]: Path(a.split("=", 1)[1]).resolve() for a in sys.argv[3:]}; E = os.environ
DATA, CACHE = Path.home() / "Library/Application Support/flectar-mail", Path.home() / "Library/Caches/flectar-mail"; KEEP = Path.home() / "states"; KEYS = Path.home() / "Library/Keychains/made.keychain-db"
SHORT = E.get("SHORT") == "1"; ROUNDS = int(E.get("ROUNDS", "3")); REST = float(E.get("REST", "300")); made.OUT, made.DATA, made.PHOTOS = OUT, DATA, HERE / "photos"
now = time.perf_counter; BEGAN = now(); ROWS = []; SHOTS = {}; BAD = []; SAID = []
def say(*a): print(f"{now() - BEGAN:6.1f}", *a, flush=True)
def sh(*c, limit=60):
    try: r = subprocess.run([str(x) for x in c], capture_output=True, text=True, timeout=limit); return (r.stdout + r.stderr).strip()
    except subprocess.TimeoutExpired: return f"{c[0]}: took too long"
def osa(s): return sh("osascript", "-e", s, limit=40)
# --- CoreGraphics: windows, the mouse, the keys and pictures
V, D_ = ctypes.c_void_p, ctypes.c_double; cf = ctypes.CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation"); cg = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
class PT(ctypes.Structure): _fields_ = [("x", D_), ("y", D_)]
class RECT(ctypes.Structure): _fields_ = [("x", D_), ("y", D_), ("w", D_), ("h", D_)]
for f, r, a in ((cg.CGWindowListCopyWindowInfo, V, [ctypes.c_uint32] * 2), (cf.CFArrayGetCount, ctypes.c_long, [V]), (cf.CFArrayGetValueAtIndex, V, [V, ctypes.c_long]), (cf.CFDictionaryGetValue, V, [V, V]), (cf.CFNumberGetValue, ctypes.c_bool, [V, ctypes.c_long, V]), (cf.CFRelease, None, [V]),
                (cg.CGRectMakeWithDictionaryRepresentation, ctypes.c_bool, [V, V]), (cg.CGEventCreateMouseEvent, V, [V, ctypes.c_uint32, PT, ctypes.c_uint32]), (cg.CGEventPost, None, [ctypes.c_uint32, V]), (cg.CGEventCreateKeyboardEvent, V, [V, ctypes.c_uint16, ctypes.c_bool]),
                (cg.CGEventSetFlags, None, [V, ctypes.c_uint64]), (cg.CGEventSetIntegerValueField, None, [V, ctypes.c_uint32, ctypes.c_int64]), (cg.CGWindowListCreateImage, V, [RECT, ctypes.c_uint32, ctypes.c_uint32, ctypes.c_uint32]), (cg.CGImageGetDataProvider, V, [V]),
                (cg.CGDataProviderCopyData, V, [V]), (cf.CFDataGetLength, ctypes.c_long, [V]), (cf.CFDataGetBytePtr, V, [V]), (cg.CGImageGetWidth, ctypes.c_size_t, [V]), (cg.CGImageGetHeight, ctypes.c_size_t, [V]), (cg.CGImageGetBytesPerRow, ctypes.c_size_t, [V]), (cg.CGImageRelease, None, [V])): f.restype, f.argtypes = r, a
cg.CGEventCreateScrollWheelEvent.restype = V; OWNER, BOUNDS = V.in_dll(cg, "kCGWindowOwnerPID"), V.in_dll(cg, "kCGWindowBounds")
def window(pid):
    a = cg.CGWindowListCopyWindowInfo(1, 0); best = None
    for i in range(cf.CFArrayGetCount(a)):
        d = cf.CFArrayGetValueAtIndex(a, i); n = ctypes.c_int32(); cf.CFNumberGetValue(cf.CFDictionaryGetValue(d, OWNER), 3, ctypes.byref(n))
        if n.value != pid: continue
        r = RECT(); cg.CGRectMakeWithDictionaryRepresentation(cf.CFDictionaryGetValue(d, BOUNDS), ctypes.byref(r))
        if r.w * r.h > 10000 and (not best or r.w * r.h > best[2] * best[3]): best = (r.x, r.y, r.w, r.h)
    cf.CFRelease(a); return best
def post(e): cg.CGEventPost(0, e); cf.CFRelease(e)
def mouse(kind, x, y):
    e = cg.CGEventCreateMouseEvent(None, kind, PT(x, y), 0)
    if kind in (1, 2): cg.CGEventSetIntegerValueField(e, 1, 1)
    post(e)
KEYS_ = dict(zip("asdfhgzxcv", range(10))) | dict(b=11, q=12, w=13, e=14, r=15, y=16, t=17, o=31, u=32, i=34, p=35, l=37, j=38, k=40, n=45, m=46) | {" ": 49, "\n": 36, "back": 51, "esc": 53}
def tap(c, flags=0):
    for down in (True, False): e = cg.CGEventCreateKeyboardEvent(None, KEYS_[c], down); cg.CGEventSetFlags(e, flags); post(e); time.sleep(.03)
def typ(t): [tap(c) for c in t]
def look(r, crop=True):
    """The pixels of a part of the screen (BGRA) without the bytes that fill up the rows."""
    im = cg.CGWindowListCreateImage(RECT(*r), 1, 0, 0)
    if not im: raise RuntimeError("no picture of the screen")
    w, h, row = cg.CGImageGetWidth(im), cg.CGImageGetHeight(im), cg.CGImageGetBytesPerRow(im); d = cg.CGDataProviderCopyData(cg.CGImageGetDataProvider(im)); b = ctypes.string_at(cf.CFDataGetBytePtr(d), cf.CFDataGetLength(d)); cf.CFRelease(d); cg.CGImageRelease(im); return b, w, h, row
def differ(a, b):
    (p, w, h, r), (q, *s) = a, b
    if (w, h, r) != tuple(s): return "another size"
    return 0 if p == q else sum(p[y * r + x:y * r + x + 3] != q[y * r + x:y * r + x + 3] for y in range(h) if p[y * r:y * r + w * 4] != q[y * r:y * r + w * 4] for x in range(0, w * 4, 4))
def changed(a, b):
    """The rectangle around what differs: x, y, width, height."""
    (p, w, h, r), (q, *s) = a, b
    if (w, h, r) != tuple(s): return [0, 0, w, h]
    left, right, rows = w, 0, [y for y in range(h) if p[y * r:y * r + w * 4] != q[y * r:y * r + w * 4]]
    for y in rows:
        d = int.from_bytes(p[y * r:y * r + w * 4], "little") ^ int.from_bytes(q[y * r:y * r + w * 4], "little")
        left, right = min(left, ((d & -d).bit_length() - 1) // 32), max(right, (d.bit_length() - 1) // 32 + 1)
    return [left, rows[0], right - left, rows[-1] + 1 - rows[0]] if rows else [0, 0, 0, 0]
def png(file, pic):
    b, w, h, row = pic; rows = bytearray(); part = lambda n, x: struct.pack(">I", len(x)) + n + x + struct.pack(">I", zlib.crc32(n + x))
    for y in range(h): l = b[y * row:y * row + w * 4]; o = bytearray(w * 3); o[0::3], o[1::3], o[2::3] = l[2::4], l[1::4], l[0::4]; rows += b"\0" + o
    Path(file).write_bytes(b"\x89PNG\r\n\x1a\n" + part(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + part(b"IDAT", zlib.compress(bytes(rows), 6)) + part(b"IEND", b""))
# --- keychain and store
def keychain():
    for c in (("create-keychain", "-p", made.WORD, KEYS), ("set-keychain-settings", KEYS), ("list-keychains", "-d", "user", "-s", KEYS), ("default-keychain", "-s", KEYS), ("unlock-keychain", "-p", made.WORD, KEYS)): r = sh("security", *c); r and say("security", c[0], r[:200])
def password(app, service, account):
    facts = dict(l.split("=", 1) for l in reversed(sh("codesign", "-dvvv", app).splitlines()) if "=" in l); team = facts.get("TeamIdentifier", "not set"); reader = f"teamid:{team}" if team != "not set" else f"cdhash:{facts['CDHash'].lower()}"
    for c in (("add-generic-password", "-s", service, "-a", account, "-w", made.WORD, "-A", KEYS), ("set-generic-password-partition-list", "-S", f"apple-tool:,apple:,{reader}", "-s", service, "-a", account, "-k", made.WORD, KEYS)):
        r = subprocess.run(["security", *map(str, c)], capture_output=True, text=True, timeout=60); r.returncode and say("security", c[0], r.stderr[:300])
def clear():
    for d in (DATA, CACHE): shutil.rmtree(d, ignore_errors=True)
def looked(): CACHE.mkdir(parents=True, exist_ok=True); (CACHE / "update-check.json").write_text(json.dumps({"checked_at": int(time.time() * 1000), "newest": None, "dismissed": None}))
def fresh(b): clear(); shutil.copytree(KEEP / b.partition("+")[0] / "data", DATA); shutil.copytree(KEEP / b.partition("+")[0] / "cache", CACHE); looked()
WANT = (0.0, 30.0, 1000.0, 684.0)
class App:
    def __init__(self, b, quick=False, env=None):
        self.b = b; self.t0 = now(); self.lines = []; self.top = 0; self.on = True; self.p = subprocess.Popen([str(BUILDS[b] / "Contents/MacOS/flectar-mail")], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, env=dict(os.environ, FLECTAR_BACK=b.partition("+")[2], **(env or {})))
        def read():
            for l in iter(self.p.stderr.readline, b""):
                t = l.decode("utf-8", "replace").rstrip()
                self.lines.append(t)
        threading.Thread(target=read, daemon=True).start()
        def high():
            while self.on and self.p.poll() is None: self.top = max(self.top, self.memory()); time.sleep(.005)
        if not quick: threading.Thread(target=high, daemon=True).start()
        end = now() + 60; r = None
        while not r and now() < end and self.p.poll() is None: time.sleep(.02); r = window(self.p.pid)
        if not r: raise RuntimeError(f"{b}: no window, ended with {self.p.poll()}")
        self.who = f"(first process whose unix id is {self.p.pid})"
    def memory(self): r = macstat.rusage(self.p.pid); return r["footprint_mib"] * 1.048576 if r else 0
    def place(self, change=False):
        time.sleep(1.5)
        if change or window(self.p.pid)[2:] != WANT[2:]:
            if not change: say(self.b, "has another size:", window(self.p.pid))
            osa(f'tell application "System Events" to set position of window 1 of {self.who} to {{0, 30}}'); osa(f'tell application "System Events" to set size of window 1 of {self.who} to {{1000, 684}}'); time.sleep(1)
        osa(f'tell application "System Events" to set frontmost of {self.who} to true'); self.r = window(self.p.pid); time.sleep(.3); self.click(560, 15); self.away()
    def at(self, x, y): mouse(5, self.r[0] + x, self.r[1] + y + 8)
    def away(self): mouse(5, 1015, 760); time.sleep(.1)
    def look(self): return look(self.r)
    def settle(self, least=.4, most=6, quiet=.7):
        time.sleep(least); b = self.look(); q = now(); end = now() + most
        while now() < end and now() - q < quiet:
            time.sleep(.05); n = self.look()
            if n != b: b, q = n, now()
        return b
    def press(self, x, y): X, Y = self.r[0] + x, self.r[1] + y + 8; mouse(1, X, Y); mouse(2, X, Y)
    def click(self, x, y): self.at(x, y); time.sleep(.08); self.press(x, y); self.settle()
    def wheel(self, x, y, n):
        self.at(x, y)
        for _ in range(n): post(cg.CGEventCreateScrollWheelEvent(None, ctypes.c_uint32(1), ctypes.c_uint32(1), ctypes.c_int32(-3))); time.sleep(.02)
    def bottom(self, x, y):
        last, same = None, 0
        for i in range(200):
            self.wheel(x, y, 20); b = self.settle(.15, 3, .25); same = same + 1 if b == last else 0; last = b
            if same == 3: say(self.b, "at the end after", i + 1, "rounds"); return
        BAD.append(f"{self.b}: did not reach the end of the list")
    def until(self, s): time.sleep(max(0, self.t0 + s - now()))
    def alive(self):
        if self.p.poll() is not None: raise RuntimeError(f"{self.b} ENDED BY ITSELF with {self.p.returncode}")
    def note(self, state, rnd, picture=True):
        self.alive(); high = self.top; q = dict(build=self.b, round=rnd, state=state, footprint=round(self.memory(), 2), highest=round(high, 2)); ROWS.append(q); say(json.dumps(q)); picture and self.shot(state, rnd)
        if rnd == 1: (OUT / f"{state}-{self.b}-footprint.txt".replace(" ", "-")).write_text(sh("sudo", "footprint", "-p", self.p.pid))
        self.top = 0
    def shot(self, state, rnd):
        b = self.look(); SHOTS.setdefault(state, {})[self.b, rnd] = b
        if rnd == 1 or SHORT: png(OUT / f"{state}-{self.b}-{rnd}.png".replace(" ", "-"), b)
    def last_change(self, act, most=6.0):
        b = self.look(); act(); t = now(); first = last = None; n = 0
        while now() - t < most:
            c = self.look()
            if c != b: b = c; last = (now() - t) * 1000; first = first or last; n += 1
        return first, last, n
    def recorded(self, act, most=2.6):
        """Every picture of the window from the press on: when it came, and the part that changed. And the processor time the app took."""
        cpu = macstat.rusage(self.p.pid)["cpu_s"]; b = self.look(); all_ = [(0, b)]; act(); t = now(); looks = 0
        while now() - t < most:
            c = self.look(); looks += 1
            if c != b: b = c; all_.append(((now() - t) * 1000, c))
        cpu = (macstat.rusage(self.p.pid)["cpu_s"] - cpu) * 1000
        return dict(times=[[round(y[0], 1), *changed(x[1], y[1])] for x, y in zip(all_, all_[1:])], looks=looks, cpu=round(cpu, 1))
    def end(self): self.on = False; self.p.kill(); self.p.wait(20); time.sleep(1)
row = lambda i: (480, 190 + 96 * i)   # 0 a usual message, 1 four photos, 2 one photo, 3 the newsletter, 4 and on usual mail
CLICKS, HIDDEN = int(E.get("CLICKS", "3")), float(E.get("HIDDEN", "75")); UNFOLD = tuple(map(int, E.get("UNFOLD", "81,70").split(",")))
CALM = 8 if SHORT else 45; START = 12 if SHORT else 25
def seen(sql="SELECT count(*) FROM messages WHERE body_state = 'cached'"): return (made.ask(sql) or [(0,)])[0][0]
def close(a):
    a.at(26, 18); time.sleep(.3); a.press(26, 18); time.sleep(1); a.away()
    if window(a.p.pid): BAD.append(f"{a.b}: the window is still there after a click on its close button")
def mail(b, rnd):
    for state, act in (("list", None), ("newsletter", 3), ("one photo", 2), ("four photos", 1)):
        def go(a, state=state, act=act):
            a.until(START); a.top = 0
            if act is not None: a.click(*row(act)); a.away()
            time.sleep(CALM); a.note(state, rnd)
        yield state, go
def views(b, rnd):
    def people(a): a.until(START); a.top = 0; a.click(28, 244); a.away(); time.sleep(CALM / 3); a.note("contacts", rnd); a.bottom(480, 500); a.away(); time.sleep(CALM); a.note("contacts at the end", rnd)
    def search(a): a.until(START); a.top = 0; a.click(450, 76); typ("invoice"); a.settle(1); a.click(*row(0)); a.shot("search", rnd); a.click(450, 76); tap("a", 0x100000); tap("back"); tap("esc"); a.away(); time.sleep(CALM); a.note("after a search", rnd)
    def letter(a): a.until(START); a.top = 0; a.click(170, 77); time.sleep(1.5); a.shot("new letter, empty", rnd); a.click(500, 234); typ("plans"); a.click(500, 420); typ("hello ana\nhere is the plan"); a.away(); time.sleep(CALM); a.note("new letter", rnd)
    def closed(a):
        a.until(START); a.click(*row(3)); a.away(); time.sleep(5); close(a); time.sleep(CALM / 2); a.note("closed", rnd, False)
        for i in range(3): deliver(i); time.sleep(5)
        time.sleep(CALM); n = seen("SELECT count(*) FROM messages WHERE subject LIKE 'Arrived while hidden%'"); a.note("closed after three mails", rnd, False)
        if n != 3: BAD.append(f"{b}: {n} of 3 mails arrived without a window")
        sh("open", BUILDS[b]); end = now() + 15
        while not window(a.p.pid) and now() < end: time.sleep(.05)
        if not window(a.p.pid): BAD.append(f"{b}: the window did not come back"); return
        time.sleep(CALM / 3); a.note("back", rnd)
    for x in (("contacts", people), ("after a search", search), ("new letter", letter), ("closed", closed)): yield x
def times(b, rnd):
    def clicks(a):
        a.until(10); a.click(*row(4)); a.settle(2)
        for name, at in (("one photo", row(2)), ("four photos", row(1)), ("newsletter", row(3)), ("folder", (144, 306)), ("folder back", (144, 204)), ("folder again", (144, 306))):
            a.at(*at); time.sleep(.4); f = a.last_change(lambda: a.press(*at)); time.sleep(.3); ROWS.append(dict(build=b, round=rnd, click=name, first=f[0], last=f[1], pictures=f[2])); say(b, rnd, name, f)
            if name in ("one photo", "four photos", "folder"): a.shot("time " + name, rnd)
            if name in ("one photo", "four photos"): a.click(*row(4))
            time.sleep(1)
    yield "clicks", clicks
def rest(kind):
    def steps(b, rnd):
        def go(a):
            a.until(START)
            if kind == "closed": close(a)
            a.until(START + (10 if SHORT else 40)); p, s = macstat.rusage(a.p.pid), now(); time.sleep(REST); q = macstat.rusage(a.p.pid); s = now() - s; a.alive()
            r = dict(build=b, round=rnd, rest=kind, seconds=round(s, 1), processor_ms=round((q["cpu_s"] - p["cpu_s"]) * 1000, 1), wakeups_a_second=round((q["wakeups"] - p["wakeups"]) / s, 3)); ROWS.append(r); say(json.dumps(r))
        yield kind, go
    return steps
APP = (0.0, 30.0, 1000.0, 670.0)   # without the lowest 14 rows, where the app's own icon in the Dock comes up
def plain(b, seconds=1.8, keep=None):
    """A start as anybody would. Every picture of the window with its time and what changed, and the last change of the list (200 x 250 at 380, 150 in the window) and of the window.
    The store and the program are cached. Until 1 January the Dock's bouncing icon was in the picture and was taken for the list."""
    before = last = look(APP); pics = []; s = now(); q = subprocess.Popen([str(BUILDS[b] / "Contents/MacOS/flectar-mail")], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); r = {}; w = None
    while now() - s < seconds:
        if not w and (w := window(q.pid)): r["window"] = (now() - s) * 1000
        a = look(APP)
        if a != last: last = a; pics.append(((now() - s) * 1000, a, macstat.rusage(q.pid)["cpu_s"] * 1000))
    w = window(q.pid) or w; q.kill(); q.wait(20); time.sleep(2); r["at"] = w; old = before; r["times"] = []
    for i, (t, a, c) in enumerate(pics): r["times"].append([round(t, 1), *changed(old, a), round(c, 1)]); keep and png(OUT / f"{keep}-{i:02}-{round(t):04}.png", a); old = a
    if w:
        x0, y0 = int(w[0] + 380 - APP[0]), int(w[1] + 150 - APP[1]); cut = lambda p: [p[0][y * p[3] + x0 * 4:y * p[3] + (x0 + 200) * 4] for y in range(y0, y0 + 250)]; old = cut(before)
        for t, a, c in pics:
            n = cut(a)
            if n != old: old = n; r["list"], r["cpu"] = t, c; r["list_pictures"] = r.get("list_pictures", 0) + 1
    big = [x for x in r["times"] if x[3] > 800 and x[4] > 500]
    if big: r["first"] = big[0][0]
    if r["times"]: r["whole"] = r["times"][-1][0]
    r["pictures"] = len(r["times"]); return r

say(sh("sw_vers").replace("\n", " "), sh("sysctl", "-n", "hw.model", "hw.ncpu", "hw.memsize").replace("\n", " "), BUILDS); sh("sudo", "mdutil", "-a", "-i", "off"); sh("defaults", "write", "com.apple.dock", "launchanim", "-bool", "false"); sh("killall", "Dock"); time.sleep(4); say("the Dock's icons bounce:", sh("defaults", "read", "com.apple.dock", "launchanim")); keychain(); clear(); shutil.rmtree(KEEP, ignore_errors=True); deliver = undo = None; mouse(5, 1015, 760)
WAYS = dict(BUILDS); BUILDS = {x.partition("+")[0]: y for x, y in WAYS.items()}
for b in list(BUILDS):
    try:
        clear(); looked(); a = App(b, True); end = now() + 60
        while not made.ask("SELECT 1 FROM labels") and now() < end: time.sleep(.3)
        time.sleep(3); a.place(True); png(OUT / f"welcome-{b}.png", a.look()); a.end(); made.add_account(DATA / "flectar-mail.db"); made.contacts(DATA / "flectar-mail.db"); password(BUILDS[b], json.loads((DATA / "keyring.json").read_text())["service"], "1:password")
        if not deliver: deliver, undo = made.mailbox()
        a = App(b, True); end = now() + 240; n = 0; a.place(True)
        while n < made.COUNT and now() < end: time.sleep(1); n = seen()
        time.sleep(12); say(b, "mails here:", n, "of", made.COUNT, made.ask("SELECT sync_state, sync_error FROM accounts"), made.ask("PRAGMA user_version"), "window", window(a.p.pid)); a.end(); (DATA / "tabs.json").unlink(missing_ok=True); shutil.copytree(DATA, KEEP / b / "data", ignore=shutil.ignore_patterns("*.sock")); shutil.copytree(CACHE, KEEP / b / "cache")
        if n < made.COUNT: BAD.append(f"{b}: only {n} mails fetched")
    except Exception as e: traceback.print_exc(); BAD.append(f"{b}: could not be prepared, {e!r}"); sh("screencapture", "-x", OUT / f"failed-prepare-{b}.png"); BUILDS.pop(b)
BUILDS = {x: y for x, y in WAYS.items() if x.partition("+")[0] in BUILDS}
names = list(BUILDS); order = lambda i: names[i % len(names):] + names[:i % len(names)]
if WHAT == "clicks":
    for b in names: fresh(b); plain(b)
    for i in range(40):
        for b in order(i): fresh(b); ROWS.append(dict(build=b, round=i + 1, click="start", **plain(b)))
KEYS_.update({"end": 119, "down": 125, "home": 115})
def snap(a, state, rnd):
    a.away(); time.sleep(CALM); a.note(state, rnd)
def key(b, rnd):
    def in_list(a): a.until(START); snap(a, "list", rnd); tap("down"); snap(a, "list, one key", rnd)
    def search(a): a.until(START); a.click(450, 76); snap(a, "cursor in search", rnd); tap("i"); a.settle(1); snap(a, "search, one letter", rnd); tap("back"); tap("esc"); snap(a, "search left", rnd)
    def wheel(a): a.until(START); a.click(28, 244); snap(a, "contacts", rnd); a.bottom(480, 500); snap(a, "contacts, end by the wheel", rnd)
    def letter(a): a.until(START); a.click(170, 77); time.sleep(1.5); snap(a, "letter, empty", rnd)
    for x in (("key in the list", in_list), ("key in search", search), ("contacts by the wheel", wheel), ("letter", letter)): yield x
def pressed(a, b, rnd, name, at):
    a.at(*at); time.sleep(.5); f = a.recorded(lambda: a.press(*at)); c = f["times"]; ROWS.append(dict(build=b, round=rnd, click=name, first=c[0][0] if c else None, last=c[-1][0] if c else None, pictures=len(c), **f)); say(b, rnd, name, json.dumps(f))
def clicks(b, rnd):
    def go(a):
        a.until(12); pressed(a, b, rnd, "first, usual", row(4)); a.settle(2)
        for i in range(6):
            pressed(a, b, rnd, "newsletter", row(3)); pressed(a, b, rnd, "short letter", row(0))
            if rnd == 1 and i == 5: a.shot("short letter", rnd)
    yield "clicks", go
def firsts(b, rnd):
    def photo(a): a.until(START); pressed(a, b, rnd, "first, one photo", row(2)); a.shot("one photo", rnd); pressed(a, b, rnd, "second, usual", row(0)); pressed(a, b, rnd, "one photo again", row(2))
    def menu(a):
        a.until(START); a.away()
        for n, x in ((1, 75), (2, 165)):
            mouse(5, x, 11); time.sleep(.3); mouse(1, x, 11); mouse(2, x, 11); time.sleep(1); deliver(n); time.sleep(4); tap("esc"); time.sleep(1)
        a.alive(); pressed(a, b, rnd, "first, after a menu", row(4)); a.shot("after a menu", rnd)
    yield "photo", photo
    yield "menu", menu
ALOOK = lambda i: (420, 217 + 78 * i)   # the rows in the Apple-style look: 0 a usual message, 1 four photos, 2 one photo, 3 the newsletter
def film(r, act, most, name, keep=14):
    """Every picture of a part of the screen after ACT, kept as files. Says when each came and the colour in the middle of the sidebar."""
    b = look(r); act(); t = now(); pics = []
    while now() - t < most:
        c = look(r)
        if c != b: b = c; pics.append(((now() - t) * 1000, c))
    at = lambda p, x, y: list(p[0][y * p[3] + x * 4:y * p[3] + x * 4 + 3])[::-1]
    say("FILM", name, len(pics), json.dumps([[round(m), at(c, 120, 560), at(c, 232, 640)] for m, c in pics]))
    for i, (m, c) in enumerate(pics if len(pics) <= keep else pics[:keep - 2] + pics[-2:]): png(OUT / f"{name}-{i:02}-{round(m):05}.png", c)
def under(b, rnd):
    """The Apple-style look: what each step shows."""
    def go(a):
        n = f"{b}-{rnd}"; a.until(10); a.away(); png(OUT / f"{n}-1-start.png", a.look())
        film(a.r, lambda: (a.at(269, 70), time.sleep(.05), a.press(269, 70)), 2, f"{n}-2-fold", 30); a.away(); time.sleep(.5); png(OUT / f"{n}-2-folded.png", a.look())
        film(a.r, lambda: (a.at(*UNFOLD), time.sleep(.05), a.press(*UNFOLD)), 2, f"{n}-3-unfold", 30); a.away(); time.sleep(.5); png(OUT / f"{n}-3-unfolded.png", a.look())
        pressed(a, b, rnd, "first, usual", ALOOK(0)); a.shot("usual", rnd)
        for i in range(CLICKS): pressed(a, b, rnd, "newsletter", ALOOK(3)); i or a.shot("newsletter", rnd); pressed(a, b, rnd, "short letter", ALOOK(0))
        pressed(a, b, rnd, "one photo", ALOOK(2)); a.shot("one photo", rnd)
        close(a); time.sleep(HIDDEN); film(APP, lambda: sh("open", BUILDS[b]), 4, f"{n}-4-back"); a.r = window(a.p.pid); say("window back", a.r)
        if not a.r: BAD.append(f"{b}: the window did not come back"); return
        a.away(); time.sleep(1); png(OUT / f"{n}-4-back.png", a.look())
        film(a.r, lambda: (a.at(269, 70), time.sleep(.05), a.press(269, 70)), 2, f"{n}-5-fold-again", 8); a.away(); time.sleep(.5); png(OUT / f"{n}-5-folded-again.png", a.look())
        film(a.r, lambda: (a.at(*UNFOLD), time.sleep(.05), a.press(*UNFOLD)), 2, f"{n}-6-unfold-again", 8); a.away(); time.sleep(.5); png(OUT / f"{n}-6-unfolded-again.png", a.look()); a.alive()
    def hidden(a):
        n = f"{b}-{rnd}"; a.end(); undo(); fresh(b); db = __import__("sqlite3").connect(DATA / "flectar-mail.db"); v = json.loads(db.execute("SELECT value FROM app_settings WHERE key = 'settings'").fetchone()[0]); v["startInBackground"] = True
        db.execute("UPDATE app_settings SET value = ? WHERE key = 'settings'", (json.dumps(v),)); db.commit(); db.close(); log = open(OUT / f"{n}-background.log", "wb"); q = subprocess.Popen([str(BUILDS[b] / "Contents/MacOS/flectar-mail"), "--background"], stdin=subprocess.DEVNULL, stdout=log, stderr=log)
        try:
            time.sleep(20); w = window(q.pid); say("BACKGROUND", b, "window:", w, "ended:", q.poll()); w and BAD.append(f"{b}: a window after a start in the background"); png(OUT / f"{n}-7-background.png", look((0, 0, 1024, 768)))
            film(APP, lambda: sh("open", BUILDS[b]), 4, f"{n}-8-opened"); w = window(q.pid); say("opened from the background:", w, "ended:", q.poll()); png(OUT / f"{n}-8-opened.png", look((0, 0, 1024, 768)))
            if not w: BAD.append(f"{b}: no window after a start in the background")
        finally: q.kill(); q.wait(20)
    def cold(a):
        a.end(); fresh(b); q = []
        film(APP, lambda: q.append(subprocess.Popen([str(BUILDS[b] / "Contents/MacOS/flectar-mail")], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)), 3, f"{b}-{rnd}-0-cold", 20); q[0].kill(); q[0].wait(20)
    yield "look", go
    yield "cold", cold
    yield "background", hidden
def extra(b, rnd):
    def gpu(a):
        a.until(15); a.click(*row(4)); a.settle(2)
        for i in range(6): pressed(a, b, rnd, "GPU newsletter", row(3)); pressed(a, b, rnd, "GPU short letter", row(0))
        a.shot("GPU", rnd)
    def menu(a):
        a.until(START); a.away(); png(OUT / f"menu-{b}-0.png", look((0, 0, 1024, 768)))
        for n, x in ((1, 75), (2, 165)):
            mouse(5, x, 11); time.sleep(.3); mouse(1, x, 11); mouse(2, x, 11); time.sleep(1); before = look((330, 100, 660, 600)); png(OUT / f"menu-{b}-{n}a.png", look((0, 0, 1024, 768)))
            deliver(n); time.sleep(4); after = look((330, 100, 660, 600)); png(OUT / f"menu-{b}-{n}b.png", look((0, 0, 1024, 768))); say("MENU", b, n, "pixels changed while it was open:", differ(before, after), "mail in the store:", seen("SELECT count(*) FROM messages WHERE subject LIKE 'Arrived while hidden%'"))
            tap("esc"); time.sleep(1)
        a.alive(); pressed(a, b, rnd, "after a menu", row(4))
    gpu.env = {"FLECTAR_RENDERER": "gpu"}
    yield "GPU", gpu
    yield "menu", menu
LOOKS = os.environ.get("FLECTAR_LOOK") == "apple"; MSG = E.get("MSG", "photo")
# places in a picture of APP: the first two rows of the list, a line of the message, the photo
PLACES = {("photo", False): dict(list=(370, 155, 190, 95), text=(708, 320, 140, 24), photo=(725, 375, 230, 140)), ("photo", True): dict(list=(370, 155, 190, 95), text=(662, 272, 140, 22), photo=(685, 325, 270, 170)),
          ("news", False): dict(list=(370, 155, 190, 95), text=(724, 526, 135, 30)), ("news", True): dict(list=(370, 155, 190, 95), text=(678, 480, 135, 30))}[MSG, LOOKS]
def cut(p, r): x, y, w, h = r; return [p[0][j * p[3] + x * 4:j * p[3] + (x + w) * 4] for j in range(y, y + h)]
def colours(c): return len({bytes(l[i:i + 3]) for l in c for i in range(0, len(l), 4)})
def back(a, rnd, name, act, most=5):
    """The window comes back: every picture from ACT on, and when each place first had something in it and first looked as it does at the end."""
    b = look(APP); cpu = macstat.rusage(a.p.pid)["cpu_s"]; t = now(); act(); ran = (now() - t) * 1000; pics = []
    while now() - t < most:
        c = look(APP)
        if c != b: b = c; pics.append(((now() - t) * 1000, c))
    r = dict(build=a.b, round=rnd, back=name, pictures=len(pics), act=round(ran), cpu=round((macstat.rusage(a.p.pid)["cpu_s"] - cpu) * 1000)); r["first"] = round(pics[0][0]) if pics else None; r["last"] = round(pics[-1][0]) if pics else None
    for k, v in PLACES.items():
        cuts = [cut(c, v) for _, c in pics]; n = [colours(c) for c in cuts]; r[k + "_colours"] = n[:12]; r[k] = next((round(m) for (m, _), x in zip(pics, n) if x >= (300 if k == "photo" else 8)), None); same = len(cuts)
        while same and cuts[same - 1] == cuts[-1]: same -= 1
        r[k + "_final"] = round(pics[same][0]) if pics else None
    r["empty"] = None if r["list"] is None or r["first"] is None else r["list"] - r["first"]; r["times"] = [round(m) for m, _ in pics]; say("BACK", json.dumps(r)); ROWS.append(r)
    for i, (m, c) in enumerate(pics[:10]): png(OUT / f"{a.b}-{rnd}-{name}-{i:02}-{round(m):05}.png", c)
    if not window(a.p.pid): BAD.append(f"{a.b}: the window did not come back")
    elif r["list"] is None or r["text"] is None or ("photo" in PLACES and r["photo"] is None): BAD.append(f"{a.b}, {rnd}, {name}: a place never filled, look at the pictures")
    return r
def opened(a):
    i = 2 if MSG == "photo" else 3; a.until(12); a.click(*(ALOOK(i) if LOOKS else row(i))); a.settle(1.5); a.away(); time.sleep(2)
def returns(b, rnd):
    def go(a):
        opened(a); a.note(f"{MSG} open", rnd); close(a); time.sleep(HIDDEN); a.note(f"{MSG} closed", rnd, False); back(a, rnd, MSG, lambda: subprocess.Popen(["open", str(BUILDS[b])]))
        if os.environ.get("NEWMAIL") and rnd == 1 and MSG == "photo":
            time.sleep(1); close(a); time.sleep(HIDDEN / 2); deliver(7); time.sleep(HIDDEN / 2); n = seen("SELECT count(*) FROM messages WHERE subject LIKE 'Arrived while hidden%'"); n == 1 or BAD.append(f"{b}: {n} of 1 mails arrived"); a.note("photo closed, a new mail", rnd, False); back(a, rnd, "photo-new-mail", lambda: subprocess.Popen(["open", str(BUILDS[b])]))
    yield "returns", go
def trace(b, rnd):
    def go(a):
        opened(a)
        for kind, c in (("sample", ["sample", a.p.pid, "3", "1", "-mayDie", "-file", OUT / f"{b}-sample.txt"]), ("spindump", ["spindump", a.p.pid, "3", "1", "-timeline", "-noBinary", "-o", OUT / f"{b}-spindump.txt"])):
            close(a); time.sleep(HIDDEN); err = (OUT / f"{b}-{kind}-said.txt").open("wb"); q = subprocess.Popen(["sudo", "-n", *map(str, c)], stdout=err, stderr=err); time.sleep(.7)
            say("the tool began at", round(now() - BEGAN, 3) - .7, "and open comes now", round(now() - BEGAN, 3), time.strftime("%H:%M:%S"), time.time()); back(a, rnd, f"traced-{kind}", lambda: subprocess.Popen(["open", str(BUILDS[b])]))
            try: q.wait(240)
            except subprocess.TimeoutExpired: BAD.append(f"{b}: {kind} took too long")
            sh("sudo", "-n", "chmod", "-R", "a+r", OUT); time.sleep(1)
    yield "trace", go
STEPS = {"returns": returns, "trace": trace, "key": key, "look": under, "clicks": clicks, "firsts": firsts, "extra": extra, "mail": mail, "views": views, "times": times, "rest-list": rest("list"), "rest-closed": rest("closed")}[WHAT]
for i in range(1, (ROUNDS if WHAT != "times" else 2 if SHORT else 8) + 1):
    for s in range(len(list(STEPS(names[0], i)))):
        for b in order(i + s):
            state, go = list(STEPS(b, i))[s]; a = None
            try: fresh(b); undo(); a = App(b, env=getattr(go, "env", None)); a.place(); go(a)
            except Exception as e: traceback.print_exc(); BAD.append(f"{b}, round {i}, {state}: {e!r}"); sh("screencapture", "-x", OUT / f"failed-{state}-{b}-{i}.png".replace(" ", "-"))
            finally:
                if a: [(BAD if "panic" in l else SAID).append(f"{b}, round {i}, {state}: {l[:300]}") for l in a.lines]; a.end()
            (OUT / "rows.json").write_text(json.dumps(ROWS))
med = lambda v: f"{statistics.median(v):.2f} ({min(v):.2f} to {max(v):.2f}, {len(v)})" if v else "none"
def table(of, keys):
    for x in dict.fromkeys(r[of] for r in ROWS if of in r):
        for key in keys:
            if any(r.get(of) == x and r.get(key) is not None for r in ROWS): print(f"{x:24} {key:12} " + " | ".join(f"{b} {med([r[key] for r in ROWS if r.get(of) == x and r['build'] == b and r.get(key) is not None])}" for b in names))
print("\n== median (lowest to highest, how many)"); table("state", ("footprint", "highest")); table("back", ("first", "list", "text", "photo", "empty", "photo_final", "last", "pictures", "cpu")); table("click", ("window", "first", "list", "whole", "last", "cpu", "pictures")); table("rest", ("wakeups_a_second", "processor_ms"))
print("\n== pixels that differ: between rounds of one build, then between the builds in round 1")
for s, v in SHOTS.items():
    print(f"{s:24}", {b: [differ(v[b, 1], v[b, r]) for r in range(2, ROUNDS + 1) if (b, r) in v] for b in names if (b, 1) in v}, {f"{x}/{y}": differ(v[x, 1], v[y, 1]) for j, x in enumerate(names) for y in names[j + 1:] if (x, 1) in v and (y, 1) in v})
print("\n== warnings of the app:", *dict.fromkeys(SAID or ["none"]), sep="\n   "); print("\n== what went wrong:", *(BAD or ["nothing"]), sep="\n   "); clear(); shutil.rmtree(KEEP, ignore_errors=True); sys.exit(1 if BAD else 0)
