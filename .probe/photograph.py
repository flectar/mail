"""Photographs the released app on a Mac, as people see it. Usage:
photograph.py APP PICTURES OUT

macOS takes every photograph, from its screen: the app with its own signature,
macOS's own wallpaper behind it and nothing in between. Only the desktop around
the window is cut away, along the outline macOS gives the window.
A Mac of its own is needed, such as GitHub's: the app's store, the keychain in
use, the clock and the main screen are changed.
"""
import json, os, shutil, sqlite3, subprocess, sys, threading, time
from pathlib import Path
from PIL import Image
import demo_mailbox as demo

APP, PICTURES, OUT = Path(sys.argv[1]).resolve(), Path(sys.argv[2]), Path(sys.argv[3]).resolve()
DESK = Path("desk").resolve()
DATA = Path.home() / "Library/Application Support/flectar-mail"
CACHE = Path.home() / "Library/Caches/flectar-mail"
STORE = DATA / "flectar-mail.db"
SCREEN, SIZE, PLACE = (1512, 982), (1320, 800), (96, 50)
# Read while the clock is right: before the day of the signature macOS tells nothing of it.
SIGNED = subprocess.run(["codesign", "-dvvv", str(APP)], capture_output=True, text=True).stderr
FACTS = dict(line.split("=", 1) for line in SIGNED.splitlines() if "=" in line)
# Whom the keychain lets at the passwords: the signer's programs, or this very
# program where an ad hoc signature names no one.
TEAM = FACTS.get("TeamIdentifier", "not set")
WHO = f"teamid:{TEAM}" if TEAM != "not set" else f"cdhash:{FACTS['CDHash'].lower()}"
WALLPAPER = "/System/Library/CoreServices/DefaultDesktop.heic"
BACKDROP = False
T0 = time.monotonic()


def say(*words):
    print(f"{time.monotonic() - T0:6.1f}", *words, flush=True)


def run(*command, must=True, timeout=60):
    result = subprocess.run([str(c) for c in command], capture_output=True, text=True, timeout=timeout)
    if must and result.returncode:
        raise SystemExit(f"{' '.join(map(str, command))}: {result.returncode} {result.stdout[-400:]}{result.stderr[-800:]}")
    return result.stdout.strip()


def until(what, seconds, name):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        try:
            if what():
                return say(name)
        except sqlite3.Error:
            pass
        time.sleep(0.4)
    raise SystemExit(f"never happened: {name}")


