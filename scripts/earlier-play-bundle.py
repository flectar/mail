#!/usr/bin/env python3
"""Check the App Bundle of an earlier Google Play run before it is released.

When a release to Google Play fails for a reason outside the bundle, building it
again takes over an hour for nothing. google-play.yml can take the bundle of an
earlier run instead, and asks here first:

`run` wants a finished run of the same workflow in this repository, on the very
commit this run is on, whose newest attempt built and validated the bundle and
passed the emulator tests. It writes the ID of that attempt's bundle to
GITHUB_OUTPUT as artifact.

`version` wants the version name inside a downloaded bundle to be the given one.

Anything else stops with a sentence that says why. `run` reads
GITHUB_REPOSITORY, GITHUB_RUN_ID and GITHUB_SHA, and asks through gh, which
needs GH_TOKEN with actions: read.
"""

import argparse
import datetime
import json
import os
from pathlib import Path
import subprocess
import sys
import urllib.parse
import zipfile

WORKFLOW = ".github/workflows/google-play.yml"
JOB = "Android App Bundle for Google Play"
STEPS = ("Build and validate the bundle", "Exercise packaged JNI callbacks")
ARTIFACT = "flectar-mail-google-play-{}"
RUN_ID = "The run ID is the number after /runs/ in the run's address, not the one after the #."
MANIFEST = "base/manifest/AndroidManifest.xml"


class Refused(Exception):
    pass


def gh(path):
    try:
        result = subprocess.run(["gh", "api", path], capture_output=True, text=True, timeout=60, check=True)
        return json.loads(result.stdout)
    except (subprocess.SubprocessError, OSError, ValueError) as error:
        why = (getattr(error, "stderr", None) or str(error)).strip()
        raise Refused(f"GitHub gave no answer about {path}: {why}.") from None


def when(time):
    return datetime.datetime.fromisoformat(time)


def find(repository, run_id, version, this_run, commit, ask=gh):
    """Return the ID of the bundle that run RUN_ID built, or say why not."""
    if not (run_id.isascii() and run_id.isdigit()):
        raise Refused(f"{run_id!r} isn't a run ID. {RUN_ID}")
    if run_id == this_run:
        raise Refused("this is the run itself. Name an earlier one.")
    try:
        run = ask(f"repos/{repository}/actions/runs/{run_id}")
    except Refused as error:
        raise Refused(f"{error} {RUN_ID}") from None
    if run["path"] != WORKFLOW or run["head_repository"]["full_name"] != repository:
        raise Refused(f"run {run_id} is of {run['path']} in {run['head_repository']['full_name']}, "
                      f"not of {WORKFLOW} in {repository}.")
    if run["head_sha"] != commit:
        raise Refused(f"run {run_id} built commit {run['head_sha']}, and this run is on {commit}. "
                      "Start this one from the same tag, or build again if main has moved on.")
    if run["status"] != "completed":
        raise Refused(f"run {run_id} isn't over yet, so it may still release its bundle itself.")

    # "latest" is the newest attempt.
    jobs = [job for job in ask(f"repos/{repository}/actions/runs/{run_id}/jobs?filter=latest&per_page=100")["jobs"]
            if job["name"] == JOB]
    if len(jobs) != 1:
        raise Refused(f"run {run_id} has {len(jobs)} jobs named {JOB!r}, not one.")
    for name in STEPS:
        ends = [step["conclusion"] for step in jobs[0].get("steps") or [] if step["name"] == name]
        if ends == ["skipped"]:
            raise Refused(f"run {run_id} skipped the step {name!r}. If it released an earlier run's bundle, "
                          "name the run that built it.")
        if ends != ["success"]:
            raise Refused(f"the step {name!r} of run {run_id} didn't pass ({', '.join(map(str, ends)) or 'not there'}).")

    name = ARTIFACT.format(version)
    found = [artifact for artifact in
             ask(f"repos/{repository}/actions/runs/{run_id}/artifacts?per_page=100"
                 f"&name={urllib.parse.quote(name, safe='')}")["artifacts"]
             if artifact["name"] == name]
    # An earlier attempt's bundle isn't the one the steps above speak for.
    found = [artifact for artifact in found
             if when(jobs[0]["started_at"]) <= when(artifact["created_at"]) <= when(jobs[0]["completed_at"])]
    if len(found) != 1:
        raise Refused(f"the newest attempt of run {run_id} left {len(found)} artifacts named {name}, not one. "
                      "Is the version the one that run was started with?")
    if found[0]["expired"]:
        raise Refused(f"GitHub has deleted {name} of run {run_id}, because it was too old.")
    # Without it nothing would check the download.
    if not (found[0].get("digest") or "").startswith("sha256:"):
        raise Refused(f"GitHub names no digest for {name} of run {run_id}.")
    return found[0]["id"]


def fields(data):
    """Yield (number, value) for each field of a protocol buffer message."""
    at = 0

    def varint():
        nonlocal at
        value = shift = 0
        while True:
            byte = data[at]
            at += 1
            value |= (byte & 0x7F) << shift
            shift += 7
            if byte < 0x80:
                return value

    while at < len(data):
        key = varint()
        if key & 7 == 0:
            value = varint()
        elif key & 7 in (1, 2, 5):
            size = {1: 8, 5: 4}.get(key & 7) or varint()
            value = data[at:at + size]
            if len(value) != size:
                raise ValueError("cut short")
            at += size
        else:
            raise ValueError(f"unknown field type {key & 7}")
        yield key >> 3, value


def version_name(manifest):
    """Return android:versionName of a bundle's manifest.

    A bundle holds it as the XmlNode message of aapt2's Resources.proto: the
    element is field 1, its attributes are field 4, and an attribute has its
    name in field 2 and its value in field 3.
    """
    names = [attribute.get(3, b"").decode()
             for node, element in fields(manifest) if node == 1
             for number, value in fields(element) if number == 4
             for attribute in [dict(fields(value))] if attribute.get(2) == b"versionName"]
    if len(names) != 1:
        raise ValueError(f"{len(names)} version names")
    return names[0]


def check_version(bundle, version):
    try:
        with zipfile.ZipFile(bundle) as archive:
            found = version_name(archive.read(MANIFEST))
    except (OSError, zipfile.BadZipFile, KeyError, IndexError, ValueError, AttributeError) as error:
        raise Refused(f"can't read the version name in {bundle}: {error}.") from None
    if found != version:
        raise Refused(f"{bundle} is version {found}, not {version}.")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    run = commands.add_parser("run", help="find the bundle of an earlier run")
    run.add_argument("run_id")
    run.add_argument("version")
    version = commands.add_parser("version", help="check the version name in a bundle")
    version.add_argument("bundle", type=Path)
    version.add_argument("version")
    args = parser.parse_args(argv)
    try:
        if args.command == "version":
            check_version(args.bundle, args.version)
            print(f"{args.bundle} is version {args.version}")
            return 0
        try:
            artifact = find(os.environ["GITHUB_REPOSITORY"], args.run_id, args.version,
                            os.environ["GITHUB_RUN_ID"], os.environ["GITHUB_SHA"])
        except (KeyError, TypeError, ValueError, AttributeError) as error:
            raise Refused(f"GitHub's answer about run {args.run_id} isn't as expected: {error!r}.") from None
    except Refused as error:
        print(f"::error::Can't release an earlier bundle: {error}")
        return 1
    print(f"Run {args.run_id} built and checked the bundle of {args.version} on this commit: artifact {artifact}")
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        output.write(f"artifact={artifact}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
