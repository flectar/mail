"""win-start.py EXE OUT : the released app's start on Windows, step by step, without mail (welcome screen) and with the made-up mailbox of docs/performance.md.
Four kinds of starts: as anybody would (when the window shows, when the list stands on the screen, processor time by then), with the app's own start events,
under a small debugger (when each library and thread comes), and with Windows' own sampling (where the main thread's time goes, by library). All mail is made up and on this machine."""
import collections, ctypes, glob, gzip, json, os, re, shutil, statistics, struct, subprocess, sys, threading, time
from ctypes import wintypes as w
from pathlib import Path
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import made, winproc as p
EXE, OUT = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(); OUT.mkdir(parents=True, exist_ok=True)
DATA, CACHE = Path(os.environ["APPDATA"]) / "flectar-mail", Path(os.environ["LOCALAPPDATA"]) / "flectar-mail"
made.OUT, made.DATA = OUT, DATA; N = int(os.environ.get("N", "6"))
now = time.perf_counter; BEGAN = now(); REPORT = {}
def say(*a): print(f"{now() - BEGAN:6.1f}", *a, flush=True)
k, u, g = p.k, p.u, p.g
k.QueryProcessCycleTime.argtypes = [w.HANDLE, ctypes.POINTER(ctypes.c_uint64)]; u.ClientToScreen.argtypes = [w.HWND, ctypes.POINTER(w.POINT)]
ctypes.WinDLL("winmm").timeBeginPeriod(1)
def cycles(h): c = ctypes.c_uint64(); k.QueryProcessCycleTime(h, ctypes.byref(c)); return c.value
def speed():
    h = k.OpenProcess(0x1F0FFF, False, os.getpid()); a, s = cycles(h), now()
    while now() - s < .5: pass
    return (cycles(h) - a) / (now() - s) / 1000
def popen(env=None, flags=0, err=subprocess.DEVNULL): return subprocess.Popen([str(EXE)], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=err, env=dict(os.environ, **(env or {})), creationflags=flags)
def end(q):
    subprocess.run(["taskkill", "/F", "/PID", str(q.pid)], capture_output=True)
    try: q.wait(20)
    except subprocess.TimeoutExpired: say("did not end")
    time.sleep(.7)

class Strip:
    """A narrow part of the screen, read again and again."""
    def __init__(self, width=16, height=520):
        for f in (u.GetDC, g.CreateCompatibleDC, g.CreateDIBSection, g.SelectObject): f.restype = w.HANDLE
        self.w, self.h = width, height; self.s = w.HANDLE(u.GetDC(None)); self.m = w.HANDLE(g.CreateCompatibleDC(self.s)); head = (ctypes.c_int * 10)(40, width, -height, 1 | 32 << 16); self.bits = ctypes.c_void_p()
        d = w.HANDLE(g.CreateDIBSection(self.s, head, 0, ctypes.byref(self.bits), None, 0)); g.SelectObject(self.m, d)
    def look(self, x, y): g.BitBlt(self.m, 0, 0, self.w, self.h, self.s, x, y, 0x00CC0020); g.GdiFlush(); return ctypes.string_at(self.bits, self.w * self.h * 4)
    def colors(self, look): return len(set(struct.unpack(f"<{self.w * self.h}I", look)))
STRIP = Strip(); PLACE = None; SHARE = .5

def plain(seconds=2.2, many=24):
    """As anybody starts it. A strip of the window is compared with what was on the screen there before."""
    global PLACE
    last = before = STRIP.look(*PLACE) if PLACE else None; s = now(); q = popen(); r = {"created": (now() - s) * 1000}; h = k.OpenProcess(0x1F0FFF, False, q.pid); org = None; most = 0
    while now() - s < seconds:
        if org is None:
            hwnd, size = p.window(q.pid)
            if not hwnd: time.sleep(.001); continue
            r["window"] = (now() - s) * 1000; r["window_cpu"] = cycles(h) / MS; o = w.POINT(0, 0); u.ClientToScreen(hwnd, ctypes.byref(o)); org = PLACE = (o.x + int(size[0] * SHARE), o.y + 150); r["size"] = size
        a = STRIP.look(*org); t = (now() - s) * 1000
        if a == last: continue
        last = a
        if a == before: continue
        n = STRIP.colors(a); most = max(most, n); r["last"] = t; r["last_cpu"] = cycles(h) / MS
        if "drawn" not in r: r["drawn"] = t; r["drawn_cpu"] = cycles(h) / MS
        if n >= many and "text" not in r: r["text"] = t; r["text_cpu"] = cycles(h) / MS
    r["colors"] = most; r["cpu_after"] = cycles(h) / MS; r["libraries"] = len(p.loaded(h)); end(q); return r

