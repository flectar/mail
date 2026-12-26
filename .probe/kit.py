"""What the photographs and the tests of the built app share."""
import json, os, queue, re, shutil, sqlite3, subprocess, sys, threading, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = Path(os.environ.get("OUT", "out")).resolve()
SHOTS = OUT / "shots"
SHOTS.mkdir(parents=True, exist_ok=True)
HELP = OUT.parent / "helper"
SEED = OUT.parent / "bench.db"
DATA = Path.home() / "Library/Application Support/flectar-mail"
# The window, in points from the screen's top left.
X, Y, W, H = 10, 36, 1000, 660
T0 = time.monotonic()


def run(*command, check=False, **more):
    result = subprocess.run([str(c) for c in command], capture_output=True, text=True, timeout=more.pop("timeout", 60), **more)
    if check and result.returncode:
        print(" ".join(map(str, command)), "->", result.returncode, result.stderr[-600:], flush=True)
    return (result.stdout + (result.stderr if check else "")).strip()


def tool(*command, check=True):
    return run(HELP, *command, check=check)


def say(*words):
    print(f"{time.monotonic() - T0:6.1f}", *words, flush=True)


def verdict(good, name, *words):
    say("OK  " if good else "NO  ", name, *words)
    return good


def defaults(domain, key, *value):
    if value:
        run("defaults", "write", domain, key, *value, check=True)
    else:
        run("defaults", "delete", domain, key)


def access(key, on):
    """A switch of System Settings > Accessibility."""
    defaults("com.apple.universalaccess", key, "-bool", "true" if on else "false")
    run("killall", "universalaccessd")
    time.sleep(2.5)


def dark(on):
    run("osascript", "-e", "tell application \"System Events\" to tell appearance preferences"
        f" to set dark mode to {str(on).lower()}", check=True)
    time.sleep(1.6)


def shot(name, x=X - 10, y=Y - 10, w=W + 20, h=H + 20):
    x, y = max(0, x), max(0, y)
    run("screencapture", "-x", "-t", "png", "-R", f"{x},{y},{w},{h}", SHOTS / f"{name}.png", check=True)


def screen(name):
    run("screencapture", "-x", "-t", "png", SHOTS / f"{name}.png", check=True)


def stop_all():
    """No copy of the app runs, whoever started it."""
    if run("pgrep", "-x", "flectar-mail"):
        run("killall", "-9", "flectar-mail")
        time.sleep(0.8)


class App:
    def __init__(self, bundle, wait=1.2, look="apple", **env):
        stop_all()
        self.lines, self.output = queue.Queue(), []
        self.process = subprocess.Popen([str(bundle / "Contents/MacOS/flectar-mail")], stdin=subprocess.DEVNULL,
                                        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, errors="replace",
                                        env=dict(os.environ, FLECTAR_STARTUP_METRICS="1", FLECTAR_LOOK=look, **env))
        self.pid = self.process.pid
        threading.Thread(target=self.read, daemon=True).start()
        end = time.monotonic() + 60
        while time.monotonic() < end:
            try:
                line = self.lines.get(timeout=1)
            except queue.Empty:
                if self.process.poll() is not None:
                    break
                continue
            self.output.append(line)
            if "core_ready_frame" in line:
                time.sleep(wait)
                return
        say("NOT READY", self.process.poll(), "".join(self.output)[-3000:])

    def read(self):
        for line in self.process.stderr:
            self.lines.put(line)

    def place(self, x=X, y=Y, w=W, h=H):
        self.front()
        say("window", tool("place", self.pid, x, y, w, h))
        time.sleep(0.8)

    def front(self):
        tool("front", self.pid)
        time.sleep(0.5)

    def alive(self):
        return self.process.poll() is None

    def ended(self, within=15):
        """How long it takes to end, or None."""
        start = time.monotonic()
        while time.monotonic() - start < within:
            if not self.alive():
                return round(time.monotonic() - start, 2)
            time.sleep(0.05)
        return None

    def use(self, name, *role, wait=0.8):
        """Press a control by its name, through accessibility. A label takes a press too and
        does nothing, so name the role where one has the same words."""
        answer = tool("use", self.pid, name, *role, check=False)
        time.sleep(wait)
        return answer.startswith("used 0")

    def has(self, name, *role):
        answer = tool("find", self.pid, name, *role, check=False)
        return "" if answer.startswith("not found") else answer

    def memory(self):
        text = run("footprint", "-p", self.pid)
        return next((line.strip() for line in text.splitlines() if "Footprint" in line or "footprint:" in line), text[:200])

    def stop(self, log):
        while not self.lines.empty():
            self.output.append(self.lines.get())
        (OUT / log).write_text("".join(self.output))
        if self.alive():
            self.process.terminate()
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.kill()


