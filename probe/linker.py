#!/usr/bin/env python3
"""linker.py ARGUMENTS : links the library three times from the same objects: usual, in order, and in order with equal code once, as the script does.
Each goes to $VARIANTS/<name>.so without its names, and the names with their places to <name>.names.gz. Rust gets the last one."""
import gzip, importlib.util, os, shutil, subprocess, sys, time
from pathlib import Path
spec = importlib.util.spec_from_file_location("link_in_order", os.environ["LINK_IN_ORDER"]); script = importlib.util.module_from_spec(spec); spec.loader.exec_module(script)
arguments = sys.argv[1:]; cc = script.compiler(); tools = Path(cc).parent
if not any(a.endswith("flectar_mail_android.so") for a in arguments): sys.exit(subprocess.run([cc, *arguments]).returncode)
out = Path(arguments[arguments.index("-o") + 1]); keep = Path(os.environ["VARIANTS"]); keep.mkdir(parents=True, exist_ok=True)
arguments = [a for a in arguments if a != "-Wl,--strip-all"]
def finish(name):
    names = subprocess.run([tools / "llvm-nm", "--print-size", "--numeric-sort", "--defined-only", out], capture_output=True, check=True).stdout
    (keep / f"{name}.names.gz").write_bytes(gzip.compress(names, 6))
    subprocess.run([tools / "llvm-readelf", "-SlW", out], stdout=open(keep / f"{name}.sections", "w"), check=True)
    subprocess.run([tools / "llvm-strip", "--strip-all", "-o", keep / f"{name}.so", out], check=True); print(name, (keep / f"{name}.so").stat().st_size, "bytes", file=sys.stderr, flush=True)
t = time.time(); status = subprocess.run([cc, *arguments]).returncode
if status: sys.exit(status)
finish("usual"); print("usual linked in", round(time.time() - t), "s", file=sys.stderr)
run, name_objects = script.subprocess.run, script.list_named
script.list_named = lambda path: None
script.subprocess.run = lambda command, **k: run([c for c in command if c != "-Wl,--icf=safe"], **k)
t = time.time(); status = script.link(arguments)
if status: sys.exit(status)
finish("order"); print("in order linked in", round(time.time() - t), "s", file=sys.stderr)
script.list_named, script.subprocess.run = name_objects, run
t = time.time(); status = script.link(arguments)
if status: sys.exit(status)
finish("once"); print("in order, equal code once, linked in", round(time.time() - t), "s", file=sys.stderr)