EVENT = re.compile(r"FLECTAR_STARTUP_METRIC (\{.*\})")
def listen(q, s, h, into, ready):
    for line in iter(q.stderr.readline, b""):
        t = now() - s; m = EVENT.search(line.decode("utf-8", "replace"))
        if m:
            e = json.loads(m[1]); into.append((t * 1000, e["event"], e.get("elapsed_ms", 0), cycles(h) / MS if h else 0))
            if e["event"] == "core_ready_frame": ready.set()
def events():
    s = now(); q = popen({"FLECTAR_STARTUP_METRICS": "1"}, err=subprocess.PIPE); h = k.OpenProcess(0x1F0FFF, False, q.pid); into, ready = [], threading.Event()
    threading.Thread(target=listen, args=(q, s, h, into, ready), daemon=True).start(); ready.wait(20); time.sleep(.6); end(q); return into

class DEBUG_EVENT(ctypes.Structure): _fields_ = [("code", w.DWORD), ("pid", w.DWORD), ("tid", w.DWORD), ("pad", w.DWORD), ("u", ctypes.c_uint8 * 160)]
k.WaitForDebugEvent.argtypes = [ctypes.POINTER(DEBUG_EVENT), w.DWORD]; k.ContinueDebugEvent.argtypes = [w.DWORD, w.DWORD, w.DWORD]
k.GetFinalPathNameByHandleW.argtypes = [w.HANDLE, w.LPWSTR, w.DWORD, w.DWORD]
def name_of(handle):
    t = ctypes.create_unicode_buffer(700); k.GetFinalPathNameByHandleW(handle, t, 700, 0); k.CloseHandle(handle); return t.value.rsplit("\\", 1)[-1].lower()
def loads(seconds=2.5):
    """Every library and thread with its time. The debugger stops the app for each, so the whole takes longer than usual."""
    s = now(); q = popen({"FLECTAR_STARTUP_METRICS": "1", "_NO_DEBUG_HEAP": "1"}, flags=2, err=subprocess.PIPE); into, ready, seen = [], threading.Event(), []
    threading.Thread(target=listen, args=(q, s, None, into, ready), daemon=True).start(); e = DEBUG_EVENT(); gone = first = False
    while not gone:
        if now() - s > seconds and not first: k.TerminateProcess(w.HANDLE(int(q._handle)), 0); first = True
        if now() - s > seconds + 20: say("the debugger waits in vain"); break
        if not k.WaitForDebugEvent(ctypes.byref(e), 50): continue
        t = (now() - s) * 1000; b = bytes(e.u); how = 0x10002
        if e.code == 6: seen.append((t, "library", name_of(struct.unpack_from("<Q", b)[0])))
        elif e.code == 7: seen.append((t, "library gone", hex(struct.unpack_from("<Q", b)[0])))
        elif e.code == 3: seen.append((t, "process", name_of(struct.unpack_from("<Q", b)[0])))
        elif e.code == 2: seen.append((t, "thread", str(e.tid)))
        elif e.code == 4: seen.append((t, "thread gone", str(e.tid)))
        elif e.code == 5: gone = True
        elif e.code == 1:
            c, = struct.unpack_from("<I", b)
            if c == 0x80000003 and not any(x[1] == "all static libraries" for x in seen): seen.append((t, "all static libraries", ""))
            else: how = 0x80010001; seen.append((t, "exception", hex(c)))
        k.ContinueDebugEvent(e.pid, e.tid, how)
    q.wait(20); time.sleep(.7); return sorted(seen + [(t, "app: " + n, f"{at:.1f} ms after its own beginning") for t, n, at, _ in into])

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
    threading.Thread(target=listen, args=(q, s, h, into, ready), daemon=True).start(); ready.wait(20); time.sleep(.3); r = run(XPERF, "-stop", "-stop", "pictures", "-d", both); pid = q.pid; end(q)
    if not both.exists(): say("xperf, joining:", (r.stdout + r.stderr)[:400]); run(XPERF, "-stop"); run(XPERF, "-stop", "pictures"); both = etl
    r = run(XPERF, "-i", both, "-o", out, "-a", "dumper", t=400)
    if not out.exists(): say("xperf:", (r.stdout + r.stderr)[:400]); return
    evaluate(label, out, pid, into)
    for f in (out, etl, user, both): f.unlink(missing_ok=True)
