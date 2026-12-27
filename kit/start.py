"""start.py pairs|threads|memory|hides OLD NEW PROFILE OUT : starts and returns from the tray in GPU mode on a software card, for two builds in turns.
Times from the start (or from asking for the window) to the first picture of the window, and until the message stands as at the end. The mail is made up."""
import ctypes, hashlib, json, os, re, select, shutil, socket, statistics, struct, subprocess, sys, threading, time
from pathlib import Path
part, old, new, profile, out = sys.argv[1:6]; APPS = {"old": old, "new": new}; OUT = Path(out); OUT.mkdir(exist_ok=True); W, H = 1320, 800; now = time.perf_counter; BEGAN = now()
def say(*a): print(f"{now() - BEGAN:6.1f}", *a, flush=True)
P, UL, L, I, U = ctypes.c_void_p, ctypes.c_ulong, ctypes.c_long, ctypes.c_int, ctypes.c_uint
class Image(ctypes.Structure): _fields_ = [("width", I), ("height", I), ("xoffset", I), ("format", I), ("data", P), ("byte_order", I), ("unit", I), ("bit_order", I), ("pad", I), ("depth", I), ("bpl", I), ("bpp", I)]
class Message(ctypes.Structure): _fields_ = [("type", I), ("serial", UL), ("send", I), ("display", P), ("window", UL), ("message_type", UL), ("format", I), ("l", L * 5), ("spare", L * 12)]
X = ctypes.CDLL("libX11.so.6"); XD = ctypes.CDLL("libXdamage.so.1")
for name, result, args in (("XOpenDisplay", P, [ctypes.c_char_p]), ("XDefaultRootWindow", UL, [P]), ("XGetImage", ctypes.POINTER(Image), [P, UL, I, I, U, U, UL, I]), ("XDestroyImage", I, [ctypes.POINTER(Image)]), ("XSync", I, [P, I]), ("XPending", I, [P]),
                           ("XNextEvent", I, [P, P]), ("XConnectionNumber", I, [P]), ("XInternAtom", UL, [P, ctypes.c_char_p, I]), ("XSendEvent", I, [P, UL, I, L, P]), ("XGetWindowProperty", I, [P, UL, UL, L, L, I, UL, P, P, P, P, P]), ("XCloseDisplay", I, [P])):
    f = getattr(X, name); f.restype = result; f.argtypes = args
XD.XDamageCreate.restype = UL; XD.XDamageCreate.argtypes = [P, UL, I]; XD.XDamageQueryExtension.argtypes = [P, P, P]
IGNORE = ctypes.CFUNCTYPE(I, P, P)(lambda d, e: 0); X.XSetErrorHandler.argtypes = [P]; X.XSetErrorHandler(ctypes.cast(IGNORE, P))
class Screen:
    def __init__(self, number):
        self.name = f":{number}"; q = dict(stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); self.server = subprocess.Popen(["Xvfb", self.name, "-screen", "0", f"{W}x{H}x24", "-nolisten", "tcp"], **q); time.sleep(1)
        self.manager = subprocess.Popen(["openbox"], env={**os.environ, "DISPLAY": self.name}, **q); time.sleep(1); self.d = X.XOpenDisplay(self.name.encode()); self.root = X.XDefaultRootWindow(self.d)
        a, b = I(), I(); assert XD.XDamageQueryExtension(self.d, ctypes.byref(a), ctypes.byref(b)); XD.XDamageCreate(self.d, self.root, 0); X.XSync(self.d, 0); self.buffer = ctypes.create_string_buffer(256); self.fd = X.XConnectionNumber(self.d)
    def picture(self): im = X.XGetImage(self.d, self.root, 0, 0, W, H, 0xffffffff, 2); b = ctypes.string_at(im.contents.data, im.contents.bpl * H); X.XDestroyImage(im); return b
    def forget(self):
        X.XSync(self.d, 0)
        while X.XPending(self.d): X.XNextEvent(self.d, self.buffer)
    def watch(self, began, seconds, until=lambda: False):
        """Every picture the screen showed, with its time; ends `seconds` after `began`, or once the window shows, `until` holds and 1.5 s were quiet."""
        shots = []; last = now()
        while now() < began + seconds:
            n = 0
            while X.XPending(self.d): X.XNextEvent(self.d, self.buffer); n = 1
            if n:
                b = self.picture()
                if not shots or b != shots[-1][1]: shots.append(((now() - began) * 1000, b))
                last = now(); continue
            if now() - last > 1.5 and until() and shots and not blank(shots[-1][1]): break
            select.select([self.fd], [], [], .05)
        return shots
    def windows(self):
        kind, form, n, rest, data = UL(), I(), UL(), UL(), P(); X.XGetWindowProperty(self.d, self.root, X.XInternAtom(self.d, b"_NET_CLIENT_LIST", 0), 0, 64, 0, 0, *(ctypes.byref(v) for v in (kind, form, n, rest, data)))
        return list(ctypes.cast(data, ctypes.POINTER(UL))[:n.value]) if n.value else []
    def close_window(self):
        for w in self.windows():
            m = Message(type=33, send=1, window=w, message_type=X.XInternAtom(self.d, b"WM_PROTOCOLS", 0), format=32); m.l[0] = X.XInternAtom(self.d, b"WM_DELETE_WINDOW", 0); X.XSendEvent(self.d, w, 0, 0, ctypes.byref(m))
        X.XSync(self.d, 0)
    def end(self): X.XCloseDisplay(self.d); self.manager.kill(); self.server.terminate(); self.server.wait()
