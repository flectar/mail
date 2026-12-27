"""cold.py OLD.app NEW.app OUT : starts with an open message after `purge` (as after a boot) and without it, in turns; whether the message always comes; what the main thread does until the window. All mail is made up and on this machine."""
import random, sys
from pathlib import Path
SRC = Path(__file__).resolve().with_name("pairs.py").read_text(); exec(SRC[:SRC.index("\ndef job(")])
COLD, WARM = int(os.environ.get("COLD", "20")), int(os.environ.get("WARM", "30")); FONT = max(Path("/System/Library/Fonts").glob("*.tt[cf]"), key=lambda p: p.stat().st_size)
def read_font():
    s = now()
    with open(FONT, "rb", buffering=0) as f:
        while f.read(1 << 20): pass
    return round((now() - s) * 1000, 1)
def purge():
    r = subprocess.run(["sudo", "-n", "purge"], capture_output=True, text=True, timeout=120)
    if r.returncode: say("purge", r.returncode, r.stderr[:200])
    time.sleep(2); windows(os.getpid()); pixels((SPOT[0], SPOT[1], 2, 2) if SPOT else (0, 0, 2, 2))  # what watches is in memory again
def look(app, tabs, most=6.0, note=None):
    """One start with a message, watched until window, icon and message are there. Without a message after 2 s and after `most`: where its color is, and a picture."""
    (DATA / "tabs.json").write_text(json.dumps(tabs)); s = now(); q = popen(app); r = {}; asked = False
    while now() - s < most:
        there, seen, icon = windows(q.pid); t = (now() - s) * 1000
        if there and "window" not in r:
            r["window"] = t; r["window_cpu"] = cpu(q.pid); i = macstat.RusageInfoV2(); macstat._libc.proc_pid_rusage(q.pid, 2, ctypes.byref(i)); r["read_mb"] = i.diskio_bytesread / 1e6
        if icon and "icon" not in r: r["icon"] = t
        if there and "message" not in r and colored(pixels((SPOT[0], SPOT[1], 2, 2))[3]): r["message"] = (now() - s) * 1000
        if "message" in r and "icon" in r: break
        if note and "message" not in r and not asked and t > 2000: asked = True; r["color_at_2s"] = find_color(); sh("screencapture", "-x", OUT / f"{note}-2s.png")
        if q.poll() is not None: r["ended"] = q.returncode; break
        time.sleep(.001)
    if "message" not in r: r["color_at_end"] = find_color(); sh("screencapture", "-x", OUT / f"{note or 'no'}-{app}-end.png")
    r["cpu_after"] = cpu(q.pid) if q.poll() is None else 0; end(q); return r
def tell(label, rows):
    say("==", label); REPORT[label] = rows; rnd = random.Random(1)
    for key in ("window", "message", "icon", "window_cpu", "cpu_after", "read_mb"):
        v = {a: [r[key] for r in rows[a] if key in r] for a in APPS}; d = [n[key] - o[key] for o, n in zip(rows["old"], rows["new"]) if key in o and key in n]
        if not d: print(f"   {key:11} old {middle(v['old'])}   new {middle(v['new'])}"); continue
        b = sorted(statistics.median(rnd.choices(d, k=len(d))) for _ in range(4000))
        print(f"   {key:11} old {middle(v['old'])}   new {middle(v['new'])}   pairs {statistics.median(d):+.1f} (95% {b[100]:+.1f} to {b[3899]:+.1f}), new later in {sum(x > 0 for x in d)} of {len(d)}", flush=True)
    for a in APPS:
        for i, r in enumerate(rows[a]):
            if "message" not in r or r["message"] > 2000: print("   late or no message:", a, i, r, flush=True)
def turns(label, n, tabs, cold):
    rows = {a: [] for a in APPS}
    for i in range(n):
        for a in (("old", "new") if i % 2 else ("new", "old")):
            if cold: purge()
            rows[a].append(look(a, tabs, note=f"{label}-{i}-{a}"))
    tell(label, rows)
