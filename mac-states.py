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
def fresh(b): clear(); shutil.copytree(KEEP / b / "data", DATA); shutil.copytree(KEEP / b / "cache", CACHE); looked()
WANT = (0.0, 30.0, 1000.0, 684.0)
class App:
    def __init__(self, b, quick=False, env=None):
        self.b = b; self.t0 = now(); self.lines = []; self.top = 0; self.on = True; self.p = subprocess.Popen([str(BUILDS[b] / "Contents/MacOS/flectar-mail")], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, env=dict(os.environ, **(env or {})))
        def read():
            for l in iter(self.p.stderr.readline, b""):
                t = l.decode("utf-8", "replace").rstrip()
                if "panic" in t or "rror" in t: self.lines.append(t)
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
names = list(BUILDS); order = lambda i: names[i % len(names):] + names[:i % len(names)]
def stuck(b, way, name):
    """One start, by the program itself or as the Finder does it, watched until the list is there (the blue button of a new message shows with it).
    A start whose list hasn't come 0.7 s after the first picture is sampled, and again at 3 s. At 4.5 s the pointer goes over the window, a second later it clicks, and a second later `open` brings the app to the front."""
    exe = str(BUILDS[b] / "Contents/MacOS/flectar-mail"); dot = lambda a, x, y: a[0][y * a[3] + x * 4:y * a[3] + x * 4 + 3]; r = dict(build=b, way=way, did={}); pics = []; pid = q = None; mouse(5, 1015, 760); last = look(APP); s = now()
    asked = []; sample = lambda n: asked.append(subprocess.Popen(["sudo", "-n", "sample", str(pid), "1", "-mayDie", "-file", str(OUT / f"{name}-sample-{n}.txt")], stdout=subprocess.DEVNULL, stderr=(OUT / "sample-errors.txt").open("a")))
    if way == "program": q = subprocess.Popen([exe], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); pid = q.pid
    elif way == "login": subprocess.Popen(["open", "-g", "-n", str(BUILDS[b]), "--args", "--background"])   # as the agent at login opens it, without making it the active app
    else: subprocess.Popen(["open", str(BUILDS[b])])
    there = None; did = r["did"]
    while now() - s < (10 if there is None else there + .8):
        if not pid: pid = next((int(x) for x in sh("pgrep", "-f", exe).split()), None)
        a = look(APP); t = now() - s
        if a != last:
            last = a; pics.append((t * 1000, a))
            if there is None and any(c[0] > 180 and c[2] < 60 for c in (dot(a, 80, 50), dot(a, 80, 80))): there = t
        if there is not None or not pid or not pics: continue
        def step(n, at, act):
            if n not in did and t >= at: did[n] = round(t * 1000); act()
        step("sample 1", pics[0][0] / 1000 + .7, lambda: (sample(1), r.update(front_then=sh("lsappinfo", "info", "-only", "name", sh("lsappinfo", "front")))))
        step("sample 2", max(3, pics[0][0] / 1000 + 2.2), lambda: (png(OUT / f"{name}-screen.png", look((0, 0, 1024, 768))), sample(2))); step("pointer", 4.5, lambda: mouse(5, 500, 560)); step("click", 5.5, lambda: (mouse(1, 500, 560), mouse(2, 500, 560))); step("open", 6.5, lambda: subprocess.Popen(["open", str(BUILDS[b])]))
    r.update(list=there and there * 1000, at=window(pid) if pid else None, cpu=pid and round(macstat.rusage(pid)["cpu_s"] * 1000), times=[round(x[0]) for x in pics], after=[n for n, x in did.items() if there and x <= there * 1000][-1:])
    light = pics and dot(pics[-1][1], 26, 23); r["light"] = light and list(light)[::-1]
    if did or there is None: [png(OUT / f"{name}-{i:02}-{round(x[0]):05}.png", x[1]) for i, x in enumerate(pics[:8])]
    for x in asked:   # the names are only looked up while the app lives
        try: x.wait(25)
        except subprocess.TimeoutExpired: pass
    asked and sh("sudo", "-n", "chmod", "-R", "a+r", OUT)
    q.kill() if q else sh("kill", "-9", pid); q and q.wait(20); time.sleep(2); return r
if WHAT == "clicks":
    for b in names: fresh(b); plain(b)
    import random; dice = random.Random(3); end = now() + 60 * 60
    fresh(names[0]); a = subprocess.Popen([str(BUILDS[names[0]] / "Contents/MacOS/flectar-mail")], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); time.sleep(3)   # does sampling work here at all
    say("sample:", sh("sudo", "-n", "sample", a.pid, "1", "-mayDie", "-file", OUT / "trial-sample.txt")[:300], (OUT / "trial-sample.txt").exists()); a.kill(); a.wait(20); time.sleep(2)
    for i in range(int(E["STARTS"])):
        for b, way, load in dice.sample([(b, w, l) for b in names for w in ("program", "open", "login") for l in ("calm", "busy")], 6 * len(names)):
            if now() > end: break
            fresh(b); time.sleep(1); hogs = [subprocess.Popen(["yes"], stdout=subprocess.DEVNULL) for _ in range(3 if load == "busy" else 0)]   # one for each processor
            try: ROWS.append(dict(click="stuck", round=i + 1, load=load, **stuck(b, way, f"{b}-{way}-{load}-{i + 1}")))
            finally: [h.kill() for h in hogs]; [h.wait() for h in hogs]
            x = ROWS[-1]; x["did"] and say("LATE", json.dumps(x))
        if i == 0 or i == 12: png(OUT / f"screen-after-round-{i + 1}.png", look((0, 0, 1024, 768)))
        asks = window(int(sh("pgrep", "-x", "SecurityAgent").split()[0])) if sh("pgrep", "-x", "SecurityAgent").split() else None
        if asks: BAD.append(f"round {i + 1}: a question of the keychain is on the screen")
        (OUT / "rows.json").write_text(json.dumps(ROWS))
    for b in names:
        for way in ("program", "open", "login"):
            for load in ("calm", "busy"): v = [x for x in ROWS if (x["build"], x["way"], x["load"]) == (b, way, load)]; say("SUM", b, way, load, len(v), "late by over 0.7 s:", sum(bool(x["did"]) for x in v), "came after:", [x["after"] for x in v if x["did"]], "never in 10 s:", sum(not x["list"] for x in v))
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
STEPS = {"key": key, "clicks": clicks, "firsts": firsts, "extra": extra, "mail": mail, "views": views, "times": times, "rest-list": rest("list"), "rest-closed": rest("closed")}[WHAT]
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
print("\n== median (lowest to highest, how many)"); table("state", ("footprint", "highest")); table("click", ("window", "first", "list", "whole", "last", "cpu", "pictures")); table("rest", ("wakeups_a_second", "processor_ms"))
print("\n== pixels that differ: between rounds of one build, then between the builds in round 1")
for s, v in SHOTS.items():
    print(f"{s:24}", {b: [differ(v[b, 1], v[b, r]) for r in range(2, ROUNDS + 1) if (b, r) in v] for b in names if (b, 1) in v}, {f"{x}/{y}": differ(v[x, 1], v[y, 1]) for j, x in enumerate(names) for y in names[j + 1:] if (x, 1) in v and (y, 1) in v})
print("\n== warnings of the app:", *dict.fromkeys(SAID or ["none"]), sep="\n   "); print("\n== what went wrong:", *(BAD or ["nothing"]), sep="\n   "); clear(); shutil.rmtree(KEEP, ignore_errors=True); sys.exit(1 if BAD else 0)
