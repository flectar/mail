#!/usr/bin/env python3
"""dock.py ZIP [PART...]: the Dock icon of an app that runs in the background."""
from kit import *

DOCK = OUT.parent / "dock"
bundle = unpack(sys.argv[1], "app-new")
ON = dict(showTrayIcon=True, keepRunningOnClose=True, startInBackground=True, hideDockIcon=True, appIcon="purple", unreadBadgeEnabled=True,
          composeInWindow=True)


def look(*words):
    return run(DOCK, *words)


def pid():
    return (run("pgrep", "-x", "flectar-mail").split() or [""])[0]


class Running:
    """A copy that LaunchServices started."""
    pid = property(lambda self: pid())


def state(name, want=None):
    now = look("state")
    screen(name)
    if want is None:
        say("    ", name, "|", now)
    else:
        verdict(want in now, name, "|", now)
    return now


def begin(**more):
    empty(); renderer("cpu"); seed(**{**ON, **more})
    app = App(bundle, look="default"); app.place(); time.sleep(3)
    return app


def close(app):
    say("     close:", tool("press", app.pid, "AXCloseButton", check=False)); time.sleep(1.5)


def extra(app):
    at = look("extra", app.pid).split()
    if len(at) != 2 or at[0] == "no":
        say("NO   no menu bar icon", at); return False
    tool("click", *at); time.sleep(0.7)
    return True


def show(app, wait=1.0):
    return extra(app) and pick(app, "Show Flectar Mail", wait=wait)


def menu_works(app, name):
    """A press on File with the pointer opens the app's own menu."""
    at = look("title", app.pid, "File").split()
    tool("click", *at) if at[0] != "no" else None
    time.sleep(0.5)
    frames = menus_open(app); screen(name)
    verdict(bool(frames), name, "File at", at, "opens", [i["title"] for i in menu_now(app, within=0.3)][:4])
    # Was the click too early, or is the menu dead?
    for later in (0.7, 2.0):
        if frames:
            break
        now = look("state"); time.sleep(later); at = look("title", app.pid, "File").split()
        tool("click", *at) if at[0] != "no" else None
        time.sleep(0.5); frames = menus_open(app); screen(f"{name}-again-{later}")
        verdict(bool(frames), name, "pressed again", later, "s later |", now)
    if frames:
        tool("key", 53); time.sleep(0.4)


def plain(tries=5):
    """For comparison: the same with the switch off, where the Dock icon never goes."""
    app = begin(hideDockIcon=False)
    print(look("dock")[:3000], flush=True); state("p-window-open")
    for n in range(tries):
        close(app)
        if n % 2:
            finder()
        show(app, 0.25); menu_works(app, f"p{n}-menu-at-once"); state(f"p{n}-window-back")
    app.stop("plain.log")


def dock_first():
    """Is this machine's Dock well before our app ever ran? Only the small editor runs."""
    run("defaults", "write", "com.apple.dock", "launchanim", "-bool", "false")
    run("defaults", "write", "com.apple.WindowManager", "EnableStandardClickToShowDesktop", "-bool", "false")
    for n in range(3):
        start = time.monotonic(); items = look("dock"); took = time.monotonic() - start
        say("     the Dock answers in", round(took, 1), "s with", len(items.splitlines()), "lines")
        run("open", PAD); time.sleep(3); there = "[Pad|" in look("dock"); screen(f"0-dock-{n}")
        verdict(there, "the Dock shows the small editor", n)
        run("killall", "-9", "pad"); time.sleep(1)
        if there:
            return
        run("killall", "Dock"); time.sleep(8)


def back(tries=3):
    """(a) and (b): the window comes back from the menu bar."""
    app = begin()
    print(look("dock")[:3000], flush=True)
    state("a1-window-open", "policy regular")
    for n in range(1, tries + 1):
        close(app); state(f"a{n}-2-closed", "policy accessory")
        if n % 2 == 0:
            finder()  # Another app is in front by now.
        if n == 1:
            extra(app); state("a1-3-menu-bar-icon"); tool("key", 53); time.sleep(0.4)
        show(app, 0.25); menu_works(app, f"a{n}-4-menu-at-once"); state(f"a{n}-5-window-back", "policy regular")
        # Its keys work without a click as well.
        tool("key", 43, "cmd"); time.sleep(1.2); screen(f"a{n}-6-settings-by-key"); tool("key", 53); time.sleep(0.6)
    for n in range(3):
        close(app); finder(); run("open", bundle); time.sleep(0.5)
        menu_works(app, f"b{n}-finder-menu-at-once"); state(f"b{n}-opened-from-finder", "policy regular")
    app.stop("back.log")


