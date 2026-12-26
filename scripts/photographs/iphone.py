"""An iPhone for photograph.py: Apple's simulator, on the newest iOS this Mac has.

A released iPhone package runs on a real iPhone only. APP is the same version,
built for the simulator from the release's tag with nothing changed in it, and
Helper.app lies beside it (iphone-app.sh).
"""
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from PIL import Image

import demo_mailbox as demo

PICTURES = {"apple": ["looks/apple-mobile"]}
ID = "com.flectar.mail"
# The Apple-style look. Without it the app starts in its own look instead.
LIBRARY = "FlectarMailLook.framework"


class State:
    """What this module keeps from one call to the next."""
    device = number = None
    # The right time and the monotonic clock's, from before the clock was set.
    moved = None


def run(*command, must=True, **environment):
    result = subprocess.run([str(word) for word in command], capture_output=True, text=True, timeout=300,
                            env=os.environ | environment)
    if must and result.returncode:
        sys.exit(f"{' '.join(map(str, command))}: {result.stdout[-400:]}{result.stderr[-800:]}")
    return result.stdout.strip()


def phone(command, *words, **how):
    return run("xcrun", "simctl", command, State.device, *words, **how)


def newest():
    """The newest iOS here with an iPhone that has no word such as Pro in its
    name, and the newest of these."""
    # A Mac that has just started may not know them all yet.
    for _ in range(30):
        known = json.loads(run("xcrun", "simctl", "list", "--json"))["runtimes"]
        found = []
        for system in known:
            if not system["isAvailable"] or not system["name"].startswith("iOS"):
                continue
            for kind in system["supportedDeviceTypes"]:
                words = kind["name"].split()
                if len(words) == 2 and words[0] == "iPhone" and words[1].isdigit():
                    found.append(([int(part) for part in system["version"].split(".")], int(words[1]), system, kind))
        if found:
            return max(found, key=lambda one: one[:2])[2:]
        time.sleep(10)
    listed = {one["name"]: [kind["name"] for kind in one["supportedDeviceTypes"]] for one in known}
    sys.exit(f"this Mac has no such iPhone for the simulator: {listed}")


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
    """Put the password where the app looks for it, and give it the permission
    for notifications (iphone-helper.swift)."""
    phone("install", helper)
    said = home() / "Documents/said.txt"
    wanted = [f"password {number}: 0" for number in range(1, len(demo.ACCOUNTS) + 1)] + ["notifications: true"]
    # Parts of iOS answer only some minutes after it has started.
    for _ in range(20):
        said.unlink(missing_ok=True)
        phone("launch", ID, SIMCTL_CHILD_ACCOUNTS=str(len(demo.ACCOUNTS)), SIMCTL_CHILD_PASSWORD=demo.PASSWORD)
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


def clock(moment):
    """The simulator has the Mac's."""
    if moment is None:
        if State.moved:
            right = time.localtime(State.moved[0] + time.monotonic() - State.moved[1])
            run("sudo", "date", time.strftime("%m%d%H%M%Y.%S", right))
        return
    if not State.moved:
        State.moved = time.time(), time.monotonic()
        run("sudo", "systemsetup", "-setusingnetworktime", "off", must=False)
    run("sudo", "date", f"{moment:%m%d%H%M%Y.%S}")


def password(number, secret):
    """The simulator has them all since `prepare`."""


def start(look):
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
    if active() and LIBRARY not in run("lsof", "-p", State.number, must=False):
        sys.exit("the app started without the Apple-style look")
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


def outline(place):
    """All of the display, which has nothing in its corners."""
    return place, screen().getchannel("A")


def finish():
    if State.device:
        run("xcrun", "simctl", "delete", State.device, must=False)
