"""An iPad for photograph.py: iphone.py with another device. It stands upright, and
its screen is wide enough for the app to show what it shows on a computer.
"""
import shutil
import sys
import time

import iphone
import mac
from iphone import active, clock, cut, focus, password, place, screen, start, stop, theme, window  # noqa: F401

PICTURES = {"flectar": ["ipad", "ipad-agenda"]}
iphone.KIND = r"iPad Air 13-inch \(M(\d+)\)"
# A piece of the column with the folders or the calendars, in points. What is beside the
# column comes there once it is folded away. The clock and the button aren't in it.
COLUMN = 70, 400, 270, 600


def prepare(app):
    global DATA, CACHE, SEEN
    said = iphone.prepare(app)
    DATA, CACHE, SEEN = iphone.DATA, iphone.CACHE, iphone.SEEN
    # A finger touches the iPad where the pointer clicks in the simulator's window.
    mac.make_desk()
    iphone.run("defaults", "write", "com.apple.iphonesimulator", "ShowChrome", "-bool", "false")
    iphone.run("open", "-a", "Simulator", "--args", "-CurrentDeviceUDID", iphone.State.device)
    return said


def shown():
    """Where the simulator's window has the iPad's screen, which fills its width down
    to its lower edge, and how large a point of the iPad is there."""
    process = iphone.run("pgrep", "-x", "Simulator", must=False).split("\n")[0]
    for line in mac.desk("windows", process).splitlines() if process else []:
        print("the simulator's window:", line, flush=True)
        _, layer, x, y, width, height = map(float, line.split())
        size = 2 * width / SEEN[0]
        title = height - size * SEEN[1] / 2
        if layer == 0 and 20 <= title <= 60:
            return x, y + title, size
    return None


def column():
    return screen().crop([2 * edge for edge in COLUMN])


def click(x, y):
    """Press the button that folds the column away."""
    for _ in range(30):
        if found := shown():
            break
        time.sleep(2)
    else:
        sys.exit("the simulator shows no iPad")
    before = column()
    left, top, size = found
    iphone.run("open", "-a", "Simulator")
    time.sleep(1)
    mac.desk("click", left + size * x, top + size * y)
    time.sleep(3)
    if column() == before:
        sys.exit(f"the column is still there after the press on the iPad at {x}, {y}")


def finish():
    iphone.run("killall", "Simulator", must=False)
    iphone.finish()
    if mac.State.work:
        shutil.rmtree(mac.State.work, ignore_errors=True)
