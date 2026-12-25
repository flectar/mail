"""What the Apple-style look shows when macOS changes its appearance while the
app runs. Usage: switch.py APP PICTURES OUT, after photograph.py's functions."""
import sys
from pathlib import Path
source = Path(__file__).with_name("photograph.py").read_text()
exec(compile(source[: source.rindex("main()")], "photograph.py", "exec"))


def spots(name):
    whole = OUT / f"{name}.png"
    run("screencapture", "-x", "-m", whole)
    picture = Image.open(whole).convert("RGB")
    rows = [line.split() for line in run(DESK, "windows", pid()).splitlines()]
    x, y, w, h = [float(v) for v in next(r for r in rows if r[1] == "0" and float(r[4]) > 600)[2:]]
    scale = picture.width // SCREEN[0]
    at = lambda px, py: picture.getpixel((round((x + px) * scale), round((y + py) * scale)))
    # The room left of the sidebar, under it, above it, right of it, the sidebar, the list.
    said = {"left": at(4, h / 2), "below": at(120, h - 3), "above": at(120, 4), "right": at(234, h / 2),
            "sidebar": at(30, h - 30), "list": at(262, h / 2)}
    say(f"{name:28}", (w, h), " ".join(f"{k} {'%02x%02x%02x' % v}" for k, v in said.items()))
    picture.resize((picture.width // 2, picture.height // 2)).save(whole)


def tries(first, second):
    stop()
    dark(first == "dark")
    time.sleep(1)
    (DATA / "look.json").write_text(json.dumps({"look": "apple"}))
    (DATA / "tabs.json").write_text(json.dumps(demo.tabs(STORE)))
    (DATA / "windows.json").write_text(json.dumps({"main": {"width": SIZE[0], "height": SIZE[1], "position": PLACE}}))
    run(DESK, "pointer", SCREEN[0] - 12, SCREEN[1] // 2)
    start()
    time.sleep(8)
    run("osascript", "-e", 'tell application id "com.flectar.mail" to activate')
    time.sleep(1)
    way = f"{first}-to-{second}"
    spots(f"{way}-0-before")
    dark(second == "dark")
    time.sleep(1)
    spots(f"{way}-1-one-second")
    time.sleep(4)
    spots(f"{way}-2-five-seconds")
    run(DESK, "click", PLACE[0] + 480, PLACE[1] + 300)
    time.sleep(2)
    spots(f"{way}-3-click")
    run("osascript", "-e", 'tell application "Finder" to activate')
    time.sleep(1.5)
    spots(f"{way}-4-other-app")
    run("osascript", "-e", 'tell application id "com.flectar.mail" to activate')
    time.sleep(1.5)
    spots(f"{way}-5-and-back")
    say(run("osascript", "-e", f'tell application "System Events" to tell process "flectar-mail" to set size of window 1 to {{{SIZE[0] - 60}, {SIZE[1] - 40}}}', must=False))
    time.sleep(2)
    spots(f"{way}-6-resized")
    dark(first == "dark")
    time.sleep(3)
    spots(f"{way}-7-switched-back")
    dark(second == "dark")
    stop()
    start()
    time.sleep(8)
    spots(f"{way}-8-new-start")


OUT.mkdir(parents=True, exist_ok=True)
run("defaults", "write", "-g", "AppleShowScrollBars", "WhenScrolling")
box, display = demo.Mailbox(PICTURES, OUT / "imap.log"), screen()
try:
    box.start()
    fresh(box.count)
    tries("light", "dark")
    tries("dark", "light")
except BaseException:
    run("screencapture", "-x", OUT / "failed.png", must=False)
    raise
finally:
    stop()
    box.stop()
    display.terminate()
    if BACKDROP not in (True, False):
        BACKDROP.terminate()
