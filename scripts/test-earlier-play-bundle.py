#!/usr/bin/env python3
"""Check earlier-play-bundle.py against made-up answers of GitHub's API and
made-up bundles, and google-play.yml's use of it."""

import contextlib
import copy
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

sys.dont_write_bytecode = True
SCRIPTS = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("earlier_play_bundle", SCRIPTS / "earlier-play-bundle.py")
earlier = importlib.util.module_from_spec(spec)
spec.loader.exec_module(earlier)

SHA = "a" * 40
VERSION = "0.1.0-beta.3"
RUN = "repos/flectar/mail/actions/runs/7"
JOBS = f"{RUN}/jobs?filter=latest&per_page=100"
ARTIFACTS = f"{RUN}/artifacts?per_page=100&name=flectar-mail-google-play-{VERSION}"
BUILD, EMULATOR = earlier.STEPS


def answers():
    """A run that Google Play refused at its last step."""
    return {
        RUN: {"path": earlier.WORKFLOW, "head_sha": SHA, "status": "completed", "conclusion": "failure",
              "head_repository": {"full_name": "flectar/mail"}},
        JOBS: {"jobs": [{
            "name": earlier.JOB, "started_at": "2026-12-24T20:33:15Z", "completed_at": "2026-12-24T21:52:40Z",
            "steps": [{"name": BUILD, "conclusion": "success"}, {"name": EMULATOR, "conclusion": "success"},
                      {"name": "Release on Google Play", "conclusion": "failure"}],
        }]},
        ARTIFACTS: {"artifacts": [{
            "id": 42, "name": f"flectar-mail-google-play-{VERSION}", "expired": False,
            "created_at": "2026-12-24T21:51:57Z", "digest": "sha256:" + "0" * 64,
        }]},
    }


class Run(unittest.TestCase):
    def find(self, given, run_id="7", version=VERSION):
        return earlier.find("flectar/mail", run_id, version, "9", SHA, given.__getitem__)

    def refused(self, why, change=lambda given: None, **asked):
        given = answers()
        change(given)
        with self.subTest(why), self.assertRaisesRegex(earlier.Refused, why):
            self.find(given, **asked)

    def test_the_bundle_of_a_refused_release(self):
        self.assertEqual(self.find(answers()), 42)

    def test_a_run_that_only_built(self):
        given = answers()
        given[RUN]["conclusion"] = "success"
        given[JOBS]["jobs"][0]["steps"][2]["conclusion"] = "skipped"
        self.assertEqual(self.find(given), 42)

    def test_the_wrong_run(self):
        self.refused("isn't a run ID", run_id="#3")
        self.refused("isn't a run ID", run_id="")
        self.refused("isn't a run ID", run_id="7/../8")
        self.refused("the run itself", run_id="9")
        self.refused("not of .*google-play.yml", lambda g: g[RUN].update(path=".github/workflows/quality.yml"))
        self.refused("in someone/mail", lambda g: g[RUN].update(head_repository={"full_name": "someone/mail"}))
        self.refused("built commit b+, and this run is on a+. Start this one from the same tag, or build again", lambda g: g[RUN].update(head_sha="b" * 40))
        for status in ("in_progress", "queued", "waiting"):
            self.refused("isn't over yet", lambda g: g[RUN].update(status=status))

    def test_checks_that_did_not_pass(self):
        for number, name in enumerate(earlier.STEPS):
            for end in ("failure", "cancelled", None):
                self.refused(f"{name}' of run 7 didn't pass",
                             lambda g: g[JOBS]["jobs"][0]["steps"][number].update(conclusion=end))
            self.refused(f"skipped the step '{name}'",
                         lambda g: g[JOBS]["jobs"][0]["steps"][number].update(conclusion="skipped"))
            self.refused("not there", lambda g: g[JOBS]["jobs"][0]["steps"].pop(number))
        self.refused("0 jobs named", lambda g: g[JOBS]["jobs"].clear())
        self.refused("0 jobs named", lambda g: g[JOBS]["jobs"][0].update(name="Another job"))
        self.refused("not there", lambda g: g[JOBS]["jobs"][0].update(steps=[]))

    def test_the_artifact(self):
        self.refused("left 0 artifacts", lambda g: g[ARTIFACTS]["artifacts"].clear())
        self.refused("left 0 artifacts", lambda g: g[ARTIFACTS]["artifacts"][0].update(name="other"))
        self.refused("left 2 artifacts", lambda g: g[ARTIFACTS]["artifacts"].append(g[ARTIFACTS]["artifacts"][0] | {"id": 43}))
        # One made after the job was over isn't the job's.
        self.refused("left 0 artifacts",
                     lambda g: g[ARTIFACTS]["artifacts"][0].update(created_at="2026-12-24T21:52:41Z"))
        self.refused("too old", lambda g: g[ARTIFACTS]["artifacts"][0].update(expired=True))
        self.refused("no digest", lambda g: g[ARTIFACTS]["artifacts"][0].update(digest=None))
        # Another version asks for an artifact that isn't there.
        given = answers()
        given[ARTIFACTS.replace(VERSION, "0.1.0")] = {"artifacts": []}
        with self.assertRaisesRegex(earlier.Refused, "Is the version the one"):
            self.find(given, version="0.1.0")

    def test_only_the_newest_attempt_counts(self):
        given = answers()
        old = copy.deepcopy(given[ARTIFACTS]["artifacts"][0]) | {"id": 41, "created_at": "2026-12-24T18:00:00Z"}
        given[ARTIFACTS]["artifacts"].insert(0, old)
        self.assertEqual(self.find(given), 42)
        given[ARTIFACTS]["artifacts"].pop()
        with self.assertRaisesRegex(earlier.Refused, "left 0 artifacts"):
            self.find(given)


