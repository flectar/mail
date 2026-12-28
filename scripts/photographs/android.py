"""An Android phone for photograph.py: Google's emulator on a Linux machine.

APP is the released package. Android runs its arm64 program on this machine by
translating it, so nothing is built and nothing in it is changed.

The phone's display has the size of the iPhone's in the README. Its corners and the
bar at its top are a Pixel 9 Pro's, whose pixels are as small. The bar is Android's
own, on a phone with a full battery, Wi-Fi and a full signal.
"""
import base64
import hashlib
import io
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.request
from pathlib import Path

from PIL import Image, ImageChops, ImageFilter, ImageOps

import demo_mailbox as demo
from iphone import tabs

PICTURES = {"flectar": ["mobile"], "material": ["looks/material-mobile"]}
# 402 x 874 points, at three pixels each.
SEEN = 1206, 2622
DENSITY = 480
SYSTEM = "system-images;android-36;google_apis;x86_64"
NAME = "Photographs"
ID = "com.flectar.mail"
HOME = f"/data/user/0/{ID}"
# The app's folders on the phone, and copies of them here (`refresh`).
COPY = Path(tempfile.mkdtemp())
# Where the emulator keeps its phones. Its tools don't agree on a folder by themselves.
PHONES = Path.home() / ".android/avd"
DATA, CACHE = COPY / "files/data", COPY / "cache"
KEPT = "files/data", "cache/sender-icons"

# What Google's image for the emulator knows of this phone's display: how high the bar
# at its top is, and how far in it starts beside the round corners.
DISPLAY = "com.android.internal.emulation.pixel_9_pro", "com.android.systemui.emulation.pixel_9_pro"
# The shape of the same display, as Android Studio puts it over a screenshot. It is
# Google's, so it is fetched and not part of this repository.
SHAPES = ("https://android.googlesource.com/platform/tools/adt/idea/+/5d24345ed171fc96b128153a9eab80f4ef7013d9/artwork/resources/"
          "device-art-resources/")
SHAPE = "pixel_9_pro"
SHAPE_SHA256 = "c1c2f5575e9c51a68b0e470e769e6058c65b2a7b64c696b0312871b221288c8b"


class State:
    """What this module keeps from one call to the next."""
    emulator = user = look = shape = moment = None
    running = False


def run(*command, must=True, text=True, given=None):
    result = subprocess.run([str(word) for word in command], capture_output=True, text=text, input=given, timeout=300)
    if must and result.returncode:
        sys.exit(f"{' '.join(map(str, command))}: {result.stdout[-400:]!r} {result.stderr[-800:]!r}")
    return result.stdout.strip() if text else result.stdout


def phone(command, **how):
    return run("adb", "shell", command, **how)


def tool(name):
    return Path(os.environ["ANDROID_HOME"]) / name


def boot():
    """Start a new phone."""
    tools = tool("cmdline-tools/latest/bin")
    PHONES.mkdir(parents=True, exist_ok=True)
    os.environ["ANDROID_AVD_HOME"] = str(PHONES)
    run(tools / "avdmanager", "create", "avd", "--force", "--name", NAME, "--package", SYSTEM, given="no\n")
    width, height = SEEN
    config = PHONES / f"{NAME}.avd/config.ini"
    mine = {"hw.lcd.width": width, "hw.lcd.height": height, "hw.lcd.density": DENSITY, "skin.name": f"{width}x{height}",
            "skin.path": "_no_skin", "hw.ramSize": 4096, "hw.cpu.ncore": 4, "hw.keyboard": "yes",
            "hw.initialOrientation": "landscape" if width > height else "portrait",
            "disk.dataPartition.size": "6G"}
    lines = [line for line in config.read_text().splitlines() if line.split("=")[0].strip() not in mine]
    config.write_text("\n".join([*lines, *(f"{key}={value}" for key, value in mine.items())]) + "\n")
    State.emulator = subprocess.Popen(
        [tool("emulator/emulator"), "-avd", NAME, "-no-window", "-no-audio", "-no-boot-anim", "-no-snapshot",
         "-gpu", "swiftshader_indirect", "-timezone", "UTC"], stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT)
    run("adb", "wait-for-device")
    end = time.monotonic() + 290
    while phone("getprop sys.boot_completed", must=False) != "1":
        if time.monotonic() > end or State.emulator.poll() is not None:
            sys.exit("the emulator doesn't start")
        time.sleep(2)
    # Google's image without the store lets its owner in everywhere.
    # The connection may break off for a moment after the start.
    while phone("id -u", must=False) != "0":
        if time.monotonic() > end:
            sys.exit("the emulator doesn't let its owner in")
        run("adb", "root", must=False)
        time.sleep(3)
    phone("setenforce 0")
    # The bar at the bottom as on a new phone, for gestures.
    phone("cmd overlay enable-exclusive --category com.android.internal.systemui.navbar.gestural")
    for name in DISPLAY:
        phone(f"cmd overlay enable --user 0 {name}")
    time.sleep(10)


