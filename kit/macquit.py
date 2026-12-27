"""macquit.py APP : ends the app while its painter for messages is being built, at several moments, and looks for crash reports."""
import glob, os, subprocess, sys, threading, time
exe = sys.argv[1] + "/Contents/MacOS/flectar-mail"; REPORTS = [os.path.expanduser("~/Library/Logs/DiagnosticReports"), "/Library/Logs/DiagnosticReports"]; now = time.perf_counter
reports = lambda: {f for d in REPORTS for f in glob.glob(d + "/**/*lectar*", recursive=True)}; before = reports(); bad = 0; hit = 0
for i, wait in enumerate([None, 0, 0, .01, .02, .05, .1, .2, .4, 0, .01, .02, .05, .1]):
    lines = []; began = now(); p = subprocess.Popen([exe], env={**os.environ, "FLECTAR_RENDERER": "gpu"}, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    def read(p=p, lines=lines):
        for l in p.stderr: lines.append((now(), l.rstrip()))
    threading.Thread(target=read, daemon=True).start(); has = lambda w: any(w in l for _, l in list(lines))
    while not has('"gpu_ready"' if wait is None else "first picture") and p.poll() is None and now() < began + 60: time.sleep(.001)
    if wait is None: time.sleep(2); print(*(f"{(t - began) * 1000:8.0f} {l}" for t, l in lines), sep="\n")
    else: time.sleep(wait)
    building = has("first picture") and not has('"gpu_ready"'); t = now(); asked = "SIGTERM"
    if i % 2:  # as the app's own Quit does
        asked = "quit"; r = subprocess.run(["osascript", "-e", 'tell application id "com.flectar.mail" to quit'], capture_output=True, text=True, timeout=30)
        if r.returncode: asked = "SIGTERM after " + r.stderr.strip()[:80]; p.terminate()
    else: p.terminate()
    try: code = p.wait(20)
    except subprocess.TimeoutExpired: p.kill(); code = "did not end"
    guard = glob.glob(os.path.expanduser("~/Library/Application Support/flectar-mail/renderer.guard")); hit += building; ok = code == 0 and not guard if asked == "quit" else code in (0, 143, -15); bad |= not ok
    print(f"{asked} after {wait} s: building {building}, code {code}, after {(now() - t) * 1000:.0f} ms, guard left {bool(guard)}", flush=True); time.sleep(1)
time.sleep(20); new = reports() - before; print("ended during a build", hit, "times; crash reports:", sorted(new) or "none")
for f in sorted(new)[:2]: print(open(f, errors="replace").read()[:6000])
sys.exit(bool(bad or new or not hit))
