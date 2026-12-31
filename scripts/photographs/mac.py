"""macOS for photograph.py: a screen of high resolution, the desktop, and the
app's window on it.

GitHub's Macs have a small screen of low resolution and a black desktop. The
screen comes from macOS itself, which can add one without hardware (mac-desk.m).
Where macOS leaves its wallpaper off that screen, a window at the desktop's level
shows the same picture file, under every other window.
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

from clearness import broken_edge, without_ground

PICTURES = {"apple": ["looks/apple"], "flectar": [
    "desktop", "frameless/macos", "desktop-green", "desktop-purple", "desktop-teal", "desktop-minimal", "desktop-profiles", "desktop-tabs",
    "desktop-storage", "desktop-calendar", "desktop-contacts", "desktop-files", "desktop-thread"]}
SEEN = (2640, 1600)
DATA = Path.home() / "Library/Application Support/flectar-mail"
CACHE = Path.home() / "Library/Caches/flectar-mail"

# In points, of which each is two pixels wide. The screen is a common laptop's.
SCREEN, WINDOW, PLACE = (1512, 982), (1320, 800), (96, 50)
WALLPAPER = "/System/Library/CoreServices/DefaultDesktop.heic"
ID = "com.flectar.mail"
# The Apple-style look. Without it the app starts in its own look instead.
LIBRARY = "libflectar-mail-look.dylib"
KEYCHAIN = Path.home() / "Library/Keychains/photographs.keychain-db"


class State:
    """What this module keeps from one call to the next."""
    app = work = display = backdrop = look = number = None
    # The screen before the app started.
    empty = None
    # Whether macOS draws no wallpaper of its own on the screen.
    bare = False
    # Whom the keychain lets at the passwords.
    reader = None
    # The right time and the monotonic clock's, from before the clock was set.
    moved = None


def run(*command, must=True):
    result = subprocess.run([str(word) for word in command], capture_output=True, text=True, timeout=60)
    if must and result.returncode:
        sys.exit(f"{' '.join(map(str, command))}: {result.stdout[-400:]}{result.stderr[-800:]}")
    return result.stdout.strip()


def desk(*words):
    return run(State.work / "desk", *words)


def make_desk():
    State.work = Path(tempfile.mkdtemp())
    run("clang", "-fobjc-arc", "-Wall", "-Werror", "-framework", "Cocoa", "-framework", "ImageIO", "-framework", "QuartzCore",
        "-o", State.work / "desk", Path(__file__).with_name("mac-desk.m"))


def keep(*words):
    """Start the part of mac-desk.m that stays, and wait until it is ready."""
    program = subprocess.Popen([State.work / "desk", *map(str, words)], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    atexit.register(program.kill)
    for line in program.stdout:
        print(line.rstrip(), flush=True)
        if line.startswith(("ready", "backdrop")):
            return program
    sys.exit({"screen": "macOS adds no screen of high resolution on this machine, so there are no photographs.",
              "backdrop": "The wallpaper can't be shown, so there are no photographs."}[words[0]])


def prepare(app):
    State.app = app
    make_desk()
    # While the clock is right: before the day of the signature macOS tells nothing of it.
    run("codesign", "--verify", "--deep", "--strict", app)
    signature = subprocess.run(["codesign", "-dvvv", str(app)], capture_output=True, text=True).stderr
    # The first of a name counts: the signer comes before those who vouch for them.
    facts = dict(line.split("=", 1) for line in reversed(signature.splitlines()) if "=" in line)
    team = facts.get("TeamIdentifier", "not set")
    # The signer's programs, or this very one where an ad hoc signature names no one.
    State.reader = f"teamid:{team}" if team != "not set" else f"cdhash:{facts['CDHash'].lower()}"
    # As on a new Mac with a trackpad. GitHub's have the first two on.
    for name in ("reduceTransparency", "reduceMotion"):
        run("defaults", "write", "com.apple.universalaccess", name, "-bool", "false")
    run("defaults", "write", "-g", "AppleShowScrollBars", "WhenScrolling")
    # If the app ends early, no message about it over the next start.
    run("defaults", "write", "com.apple.CrashReporter", "DialogType", "none")
    run("killall", "universalaccessd", "cfprefsd", "Dock", "Finder", "ControlCenter", "SystemUIServer", "WindowManager", must=False)
    time.sleep(4)
    transparency, motion, allowed = desk("settings").split()
    if (transparency, motion) != ("0", "0"):
        sys.exit(f"macOS still reduces transparency ({transparency}) or motion ({motion})")
    if allowed != "1":
        sys.exit("macOS doesn't let this script photograph the screen")
    State.display = keep("screen", *SCREEN)
    time.sleep(3)
    State.bare = not own_wallpaper()
    version = run("defaults", "read", app / "Contents/Info", "CFBundleShortVersionString")
    return (f"macOS {run('sw_vers', '-productVersion')} ({run('sw_vers', '-buildVersion')}) {os.uname().machine},"
            f" Flectar Mail {version}, signed by {facts.get('Authority', 'no one')}")


def own_wallpaper():
    """Whether macOS shows its own wallpaper, once the black that GitHub chose is
    forgotten."""
    shutil.rmtree(Path.home() / "Library/Application Support/com.apple.wallpaper/Store", ignore_errors=True)
    run("killall", "WallpaperAgent", "Dock", must=False)
    for _ in range(5):
        time.sleep(3)
        # Between the menu bar and the Dock, which are bright on black too.
        middle = screen().crop((0, 200, SCREEN[0] * 2, SCREEN[1] * 2 - 300))
        darkest, brightest = middle.convert("L").resize((40, 20)).getextrema()
        # One plain color is no wallpaper of macOS's.
        if brightest > 25 and brightest - darkest > 10:
            return True
    return False


def window():
    return {"width": WINDOW[0], "height": WINDOW[1], "position": list(PLACE)}


def theme(name):
    run("osascript", "-e", 'tell application "System Events" to tell appearance preferences to set dark mode to '
        + ("true" if name == "dark" else "false"))
    time.sleep(2)
    # There is nothing to read while the system is light.
    now = run("defaults", "read", "-g", "AppleInterfaceStyle", must=False)
    if (now == "Dark") != (name == "dark"):
        sys.exit(f"macOS isn't {name}: {now}")
    if State.bare:
        if State.backdrop:
            State.backdrop.kill()
            State.backdrop.wait()
        State.backdrop = keep("backdrop", WALLPAPER)


def runner(signal):
    """GitHub's own programs wait while the clock is wrong. On that day no certificate
    of GitHub's is valid yet, and once a connection of theirs fails for that they don't
    come back. macOS's pkill leaves out the programs it was started from, which these
    are, unless it has `-a`."""
    run("sudo", "pkill", f"-{signal}", "-a", "-f", "Runner[.](Listener|Worker)", must=False)


def clock(moment):
    if moment is None:
        if State.moved:
            right = time.localtime(State.moved[0] + time.monotonic() - State.moved[1])
            try:
                run("sudo", "date", time.strftime("%m%d%H%M%Y.%S", right))
            finally:
                # Paused for good they would end the job without its pictures and its log.
                runner("CONT")
        return
    first = not State.moved
    if first:
        # Before the pause, so that whatever fails after it is followed by the end of it.
        State.moved = time.time(), time.monotonic()
    runner("STOP")
    if first:
        run("sudo", "systemsetup", "-setusingnetworktime", "off", must=False)
    run("sudo", "date", f"{moment:%m%d%H%M%Y.%S}")


def password(number, secret, kind):
    """Into a keychain of its own, the only one the app then sees, under the
    service the app named at its first start."""
    service, account = json.loads((DATA / "keyring.json").read_text())["service"], f"{number}:{kind}"
    if not KEYCHAIN.exists():
        run("security", "create-keychain", "-p", secret, KEYCHAIN)
        # Never locked by itself.
        run("security", "set-keychain-settings", KEYCHAIN)
        run("security", "list-keychains", "-d", "user", "-s", KEYCHAIN)
        run("security", "default-keychain", "-s", KEYCHAIN)
    run("security", "unlock-keychain", "-p", secret, KEYCHAIN)
    run("security", "add-generic-password", "-s", service, "-a", account, "-w", secret, "-A", KEYCHAIN)
    run("security", "set-generic-password-partition-list", "-S", f"apple-tool:,apple:,{State.reader}",
        "-s", service, "-a", account, "-k", secret, KEYCHAIN)


def pid():
    return run("pgrep", "-x", "flectar-mail", must=False).split("\n")[0]


def start(look):
    pointer()
    State.look, State.number = look, None
    State.empty = screen()
    # As a double click starts it.
    run("open", "--env", f"FLECTAR_LOOK={look}", State.app)
    for _ in range(50):
        if pid():
            return
        time.sleep(0.4)
    sys.exit("the app doesn't start")


def stop():
    """As its menu quits it, so that it saves what it has."""
    if not pid():
        return
    run("osascript", "-e", f'tell application id "{ID}" to quit', must=False)
    for _ in range(30):
        if not pid():
            break
        time.sleep(0.3)
    else:
        print("the app had to be ended", flush=True)
        run("killall", "-9", "flectar-mail", must=False)
    time.sleep(1)


def finish():
    for program in (State.backdrop, State.display):
        if program:
            program.kill()
            program.wait()
    if State.work:
        shutil.rmtree(State.work, ignore_errors=True)


def pointer():
    """On the desktop beside the window, where it points at nothing."""
    desk("pointer", SCREEN[0] - 12, SCREEN[1] // 2)


def click(x, y):
    left, top, _, _ = place()
    desk("click", left / 2 + x, top / 2 + y)
    pointer()


def top(x, y):
    left, top, _, _ = place()
    desk("up", left / 2 + x, top / 2 + y)
    pointer()


def choose(file):
    """The dialog takes a path after Shift, Command and G. macOS makes it in a process
    of its own, which can take most of a minute on these machines."""
    rows = [line.split() for line in desk("windows", pid() or 0).splitlines()]
    if not any(number != State.number and float(width) > 400 and float(height) > 200 for number, _, _, _, width, height in rows):
        return False
    time.sleep(5)
    desk("choose", file)
    return True


def escape():
    desk("escape")


def windows():
    """The app's own windows, without its menus: number and place, in points."""
    rows = [line.split() for line in desk("windows", pid()).splitlines()]
    return [(number, [float(value) for value in place]) for number, layer, *place in rows if layer == "0"]


