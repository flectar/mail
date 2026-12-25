"""Photographs the app in Apple's iPhone simulator. Usage:
photograph_phone.py DEVICE APP SEED PICTURES OUT

DEVICE is a simulator that has started. simctl takes the photographs, whole and
as they are. SEED is the small app that lays the made-up passwords into the
simulator's keychain, under the app's own name.
"""
import sys; sys.path.insert(0, __import__("os").path.dirname(__import__("os").path.dirname(__import__("os").path.abspath(__file__))))
import json, os, sqlite3, subprocess, sys, time
from pathlib import Path
import demo_mailbox as demo

DEVICE, APP, SEED = sys.argv[1:4]
PICTURES, OUT = Path(sys.argv[4]), Path(sys.argv[5]).resolve()
ID = "com.flectar.mail"
T0 = time.monotonic()


def say(*words):
    print(f"{time.monotonic() - T0:6.1f}", *words, flush=True)


def run(*command, must=True):
    result = subprocess.run([str(c) for c in command], capture_output=True, text=True, timeout=120)
    if must and result.returncode:
        raise SystemExit(f"{' '.join(map(str, command))}: {result.returncode} {result.stdout[-400:]}{result.stderr[-800:]}")
    return result.stdout.strip()


def phone(*command, must=True):
    return run("xcrun", "simctl", command[0], DEVICE, *command[1:], must=must)


def until(what, seconds, name):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        try:
            if what():
                return say(name)
        except (sqlite3.Error, OSError):
            pass
        time.sleep(0.4)
    raise SystemExit(f"never happened: {name}")


def home():
    return Path(phone("get_app_container", ID, "data"))


def start():
    say("started", phone("launch", ID))


def stop():
    phone("terminate", ID, must=False)
    time.sleep(1)


def well(store):
    state = demo.ask(store, "SELECT name, sync_state, sync_error FROM accounts")
    say(state)
    if any(row[1] != "idle" or row[2] for row in state):
        raise SystemExit("an account isn't well")


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    box = demo.Mailbox(PICTURES, OUT / "imap.log")
    box.start()
    began, offset = time.time(), None
    try:
        phone("install", SEED)
        phone("launch", ID)
        seeded = home() / "Documents/seeded.txt"
        until(seeded.exists, 20, "the passwords are laid in")
        say("the keychain said", seeded.read_text())
        stop()
        phone("install", APP)
        data = home() / "Library/Application Support/Flectar"
        icons = home() / "Library/Caches/Flectar/sender-icons"
        store = data / "flectar-mail.db"
        start()
        until(lambda: demo.ask(store, "SELECT 1 FROM labels"), 60, "the app made its store")
        time.sleep(2)
        stop()
        demo.add_accounts(store)
        con = sqlite3.connect(store)
        # As after "Don't Allow": the phone's question would stand before the list.
        con.execute("INSERT OR REPLACE INTO app_settings VALUES ('settings', ?)",
                    (json.dumps({**demo.SETTINGS, "notificationsEnabled": False}),))
        con.commit()
        con.close()
        (data / "look.json").write_text(json.dumps({"look": "apple"}))
        # First with the right time, for the icons' sites have newer certificates.
        start()
        try:
            until(lambda: demo.fetched(store, box.count), 90, "the app fetched its mail")
        finally:
            say(demo.ask(store, "SELECT name, sync_state, sync_error FROM accounts"))
        until(lambda: len(list(icons.iterdir())) >= 7, 40, "the senders' icons are there")
        time.sleep(4)
        well(store)
        stop()
        offset, began = time.monotonic(), time.time()
        run("sudo", "systemsetup", "-setusingnetworktime", "off", must=False)
        for icon in icons.iterdir():
            os.utime(icon, (demo.TODAY.timestamp(),) * 2)
        demo.snooze(store)
        kept = demo.tabs(store)
        # The phone shows the list and says how many tabs are open.
        kept["tabs"][0]["location"].pop("conversation")
        for theme in ("light", "dark"):
            stop()
            run("sudo", "date", f"{demo.TODAY:%m%d%H%M%Y}")
            phone("ui", "appearance", theme)
            (data / "tabs.json").write_text(json.dumps(kept))
            start()
            time.sleep(12)
            phone("io", "screenshot", "--type=png", OUT / f"apple-mobile-{theme}.png")
            say("photograph", theme)
            well(store)
    except BaseException:
        phone("io", "screenshot", OUT / "failed.png", must=False)
        raise
    finally:
        if offset is not None:
            run("sudo", "date", time.strftime("%m%d%H%M%Y.%S", time.localtime(began + time.monotonic() - offset + 1)), must=False)
        box.stop()


main()
