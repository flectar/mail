"""why.py start|rest OUT LABEL=EXE... : what the start shows picture by picture and what the window's thread does meanwhile, or who wakes the app at rest and when. Built from win-states.py and start2/win-start.py."""
import sqlite3, bisect, collections, ctypes, glob, gzip, json, re, os, shutil, statistics, struct, subprocess, sys, threading, time, traceback, zlib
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
START = 25
def seen(sql="SELECT count(*) FROM messages WHERE body_state = 'cached'"): return (made.ask(sql) or [(0,)])[0][0]
k.QueryProcessCycleTime.argtypes = [w.HANDLE, ctypes.POINTER(ctypes.c_uint64)]
def cycles(h): c = ctypes.c_uint64(); k.QueryProcessCycleTime(h, ctypes.byref(c)); return c.value
def speed():
    h = k.OpenProcess(0x1F0FFF, False, os.getpid()); a, s = cycles(h), now()
    while now() - s < .5: pass
    return (cycles(h) - a) / (now() - s) / 1000
MS = speed(); EXE = None
def popen(env=None, flags=0, err=subprocess.DEVNULL): return subprocess.Popen([EXE], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=err, env=dict(os.environ, **(env or {})), creationflags=flags)
def finish(q):
    subprocess.run(["taskkill", "/F", "/PID", str(q.pid)], capture_output=True)
    try: q.wait(20)
    except subprocess.TimeoutExpired: say("did not end")
    time.sleep(.7)
EVENT = re.compile(r"FLECTAR_STARTUP_METRIC (\{.*\})")
def listen(q, s, h, into, ready):
    for line in iter(q.stderr.readline, b""):
        t = now() - s; m = EVENT.search(line.decode("utf-8", "replace"))
        if m:
            e = json.loads(m[1]); into.append((t * 1000, e["event"], e.get("elapsed_ms", 0), cycles(h) / MS if h else 0))
            if e["event"] == "core_ready_frame": ready.set()
def events():
    s = now(); q = popen({"FLECTAR_STARTUP_METRICS": "1"}, err=subprocess.PIPE); h = k.OpenProcess(0x1F0FFF, False, q.pid); into, ready = [], threading.Event()
    threading.Thread(target=listen, args=(q, s, h, into, ready), daemon=True).start(); ready.wait(20); time.sleep(.6); finish(q); return into