def focus():
    run("osascript", "-e", f'tell application id "{ID}" to activate')
    time.sleep(1)
    pointer()
    found = windows()
    if not found:
        return False
    if (LIBRARY in run("lsof", "-p", pid(), must=False)) != (State.look == "apple"):
        sys.exit(f"the app isn't in the look {State.look}")
    State.number = max(found, key=lambda one: one[1][2])[0]
    return active()


def active():
    if desk("front") != pid():
        return False
    for line in desk("above", State.number).splitlines():
        *place, owner = line.split(maxsplit=5)[1:]
        # The Dock has a window that shows nothing, as large as the screen or as the
        # one the machine had first.
        if owner != "Dock" or any(float(mine) < whole for mine, whole in zip(place[2:], SCREEN)):
            print("over the window:", line, flush=True)
            return False
    return True


def photograph(*how):
    """What macOS's own program for photographs of the screen saves."""
    file = State.work / "photograph.png"
    run("screencapture", "-x", *how, file)
    picture = Image.open(file)
    picture.load()
    file.unlink()
    return picture


def screen():
    """The main screen. macOS leaves the pointer out."""
    return photograph("-m").convert("RGB")


def place():
    x, y, width, height = next(place for number, place in windows() if number == State.number)
    return tuple(round(2 * value) for value in (x, y, x + width, y + height))


def cut(whole, place):
    """The window as the photograph of the screen has it, since glass shows what is
    behind it only there. macOS's photographs of the window alone say how much of each
    pixel it covers. Their colors aren't taken: without the shadow the light line
    around the window is missing, which macOS draws with it."""
    shape = photograph("-o", f"-l{State.number}").convert("RGBA").getchannel("A")
    shadowed = photograph(f"-l{State.number}").convert("RGBA").getchannel("A")
    boxes = [one.point(lambda value: 255 if value == 255 else 0).getbbox() for one in (shape, shadowed)]
    for left, top, right, bottom in boxes:
        if (right - left, bottom - top) != SEEN:
            sys.exit(f"macOS's photograph of the window has it at {(left, top, right, bottom)}, not {SEEN} large")
    window = without_ground(whole.crop(place), State.empty.crop(place), shape.crop(boxes[0]), shadowed.crop(boxes[1]))
    if fault := broken_edge(window):
        sys.exit(f"the window's edge isn't whole: {fault}")
    return window, (0, 0)
