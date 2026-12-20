#!/usr/bin/env python3
"""Check that quality.yml's "Required checks" job waits for every other job.

The merge queue requires that one check alone, so a job left out of its needs
could fail without stopping a merge. The job must run unless the run was cancelled, or a
failed job would skip it, and a skipped check counts as passed.

The workflow is read line by line rather than as YAML, so this needs nothing
outside the standard library. It expects the file's own layout: jobs indented
two spaces, and the gate's needs as a block list.
"""

import re
import sys
from pathlib import Path

WORKFLOW = Path(__file__).resolve().parent.parent / ".github/workflows/quality.yml"
GATE = "required"


def main() -> int:
    lines = WORKFLOW.read_text(encoding="utf-8").splitlines()
    try:
        start = lines.index("jobs:") + 1
    except ValueError:
        print(f"{WORKFLOW}: no top-level jobs: key", file=sys.stderr)
        return 1

    jobs: dict[str, list[str]] = {}
    current = None
    for line in lines[start:]:
        if match := re.match(r"^  ([A-Za-z0-9_-]+):\s*(#.*)?$", line):
            current = match.group(1)
            jobs[current] = []
        elif line and not line.startswith(" ") and not line.startswith("#"):
            break
        elif current is not None:
            jobs[current].append(line)

    if GATE not in jobs:
        print(f"{WORKFLOW}: no {GATE} job", file=sys.stderr)
        return 1

    body = jobs[GATE]
    needs: list[str] = []
    in_needs = False
    for line in body:
        if line == "    needs:":
            in_needs = True
        elif in_needs and (match := re.match(r"^      - ([A-Za-z0-9_-]+)\s*$", line)):
            needs.append(match.group(1))
        elif in_needs:
            in_needs = False

    errors = []
    missing = sorted(set(jobs) - {GATE} - set(needs))
    unknown = sorted(set(needs) - set(jobs))
    if missing:
        errors.append(f"add {', '.join(missing)} to the {GATE} job's needs")
    if unknown:
        errors.append(f"the {GATE} job needs jobs that don't exist: {', '.join(unknown)}")
    if "    if: ${{ !cancelled() }}" not in body:
        errors.append(f"the {GATE} job must run with if: ${{ !cancelled() }}")
    for error in errors:
        print(f"{WORKFLOW}: {error}", file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