def png(name, b):
    import zlib; rows = b"".join(b"\0" + bytes(v for i in range(y * W * 4, (y + 1) * W * 4, 4) for v in (b[i + 2], b[i + 1], b[i])) for y in range(H)); chunk = lambda k, d: struct.pack(">I", len(d)) + k + d + struct.pack(">I", zlib.crc32(k + d))
    (OUT / name).write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", W, H, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))
LIST = (320, 130, 660, 780)  # the list of messages
BODY = (700, 260, 1290, 760)  # where the text of the open message is
def area(b, box=BODY): x0, y0, x1, y1 = box; return b"".join(b[(y * W + x0) * 4:(y * W + x1) * 4] for y in range(y0, y1, 3))
def far(a, b):
    """How many pixels differ by more than the edge of a letter does between two painters."""
    return 0 if a == b else sum(abs(x - y) > 90 for x, y in zip(a[1::4], b[1::4]))
blank = lambda b: len({b[i:i + 4] for i in range(0, len(b), 4 * 997)}) < 6
class App:
    def __init__(self, screen, build, message=True, **more):
        self.s = screen; self.home = Path(f"/tmp/home-{screen.name[1:]}"); shutil.rmtree(self.home, ignore_errors=True); shutil.copytree(profile, self.home)
        if not message: (self.home / "data/flectar-mail/tabs.json").unlink()
        run = Path(f"/tmp/run-{screen.name[1:]}"); run.mkdir(mode=0o700, exist_ok=True)
        env = {**os.environ, "DISPLAY": screen.name, "XDG_DATA_HOME": f"{self.home}/data", "XDG_CONFIG_HOME": f"{self.home}/config", "XDG_CACHE_HOME": f"{self.home}/cache", "XDG_STATE_HOME": f"{self.home}/state", "XDG_RUNTIME_DIR": str(run),
               "FLECTAR_RENDERER": "gpu", "SLINT_WGPU_CPU": "1", "MESA_SHADER_CACHE_DIR": f"/tmp/mesa-{build}", **{k: str(v) for k, v in more.items()}}; env.pop("WAYLAND_DISPLAY", None)
        self.lines = []; screen.forget(); self.began = now(); self.p = subprocess.Popen([APPS[build]], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True); threading.Thread(target=self.read, daemon=True).start()
        self.sock = str(run / f"com.flectar.mail-{hashlib.sha256(f'{self.home}/data/flectar-mail'.encode()).hexdigest()[:24]}.sock")
    def read(self):
        for l in self.p.stderr: self.lines.append((now(), l.rstrip()))
    def ready(self, since): return next(((t - since) * 1000 for t, l in list(self.lines) if '"gpu_ready"' in l and t > since), None)
    def show(self): s = socket.socket(socket.AF_UNIX); s.connect(self.sock); t = now(); s.sendall(b"show\n"); s.shutdown(1); s.close(); return t
    def hide(self):
        self.s.close_window(); end = now() + 10
        while self.s.windows() and now() < end: time.sleep(.02)
        if self.s.windows(): raise RuntimeError("the window stays")
    def look(self, began, seconds=60):
        shots = self.s.watch(began, seconds, lambda: self.ready(began) is not None)
        if not shots: raise RuntimeError("no picture")
        last = area(shots[-1][1]); limit = len(last) // 4 // 400; ink = far(last, bytes([255]) * len(last)); r = {"window": next(t for t, b in shots if not blank(b)), "ready": self.ready(began), "ink": ink, "pictures": len(shots)}
        r["message"] = next((t for i, (t, b) in enumerate(shots) if all(far(area(x), last) <= limit for _, x in shots[i:])), None)
        rows = area(shots[-1][1], LIST); r["list"] = next((t for i, (t, b) in enumerate(shots) if all(far(area(x, LIST), rows) <= len(rows) // 1600 for _, x in shots[i:])), None); r["last"] = shots[-1][1]; return r
    def memory(self):
        r = {"Private_Dirty": 0, "Swap": 0}
        for l in open(f"/proc/{self.p.pid}/smaps_rollup"):
            k, _, v = l.partition(":")
            if k in r: r[k] = int(v.split()[0]) * 1024 / 1e6
        return sum(r.values())
    def end(self): self.p.terminate(); code = self.p.wait(20); time.sleep(.3); return code
def middle(v): v = [x for x in v if x is not None]; return f"{statistics.median(v):7.0f} ({min(v):.0f} to {max(v):.0f}, {len(v)})" if v else "never"
def table(rows, names):
    for what in dict.fromkeys(k for r in rows for k in [r["what"]]):
        print("==", what)
        for key in ("window", "list", "message", "ready"):
            print(f"   {key:8} ms ", "   ".join(f"{n} {middle([r.get(key) for r in rows if r['what'] == what and r['build'] == n])}" for n in names), flush=True)
def one(screen, build, app, rows, again=True, name=None):
    a = App(screen, app, **({} if name is None else {"FLECTAR_GPU_THREADS": name}))
    try:
        for what in ("first start", "return") if again else ("first start",):
            if what == "return": time.sleep(1); a.hide(); time.sleep(1.5); screen.forget(); began = a.show()
            else: began = a.began
            r = a.look(began); last = r.pop("last"); rows.append({"what": what, "build": build, **r})
            f = OUT / f"{part}-{build}-{what.replace(' ', '-')}.png"
            if not f.exists(): png(f.name, last)
        if not (OUT / f"steps-{build}.txt").exists(): (OUT / f"steps-{build}.txt").write_text("\n".join(f"{(t - a.began) * 1000:8.0f} {l}" for t, l in a.lines))
    finally: code = a.end()
    if code != 0: say(build, "ended with", code, a.lines[-3:])
if part == "try":
    s = Screen(701); rows = []; one(s, "old", "old", rows); print(rows); s.end()
elif part == "cold":  # the driver has no shaders of an earlier start
    s = Screen(701); rows = []
    for i in range(6):
        for b in (("old", "new") if i % 2 else ("new", "old")): shutil.rmtree(f"/tmp/mesa-{b}", ignore_errors=True); one(s, b, b, rows)
    table(rows, ("old", "new")); s.end()
elif part == "pairs":
    s = Screen(701); rows = []; n = int(os.environ.get("N", "20")); one(s, "old", "old", []); one(s, "new", "new", [])
    for i in range(n):
        for b in (("old", "new") if i % 2 else ("new", "old")): one(s, b, b, rows)
    table(rows, ("old", "new")); (OUT / "pairs.json").write_text(json.dumps(rows)); s.end()
elif part == "threads":
    s = Screen(701); rows = []; one(s, "1", "new", [], name="1")
    for i in range(12):
        for t in (("1", "2", "4") if i % 2 else ("4", "2", "1")): one(s, t, "new", rows, name=t)
    table(rows, ("1", "2", "4")); (OUT / "threads.json").write_text(json.dumps(rows))
    rows = []
    for i in range(5):
        for t in (("1", "2", "4") if i % 2 else ("4", "2", "1")): shutil.rmtree("/tmp/mesa-new", ignore_errors=True); one(s, t, "new", rows, again=False, name=t)
    print("without shaders of an earlier start:"); table(rows, ("1", "2", "4"))
    T = ctypes.CDLL("libXtst.so.6"); T.XTestFakeMotionEvent.argtypes = [P, I, I, I, UL]; T.XTestFakeButtonEvent.argtypes = [P, U, I, UL]
    def scroll(a, end):
        """Turns the wheel over the list until `end` holds; the longest times between two pictures and how many there were."""
        s.forget(); began = last = now(); gaps = []; i = 0
        while not end() and now() - began < 20:
            if now() - began > i * .016:
                button = 5 if i // 40 % 2 == 0 else 4; T.XTestFakeButtonEvent(s.d, button, 1, 0); T.XTestFakeButtonEvent(s.d, button, 0, 0); X.XSync(s.d, 0); i += 1
            n = 0
            while X.XPending(s.d): X.XNextEvent(s.d, s.buffer); n = 1
            if n: t = now(); gaps.append((t - last) * 1000); last = t
            time.sleep(.001)
        return {"longest": max(gaps[1:], default=None), "second": sorted(gaps[1:])[-2] if len(gaps) > 3 else None, "pictures": len(gaps), "seconds": now() - began}
    got = {}
    for i in range(10):
        for t in ("1", "2", "4"):
            a = App(s, "new", FLECTAR_GPU_THREADS=t); T.XTestFakeMotionEvent(s.d, -1, 480, 400, 0); X.XSync(s.d, 0)
            while not any("first picture" in l for _, l in list(a.lines)): time.sleep(.002)
            r = scroll(a, lambda: a.ready(a.began) is not None); time.sleep(1); end = now() + r["seconds"]; q = scroll(a, lambda: now() > end); a.end(); got.setdefault(t, []).append((r, q))
    print("== wheel over the list, longest time between two pictures, ms")
    for t, v in got.items(): print(f"   {t} threads: during the build {middle([r['longest'] for r, _ in v])}, second longest {middle([r['second'] for r, _ in v])}, {middle([r['pictures'] / r['seconds'] for r, _ in v])} pictures a second; as long after it {middle([q['longest'] for _, q in v])}, {middle([q['second'] for _, q in v])}, {middle([q['pictures'] / q['seconds'] for _, q in v])}", flush=True)
elif part == "memory":
    got = {}; put = lambda where, a: got.setdefault((where, a[1], a[0]), []).append(a[2].memory()); letgo = {"FLECTAR_GPU_LET_GO": 1}
    for turn in range(3):
        apps = []
        for i, (name, b, more) in enumerate((("old", "old", {}), ("new", "new", {}), ("new, card let go", "new", letgo))):
            for j, m in enumerate((True, False)): s = Screen(710 + 2 * i + j); a = App(s, b, m, **more); a.look(a.began); apps.append((name, "message open" if m else "no message", a, s))
        time.sleep(60)
        for a in apps: put("window, 60 s", a); a[2].hide()
        time.sleep(60)
        for a in apps: put("tray, 60 s", a); a[2].end(); a[3].end()
    for k, v in sorted(got.items()): print(f"   {k[0]:13} {k[1]:13} {k[2]:17} own {statistics.median(v):6.1f} MB ({min(v):.1f} to {max(v):.1f}, {len(v)})", flush=True)
    s = Screen(701); rows = []
    for i in range(12):
        for name, more in ((("kept", {}), ("let go", letgo)) if i % 2 else (("let go", letgo), ("kept", {}))):
            a = App(s, "new", **more); a.look(a.began); time.sleep(1); a.hide(); time.sleep(1.5); s.forget(); r = a.look(a.show()); r.pop("last"); rows.append({"what": "return", "build": name, **r}); a.end()
    table(rows, ("kept", "let go"))
else:  # hides: ten quick ones, also during a build, an end during a build, a crash during a build
    s = Screen(701); bad = 0
    for wait in (0, .15, .4):
        a = App(s, "new"); a.look(a.began); guard = a.home / "data/flectar-mail/renderer.guard"
        for i in range(10):
            a.hide(); t = a.show(); limit = now() + 20
            while not s.windows() and now() < limit: time.sleep(.01)
            time.sleep(wait)
        r = a.look(t, 60); left = guard.exists(); time.sleep(1); threads = [open(f"/proc/{a.p.pid}/task/{x}/comm").read().strip() for x in os.listdir(f"/proc/{a.p.pid}/task")]; builds = sum('"gpu_ready"' in l for _, l in a.lines); panics = [l for _, l in a.lines if "panicked" in l or "rror" in l]
        code = a.end(); say(f"ten times, shown for {wait} s: ready {r['ready']}, message {r['message']}, guard left {left}, {builds} builds finished in use, build threads left {threads.count('gpu-build')}, code {code}, {panics[:3]}"); bad |= code != 0 or left or r["ready"] is None or "gpu-build" in threads; png(f"hides-{wait}.png", r["last"])
    for how in ("quit", "kill"):
        a = App(s, "new"); guard = a.home / "data/flectar-mail/renderer.guard"
        while not s.windows(): time.sleep(.01)
        while not any("first picture" in l for _, l in list(a.lines)): time.sleep(.005)
        time.sleep(.05); building = a.ready(a.began) is None; there = guard.exists(); (a.p.terminate if how == "quit" else a.p.kill)(); t = now(); code = a.p.wait(20); left = guard.exists()
        say(f"{how} during the build: building {building}, guard was there {there}, left {left}, code {code}, after {(now() - t) * 1000:.0f} ms"); bad |= not building or not there or left != (how == "kill") or (how == "quit" and code != 0)
    sys.exit(bad)
