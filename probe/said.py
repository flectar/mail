"""said.py OUT : a short account of the recorded files and the starts, for the log."""
import glob, os, re, statistics as st, struct, sys
out = sys.argv[1]; print(open(f"{out}/marks").read())
for f in sorted(glob.glob(f"{out}/*.calls")):
    d = open(f, "rb").read(); loaded, n, c = struct.unpack_from("<QII", d); t = struct.unpack_from(f"<{c}Q", d, 16)
    print(f"{os.path.basename(f):22}{c:7} of {n} called, the first {(t[0] - loaded) / 1e6 if c else 0:.0f} ms after loading")
if not os.path.exists(f"{out}/starts.log"): sys.exit()
r = {}; now = None
for l in open(f"{out}/starts.log", errors="replace"):
    if l.startswith("== "): _, k, i, total = l.split(); now = {"total": int(total)}; r.setdefault(k, []).append(now); continue
    m = re.match(r"\s*(\d+\.\d+)", l)
    if not m or now is None: continue
    for key, what in (("intent", "START u0"), ("process", "Start proc"), ("ours", "the library is loaded at"), ("shown", "Displayed ")):
        if what in l and key not in now: now[key] = float(re.search(r"loaded at (\d+)", l)[1]) / 1e9 if key == "ours" else float(m[1])
for k, v in r.items():
    v = [x for x in v if {"intent", "process", "ours"} <= x.keys()]; f = lambda y: f"{st.median(y):.0f} ({min(y):.0f} to {max(y):.0f})" if y else "-"
    print(f"{k}: {len(v)} starts, TotalTime {f([x['total'] for x in v])} ms, from the intent to the process {f([(x['process'] - x['intent']) * 1e3 for x in v])}, from there to our loaded library {f([(x['ours'] - x['process']) * 1e3 for x in v])}, from there to the window {f([x['total'] - (x['ours'] - x['intent']) * 1e3 for x in v])}")