def sampled(app, tabs, cold, name, until_window):
    """`sample` waits for the app and looks every ms, for one second or until the window is there."""
    if cold: purge()
    (DATA / "tabs.json").write_text(json.dumps(tabs)); f = OUT / f"sample-{name}-{app}.txt"
    p = subprocess.Popen(["sudo", "-n", "sample", "flectar-mail", "1", "1", "-wait", "-mayDie", "-fullPaths", "-file", str(f)], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True); time.sleep(1.5)
    s = now(); q = popen(app); at = None
    while now() - s < 1.6:
        if at is None and windows(q.pid)[0]:
            at = round((now() - s) * 1000, 1)
            if until_window: break
        time.sleep(.001)
    if not until_window: time.sleep(4)
    end(q)
    try: out = p.communicate(timeout=60)[0]
    except subprocess.TimeoutExpired: subprocess.run(["sudo", "-n", "pkill", "-x", "sample"]); out = p.communicate()[0]
    subprocess.run(["sudo", "-n", "chmod", "a+r", str(f)]); say("sample", name, app, "window after", at, "|", f.stat().st_size if f.exists() else out[-300:])
def job(name, f, *a, **more):
    try: f(*a, **more)
    except Exception as error: say("FAILED", name, type(error).__name__, error)
    (OUT / "report.json").write_text(json.dumps(REPORT))
say(sh("sw_vers").replace("\n", " "), sh("sysctl", "-n", "hw.model", "hw.ncpu").replace("\n", " "))
for a in APPS: print("  ", a, reader(APPS[a]))
for d in (DATA, CACHE): shutil.rmtree(d, ignore_errors=True)
for a in APPS: start(a, seconds=10)
shutil.rmtree(DATA, ignore_errors=True); shutil.rmtree(CACHE, ignore_errors=True)
q = popen("old"); store = DATA / "flectar-mail.db"; s = now()
while not made.ask("SELECT 1 FROM labels") and now() - s < 60: time.sleep(.5)
time.sleep(3); end(q); made.add_account(store); password(json.loads((DATA / "keyring.json").read_text())["service"], "1:password", made.WORD); made.mailbox()
q = popen("old"); s = now(); n = 0
while now() - s < 300 and n < 861: time.sleep(3); n = (made.ask("SELECT count(*) FROM messages WHERE body_state = 'cached'") or [(0,)])[0][0]
say("mail here:", n); time.sleep(12); end(q)
thread = made.ask("SELECT thread_id FROM messages WHERE subject = 'A page in one color'")
tabs = {"tabs": [{"location": {"workspace": "mail", "scope": "Unified Inbox", "query": "", "filter": "All mail", "conversation": thread[0][0]}, "title": "", "title_mailbox": {"scope": "Unified Inbox"}, "scroll": {"list": 0.0, "reader": 0.0}}], "active": 0}
(DATA / "tabs.json").write_text(json.dumps(tabs)); q = popen("old"); time.sleep(6); SPOT = find_color(); sh("screencapture", "-x", OUT / "message.png"); end(q); say("the message's place on the screen:", SPOT)
if not SPOT: sys.exit("no message to look for")
for a in APPS: start(a, seconds=4, message=tabs)
read_font(); warm = [read_font() for _ in range(3)]; purge(); cold = read_font(); say(f"does purge work? {FONT.name}, {FONT.stat().st_size / 1e6:.0f} MB, read in ms: {warm} before, {cold} after it, {read_font()} again")
job("cold", turns, "after purge", COLD, tabs, True)
for a in APPS: start(a, seconds=4, message=tabs)
job("warm", turns, "files in memory", WARM, tabs, False)
for name, is_cold, until in (("second-1", False, False), ("second-2", False, False), ("second-purged", True, False), ("window-1", False, True), ("window-2", False, True), ("window-purged", True, True)):
    for a in APPS: job("sample", sampled, a, tabs, is_cold, name, until)
say("done")
