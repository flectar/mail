#!/usr/bin/env python3
"""Check check-required-checks.py against changed copies of quality.yml."""

import importlib.util
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
SCRIPTS = Path(__file__).resolve().parent
CHECKER = SCRIPTS / "check-required-checks.py"
spec = importlib.util.spec_from_file_location("check_required_checks", CHECKER)
checker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(checker)

WORKFLOW = checker.WORKFLOW.read_text(encoding="utf-8")
GATE_HEADER = "  required:\n"


def with_job(text: str, job: str) -> str:
    """Add a job just before the gate."""
    return text.replace(GATE_HEADER, job + "\n" + GATE_HEADER, 1)


def in_job(text: str, job: str, line: str) -> str:
    """Add a job-level line right after the job's key."""
    key = f"\n  {job}:\n"
    assert key in text, job
    return text.replace(key, f"{key}{line}\n", 1)


class CheckTests(unittest.TestCase):
    def assertCaught(self, text: str, fragment: str):
        errors = checker.check(text)
        self.assertTrue(
            any(fragment in error for error in errors),
            f"expected an error with {fragment!r}, got {errors}",
        )

    def test_the_workflow_passes(self):
        self.assertEqual(checker.check(WORKFLOW), [])

    def test_a_new_job_outside_the_needs(self):
        text = with_job(WORKFLOW, "  new-job:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: true\n")
        self.assertCaught(text, "add new-job to the required job's needs")

    def test_a_job_dropped_from_the_needs(self):
        self.assertCaught(WORKFLOW.replace("      - rustsec\n", "", 1), "add rustsec")

    def test_a_need_that_names_no_job(self):
        text = WORKFLOW.replace("      - rustsec\n", "      - rustsec\n      - ghost\n", 1)
        self.assertCaught(text, "don't exist: ghost")

    def test_a_quoted_job_key(self):
        text = with_job(WORKFLOW, '  "new-job":\n    runs-on: ubuntu-24.04\n')
        self.assertCaught(text, "can't read this job key")

    def test_a_flow_style_job(self):
        text = with_job(WORKFLOW, "  new-job: {runs-on: ubuntu-24.04}\n")
        self.assertCaught(text, "can't read this job key")

    def test_continue_on_error_on_the_gate(self):
        self.assertCaught(in_job(WORKFLOW, "required", "    continue-on-error: true"), "required job must not set continue-on-error")

    def test_continue_on_error_on_a_gated_job(self):
        self.assertCaught(in_job(WORKFLOW, "rustsec", "    continue-on-error: true"), "rustsec job must not set continue-on-error")

    def test_continue_on_error_as_an_expression(self):
        text = in_job(WORKFLOW, "quality", "    continue-on-error: ${{ github.event_name == 'merge_group' }}")
        self.assertCaught(text, "quality job must not set continue-on-error")

    def test_continue_on_error_on_a_step_is_allowed(self):
        text = WORKFLOW.replace(
            "      - name: Check every job's result\n",
            "      - name: Check every job's result\n        continue-on-error: false\n",
            1,
        )
        self.assertNotEqual(text, WORKFLOW)
        self.assertEqual(checker.check(text), [])

    def test_a_renamed_gate(self):
        text = WORKFLOW.replace("    name: Required checks\n", "    name: Gate\n", 1)
        self.assertCaught(text, "must be named 'Required checks'")

    def test_the_gate_with_always(self):
        text = WORKFLOW.replace("    if: ${{ !cancelled() }}\n", "    if: always()\n", 1)
        self.assertCaught(text, "must run with if: ${{ !cancelled() }}")

    def test_the_gate_without_a_condition(self):
        text = WORKFLOW.replace("    if: ${{ !cancelled() }}\n", "", 1)
        self.assertCaught(text, "must run with")

    def test_no_gate(self):
        text = WORKFLOW.replace(GATE_HEADER, "  gate:\n", 1)
        self.assertCaught(text, "no required job")

    def test_the_command_line_fails_on_a_bad_copy(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "quality.yml"
            path.write_text(WORKFLOW.replace("      - lint\n", "", 1), encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(CHECKER), str(path)], capture_output=True, text=True
            )
        self.assertEqual(result.returncode, 1)
        self.assertIn("add lint", result.stderr)


if __name__ == "__main__":
    unittest.main()
