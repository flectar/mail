"""What gnome.py and kde.py share: a Linux desktop without a screen, in a session
of its own, with the app as its package installed it.

photograph.py runs as a user of its own, inside `dbus-run-session`
(.github/workflows/photographs.yml).
"""
import atexit
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from PIL import Image

SEEN = (2640, 1600)
HOME = Path.home()
DATA = HOME / ".local/share/flectar-mail"
CACHE = HOME / ".cache/flectar-mail"
ID = "com.flectar.mail"
# The screen of a common laptop, in pixels, and how many of them make a point.
SCREEN, SCALE = (2880, 1920), 2


class State:
    """What the modules keep from one call to the next."""
    app = running = None
    work = Path(tempfile.mkdtemp())
    # The right time and the monotonic clock's, from before the clock was set.
    moved = None


def run(*command, must=True, given=None):
    result = subprocess.run([str(word) for word in command], capture_output=True, text=True, input=given, timeout=60)
    if must and result.returncode:
        sys.exit(f"{' '.join(map(str, command))}: {result.stdout[-400:]}{result.stderr[-800:]}")
    return result.stdout.strip()


def keep(log, *command, **environment):
    """Start a part of the desktop, which stays until the end."""
    program = subprocess.Popen(command, stdout=open(State.work / log, "w"), stderr=subprocess.STDOUT,
                               stdin=subprocess.DEVNULL, env=os.environ | environment)
    atexit.register(program.kill)
    return program


def wait(what, seconds, name):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if what():
            return
        time.sleep(0.5)
    for log in State.work.glob("*.log"):
        print(f"--- {log.name}", log.read_text(errors="replace")[-3000:], sep="\n", flush=True)
    sys.exit(f"never happened: {name}")


def keyring():
    """The desktop's keyring, open as after somebody has signed in."""
    subprocess.run(["gnome-keyring-daemon", "--unlock", "--components=secrets"], input="demo", text=True,
                   stdout=subprocess.DEVNULL, check=True, timeout=30)


def version(app):
    system = dict(line.split("=", 1) for line in Path("/etc/os-release").read_text().splitlines() if "=" in line)
    return f"{system['PRETTY_NAME']}, {run('rpm', '-qf', app)}".replace('"', "")


def clock(moment):
    if moment is None:
        if State.moved:
            right = time.localtime(State.moved[0] + time.monotonic() - State.moved[1])
            run("sudo", "date", time.strftime("%m%d%H%M%Y.%S", right))
        return
    if not State.moved:
        State.moved = time.time(), time.monotonic()
    run("sudo", "date", f"{moment:%m%d%H%M%Y.%S}")


def password(number, secret, kind):
    """Into the keyring, under the service the app named at its first start."""
    service = json.loads((DATA / "keyring.json").read_text())["service"]
    run("secret-tool", "store", "--label", "Flectar Mail", "service", service, "username", f"{number}:{kind}",
        "target", "default", given=secret)


def start(look):
    State.running = subprocess.Popen([State.app], stdout=open(State.work / "app.txt", "a"), stderr=subprocess.STDOUT,
                                     stdin=subprocess.DEVNULL, env=os.environ | {"FLECTAR_LOOK": look})


def stop():
    if State.running and State.running.poll() is None:
        State.running.terminate()
        try:
            State.running.wait(15)
        except subprocess.TimeoutExpired:
            print("the app had to be ended", flush=True)
            State.running.kill()
            State.running.wait()
        time.sleep(1)
    State.running = None


def finish():
    if sys.exc_info()[0]:
        for log in State.work.glob("*.log"):
            print(f"--- {log.name}", log.read_text(errors="replace")[-4000:], sep="\n", flush=True)
    shutil.rmtree(State.work, ignore_errors=True)


def picture(file, mode):
    with Image.open(file) as found:
        found = found.convert(mode)
    file.unlink()
    return found
