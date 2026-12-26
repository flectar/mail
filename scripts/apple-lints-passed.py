#!/usr/bin/env python3
"""Say whether the Apple lints have passed on main for exactly this commit.

A release tag names a commit that main has already linted, or should have.
native-platforms.yml asks here before it takes one of the few Macs GitHub
gives us at once for the same lints again. The answer goes to GITHUB_OUTPUT as
passed=true or passed=false.

Only a run that tested this very commit counts:

- of quality.yml or apple-lints.yml in this repository, which is how GitHub
  Actions itself names the run. A check's name alone can come from any
  workflow;
- started by a push to the default branch or by hand on it. A pull request's
  run names the head of its branch but tests that merged with main;
- whose newest attempt ran the lint job to success. An earlier attempt no
  longer counts, and neither does the run's own result: another job may have
  failed, or the rest may have been cancelled.

When one such run's lints failed, another's success doesn't settle it. That,
no answer, an answer cut short and anything unexpected all say false, and the
lints run again. This never fails the job.

Reads GITHUB_REPOSITORY, GITHUB_SHA and DEFAULT_BRANCH, and asks through gh,
which needs GH_TOKEN with actions: read.
"""

import json
import os
import re
import subprocess
import sys
import time

WORKFLOWS = (".github/workflows/quality.yml", ".github/workflows/apple-lints.yml")
EVENTS = ("push", "workflow_dispatch")
JOB = "Lint macOS and iOS"
# quality.yml calls apple-lints.yml, and GitHub puts the calling job's name first.
JOB_NAMES = (JOB, f"Apple lints / {JOB}")
# These say nothing about the commit: the job never got to its end.
NO_VERDICT = ("cancelled", "skipped")
PAGE = 100


def gh(path: str) -> dict:
    """Ask GitHub's API, again after a short wait when that fails."""
    for wait in (5, 15, None):
        try:
            result = subprocess.run(
                ["gh", "api", path], capture_output=True, text=True, timeout=60, check=True
            )
            return json.loads(result.stdout)
        except (subprocess.SubprocessError, ValueError) as error:
            print(f"{path}: {getattr(error, 'stderr', None) or error}", file=sys.stderr)
            if wait is None:
                raise
            time.sleep(wait)
    raise AssertionError("unreachable")


def listed(answer: dict, key: str) -> list:
    """The items of a list, which must be all of them."""
    items = answer[key]
    if answer["total_count"] != len(items):
        raise ValueError(f"GitHub listed {len(items)} of {answer['total_count']} {key}")
    return items


def passed(repository: str, sha: str, branch: str, ask=gh) -> bool:
    if not re.fullmatch(r"[0-9a-f]{40}", sha) or not repository or not branch:
        raise ValueError(f"no commit, repository or branch to ask about: {sha!r}, {repository!r}, {branch!r}")
    runs = [
        run
        for run in listed(ask(f"repos/{repository}/actions/runs?head_sha={sha}&per_page={PAGE}"), "workflow_runs")
        if run["path"] in WORKFLOWS
        and run["event"] in EVENTS
        and run["head_branch"] == branch
        and run["head_sha"] == sha
        and run["head_repository"]["full_name"] == repository
    ]
    verdicts = []
    for run in runs:
        # "latest" is the newest attempt, with the jobs it kept from before.
        jobs = listed(ask(f"repos/{repository}/actions/runs/{run['id']}/jobs?filter=latest&per_page={PAGE}"), "jobs")
        for job in jobs:
            if job["name"] not in JOB_NAMES or job["head_sha"] != sha:
                continue
            verdict = job["conclusion"] if job["status"] == "completed" else job["status"]
            print(f"{run['path']} run {run['id']}, attempt {run['run_attempt']}, by {run['event']}: {verdict}")
            if job["status"] == "completed" and verdict not in NO_VERDICT:
                verdicts.append(verdict)
    return bool(verdicts) and all(verdict == "success" for verdict in verdicts)


def main() -> int:
    sha = os.environ.get("GITHUB_SHA", "")
    answer = False
    try:
        answer = passed(os.environ.get("GITHUB_REPOSITORY", ""), sha, os.environ.get("DEFAULT_BRANCH", ""))
    except Exception as error:  # Whatever went wrong, linting again is right.
        print(f"::warning::Couldn't tell whether the Apple lints passed: {type(error).__name__}: {error}")
    if answer:
        print(f"::notice::The Apple lints passed on {sha} on main, so this run doesn't repeat them.")
    else:
        print(f"::notice::No Apple lints that passed on {sha} on main, so this run lints.")
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        output.write(f"passed={'true' if answer else 'false'}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
