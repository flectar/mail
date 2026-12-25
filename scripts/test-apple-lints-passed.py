#!/usr/bin/env python3
"""Check apple-lints-passed.py against made-up answers of GitHub's API, and the
workflows' use of it."""

import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import textwrap
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True
SCRIPTS = Path(__file__).resolve().parent
WORKFLOWS = SCRIPTS.parent / ".github/workflows"
spec = importlib.util.spec_from_file_location("apple_lints_passed", SCRIPTS / "apple-lints-passed.py")
lints = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lints)

SHA = "a" * 40
OTHER = "b" * 40
QUALITY, DIRECT = lints.WORKFLOWS


def run(number=1, **changes):
    return {
        "id": number, "path": QUALITY, "event": "push", "head_branch": "main", "head_sha": SHA,
        "run_attempt": 1, "status": "completed", "conclusion": "success",
        "head_repository": {"full_name": "flectar/mail"}, **changes,
    }


def job(conclusion="success", **changes):
    return {
        "name": "Apple lints / Lint macOS and iOS", "head_sha": SHA,
        "status": "completed", "conclusion": conclusion, **changes,
    }


def answers(*runs):
    """GitHub's answers for (run, its jobs) pairs."""
    result = {
        f"repos/flectar/mail/actions/runs?head_sha={SHA}&per_page=100":
            {"total_count": len(runs), "workflow_runs": [each for each, _ in runs]},
    }
    for each, jobs in runs:
        result[f"repos/flectar/mail/actions/runs/{each['id']}/jobs?filter=latest&per_page=100"] = {
            "total_count": len(jobs), "jobs": jobs,
        }
    return result


class Decision(unittest.TestCase):
    def ask(self, *runs):
        with contextlib.redirect_stdout(io.StringIO()):
            return lints.passed("flectar/mail", SHA, "main", answers(*runs).__getitem__)

    def test_passed(self):
        other = job("failure", name="Test")
        for name, runs in {
            "main's push": [(run(), [other, job()])],
            "the lints started by hand": [(run(path=DIRECT, event="workflow_dispatch"), [job(name=lints.JOB)])],
            "the run failed elsewhere": [(run(conclusion="failure"), [other, job()])],
            "the run was cancelled after the lints": [(run(conclusion="cancelled"), [job()])],
            "the run goes on": [(run(status="in_progress", conclusion=None), [job()])],
            "rerun and passed": [(run(run_attempt=3), [job()])],
            "cancelled on main, then by hand": [
                (run(1), [job("cancelled")]),
                (run(2, path=DIRECT, event="workflow_dispatch"), [job(name=lints.JOB)]),
            ],
            "a second one under way": [
                (run(1), [job()]),
                (run(2, path=DIRECT, event="workflow_dispatch"), [job(None, name=lints.JOB, status="in_progress")]),
            ],
        }.items():
            with self.subTest(name):
                self.assertIs(self.ask(*runs), True)

    def test_not_passed(self):
        for name, runs in {
            "no runs": [],
            "no lint job": [(run(), [job(name="Test")])],
            "no jobs": [(run(), [])],
            **{f"the lints ended as {end}": [(run(), [job(end)])]
               for end in ("failure", "cancelled", "skipped", "timed_out", "neutral", "action_required", None)},
            "still running": [(run(), [job(None, status="in_progress")])],
            "waiting": [(run(), [job(None, status="queued")])],
            "a pull request's": [(run(path=DIRECT, event="pull_request"), [job(name=lints.JOB)])],
            "a pull request's from a branch named main": [(run(event="pull_request"), [job()])],
            "another event": [(run(event="schedule"), [job()])],
            "another branch": [(run(head_branch="ci/try"), [job()])],
            "the tag's own": [(run(head_branch="v1.0.0"), [job()])],
            "another commit": [(run(head_sha=OTHER), [job()])],
            "another commit's job": [(run(), [job(head_sha=OTHER)])],
            "a fork's": [(run(head_repository={"full_name": "someone/mail"}), [job()])],
            "another workflow": [(run(path=".github/workflows/probe.yml"), [job()])],
            "a job with a like name": [(run(), [job(name="Lint macOS and iOS (old)")])],
            "one passed, one failed": [
                (run(1), [job()]),
                (run(2, path=DIRECT, event="workflow_dispatch"), [job("failure", name=lints.JOB)]),
            ],
        }.items():
            with self.subTest(name):
                self.assertIs(self.ask(*runs), False)

    def test_answers_cut_short(self):
        for key in list(answers((run(), [job()]))):
            with self.subTest(key):
                given = answers((run(), [job()]))
                given[key]["total_count"] += 1
                with self.assertRaisesRegex(ValueError, "GitHub listed 1 of 2"):
                    lints.passed("flectar/mail", SHA, "main", given.__getitem__)


