"""max.py OUT LABEL=APP... : starts of a window that was zoomed when it was last closed, picture by picture over the whole screen, and whether the size it goes back to stays. Built from mac-states.py, made-up mail only."""
import sys
from pathlib import Path
src = (Path(__file__).resolve().parent / "mac-states.py").read_text(encoding="utf-8"); sys.argv = [sys.argv[0], "max", *sys.argv[1:]]
exec(src[:src.index("def mail(b, rnd)")]); SAVED = dict(width=800.0, height=560.0, position=[90, 80])
def places(**kinds): (DATA / "windows.json").write_text(json.dumps(kinds))
def there(): return json.loads((DATA / "windows.json").read_text())
def go(b, *args): return subprocess.Popen([str(BUILDS[b] / "Contents/MacOS/flectar-mail"), *args], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
def finish(q): q.kill(); q.wait(20); time.sleep(.8)
def windows(pid):
    a = cg.CGWindowListCopyWindowInfo(1, 0); got = []
    for i in range(cf.CFArrayGetCount(a)):
        d = cf.CFArrayGetValueAtIndex(a, i); n = ctypes.c_int32(); cf.CFNumberGetValue(cf.CFDictionaryGetValue(d, OWNER), 3, ctypes.byref(n))
        if n.value != pid: continue
        r = RECT(); cg.CGRectMakeWithDictionaryRepresentation(cf.CFDictionaryGetValue(d, BOUNDS), ctypes.byref(r))
        if r.w * r.h > 30000: got.append((r.x, r.y, r.w, r.h))
    cf.CFRelease(a); return got
WHOLE = None
def filmed(label, act, pid=None, seconds=2.2, keep=True):
    last = first = look(WHOLE); film, seen_ = [], []; s = now(); q = act(); pid = pid or q.pid
    while now() - s < seconds:
        a = look(WHOLE); t = (now() - s) * 1000; st = windows(pid)
        if not seen_ or seen_[-1][1] != st: seen_.append((round(t, 1), st))
        if a[0] != last[0]: film.append((t, a)); last = a
    out = []; before = first
    for i, (t, a) in enumerate(film):
        n = len(range(0, len(a[0]), 164)); share = lambda x, y: sum(x[j:j + 3] != y[j:j + 3] for j in range(0, len(x), 164)) / n; out.append((round(t, 1), round(share(a[0], before[0]), 3), round(1 - share(a[0], film[-1][1][0]), 3))); before = a
        if keep: png(OUT / f"{label}-{i:02}-{t:04.0f}ms.png", a)
    ROWS.append(dict(film=label, pictures=out, windows=seen_)); say(label, "pictures (ms, share changed, share as at the end):", out); say("      windows:", seen_); return q, out
def zoom(pid):
    who = f"(first process whose unix id is {pid})"; osa(f'tell application "System Events" to set frontmost of {who} to true'); time.sleep(.3)
    r = osa(f'tell application "System Events" to tell {who} to click menu item "Zoom" of menu 1 of menu bar item "Window" of menu bar 1'); time.sleep(1.2); return r
def quiet(): mouse(5, 1015, 760); time.sleep(.3)
def film_kinds(b):
    for kind in ("plain", "max", "tray"):
        q = None
        try:
            fresh(b); places(main=dict(SAVED, maximized=kind != "plain")); quiet(); label = f"{b}-{kind}"
            if kind == "tray": q = go(b, "--in-tray"); time.sleep(5); say(label, "windows before it is asked for:", windows(q.pid)); filmed(label, lambda: go(b), q.pid, 3)
            else: q, _ = filmed(label, lambda: go(b))
            say(label, "at the end:", windows(q.pid), "saved:", there())
        except Exception as e_: traceback.print_exc(); BAD.append(f"{b} {kind}: {e_!r}")
        finally: q and finish(q)
def rounds(b):
    fresh(b); places(main=dict(SAVED, maximized=True)); got = []
    for i in range(3):
        q = go(b); time.sleep(4); a = windows(q.pid); said = zoom(q.pid); m = windows(q.pid); i == 0 and png(OUT / f"{b}-restored.png", look(WHOLE)); zoom(q.pid); time.sleep(2); e_ = windows(q.pid); j = there()["main"]; finish(q)
        say(f"{b} round {i + 1}: opened", a, "restored", m, "zoomed again", e_, "saved", j, "|", said[:120]); got.append((a, m, e_, str(j)))
    same = len({str(x) for x in got}) == 1; say(f"{b} three rounds:", "the same each time" if same else "DIFFERENT"); same or BAD.append(f"{b}: the place drifts {got}")
def others(b):
    q = None
    try:
        fresh(b); c = sqlite3.connect(DATA / "flectar-mail.db"); v = json.loads(c.execute("SELECT value FROM app_settings WHERE key = 'settings'").fetchone()[0]); v["composeInWindow"] = True; c.execute("UPDATE app_settings SET value = ? WHERE key = 'settings'", (json.dumps(v),)); c.commit(); c.close()
        places(main=dict(width=1000.0, height=656.0, position=[0, 30], maximized=False), composer=dict(width=700.0, height=560.0, maximized=True), reader=dict(width=720.0, height=540.0, maximized=True)); quiet(); q = go(b); time.sleep(5); osa(f'tell application "System Events" to set frontmost of (first process whose unix id is {q.pid}) to true'); r = window(q.pid)
        x, y = r[0] + 480, r[1] + 198 + 96; mouse(5, x, y); time.sleep(.5)
        def twice():
            for n in (1, 2):
                for kind in (1, 2): e = cg.CGEventCreateMouseEvent(None, kind, PT(x, y), 0); cg.CGEventSetIntegerValueField(e, 1, n); post(e); time.sleep(.02)
        filmed(f"{b}-message", twice, q.pid, 2.2); say(f"{b}-message", windows(q.pid)); zoom(q.pid); say("      restored:", windows(q.pid)); tap("w", 0x100000); time.sleep(1.2)
        filmed(f"{b}-compose", lambda: tap("n", 0x100000), q.pid, 2.5); say(f"{b}-compose", windows(q.pid)); zoom(q.pid); say("      restored:", windows(q.pid))
    except Exception as e_: traceback.print_exc(); BAD.append(f"{b} others: {e_!r}")
    finally: q and finish(q)
def times(n):
    names = list(BUILDS); got = {b: [] for b in names}
    for i in range(n):
        for b in names[i % len(names):] + names[:i % len(names)]:
            fresh(b); places(main=dict(SAVED, maximized=True)); quiet(); q, out = filmed(f"time-{b}-{i}", lambda: go(b), None, 2.2, False); finish(q); got[b].append((out[0][0], next(t for t, _, _ in out if all(y[2] > .97 for y in out if y[0] >= t)), out[-1][0], sum(x[1] > .2 for x in out)))
    for j, what in enumerate(("first change", "all but 3 % stands", "last change", "large pictures")): print(f"== {what:20}", " | ".join(f"{b} {statistics.median(x[j] for x in got[b]):.1f} ({min(x[j] for x in got[b]):.1f} to {max(x[j] for x in got[b]):.1f}, {n})" for b in names))
import sqlite3; prep = src[src.index('say(sh("sw_vers")'):src.index("names = list(BUILDS); order =")]; exec(prep)
cg.CGMainDisplayID.restype = ctypes.c_uint32; cg.CGDisplayBounds.restype = RECT; cg.CGDisplayBounds.argtypes = [ctypes.c_uint32]; s_ = cg.CGDisplayBounds(cg.CGMainDisplayID()); WHOLE = (0, 0, s_.w, s_.h); say("screen", WHOLE, look(WHOLE)[1:])
t_ = [now()]; [look(WHOLE) for _ in range(20)]; say("one look takes", round((now() - t_[0]) * 50, 1), "ms")
for b in list(BUILDS): film_kinds(b); rounds(b); others(b)
times(int(E.get("ROUNDS", "12"))); undo and undo(); (OUT / "rows.json").write_text(json.dumps(ROWS)); print("== what went wrong:", BAD or "nothing"); clear(); shutil.rmtree(KEEP, ignore_errors=True)
