"""drive.py OUT WxH : the same steps for every way to keep a window's surfaces, then a table."""
import json, os, random, re, statistics, subprocess, sys, time
from pathlib import Path

import numpy as np
from PIL import Image

import macstat
from film import film

MODES = {  # program and its switches
    "today": ("old", {}),
    "new": ("new", {}),
    "new-at-once": ("new", {"PROBE_AT_ONCE": "1"}),
    "cgimage": ("new", {"SLINT_SOFTWARE_CGIMAGE": "1"}),
}
out, size = Path(sys.argv[1]), sys.argv[2]
width, height = map(int, size.split("x"))
out.mkdir(parents=True, exist_ok=True)


class Run:
    def __init__(self, mode, name):
        program, extra = MODES[mode]
        self.dir = out / name
        self.dir.mkdir(exist_ok=True)
        env = dict(os.environ, SLINT_BACKEND="winit-software", PROBE_SIZE=size, **extra)
        self.log = self.dir / "app.log"
        self.proc = subprocess.Popen(["./probe-" + program], stdin=subprocess.PIPE, text=True, env=env,
                                     stdout=subprocess.DEVNULL, stderr=open(self.log, "w"))
        self.memory = {}
        self.wait("PROBEAPP ready")
        time.sleep(2)
        self.send("pos 20 40", 1.5)
        self.send("info", 0.5)
        info = re.search(r"info size=(\d+)x(\d+) scale=(\S+) position=(-?\d+),(-?\d+)", self.log.read_text())
        self.info = info.group(0)
        self.x, self.y = int(info.group(4)), int(info.group(5))
        self.send("hover 3", 0.5)

    def wait(self, text):
        for _ in range(150):
            if text in self.log.read_text():
                return
            time.sleep(0.2)
        raise SystemExit(f"no {text}: {self.log.read_text()[-800:]}")

    def send(self, line, pause=0.0):
        self.proc.stdin.write(line + "\n")
        self.proc.stdin.flush()
        time.sleep(pause)

    def note(self, label, report=False):
        self.memory[label] = round(macstat.rusage(self.proc.pid)["footprint_mib"] * 1.048576, 1)
        if report:
            text = subprocess.run(["footprint", "-p", str(self.proc.pid)], capture_output=True, text=True)
            (self.dir / f"footprint-{label}.txt").write_text(text.stdout + text.stderr)

    def shot(self, name):
        """Everything below the title bar and inside the window's round corners."""
        top = self.y + 40
        w, h = min(width - 24, screen[0] - self.x - 12), min(height - 40, screen[1] - top - 12)
        path = self.dir / f"{name}.png"
        subprocess.run(["screencapture", "-x", "-t", "png", f"-R{self.x + 12},{top},{w},{h}", str(path)], check=False)

    def finish(self):
        self.send("quit", 1)
        self.proc.kill()


def memory_steps(run):
    run.send("mark use")
    for i in range(30):
        run.send(f"hover {4 + i % 12}", 0.05)
    run.note("in use", True)
    time.sleep(3)
    run.send("rest", 2)
    run.note("at rest", True)
    run.send("mark one-hover")
    run.send("hover 9", 0.3)
    run.note("after a hover")
    time.sleep(2.7)
    run.send("rest", 2)
    run.note("at rest again")
    run.shot("before-hiding")
    run.send("hide", 10)
    run.note("hidden 10 s", True)
    run.send("show", 1.5)
    run.shot("shown-again")
    run.note("shown again")
    time.sleep(2.5)
    run.send("rest", 2)
    run.note("shown, at rest", True)


def hiding_steps(run, times):
    """What is on screen while the window goes and comes."""
    place = (run.x + 40, run.y + 60, min(width - 80, 700), min(height - 100, 400))
    seen = {"hide": [], "show": []}
    for i in range(times):
        for command in ("hide", "show"):
            seen[command].append(film(run.send, command, place, 0.25))
            time.sleep(0.1 if i % 2 else 1.1)  # shown again before and after the picture is freed
    for command, films in seen.items():
        odd = [f for f in films if "off" in f]
        between = [f for f in films if any(0.02 < float(t) < 0.98 for t in re.findall(r"ms:(-?[\d.]+)", f))]
        print(f"  {command}: {len(films)} times, {len(odd)} with something else on screen, {len(between)} with a mixture", *odd[:6], *between[:3], sep="\n    ", flush=True)


def time_steps(run):
    for i in range(20):
        run.send("mark other")
        for j in range(4):
            run.send(f"hover {2 + (i + j) % 9}", 0.04)
        run.send("rest", 0.35)
        run.send("mark small-after-rest")
        run.send(f"hover {11 + i % 3}", 0.12)
        run.send("mark small-steady")
        for j in range(4):
            run.send(f"hover {2 + (i + j) % 9}", 0.05)
        run.send("rest", 0.35)
        run.send("mark whole-after-rest")
        run.send(f"jump {(i + 1) * 560}", 0.12)
        run.send("mark whole-steady")
        for j in range(4):
            run.send(f"jump {(i + 1) * 560 + j * 28 + 28}", 0.05)
    run.send("mark other")