def prepare(app):
    State.shape = shape()
    boot()
    if screen().size != SEEN:
        sys.exit(f"the display is {screen().size}")
    # The clock's day would make the check of the network fail.
    for setting in ("global captive_portal_mode 0", "global auto_time 0", "global heads_up_notifications_enabled 0",
                    "global hide_error_dialogs 1"):
        phone(f"settings put {setting}")
    phone("svc wifi disable; svc wifi enable; dumpsys battery unplug; dumpsys battery set level 100")
    phone("svc power stayon true; locksettings set-disabled true; wm dismiss-keyguard")
    run("adb", "emu", "gsm", "signal-profile", "4")
    run("adb", "install", "--abi", "arm64-v8a", app)
    # The app would otherwise ask for it in front of the list.
    phone(f"pm grant {ID} android.permission.POST_NOTIFICATIONS")
    run("adb", "reverse", f"tcp:{demo.PORT}", f"tcp:{demo.PORT}")
    State.user = phone(f"stat -c %u {HOME}")
    passwords()
    version = re.search(r"versionName=(\S+)", phone(f"dumpsys package {ID}"))[1]
    system = phone("getprop ro.build.version.release; getprop ro.build.id; getprop ro.product.cpu.abilist").split()
    return f"Android {' '.join(system)}, {SEEN}, Flectar Mail {version}"


def passwords():
    """Leave the demo accounts' made-up password where the app keeps its own:
    locked with a key of Android's that only the app's user can use
    (android-helper.java)."""
    platform = max(tool("platforms").glob("android-*/android.jar"))
    dexer = max(tool("build-tools").glob("*/d8"))
    with tempfile.TemporaryDirectory() as folder:
        source = Path(folder) / "Helper.java"
        shutil.copy(Path(__file__).with_name("android-helper.java"), source)
        run("javac", "--release", "11", "-cp", platform, "-d", folder, source)
        run(dexer, "--min-api", "30", "--lib", platform, "--output", f"{folder}/helper.jar", *Path(folder).glob("*.class"))
        run("adb", "push", f"{folder}/helper.jar", "/data/local/tmp/helper.jar")
    said = phone(f"CLASSPATH=/data/local/tmp/helper.jar app_process / Helper {State.user} {demo.PASSWORD} {len(demo.ACCOUNTS)}")
    if not said.startswith("{"):
        sys.exit(f"the helper said: {said}")
    folder = f"{HOME}/files/credentials"
    phone(f"mkdir -p {folder} && cat > {folder}/credentials-v1.json && chmod 600 {folder}/credentials-v1.json"
          f" && chown -R {State.user}:{State.user} {HOME}/files", given=said)


def refresh():
    """Copy the app's folders here."""
    packed = run("adb", "exec-out", f"cd {HOME} && tar -c {' '.join(KEPT)} 2>/dev/null", must=False, text=False)
    for name in KEPT:
        shutil.rmtree(COPY / name, ignore_errors=True)
    try:
        with tarfile.open(fileobj=io.BytesIO(packed)) as archive:
            archive.extractall(COPY, filter="data")
    except tarfile.TarError:
        pass  # The app was still writing, or has no folders yet.


def replace():
    """Put the copies in the place of the app's folders."""
    here = [name for name in KEPT if (COPY / name).exists()]
    with tempfile.TemporaryDirectory() as folder:
        packed = Path(folder) / "kept.tar"
        with tarfile.open(packed, "w") as archive:
            for name in here:
                archive.add(COPY / name, name)
        run("adb", "push", packed, "/data/local/tmp/kept.tar")
    phone(f"cd {HOME} && rm -rf {KEPT[0]} {' '.join(here)} && tar -xpf /data/local/tmp/kept.tar"
          f" && chown -R {State.user}:{State.user} files cache")


def full():
    """Whether the phone receives as well as it can."""
    return "4" in re.findall(r"level ?= ?(\d)", phone("dumpsys telephony.registry | grep mSignalStrength=", must=False), re.IGNORECASE)


