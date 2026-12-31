"""An iPhone for photograph.py: Apple's simulator, on the newest iOS this Mac has.

A released iPhone package runs on a real iPhone only. APP is the same version,
built for the simulator from the release's tag with nothing changed in it, and
Helper.app lies beside it (iphone-app.sh).
"""
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from PIL import Image

import demo_mailbox as demo
import demo_more
from mac import clock  # noqa: F401  The simulator has the Mac's.

# The app starts in its own look. The Apple-style one is there to choose.
PICTURES = {"flectar": ["iphone", "iphone-agenda"], "apple": ["looks/apple-mobile"]}
# What the device is called, with its number. The plain one has no word such as Pro.
KIND = r"iPhone (\d+)"
ID = "com.flectar.mail"
# The Apple-style look. Without it the app starts in its own look instead.
LIBRARY = "FlectarMailLook.framework"


class State:
    """What this module keeps from one call to the next."""
    device = number = look = None


def run(*command, must=True, **environment):
    result = subprocess.run([str(word) for word in command], capture_output=True, text=True, timeout=300,
                            env=os.environ | environment)
    if must and result.returncode:
        sys.exit(f"{' '.join(map(str, command))}: {result.stdout[-400:]}{result.stderr[-800:]}")
    return result.stdout.strip()


def phone(command, *words, **how):
    return run("xcrun", "simctl", command, State.device, *words, **how)


def newest():
    """The newest iOS here that knows such a device, and the newest of these."""
    # A Mac that has just started may not know them all yet.
    for _ in range(30):
        known = json.loads(run("xcrun", "simctl", "list", "--json"))["runtimes"]
        found = []
        for system in known:
            if not system["isAvailable"] or not system["name"].startswith("iOS"):
                continue
            for kind in system["supportedDeviceTypes"]:
                if named := re.fullmatch(KIND, kind["name"]):
                    found.append(([int(part) for part in system["version"].split(".")], int(named[1]), system, kind))
        if found:
            return max(found, key=lambda one: one[:2])[2:]
        time.sleep(10)
    listed = {one["name"]: [kind["name"] for kind in one["supportedDeviceTypes"]] for one in known}
    sys.exit(f"this Mac has no {KIND} for the simulator: {listed}")


def home():
    return Path(phone("get_app_container", ID, "data"))


def prepare(app):
    global DATA, CACHE, SEEN
    system, kind = newest()
    State.device = run("xcrun", "simctl", "create", "Photographs", kind["identifier"], system["identifier"])
    phone("boot")
    phone("bootstatus", "-b")
    help_out(app.with_name("Helper.app"))
    phone("install", app)
    DATA, CACHE = home() / "Library/Application Support/Flectar", home() / "Library/Caches/Flectar"
    SEEN = screen().size
    version = run("defaults", "read", app / "Info", "CFBundleShortVersionString")
    return f"{kind['name']}, {system['name']} ({system['buildversion']}), {SEEN}, Flectar Mail {version}"


def help_out(helper):
    """Put the passwords where the app looks for them, and give it the permission
    for notifications (iphone-helper.swift)."""
    phone("install", helper)
    said = home() / "Documents/said.txt"
    entries = [(number, "password") for number in range(1, len(demo.ACCOUNTS) + 1)] + demo_more.PASSWORDS
    wanted = [f"{number} {kind}: 0" for number, kind in entries] + ["notifications: true"]
    # Parts of iOS answer only some minutes after it has started.
    for _ in range(20):
        said.unlink(missing_ok=True)
        phone("launch", ID, SIMCTL_CHILD_PASSWORD=demo.PASSWORD,
              SIMCTL_CHILD_ENTRIES="\n".join(f"{number} {kind}" for number, kind in entries))
        end = time.monotonic() + 45
        while not said.exists() and time.monotonic() < end:
            time.sleep(0.5)
        answer = said.read_text().splitlines() if said.exists() else ["no answer"]
        print("the helper said:", ", ".join(answer), flush=True)
        stop()
        if answer == wanted:
            said.unlink()
            return
        time.sleep(10)
    sys.exit("the simulator isn't ready for the app")


def window():
    return {}


def theme(name):
    phone("ui", "appearance", name)
    now = phone("ui", "appearance")
    if now != name:
        sys.exit(f"iOS isn't {name}: {now}")


def password(number, secret, kind):
    """The simulator has them all since `prepare`."""


def start(look):
    State.look = look
    # It answers with the name and the process's number.
    State.number = int(phone("launch", ID, SIMCTL_CHILD_FLECTAR_LOOK=look).rsplit(":", 1)[1])


def stop():
    if State.device:
        phone("terminate", ID, must=False)
        time.sleep(1)


def tabs(kept):
    """A phone opens with the list, which says how many tabs there are."""
    kept["tabs"][0]["location"].pop("conversation")
    return kept


def focus():
    if active() and (LIBRARY in run("lsof", "-p", State.number, must=False)) != (State.look == "apple"):
        sys.exit(f"the app isn't in the look {State.look}")
    return active()


def active():
    """The app has the whole screen, unless it has ended."""
    try:
        os.kill(State.number, 0)
    except ProcessLookupError:
        return False
    return True


def screen():
    """The display as an iPhone has it, with its round corners and the black
    island at the top. simctl leaves both out unless it is asked."""
    with tempfile.TemporaryDirectory() as folder:
        file = Path(folder) / "screen.png"
        phone("io", "screenshot", "--type=png", "--mask=alpha", file)
        with Image.open(file) as picture:
            return picture.convert("RGBA")


def place():
    return 0, 0, *SEEN


def cut(whole, place):
    """All of the display, which has nothing in its corners."""
    return whole, None


def finish():
    if State.device:
        run("xcrun", "simctl", "delete", State.device, must=False)