XPERF = (glob.glob(r"C:\Program Files*\Windows Kits\*\Windows Performance Toolkit\xperf.exe") + [None])[0]
class Names:
    """Function names for addresses of the app's libraries: from Microsoft's public symbols where the debugging tools are here, else the nearest exported name."""
    def __init__(self): self.mods = {}; self.dbg = None; self.cache = {}; self.exports = {}
    def add(self, base, end, path): self.mods[base] = (end, path)
    def start(self):
        found = glob.glob(r"C:\Program Files*\Windows Kits\10\Debuggers\x64\dbghelp.dll"); say("debugging tools:", found[:1])
        if not found: return
        try:
            os.add_dll_directory(os.path.dirname(found[0])); ctypes.WinDLL(os.path.join(os.path.dirname(found[0]), "symsrv.dll")); d = ctypes.WinDLL(found[0]); self.h = w.HANDLE(0x4711)
            d.SymInitializeW.argtypes = [w.HANDLE, w.LPCWSTR, w.BOOL]; d.SymLoadModuleExW.argtypes = [w.HANDLE, w.HANDLE, w.LPCWSTR, w.LPCWSTR, ctypes.c_uint64, w.DWORD, ctypes.c_void_p, w.DWORD]; d.SymLoadModuleExW.restype = ctypes.c_uint64
            d.SymFromAddrW.argtypes = [w.HANDLE, ctypes.c_uint64, ctypes.POINTER(ctypes.c_uint64), ctypes.c_void_p]; d.SymSetOptions(0x2 | 0x4 | 0x200)
            if d.SymInitializeW(self.h, r"srv*C:\sym*https://msdl.microsoft.com/download/symbols", False): self.dbg = d
        except OSError as e: say("no symbols:", e)
    def nearest(self, path, rva):
        if path not in self.exports:
            t = []
            try:
                d = open(path, "rb").read(); pe, = struct.unpack_from("<I", d, 60); n, = struct.unpack_from("<H", d, pe + 6); o, = struct.unpack_from("<H", d, pe + 20); at, size = struct.unpack_from("<II", d, pe + 24 + 112)
                sec = [struct.unpack_from("<IIII", d, pe + 24 + o + 40 * i + 8) for i in range(n)]; f = lambda r: next((r - v + raw for vs, v, rs, raw in sec if v <= r < v + max(vs, rs)), 0)
                e = f(at); names, funcs, nm, ords = struct.unpack_from("<I", d, e + 24)[0], struct.unpack_from("<I", d, e + 28)[0], struct.unpack_from("<I", d, e + 32)[0], struct.unpack_from("<I", d, e + 36)[0]
                for i in range(names): s_ = f(struct.unpack_from("<I", d, f(nm) + 4 * i)[0]); r = struct.unpack_from("<I", d, f(funcs) + 4 * struct.unpack_from("<H", d, f(ords) + 2 * i)[0])[0]; t.append((r, d[s_:d.index(b"\0", s_)].decode("latin1")))
            except Exception: pass
            self.exports[path] = sorted(t)
        import bisect
        t = self.exports[path]; i = bisect.bisect_right(t, (rva, "\x7f")) - 1; return f"after {t[i][1]}" if i >= 0 else ""
    def of(self, a):
        if a in self.cache: return self.cache[a]
        hit = next(((b, e, q) for b, (e, q) in self.mods.items() if b <= a < e), None)
        if hit is None: r = ("kernel" if a >> 63 else "?", "")
        else:
            b, e, path = hit; mod = path.rsplit("\\", 1)[-1].lower(); fn = ""
            if self.dbg and mod != "flectar-mail.exe":
                if path not in self.cache: self.cache[path] = self.dbg.SymLoadModuleExW(self.h, None, path, None, b, e - b, None, 0)
                buf = ctypes.create_string_buffer(88 + 2 * 400); struct.pack_into("<I", buf, 0, 88); struct.pack_into("<I", buf, 80, 400); off = ctypes.c_uint64()
                if self.dbg.SymFromAddrW(self.h, a, ctypes.byref(off), buf): fn = ctypes.wstring_at(ctypes.addressof(buf) + 84)
            r = (mod, fn or (f"+{a - b:x} " + (self.nearest(path, a - b) if mod != "flectar-mail.exe" else "")).strip())
        self.cache[a] = r; return r

def told(name): return name[0] + "!" + name[1][:90]
def sampled(label):
    """Windows' own samples, one a millisecond, and every wait of the main thread, each with its calls; and the pictures handed to Windows."""
    etl, user, both, out = (OUT / f"{label}{x}" for x in ("-k.etl", "-u.etl", ".etl", ".csv")); run = lambda *a, t=240: subprocess.run([str(x) for x in a], capture_output=True, text=True, errors="replace", timeout=t)
    r = run(XPERF, "-on", "PROC_THREAD+LOADER+PROFILE+CSWITCH+DISPATCHER", "-stackwalk", "Profile+CSwitch+ReadyThread", "-BufferSize", "1024", "-MinBuffers", "256", "-MaxBuffers", "768", "-f", etl)
    if r.returncode: say("xperf:", (r.stdout + r.stderr)[:400]); return
    r = run(XPERF, "-start", "pictures", "-on", "Microsoft-Windows-DXGI", "-f", user); r.returncode and say("xperf, pictures:", (r.stdout + r.stderr)[:400])
    time.sleep(.3); s = now(); q = popen({"FLECTAR_STARTUP_METRICS": "1"}, err=subprocess.PIPE); h = k.OpenProcess(0x1F0FFF, False, q.pid); into, ready = [], threading.Event()
    threading.Thread(target=listen, args=(q, s, h, into, ready), daemon=True).start(); ready.wait(20); time.sleep(.3); r = run(XPERF, "-stop", "-stop", "pictures", "-d", both); pid = q.pid; finish(q)
    if not both.exists(): say("xperf, joining:", (r.stdout + r.stderr)[:400]); run(XPERF, "-stop"); run(XPERF, "-stop", "pictures"); both = etl
    r = run(XPERF, "-i", both, "-o", out, "-a", "dumper", t=400)
    if not out.exists(): say("xperf:", (r.stdout + r.stderr)[:400]); return
    evaluate(label, out, pid, into)
    for f in (out, etl, user, both): f.unlink(missing_ok=True)
