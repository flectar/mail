#!/usr/bin/env python3
"""Start the packaged app in its system's look and check the guard of that start.

Usage: python3 scripts/test-look-start-guard.py "target/macos/Flectar Mail.app"
       python scripts/test-look-start-guard.py target/package/windows/flectar-mail.exe

The system's look is the app built again, in a library that the program loads
when Settings chose that look (src/system_look.rs). A start in it keeps a
guard file until its window has been in front of the user for a while. A look
that ends the app as it starts could otherwise keep it from ever opening. The
next launch finds the guard and goes back to Flectar Mail's own look
(src/system_look/guard.rs). This takes the real app through all of it:

1. Ended as it starts in the look, the app leaves its guard behind.
2. The next launch starts in Flectar Mail's own look, without the library,
   and the saved choice says why.
3. Chosen again, the look starts. A launch beside that start hands over to
   it and leaves the choice alone, since the start holds its guard. The guard
   goes once the start is over, while the app runs on.
4. Closed in order soon after it started, the app takes its guard along.

The saved choice is the profile's, so this runs on a profile it creates (a
fresh one on CI) and refuses one that is there.
"""
import importlib.util
import json
import os
import queue
import subprocess
import sys
import threading
import time
from pathlib import Path

CHOICE = "look.json"
GUARD = "look.guard"
# How long a start may take to write its guard, which comes before its window.
GUARD_SECONDS = 60
# How long after it is ready the app may take to call its start over. The app
# waits 10 seconds with its window shown.
OVER_SECONDS = 60
# How long a launch beside a running app may take to hand over to it and exit.
HAND_OVER_SECONDS = 60
SETTLE_SECONDS = 2
EXIT_SECONDS = 30
POLL_SECONDS = 0.05


def sibling(name):
    """Another script of this folder, for what it knows about its system."""
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(
        name.removesuffix(".py").replace("-", "_"), Path(__file__).with_name(name)
    )
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class Mac:
    """The Mac app, with its look in a library of the bundle."""

    look = "apple"

    def __init__(self, app):
        self.tools = sibling("test-macos-look.py")
        self.program = os.path.realpath(app / self.tools.PROGRAM)
        self.library = os.path.realpath(app / self.tools.LIBRARY)
        for path in (self.program, self.library):
            if not os.path.isfile(path):
                sys.exit(f"{path} is missing")

    def from_library(self, pid):
        return self.library in {os.path.realpath(name) for name in self.tools.mapped_files(pid)}

    def quit(self, process):
        """Ask the app to quit as its menu and the Dock do. Returns why it
        couldn't be asked, if so: a Mac may keep one program from sending
        another that request."""
        try:
            asked = subprocess.run(
                ["osascript", "-l", "JavaScript", "-e", f"Application({process.pid}).quit()"],
                capture_output=True, text=True, timeout=EXIT_SECONDS,
            )
        except subprocess.TimeoutExpired:
            return "the request to quit got no answer"
        if asked.returncode == 0:
            return None
        # An app that quits may be gone before it answers.
        try:
            process.wait(timeout=SETTLE_SECONDS)
        except subprocess.TimeoutExpired:
            return asked.stderr.strip() or f"osascript exited with {asked.returncode}"
        return None


class Windows:
    """The Windows program, with its look in a library beside it."""

    look = "windows"

    def __init__(self, program):
        self.tools = sibling("test-clean-exit.py")
        self.program = str(program)
        library = program.with_name(self.tools.LOOK_LIBRARY)
        for path in (program, library):
            if not path.is_file():
                sys.exit(f"{path} is missing")

    def from_library(self, pid):
        return self.tools.LOOK_LIBRARY in self.tools.loaded_modules(pid)

    def quit(self, process):
        """Close the app's window as its close button does."""
        if self.tools.close_windows(process.pid) == 0:
            return "the app showed no window to close"
        return None


def environment():
    values = dict(os.environ, FLECTAR_STARTUP_METRICS="1")
    # The saved choice decides, as it does for a user.
    values.pop("FLECTAR_LOOK", None)
    return values


class Run:
    """One start of the app, with what it wrote to stderr."""

    def __init__(self, platform):
        self.platform = platform
        self.output = []
        self.lines = queue.Queue()
        self.process = subprocess.Popen(
            [platform.program],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            env=environment(),
        )
        threading.Thread(
            target=platform.tools.read_lines, args=(self.process.stderr, self.lines), daemon=True
        ).start()

    def fail(self, message):
        self.stop()
        self.platform.tools.fail(message, self.output)

    def wait_until_ready(self):
        self.platform.tools.wait_until_ready(self.process, self.lines, self.output)
        time.sleep(SETTLE_SECONDS)
        if self.process.poll() is not None:
            self.fail(f"the app exited with {self.process.returncode} once it was ready")

    def wait_for(self, condition, seconds, otherwise):
        deadline = time.monotonic() + seconds
        while not condition():
            if self.process.poll() is not None:
                self.fail(f"the app exited with {self.process.returncode}: {otherwise}")
            if time.monotonic() > deadline:
                self.fail(f"{otherwise} within {seconds} s")
            time.sleep(POLL_SECONDS)

    def kill(self):
        """End the app at once, as a crash does."""
        self.process.kill()
        self.process.wait()

    def stop(self):
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=EXIT_SECONDS)
            except subprocess.TimeoutExpired:
                self.kill()


