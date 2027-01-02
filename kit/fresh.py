"""fresh.py BEFORE.app AFTER.app OUT : first and second starts of fresh copies of two builds, with signatures of their own, in turns and with an open message. Then what the system's services wrote down about each start, and how fast this disk is without the cache. All mail is made up and on this machine."""
import fcntl, mmap, random, secrets, sys
from pathlib import Path
SRC = Path(__file__).resolve().with_name("pairs.py").read_text(); exec(SRC[:SRC.index("\nsay(sh(")])
LIST = None; HOME = OUT.parent / "copies"; HOME.mkdir()
def copy(build, name, own, ask=True):
    """A copy of a build. With `own` it has one more file, and so a signature of its own."""
    app = HOME / name / APPS[build].name; app.parent.mkdir(); sh("ditto", APPS[build], app)
    if not ask: shutil.rmtree(app / 'Contents/Library/LaunchAgents')
    if own:
        (app / "Contents/Resources/word.txt").write_text(secrets.token_hex(16)); r = subprocess.run(["codesign", "--force", "--sign", "-", "--preserve-metadata=identifier,entitlements,flags,runtime", str(app)], capture_output=True, text=True)
        if r.returncode: sys.exit(f"codesign: {r.stderr}")
    return app
def frame(pid):
    """Where the app's largest window is."""
    a = cg.CGWindowListCopyWindowInfo(1, 0); best = None
    for i in range(cf.CFArrayGetCount(a)):
        d = cf.CFArrayGetValueAtIndex(a, i); n = ctypes.c_int32(); cf.CFNumberGetValue(cf.CFDictionaryGetValue(d, KEY["OwnerPID"]), 3, ctypes.byref(n))
        if n.value != pid: continue
        r = (ctypes.c_double * 4)(); cg.CGRectMakeWithDictionaryRepresentation(cf.CFDictionaryGetValue(d, KEY["Bounds"]), r)
        if best is None or r[2] * r[3] > best[2] * best[3]: best = tuple(r)
    cf.CFRelease(a); return best
libc = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True); libc.mmap.restype = ctypes.c_void_p; libc.mmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_longlong]
libc.mincore.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_void_p]; libc.munmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
def program(app): return APPS[app] / "Contents/MacOS/flectar-mail"
def in_memory(path):
    """The part of a file whose pages are in memory, in percent."""
    size = path.stat().st_size; f = os.open(path, os.O_RDONLY); at = libc.mmap(None, size, 1, 1, f, 0); os.close(f); pages = (size + mmap.PAGESIZE - 1) // mmap.PAGESIZE; seen = (ctypes.c_ubyte * pages)()
    if libc.mincore(at, size, seen): return None
    libc.munmap(at, size); return round(100 * sum(x & 1 for x in seen) / pages, 1)
GUARDS = ("smd", "backgroundtaskmanagementd", "trustd", "syspolicyd", "amfid")
def guards():
    """Processor time so far of the system's processes that look at programs, in s."""
    t = dict.fromkeys(GUARDS, 0.0)
    for l in sh("ps", "-axo", "time=,comm=").splitlines():
        at, _, name = l.strip().partition(" "); name = name.strip().rsplit("/", 1)[-1]
        if name in t: m = at.split(":"); t[name] += sum(float(x) * 60 ** i for i, x in enumerate(reversed(m)))
    return t
def disk(pid): i = macstat.RusageInfoV2(); macstat._libc.proc_pid_rusage(pid, 2, ctypes.byref(i)); return i.diskio_bytesread / 1e6, i.pageins
def look(app, seconds, picture=None, beside=False):
    (DATA / "tabs.json").write_text(json.dumps(tabs)); r = {"in_memory": in_memory(program(app))}; before = guards(); after = None; seen_list = []; reader_ = None
    if beside: reader_ = subprocess.Popen(["dd", f"if={program(app)}", "of=/dev/null", "bs=1m"], stderr=subprocess.DEVNULL)
    r["began"] = time.strftime("%H:%M:%S"); s = now(); q = popen(app)
    while now() - s < seconds:
        there, seen, _ = windows(q.pid); t = (now() - s) * 1000
        if reader_ and "beside_took" not in r and reader_.poll() is not None: r["beside_took"] = t
        if there and "window" not in r: r["window"] = t; r["window_cpu"] = cpu(q.pid); r["window_mb"], r["window_pageins"] = disk(q.pid)
        if there:
            b = pixels(LIST)[3]; t = (now() - s) * 1000
            if not seen_list or seen_list[-1][1] != b: seen_list.append((t, b))
            if "message" not in r and colored(pixels((SPOT[0], SPOT[1], 2, 2))[3]): r["message"] = (now() - s) * 1000
        if after is None and t > 6000: after = guards()
        time.sleep(.001)
    after = after or guards(); r["guards"] = {k: round(after[k] - before[k], 2) for k in GUARDS}; r["guards_all"] = sum(r["guards"].values())
    r["cpu_after"] = cpu(q.pid); r["mb"], r["pageins"] = disk(q.pid); r["lists"] = [round(t) for t, _ in seen_list]
    if seen_list: r["list"] = seen_list[-1][0]
    if picture: sh("screencapture", "-x", OUT / f"{picture}.png")
    end(q); return r