class Command(unittest.TestCase):
    """The whole script, with a stand-in for gh."""

    def main(self, gh, **environment):
        with tempfile.TemporaryDirectory() as directory:
            tool = Path(directory) / "gh"
            tool.write_text(f"#!{sys.executable}\n{gh}")
            tool.chmod(0o755)
            output = Path(directory) / "output"
            said = io.StringIO()
            with patch.dict(os.environ, {
                "PATH": f"{directory}:{os.environ['PATH']}", "GITHUB_OUTPUT": str(output),
                "GITHUB_REPOSITORY": "flectar/mail", "GITHUB_SHA": SHA, "DEFAULT_BRANCH": "main", **environment,
            }), patch.object(lints.time, "sleep"), contextlib.redirect_stdout(said), contextlib.redirect_stderr(said):
                self.assertEqual(lints.main(), 0)
            return output.read_text(), said.getvalue()

    def answering(self, given):
        return f"import json, sys\nassert sys.argv[1] == 'api'\nprint(json.dumps(json.loads({json.dumps(given)!r})[sys.argv[2]]))\n"

    def test_yes_and_no(self):
        self.assertEqual(self.main(self.answering(answers((run(), [job()]))))[0], "passed=true\n")
        self.assertEqual(self.main(self.answering(answers((run(), [job("failure")]))))[0], "passed=false\n")

    def test_every_error_lints(self):
        for name, gh in {
            "no permission": "import sys\nsys.exit('gh: Resource not accessible by integration (HTTP 403)')\n",
            "not JSON": "print('<html>')\n",
            "another shape": "print('[]')\n",
            "nothing in it": "print('{}')\n",
            "a run without its fields": "print('{\"total_count\": 1, \"workflow_runs\": [{}]}')\n",
        }.items():
            with self.subTest(name):
                output, said = self.main(gh)
                self.assertEqual(output, "passed=false\n")
                self.assertIn("::warning::Couldn't tell", said)
        for missing in ("GITHUB_SHA", "GITHUB_REPOSITORY", "DEFAULT_BRANCH"):
            with self.subTest(missing):
                output, _ = self.main(self.answering(answers((run(), [job()]))), **{missing: ""})
                self.assertEqual(output, "passed=false\n")

    def test_one_dropped_connection_is_tried_again(self):
        with tempfile.TemporaryDirectory() as directory:
            seen = Path(directory) / "seen"
            gh = (f"import pathlib, sys\nseen = pathlib.Path({str(seen)!r})\n"
                  "if not seen.exists():\n    seen.touch()\n    sys.exit('connection reset')\n")
            output, _ = self.main(gh + self.answering(answers((run(), [job()]))))
        self.assertEqual(output, "passed=true\n")


class Workflows(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.native = (WORKFLOWS / "native-platforms.yml").read_text(encoding="utf-8")
        cls.quality = (WORKFLOWS / "quality.yml").read_text(encoding="utf-8")

    def job(self, text, name):
        return re.search(rf"^  {name}:\n(?:(?:    .*)?\n)+", text, re.M)[0]

    def test_the_names_are_the_workflows(self):
        apple = (WORKFLOWS / "apple-lints.yml").read_text(encoding="utf-8")
        self.assertIn(f"\n    name: {lints.JOB}\n", apple)
        self.assertIn("\n    name: Apple lints\n    uses: ./.github/workflows/apple-lints.yml\n", self.job(self.quality, "apple"))
        for path in lints.WORKFLOWS:
            self.assertTrue((SCRIPTS.parent / path).is_file(), path)

    def test_a_release_needs_the_lints(self):
        release = self.job(self.native, "release")
        self.assertIn(
            "(needs.apple-lints.result == 'success' ||\n"
            "      (needs.apple-lints.result == 'skipped' && needs.apple-lints-passed.outputs.passed == 'true')) &&\n",
            release,
        )
        self.assertIn("needs.macos-release-check.result == 'success'", release)
        needs = re.search(r"^    needs: \[(.*)\]$", release, re.M)[1].split(", ")
        for name in set(re.findall(r"needs\.([\w-]+)\.", release)):
            self.assertIn(name, needs)

    def test_the_weekly_run_is_one_of_the_schedules(self):
        crons = re.findall(r'^    - cron: "(.*)"$', self.native, re.M)
        named = set(re.findall(r"github\.event\.schedule == '(.*?)'", self.native))
        self.assertEqual(len(named), 1)
        self.assertLessEqual(named, set(crons))

    def test_the_gate_lets_only_the_lints_run_apart(self):
        body = self.job(self.quality, "required").split("        run: |\n")[1]
        script = textwrap.dedent(body)
        jobs = re.findall(r"^      - ([\w-]+)$", self.job(self.quality, "required"), re.M)
        self.assertIn("apple", jobs)

        def gate(event, apart, **results):
            needs = {name: {"result": results.get(name.replace("-", "_"), "success")} for name in jobs}
            return subprocess.run(
                ["bash", "-c", script], capture_output=True, text=True,
                env={"PATH": os.environ["PATH"], "EVENT": event, "APPLE_LINTS_APART": apart, "NEEDS": json.dumps(needs)},
            ).returncode == 0

        for event, apart, results, expected in (
            ("push", "", {}, True),
            ("push", "", {"apple": "skipped"}, False),
            ("push", "false", {"apple": "skipped"}, False),
            ("push", "true", {"apple": "skipped"}, True),
            ("push", "true", {"apple": "failure"}, False),
            ("push", "true", {"apple": "skipped", "lint": "skipped"}, False),
            ("push", "true", {"apple": "skipped", "quality": "failure"}, False),
            ("merge_group", "", {"apple": "skipped"}, False),
            ("workflow_dispatch", "false", {"apple": "skipped"}, False),
            ("pull_request", "", {"apple": "skipped"}, True),
            ("pull_request", "", {"lint": "skipped"}, False),
        ):
            with self.subTest(event=event, apart=apart, results=results):
                self.assertIs(gate(event, apart, **results), expected)


if __name__ == "__main__":
    unittest.main()