def evaluate(label, out, pid, into):
    names = Names(); names.start(); stacks = collections.defaultdict(list); begin = main = None; mine = re.compile(rf"\(\s*{pid}\)"); listed = max((t for t, n, *_ in into if n == "core_ready_frame"), default=9e9) * 1000; samples, waits, shown = [], [], []; wakers, woke = {}, []
    with open(out, encoding="utf-8", errors="replace") as f, gzip.open(OUT / f"{label}-own.csv.gz", "wt", encoding="utf-8") as keep:
        for line in f:
            if line.lstrip().startswith("Stack,"):
                c = [x.strip() for x in line.split(",")]
                if main is not None and c[2] == main and c[4].startswith("0x"): stacks[int(c[1])].append(int(c[4], 16)); keep.write(line)
                elif (c[1], c[2]) in wakers and c[4].startswith("0x"): wakers[c[1], c[2]].append(int(c[4], 16)); keep.write(line)
                continue
            if not mine.search(line): continue
            keep.write(line); c = [x.strip() for x in line.split(",")]
            if c[0] == "ReadyThread" and main is not None and mine.search(c[4]) and c[5] == main: wakers[c[1], c[3]] = []; woke.append((int(c[1]), c[2], c[3]))
            if c[0] == "P-Start" and begin is None: begin = int(c[1])
            elif c[0] == "T-Start" and main is None: main = c[3]
            elif c[0] in ("I-Start", "I-DCStart"):
                hx = [x for x in c if x.startswith("0x")]; path = c[-1].strip('"')
                if len(hx) >= 2: names.add(int(hx[0], 16), int(hx[1], 16), re.sub(r"(?i)^\\device\\harddiskvolume\d+", "C:", path) if not re.match(r"(?i)d:", path) else path)
            if begin is None or len(c) < 2 or not c[1].isdigit(): continue
            t = int(c[1]) - begin
            if t > listed: continue
            if c[0] == "SampledProfile" and c[3] == main: samples.append((t, int(c[1])))
            elif c[0] == "CSwitch" and mine.search(c[2]) and c[3] == main and c[6].isdigit(): waits.append((t, int(c[6]), int(c[1])))
            elif "DXGI" in c[0]: shown.append((round(t / 1000, 1), c[0].split("/", 1)[-1]))
    ended = {at: next((w for w in reversed(woke) if w[0] <= at), None) for _, _, at in waits}; ends = {t: ended[at] for t, _, at in waits}
    samples = [(t, stacks.get(at, [])) for t, at in samples]; waits = [(t, d, stacks.get(at, [])) for t, d, at in waits]
    print(f"   {len(samples)} samples and {len(waits)} waits of the main thread, {sum(1 for _, st in samples if st)} and {sum(1 for *_, st in waits if st)} of them with calls; {len(names.mods)} libraries")
    def call(st):
        """What the app called: the last frame of the system before its own code."""
        n = [names.of(a) for a in st]; i = next((i for i, x in enumerate(n) if x[0] == "flectar-mail.exe"), None)
        if i is None: return (told(n[-1]) if n else "no stack", "")
        return (told(n[i - 1]) if i else "its own code", n[i][1])
    say(label, "main thread", main, "events:", [(round(t, 1), n) for t, n, *_ in into]); by = collections.Counter(); inside = collections.Counter(); slices = collections.defaultdict(collections.Counter)
    for t, st in samples: a, site = call(st); by[a] += 1; slices[t // 10000][a] += 1; inside[(a, told(names.of(st[0])) if st else "")] += 1
    print("   samples by what the app called (1 each millisecond):"); [print(f"   {n:4}  {a}") for a, n in by.most_common(45)]
    for i in sorted(slices): print(f"   {i * 10:4} ms  " + "  |  ".join(f"{n} {a}" for a, n in slices[i].most_common(6)))
    print("   waits of the main thread from 0.3 ms on: ends at ms, how long, what the app called (from where), the innermost calls")
    for t, d, st in waits:
        if d >= 300: a, site = call(st); print(f"   {t / 1000:7.1f} {d / 1000:6.1f}  {a} ({site})  <- " + " < ".join(told(names.of(x)) for x in st[:7])); e_ = ends[t]; e_ and print(f"           ended by {e_[1]} {e_[2]} {(e_[0] - begin) / 1000:.1f}: " + " < ".join(told(names.of(x)) for x in wakers.get((str(e_[0]), e_[2]), [])[:7]))
    tot = collections.Counter(); [tot.update({call(st)[0]: d}) for t, d, st in waits]; print("   all waits by call, ms:", [(a, round(d / 1000, 1)) for a, d in tot.most_common(25)])
    print("   pictures and other DXGI events:", collections.Counter(n for _, n in shown).most_common(12)); print("   presentations at:", [t for t, n in shown if "resent" in n and "tart" in n][:60])
    (OUT / f"{label}-modules.json").write_text(json.dumps({hex(b): [hex(e), q_] for b, (e, q_) in names.mods.items()}))


# --- the start, picture by picture
def clock():
    """How often Windows puts a picture together, and how long one look at the window takes."""
    class RATIO(ctypes.Structure): _pack_ = 1; _fields_ = [("cb", w.UINT), ("num", w.UINT), ("den", w.UINT), ("period", ctypes.c_uint64), ("rest", ctypes.c_uint8 * 400)]
    dwm = ctypes.WinDLL("dwmapi"); got = None; f = ctypes.c_int64(); k.QueryPerformanceFrequency(ctypes.byref(f))
    for size in range(200, 401, 4):
        r = RATIO(cb=size)
        if dwm.DwmGetCompositionTimingInfo(None, ctypes.byref(r)) == 0: got = (size, r.num, r.den, round(r.period / f.value * 1000, 3)); break
    n = []; eye = Eye(*(PLACE or (0, 0, W, H - 60)))
    for _ in range(200): s = now(); eye.look(); n.append((now() - s) * 1000)
    eye.close(); n.sort(); say("composition (struct size, rate, period in ms):", got, "| one look in ms, median, 5 and 95 %:", [round(n[i], 2) for i in (100, 10, 190)], "| counter ticks a second:", f.value)
def film(b, rnd, seconds=1.6):
    """Every picture of a start: when it came, what changed, and how much of the list and of the window is as it ends up."""
    global PLACE, EXE
    EXE = BUILDS[b]; eye = Eye(*(PLACE or (0, 0, W, H - 60))); last = eye.look(); film = []; s = now(); q = popen(); h = k.OpenProcess(0x1F0FFF, False, q.pid); hw = None; r = {}; looks = 0; o = w.POINT(0, 0)
    while now() - s < seconds:
        if not hw:
            hw, size = p.window(q.pid)
            if hw: r["window"] = round((now() - s) * 1000, 1)
        a = eye.look(); looks += 1
        if a != last: film.append(((now() - s) * 1000, a)); last = a; r["cpu"] = round(cycles(h) / MS, 1)
    if PLACE is None and hw: u.ClientToScreen(hw, ctypes.byref(o)); PLACE = (o.x, o.y, *size); say("the window at", PLACE); eye.close(); finish(q); return None
    eye.close(); finish(q); WW, HH = eye.w, eye.h; final = film[-1][1] if film else None
    def part(px, x0, y0, x1, y1): return [px[(y * WW + x0) * 4:(y * WW + x1) * 4] for y in range(y0, y1)]
    x0, x1 = 285, min(650, WW); goal = part(final, x0, 100, x1, HH - 10) if film else []; out = []; before = None
    for i, (t, a) in enumerate(film):
        rows = part(a, x0, 100, x1, HH - 10); same = sum(m == n for m, n in zip(rows, goal)) / len(goal); ys = [y for y in range(HH) if before is None or a[y * WW * 4:(y + 1) * WW * 4] != before[y * WW * 4:(y + 1) * WW * 4]]; xs = (0, WW)
        if before is not None and ys:
            lo, hi = WW, 0
            for y in ys[::max(1, len(ys) // 60)]:
                m, n = a[y * WW * 4:(y + 1) * WW * 4], before[y * WW * 4:(y + 1) * WW * 4]; d = [x for x in range(WW) if m[x * 4:x * 4 + 4] != n[x * 4:x * 4 + 4]]
                if d: lo, hi = min(lo, d[0]), max(hi, d[-1])
            xs = (lo, hi)
        out.append(dict(ms=round(t, 1), list_as_at_the_end=round(same, 3), rows=(ys[0], ys[-1]) if ys else None, columns=xs))
        if rnd <= 2: png(OUT / f"film-{b}-{rnd}-{i:02}-{t:04.0f}ms.png", WW, HH, a)
        before = a
    r.update(build=b, round=rnd, looks=looks, film=out, list_stands=next((x["ms"] for j, x in enumerate(out) if all(y["list_as_at_the_end"] == 1 for y in out[j:])), None)); ROWS.append(r)
    say(b, rnd, "window", r.get("window"), "list stands", r["list_stands"], "looks", looks); [print("        ", json.dumps(x)) for x in out]; return r
def saved(): f = CACHE / "warm-start-mailbox.json"; return (f.stat().st_size, round(time.time() - f.stat().st_mtime)) if f.exists() else "NOT THERE"
def start():
    global EXE
    for b in BUILDS: fresh(b); say(b, "saved list (bytes, age in s):", saved()); film(b, 99); fresh(b); film(b, 99) if PLACE is None else None
    clock(); n = int(E.get("ROUNDS", "8")); names = list(BUILDS)
    for i in range(1, n + 1):
        for b in names[i % len(names):] + names[:i % len(names)]: fresh(b); film(b, i); say("   saved list after it:", saved())
    for b in names:
        runs = []
        for _ in range(6): fresh(b); EXE = BUILDS[b]; runs.append(events())
        print("   ==", b, "events: ms after the launch, after the app's own beginning, processor time by then (median)")
        for n_ in dict.fromkeys(x[1] for r in runs for x in r):
            v = [x for r in runs for x in r if x[1] == n_]; print(f"   {n_:26} {statistics.median(x[0] for x in v):7.1f} {statistics.median(x[2] for x in v):7.1f} {statistics.median(x[3] for x in v):7.1f}   {len(v)} times")
        ROWS.append(dict(build=b, events=runs))
    for b in names:
        for i in range(3):
            try: fresh(b); EXE = BUILDS[b]; XPERF and sampled(f"{b}-{i + 1}")
            except Exception: traceback.print_exc(); subprocess.run([XPERF, "-stop"], capture_output=True)

def record():
    global EXE
    for i in range(int(E.get("SAMPLES", "8"))):
        for b in list(BUILDS)[::1 if i % 2 else -1]:
            try: fresh(b); EXE = BUILDS[b]; sampled(f"{b}-{i + 1}")
            except Exception: traceback.print_exc(); subprocess.run([XPERF, "-stop"], capture_output=True)
def faults():
    """Every first touch of a page and every file opened by the app in a start, once without and once with calls; a piece of plain work to compare processors"""
    global EXE
    cpu = lambda f: min((lambda s: (f(), now() - s)[1])(now()) for _ in range(7)) * 1000
    def loop():
        x = 1.0
        for i in range(400000): x = (x * 1.0000001 + i) % 1000003
    import zlib, hashlib
    d = bytes(i * i % 251 for i in range(1 << 20)); print("   processor:", shell("(Get-CimInstance Win32_Processor).Name"), "| plain loop", round(cpu(loop), 1), "ms | zlib", round(cpu(lambda: zlib.compress(d, 6)), 1), "ms | copy 16 MB", round(cpu(lambda: bytearray(d * 16)), 1), "ms", flush=True)
    for i in range(int(E.get("SAMPLES", "4"))):
        for b in BUILDS:
            for calls in (False, True):
                label = f"{b}-{i + 1}-{'calls' if calls else 'plain'}"
                try:
                    fresh(b); EXE = BUILDS[b]; etl, out = OUT / f"{label}.etl", OUT / f"{label}.csv"; run = lambda *a, t=400: subprocess.run([str(x) for x in a], capture_output=True, text=True, errors="replace", timeout=t)
                    r = run(XPERF, "-on", "PROC_THREAD+LOADER+ALL_FAULTS+HARD_FAULTS+FILE_IO+FILE_IO_INIT+FILENAME", *(["-stackwalk", "PagefaultTransition+PagefaultDemandZero+PagefaultCopyOnWrite+PagefaultHard+FileCreate"] if calls else []), "-BufferSize", "1024", "-MinBuffers", "256", "-MaxBuffers", "768", "-f", etl)
                    if r.returncode: say("xperf:", (r.stdout + r.stderr)[:600]); continue
                    time.sleep(.3); s = now(); q = popen({"FLECTAR_STARTUP_METRICS": "1"}, err=subprocess.PIPE); h = k.OpenProcess(0x1F0FFF, False, q.pid); into, ready = [], threading.Event()
                    threading.Thread(target=listen, args=(q, s, h, into, ready), daemon=True).start(); ready.wait(20); time.sleep(.3); run(XPERF, "-stop"); pid = q.pid; finish(q); run(XPERF, "-i", etl, "-o", out, "-a", "dumper")
                    mine, keep, kinds, header, times = re.compile(rf"\(\s*{pid}\)"), 0, collections.Counter(), True, set()
                    with open(out, encoding="utf-8", errors="replace") as f, gzip.open(OUT / f"{label}.csv.gz", "wt", encoding="utf-8") as g_:
                        for line in f:
                            if header: g_.write(line); header = not line.startswith("EndHeader"); continue
                            if line.lstrip().startswith("Stack,"):
                                c = line.split(",", 3)
                                if (c[1].strip(), c[2].strip()) in times: g_.write(line)
                            elif mine.search(line):
                                c = [x.strip() for x in line.split(",")]; kinds[c[0]] += 1; g_.write(line)
                                if len(c) > 3: times.add((c[1], c[3]))
                    print("   ==", label, "pid", pid, "events:", [(round(t, 1), n) for t, n, *_ in into], dict(kinds.most_common(14)), flush=True)
                    for f in (etl, out): f.unlink(missing_ok=True)
                except Exception as e_: traceback.print_exc(); BAD.append(f"{label}: {e_!r}"); subprocess.run([XPERF, "-stop"], capture_output=True)
# --- four programs side by side: twenty starts, and own memory on the welcome screen and with the list
def four():
    names = list(BUILDS); film(names[0], 99) if fresh(names[0]) is None else None
    for b in names: fresh(b); film(b, 99)
    clock(); n = int(E.get("ROUNDS", "20")); seen_ = []
    for i in range(1, n + 1):
        for b in names[i % len(names):] + names[:i % len(names)]: fresh(b); seen_.append(film(b, i))
    print("\n== median (lowest to highest, starts), ms; readable: nine tenths of the list as it ends up")
    f = lambda v: f"{statistics.median(v):6.1f} ({min(v):.1f} to {max(v):.1f}, {len(v)})"; get = {"window": lambda x: x["window"], "first picture": lambda x: x["film"][0]["ms"], "list readable": lambda x: next(y["ms"] for y in x["film"] if y["list_as_at_the_end"] >= .9), "last change": lambda x: x["film"][-1]["ms"], "pictures": lambda x: len(x["film"]), "processor time": lambda x: x["cpu"]}
    for key_, g_ in get.items(): print(f"{key_:16}", " | ".join(f"{b} " + f([g_(x) for x in seen_ if x["build"] == b]) for b in names))
def memory():
    names = list(BUILDS)
    for i in range(1, int(E.get("ROUNDS", "3")) + 1):
        for b in names[i % len(names):] + names[:i % len(names)]:
            for kind in ("welcome", "list"):
                a = None
                try:
                    clear() if kind == "welcome" else fresh(b); CACHE.mkdir(parents=True, exist_ok=True); (CACHE / "update-check.json").write_text(json.dumps({"checked_at": int(time.time() * 1000), "newest": None, "dismissed": None}))
                    a = App(b); a.place(); a.until(START + 15); m, _ = p.measure(a.h); ROWS.append(dict(build=b, round=i, kind=kind, private=m["private_bytes"], own=round(sum(m["own_in_ws"].values()), 2), libraries=len(p.loaded(a.h)))); say(b, i, kind, ROWS[-1])
                    if i == 1: a.shot(kind, 1)
                except Exception as e_: traceback.print_exc(); BAD.append(f"{b} {kind}: {e_!r}")
                finally: a and a.end()
    print("\n== median (lowest to highest, times), MB")
    for kind in ("welcome", "list"):
        for key_ in ("own", "private", "libraries"): print(f"{kind:8} {key_:10}", " | ".join(f"{b} {statistics.median(v):.2f} ({min(v):.2f} to {max(v):.2f}, {len(v)})" for b in names for v in [[x[key_] for x in ROWS if x["build"] == b and x["kind"] == kind]] if v))
# --- an accent as the very first key, what a screen reader finds, the chosen icon on the shortcuts
def shell(text, *a): r = subprocess.run(["powershell", "-NoProfile", "-Command", text], capture_output=True, text=True, errors="replace", timeout=180); return (r.stdout + r.stderr).strip()
def heard(hwnd): return shell(f"""Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes; [Console]::OutputEncoding = [Text.Encoding]::UTF8; $e = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]{hwnd})
foreach ($i in 1..2) {{ $all = $e.FindAll('Descendants', [System.Windows.Automation.Condition]::TrueCondition); Start-Sleep 2 }}
foreach ($x in $all) {{ $v = $null; $t = ''; if ($x.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$v)) {{ $t = $v.Current.Value }}; "$($x.Current.ControlType.ProgrammaticName)|$($x.Current.Name)|$t" }}""")
def links(): return shell("""$s = New-Object -ComObject WScript.Shell; Get-ChildItem ([Environment]::GetFolderPath('Programs')) -Filter 'Flectar*.lnk' | % { "$($_.Name) icon=$($s.CreateShortcut($_.FullName).IconLocation) written=$($_.LastWriteTime.ToString('HH:mm:ss.fff'))" }""")
def icon(name):
    c = sqlite3.connect(DATA / "flectar-mail.db"); j = json.loads(c.execute("SELECT value FROM app_settings WHERE key = 'settings'").fetchone()[0]); j["appIcon"] = name; c.execute("UPDATE app_settings SET value = ? WHERE key = 'settings'", (json.dumps(j),)); c.commit(); c.close()
def checks():
    said = {}; home = Path(E["LOCALAPPDATA"]) / "Programs" / "Flectar Mail"
    def install(b): r = subprocess.run([str(HERE / "setup.exe"), "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"], timeout=300).returncode; time.sleep(2); shutil.copy(BUILDS[b], home / "flectar-mail.exe"); return r
    def run(b, seconds=12):
        global EXE
        EXE = str(home / "flectar-mail.exe"); q = popen(); time.sleep(seconds); h = k.OpenProcess(0x1F0FFF, False, q.pid); n = sorted(p.loaded(h)); up = q.poll() is None; finish(q); return up, len(n)
    for b in BUILDS:
        a = None
        try:
            fresh(b); a = App(b); a.until(12); a.place(); u.LoadKeyboardLayoutW.restype = ctypes.c_void_p; hkl = u.LoadKeyboardLayoutW("00020409", 0x101); u.PostMessageW.argtypes = [w.HWND, w.UINT, ctypes.c_size_t, ctypes.c_ssize_t]; u.PostMessageW(a.hwnd, 0x50, 0, ctypes.c_ssize_t(hkl).value); time.sleep(1); a.click(480, 76); tap(0xDE); tap(ord("E")); time.sleep(2); a.shot("accent", 1); t = heard(a.hwnd); (OUT / f"heard-{b}.txt").write_text(t, encoding="utf-8"); said[b] = t.splitlines()
            say(b, "the search field after ' and e:", [ascii(x) for x in said[b] if x.split("|")[-1].strip()][:4], "|", len(said[b]), "things a screen reader finds")
        except Exception as e_: traceback.print_exc(); BAD.append(f"{b} keys: {e_!r}")
        finally: a and a.end()
        try:
            say(b, "installer:", install(b), links()); fresh(b); icon("blue"); say(b, "blue chosen, first start", run(b), links()); say(b, "an update, before the start:", install(b), links()); say(b, "after it", run(b), links())
            icon("orange"); say(b, "the standard icon again", run(b), links()); say(b, "one more start, nothing to do", run(b), links())
        except Exception as e_: traceback.print_exc(); BAD.append(f"{b} icon: {e_!r}")
    v = list(said); [print("only in", x, sorted(set(said[x]) - set(said[y]))[:12]) for x in v for y in v if x != y]

# --- the rest: a timeline of every thread, then Windows' own record of who woke which thread
def timeline(a, seconds):
    names, last, s, out = {}, p.threads(a.p.pid), now(), []
    while now() - s < seconds:
        time.sleep(.25); n = p.threads(a.p.pid); t = round(now() - s, 2)
        for i, c in n.items():
            if c != last.get(i, 0): names.setdefault(i, p.thread_name(a.h, i)); out.append((t, names[i], c - last.get(i, 0)))
        last = n
    return out
def show(label, tl):
    by = collections.Counter(); [by.update({n: c}) for _, n, c in tl]; moments = []
    for t, n, c in tl:
        if moments and t - moments[-1][1] <= .6: moments[-1][1] = t; moments[-1][2][n] += c
        else: moments.append([t, t, collections.Counter({n: c})])
    print("   ==", label, "wakeups", sum(by.values()), dict(by.most_common(20))); [print(f"   {a:7.2f} s  {sum(c.values()):4}  {dict(c.most_common(9))}") for a, b, c in moments]
def woken(a, label, seconds):
    etl, out = OUT / f"{label}.etl", OUT / f"{label}.csv"; run = lambda *x, t=900: subprocess.run([str(y) for y in x], capture_output=True, text=True, errors="replace", timeout=t); pid = a.p.pid
    r = run(XPERF, "-on", "PROC_THREAD+LOADER+CSWITCH+DISPATCHER", "-stackwalk", "CSwitch+ReadyThread", "-BufferSize", "1024", "-MinBuffers", "256", "-MaxBuffers", "1024", "-f", etl)
    if r.returncode: say("xperf:", (r.stdout + r.stderr)[:400]); return
    tl = timeline(a, seconds); r = run(XPERF, "-stop"); show(label, tl); ROWS.append(dict(label=label, timeline=tl)); say(label, "record:", etl.stat().st_size // 1000000, "MB"); tid = {i: p.thread_name(a.h, i) for i in p.threads(pid)}; run(XPERF, "-i", etl, "-o", out, "-a", "dumper"); etl.unlink(missing_ok=True); names = Names(); names.start()
    mine = f"({pid})"; ready, runs, stacks, begin = {}, [], {}, None; near = lambda c: c.replace(" ", "").endswith(mine)
    with open(out, encoding="utf-8", errors="replace") as f:
        for line in f:
            kind = line[:40].lstrip().split(",", 1)[0]
            if kind == "Stack":
                c = [x.strip() for x in line.split(",")]
                if not c[1].isdigit(): continue
                key = (int(c[1]), c[2])
                if key in stacks: stacks[key].append(int(c[4], 16)) if c[4].startswith("0x") else None
            elif kind in ("CSwitch", "ReadyThread", "I-Start", "I-DCStart", "I-DCEnd"):
                c = [x.strip() for x in line.split(",")]
                if not c[1].isdigit(): continue
                t = int(c[1]); begin = t if begin is None else begin
                if kind == "CSwitch" and near(c[2]): runs.append((t, c[3], ready.pop(c[3], None))); stacks[t, c[3]] = []
                elif kind == "ReadyThread" and near(c[4]): ready[c[5]] = (t, c[2], c[3]); stacks[t, c[3]] = []
                elif kind.startswith("I-") and near(c[2]):
                    hx = [x for x in c if x.startswith("0x")]; path = c[-1].strip('"')
                    if len(hx) >= 2: names.add(int(hx[0], 16), int(hx[1], 16), re.sub(r"(?i)^\\device\\harddiskvolume\d+", "D:" if "\\a\\" in path.lower() else "C:", path))
    out.unlink(missing_ok=True); told_ = lambda st, n: " < ".join(x for x in (told(names.of(q)) for q in st) if x != "kernel!")[:n]
    print("   ==", label, len(runs), "switches in", seconds, "s, libraries", len(names.mods)); groups = collections.Counter()
    for t, th, r in runs:
        st = stacks.get((t, th), []); rs = stacks.get((r[0], r[2]), []) if r else []; what = (re.sub(r" \d+", "", tid.get(th, "gone")), told_(st, 420), r[1] if r else "nobody", told_(rs, 420)); groups[what] += 1
        print(f"   {(t - begin) / 1e6:8.3f} s  {tid.get(th, th):34} waited in {what[1][:230]}  || woken by {what[2]} {tid.get(r[2], r[2]) if r else ''} {what[3][:230]}")
    print("   ==", label, "together, most often first"); [print(f"   {n:4}  {x[0]}\n           waited in {x[1]}\n           woken by  {x[2]}: {x[3]}") for x, n in groups.most_common(60)]
def rest():
    long, short = float(E.get("LONG", "330")), float(E.get("TRACE", "100"))
    for b in BUILDS:
        for kind in E.get("KINDS", "list tray").split():
            try:
                a = None; fresh(b); a = App(b, True); a.until(START)
                if kind == "tray": u.PostMessageW(a.hwnd, 0x10, 0, 0)
                a.until(float(E.get("FROM", START + 40))); woken(a, f"{b}-{kind}", long); a.alive()
            except Exception as e_: traceback.print_exc(); BAD.append(f"{b} {kind}: {e_!r}"); XPERF and subprocess.run([XPERF, "-stop"], capture_output=True)
            finally: a and a.end()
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
say("xperf:", XPERF); {"faults": faults, "record": record, "start": start, "rest": rest, "four": four, "memory": memory, "checks": checks}[WHAT](); undo and undo()
(OUT / "rows.json").write_text(json.dumps(ROWS)); print("== what went wrong:", BAD or "nothing")