KEYS_ = ("read_took", "in_memory", "window", "message", "list", "window_cpu", "window_mb", "window_pageins", "mb", "pageins", "cpu_after", "guards_all", "beside_took")
def line(r): return "  ".join(f"{k} {r[k]:.0f}" for k in KEYS_ if r.get(k) is not None) + f"  {r['guards']}"
KINDS = ("before", "after"); BUILD = {"before": "old", "after": "new"}; ORDER = random.Random(7); FRESH = [f"{k}{i}" for i in range(1, 7) for k in ORDER.sample(KINDS, 2)]; CLICKS = os.environ.get("ONLY") == "clicks"; FRESH = ["after1"] if CLICKS else FRESH; COPIES = 9 if CLICKS else 6
def read_all(app):
    s = now()
    for f in sorted(APPS[app].rglob("*")):
        if f.is_file() and not f.is_symlink():
            with open(f, "rb", buffering=0) as x:
                while x.read(1 << 20): pass
    return (now() - s) * 1000
def first_starts():
    rows = {k: [] for k in KINDS}
    for name in FRESH:
        kind = name[:-1]; took = None
        r = [look(name, 12, f"first-{name}"), look(name, 6.2)]; rows[kind].append(r)
        if took: r[0]["read_took"] = took
        for n, x in enumerate(r): print("  ", name, "start", n + 1, line(x), flush=True)
    REPORT["first"] = rows
    for n in (0, 1):
        for key in KEYS_:
            for k, v in rows.items():
                x = [r[n][key] for r in v if r[n].get(key) is not None]
                if x: print(f"   start {n + 1} {key:14} {k:7} {middle(x)}", flush=True)
cg.CGEventCreateMouseEvent.restype = V; cg.CGEventPost.restype = None; cg.CGEventPost.argtypes = [ctypes.c_uint32, V]
class Point(ctypes.Structure): _fields_ = [("x", ctypes.c_double), ("y", ctypes.c_double)]
cg.CGEventCreateMouseEvent.argtypes = [V, ctypes.c_uint32, Point, ctypes.c_uint32]
def mouse(kind, x, y): e = cg.CGEventCreateMouseEvent(None, kind, Point(x, y), 0); cg.CGEventPost(0, e); cf.CFRelease(e)
RECORD = CACHE / "sign-in-entry.json"
def clicks(app, name):
    """Another message opened 10, 11 and 12 s after the start: when the first and when the last picture of it is there, in ms after the press. And when the app wrote down macOS's answer."""
    (DATA / "tabs.json").write_text(json.dumps(tabs)); RECORD.unlink(missing_ok=True) if name.startswith("first") else None; before = guards(); s = now(); q = popen(app); r = {"first": [], "last": [], "at": []}; place = (w[0] + 700, w[1] + 110, 500, 420); wrote = None
    for i, t in enumerate((10, 11, 12)):
        x, y = w[0] + 480, w[1] + (256, 352, 502)[i]; time.sleep(max(0, s + t - .25 - now())); mouse(5, x, y); time.sleep(max(0, s + t - now())); b = pixels(place)[3]; p = now(); mouse(1, x, y); mouse(2, x, y); first = last = None
        while now() - p < .7:
            c = pixels(place)[3]; at = (now() - p) * 1000
            if c != b: b = c; last = at; first = first or at
        r["first"].append(first); r["last"].append(last); r["at"].append(round(p - s, 2))
        if name.endswith("1"): sh("screencapture", "-x", OUT / f"clicks-{name}-{i + 1}.png")
    while now() - s < 20: wrote = wrote or (round(now() - s, 1) if RECORD.exists() else None); time.sleep(.1)
    after = guards(); r["record"] = wrote; r["guards"] = round(sum(after[k] - before[k] for k in GUARDS), 2); end(q); return r
def press_times():
    """Six fresh copies: the clicks in the first start, which asks after 10 s, and in the next one, which asks nothing."""
    rows = {"first": [], "later": []}
    for n in range(1, COPIES + 1):
        name = f"click{n}"
        for kind in rows: r = clicks(name, f"{kind}{n}"); rows[kind].append(r); print("  ", kind, n, r, flush=True)
    REPORT["clicks"] = rows
    for key in ("first", "last"):
        for i in range(3):
            v = {k: [r[key][i] for r in rows[k] if r[key][i]] for k in rows}; d = [a[key][i] - b[key][i] for a, b in zip(rows["first"], rows["later"]) if a[key][i] and b[key][i]]
            print(f"   click at {10 + i} s, {key} picture: first start {middle(v['first'])}   later start {middle(v['later'])}   pair by pair {middle(d)}", flush=True)