def field(number, value):
    if isinstance(value, int):
        return bytes([number << 3, value])
    size, length = len(value), b""
    while size >= 0x80:
        length, size = length + bytes([size & 0x7F | 0x80]), size >> 7
    return bytes([number << 3 | 2]) + length + bytes([size]) + value


def manifest(*versions):
    """An XmlNode as aapt2 writes it, with what the script has to pass over."""
    def attribute(name, value):
        return field(4, field(1, b"http://schemas.android.com/apk/res/android") + field(2, name) + field(3, value)
                     + field(4, field(1, 2)) + field(5, 7))
    child = field(1, field(3, b"application") + attribute(b"versionName", b"a child's"))
    return field(1, field(1, field(1, b"android")) + field(3, b"manifest") + attribute(b"versionCode", b"3")
                 + b"".join(attribute(b"versionName", each.encode()) for each in versions)
                 + field(5, child)) + field(3, field(1, 1))


class Version(unittest.TestCase):
    def check(self, content, version=VERSION, name=earlier.MANIFEST):
        with tempfile.TemporaryDirectory() as directory:
            bundle = Path(directory) / "app.aab"
            with zipfile.ZipFile(bundle, "w") as archive:
                archive.writestr(name, content)
            earlier.check_version(bundle, version)

    def test_the_version(self):
        self.check(manifest(VERSION))
        for other in ("0.1.0", "0.1.0-beta.30", "0.1.0-beta.2", ""):
            with self.subTest(other), self.assertRaisesRegex(earlier.Refused, "is version"):
                self.check(manifest(VERSION), other)

    def test_unreadable_bundles(self):
        for name, content in {"none": manifest(), "two": manifest(VERSION, VERSION), "empty": b"",
                              "cut short": manifest(VERSION)[:-20], "cut in a number": b"\x0a", "text": b"<manifest/>"}.items():
            with self.subTest(name), self.assertRaisesRegex(earlier.Refused, "can't read"):
                self.check(content)
        with self.assertRaisesRegex(earlier.Refused, "can't read"):
            self.check(manifest(VERSION), name="AndroidManifest.xml")
        with tempfile.TemporaryDirectory() as directory:
            bundle = Path(directory) / "app.aab"
            with self.assertRaisesRegex(earlier.Refused, "can't read"):
                earlier.check_version(bundle, VERSION)
            bundle.write_bytes(b"not a ZIP")
            with self.assertRaisesRegex(earlier.Refused, "can't read"):
                earlier.check_version(bundle, VERSION)


