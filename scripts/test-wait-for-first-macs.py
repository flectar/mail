#!/usr/bin/env python3
"""Check wait-for-first-macs.py against made-up answers of GitHub's API, and the
workflow's use of it."""

import contextlib
import importlib.util
import io
import itertools
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True
SCRIPTS = Path(__file__).resolve().parent
NATIVE = (SCRIPTS.parent / ".github/workflows/native-platforms.yml").read_text(encoding="utf-8")
spec = importlib.util.spec_from_file_location("wait_for_first_macs", SCRIPTS / "wait-for-first-macs.py")
macs = importlib.util.module_from_spec(spec)
spec.loader.exec_module(macs)

APP = "macOS build (Intel, app)"


def answer(without=(), **changes):
    """This run's jobs: the first five run, unless changed, and others wait."""
    status = {name: "in_progress" for name in macs.FIRST if name not in without}
    status |= {"iOS Apple-style look (arm64)": "queued", "Linux": "queued"} | changes.get("status", {})
    return {"total_count": len(status), "jobs": [
        # A waiting job has a start time as well.
        {"name": name, "status": each, "started_at": "2026-12-24T13:39:59Z"} for name, each in status.items()
    ]}


class Waiting(unittest.TestCase):
    def wait(self, answers):
        """Why it stopped, and after how many minutes. The last answer stays."""
        answers, passed = list(answers), [0]

        def ask(path):
            each = answers.pop(0) if len(answers) > 1 else answers[0]
            if isinstance(each, Exception):
                raise each
            return each

        def sleep(seconds):
            passed[0] += seconds

        with contextlib.redirect_stdout(io.StringIO()):
            why = macs.wait("jobs", ask, lambda: passed[0], sleep)
        return why, passed[0] / 60

    def test_ends_when_all_have_a_mac_or_are_over(self):
        queued = answer(status={APP: "queued"})
        for name, answers, minutes in (
            ("all at once", [answer()], 0),
            ("the last one after 40 minutes", [queued] * 40 + [answer()], 40),
            ("one dropped after 158 minutes", [queued] * 158 + [answer(status={APP: "completed"})], 158),
            ("a rerun that kept them all", [answer(status=dict.fromkeys(macs.FIRST, "completed"))], 0),
            ("a rerun that repeats one", [answer(status=dict.fromkeys(macs.FIRST, "completed") | {APP: "queued"})], 0),
            ("listed a little later", [answer(without=macs.FIRST), answer()], 1),
        ):
            with self.subTest(name):
                self.assertEqual(self.wait(answers), ("", minutes))

    def test_ends_exactly_when_the_late_jobs_can_take_no_mac_from_the_five(self):
        late = NATIVE.count("first-macs]")
        for states in itertools.product(("queued", "in_progress", "completed"), repeat=len(macs.FIRST)):
            with self.subTest(states=states):
                over = states.count("completed")
                # Either none of the five waits, or all that are left and the
                # late ones fit on the five Macs together.
                harmless = "queued" not in states or len(states) - over + late <= 5
                why, minutes = self.wait([answer(status=dict(zip(macs.FIRST, states))), answer()])
                self.assertEqual((why, minutes), ("", 0 if harmless else 1))

    def test_waits_for_every_status_but_running_and_over(self):
        for status in ("queued", "waiting", "pending", "requested"):
            for name in macs.FIRST:
                with self.subTest(name=name, status=status):
                    self.assertEqual(self.wait([answer(status={name: status}), answer()]), ("", 1))

    def test_a_renamed_job_holds_nothing_up(self):
        why, minutes = self.wait([answer(without=[APP])])
        self.assertIn(APP, why)
        self.assertEqual(minutes, 5)
        # The others still get their Macs first.
        queued = answer(without=[APP], status={"iOS app build (arm64)": "queued"})
        self.assertEqual(self.wait([queued] * 30 + [answer(without=[APP])])[1], 30)

    def test_gives_up(self):
        self.assertEqual(self.wait([answer(status={APP: "queued"})]), ("3 hours have passed", 180))

    def test_errors(self):
        refused = subprocess.CalledProcessError(1, "gh", stderr="HTTP 403")
        for error in (refused, subprocess.TimeoutExpired("gh", 60), OSError("no gh"), ValueError("<html>"), [], {}, {"jobs": [{}]}):
            with self.subTest(error=error):
                why, minutes = self.wait([error])
                self.assertIn("no usable answer 10 times", why)
                self.assertEqual(minutes, 9)
                self.assertEqual(self.wait([error] * 9 + [answer(status={APP: "queued"})] + [error] * 9 + [answer()]), ("", 19))

    def test_the_command(self):
        with tempfile.TemporaryDirectory() as directory:
            tool = Path(directory) / "gh"
            for given, expected in ((answer(), "can't take a Mac"), ({}, "::warning::Stopped waiting")):
                tool.write_text(
                    f"#!{sys.executable}\nimport sys\n"
                    "assert sys.argv[1:] == ['api', 'repos/flectar/mail/actions/runs/7/attempts/2/jobs?per_page=100']\n"
                    f"print({json.dumps(given)!r})\n"
                )
                tool.chmod(0o755)
                said = io.StringIO()
                with self.subTest(expected), patch.dict(os.environ, {
                    "PATH": f"{directory}:{os.environ['PATH']}", "GITHUB_REPOSITORY": "flectar/mail",
                    "GITHUB_RUN_ID": "7", "GITHUB_RUN_ATTEMPT": "2",
                }), patch.object(macs, "INTERVAL", 0), contextlib.redirect_stdout(said):
                    self.assertEqual(macs.main(), 0)
                    self.assertIn(expected, said.getvalue())


