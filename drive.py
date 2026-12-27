#!/usr/bin/env python3
"""drive.py APPRUN PROFILE NAME OUT new|old [STEPS] : the app drives itself (TRY_DRIVE) on the compositor of WAYLAND_DISPLAY.
Two screenshots, after some hundred mixed changes and after everything was drawn again, have to have the same pixels.
Prints the time per frame by kind of step, the ages of the buffers, and what the window's buffers take."""
import collections, json, os, re, resource, shutil, signal, statistics as st, struct, subprocess, sys, tempfile, threading, time, zlib
from pathlib import Path
resource.setrlimit(resource.RLIMIT_AS, (2_000_000 * 1024,) * 2)
app, profile, name, out, mode = sys.argv[1:6]; steps = sys.argv[6] if len(sys.argv) > 6 else "300"
out = Path(out); out.mkdir(parents=True, exist_ok=True); home = Path(tempfile.mkdtemp(prefix="drive-", dir=out)); go = home / "go"; go.mkdir()
for part in ("data", "cache"):
    shutil.copytree(Path(profile) / part, home / part)
env = {**os.environ, "XDG_DATA_HOME": str(home / "data"), "XDG_CACHE_HOME": str(home / "cache"), "XDG_CONFIG_HOME": str(home / "config"), "XDG_STATE_HOME": str(home / "state"),
       "FLECTAR_RENDERER": "cpu", "FLECTAR_BENCHMARK_DISABLE_SYNC": "1", "TRY_DRIVE": str(go), "TRY_STEPS": steps}
env.pop("DISPLAY", None)
if mode == "old": env["SOFTBUFFER_TRY_OLD"] = "1"
def shot(what):
    f = out / f"{name}-{mode}-{what}.png"; f.unlink(missing_ok=True)
    if name.startswith("sway"): subprocess.run([os.environ.get("GRIM", "grim"), str(f)], check=True, timeout=30)
    elif name == "weston":
        d = Path(tempfile.mkdtemp(dir=home)); subprocess.run(["weston-screenshooter"], cwd=d, check=True, timeout=30); shutil.move(next(d.glob("*.png")), f)
    elif name == "gnome":
        r = subprocess.run(["gdbus", "call", "--session", "--dest", "org.gnome.Shell.Screenshot", "--object-path", "/org/gnome/Shell/Screenshot", "--method", "org.gnome.Shell.Screenshot.ScreenshotWindow", "true", "false", "false", str(f)], capture_output=True, text=True, timeout=30)
        if not f.exists(): print("no picture:", r.stdout, r.stderr)
    elif name.startswith("kwin"):
        import dbus
        r, w = os.pipe(); got = []
        t = threading.Thread(target=lambda: got.append(b"".join(iter(lambda: os.read(r, 1 << 20), b"")))); t.start()
        i = dbus.Interface(dbus.SessionBus().get_object("org.kde.KWin", "/org/kde/KWin/ScreenShot2"), "org.kde.KWin.ScreenShot2")
        info = i.CaptureWorkspace(dbus.Dictionary({}, signature="sv"), dbus.types.UnixFd(w)); os.close(w); t.join(30)
        W, H, stride = int(info["width"]), int(info["height"]), int(info["stride"]); raw = got[0]
        rows = b"".join(b"\0" + bgr(raw[y * stride:y * stride + W * 4]) for y in range(H))
        chunk = lambda k, d: struct.pack(">I", len(d)) + k + d + struct.pack(">I", zlib.crc32(k + d))
        f.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", W, H, 8, 6, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(rows, 1)) + chunk(b"IEND", b""))
    return f
def bgr(row):
    a = bytearray(row); a[0::4], a[2::4] = row[2::4], row[0::4]; return bytes(a)
def pixels(f):
    b = f.read_bytes(); at = 8; data = b""; head = None
    while at < len(b):
        n, k = struct.unpack_from(">I4s", b, at)
        if k == b"IHDR": head = b[at + 8:at + 8 + n]
        if k == b"IDAT": data += b[at + 8:at + 8 + n]
        at += n + 12
    return head, zlib.decompress(data)
