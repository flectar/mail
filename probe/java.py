"""java.py SMAPS APK LABEL : one start's own memory, PSS and what holds the Java code. java.py table OUT : the medians."""
import collections, json, pathlib, re, statistics as st, sys, zipfile
def read(path):
    now = None; r = []
    for l in open(path, errors="replace"):
        m = re.match(r"^([0-9a-f]+)-([0-9a-f]+) (\S+) (\S+) \S+ \d+\s*(.*)$", l)
        if m: now = collections.Counter(); r.append((m[5].strip(), m[3], now))
        elif now is not None:
            p = l.split()
            if len(p) >= 2 and p[1].isdigit(): now[p[0][:-1]] = int(p[1])
    return r
if sys.argv[1] == "table":
    out = pathlib.Path(sys.argv[2]); d = collections.defaultdict(list); t = collections.defaultdict(list)
    for p in out.glob("*-java.json"):
        v, s, _ = p.name.split("-")[:3]; d[v, s].append(json.loads(p.read_text()))
    for l in open(out / "starts"):
        v, s, x = l.split()
        if x != "none": t[v, s].append(int(x))
    for s in ("usual", "compiled"):
        for v in "abc":
            r = d[v, s]
            if not r: continue
            f = lambda k: f"{st.median(x[k] for x in r):6.2f} ({min(x[k] for x in r):.2f} to {max(x[k] for x in r):.2f})"
            print(f"{s:8} {v}: own {f('own')} MB, PSS {f('pss')}, Java code: mapped {f('java size')}, own {f('java own')}, PSS {f('java pss')}, Java heap own {f('heap own')}; start {st.median(t[v, s])} ms ({min(t[v, s])} to {max(t[v, s])}, {len(t[v, s])} times)")
    sys.exit()
areas = read(sys.argv[1]); MB = 1.024 / 1000
# A dex unpacked into memory has an area of its own size, with or without a name.
dex = {(i.file_size + 4095) // 4096 * 4 for i in zipfile.ZipFile(sys.argv[2]).infolist() if i.filename.endswith(".dex")}
own = lambda a: a["Private_Dirty"] + a["SwapPss"]
java = [(n, m, a) for n, m, a in areas if re.search(r"\.(vdex|odex|art)\b|classes\d*\.dex|base\.apk", n) and ("/data/app" in n or "classes" in n or "base.apk" in n) or (a["Size"] in dex and (not n or n.startswith("[anon")))]
heap = [a for n, _, a in areas if "dalvik-main space" in n or "dalvik-large object" in n or "dalvik-zygote" in n or "dalvik-non moving" in n]
r = {"own": sum(own(a) for *_, a in areas) * MB, "pss": sum(a["Pss"] for *_, a in areas) * MB, "java size": sum(a["Size"] for *_, a in java) * MB, "java own": sum(own(a) for *_, a in java) * MB, "java pss": sum(a["Pss"] for *_, a in java) * MB, "heap own": sum(own(a) for a in heap) * MB}
pathlib.Path(sys.argv[1].replace("-smaps.txt", "-java.json")).write_text(json.dumps(r))
print(sys.argv[3], ", ".join(f"{k} {v:.2f}" for k, v in r.items()))
for n, m, a in java: print(f"     {m} {a['Size'] * MB:6.2f} MB, in memory {a['Rss'] * MB:6.2f}, own {own(a) * MB:6.2f}, PSS {a['Pss'] * MB:6.2f}  {n or '[no name]'}")
