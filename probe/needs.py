"""needs.py APP TEST... : what the Java of a test package asks of the app's package and doesn't find there. Android's build leaves a library out of the
test package if the app has it, also when R8 took parts of it out of the app. Each argument is an APK or a list of DEX files."""
import struct, sys, zipfile
def dexes(p):
    if p.endswith(".dex"): return [open(p, "rb").read()]
    z = zipfile.ZipFile(p); return [z.read(n) for n in z.namelist() if n.endswith(".dex") and "/" not in n]
def parse(d):
    (sn, so), (tn, to), (pn, po), (fn, fo), (mn, mo), (cn, co) = (struct.unpack_from("<II", d, a) for a in (56, 64, 72, 80, 88, 96))
    def num(a):
        v = s = 0
        while True:
            b = d[a]; a += 1; v |= (b & 127) << s; s += 7
            if b < 128: return v, a
    def text(i):
        a = num(struct.unpack_from("<I", d, so + 4 * i)[0])[1]; return d[a:d.index(0, a)].decode("utf-8", "replace")
    S = [text(i) for i in range(sn)]; T = [S[struct.unpack_from("<I", d, to + 4 * i)[0]] for i in range(tn)]
    def types(o): return tuple(T[x] for x in struct.unpack_from(f"<{struct.unpack_from('<I', d, o)[0]}H", d, o + 4)) if o else ()
    P = []
    for i in range(pn): _, r, a = struct.unpack_from("<III", d, po + 12 * i); P.append((T[r], types(a)))
    F = [(T[c], S[n], T[t]) for c, t, n in (struct.unpack_from("<HHI", d, fo + 8 * i) for i in range(fn))]
    M = [(T[c], S[n], P[p]) for c, p, n in (struct.unpack_from("<HHI", d, mo + 8 * i) for i in range(mn))]
    C = {}
    for i in range(cn):
        c, _, sup, itf, _, _, data, _ = struct.unpack_from("<8I", d, co + 32 * i); has = set(); a = data
        if data:
            counts = []
            for _ in range(4): v, a = num(a); counts.append(v)
            for k, n in enumerate(counts):
                x = 0
                for _ in range(n):
                    v, a = num(a); x += v; _, a = num(a)
                    if k > 1: _, a = num(a)
                    has.add((F if k < 2 else M)[x][1:])
        C[T[c]] = ([T[sup]] if sup != 0xFFFFFFFF else []) + list(types(itf)), has
    return T, F + M, C
def main():
    global app, test
    app, test, refs = {}, {}, set()
    for d in dexes(sys.argv[1]): app.update(parse(d)[2])
    for p in sys.argv[2:]:
        for d in dexes(p): t, r, c = parse(d); test.update(c); refs.update(r); refs.update((x, None) for x in t if x[0] == "L")
    def find(c, member, seen):  # True: there, None: may be Android's own, False: not there
        if c in seen: return False
        seen.add(c)
        if c not in app and c not in test: return False if c == "Ljava/lang/Object;" else None
        up, has = {**app, **test}[c]
        if member in has: return True
        r = [find(u, member, seen) for u in up]; return True if True in r else None if None in r else False
    android = ("Ljava/", "Landroid/", "Ljavax/", "Ldalvik/", "Lsun/", "Llibcore/", "Lorg/xml", "Lorg/w3c", "Lorg/json", "Lorg/xmlpull")
    gone = set()
    for r in refs:
        c = r[0]
        if c in test or c.startswith(android) and c not in app or c[0] == "[": continue
        if c not in app: gone.add((c, "the whole class"))
        elif r[1] is not None and find(c, r[1:], set()) is False: gone.add((c, f"{r[1]} {r[2]}"))
    for c, m in sorted(gone, key=str): print("not in the app:", c, m)
    print(len(refs), "references,", len(gone), "not found"); sys.exit(bool(gone))
if __name__ == "__main__": main()