def finder(*frame, wait=0.9):
    """Finder comes to the front with its window at a place."""
    run("open", "-a", "Finder")
    time.sleep(0.6)
    copies = run("pgrep", "-x", "Finder").split()
    if copies:
        tool("place", copies[0], *(frame or (592, 470, 420, 290)))
    time.sleep(wait)


def back():
    """Another app comes to the front, over the lower right of ours."""
    finder()


def front_window(app):
    """The frame of the app's window that is in front of its others."""
    found = re.search(r"^0 (\S+) (\S+) (\S+) (\S+)", tool("layers", app.pid), re.M)
    return tuple(map(float, found.groups())) if found else None


def last_row(app):
    """The middle of the open menu's last row, for a system that doesn't say what the menu has."""
    x, y, w, h = menus_open(app)[0]
    return x + w / 2, y + h - 17


def empty():
    """No profile at all, as at the first start. Only this machine's own is ever there."""
    stop_all()
    shutil.rmtree(DATA, ignore_errors=True)


def seed(**settings):
    stop_all()
    DATA.mkdir(parents=True, exist_ok=True)
    for old in DATA.glob("flectar-mail.db*"):
        old.unlink()
    for old in ("windows.json", "tabs.json"):
        (DATA / old).unlink(missing_ok=True)
    shutil.copy(SEED, DATA / "flectar-mail.db")
    con = sqlite3.connect(DATA / "flectar-mail.db")
    # The window's red button hides it, so one copy of the app does it all.
    values = {"undoSendSeconds": 10, "theme": "system", "keepRunningOnClose": True}
    values.update(settings)
    con.execute("INSERT OR REPLACE INTO app_settings (key, value) VALUES ('settings', ?)", (json.dumps(values),))
    con.commit()
    con.close()


def ask(sql, *values):
    con = sqlite3.connect(f"file:{DATA / 'flectar-mail.db'}?mode=ro", uri=True, timeout=5)
    try:
        return con.execute(sql, values).fetchall()
    finally:
        con.close()


def drafts():
    return [row[0] for row in ask("select subject from messages where is_draft = 1")]


def renderer(mode):
    DATA.mkdir(parents=True, exist_ok=True)
    (DATA / "renderer.json").write_text(json.dumps({"renderer": mode}) + "\n")


def click(x, y, wait=0.8, how="click"):
    tool(how, X + x, Y + y)
    time.sleep(wait)


def frame_of(app, name, *role, within=5):
    """A control's frame, found by its name. A copy of the app that was never asked before
    first answers with AppKit's own buttons alone."""
    end = time.monotonic() + within
    while True:
        found = re.search(r"\((-?[\d.]+), (-?[\d.]+), ([\d.]+), ([\d.]+)\)", app.has(name, *role))
        if found:
            return tuple(map(float, found.groups()))
        if time.monotonic() > end:
            say("not on screen:", name)
            return None
        time.sleep(0.4)


