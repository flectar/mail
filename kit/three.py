"""three.py JOINT.app A.app THIRD.app OUT : starts of three builds, and a copy of the first as the control, in turns on one Mac: when the window is there and can be seen, and when the
list and the message look as they do in the end. With everything in memory, then after `purge`. All mail is made up and on this machine."""
import random, sys
from pathlib import Path
THIRD = sys.argv.pop(3); SRC = Path(__file__).resolve().with_name("pairs.py").read_text(); exec(SRC[:SRC.index("\nsay(sh(")])
N, C = int(os.environ.get("N", "30")), int(os.environ.get("C", "12")); LIST = None
def frame(pid):
    """Where the app's largest window is."""
    a = cg.CGWindowListCopyWindowInfo(1, 0); best = None
    for i in range(cf.CFArrayGetCount(a)):
        d = cf.CFArrayGetValueAtIndex(a, i); n = ctypes.c_int32(); cf.CFNumberGetValue(cf.CFDictionaryGetValue(d, KEY["OwnerPID"]), 3, ctypes.byref(n))
        if n.value != pid: continue
        r = (ctypes.c_double * 4)(); cg.CGRectMakeWithDictionaryRepresentation(cf.CFDictionaryGetValue(d, KEY["Bounds"]), r)
        if best is None or r[2] * r[3] > best[2] * best[3]: best = tuple(r)
    cf.CFRelease(a); return best
def look(app, tabs, seconds):
    if tabs: (DATA / "tabs.json").write_text(json.dumps(tabs))
    s = now(); q = popen(app); r = {}; seen_list = []
    while now() - s < seconds:
        there, seen, _ = windows(q.pid); t = (now() - s) * 1000
        if there and "window" not in r: r["window"] = t; r["window_cpu"] = cpu(q.pid)
        if seen and "seen" not in r: r["seen"] = t
        if there and LIST:
            b = pixels(LIST)[3]; t = (now() - s) * 1000
            if not seen_list or seen_list[-1][1] != b: seen_list.append((t, b))
        if tabs and there and "message" not in r and colored(pixels((SPOT[0], SPOT[1], 2, 2))[3]): r["message"] = (now() - s) * 1000
        time.sleep(.001)
    r["cpu_after"] = cpu(q.pid); i = macstat.RusageInfoV2(); macstat._libc.proc_pid_rusage(q.pid, 2, ctypes.byref(i)); r["read_mb"] = i.diskio_bytesread / 1e6
    if seen_list: r["list"] = seen_list[-1][0]; r["list_pictures"] = len(seen_list)
    end(q); return r
def purge():
    r = subprocess.run(["sudo", "-n", "purge"], capture_output=True, text=True, timeout=120)
    if r.returncode: say("purge", r.returncode, r.stderr[:200])
    time.sleep(2); windows(os.getpid()); pixels((SPOT[0], SPOT[1], 2, 2) if SPOT else (0, 0, 2, 2))  # what watches is in memory again
def turns(label, n, tabs, seconds, cold):
    rows = {a: [] for a in APPS}; rnd = random.Random(1)
    for i in range(n):
        for a in rnd.sample(list(APPS), len(APPS)):
            if cold: purge()
            rows[a].append(look(a, tabs, seconds))
    REPORT[label] = rows; say("==", label, n, "rounds")
    for key in ("window", "seen", "list", "message", "window_cpu", "cpu_after", "read_mb", "list_pictures"):
        for a in APPS:
            v = [r[key] for r in rows[a] if key in r]; line = f"   {key:13} {a:6} {middle(v)}"
            for base in ("old", "new"):
                d = [x[key] - o[key] for o, x in zip(rows[base], rows[a]) if key in o and key in x]
                if a in ("old", base) or not d or (base == "new" and a != "third"): continue
                b = sorted(statistics.median(rnd.choices(d, k=len(d))) for _ in range(4000)); line += f"   less {base} {statistics.median(d):+.1f} (95% {b[100]:+.1f} to {b[3899]:+.1f}), later in {sum(x > 0 for x in d)} of {len(d)}"
            if v: print(line, flush=True)
def both(label, tabs):
    job(label, turns, label, N, tabs, 2.0, False); job(label, turns, label + ", after purge", C, tabs, 8.0, True)
    for a in APPS: look(a, tabs, 3)
say(sh("sw_vers").replace("\n", " "), sh("sysctl", "-n", "hw.model", "hw.ncpu").replace("\n", " "))
copy = OUT / "again" / APPS["old"].name; copy.parent.mkdir(); sh("ditto", APPS["old"], copy)
APPS.update(third=Path(THIRD).resolve(), again=copy)
for a in APPS: print("  ", a, reader(APPS[a]))
for d in (DATA, CACHE): shutil.rmtree(d, ignore_errors=True)
for a in APPS: start(a, seconds=10)
both("welcome page", None)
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
for a in APPS: start(a, seconds=4, message=tabs)
both("an open message", tabs); shutil.rmtree(copy.parent, ignore_errors=True); say("done")