def evaluate(label, out, pid, into):
    names = Names(); names.start(); stacks = collections.defaultdict(list); begin = main = None; mine = re.compile(rf"\(\s*{pid}\)"); listed = max((t for t, n, *_ in into if n == "core_ready_frame"), default=9e9) * 1000; samples, waits, shown = [], [], []
    with open(out, encoding="utf-8", errors="replace") as f, gzip.open(OUT / f"{label}-own.csv.gz", "wt", encoding="utf-8") as keep:
        for line in f:
            if line.lstrip().startswith("Stack,"):
                c = [x.strip() for x in line.split(",")]
                if main is not None and c[2] == main and c[4].startswith("0x"): stacks[int(c[1])].append(int(c[4], 16)); keep.write(line)
                continue
            if not mine.search(line): continue
            keep.write(line); c = [x.strip() for x in line.split(",")]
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
        if d >= 300: a, site = call(st); print(f"   {t / 1000:7.1f} {d / 1000:6.1f}  {a} ({site})  <- " + " < ".join(told(names.of(x)) for x in st[:7]))
    tot = collections.Counter(); [tot.update({call(st)[0]: d}) for t, d, st in waits]; print("   all waits by call, ms:", [(a, round(d / 1000, 1)) for a, d in tot.most_common(25)])
    print("   pictures and other DXGI events:", collections.Counter(n for _, n in shown).most_common(12)); print("   presentations at:", [t for t, n in shown if "resent" in n and "tart" in n][:60])
    (OUT / f"{label}-modules.json").write_text(json.dumps({hex(b): [hex(e), q_] for b, (e, q_) in names.mods.items()}))

def middle(rows, key): v = [r[key] for r in rows if key in r]; return f"{statistics.median(v):.1f} ({min(v):.1f} to {max(v):.1f}, {len(v)})" if v else "never"
def all_kinds(label):
    say("==", label); rows = []
    for i in range(N): rows.append(plain())
    REPORT[label] = {"plain": rows}; say("first of them:", json.dumps(rows[0]))
    for key in ("created", "window", "drawn", "text", "window_cpu", "drawn_cpu", "text_cpu", "cpu_after", "libraries", "colors"): print(f"   {key:12} {middle(rows, key)}")
    runs = [events() for _ in range(3)]; REPORT[label]["events"] = runs; names = list(dict.fromkeys(n for r in runs for _, n, *_ in r))
    print("   event, ms after the launch, after the app's own beginning, processor time by then")
    for n in names:
        v = [e for r in runs for e in r if e[1] == n]; print(f"   {n:24} {statistics.median(e[0] for e in v):7.1f} {statistics.median(e[2] for e in v):7.1f} {statistics.median(e[3] for e in v):7.1f}   {len(v)} times")
    for i in range(0):
        try: seen = loads()
        except Exception as e: say("debugger failed:", repr(e)); continue
        REPORT[label][f"loads{i}"] = seen; last = 0; say("libraries, threads and events", i + 1)
        for t, what, which in seen: print(f"   {t:7.1f} +{t - last:5.1f}  {what} {which}"); last = t
    for i in range(3):
        try:
            if XPERF: sampled(f"{label}-{i + 1}".replace(" ", "-"))
        except Exception as e: say("sampling failed:", repr(e)); subprocess.run([XPERF, "-stop"], capture_output=True)


# Three builds in turns, each with a store of its own, as an older build can't open a newer one's.
WHAT = sys.argv[3]; BUILDS = dict(a.split("=", 1) for a in sys.argv[4:]); KEEP = Path(os.environ["LOCALAPPDATA"]) / "win-three-stores"; KEEP.mkdir(exist_ok=True); CURRENT = None
def move(a, b):
    for i in range(60):
        try:
            if a.exists(): os.rename(a, b)
            return
        except OSError as e: why = e; time.sleep(.25)
    raise SystemExit(f"can't move {a}: {why!r}")
def use(build, state="mail"):
    """Puts the build's own store in place and the last one's away."""
    global CURRENT, EXE
    if CURRENT != (build, state):
        for d, n in ((DATA, "data"), (CACHE, "cache")):
            if CURRENT: move(d, KEEP / f"{CURRENT[0]}-{CURRENT[1]}-{n}")
            else: shutil.rmtree(d, ignore_errors=True)
            move(KEEP / f"{build}-{state}-{n}", d)
        CURRENT = (build, state)
    EXE = Path(BUILDS[build]).resolve()