def picture_steps(run):
    """260 changes at any place. The pauses differ, so rests meet every number of held surfaces."""
    r = random.Random(5)
    run.send("mark pictures")
    run.send("jump 1400", 0.3)
    for i in range(260):
        kind = r.random()
        if kind < 0.75:
            w, h = r.choice([(20, 12), (90, 40), (300, 160)])
            x, y = r.randrange(-10, width - 8), r.randrange(-6, height - 8)
            run.send(f"patch {r.randrange(24)} {x} {y} {w} {h} {r.randrange(1 << 24)}")
        elif kind < 0.93:
            run.send(f"hover {r.randrange(50, 70)}")
        else:
            run.send(f"jump {r.randrange(0, 2000)}")
        time.sleep(r.choice([0, 0.004, 0.017, 0.03]))
        if r.random() < 0.2:
            run.send("rest", r.choice([0, 0.02, 0.1]))
        if i % 26 == 25:
            time.sleep(0.5)
            run.shot(f"change-{i // 26:02}")
    run.send("hide", 0.3)
    run.send("show", 1.5)
    run.shot("restored")
    run.send("hide", 2.5)
    run.send("show", 1.5)
    run.shot("restored-late")
    run.send("patch 3 60 80 200 120 3368601", 0.4)
    run.shot("restored-change")
    run.send("full", 1.6)
    run.shot("whole")


def frames(run):
    """The first frame's time after each mark for the after-rest ones, all of them for the others."""
    times, mark, first, skipped = {}, "", True, 0
    for line in run.log.read_text().splitlines():
        if line.startswith("PROBEAPP mark "):
            mark, first = line[14:], True
        elif line.startswith("FRAME"):
            us, skip = re.match(r"FRAME us=(\d+) skipped=(\w+)", line).groups()
            skipped += skip == "true"
            if skip == "false" and (first or not mark.endswith("after-rest")):
                times.setdefault(mark, []).append(int(us) / 1000)
                first = False
    return times, skipped


def same(a, b):
    if not (a.exists() and b.exists()):
        return "missing"
    a, b = (np.asarray(Image.open(p).convert("RGB")).astype(int) for p in (a, b))
    if a.shape != b.shape:
        return f"sizes {a.shape} {b.shape}"
    d = np.abs(a - b).max(axis=2)
    if not d.any():
        return "same"
    rows, cols = np.nonzero(d)
    return f"{(d > 0).sum()} pixels differ by up to {d.max()} in {cols.min()},{rows.min()}..{cols.max()},{rows.max()}"


probe = subprocess.run(["screencapture", "-x", "-t", "png", "screen.png"], check=False)
screen = Image.open("screen.png").size
print("screen", screen, "window", size, flush=True)
runs, pictures = {}, {}
for turn in range(1):
    for mode in MODES:
        run = Run(mode, f"{mode}-{turn}")
        if turn == 0:
            print(mode, run.info, flush=True)
            memory_steps(run)
            hiding_steps(run, 10 if mode == "cgimage" else 60)
        if mode != "cgimage":
            time_steps(run)
        if turn == 0:
            picture_steps(run)
            pictures[mode] = run.dir
        run.finish()
        times, skipped = frames(run)
        kept = runs.setdefault(mode, {"memory": run.memory, "times": {}, "skipped": 0, "log": {}})
        kept["skipped"] += skipped
        for k, v in times.items():
            kept["times"].setdefault(k, []).extend(v)
        text = run.log.read_text()
        for k in ("SPARE in_use=true", "SPARE in_use=false", "TAKEN before=0", "TAKEN before=1", "TAKEN before=2", "again=true",
                  "Presenting through"):
            kept["log"][k] = kept["log"].get(k, 0) + text.count(k)

print("\nMEMORY in MB (footprint)")
for label in runs["today"]["memory"]:
    print(f"  {label:16}" + "".join(f"{m}: {runs[m]['memory'][label]:<9}" for m in runs))
print("\nFRAMES in ms: median (10th to 90th of a hundred), number")
for mark in ("small-after-rest", "small-steady", "whole-after-rest", "whole-steady"):
    for mode in runs:
        v = sorted(runs[mode]["times"].get(mark, []))
        if v:
            print(f"  {mark:18}{mode:13}{statistics.median(v):7.2f} ({v[len(v) // 10]:.2f} to {v[len(v) * 9 // 10]:.2f}), {len(v)}")
print("\nSURFACES")
for mode in runs:
    print(f"  {mode:13} skipped {runs[mode]['skipped']} {runs[mode]['log']}")
print("\nPICTURES against softbuffer's whole ones, then against the own whole one")
for mode, folder in pictures.items():
    names = sorted(p.stem for p in pictures["cgimage"].glob("*.png"))
    results = [f"{n}: {same(folder / f'{n}.png', pictures['cgimage'] / f'{n}.png')}" for n in names]
    results.append(f"shown again: {same(folder / 'before-hiding.png', folder / 'shown-again.png')}")
    results.append(f"own: {same(folder / 'restored-change.png', folder / 'whole.png')}")
    bad = [r for r in results if not r.endswith(": same")]
    print(f"  {mode:13} {len(results) - len(bad)} of {len(results)} the same", *bad, sep="\n    ")
colours = {n: len(np.unique(np.asarray(Image.open(pictures["new"] / f"{n}.png").convert("RGB")).reshape(-1, 3), axis=0)) for n in ("change-00", "change-09", "whole")}
print("  colours in the pictures", colours)
empty = [str(p) for f in pictures.values() for p in f.glob("*.png") if len(np.unique(np.asarray(Image.open(p).convert("RGB")).reshape(-1, 3), axis=0)) < 10]
print("  EMPTY PICTURES", empty)
print("\nTHE SYSTEM'S TABLE, dirty and what else it counts, of the pictures alone")
for mode, folder in pictures.items():
    for path in sorted(folder.glob("footprint-*.txt"), key=lambda p: p.stat().st_mtime):
        lines = [" ".join(l.split()) for l in path.read_text().splitlines() if re.search(r"IOSurface|CG image|CGImage|CoreAnimation|TOTAL", l)]
        print(f"  {mode:13} {path.stem[10:]:16}", " | ".join(lines))
(out / "runs.json").write_text(json.dumps(runs))
