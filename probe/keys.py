"""keys.py NAMES.gz PID LIB : how many of the library's thread-local variables of Rust have a pthread key in the running app. Android has 128 for a whole process.
Needs adb as root. Each is a LazyKey: two words, the key (0 before the first use) and the destructor."""
import gzip, struct, subprocess, sys
names, pid, lib = sys.argv[1:4]
at = {int(p[0], 16): p[3] for p in (l.split() for l in gzip.open(names, "rt")) if len(p) == 4 and p[2] in "dD" and int(p[1], 16) == 16 and ("RUST_STD_INTERNAL_VAL" in p[3] or "key_based7CLEANUP" in p[3])}
maps = subprocess.run(["adb", "shell", "cat", f"/proc/{pid}/maps"], capture_output=True, text=True).stdout.splitlines()
base = min(int(l.split("-")[0], 16) for l in maps if lib in l)
low, high = min(at) >> 12, (max(at) + 16 + 4095) >> 12
d = subprocess.run(["adb", "exec-out", "dd", f"if=/proc/{pid}/mem", "bs=4096", f"skip={(base >> 12) + low}", f"count={high - low}", "status=none"], capture_output=True).stdout
if len(d) != (high - low) << 12: print("?"); sys.exit(f"read {len(d)} bytes of {(high - low) << 12}")
words = {n: struct.unpack_from("<QQ", d, a - (low << 12)) for a, n in at.items()}
# Android's own keys have bit 31 set, and Rust keeps them as a signed number made 64 bits wide. Those of thread_keys.c count from 1.
used = sorted(n for n, w in words.items() if any(x >= 0xFFFFFFFF80000000 or 0 < x < 4096 for x in w))
print(f"{len(used)}/{len(at)}")
if len(sys.argv) > 4: open(sys.argv[4], "w").write("\n".join(f"{words[n]} {n}" for n in used))
