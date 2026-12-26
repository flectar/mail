#!/usr/bin/env python3
"""Check what scripts/check-expected-memory.py says about figures of real runs."""

import json
import os
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
EXPECTED = SCRIPTS.parent / "packaging/linux/expected-memory.toml"
# The figures these tests are about, so that raising the real ones breaks none.
FIXED = """
[x64]
own_memory = { usual = 9.6, at_most = 9.9 }
program_pages = { usual = 41.7, at_most = 46.0 }
"""
RUST = "rustc 1.101.0 (4fe83d837 2026-12-22)\nbinary: rustc"


def report(anonymous, file_backed, swapped=0):
    """A report with these KiB."""
    idle = {"pss_anon_kib": anonymous, "pss_file_kib": file_backed, "swap_pss_kib": swapped}
    return json.dumps({"identity": {"rustc": RUST}, "summary": {"median_idle": idle}})


class ExpectedMemoryTests(unittest.TestCase):
    def run_check(self, contents, expected=FIXED):
        """The warnings and the summary for a report, which never fails."""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            if contents is not None:
                (root / "report.json").write_text(contents)
            (root / "expected.toml").write_text(expected)
            summary = root / "summary.md"
            result = subprocess.run(
                [
                    sys.executable,
                    SCRIPTS / "check-expected-memory.py",
                    "--arch=x64",
                    f"--expected={root / 'expected.toml'}",
                    root / "report.json",
                ],
                env={**os.environ, "GITHUB_ACTIONS": "true", "GITHUB_STEP_SUMMARY": str(summary)},
                capture_output=True,
                text=True,
            )
            self.assertEqual((result.returncode, result.stderr), (0, ""))
            self.assertNotIn("::error", result.stdout)
            warnings = [line for line in result.stdout.splitlines() if line.startswith("::warning ")]
            return warnings, summary.read_text()

    def test_beta_2_gets_only_the_table(self):
        warnings, summary = self.run_check(report(9156, 41607))
        self.assertEqual(warnings, [])
        self.assertIn("Built with rustc 1.101.0 (4fe83d837 2026-12-22).\n", summary)
        self.assertTrue(summary.endswith("| Program pages | 41.7 MB | 42.6 MB | +0.9 MB | 46.0 MB |\n"))

    def test_grown_program_pages_ask_for_a_new_list(self):
        # The run of pull request 1559, the first with Rust 1.101.0.
        warnings, summary = self.run_check(report(9328, 51497))
        self.assertEqual(len(warnings), 1)
        for text in warnings[0], summary:
            self.assertIn("from 41.7 MB, when the list of used functions was new, to 52.7 MB", text)
            self.assertIn("A new list usually helps", text)

    def test_more_memory_of_its_own_gets_a_warning(self):
        # A run from before December's work on memory.
        warnings, summary = self.run_check(report(10320, 41607))
        self.assertEqual(len(warnings), 1)
        for text in warnings[0], summary:
            self.assertIn("grew from the usual 9.6 MB to 10.57 MB. At most 9.9 MB is expected", text)
            self.assertIn("packaging/linux/expected-memory.toml", text)

    def test_swapped_memory_counts(self):
        self.assertEqual(len(self.run_check(report(8156, 41607, swapped=2000))[0]), 1)

    def test_what_it_cannot_read_is_a_warning(self):
        good = report(9156, 41607)
        for contents, expected in ((None, FIXED), ("{", FIXED), ("{}", FIXED), (good, "[arm64]"), (good, "[x64")):
            with self.subTest(contents=contents, expected=expected):
                warnings, summary = self.run_check(contents, expected)
                self.assertEqual(len(warnings), 1)
                self.assertIn("could not be compared", summary)

    def test_the_figures_in_use_are_in_order(self):
        expected = tomllib.loads(EXPECTED.read_text(encoding="utf-8"))
        self.assertEqual(set(expected), {"x64", "arm64"})
        for figures in expected.values():
            for figure in figures["own_memory"], figures["program_pages"]:
                self.assertLess(figure["usual"], figure["at_most"])


if __name__ == "__main__":
    unittest.main()
