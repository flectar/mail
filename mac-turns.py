"""mac-turns.py OUT NAME=APP... : starts of several builds with mail in turns on one Mac: first without a profiler (processor time, window), then under the Time Profiler. Each build has a store of its own. All mail is made up and on this machine."""
import ctypes, json, os, re, shutil, statistics, subprocess, sys, threading, time
from pathlib import Path
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import made, macstat, prof_read
ROOT = Path(sys.argv[1]).resolve(); ROOT.mkdir(parents=True, exist_ok=True); BUILDS = {x.split("=", 1)[0]: Path(x.split("=", 1)[1]).resolve() for x in sys.argv[2:]}; KEEP = Path.home() / "turns"; OUT = ROOT; APP = EXE = None
DATA, CACHE = Path.home() / "Library/Application Support/flectar-mail", Path.home() / "Library/Caches/flectar-mail"; KEYS = Path.home() / "Library/Keychains/made.keychain-db"
made.OUT, made.DATA = OUT, DATA; N = int(os.environ.get("N", "20")); now = time.perf_counter; BEGAN = now(); REPORT = {}
def say(*a): print(f"{now() - BEGAN:6.1f}", *a, flush=True)
def sh(*c, limit=120):
    try: r = subprocess.run([str(x) for x in c], capture_output=True, text=True, timeout=limit); return r.stdout + r.stderr
    except subprocess.TimeoutExpired: return f"{c[0]}: took too long"
def password(service, account, secret):
    """In a keychain of its own, which only this machine has, and which lets the app at it."""
    sign = subprocess.run(["codesign", "-dvvv", str(APP)], capture_output=True, text=True).stderr; facts = dict(l.split("=", 1) for l in reversed(sign.splitlines()) if "=" in l)
    team = facts.get("TeamIdentifier", "not set"); reader = f"teamid:{team}" if team != "not set" else f"cdhash:{facts['CDHash'].lower()}"
    new = [] if KEYS.exists() else [("create-keychain", "-p", secret, KEYS), ("set-keychain-settings", KEYS), ("list-keychains", "-d", "user", "-s", KEYS), ("default-keychain", "-s", KEYS), ("unlock-keychain", "-p", secret, KEYS)]
    for c in (*new, ("delete-generic-password", "-s", service, "-a", account, KEYS), ("add-generic-password", "-s", service, "-a", account, "-w", secret, "-A", KEYS), ("set-generic-password-partition-list", "-S", f"apple-tool:,apple:,{reader}", "-s", service, "-a", account, "-k", secret, KEYS)):
        r = subprocess.run(["security", *map(str, c)], capture_output=True, text=True, timeout=60)
        if r.returncode and c[0] != "delete-generic-password": say("security", c[0], r.stderr[:300])


cf = ctypes.CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation"); cg = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics"); V = ctypes.c_void_p
cg.CGWindowListCopyWindowInfo.argtypes = [ctypes.c_uint32, ctypes.c_uint32]; cg.CGWindowListCopyWindowInfo.restype = V
cf.CFArrayGetCount.argtypes = [V]; cf.CFArrayGetCount.restype = ctypes.c_long; cf.CFArrayGetValueAtIndex.argtypes = [V, ctypes.c_long]; cf.CFArrayGetValueAtIndex.restype = V
cf.CFDictionaryGetValue.argtypes = [V, V]; cf.CFDictionaryGetValue.restype = V; cf.CFNumberGetValue.argtypes = [V, ctypes.c_long, V]; cf.CFRelease.argtypes = [V]
OWNER = V.in_dll(cg, "kCGWindowOwnerPID"); BOUNDS = V.in_dll(cg, "kCGWindowBounds"); ALPHA = V.in_dll(cg, "kCGWindowAlpha"); cg.CGRectMakeWithDictionaryRepresentation.argtypes = [V, V]
def window(pid):
    """The size of the largest window of the process on the screen."""
    a = cg.CGWindowListCopyWindowInfo(1, 0); best = 0; size = None
    for i in range(cf.CFArrayGetCount(a)):
        d = cf.CFArrayGetValueAtIndex(a, i); n = ctypes.c_int32(); cf.CFNumberGetValue(cf.CFDictionaryGetValue(d, OWNER), 3, ctypes.byref(n))
        if n.value != pid: continue
        r = (ctypes.c_double * 4)(); cg.CGRectMakeWithDictionaryRepresentation(cf.CFDictionaryGetValue(d, BOUNDS), r)
        if r[2] * r[3] > best: best = r[2] * r[3]; size = (r[2], r[3])
    cf.CFRelease(a); return size if best > 10000 else None
def use(pid):
    r = macstat.RusageInfoV2(); macstat._libc.proc_pid_rusage(pid, 2, ctypes.byref(r)); f = macstat._timebase.numer / macstat._timebase.denom / 1e6; return (r.user_time + r.system_time) * f, r.pageins, r.diskio_bytesread / 1e6
def popen(env=None, err=subprocess.DEVNULL): return subprocess.Popen([str(EXE)], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=err, env=dict(os.environ, **(env or {})))
def end(q): q.kill(); q.wait(20); time.sleep(.7)