class Workflow(unittest.TestCase):
    def job(self, name):
        return re.search(rf"^  {name}:\n(?:(?:    .*)?\n)+", NATIVE, re.M)[0]

    def test_the_names_are_the_workflows(self):
        build = self.job("macos-build")
        self.assertIn("\n    name: macOS build (${{ matrix.name }})\n", build)
        names = [f"macOS build ({each})" for each in re.findall(r"^          - name: (.*)$", build, re.M)]
        names += re.findall(r"^    name: (.*)$", self.job("ios-app"), re.M)
        self.assertEqual(sorted(names), sorted(macs.FIRST))

    def test_who_waits(self):
        for name in ("macos-build", "ios-app", "first-macs"):
            self.assertIn("\n    needs: metadata\n", self.job(name))
        for name in ("ios-look", "apple-lints-passed"):
            self.assertIn("\n    needs: [metadata, first-macs]\n", self.job(name))
        self.assertIn("\n    needs: [metadata, apple-lints-passed]\n", self.job("apple-lints"))
        self.assertEqual(NATIVE.count("first-macs]"), 2)

    def test_only_the_order_depends_on_it(self):
        self.assertIn("\n    if: github.event_name == 'push'\n", self.job("first-macs"))
        # Skipped or failed, it must not skip these, nor what packages the app.
        for name in ("ios-look", "apple-lints-passed", "apple-lints", "ios"):
            self.assertRegex(self.job(name), r"\n    if: (>-\n      |\$\{\{ )!cancelled\(\) && ")
        self.assertNotIn("needs.first-macs", NATIVE)

    def test_the_job_may_wait_that_long(self):
        minutes = int(re.search(r"^    timeout-minutes: (\d+)$", self.job("first-macs"), re.M)[1])
        self.assertGreater(minutes * 60, macs.LIMIT + macs.INTERVAL + 60)

    def test_an_apple_silicon_mac_only_for_the_finished_app(self):
        for name in ("macos-build", "macos"):
            self.assertNotIn("macos-15\n", self.job(name))
        self.assertIn("runner: macos-15\n", self.job("macos-release-check"))


if __name__ == "__main__":
    unittest.main()
