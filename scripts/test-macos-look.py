#!/usr/bin/env python3
"""Start the packaged Mac app in each of its two looks and check which code ran.

Usage: python3 scripts/test-macos-look.py "target/macos/Flectar Mail.app"

The Apple-style look ships in the app as a library, which the program loads
only when that look is chosen (src/system_look.rs). In that look the app must
run from the library. In Flectar Mail's own look the library must stay
unloaded, so that the default look pays nothing for it.

The library holds the same code as the program. An Objective-C class that
both define would exist twice in one process, which the Objective-C runtime
reports as it loads the library and calls undefined, so that fails the test.

The app is signed when this runs, so it also shows that the hardened runtime
lets the program load the library.

macOS gives a program the controls of the SDK it was built with: one built
with macOS 15's still gets that release's window buttons, menus and dialogs on
a newer system. So the program must be built with macOS 26's or a later one.

Starts the app with the current user's profile (a fresh one on CI), waits
until its local data is ready and its window has drawn, then looks at the
files the process has mapped and stops it.
"""
import json
import os
import queue
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

METRIC_PREFIX = "FLECTAR_STARTUP_METRIC "
READY_EVENT = "core_ready_frame"
READY_SECONDS = 180
SETTLE_SECONDS = 2
EXIT_SECONDS = 15
OLDEST_SDK = 26
PROGRAM = "Contents/MacOS/flectar-mail"
LIBRARY = "Contents/Frameworks/libflectar-mail-look.dylib"
# The look each start asks for, and whether it must run from the library.
STARTS = (("flectar", False), ("apple", True))
# What the Objective-C runtime prints for a class two loaded files define.
DUPLICATE_CLASS = "is implemented in both"


def built_with(program):
    """The version of the macOS SDK the program was built with."""
    result = subprocess.run(["otool", "-l", str(program)], capture_output=True, text=True, check=True)
    for command in result.stdout.split("Load command "):
        words = command.split()
        if "LC_BUILD_VERSION" in words:
            return words[words.index("sdk") + 1]
    sys.exit(f"{program} does not say which SDK it was built with")


def read_lines(stream, lines):
    for line in iter(stream.readline, b""):
        lines.put(line.decode("utf-8", errors="replace").rstrip())
    lines.put(None)


def fail(message, output):
    print(f"FAIL: {message}", file=sys.stderr)
    print("\n".join(output[-40:]), file=sys.stderr)
    sys.exit(1)


def wait_until_ready(process, lines, output):
    deadline = time.monotonic() + READY_SECONDS
    while time.monotonic() < deadline:
        try:
            line = lines.get(timeout=0.5)
        except queue.Empty:
            continue
        if line is None:
            process.wait()
            fail(f"the app exited with {process.returncode} before it was ready", output)
        output.append(line)
        if line.startswith(METRIC_PREFIX):
            try:
                event = json.loads(line[len(METRIC_PREFIX):]).get("event")
            except ValueError:
                continue
            if event == READY_EVENT:
                return
    fail(f"the app was not ready within {READY_SECONDS} s", output)


def mapped_files(pid):
    """The files the process has mapped or open, as lsof names them."""
    result = subprocess.run(["lsof", "-p", str(pid), "-Fn"], capture_output=True, text=True)
    return {line[1:] for line in result.stdout.splitlines() if line.startswith("n")}


def profile_dirs():
    """The desktop profile: data and caches under the user's Library."""
    library = Path.home() / "Library"
    return [library / "Application Support/flectar-mail", library / "Caches/flectar-mail"]


def remove(paths):
    for path in paths:
        if path.exists():
            try:
                shutil.rmtree(path)
            except OSError as error:
                print(f"warning: could not remove {path}: {error}", file=sys.stderr)


def start(app, look, from_library):
    program = os.path.realpath(app / PROGRAM)
    library = os.path.realpath(app / LIBRARY)
    environment = dict(os.environ, FLECTAR_STARTUP_METRICS="1", FLECTAR_LOOK=look)
    # Only a profile this run creates is removed, never one that was there.
    created = [path for path in profile_dirs() if not path.exists()]
    process = subprocess.Popen(
        [program],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        env=environment,
    )
    lines = queue.Queue()
    threading.Thread(target=read_lines, args=(process.stderr, lines), daemon=True).start()
    output = []
    try:
        started = time.monotonic()
        wait_until_ready(process, lines, output)
        ready = time.monotonic() - started
        time.sleep(SETTLE_SECONDS)
        if process.poll() is not None:
            fail(f"the app exited with {process.returncode} in the {look} look", output)
        mapped = {os.path.realpath(name) for name in mapped_files(process.pid)}
        # What lsof shows for the program itself says it can show a library.
        if program not in mapped:
            fail(f"lsof does not show the program among the process's files: {sorted(mapped)[:20]}", output)
        if from_library and library not in mapped:
            fail(f"the {look} look did not start from {LIBRARY}", output)
        if not from_library and library in mapped:
            fail(f"the {look} look loaded {LIBRARY}", output)
        duplicates = [line for line in output if DUPLICATE_CLASS in line]
        if duplicates:
            fail(f"the program and {LIBRARY} define the same Objective-C class", duplicates)
        where = "from the library" if from_library else "without the library"
        print(f"PASS ({look}): ready after {ready:.1f} s, {where}")
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=EXIT_SECONDS)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        remove(created)


def main(app):
    if sys.platform != "darwin":
        sys.exit("test-macos-look.py starts the Mac app; run it on a Mac")
    for name in (PROGRAM, LIBRARY):
        if not (app / name).is_file():
            sys.exit(f"{app / name} is missing")
    sdk = built_with(app / PROGRAM)
    if int(sdk.split(".")[0]) < OLDEST_SDK:
        sys.exit(f"the program is built with the macOS {sdk} SDK, not with macOS {OLDEST_SDK}'s or a later one")
    print(f"PASS (SDK): built with macOS {sdk}")
    for look, from_library in STARTS:
        start(app, look, from_library)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    main(Path(sys.argv[1]))
