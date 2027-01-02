"""four.py PLAIN.app ORDERED.app MENU.app OUT : starts of three builds, and a copy of the first as the control, in turns on one Mac, with a message open. With everything in memory, after `purge`, and the first
start of fresh copies. Then how a start reads the program from the disk, the menus item by item, and three shortcuts pressed right after the window shows. All mail is made up and on this machine."""
import collections, random, re, secrets, sys
from pathlib import Path
HERE = Path(__file__).resolve().parent; THIRD = sys.argv.pop(3); SRC = (HERE / "pairs.py").read_text(); exec(SRC[:SRC.index("\nsay(sh(")])
T = (HERE / "three.py").read_text(); F = (HERE / "fresh.py").read_text()
T = T[T.index("\nN, C ="):T.index("\nsay(sh(")].replace('"read_mb", "list_pictures")', '"read_mb", "pageins", "window_mb", "window_pageins", "service")'); exec(T)
SHORT = os.environ.get("SHORT") == "1"; HOME = OUT.parent / "copies"; HOME.mkdir(); exec(F[F.index("\ndef copy("):F.index("\ndef frame(")])
def service():
    """Processor time so far of the system's processes that answer about the sign-in entry, in ms."""
    t = 0.0
    for l in sh("ps", "-axo", "time=,comm=").splitlines():
        at, _, name = l.strip().partition(" ")
        if name.strip().rsplit("/", 1)[-1] in ("smd", "backgroundtaskmanagementd"): t += sum(float(x) * 60 ** i for i, x in enumerate(reversed(at.split(":"))))
    return t * 1000
def calm():
    """Waits until they have done nothing for 1.5 s, so that one start leaves no work to the next."""
    last, quiet, end_ = service(), now(), now() + 30
    while now() - quiet < 1.5 and now() < end_:
        time.sleep(.25); n = service()
        if n != last: last, quiet = n, now()
    return last
def disk(pid): i = macstat.RusageInfoV2(); macstat._libc.proc_pid_rusage(pid, 2, ctypes.byref(i)); return i.diskio_bytesread / 1e6, i.pageins
timed = look
def look(app, tabs, seconds):
    """As in three.py, with what was read until the window was there."""
    global windows
    asked = calm(); plain_windows = windows; at = {}
    def watched(pid):
        w = plain_windows(pid)
        if w[0] and not at: at["window_mb"], at["window_pageins"] = disk(pid)
        return w
    end_, last = globals()["end"], {}
    def ended(q): last["read_mb"], last["pageins"] = disk(q.pid); end_(q)
    windows = watched; globals()["end"] = ended
    try: r = timed(app, tabs, seconds)
    finally: windows = plain_windows; globals()["end"] = end_
    r.update(at); r.update(last); r["service"] = calm() - asked; return r
def purged(app):
    """What a start reads from the disk, piece by piece, as fs_usage tells."""
    calm(); purge(); f = open(OUT / f"pieces-{app}.txt", "wb"); u = subprocess.Popen(["sudo", "-n", "fs_usage", "-w", "-f", "diskio", "flectar-mail"], stdout=f, stderr=subprocess.STDOUT); time.sleep(3)
    (DATA / "tabs.json").write_text(json.dumps(tabs)); q = popen(app); time.sleep(14); end(q); subprocess.run(["sudo", "-n", "pkill", "-INT", "-x", "fs_usage"]); time.sleep(1); u.poll() is None and subprocess.run(["sudo", "-n", "pkill", "-KILL", "-x", "fs_usage"]); f.close()
    sizes = collections.Counter(); n = collections.Counter()
    for l in (OUT / f"pieces-{app}.txt").read_text(errors="replace").splitlines():
        m = re.search(r"\bB=0x([0-9a-f]+)", l)
        if m and ("PgIn" in l or "RdData" in l): mine = "program" if "MacOS/flectar-mail" in l else "other"; b = int(m[1], 16); sizes[mine, b >> 10] += 1; n[mine] += b
    for k in ("program", "other"): print(f"   {app:6} {k:8} {sum(c for (w, _), c in sizes.items() if w == k)} pieces, {n[k] / 1e6:.1f} MB, KB each:", " ".join(f"{s}x{c}" for (w, s), c in sorted(sizes.items()) if w == k), flush=True)
def first_starts():
    rows = {"old": [], "new": []}
    for name in FRESH: kind = name[:3]; r = [look(name, tabs, 8), look(name, tabs, 3)]; rows[kind].append(r)
    REPORT["first"] = rows
    for n in (0, 1):
        for key in ("window", "seen", "list", "message", "window_cpu", "read_mb", "pageins", "window_mb", "window_pageins", "service"):
            d = [b[n][key] - a[n][key] for a, b in zip(rows["old"], rows["new"]) if key in a[n] and key in b[n]]
            print(f"   start {n + 1} {key:14}", "   ".join(f"{k} {middle([r[n][key] for r in v if key in r[n]])}" for k, v in rows.items()), "   new less old", middle(d), flush=True)
