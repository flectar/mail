"""first.py times|profile OUT LABEL=EXE... : how long the first message after a start takes to show, and a second and a third, and what the app does meanwhile. Built from why.py, made-up mail only."""
import sys
from pathlib import Path
src = (Path(__file__).resolve().parent / "why.py").read_text(encoding="utf-8"); KIND = sys.argv[1]; sys.argv = [sys.argv[0], *sys.argv[1:]]
exec(src[:src.index("# --- the rest: a timeline")])
row = lambda i: (480, 190 + 96 * i)   # 0 a usual message, 1 four photos, 2 one photo, 3 the newsletter, 4 and on usual mail
WHAT_IS = {0: "usual", 1: "four photos", 3: "newsletter", 4: "usual"}; READER = 672
def places(): (DATA / "windows.json").write_text(json.dumps(dict(main=dict(width=1320.0, height=800.0, position=[60, 40], maximized=False))))
class Run:
    """A start as a person has it: no measuring switch, the window at its saved place."""
    def __init__(self, b):
        fresh(b); places(); mouse(0, W - 5, H // 2); tidy(0); time.sleep(.5); self.b = b; self.s = now(); self.err = open(OUT / f"{b}-{len(ROWS)}.err", "wb"); self.q = subprocess.Popen([BUILDS[b]], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=self.err, env=dict(os.environ, **({"PHOTO_MARKS": "1", "FLECTAR_RENDER_TIMINGS": "1"} if b == "marks" else {}))); h = None
        while not h and now() - self.s < 20: h, size = p.window(self.q.pid)
        if not h: raise RuntimeError("no window")
        o = w.POINT(0, 0); u.ClientToScreen(h, ctypes.byref(o)); self.x, self.y, self.h = o.x, o.y, h; self.eye = Eye(o.x, o.y, *size); last = None; self.stands = 0
        while now() - self.s < .75:
            a = self.eye.look()
            if a != last: last = a; self.stands = now() - self.s
    def wait(self, t): time.sleep(max(0, t - now()))
    def click(self, i, at, seconds, mark=None, keep=None):
        """The pointer rests on the row for 0.4 s, then a click; every picture of the window from then on."""
        self.wait(at - .4); mouse(0, self.x + row(i)[0], self.y + row(i)[1]); self.wait(at); before = self.eye.look()
        if mark: mark()
        t0 = now(); epoch = time.time() * 1000; mouse(2); mouse(4); film = []; last = before; looks = 0; gap = 0; tl = t0
        while now() - t0 < seconds:
            a = self.eye.look(); t = now(); looks += 1; gap = max(gap, t - tl); tl = t
            if a != last: film.append(((t - t0) * 1000, a)); last = a
        n, m = self.eye.w, self.eye.h
        def part(px, x0, x1): return [px[(y * n + x0) * 4:(y * n + x1) * 4] for y in range(0, m)]
        end = part(film[-1][1], READER, n) if film else []; r0 = part(before, READER, n); out = []
        for t, a in film:
            z = part(a, READER, n); out.append((round(t, 1), sum(c != d for c, d in zip(z, r0)), round(sum(c == d for c, d in zip(z, end)) / m, 3)))
        r = dict(first=out[0][0] if out else None, message=next((x[0] for x in out if x[1] > 100), None), stands=next((x[0] for j, x in enumerate(out) if all(y[2] >= .97 for y in out[j:])), None), last=out[-1][0] if out else None, pictures=len(out), longest_look=round(gap * 1000, 1), epoch=round(epoch, 1), photos=[next((round(t) for t, a in film if lively(a, n, c)), None) for c in range(4)], changes=[round(t) for t, a in film])
        if keep: [png(OUT / f"{keep}-{j:02}-{t:04.0f}ms.png", n, m, a) for j, (t, a) in enumerate(film[:16])]
        return r
    def end(self): self.eye.close(); finish(self.q)
def lively(px, n, c):
    """Whether photo c, the upper left, upper right, lower left or lower right, is there: many colours in its part of the window."""
    x0, y0 = 725 + (c % 2) * 289, 370 + (c // 2) * 230; return len({px[(y * n + x) * 4:(y * n + x) * 4 + 3] for y in range(y0, y0 + 150, 4) for x in range(x0, x0 + 240, 4)}) > 60
def med(v): v = [x for x in v if x is not None]; return f"{statistics.median(v):7.1f} ({min(v):.0f} to {max(v):.0f}, {len(v)})" if v else "nothing"
def purge():
    """What the files' cache holds and nobody uses is dropped, as after switching the computer on."""
    a = ctypes.WinDLL("advapi32", use_last_error=True); t = w.HANDLE(); luid = ctypes.c_int64(); k.GetCurrentProcess.restype = w.HANDLE
    a.OpenProcessToken(w.HANDLE(k.GetCurrentProcess()), 0x28, ctypes.byref(t)); a.LookupPrivilegeValueW(None, "SeProfileSingleProcessPrivilege", ctypes.byref(luid))
    class P(ctypes.Structure): _pack_ = 4; _fields_ = [("n", w.DWORD), ("luid", ctypes.c_int64), ("on", w.DWORD)]
    a.AdjustTokenPrivileges(t, False, ctypes.byref(P(1, luid.value, 2)), 0, None, None); c = ctypes.c_int(4); r = p.nt.NtSetSystemInformation(80, ctypes.byref(c), 4)
    if r: BAD.append(f"purge: {r & 0xFFFFFFFF:x}")
def times():
    names = list(BUILDS); R = {}; n = int(E.get("ROUNDS", "5")); D = 4
    plan = [("four photos, not here yet", (1, 4), names, None)]
    real = globals()["fresh"]
    for i in range(n):
        for what, rows_, who, how in plan:
            for b in who[i % len(who):] + who[:i % len(who)]:
                r = None
                def fresh_(b, how=how):
                    real(b)
                    if how == "store": [f.unlink() for f in DATA.glob("flectar-calendar.db*")]
                    if how == "cold": purge()
                try:
                    if i == 0 and how is None: real(b); say(b, "calendar store there:", sorted(f.name for f in DATA.glob("flectar-calendar.db*")))
                    globals()["fresh"] = fresh_; r = Run(b); at = r.s + r.stands + D
                    for j, x in enumerate(rows_):
                        g_ = r.click(x, at, 4 if x == 1 else 1.5, keep=f"{b}-{what.replace(' ', '-').replace(',', '')}-{j + 1}" if i == 0 else None); at = now() + .7
                        R.setdefault((what, j, WHAT_IS[x]), {}).setdefault(b, []).append(g_); ROWS.append(dict(build=b, round=i, what=what, place=j, row=x, **g_)); say(b, i + 1, what, f"message {j + 1}", WHAT_IS[x], g_)
                except Exception as e_: traceback.print_exc(); BAD.append(f"{b} {what}: {e_!r}")
                finally: globals()["fresh"] = real; r and r.end()
    print("\n== ms from the press of the button, median (lowest to highest, how many)")
    for b in names:
        for x in R[plan[0][0], 0, "four photos"][b]: print("photos on the screen", b, x["photos"], "all changes", x["changes"])
    for key_, by in R.items():
        print(f"{key_[0]}: message {key_[1] + 1} ({key_[2]})")
        for f in ("first", "message", "stands", "longest_look"): print(f"   {f:12}", " | ".join(f"{b} {med([x[f] for x in by[b]])}" for b in by))
def profile():
    plan = [(4, "usual"), (4, "usual"), (4, "usual"), (1, "photos"), (1, "photos")]
    for i, (x, what) in enumerate(plan):
        for b in list(BUILDS)[::1 if i % 2 else -1]:
            r = None; label = f"{b}-{what}-{i + 1}"
            try:
                r = Run(b); r.wait(r.s + r.stands + 3); etl, out = OUT / f"{label}.etl", OUT / f"{label}.csv"; run = lambda *a, t=400: subprocess.run([str(y) for y in a], capture_output=True, text=True, errors="replace", timeout=t)
                g_ = run(XPERF, "-on", "PROC_THREAD+LOADER+PROFILE+CSWITCH+DISPATCHER+HARD_FAULTS+FILENAME+FILE_IO+FILE_IO_INIT", "-stackwalk", "Profile+CSwitch+ReadyThread", "-BufferSize", "1024", "-MinBuffers", "256", "-MaxBuffers", "768", "-f", etl)
                if g_.returncode: say("xperf:", (g_.stdout + g_.stderr)[:400]); continue
                time.sleep(.8); tid = u.GetWindowThreadProcessId(r.h, None); marks = []
                def mark(): t = threading.Thread(target=lambda: None); t.start(); marks.append(t.native_id)
                got = r.click(x, now() + .5, 2.0, mark); run(XPERF, "-stop"); hp = k.OpenProcess(0x1F0FFF, False, r.q.pid); tn = {t: p.thread_name(hp, t) for t in p.threads(r.q.pid)}; pid = r.q.pid; r.end(); r = None
                say(label, "the click showed:", got); g_ = run(XPERF, "-i", etl, "-o", out, "-a", "dumper"); etl.unlink(missing_ok=True); read(label, out, pid, tid, marks[0], tn, got); out.unlink(missing_ok=True)
            except Exception as e_: traceback.print_exc(); BAD.append(f"{label}: {e_!r}"); subprocess.run([XPERF, "-stop"], capture_output=True)
            finally: r and r.end()
def read(label, out, pid, tid, mark, tn, got):
    """What every thread of the app did from the press on, and which other programs worked."""
    names = Names(); names.start(); mine = re.compile(rf"\(\s*{pid}\)"); me = re.compile(rf"\(\s*{os.getpid()}\)"); main = str(tid); begin = None; everyone = collections.Counter(); samples, waits, files, woke = [], [], [], []; stacks = {}; LONG = 2_000_000; heads = {}
    with open(out, encoding="utf-8", errors="replace") as f, gzip.open(OUT / f"{label}-own.csv.gz", "wt", encoding="utf-8") as keep:
        for line in f:
            kind = line[:40].lstrip().split(",", 1)[0].strip()
            if kind == "Stack":
                c = [z.strip() for z in line.split(",")]
                if c[1].isdigit() and (int(c[1]), c[2]) in stacks and c[4].startswith("0x"): stacks[int(c[1]), c[2]].append(int(c[4], 16)); keep.write(line)
                continue
            if kind in ("SampledProfile", "CSwitch", "ReadyThread", "T-Start", "I-Start", "I-DCStart", "I-DCEnd", "HardFault") or kind.startswith("FileIo"):
                c = [z.strip() for z in line.split(",")]
                if len(c) < 4 or not c[1].isdigit(): heads.setdefault(kind, line.strip()[:200]); keep.write(line); continue
                t = int(c[1])
                if kind.startswith("I-"):
                    if mine.search(line):
                        keep.write(line); hx = [z for z in c if z.startswith("0x")]; path = c[-1].strip('"')
                        if len(hx) >= 2: names.add(int(hx[0], 16), int(hx[1], 16), re.sub(r"(?i)^\\device\\harddiskvolume\d+", "D:" if "\\a\\" in path.lower() else "C:", path))
                    continue
                if kind == "T-Start" and me.search(c[2]) and c[3] == str(mark): begin = t; keep.write(line); continue
                if begin is None or t - begin > LONG: continue
                if kind == "SampledProfile":
                    everyone[c[2]] += 1
                    if mine.search(c[2]): samples.append((t - begin, c[3], t)); stacks[t, c[3]] = []; keep.write(line)
                elif kind == "CSwitch" and mine.search(c[2]) and c[6].isdigit():
                    keep.write(line); stacks[t, c[3]] = [] if (t, c[3]) not in stacks else stacks[t, c[3]]
                    if c[3] == main: waits.append((t - begin, int(c[6]), t))
                elif kind == "ReadyThread" and mine.search(c[4]): keep.write(line); stacks.setdefault((t, c[3]), []); c[5] == main and woke.append((t, c[2], c[3]))
                elif (kind.startswith("FileIo") or kind == "HardFault") and mine.search(line): keep.write(line); files.append((t - begin, kind, line.strip()[-260:]))
    say(label, "heads:", heads); print("   threads (samples of 1 ms in the first 2 s after the press):", [(n, tn.get(int(t), t) + (" = the window's" if t == main else "")) for t, n in collections.Counter(z[1] for z in samples).most_common(14)]); print("   all programs:", everyone.most_common(12))
    def call(st):
        n = [names.of(a) for a in st]; i = next((i for i, z in enumerate(n) if z[0] == "flectar-mail.exe"), None)
        if i is None: return told(n[-1]) if n else "no stack"
        return told(n[i - 1]) if i else "its own code"
    until = (got["stands"] or 2000) * 1000; ms = [(t, stacks.get((at, main), [])) for t, th, at in samples if th == main]; slices = collections.defaultdict(collections.Counter)
    for t, st in ms: slices[t // 50000][call(st)] += 1
    print("   the window's thread, samples by what the app called, every 50 ms:"); [print(f"   {i * 50:5} ms {sum(slices[i].values()):3}  " + "  |  ".join(f"{n} {a}" for a, n in slices[i].most_common(5))) for i in sorted(slices)]
    print("   its waits from 1 ms on: ends at ms, how long, calls, who ended it")
    for t, d, at in waits:
        if d >= 1000 and t - d < until + 100000:
            e_ = next((z for z in reversed(woke) if z[0] <= at), None); st = stacks.get((at, main), []); print(f"   {t / 1000:7.1f} {d / 1000:7.1f}  {call(st)} <- " + " < ".join(told(names.of(z)) for z in st[:8])); e_ and print(f"             ended by {e_[1]} {tn.get(int(e_[2]), e_[2]) if e_[2].isdigit() else e_[2]}: " + " < ".join(told(names.of(z)) for z in stacks.get((e_[0], e_[2]), [])[:8]))
    print("   files:", collections.Counter(z[1] for z in files).most_common(12)); [print(f"   {t / 1000:7.1f}  {kd}  {l}") for t, kd, l in files if "Create" in kd or kd == "HardFault"][:120]
    (OUT / f"{label}-modules.json").write_text(json.dumps({hex(b): [hex(e), q_] for b, (e, q_) in names.mods.items()})); (OUT / f"{label}-about.json").write_text(json.dumps(dict(main=main, begin=begin, threads=tn, got=got)))
def served():
    q = subprocess.Popen([sys.executable, "-I", str(HERE / "serve.py"), str(OUT), str(DATA), str(HERE / "photos")], stdout=subprocess.PIPE, text=True); assert q.stdout.readline().strip() == "ready"; return (lambda i: None), q.kill
made.mailbox = served
rest_ = src[src.index("p.screen(W, H); u.SystemParametersInfoW"):]; i = rest_.index('say("xperf:", XPERF)'); j = rest_.index("(OUT / \"rows.json\")")
prep = "time.sleep(12); a.end();"; assert rest_.count(prep) == 1
rest_ = rest_.replace(prep, "time.sleep(12); a.place(); a.click(480, 670); a.away(); time.sleep(3); a.end();"); i = rest_.index('say("xperf:", XPERF)'); j = rest_.index("(OUT / \"rows.json\")")
exec(rest_[:i] + 'say("xperf:", XPERF); {"times": times, "profile": profile}[KIND](); undo and undo()\n' + rest_[j:])
