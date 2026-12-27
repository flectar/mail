"""pages.py SMAPS PAGEMAP-DIR : what of the app's library is in memory, by smaps, for a line in the log."""
import re, sys
k = None; r = {}
for l in open(sys.argv[1], errors="replace"):
    m = re.match(r"^[0-9a-f]+-[0-9a-f]+ (\S+) \S+ \S+ \d+\s*(.*)$", l)
    if m: k = m[1] if m[2].endswith("libflectar_mail_android.so") else None
    elif k and l.split()[0] in ("Size:", "Rss:", "Private_Dirty:"): v = r.setdefault(k, {}); v[l.split()[0]] = v.get(l.split()[0], 0) + int(l.split()[1])
print("   library:", ", ".join(f"{k} {v['Rss:'] * 1.024 / 1000:.1f} of {v['Size:'] * 1.024 / 1000:.1f} MB in memory, {v['Private_Dirty:'] * 1.024 / 1000:.1f} own" for k, v in r.items()))
