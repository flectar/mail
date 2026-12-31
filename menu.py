"""menu.py APP OUT : the variants of main.swift in turns, eight starts each with the files in memory; then one of each held open for vmmap and heap."""
import collections, json, statistics as st, subprocess, sys, time
from pathlib import Path
exe, out = sys.argv[1], Path(sys.argv[2]); out.mkdir(exist_ok=True); rows = collections.defaultdict(list); V = (1, 2, 3, 4, 5, 6, 7, 8, 9)
NAME = {1: "usual Edit menu", 2: "another title and actions", 3: "without Writing Tools items", 4: "one turn after the picture", 5: "no Edit menu", 6: "Edit menu empty until opened", 7: "no Edit menu, text view", 8: "no Edit menu, text view, one key", 9: "Edit menu, text view, one key"}
def one(v):
    try: r = subprocess.run([exe, str(v), f"{time.time() * 1000:.3f}"], capture_output=True, text=True, timeout=40)
    except subprocess.TimeoutExpired: print("took too long", v, flush=True); return None
    try: return json.loads(r.stdout.strip().splitlines()[-1])
    except Exception: print("no result", v, r.returncode, r.stdout[-200:], r.stderr[-300:], flush=True)
for v in V: one(v)
for i in range(8):
    for k in range(len(V)):
        v = V[(i + k) % len(V)]; r = one(v)
        if r: rows[v].append(r)
json.dump({v: r for v, r in rows.items()}, open(out / "menu.json", "w"))
f = lambda x: f"{st.median(x):.1f} ({min(x):.1f} to {max(x):.1f})"
base = set(rows[5][0]["libraries_rest"]) if rows[5] else set()
for v in V:
    r = rows[v]
    if not r: continue
    print(f"{v} {NAME[v]} n{len(r)}: finishLaunching {f([a['launched'] - a['before'] for a in r])} ms | picture {f([a['picture'] for a in r])} | processor {f([a['cpu_end'] for a in r])} | MB at rest {f([a['mb_rest'] for a in r])}, 3 s later {f([a['mb_end'] for a in r])} | libraries {len(r[0]['libraries_rest'])}, {len(r[0]['libraries_end'])} | Writing Tools {r[0]['tools_at_launch']}, {r[0]['tools_at_end']} | typed {[a['typed'] for a in r].count('a')} key window {sum(a['key_window'] for a in r)}")
    print("     items:", r[0]["items_at_launch"], "||", r[0]["items_at_end"])
    print("     more than without an Edit menu, at rest:", sorted(set(r[0]["libraries_rest"]) - base)[:60])
    print("     more after the last three seconds:", sorted(set(r[0]["libraries_end"]) - set(r[0]["libraries_rest"]))[:80])
for v in (1, 5, 7, 8, 9):
    p = subprocess.Popen([exe, str(v), f"{time.time() * 1000:.3f}", "hold"], stdout=subprocess.DEVNULL); time.sleep(11)
    for tool in (["vmmap", "-summary"], ["heap", "-s"], ["footprint"]):
        r = subprocess.run(["sudo", "-n", *tool, str(p.pid)], capture_output=True, text=True, timeout=120); (out / f"{v}-{tool[0]}.txt").write_text(r.stdout + r.stderr)
    p.kill(); p.wait()
