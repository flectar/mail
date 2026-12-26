#!/usr/bin/env python3
"""Check that quality.yml's "Required checks" job waits for every other job.

The merge queue requires that one check alone, so a job left out of its needs
could fail without stopping a merge. The job must run unless the run was
cancelled, or a failed job would skip it, and a skipped check counts as
passed. Neither it nor any job it waits for may set continue-on-error, which
turns a failed job into a passed one.

The workflow is read line by line rather than as YAML, so this needs nothing
outside the standard library. It expects the file's own layout: jobs indented
two spaces with plain keys, job settings indented four, and the gate's needs
as a block list. A line it can't read at the job level is an error, so a job
written another way can't slip past.

Usage: check-required-checks.py [WORKFLOW]
"""

import re
import sys
from pathlib import Path

WORKFLOW = Path(__file__).resolve().parent.parent / ".github/workflows/quality.yml"
GATE = "required"
GATE_NAME = "Required checks"
GATE_IF = "    if: ${{ !cancelled() }}"


def check(text: str) -> list[str]:
    lines = text.splitlines()
    try:
        start = lines.index("jobs:") + 1
    except ValueError:
        return ["no top-level jobs: key"]

    errors = []
    jobs: dict[str, list[str]] = {}
    current = None
    for number, line in enumerate(lines[start:], start + 1):
        if match := re.match(r"^  ([A-Za-z0-9_-]+):\s*(#.*)?$", line):
            current = match.group(1)
            jobs[current] = []
        elif line and not line.startswith(" ") and not line.startswith("#"):
            break
        elif re.match(r"^ {0,3}[^ #]", line):
            errors.append(f"line {number}: can't read this job key: {line.strip()}")
        elif current is not None:
            jobs[current].append(line)

    if GATE not in jobs:
        return errors + [f"no {GATE} job"]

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

    missing = sorted(set(jobs) - {GATE} - set(needs))
    unknown = sorted(set(needs) - set(jobs))
    if missing:
        errors.append(f"add {', '.join(missing)} to the {GATE} job's needs")
    if unknown:
        errors.append(f"the {GATE} job needs jobs that don't exist: {', '.join(unknown)}")
    if f"    name: {GATE_NAME}" not in body:
        errors.append(f"the {GATE} job must be named {GATE_NAME!r}, the check the rules require")
    if GATE_IF not in body:
        errors.append(f"the {GATE} job must run with {GATE_IF.strip()}")
    for job, job_body in jobs.items():
        if any(re.match(r"^    continue-on-error\s*:", line) for line in job_body):
            errors.append(
                f"the {job} job must not set continue-on-error, which hides its failure "
                f"from the {GATE} job (a step may set it)"
            )
    return errors


def main() -> int:
    workflow = Path(sys.argv[1]) if len(sys.argv) > 1 else WORKFLOW
    errors = check(workflow.read_text(encoding="utf-8"))
    for error in errors:
        print(f"{workflow}: {error}", file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