def text_of(app, name):
    """What a text field has, without a word that isn't finished."""
    found = app.has(name, "AXTextField") or app.has(name, "AXTextArea")
    parts = re.search(r'\["(.*)"\]\s*$', found, re.S)
    return parts.group(1).split('", "', 2)[2] if parts else None


def point(app, name, *role, within=5):
    """The middle of a control."""
    frame = frame_of(app, name, *role, within=within)
    return frame and (frame[0] + frame[2] / 2, frame[1] + frame[3] / 2)


def press_on(app, name, *role, wait=0.7, within=5):
    at = point(app, name, *role, within=within)
    if at:
        tool("click", *at)
        time.sleep(wait)
    return bool(at)


def press_after(app, label, wait=0.7):
    """Press the field that comes after its label on the same line."""
    frame = frame_of(app, label)
    if frame:
        tool("click", frame[0] + min(frame[2], 60) + 60, frame[1] + frame[3] / 2)
        time.sleep(wait)
    return bool(frame)


def bring(app, name, *role, tries=30, x=620, y=420):
    """Scroll a page down until a control is on it. What is out of view isn't in the tree."""
    app.has(name, *role)
    time.sleep(0.6)
    for _ in range(tries):
        frame = frame_of(app, name, *role, within=0.4)
        if frame and Y + 90 < frame[1] + frame[3] / 2 < Y + H - 40:
            return frame
        tool("scroll", X + x, Y + y, -120)
        time.sleep(0.35)
    return None


def menus_open(app):
    """The frames of the open menus of AppKit, the front one first."""
    rows = [line.split() for line in tool("layers", app.pid).splitlines()]
    return [tuple(map(float, row[1:])) for row in rows if row and row[0] == "101"]


def menu_now(app, which=0, within=2.5):
    """What an open menu has, each item with its place. Nothing when none is open."""
    end = time.monotonic() + within
    while True:
        frames = menus_open(app)
        if len(frames) > which:
            x, y, w, h = frames[which]
            try:
                return [i for i in json.loads(tool("menuat", app.pid, x + w / 2, y + h / 2, check=False))]
            except ValueError:
                pass
        if time.monotonic() > end:
            return []
        time.sleep(0.15)


def pick(app, title, which=0, how="click", wait=1.2):
    """Choose an item of the open menu with the pointer."""
    entry = next((i for i in menu_now(app, which) if i["title"] == title), None)
    if not entry:
        say("no item", title, "among", [i["title"] for i in menu_now(app, which, within=0.2)])
        return False
    tool(how, entry["x"], entry["y"])
    time.sleep(wait)
    return True


def sheet(app, within=2.5):
    """The dialog on a window, or None."""
    end = time.monotonic() + within
    while True:
        try:
            return json.loads(tool("sheet", app.pid, check=False))
        except ValueError:
            pass
        if time.monotonic() > end:
            return None
        time.sleep(0.15)


def buttons_of(dialog):
    return [p for p in (dialog or {}).get("parts", []) if "button" in p]


def texts_of(dialog):
    return [p["text"] for p in (dialog or {}).get("parts", []) if p.get("text")]


def answer(app, title, wait=1.2):
    """Press a button of the dialog with the pointer."""
    found = next((b for b in buttons_of(sheet(app)) if b["button"] == title), None)
    if not found:
        say("no button", title, "among", [b["button"] for b in buttons_of(sheet(app, within=0.2))])
        return False
    tool("click", found["x"], found["y"])
    time.sleep(wait)
    return True


def on_screen(app):
    """How many windows the app shows."""
    return tool("windows", app.pid).count("Height")


def step(function, *args):
    say("==", function.__name__, *[a for a in args if isinstance(a, str)])
    try:
        function(*args)
    except Exception as error:  # one part must not end the others
        say("FAILED", function.__name__, repr(error))


def unpack(archive, name):
    built = OUT.parent / name
    run("ditto", "-x", "-k", archive, built, check=True)
    return next(built.glob("*.app"))
