"""smaps.py FILE : a process's own memory (private dirty and swapped) by mapping, and how many large blocks of which size its allocator holds."""
import collections, re, sys
by = collections.defaultdict(lambda: [0, 0, 0]); big = collections.Counter(); name = size = None
def end():
    if name is None: return
    v = by[name]; v[0] += now["Private_Dirty"] + now["SwapPss"]; v[1] += now["Pss"]; v[2] += 1
    if "scudo:secondary" in name and now["Private_Dirty"] >= 200: big[now["Size"]] += 1
now = collections.Counter()
for l in open(sys.argv[1], errors="replace"):
    m = re.match(r"^[0-9a-f]+-[0-9a-f]+ \S+ \S+ \S+ \d+\s*(.*)$", l)
    if m: end(); name = m[1].strip() or "[no name]"; name = re.sub(r"[0-9a-f]{8,}|\d{3,}", "N", name.split("/")[-1] if name.startswith("/data/app") else name)[:70]; now = collections.Counter()
    else:
        p = l.split()
        if len(p) >= 2 and p[1].isdigit(): now[p[0][:-1]] = int(p[1])
end(); own = sum(v[0] for v in by.values()); print(f"own {own / 1000 * 1.024:.1f} MB, PSS {sum(v[1] for v in by.values()) / 1000 * 1.024:.1f} MB")
for n, v in sorted(by.items(), key=lambda x: -x[1][0])[:22]: print(f"  {v[0] * 1.024 / 1000:7.2f} MB own {v[1] * 1.024 / 1000:7.2f} PSS {v[2]:4} areas  {n}")
print("  large blocks (KB: how many):", dict(sorted(big.items(), reverse=True)[:30]))
