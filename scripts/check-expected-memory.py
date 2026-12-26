#!/usr/bin/env python3
"""Warn when the app needs more memory than packaging/linux/expected-memory.toml
expects, going by a report of scripts/benchmark-startup.py.

    scripts/check-expected-memory.py --arch x64 target/startup-benchmark/startup-benchmark.json

The figures also go into the summary of a GitHub Actions run. This only tells
and never fails a job, not even when it can't read the report. Times are left
out, as they depend on the machine a run gets.
"""

import argparse
import json
import os
import tomllib
from pathlib import Path

EXPECTED_NAME = "packaging/linux/expected-memory.toml"
EXPECTED = Path(__file__).resolve().parent.parent / EXPECTED_NAME
LIST_NAME = "packaging/linux/used-functions.txt"


def measured(report):
    """The app's own memory and its program pages in MB, each the middle of the
    rounds. Swapped memory counts, or the app would seem to need less."""
    idle = report["summary"]["median_idle"]
    own = idle["pss_anon_kib"] + idle["swap_pss_kib"]
    return own * 1024 / 1e6, idle["pss_file_kib"] * 1024 / 1e6


def compare(own, pages, expected):
    """What to say about figures above the expected ones."""
    warnings = []
    memory, program = expected["own_memory"], expected["program_pages"]
    if own > memory["at_most"]:
        warnings.append(
            f"The memory the app allocates itself grew from the usual {memory['usual']:.1f} MB to {own:.2f} MB. "
            f"At most {memory['at_most']:.1f} MB is expected. It usually helps to find what this change, one merged "
            f"before it or a new Rust version keeps in memory after the start, and to avoid it. If it is worth the "
            f"memory, raise the figures in `{EXPECTED_NAME}` in the same pull request and say why."
        )
    if pages > program["at_most"]:
        warnings.append(
            f"The program pages in memory grew from {program['usual']:.1f} MB, when the list of used functions was "
            f"new, to {pages:.1f} MB. At most {program['at_most']:.1f} MB is expected. A new list usually helps, and "
            f"`scripts/link-in-order.py` says how to renew `{LIST_NAME}`. If they stay this high with a new list, "
            f"look for code or a library that now runs at every start."
        )
    return warnings


def table(arch, rust, own, pages, expected):
    memory, program = expected["own_memory"], expected["program_pages"]
    return "\n".join(
        [
            f"### Memory after the start ({arch})",
            "",
            f"Built with {rust}.",
            "",
            "| | Usual | Now | Change | Expected at most |",
            "| --- | ---: | ---: | ---: | ---: |",
            f"| Allocated by the app | {memory['usual']:.1f} MB | {own:.2f} MB "
            f"| {own - memory['usual']:+.2f} MB | {memory['at_most']:.1f} MB |",
            f"| Program pages | {program['usual']:.1f} MB | {pages:.1f} MB "
            f"| {pages - program['usual']:+.1f} MB | {program['at_most']:.1f} MB |",
        ]
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("report", type=Path)
    parser.add_argument("--arch", required=True, choices=("x64", "arm64"))
    parser.add_argument("--expected", type=Path, default=EXPECTED)
    args = parser.parse_args()
    try:
        expected = tomllib.loads(args.expected.read_text(encoding="utf-8"))[args.arch]
        report = json.loads(args.report.read_text(encoding="utf-8"))
        own, pages = measured(report)
        # The first line of `rustc --version --verbose`. CI takes the newest
        # stable Rust, which can move the figures without a change to the app.
        rust = report["identity"]["rustc"].partition("\n")[0]
        warnings = compare(own, pages, expected)
        parts = [table(args.arch, rust, own, pages, expected), *warnings]
    except Exception as error:  # Whatever went wrong, the packages are fine.
        reason = " ".join(f"{type(error).__name__}: {error}".split())
        warnings = [f"The memory after the start could not be compared with the expected figures. {reason}"]
        parts = warnings

    text = "\n\n".join(parts)
    print(text)
    if os.environ.get("GITHUB_ACTIONS"):
        for warning in warnings:
            print(f"::warning title=Memory after the start ({args.arch})::{warning}")
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as file:
            file.write(text + "\n")


if __name__ == "__main__":
    main()
