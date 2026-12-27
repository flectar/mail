"""drive.py OUT WxH : the same steps for every way to keep a window's surfaces, then a table."""
import json, os, random, re, statistics, subprocess, sys, time
from pathlib import Path

import numpy as np
from PIL import Image, ImageGrab

import winstat

MODES = {  # program and its switches
    "today": ("old", {}),
    "new": ("new", {}),
    "new-touched": ("new", {"PROBE_TOUCH": "1"}),
    "gdi": ("new", {"SLINT_SOFTWARE_GDI": "1"}),
}
out, size = Path(sys.argv[1]), sys.argv[2]
winstat.resolution(*winstat.largest())
screen = ImageGrab.grab().size
if size == "largest":
    size = f"{screen[0] - 60}x{screen[1] - 130}"
width, height = map(int, size.split("x"))
out.mkdir(parents=True, exist_ok=True)


class Run:
    def __init__(self, mode, name):
        program, extra = MODES[mode]
        self.dir = out / name
        self.dir.mkdir(exist_ok=True)
        env = dict(os.environ, SLINT_BACKEND="winit-software", PROBE_SIZE=size, **extra)
        self.log = self.dir / "app.log"
        self.proc = subprocess.Popen([f"./probe-{program}.exe"], stdin=subprocess.PIPE, text=True, env=env,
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
        self.memory[label] = winstat.private_mb(self.proc.pid)

    def shot(self, name):
        """Everything below the title bar and inside the window's round corners."""
        top = self.y + 40
        w, h = min(width - 24, screen[0] - self.x - 12), min(height - 40, screen[1] - top - 12)
        path = self.dir / f"{name}.png"
        ImageGrab.grab((self.x + 12, top, self.x + 12 + w, top + h)).save(path)

    def finish(self):
        self.send("quit", 1)
        self.proc.kill()


def memory_steps(run):
    run.send("mark use")
    for i in range(30):
        run.send(f"hover {4 + i % 12}", 0.05)
    run.note("in use")
    time.sleep(3)
    run.note("before the rest")
    run.send("rest")
    start = time.monotonic()
    for after in (0.1, 0.5, 1, 2, 5, 10, 20):
        time.sleep(max(0, start + after - time.monotonic()))
        run.note(f"rest for {after} s")
    run.send("mark one-hover")
    run.send("hover 20", 0.3)
    run.note("after a hover")
    time.sleep(2.7)
    run.send("rest", 6.5)
    run.note("at rest again")
    run.send("minimize", 4)
    run.note("minimized")
    run.send("restore", 2.5)
    run.send("hover 5", 0.5)
    run.note("back")
    time.sleep(2.5)
    run.send("rest", 6.5)
    run.note("back, at rest", True)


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


def long_rests(run):
    """The first frames after rests that are long enough for the memory to go, which takes up to five seconds."""
    for i in range(4):
        for first in ("whole", "small"):
            run.send("mark other")
            run.send(f"jump {(i + 1) * 560 + 300}", 0.1)
            run.send(f"hover {40 + i}", 0.1)
            run.send("rest", 6.5)
            if first == "small":
                run.send("mark small-long-after-rest")
                run.send(f"hover {60 + i}", 0.05)
            run.send(f"mark whole-{'50ms-later' if first == 'small' else 'long'}-after-rest")
            run.send(f"jump {(i + 1) * 560}", 0.1)
            run.send("mark whole-2nd-after-rest")
            run.send(f"jump {(i + 1) * 560 + 28}", 0.1)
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
    for i in range(4):  # the first picture after a rest, small and then large
        run.send("rest", 0.5)
        run.send(f"patch {8 + i} {60 + 150 * i} {120 + 70 * i} 110 60 {3368601 * (i + 1)}" if i % 2 == 0 else f"jump {900 + 200 * i}", 0.4)
        run.shot(f"after-rest-{i}")
    run.send("minimize", 3)
    run.send("restore", 3)
    run.shot("restored")
    run.send("patch 3 60 80 200 120 3368601", 0.4)
    # Changes under another window, and a new size right after a rest.
    run.send("rest", 0.3)
    cover = winstat.cover(run.x - 10, run.y - 10, width + 60, height + 90)
    time.sleep(0.7)
    run.send("patch 4 200 90 160 90 11158783", 0.1)
    run.send("rest", 0.3)
    run.send("patch 5 30 200 160 90 6732543", 0.4)
    winstat.uncover(cover)
    time.sleep(0.5)
    run.shot("uncovered")
    for name, w, h in (("smaller", width - 160, height - 90), ("large-again", width, height)):
        run.send("rest", 0.3)
        run.send(f"size {w} {h}", 0.6)
        run.shot(name)
    run.send("patch 6 400 90 120 70 14527061", 0.4)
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


print("one picture is", round(width * height * 4 / 1e6, 1), "MB")
print("screen", screen, "window", size, flush=True)
runs, pictures = {}, {}
for turn in range(3):  # in turns, as a virtual machine's speed drifts
    for mode in MODES:
        run = Run(mode, f"{mode}-{turn}")
        if turn == 0:
            print(mode, run.info, flush=True)
            memory_steps(run)
        if mode != "gdi":
            time_steps(run)
            long_rests(run)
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
        for k in ("FREED", "again=true", "Presenting"):
            kept["log"][k] = kept["log"].get(k, 0) + text.count(k)
        kept.setdefault("released", []).extend(int(us) / 1000 for us in re.findall(r"FREED\nRELEASED us=(\d+)", text))
        kept.setdefault("touched", []).extend(int(us) / 1000 for us in re.findall(r"TOUCHED us=(\d+)", text))

print("\nMEMORY in MB (private bytes / private working set)")
for label in runs["today"]["memory"]:
    print(f"  {label:16}" + "".join(f"{m}: {runs[m]['memory'][label]:<12}" for m in runs))
print("\nFRAMES in ms: median (10th to 90th of a hundred), number")
for mark in ("small-after-rest", "small-long-after-rest", "small-steady", "whole-after-rest", "whole-long-after-rest", "whole-50ms-later-after-rest", "whole-2nd-after-rest", "whole-steady"):
    for mode in runs:
        v = sorted(runs[mode]["times"].get(mark, []))
        if v:
            print(f"  {mark:28}{mode:13}{statistics.median(v):7.2f} ({v[len(v) // 10]:.2f} to {v[len(v) * 9 // 10]:.2f}), {len(v)}")
print("\nSURFACES")
for mode in runs:
    print(f"  {mode:13} skipped {runs[mode]['skipped']} {runs[mode]['log']}")
    if v := sorted(runs[mode]["released"]):
        print(f"  {mode:13} freeing took {statistics.median(v):.2f} ms ({v[len(v) // 10]:.2f} to {v[len(v) * 9 // 10]:.2f}, at most {v[-1]:.2f}), {len(v)} times")
    if v := sorted(runs[mode]["touched"]):
        print(f"  {mode:13} touching took {statistics.median(v):.2f} ms ({v[len(v) // 10]:.2f} to {v[len(v) * 9 // 10]:.2f}), {len(v)} times")
print("\nPICTURES against softbuffer's whole ones, then against the own whole one")
for mode, folder in pictures.items():
    names = sorted(p.stem for p in pictures["gdi"].glob("*.png"))
    results = [f"{n}: {same(folder / f'{n}.png', pictures['gdi'] / f'{n}.png')}" for n in names]
    results.append(f"own: {same(folder / 'restored-change.png', folder / 'whole.png')}")
    bad = [r for r in results if not r.endswith(": same")]
    print(f"  {mode:13} {len(results) - len(bad)} of {len(results)} the same", *bad, sep="\n    ")
colours = {n: len(np.unique(np.asarray(Image.open(pictures["new"] / f"{n}.png").convert("RGB")).reshape(-1, 3), axis=0)) for n in ("change-00", "change-09", "whole")}
print("  colours in the pictures", colours)
(out / "runs.json").write_text(json.dumps(runs))