def buffers():
    r = []
    for p in Path("/proc").glob("[0-9]*"):
        try:
            if "flectar" not in os.readlink(p / "exe"): continue
            cur = None
            for l in open(p / "smaps"):
                m = re.match(r"[0-9a-f]+-[0-9a-f]+ \S+ \S+ \S+ \S+\s*(.*)", l)
                if m: cur = m[1]
                elif l.startswith("Rss:") and cur and "softbuffer" in cur: r.append(int(l.split()[1]) * 1024 / 1e6)
        except OSError: pass
    return "buffers " + " + ".join(f"{x:.1f}" for x in r) + " MB"
p = subprocess.Popen([app], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, errors="replace", start_new_session=True)
kind = "start"; frames = collections.defaultdict(list); ages = collections.Counter(); real = collections.Counter(); per = collections.defaultdict(list); tail = collections.deque(maxlen=25); shots = {}; done = False; panics = []
timer = threading.Timer(float(os.environ.get("LIMIT", 280)), lambda: os.killpg(p.pid, signal.SIGKILL)); timer.start(); log = open(out / f"{name}-{mode}.log", "w")
print(f"== {name} {mode}", flush=True)
for l in p.stderr:
    log.write(l); tail.append(l.rstrip())
    if "panicked" in l: panics.append(l.strip())
    if m := re.match(r"TRY-STEP \d+ (\S+)", l): kind = m[1]; per[kind].append(0.0)
    elif m := re.match(r"TRY-FRAME (\S+) age (\d+) get (\d+) draw (\d+) area (\d+)", l):
        g, d, a = int(m[3]) / 1000, int(m[4]) / 1000, int(m[5])
        if kind not in ("start", "end"): frames[kind].append((g, d, a)); ages[int(m[2])] += 1; real[int(m[2])] += a > 0; per[kind][-1] += g + d
    elif m := re.match(r"TRY-AT (\S+)", l):
        kind = "end"; at = m[1]; line = f"  {at}: {buffers()}"
        if at in ("mixed", "whole"):
            try: shots[at] = shot(at)
            except Exception as e: line += f" | no picture: {e!r}"
        print(line, flush=True); (go / at).write_text("")
        if at == "shrunk-rest": done = True; os.killpg(p.pid, signal.SIGTERM); break
timer.cancel()
try: p.wait(5)
except subprocess.TimeoutExpired: os.killpg(p.pid, signal.SIGKILL)
if len(shots) == 2 and all(f.exists() for f in shots.values()):
    (h1, a), (h2, b) = pixels(shots["mixed"]), pixels(shots["whole"]); diff = sum(x != y for x, y in zip(a, b)) + abs(len(a) - len(b))
    print(f"  pictures: {'the same' if h1 == h2 and diff == 0 else f'DIFFERENT in {diff} bytes'}, {struct.unpack('>II', h1[:8])}, {len(set(a[i:i + 4] for i in range(0, len(a), 4099)))} colours sampled")
else: print("  NO PICTURES to compare")
print(f"  ages of the buffers drawn into: {dict(sorted(ages.items()))}, by frames that drew something: {dict(sorted(real.items()))}")
for k, v in sorted(frames.items()):
    every = len(v); v = [f for f in v if f[2]] or [(0, 0, 0)]
    g, d, a = zip(*v); s = sorted(per[k]); q = lambda x: f"{st.median(x):.2f}"
    print(f"  {k}: {len(v)} of {every} frames drew in {len(per[k])} steps | a frame: buffer {q(g)} + drawing {q(d)} ms, {st.median(a) / 1000:.0f} thousand pixels, 90% {sorted(x + y for x, y, _ in v)[int(len(v) * .9)]:.2f} ms | a step in all {q(s)} ms")
if panics or not done: print("  NOT FINISHED" if not done else "  PANIC", *panics, *tail, sep="\n    ")
shutil.rmtree(home, ignore_errors=True)