# --- keys
cg.CGEventCreateKeyboardEvent.restype = V; cg.CGEventCreateKeyboardEvent.argtypes = [V, ctypes.c_uint16, ctypes.c_bool]; cg.CGEventSetFlags.restype = None; cg.CGEventSetFlags.argtypes = [V, ctypes.c_uint64]; cg.CGEventPost.restype = None; cg.CGEventPost.argtypes = [ctypes.c_uint32, V]
def command(code):
    for down in (True, False): e = cg.CGEventCreateKeyboardEvent(None, code, down); cg.CGEventSetFlags(e, 0x100000); cg.CGEventPost(0, e); cf.CFRelease(e)
def unlike(a, b):
    """How many pixels differ below the menu bar and above the Dock."""
    (w, h, row, p), (*s, q) = a, b
    if [w, h, row] != s: return -1
    return sum(p[i:i + 3] != q[i:i + 3] for y in range(40, h - 100) if p[y * row:y * row + w * 4] != q[y * row:y * row + w * 4] for i in range(y * row, y * row + w * 4, 4))
def keyed(app, code, after, shot=None):
    (DATA / "tabs.json").write_text(json.dumps(tabs)); calm(); s = now(); q = popen(app); there = None
    while now() - s < 10 and not there: there = windows(q.pid)[0]
    if code is not None: time.sleep(after / 1000); command(code)
    time.sleep(3.5); p = pixels(); alive = q.poll() is None
    if shot: sh("screencapture", "-x", OUT / f"{shot}.png")
    end(q); return p, alive
def keys():
    """Each shortcut 0, 20, 60 and 150 ms after the window is there. The picture 3.5 s later is compared with one without a press, and with one of the same build where it was pressed after 2 s."""
    rows = []
    for app in ("old", "third"):
        none = keyed(app, None, 0, f"keys-{app}-none")[0]; print(f"   {app:6} two without a press differ in", unlike(none, keyed(app, None, 0)[0]), "pixels", flush=True)
        for name, code in (("N", 45), ("F", 3), ("comma", 43)):
            late = keyed(app, code, 2000, f"keys-{app}-{name}-late")[0]; line = []
            for after in (0, 20, 60, 150):
                for n in range(1 if SHORT else 3): p, alive = keyed(app, code, after, f"keys-{app}-{name}-{after}" if not n else None); x = (unlike(p, none), unlike(p, late)); rows.append((app, name, after, *x, alive)); line.append(f"{after}:{x[0]}/{x[1]}" + ("" if alive else " ENDED"))
            print(f"   {app:6} {name:6} late press changes {unlike(late, none)}; ms: differs from none/from late", "  ".join(line), flush=True)
    REPORT["keys"] = rows
def all_menus(label):
    for a in ("old", "third"):
        q = popen(a); time.sleep(5); got = axmenu.dump(axmenu.app(q.pid)); (OUT / f"menus-{label}-{a}.txt").write_text("\n".join(got)); sh("screencapture", "-x", OUT / f"menus-{label}-{a}.png"); end(q)
    a, b = ((OUT / f"menus-{label}-{x}.txt").read_text().splitlines() for x in ("old", "third")); d = list(difflib.unified_diff(a, b, "plain", "menu", lineterm="", n=0)); say("== menus", label, len(a), "and", len(b), "items,", "not the same" if d else "the same"); print("\n".join(d[:80]), flush=True)

say(sh("sw_vers").replace("\n", " "), sh("sysctl", "-n", "hw.model", "hw.ncpu", "hw.memsize").replace("\n", " "), "may read menus:", axmenu.trusted())
sh("sudo", "mdutil", "-a", "-i", "off"); sh("defaults", "write", "com.apple.dock", "launchanim", "-bool", "false"); sh("killall", "Dock"); time.sleep(4); say("the Dock's icons bounce:", sh("defaults", "read", "com.apple.dock", "launchanim").strip())
N, C, K = (2, 1, 1) if SHORT else (int(os.environ.get("N", "30")), int(os.environ.get("C", "12")), 8); APPS["third"] = Path(THIRD).resolve(); APPS["again"] = copy("old", "again", False)
ORDER = random.Random(7); FRESH = [f"{k}{i}" for i in range(1, K + 1) for k in ORDER.sample(("old", "new"), 2)]; APPS.update({name: copy(name[:3], name, True) for name in FRESH})
for a in APPS: print("  ", a, reader(APPS[a]), round((APPS[a] / "Contents/MacOS/flectar-mail").stat().st_size / 1e6, 1), "MB")
exec(F[F.index("\nfor d in (DATA, CACHE): shutil.rmtree"):F.index("\nfor _ in range(3): look(")])
ALL = dict(APPS); APPS = {a: ALL[a] for a in ("old", "new", "third", "again")}
for a in APPS:
    # Until a start reads nothing of its program any more.
    for n in range(8):
        x = look(a, tabs, 4)
        if x["read_mb"] < .5: break
    print("  ", a, "in memory after", n + 1, "starts, last read", round(x["read_mb"], 1), "MB", flush=True)
job("warm", turns, "everything in memory", N, tabs, 2.0, False); job("cold", turns, "after purge", C, tabs, 14.0, True)
say("== pieces read from the disk"); [job("pieces", purged, a) for a in ("old", "new")]
APPS = ALL; say("== first starts of fresh copies"); job("first", first_starts)
say("== keys"); job("keys", keys)
for code in (None, "ja", "de"): language(code); job("menus", all_menus, code or "en")
language(None); say("done")