def signal():
    """Wait for it. The emulator's signal comes and goes, and the phone hears late of
    what it is told."""
    end = time.monotonic() + 300
    while not full():
        if time.monotonic() > end:
            sys.exit("the phone's signal isn't full")
        run("adb", "emu", "gsm", "signal-profile", "4")
        time.sleep(5)


def window():
    return {}


def theme(name):
    phone(f"cmd uimode night {'yes' if name == 'dark' else 'no'}")
    now = phone("cmd uimode night")
    if not now.endswith("yes" if name == "dark" else "no"):
        sys.exit(f"Android isn't {name}: {now}")


def clock(moment):
    """The phone's own. The machine's stays as it is."""
    State.moment = moment
    if moment:
        phone(f"date {moment:%m%d%H%M%Y.%S}")


def password(number, secret, kind):
    """The phone has them all since `prepare`."""


def start(look):
    DATA.mkdir(parents=True, exist_ok=True)
    # What Settings writes when somebody chooses a look.
    (DATA / "look.json").write_text(f'{{"look":"{look}"}}\n')
    (DATA / "look.guard").unlink(missing_ok=True)
    replace()
    phone("logcat -c", must=False)
    State.look, State.running = look, True
    # The name of the app's entry among the phone's apps.
    phone(f"am start -W -n {ID}/.IconOrange")


def stop():
    if State.running:
        phone(f"am force-stop {ID}", must=False)
        State.running = False
        time.sleep(1)
        refresh()


def focus():
    """Without the Material-style look the app starts in its own instead."""
    if f'"{State.look}"' not in phone(f"cat {HOME}/files/data/look.json") or "didn't load" in phone("logcat -d -s flectar-mail"):
        sys.exit(f"the app started without the look {State.look}")
    signal()
    # That may have taken longer than the minute.
    clock(State.moment)
    phone("cmd statusbar collapse; cmd statusbar send-disable-flag notification-icons")
    return active()


def active():
    return any(ID in line for line in phone("dumpsys window").splitlines() if "mCurrentFocus=" in line)


def screen():
    with Image.open(io.BytesIO(run("adb", "exec-out", "screencap -p", text=False))) as picture:
        return picture.convert("RGB")


def place():
    return 0, 0, *SEEN


def shape():
    """How opaque each pixel of the display is: clear outside of its corners."""
    with urllib.request.urlopen(f"{SHAPES}{SHAPE}/mask.webp?format=TEXT", timeout=60) as answer:
        packed = base64.b64decode(answer.read())
    if hashlib.sha256(packed).hexdigest() != SHAPE_SHA256:
        sys.exit("the shape of the display isn't the one this script names")
    with Image.open(io.BytesIO(packed)) as mask:
        mask = mask.convert("RGBA").getchannel("A")
    opaque, edge = Image.new("L", SEEN, 255), 260
    for right in (False, True):
        for low in (False, True):
            corner = mask.crop((mask.width - edge if right else 0, mask.height - edge if low else 0,
                                mask.width if right else edge, mask.height if low else edge))
            corner = ImageOps.mirror(corner) if right else corner
            rows = []
            for y in range(edge):
                row, outside = [], False
                # From the middle outwards. What the frame covers whole ends the
                # display, and past the frame the mask is clear again.
                for x in reversed(range(edge)):
                    covered = corner.getpixel((x, y))
                    outside = outside or covered == 255
                    row.append(0 if outside else 255 - covered)
                rows += reversed(row)
            corner = Image.new("L", (edge, edge))
            corner.putdata(rows)
            corner = ImageOps.mirror(corner) if right else corner
            opaque.paste(corner, (SEEN[0] - edge if right else 0, SEEN[1] - edge if low else 0))
    # Its outline goes in steps of whole pixels. This makes them smooth where they are.
    soft = ImageOps.expand(opaque, 4, 255).filter(ImageFilter.GaussianBlur(0.7))
    soft = soft.crop((4, 4, 4 + SEEN[0], 4 + SEEN[1]))
    # Only the pixels beside the outline take part.
    return ImageChops.darker(soft, opaque.filter(ImageFilter.MaxFilter(3)))


def cut(whole, place):
    """All of the screen, with the corners of a phone's. The bar at the top is as it
    should be if the clock and the signal still are."""
    if not full() or phone("date +%H%M") != f"{State.moment:%H%M}":
        return None, None
    whole = whole.convert("RGBA")
    whole.putalpha(State.shape)
    return whole, None


def finish():
    if State.emulator:
        run("adb", "emu", "kill", must=False)
    shutil.rmtree(COPY, ignore_errors=True)
