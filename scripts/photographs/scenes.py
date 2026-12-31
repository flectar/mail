"""What the pictures show beside the open message, for photograph.py: each by its
name in resources/screenshots. A picture that isn't here shows the open message.

- `settings`: settings of the app, as people choose them.
- `tabs(kept)`: the tabs it opens with, made from the demo's.
- `conversations`: the subjects of more messages with a tab of their own.
- `clicks`: where to click then, in points from the window's corner.
- `top`: where to turn the wheel up to the top then, in the same way.
- `mail`: what arrives before it, a function of the demo's mailbox.
- `before`: starts of the app before it, once for both themes. Each has `tabs` and
  `steps`, which are places to click and functions that are asked until they are true.
- `themes`: the only ones it is taken in.
- `turn`: 1 or more where it leaves something that other pictures would show. It
  comes after those of a lower turn in both themes.
"""
import time

from demo_mailbox import TODAY


def first(place, title=""):
    """This place is the tab that shows, and the open message comes after it."""
    def tabs(kept):
        return {"active": 0, "tabs": [{"location": place, "title": title}, *kept["tabs"][1:]]}
    return tabs


def calendar(mode):
    return {"workspace": "calendar", "date": f"{TODAY:%Y-%m-%d}", "mode": mode}


def last(place):
    """This place is in the last tab, the calendar's own, and that tab shows."""
    def tabs(kept):
        kept["tabs"][-1]["location"] = place
        return kept | {"active": len(kept["tabs"]) - 1}
    return tabs


def every_workspace(kept):
    """Three conversations and one tab of each other workspace."""
    kept["tabs"] += [{"location": {"workspace": "contacts"}, "title": "Contacts"}, {"location": {"workspace": "files"}, "title": "Files"}]
    return kept


def storage(kept):
    kept["tabs"][0]["settings"] = "Data"
    return kept


def list_alone(kept):
    """The minimal layout shows the list or a message, each on its own."""
    kept["tabs"][0]["location"].pop("conversation")
    return kept


def pick(system, box):
    return system.choose(box.old_mail)


def forward(system, _):
    """Press the button that goes on. It is the lowest wide field of the app's blue."""
    left, top, right, bottom = system.place()
    window = system.screen().crop((left, top, right, bottom)).convert("RGB")
    for low in range(window.height - 1, 0, -8):
        row = [red < 30 and 95 < green < 130 and 205 < blue < 245 for red, green, blue in window.crop((0, low, window.width, low + 1)).getdata()]
        # Its label isn't as low as its edge.
        run = 0
        for at, on in enumerate(row):
            run = run + 1 if on else 0
            if run == 120:
                system.click(at // 2 - 20, low // 2 - 8)
                time.sleep(2)
                return True
    return False


def arrived(system, box):
    return box.imported(system.DATA / "flectar-mail.db")


def leave(system, _):
    system.escape()
    return True


# An attachment is kept once somebody has looked at it, and so is a file.
ATTACHMENTS = {"tabs": first({"workspace": "files"}, "Files"), "steps": [(120, 312), (400, 300), (120, 157), (400, 136), (400, 218)]}
# Import, a file, where its mail goes, and that it is done.
OLD_MAIL = {"tabs": storage, "steps": [(1035, 707), forward, pick, forward, arrived, leave]}
SCENES = {
    "desktop-green": {"settings": {"themePreset": "green"}},
    "desktop-purple": {"settings": {"themePreset": "purple"}},
    "desktop-teal": {"settings": {"themePreset": "teal"}},
    "desktop-minimal": {"settings": {"workspaceLayout": "minimal"}, "tabs": list_alone},
    "desktop-profiles": {"settings": {"showAccountBadges": True, "accountColors": {"1": "#8b5cf6", "2": "#f97316"}}},
    "desktop-tabs": {"tabs": every_workspace, "conversations": ["Invitation: Product review"]},
    "desktop-calendar": {"tabs": last(calendar("week"))},
    # Maya Chen, the fourth, who has written and been answered.
    "desktop-contacts": {"mail": "letters", "turn": 2, "tabs": first({"workspace": "contacts"}, "Contacts"), "clicks": [(400, 388)]},
    "desktop-storage": {"mail": "letters", "turn": 3, "before": [ATTACHMENTS, OLD_MAIL], "tabs": storage},
    # The first account's server storage, and its third entry, Launch plan.pdf. The
    # app keeps a copy of it, which would count in the storage's numbers.
    "desktop-files": {"tabs": first({"workspace": "files"}, "Files"), "clicks": [(120, 312), (400, 300)], "turn": 1},
    # The two messages stay in the mailbox. The app opens it at the newest message,
    # and the earlier ones stand above.
    "desktop-thread": {"mail": "answer", "turn": 1, "top": (960, 560)},
}
# The Linux app stores show these beside the inbox.
SCENES |= {f"frameless/linux-gnome-{name}": SCENES[f"desktop-{name}"] | {"themes": ["light"]} for name in ("thread", "calendar", "contacts")}
# The stores for an iPhone and an iPad show these.
SCENES |= {name: {"themes": ["light"]} for name in ("iphone", "ipad")}
# Without the folders the message has room, as it has on a computer.
SCENES["ipad"]["clicks"] = [(316, 108)]
SCENES["iphone-agenda"] = {"themes": ["light"], "tabs": first(calendar("agenda"), "Calendar")}
# Without the column beside it, as the mail above.
SCENES["ipad-agenda"] = {"themes": ["light"], "tabs": last(calendar("agenda")), "clicks": [(316, 108)]}


def groups(paths):
    """The pictures of one look by what they show, by their turn."""
    found = {}
    for path in paths:
        found.setdefault(path if path in SCENES else "", []).append(path)
    return sorted(((SCENES.get(name, {}), names) for name, names in found.items()), key=lambda one: one[0].get("turn", 0))