def start():
    """(c) As at the sign-in, once as early as it can and once after the launch."""
    begin().stop("c-first.log"); time.sleep(1); finder()
    for n, late in enumerate(["", "", ""]):
        stop_all(); time.sleep(1)
        print(look("launch", bundle, 7, f"FLECTAR_PROBE_LATE={late}", "FLECTAR_LOOK=default"), flush=True)
        state(f"c{n}-started-{'late' if late else 'early'}", "policy accessory")
        app = Running()
        show(app, 0.25); menu_works(app, f"c{n}-menu-at-once"); state(f"c{n}-window", "policy regular")
    stop_all()


def windows():
    """(d) Windows of their own while the main one is closed."""
    app = begin()
    tool("key", 45, "cmd"); time.sleep(2); state("d1-message-window", "policy regular")
    # The close button of the main window, which lies behind.
    app.front(); say(on_screen(app), "windows")
    say(tool("closemain", app.pid, check=False)); time.sleep(1.5); state("d2-main-closed-message-open", "policy regular")
    menu_works(app, "d2-menu")
    close(app); state("d3-message-closed"); time.sleep(1.5); state("d3-later", "policy accessory")
    run("open", "-a", bundle, "mailto:someone@example.com?subject=Hello"); time.sleep(2.5); state("d4-link", "policy regular")
    menu_works(app, "d4-menu")
    app.stop("windows.log")
    app = begin()
    click(400, 250); tool("key", 36, "shift"); time.sleep(2); state("d5-conversation", "policy regular")
    # The main window is the larger one, so that "closemain" takes it.
    say(tool("place", app.pid, 900, 73, 700, 500), on_screen(app), "windows"); say(tool("closemain", app.pid, check=False)); time.sleep(1.5)
    state("d6-main-closed", "policy regular"); say(on_screen(app), "windows")
    menu_works(app, "d6-menu")
    close(app); time.sleep(1.5); state("d7-all-closed", "policy accessory")
    show(app, 0.25); menu_works(app, "d8-menu-at-once"); state("d8-window", "policy regular")
    app.stop("conversation.log")


SWITCH, TRAY = "Hide Dock icon in the background", "Show menu bar icon"


def settings(app):
    tool("key", 43, "cmd"); time.sleep(1.5)
    say("     System tab", press_on(app, "System", "AXRadioButton", within=1.5) or press_on(app, "System", within=1.5)); time.sleep(0.5)
    say("     switch at", bring(app, SWITCH, "AXCheckBox", x=700, y=450))


def switch():
    """(e) The switches."""
    app = begin()
    settings(app); state("e1-settings")
    app.use(SWITCH, "AXCheckBox"); say("     off", tool("state", app.pid, SWITCH, check=False)); state("e2-switched-off"); tool("key", 53); time.sleep(0.6)
    close(app); state("e3-closed-switch-off", "policy regular")
    tool("click", *look("icon").split()); time.sleep(1.5); state("e4-by-the-dock-icon", "policy regular"); run("open", bundle); time.sleep(1.5)
    settings(app); app.use(SWITCH, "AXCheckBox"); say("     on again", tool("state", app.pid, SWITCH, check=False)); app.use(TRAY, "AXCheckBox"); state("e5-no-menu-bar-icon"); tool("key", 53); time.sleep(0.6)
    close(app); state("e6-closed-no-menu-bar-icon", "policy regular")
    tool("click", *look("icon").split()); time.sleep(1.5); run("open", bundle); time.sleep(1.5); state("e7-window", "policy regular")
    app.stop("switch.log")


def full():
    """A window that fills the screen is closed, and the app quits from the menu bar."""
    app = begin()
    say(tool("fullscreen", app.pid, "on")); time.sleep(4); screen("f0-full"); tool("press", app.pid, "AXCloseButton", check=False); time.sleep(5); state("f1-full-closed"); say(on_screen(app), "windows")
    if "policy regular" in look("state"):
        close(app); time.sleep(3); state("f1-closed", "policy accessory")
    show(app, 3); state("f2-back", "policy regular")
    tool("fullscreen", app.pid, "off"); time.sleep(3); close(app); extra(app); pick(app, "Quit"); say("ended within", app.ended())
    app.stop("full.log")


PAD = OUT.parent / "Pad.app"
TYPED = OUT.parent / "pad.txt"


