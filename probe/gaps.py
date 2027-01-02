"""Gaps between the pictures of the app, from SurfaceFlinger's own times."""
import glob
for path in sorted(glob.glob("latency-*.txt")):
    layer, period, times = None, 0, {}
    for line in open(path):
        part = line.split()
        if line.startswith("#"):
            layer = line[2:].strip()
        elif len(part) == 1:
            period = int(part[0])
        elif len(part) == 3 and 0 < int(part[1]) < 2**62:
            times.setdefault(layer, []).append(int(part[1]))
    for layer, t in times.items():
        t = sorted(set(t))
        gaps = [(b - a) / 1e6 for a, b in zip(t, t[1:])]
        if len(gaps) > 10:
            late = [f"{g:.0f} at {(b - t[0]) / 1e6:.0f}" for g, b in zip(gaps, t[1:]) if g > 1.5 * period / 1e6]
            print(f"{path}: {len(t)} pictures, {period / 1e6:.1f} ms a frame, later than one frame in ms: {', '.join(late) or 'none'}")