def speed():
    """This disk without the cache: 1 MB pieces in a row, and 16 KB pieces at random places."""
    f = OUT.parent / "speed.bin"; f.write_bytes(b"".join(os.urandom(1 << 20) for _ in range(768))); os.sync(); subprocess.run(["sudo", "-n", "purge"], timeout=120)
    d = os.open(f, os.O_RDONLY); fcntl.fcntl(d, 48, 1); s = now(); n = 0  # F_NOCACHE
    while os.pread(d, 1 << 20, n << 20) and n < 512: n += 1
    row = now() - s; rnd = random.Random(2); places = rnd.sample(range(512 * 64, 768 * 64), 3000); each = []
    for x in places: s = now(); os.pread(d, 1 << 14, x << 14); each.append((now() - s) * 1000)
    os.close(d); f.unlink(); each.sort(); say(f"disk without the cache: {n / row:.0f} MB/s in a row; 16 KB at a random place {statistics.median(each):.2f} ms in the middle, {each[int(.95 * len(each))]:.2f} ms at 95%, {16 * len(each) / sum(each) * 1000 / 1024:.1f} MB/s"); REPORT["disk"] = {"row": n / row, "random_ms": each}
say(sh("sw_vers").replace("\n", " "), sh("sysctl", "-n", "hw.model", "hw.ncpu").replace("\n", " "))
APPS["base"] = copy("old", "base", False); APPS.update({name: copy(BUILD[name[:-1]], name, True) for name in FRESH}); APPS.update({f"click{n}": copy("new", f"click{n}", True) for n in range(1, COPIES + 1)}); print("program MB", round(program("base").stat().st_size / 1e6, 1), "memory", sh("sysctl", "-n", "hw.memsize").strip())
for a in APPS: print("  ", a, reader(APPS[a]))
print(sh("codesign", "-dvv", "--entitlements", "-", APPS["old"]), sh("codesign", "-dvv", "--entitlements", "-", APPS["after1"]), sh("codesign", "--verify", "--deep", APPS["after1"]))
for d in (DATA, CACHE): shutil.rmtree(d, ignore_errors=True)
start("old", seconds=10)
for d in (DATA, CACHE): shutil.rmtree(d, ignore_errors=True)
q = popen("old"); store = DATA / "flectar-mail.db"; s = now()
while not made.ask("SELECT 1 FROM labels") and now() - s < 60: time.sleep(.5)
time.sleep(3); end(q); made.add_account(store); password(json.loads((DATA / "keyring.json").read_text())["service"], "1:password", made.WORD); made.mailbox()
q = popen("old"); s = now(); n = 0
while now() - s < 300 and n < 861: time.sleep(3); n = (made.ask("SELECT count(*) FROM messages WHERE body_state = 'cached'") or [(0,)])[0][0]
say("mail here:", n); time.sleep(12); end(q)
thread = made.ask("SELECT thread_id FROM messages WHERE subject = 'A page in one color'")
tabs = {"tabs": [{"location": {"workspace": "mail", "scope": "Unified Inbox", "query": "", "filter": "All mail", "conversation": thread[0][0]}, "title": "", "title_mailbox": {"scope": "Unified Inbox"}, "scroll": {"list": 0.0, "reader": 0.0}}], "active": 0}
(DATA / "tabs.json").write_text(json.dumps(tabs)); q = popen("old"); time.sleep(6); SPOT = find_color(); w = frame(q.pid); sh("screencapture", "-x", OUT / "message.png"); end(q); say("message at", SPOT, "window", w)
if not SPOT or not w: sys.exit("no message to look for")
LIST = (w[0] + 380, w[1] + 150, 200, 250); (OUT / "list-place.json").write_text(json.dumps([LIST, w])); s = now(); [pixels(LIST) for _ in range(20)]; say("one look at the list takes ms:", round((now() - s) * 50, 2))
for _ in range(3): look("old", 3)
for _ in range(2): look("base", 3)
BEGUN = time.strftime("%Y-%m-%d %H:%M:%S")
CLICKS or (say("== first starts of fresh copies"), job("first", first_starts)); say("== clicks around the question"); job("clicks", press_times); job("disk", speed)
(OUT / "services.txt").write_text(sh("log", "show", "--start", BEGUN, "--info", "--debug", "--style", "compact", "--predicate", 'process IN {"smd", "backgroundtaskmanagementd"}', limit=600)[:60000000])
say("done")
