"""drive.py APP OUT [--size WxH] [--modes M,...] [--colour-only]

Runs the probe app once per presenter mode through a fixed scenario and records the
driver's timeline (marks with CPU time, wakeups and footprint), screenshots, footprint
and vmmap reports, next to the app's own per-frame log."""
import argparse
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import macstat  # noqa: E402

MODES = {
    "A_cgimage": {"SLINT_SOFTWARE_CGIMAGE": "1"},
    "B_pr": {},
    "B2_two_notear": {"PROBE814_MAX_SURFACES": "2", "PROBE814_NOTEAR": "1"},
    "C_srgb": {"PROBE814_COLORSPACE": "srgb"},
    "D_screen": {"PROBE814_COLORSPACE": "screen"},
    "E_release_notear": {"PROBE814_RELEASE": "1", "PROBE814_NOTEAR": "1"},
    "F_opaque": {"PROBE814_RELEASE": "1", "PROBE814_NOTEAR": "1", "PROBE814_OPAQUE": "1"},
}


class Run:
    def __init__(self, app, out, mode, size):
        self.dir = out / mode
        self.dir.mkdir(parents=True, exist_ok=True)
        env = dict(os.environ)
        for key in list(env):
            if key.startswith("PROBE814_") or key == "SLINT_SOFTWARE_CGIMAGE":
                del env[key]
        env.update(
            SLINT_BACKEND="winit-software",
            SLINT_DESTROY_WINDOW_ON_HIDE="1",
            PROBE814_STATS="1",
            **MODES[mode],
        )
        if size:
            env["PROBE_SIZE"] = size
        self.log_path = self.dir / "app.log"
        self.log = open(self.log_path, "w")
        self.proc = subprocess.Popen(
            [app], stdin=subprocess.PIPE, stdout=self.log, stderr=subprocess.STDOUT, text=True, env=env
        )
        self.pid = self.proc.pid
        self.ws = macstat.windowserver_pid()
        self.events = [{"t": time.time(), "mode": mode, "env": MODES[mode], "size": size}]

    def send(self, line):
        self.proc.stdin.write(line + "\n")
        self.proc.stdin.flush()

    def sample(self):
        return {
            "app": macstat.rusage(self.pid),
            "app_ps_cpu": macstat.ps_cpu(self.pid),
            "ws_cpu": macstat.ps_cpu(self.ws) if self.ws else None,
        }

    def mark(self, label):
        self.send(f"mark {label}")
        self.events.append({"t": time.time(), "mark": label, **self.sample()})

    def wait_log(self, pattern, timeout):
        deadline = time.time() + timeout
        while time.time() < deadline:
            if re.search(pattern, self.log_path.read_text(errors="replace")):
                return True
            if self.proc.poll() is not None:
                return False
            time.sleep(0.2)
        return False

    def shot(self, name):
        path = self.dir / f"shot-{name}.png"
        subprocess.run(["screencapture", "-x", "-t", "png", str(path)], check=False)
        self.events.append({"t": time.time(), "shot": name})

    def report(self, tool, name):
        args = {"footprint": ["footprint", "-p"], "vmmap": ["vmmap", "-summary"]}[tool]
        out = subprocess.run(args + [str(self.pid)], capture_output=True, text=True)
        (self.dir / f"{tool}-{name}.txt").write_text(out.stdout + out.stderr)

    def finish(self):
        try:
            self.send("quit")
            self.proc.wait(10)
        except Exception:
            self.proc.kill()
            self.proc.wait(5)
        self.log.close()
        (self.dir / "events.json").write_text(json.dumps(self.events, indent=1))


def open_window(run):
    if not run.wait_log(r"PROBEAPP \S+ ready", 30):
        raise RuntimeError("the probe app didn't start")
    time.sleep(2.5)
    run.send("pos 40 60")
    time.sleep(1.5)
    run.send("info")
    time.sleep(0.5)


def full_scenario(run):
    open_window(run)
    run.mark("open")
    run.shot("open")
    run.report("footprint", "open")
    run.report("vmmap", "open")
    time.sleep(5)
    run.mark("idle-end")

    run.mark("spin")
    run.send("spin on")
    time.sleep(10)
    run.send("spin off")
    run.mark("spin-end")
    time.sleep(1)

    run.mark("scroll")
    run.send("scroll 60000 6000")
    time.sleep(7)
    run.mark("scroll-end")
    run.shot("scrolled")
    run.report("footprint", "scrolled")

    run.mark("full")
    run.send("full")
    time.sleep(1.5)
    run.mark("full-end")
    run.shot("scrolled-full")

    run.mark("minimize")
    run.send("minimize")
    time.sleep(3)
    run.mark("min3")
    time.sleep(10)
    run.mark("min13")
    run.report("footprint", "min13")
    run.report("vmmap", "min13")

    run.mark("restore")
    run.send("restore")
    time.sleep(3)
    run.mark("restored")
    run.shot("restored")
    run.report("footprint", "restored")

    run.mark("scroll2")
    run.send("scroll 1234 1500")
    time.sleep(2.5)
    run.mark("scroll2-end")
    run.shot("scroll2")
    run.send("full")
    time.sleep(1.5)
    run.shot("scroll2-full")

    run.mark("hide")
    run.send("hide")
    time.sleep(3)
    run.mark("hidden")
    run.report("footprint", "hidden")
    run.send("show")
    time.sleep(2.5)
    run.send("info")
    time.sleep(0.5)
    run.mark("shown")
    run.shot("shown")
    run.mark("end")


def colour_scenario(run):
    open_window(run)
    run.mark("open")
    run.shot("colour")
    run.mark("end")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("app")
    parser.add_argument("out")
    parser.add_argument("--size")
    parser.add_argument("--modes", default=",".join(MODES))
    parser.add_argument("--colour-only", action="store_true")
    args = parser.parse_args()
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    failures = []
    for mode in args.modes.split(","):
        print(f"== {mode}", flush=True)
        subprocess.run(["pkill", "-x", "probe-app"], check=False)
        time.sleep(1)
        run = Run(args.app, out, mode, args.size)
        try:
            (colour_scenario if args.colour_only else full_scenario)(run)
        except Exception as error:  # keep the other modes going
            failures.append(f"{mode}: {error}")
            print(f"!! {mode}: {error}", flush=True)
        finally:
            run.finish()
        time.sleep(2)
    (out / "failures.json").write_text(json.dumps(failures, indent=1))
    print("failures:", failures)


if __name__ == "__main__":
    main()