def profile(label, seconds=5):
    """One start under the profiler. The trace is of the whole machine, so it also shows what the window server does for the window."""
    trace, xml = OUT / f"{label}.trace", OUT / f"{label}.xml"; shutil.rmtree(trace, ignore_errors=True)
    log = open(OUT / f"{label}.log", "wb"); r = subprocess.Popen(["xcrun", "xctrace", "record", "--template", "Time Profiler", "--all-processes", "--time-limit", f"{seconds + 3}s", "--no-prompt", "--output", str(trace)], stdout=log, stderr=log); s = now()
    while b"Starting recording" not in (OUT / f"{label}.log").read_bytes() and now() - s < 90 and r.poll() is None: time.sleep(.2)
    time.sleep(1.5); s = now(); wall = time.time(); q = popen(); shown = None
    while now() - s < seconds - 1:
        if shown is None:
            size = window(q.pid)
            if size: shown = (now() - s) * 1000; cpu = use(q.pid)[0]
        time.sleep(.002)
    pid = q.pid; end(q)
    try: r.wait(120)
    except subprocess.TimeoutExpired: r.kill()
    if not trace.exists(): say(label, "no trace:", (OUT / f"{label}.log").read_text(errors="replace")[-400:]); return
    e = sh("xcrun", "xctrace", "export", "--input", trace, "--xpath", '/trace-toc/run[@number="1"]/data/table[@schema="time-profile"]', "--output", xml, limit=300)
    if not xml.exists(): say(label, "no export:", e[-400:]); return
    mine, order, others = prof_read.read(xml, pid)
    if not mine: (OUT / f"{label}-head.xml").write_bytes(xml.read_bytes()[:6000])
    began = min((m[0] for m in mine), default=0); main = [m for m in mine if m[1].startswith("Main")]
    json.dump({"label": label, "pid": pid, "shown": shown, "frames": order, "samples": [(round(t - began, 2), th, st) for t, th, st in mine], "others": {round(k * 20 - began, 1): dict(v.most_common(8)) for k, v in sorted(others.items()) if -60 <= k * 20 - began <= 900}}, open(OUT / f"{label}.json", "w"))
    say(label, "window after", round(shown or 0, 1), "ms, processor time by then", round(cpu if shown else 0, 1), "| samples", len(mine), "main thread", len(main), "until the window", sum(m[0] - began < (shown or 0) for m in main), "| export MB", round(xml.stat().st_size / 1e6, 1))
    xml.unlink(); shutil.rmtree(trace, ignore_errors=True)

def use_build(b):
    """The build's own store in the app's place."""
    global APP, EXE, OUT
    APP = BUILDS[b]; EXE = APP / "Contents/MacOS/flectar-mail"; OUT = ROOT / f"prof-{b}"; OUT.mkdir(exist_ok=True)
    for d, n in ((DATA, "data"), (CACHE, "cache")):
        shutil.rmtree(d, ignore_errors=True)
        if (KEEP / b / n).exists(): shutil.copytree(KEEP / b / n, d)
    if b in SERVICE: password(SERVICE[b], "1:password", made.WORD)
def plain(b):
    use_build(b); time.sleep(.5); s = now(); q = popen(); shown = None; at = {}
    while now() - s < 5:
        if shown is None and window(q.pid): shown = (now() - s) * 1000; early = use(q.pid)[0]
        for m in (400, 740, 1000, 2000, 3500):
            if m not in at and (now() - s) * 1000 >= m: at[m] = use(q.pid)[0]
        time.sleep(.002)
    c = use(q.pid)[0]; end(q); return {"build": b, "window": shown, "cpu_window": early if shown else None, "cpu_5s": c, **{f"cpu_{m}": v for m, v in at.items()}}
SERVICE = {}; made.OUT = ROOT; server = False
say(sh("sw_vers").replace("\n", " "), sh("sysctl", "-n", "hw.model", "hw.ncpu").replace("\n", " "), sh("xcrun", "xctrace", "version").strip(), BUILDS); sh("sudo", "mdutil", "-a", "-i", "off"); shutil.rmtree(KEEP, ignore_errors=True)
for b in BUILDS:
    use_build(b); q = popen(); store = DATA / "flectar-mail.db"; s = now()
    while not made.ask("SELECT 1 FROM labels") and now() - s < 60: time.sleep(.5)
    time.sleep(3); end(q); made.add_account(store); made.contacts(store); SERVICE[b] = json.loads((DATA / "keyring.json").read_text())["service"]; password(SERVICE[b], "1:password", made.WORD)
    if not server: made.mailbox(); server = True
    q = popen(); s = now()
    while now() - s < 300 and (made.ask("SELECT count(*) FROM messages WHERE body_state = 'cached'") or [(0,)])[0][0] < 860: time.sleep(2)
    time.sleep(10); say(b, "mails", made.ask("SELECT count(*) FROM messages WHERE body_state = 'cached'"), "after", round(now() - s), "s"); end(q); (DATA / "tabs.json").unlink(missing_ok=True)
    for d, n in ((DATA, "data"), (CACHE, "cache")):
        if d.exists(): shutil.copytree(d, KEEP / b / n, ignore=shutil.ignore_patterns("*.sock"))
names = list(BUILDS); order = lambda i: names[i % len(names):] + names[:i % len(names)]; rows = []
for i in range(1 + int(os.environ.get("PLAIN", "20"))):
    for b in order(i):
        r = plain(b)
        if i: rows.append({"round": i, **r})
(ROOT / "plain.json").write_text(json.dumps(rows))
for b in names:
    x = [r for r in rows if r["build"] == b]; say("plain", b, {k: round(statistics.median(r[k] or 0 for r in x), 1) for k in ("window", "cpu_window", "cpu_400", "cpu_740", "cpu_1000", "cpu_2000", "cpu_3500", "cpu_5s")}, "starts", len(x))
for i in range(int(os.environ.get("PROFILED", "4"))):
    for b in order(i):
        use_build(b)
        try: profile(f"mailbox-{i + 1}")
        except Exception as e: say(b, i, "failed", repr(e))
shutil.rmtree(KEEP, ignore_errors=True)