def screen():
    """The high-resolution screen, there for as long as this script runs."""
    global SCREEN, SIZE, PLACE
    program = subprocess.Popen([DESK, "screen", *map(str, SCREEN)], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    ready = threading.Event()

    def listen():
        for line in program.stdout:
            say("screen:", line.rstrip())
            if line.startswith("ready"):
                ready.set()
    threading.Thread(target=listen, daemon=True).start()
    if not ready.wait(40):
        # What this Mac has by itself, never enlarged.
        program.terminate()
        SCREEN = tuple(int(v) for v in run(DESK, "size").split())
        SIZE, PLACE = (min(1320, SCREEN[0] - 24), min(800, SCREEN[1] - 60)), (12, 36)
        say("NO high-resolution screen, so the pictures are 1x:", SCREEN, SIZE)
    time.sleep(3)
    wallpaper()
    return program


def wallpaper():
    """macOS's own wallpaper. GitHub's machines are set to plain black, so what
    was chosen there is forgotten first, as on a new Mac."""
    global BACKDROP
    store = Path.home() / "Library/Application Support/com.apple.wallpaper/Store"
    say("wallpaper store:", [str(f.relative_to(store)) for f in store.rglob("*")] if store.exists() else "none")
    shutil.rmtree(store, ignore_errors=True)
    run("killall", "WallpaperAgent", "Dock", must=False)
    still = OUT / "wallpaper.png"
    for _ in range(5):
        time.sleep(3)
        run("screencapture", "-x", "-m", still)
        light = Image.open(still).convert("L").resize((40, 26)).crop((0, 3, 40, 26)).getextrema()
        say("macOS's wallpaper:", light)
        if light[1] > 25:
            return
    BACKDROP = True


def backdrop():
    """The same picture file in a window at the desktop's level, under all
    others, where macOS doesn't draw its wallpaper on this screen itself."""
    global BACKDROP
    if BACKDROP is False:
        return
    if BACKDROP is not True:
        BACKDROP.terminate()
        BACKDROP.wait()
    BACKDROP = subprocess.Popen([DESK, "backdrop", WALLPAPER], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    line = BACKDROP.stdout.readline().strip()
    say(line)
    if not line.startswith("backdrop"):
        raise SystemExit("the wallpaper isn't shown")


def dark(on):
    run("osascript", "-e", f'tell application "System Events" to tell appearance preferences to set dark mode to {str(on).lower()}')


def pid():
    return run("pgrep", "-x", "flectar-mail", must=False).split("\n")[0]


def start():
    run("open", APP)
    until(pid, 20, "the app runs")


def stop():
    """Quits it as its menu does, so that it saves what it has."""
    if pid():
        run("osascript", "-e", 'tell application id "com.flectar.mail" to quit', must=False)
        end = time.monotonic() + 10
        while pid() and time.monotonic() < end:
            time.sleep(0.3)
        if pid():
            say("the app had to be ended")
            run("killall", "-9", "flectar-mail", must=False)
            time.sleep(1)


def keychain(service):
    """The made-up passwords, in a keychain of their own that the app may read."""
    chain = Path.home() / "Library/Keychains/demo.keychain-db"
    if not chain.exists():
        run("security", "create-keychain", "-p", demo.PASSWORD, chain)
        run("security", "set-keychain-settings", chain)
        run("security", "list-keychains", "-d", "user", "-s", chain)
        run("security", "default-keychain", "-s", chain)
    run("security", "unlock-keychain", "-p", demo.PASSWORD, chain)
    for number in range(1, len(demo.ACCOUNTS) + 1):
        name = f"{number}:password"
        run("security", "add-generic-password", "-s", service, "-a", name, "-w", demo.PASSWORD, "-A", chain)
        run("security", "set-generic-password-partition-list", "-S", f"apple-tool:,apple:,{WHO}",
            "-s", service, "-a", name, "-k", demo.PASSWORD, chain)


def fresh(count):
    """The app's own first start, then both accounts, then all their mail fetched."""
    stop()
    shutil.rmtree(DATA, ignore_errors=True)
    start()
    until(lambda: demo.ask(STORE, "SELECT 1 FROM labels"), 40, "the app made its store")
    time.sleep(2)
    stop()
    demo.add_accounts(STORE)
    con = sqlite3.connect(STORE)
    con.execute("INSERT OR REPLACE INTO app_settings VALUES ('settings', ?)", (json.dumps(demo.SETTINGS),))
    con.commit()
    con.close()
    keychain(json.loads((DATA / "keyring.json").read_text())["service"])
    start()
    until(lambda: demo.fetched(STORE, count), 60, "the app fetched its mail")
    time.sleep(5)
    state = demo.ask(STORE, "SELECT name, sync_state, sync_error FROM accounts")
    say(state)
    if any(row[1] != "idle" or row[2] for row in state):
        raise SystemExit("an account isn't well")


def cut(whole, window, place, name):
    """The window out of the photograph of the screen: its pixels as they are,
    with the outline (the alpha) that macOS's photograph of the window has."""
    picture, outline = Image.open(whole), Image.open(window).convert("RGBA").getchannel("A")
    scale = picture.width // SCREEN[0]
    x, y, w, h = (round(v * scale) for v in place)
    if outline.size != (w, h):
        raise SystemExit(f"the window's photograph is {outline.size}, not {(w, h)}")
    part = picture.convert("RGB").crop((x, y, x + w, y + h))
    part.putalpha(outline)
    part.save(OUT / name, icc_profile=picture.info.get("icc_profile"))
    say(name, part.size, "at", f"{scale}x")


def still(place):
    """Waits until the window stands still, so that its scroll bars, which the
    app shows at the start, have faded."""
    now, scale = OUT / "now.png", 2 if SCREEN[0] == 1512 else 1
    x, y, w, h = (round(v * scale) for v in place)
    before, same, begun = None, 0, time.monotonic()
    while time.monotonic() - begun < 45:
        run("screencapture", "-x", "-m", now)
        picture = Image.open(now).convert("RGB").crop((x, y, x + w, y + h)).tobytes()
        same = same + 1 if picture == before else 0
        before = picture
        if same >= 4:
            break
        time.sleep(1.2)
    say("stands still" if same >= 4 else "NEVER stood still", f"after {time.monotonic() - begun:.0f} s")
    now.unlink()


def bars(picture, look):
    """The colors where the scroll bars of the sidebar and the list are, each
    beside the one right next to it."""
    scale = picture.width // SIZE[0]
    at = lambda x, y: "%02x%02x%02x" % picture.convert("RGB").getpixel((round(x * scale), round(y * scale)))
    spots = [(226, 231, 300), (613, 619, 500)] if look == "apple" else [(281, 284, 300), (659, 663, 300)]
    say("scroll bars", [(at(a, y), at(b, y)) for a, b, y in spots])


def photographs(look, theme):
    """A start of its own, in the appearance the system has by then."""
    stop()
    dark(theme == "dark")
    time.sleep(1)
    backdrop()
    (DATA / "look.json").write_text(json.dumps({"look": look}))
    (DATA / "tabs.json").write_text(json.dumps(demo.tabs(STORE)))
    (DATA / "windows.json").write_text(json.dumps({"main": {"width": SIZE[0], "height": SIZE[1], "position": PLACE}}))
    # Beside the window, where it points at nothing.
    run(DESK, "pointer", SCREEN[0] - 12, SCREEN[1] // 2)
    start()
    time.sleep(9)
    run("osascript", "-e", 'tell application id "com.flectar.mail" to activate')
    time.sleep(1)
    rows = [line.split() for line in run(DESK, "windows", pid()).splitlines()]
    say(look, theme, rows)
    number, _, *place = next(row for row in rows if row[1] == "0" and float(row[4]) > 600)
    still([float(v) for v in place])
    whole, window = OUT / f"screen-{look}-{theme}.png", OUT / f"outline-{look}-{theme}.png"
    run("screencapture", "-x", "-m", whole)
    run("screencapture", "-x", "-o", f"-l{number}", window)
    cut(whole, window, [float(v) for v in place], f"{look}-{theme}.png")
    bars(Image.open(OUT / f"{look}-{theme}.png"), look)


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    say(run("sw_vers"))
    say(SIGNED)
    say(run("spctl", "-a", "-vv", APP, must=False))
    # As on a Mac with a trackpad. This one has neither that nor a mouse.
    run("defaults", "write", "-g", "AppleShowScrollBars", "WhenScrolling")
    box, display = demo.Mailbox(PICTURES, OUT / "imap.log"), screen()
    began, offset = time.time(), None
    try:
        box.start()
        # First with the right time: the icons come over the network, whose
        # certificates are newer than the demo's week.
        fresh(box.count)
        icons = CACHE / "sender-icons"
        until(lambda: len(list(icons.iterdir())) >= 7, 30, "the senders' icons are there")
        time.sleep(3)
        stop()
        before = time.monotonic()
        began = time.time()
        run("sudo", "systemsetup", "-setusingnetworktime", "off", must=False)
        run("sudo", "date", f"{demo.TODAY:%m%d%H%M%Y}")
        offset = before
        for icon in icons.iterdir():
            os.utime(icon)
        fresh(box.count)
        stop()
        demo.snooze(STORE)
        for look in ("apple", "flectar"):
            for theme in ("light", "dark"):
                photographs(look, theme)
    except BaseException:
        run("screencapture", "-x", OUT / "failed.png", must=False)
        raise
    finally:
        stop()
        if offset is not None:
            right = time.localtime(began + time.monotonic() - offset + 1)
            run("sudo", "date", time.strftime("%m%d%H%M%Y.%S", right), must=False)
            run("sudo", "sntp", "-sS", "time.apple.com", must=False)
        box.stop()
        display.terminate()
        if BACKDROP not in (True, False):
            BACKDROP.terminate()


main()
