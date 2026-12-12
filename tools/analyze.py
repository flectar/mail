"""analyze.py OUT: frame, CPU and memory figures per phase, screenshot checks and swatch
colours for every run under OUT (OUT/<group>/<mode>), into OUT/summary.json and .md."""
import json
import re
import statistics
import sys
from pathlib import Path

import numpy as np
from PIL import Image

SWATCHES = ["ff0000", "00ff00", "0000ff", "808080", "3478f6", "f5a623", "ffffff", "000000"]
PHASES = [
    ("idle", "open", "idle-end"),
    ("spin", "spin", "spin-end"),
    ("scroll", "scroll", "scroll-end"),
    ("full", "full", "full-end"),
    ("minimized", "minimize", "min13"),
    ("restore", "restore", "restored"),
    ("scroll2", "scroll2", "scroll2-end"),
    ("hidden", "hide", "hidden"),
    ("shown", "hidden", "shown"),
]
PAIRS = [
    ("scrolled", "scrolled-full"),
    ("restored", "scrolled-full"),
    ("scroll2", "scroll2-full"),
    ("shown", "scroll2-full"),
]
FRAME = re.compile(r"PROBE814 f ts=(\S+) kind=(\S+) render_us=(\d+) copy_us=(\d+) commit_us=(\d+) "
                   r"damage_px=(\d+) copied_px=(\d+) held=(\d+) surfaces=(\d+) size=(\d+)x(\d+) resized=(\d)")
INFO = re.compile(r"PROBEAPP ts=(\S+) info size=(\d+)x(\d+) scale=(\S+)")


def pct(values, q):
    if not values:
        return None
    values = sorted(values)
    return values[min(len(values) - 1, int(q * len(values)))]


def frames_in(frames, start, end):
    return [f for f in frames if start <= f["ts"] < end]


def phase_stats(frames, before, after):
    presented = [f for f in frames if f["kind"] in ("ok", "created", "held0", "cg")]
    kinds = {}
    for f in frames:
        kinds[f["kind"]] = kinds.get(f["kind"], 0) + 1
    ms = lambda key: [f[key] / 1000 for f in presented]
    total = [(f["render_us"] + f["copy_us"] + f["commit_us"]) / 1000 for f in presented]
    gaps = [(b["ts"] - a["ts"]) * 1000 for a, b in zip(presented, presented[1:])]
    secs = after["t"] - before["t"]
    delta = lambda pick: (pick(after) - pick(before)) if pick(after) is not None and pick(before) is not None else None
    return {
        "secs": round(secs, 2),
        "kinds": kinds,
        "presented": len(presented),
        "fps": round(len(presented) / secs, 1) if secs > 0 else None,
        "render_ms_mean": round(statistics.mean(ms("render_us")), 3) if presented else None,
        "copy_ms_mean": round(statistics.mean(ms("copy_us")), 3) if presented else None,
        "commit_ms_mean": round(statistics.mean(ms("commit_us")), 3) if presented else None,
        "frame_ms_p50": round(pct(total, 0.5), 3) if total else None,
        "frame_ms_p95": round(pct(total, 0.95), 3) if total else None,
        "frame_ms_max": round(max(total), 3) if total else None,
        "gap_ms_p50": round(pct(gaps, 0.5), 1) if gaps else None,
        "gap_ms_p95": round(pct(gaps, 0.95), 1) if gaps else None,
        "gap_ms_max": round(max(gaps), 1) if gaps else None,
        "damage_mpx": round(sum(f["damage_px"] for f in frames) / 1e6, 2),
        "copied_mpx": round(sum(f["copied_px"] for f in presented) / 1e6, 2),
        "held_max": max((f["held"] for f in frames), default=0),
        "surfaces_max": max((f["surfaces"] for f in frames), default=0),
        "app_cpu_s": round(delta(lambda e: (e.get("app") or {}).get("cpu_s")) or 0, 3),
        "app_ps_cpu_s": delta(lambda e: e.get("app_ps_cpu")),
        "ws_cpu_s": delta(lambda e: e.get("ws_cpu")),
        "wakeups": delta(lambda e: (e.get("app") or {}).get("wakeups")),
        "footprint_mib_end": round((after.get("app") or {}).get("footprint_mib", 0), 1),
    }


def load(path):
    return np.asarray(Image.open(path).convert("RGB")).astype(np.int16)