class Command(unittest.TestCase):
    """The whole script, with a stand-in for gh."""

    def main(self, gh):
        with tempfile.TemporaryDirectory() as directory:
            tool, output = Path(directory) / "gh", Path(directory) / "output"
            tool.write_text(f"#!{sys.executable}\nimport json, sys\n{gh}\n")
            tool.chmod(0o755)
            output.touch()
            said = io.StringIO()
            with patch.dict(os.environ, {
                "PATH": f"{directory}:{os.environ['PATH']}", "GITHUB_OUTPUT": str(output),
                "GITHUB_REPOSITORY": "flectar/mail", "GITHUB_RUN_ID": "9", "GITHUB_SHA": SHA,
            }), contextlib.redirect_stdout(said):
                return earlier.main(["run", "7", VERSION]), output.read_text(), said.getvalue()

    def test_found(self):
        status, output, _ = self.main(f"print(json.dumps(json.loads({json.dumps(answers())!r})[sys.argv[2]]))")
        self.assertEqual((status, output), (0, "artifact=42\n"))

    def test_every_error_stops(self):
        for gh in ("sys.exit('gh: Not Found (HTTP 404)')", "print('<html>')", "print('{}')", "print('[]')", "print('null')"):
            with self.subTest(gh):
                status, output, said = self.main(gh)
                self.assertEqual((status, output), (1, ""))
                self.assertTrue(said.startswith("::error::Can't release an earlier bundle: "), said)


class Workflow(unittest.TestCase):
    text = (SCRIPTS.parent / earlier.WORKFLOW).read_text(encoding="utf-8")
    steps = re.split(r"^      - ", text.split("\n    steps:\n")[1], flags=re.M)[1:]

    def named(self, name):
        return next(step for step in self.steps if step.startswith(f"name: {name}\n"))

    def test_the_names_are_the_workflows(self):
        self.assertIn(f"\n    name: {earlier.JOB}\n", self.text)
        for name in earlier.STEPS:
            self.named(name)
        self.assertIn(f"          name: {earlier.ARTIFACT.format('${{ inputs.version_name }}')}\n", self.text)
        self.assertIn("flectar-mail-$FLECTAR_ANDROID_VERSION_NAME.aab", self.named(earlier.STEPS[0]))

    def test_what_runs_with_an_earlier_run_and_without(self):
        def condition(step):
            found = re.search(r"^        if: (.*)$", step, re.M)
            return found[1] if found else ""

        only_with = [step for step in self.steps if condition(step) == "inputs.bundle_run != ''"]
        self.assertEqual([step.split("\n")[0].split("@")[0] for step in only_with],
                         ["name: Check the earlier run", "uses: actions/download-artifact",
                          "name: Check the version of the earlier bundle"])
        both = [step.split("\n")[0].split("@")[0] for step in self.steps
                if step not in only_with and "inputs.bundle_run == ''" not in condition(step)]
        self.assertEqual(both, ["uses: actions/checkout", "name: Remove restored signing key",
                                "name: Sign in to Google Play", "name: Release on Google Play"])

    def test_the_download_is_the_checked_one(self):
        download = next(step for step in self.steps if step.startswith("uses: actions/download-artifact@"))
        for line in ("artifact-ids: ${{ steps.earlier.outputs.artifact }}", "run-id: ${{ inputs.bundle_run }}",
                     "github-token: ${{ github.token }}", "path: target/android/release", "digest-mismatch: error"):
            self.assertIn(f"          {line}\n", download)
        self.assertIn("\n      actions: read\n", self.text)

    def test_the_script_is_asked_about_the_inputs(self):
        run, version = self.named("Check the earlier run"), self.named("Check the version of the earlier bundle")
        self.assertIn("\n        id: earlier\n", run)
        self.assertIn("\n          GH_TOKEN: ${{ github.token }}\n", run)
        self.assertIn("\n          BUNDLE_RUN: ${{ inputs.bundle_run }}\n", run)
        self.assertIn('earlier-play-bundle.py run "$BUNDLE_RUN" "$FLECTAR_ANDROID_VERSION_NAME"\n', run)
        # The very file that the release step uploads.
        bundle = '"target/android/release/flectar-mail-$FLECTAR_ANDROID_VERSION_NAME.aab"'
        self.assertIn(f'earlier-play-bundle.py version \\\n            {bundle} "$FLECTAR_ANDROID_VERSION_NAME"\n', version)
        self.assertIn(f"google-play.py release \\\n            {bundle} ", self.named("Release on Google Play"))
        for step in (run, version):
            self.assertIn("\n          FLECTAR_ANDROID_VERSION_NAME: ${{ inputs.version_name }}\n", step)


if __name__ == "__main__":
    unittest.main()
