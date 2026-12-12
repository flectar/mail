"""drive_app.py APP OUT [--modes M,...]

Starts the real app once per presenter mode and records CPU time, wakeups and the
footprint while it sits open, minimized (past the app's 10 s release) and restored,
plus footprint and vmmap reports and screenshots."""
import argparse
import json
import os
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import macstat  # noqa: E402

MODES = {
    "A_cgimage": {"SLINT_SOFTWARE_CGIMAGE": "1"},
    "B_pr": {},
    "C_srgb": {"PROBE814_COLORSPACE": "srgb"},
    "E_release_notear": {"PROBE814_RELEASE": "1", "PROBE814_NOTEAR": "1"},
}


def osascript(script):
    out = subprocess.run(["osascript", "-e", script], capture_output=True, text=True, timeout=20)
    return out.returncode == 0, (out.stdout + out.stderr).strip()


def set_minimized(pid, value):
    flag = "true" if value else "false"
    return osascript(
        'tell application "System Events" to set value of attribute "AXMinimized" of window 1 of '
        f"(first process whose unix id is {pid}) to {flag}"
    )


def window_frame(pid):
    return osascript(
        'tell application "System Events" to get {position, size} of window 1 of '
        f"(first process whose unix id is {pid})"
    )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("app")
    parser.add_argument("out")
    parser.add_argument("--modes", default=",".join(MODES))
    args = parser.parse_args()
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    ws = macstat.windowserver_pid()
    for mode in args.modes.split(","):
        print(f"== {mode}", flush=True)
        subprocess.run(["pkill", "-x", "flectar-mail"], check=False)
        time.sleep(2)
        run_dir = out / mode
        run_dir.mkdir(parents=True, exist_ok=True)
        env = dict(os.environ)
        for key in list(env):
            if key.startswith("PROBE814_") or key == "SLINT_SOFTWARE_CGIMAGE":
                del env[key]
        env.update(PROBE814_STATS="1", FLECTAR_RENDERER="cpu", FLECTAR_BENCHMARK_DISABLE_SYNC="1", **MODES[mode])
        log = open(run_dir / "app.log", "w")
        proc = subprocess.Popen([args.app], stdout=log, stderr=subprocess.STDOUT, env=env)
        events = [{"t": time.time(), "mode": mode, "env": MODES[mode]}]

        def mark(label, **extra):
            events.append({
                "t": time.time(), "mark": label, "app": macstat.rusage(proc.pid),
                "app_ps_cpu": macstat.ps_cpu(proc.pid), "ws_cpu": macstat.ps_cpu(ws) if ws else None, **extra,
            })

        def report(tool, name):
            cmd = {"footprint": ["footprint", "-p"], "vmmap": ["vmmap", "-summary"]}[tool]
            res = subprocess.run(cmd + [str(proc.pid)], capture_output=True, text=True)
            (run_dir / f"{tool}-{name}.txt").write_text(res.stdout + res.stderr)

        def shot(name):
            subprocess.run(["screencapture", "-x", "-t", "jpg", str(run_dir / f"shot-{name}.jpg")], check=False)

        try:
            time.sleep(20)
            mark("open", frame=window_frame(proc.pid))
            shot("open")
            report("footprint", "open")
            report("vmmap", "open")
            time.sleep(15)
            mark("idle-end")
            ok = set_minimized(proc.pid, True)
            mark("minimize", result=ok)
            time.sleep(3)
            mark("min3")
            time.sleep(15)
            mark("min18")
            report("footprint", "min18")
            report("vmmap", "min18")
            ok = set_minimized(proc.pid, False)
            mark("restore", result=ok)
            time.sleep(4)
            mark("restored")
            shot("restored")
            report("footprint", "restored")
            time.sleep(10)
            mark("end")
        except Exception as error:
            events.append({"error": repr(error)})
        finally:
            proc.terminate()
            try:
                proc.wait(10)
            except subprocess.TimeoutExpired:
                proc.kill()
            log.close()
            (run_dir / "events.json").write_text(json.dumps(events, indent=1))
        summary = {e["mark"]: {
            "footprint_mib": round((e.get("app") or {}).get("footprint_mib", 0), 1),
            "cpu_s": round((e.get("app") or {}).get("cpu_s", 0), 2),
            "wakeups": (e.get("app") or {}).get("wakeups"),
            "result": e.get("result"),
        } for e in events if "mark" in e}
        print(json.dumps(summary, indent=1), flush=True)


if __name__ == "__main__":
    main()
