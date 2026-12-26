#!/usr/bin/env python3
"""Print the memory of running Linux processes the way docs/performance.md reports it.

    scripts/memory-snapshot.py PID [PID ...]
    scripts/memory-snapshot.py --exe-dir /opt/thunderbird   # every process of an app
    scripts/memory-snapshot.py --idle 60 PID                # what it does meanwhile

private: anonymous resident memory (RssAnon), the kind of figure Windows Task
         Manager shows; it excludes code and libraries mapped from files.
pss:     proportional set size; shared pages are split between their users,
         so it adds up correctly across processes.
rss:     resident set size, as in top/htop; summed over several processes it
         counts shared pages more than once.

With --idle SECONDS it then waits and prints, per second and over all their
threads, the processor time the processes used and how often they woke up.
"""

from __future__ import annotations

import argparse
import os
import sys
import time
from pathlib import Path


def read(pid: str) -> dict[str, int]:
    values: dict[str, int] = {}
    for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines()[1:]:
        key, _, rest = line.partition(":")
        values[key.strip()] = int(rest.split()[0])
    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        key, _, rest = line.partition(":")
        if key in ("RssAnon", "Threads"):
            values[key] = int(rest.split()[0])
    return values


def processes_under(directory: Path) -> list[str]:
    root = str(directory.resolve()) + os.sep
    found = []
    for entry in Path("/proc").iterdir():
        if entry.name.isdigit():
            try:
                executable = os.path.realpath(os.readlink(entry / "exe"))
            except OSError:
                continue
            if executable.startswith(root):
                found.append(entry.name)
    return sorted(found, key=int)


def activity(pids: list[str]) -> dict[Path, tuple[int, int]]:
    """Each thread's processor time so far, in nanoseconds, and its wakeups:
    how often it gave the processor back to wait for something."""
    threads = {}
    for pid in pids:
        for thread in Path(f"/proc/{pid}/task").iterdir():
            try:
                busy = int((thread / "schedstat").read_text().split()[0])
                status = (thread / "status").read_text()
            except OSError:
                continue
            wakeups = status.partition("\nvoluntary_ctxt_switches:")[2].split()[0]
            threads[thread] = (busy, int(wakeups))
    return threads


def print_activity(pids: list[str], seconds: float) -> None:
    before, start = activity(pids), time.monotonic()
    time.sleep(seconds)
    after, passed = activity(pids), time.monotonic() - start
    # A thread that started meanwhile counts in full, one that ended not at all.
    busy, wakeups = (
        sum(now[i] - before.get(thread, (0, 0))[i] for thread, now in after.items()) / passed for i in (0, 1)
    )
    print(f"   idle {busy / 1e6:.2f} ms of processor time and {wakeups:.1f} wakeups per second")


def mb(kib: int) -> str:
    return f"{kib * 1024 / 1_000_000:7.1f}"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("pids", nargs="*")
    parser.add_argument("--exe-dir", type=Path, help="measure every process whose executable is in this directory")
    parser.add_argument("--idle", type=float, metavar="SECONDS", help="also measure what the processes do meanwhile")
    args = parser.parse_args()
    if not sys.platform.startswith("linux"):
        parser.error("reads /proc, so it runs on Linux only")
    pids = list(args.pids) + (processes_under(args.exe_dir) if args.exe_dir else [])
    if not pids:
        parser.error("no processes to measure")
    totals = {"private": 0, "pss": 0, "rss": 0}
    print("    pid  private      pss      rss  threads  (MB)")
    for pid in pids:
        values = read(pid)
        row = {"private": values["RssAnon"], "pss": values["Pss"], "rss": values["Rss"]}
        for key, value in row.items():
            totals[key] += value
        print(f"{pid:>7} {mb(row['private'])}  {mb(row['pss'])}  {mb(row['rss'])}  {values['Threads']:7}")
    if len(pids) > 1:
        print(f"  total {mb(totals['private'])}  {mb(totals['pss'])}  {mb(totals['rss'])}   (rss total overcounts shared pages)")
    if args.idle:
        print_activity(pids, args.idle)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
