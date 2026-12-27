#!/usr/bin/env python3
"""linker.py ARGUMENTS : links the library as usual, each function under its own name, and keeps the names with their places in $NAMES. The package gets it without them."""
import gzip, os, subprocess, sys
from pathlib import Path
cc = os.environ["LINK_WITH"]; arguments = sys.argv[1:]
if not any(a.endswith("flectar_mail_android.so") for a in arguments): sys.exit(subprocess.run([cc, *arguments]).returncode)
status = subprocess.run([cc, *(a for a in arguments if a != "-Wl,--strip-all")]).returncode
if status: sys.exit(status)
out = arguments[arguments.index("-o") + 1]; tools = Path(cc).parent
names = subprocess.run([tools / "llvm-nm", "--print-size", "--numeric-sort", "--defined-only", out], capture_output=True, check=True).stdout
Path(os.environ["NAMES"]).write_bytes(gzip.compress(names, 6)); subprocess.run([tools / "llvm-strip", "--strip-all", out], check=True)
