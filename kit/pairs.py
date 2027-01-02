"""pairs.py OLD.app NEW.app OUT : two builds' starts in turns on a Mac, without and with mail; their menus, item by item; their memory a minute after the start. All mail is made up and on this machine."""
import ctypes, difflib, json, os, shutil, statistics, subprocess, sys, time
from pathlib import Path
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import axmenu, made, macstat
APPS = {"old": Path(sys.argv[1]).resolve(), "new": Path(sys.argv[2]).resolve()}; OUT = Path(sys.argv[3]).resolve(); OUT.mkdir(parents=True, exist_ok=True)
DATA, CACHE = Path.home() / "Library/Application Support/flectar-mail", Path.home() / "Library/Caches/flectar-mail"; KEYS = Path.home() / "Library/Keychains/made.keychain-db"
made.OUT, made.DATA = OUT, DATA; N = int(os.environ.get("N", "20")); M = int(os.environ.get("M", "3")); now = time.perf_counter; BEGAN = now(); REPORT = {}
def say(*a): print(f"{now() - BEGAN:6.1f}", *a, flush=True)
def sh(*c, limit=120):
    try: r = subprocess.run([str(x) for x in c], capture_output=True, text=True, timeout=limit); return r.stdout + r.stderr
    except subprocess.TimeoutExpired: return f"{c[0]}: took too long"
def reader(app):
    sign = subprocess.run(["codesign", "-dvvv", str(app)], capture_output=True, text=True).stderr; facts = dict(l.split("=", 1) for l in reversed(sign.splitlines()) if "=" in l)
    team = facts.get("TeamIdentifier", "not set"); return f"teamid:{team}" if team != "not set" else f"cdhash:{facts['CDHash'].lower()}"
def password(service, account, secret):
    who = ",".join(reader(a) for a in APPS.values())
    for c in (("create-keychain", "-p", secret, KEYS), ("set-keychain-settings", KEYS), ("list-keychains", "-d", "user", "-s", KEYS), ("default-keychain", "-s", KEYS), ("unlock-keychain", "-p", secret, KEYS),
              ("add-generic-password", "-s", service, "-a", account, "-w", secret, "-A", KEYS), ("set-generic-password-partition-list", "-S", f"apple-tool:,apple:,{who}", "-s", service, "-a", account, "-k", secret, KEYS)):
        r = subprocess.run(["security", *map(str, c)], capture_output=True, text=True, timeout=60)
        if r.returncode: say("security", c[0], r.stderr[:300])
V = ctypes.c_void_p; cf = ctypes.CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation"); cg = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
cg.CGWindowListCopyWindowInfo.argtypes = [ctypes.c_uint32, ctypes.c_uint32]; cg.CGWindowListCopyWindowInfo.restype = V
cf.CFArrayGetCount.argtypes = [V]; cf.CFArrayGetCount.restype = ctypes.c_long; cf.CFArrayGetValueAtIndex.argtypes = [V, ctypes.c_long]; cf.CFArrayGetValueAtIndex.restype = V
cf.CFDictionaryGetValue.argtypes = [V, V]; cf.CFDictionaryGetValue.restype = V; cf.CFNumberGetValue.argtypes = [V, ctypes.c_long, V]; cf.CFRelease.argtypes = [V]
KEY = {n: V.in_dll(cg, "kCGWindow" + n) for n in ("OwnerPID", "Bounds", "Alpha", "Layer")}; cg.CGRectMakeWithDictionaryRepresentation.argtypes = [V, V]
def windows(pid):
    """Whether the app's window is on the screen, whether it can be seen, and whether its icon is in the menu bar."""
    a = cg.CGWindowListCopyWindowInfo(1, 0); there = seen = icon = False
    for i in range(cf.CFArrayGetCount(a)):
        d = cf.CFArrayGetValueAtIndex(a, i); n = ctypes.c_int32(); cf.CFNumberGetValue(cf.CFDictionaryGetValue(d, KEY["OwnerPID"]), 3, ctypes.byref(n))
        if n.value != pid: continue
        r = (ctypes.c_double * 4)(); cg.CGRectMakeWithDictionaryRepresentation(cf.CFDictionaryGetValue(d, KEY["Bounds"]), r); cf.CFNumberGetValue(cf.CFDictionaryGetValue(d, KEY["Layer"]), 3, ctypes.byref(n))
        alpha = ctypes.c_double(); cf.CFNumberGetValue(cf.CFDictionaryGetValue(d, KEY["Alpha"]), 13, ctypes.byref(alpha))
        if r[2] * r[3] > 10000: there = True; seen = seen or alpha.value > .5
        elif n.value >= 20 and r[3] < 60: icon = True
    cf.CFRelease(a); return there, seen, icon
