"""Why the setup of beta 2 can't replace a running beta 1, and what the setup of now does."""
from kit import *
B1, B2, NOW = (Path(p).resolve() for p in sys.argv[1:4])
QUIET = ("/VERYSILENT", "/SUPPRESSMSGBOXES")


def over(first, second, name, tray):
    say(f"== {name}"); clean(); setup(first, *QUIET, name=f"{name}-first"); say("  program", version())
    p = start(tray=tray); return p


PAIRS = [("beta1-beta2", B1, B2), ("beta2-now", B2, NOW), ("now-now", NOW, NOW)]
if not NOW.exists(): PAIRS = PAIRS[:1] + [("beta2-beta2", B2, B2)]
for name, first, second in PAIRS:
    for tray in (True, False):
        where = "tray" if tray else "window"
        p = over(first, second, f"{name}-{where}", tray)
        for x in windows(p.pid): say("    has", x[1:5])
        manager(EXE)
        before = version(); setup(second, *QUIET, name=f"{name}-{where}"); time.sleep(3); state(p)
        if p.poll() is None:
            for x in windows(p.pid): say("    left", x[1:5])
            again = subprocess.Popen([str(EXE)]); time.sleep(6); say("  a second start: it", "runs" if again.poll() is None else f"ended {again.returncode}", "| the old one has", [x[2] for x in main_windows(p.pid)])
        shot(f"{name}-{where}-end")
for name, first in [x for x in (("beta1", B1), ("beta2", B2), ("now", NOW)) if x[1].exists()]:
    for how in (0, 1):
        p = over(first, None, f"manager-{name}-{how}", True)
        if how == 0: answers(p.pid)
        manager(EXE, close=how); state(p)
        if p.poll() is None:
            for x in windows(p.pid): say("    left", x[1:5])
clean()
