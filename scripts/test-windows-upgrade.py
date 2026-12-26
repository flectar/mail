#!/usr/bin/env python3
"""Run Setup and Uninstall over the running app.

Usage: python scripts/test-windows-upgrade.py target/flectar-mail-windows-x64-setup.exe

Installs the app into a folder of its own, starts it in the tray and then with
its window, and runs Setup over it each time. The app must end by itself, with
code 0, rather than hold its files or be stopped by force (#1722). Setup must
replace the program and start it again the way it ran before. Setup that is told
to leave the app alone must stop before it changes a file. Uninstall must end
the app as well. A profile that this run created is removed afterwards.
Windows only.
"""

import ctypes
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

SILENT = ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]
# src/autostart.rs
TRAY_ARGUMENT = "--in-tray"
# src/closing.rs
LISTENER_CLASS = "FlectarMailSession"
SETUP_SECONDS = 120
START_SECONDS = 60
# PrepareToInstall stopped Setup.
REFUSED = 7
SETTLE_SECONDS = 3


def processes(program):
    """The command lines of the processes that run this program, by id."""
    listed = subprocess.run(
        [
            "powershell", "-NoProfile", "-Command",
            "ConvertTo-Json @(Get-CimInstance Win32_Process -Filter \"Name='flectar-mail.exe'\""
            " | Select-Object ProcessId, ExecutablePath, CommandLine)",
        ],
        capture_output=True, text=True, check=True,
    ).stdout
    return {
        process["ProcessId"]: process["CommandLine"]
        for process in json.loads(listed or "[]")
        if (process["ExecutablePath"] or "").lower() == str(program).lower()
    }


def listens(pid):
    """Whether the app has got as far as hearing of an installer."""
    from ctypes import wintypes

    user32 = ctypes.WinDLL("user32", use_last_error=True)
    user32.FindWindowExW.argtypes = [wintypes.HWND, wintypes.HWND, wintypes.LPCWSTR, wintypes.LPCWSTR]
    user32.FindWindowExW.restype = wintypes.HWND
    user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    window = None
    while window := user32.FindWindowExW(None, window, LISTENER_CLASS, None):
        owner = wintypes.DWORD()
        user32.GetWindowThreadProcessId(window, ctypes.byref(owner))
        if owner.value == pid:
            return True
    return False


def wait_until(what, seconds, message):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if got := what():
            return got
        time.sleep(0.5)
    sys.exit(f"FAIL: {message} within {seconds} s")


def run(program, *arguments, log, code=0):
    done = subprocess.run([program, *SILENT, f"/LOG={log}", *arguments], timeout=SETUP_SECONDS)
    if done.returncode != code:
        print(log.read_text(encoding="utf-8", errors="replace")[-6000:], file=sys.stderr)
        sys.exit(f"FAIL: {Path(program).name} exited with {done.returncode}")


def contents(program):
    return hashlib.sha256(program.read_bytes()).hexdigest()


def start_an_older_program(program, arguments):
    """Start the installed program with a byte more, which tells it from the
    one that Setup brings."""
    with program.open("ab") as file:
        file.write(b"\0")
    app = subprocess.Popen([program, *arguments])
    wait_until(lambda: listens(app.pid), START_SECONDS, "the app didn't start")
    time.sleep(SETTLE_SECONDS)
    return app


def ended_by_itself(app, by):
    try:
        code = app.wait(5)
    except subprocess.TimeoutExpired:
        sys.exit(f"FAIL: the app still runs after {by}")
    if code != 0:
        sys.exit(f"FAIL: the app ended with {code} for {by}")


def upgrade(setup, folder, program, arguments, logs):
    new = contents(program)
    app = start_an_older_program(program, arguments)
    run(setup, f"/DIR={folder}", log=logs / "upgrade.log")
    ended_by_itself(app, "Setup")
    if contents(program) != new:
        sys.exit("FAIL: Setup left the older program")
    # There may be two for a moment, as when one hands over to the next.
    pid, command = wait_until(
        lambda: (found := processes(program)) and len(found) == 1 and next(iter(found.items())),
        START_SECONDS, "Setup didn't start the app again",
    )
    if command.endswith(TRAY_ARGUMENT) != (TRAY_ARGUMENT in arguments):
        sys.exit(f"FAIL: Setup started the app as {command}")
    wait_until(lambda: listens(pid), START_SECONDS, "the new app didn't start")
    subprocess.run(["taskkill", "/f", "/pid", str(pid)], check=True, capture_output=True)
    wait_until(lambda: not processes(program), 10, "the new app didn't end")
    print(f"Setup replaced the running app and started {command}")


def refusal(setup, folder, program, logs):
    app = start_an_older_program(program, [TRAY_ARGUMENT])
    old = contents(program)
    run(setup, f"/DIR={folder}", "/NOCLOSEAPPLICATIONS", log=logs / "refusal.log", code=REFUSED)
    if app.poll() is not None or contents(program) != old:
        sys.exit("FAIL: Setup changed something although it had to leave the app alone")
    print("Setup left the running app and its files alone")
    return app


def main(setup):
    if os.name != "nt":
        sys.exit("test-windows-upgrade.py runs a Windows installer; run it on Windows")
    profile = [Path(os.environ[name]) / "flectar-mail" for name in ("APPDATA", "LOCALAPPDATA")]
    created = [folder for folder in profile if not folder.exists()]
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as work:
        logs = Path(work).resolve()
        folder = logs / "Flectar Mail"
        program = folder / "flectar-mail.exe"
        try:
            run(setup, f"/DIR={folder}", log=logs / "install.log")
            for arguments in ([TRAY_ARGUMENT], []):
                upgrade(setup, folder, program, arguments, logs)
            app = refusal(setup, folder, program, logs)
            run(folder / "unins000.exe", log=logs / "uninstall.log")
            ended_by_itself(app, "Uninstall")
            if program.exists():
                sys.exit("FAIL: Uninstall left the program behind")
            print("Uninstall ended the running app and removed it")
        finally:
            for pid in processes(program):
                subprocess.run(["taskkill", "/f", "/pid", str(pid)], capture_output=True)
            for path in created:
                shutil.rmtree(path, ignore_errors=True)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    main(Path(sys.argv[1]).resolve())
