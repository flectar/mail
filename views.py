"""views.py OUT LABEL=EXE... : what opens for the first, second and third time after a start: a reply and its first letter, a new letter, Settings, Contacts, Calendar, Files, another folder, search.
ms from the press to the first and to the last change of the window. One round before the measured ones puts everything into memory. Built from first.py, made-up mail only."""
import sys
from pathlib import Path
code = (Path(__file__).resolve().parent / "first.py").read_text(encoding="utf-8"); sys.argv = [sys.argv[0], "views", *sys.argv[1:]]; cut = code.index("def times():"); tail = code[code.index("def served():"):]
exec(code[:cut])
k.OpenThread.restype = w.HANDLE; k.QueryThreadCycleTime.argtypes = [w.HANDLE, ctypes.POINTER(ctypes.c_uint64)]; k.GetCurrentThread.restype = w.HANDLE
def cycles(h): c = ctypes.c_uint64(); k.QueryThreadCycleTime(h, ctypes.byref(c)); return c.value
def speed():
    """Cycles a ms, from 0.2 s of work of this thread."""
    h = w.HANDLE(k.GetCurrentThread()); c0, t = cycles(h), now()
    while now() - t < .2: pass
    return (cycles(h) - c0) / ((now() - t) * 1000)
def used(r):
    """The window thread's processor time in ms, and the page faults of the app, nearly all of them without the disk."""
    m = p.PMC(cb=ctypes.sizeof(p.PMC)); p.ps.GetProcessMemoryInfo(r.ph, ctypes.byref(m), m.cb); return cycles(r.th) / SPEED, m.faults
def act(r, fire, at=None, quiet=.45, most=6.0):
    """The pointer rests at its place for 0.4 s, then fire(); the times of all changes of the window until it stood still for `quiet` s."""
    if at: mouse(0, r.x + at[0], r.y + at[1])
    time.sleep(.4); last = r.eye.look(); u0 = used(r); t0 = now(); fire(); seen_ = []; gap = 0; tl = t0
    while True:
        a = r.eye.look(); t = now(); gap = max(gap, t - tl); tl = t
        if a != last: seen_.append((t - t0) * 1000); last = a
        if (seen_ and (t - t0) * 1000 - seen_[-1] > quiet * 1000) or (not seen_ and t - t0 > 2.5) or t - t0 > most: break
    return dict(first=round(seen_[0], 1) if seen_ else None, complete=round(seen_[-1], 1) if seen_ else None, pictures=len(seen_), longest_look=round(gap * 1000, 1), thread=round(used(r)[0] - u0[0], 2), faults=used(r)[1] - u0[1]), last
def left(): mouse(2); mouse(4)
def ctrl_a(): key(0x11, True); tap(0x41); key(0x11, False)
def one(b, i, R):
    r = Run(b); r.th = w.HANDLE(k.OpenThread(0x0040, False, u.GetWindowThreadProcessId(r.h, None))); r.ph = w.HANDLE(k.OpenProcess(0x1F0FFF, False, r.q.pid)); time.sleep(6); seen_ = {}
    def do(label, fire, at=None, quiet=.45, gap=.8, up=None):
        k_ = seen_[label] = seen_.get(label, 0) + 1; g_, px = act(r, fire, at, quiet); up and key(up, False)
        if i: R.setdefault((label, k_), {}).setdefault(b, []).append(g_)
        ROWS.append(dict(build=b, round=i, step=label, time=k_, **g_))
        if g_["first"] is None: say(b, i, label, k_, "nothing changed")
        if i == 1 and k_ in (1, 3) or i == 0 and SHORT: png(OUT / f"{b}-{len(ROWS):04}-{label.replace(' ', '-').replace(',', '')}-{k_}.png", r.eye.w, r.eye.h, px)
        time.sleep(gap)
    try:
        do("message", left, row(4)); do("message", left, row(5)); do("message", left, row(0))
        for _ in range(3):
            do("reply", left, (910, 76), gap=1.5); do("first letter of a reply", lambda: key(0x48, True), up=0x48, quiet=.35)
            for at in ((1044, 102), (763, 508)): mouse(0, r.x + at[0], r.y + at[1]); time.sleep(.3); left(); time.sleep(1.2)
        for _ in range(3):
            do("new letter", left, (170, 77), gap=1.5); mouse(0, r.x + 1044, r.y + 102); time.sleep(.3); left(); time.sleep(1.2)
        for label, y in (("settings", 766), ("contacts", 244), ("calendar", 132), ("files", 188)):
            for _ in range(3): do(label, left, (28, y)); do(f"(mail after {label})", left, (28, 76))
        for _ in range(3): do("folder", left, (144, 306)); do("(inbox)", left, (144, 204))
        for _ in range(3):
            mouse(0, r.x + row(0)[0], r.y + row(0)[1]); time.sleep(.3); left(); time.sleep(1); do("search field", left, (450, 76)); do("search, first letter", lambda: key(0x49, True), up=0x49, quiet=.35); do("search, second letter", lambda: key(0x4E, True), up=0x4E, quiet=.35)
            ctrl_a(); tap(0x08); time.sleep(.6); tap(0x1B); time.sleep(1)
    finally: r.end()
def views():
    global SPEED; names, R = list(BUILDS), {}; SPEED = speed(); say("cycles a ms", round(SPEED))
    for i in range(int(E.get("ROUNDS", "5")) + 1):  # round 0 only puts everything into memory
        for b in names[i % len(names):] + names[:i % len(names)]:
            try: one(b, i, R); say(b, i, "done")
            except Exception as e_: traceback.print_exc(); BAD.append(f"{b} {i}: {e_!r}")
    print("\n== ms from the press to the first change | to the last one: median (lowest to highest, how many); * = the first time is 15 ms or more behind the third")
    for label in dict.fromkeys(x for x, _ in R):
        print(label)
        for b in names:
            v = [R.get((label, k_), {}).get(b, []) for k_ in (1, 2, 3)]
            for f in ("first", "complete", "thread", "faults"):
                m = [[x[f] for x in z if x[f] is not None] for z in v]; late = m[0] and m[2] and statistics.median(m[0]) - statistics.median(m[2]) >= 15
                print(f"  {'*' if late else ' '} {b:7} {f:9}" + " | ".join(med(z) for z in m) + f" | longest look {max((x['longest_look'] for z in v for x in z), default=0):.0f}")
profile = times = views
use = "a.place(); a.click(480, 670); a.away(); time.sleep(3); "; assert tail.count(use) == 1
tail = tail.replace(use, use + "[(a.click(28, y_), time.sleep(2.5)) for y_ in (132, 244, 188, 766, 76)]; a.click(144, 306); time.sleep(1.5); a.click(144, 204); time.sleep(1.5); ")
tail = tail.replace('{"times": times, "profile": profile}', '{"views": views}'); exec(tail)