def save(choice, look):
    """Save the look to start in, as Settings does."""
    choice.parent.mkdir(parents=True, exist_ok=True)
    choice.write_text(json.dumps({"look": look}, separators=(",", ":")) + "\n", encoding="utf-8")


def saved(choice):
    return json.loads(choice.read_text(encoding="utf-8"))


def ended_as_it_starts(platform, choice, guard):
    save(choice, platform.look)
    run = Run(platform)
    try:
        run.wait_for(guard.exists, GUARD_SECONDS, "a start in the look wrote no guard")
        run.kill()
    finally:
        run.stop()
    if not guard.exists():
        run.fail("a start that was ended left no guard behind")
    # The system lets go of what the process held a moment after it is gone.
    time.sleep(SETTLE_SECONDS)
    print(f"PASS: ended as it started in the {platform.look} look, the app left its guard behind")


def goes_back(platform, choice, guard):
    run = Run(platform)
    try:
        run.wait_until_ready()
        if platform.from_library(run.process.pid):
            run.fail("the launch after a start that didn't finish ran the look again")
        if guard.exists():
            run.fail("the launch after a start that didn't finish left the guard")
        expected = {"look": "flectar", "stopped": platform.look}
        if saved(choice) != expected:
            run.fail(f"the saved choice is {saved(choice)}, not {expected}")
    finally:
        run.stop()
    print("PASS: the next launch started in Flectar Mail's own look, and the choice says why")


def launched_beside(platform, run, choice):
    """Launch the app again while `run` starts in the look. That launch finds
    the guard of a start that is under way, not of one that is gone."""
    try:
        second = subprocess.run(
            [platform.program],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            env=environment(),
            timeout=HAND_OVER_SECONDS,
        )
    except subprocess.TimeoutExpired:
        run.fail(f"a launch beside a start in the look did not exit within {HAND_OVER_SECONDS} s")
    if second.returncode != 0:
        run.output.extend(second.stderr.decode("utf-8", errors="replace").splitlines())
        run.fail(f"a launch beside a start in the look exited with {second.returncode}")
    if saved(choice) != {"look": platform.look}:
        run.fail(f"a launch beside a start in the look changed the choice to {saved(choice)}")


def starts_again(platform, choice, guard):
    save(choice, platform.look)
    run = Run(platform)
    try:
        run.wait_for(guard.exists, GUARD_SECONDS, "a start in the look wrote no guard")
        started = time.monotonic()
        launched_beside(platform, run, choice)
        run.wait_until_ready()
        run.wait_for(lambda: not guard.exists(), OVER_SECONDS, "the start was not over")
        over = time.monotonic() - started
        time.sleep(SETTLE_SECONDS)
        if run.process.poll() is not None:
            run.fail(f"the app exited with {run.process.returncode} after its start was over")
        if not platform.from_library(run.process.pid):
            run.fail(f"chosen again, the {platform.look} look did not start")
        if saved(choice) != {"look": platform.look}:
            run.fail(f"a start that finished changed the choice to {saved(choice)}")
    finally:
        run.stop()
    print(
        f"PASS: chosen again, the look started, a launch beside it left the choice alone,"
        f" and its guard went after {over:.1f} s"
    )


def closed_in_order(platform, choice, guard):
    run = Run(platform)
    try:
        run.wait_for(guard.exists, GUARD_SECONDS, "a start in the look wrote no guard")
        run.wait_until_ready()
        if not guard.exists():
            # Nothing to tell an end in order from the time running out.
            print("NOTE: the start was over before the app was ready, so closing it wasn't checked")
            return
        refused = platform.quit(run.process)
        if refused is not None:
            print(f"NOTE: the app couldn't be asked to quit, so closing it wasn't checked: {refused}")
            return
        try:
            run.process.wait(timeout=EXIT_SECONDS)
        except subprocess.TimeoutExpired:
            run.fail(f"the app did not exit within {EXIT_SECONDS} s of being closed")
        if run.process.returncode != 0:
            run.fail(f"the app exited with {run.process.returncode} when it was closed")
        if guard.exists():
            run.fail("an app that was closed in order left its guard behind")
        if saved(choice) != {"look": platform.look}:
            run.fail(f"closing the app changed the choice to {saved(choice)}")
    finally:
        run.stop()
    print("PASS: closed in order soon after it started, the app took its guard along")


def main(platform):
    profile = platform.tools.profile_dirs()
    there = [str(path) for path in profile if path.exists()]
    if there:
        sys.exit(f"this test saves a look to start in and won't touch the profile in {', '.join(there)}")
    choice, guard = profile[0] / CHOICE, profile[0] / GUARD
    try:
        ended_as_it_starts(platform, choice, guard)
        goes_back(platform, choice, guard)
        starts_again(platform, choice, guard)
        closed_in_order(platform, choice, guard)
    finally:
        platform.tools.remove(profile)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    if sys.platform == "darwin":
        main(Mac(Path(sys.argv[1])))
    elif os.name == "nt":
        main(Windows(Path(sys.argv[1])))
    else:
        sys.exit("test-look-start-guard.py starts the Mac or the Windows app; run it there")