def find_content(img, scale):
    """The window content's top left, from the white swatch followed by the black one."""
    w = int(64 * scale)
    white = (img == 255).all(axis=2)
    black = (img == 0).all(axis=2)
    edge = white[:, :-1] & black[:, 1:]
    for y, x in zip(*np.nonzero(edge)):
        x_black = x + 1
        if x_black - 6 * w - w < 0 or y + w > img.shape[0]:
            continue
        if not white[y : y + w - 2, x_black - w + 1 : x_black].all():
            continue
        if not black[y : y + w - 2, x_black : x_black + w - 1].all():
            continue
        return int(x_black - 7 * w), int(y)
    return None


def swatch_colours(crop, scale):
    w = int(64 * scale)
    out = {}
    for i, name in enumerate(SWATCHES):
        patch = crop[w // 4 : 3 * w // 4, i * w + w // 4 : i * w + 3 * w // 4]
        out[name] = [round(float(v), 1) for v in patch.reshape(-1, 3).mean(axis=0)]
    return out


def diff(a, b):
    if a is None or b is None or a.shape != b.shape:
        return {"comparable": False}
    d = np.abs(a - b).max(axis=2)
    ys, xs = np.nonzero(d)
    result = {
        "comparable": True,
        "pixels": int((d > 0).sum()),
        "pixels_over_8": int((d > 8).sum()),
        "max": int(d.max()),
        "mean_rgb": [round(float(v), 2) for v in (a - b).reshape(-1, 3).mean(axis=0)],
    }
    if len(ys):
        result["bbox"] = [int(xs.min()), int(ys.min()), int(xs.max()) + 1, int(ys.max()) + 1]
    return result


def analyze_run(run_dir):
    events = json.loads((run_dir / "events.json").read_text())
    log = (run_dir / "app.log").read_text(errors="replace")
    frames = []
    for m in FRAME.finditer(log):
        frames.append({
            "ts": float(m[1]), "kind": m[2], "render_us": int(m[3]), "copy_us": int(m[4]),
            "commit_us": int(m[5]), "damage_px": int(m[6]), "copied_px": int(m[7]),
            "held": int(m[8]), "surfaces": int(m[9]), "size": (int(m[10]), int(m[11])),
        })
    infos = [(float(m[1]), int(m[2]), int(m[3]), float(m[4])) for m in INFO.finditer(log)]
    marks = {e["mark"]: e for e in events if "mark" in e}
    result = {
        "mode": events[0].get("mode"),
        "frames_total": len(frames),
        "kinds_total": {},
        "phases": {},
        "footprint_mib": {k: round((e.get("app") or {}).get("footprint_mib", 0), 1) for k, e in marks.items()},
        "releases": log.count("PROBE814 release"),
        "occluded_lines": re.findall(r"PROBE814 occluded=\w+", log),
        "fallback": "IOSurface failed" in log,
        "shots": {},
        "pairs": {},
    }
    for f in frames:
        result["kinds_total"][f["kind"]] = result["kinds_total"].get(f["kind"], 0) + 1
    for name, start, end in PHASES:
        if start in marks and end in marks:
            result["phases"][name] = phase_stats(
                frames_in(frames, marks[start]["t"], marks[end]["t"]), marks[start], marks[end]
            )

    crops = {}
    for event in events:
        if "shot" not in event:
            continue
        name = event["shot"]
        path = run_dir / f"shot-{name}.png"
        if not path.exists():
            result["shots"][name] = {"missing": True}
            continue
        info = [i for i in infos if i[0] <= event["t"]]
        if not info:
            result["shots"][name] = {"no_info": True}
            continue
        _, width, height, scale = info[-1]
        img = load(path)
        origin = find_content(img, scale)
        if origin is None:
            result["shots"][name] = {"window_not_found": True}
            continue
        x0, y0 = origin
        crop = img[y0 : y0 + height, x0 : x0 + width]
        crops[name] = crop
        Image.fromarray(crop.astype(np.uint8)).save(run_dir / f"crop-{name}.png", optimize=True)
        path.unlink()  # the crops are enough, and the screens are large
        result["shots"][name] = {"origin": origin, "size": [width, height], "scale": scale,
                                 "swatches": swatch_colours(crop, scale)}
    for a, b in PAIRS:
        if a in crops and b in crops:
            result["pairs"][f"{a} vs {b}"] = diff(crops[a], crops[b])
    return result, crops


def table(rows, header):
    out = ["| " + " | ".join(header) + " |", "|" + "---|" * len(header)]
    out += ["| " + " | ".join("" if v is None else str(v) for v in row) + " |" for row in rows]
    return "\n".join(out)


def main():
    root = Path(sys.argv[1])
    summary = {}
    md = ["# #814 presenter probe", ""]
    for display in (root / "display-before.json", root / "display-after.json"):
        if display.exists():
            md += [f"`{display.name}`: {display.read_text().strip()[:600]}", ""]
    for group in sorted(p for p in root.iterdir() if p.is_dir()):
        runs = {}
        all_crops = {}
        for run_dir in sorted(p for p in group.iterdir() if (p / "events.json").exists()):
            try:
                runs[run_dir.name], all_crops[run_dir.name] = analyze_run(run_dir)
            except Exception as error:
                runs[run_dir.name] = {"error": repr(error)}
        reference = all_crops.get("A_cgimage", {})
        for mode, crops in all_crops.items():
            runs[mode]["vs_cgimage"] = {
                name: diff(crop, reference.get(name)) for name, crop in crops.items() if name in reference
            }
        summary[group.name] = runs
        md += [f"## {group.name}", ""]
        rows = []
        for mode, r in runs.items():
            if "error" in r:
                rows.append([mode, r["error"]])
                continue
            fp = r["footprint_mib"]
            rows.append([mode, fp.get("open"), fp.get("scroll-end"), fp.get("min3"), fp.get("min13"),
                         fp.get("restored"), fp.get("hidden"), fp.get("shown"), r["releases"],
                         r["kinds_total"], r["fallback"]])
        md += ["Footprint (MiB) at each mark, frame kinds overall", "",
               table(rows, ["mode", "open", "scrolled", "min 3 s", "min 13 s", "restored", "hidden",
                            "shown", "releases", "kinds", "fallback"]), ""]
        for phase in ("idle", "spin", "scroll", "full", "minimized", "restore", "scroll2", "hidden", "shown"):
            rows = []
            for mode, r in runs.items():
                p = r.get("phases", {}).get(phase)
                if p:
                    rows.append([mode, p["secs"], p["presented"], p["fps"], p["render_ms_mean"],
                                 p["copy_ms_mean"], p["commit_ms_mean"], p["frame_ms_p50"],
                                 p["frame_ms_p95"], p["frame_ms_max"], p["gap_ms_p95"], p["gap_ms_max"],
                                 p["damage_mpx"], p["copied_mpx"], p["app_cpu_s"], p["ws_cpu_s"],
                                 p["wakeups"], p["held_max"], p["surfaces_max"], p["kinds"]])
            if rows:
                md += [f"Phase `{phase}`", "", table(rows, [
                    "mode", "s", "frames", "fps", "render ms", "copy ms", "commit ms", "p50 ms",
                    "p95 ms", "max ms", "gap p95", "gap max", "damage Mpx", "copied Mpx",
                    "app CPU s", "WS CPU s", "wakeups", "held max", "surfaces", "kinds"]), ""]
        rows = []
        for mode, r in runs.items():
            for pair, d in r.get("pairs", {}).items():
                rows.append([mode, pair, d.get("pixels"), d.get("pixels_over_8"), d.get("max"), d.get("bbox")])
        md += ["Same run, partial frame against a full repaint", "",
               table(rows, ["mode", "pair", "pixels", "over 8", "max", "bbox"]), ""]
        rows = []
        for mode, r in runs.items():
            for name, d in r.get("vs_cgimage", {}).items():
                rows.append([mode, name, d.get("pixels"), d.get("pixels_over_8"), d.get("max"), d.get("mean_rgb")])
        md += ["Against the CGImage presenter, same shot", "",
               table(rows, ["mode", "shot", "pixels", "over 8", "max", "mean rgb"]), ""]
        rows = []
        for mode, r in runs.items():
            shot = r.get("shots", {}).get("colour") or r.get("shots", {}).get("open") or {}
            if "swatches" in shot:
                rows.append([mode] + [" ".join(f"{v:.0f}" for v in shot["swatches"][s]) for s in SWATCHES])
        md += ["Swatches (mean RGB on screen)", "", table(rows, ["mode"] + SWATCHES), ""]
    (root / "summary.json").write_text(json.dumps(summary, indent=1))
    (root / "summary.md").write_text("\n".join(md))
    print("\n".join(md))


if __name__ == "__main__":
    main()
