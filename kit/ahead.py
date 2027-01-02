"""ahead.py PLAIN.app ORDERED.app MENU.app OUT : first starts of fresh copies in turns, with F_RDADVISE given from outside the moment the program runs: plain twice (the second as the control), plain with the whole
program read ahead, ordered, ordered with the code of a start read ahead, and with that of mail as well. All mail is made up and on this machine."""
import struct as _s, sys, threading
from pathlib import Path
S4 = Path(__file__).resolve().with_name("four.py").read_text(); exec(S4[:S4.index('\nsay(sh("sw_vers")')])
import fcntl
def text_part(app):
    """Where the program's code lies in its file: offset and size. And the size of the whole part that is code and constants."""
    d = (APPS[app] / "Contents/MacOS/flectar-mail").read_bytes()[:65536]; at = 32
    for _ in range(_s.unpack_from("<I", d, 16)[0]):
        c, size = _s.unpack_from("<II", d, at)
        if c == 0x19 and d[at + 8:at + 24].rstrip(b"\0") == b"__TEXT":
            whole = _s.unpack_from("<Q", d, at + 48)[0]
            for i in range(_s.unpack_from("<I", d, at + 64)[0]):
                o = at + 72 + 80 * i
                if d[o:o + 16].rstrip(b"\0") == b"__text": return _s.unpack_from("<I", d, o + 48)[0], _s.unpack_from("<Q", d, o + 40)[0], whole
        at += size
KINDS = {"plain": ("old", None), "plain2": ("old", None), "plain-all": ("old", "all"), "ordered": ("new", None), "ordered-start": ("new", 11.9e6), "ordered-both": ("new", 24.7e6)}
took = {}
_popen = popen
def popen(name):
    """The start, and beside it the advice, in pieces of 1 MB."""
    how = KINDS.get(name.rstrip("0123456789").rstrip("_"), (None, None))[1]; f = os.open(APPS[name] / "Contents/MacOS/flectar-mail", os.O_RDONLY) if how else None; q = _popen(name)
    if how:
        at, size, whole = text_part("new" if "ordered" in name else "old"); a, n = (0, whole) if how == "all" else (at, int(how))
        def advise():
            s = now()
            for x in range(a, a + n, 1 << 20): fcntl.fcntl(f, 44, _s.pack("<qi4x", x, min(1 << 20, a + n - x)))
            took[name] = (now() - s) * 1000; os.close(f)
        threading.Thread(target=advise, daemon=True).start()
    return q
say(sh("sw_vers").replace("\n", " "), sh("sysctl", "-n", "hw.model", "hw.ncpu", "hw.memsize").replace("\n", " "))
sh("sudo", "mdutil", "-a", "-i", "off"); sh("defaults", "write", "com.apple.dock", "launchanim", "-bool", "false"); sh("killall", "Dock"); time.sleep(4)
free = shutil.disk_usage(Path.home()).free / 1e9; K = min(10, int((free - 6) / (6 * .17))); say("free GB", round(free, 1), "rounds", K)
if K < 2: sys.exit("no room for the copies")
ORDER = random.Random(7); ROUNDS = [[f"{k}_{i}" for k in ORDER.sample(list(KINDS), len(KINDS))] for i in range(1, K + 1)]; MADE = [n for r in ROUNDS for n in r]
for n in MADE: APPS[n] = copy(KINDS[n.rsplit("_", 1)[0]][0], n, True)
print("text:", text_part("old"), text_part("new"), "free GB now", round(shutil.disk_usage(Path.home()).free / 1e9, 1))
exec(F[F.index("\nfor d in (DATA, CACHE): shutil.rmtree"):F.index("\nfor _ in range(3): look(")])
for a in ("old", "new"): look(a, tabs, 4)
rows = {k: [] for k in KINDS}
for n in MADE: k = n.rsplit("_", 1)[0]; r = look(n, tabs, 8); r["advice_ms"] = took.get(n); rows[k].append(r); (OUT / "ahead.json").write_text(json.dumps(rows)); shutil.rmtree(APPS[n].parent)
rnd = random.Random(1)
for key in ("window", "list", "message", "window_cpu", "window_mb", "read_mb", "pageins", "advice_ms"):
    for k, v in rows.items():
        x = [r[key] for r in v if r.get(key) is not None]
        if not x: continue
        line = f"   {key:11} {k:14} {middle(x)}"
        for base in ("plain", "ordered"):
            d = [b[key] - a[key] for a, b in zip(rows[base], v) if a.get(key) is not None and b.get(key) is not None]
            if k == base or not d or (base == "ordered" and "ordered" not in k): continue
            b = sorted(statistics.median(rnd.choices(d, k=len(d))) for _ in range(4000)); line += f"   less {base} {statistics.median(d):+.1f} ({b[100]:+.1f} to {b[3899]:+.1f}), sooner in {sum(y < 0 for y in d)} of {len(d)}"
        print(line, flush=True)
say("done")
