"""sizes.py APKS REPORTS : the size of each package and bundle, and of the dex files, the resources and the native libraries in them; and that a bundle's dex is the package's."""
import collections, pathlib, struct, sys, zipfile, zlib
def parts(path):
    z = zipfile.ZipFile(path); r = collections.defaultdict(lambda: [0, 0, 0]); dexes = {}
    for i in z.infolist():
        n = i.filename
        k = "dex" if n.endswith(".dex") else "libraries" if n.endswith(".so") else "resources" if n.startswith(("res/", "base/res/")) or n.endswith((".arsc", "resources.pb")) else "rest"
        r[k][0] += i.compress_size; r[k][1] += i.file_size; r[k][2] += 1
        if k == "dex":
            d = z.read(i); dexes[n.split("/")[-1]] = d
    return path.stat().st_size, r, dexes
for apk in sorted(pathlib.Path(sys.argv[1]).glob("*.apk")):
    size, r, dexes = parts(apk); classes = sum(struct.unpack_from("<I", d, 96)[0] for d in dexes.values())
    print(f"{apk.stem:10} package {size:>11} bytes |", ", ".join(f"{k} {v[0]} packed {v[1]} unpacked in {v[2]}" for k, v in sorted(r.items())), f"| {classes} classes in {len(dexes)} dex, deflated {sum(len(zlib.compress(d, 9)) for d in dexes.values())}")
    aab = pathlib.Path(sys.argv[2]) / f"{apk.stem}.aab"
    if aab.exists():
        s2, r2, d2 = parts(aab); print(f"{'':10} bundle  {s2:>11} bytes | dex {r2['dex'][0]} packed; the same dex as the package's: {d2 == dexes}")