def typing():
    """Who gets the keys once the last window is closed."""
    run("killall", "-9", "pad"); TYPED.unlink(missing_ok=True)
    for name in ("new", "old"):
        os.environ.pop("FLECTAR_PROBE_NOHIDE", None)
        if name == "old":
            os.environ["FLECTAR_PROBE_NOHIDE"] = "1"
        app = begin(showTabs=False)
        for n in range(10):
            run("open", PAD); time.sleep(1.5)
            tool("codes", "x"); time.sleep(0.5)
            before = TYPED.read_text()
            verdict(before.endswith("x"), "the editor takes keys", repr(before[-6:]))
            app.front(); time.sleep(0.5)
            if n % 2:
                close(app)
            else:
                tool("key", 13, "cmd"); time.sleep(1.5)
            left, now = on_screen(app), look("state")
            tool("codes", "abc"); time.sleep(0.6); got = TYPED.read_text()[len(before):]
            screen(f"t-{name}-{n}-typed")
            verdict(got == "abc", f"typing after the last window closes, {name}", n, "by the red button" if n % 2 else "by Cmd+W", "| editor got", repr(got), "| windows left", left, "|", now)
            run("open", bundle); time.sleep(1.5)
        app.stop(f"typing-{name}.log")
    os.environ.pop("FLECTAR_PROBE_NOHIDE", None)
    # Every copy starts anew, as the fault came at the first close.
    for name in ("new", "old") * 3:
        os.environ.pop("FLECTAR_PROBE_NOHIDE", None)
        if name == "old":
            os.environ["FLECTAR_PROBE_NOHIDE"] = "1"
        app = begin(showTabs=False); run("open", PAD); time.sleep(1.5); before = TYPED.read_text()
        app.front(); tool("key", 13, "cmd"); time.sleep(1.5); now = look("state"); tool("codes", "abc"); time.sleep(0.6)
        got = TYPED.read_text()[len(before):]
        verdict(got == "abc", "the first close of a new start,", name, "| editor got", repr(got), "|", now)
        app.stop(f"first-{name}.log")
    os.environ.pop("FLECTAR_PROBE_NOHIDE", None)
    run("killall", "-9", "pad")


def told(count, first, every):
    """Mail that the app tells of later, one conversation at a time."""
    con = sqlite3.connect(DATA / "flectar-mail.db")
    inbox = con.execute("select id from folders where role = 'inbox'").fetchone()[0]
    now = int(time.time() * 1000)
    rows = con.execute("select max(id), thread_id from messages where is_read = 0 and folder_id = ? and is_outgoing = 0"
                       " group by thread_id order by max(date) desc limit ?", (inbox, count)).fetchall()
    for n, (message, thread) in enumerate(rows):
        con.execute("insert or replace into notification_outbox (account_id, message_id, notified_message_id, thread_id, sender_name, sender_addr,"
                    " subject, created_at, not_before) select account_id, id, id, thread_id, from_name, from_addr, subject, ?, ? from messages where id = ?",
                    (now, now + (first + n * every) * 1000, message))
    con.commit(); con.close()
    say("     to tell of:", len(rows))


def outbox():
    try:
        say("     outbox", ask("select state, attempts, last_error, suppression_reason, withdrawn_at from notification_outbox"))
    except sqlite3.Error as error:
        say("     outbox", error)


def banner(within=25):
    """Wait for a notification, and give its middle."""
    end = time.monotonic() + within
    while time.monotonic() < end:
        for line in look("banner").splitlines():
            found = re.search(r"AXNotificationCenter(?:Banner|Alert)\S* .*\] (-?\d+) (-?\d+) (\d+) (\d+)", line)
            if found:
                return tuple(map(int, found.groups()))[:2]
        time.sleep(0.4)
    return None


def allow():
    """macOS asks once whether the app may notify."""
    run("defaults", "write", "com.apple.ncprefs", "dnd_prefs", "-data", "")
    empty(); renderer("cpu"); seed(**ON, notificationScope="all"); told(1, 6, 1)
    run("open", "-g", "--stderr", OUT / "allow.log", "--env", "FLECTAR_LOOK=default", bundle, "--args", "--background")
    for n in range(8):
        time.sleep(2); said = look("banner"); told_now = look("act", "Allow")
        if n in (3, 7) or not told_now.startswith("nothing"):
            print(said[:2500], flush=True); screen(f"n0-asked-{n}"); outbox()
        if not told_now.startswith("nothing"):
            say("allow:", told_now); time.sleep(1.5); screen("n0-allowed"); break
    else:
        # The prompt shows its buttons only below the pointer, or it's another program's window.
        print(tool("windows")[:3000], flush=True)
    time.sleep(8); outbox(); print(look("banner")[:1500], flush=True); screen("n0-later")
    stop_all()