def order(i): names = list(BUILDS); return names[i % len(names):] + names[:i % len(names)]
def modules(h):
    """Every library of the process with its folder."""
    ps = p.ps; n = w.DWORD(); a = (ctypes.c_void_p * 1024)(); ps.EnumProcessModulesEx.argtypes = [w.HANDLE, ctypes.c_void_p, w.DWORD, ctypes.POINTER(w.DWORD), w.DWORD]
    ps.GetModuleFileNameExW.argtypes = [w.HANDLE, ctypes.c_void_p, w.LPWSTR, w.DWORD]; ps.EnumProcessModulesEx(h, a, ctypes.sizeof(a), ctypes.byref(n), 3); out = []
    for m in a[:n.value // 8]: t = ctypes.create_unicode_buffer(700); ps.GetModuleFileNameExW(h, m, t, 700); out.append(t.value)
    return out

p.screen(1920, 1080); u.SystemParametersInfoW(20, 0, "", 3); MS = speed(); say("cycles a ms:", round(MS), "processors", os.cpu_count(), "builds", BUILDS)
SERVED = False
for b in BUILDS:
    use(b); q = popen(); store = DATA / "flectar-mail.db"; s = now()
    while not made.ask("SELECT 1 FROM labels") and now() - s < 60: time.sleep(.5)
    time.sleep(3); end(q); made.add_account(store); p.password(json.loads((DATA / "keyring.json").read_text())["service"], "1:password", made.WORD)
    if not SERVED: made.mailbox(); SERVED = True
    q = popen(); s = now(); n = 0
    while now() - s < 300 and n < 860: time.sleep(3); n = (made.ask("SELECT count(*) FROM messages WHERE body_state = 'cached'") or [(0,)])[0][0]
    time.sleep(12); p.picture(OUT / f"{b}-list.png"); end(q); (DATA / "tabs.json").unlink(missing_ok=True); say(b, "mail here:", n)
    if n < 860: raise SystemExit("no mailbox")
    use(b, "empty"); q = popen(); time.sleep(6); p.picture(OUT / f"{b}-welcome.png"); end(q)

if WHAT == "starts":
    N, SHARE = int(os.environ.get("ROUNDS", "30")), .34; rows = {b: [] for b in BUILDS}; ev = {b: [] for b in BUILDS}
    for b in BUILDS: use(b); PLACE = None; plain()
    for i in range(N):
        for b in order(i): use(b); rows[b].append(plain())
    keys = ("created", "window", "drawn", "text", "last", "window_cpu", "drawn_cpu", "text_cpu", "last_cpu", "cpu_after", "libraries"); first = next(iter(BUILDS))
    def pairs(a, b): d = [y - x for x, y in zip(a, b)]; lo = sum(x < 0 for x in d); return f"{statistics.median(d):+7.1f}, lower in {lo} of {len(d)}"
    print("ms of the clock and of the processor, median (lowest to highest), and each build against the ones before it, round by round")
    for key in keys:
        for j, b in enumerate(BUILDS):
            v = [r.get(key, float("nan")) for r in rows[b]]; line = f"   {key:11} {b:6} {statistics.median(v):7.1f} ({min(v):.1f} to {max(v):.1f})"
            for a in list(BUILDS)[:j]: line += f" | against {a} {pairs([r.get(key, float('nan')) for r in rows[a]], v)}"
            print(line)
    names = list(dict.fromkeys(n for b in BUILDS for r in ev[b] for _, n, *_ in r))
    for n in names:
        for b in BUILDS:
            v = [next((e for e in r if e[1] == n), None) for r in ev[b]]; v = [e for e in v if e]
            if v: print(f"   {n:24} {b:6} {statistics.median(e[0] for e in v):7.1f} ms after the launch, {statistics.median(e[2] for e in v):7.1f} after its own beginning, processor {statistics.median(e[3] for e in v):7.1f}, {len(v)} times")
    REPORT = {"plain": rows, "events": ev}

if WHAT == "memory":
    rows = collections.defaultdict(list)
    for i in range(int(os.environ.get("ROUNDS", "4"))):
        for state in ("empty", "mail"):
            for b in order(i):
                use(b, state); q = popen(); time.sleep(30); h = k.OpenProcess(0x1F0FFF, False, q.pid); ids = p.threads(q.pid); names = sorted(p.thread_name(h, t) for t in ids); r, libs = p.measure(h)
                r = {"private": r["private_bytes"], "own": round(sum(r["own_in_ws"].values()), 2), "ws": r["working_set"], "libraries": r["libraries"], "threads": len(ids), "names": names, "libs": sorted(libs)}; rows[(state, b)].append(r); end(q)
    for state in ("empty", "mail"):
        for b in BUILDS:
            v = rows[(state, b)]; print(f"   {state:6} {b:6} " + ", ".join(f"{key} {statistics.median(x[key] for x in v):.2f} ({min(x[key] for x in v)} to {max(x[key] for x in v)})" for key in ("private", "own", "ws", "libraries", "threads")))
        for b in BUILDS: say(state, b, "threads:", rows[(state, b)][-1]["names"]); say(state, b, "libraries:", " ".join(rows[(state, b)][-1]["libs"]))
    REPORT = {f"{s}-{b}": v for (s, b), v in rows.items()}
(OUT / "report.json").write_text(json.dumps(REPORT)); shutil.rmtree(KEEP, ignore_errors=True); say("done")
