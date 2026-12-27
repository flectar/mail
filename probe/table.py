"""table.py NAMES.gz TABLE : where the functions of the library start, as sorted numbers of 4 bytes."""
import gzip, re, struct, sys
ASM = re.compile(r"ring_core|aws_lc|^_+(aesni|bn_|ecp_|sha|x86_64|vpaes|KeySchedule|poly|chacha|mul|sqr|add|sub|gcm|gf)|^[Kk]_?\d")
found, left, inside = {}, 0, 0
for l in gzip.open(sys.argv[1], "rt"):
    p = l.split()
    if len(p) != 4 or p[2] not in "tT" or not int(p[1], 16): continue
    if ASM.search(p[3]): left += 1; continue  # hand-written code may keep tables among its instructions
    a = int(p[0], 16); found[a] = max(found.get(a, 0), int(p[1], 16))
out, end = [], 0
for a in sorted(found):
    if a < end: inside += 1; continue
    out.append(a); end = a + found[a]
open(sys.argv[2], "wb").write(struct.pack(f"<{len(out)}I", *out))
print(f"{len(out)} functions, {left} names of hand-written code left out, {inside} inside another one left out")
