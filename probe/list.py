"""list.py NAMES.gz RECORD-DIR LINK-IN-ORDER.py : the phone's list of functions, from the recordings of record.sh. First those of a
start with mail in the order of their first calls, between the two functions that mark a launch, then the day's, the empty profile's and
those that only another start called."""
import glob, gzip, importlib.util, os, re, struct, subprocess, sys, tempfile
names, record, script = sys.argv[1:4]
spec = importlib.util.spec_from_file_location("link", script); link = importlib.util.module_from_spec(spec); spec.loader.exec_module(link)
at = {}
for l in gzip.open(names, "rt"):
    p = l.split()
    if len(p) == 4 and p[2] in "tT" and int(p[1], 16): at.setdefault(int(p[0], 16), []).append(p[3])
with tempfile.NamedTemporaryFile() as t:
    subprocess.run([sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), "table.py"), names, t.name], check=True, stdout=subprocess.DEVNULL)
    d = open(t.name, "rb").read(); starts = struct.unpack(f"<{len(d) // 4}I", d)
def called(path):
    d = open(path, "rb").read(); _, n, c = struct.unpack_from("<QII", d); assert n == len(starts), (path, n, len(starts), "not the recording of this library")
    return [link.stable_name(name) for i in struct.unpack_from(f"<{c}I", d, 16 + 8 * n) for name in at[starts[i]] if re.fullmatch(r"[A-Za-z_][\w.$]*", name)]
launch = called(f"{record}/start-first.calls"); rest = ["day", "writing", "empty", *sorted(os.path.basename(f)[:-6] for f in glob.glob(f"{record}/start-[0-9].calls"))]
later = [name for r in rest for name in called(f"{record}/{r}.calls")]
assert any(n.startswith("_R") for n in launch) and any(n.startswith("_R") for n in later)
print("\n".join(dict.fromkeys([link.START, *launch, link.END, *later])))