def cpu(pid):
    r = macstat.RusageInfoV2(); macstat._libc.proc_pid_rusage(pid, 2, ctypes.byref(r)); return (r.user_time + r.system_time) * macstat._timebase.numer / macstat._timebase.denom / 1e6
for n, res, args in (("CGMainDisplayID", ctypes.c_uint32, []), ("CGDisplayCreateImage", V, [ctypes.c_uint32]), ("CGDisplayCreateImageForRect", V, [ctypes.c_uint32, ctypes.c_double * 4]), ("CGImageGetWidth", ctypes.c_size_t, [V]), ("CGImageGetHeight", ctypes.c_size_t, [V]),
                     ("CGImageGetBytesPerRow", ctypes.c_size_t, [V]), ("CGImageGetDataProvider", V, [V]), ("CGDataProviderCopyData", V, [V]), ("CGImageRelease", None, [V])): x = getattr(cg, n); x.restype = res; x.argtypes = args
class Rect(ctypes.Structure): _fields_ = [(n, ctypes.c_double) for n in "xywh"]
cg.CGDisplayCreateImageForRect.argtypes = [ctypes.c_uint32, Rect]; cf.CFDataGetBytePtr.argtypes = [V]; cf.CFDataGetBytePtr.restype = V; cf.CFDataGetLength.argtypes = [V]; cf.CFDataGetLength.restype = ctypes.c_long
def pixels(rect=None):
    i = cg.CGDisplayCreateImageForRect(cg.CGMainDisplayID(), Rect(*rect)) if rect else cg.CGDisplayCreateImage(cg.CGMainDisplayID())
    if not i: return 0, 0, 0, b""
    d = cg.CGDataProviderCopyData(cg.CGImageGetDataProvider(i)); r = cg.CGImageGetWidth(i), cg.CGImageGetHeight(i), cg.CGImageGetBytesPerRow(i), ctypes.string_at(cf.CFDataGetBytePtr(d), cf.CFDataGetLength(d)); cf.CFRelease(d); cg.CGImageRelease(i); return r
def colored(b): return len(b) > 3 and b[0] > 190 and b[1] < 90 and b[2] > 190
def find_color():
    """The middle of the page in one color, on the whole screen."""
    w, h, row, b = pixels(); at = [(x, y) for y in range(0, h, 8) for x in range(0, w, 8) if colored(b[y * row + x * 4:y * row + x * 4 + 4])]
    return (statistics.median(x for x, _ in at), statistics.median(y for _, y in at)) if len(at) > 50 else None
