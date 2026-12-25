#!/usr/bin/env python3
"""Wait until nothing can take a Mac from a release's Mac builds and iPhone app.

GitHub gives us five Macs at once and promises no order for the jobs that wait
for one. native-platforms.yml starts these five first, and what needs a Mac
besides them only once this script ends.

It asks GitHub for the jobs of this run and ends when one of these is true:

- each of the five runs or is over;
- two of the five are over. At most three still need a Mac then, and with the
  two jobs that wait for this script, the iPhone app's Apple-style look and the
  lints, that makes five. So there is one for each of them, as long as no other
  run holds any.

Over means however it ended. A job GitHub dropped, or one a rerun kept from
before, is over as well. The script also ends, with a warning, when it can no
longer help:

- a job isn't in the run's list after five minutes. GitHub lists them all
  within seconds, so its name has changed;
- GitHub gave no usable answer ten times in a row;
- three hours have passed. That is the last resort, since two of the five are
  usually over by then.

This never fails the job, because only the order of the jobs depends on it.

Reads GITHUB_REPOSITORY, GITHUB_RUN_ID and GITHUB_RUN_ATTEMPT, and asks through
gh, which needs GH_TOKEN with actions: read.
"""

import json
import os
import subprocess
import sys
import time

# As GitHub shows them, a matrix filled in.
FIRST = (
    "macOS build (Apple silicon, app)",
    "macOS build (Apple silicon, Apple-style look)",
    "macOS build (Intel, app)",
    "macOS build (Intel, Apple-style look)",
    "iOS app build (arm64)",
)
# A waiting job has a start time too, so only its status tells.
STARTED = ("in_progress", "completed")
# So many of the five over leave a Mac for each of the two jobs that wait.
ENOUGH_OVER = 2
# Seconds. The token may ask 1,000 times an hour for the whole repository.
INTERVAL = 60
UNLISTED = 5 * 60
LIMIT = 3 * 60 * 60
FAILURES = 10


def gh(path: str) -> dict:
    result = subprocess.run(["gh", "api", path], capture_output=True, text=True, timeout=60, check=True)
    return json.loads(result.stdout)


def wait(path: str, ask=gh, clock=time.monotonic, sleep=time.sleep) -> str:
    """Return "" once the five can't lose a Mac any more, or why it gave up."""
    start = clock()
    failures = 0
    said = None
    while True:
        try:
            status = {job["name"]: job["status"] for job in ask(path)["jobs"]}
            failures = 0
        except (subprocess.SubprocessError, OSError, ValueError, LookupError, TypeError) as error:
            failures += 1
            print(f"No usable answer: {getattr(error, 'stderr', None) or repr(error)}", flush=True)
            if failures == FAILURES:
                return f"GitHub gave no usable answer {FAILURES} times in a row"
        else:
            waiting = [name for name in FIRST if name in status and status[name] not in STARTED]
            unlisted = [name for name in FIRST if name not in status]
            over = [name for name in FIRST if status.get(name) == "completed"]
            if (not waiting and not unlisted) or len(over) >= ENOUGH_OVER:
                return ""
            if not waiting and clock() - start >= UNLISTED:
                return f"this run has no job named {', '.join(unlisted)}"
            now = f"Without a Mac: {', '.join(waiting) or 'none'}. Not listed: {', '.join(unlisted) or 'none'}."
            if now != said:
                print(now, flush=True)
                said = now
        if clock() - start >= LIMIT:
            return f"{LIMIT // 3600} hours have passed"
        sleep(INTERVAL)


def main() -> int:
    repository, run, attempt = (
        os.environ[name] for name in ("GITHUB_REPOSITORY", "GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT")
    )
    # An attempt also lists the jobs it kept from the one before.
    why = wait(f"repos/{repository}/actions/runs/{run}/attempts/{attempt}/jobs?per_page=100")
    if why:
        print(f"::warning::Stopped waiting for the first Macs: {why}. The other Mac jobs start now.")
    else:
        print("The other Mac jobs can't take a Mac from the four Mac builds and the iPhone app any more.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