def notified(name, own=True, **env):
    """The click on a notification while no window is open, acted out by this build a few seconds after it."""
    for n in range(4):
        empty(); renderer("cpu"); seed(**ON, notificationScope="all", notificationOpenInWindow=own); told(1, 5, 1)
        finder()
        env = {"FLECTAR_LOOK": "default", "FLECTAR_PROBE_CLICK": "3", **env}
        run("open", "-g", "--stderr", OUT / f"n-{name}-{n}.log", *[w for k, v in env.items() for w in ("--env", f"{k}={v}")], bundle, "--args", "--background")
        end = time.monotonic() + 25; pictures = 0
        while time.monotonic() < end and "regular" not in look("state"):
            if pictures < 6:
                pictures += 1; screen(f"n-{name}-{n}-wait-{pictures}")
            time.sleep(0.5)
        app = Running(); time.sleep(1.2)
        now = state(f"n-{name}-{n}-window"); verdict("in front: Flectar Mail" in now, name, n, "the window is in front", on_screen(app), "windows")
        outbox(); menu_works(app, f"n-{name}-{n}-menu")
        close(app); time.sleep(1.5); state(f"n-{name}-{n}-closed", "policy accessory")
        stop_all()


def notes():
    allow()
    notified("new"); notified("old", FLECTAR_PROBE_NOFOCUS=1); notified("main", own=False)


LAB = OUT.parent / "Lab.app"
WAYS = ["nothing", "policy", "hide_policy", "hide_resign_policy", "hide_later_policy", "policy_hide", "policy_later_hide", "deactivate_policy", "hide_only"]


def typed_after(what):
    """What the editor gets now, and who is in front."""
    before = TYPED.read_text(); front = tool("frontmost"); tool("codes", "abc"); time.sleep(0.4)
    got = TYPED.read_text()[len(before):]
    return verdict(got == "abc", what, "| editor got", repr(got), "| in front", front)


def lab():
    """Which way of dropping the Dock icon hands the keyboard on, at the first close and at the second."""
    run("killall", "-9", "pad"); TYPED.unlink(missing_ok=True); log = OUT.parent / "lab.log"
    for turn in range(2):
        for way in WAYS:
            for how in ("exec", "open"):
                run("killall", "-9", "lab"); (OUT.parent / "lab.way").write_text(way); log.unlink(missing_ok=True)
                run("open", PAD); time.sleep(1)
                if how == "open":
                    run("open", LAB)
                else:
                    subprocess.Popen([str(LAB / "Contents/MacOS/lab")], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                time.sleep(1.6); own = run("pgrep", "-x", "lab")
                for close_number in (1, 2):
                    if close_number == 2:
                        run("open", LAB); time.sleep(1.3)
                    said = tool("frontmost"); tool("press", own, "AXCloseButton", check=False); time.sleep(1.2)
                    typed_after(f"lab {turn} {way} by {how}, close {close_number} (before: {said})")
                if turn == 0:
                    print(log.read_text() if log.exists() else "no log", flush=True)
    run("killall", "-9", "lab")


def first():
    """The first close of our app after a start as a person starts it."""
    for name in ("new", "old") * 3:
        empty(); renderer("cpu"); seed(**ON, showTabs=False)
        run("open", PAD); time.sleep(1)
        extra_env = ["--env", "FLECTAR_PROBE_NOHIDE=1"] if name == "old" else []
        run("open", "--env", "FLECTAR_LOOK=default", *extra_env, bundle); time.sleep(5)
        app = Running(); said = tool("frontmost"); say("     ", tool("press", app.pid, "AXCloseButton", check=False)); time.sleep(1.5)
        typed_after(f"our app started by open, first close, {name} (before: {said})"); say("     ", policy_of())
        stop_all()


def policy_of():
    return look("policy")


PARTS = dict(dock_first=dock_first, lab=lab, first=first, typing=typing, plain=plain, back=back, notes=notes, start=start, windows=windows, switch=switch, full=full)
say(run("sw_vers", "-productVersion"), run("uname", "-m"), tool("facts"))
for name in sys.argv[2:] or PARTS:
    step(PARTS[name])
stop_all(); say("done")