def popen(app): return subprocess.Popen([str(APPS[app] / "Contents/MacOS/flectar-mail")], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
def end(q): q.kill(); q.wait(20); time.sleep(.7)
SPOT = None
def start(app, menus=False, seconds=2.0, message=False):
    """With `menus` the app is asked for its menu bar all the time, which takes some of its own."""
    if message: (DATA / "tabs.json").write_text(json.dumps(message))
    s = now(); q = popen(app); r = {}; e = axmenu.app(q.pid) if menus else None
    while now() - s < seconds:
        there, seen, icon = windows(q.pid); t = (now() - s) * 1000
        for name, is_so in (("window", there), ("seen", seen), ("icon", icon)):
            if is_so and name not in r: r[name] = t
        if there and "window_cpu" not in r: r["window_cpu"] = cpu(q.pid)
        if menus and "menus" not in r and len(axmenu.titles(e) or []) > 3: r["menus"] = (now() - s) * 1000
        if message and there and "message" not in r and colored(pixels((SPOT[0], SPOT[1], 2, 2))[3]): r["message"] = (now() - s) * 1000
        time.sleep(.001)
    r["cpu_after"] = cpu(q.pid); end(q); return r
def middle(v): return f"{statistics.median(v):7.1f} ({min(v):.1f} to {max(v):.1f}, {len(v)})" if v else "never"
def show(label, rows):
    say("==", label); REPORT[label] = rows
    for key in ("window", "seen", "window_cpu", "message", "icon", "menus", "cpu_after"):
        v = {a: [r[key] for r in rows[a] if key in r] for a in APPS}
        if v["old"] or v["new"]: print(f"   {key:11} old {middle(v['old'])}   new {middle(v['new'])}")
    for key in ("window", "message", "menus", "icon"):
        d = [n[key] - o[key] for o, n in zip(rows["old"], rows["new"]) if key in o and key in n]
        if d: print(f"   {key}, new less old, pair by pair:", middle(d), flush=True)
def pairs(label, n, **more):
    rows = {a: [] for a in APPS}
    for i in range(n):
        for a in (("old", "new") if i % 2 else ("new", "old")): rows[a].append(start(a, **more))
    show(label, rows)
def message_pairs():
    """The app opens the message that was open when it ended."""
    global SPOT
    thread = made.ask("SELECT thread_id FROM messages WHERE subject = 'A page in one color'"); say("the message:", thread)
    tabs = {"tabs": [{"location": {"workspace": "mail", "scope": "Unified Inbox", "query": "", "filter": "All mail", "conversation": thread[0][0]}, "title": "", "title_mailbox": {"scope": "Unified Inbox"}, "scroll": {"list": 0.0, "reader": 0.0}}], "active": 0}
    (DATA / "tabs.json").write_text(json.dumps(tabs)); q = popen("old"); time.sleep(6); SPOT = find_color(); sh("screencapture", "-x", OUT / "message.png"); end(q); say("its place on the screen:", SPOT)
    if SPOT: s = now(); [pixels((SPOT[0], SPOT[1], 2, 2)) for _ in range(20)]; say("one look takes ms:", round((now() - s) * 50, 2)); pairs("mailbox, with a message open", N, message=tabs)
    (DATA / "tabs.json").unlink(missing_ok=True)
def memory(label):
    rows = {a: [] for a in APPS}
    for i in range(M):
        for a in APPS:
            q = popen(a); time.sleep(60); f = sh("footprint", q.pid); r = macstat.rusage(q.pid); rows[a].append(r["footprint_mib"]); (OUT / f"{label}-{a}-{i + 1}-footprint.txt".replace(" ", "-")).write_text(f)
            if i == 0: (OUT / f"{label}-{a}-libraries.txt".replace(" ", "-")).write_text(sh("vmmap", "-summary", q.pid) + sh("vmmap", q.pid)[:4000000])
            end(q)
    REPORT["memory " + label] = rows; say("== memory after 60 s, MiB,", label, "| old", middle(rows["old"]), "| new", middle(rows["new"]))
def menus(label):
    got = {}
    for a in APPS:
        q = popen(a); time.sleep(5); got[a] = axmenu.dump(axmenu.app(q.pid)); sh("screencapture", "-x", OUT / f"menus-{label}-{a}.png"); (OUT / f"menus-{label}-{a}.txt").write_text("\n".join(got[a])); end(q)
    d = list(difflib.unified_diff(got["old"], got["new"], "old", "new", lineterm="", n=0)); say("== menus", label, len(got["old"]), "and", len(got["new"]), "items,", "the same" if not d else "not the same"); print("\n".join(d[:80]), flush=True)
def language(code): sh("defaults", "write", "com.flectar.mail", "AppleLanguages", "-array", code) if code else sh("defaults", "delete", "com.flectar.mail", "AppleLanguages")

def job(name, f, *a, **more):
    try: f(*a, **more)
    except Exception as error: say("FAILED", name, type(error).__name__, error)
    (OUT / "report.json").write_text(json.dumps(REPORT))
say(sh("sw_vers").replace("\n", " "), sh("sysctl", "-n", "hw.model", "hw.ncpu").replace("\n", " "), "may read menus:", axmenu.trusted())
for a in APPS: print("  ", a, sh("defaults", "read", APPS[a] / "Contents/Info", "CFBundleIdentifier").strip(), reader(APPS[a]))
def clear():
    for d in (DATA, CACHE): shutil.rmtree(d, ignore_errors=True)
clear()
for a in APPS: start(a, seconds=10)
job("pairs", pairs, "welcome", N)
job("menus asked", pairs, "welcome, with the menus asked for", 8, menus=True)
for code in (None, "ja", "de"): language(code); job("menus", menus, "welcome-" + (code or "en"))
language(None); clear()
q = popen("old"); store = DATA / "flectar-mail.db"; s = now()
while not made.ask("SELECT 1 FROM labels") and now() - s < 60: time.sleep(.5)
time.sleep(3); end(q); made.add_account(store); password(json.loads((DATA / "keyring.json").read_text())["service"], "1:password", made.WORD); made.mailbox()
q = popen("old"); s = now(); last = 0
while now() - s < 300:
    n = (made.ask("SELECT count(*) FROM messages WHERE body_state = 'cached'") or [(0,)])[0][0]
    if n != last: say("mail here:", n); last = n
    if n >= 861: break
    time.sleep(3)
time.sleep(12); end(q); (DATA / "tabs.json").unlink(missing_ok=True)
for a in APPS: start(a, seconds=5)
job("pairs", pairs, "mailbox", N)
job("message", message_pairs)
job("menus asked", pairs, "mailbox, with the menus asked for", 8, menus=True)
for code in (None, "ja"): language(code); job("menus", menus, "mailbox-" + (code or "en"))
language(None); job("memory", memory, "mailbox"); say("done")
