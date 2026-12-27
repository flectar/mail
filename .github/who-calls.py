"""who-calls.py LIBRARY LLVM_BIN : which functions of the finished library call the system's pthread key functions."""
import collections, re, subprocess, sys
library, bin = sys.argv[1:]; names = ["pthread_key_create", "pthread_key_delete", "pthread_getspecific", "pthread_setspecific"]
def tool(name, *arguments): return subprocess.run([f"{bin}/{name}", *arguments, library], check=True, capture_output=True, text=True).stdout
wanted = "|".join(names)
print("taken from other libraries:"); print("\n".join("  " + l.strip() for l in tool("llvm-nm", "-D", "--undefined-only").splitlines() if re.search(rf"\b({wanted})\b", l)))
places = [l.split() for l in tool("llvm-objdump", "-R").splitlines() if re.search(rf"\b({wanted})\b", l)]
print("places the system fills in:"); print("\n".join("  " + " ".join(p) for p in places))
own = {l.split()[-1] for l in tool("llvm-nm", "--defined-only").splitlines() if l.split()[-1] in ("thread_ends", "make_tables") or l.split()[-1].startswith("__wrap_pthread")}; print("our C file's functions:", sorted(own))
calls = collections.Counter(); at = "?"; calls_seen = 0
run = subprocess.Popen([f"{bin}/llvm-objdump", "-d", "--no-show-raw-insn", library], stdout=subprocess.PIPE, text=True)
for line in run.stdout:
    if m := re.match(r"[0-9a-f]+ <(.*)>:$", line): at = m[1]
    elif re.search(r"\sbl?\s", line):
        calls_seen += 1
        if m := re.search(rf"<({wanted})@plt>", line): calls[m[1], at] += 1
assert run.wait() == 0
print(f"calls ({calls_seen} branches read):")
for (what, who), n in sorted(calls.items()): print(f"  {what} from {who}, {n}")
bad = [f"{who} calls {what}" for what, who in calls if who not in own]
if len(own) < 5: bad.append("our C file's functions aren't all there")
if sum(n for (what, _), n in calls.items() if what == "pthread_key_create") != 1: bad.append("pthread_key_create isn't called exactly once")
if any("JUMP_SLOT" not in p[1] for p in places): bad.append("an address is taken besides the calls")
print("\n".join("::error::" + b for b in bad) or "only our C file calls them"); sys.exit(bool(bad))
